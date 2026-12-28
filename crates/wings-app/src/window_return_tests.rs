//! Mounted Open in New Window vs explicit moves. All transport is recorded in memory.
use super::handles;
use crate::bootstrap::install_app_menus;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
use crate::runtime::{Inbox, RuntimeHandle, Wake};
use crate::workspace::{ConnectionMode, WingsWorkspace as Ws, draft_store::displayed_view_id};
use crate::{RuntimeOptions, install_test_guards};
use gpui::{
    Focusable, Modifiers, MouseButton, ScrollDelta, ScrollEvent, ScrollSource, TestAppContext,
    TouchPhase, VisualTestContext as V, WindowHandle, point, size,
};
use serde_json::{Value, json};
use std::sync::mpsc;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_platform::services;
use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::core::{Chat, Phase, ReplyTo, ReplyToAuthor, Session};
use wings_transcript::model::TranscriptAction;
use wings_ui::scale::px;

#[path = "window_return_close_tests.rs"]
mod close_tests;
#[path = "window_return_extra_tests.rs"]
mod extra;
#[path = "window_return_routes_tests.rs"]
mod routes_tests;
#[path = "window_storm_tests.rs"]
mod storm_tests;

const ROOT: &str = "http://127.0.0.1:0";
const TINY: &str = "portal-tab-tiny";
const LONG: &str = "portal-tab-long";
const ROW: &str = "sidebar-chat-row-long";
const SESSION_LIFECYCLE: &[&str] = &[
    "session.resume",
    "session.detach",
    "session.create",
    "prompt.submit",
];
type Win = WindowHandle<Ws>;
type Wire = UnboundedReceiver<Command>;
type Calls = Vec<(u64, String, Value)>;

fn snapshot(id: &str, sub: &str) -> Value {
    let rows = if id == "tiny" { 2 } else { 48 };
    let messages: Vec<_> = (1..=rows)
        .map(|n| {
            json!({
                "role": if n % 2 == 0 { "assistant" } else { "user" },
                "row_id": 1000 + n,
                "content": format!("{id} harbor {n:03}")
            })
        })
        .collect();
    json!({
        "session_id": format!("rt-{id}"),
        "stored_session_id": id,
        "subscription_id": sub,
        "messages": messages,
        "running": false,
        "execution_generation": 7,
        "last_sequence": 20,
        "replay_epoch": format!("e-{id}")
    })
}

fn take(wire: &mut Wire, stage: &str) -> Calls {
    let mut calls = vec![];
    let mut probes = 0;
    while let Ok(cmd) = wire.try_recv() {
        match cmd {
            Command::ProbeLiveness => probes += 1,
            Command::Rpc {
                id, method, params, ..
            } => calls.push((id, method, params)),
            _ => panic!("unexpected non-RPC command at {stage}"),
        }
    }
    println!("{stage} probes={probes} calls={calls:?}");
    calls
}

fn no_session_io(wire: &mut Wire, stage: &str) {
    let calls = take(wire, stage);
    let bad: Vec<_> = calls
        .iter()
        .filter(|(_, m, _)| SESSION_LIFECYCLE.contains(&m.as_str()))
        .collect();
    assert!(bad.is_empty(), "unexpected session RPC at {stage}: {bad:?}");
}

struct Rig {
    a: Win,
    wire: Wire,
    events: mpsc::Sender<Event>,
    wake: Wake,
}

impl Rig {
    fn new(cx: &mut TestAppContext) -> Self {
        Self::with_tabs(cx, &["tiny", "long"])
    }

    fn new_raw(cx: &mut TestAppContext) -> (Self, Calls) {
        Self::with_tabs_raw(cx, &["tiny", "long"])
    }

    fn with_tabs(cx: &mut TestAppContext, ids: &[&str]) -> Self {
        Self::with_tabs_raw(cx, ids).0
    }

    fn with_tabs_raw(cx: &mut TestAppContext, ids: &[&str]) -> (Self, Calls) {
        install_test_guards();
        let (tx, mut wire) = unbounded_channel();
        let (events, inbox, ready) = Inbox::for_test();
        let wake = inbox.wake.clone();
        let (_, _, broker) =
            services::Signal::default().wrap((unbounded_channel().0, mpsc::channel().1), || {});
        let rt = RuntimeHandle::from_parts(tx, inbox, ready, broker);
        let opts = RuntimeOptions {
            fixture_mode: false,
            ..Default::default()
        };
        cx.update(|cx| {
            register_globals(cx, opts.clone(), Some(rt));
            install_app_menus(cx);
            let c = &mut cx.global_mut::<Pcg>().0;
            c.connect(Connection {
                url: ROOT.into(),
                profile: "default".into(),
                ..Default::default()
            });
            assert!(matches!(wire.try_recv(), Ok(Command::Connect(_))));
            c.event(Event::Connecting(ROOT.into()));
            c.event(Event::Connected);
            assert_eq!(c.phase, Phase::Online);
            for (idx, id) in ids.iter().enumerate() {
                if idx > 0 {
                    c.new_tab();
                }
                let title = if *id == "tiny" { "Tiny" } else { "Long" };
                c.chat = Chat::snapshot(&snapshot(id, &format!("sub-{id}")));
                c.chat.title = title.into();
                c.sessions.push(Session {
                    id: (*id).into(),
                    title: title.into(),
                    detail: String::new(),
                    active_at: 12345.,
                    busy: false,
                });
            }
            assert_eq!(c.tabs.len(), ids.len());
        });
        let a = cx.open_window(size(px(1280.), px(760.)), |w, cx| {
            let mut ws = Ws::from_loaded(
                LoadedWorkspace::empty(None),
                ConnectionMode::Connected,
                opts,
                cx,
            );
            ws.sync_live_after(w, cx);
            ws.start_live_pump(w, cx);
            ws.shell.toasts.clear();
            ws.focus_composer(w, cx);
            ws
        });
        let mut v = activate(cx, a);
        v.simulate_accessibility_activation();
        v.run_until_parked();
        let mount = take(&mut wire, "mount");
        let expected = [ids.contains(&"tiny"), ids.contains(&"long")];
        assert_eq!(inspect(cx, a, "A start"), expected);
        if ids.contains(&"long") {
            assert!(v.debug_bounds(ROW).is_some(), "no sidebar chat");
        }
        (
            Self {
                a,
                wire,
                events,
                wake,
            },
            mount,
        )
    }

    fn send(&self, cx: &mut TestAppContext, events: impl IntoIterator<Item = Event>) {
        for event in events {
            self.events.send(event).unwrap();
        }
        self.wake.signal();
        cx.run_until_parked();
    }

    fn other(&self, cx: &mut TestAppContext) -> Win {
        let all = cx.update(|cx| handles(cx));
        assert_eq!(all.len(), 2, "expected 2 windows, got {}", all.len());
        let b = all.into_iter().find(|w| *w != self.a).unwrap();
        let mut v = V::from_window(b.into(), cx);
        v.simulate_accessibility_activation();
        v.run_until_parked();
        b
    }

    fn open(&mut self, cx: &mut TestAppContext, menu: bool) -> Win {
        let mut v = activate(cx, self.a);
        open_row(&mut v, menu);
        let b = self.other(cx);
        inspect(cx, self.a, "A after open");
        inspect(cx, b, "B after open");
        assert_eq!(session(cx, b), "long");
        no_session_io(&mut self.wire, "open");
        b
    }
}

fn activate(cx: &mut TestAppContext, win: Win) -> V {
    let mut v = V::from_window(win.into(), cx);
    v.update(|w, _| w.activate_window());
    v.run_until_parked();
    assert!(v.update(|w, _| w.is_window_active()));
    v
}

fn click(v: &mut V, id: &'static str) {
    let p = v
        .debug_bounds(id)
        .unwrap_or_else(|| panic!("missing {id}"))
        .center();
    v.simulate_mouse_move(p, None, Modifiers::none());
    v.run_until_parked();
    let hit = v.debug_bounds(id).expect(id).center();
    v.simulate_click(hit, Modifiers::none());
    v.run_until_parked();
}

fn open_row(v: &mut V, menu: bool) {
    let p = v.debug_bounds(ROW).expect(ROW).center();
    v.simulate_mouse_move(p, None, Modifiers::none());
    v.run_until_parked();
    if menu {
        click(v, "sidebar-chat-more-long");
        click(v, "sidebar-ctx-new-window");
    } else {
        v.simulate_click(
            p,
            Modifiers {
                control: true,
                shift: true,
                ..Default::default()
            },
        );
        v.run_until_parked();
    }
}

fn session(cx: &TestAppContext, win: Win) -> String {
    win.read_with(cx, |ws, _| {
        ws.workspace.active_session_id.clone().unwrap_or_default()
    })
    .unwrap()
}

fn has_tab(cx: &mut TestAppContext, win: Win, selector: &'static str) -> bool {
    V::from_window(win.into(), cx)
        .debug_bounds(selector)
        .is_some()
}

fn tab_ids(cx: &TestAppContext, win: Win) -> Vec<String> {
    win.read_with(cx, |ws, _| {
        ws.shell
            .visual_tabs()
            .into_iter()
            .map(|t| t.id.clone())
            .collect()
    })
    .unwrap()
}

fn inspect(cx: &mut TestAppContext, win: Win, stage: &str) -> [bool; 2] {
    let mut v = V::from_window(win.into(), cx);
    let painted = [TINY, LONG].map(|id| v.debug_bounds(id));
    win.update(cx, |ws, w, cx| {
        let c = &cx.global::<Pcg>().0;
        let tabs: Vec<_> = ws
            .shell
            .visual_tabs()
            .into_iter()
            .map(|t| (&t.id, &t.title, t.active))
            .collect();
        let own: Vec<_> = cx
            .global::<super::WindowTabs>()
            .windows
            .iter()
            .map(|e| (e.shown, &e.own))
            .collect();
        let tree = w
            .debug_a11y_tree_json()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .unwrap_or_default();
        let aria: Vec<_> = tree["nodes"]
            .as_object()
            .into_iter()
            .flat_map(|nodes| nodes.values())
            .filter(|n| n["aria"]["role"] == "Tab")
            .map(|n| (&n["aria"]["label"], &n["aria"]["selected"]))
            .collect();
        println!(
            "{stage} painted={:?} aria={aria:?} strip={tabs:?} displayed={:?}:{:?} fg={} offset={:?} global={}:{} (shown,own)={own:?}",
            painted.map(|b| b.is_some()),
            displayed_view_id(ws),
            ws.workspace.active_session_id,
            w.is_window_active(),
            ws.transcript_scroll.offset().y,
            c.agent_slot(),
            c.view_id
        );
    })
    .unwrap();
    painted.map(|b| b.is_some())
}

fn scroll(cx: &mut TestAppContext, a: Win) -> gpui::Pixels {
    let mut v = activate(cx, a);
    let sc = a
        .read_with(cx, |ws, _| ws.transcript_scroll.clone())
        .unwrap();
    let old = sc.offset().y;
    v.simulate_event(ScrollEvent {
        position: sc.bounds().center(),
        delta: ScrollDelta::Pixels(point(px(0.), px(840.))),
        modifiers: Modifiers::none(),
        touch_phase: TouchPhase::Moved,
        source: ScrollSource::Pointer,
    });
    v.run_until_parked();
    let y = sc.offset().y;
    assert!(y > old && y < px(0.), "{old:?} to {y:?}");
    y
}

fn quote(cx: &mut TestAppContext, win: Win, n: usize, text: &str) {
    let mut v = activate(cx, win);
    win.update(cx, |ws, w, cx| {
        let m = &ws.workspace.transcript.messages[n - 1];
        let reply = ReplyTo {
            author: ReplyToAuthor::Assistant,
            excerpt: m.content.to_string(),
            message_id: Some(m.id.clone()),
            row_id: None,
        };
        ws.handle_transcript_action_in(TranscriptAction::ReplyTo(reply), w, cx);
        assert_eq!(
            ws.workspace.composer.pending_reply.as_ref().unwrap().row_id,
            Some((1000 + n) as u64)
        );
        assert!(ws.composer_input.focus_handle(cx).is_focused(w));
    })
    .unwrap();
    v.run_until_parked();
    v.simulate_input(text);
    v.run_until_parked();
}

fn send_quote(cx: &mut TestAppContext, win: Win, wire: &mut Wire, id: &str, text: &str, n: u64) {
    let _ = take(wire, "pre-submit");
    let mut v = activate(cx, win);
    click(&mut v, "composer-send");
    let calls = take(wire, "submit");
    let submits: Vec<_> = calls
        .iter()
        .filter(|(_, m, _)| m == "prompt.submit")
        .collect();
    assert_eq!(submits.len(), 1, "expected 1 submit, got {submits:?}");
    let (_, _, p) = submits[0];
    assert_eq!(p["session_id"], format!("rt-{id}"));
    assert_eq!(p["profile"], "default");
    assert_eq!(p["text"], text);
    assert_eq!(p["reply_to"]["row_id"], 1000 + n);
    assert_eq!(p["reply_to"]["author"], "assistant");
    assert_eq!(p["reply_to"]["excerpt"], format!("{id} harbor {n:03}"));
}

fn close_tab(cx: &mut TestAppContext, win: Win, tab_sel: &'static str, close_sel: &'static str) {
    let mut v = activate(cx, win);
    let p = v.debug_bounds(tab_sel).expect(tab_sel).center();
    v.simulate_mouse_move(p, None, Modifiers::none());
    v.run_until_parked();
    click(&mut v, close_sel);
}

fn close_win(cx: &mut TestAppContext, win: Win) {
    let mut v = activate(cx, win);
    v.update(crate::window_bounds::close_window);
    cx.run_until_parked();
}

fn assert_detached(wire: &mut Wire, stage: &str, id: &str, sub: &str) {
    let calls = take(wire, stage);
    let detaches: Vec<_> = calls
        .iter()
        .filter(|(_, m, _)| m == "session.detach")
        .collect();
    assert_eq!(
        detaches.len(),
        1,
        "expected 1 detach at {stage}, got {detaches:?}"
    );
    let (_, _, p) = detaches[0];
    assert_eq!(p["session_id"], format!("rt-{id}"));
    assert_eq!(p["subscription_id"], sub);
    assert_eq!(p["profile"], "default");
}

fn noop_pump(rig: &Rig, cx: &mut TestAppContext) {
    rig.send(
        cx,
        [Event::Notification {
            method: "event".into(),
            params: json!({"type": "noop"}),
        }],
    );
}

fn cycle(cx: &mut TestAppContext, pop: Option<bool>) {
    let mut rig = Rig::new(cx);
    let a = rig.a;
    let y = scroll(cx, a);
    let b = pop.map(|menu| rig.open(cx, menu));
    let mut v = activate(cx, a);
    click(&mut v, TINY);
    let strip = inspect(cx, a, "A Tiny");
    assert_eq!(session(cx, a), "tiny");
    if let Some(b) = b {
        inspect(cx, b, "B while A Tiny");
        assert_eq!(session(cx, b), "long");
    }
    no_session_io(&mut rig.wire, "Tiny switch");
    assert_eq!(strip, [true, true], "lost return tab");
    click(&mut v, LONG);
    inspect(cx, a, "A Long again");
    assert_eq!(session(cx, a), "long");
    assert_eq!(
        a.read_with(cx, |ws, _| ws.transcript_scroll.offset().y)
            .unwrap(),
        y
    );
    if let Some(b) = b {
        inspect(cx, b, "B while A Long");
        assert_eq!(session(cx, b), "long");
    }
    no_session_io(&mut rig.wire, "return");
    quote(cx, a, 38, "froma");
    send_quote(cx, a, &mut rig.wire, "long", "froma", 38);
}

#[gpui::test]
fn plain_return(cx: &mut TestAppContext) {
    cycle(cx, None);
}

#[gpui::test]
fn menu_return(cx: &mut TestAppContext) {
    cycle(cx, Some(true));
}

#[gpui::test]
fn modified_return(cx: &mut TestAppContext) {
    cycle(cx, Some(false));
}

#[gpui::test]
fn inactive_long(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    click(&mut activate(cx, rig.a), TINY);
    assert_eq!(inspect(cx, rig.a, "A before"), [true, true]);
    let b = rig.open(cx, true);
    assert_eq!(session(cx, b), "long");
    assert_eq!(session(cx, rig.a), "tiny");
    assert_eq!(inspect(cx, rig.a, "A after"), [true, true]);
}

#[gpui::test]
fn repeat_open(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    let b = rig.open(cx, true);
    let mut v = activate(cx, rig.a);
    open_row(&mut v, false);
    let all = cx.update(|cx| handles(cx));
    for w in &all {
        inspect(cx, *w, "repeat");
    }
    no_session_io(&mut rig.wire, "repeat");
    assert_eq!(all.len(), 2, "repeat open must focus existing window");
    assert!(b.update(cx, |_, w, _| w.is_window_active()).unwrap());
}

fn close_b(cx: &mut TestAppContext, away: bool) {
    let mut rig = Rig::new(cx);
    let a = rig.a;
    let b = rig.open(cx, true);
    if away {
        click(&mut activate(cx, a), TINY);
        no_session_io(&mut rig.wire, "switch to tiny");
    }
    close_win(cx, b);
    assert_eq!(cx.update(|cx| handles(cx)), [a]);
    noop_pump(&rig, cx);
    let strip = inspect(cx, a, "after B close + pump");
    no_session_io(&mut rig.wire, "close B");
    assert_eq!(strip, [true, true], "closing B removed Long from A");
    close_tab(cx, a, LONG, "portal-tab-close-long");
    assert_detached(&mut rig.wire, "last close", "long", "sub-long");
}

#[gpui::test]
fn close_b_before_switch(cx: &mut TestAppContext) {
    close_b(cx, false);
}

#[gpui::test]
fn close_b_after_switch(cx: &mut TestAppContext) {
    close_b(cx, true);
}
