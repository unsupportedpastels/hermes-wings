//! Two real workspace projections, in-memory command channels and a recording
//! viewer. Mount without loading a document or starting a loopback server.
use super::super as rpc;
use super::super::super::super as pane;
use super::*;
use crate::fixture_loader::LoadedWorkspace;
use crate::live_client::{helpers::focus_view_guard, live_pump};
use crate::window_tabs;
use gpui::{px, size};
use wings_protocol::{
    core::{Client, Phase},
    remote_owner,
};
use wings_webview::SecondarySurface;

#[path = "bot_screen_close_tests.rs"]
mod close;

const PROFILE: &str = "default";

enum Front {
    Same,
    Sibling,
    Remote,
}

type Win = WindowHandle<WingsWorkspace>;
type Wire = UnboundedReceiver<Command>;

struct Pair {
    a: Win,
    b: Win,
    home: Wire,
    away: Option<Wire>,
    incoming: mpsc::Sender<Event>,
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
    fn new(cx: &mut TestAppContext, front: Front) -> Self {
        let local_profile = matches!(front, Front::Sibling);
        install_test_guards();
        let (rt, mut home, incoming) = make_runtime();
        let tx = rt.commands().clone();
        let mut client = Client::new(tx);
        client.connect(Connection {
            url: "http://127.0.0.1:18644".into(),
            token: if local_profile {
                "synthetic-test-only".into()
            } else {
                String::new()
            },
            ..Default::default()
        });
        connect(&mut client, 0);
        let b_view = client.view_id;
        client.chat.stored = "chat-b".into();
        client.chat.id = "chat-b".into();
        client.chat.title = "Title B".into();
        client.draft = "draft B".into();
        match front {
            Front::Same => client.new_tab(),
            Front::Sibling => {
                let id = std::iter::from_fn(|| home.try_recv().ok())
                    .find_map(|cmd| match cmd {
                        Command::Rpc { id, method, .. } if method == "profiles.list" => Some(id),
                        _ => None,
                    })
                    .unwrap();
                let profiles = [PROFILE, "alpha"].map(|name| json!({
                    "name":name, "canonical_session":null,"worker_session":null,"last_session":null
                }));
                client.event(Event::Result {
                    id,
                    result: Ok(json!({"profiles":profiles})),
                });
                assert!(client.new_agent_tab("alpha"));
            }
            Front::Remote => {
                let key = remote_owner::encode("screen-away", PROFILE);
                let conn = Connection {
                    url: "http://127.0.0.1:18645".into(),
                    ..Default::default()
                };
                assert!(client.open_remote_session(&key, conn, "chat-b"));
            }
        }
        let mut away = if matches!(front, Front::Same) {
            None
        } else {
            let (slot, wire) = std::iter::from_fn(|| home.try_recv().ok())
                .find_map(|cmd| match cmd {
                    Command::Fork { slot, commands } => Some((slot, commands)),
                    _ => None,
                })
                .unwrap();
            connect(&mut client, slot);
            Some(wire)
        };
        let chat = if away.is_some() { "chat-b" } else { "chat-a" };
        client.chat.stored = chat.into();
        client.chat.id = chat.into();
        client.chat.title = "Title A".into();
        client.draft = "draft A".into();
        let a_view = client.view_id;
        client.event(Event::Notification {
                method: "event".into(),
                params: json!({"type":"display.status", "payload":{"profile":PROFILE, "status":"running"}}),
        });
        cx.update(|cx| {
            register_globals(cx, RuntimeOptions::default(), Some(rt));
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
        Self {
            a,
            b,
            home,
            away,
            incoming,
        }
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
    polls: usize,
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
            polls: ws.live.project_cache.stats.history_polls,
            drafts: c
                .tabs
                .iter()
                .map(|t| (t.view_id, t.draft.clone()))
                .collect(),
        }
    })
    .unwrap()
}

fn projections(win: Win, cx: &TestAppContext) -> usize {
    win.read_with(cx, |ws, _| {
        let stats = ws.live.project_cache.stats;
        stats.sidebar_hits + stats.sidebar_misses
    })
    .unwrap()
}
impl Pair {
    fn snapshot(&self, cx: &TestAppContext) -> [WindowState; 2] {
        [self.a, self.b].map(|win| state(win, cx))
    }
    fn result(&self, cx: &mut TestAppContext, id: u64, value: Value) {
        self.incoming
            .send(Event::Result {
                id,
                result: Ok(value),
            })
            .unwrap();
        cx.update(|cx| assert_eq!(live_pump::drain_into_client(cx), Some((true, None, true))));
        cx.run_until_parked();
    }
    fn front(&self, win: Win, cx: &mut TestAppContext) {
        let view = state(win, cx).shown;
        cx.update_global::<Pcg, _>(|g, _| {
            focus_view_guard(&mut g.0, view).unwrap();
            assert_eq!(view, g.0.view_id)
        });
        cx.run_until_parked();
    }
    fn edit(&self, win: Win, cx: &mut TestAppContext, text: &str) {
        win.update(cx, |ws, _, cx| {
            ws.workspace.composer.text = text.into();
            ws.sync_composer_input(cx);
            ws.flush_live_draft_now(cx);
        })
        .unwrap();
        let after = state(win, cx);
        assert_eq!(after.editor, text);
        assert_eq!(
            after.drafts.iter().find(|t| t.0 == after.shown).unwrap().1,
            text
        );
    }
    fn mount(&self, cx: &mut TestAppContext) -> RecordingWebView {
        self.b
            .update(cx, |ws, _, cx| {
                assert!(ws.workspace.overview.shows_screen());
                let target = super::super::super::resolve_overview_target(ws, false).unwrap();
                assert_eq!(target.profile, PROFILE);
                let rec = RecordingWebView::new(
                    &WebViewConfig {
                        profile: Some(PROFILE.to_owned()),
                    },
                    BrowserHost::recording(Default::default(), Default::default(), None),
                );
                ws.browser_pane.scope = Some(pane::BrowserPaneScope::capture(ws, cx));
                ws.browser_pane.mode = pane::RightPaneMode::BotScreen;
                let bs = &mut ws.browser_pane.bot_screen;
                rpc::begin_target_switch(bs, &target, &mut ws.live.display_status);
                bs.host
                    .ensure_surface_with(SecondarySurface::Plugins, || {
                        Ok((Box::new(rec.clone()), None))
                    })
                    .unwrap();
                bs.host
                    .navigate_surface(SecondarySurface::Plugins, &target.route)
                    .unwrap();
                bs.slot_handle = bs.host.current_handle();
                bs.target = Some(target);
                bs.mark_ready();
                rpc::sync_observer(ws, cx);
                rec
            })
            .unwrap()
    }
    fn dispatch(&self, cx: &mut TestAppContext, id: &str, prior: Option<&str>) -> Value {
        let params = match prior {
            Some(vid) => json!({"profile":PROFILE,"viewer_id":vid}),
            None => json!({"profile":PROFILE}),
        };
        self.b
            .update(cx, |ws, w, cx| {
                let h = ws.browser_pane.bot_screen.owns_current_slot().unwrap();
                let msg = PortalBridgeFromWeb::BridgeCall {
                    id: id.into(),
                    method: BOT_SCREEN_RPC_METHOD.into(),
                    args: vec![json!("display.observe"), params.clone()],
                };
                assert!(try_dispatch_unguarded(
                    ws,
                    &msg,
                    h.surface(),
                    h.generation(),
                    w,
                    cx
                ));
            })
            .unwrap();
        params
    }
    fn observe(&mut self, cx: &mut TestAppContext, id: &str, prior: Option<&str>) -> u64 {
        let params = self.dispatch(cx, id, prior);
        let Command::Rpc {
            id,
            method,
            params: sent,
        } = self.home.try_recv().unwrap()
        else {
            panic!("missing home observe")
        };
        assert_eq!(method, "display.observe");
        assert_eq!(params, sent);
        self.quiet();
        id
    }
    fn vid(&self, cx: &TestAppContext) -> Option<String> {
        self.b
            .read_with(cx, |ws, _| {
                ws.browser_pane
                    .bot_screen
                    .active_viewer_id_for(PROFILE)
                    .map(str::to_owned)
            })
            .unwrap()
    }
    fn check(&mut self, cx: &TestAppContext, before: &[WindowState; 2], viewer: Option<&str>) {
        assert_eq!(&self.snapshot(cx), before);
        assert_eq!(self.vid(cx).as_deref(), viewer);
        self.quiet();
    }

    fn mint(&mut self, cx: &mut TestAppContext) -> RecordingWebView {
        self.front(self.b, cx);
        let rec = self.mount(cx);
        let id = self.observe(cx, "first", None);
        self.result(cx, id, observed("v1"));
        assert_eq!(self.vid(cx).as_deref(), Some("v1"));
        self.quiet();
        rec
    }
}

fn messages(rec: &RecordingWebView) -> Vec<Value> {
    let mut messages = host_msgs(rec).into_iter();
    assert_eq!(
        messages.next(),
        Some(json!({
            "type":"host.navigate", "payload":{"to": build_screen_route(PROFILE,"local",false).unwrap(),"replace":false}
        }))
    );
    messages.collect()
}

fn observed(id: &str) -> Value {
    json!({"running":true,"viewer_id":id})
}

fn response(request: &str, viewer: &str) -> Value {
    json!({"type":"host.bridgeResponse", "payload": {"id":request,"ok":true,"payload":{"ok":true,"result":observed(viewer)}}})
}

#[gpui::test]
fn mint_and_renew_keep_both_editors_and_skip_history(cx: &mut TestAppContext) {
    let mut pair = Pair::new(cx, Front::Same);
    // Positive control: the runtime really has a history wake.
    let polls = state(pair.a, cx).polls;
    pair.a
        .update(cx, |ws, w, cx| ws.sync_from_client(w, cx))
        .unwrap();
    cx.run_until_parked();
    assert_eq!(state(pair.a, cx).polls, polls + 1);
    let rec = pair.mount(cx);
    for (request, prior, want) in [
        ("first", None, "v1"),
        ("again", Some("v1"), "v2"),
        ("unchanged", Some("v2"), "v2"),
    ] {
        let id = pair.observe(cx, request, prior);
        pair.edit(pair.b, cx, request);
        let before = pair.snapshot(cx);
        let n = projections(pair.b, cx);
        pair.result(cx, id, observed(want));
        pair.check(cx, &before, Some(want));
        assert_eq!(
            projections(pair.b, cx),
            n + usize::from(prior != Some(want))
        );
    }
    assert_eq!(
        messages(&rec),
        [
            response("first", "v1"),
            response("again", "v2"),
            response("unchanged", "v2")
        ]
    );
}

#[gpui::test]
fn close_invalidates_only_b_and_discards_its_late_reply(cx: &mut TestAppContext) {
    let mut pair = Pair::new(cx, Front::Same);
    let rec = pair.mint(cx);
    let pending = pair.observe(cx, "pending", Some("v1"));
    pair.front(pair.a, cx);
    let before = pair.snapshot(cx);
    let n = projections(pair.b, cx);
    pair.b
        .update(cx, |ws, _, cx| pane::close_pane(ws, cx))
        .unwrap();
    cx.run_until_parked();
    pair.check(cx, &before, None);
    pair.result(cx, pending, observed("late"));
    pair.check(cx, &before, None);
    assert_eq!(projections(pair.b, cx), n + 1);
    assert_eq!(messages(&rec), [response("first", "v1")]);
}

#[gpui::test]
fn focus_other_machine_while_observing_keeps_current_reply(cx: &mut TestAppContext) {
    let mut pair = Pair::new(cx, Front::Remote);
    pair.front(pair.b, cx);
    let rec = pair.mount(cx);
    let id = pair.observe(cx, "first", None);
    pair.front(pair.a, cx);
    let before = pair.snapshot(cx);
    assert_eq!(before[0].chat, before[1].chat);
    assert_ne!(before[0].global.1, 0);
    pair.result(cx, id, observed("v1"));
    assert_eq!(messages(&rec), [response("first", "v1")]);
    pair.check(cx, &before, Some("v1"));
}

#[gpui::test]
fn focus_changes_do_not_prune_or_replay_refreshes(cx: &mut TestAppContext) {
    let mut pair = Pair::new(cx, Front::Remote);
    let before = pair.snapshot(cx);
    let rec = pair.mint(cx);
    pair.front(pair.a, cx);
    pair.check(cx, &before, Some("v1"));
    let push = |cx: &mut TestAppContext, slot| {
        cx.update_global::<Pcg,_>(|g,_|g.0.event(Event::Agent{slot,event:Box::new(Event::Notification{
            method:"event".into(),params:json!({"type":"display.lease","payload":{"profile":PROFILE,"holder":"human"}})
        })}));
        cx.run_until_parked();
    };
    push(cx, before[0].global.1);
    assert_eq!(messages(&rec), [response("first", "v1")]);
    push(cx, 0);
    pair.front(pair.b, cx);
    pair.front(pair.a, cx);
    pair.check(cx, &before, Some("v1"));
    assert_eq!(
        messages(&rec),
        [
            response("first", "v1"),
            json!({"type":"host.deepLink","payload":{"kind":DISPLAY_REFRESH_KIND,"profile":PROFILE}})
        ]
    );
}

#[gpui::test]
fn sibling_agent_offline_does_not_block_or_own_viewer_calls(cx: &mut TestAppContext) {
    let mut pair = Pair::new(cx, Front::Sibling);
    let rec = pair.mount(cx);
    cx.update_global::<Pcg, _>(|g, _| {
        assert_eq!(g.0.profile(), "alpha");
        g.0.phase = Phase::Lost;
    });
    let before = pair.snapshot(cx);
    let id = pair.observe(cx, "first", None);
    pair.result(cx, id, observed("v1"));
    pair.check(cx, &before, Some("v1"));
    assert_eq!(messages(&rec), [response("first", "v1")]);
}

#[gpui::test]
fn out_of_order_replies_both_resolve_without_rolling_back(cx: &mut TestAppContext) {
    let mut pair = Pair::new(cx, Front::Same);
    pair.front(pair.b, cx);
    let rec = pair.mount(cx);
    let old = pair.observe(cx, "old", None);
    let new = pair.observe(cx, "new", None);
    pair.result(cx, new, observed("v2"));
    pair.front(pair.a, cx);
    let before = pair.snapshot(cx);
    let n = projections(pair.b, cx);
    pair.result(cx, old, observed("v1"));
    pair.check(cx, &before, Some("v2"));
    assert_eq!(projections(pair.b, cx), n);
    assert_eq!(
        messages(&rec),
        [response("new", "v2"), response("old", "v1")]
    );
}

#[gpui::test]
fn reconnect_then_resubmit_prior_viewer_id_from_background(cx: &mut TestAppContext) {
    let mut pair = Pair::new(cx, Front::Same);
    let rec = pair.mint(cx);
    cx.update_global::<Pcg, _>(|g, _| {
        let old = g.0.sidebar_epoch;
        g.0.force_reconnect();
        connect(&mut g.0, 0);
        assert_ne!(g.0.sidebar_epoch, old);
    });
    cx.run_until_parked();
    assert_eq!(pair.vid(cx), None);
    while let Ok(cmd) = pair.home.try_recv() {
        if let Command::Rpc { method, .. } = cmd {
            assert!(!method.starts_with("display."));
        }
    }
    pair.front(pair.a, cx);
    let before = pair.snapshot(cx);
    let id = pair.observe(cx, "again", Some("v1"));
    pair.check(cx, &before, Some("v1"));
    pair.result(cx, id, observed("v2"));
    pair.check(cx, &before, Some("v2"));
    assert_eq!(
        messages(&rec),
        [response("first", "v1"), response("again", "v2")]
    );
}
#[gpui::test]
fn pinned_viewer_refreshes_the_new_unsaved_chat_not_the_old_one(cx: &mut TestAppContext) {
    let mut pair = Pair::new(cx, Front::Same);
    let rec = pair.mount(cx);
    let id = pair.observe(cx, "first", None);
    pair.b
        .update(cx, |ws, w, cx| {
            ws.browser_pane.pinned = true;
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
    let before = pair.snapshot(cx);
    assert_eq!(before[1].editor, "draft C");
    assert_eq!(before[1].chat, None);
    pair.quiet();
    pair.result(cx, id, observed("v1"));
    pair.check(cx, &before, Some("v1"));
    assert_eq!(messages(&rec), [response("first", "v1")]);
}

#[gpui::test]
fn removed_view_never_falls_back_to_a_on_reply_or_close(cx: &mut TestAppContext) {
    let mut pair = Pair::new(cx, Front::Same);
    let rec = pair.mint(cx);
    let pending = pair.observe(cx, "pending", Some("v1"));
    pair.front(pair.a, cx);
    let b = state(pair.b, cx).shown;
    let n = projections(pair.b, cx);
    cx.update_global::<Pcg, _>(|g, _| {
        g.0.close_confirmed(g.0.index_of(b).unwrap());
        assert!(g.0.index_of(b).is_none());
    });
    let before = pair.snapshot(cx);
    pair.result(cx, pending, observed("late"));
    pair.b
        .update(cx, |ws, _, cx| pane::close_pane(ws, cx))
        .unwrap();
    pair.check(cx, &before, None);
    assert_eq!(projections(pair.b, cx), n);
    assert_eq!(messages(&rec), [response("first", "v1")]);
}

#[gpui::test]
fn queued_reply_cannot_cross_same_id_address_change(cx: &mut TestAppContext) {
    let mut pair = Pair::new(cx, Front::Remote);
    let rec = pair.mount(cx);
    let id = pair.observe(cx, "old", None);
    let before = pair.snapshot(cx);
    cx.update_global::<Pcg, _>(|g, _| {
        let c = &mut g.0;
        c.event(Event::Result {
            id,
            result: Ok(observed("stale")),
        });
        let front = c.focus_home();
        let epoch = c.sidebar_epoch;
        c.retarget("http://127.0.0.1:18647".into(), String::new(), false)
            .unwrap();
        connect(c, 0);
        assert_ne!(c.sidebar_epoch, epoch);
        c.focus_slot(front);
    });
    cx.run_until_parked();
    while let Ok(cmd) = pair.home.try_recv() {
        if let Command::Rpc { method, .. } = cmd {
            assert!(!method.starts_with("display."));
        }
    }
    assert!(messages(&rec).is_empty());
    pair.check(cx, &before, None);
    let fresh = pair.observe(cx, "fresh", None);
    pair.result(cx, fresh, observed("new"));
    pair.check(cx, &before, Some("new"));
    assert_eq!(messages(&rec), [response("fresh", "new")]);
}
#[gpui::test]
fn offline_owner_cannot_use_an_online_sibling(cx: &mut TestAppContext) {
    let mut pair = Pair::new(cx, Front::Sibling);
    let rec = pair.mount(cx);
    let before = pair.snapshot(cx);
    cx.update_global::<Pcg, _>(|g, _| {
        let front = g.0.agent_slot();
        g.0.focus_slot(0);
        g.0.phase = Phase::Lost;
        g.0.focus_slot(front);
        assert_eq!(g.0.phase, Phase::Online);
    });
    pair.dispatch(cx, "offline", Some("previous"));
    pair.check(cx, &before, None);
    assert_eq!(
        messages(&rec),
        [json!({"type":"host.bridgeResponse","payload":{
            "id":"offline","ok":true,"payload":{"ok":false,"error":"offline"}
        }})]
    );
}

#[gpui::test]
fn changed_view_profile_rejects_a_pending_observation(cx: &mut TestAppContext) {
    let mut pair = Pair::new(cx, Front::Same);
    let rec = pair.mount(cx);
    let id = pair.observe(cx, "old", None);
    let before = pair.snapshot(cx);
    cx.update_global::<Pcg, _>(|g, _| {
        let index = g.0.index_of(before[1].shown).unwrap();
        g.0.tabs[index].profile = "renamed".into();
    });
    pair.result(cx, id, observed("old"));
    pair.check(cx, &before, None);
    assert!(messages(&rec).is_empty());
}
#[gpui::test]
fn current_sibling_cannot_take_the_call_or_a_new_generation_reply(cx: &mut TestAppContext) {
    let mut pair = Pair::new(cx, Front::Sibling);
    let rec = pair.mount(cx);
    let old = pair.observe(cx, "old", None);
    pair.b
        .update(cx, |ws, _, _| {
            crate::live_project::live_project_glue::bump_connection_generation(ws);
        })
        .unwrap();
    let before = pair.snapshot(cx);
    pair.result(cx, old, observed("old"));
    pair.check(cx, &before, None);
    assert!(messages(&rec).is_empty());
}
#[gpui::test]
fn viewer_status_follow_up_uses_only_its_socket_and_close_drops_its_tone(cx: &mut TestAppContext) {
    use crate::live_project::display::maybe_fetch_display_status_unguarded;
    use std::time::Instant;
    use wings_protocol::chat_items::ScreenTone;

    let mut pair = Pair::new(cx, Front::Sibling);
    let rec = pair.mint(cx);
    pair.front(pair.a, cx);
    cx.update_global::<Pcg, _>(|g, _| {
        g.0.event(Event::Notification {
            method: "event".into(),
            params: json!({"type":"display.status","payload":{
                "profile":PROFILE,"running":true,"lease":{"holder":"human","viewer_id":"v1"}
            }}),
        })
    });
    let before = pair.snapshot(cx);
    // Automatic reads stay disabled under the test guards. Exercise the same
    // projection and fenced read with the existing recording transport seam.
    pair.b
        .update(cx, |ws, w, cx| {
            rpc::project_viewer_change(ws, cx, |ws, cx| {
                let now = Instant::now();
                assert_eq!(cx.global::<Pcg>().0.view_id, before[1].shown);
                assert!(maybe_fetch_display_status_unguarded(
                    ws, PROFILE, now, w, cx
                ));
            });
        })
        .unwrap();
    let Command::Rpc { id, method, params } = pair.home.try_recv().unwrap() else {
        panic!("missing status")
    };
    assert_eq!(method, "display.status");
    assert_eq!(params, json!({"profile":PROFILE}));
    pair.check(cx, &before, Some("v1"));
    pair.result(
        cx,
        id,
        json!({"running":true,"lease":{"holder":"human","viewer_id":"v1"}}),
    );
    let tone = |cx: &TestAppContext| {
        pair.b
            .read_with(cx, |ws, _| ws.workspace.overview.agent.screen_tone)
            .unwrap()
    };
    assert_eq!(tone(cx), Some(ScreenTone::Human));
    pair.b
        .update(cx, |ws, _, cx| pane::close_pane(ws, cx))
        .unwrap();
    cx.run_until_parked();
    assert_eq!(tone(cx), Some(ScreenTone::Other));
    pair.check(cx, &before, None);
    assert_eq!(
        messages(&rec),
        [
            response("first", "v1"),
            json!({"type":"host.deepLink","payload":{"kind":DISPLAY_REFRESH_KIND,"profile":PROFILE}})
        ]
    );
}
#[gpui::test]
fn same_target_reopened_cannot_accept_an_old_observe(cx: &mut TestAppContext) {
    let mut pair = Pair::new(cx, Front::Remote);
    let rec = pair.mount(cx);
    let id = pair.observe(cx, "old", None);
    let before = pair.snapshot(cx);
    pair.b
        .update(cx, |ws, _, cx| {
            let bs = &mut ws.browser_pane.bot_screen;
            let original = bs.target.clone().unwrap();
            for target in [viewer_target(PROFILE, "other", false), original] {
                rpc::begin_target_switch(bs, &target, &mut ws.live.display_status);
                bs.target = Some(target);
            }
            rpc::sync_observer(ws, cx);
        })
        .unwrap();
    let fresh = pair.observe(cx, "new", None);
    pair.result(cx, id, observed("old"));
    assert!(messages(&rec).is_empty());
    pair.check(cx, &before, None);
    pair.result(cx, fresh, observed("new"));
    pair.check(cx, &before, Some("new"));
    assert_eq!(messages(&rec), [response("new", "new")]);
}

#[gpui::test]
fn late_observe_after_window_close_leaves_survivor_alone(cx: &mut TestAppContext) {
    let mut pair = Pair::new(cx, Front::Remote);
    let rec = pair.mount(cx);
    let id = pair.observe(cx, "old", None);
    pair.b
        .update(cx, |_, w, cx| {
            w.defer(cx, crate::window_bounds::close_window)
        })
        .unwrap();
    cx.run_until_parked();
    assert!(pair.b.read_with(cx, |_, _| ()).is_err());
    let before = state(pair.a, cx);
    pair.result(cx, id, observed("old"));
    assert_eq!(state(pair.a, cx), before);
    assert!(messages(&rec).is_empty());
    pair.quiet();
}
