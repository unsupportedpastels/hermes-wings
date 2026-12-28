use std::time::Instant;

use gpui::{TestAppContext, WindowHandle};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::core::Client;
use wings_protocol::sidebar_model::SidebarSession;
use wings_shell::{model::NavDestination, nav_rail::top_nav_items};

use super::*;
use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
use crate::live_client::refetch_tests::harness::{
    CountingProxy, MockGateway, drain_rpcs, reply_rpcs, scoped_sessions_changed, wait_answered,
};
use crate::live_client::sync::{SESSIONS_DIRTY_DEBOUNCE, rest::drain_network_dirty_at};
use crate::workspace::ConnectionMode;
use crate::{LoadedWorkspace, RuntimeOptions, install_test_guards};
use serde_json::{Value, json};
use wings_protocol::http_proxy::HttpProxyClient;

const OWNER: &str = "research";
const RUN: &str = "cron_example_20300101";
type Rpc = (u64, String, Value);

struct Rig {
    views: [WindowHandle<WingsWorkspace>; 2],
    rx: UnboundedReceiver<Command>,
    now: Instant,
}

fn event(cx: &mut TestAppContext, event: Event) {
    cx.update(|cx| cx.global_mut::<Pcg>().0.event(event));
}

fn answer(cx: &mut TestAppContext, id: u64, count: usize) {
    let items = if count == 0 {
        json!([])
    } else {
        json!([{"session_id": RUN, "job_name":"Example", "preview":"Done", "delivered_at":1,
            "running":false, "unread":true}])
    };
    event(
        cx,
        Event::Result {
            id,
            result: Ok(json!({"items":items,"unread_count":count})),
        },
    );
    cx.run_until_parked();
}

impl Rig {
    fn new(cx: &mut TestAppContext) -> Self {
        Self::open(cx, OWNER, 1)
    }

    fn open(cx: &mut TestAppContext, owner: &str, count: usize) -> Self {
        install_test_guards();
        let (tx, rx) = unbounded_channel();
        let mut client = Client::new(tx);
        client.connect(Connection {
            url: "http://127.0.0.1:18649".into(),
            profile: owner.into(),
            ..Default::default()
        });
        let opts = RuntimeOptions::default();
        cx.update(|cx| {
            register_globals(cx, opts.clone(), None);
            cx.set_global(Pcg(client));
        });
        let views = std::array::from_fn(|_| {
            cx.add_window(|_, cx| {
                WingsWorkspace::from_loaded(
                    LoadedWorkspace::empty(None),
                    ConnectionMode::Connecting,
                    opts.clone(),
                    cx,
                )
            })
        });
        let mut rig = Self {
            views,
            rx,
            now: Instant::now(),
        };
        rig.connect(cx, owner, count);
        rig
    }

    fn connect(&mut self, cx: &mut TestAppContext, owner: &str, count: usize) {
        event(cx, Event::Connecting("test".into()));
        event(cx, Event::Connected);
        self.sync(cx);
        let init = drain_rpcs(&mut self.rx);
        let (inbox, rest): (Vec<_>, Vec<_>) = init.into_iter().partition(|r| r.1 == "inbox.list");
        assert_eq!(inbox.iter().filter(|r| r.2["limit"] == 1).count(), 1);
        cx.update(|cx| reply_rpcs(&mut cx.global_mut::<Pcg>().0, &rest, false));
        for (id, _, params) in inbox {
            assert_eq!(params["profile"], owner);
            answer(cx, id, count);
        }
        self.sync(cx);
        let _ = drain_rpcs(&mut self.rx);
        self.rails(cx, count);
    }

    fn sync(&self, cx: &mut TestAppContext) {
        for view in self.views {
            view.update(cx, |ws, w, cx| ws.sync_from_client(w, cx))
                .unwrap();
        }
        cx.run_until_parked();
    }

    fn rails(&self, cx: &TestAppContext, count: usize) {
        let shown = self.views.map(|view| {
            view.read_with(cx, |ws, _| {
                let item = top_nav_items(&ws.shell)
                    .into_iter()
                    .find(|i| i.destination == NavDestination::Inbox)
                    .expect("Inbox visible");
                (item.unread_count, item.news_dot)
            })
            .unwrap()
        });
        assert_eq!(shown, [(count, count > 0); 2]);
    }

    fn meta(&self, cx: &mut TestAppContext, id: &str, source: &str) {
        for view in self.views {
            view.update(cx, |ws, _, _| {
                ws.live.dirty_refresh.session_meta.upsert_session(
                    OWNER,
                    SidebarSession {
                        id: id.into(),
                        source: source.into(),
                        ..Default::default()
                    },
                );
            })
            .unwrap();
        }
    }

    fn delete(&mut self, cx: &mut TestAppContext, seq: u64, id: &str, tree: bool) -> Vec<Rpc> {
        event(
            cx,
            Event::Notification {
                method: "event".into(),
                params: json!({"type":"sessions.changed", "payload":{
                    "profiles":[OWNER], "broadcast_id":format!("demo:{seq}"),
                    "changes":[{"profile":OWNER, "seq":seq, "full_refresh":false,
                                "tree_changed":tree, "deleted_ids":[id]}]
                }}),
            },
        );
        self.drain(cx, None)
    }

    fn drain(&mut self, cx: &mut TestAppContext, http: Option<&HttpProxyClient>) -> Vec<Rpc> {
        self.now += SESSIONS_DIRTY_DEBOUNCE;
        for view in self.views {
            view.update(cx, |ws, w, cx| {
                drain_network_dirty_at(ws, false, true, self.now, http, w, cx);
            })
            .unwrap();
        }
        cx.run_until_parked();
        drain_rpcs(&mut self.rx)
    }
}

#[gpui::test]
fn deleting_the_only_unread_run_clears_both_rails(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    rig.meta(cx, RUN, "cron");
    let calls = rig.delete(cx, 12, RUN, true);
    let before = wings_ui::work::so_far();
    eprintln!("deletion requests: {calls:?}");
    for (id, method, params) in &calls {
        if method == "inbox.list" {
            assert_eq!(params, &json!({"profile":OWNER,"limit":1}));
            answer(cx, *id, 0);
        }
    }
    let after = wings_ui::work::so_far();
    let builds = after.window_builds - before.window_builds;
    eprintln!(
        "window builds={builds}, sidebar builds={}",
        after.sidebar_builds - before.sidebar_builds
    );
    rig.rails(cx, 0);
    assert!(builds >= 2);
    assert_eq!(after.sidebar_builds, before.sidebar_builds);
    assert_eq!(
        calls.iter().map(|r| r.1.as_str()).collect::<Vec<_>>(),
        ["inbox.list", "projects.tree"]
    );
    assert!(drain_rpcs(&mut rig.rx).is_empty());
}
fn only_badge(calls: &[Rpc]) -> u64 {
    let [(id, method, params)] = calls else {
        panic!("expected one count request: {calls:?}")
    };
    assert_eq!(method, "inbox.list");
    assert_eq!(params, &json!({"profile":OWNER,"limit":1}));
    *id
}

#[gpui::test]
fn classify_before_removal_and_share_one_trailing_read(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    rig.meta(cx, "plain", "desktop");
    rig.meta(cx, "nightly", " Cron ");
    assert!(rig.delete(cx, 12, "plain", false).is_empty());
    let first = only_badge(&rig.delete(cx, 13, "nightly", false));
    for seq in 14..22 {
        rig.views.reverse();
        assert!(
            rig.delete(cx, seq, &format!("unknown-{seq}"), false)
                .is_empty()
        );
    }
    answer(cx, first, 1);
    let trailing = only_badge(&drain_rpcs(&mut rig.rx));
    answer(cx, trailing, 0);
    rig.rails(cx, 0);
    assert!(rig.delete(cx, 21, "unknown-21", false).is_empty());
    eprintln!("8 notices during flight: initial={first}, trailing={trailing}, no more");
}

#[gpui::test]
fn gap_uses_the_existing_mail_page_and_reconnect_rechecks_once(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    rig.meta(cx, "plain", "desktop");
    assert!(rig.delete(cx, 12, "plain", false).is_empty());
    let old = only_badge(&rig.delete(cx, 13, "unknown", false));
    let calls = rig.delete(cx, 15, "another", false);
    eprintln!("gap requests: {calls:?}");
    let inbox: Vec<_> = calls.iter().filter(|r| r.1 == "inbox.list").collect();
    assert_eq!(inbox.len(), 1);
    assert_eq!(inbox[0].2["limit"], 200);
    cx.update(|cx| reply_rpcs(&mut cx.global_mut::<Pcg>().0, &calls, false));
    rig.sync(cx);
    rig.rails(cx, 0);
    answer(cx, old, 1);
    rig.sync(cx);
    rig.rails(cx, 0);
    let newer = only_badge(&rig.delete(cx, 16, "another-run", false));
    answer(cx, newer, 1);
    rig.rails(cx, 1);
    event(cx, Event::Disconnected("lost".into()));
    rig.sync(cx);
    cx.update(|cx| cx.global_mut::<Pcg>().0.force_reconnect());
    rig.connect(cx, OWNER, 0);
}

#[gpui::test]
fn late_reply_cannot_rerun_on_a_replacement_gateway(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    let first = only_badge(&rig.delete(cx, 12, "unknown", false));
    assert!(rig.delete(cx, 13, RUN, false).is_empty());
    let (tx, mut replacement) = unbounded_channel();
    let mut next = Client::new(tx);
    next.connect(Connection {
        url: "http://127.0.0.1:18651".into(),
        profile: OWNER.into(),
        ..Default::default()
    });
    next.event(Event::Connecting("replacement".into()));
    next.event(Event::Connected);
    let _ = drain_rpcs(&mut replacement);
    // The old answer has landed but the window callback hasn't run yet.
    cx.update(|cx| {
        cx.global_mut::<Pcg>().0.event(Event::Result {
            id: first,
            result: Ok(json!({"items":[], "unread_count":99})),
        });
        cx.set_global(Pcg(next));
    });
    cx.run_until_parked();
    assert!(
        drain_rpcs(&mut replacement)
            .iter()
            .all(|r| r.1 != "inbox.list")
    );
    rig.sync(cx);
    for view in rig.views {
        view.read_with(cx, |ws, _| assert_eq!(ws.shell.inbox_unread, 0))
            .unwrap();
    }
}

#[gpui::test]
fn idle_focus_paint_stream_and_other_profiles_do_not_fetch(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    event(cx, scoped_sessions_changed("other", 12, &[], &[RUN]));
    cx.update(|cx| {
        let g = cx.global_mut::<Pcg>();
        let chat = &mut g.0.tabs[0].chat;
        chat.id = "stream".into();
        chat.stored = "stream".into();
        chat.push("user", "Hello".into());
    });
    event(
        cx,
        Event::Notification {
            method: "event".into(),
            params: json!({"type":"message.start","session_id":"stream","payload":{}}),
        },
    );
    for view in rig.views {
        view.update(cx, |ws, w, cx| {
            w.activate_window();
            ws.focus_composer(w, cx);
            crate::subagent_glue::on_window_focus_at(ws, rig.now, cx);
            w.refresh();
        })
        .unwrap();
        event(
            cx,
            Event::Notification {
                method: "event".into(),
                params: json!({"type":"message.delta","session_id":"stream","payload":{"text":"news"}}),
            },
        );
        rig.sync(cx);
    }
    for view in rig.views {
        view.read_with(cx, |ws, _| {
            let row = ws.workspace.transcript.messages.last().unwrap();
            assert_eq!(row.content.to_string(), "newsnews");
        })
        .unwrap();
    }
    rig.rails(cx, 1);
    assert!(drain_rpcs(&mut rig.rx).iter().all(|r| !matches!(
        r.1.as_str(),
        "inbox.list" | "session.list" | "projects.tree"
    )));
}

#[gpui::test]
fn changed_ids_use_only_the_existing_row_reads_and_a_coalesced_count(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    let gw = MockGateway::spawn_with(12, 1);
    let proxy = CountingProxy::start(gw.port);
    let http = HttpProxyClient::new(Connection {
        url: proxy.base_url.clone(),
        token: gw.token.clone(),
        profile: OWNER.into(),
        ..Default::default()
    })
    .unwrap();
    let mut vcx = gpui::VisualTestContext::from_window(rig.views[0].into(), cx);
    rig.meta(cx, "plain", "desktop");
    event(cx, scoped_sessions_changed(OWNER, 13, &["plain"], &[]));
    assert!(rig.drain(cx, Some(&http)).is_empty());
    wait_answered(&mut vcx, &proxy, 1);
    event(cx, scoped_sessions_changed(OWNER, 14, &["unknown"], &[]));
    let calls = rig.drain(cx, Some(&http));
    wait_answered(&mut vcx, &proxy, 2);
    let counts = proxy.snapshot().counts;
    eprintln!("row reads: {counts:?}, unknown: {calls:?}");
    assert_eq!(counts["/api/sessions/plain"], 1);
    assert_eq!(counts["/api/sessions/unknown"], 1);
    answer(cx, only_badge(&calls), 0);
    rig.rails(cx, 0);
    assert!(drain_rpcs(&mut rig.rx).is_empty());
}

#[gpui::test]
fn the_first_run_without_a_prefix_uses_its_incoming_row(cx: &mut TestAppContext) {
    let owner = "agent-alpha";
    let mut rig = Rig::open(cx, owner, 0);
    let gw = MockGateway::spawn_with(12, 1);
    let proxy = CountingProxy::start(gw.port);
    let http = HttpProxyClient::new(Connection {
        url: proxy.base_url.clone(),
        token: gw.token.clone(),
        profile: owner.into(),
        ..Default::default()
    })
    .unwrap();
    let mut vcx = gpui::VisualTestContext::from_window(rig.views[0].into(), cx);
    event(
        cx,
        scoped_sessions_changed(owner, 1, &["synth-chat-0010"], &[]),
    );
    let mut calls = rig.drain(cx, Some(&http));
    wait_answered(&mut vcx, &proxy, 2);
    calls.extend(drain_rpcs(&mut rig.rx));
    eprintln!("first run: {:?}, {calls:?}", proxy.snapshot().counts);
    assert_eq!(proxy.snapshot().counts["/api/sessions/synth-chat-0010"], 1);
    assert_eq!(proxy.snapshot().counts["/api/cron/jobs"], 1);
    let inbox: Vec<_> = calls.iter().filter(|r| r.1 == "inbox.list").collect();
    assert_eq!(inbox.len(), 1);
    assert_eq!(inbox[0].2["limit"], 200);
    answer(cx, inbox[0].0, 1);
    rig.sync(cx);
    rig.rails(cx, 1);
}
