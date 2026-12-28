//! Client-side wake-word microphone streaming (`wake.feed`).
//!
//! Reads 16 kHz mono 1280-sample (80 ms) PCM frames from [`VoiceStream`] on a dedicated worker
//! thread, gates idle rooms with a 1 s pre-roll and 2 s tail, enforces deaf-mic / stall / feed
//! failure watchdogs, and pipelines `wake.feed` RPCs through the listener's home socket.
//!
//! Tasks are owned at `App` scope inside [`WakeFeedState`] and fenced with a monotonic generation
//! token so pausing for dictation, receiving `wake.detected`, stopping wake, disconnecting, or
//! closing the last workspace window cleanly cancels the tasks and drops [`VoiceStream`] off the
//! UI thread.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant};

use gpui::{App, BorrowAppContext, Global, Task, WindowId};
use wings_platform::audio_in::{
    AudioInError, VOICE_STREAM_CHANNEL_CAPACITY, VoiceRecorder, VoiceStream, real_audio_in_denied,
};
use wings_protocol::core::wake::wake_word::{WAKE_SAMPLE_RATE, WakeFeedResult};

use crate::globals::ProtocolClientGlobal as Pcg;
use crate::workspace::WingsWorkspace;

#[path = "wake_feed_gate.rs"]
mod gate;
pub(crate) use gate::*;

const STREAM_POLL_INTERVAL: Duration = Duration::from_millis(20);
const DICTATION_POLL_INTERVAL: Duration = Duration::from_millis(200);

pub(crate) type FrameItem = Result<Vec<i16>, AudioInError>;
type OpenReply = async_channel::Receiver<Result<CaptureStream, AudioInError>>;

#[cfg(test)]
pub(crate) type TestOpenerFn = Arc<dyn Fn() -> OpenReply + Send + Sync>;

/// Handle to an opened microphone frame stream.
///
/// Dropping this handle closes the async channel and sets its stop flag so the underlying worker
/// thread stops and drops [`VoiceStream`] without blocking the UI thread.
pub(crate) struct CaptureStream {
    rx: async_channel::Receiver<FrameItem>,
    stop: Arc<AtomicBool>,
    #[cfg(test)]
    on_drop: Option<Box<dyn FnOnce() + Send>>,
}

impl CaptureStream {
    fn new(rx: async_channel::Receiver<FrameItem>, stop: Arc<AtomicBool>) -> Self {
        Self {
            rx,
            stop,
            #[cfg(test)]
            on_drop: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_drop_hook(
        rx: async_channel::Receiver<FrameItem>,
        stop: Arc<AtomicBool>,
        on_drop: impl FnOnce() + Send + 'static,
    ) -> Self {
        Self {
            rx,
            stop,
            on_drop: Some(Box::new(on_drop)),
        }
    }
}

impl Drop for CaptureStream {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.rx.close();
        #[cfg(test)]
        if let Some(hook) = self.on_drop.take() {
            hook();
        }
    }
}

#[derive(Clone, Default)]
enum FeedOpener {
    #[default]
    Real,
    #[cfg(test)]
    Test(TestOpenerFn),
}

impl FeedOpener {
    fn open(&self) -> OpenReply {
        match self {
            Self::Real => open_real_stream(),
            #[cfg(test)]
            Self::Test(f) => f(),
        }
    }
}

fn open_real_stream() -> OpenReply {
    let (ready_tx, ready_rx) = async_channel::bounded(1);
    if real_audio_in_denied() {
        let _ = ready_tx.try_send(Err(AudioInError::Denied));
        return ready_rx;
    }
    if !VoiceRecorder::is_supported() {
        let _ = ready_tx.try_send(Err(AudioInError::Unsupported));
        return ready_rx;
    }
    let worker_tx = ready_tx.clone();
    let spawned = std::thread::Builder::new()
        .name("wings-wake-feed".into())
        .spawn(move || {
            let stream = match VoiceRecorder::start_stream() {
                Ok(stream) => stream,
                Err(err) => {
                    let _ = worker_tx.try_send(Err(err));
                    return;
                }
            };
            let (frame_tx, frame_rx) = async_channel::bounded(VOICE_STREAM_CHANNEL_CAPACITY);
            let stop = Arc::new(AtomicBool::new(false));
            let handle = CaptureStream::new(frame_rx, Arc::clone(&stop));
            if worker_tx.try_send(Ok(handle)).is_err() {
                stream.stop();
                return;
            }
            pump_voice_stream(stream, frame_tx, &stop);
        });
    if spawned.is_err() {
        let _ = ready_tx.try_send(Err(AudioInError::Unavailable));
    }
    ready_rx
}

fn pump_voice_stream(
    stream: VoiceStream,
    frame_tx: async_channel::Sender<FrameItem>,
    stop: &AtomicBool,
) {
    while !stop.load(Ordering::Acquire) && !frame_tx.is_closed() {
        match stream.recv_timeout(STREAM_POLL_INTERVAL) {
            Ok(item) => {
                let is_err = item.is_err();
                match frame_tx.try_send(item) {
                    Ok(()) | Err(async_channel::TrySendError::Full(_)) => {}
                    Err(async_channel::TrySendError::Closed(_)) => break,
                }
                if is_err {
                    break;
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    stream.stop();
}

struct ActiveFeed {
    generation: u64,
    gate: WakeFeedGate,
    last_frame_at: Instant,
    stream: Option<CaptureStream>,
    reader_task: Option<Task<()>>,
    stall_task: Option<Task<()>>,
}

impl Drop for ActiveFeed {
    fn drop(&mut self) {
        drop(self.stream.take());
        drop(self.reader_task.take());
        drop(self.stall_task.take());
    }
}

#[derive(Default)]
struct WakeFeedState {
    generation: u64,
    hooks_installed: bool,
    opener: FeedOpener,
    active: Option<ActiveFeed>,
    open_task: Option<Task<()>>,
    dictation_poll: Option<Task<()>>,
}

impl Global for WakeFeedState {}

impl WakeFeedState {
    fn reset_inner(&mut self) -> u64 {
        self.generation = self.generation.wrapping_add(1);
        self.active = None;
        self.open_task = None;
        self.dictation_poll = None;
        self.generation
    }
}

impl Drop for WakeFeedState {
    fn drop(&mut self) {
        let _ = self.reset_inner();
    }
}

fn has_workspace_window(cx: &App, excluding: Option<WindowId>) -> bool {
    cx.windows()
        .into_iter()
        .any(|w| excluding != Some(w.window_id()) && w.downcast::<WingsWorkspace>().is_some())
}

fn ensure_lifecycle_hooks(cx: &mut App) {
    let need = cx.update_default_global::<WakeFeedState, _>(|s, _| {
        let need = !s.hooks_installed;
        s.hooks_installed = true;
        need
    });
    if !need {
        return;
    }
    cx.on_app_quit(|cx| {
        stop(cx);
        async {}
    })
    .detach();
    cx.on_window_closed(|cx, closed_id| {
        if !has_workspace_window(cx, Some(closed_id)) {
            crate::wake_glue::on_all_windows_closed(cx);
        } else {
            sync_dictation(false, cx);
        }
    })
    .detach();
}

/// Checks whether client microphone capture is allowed and supported.
pub(crate) fn preflight(cx: &App) -> Preflight {
    #[cfg(test)]
    if cx
        .try_global::<WakeFeedState>()
        .is_some_and(|s| matches!(s.opener, FeedOpener::Test(_)))
    {
        return Preflight::Ok;
    }
    #[cfg(not(test))]
    let _ = cx;
    if real_audio_in_denied() {
        Preflight::Denied
    } else if !VoiceRecorder::is_supported() {
        Preflight::Unsupported
    } else {
        Preflight::Ok
    }
}

/// Checks whether client microphone capture is allowed, supported, and matches 16 kHz.
pub(crate) fn preflight_message(
    sample_rate: Option<u32>,
    denied_msg: &str,
    cx: &App,
) -> Option<String> {
    if let Some(rate) = sample_rate
        && rate != WAKE_SAMPLE_RATE
    {
        return Some(format!(
            "Unsupported wake word sample rate ({rate} Hz; expected {WAKE_SAMPLE_RATE} Hz)"
        ));
    }
    match preflight(cx) {
        Preflight::Ok => None,
        Preflight::Denied => Some(denied_msg.to_owned()),
        Preflight::Unsupported => Some(audio_error_text(AudioInError::Unsupported)),
    }
}

/// Starts opening a microphone capture stream off the UI thread.
pub(crate) fn begin_open_stream(cx: &App) -> OpenReply {
    cx.try_global::<WakeFeedState>()
        .map_or_else(open_real_stream, |s| s.opener.open())
}

/// Attaches a stream opened during `arm`, honoring pause or active dictation in any window.
pub(crate) fn attach_after_arm(stream: Option<CaptureStream>, paused: bool, cx: &mut App) {
    if paused {
        drop(stream);
        stop(cx);
    } else if crate::voice_ctrl::active_dictation_count(cx) > 0 {
        drop(stream);
        wait_for_dictation_end(cx);
    } else if let Some(stream) = stream {
        start_with_stream(stream, cx);
    } else {
        ensure_running(cx);
    }
}

/// Returns handles for all open non-fixture workspace windows.
pub(crate) fn live_workspace_windows(cx: &App) -> Vec<gpui::WindowHandle<WingsWorkspace>> {
    cx.windows()
        .into_iter()
        .filter_map(|w| w.downcast::<WingsWorkspace>())
        .filter(|h| h.read(cx).is_ok_and(WingsWorkspace::is_live_mode))
        .collect()
}

/// Runs `on_project` on every open non-fixture workspace window except `skip_entity`.
pub(crate) fn project_live_windows(
    skip_entity: Option<gpui::EntityId>,
    on_project: fn(&mut WingsWorkspace, &mut gpui::Context<WingsWorkspace>),
    cx: &mut App,
) {
    for h in live_workspace_windows(cx) {
        if skip_entity.is_some_and(|id| h.entity(cx).is_ok_and(|e| e.entity_id() == id)) {
            continue;
        }
        let _ = h.update(cx, |ws, _, cx| on_project(ws, cx));
    }
}

/// Projects `origin` (warning there when `message` is set) and refreshes other live windows,
/// falling back to [`broadcast_fault`] when `origin` closed and a warning must be shown.
pub(crate) fn notify_stop_outcome(
    origin: &gpui::WeakEntity<WingsWorkspace>,
    message: Option<&str>,
    on_project: fn(&mut WingsWorkspace, &mut gpui::Context<WingsWorkspace>),
    on_warn: fn(&mut WingsWorkspace, &str, &mut gpui::Context<WingsWorkspace>),
    cx: &mut gpui::AsyncApp,
) {
    let shown = origin
        .update(cx, |ws, cx| {
            on_project(ws, cx);
            if let Some(msg) = message {
                on_warn(ws, msg, cx);
            }
        })
        .is_ok();
    cx.update(|cx| {
        if !shown && let Some(msg) = message {
            broadcast_fault(msg.to_owned(), on_project, on_warn, cx);
        } else {
            project_live_windows(Some(origin.entity_id()), on_project, cx);
        }
    });
}

/// Formats a user-facing warning for a failed `wake.stop` RPC.
pub(crate) fn format_stop_error(err: &str) -> String {
    if err.trim().is_empty() {
        "Wake word turned off locally; could not confirm stop with the server".to_owned()
    } else {
        format!("Wake word turned off locally; stop failed: {err}")
    }
}

/// Invokes `f` on open non-fixture workspace windows until one returns `true`.
pub(crate) fn run_on_first_live_window(
    f: impl Fn(&mut WingsWorkspace, &mut gpui::Context<WingsWorkspace>) -> bool,
    cx: &mut App,
) {
    for h in live_workspace_windows(cx) {
        if h.update(cx, |ws, _, cx| f(ws, cx)).unwrap_or(false) {
            return;
        }
    }
}

/// Refreshes `origin` and surviving live windows after `wake.resume`, or calls `on_rearm`
/// on `origin` (falling back to the first surviving live window when `origin` closed).
pub(crate) fn finish_resume_ui(
    origin: &gpui::WeakEntity<WingsWorkspace>,
    resumed: bool,
    on_project: fn(&mut WingsWorkspace, &mut gpui::Context<WingsWorkspace>),
    on_rearm: fn(&mut WingsWorkspace, &mut gpui::Context<WingsWorkspace>, bool) -> bool,
    cx: &mut gpui::AsyncApp,
) {
    if resumed {
        let _ = origin.update(cx, on_project);
        cx.update(|cx| project_live_windows(Some(origin.entity_id()), on_project, cx));
    } else if origin.update(cx, |ws, cx| on_rearm(ws, cx, true)).is_err() {
        cx.update(|cx| run_on_first_live_window(|ws, cx| on_rearm(ws, cx, false), cx));
    }
}

/// Defers projection to every open workspace window and invokes `on_warn` once on the active one.
pub(crate) fn broadcast_fault(
    message: String,
    on_project: fn(&mut WingsWorkspace, &mut gpui::Context<WingsWorkspace>),
    on_warn: fn(&mut WingsWorkspace, &str, &mut gpui::Context<WingsWorkspace>),
    cx: &mut App,
) {
    cx.defer(move |cx| {
        let active_id = cx.active_window().map(|w| w.window_id());
        let handles: Vec<_> = cx
            .windows()
            .into_iter()
            .filter_map(|w| w.downcast::<WingsWorkspace>())
            .collect();
        let mut warned = false;
        for h in &handles {
            let hit = active_id == Some(h.window_id());
            let _ = h.update(cx, |ws, _, cx| {
                on_project(ws, cx);
                if hit {
                    on_warn(ws, &message, cx);
                    warned = true;
                }
            });
        }
        if !warned && let Some(h) = handles.first() {
            let _ = h.update(cx, |ws, _, cx| on_warn(ws, &message, cx));
        }
    });
}

/// Stops any active capture stream, pending open, or dictation-wait poll immediately.
pub(crate) fn stop(cx: &mut App) {
    if cx.has_global::<WakeFeedState>() {
        cx.update_global::<WakeFeedState, _>(|s, _| {
            let _ = s.reset_inner();
        });
    }
}

/// Starts pumping `stream` into `wake.feed` under a fresh monotonic generation token.
pub(crate) fn start_with_stream(stream: CaptureStream, cx: &mut App) {
    ensure_lifecycle_hooks(cx);
    if !has_workspace_window(cx, None) {
        drop(stream);
        crate::wake_glue::on_all_windows_closed(cx);
        return;
    }
    if crate::voice_ctrl::active_dictation_count(cx) > 0 {
        drop(stream);
        wait_for_dictation_end(cx);
        return;
    }
    if !cx
        .try_global::<Pcg>()
        .is_some_and(|g| g.0.wake_listener_online())
    {
        drop(stream);
        stop(cx);
        return;
    }
    let rx = stream.rx.clone();
    let now = cx.background_executor().now();
    let gen_id = cx.update_default_global::<WakeFeedState, _>(|s, _| {
        let gen_id = s.reset_inner();
        s.active = Some(ActiveFeed {
            generation: gen_id,
            gate: WakeFeedGate::default(),
            last_frame_at: now,
            stream: Some(stream),
            reader_task: None,
            stall_task: None,
        });
        gen_id
    });
    let reader_task = cx.spawn(async move |cx| {
        loop {
            let first = match rx.recv().await {
                Ok(item) => item,
                Err(_) => {
                    cx.update(|cx| handle_fault_at(gen_id, FeedFault::StreamClosed, None, cx));
                    return;
                }
            };
            let mut items = vec![first];
            while items.len() < VOICE_STREAM_CHANNEL_CAPACITY {
                match rx.try_recv() {
                    Ok(item) => items.push(item),
                    Err(_) => break,
                }
            }
            if !cx.update(|cx| on_stream_items(gen_id, items, cx)) {
                return;
            }
        }
    });
    let stall_task = cx.spawn(async move |cx| {
        loop {
            let delay = cx.update(|cx| {
                let state = cx.try_global::<WakeFeedState>()?;
                let active = state.active.as_ref().filter(|a| a.generation == gen_id)?;
                let now = cx.background_executor().now();
                let deadline = active.last_frame_at + STALL_TIMEOUT;
                Some(deadline.saturating_duration_since(now))
            });
            match delay {
                None => return,
                Some(d) if d.is_zero() => {
                    cx.update(|cx| handle_fault_at(gen_id, FeedFault::Stall, None, cx));
                    return;
                }
                Some(d) => cx.background_executor().timer(d).await,
            }
        }
    });
    cx.update_global::<WakeFeedState, _>(|s, _| {
        if let Some(active) = s.active.as_mut().filter(|a| a.generation == gen_id) {
            active.reader_task = Some(reader_task);
            active.stall_task = Some(stall_task);
        }
    });
}

/// Resumes client capture if no window is dictating, or waits until dictation ends.
pub(crate) fn resume_or_wait(cx: &mut App) {
    if crate::voice_ctrl::active_dictation_count(cx) > 0 {
        wait_for_dictation_end(cx);
    } else {
        ensure_running(cx);
    }
}

/// Opens a fresh capture stream when client capture is desired and not already active/opening.
pub(crate) fn ensure_running(cx: &mut App) {
    ensure_lifecycle_hooks(cx);
    if !has_workspace_window(cx, None) {
        crate::wake_glue::on_all_windows_closed(cx);
        return;
    }
    if crate::voice_ctrl::active_dictation_count(cx) > 0 {
        wait_for_dictation_end(cx);
        return;
    }
    if !crate::wake_glue::wants_client_feed(cx) {
        stop(cx);
        return;
    }
    let already_going = cx
        .try_global::<WakeFeedState>()
        .is_some_and(|s| s.active.is_some() || s.open_task.is_some());
    if already_going {
        return;
    }
    let (gen_id, opener) = cx.update_default_global::<WakeFeedState, _>(|s, _| {
        let gen_id = s.reset_inner();
        (gen_id, s.opener.clone())
    });
    let rx = opener.open();
    let open_task = cx.spawn(async move |cx| {
        let out = rx.recv().await.unwrap_or(Err(AudioInError::Unavailable));
        cx.update(|cx| {
            let current = cx
                .try_global::<WakeFeedState>()
                .is_some_and(|s| s.generation == gen_id && s.active.is_none());
            if !current {
                return;
            }
            cx.update_global::<WakeFeedState, _>(|s, _| s.open_task = None);
            match out {
                Ok(stream) => {
                    if crate::wake_glue::wants_client_feed(cx) {
                        start_with_stream(stream, cx);
                    }
                }
                Err(err) => handle_fault_at(gen_id, FeedFault::Audio(err), None, cx),
            }
        });
    });
    cx.update_global::<WakeFeedState, _>(|s, _| {
        if s.generation == gen_id {
            s.open_task = Some(open_task);
        }
    });
}

/// Drops any open capture stream while another window is dictating and polls until dictation ends.
pub(crate) fn wait_for_dictation_end(cx: &mut App) {
    ensure_lifecycle_hooks(cx);
    let already = cx
        .try_global::<WakeFeedState>()
        .is_some_and(|s| s.active.is_none() && s.open_task.is_none() && s.dictation_poll.is_some());
    if already {
        return;
    }
    let gen_id = cx.update_default_global::<WakeFeedState, _>(|s, _| s.reset_inner());
    let poll_task = cx.spawn(async move |cx| {
        loop {
            cx.background_executor()
                .timer(DICTATION_POLL_INTERVAL)
                .await;
            let done = cx.update(|cx| {
                let current = cx
                    .try_global::<WakeFeedState>()
                    .is_some_and(|s| s.generation == gen_id && s.dictation_poll.is_some());
                if !current {
                    return true;
                }
                if !has_workspace_window(cx, None) {
                    crate::wake_glue::on_all_windows_closed(cx);
                    return true;
                }
                if !crate::wake_glue::wants_client_feed(cx) {
                    stop(cx);
                    return true;
                }
                if crate::voice_ctrl::active_dictation_count(cx) == 0 {
                    ensure_running(cx);
                    return true;
                }
                false
            });
            if done {
                return;
            }
        }
    });
    cx.update_global::<WakeFeedState, _>(|s, _| {
        if s.generation == gen_id {
            s.dictation_poll = Some(poll_task);
        }
    });
}

/// Reconciles active client capture against the global dictation count during sync or window close.
pub(crate) fn sync_dictation(local_busy: bool, cx: &mut App) {
    if !crate::wake_glue::wants_client_feed(cx) {
        return;
    }
    let dictating = local_busy || crate::voice_ctrl::active_dictation_count(cx) > 0;
    let Some((running, waiting)) = cx.try_global::<WakeFeedState>().map(|s| {
        (
            s.active.is_some() || s.open_task.is_some(),
            s.dictation_poll.is_some(),
        )
    }) else {
        return;
    };
    if dictating && running {
        wait_for_dictation_end(cx);
    } else if !dictating && waiting {
        ensure_running(cx);
    }
}

fn on_stream_items(gen_id: u64, items: Vec<FrameItem>, cx: &mut App) -> bool {
    let current = cx
        .try_global::<WakeFeedState>()
        .is_some_and(|s| s.active.as_ref().is_some_and(|a| a.generation == gen_id));
    if !current {
        return false;
    }
    if !has_workspace_window(cx, None) {
        crate::wake_glue::on_all_windows_closed(cx);
        return false;
    }
    if crate::voice_ctrl::active_dictation_count(cx) > 0 {
        wait_for_dictation_end(cx);
        return false;
    }
    if !crate::wake_glue::wants_client_feed(cx) {
        stop(cx);
        return false;
    }
    let now = cx.background_executor().now();
    let fault = cx.update_global::<WakeFeedState, _>(|s, _| {
        let Some(active) = s.active.as_mut().filter(|a| a.generation == gen_id) else {
            return Ok(());
        };
        for item in items {
            match item {
                Ok(frame) => {
                    active.last_frame_at = now;
                    active.gate.push_frame(frame)?;
                }
                Err(err) => return Err(FeedFault::Audio(err)),
            }
        }
        Ok(())
    });
    if let Err(fault) = fault {
        handle_fault_at(gen_id, fault, None, cx);
        return false;
    }
    drain_batches(gen_id, cx);
    cx.try_global::<WakeFeedState>()
        .is_some_and(|s| s.active.as_ref().is_some_and(|a| a.generation == gen_id))
}

fn drain_batches(gen_id: u64, cx: &mut App) {
    loop {
        if crate::voice_ctrl::active_dictation_count(cx) > 0 {
            wait_for_dictation_end(cx);
            return;
        }
        if !crate::wake_glue::wants_client_feed(cx) {
            stop(cx);
            return;
        }
        let batch = cx.update_global::<WakeFeedState, _>(|s, _| {
            s.active
                .as_mut()
                .filter(|a| a.generation == gen_id)
                .and_then(|a| a.gate.next_batch())
        });
        let Some(samples) = batch else {
            return;
        };
        let reply = cx.update_global::<Pcg, _>(|g, _| g.0.wake_feed(&samples));
        cx.spawn(async move |cx| {
            let res = reply.recv().await;
            cx.update(|cx| on_feed_reply(gen_id, res, cx));
        })
        .detach();
    }
}

fn on_feed_reply(gen_id: u64, res: Result<WakeFeedResult, String>, cx: &mut App) {
    let (fed, detail) = match res {
        Ok(reply) if reply.fed => (true, None),
        Ok(reply) => (false, reply.reason),
        Err(err) => (false, Some(err)),
    };
    if !cx.has_global::<WakeFeedState>() {
        return;
    }
    let outcome = cx.update_global::<WakeFeedState, _>(|s, _| {
        let active = s.active.as_mut().filter(|a| a.generation == gen_id)?;
        Some(active.gate.on_feed_result(fed))
    });
    match outcome {
        None => {}
        Some(Ok(())) => drain_batches(gen_id, cx),
        Some(Err(fault)) => handle_fault_at(gen_id, fault, detail.as_deref(), cx),
    }
}

fn handle_fault_at(gen_id: u64, fault: FeedFault, detail: Option<&str>, cx: &mut App) {
    let current = cx
        .try_global::<WakeFeedState>()
        .is_some_and(|s| s.generation == gen_id);
    if !current {
        return;
    }
    stop(cx);
    let msg = fault_message(fault, detail);
    crate::wake_glue::on_feed_fault(&msg, cx);
}

#[cfg(test)]
pub(crate) fn set_test_opener(cx: &mut App, opener: TestOpenerFn) {
    cx.update_default_global::<WakeFeedState, _>(|s, _| {
        let _ = s.reset_inner();
        s.opener = FeedOpener::Test(opener);
    });
}

#[cfg(test)]
pub(crate) fn is_streaming(cx: &App) -> bool {
    cx.try_global::<WakeFeedState>()
        .is_some_and(|s| s.active.is_some())
}

#[cfg(test)]
pub(crate) fn is_waiting_for_dictation(cx: &App) -> bool {
    cx.try_global::<WakeFeedState>()
        .is_some_and(|s| s.dictation_poll.is_some())
}

#[cfg(test)]
pub(crate) fn current_generation(cx: &App) -> u64 {
    cx.try_global::<WakeFeedState>().map_or(0, |s| s.generation)
}

#[cfg(test)]
#[path = "wake_feed_tests.rs"]
mod tests;
