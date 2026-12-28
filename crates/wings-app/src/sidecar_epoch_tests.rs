//! Synthetic home and remote sockets. Delay replies at the reducer and HTTP boundaries,
//! not by how long a task is expected to take.
use super::{SyncKey, live_pump, rest, with_shared};
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
use crate::live_client::refetch_tests::harness::wait_until;
use crate::live_project::pinned::{SIDEBAR_USAGE_PATH, SIDEBAR_USAGE_QUERY};
use crate::shell_links::{refresh_inbox, sync_badges};
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{RuntimeOptions, install_test_guards};
use gpui::{BorrowAppContext, TestAppContext, VisualTestContext, WindowHandle};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::time::Duration;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::core::{Client, Phase};
use wings_protocol::remote_owner;

type Commands = UnboundedReceiver<Command>;
fn machine() -> (TcpListener, Connection) {
    let socket = TcpListener::bind("127.0.0.1:0").unwrap();
    socket.set_nonblocking(true).unwrap();
    let url = format!("http://{}", socket.local_addr().unwrap());
    (
        socket,
        Connection {
            url,
            ..Default::default()
        },
    )
}
fn event(c: &mut Client, slot: u64, event: Event) {
    c.event(Event::Agent {
        slot,
        event: Box::new(event),
    });
}
fn connect(c: &mut Client, slot: u64) {
    event(c, slot, Event::Connecting(String::new()));
    event(c, slot, Event::Connected);
    assert_eq!(c.phase, Phase::Online);
}
fn open(
    c: &mut Client,
    root: &mut Commands,
    key: &str,
    b: Connection,
    id: &str,
) -> (u64, Commands) {
    assert!(c.open_remote_session(key, b, id));
    let (slot, mut rx) = std::iter::from_fn(|| root.try_recv().ok())
        .find_map(|cmd| match cmd {
            Command::Fork { slot, commands } => Some((slot, commands)),
            _ => None,
        })
        .unwrap();
    connect(c, slot);
    // Settle unrelated setup RPCs so closing the tab really retires the fork.
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { id, method, .. } = cmd {
            assert_ne!(method, "inbox.list");
            event(
                c,
                slot,
                Event::Result {
                    id,
                    result: Err("unsupported in fixture".into()),
                },
            );
        }
    }
    (slot, rx)
}
fn reads(rx: &mut Commands) -> Vec<u64> {
    std::iter::from_fn(|| rx.try_recv().ok())
        .filter_map(|cmd| {
            if let Command::Rpc { id, method, params } = cmd
                && method == "inbox.list"
            {
                assert_eq!(params, json!({"profile":"default","limit":1}));
                return Some(id);
            }
            None
        })
        .collect()
}
fn one(rx: &mut Commands) -> u64 {
    let ids = reads(rx);
    assert_eq!(ids.len(), 1);
    ids[0]
}
struct Rig {
    win: WindowHandle<WingsWorkspace>,
    v: VisualTestContext,
    near: TcpListener,
    away: TcpListener,
    key: String,
    slot: u64,
    root: Commands,
    remote: Commands,
}
impl Rig {
    fn new(cx: &mut TestAppContext, name: &str) -> Self {
        install_test_guards();
        let (near, a) = machine();
        let (away, b) = machine();
        let key = remote_owner::encode(name, "default");
        let (tx, mut root) = unbounded_channel();
        let opts = RuntimeOptions::default();
        cx.update(|cx| {
            register_globals(cx, opts.clone(), None);
            let mut c = Client::new(tx);
            c.connect(a.clone());
            c.phase = Phase::Online;
            c.chat.stored = "near".into();
            c.list(false);
            cx.set_global(Pcg(c));
        });
        let win = cx.add_window(|_, cx| {
            WingsWorkspace::from_loaded(
                LoadedWorkspace::empty(None),
                ConnectionMode::Connected,
                opts,
                cx,
            )
        });
        let mut v = VisualTestContext::from_window(win.into(), cx);
        v.background_executor.allow_parking();
        let (slot, remote) = win
            .update(&mut v, |ws, _, cx| {
                ws.live.last_phase = Some(Phase::Online);
                ws.secondary.upstream().set_connection(Some(a));
                ws.project_client_now(cx);
                let fork =
                    cx.update_global::<Pcg, _>(|g, _| open(&mut g.0, &mut root, &key, b, "far"));
                ws.project_client_now(cx);
                assert_eq!(ws.workspace.active_profile, key);
                fork
            })
            .unwrap();
        Self {
            win,
            v,
            near,
            away,
            key,
            slot,
            root,
            remote,
        }
    }
    fn select(&mut self, at: usize) {
        self.win
            .update(&mut self.v, |ws, _, cx| {
                cx.update_global::<Pcg, _>(|g, _| assert!(g.0.select_silent(at)));
                ws.project_client_now(cx);
                sync_badges(ws, cx);
            })
            .unwrap();
    }
    /// The count kept for the agent in front. Another machine's never shows on the rail.
    fn badge(&mut self) -> Option<usize> {
        self.win
            .update(&mut self.v, |ws, _, cx| {
                assert_eq!((ws.shell.show_inbox, ws.shell.inbox_unread), (false, 0));
                let key = super::conn_key(ws, cx)?;
                super::inbox::unread_of(&key, &ws.workspace.active_profile, cx)
            })
            .unwrap()
    }
    fn read(&mut self, force: bool) {
        self.win
            .update(&mut self.v, |ws, w, cx| {
                refresh_inbox(ws, &self.key, force, w, cx)
            })
            .unwrap();
    }
    fn answer(&mut self, id: u64, result: Result<Value, String>) {
        self.v.update(|_, cx| {
            cx.update_global::<Pcg, _>(|g, _| {
                event(&mut g.0, self.slot, Event::Result { id, result })
            })
        });
        self.v.run_until_parked();
    }
}

#[gpui::test]
fn inbox_follows_the_socket_even_while_parked(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx, "inbox-parked");
    r.read(false);
    r.select(0);
    r.read(false);
    r.read(true);
    r.read(true);
    let id = one(&mut r.remote);
    r.answer(id, Ok(json!({"unread_count":7})));
    assert_eq!(r.badge(), None);
    let trailing = one(&mut r.remote);
    r.select(1);
    assert_eq!(r.badge(), Some(7));
    r.answer(trailing, Err("timeout".into()));
    assert_eq!(r.badge(), Some(7));
    r.read(false);
    assert!(reads(&mut r.remote).is_empty());
    r.win
        .update(&mut r.v, |ws, w, cx| {
            cx.update_global::<Pcg, _>(|g, _| {
                let before = g.0.sidebar_epoch;
                g.0.force_reconnect();
                connect(&mut g.0, r.slot);
                assert_ne!(before, g.0.sidebar_epoch);
            });
            live_pump::sync_for_window(ws, w, cx, false);
        })
        .unwrap();
    assert_eq!(r.badge(), None);
    assert!(reads(&mut r.remote).is_empty());
    r.read(false);
    let id = one(&mut r.remote);
    r.answer(id, Ok(json!({"unread_count":2})));
    assert_eq!(r.badge(), Some(2));
}

#[gpui::test]
fn inbox_replacement_does_not_inherit_a_count_or_a_flight(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx, "inbox-replacement");
    r.read(false);
    let id = one(&mut r.remote);
    r.answer(id, Ok(json!({"unread_count":7})));
    let (other, b2) = machine();
    for (i, answer) in [
        Ok(json!({"unread_count":91})),
        Err("timeout".into()),
        Err("Method not found".into()),
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(r.badge(), Some(7));
        r.read(true);
        r.read(true);
        let id = one(&mut r.remote);
        // Queue the old completion and replace the slot *before* yielding to GPUI.
        (r.slot, r.remote) = r
            .win
            .update(&mut r.v, |ws, w, cx| {
                let fork = cx.update_global::<Pcg, _>(|g, _| {
                    let c = &mut g.0;
                    event(c, r.slot, Event::Result { id, result: answer });
                    c.close_confirmed(1);
                    assert!(c.workspace_slot(&r.key).is_none());
                    let fork = open(c, &mut r.root, &r.key, b2.clone(), &format!("next-{i}"));
                    assert_ne!(fork.0, r.slot);
                    fork
                });
                live_pump::sync_for_window(ws, w, cx, false);
                assert_eq!((ws.shell.show_inbox, ws.shell.inbox_unread), (false, 0));
                refresh_inbox(ws, &r.key, false, w, cx);
                refresh_inbox(ws, &r.key, false, w, cx);
                fork
            })
            .unwrap();
        r.v.run_until_parked();
        assert_eq!(r.badge(), None);
        let id = one(&mut r.remote);
        r.answer(id, Ok(json!({"unread_count":7})));
        r.read(false);
        assert!(reads(&mut r.remote).is_empty());
    }
    assert_eq!(r.badge(), Some(7));
    assert!(r.near.accept().is_err() && r.away.accept().is_err() && other.accept().is_err());
}

fn row(profile: &str, pinned: bool) -> Value {
    json!({"id":profile,"profile":profile,"title":"Home chat","source":"cli","message_count":2,"pinned":pinned})
}
fn summary(default: bool, ops: bool, n: usize) -> Value {
    json!({"recents":{"profiles_usage":{"default":{"sessions":1},"ops":{"sessions":n}},
        "sessions":[row("default",default),row("ops",ops)]}})
}
fn reply(mut stream: impl Write, body: Option<Value>, tag: &str) {
    let status = if body.is_some() {
        "200 OK"
    } else {
        "304 Not Modified"
    };
    let text = body.map(|b| b.to_string()).unwrap_or_default();
    write!(stream,"HTTP/1.1 {status}\r\nConnection: close\r\nETag: \"{tag}\"\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{text}",text.len()).unwrap();
}
fn take(
    v: &mut VisualTestContext,
    socket: &TcpListener,
    request: &str,
    tag: Option<&str>,
) -> impl Write + use<> {
    let mut accepted = None;
    wait_until(v, |_| {
        accepted = socket.accept().ok();
        accepted.is_some()
    });
    let stream = accepted.unwrap().0;
    stream.set_nonblocking(false).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut reader = BufReader::new(&stream);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    assert_eq!(line.trim(), format!("{request} HTTP/1.1"));
    let mut sent = None;
    loop {
        line.clear();
        assert_ne!(reader.read_line(&mut line).unwrap(), 0);
        if line.trim().is_empty() {
            break;
        }
        if let Some(value) = line.to_ascii_lowercase().strip_prefix("if-none-match: ") {
            sent = Some(value.trim().to_owned());
        }
    }
    assert_eq!(sent, tag.map(|s| format!("\"{s}\"")));
    stream
}
impl Rig {
    fn get(&mut self, profile: Option<&str>, tag: Option<&str>) -> impl Write + use<> {
        self.win
            .update(&mut self.v, |ws, w, cx| {
                let http = ws.secondary.upstream().http_client().unwrap();
                for force in [true, false] {
                    match profile {
                        Some(p) => rest::refresh_session_meta_with_http(ws, &http, p, force, w, cx),
                        None => rest::refresh_sidebar_usage_with_http(
                            ws, &http, &self.key, force, w, cx,
                        ),
                    }
                }
            })
            .unwrap();
        let path = match profile {
            Some(p) => format!("GET /api/sessions?limit=100&profile={p}"),
            None => format!("GET {SIDEBAR_USAGE_PATH}?{SIDEBAR_USAGE_QUERY}"),
        };
        take(&mut self.v, &self.near, &path, tag)
    }
    fn settle(&mut self, profile: Option<&str>) {
        let sk = profile.map_or(SyncKey::SidebarUsage, |p| SyncKey::SessionMeta(p.into()));
        wait_until(&mut self.v, |v| {
            v.update(|_, cx| with_shared(cx, |g| !g.flights.get(&sk).unwrap().is_in_flight()))
        });
    }
    fn check(&mut self, profile: &str, expected: bool) {
        self.win
            .update(&mut self.v, |ws, _, cx| {
                let check = |ws: &WingsWorkspace| {
                    let set = ws.live.cached_pinned.get(profile);
                    assert_eq!(
                        set.is_some_and(|s| s.contains(profile)),
                        expected,
                        "local {profile}"
                    );
                    let rows = ws.live.dirty_refresh.session_meta.for_profile(profile);
                    assert_eq!(
                        rows.iter().any(|r| r.id == profile && r.pinned),
                        expected,
                        "metadata {profile}"
                    );
                    if profile == "default" {
                        assert_eq!(
                            ws.workspace.sidebar.pinned.iter().any(|r| r.id == profile),
                            expected,
                            "projected pin"
                        );
                    }
                };
                check(ws);
                with_shared(cx, |g| {
                    assert_eq!(
                        g.pinned.get(profile).is_some_and(|s| s.contains(profile)),
                        expected,
                        "shared {profile}"
                    )
                });
                let key = super::conn_key(ws, cx).unwrap();
                super::hydrate_window_from_shared(ws, &key, profile, cx);
                check(ws);
            })
            .unwrap();
    }
    fn no_more(&mut self) {
        self.v.run_until_parked();
        assert!(!self.v.update(|_, cx| super::is_reading(cx)));
        assert!(self.near.accept().is_err() && self.away.accept().is_err());
    }
}

#[gpui::test]
fn remote_summary_keeps_home_pins_and_updates_other_agents(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx, "pins-projection");
    let old = r.get(None, None);
    r.select(0);
    let fresh = r.get(Some("default"), None);
    reply(fresh, Some(json!({"sessions":[row("default",true)]})), "d1");
    r.settle(Some("default"));
    r.check("default", true);
    r.select(1);
    reply(old, Some(summary(false, true, 3)), "s1");
    r.settle(None);
    r.check("default", true);
    r.check("ops", true);
    let next = r.get(None, Some("s1"));
    let clear = r.get(Some("default"), Some("d1"));
    reply(
        clear,
        Some(json!({"sessions":[row("default",false)]})),
        "d2",
    );
    r.settle(Some("default"));
    reply(next, Some(summary(true, false, 4)), "s2");
    r.settle(None);
    r.select(0);
    r.check("default", false);
    r.check("ops", false);
    r.win
        .read_with(&r.v, |ws, _| {
            assert_eq!(ws.live.cached_profile_usage["ops"], 4)
        })
        .unwrap();
    r.no_more();
}

#[gpui::test]
fn newer_profile_confirmation_wins_in_both_reply_orders(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx, "pins-order");
    let first = r.get(Some("ops"), None);
    reply(first, Some(json!({"sessions":[row("ops",true)]})), "ops1");
    r.settle(Some("ops"));
    for (i, summary_first) in [false, true].into_iter().enumerate() {
        let old = r.get(None, (i == 1).then_some("summary1"));
        let confirmed = r.get(Some("ops"), Some("ops1"));
        let stale = |old| {
            reply(
                old,
                Some(summary(false, false, i + 1)),
                if i == 0 { "summary1" } else { "summary2" },
            )
        };
        if summary_first {
            stale(old);
            r.settle(None);
            reply(confirmed, None, "ops1");
            r.settle(Some("ops"));
        } else {
            reply(confirmed, None, "ops1");
            r.settle(Some("ops"));
            stale(old);
            r.settle(None);
        }
        r.check("ops", true);
    }
    let old = r.get(None, Some("summary2"));
    let clear = r.get(Some("ops"), Some("ops1"));
    reply(clear, Some(json!({"sessions":[row("ops",false)]})), "ops2");
    r.settle(Some("ops"));
    reply(old, Some(summary(false, true, 3)), "summary3");
    r.settle(None);
    r.check("ops", false);
    // No permanent veto: an independent later summary is authoritative for ops.
    let next = r.get(None, Some("summary3"));
    reply(next, Some(summary(false, true, 4)), "summary4");
    r.settle(None);
    r.check("ops", true);
    r.no_more();
}

#[gpui::test]
fn newer_summary_keeps_its_pins_when_an_older_profile_list_finishes(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx, "pins-reverse");
    let old = r.get(Some("ops"), None);
    let latest = r.get(None, None);
    reply(latest, Some(summary(false, true, 4)), "s1");
    r.settle(None);
    r.check("ops", true);
    reply(
        old,
        Some(json!({"sessions":[{"id":"plain","profile":"ops","title":"Keep me"}]})),
        "ops1",
    );
    r.settle(Some("ops"));
    r.check("ops", true);
    r.win
        .read_with(&r.v, |ws, _| {
            assert!(
                ws.live
                    .dirty_refresh
                    .session_meta
                    .for_profile("ops")
                    .iter()
                    .any(|row| row.id == "plain")
            )
        })
        .unwrap();
    let later = r.get(Some("ops"), Some("ops1"));
    reply(later, None, "ops1");
    r.settle(Some("ops"));
    r.check("ops", false);
    r.no_more();
}

#[gpui::test]
fn unchanged_summary_does_not_reapply_an_old_pin_or_swallow_a_retry(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx, "pins-conditional");
    let home = r.get(Some("default"), None);
    reply(home, Some(json!({"sessions":[row("default",true)]})), "d1");
    r.settle(Some("default"));
    let old = r.get(None, None);
    reply(old, Some(summary(false, true, 3)), "s1");
    r.settle(None);
    r.check("default", true);
    r.check("ops", true);
    let held = r.get(None, Some("s1"));
    r.win
        .update(&mut r.v, |ws, w, cx| {
            let http = ws.secondary.upstream().http_client().unwrap();
            for _ in 0..3 {
                rest::refresh_sidebar_usage_with_http(ws, &http, "default", true, w, cx);
            }
        })
        .unwrap();
    let fresh = r.get(Some("ops"), None);
    reply(fresh, Some(json!({"sessions":[row("ops",false)]})), "ops1");
    r.settle(Some("ops"));
    reply(held, None, "s1");
    let next = take(
        &mut r.v,
        &r.near,
        &format!("GET {SIDEBAR_USAGE_PATH}?{SIDEBAR_USAGE_QUERY}"),
        Some("s1"),
    );
    r.check("ops", false);
    reply(next, Some(summary(false, true, 4)), "s2");
    r.settle(None);
    r.check("ops", true);
    r.check("default", true);
    r.no_more();
}

#[gpui::test]
fn a_local_pin_edit_outlives_the_earlier_sidebar_read(cx: &mut TestAppContext) {
    use crate::live_project::pinned::apply_cached_pin_value;
    let mut r = Rig::new(cx, "pins-local");
    let first = r.get(Some("ops"), None);
    reply(first, Some(json!({"sessions":[row("ops",true)]})), "ops1");
    r.settle(Some("ops"));
    let old = r.get(None, None);
    r.win
        .update(&mut r.v, |ws, _, cx| {
            apply_cached_pin_value(
                &mut ws.live,
                &ws.workspace.active_profile,
                "ops",
                "ops",
                false,
            );
            ws.project_client_now(cx);
        })
        .unwrap();
    reply(old, Some(summary(false, true, 3)), "s1");
    r.settle(None);
    r.win
        .read_with(&r.v, |ws, _| {
            assert!(ws.live.cached_pinned["ops"].is_empty())
        })
        .unwrap();
    let next = r.get(None, Some("s1"));
    reply(next, Some(summary(false, true, 4)), "s2");
    r.settle(None);
    r.check("ops", true);
    r.no_more();
}

#[gpui::test]
fn inbox_trailing_read_uses_the_parked_owner_during_another_dial(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx, "inbox-during-dial");
    let (other, account) = machine();
    r.read(false);
    r.read(true);
    let id = one(&mut r.remote);
    let key = remote_owner::encode("inbox-connecting", "default");
    r.win
        .update(&mut r.v, |ws, _, cx| {
            cx.update_global::<Pcg, _>(|g, _| {
                assert!(g.0.open_remote_session(&key, account, "third"));
                assert_ne!(g.0.phase, Phase::Online);
            });
            ws.project_client_now(cx);
        })
        .unwrap();
    r.answer(id, Ok(json!({"unread_count":3})));
    let trailing = one(&mut r.remote);
    assert_eq!(r.badge(), None);
    r.answer(trailing, Ok(json!({"unread_count":4})));
    assert_eq!(r.badge(), None);
    assert!(r.v.read(|cx| cx.global::<Pcg>().0.profile() == key));
    r.select(1);
    assert_eq!(r.badge(), Some(4));
    assert!(reads(&mut r.remote).is_empty() && other.accept().is_err());
}

#[gpui::test]
fn changed_registry_does_not_publish_or_rerun_the_old_owner(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx, "inbox-new-address");
    let (other, account) = machine();
    let original = remote_owner::account(&r.key).unwrap();
    r.read(false);
    r.read(true);
    let id = one(&mut r.remote);
    remote_owner::register(&r.key, &account);
    r.answer(id, Ok(json!({"unread_count":9})));
    assert!(reads(&mut r.remote).is_empty());
    remote_owner::register(&r.key, &original);
    r.win
        .update(&mut r.v, |ws, _, cx| sync_badges(ws, cx))
        .unwrap();
    assert_eq!(r.badge(), None);
    r.read(false);
    let fresh = one(&mut r.remote);
    r.answer(fresh, Ok(json!({"unread_count":4})));
    assert_eq!(r.badge(), Some(4));
    assert!(other.accept().is_err());
}

#[gpui::test]
fn a_new_summary_updates_pins_without_losing_a_warm_profile(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx, "pins-warm");
    let detail = r.get(Some("ops"), None);
    let newer = r.get(None, None);
    reply(
        detail,
        Some(json!({"sessions":[{"id":"plain","profile":"ops","title":"Keep me"}]})),
        "ops1",
    );
    r.settle(Some("ops"));
    reply(newer, Some(summary(false, true, 4)), "s1");
    r.settle(None);
    r.check("ops", true);
    r.win
        .update(&mut r.v, |ws, w, cx| {
            let http = ws.secondary.upstream().http_client().unwrap();
            rest::refresh_session_meta_with_http(ws, &http, "ops", false, w, cx);
            assert!(
                ws.live
                    .dirty_refresh
                    .session_meta
                    .for_profile("ops")
                    .iter()
                    .any(|row| row.id == "plain")
            );
        })
        .unwrap();
    r.no_more();
}

#[gpui::test]
fn sidecar_poll_maps_and_hidden_since_stay_bounded(cx: &mut TestAppContext) {
    use super::{
        SharedSidecarGlobal, record_window_visibility, sync_delegate_poll_out,
        sync_subagent_timestamps_out,
    };
    use std::time::Instant;

    install_test_guards();
    let opts = RuntimeOptions::default();
    let (tx, _rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.connect(Connection {
        url: "https://sidecar-bound.example.test".into(),
        token: "tok".into(),
        profile: "default".into(),
        ..Connection::default()
    });
    client.event(Event::Connecting(String::new()));
    client.event(Event::Connected);
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        cx.set_global(Pcg(client));
    });
    let main = cx.add_window(|_, cx| {
        WingsWorkspace::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Connected,
            opts.clone(),
            cx,
        )
    });
    let main_id = main.entity(cx).unwrap().entity_id();
    let base = Instant::now();
    let _ = main.update(cx, |ws, _, cx| {
        record_window_visibility(ws, main_id, false, base, cx);
    });
    for i in 1..=15u64 {
        let win = cx.add_window(|_, cx| {
            WingsWorkspace::from_loaded(
                LoadedWorkspace::empty(None),
                ConnectionMode::Connected,
                opts.clone(),
                cx,
            )
        });
        let wid = win.entity(cx).unwrap().entity_id();
        let _ = win.update(cx, |ws, w, cx| {
            record_window_visibility(ws, wid, false, base + Duration::from_secs(i), cx);
            w.remove_window();
        });
        cx.run_until_parked();
    }
    let live_vid = cx.read(|cx| cx.global::<Pcg>().0.tabs[0].view_id);
    let _ = main.update(cx, |ws, _, cx| {
        for i in 1..=200u64 {
            let at = base + Duration::from_millis(i);
            sync_subagent_timestamps_out(
                ws,
                Some(at),
                Some((live_vid + i, at)),
                Some((live_vid, format!("sub-{i}"), at)),
                cx,
            );
            sync_delegate_poll_out(ws, live_vid + i, i, at, cx);
        }
    });
    let (hidden, list, tail, deleg) = cx.read(|cx| {
        let g = cx.global::<SharedSidecarGlobal>();
        (
            g.hidden_since.len(),
            g.last_list_poll.len(),
            g.last_tail_poll.len(),
            g.delegate_poll.len(),
        )
    });
    assert_eq!(
        hidden, 1,
        "closed hidden windows must be evicted from hidden_since"
    );
    assert!(list <= 128, "last_list_poll must stay bounded, got {list}");
    assert!(tail <= 128, "last_tail_poll must stay bounded, got {tail}");
    assert!(deleg <= 128, "delegate_poll must stay bounded, got {deleg}");
}
