//! Late display reads belong to a window, never to the shared client's selection.
use super::*;
use crate::live_client::helpers::{focus_view_guard, restore_view_guard};
use crate::live_project::display::METHOD_DISPLAY_THUMBNAIL;
use crate::window_tabs;
use gpui::{TestAppContext, VisualTestContext, px, size};
use wings_protocol::remote_owner;

const PROFILE: &str = "default";
const PNG: &str = concat!(
    "data:image/png;base64,",
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGMQMgn7DwAClAGcHVtGXwAAAABJRU5ErkJggg=="
);
type Win = WindowHandle<WingsWorkspace>;
type Wire = UnboundedReceiver<Command>;

struct Pair {
    a: Win,
    b: Win,
    home: Wire,
    away: Option<Wire>,
}

fn window(cx: &mut TestAppContext) -> Win {
    cx.open_window(size(px(1440.), px(900.)), |_, cx| {
        WingsWorkspace::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Connected,
            RuntimeOptions::default(),
            cx,
        )
    })
}

fn connect(client: &mut Client, slot: u64) {
    for event in [Event::Connecting(String::new()), Event::Connected] {
        client.event(Event::Agent {
            slot,
            event: Box::new(event),
        });
    }
}

impl Pair {
    // Screen reads run on the home machine. Put A on another machine with the
    // very same wire profile and chat id to distinguish the two sidebar epochs.
    fn new(cx: &mut TestAppContext, across: bool, running: bool) -> Self {
        install_test_guards();
        let (tx, mut home) = unbounded_channel();
        let mut client = Client::new(tx);
        client.connect(Connection {
            url: "http://127.0.0.1:18644".into(),
            ..Default::default()
        });
        connect(&mut client, 0);
        let b_view = client.view_id;
        client.chat.stored = "chat-b".into();
        client.chat.id = "chat-b".into();
        client.chat.title = "Title B".into();
        client.draft = "draft B".into();
        let mut away = if across {
            let key = remote_owner::encode("screen-away", PROFILE);
            let conn = Connection {
                url: "http://127.0.0.1:18645".into(),
                ..Default::default()
            };
            assert!(client.open_remote_session(&key, conn, "chat-b"));
            let (slot, wire) = std::iter::from_fn(|| home.try_recv().ok())
                .find_map(|cmd| match cmd {
                    Command::Fork { slot, commands } => Some((slot, commands)),
                    _ => None,
                })
                .unwrap();
            connect(&mut client, slot);
            assert_eq!(client.profile(), key);
            assert_eq!(client.chat.stored, "chat-b");
            client.chat.id = "chat-b".into();
            Some(wire)
        } else {
            client.new_tab();
            client.chat.stored = "chat-a".into();
            client.chat.id = "chat-a".into();
            None
        };
        client.chat.title = "Title A".into();
        client.draft = "draft A".into();
        let a_view = client.view_id;
        if running {
            client.event(Event::Notification {
                method: "event".into(),
                params: json!({"type":"display.status", "payload":{"profile":PROFILE, "status":"running"}}),
            });
        }
        cx.update(|cx| {
            register_globals(cx, RuntimeOptions::default(), None);
            cx.set_global(Pcg(client));
        });
        let a = window(cx);
        a.update(cx, |ws, w, cx| ws.sync_live_after(w, cx)).unwrap();
        let b = window(cx);
        b.update(cx, |ws, w, cx| {
            ws.shell.overview_open = true;
            window_tabs::claim(b_view, cx);
            let (_, prev) = cx
                .update_global::<Pcg, _>(|g, _| focus_view_guard(&mut g.0, b_view))
                .unwrap();
            assert_eq!(prev, Some(a_view));
            window_tabs::show_apart(ws, prev, w, cx);
            cx.notify();
        })
        .unwrap();
        cx.run_until_parked();
        for (win, own, other, draft) in [
            (a, a_view, b_view, "draft A"),
            (b, b_view, a_view, "draft B"),
        ] {
            win.read_with(cx, |ws, cx| {
                assert!(ws.live.multi_window_pinned);
                assert_eq!(ws.live.last_timeline_rev.unwrap().0, own);
                assert_eq!(ws.live.tabs_elsewhere, [other].into());
                assert_eq!(ws.shell.tabs.len(), 1);
                assert!(ws.shell.tabs[0].active);
                assert_eq!(ws.composer_input.read(cx).text(), draft);
                assert_eq!(cx.global::<Pcg>().0.view_id, a_view);
            })
            .unwrap();
        }
        for wire in [&mut home].into_iter().chain(away.iter_mut()) {
            while wire.try_recv().is_ok() {}
        }
        Self { a, b, home, away }
    }

    // Enter the same dispatcher as the online sync, with its existing recording
    // transport seam. A pushed running tone skips status and asks for a frame.
    fn ask(&mut self, cx: &mut TestAppContext, method: &str) -> u64 {
        self.b
            .update(cx, |ws, w, cx| {
                let view = ws.live.last_timeline_rev.unwrap().0;
                let (_, prev) = cx
                    .update_global::<Pcg, _>(|g, _| focus_view_guard(&mut g.0, view))
                    .unwrap();
                let now = Instant::now();
                assert_eq!(
                    maybe_fetch_display_status_unguarded(ws, PROFILE, now, w, cx),
                    method == METHOD_DISPLAY_STATUS
                );
                assert!(!maybe_fetch_display_status_unguarded(
                    ws, PROFILE, now, w, cx
                ));
                cx.update_global::<Pcg, _>(|g, _| restore_view_guard(&mut g.0, prev));
            })
            .unwrap();
        let Command::Rpc {
            id,
            method: sent,
            params,
        } = self.home.try_recv().unwrap()
        else {
            panic!("expected Screen read")
        };
        assert_eq!(sent, method);
        assert_eq!(params, json!({"profile":PROFILE}));
        self.quiet();
        id
    }

    // Online setup (including normal sidecar reads) precedes the guarded
    // Screen read in each generation, including after a machine change.
    fn sync_after_change(&mut self, cx: &mut TestAppContext) {
        self.b
            .update(cx, |ws, w, cx| {
                crate::live_client::live_pump::sync_for_window(ws, w, cx, false);
            })
            .unwrap();
        cx.run_until_parked();
        while let Ok(cmd) = self.home.try_recv() {
            if let Command::Rpc { method, .. } = cmd {
                assert!(!method.starts_with("display."));
            }
        }
        self.quiet();
    }

    fn quiet(&mut self) {
        for wire in [&mut self.home].into_iter().chain(self.away.iter_mut()) {
            match wire.try_recv() {
                Ok(Command::Rpc { method, .. }) => panic!("unexpected RPC: {method}"),
                Ok(_) => panic!("unexpected extra command"),
                Err(_) => {}
            }
        }
    }
}

#[derive(Debug, PartialEq)]
struct WindowState {
    shown: u64,
    profile: String,
    chat: Option<String>,
    strip: Vec<wings_shell::model::TabItem>,
    elsewhere: std::collections::HashSet<u64>,
    editor: String,
    binding: Option<(u64, u64, String)>,
    global: (u64, u64, String),
    drafts: Vec<(u64, String)>,
}

fn state(win: Win, cx: &TestAppContext) -> WindowState {
    win.read_with(cx, |ws, cx| {
        let c = &cx.global::<Pcg>().0;
        WindowState {
            shown: ws.live.last_timeline_rev.unwrap().0,
            profile: ws.workspace.active_profile.clone(),
            chat: ws.workspace.active_session_id.clone(),
            strip: ws.shell.visual_tabs().into_iter().cloned().collect(),
            elsewhere: ws.live.tabs_elsewhere.clone(),
            editor: ws.composer_input.read(cx).text().to_owned(),
            binding: ws.live_draft.clone(),
            global: (c.view_id, c.agent_slot(), c.profile().to_owned()),
            drafts: c
                .tabs
                .iter()
                .map(|t| (t.view_id, t.draft.clone()))
                .collect(),
        }
    })
    .unwrap()
}

fn visible(win: Win, cx: &TestAppContext, selector: &'static str) -> bool {
    VisualTestContext::from_window(win.into(), cx)
        .debug_bounds(selector)
        .is_some()
}

fn accepted(cx: &mut TestAppContext, across: bool, method: &str) {
    let frame = method == METHOD_DISPLAY_THUMBNAIL;
    let mut pair = Pair::new(cx, across, frame);
    let before = [pair.b, pair.a].map(|win| state(win, cx));
    let counts = [pair.a, pair.b].map(|win| projections(win, cx));
    let selector = if frame {
        "overview-screen-thumbnail"
    } else {
        "overview-screen-preview"
    };
    assert!(!visible(pair.b, cx, selector));
    let id = pair.ask(cx, method);
    let result = if frame {
        json!({"data_url":PNG})
    } else {
        json!({"profile":PROFILE,"status":"stopped"})
    };
    deliver_result(cx, id, Ok(result));
    assert_eq!([pair.b, pair.a].map(|win| state(win, cx)), before);
    assert_eq!(projections(pair.a, cx), counts[0]);
    assert_eq!(projections(pair.b, cx), counts[1] + 1);
    pair.b
        .read_with(cx, |ws, _| {
            let ov = &ws.workspace.overview;
            assert!(ov.shows_screen());
            assert_eq!(
                ov.agent.screen_tone,
                Some(if frame {
                    ScreenTone::Live
                } else {
                    ScreenTone::Off
                })
            );
            assert_eq!(ov.screen_thumbnail.is_some(), frame);
        })
        .unwrap();
    assert!(visible(pair.b, cx, selector), "{selector} not drawn");
    pair.a
        .read_with(cx, |ws, _| {
            assert!(ws.live.display_status.entry(PROFILE).is_none());
            assert!(ws.workspace.overview.screen_thumbnail.is_none());
        })
        .unwrap();
    pair.quiet();
}

#[gpui::test]
fn late_status_keeps_each_chat(cx: &mut TestAppContext) {
    accepted(cx, false, METHOD_DISPLAY_STATUS);
}

#[gpui::test]
fn late_thumbnail_keeps_each_chat(cx: &mut TestAppContext) {
    accepted(cx, false, METHOD_DISPLAY_THUMBNAIL);
}

#[gpui::test]
fn late_status_uses_the_owning_machine(cx: &mut TestAppContext) {
    accepted(cx, true, METHOD_DISPLAY_STATUS);
}

#[gpui::test]
fn late_thumbnail_uses_the_owning_machine(cx: &mut TestAppContext) {
    accepted(cx, true, METHOD_DISPLAY_THUMBNAIL);
}

fn projections(win: Win, cx: &TestAppContext) -> usize {
    win.read_with(cx, |ws, _| {
        let stats = ws.live.project_cache.stats;
        stats.sidebar_hits + stats.sidebar_misses
    })
    .unwrap()
}

#[gpui::test]
fn another_chat_of_the_agent_gets_the_update_without_returning_to_the_old_tab(
    cx: &mut TestAppContext,
) {
    let mut pair = Pair::new(cx, false, false);
    let id = pair.ask(cx, METHOD_DISPLAY_STATUS);
    pair.b
        .update(cx, |ws, w, cx| {
            let (prev, next) = cx.update_global::<Pcg, _>(|g, _| {
                let prev = g.0.view_id;
                g.0.new_tab();
                g.0.draft = "draft C".into();
                (prev, g.0.view_id)
            });
            window_tabs::claim(next, cx);
            window_tabs::show_apart(ws, Some(prev), w, cx);
        })
        .unwrap();
    cx.run_until_parked();
    let before = [pair.b, pair.a].map(|win| state(win, cx));
    assert_eq!(before[0].editor, "draft C");
    assert_eq!(before[0].strip.len(), 2);
    deliver_result(cx, id, Ok(json!({"status":"running"})));
    assert_eq!([pair.b, pair.a].map(|win| state(win, cx)), before);
    assert!(visible(pair.b, cx, "overview-screen-preview"));
    // A second pass through the guarded recording seam must now ask for the
    // frame, not another status. An accepted empty frame settles quietly.
    let frame = pair.ask(cx, METHOD_DISPLAY_THUMBNAIL);
    let count = projections(pair.b, cx);
    deliver_result(cx, frame, Ok(json!({"data_url":null})));
    assert_eq!(projections(pair.b, cx), count);
    pair.b
        .update(cx, |ws, w, cx| {
            assert!(!ws.live.display_status.has_thumbnail_in_flight(PROFILE));
            assert!(!maybe_fetch_display_status_unguarded(
                ws,
                PROFILE,
                Instant::now(),
                w,
                cx
            ));
        })
        .unwrap();
    assert_eq!([pair.b, pair.a].map(|win| state(win, cx)), before);
    pair.quiet();
}

#[gpui::test]
fn a_closed_view_does_not_fall_back_to_the_global_tab(cx: &mut TestAppContext) {
    let mut pair = Pair::new(cx, false, false);
    let id = pair.ask(cx, METHOD_DISPLAY_STATUS);
    // Between removal from the client and the window's next projection.
    let view = state(pair.b, cx).shown;
    cx.update_global::<Pcg, _>(|g, _| {
        g.0.close_confirmed(g.0.index_of(view).unwrap());
        assert!(g.0.index_of(view).is_none());
    });
    let before = [pair.b, pair.a].map(|win| state(win, cx));
    deliver_result(cx, id, Ok(json!({"status":"stopped"})));
    assert_eq!([pair.b, pair.a].map(|win| state(win, cx)), before);
    pair.quiet();
}

#[gpui::test]
fn closing_the_window_during_a_frame_read_leaves_the_survivor_alone(cx: &mut TestAppContext) {
    let mut pair = Pair::new(cx, true, true);
    let id = pair.ask(cx, METHOD_DISPLAY_THUMBNAIL);
    pair.b
        .update(cx, |_, w, cx| {
            w.defer(cx, crate::window_bounds::close_window)
        })
        .unwrap();
    cx.run_until_parked();
    assert!(pair.b.read_with(cx, |_, _| ()).is_err());
    let before = state(pair.a, cx);
    deliver_result(cx, id, Ok(json!({"data_url":PNG})));
    assert_eq!(state(pair.a, cx), before);
    assert!(!visible(pair.a, cx, "overview-screen-thumbnail"));
    pair.quiet();
}

#[gpui::test]
fn old_generation_cannot_consume_the_new_request(cx: &mut TestAppContext) {
    let mut pair = Pair::new(cx, true, false);
    let old = pair.ask(cx, METHOD_DISPLAY_STATUS);
    pair.b
        .update(cx, |ws, _, _| bump_connection_generation(ws))
        .unwrap();
    pair.sync_after_change(cx);
    let new = pair.ask(cx, METHOD_DISPLAY_STATUS);
    let count = projections(pair.b, cx);
    deliver_result(cx, old, Ok(json!({"status":"running"})));
    assert_eq!(projections(pair.b, cx), count);
    pair.b
        .read_with(cx, |ws, _| {
            let entry = ws.live.display_status.entry(PROFILE).unwrap();
            assert!(entry.tone.is_none() && entry.in_flight_token.is_some());
        })
        .unwrap();
    deliver_result(cx, new, Ok(json!({"status":"stopped"})));
    assert!(visible(pair.b, cx, "overview-screen-preview"));
    assert_eq!(projections(pair.b, cx), count + 1);
    pair.quiet();
}

#[gpui::test]
fn queued_frame_cannot_follow_a_machine_to_a_replacement_address(cx: &mut TestAppContext) {
    let mut pair = Pair::new(cx, true, true);
    let id = pair.ask(cx, METHOD_DISPLAY_THUMBNAIL);
    let count = projections(pair.b, cx);
    // Resolve the pending RPC before retarget clears it, but do not run the
    // UI continuation until the replacement is online in the very same slot.
    cx.update_global::<Pcg, _>(|g, _| {
        let c = &mut g.0;
        c.event(Event::Result {
            id,
            result: Ok(json!({"data_url":PNG})),
        });
        let front = c.focus_home();
        let epoch = c.sidebar_epoch;
        let replacement = "http://127.0.0.1:18646";
        c.retarget(replacement.into(), String::new(), false)
            .unwrap();
        connect(c, 0);
        assert_ne!(c.sidebar_epoch, epoch);
        assert_eq!(c.gateway_url(), Some(replacement));
        c.apply_display_status(PROFILE, &json!({"status":"running"}));
        c.focus_slot(front);
    });
    cx.run_until_parked();
    assert_eq!(projections(pair.b, cx), count);
    pair.b
        .read_with(cx, |ws, _| {
            assert!(!ws.live.display_status.has_thumbnail_in_flight(PROFILE));
            assert!(!ws.live.display_status.has_thumbnail(PROFILE));
            assert!(ws.workspace.overview.screen_thumbnail.is_none());
        })
        .unwrap();
    pair.sync_after_change(cx);
    let fresh = pair.ask(cx, METHOD_DISPLAY_THUMBNAIL);
    deliver_result(cx, fresh, Ok(json!({"data_url":PNG})));
    assert!(visible(pair.b, cx, "overview-screen-thumbnail"));
    pair.quiet();
}
