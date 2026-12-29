use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use gpui::{BorrowAppContext, Context, TestAppContext, VisualTestContext, Window, WindowHandle};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_protocol::api::{Command, Event};
use wings_protocol::core::{Client, Phase};
use wings_shell::model::{NavDestination, ShellAction};
use wings_webview::embed::PluginHostView;
use wings_webview::plugin_overlay::{
    OverlayVisibility, PluginOverlayWebView, RecordingOverlayLayer,
};
use wings_webview::{BrowserHost, RecordingWebView, WebViewConfig, WebViewInitOptions};

use super::{PluginHost, Running, apply, calls, get, known, store, with};
use crate::globals::{ProtocolClientGlobal as Pcg, register_globals, webview_count};
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{RuntimeOptions, install_test_guards};

type MakeView = Box<dyn FnOnce(&WebViewInitOptions, BrowserHost) -> PluginOverlayWebView>;

thread_local! {
    /// Replaces the next document's view, so a test keeps hold of it.
    pub(super) static VIEW: Cell<Option<MakeView>> = const { Cell::new(None) };
}

thread_local! {
    /// Plugin and settings folders to use instead of none.
    pub(super) static DIRS: RefCell<Option<(PathBuf, PathBuf)>> = const { RefCell::new(None) };
    static SCANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// How often [`super::review`] looked at the disk.
pub(crate) fn scans() -> usize {
    SCANS.get()
}

/// What [`super::review`] does to look at the disk.
pub(super) fn scan(context: String) -> Box<dyn FnOnce() -> Option<store::Found> + Send> {
    SCANS.set(SCANS.get() + 1);
    match DIRS.with_borrow(Option::clone) {
        Some((root, config)) => Box::new(move || Some(store::scan_in(&root, &config, &context))),
        None => Box::new(move || store::scan(&context)),
    }
}

#[path = "plugin_host_live_tests.rs"]
mod live_page;

#[cfg(unix)]
#[path = "plugin_host_device_tests.rs"]
mod device_tests;

/// An online window with a plugin document that records what it is told.
pub(super) struct Live {
    pub(super) cx: VisualTestContext,
    window: WindowHandle<WingsWorkspace>,
    page: RecordingWebView,
    /// Number of the running document.
    id: u64,
    rx: UnboundedReceiver<Command>,
}

fn online(cx: &mut TestAppContext) -> (WindowHandle<WingsWorkspace>, UnboundedReceiver<Command>) {
    install_test_guards();
    let (tx, rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.phase = Phase::Online;
    client.tabs[0].chat.id = "sess-1".into();
    client.tabs[0].chat.stored = "sess-1".into();
    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        cx.set_global(Pcg(client));
    });
    (cx.add_window(workspace), rx)
}

fn workspace(w: &mut Window, cx: &mut Context<WingsWorkspace>) -> WingsWorkspace {
    let mut ws = WingsWorkspace::new_for_options(RuntimeOptions::default(), w, cx);
    ws.connection_mode = ConnectionMode::Connected;
    ws.project_client_now(cx);
    super::attach(&ws, w, cx);
    ws
}

/// A window whose plugin document still loads its plugins.
pub(super) fn starting(cx: &mut TestAppContext) -> Live {
    let (window, rx) = online(cx);
    starting_in(window, rx, cx)
}

fn starting_in(
    window: WindowHandle<WingsWorkspace>,
    rx: UnboundedReceiver<Command>,
    cx: &mut TestAppContext,
) -> Live {
    let recorder = BrowserHost::recording(Default::default(), Default::default(), None);
    let page = RecordingWebView::new(&WebViewConfig::default(), recorder);
    let view = PluginHostView::new(Box::new(page.clone()), None, None);
    let mut live = Live {
        cx: VisualTestContext::from_window(window.into(), cx),
        window,
        page,
        id: 7,
        rx,
    };
    live.edit(|_, window, cx| {
        let owner = (window.window_handle().window_id(), cx.weak_entity());
        with(cx, |host| {
            host.running = Some(Running {
                view,
                id: 7,
                origin: "http://127.0.0.1:1".into(),
                ready: false,
                startup: super::log::Startup::default(),
                floats: false,
            });
            (host.owner, host.next_id) = (Some(owner), 8);
            host.checking = false;
        });
        super::send::pump(cx);
    });
    live.requests();
    live
}

/// Like [`starting`], with a document that finished loading its plugins.
pub(super) fn live(cx: &mut TestAppContext) -> Live {
    let mut live = starting(cx);
    live.report(json!({ "op": "ready" }));
    live
}

impl Live {
    pub(super) fn edit<R>(
        &mut self,
        f: impl FnOnce(&mut WingsWorkspace, &mut Window, &mut Context<WingsWorkspace>) -> R,
    ) -> R {
        let out = self.window.update(&mut self.cx, f).expect("window");
        self.cx.run_until_parked();
        out
    }

    pub(super) fn second_window(&mut self) -> WindowHandle<WingsWorkspace> {
        let window = self.cx.cx.add_window(workspace);
        self.cx.run_until_parked();
        window
    }

    /// Delivers a message from the document.
    pub(super) fn report(&mut self, payload: Value) {
        let raw = json!({ "type": "guest.pluginHost", "payload": payload }).to_string();
        let id = self.id;
        self.edit(|ws, window, cx| calls::handle(ws, id, &raw, window, cx));
    }

    /// Follows a document that replaced the first one.
    pub(super) fn follow(&mut self) {
        self.id = self.edit(|_, _, cx| {
            get(cx)
                .and_then(|h| h.running.as_ref())
                .expect("running")
                .id
        });
    }

    pub(super) fn is_running(&mut self) -> bool {
        self.edit(|_, _, cx| get(cx).is_some_and(PluginHost::is_running))
    }

    /// Payloads of every `kind` message the document received.
    pub(super) fn posted(&self, kind: &str) -> Vec<Value> {
        let calls = self.page.calls();
        let raw = calls.iter().filter_map(|call| {
            let (_, tail) = call.split_once("__wingsPluginHostRecv(")?;
            let text: String = serde_json::from_str(tail.strip_suffix(')')?).ok()?;
            serde_json::from_str::<Value>(&text).ok()
        });
        raw.filter(|m| m["type"] == kind)
            .map(|m| m["payload"].clone())
            .collect()
    }

    pub(super) fn requests(&mut self) -> Vec<(String, Value)> {
        let mut out = Vec::new();
        while let Ok(command) = self.rx.try_recv() {
            if let Command::Rpc { method, params, .. } = command {
                out.push((method, params));
            }
        }
        out
    }

    pub(super) fn draw(&mut self) {
        self.cx.update(|window, _| window.refresh());
        self.cx.run_until_parked();
        self.cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        self.cx.run_until_parked();
    }

    pub(super) fn wait(&mut self, time: Duration) {
        self.cx.executor().advance_clock(time);
        self.cx.run_until_parked();
    }
}

fn found(wanted: bool) -> store::Found {
    store::Found {
        runnable: wanted.then(|| "some".to_owned()).into_iter().collect(),
        ..store::Found::default()
    }
}

#[gpui::test]
fn no_plugin_means_no_web_view(cx: &mut TestAppContext) {
    let (window, _rx) = online(cx);
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    cx.run_until_parked();
    let update = window.update(&mut cx, |ws, window, cx| {
        apply(ws, found(false), window, cx);
        assert!(get(cx).is_none_or(|h| !h.is_running()));
        // One that may be on starts the document, apart from the settings page's slot.
        apply(ws, found(true), window, cx);
        assert!(get(cx).is_some_and(PluginHost::is_running));
        assert_eq!(webview_count(cx), 0);
        // The last one switched off ends it.
        apply(ws, found(false), window, cx);
        assert!(get(cx).is_some_and(|h| !h.is_running()));
    });
    update.expect("window");
}

#[gpui::test]
fn native_items_come_and_go_with_the_document(cx: &mut TestAppContext) {
    let mut live = live(cx);
    live.report(json!({
        "op": "contributions",
        "nav": [{ "pluginId": "p", "id": "n", "label": "Board", "route": "/board", "icon": "project" }],
        "titlebar": [{ "pluginId": "p", "id": "t", "area": "titleBar.right", "text": "Tool", "clickable": true }],
        "status": [{ "pluginId": "p", "id": "s", "side": "left", "text": "3 left", "clickable": true }],
        "palette": [{ "pluginId": "p", "id": "c", "label": "Do it", "detail": "now", "keywords": ["zebra"] }],
        "routes": [{ "path": "/board" }],
        "settings": [{ "pluginId": "p", "id": "x", "label": "P options" }],
    }));
    let row = live.edit(|ws, _, _| {
        assert_eq!(ws.shell.plugin_nav_items[0].label, "Board");
        assert_eq!(ws.shell.plugin_titlebar_tools[0].label, "Tool");
        assert_eq!(ws.shell.status_bar.plugin_status_items[0].text, "3 left");
        let hits = wings_shell::command_rank::rank_commands(&ws.shell.commands, "zebra", None);
        assert_eq!((hits.len(), hits[0].label.as_str()), (1, "Do it"));
        hits[0].id.clone()
    });
    live.edit(|ws, window, cx| {
        for action in [
            ShellAction::RunCommand(row),
            ShellAction::InvokePluginStatus {
                plugin_id: "p".into(),
                item_id: "s".into(),
            },
            ShellAction::InvokePluginTitlebarTool {
                plugin_id: "p".into(),
                item_id: "t".into(),
            },
        ] {
            ws.handle_shell_action(action, window, cx);
        }
    });
    let invoked = live.posted("invoke");
    let areas: Vec<_> = invoked.iter().filter_map(|i| i["area"].as_str()).collect();
    assert_eq!(areas[..2], ["palette", "statusBar.left"]);
    assert!(areas.contains(&"titleBar.right"), "{areas:?}");

    // Its page opens in the document, never in the settings page's web view.
    live.edit(|ws, window, cx| {
        ws.handle_shell_action(
            ShellAction::OpenPluginRoute("/board?tab=1".into()),
            window,
            cx,
        );
        assert_eq!(ws.shell.active_nav, NavDestination::Plugins);
        assert_eq!(webview_count(cx), 0);
    });
    assert_eq!(live.posted("page"), [json!({ "route": "/board?tab=1" })]);
    live.report(json!({ "op": "closePage" }));
    live.edit(|ws, _, _| assert_eq!(ws.shell.active_nav, NavDestination::Chats));
    assert_eq!(live.posted("page").last(), Some(&Value::Null));

    live.cx.update(|_, cx| super::stop(cx));
    live.edit(|ws, _, _| {
        assert!(ws.shell.plugin_nav_items.is_empty() && ws.shell.plugin_titlebar_tools.is_empty());
        assert!(ws.shell.status_bar.plugin_status_items.is_empty());
        assert!(
            ws.shell
                .commands
                .iter()
                .all(|c| !c.id.starts_with("plugin:"))
        );
    });
}

#[gpui::test]
fn requests_are_answered_and_the_rest_refused(cx: &mut TestAppContext) {
    let mut live = live(cx);
    live.report(json!({ "op": "rpc", "id": "1", "method": "ping", "params": { "a": 1 } }));
    let asked = live.requests();
    assert_eq!((asked[0].0.as_str(), &asked[0].1["a"]), ("ping", &json!(1)));
    let id = live.edit(|_, _, cx| {
        // Request ids count up from the client's own; the newest one is ours.
        cx.global::<Pcg>().0.last_request_id()
    });
    live.edit(|_, _, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Result {
                id,
                result: Ok(json!({ "pong": true })),
            });
        });
    });
    let api = json!({ "path": "/api/plugins/p/x", "connectionId": "someone-else" });
    live.report(json!({ "op": "api", "id": "5", "request": api }));
    let socket = json!({ "pluginId": "p", "path": "/x", "connectionId": "someone-else" });
    live.report(json!({ "op": "pluginSocket", "id": "6", "target": socket }));
    live.report(json!({ "op": "bridge", "id": "2", "method": "connections.list", "args": [] }));
    live.report(json!({ "op": "bridge", "id": "3", "method": "trashPath", "args": ["/x"] }));
    live.report(json!({ "op": "openExternal", "id": "4", "url": "file:///etc/passwd" }));
    let replies = live.posted("reply");
    let by_id = |id: &str| {
        replies
            .iter()
            .find(|r| r["id"] == id)
            .cloned()
            .unwrap_or_default()
    };
    assert_eq!(by_id("1")["value"], json!({ "pong": true }));
    for refused in ["2", "3", "4", "5", "6"] {
        assert_eq!(by_id(refused)["ok"], false, "{refused}");
    }
}

#[gpui::test]
fn state_and_events_reach_the_document_only_when_they_change(cx: &mut TestAppContext) {
    let mut live = live(cx);
    live.edit(|_, _, cx| cx.notify());
    let before = live.posted("state").len();
    live.edit(|_, _, cx| cx.notify());
    assert_eq!(live.posted("state").len(), before, "nothing changed");
    live.edit(|_, _, cx| {
        cx.update_global::<Pcg, _>(|g, _| g.0.tabs[0].chat.busy = true);
        cx.notify();
    });
    let state = live.posted("state").pop().expect("state");
    assert_eq!(state["busyBySession"], json!({ "sess-1": true }));
    assert_eq!(
        (&state["busy"], &state["gateway"]),
        (&json!(true), &json!("open"))
    );

    let event = |kind: &str| Event::Notification {
        method: "event".into(),
        params: json!({ "type": kind, "payload": {} }),
    };
    let events = [event("message.delta"), event("other")];
    live.cx.update(|_, cx| super::forward_events(&events, cx));
    assert!(live.posted("event").is_empty(), "nobody listens");
    live.report(json!({ "op": "events", "types": ["message.delta"] }));
    live.cx.update(|_, cx| super::forward_events(&events, cx));
    assert_eq!(live.posted("event").len(), 1);
}

#[gpui::test]
fn closing_the_window_ends_the_document(cx: &mut TestAppContext) {
    let mut live = live(cx);
    live.edit(|_, window, _| window.remove_window());
    let running = live
        .cx
        .cx
        .update(|cx| get(cx).is_some_and(PluginHost::is_running));
    assert!(!running);
}

#[gpui::test]
fn a_dead_document_is_replaced_later_each_time_and_finally_given_up(cx: &mut TestAppContext) {
    let mut live = live(cx);
    let running =
        |live: &mut Live| live.edit(|_, _, cx| get(cx).is_some_and(PluginHost::is_running));
    for attempt in 1..=super::MAX_RESTARTS {
        live.edit(|_, window, cx| super::restart(window, cx));
        assert!(!running(&mut live));
        let wait = Duration::from_secs((1 << attempt).min(super::MAX_BACKOFF_SECS));
        live.wait(wait - Duration::from_millis(10));
        let waiting = live.edit(|_, _, cx| get(cx).is_some_and(|h| h.waiting));
        assert!(waiting, "attempt {attempt} came early");
        live.wait(Duration::from_millis(20));
        // What the disk check decides once a plugin is found.
        live.edit(|ws, window, cx| apply(ws, found(true), window, cx));
        assert!(running(&mut live), "attempt {attempt}");
    }
    live.edit(|_, window, cx| super::restart(window, cx));
    live.edit(|ws, window, cx| apply(ws, found(true), window, cx));
    assert!(!running(&mut live), "given up");
    live.edit(|ws, window, cx| {
        let mut changed = found(true);
        changed.decisions.insert("other".into(), true);
        apply(ws, changed, window, cx);
    });
    assert!(running(&mut live), "a changed choice tries again");
}

#[gpui::test]
fn a_document_that_stops_answering_is_dropped(cx: &mut TestAppContext) {
    let mut live = live(cx);
    live.edit(|_, window, cx| super::watch_over(7, window, cx));
    (0..8).for_each(|_| live.page.push_script_result(Err("process ended".into())));
    for _ in 0..=super::MAX_UNANSWERED {
        live.wait(super::PING_EVERY);
    }
    live.edit(|_, _, cx| {
        let host = get(cx).expect("host");
        assert!(!host.is_running() && host.waiting && host.restarts == 1);
    });
}

/// Starts the document the way the app does, keeping its view and layer.
fn start_layered(live: &mut Live) -> RecordingOverlayLayer {
    let layer = RecordingOverlayLayer::default();
    let (page, own) = (Rc::new(RefCell::new(None)), layer.clone());
    let made = Rc::clone(&page);
    VIEW.set(Some(Box::new(move |options, host| {
        let backend = RecordingWebView::with_options(&WebViewConfig::default(), options, host);
        *made.borrow_mut() = Some(backend.clone());
        PluginOverlayWebView {
            layer: Box::new(own),
            backend: Box::new(backend),
        }
    })));
    live.edit(|ws, window, cx| apply(ws, found(true), window, cx));
    live.page = page
        .borrow_mut()
        .take()
        .expect("the document uses the layer");
    live.id = live.edit(|_, _, cx| {
        get(cx)
            .and_then(|h| h.running.as_ref())
            .expect("running")
            .id
    });
    layer
}

fn overlay(live: &mut Live, message: Value) {
    let raw = message.to_string();
    live.edit(|ws, window, cx| crate::plugin_overlay::handle_message(ws, &raw, window, cx));
    live.draw();
}

#[gpui::test]
fn the_document_draws_over_the_chat_and_its_pages_cover_the_stage(cx: &mut TestAppContext) {
    let mut live = live(cx);
    live.edit(|_, _, cx| super::stop(cx));
    let layer = start_layered(&mut live);
    let log = || layer.0.borrow().clone();
    live.report(json!({ "op": "contributions", "routes": [{ "path": "/board" }], "overlay": 1 }));
    live.draw();
    assert_eq!(
        log().visibility,
        OverlayVisibility::Parked,
        "nothing drawn yet"
    );
    overlay(
        &mut live,
        json!({ "type": "demand", "used": true, "activity": false }),
    );
    let spot = [10.0, 10.0, 40.0, 40.0];
    overlay(&mut live, json!({ "type": "regions", "regions": [spot] }));
    let chat = log();
    assert_eq!(
        (chat.visibility, chat.regions),
        (OverlayVisibility::Shown, vec![spot])
    );

    let open = ShellAction::OpenPluginRoute("/board".into());
    live.edit(|ws, window, cx| ws.handle_shell_action(open, window, cx));
    live.draw();
    live.draw();
    let page = log();
    let frame = page.frame.expect("frame");
    let all = [0.0, 0.0, frame.size.width.into(), frame.size.height.into()];
    assert_eq!(
        (page.visibility, page.regions),
        (OverlayVisibility::Shown, vec![all])
    );
    // What overlays report meanwhile must not open holes in the page.
    overlay(&mut live, json!({ "type": "regions", "regions": [] }));
    assert_eq!(log().regions, [all]);

    live.report(json!({ "op": "closePage" }));
    live.draw();
    live.draw();
    assert!(log().regions.is_empty());
    assert_eq!(log().frame, chat.frame);

    live.edit(|_, window, cx| super::restart(window, cx));
    live.edit(|ws, _, _| {
        assert!(
            !crate::plugin_overlay::is_attached(ws),
            "gone with the page"
        )
    });
}

/// What the document was last told about being on screen.
fn told_shown(live: &Live) -> Option<Value> {
    live.posted("shown").last().cloned()
}

#[gpui::test]
fn frames_run_only_while_the_document_is_on_screen(cx: &mut TestAppContext) {
    let mut live = live(cx);
    live.edit(|_, _, cx| super::stop(cx));
    start_layered(&mut live);
    live.draw();
    assert_eq!(told_shown(&live), None, "starts slowed down");
    overlay(
        &mut live,
        json!({ "type": "demand", "used": true, "activity": false }),
    );
    assert_eq!(told_shown(&live), Some(json!(true)));

    let menu = |live: &mut Live, open: bool| {
        live.edit(|ws, _, cx| {
            ws.shell.command_palette_open = open;
            cx.notify();
        });
        live.draw();
        told_shown(live)
    };
    assert_eq!(menu(&mut live, true), Some(json!(false)), "covered");
    assert_eq!(menu(&mut live, false), Some(json!(true)));

    // A minimized or fully covered window draws no frame that could tell.
    live.edit(|_, _, cx| {
        super::with(cx, |host| {
            host.window_seen = false;
            host.tell_shown();
        });
    });
    assert_eq!(told_shown(&live), Some(json!(false)));
}

#[gpui::test]
fn moving_overlays_do_not_repaint_the_app(cx: &mut TestAppContext) {
    let mut live = live(cx);
    live.edit(|_, _, cx| super::stop(cx));
    let layer = start_layered(&mut live);
    live.draw();
    overlay(
        &mut live,
        json!({ "type": "demand", "used": true, "activity": true }),
    );
    let repaints = Rc::new(Cell::new(0));
    let seen = Rc::clone(&repaints);
    let ws = live.edit(|_, _, cx| cx.entity());
    let _watch = live
        .cx
        .update(|_, cx| cx.observe(&ws, move |_, _| seen.set(seen.get() + 1)));
    for x in 0..50_u8 {
        let message = json!({ "type": "regions", "regions": [[x, 10, 60, 60]] }).to_string();
        live.edit(|ws, window, cx| crate::plugin_overlay::handle_message(ws, &message, window, cx));
    }
    assert_eq!(layer.0.borrow().regions, [[49.0, 10.0, 60.0, 60.0]]);
    assert_eq!(repaints.get(), 0);
}

fn commands(raw: &[(&str, &str)]) -> Value {
    let row =
        |(plugin, label): &(&str, &str)| json!({ "pluginId": plugin, "id": "go", "label": label });
    raw.iter().map(row).collect()
}

fn names(live: &mut Live, all: &[(&str, &str)]) {
    let record = |(id, name): &(&str, &str)| json!({ "id": id, "name": name, "status": "loaded" });
    let records: Vec<_> = all.iter().map(record).collect();
    live.report(json!({ "op": "inventory", "records": records }));
}

fn rows(live: &mut Live) -> Vec<(String, Option<String>)> {
    live.edit(|ws, _, _| {
        let own = ws
            .shell
            .commands
            .iter()
            .filter(|c| c.id.starts_with("plugin:"));
        own.map(|c| (c.label.clone(), c.category.clone())).collect()
    })
}

#[gpui::test]
fn twin_commands_name_their_plugin(cx: &mut TestAppContext) {
    let mut live = live(cx);
    let palette = commands(&[("a", "Play"), ("b", "Play"), ("b", "Stop")]);
    names(&mut live, &[("a", "Bird"), ("b", "Bird")]);
    live.report(json!({ "op": "contributions", "palette": palette }));
    let some = |s: &str| Some(s.to_owned());
    let same_name = [
        ("Play".to_owned(), some("Bird (a)")),
        ("Play".to_owned(), some("Bird (b)")),
        ("Stop".to_owned(), None),
    ];
    assert_eq!(rows(&mut live), same_name);
    names(&mut live, &[("a", "Bird"), ("b", "Plane")]);
    let shown: Vec<_> = rows(&mut live).into_iter().filter_map(|r| r.1).collect();
    assert_eq!(shown, ["Bird", "Plane"]);
}

#[gpui::test]
fn a_command_without_anything_to_see_says_so_once(cx: &mut TestAppContext) {
    let mut live = live(cx);
    names(&mut live, &[("old", "Icarus"), ("fine", "Fine")]);
    let palette = commands(&[("old", "Play Icarus"), ("fine", "Go")]);
    live.report(json!({ "op": "contributions", "palette": palette, "undrawn": ["old"] }));
    let run = |live: &mut Live, plugin: &str| {
        let id = format!("plugin:run:{plugin}:go");
        live.edit(|ws, w, cx| ws.handle_shell_action(ShellAction::RunCommand(id), w, cx));
        live.edit(|ws, _, _| {
            let shown = ws.shell.toasts.iter();
            let words = Some(super::contrib::UNDRAWN_NOTICE);
            let notice = |t: &&wings_shell::model::ToastItem| t.message.as_deref() == words;
            shown.filter(notice).count()
        })
    };
    assert_eq!(run(&mut live, "fine"), 0);
    assert_eq!(run(&mut live, "old"), 1);
    assert_eq!(run(&mut live, "old"), 1, "only the first time");
    let ran = live.posted("invoke");
    assert_eq!(ran.len(), 3, "the commands still run");
}

#[gpui::test]
fn the_app_log_explains_plugins_without_their_words(cx: &mut TestAppContext) {
    let mut live = live(cx);
    super::log::LINES.take();
    let decisions = json!({ "chosen": true, "refused": false });
    live.edit(|_, _, cx| super::with(cx, |h| h.sent_decisions = decisions));
    let record = |id: &str, status: &str| json!({ "id": id, "name": id, "status": status });
    let mut pack = record("pack", "disabled");
    pack["packageName"] = json!("pack");
    let mut thrown = record("thrown", "error");
    thrown["error"] = json!("private exception: /path/to/data");
    let mut broken = record("broken", "error");
    broken["error"] = json!("Unexpected token at https://u:pw@x.test/a?token=abc");
    let loading: Vec<_> = ["plain", "chosen"].map(|id| record(id, "disabled")).into();
    live.report(json!({ "op": "inventory", "records": loading }));
    let records = [
        record("plain", "loaded"),
        record("chosen", "loaded"),
        record("refused", "disabled"),
        record("shy", "disabled"),
        pack,
        thrown,
        broken,
    ];
    live.report(json!({ "op": "inventory", "records": records }));
    live.report(json!({ "op": "log", "text": "my private message" }));
    live.report(json!({ "op": "storage", "changes": { "hermes.plugin.x.k": "stored secret" } }));
    for _ in 0..2 {
        live.report(json!({ "op": "contributions", "unsupported": ["panes"] }));
    }
    live.wait(Duration::from_secs(2));
    live.edit(|_, window, cx| super::restart(window, cx));
    let lines = super::log::LINES.take();
    let has = |part: &str| lines.iter().filter(|l| l.contains(part)).count();
    for part in [
        "plain is on: no choice was made",
        "chosen is on: switched on by the user",
        "refused is off: switched off by the user",
        "shy is off by its own default",
        "pack is off: installed, not switched on yet",
        "broken did not load: Unexpected token",
        "panes",
        "stopped answering (1 in a row); next try in 2 s",
    ] {
        assert_eq!(has(part), 1, "{part}: {lines:#?}");
    }
    for secret in ["private", "stored", "pw@", "abc", "plain is off"] {
        assert_eq!(has(secret), 0, "{secret}: {lines:#?}");
    }
}

#[gpui::test]
fn a_switch_on_the_plugins_page_looks_at_the_disk_again(cx: &mut TestAppContext) {
    let mut live = live(cx);
    let disk = store::tests::Disk::new();
    disk.plugin("radio");
    DIRS.set(Some((disk.root.clone(), disk.config.clone())));
    disk.decide(json!({ "radio": false }));
    let message = json!({ "type": "guest.bridgeCall", "payload": {
        "id": "1", "method": "pluginDecisions.write", "args": [{ "radio": false }] } });
    let raw = message.to_string();
    live.edit(|ws, _, cx| assert!(super::answer_settings_loader(ws, &raw, cx).is_none()));
    live.wait(super::SETTLE);
    let on = live.edit(|_, _, cx| get(cx).is_some_and(PluginHost::is_running));
    DIRS.set(None);
    assert!(!on, "the last plugin is off, so the page is gone at once");
    live.edit(|ws, _, _| assert!(!crate::plugin_overlay::is_attached(ws)));
}

/// Keep discovery pending so the normal delay timer and the explicit
/// per-message action can be exercised from a mounted workspace.
pub(crate) fn hold_discovery(cx: &mut gpui::App) {
    with(cx, |host| {
        host.checking = true;
        host.delay.possible = Some("filter".into());
    });
    super::send::pump(cx);
}
