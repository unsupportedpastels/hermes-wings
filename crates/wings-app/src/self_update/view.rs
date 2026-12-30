//! A native update window remains available even if the settings webview is closed.
//! Only its own button may begin a build or hand off to the swap helper.
#[path = "prompt.rs"]
mod prompt;
use super::{COMMIT, DATE, check, install::Layout, stage};
use crate::{globals::ProtocolClientGlobal, workspace::WingsWorkspace};
use gpui::{
    App, AppContext, Bounds, Context, Global, InteractiveElement, IntoElement, ParentElement,
    PromptButton, PromptLevel, Render, StatefulInteractiveElement, Styled, Window, WindowBounds,
    WindowOptions, div, size,
};
use serde_json::{Value, json};
use std::{
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use wings_ui::{Theme, scale::px};

static EVENTS: OnceLock<async_channel::Sender<Event>> = OnceLock::new();
pub(crate) const ROUTE: &str = "/settings?tab=about&page=wings-update";
const INITIAL_CHECK: Duration = Duration::from_secs(15);
const DAILY_CHECK: Duration = Duration::from_secs(24 * 60 * 60);
const RETRY_CHECK: Duration = Duration::from_secs(60 * 60);
const DISK_SPACE: &str = if cfg!(windows) {
    "6 GB"
} else if cfg!(target_os = "macos") {
    "8 GB"
} else {
    "8 GiB"
};

enum Event {
    Open,
    Check,
    AutoCheck,
    Checked(Value),
    Build(Option<String>),
    Step(String),
    Done(Result<String, String>),
    Restart,
    Failed(String),
}
#[derive(Default)]
struct State {
    opening: bool,
    checking: bool,
    status: Value,
    step: String,
    cancel: Option<Arc<AtomicBool>>,
    seal: Option<String>,
    /// Build, restart, recovery, or log-open error. Kept until the person acts.
    error: Option<String>,
    /// Failed update check (offline or rate limit). Never blocks automatic retries.
    check_error: Option<String>,
    retry_at: u64,
    check_gen: u64,
    confirming: bool,
}
impl Global for State {}
struct View;
fn window_size(display: Option<gpui::Size<gpui::Pixels>>) -> gpui::Size<gpui::Pixels> {
    let (mut w, mut h) = (px(560.), px(520.));
    if let Some(d) = display {
        w = w.min(d.width * 0.9);
        h = h.min(d.height * 0.9);
    }
    size(w, h)
}
fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
fn can_auto_check(state: &State) -> bool {
    state.error.is_none() && !state.checking && state.cancel.is_none() && state.seal.is_none()
}
fn next_check_delay(state: &State, now: u64) -> Duration {
    if state.check_error.is_some() {
        RETRY_CHECK.max(Duration::from_secs(state.retry_at.saturating_sub(now)))
    } else {
        DAILY_CHECK
    }
}
fn schedule_check(delay: Duration, cx: &mut App) {
    let state = cx.global_mut::<State>();
    state.check_gen = state.check_gen.wrapping_add(1);
    let generation = state.check_gen;
    cx.spawn(async move |cx| {
        cx.background_executor().timer(delay).await;
        cx.update(|cx| {
            if cx.global::<State>().check_gen == generation {
                handle(Event::AutoCheck, cx);
            }
        });
    })
    .detach();
}
fn has_status_note(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("not changed")
        || lower.contains("nothing was changed")
        || lower.contains("unchanged")
        || lower.contains("restored")
        || lower.contains("kept both copies")
}
fn unchanged_note(error: String) -> String {
    let trimmed = error.trim();
    if has_status_note(trimmed) {
        trimmed.to_owned()
    } else {
        let dot = if trimmed.ends_with(['.', '!', '?']) {
            ""
        } else {
            "."
        };
        format!("{trimmed}{dot} Your installed Hermes Wings was not changed.")
    }
}
fn recovery_note(error: String) -> String {
    let trimmed = error.trim();
    if has_status_note(trimmed) {
        trimmed.to_owned()
    } else {
        "The update could not be installed. Your installed Hermes Wings was not changed or was restored. Choose Open log for details.".to_owned()
    }
}
fn fail(state: &mut State, error: String) {
    if error == super::install::CHANGED {
        state.seal = None;
    }
    state.error = Some(unchanged_note(error));
    state.checking = false;
    state.confirming = false;
}
fn send(event: Event) -> bool {
    EVENTS.get().is_some_and(|tx| tx.try_send(event).is_ok())
}
fn deliver_to(tx: &async_channel::Sender<Event>, event: Event) -> bool {
    tx.send_blocking(event).is_ok()
}
fn deliver(event: Event) {
    if let Some(tx) = EVENTS.get() {
        let _ = deliver_to(tx, event);
    }
}
pub(crate) fn open() -> bool {
    send(Event::Open)
}
pub(crate) fn request() -> Value {
    if open() {
        json!({"ok":true,"wingsWindow":true,"manualRestart":true,"message":"Continue in Hermes Wings."})
    } else {
        json!({"ok":false,"error":"unavailable","message":"Open Hermes Wings to update."})
    }
}

pub fn start(cx: &mut App) {
    let (tx, rx) = async_channel::bounded(32);
    if EVENTS.set(tx).is_err() {
        return;
    }
    let mut state = State::default();
    if let Ok(layout) = Layout::current() {
        if let Some((target, seal)) = layout.ready() {
            state.seal = Some(seal);
            state.status = json!({"targetSha":target});
        }
        let reason = layout.root.join("error.txt");
        if let Ok(error) = std::fs::read_to_string(&reason) {
            state.error = Some(recovery_note(error));
            let _ = std::fs::remove_file(reason);
            open();
        }
    }
    cx.set_global(state);
    cx.spawn(async move |cx| {
        while let Ok(event) = rx.recv().await {
            cx.update(|cx| handle(event, cx));
        }
    })
    .detach();
    schedule_check(INITIAL_CHECK, cx);
}

fn show(cx: &mut App) {
    for window in cx.windows() {
        if let Some(view) = window.downcast::<View>()
            && view.update(cx, |_, w, _| w.activate_window()).is_ok()
        {
            return;
        }
    }
    if cx.global::<State>().opening {
        return;
    }
    cx.global_mut::<State>().opening = true;
    let zoom = crate::bootstrap::window_zoom::load_factor(cx);
    wings_ui::scale::set_interface_scale(zoom);
    let bounds = Bounds::centered(
        None,
        window_size(cx.primary_display().map(|d| d.bounds().size)),
        cx,
    );
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        ..Default::default()
    };
    let task = cx.open_window(options, move |w, cx| {
        w.set_window_title("Hermes Wings");
        w.set_rem_size(crate::bootstrap::window_zoom::rem_size_for(zoom));
        w.activate_window();
        cx.new(|_| View)
    });
    cx.spawn(async move |cx| {
        let _ = task.await;
        cx.update(|cx| cx.global_mut::<State>().opening = false);
    })
    .detach();
}
fn start_check(manual: bool, cx: &mut App) {
    let state = cx.global_mut::<State>();
    state.checking = true;
    state.check_error = None;
    state.retry_at = 0;
    if manual {
        state.error = None;
    }
    if std::thread::Builder::new()
        .name("wings-check".into())
        .spawn(|| {
            deliver(Event::Checked(check(false)));
        })
        .is_err()
    {
        state.checking = false;
        state.check_error = Some("Cannot start update check.".into());
        schedule_check(RETRY_CHECK, cx);
    }
}
fn handle(event: Event, cx: &mut App) {
    let state = cx.global_mut::<State>();
    match event {
        Event::Open => {
            if state.error.is_none() && state.cancel.is_none() && state.seal.is_none() {
                // The About page may have checked since this window last opened.
                // Never present its previous target while the new check is pending.
                if let Ok(last) = super::LAST.try_lock()
                    && !last.is_null()
                {
                    state.status = last.clone();
                }
                send(Event::Check);
            }
            show(cx);
        }
        Event::Check => {
            if state.checking || state.cancel.is_some() || state.seal.is_some() {
                return;
            }
            start_check(true, cx);
        }
        Event::AutoCheck => {
            if !can_auto_check(state) {
                if !state.checking {
                    schedule_check(DAILY_CHECK, cx);
                }
                return;
            }
            start_check(false, cx);
        }
        Event::Checked(status) => {
            state.checking = false;
            if status["error"].is_string() {
                state.check_error = Some(
                    status["message"]
                        .as_str()
                        .unwrap_or("Could not check for updates.")
                        .to_owned(),
                );
                state.retry_at = status["retryAt"].as_u64().unwrap_or(0);
            } else {
                state.check_error = None;
                state.retry_at = 0;
            }
            state.status = status;
            let delay = next_check_delay(state, now_secs());
            for window in cx.windows() {
                if let Some(view) = window.downcast::<WingsWorkspace>() {
                    let _ = view.update(cx, |ws, _, cx| {
                        super::project(&mut ws.shell.status_bar);
                        cx.notify();
                    });
                }
            }
            schedule_check(delay, cx);
        }
        Event::Build(authorized) => {
            if state.checking
                || state.cancel.is_some()
                || state.seal.is_some()
                || state.status["updateAvailable"] != true
            {
                return;
            }
            let base = state.status["currentSha"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            let target = state.status["targetSha"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            let private = state.status["behind"].is_null() && !super::Build::current().public;
            if private && authorized.as_ref() != Some(&target) {
                if !state.confirming {
                    state.confirming = true;
                    confirm_public(target, cx);
                }
                return;
            }
            let cancel = Arc::new(AtomicBool::new(false));
            state.cancel = Some(cancel.clone());
            state.step = "Preparing the update".into();
            state.error = None;
            state.check_error = None;
            state.retry_at = 0;
            let worker = move || {
                let result = Layout::current().and_then(|layout| {
                    stage::prepare(
                        &layout,
                        super::Build::current(),
                        (!private).then_some(base.as_str()),
                        &target,
                        &cancel,
                        |step| {
                            send(Event::Step(step));
                        },
                        stage::ORIGIN,
                    )
                });
                deliver(Event::Done(result.map_err(|e| e.to_string())));
            };
            if std::thread::Builder::new()
                .name("wings-stage".into())
                .spawn(worker)
                .is_err()
            {
                state.cancel = None;
                state.error = Some(unchanged_note("Could not start the build.".into()));
            }
        }
        Event::Step(step) => state.step = step,
        Event::Done(result) => {
            state.cancel = None;
            match result {
                Ok(seal) => state.seal = Some(seal),
                Err(error) => state.error = Some(unchanged_note(error)),
            }
        }
        Event::Failed(error) => fail(state, error),
        Event::Restart => {
            if let Some(seal) = state.seal.clone()
                && !state.confirming
            {
                state.confirming = true;
                confirm(seal, cx);
            }
        }
    }
    cx.refresh_windows();
}

fn confirm_public(target: String, cx: &mut App) {
    let view = cx.windows().into_iter().find_map(|w| w.downcast::<View>());
    let answer = view.and_then(|v| {
        v.update(cx, |_, w, cx| {
            let sha = target.get(..9).unwrap_or("unknown");
            let notice = format!("This build is not from the public repository. The latest public version ({sha}) may be older or different.");
            let detail = if cfg!(target_os = "linux") {
                prompt::pages(&[notice]).join("\n")
            } else {
                notice
            };
            w.prompt(
                PromptLevel::Warning,
                "Replace this build with the public version?",
                Some(&detail),
                &[PromptButton::cancel("Cancel"), PromptButton::ok("Install public version")],
                cx,
            )
        }).ok()
    });
    cx.spawn(async move |cx| {
        let yes = if let Some(answer) = answer {
            answer.await == Ok(1)
        } else {
            false
        };
        cx.update(|cx| {
            let s = cx.global_mut::<State>();
            s.confirming = false;
            if yes && s.status["targetSha"] == target {
                send(Event::Build(Some(target)));
            }
        });
    })
    .detach();
}
type Risk = (gpui::AnyWindowHandle, Vec<String>);
fn losses(cx: &mut App) -> Result<Vec<Risk>, String> {
    let mut risks = Vec::new();
    let mut common = Vec::new();
    if let Some(g) = cx.try_global::<ProtocolClientGlobal>() {
        let mut names = std::collections::BTreeSet::new();
        for message in g.0.unsent() {
            for file in message.files {
                names.insert(file.name);
            }
        }
        for tab in &g.0.tabs {
            if tab.queue.editing.is_some() {
                return Err(
                    "Save or cancel your edit to the waiting message before restarting.".into(),
                );
            }
            if tab.files.reading() {
                return Err(
                    "Wait for the attached files to finish loading before restarting.".into(),
                );
            }
            for file in tab
                .edit_files()
                .iter()
                .chain(tab.queue.entries.iter().flat_map(|e| &e.attachments))
            {
                names.insert(file.name.clone());
            }
        }
        common.extend(
            names
                .into_iter()
                .map(|name| format!("Unsent attachment: {name}")),
        );
    }
    let (count, titles) = crate::bootstrap::quit_guard_glue::collect_active_work(None, cx);
    if count > 0 {
        common.push(format!("Active chats ({count}): {}", titles.join(", ")));
        common.push(
            "Chats keep running on the gateway (local commands stop). Drafts and messages are kept."
                .into(),
        );
    } else if !common.is_empty() {
        common.push("Drafts and waiting messages are kept.".into());
    }
    if !common.is_empty() {
        let target = cx
            .windows()
            .into_iter()
            .find(|w| w.downcast::<View>().is_some())
            .ok_or("Reopen the update window to restart.")?;
        risks.push((target, common));
    }
    for win in cx.windows() {
        if let Some(handle) = win.downcast::<WingsWorkspace>() {
            let mut rows = handle
                .update(cx, |ws, _, cx| {
                    let mut rows = vec![];
                    for file in crate::right_panel::files::edit::unsaved(ws) {
                        rows.push(format!("Unsaved edits: {file}"));
                    }
                    for name in crate::right_panel::terminal::running(ws, cx) {
                        rows.push(format!("Terminal: {name}"));
                    }
                    rows
                })
                .map_err(|_| "Could not check all windows. Try again.")?;
            if !rows.is_empty() {
                rows.push("Drafts and waiting messages are kept.".into());
                let target = if crate::hud::hides(win, cx) {
                    cx.windows()
                        .into_iter()
                        .find(|w| w.downcast::<View>().is_some())
                        .ok_or("Reopen the update window to restart.")?
                } else {
                    win
                };
                risks.push((target, rows));
            }
        }
    }
    Ok(risks)
}
fn checkpoint(cx: &mut App) -> Result<(), String> {
    for win in cx.windows() {
        if let Some(handle) = win.downcast::<WingsWorkspace>() {
            handle
                .update(cx, |ws, window, cx| {
                    crate::tab_actions::flush_window_drafts(ws, cx);
                    crate::window_tabs::keep(ws, window, cx);
                })
                .map_err(|_| "Could not save every window. Try again.")?;
        }
    }
    crate::window_tabs::flush(cx);
    if !crate::unsent_glue::save_for_restart(cx) {
        return Err("Could not save your messages. Check free space and folder permissions, then try again.".into());
    }
    Ok(())
}
#[cfg(test)]
pub(crate) fn checkpoint_for_test(cx: &mut App) -> Result<(), String> {
    checkpoint(cx)
}
#[cfg(test)]
pub(crate) fn losses_for_test(cx: &mut App) -> Result<Vec<Risk>, String> {
    losses(cx)
}
#[cfg(test)]
pub(crate) fn open_view_for_test(cx: &mut App) {
    cx.set_global(State {
        seal: Some("test".into()),
        ..State::default()
    });
    show(cx);
}
#[cfg(test)]
pub(crate) fn try_test_restart(cx: &mut App) {
    cx.set_global(State {
        seal: Some("test".into()),
        ..State::default()
    });
    handle(Event::Restart, cx);
}
fn confirm(seal: String, cx: &mut App) {
    let lost = match losses(cx) {
        Ok(rows) => rows,
        Err(reason) => {
            fail(cx.global_mut::<State>(), reason);
            cx.refresh_windows();
            return;
        }
    };
    cx.spawn(async move |cx| {
        for (target, rows) in &lost {
            let pages = if cfg!(target_os = "linux") {
                prompt::pages(rows)
            } else {
                rows.chunks(8).map(|group| group.join("\n")).collect()
            };
            for (index, detail) in pages.iter().enumerate() {
                let label = if index + 1 == pages.len() {
                    "Restart to update"
                } else {
                    "Continue"
                };
                let answer = cx.update(|cx| {
                    target
                        .update(cx, |_, w, cx| {
                            w.activate_window();
                            w.prompt(
                                PromptLevel::Warning,
                                "Restart Hermes Wings and leave this work?",
                                Some(detail),
                                &[PromptButton::cancel("Cancel"), PromptButton::ok(label)],
                                cx,
                            )
                        })
                        .ok()
                });
                let yes = if let Some(answer) = answer {
                    answer.await == Ok(1)
                } else {
                    false
                };
                if !yes {
                    cx.update(|cx| {
                        cx.global_mut::<State>().confirming = false;
                        cx.refresh_windows();
                    });
                    return;
                }
            }
        }
        let rx = crate::open_failed::launch(move || {
            Layout::current().and_then(|layout| layout.restart(&seal))
        });
        let ready = rx.recv().await;
        cx.update(|cx| {
            cx.global_mut::<State>().confirming = false;
            let result = (|| {
                let helper = ready
                    .map_err(|_| "Could not start the update helper.")?
                    .map_err(|e| e.to_string())?;
                if losses(cx)? != lost
                    || !cx.windows().iter().any(|w| w.downcast::<View>().is_some())
                {
                    return Err("Your work changed. Review it and choose Restart again.".to_owned());
                }
                checkpoint(cx)?;
                helper.proceed().map_err(|e| e.to_string())
            })();
            match result {
                Ok(()) => crate::bootstrap::quit_app(cx),
                Err(e) => {
                    fail(cx.global_mut::<State>(), e);
                    cx.refresh_windows();
                }
            }
        });
    })
    .detach();
}
fn log(cx: &mut App) {
    let rx = crate::open_failed::launch(|| {
        let layout = Layout::current()?;
        let viewer = if cfg!(windows) {
            "notepad.exe"
        } else if cfg!(target_os = "macos") {
            "open"
        } else {
            "xdg-open"
        };
        std::process::Command::new(viewer)
            .arg(layout.log())
            .spawn()
            .map(|_| ())
    });
    cx.spawn(async move |_| {
        if !matches!(rx.recv().await, Ok(Ok(()))) {
            send(Event::Failed("Could not open the update log.".into()));
        }
    })
    .detach();
}

impl Render for View {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let state = cx.global::<State>();
        let status = &state.status;
        let button = |label: &'static str, action: fn(&mut App)| {
            div()
                .id(label)
                .cursor_pointer()
                .bg(theme.control())
                .rounded(px(8.))
                .px(px(12.))
                .py(px(8.))
                .hover(move |el| el.bg(theme.floating_hover()))
                .child(label)
                .on_click(move |_, _, cx| action(cx))
        };
        let mut actions = div().flex().flex_wrap().gap(px(8.)).items_center();
        let mut body = div()
            .id("wings-changes")
            .overflow_y_scroll()
            .flex_1()
            .min_h_0();
        let title = if state.confirming {
            "Waiting for confirmation or the update helper…"
        } else if state.seal.is_some() {
            body=body.child(div().pb(px(12.)).child("Close other copies of Hermes Wings first. The updater waits up to 60 seconds for Wings to quit. It never forces a quit."));
            actions = actions.child(button("Restart to update", |_| {
                send(Event::Restart);
            }));
            "Ready to restart"
        } else if state.cancel.is_some() {
            actions = actions.child(button("Cancel", |cx| {
                if let Some(c) = &cx.global::<State>().cancel {
                    c.store(true, Ordering::Release);
                }
            }));
            state.step.as_str()
        } else if state.checking {
            "Checking for updates…"
        } else {
            actions = actions.child(button("Check again", |_| {
                send(Event::Check);
            }));
            if status["updateAvailable"] == true {
                let unknown = status["behind"].is_null();
                let label = if unknown && !super::Build::current().public {
                    "Install public version"
                } else {
                    "Update Hermes Wings"
                };
                actions = actions.child(button(label, |_| {
                    send(Event::Build(None));
                }));
                if unknown {
                    status["message"]
                        .as_str()
                        .unwrap_or("Installed version unknown. Showing the latest changes.")
                } else {
                    "A new version is available"
                }
            } else if status["updateAvailable"] == false {
                "Hermes Wings is up to date"
            } else {
                "Check for updates"
            }
        };
        if (state.cancel.is_some() || state.error.is_some() || state.seal.is_some())
            && Layout::current().is_ok_and(|layout| layout.log().is_file())
        {
            actions = actions.child(button("Open log", log));
        }
        if let Some(error) = state.error.as_deref().or(state.check_error.as_deref()) {
            body = body.child(
                div()
                    .text_color(theme.text_danger())
                    .pb(px(12.))
                    .child(error.to_owned()),
            );
        }
        if status["updateAvailable"] == true
            && state.seal.is_none()
            && state.cancel.is_none()
            && !state.checking
            && !state.confirming
        {
            body = body.child(
                div()
                    .text_color(theme.text_secondary())
                    .pb(px(12.))
                    .child(format!(
                        "Wings downloads the source and builds it on this computer (needs at least {DISK_SPACE} of free disk space). It can take 20 minutes or longer. You can keep working, and Wings asks before it restarts."
                    )),
            );
        }
        if cfg!(target_os = "macos") && (state.seal.is_some() || status["updateAvailable"] == true)
        {
            body=body.child(div().pb(px(12.)).child("As with a manual install, macOS may ask again for microphone, notification or Keychain access after each update."));
        }
        if let Some(rows) = status["commits"].as_array() {
            for row in rows {
                let change = row["summary"].as_str().unwrap_or_default();
                let sha = short(&row["sha"]);
                body = body.child(
                    div()
                        .py(px(7.))
                        .border_b_1()
                        .border_color(theme.border_floating())
                        .child(format!("{sha}   {change}")),
                );
            }
        }
        let installed = COMMIT.and_then(|s| s.get(..9)).unwrap_or("unknown");
        let date = DATE.and_then(|s| s.get(..10)).unwrap_or("");
        let latest = short(&status["targetSha"]);
        div()
            .size_full()
            .flex()
            .flex_col()
            .p(px(24.))
            .gap(px(14.))
            .bg(theme.elevated())
            .text_color(theme.text_primary())
            .font_family(wings_ui::faces::body())
            .text_size(px(14.))
            .child(div().text_size(px(21.)).child("Hermes Wings"))
            .child(div().text_color(theme.text_tertiary()).child(format!(
                "Installed: {installed}  {date}     Latest: {latest}"
            )))
            .child(div().text_size(px(16.)).child(title.to_owned()))
            .child(body)
            .child(actions)
    }
}
fn short(value: &Value) -> &str {
    value.as_str().and_then(|s| s.get(..9)).unwrap_or("—")
}

#[cfg(test)]
#[path = "view_tests.rs"]
mod tests;
