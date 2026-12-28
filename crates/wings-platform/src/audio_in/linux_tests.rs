use super::*;
use std::fs;

fn wait_for_reader(rec: &Recorder) {
    for _ in 0..2_000 {
        reap_if_exited(&rec.child, &rec.early_exit);
        if rec.reader.as_ref().is_none_or(JoinHandle::is_finished) {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn wait_for_exit(rec: &Recorder) {
    for _ in 0..2_000 {
        reap_if_exited(&rec.child, &rec.early_exit);
        if rec.child.lock().unwrap().is_none() {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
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

fn wait_for_zombie(pid: u32) {
    let stat_path = format!("/proc/{pid}/stat");
    for _ in 0..2_000 {
        if let Ok(stat) = fs::read_to_string(&stat_path)
            && let Some(idx) = stat.rfind(')')
            && stat[idx + 1..].trim_start().starts_with('Z')
        {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("timed out waiting for pid {pid} to become a zombie");
}

fn sh_command(script: &str) -> Command {
    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", script]);
    cmd
}

fn write_exec_script(path: &Path, body: &str) {
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn kill_pid_if_alive(pid: u32) {
    let path = std::env::var_os("PATH");
    if let Some(kill_bin) = find_kill_binary(path.as_deref()) {
        let _ = Command::new(kill_bin)
            .args(["-KILL", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

#[test]
fn start_is_denied_under_cfg_test() {
    assert_eq!(start().err(), Some(AudioInError::Denied));
}

#[test]
fn recording_is_offered_only_with_a_capture_tool() {
    use std::os::unix::fs::PermissionsExt;
    let dir = std::env::temp_dir().join(format!("wings-ai-tool-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let tool = dir.join("arecord");
    std::fs::write(&tool, b"#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(!has_recorder_in(dir.as_os_str()));
    std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(has_recorder_in(dir.as_os_str()));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn find_recorder_skips_relative_nonexec_dirs_and_honors_precedence() {
    let root = std::env::temp_dir().join(format!("wings-ai-path-{}", uuid::Uuid::new_v4()));
    let nonexec_dir = root.join("nonexec");
    let trap_dir = root.join("trap");
    let exec_dir = root.join("exec");
    let sym_dir = root.join("sym");
    for dir in [&nonexec_dir, &trap_dir, &exec_dir, &sym_dir] {
        fs::create_dir_all(dir).unwrap();
    }

    let nonexec = nonexec_dir.join("pw-record");
    fs::write(&nonexec, b"nope").unwrap();
    fs::set_permissions(&nonexec, fs::Permissions::from_mode(0o644)).unwrap();

    let dir_named_pw = trap_dir.join("pw-record");
    fs::create_dir(&dir_named_pw).unwrap();
    fs::set_permissions(&dir_named_pw, fs::Permissions::from_mode(0o755)).unwrap();

    let arecord = exec_dir.join("arecord");
    write_exec_script(&arecord, "ok");

    let only_alsa = std::env::join_paths([
        PathBuf::new(),
        PathBuf::from("."),
        PathBuf::from("relative/bin"),
        nonexec_dir.clone(),
        trap_dir.clone(),
        exec_dir.clone(),
    ])
    .unwrap();
    assert_eq!(
        select_recorder_in(&only_alsa, |_| true),
        Some((CaptureTool::Arecord, arecord))
    );

    let parec = exec_dir.join("parec");
    fs::write(&parec, b"ok").unwrap();
    fs::set_permissions(&parec, fs::Permissions::from_mode(0o111)).unwrap();
    assert_eq!(
        select_recorder_in(&only_alsa, |_| true),
        Some((CaptureTool::Parec, parec))
    );

    let pw_cat = root.join("pw-cat");
    write_exec_script(&pw_cat, "ok");
    let pw_link = sym_dir.join("pw-record");
    std::os::unix::fs::symlink(&pw_cat, &pw_link).unwrap();
    let with_pw = std::env::join_paths([exec_dir, sym_dir]).unwrap();
    assert_eq!(
        select_recorder_in(&with_pw, |_| true),
        Some((CaptureTool::PwRecord, pw_link))
    );

    let missing = std::env::join_paths([nonexec_dir, trap_dir]).unwrap();
    assert_eq!(select_recorder_in(&missing, |_| true), None);
    assert_eq!(
        resolve_command_with(&missing, |_| true).err(),
        Some(AudioInError::Unavailable)
    );
    assert_eq!(
        resolve_command_with(OsStr::new(""), |_| true).err(),
        Some(AudioInError::Unavailable)
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn help_supports_raw_and_fallback_skip_unsupported_pw_record() {
    assert!(help_supports_raw(
        b"Options:\n  -a, --raw                           Raw audio data\n"
    ));
    assert!(help_supports_raw(b"  --raw=yes\n"));
    assert!(help_supports_raw(b"usage: pw-record [--raw] [-]\n"));
    assert!(!help_supports_raw(
        b"Options:\n  -f, --format=VALUE                  Set format\n  --rate=VALUE\n"
    ));
    assert!(!help_supports_raw(b"  --raw-audio\n  --no-raw\n  raw\n"));
    assert!(!help_supports_raw(b""));

    let root = std::env::temp_dir().join(format!("wings-ai-fb-{}", uuid::Uuid::new_v4()));
    let bin_dir = root.join("bin");
    fs::create_dir_all(&bin_dir).unwrap();
    let pw = bin_dir.join("pw-record");
    let parec = bin_dir.join("parec");
    let arecord = bin_dir.join("arecord");
    write_exec_script(&pw, "ok");
    write_exec_script(&parec, "ok");
    write_exec_script(&arecord, "ok");
    let path = bin_dir.as_os_str();

    assert_eq!(
        select_recorder_in(path, |candidate| {
            assert_eq!(candidate, pw);
            true
        }),
        Some((CaptureTool::PwRecord, pw.clone()))
    );
    assert_eq!(
        select_recorder_in(path, |_| false),
        Some((CaptureTool::Parec, parec.clone()))
    );

    fs::remove_file(&parec).unwrap();
    let cmd = resolve_command_with(path, |_| false).unwrap();
    assert_eq!(cmd.get_program(), arecord);

    fs::remove_file(&arecord).unwrap();
    assert_eq!(
        resolve_command_with(path, |_| false).err(),
        Some(AudioInError::Unavailable)
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn probe_help_supports_raw_respects_status_timeout_and_cap() {
    let root = std::env::temp_dir().join(format!("wings-ai-probe-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&root).unwrap();

    let supported = root.join("pw-new");
    write_exec_script(
        &supported,
        "#!/bin/sh\nprintf '  -a, --raw   Raw audio data\\n'\n",
    );
    assert_eq!(
        probe_help_supports_raw(&supported, Duration::from_secs(2)),
        Some(true)
    );

    let unsupported = root.join("pw-old");
    write_exec_script(
        &unsupported,
        "#!/bin/sh\nprintf '  --format=VALUE   Sample format\\n'\n",
    );
    assert_eq!(
        probe_help_supports_raw(&unsupported, Duration::from_secs(2)),
        Some(false)
    );

    let failing = root.join("pw-fail");
    write_exec_script(&failing, "#!/bin/sh\nprintf '  --raw\\n'\nexit 1\n");
    assert_eq!(
        probe_help_supports_raw(&failing, Duration::from_secs(2)),
        Some(false)
    );

    let noisy = root.join("pw-noisy");
    write_exec_script(
        &noisy,
        "#!/bin/sh\ndd if=/dev/zero bs=1024 count=80 2>/dev/null | tr '\\0' 'x'\nprintf '\\n--raw\\n'\n",
    );
    assert_eq!(
        probe_help_supports_raw(&noisy, Duration::from_secs(2)),
        Some(false)
    );

    let hanging = root.join("pw-hang");
    write_exec_script(&hanging, "#!/bin/sh\nexec sleep 15\n");
    let started = Instant::now();
    assert_eq!(
        probe_help_supports_raw(&hanging, Duration::from_millis(80)),
        None
    );
    assert!(started.elapsed() < Duration::from_secs(2));

    let hang_after_eof = root.join("pw-hang-eof");
    write_exec_script(
        &hang_after_eof,
        "#!/bin/sh\nprintf '  --raw\\n'\nexec 1>/dev/null\nexec sleep 15\n",
    );
    assert_eq!(
        probe_help_supports_raw(&hang_after_eof, Duration::from_millis(80)),
        None
    );

    assert_eq!(
        probe_help_supports_raw(Path::new("relative/pw-record"), Duration::from_millis(50)),
        None
    );
    assert_eq!(
        probe_help_supports_raw(
            Path::new("/nonexistent-wings-pw-record"),
            Duration::from_millis(50)
        ),
        None
    );

    // Transient `None` results return `false` without poisoning the cache; `Some` is cached.
    let cache = Mutex::new(None);
    assert!(!cached_pw_record_supports_raw_in(&cache, &hanging, |p| {
        probe_help_supports_raw(p, Duration::from_millis(50))
    }));
    assert!(cache.lock().unwrap().is_none());

    let mut calls = 0;
    assert!(!cached_pw_record_supports_raw_in(
        &cache,
        &supported,
        |_| {
            calls += 1;
            None
        }
    ));
    assert_eq!(calls, 1);
    assert!(cache.lock().unwrap().is_none());

    assert!(cached_pw_record_supports_raw_in(&cache, &supported, |_| {
        calls += 1;
        Some(true)
    }));
    assert_eq!(calls, 2);
    assert!(cache.lock().unwrap().is_some());

    assert!(cached_pw_record_supports_raw_in(&cache, &supported, |_| {
        calls += 1;
        Some(false)
    }));
    assert_eq!(calls, 2);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn build_args_and_command_validate_paths_and_emit_expected_argv() {
    assert_eq!(
        build_args(CaptureTool::PwRecord, VOICE_SAMPLE_RATE_HZ, VOICE_CHANNELS),
        ["--raw", "--format=s16", "--rate=16000", "--channels=1", "-"]
    );
    assert_eq!(
        build_args(CaptureTool::Parec, VOICE_SAMPLE_RATE_HZ, VOICE_CHANNELS),
        ["--raw", "--format=s16le", "--rate=16000", "--channels=1"]
    );
    assert_eq!(
        build_args(CaptureTool::Arecord, VOICE_SAMPLE_RATE_HZ, VOICE_CHANNELS),
        ["-q", "-t", "raw", "-f", "S16_LE", "-r", "16000", "-c", "1"]
    );

    for bad in ["", ".", "pw-record", "rel/pw-record", "-v", "/usr/bin/a\0b"] {
        assert!(
            build_command(
                CaptureTool::PwRecord,
                Path::new(bad),
                VOICE_SAMPLE_RATE_HZ,
                VOICE_CHANNELS,
            )
            .is_none(),
            "{bad:?}"
        );
    }

    let cmd = build_command(
        CaptureTool::Parec,
        Path::new("/usr/bin/parec"),
        VOICE_SAMPLE_RATE_HZ,
        VOICE_CHANNELS,
    )
    .unwrap();
    assert_eq!(cmd.get_program(), "/usr/bin/parec");
    assert_eq!(
        cmd.get_args().collect::<Vec<_>>(),
        ["--raw", "--format=s16le", "--rate=16000", "--channels=1"]
    );
}

#[test]
fn decode_s16le_chunk_handles_odd_boundaries_and_cap() {
    let mut out = Vec::new();
    let mut carry = None;

    assert!(!decode_s16le_chunk(&[], &mut carry, &mut out, 8));
    assert!(out.is_empty() && carry.is_none());

    // Split [1, -1, i16::MIN, i16::MAX] across odd byte boundaries.
    let mut raw = Vec::new();
    for sample in [1i16, -1, i16::MIN, i16::MAX] {
        raw.extend_from_slice(&sample.to_le_bytes());
    }
    assert!(!decode_s16le_chunk(&raw[..1], &mut carry, &mut out, 8));
    assert_eq!(carry, Some(raw[0]));
    assert!(!decode_s16le_chunk(&[], &mut carry, &mut out, 8));
    assert_eq!(carry, Some(raw[0]));
    assert!(!decode_s16le_chunk(&raw[1..4], &mut carry, &mut out, 8));
    assert_eq!(out, [1, -1]);
    assert!(carry.is_none());
    assert!(!decode_s16le_chunk(&raw[4..7], &mut carry, &mut out, 8));
    assert_eq!(out, [1, -1, i16::MIN]);
    assert_eq!(carry, Some(raw[6]));
    assert!(!decode_s16le_chunk(&raw[7..], &mut carry, &mut out, 8));
    assert_eq!(out, [1, -1, i16::MIN, i16::MAX]);
    assert!(carry.is_none());

    // Cap while completing a carried byte and discard excess bytes.
    let mut capped = Vec::new();
    let mut cap_carry = None;
    assert!(!decode_s16le_chunk(
        &[0x34, 0x12, 0x78],
        &mut cap_carry,
        &mut capped,
        2
    ));
    assert!(decode_s16le_chunk(
        &[0x56, 0x99, 0x99],
        &mut cap_carry,
        &mut capped,
        2
    ));
    assert_eq!(capped, [0x1234, 0x5678]);
    assert!(cap_carry.is_none());
    assert!(decode_s16le_chunk(
        &[0x01, 0x02],
        &mut cap_carry,
        &mut capped,
        2
    ));
    assert_eq!(capped.len(), 2);

    // Trailing orphan byte stays carried without fabricating a sample.
    let mut orphan = Vec::new();
    let mut orphan_carry = None;
    assert!(!decode_s16le_chunk(
        &[0x05, 0x00, 0xaa],
        &mut orphan_carry,
        &mut orphan,
        4
    ));
    assert_eq!(orphan, [5]);
    assert_eq!(orphan_carry, Some(0xaa));
}

#[test]
fn spawn_recorder_streams_caps_reports_error_and_reaps() {
    let missing = spawn_recorder(
        Command::new("/nonexistent-wings-audio-in-helper"),
        MAX_SAMPLES,
    );
    assert_eq!(missing.err(), Some(AudioInError::Unavailable));

    // Stream exact PCM samples across exit and verify stop returns them and reaps child.
    let rec = spawn_recorder(
        sh_command(r"printf '\001\000\377\377\000\200\377\177'"),
        MAX_SAMPLES,
    )
    .unwrap();
    let child_slot = Arc::clone(&rec.child);
    wait_for_reader(&rec);
    assert_eq!(rec.stop(), Ok(vec![1, -1, i16::MIN, i16::MAX]));
    assert!(child_slot.lock().unwrap().is_none());

    // Cap output at `max_samples` and terminate/reap the child automatically.
    let capped = spawn_recorder(
        sh_command(r"printf '\001\000\002\000\003\000\004\000'; exec sleep 30"),
        2,
    )
    .unwrap();
    let capped_slot = Arc::clone(&capped.child);
    wait_for_reader(&capped);
    assert_eq!(capped.stop(), Ok(vec![1, 2]));
    assert!(capped_slot.lock().unwrap().is_none());

    // Cancel and Drop terminate and reap a long-running capture child without zombies.
    let to_cancel = spawn_recorder(sh_command("exec sleep 30"), MAX_SAMPLES).unwrap();
    let cancel_slot = Arc::clone(&to_cancel.child);
    to_cancel.cancel();
    assert!(cancel_slot.lock().unwrap().is_none());

    let to_drop = spawn_recorder(sh_command("exec sleep 30"), MAX_SAMPLES).unwrap();
    let drop_slot = Arc::clone(&to_drop.child);
    drop(to_drop);
    assert!(drop_slot.lock().unwrap().is_none());

    // Early non-zero exit with zero samples returns a typed backend error.
    let failing = spawn_recorder(sh_command("exit 7"), MAX_SAMPLES).unwrap();
    wait_for_exit(&failing);
    assert_eq!(failing.stop(), Err(AudioInError::Backend(7)));
}

#[test]
fn stop_sends_sigterm_to_flush_and_escalates_when_ignored() {
    let root = std::env::temp_dir().join(format!("wings-ai-term-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&root).unwrap();

    // Graceful SIGTERM lets the child flush trailing samples and exit 0 before SIGKILL.
    let ready = root.join("ready-flush");
    let mut cmd = Command::new("/bin/sh");
    cmd.args([
        "-c",
        r#"trap 'kill "$p" 2>/dev/null; printf "\003\000\004\000"; exit 0' TERM
sleep 30 >/dev/null &
p=$!
: > "$1"
wait "$p""#,
        "sh",
    ])
    .arg(&ready);
    let rec = spawn_recorder(cmd, MAX_SAMPLES).unwrap();
    let child_slot = Arc::clone(&rec.child);
    wait_for_file(&ready);
    assert_eq!(rec.stop(), Ok(vec![3, 4]));
    assert!(child_slot.lock().unwrap().is_none());

    // Default SIGTERM termination with no output returns Ok(vec![]), not Err(Unavailable).
    let quiet = spawn_recorder(sh_command("exec sleep 30"), MAX_SAMPLES).unwrap();
    assert_eq!(quiet.stop(), Ok(Vec::new()));

    // Ignoring SIGTERM escalates to SIGKILL after the grace window and reaps cleanly.
    let ready_ign = root.join("ready-ignore");
    let mut ign_cmd = Command::new("/bin/sh");
    ign_cmd
        .args(["-c", r#"trap '' TERM; : > "$1"; exec sleep 30"#, "sh"])
        .arg(&ready_ign);
    let ignoring = spawn_recorder(ign_cmd, MAX_SAMPLES).unwrap();
    let ign_slot = Arc::clone(&ignoring.child);
    wait_for_file(&ready_ign);
    let started = Instant::now();
    assert_eq!(ignoring.stop(), Ok(Vec::new()));
    assert!(started.elapsed() < Duration::from_secs(2));
    assert!(ign_slot.lock().unwrap().is_none());

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn terminate_and_reap_preserves_exit_code_on_zombie_race() {
    let path = std::env::var_os("PATH");
    let kill_bin = find_kill_binary(path.as_deref());
    assert!(kill_bin.is_some());

    for (graceful, expected_code) in [(false, 7), (true, 9)] {
        let root =
            std::env::temp_dir().join(format!("wings-ai-race-{graceful}-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let ready = root.join("ready");
        let go = root.join("go");
        let mut cmd = Command::new("/bin/sh");
        cmd.args([
            "-c",
            r#": > "$1"; while [ ! -e "$2" ]; do sleep 0.01; done; exit "$3""#,
            "sh",
        ])
        .arg(&ready)
        .arg(&go)
        .arg(expected_code.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
        let proc = cmd.spawn().unwrap();
        let pid = proc.id();
        wait_for_file(&ready);

        let child = Mutex::new(Some(proc));
        let early_exit = Mutex::new(None);
        terminate_and_reap_with(
            &child,
            &early_exit,
            graceful,
            kill_bin.as_deref(),
            SIGTERM_GRACE,
            || {
                fs::write(&go, b"").unwrap();
                wait_for_zombie(pid);
            },
        );
        assert!(child.lock().unwrap().is_none());
        let recorded = *early_exit.lock().unwrap();
        assert_eq!(recorded.and_then(|s| s.code()), Some(expected_code));

        let _ = fs::remove_dir_all(&root);
    }
}

#[test]
fn stop_cancel_and_drop_do_not_hang_when_grandchild_holds_stdout() {
    let root = std::env::temp_dir().join(format!("wings-ai-gc-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&root).unwrap();

    let spawn_with_grandchild = |tag: &str, emit_samples: bool| -> (Recorder, PathBuf) {
        let pid_file = root.join(format!("{tag}.pid"));
        let tmp_file = root.join(format!("{tag}.tmp"));
        let script = if emit_samples {
            r#"sleep 15 &
printf '%s\n' "$!" > "$1"
mv "$1" "$2"
printf '\005\000\006\000'
exec sleep 15"#
        } else {
            r#"sleep 15 &
printf '%s\n' "$!" > "$1"
mv "$1" "$2"
exec sleep 15"#
        };
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", script, "sh"]).arg(&tmp_file).arg(&pid_file);
        (spawn_recorder(cmd, MAX_SAMPLES).unwrap(), pid_file)
    };

    let read_pid = |pid_file: &Path| -> u32 {
        wait_for_file(pid_file);
        fs::read_to_string(pid_file)
            .unwrap()
            .trim()
            .parse::<u32>()
            .unwrap()
    };

    let (rec_stop, stop_pid_file) = spawn_with_grandchild("stop", true);
    let stop_pid = read_pid(&stop_pid_file);
    for _ in 0..2_000 {
        if rec_stop.samples.lock().unwrap().len() == 2 {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let started = Instant::now();
    let res = rec_stop.stop();
    let elapsed = started.elapsed();
    kill_pid_if_alive(stop_pid);
    assert_eq!(res, Ok(vec![5, 6]));
    assert!(elapsed < Duration::from_secs(2), "stop took {elapsed:?}");

    let (rec_cancel, cancel_pid_file) = spawn_with_grandchild("cancel", false);
    let cancel_pid = read_pid(&cancel_pid_file);
    let started = Instant::now();
    rec_cancel.cancel();
    let elapsed = started.elapsed();
    kill_pid_if_alive(cancel_pid);
    assert!(elapsed < Duration::from_secs(2), "cancel took {elapsed:?}");

    let (rec_drop, drop_pid_file) = spawn_with_grandchild("drop", false);
    let drop_pid = read_pid(&drop_pid_file);
    let started = Instant::now();
    drop(rec_drop);
    let elapsed = started.elapsed();
    kill_pid_if_alive(drop_pid);
    assert!(elapsed < Duration::from_secs(2), "drop took {elapsed:?}");

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn timeout_during_stop_preserves_samples_and_cancel_frees_capacity() {
    // `join_reader` must leave `discard` unset on timeout so `stop()` can take buffered samples
    // before signaling a waking detached reader to discard.
    let samples = Arc::new(Mutex::new(vec![11i16, 22, 33]));
    let discard = Arc::new(AtomicBool::new(false));
    let (done_tx, done_rx) = mpsc::sync_channel::<()>(1);
    let (release_tx, release_rx) = mpsc::sync_channel::<()>(1);
    let mut rec = Recorder {
        child: Arc::new(Mutex::new(None)),
        early_exit: Arc::new(Mutex::new(None)),
        samples: Arc::clone(&samples),
        discard: Arc::clone(&discard),
        capped: Arc::new(AtomicBool::new(false)),
        done_rx: Some(done_rx),
        reader: Some(std::thread::spawn(move || {
            let _keep_tx = done_tx;
            let _ = release_rx.recv();
        })),
    };
    assert!(!rec.join_reader(Duration::ZERO));
    assert!(!discard.load(Ordering::Acquire));
    assert_eq!(*samples.lock().unwrap(), [11, 22, 33]);
    let _ = release_tx.send(());

    // Simulate a reader that immediately wipes `samples` the instant `discard` flips to `true`.
    let race_samples = Arc::new(Mutex::new(vec![11i16, 22, 33]));
    let race_discard = Arc::new(AtomicBool::new(false));
    let (done_tx, done_rx) = mpsc::sync_channel::<()>(1);
    let (wiped_tx, wiped_rx) = mpsc::sync_channel::<()>(1);
    let r_samples = Arc::clone(&race_samples);
    let r_discard = Arc::clone(&race_discard);
    let race_rec = Recorder {
        child: Arc::new(Mutex::new(None)),
        early_exit: Arc::new(Mutex::new(None)),
        samples: Arc::clone(&race_samples),
        discard: Arc::clone(&race_discard),
        capped: Arc::new(AtomicBool::new(false)),
        done_rx: Some(done_rx),
        reader: Some(std::thread::spawn(move || {
            let _keep_tx = done_tx;
            while !r_discard.load(Ordering::Acquire) {
                std::thread::yield_now();
            }
            r_samples.lock().unwrap().clear();
            let _ = wiped_tx.send(());
        })),
    };
    assert_eq!(race_rec.stop(), Ok(vec![11, 22, 33]));
    assert!(race_discard.load(Ordering::Acquire));
    assert_eq!(wiped_rx.recv_timeout(Duration::from_secs(2)), Ok(()));
    assert!(race_samples.lock().unwrap().is_empty());

    // Canceling a timed-out reader releases the sample buffer's backing allocation immediately.
    let mut big = Vec::with_capacity(4096);
    big.extend_from_slice(&[1, 2, 3]);
    let cancel_samples = Arc::new(Mutex::new(big));
    let cancel_discard = Arc::new(AtomicBool::new(false));
    let (done_tx, done_rx) = mpsc::sync_channel::<()>(1);
    let (release_tx, release_rx) = mpsc::sync_channel::<()>(1);
    let cancel_rec = Recorder {
        child: Arc::new(Mutex::new(None)),
        early_exit: Arc::new(Mutex::new(None)),
        samples: Arc::clone(&cancel_samples),
        discard: Arc::clone(&cancel_discard),
        capped: Arc::new(AtomicBool::new(false)),
        done_rx: Some(done_rx),
        reader: Some(std::thread::spawn(move || {
            let _keep_tx = done_tx;
            let _ = release_rx.recv();
        })),
    };
    cancel_rec.cancel();
    assert_eq!(cancel_samples.lock().unwrap().capacity(), 0);
    let _ = release_tx.send(());
}
