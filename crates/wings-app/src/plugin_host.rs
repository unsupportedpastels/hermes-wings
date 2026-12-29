//! Runs enabled desktop plugins in one hidden document, from launch until the last window closes.
//!
//! There is one document per app and it belongs to the first window. The settings page is a
//! separate web view with its own copy of the plugin loader; while this document exists that
//! loader gets inert stand-ins ([`store::stand_in`]), so no plugin runs twice.
//!
//! Nothing starts until the disk holds a plugin that may be on, and the document goes away
//! again once every plugin is off.
//!
//! Where the platform can blend a web view over the chat, the document lives in that
//! transparent layer ([`crate::plugin_overlay`]) and draws `chat.overlay` there. For a plugin's
//! own page the same layer covers the page area instead. Elsewhere the document is an ordinary
//! web view that is only shown for pages.

#[path = "plugin_host_app.rs"]
mod app;
#[path = "plugin_host_calls.rs"]
mod calls;
pub(crate) use calls::place_notice;
#[path = "plugin_host_contrib.rs"]
pub(crate) mod contrib;
#[path = "plugin_host_known.rs"]
mod known;
#[path = "plugin_host_log.rs"]
mod log;
#[path = "plugin_host_page.rs"]
mod page;
#[path = "plugin_host_rest.rs"]
mod rest;
#[path = "plugin_host_send.rs"]
pub(crate) mod send;
#[path = "plugin_host_settings.rs"]
pub(crate) mod settings;
#[path = "plugin_host_slots.rs"]
pub(crate) mod slots;
#[path = "plugin_host_state.rs"]
mod state;
#[path = "plugin_host_store.rs"]
mod store;
#[cfg(test)]
#[path = "plugin_host_tests.rs"]
pub(crate) mod tests;

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::Arc;
use std::time::Duration;

use async_channel::{Receiver, Sender};
use gpui::{App, BorrowAppContext, Context, Global, WeakEntity, Window, WindowId};
use serde_json::{Value, json};
use wings_protocol::api::Event;
use wings_webview::embed::{
    CHAT_OVERLAY_HANDLER, PLUGIN_HOST_HANDLER, PLUGIN_HOST_PATH, PluginHostBoot, PluginHostView,
    PortalUpstream, plugin_host_boot_script, plugin_host_options, plugin_host_overlay_options,
    start_plugin_host_server,
};
use wings_webview::guards::real_web_view_denied;
use wings_webview::plugin_overlay::{
    PluginOverlayError, PluginOverlayWebView, new_plugin_overlay_web_view,
};
use wings_webview::{
    BrowserEvent, BrowserHost, WebViewConfig, WebViewInitOptions, new_web_view_with_options,
};

pub(crate) use page::{open_page, page_area, page_surface, sync_corner_clip};
pub(crate) use store::answer_settings_loader;

use crate::plugin_watcher::WatchChangeEvent;
use crate::workspace::WingsWorkspace;

type Cx<'a> = Context<'a, WingsWorkspace>;

const PING_EVERY: Duration = Duration::from_secs(20);
/// Unanswered pings before the document counts as gone. Two, so waking from sleep is not a crash.
const MAX_UNANSWERED: u32 = 2;
/// Pings after which earlier crashes no longer count (five minutes).
const STABLE_BEATS: u32 = 15;
const MAX_RESTARTS: u32 = 5;
const MAX_BACKOFF_SECS: u64 = 60;
/// At launch the document starts once the chat is ready, or after two seconds at the latest.
const PAGE_WAIT_STEP: Duration = Duration::from_millis(50);
const PAGE_WAIT_STEPS: usize = 40;
/// A folder event can precede the file inside it.
const SETTLE: Duration = Duration::from_millis(400);
const INBOX: usize = 1024;

struct Running {
    view: PluginHostView,
    id: u64,
    origin: String,
    ready: bool,
    startup: log::Startup,
    /// Whether the document lives in the transparent layer above the chat.
    floats: bool,
}

/// The app's plugin host and everything its plugins contributed.
pub(crate) struct PluginHost {
    owner: Option<(WindowId, WeakEntity<WingsWorkspace>)>,
    running: Option<Running>,
    next_id: u64,
    /// Failed attempts in a row; reset once a document has stayed up.
    restarts: u32,
    /// Whether a restart is waiting for its turn.
    waiting: bool,
    /// No in-app web view on this system; plugins stay with the settings page.
    unavailable: bool,
    root_watch: Option<String>,
    storage: BTreeMap<String, String>,
    settings: BTreeMap<String, String>,
    pub(crate) contributions: contrib::Contributions,
    pub(crate) inventory: Vec<store::Record>,
    events: HashSet<String>,
    sent_state: Value,
    sent_views: Value,
    /// The window whose plugin row was clicked last; text it inserts goes there.
    insert_into: Option<WeakEntity<WingsWorkspace>>,
    sent_theme: Value,
    sent_decisions: Value,
    /// Plugins that messages must not leave without.
    guards: known::Guards,
    /// The one the user was told about because it does not run.
    told_missing: Option<String>,
    /// Folders of copied-in plugins the user was told about.
    noticed: BTreeSet<String>,
    /// The notice about them, while the user is being asked something.
    held_notice: Option<wings_shell::model::ToastItem>,
    logged: HashSet<String>,
    /// What the app log last said about each plugin, and whether a new report is coming.
    reported: BTreeMap<String, String>,
    report_due: bool,
    /// Plugins whose missing drawing the user was told about.
    told_undrawn: HashSet<String>,
    page: Option<page::Page>,
    /// Set while plugins are on that need no document.
    asleep: Option<rest::Asleep>,
    /// Where the plugins were last found to need none.
    quiet_key: Option<String>,
    /// The plugin whose settings page opens once the document is ready.
    open_next: Option<page::Settings>,
    /// The settings page that was just left for its row in the settings.
    back_from: Option<String>,
    renewal: rest::Renewal,
    /// Set until the plugin folder was looked at for the first time, or again after the
    /// document's window closed.
    checking: bool,
    /// Set after too many failed restarts.
    gave_up: bool,
    /// Whether something of the document is on screen in its window, and whether that
    /// window can be seen at all. Otherwise the page's animation frames are slowed down.
    drawn: bool,
    window_seen: bool,
    sent_shown: bool,
    /// Whether plugins had `composer.middleware` when the document last ran.
    had_middleware: Option<bool>,
    observing: bool,
    delay: send::Delay,
}

impl Default for PluginHost {
    fn default() -> Self {
        Self {
            owner: None,
            running: None,
            next_id: 1,
            restarts: 0,
            waiting: false,
            unavailable: false,
            root_watch: None,
            storage: BTreeMap::new(),
            settings: BTreeMap::new(),
            contributions: contrib::Contributions::default(),
            inventory: Vec::new(),
            events: HashSet::new(),
            sent_state: Value::Null,
            sent_views: Value::Null,
            insert_into: None,
            sent_theme: Value::Null,
            sent_decisions: Value::Null,
            guards: known::Guards::new(),
            told_missing: None,
            noticed: BTreeSet::new(),
            held_notice: None,
            logged: HashSet::new(),
            reported: BTreeMap::new(),
            report_due: false,
            told_undrawn: HashSet::new(),
            page: None,
            asleep: None,
            quiet_key: None,
            open_next: None,
            back_from: None,
            renewal: rest::Renewal::None,
            checking: false,
            gave_up: false,
            drawn: false,
            window_seen: true,
            sent_shown: false,
            had_middleware: None,
            observing: false,
            delay: send::Delay::default(),
        }
    }
}

impl Global for PluginHost {}

impl PluginHost {
    pub(crate) fn is_running(&self) -> bool {
        self.running.is_some()
    }

    /// Whether the settings page gets stand-ins instead of the plugins themselves.
    pub(crate) fn answers_settings(&self) -> bool {
        self.is_running() || self.asleep.is_some()
    }

    fn tell_shown(&mut self) {
        let shown = self.drawn && self.window_seen;
        if self.is_running() && self.sent_shown != shown {
            self.sent_shown = shown;
            self.post("shown", &json!(shown));
        }
    }

    fn post(&mut self, kind: &str, payload: &Value) {
        if let Some(running) = &mut self.running {
            running.view.post(kind, payload);
        }
    }

    fn reply(&mut self, host: u64, id: &str, result: Result<Value, String>) {
        if self.running.as_ref().is_none_or(|r| r.id != host) {
            return;
        }
        let reply = match result {
            Ok(value) => json!({ "id": id, "ok": true, "value": value }),
            Err(message) => json!({ "id": id, "ok": false, "error": { "message": message } }),
        };
        self.post("reply", &reply);
    }

    fn owned_by(&self, ws: &Cx<'_>) -> bool {
        self.owner
            .as_ref()
            .is_some_and(|(_, o)| *o == ws.weak_entity())
    }
}

/// Reads the host without creating it.
pub(crate) fn get(cx: &App) -> Option<&PluginHost> {
    cx.try_global::<PluginHost>()
}

fn with<R>(cx: &mut App, f: impl FnOnce(&mut PluginHost) -> R) -> R {
    cx.update_default_global::<PluginHost, _>(|host, _| f(host))
}

/// Starts looking for plugins once the window is made, and follows `ws` from then on.
pub(crate) fn attach(ws: &WingsWorkspace, window: &mut Window, cx: &mut Cx<'_>) {
    if ws.options.state_preset.is_some() || ws.options.fixture_mode || ws.options.headless_smoke {
        return;
    }
    follow(window, cx);
    with(cx, |host| {
        // Nothing may touch the disk in tests, so nothing is looked for there.
        host.checking |=
            host.owner.is_none() && host.next_id == 1 && !crate::live_bridge::os_denied();
    });
    send::observe(cx);
    send::pump(cx);
    begin(window, cx);
}

/// Messages wait for this look, so it may not hang on a frame: none comes while the display sleeps.
fn begin(window: &mut Window, cx: &mut Cx<'_>) {
    if get(cx).is_some_and(|h| h.checking) || !crate::live_bridge::os_denied() {
        review(Duration::ZERO, window, cx);
    }
}

/// Records whether anything of the document is on screen in its window.
pub(crate) fn set_drawn(drawn: bool, cx: &mut App) {
    if get(cx).is_some_and(|h| h.drawn != drawn) {
        with(cx, |host| {
            host.drawn = drawn;
            host.tell_shown();
        });
    }
}

/// Keeps the document's state current and this window showing what plugins contributed.
fn follow(window: &mut Window, cx: &mut Cx<'_>) {
    let this = cx.entity();
    cx.observe_in(&this, window, |ws, _, window, cx| sync(ws, window, cx))
        .detach();
    cx.observe_window_visibility(window, |_, visibility, _, cx| {
        if get(cx).is_some_and(|h| h.owned_by(cx)) {
            with(cx, |host| {
                host.window_seen = visibility.is_visible();
                host.tell_shown();
            });
        }
    })
    .detach();
    // The window itself is already gone when this runs.
    let closed = window.window_handle().window_id();
    cx.on_release(move |_, cx| {
        let owner = get(cx).and_then(|h| h.owner.as_ref()).map(|(id, _)| *id);
        // Without an owner yet, this window may have been the one looking for plugins.
        let looking = owner.is_none() && get(cx).is_some_and(|h| h.checking);
        if owner == Some(closed) || looking {
            let moves = cx.windows().iter().any(|w| w.window_id() != closed);
            stop(cx);
            with(cx, |host| {
                host.owner = None;
                host.checking = moves;
            });
            cx.defer(move |cx| review_elsewhere(closed, cx));
        }
    })
    .detach();
}

/// Brings the document and this window's native items in line with the current state.
fn sync(ws: &mut WingsWorkspace, window: &mut Window, cx: &mut Cx<'_>) {
    rest::check_context(ws, window, cx);
    let Some(host) = get(cx) else { return };
    if host.is_running() && host.owned_by(cx) {
        let (next, theme) = (state::snapshot(ws, cx), state::theme(ws));
        with(cx, |host| {
            if host.sent_state != next {
                host.post("state", &next);
                host.sent_state = next;
            }
            if host.sent_theme != theme {
                host.post("theme", &theme);
                host.sent_theme = theme;
            }
        });
        slots::send_views(ws, cx);
    }
    page::close_if_left(ws, cx);
    place_notice(ws, cx);
    // The transparent layer reports for itself once a frame is drawn.
    if get(cx).is_some_and(|h| h.owned_by(cx) && h.running.as_ref().is_some_and(|r| !r.floats)) {
        set_drawn(page::is_open(ws, cx), cx);
    }
    if contrib::project(ws, cx) {
        cx.notify();
    }
}

/// Lets another open window take the plugins over after `closed` went away.
fn review_elsewhere(closed: WindowId, cx: &mut App) {
    let next = cx
        .windows()
        .into_iter()
        .filter(|w| w.window_id() != closed)
        .find_map(|w| w.downcast::<WingsWorkspace>());
    if let Some(next) = next {
        let _ = next.update(cx, |_, window, cx| review(Duration::ZERO, window, cx));
    }
}

/// Checks the disk and the user's choices after `delay`, then starts, updates or stops the document.
pub(crate) fn review(delay: Duration, window: &mut Window, cx: &mut Cx<'_>) {
    let timer = cx.background_executor().timer(delay);
    cx.spawn_in(window, async move |weak, cx| {
        timer.await;
        let Ok(context) = weak.update(cx, |ws, cx| {
            if get(cx).is_none_or(|h| !h.is_running()) {
                let settings = app::saved_settings();
                with(cx, |host| host.settings = settings);
            }
            rest::context(ws, cx)
        }) else {
            return;
        };
        let looked_in = context.clone();
        #[cfg(test)]
        let scan = tests::scan(context);
        #[cfg(not(test))]
        let scan = move || store::scan(&context);
        let Some(Some(mut found)) =
            crate::live_bridge::run_off_thread("wings-plugin-scan", scan).await
        else {
            cx.update(|_, cx| checked(cx)).ok();
            return;
        };
        for _ in 0..PAGE_WAIT_STEPS {
            let wait = |ws: &mut WingsWorkspace, cx: &mut Cx<'_>| {
                let page = found.quiet.is_none() || rest::context(ws, cx) != looked_in;
                page && found.wanted() && page_can_wait(cx)
            };
            if !weak.update(cx, wait).unwrap_or(false) {
                break;
            }
            cx.background_executor().timer(PAGE_WAIT_STEP).await;
        }
        let _ = weak.update_in(cx, |ws, window, cx| {
            // Another gateway or profile since the look: what was found may not hold there.
            if rest::context(ws, cx) != looked_in {
                found.quiet = None;
            }
            apply(ws, found, window, cx);
            checked(cx);
        });
    })
    .detach();
}

/// Whether the first document can still wait. Creating it holds up the window for a moment, so
/// the chat comes first, unless a message or a page needs a plugin now.
fn page_can_wait(cx: &App) -> bool {
    let first = get(cx).is_none_or(|h| h.next_id == 1 && h.open_next.is_none());
    let message = cx
        .try_global::<crate::globals::ProtocolClientGlobal>()
        .is_some_and(|g| g.0.has_waiting());
    first && !message && !crate::bootstrap::start_marks::ready(cx)
}

fn checked(cx: &mut App) {
    with(cx, |host| host.checking = false);
    send::pump(cx);
}

fn apply(ws: &mut WingsWorkspace, found: store::Found, window: &mut Window, cx: &mut Cx<'_>) {
    let decisions = json!(found.decisions);
    let running = with(cx, |host| {
        host.root_watch.clone_from(&found.root_watch);
        host.delay.possible.clone_from(&found.possible_handler);
        known::update_guards(host, &found.runnable, &found.guards);
        host.noticed.extend(found.noticed.iter().cloned());
        // A changed choice is a reason to try once more.
        if !found.wanted() || (host.gave_up && host.sent_decisions != decisions) {
            (host.gave_up, host.restarts, host.waiting) = (false, 0, false);
        }
        host.is_running()
    });
    if !found.wanted() {
        if running {
            log::write("the plugin page closed: no plugin is on", cx);
        }
        rest::end_sleep(cx);
        stop(cx);
    } else if running {
        let off = |r: &store::Record| r.status == "loaded" && decisions[&r.id] == false;
        let lighter =
            get(cx).is_some_and(|h| h.sent_decisions != decisions && h.inventory.iter().any(off));
        with(cx, |host| {
            if host.sent_decisions != decisions {
                host.post("decisions", &decisions);
                host.sent_decisions = decisions;
            }
        });
        if lighter {
            rest::renew_when_free(cx);
        }
    } else if let Some((quiet, records)) = found
        .quiet
        .filter(|_| get(cx).is_none_or(|h| h.open_next.is_none()))
    {
        let owner = (window.window_handle().window_id(), cx.weak_entity());
        with(cx, |host| {
            host.owner = Some(owner);
            host.sent_decisions = decisions;
            if host.next_id == 1 {
                host.storage = found.storage;
            }
        });
        let context = rest::context(ws, cx);
        rest::fall_asleep(quiet, records, context, cx);
    } else if get(cx).is_none_or(|h| !h.unavailable && !h.waiting && !h.gave_up) {
        rest::end_sleep(cx);
        with(cx, |host| {
            // Once a document ran, the newest copy is here, perhaps not yet on disk.
            if host.next_id == 1 {
                host.storage = found.storage;
            }
        });
        start(ws, decisions, window, cx);
    }
}

/// Creates the document in this window.
fn start(ws: &mut WingsWorkspace, decisions: Value, window: &mut Window, cx: &mut Cx<'_>) {
    ws.sync_secondary_context();
    let (state, theme) = (state::snapshot(ws, cx), state::theme(ws));
    let mut first = state.clone();
    first["shown"] = json!(false);
    let boot = PluginHostBoot {
        handlers: vec![PLUGIN_HOST_HANDLER.to_owned()],
        storage: with(cx, |host| host.storage.clone()),
        decisions: decisions.clone(),
        state: first,
        theme: theme.clone(),
        version: crate::APP_VERSION.to_owned(),
    };
    let upstream: Arc<dyn PortalUpstream> = ws.secondary.upstream_arc();
    let (tx, rx) = async_channel::bounded(INBOX);
    let made = plugin_host_boot_script(&boot)
        .map_err(|e| e.to_string())
        .and_then(|script| {
            let (server, origin) = start_plugin_host_server(upstream).map_err(|e| e.to_string())?;
            let config = WebViewConfig::default();
            let options = plugin_host_overlay_options(script.clone());
            let host = || browser_host(tx.clone(), origin.clone());
            let layered = layered_view(&config, &options, host(), window, cx);
            let (mut backend, native, layer) = match layered {
                Ok(made) => (made.backend, None, Some(made.layer)),
                Err(PluginOverlayError::Unsupported) => {
                    let options = plugin_host_options(script);
                    let (mut backend, native) =
                        new_web_view_with_options(&config, &options, host(), window, cx)?;
                    backend.set_visible(false);
                    (backend, native, None)
                }
                Err(error) => return Err(error.to_string()),
            };
            backend
                .load_url(&format!("{origin}{PLUGIN_HOST_PATH}"))
                .map_err(|e| format!("{e:?}"))?;
            let view = PluginHostView::new(backend, native, Some(server));
            Ok((view, origin, layer))
        });
    let (view, origin, layer) = match made {
        Ok(made) => made,
        Err(error) => {
            log::write(&format!("cannot run here: {error}"), cx);
            return with(cx, |host| (host.unavailable, host.open_next) = (true, None));
        }
    };
    if let Some(native) = view.native_view() {
        crate::secondary::mount_native_view(native, ws.theme, cx);
    }
    let floats = layer.is_some();
    if let Some(layer) = layer {
        crate::plugin_overlay::attach(ws, layer, view.script_runner(), cx);
    }
    let seen = window.visibility().is_visible();
    let owner = (window.window_handle().window_id(), cx.weak_entity());
    let id = with(cx, |host| {
        let id = host.next_id;
        host.next_id += 1;
        host.running = Some(Running {
            view,
            id,
            origin,
            ready: false,
            startup: log::Startup::default(),
            floats,
        });
        host.owner = Some(owner);
        (host.drawn, host.sent_shown) = (false, false);
        host.sent_views = Value::Null;
        host.window_seen = seen;
        (host.sent_state, host.sent_theme) = (state, theme);
        host.sent_decisions = decisions;
        id
    });
    log::write("the plugin page started", cx);
    listen(id, rx, window, cx);
    watch_over(id, window, cx);
    log::watch_start(id, cx);
}

/// Creates the document in the transparent layer, where the platform has one.
fn layered_view(
    config: &WebViewConfig,
    options: &WebViewInitOptions,
    host: BrowserHost,
    window: &mut Window,
    cx: &mut Cx<'_>,
) -> Result<PluginOverlayWebView, PluginOverlayError> {
    #[cfg(test)]
    if let Some(make) = tests::VIEW.take() {
        return Ok(make(options, host));
    }
    new_plugin_overlay_web_view(config, options, host, window, cx)
}

fn browser_host(tx: Sender<Inbound>, origin: String) -> BrowserHost {
    let forward = move |event: &BrowserEvent| match event {
        BrowserEvent::BridgeMessage { handler, payload } if handler == PLUGIN_HOST_HANDLER => {
            let _ = tx.try_send(Inbound::Message(payload.clone()));
        }
        BrowserEvent::BridgeMessage { handler, payload } if handler == CHAT_OVERLAY_HANDLER => {
            let _ = tx.try_send(Inbound::Overlay(payload.clone()));
        }
        BrowserEvent::InitFailed { reason, .. } => {
            let _ = tx.try_send(Inbound::Failed(reason.clone()));
        }
        _ => {}
    };
    let mut host = if real_web_view_denied() {
        let mut host = BrowserHost::recording(Default::default(), Default::default(), None);
        host.on_event = std::rc::Rc::new(forward);
        host
    } else {
        BrowserHost::system(std::rc::Rc::new(forward))
    };
    // This page never goes anywhere else; links leave through `openExternal`.
    let page = format!("{origin}{PLUGIN_HOST_PATH}");
    host.block_navigation = Some(std::rc::Rc::new(move |url| url != page));
    host
}

enum Inbound {
    Message(String),
    Overlay(String),
    Failed(String),
}

fn is_current(id: u64, cx: &App) -> bool {
    get(cx)
        .and_then(|h| h.running.as_ref())
        .is_some_and(|r| r.id == id)
}

fn listen(id: u64, rx: Receiver<Inbound>, window: &mut Window, cx: &mut Cx<'_>) {
    cx.spawn_in(window, async move |weak, cx| {
        while let Ok(inbound) = rx.recv().await {
            let done = weak.update_in(cx, |ws, window, cx| {
                if !is_current(id, cx) {
                    return true;
                }
                match inbound {
                    Inbound::Message(raw) => calls::handle(ws, id, &raw, window, cx),
                    Inbound::Overlay(raw) => {
                        crate::plugin_overlay::handle_message(ws, &raw, window, cx);
                    }
                    Inbound::Failed(reason) => {
                        log::write(&format!("cannot run here: {reason}"), cx);
                        stop(cx);
                        with(cx, |host| host.unavailable = true);
                    }
                }
                false
            });
            if done.unwrap_or(true) {
                break;
            }
        }
    })
    .detach();
}

/// Restarts the document when it stops answering.
fn watch_over(id: u64, window: &mut Window, cx: &mut Cx<'_>) {
    cx.spawn_in(window, async move |weak, cx| {
        for beat in 1_u32.. {
            cx.background_executor().timer(PING_EVERY).await;
            let go_on = weak.update_in(cx, |_, window, cx| {
                if !is_current(id, cx) {
                    return false;
                }
                let open = with(cx, |host| host.running.as_mut().map(|r| r.view.ping()));
                if open.is_some_and(|open| open >= MAX_UNANSWERED) {
                    restart(window, cx);
                    return false;
                }
                if beat == STABLE_BEATS {
                    with(cx, |host| host.restarts = 0);
                }
                true
            });
            if !go_on.unwrap_or(false) {
                break;
            }
        }
    })
    .detach();
}

/// Drops a dead document and tries again later, each time waiting longer.
fn restart(window: &mut Window, cx: &mut Cx<'_>) {
    stop(cx);
    let attempt = with(cx, |host| {
        host.restarts += 1;
        host.gave_up = host.restarts > MAX_RESTARTS;
        host.waiting = !host.gave_up;
        host.restarts
    });
    send::pump(cx);
    let gone = format!("the plugin page stopped answering ({attempt} in a row)");
    if attempt > MAX_RESTARTS {
        return log::write(&format!("{gone}; giving up until a plugin is switched"), cx);
    }
    let wait = Duration::from_secs((1 << attempt).min(MAX_BACKOFF_SECS));
    log::write(&format!("{gone}; next try in {} s", wait.as_secs()), cx);
    let timer = cx.background_executor().timer(wait);
    cx.spawn_in(window, async move |weak, cx| {
        timer.await;
        let _ = weak.update_in(cx, |_, window, cx| {
            with(cx, |host| host.waiting = false);
            review(Duration::ZERO, window, cx);
        });
    })
    .detach();
}

/// Ends the document. Everything its plugins contributed goes with it, and a message that was
/// waiting for them returns to the user.
fn stop(cx: &mut App) {
    let Some(host) = get(cx) else { return };
    if !host.is_running() {
        return;
    }
    let gone = with(cx, |host| {
        if host.running.as_ref().is_some_and(|r| r.ready) {
            host.had_middleware = Some(host.contributions.middleware > 0);
        }
        host.contributions = contrib::Contributions::default();
        host.events.clear();
        host.page = None;
        host.renewal = rest::Renewal::None;
        host.inventory.clear();
        host.running.take()
    });
    // The view may be closed from inside one of its own callbacks.
    let owner = get(cx)
        .and_then(|h| h.owner.as_ref())
        .map(|(_, ws)| ws.clone());
    cx.defer(move |cx| {
        // The layer leaves before the web view it shows.
        let _ = owner.map(|ws| ws.update(cx, crate::plugin_overlay::detach));
        drop(gone);
    });
    send::lost(cx);
    // Whoever called says next what replaces the document.
    cx.defer(send::pump);
    refresh_windows(cx);
}

/// Shows changed contributions in every window.
pub(crate) fn refresh_windows(cx: &mut App) {
    cx.defer(|cx| {
        let windows = cx.windows().into_iter();
        let mut changed = false;
        for window in windows.filter_map(|w| w.downcast::<WingsWorkspace>()) {
            let _ = window.update(cx, |ws, _, cx| {
                changed |= contrib::project(ws, cx);
                if changed {
                    cx.notify();
                }
            });
        }
    });
}

/// A watched plugin file or folder changed.
pub(crate) fn file_changed(event: &WatchChangeEvent, cx: &mut App) {
    let Some(host) = get(cx) else { return };
    let new_folder = host.root_watch.as_deref() == Some(event.id.as_str())
        || (host.asleep.is_some() && store::is_plugin_file(&event.id));
    let payload = json!({ "id": event.id, "path": event.path, "url": event.url });
    with(cx, |host| host.post("previewFileChanged", &payload));
    if new_folder {
        review_soon(cx);
    }
}

/// Reviews from the first open window once the change on disk has settled.
pub(crate) fn review_soon(cx: &mut App) {
    cx.defer(|cx| {
        let mut windows = cx.windows().into_iter();
        if let Some(window) = windows.find_map(|w| w.downcast::<WingsWorkspace>()) {
            let _ = window.update(cx, |_, window, cx| review(SETTLE, window, cx));
        }
    });
}

/// Copies gateway events to plugins that listen for their type.
pub(crate) fn forward_events(events: &[Event], cx: &mut App) {
    if get(cx).is_none_or(|host| host.events.is_empty()) {
        return;
    }
    with(cx, |host| {
        for mut event in events {
            while let Event::Agent { event: inner, .. } = event {
                event = inner;
            }
            if let Event::Notification { method, params } = event
                && method == "event"
                && let Some(kind) = params.get("type").and_then(Value::as_str)
                && (host.events.contains(kind) || host.events.contains("*"))
            {
                host.post("event", params);
            }
        }
    });
}

/// Runs what a plugin attached to one of its native items.
pub(crate) fn invoke(area: &str, plugin: &str, id: &str, cx: &mut App) {
    let target = json!({ "area": area, "pluginId": plugin, "id": id });
    with(cx, |host| host.post("invoke", &target));
}
