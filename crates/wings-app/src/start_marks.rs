//! When each step of the start was reached, once per process.
//!
//! `desktop.log` gets one line with all of them, so a slow start on any computer names its step.
//! Only step names and times are kept.
//!
//! A step is reached when its data is there. That it was drawn is a step of its own: while the
//! display sleeps nothing is drawn, for hours even. Nothing may wait for either kind of mark.
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gpui::{App, Context, Window};
use wings_platform::app_log;
use wings_protocol::core::Phase;

use crate::globals::ProtocolClientGlobal;
use crate::workspace::WingsWorkspace;

/// The step that ends the start: the person can type into a connected chat.
pub const READY: &str = "ready to type";
/// So long after [`READY`] the frames that show it are still noted.
const LAST_FRAMES: Duration = Duration::from_secs(3);

struct Mark {
    step: &'static str,
    at: Instant,
    wall_ms: u128,
}

static MARKS: Mutex<Vec<Mark>> = Mutex::new(Vec::new());
/// The line is written, further steps do not count.
static CLOSED: AtomicBool = AtomicBool::new(false);

/// Notes that `step` was reached. Later calls for the same step change nothing.
pub fn mark(step: &'static str) {
    let at = Instant::now();
    let mut marks = MARKS.lock().unwrap_or_else(|e| e.into_inner());
    if CLOSED.load(Ordering::Relaxed) || marks.iter().any(|m| m.step == step) {
        return;
    }
    let wall_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    marks.push(Mark { step, at, wall_ms });
    super::perf_log::start_step(step, wall_ms);
    drop(marks);
    if step == READY {
        std::thread::spawn(|| {
            std::thread::sleep(LAST_FRAMES);
            write_line();
        });
    }
}

fn write_line() {
    CLOSED.store(true, Ordering::Relaxed);
    let line = line(&MARKS.lock().unwrap_or_else(|e| e.into_inner()));
    if !wings_protocol::credentials::os_keychain_denied()
        && let Some(dir) = app_log::log_dir()
    {
        let _ = app_log::append_line_in(&dir, &line);
    }
}

/// Steps so far, for the performance log that starts after the first of them.
pub(super) fn so_far() -> Vec<(&'static str, u128)> {
    let marks = MARKS.lock().unwrap_or_else(|e| e.into_inner());
    marks.iter().map(|m| (m.step, m.wall_ms)).collect()
}

fn pending() -> bool {
    !CLOSED.load(Ordering::Relaxed)
}

/// Whether the person can type into a connected chat, as far as the data goes.
pub(crate) fn ready(cx: &App) -> bool {
    let Some(client) = cx.try_global::<ProtocolClientGlobal>().map(|g| &g.0) else {
        return false;
    };
    let answered = client.list_settled && client.resume_last_session.is_some();
    let tab = client.tabs.get(client.selected);
    client.phase == Phase::Online
        && tab.is_some_and(|t| {
            // An empty chat may still give way to the last one.
            let stays = !t.chat.stored.is_empty() || answered && crate::resume_last::is_settled(cx);
            stays && !client.opening_tab(t.view_id)
        })
}

fn note(steps: &[(bool, &'static str)]) {
    for (_, step) in steps.iter().filter(|(seen, _)| *seen) {
        mark(step);
    }
}

/// Notes what is there now, drawn or not.
pub(crate) fn arrived(cx: &App) {
    let Some(client) = cx.try_global::<ProtocolClientGlobal>().map(|g| &g.0) else {
        return;
    };
    if !pending() {
        return;
    }
    let old = client.chats_unconfirmed();
    note(&[
        (old && !client.sessions.is_empty(), "saved list"),
        (!client.chat.rows.is_empty(), "last chat"),
        (client.phase == Phase::Online, "connected"),
        (client.list_settled && !old, "list"),
        (ready(cx), READY),
    ]);
}

/// Notes what the frame drawn now shows for the first time.
pub(crate) fn drawn(ws: &WingsWorkspace, window: &Window, cx: &Context<WingsWorkspace>) {
    if !pending() {
        return;
    }
    let rows = &ws.workspace.sidebar;
    let listed = !(rows.clusters.is_empty() && rows.pinned.is_empty() && rows.projects.is_empty());
    let chat = !ws.workspace.transcript.messages.is_empty();
    let ready = ready(cx) && !ws.workspace.composer.send_disabled;
    window.on_next_frame(move |_, _| {
        note(&[
            (true, "window"),
            (listed, "list drawn"),
            (chat, "last chat drawn"),
            (ready, "ready drawn"),
        ]);
    });
}

fn line(marks: &[Mark]) -> String {
    let first = marks.first().map(|m| m.at);
    let steps: Vec<String> = marks
        .iter()
        .map(|m| {
            let ms = first.map_or(0, |f| m.at.duration_since(f).as_millis());
            format!("{} {ms}", m.step)
        })
        .collect();
    format!("[start] ms since launch: {}", steps.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn the_log_line_names_every_step_with_its_time() {
        let at = Instant::now();
        let mark = |step, ms| Mark {
            step,
            at: at + Duration::from_millis(ms),
            wall_ms: 0,
        };
        let marks = [mark("main", 0), mark("window", 140), mark(READY, 305)];
        assert_eq!(
            line(&marks),
            "[start] ms since launch: main 0, window 140, ready to type 305"
        );
    }
}
