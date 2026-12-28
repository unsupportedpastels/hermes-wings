use super::*;
use std::sync::atomic::AtomicU64;

fn assert_send<T: Send>() {}

fn encode_samples(samples: &[i16]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(samples.len() * 2);
    for &sample in samples {
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    bytes
}

fn tagged_frame_bytes(tag: i16) -> Vec<u8> {
    let mut samples = vec![0i16; VOICE_STREAM_FRAME_SAMPLES];
    samples[0] = tag;
    samples[VOICE_STREAM_FRAME_SAMPLES - 1] = tag.wrapping_neg();
    encode_samples(&samples)
}

#[test]
fn stream_constants_and_send_bound_match_spec() {
    assert_eq!(VOICE_STREAM_FRAME_SAMPLES, 1_280);
    assert_eq!(
        VOICE_STREAM_FRAME_SAMPLES * 1000,
        VOICE_SAMPLE_RATE_HZ as usize * 80
    );
    assert_eq!(VOICE_STREAM_CHANNEL_CAPACITY, 128);
    assert_send::<VoiceStream>();
}

#[test]
fn start_stream_honors_real_audio_in_denied_and_backend_guard() {
    assert!(real_audio_in_denied());
    assert_eq!(
        VoiceRecorder::start_stream().unwrap_err(),
        AudioInError::Denied
    );
    deny_real_audio_in();
    assert_eq!(
        VoiceRecorder::start_stream().unwrap_err(),
        AudioInError::Denied
    );

    let (tx, _rx) = mpsc::sync_channel(1);
    let sink = StreamFrameSink::new(tx, Arc::new(AtomicU64::new(0)));
    let expected = if cfg!(any(
        target_os = "macos",
        target_os = "linux",
        target_os = "windows"
    )) {
        AudioInError::Denied
    } else {
        AudioInError::Unsupported
    };
    assert_eq!(backend_start_stream(sink).err(), Some(expected));
}

#[test]
fn framer_emits_exact_1280_sample_frames_across_odd_boundaries() {
    let total_samples = VOICE_STREAM_FRAME_SAMPLES * 4 + 317;
    let mut samples: Vec<i16> = (0..total_samples)
        .map(|i| (i as i32 * 37 - 12_345) as i16)
        .collect();
    samples[0] = i16::MIN;
    samples[1] = i16::MAX;
    samples[2] = -1;
    samples[3] = 0;
    let mut raw = encode_samples(&samples);
    raw.push(0xaa); // trailing orphan byte must never fabricate a sample

    let (tx, rx) = mpsc::sync_channel(8);
    let dropped = Arc::new(AtomicU64::new(0));
    let mut sink = StreamFrameSink::new(tx, Arc::clone(&dropped));

    // Include zero-length, single-byte, and exact frame-boundary (2559 + 1) splits.
    let pattern = [0, 1, 0, 3, 17, 513, 2_025, 1, 4_097, 2, 13, 77];
    let mut pos = 0;
    let mut step = 0;
    while pos < raw.len() {
        let len = pattern[step % pattern.len()].min(raw.len() - pos);
        assert!(sink.push_s16le_bytes(&raw[pos..pos + len]));
        pos += len;
        step += 1;
    }

    let mut received = Vec::new();
    while let Ok(item) = rx.try_recv() {
        let frame = item.unwrap();
        assert_eq!(frame.len(), VOICE_STREAM_FRAME_SAMPLES);
        received.extend_from_slice(&frame);
    }
    assert_eq!(received.len(), VOICE_STREAM_FRAME_SAMPLES * 4);
    assert_eq!(received, samples[..VOICE_STREAM_FRAME_SAMPLES * 4]);
    assert_eq!(dropped.load(Ordering::Relaxed), 0);

    // Partial trailing 317 samples + orphan byte stay unsent on clean close.
    drop(sink);
    assert_eq!(rx.try_recv(), Err(TryRecvError::Disconnected));
}

#[test]
fn framer_exceeds_max_samples_without_capping() {
    let extra_frames = 5usize;
    let total_frames = MAX_SAMPLES / VOICE_STREAM_FRAME_SAMPLES + extra_frames;
    assert_eq!(MAX_SAMPLES % VOICE_STREAM_FRAME_SAMPLES, 0);
    assert!(total_frames * VOICE_STREAM_FRAME_SAMPLES > MAX_SAMPLES);

    let (tx, rx) = mpsc::sync_channel(4);
    let dropped = Arc::new(AtomicU64::new(0));
    let mut sink = StreamFrameSink::new(tx, Arc::clone(&dropped));

    for idx in 0..total_frames {
        let tag = (idx % 30_000) as i16;
        assert!(sink.push_s16le_bytes(&tagged_frame_bytes(tag)));
        let frame = rx.try_recv().unwrap().unwrap();
        assert_eq!(frame.len(), VOICE_STREAM_FRAME_SAMPLES);
        assert_eq!(frame[0], tag);
        assert_eq!(frame[VOICE_STREAM_FRAME_SAMPLES - 1], tag.wrapping_neg());
    }
    drop(sink);
    assert_eq!(rx.try_recv(), Err(TryRecvError::Disconnected));
    assert_eq!(dropped.load(Ordering::Relaxed), 0);
}

#[test]
fn framer_push_silence_emits_aligned_zero_frames_and_stops_on_disconnect() {
    let (tx, rx) = mpsc::sync_channel(4);
    let dropped = Arc::new(AtomicU64::new(0));
    let mut sink = StreamFrameSink::new(tx, Arc::clone(&dropped));

    let prefix = vec![42i16; 500];
    assert!(sink.push_s16le_bytes(&encode_samples(&prefix)));
    assert!(sink.push_silence(0));
    assert_eq!(rx.try_recv(), Err(TryRecvError::Empty));

    assert!(sink.push_silence(1_000));
    let first = rx.try_recv().unwrap().unwrap();
    assert_eq!(first.len(), VOICE_STREAM_FRAME_SAMPLES);
    assert!(first[..500].iter().all(|&s| s == 42));
    assert!(first[500..].iter().all(|&s| s == 0));

    assert!(sink.push_silence(1_060));
    let second = rx.try_recv().unwrap().unwrap();
    assert_eq!(second.len(), VOICE_STREAM_FRAME_SAMPLES);
    assert!(second.iter().all(|&s| s == 0));
    assert_eq!(rx.try_recv(), Err(TryRecvError::Empty));

    drop(rx);
    assert!(!sink.push_silence(VOICE_STREAM_FRAME_SAMPLES * 2));
    assert!(!sink.push_silence(VOICE_STREAM_FRAME_SAMPLES));
    assert_eq!(dropped.load(Ordering::Relaxed), 0);
}

#[test]
fn framer_bounded_channel_drops_excess_without_blocking_and_keeps_alignment() {
    let (tx, rx) = mpsc::sync_channel(2);
    let dropped = Arc::new(AtomicU64::new(0));
    let mut sink = StreamFrameSink::new(tx, Arc::clone(&dropped));

    let mut burst = Vec::new();
    for tag in [10i16, 20, 30, 40, 50] {
        burst.extend_from_slice(&tagged_frame_bytes(tag));
    }
    assert!(sink.push_s16le_bytes(&burst));
    assert_eq!(dropped.load(Ordering::Relaxed), 3);

    let f1 = rx.try_recv().unwrap().unwrap();
    let f2 = rx.try_recv().unwrap().unwrap();
    assert_eq!(f1[0], 10);
    assert_eq!(f2[0], 20);
    assert_eq!(rx.try_recv(), Err(TryRecvError::Empty));

    // Reusing the dropped frame buffer preserves exact 1280-sample alignment.
    assert!(sink.push_s16le_bytes(&tagged_frame_bytes(60)));
    let f3 = rx.try_recv().unwrap().unwrap();
    assert_eq!(f3.len(), VOICE_STREAM_FRAME_SAMPLES);
    assert_eq!(f3[0], 60);
    assert_eq!(f3[VOICE_STREAM_FRAME_SAMPLES - 1], -60);
    assert_eq!(dropped.load(Ordering::Relaxed), 3);
}

#[test]
fn framer_stops_on_disconnect_and_delivers_terminal_errors_once() {
    let (tx, rx) = mpsc::sync_channel(2);
    let dropped = Arc::new(AtomicU64::new(0));
    let mut sink = StreamFrameSink::new(tx, Arc::clone(&dropped));
    drop(rx);
    assert!(!sink.push_s16le_bytes(&tagged_frame_bytes(7)));
    assert!(!sink.push_s16le_bytes(&tagged_frame_bytes(8)));
    assert_eq!(dropped.load(Ordering::Relaxed), 0);

    // Terminal error with capacity available is delivered once after queued frames.
    let (tx, rx) = mpsc::sync_channel(4);
    let mut sink = StreamFrameSink::new(tx, Arc::new(AtomicU64::new(0)));
    assert!(sink.push_s16le_bytes(&tagged_frame_bytes(99)));
    sink.send_error(AudioInError::Unavailable);
    sink.send_error(AudioInError::Backend(5));
    assert!(!sink.push_s16le_bytes(&tagged_frame_bytes(100)));
    drop(sink);
    assert_eq!(rx.try_recv().unwrap().unwrap()[0], 99);
    assert_eq!(rx.try_recv(), Ok(Err(AudioInError::Unavailable)));
    assert_eq!(rx.try_recv(), Err(TryRecvError::Disconnected));

    // Terminal error when channel is full never blocks; receiver drains then sees closure.
    let (tx, rx) = mpsc::sync_channel(1);
    let mut sink = StreamFrameSink::new(tx, Arc::new(AtomicU64::new(0)));
    assert!(sink.push_s16le_bytes(&tagged_frame_bytes(11)));
    sink.send_error(AudioInError::Backend(9));
    drop(sink);
    assert_eq!(rx.try_recv().unwrap().unwrap()[0], 11);
    assert_eq!(rx.try_recv(), Err(TryRecvError::Disconnected));
}

#[test]
fn send_error_on_full_channel_disconnects_without_dropping_sink() {
    let (tx, rx) = mpsc::sync_channel(VOICE_STREAM_CHANNEL_CAPACITY);
    let dropped = Arc::new(AtomicU64::new(0));
    let mut sink = StreamFrameSink::new(tx, Arc::clone(&dropped));

    for tag in 0..VOICE_STREAM_CHANNEL_CAPACITY {
        assert!(sink.push_s16le_bytes(&tagged_frame_bytes(tag as i16)));
    }
    assert_eq!(dropped.load(Ordering::Relaxed), 0);

    // Keep `sink` alive (as on macOS when `Shared.target` retains it until teardown).
    sink.send_error(AudioInError::Unavailable);
    sink.send_error(AudioInError::Backend(9));

    for tag in 0..VOICE_STREAM_CHANNEL_CAPACITY {
        let frame = rx.try_recv().unwrap().unwrap();
        assert_eq!(frame.len(), VOICE_STREAM_FRAME_SAMPLES);
        assert_eq!(frame[0], tag as i16);
    }
    assert_eq!(rx.try_recv(), Err(TryRecvError::Disconnected));
    assert_eq!(
        rx.recv_timeout(Duration::ZERO),
        Err(RecvTimeoutError::Disconnected)
    );
    assert!(!sink.push_s16le_bytes(&tagged_frame_bytes(0)));
    drop(sink);

    // Non-full channel queues the terminal error and also disconnects while `sink` is alive.
    let (tx, rx) = mpsc::sync_channel(4);
    let mut sink = StreamFrameSink::new(tx, Arc::new(AtomicU64::new(0)));
    assert!(sink.push_s16le_bytes(&tagged_frame_bytes(42)));
    sink.send_error(AudioInError::Backend(12));
    assert_eq!(rx.try_recv().unwrap().unwrap()[0], 42);
    assert_eq!(rx.try_recv(), Ok(Err(AudioInError::Backend(12))));
    assert_eq!(rx.try_recv(), Err(TryRecvError::Disconnected));
    assert!(!sink.push_silence(VOICE_STREAM_FRAME_SAMPLES));
    drop(sink);
}

#[cfg(target_os = "linux")]
mod linux_stream {
    use super::*;
    use std::fs;
    use std::path::Path;
    use std::process::{Command, Stdio};
    use std::time::Instant;

    fn sh_command(script: &str) -> Command {
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", script]);
        cmd
    }

    fn start_test_stream(cmd: Command, capacity: usize) -> Result<VoiceStream, AudioInError> {
        let (tx, rx) = mpsc::sync_channel(capacity);
        let dropped_frames = Arc::new(AtomicU64::new(0));
        let sink = StreamFrameSink::new(tx, Arc::clone(&dropped_frames));
        let inner = linux::spawn_stream(cmd, sink)?;
        Ok(VoiceStream {
            rx,
            inner,
            dropped_frames,
        })
    }

    fn wait_for_file(path: &Path) {
        for _ in 0..2_000 {
            if path.exists() {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("timed out waiting for marker file {path:?}");
    }

    fn kill_pid_if_alive(pid: u32) {
        let path = std::env::var_os("PATH");
        if let Some(kill_bin) = linux::find_kill_binary(path.as_deref()) {
            let _ = Command::new(kill_bin)
                .args(["-KILL", &pid.to_string()])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }

    #[test]
    fn missing_binary_returns_unavailable() {
        let res = start_test_stream(Command::new("/nonexistent-wings-audio-stream-helper"), 4);
        assert_eq!(res.unwrap_err(), AudioInError::Unavailable);
    }

    #[test]
    fn streams_exact_frames_ignores_trailing_partial_and_reaps_child() {
        // 4 bytes ([1, -1]) + 5116 zero bytes = 5120 bytes (2 frames), plus 3 trailing bytes.
        let cmd = sh_command(
            r"printf '\001\000\377\377'; dd if=/dev/zero bs=5116 count=1 2>/dev/null; printf '\007\000\177'",
        );
        let stream = start_test_stream(cmd, 8).unwrap();
        let child_slot = stream.inner.child_slot();
        assert!(format!("{stream:?}").contains("VoiceStream"));

        let f1 = stream
            .recv_timeout(Duration::from_secs(15))
            .unwrap()
            .unwrap();
        assert_eq!(f1.len(), VOICE_STREAM_FRAME_SAMPLES);
        assert_eq!(f1[0], 1);
        assert_eq!(f1[1], -1);
        assert!(f1[2..].iter().all(|&s| s == 0));

        let f2 = stream
            .receiver()
            .recv_timeout(Duration::from_secs(15))
            .unwrap()
            .unwrap();
        assert_eq!(f2.len(), VOICE_STREAM_FRAME_SAMPLES);
        assert!(f2.iter().all(|&s| s == 0));

        assert_eq!(
            stream.recv_timeout(Duration::from_secs(2)),
            Err(RecvTimeoutError::Disconnected)
        );
        assert_eq!(stream.dropped_frames(), 0);
        stream.stop();
        assert!(child_slot.lock().unwrap().is_none());
    }

    #[test]
    fn nonzero_exit_surfaces_backend_error() {
        let stream = start_test_stream(sh_command("exit 7"), 4).unwrap();
        let child_slot = stream.inner.child_slot();
        assert_eq!(
            stream.recv_timeout(Duration::from_secs(2)),
            Ok(Err(AudioInError::Backend(7)))
        );
        assert_eq!(
            stream.recv_timeout(Duration::from_secs(2)),
            Err(RecvTimeoutError::Disconnected)
        );
        drop(stream);
        assert!(child_slot.lock().unwrap().is_none());
    }

    #[test]
    fn drop_and_stop_terminate_without_deadlock_when_full_or_grandchild_open() {
        let s_stop = start_test_stream(sh_command("exec sleep 30"), 2).unwrap();
        let stop_slot = s_stop.inner.child_slot();
        let started = Instant::now();
        s_stop.stop();
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(stop_slot.lock().unwrap().is_none());

        // Fill capacity-1 channel with 4 frames, then sleep; dropping must never deadlock.
        let full_cmd = sh_command("dd if=/dev/zero bs=2560 count=4 2>/dev/null; exec sleep 30");
        let s_full = start_test_stream(full_cmd, 1).unwrap();
        let full_slot = s_full.inner.child_slot();
        for _ in 0..400 {
            if s_full.dropped_frames() >= 3 {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(s_full.dropped_frames() >= 1);
        let started = Instant::now();
        drop(s_full);
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(full_slot.lock().unwrap().is_none());

        // Grandchild keeps stdout open after child is killed; Drop returns within timeout.
        let root = std::env::temp_dir().join(format!("wings-as-gc-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let tmp_file = root.join("gc.tmp");
        let pid_file = root.join("gc.pid");
        let mut gc_cmd = Command::new("/bin/sh");
        gc_cmd
            .args([
                "-c",
                "sleep 15 &\nprintf '%s\\n' \"$!\" > \"$1\"\nmv \"$1\" \"$2\"\nexec sleep 15",
                "sh",
            ])
            .arg(&tmp_file)
            .arg(&pid_file);
        let s_gc = start_test_stream(gc_cmd, 2).unwrap();
        let gc_slot = s_gc.inner.child_slot();
        wait_for_file(&pid_file);
        let gc_pid: u32 = fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let started = Instant::now();
        drop(s_gc);
        let elapsed = started.elapsed();
        kill_pid_if_alive(gc_pid);
        assert!(elapsed < Duration::from_secs(2), "drop took {elapsed:?}");
        assert!(gc_slot.lock().unwrap().is_none());
        let _ = fs::remove_dir_all(&root);
    }
}
