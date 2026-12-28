//! Conditional routine list → projected switch → real POST → automatic list confirmation.
use super::*;
use crate::live_client::sync::{is_reading, rest};
use crate::upstream::connection_store::SavedConnection;
use gpui::WindowHandle;
use std::io::Write;
use tokio::sync::mpsc::UnboundedReceiver;
use wings_protocol::api::Command;

const LIST: &str = "GET /api/cron/jobs?profile=default HTTP/1.1";
const RESUME: &str = "POST /api/cron/jobs/daily/resume?profile=ops HTTP/1.1";
const INITIAL: &str =
    r#"{"jobs":[{"id":"daily","profile":"ops","name":"B original","state":"paused"}]}"#;
const CONFIRMED: &str = r#"{"jobs":[{"id":"daily","name":"B confirmed","state":"scheduled"}]}"#;

fn take(vcx: &mut VisualTestContext, listener: &TcpListener, expected: &str) -> impl Write + use<> {
    take_conditional(vcx, listener, expected, false)
}

fn take_conditional(
    vcx: &mut VisualTestContext,
    listener: &TcpListener,
    expected: &str,
    require_tag: bool,
) -> impl Write + use<> {
    take_version(vcx, listener, expected, require_tag.then_some(1))
}

fn take_version(
    vcx: &mut VisualTestContext,
    listener: &TcpListener,
    expected: &str,
    version: Option<u32>,
) -> impl Write + use<> {
    let mut request = None;
    wait_until(vcx, |_| {
        request = listener.accept().ok();
        request.is_some()
    });
    let stream = request.unwrap().0;
    stream.set_nonblocking(false).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut reader = BufReader::new(&stream);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    assert_eq!(line.trim(), expected);
    let mut tag = None;
    loop {
        line.clear();
        assert_ne!(reader.read_line(&mut line).unwrap(), 0);
        if let Some(value) = line.to_ascii_lowercase().strip_prefix("if-none-match:") {
            tag = Some(value.trim().to_owned());
        }
        if line.trim().is_empty() {
            break;
        }
    }
    if let Some(n) = version {
        assert_eq!(tag, Some(format!("\"jobs-{n}\"")));
    }
    stream
}

pub(super) fn save(ws: &WingsWorkspace, key: &str, b: &Connection) {
    let (id, _) = remote_owner::decode(key).unwrap();
    ws.secondary.upstream().with_store(|store| {
        *store = Default::default();
        store
            .save_all(vec![SavedConnection {
                id: id.into(),
                url: b.url.clone(),
                kind: "remote".into(),
                auth_mode: "token".into(),
                ..Default::default()
            }])
            .unwrap();
    });
}

#[path = "routine_confirm_tests.rs"]
mod confirmation;

struct Rig {
    win: WindowHandle<WingsWorkspace>,
    vcx: VisualTestContext,
    home: TcpListener,
    away: TcpListener,
    key: String,
    commands: UnboundedReceiver<Command>,
}

impl Rig {
    fn open(cx: &mut gpui::TestAppContext, name: &str) -> Self {
        install_test_guards();
        let (home, a) = machine();
        let (away, b) = machine();
        let key = remote_owner::encode(name, "default");
        let (tx, commands) = unbounded_channel();
        let opts = RuntimeOptions::default();
        cx.update(|cx| {
            register_globals(cx, opts.clone(), None);
            let mut client = Client::new(tx);
            client.connect(a.clone());
            client.phase = Phase::Online;
            client.chat.stored = "near".into();
            client.list(false);
            cx.set_global(Pcg(client));
        });
        let win = cx.add_window(|_, cx| {
            WingsWorkspace::from_loaded(
                LoadedWorkspace::empty(None),
                ConnectionMode::Connected,
                opts,
                cx,
            )
        });
        let mut vcx = VisualTestContext::from_window(win.into(), cx);
        vcx.background_executor.allow_parking();
        win.update(&mut vcx, |ws, _, cx| {
            ws.live.last_phase = Some(Phase::Online);
            ws.secondary.upstream().set_connection(Some(a));
            save(ws, &key, &b);
            ws.live
                .cached_routines
                .insert("default".into(), rows("A only", true));
            ws.project_client_now(cx);
            cx.update_global::<Pcg, _>(|g, _| {
                let home_epoch = g.0.sidebar_epoch;
                assert!(g.0.open_remote_session(&key, b, "far"));
                g.0.phase = Phase::Online;
                assert_ne!(g.0.sidebar_epoch, home_epoch);
            });
            ws.project_client_now(cx);
            assert!(ws.workspace.overview.routines.is_empty());
        })
        .unwrap();
        Self {
            win,
            vcx,
            home,
            away,
            key,
            commands,
        }
    }

    fn new(cx: &mut gpui::TestAppContext, name: &str) -> Self {
        let mut rig = Self::open(cx, name);
        rig.read();
        write_http(
            &mut take(&mut rig.vcx, &rig.away, LIST),
            "200 OK\r\nETag: \"jobs-1\"",
            INITIAL,
        );
        rig.settle();
        rig.action("B original");
        rig
    }

    fn read(&mut self) {
        self.win
            .update(&mut self.vcx, |ws, w, cx| {
                // The jobs subread of a profile sidecar refresh, with only the explicit loopback client.
                let http = ws.secondary.upstream().http_client().unwrap();
                rest::refresh_routines_with_http(ws, &http, &self.key, true, w, cx);
            })
            .unwrap();
    }

    fn rebind(&mut self, replacement: &Connection) {
        self.win
            .update(&mut self.vcx, |ws, _, cx| {
                save(ws, &self.key, replacement);
                remote_owner::register(&self.key, replacement);
                cx.update_global::<Pcg, _>(|g, _| {
                    let tab = (g.0.view_id, g.0.binding);
                    g.0.retarget(replacement.url.clone(), String::new(), false)
                        .unwrap();
                    g.0.phase = Phase::Online;
                    assert_eq!(tab, (g.0.view_id, g.0.binding));
                });
                ws.project_client_now(cx);
                assert!(
                    ws.workspace.overview.routines.is_empty(),
                    "old rows after rebind"
                );
            })
            .unwrap();
    }

    // Observe the actual task, not the shared flight (which might already be its successor).
    fn tracked_read(&mut self) -> std::sync::mpsc::Receiver<()> {
        self.win
            .update(&mut self.vcx, |ws, w, cx| {
                let home = ws.secondary.upstream().http_client().unwrap();
                let list = routine::ListClient::resolve(ws, &home, &self.key, None, cx).unwrap();
                let task = list.start(ws, true, w, cx).unwrap();
                let (tx, rx) = std::sync::mpsc::channel();
                cx.spawn(async move |_, _| {
                    task.await;
                    tx.send(()).unwrap();
                })
                .detach();
                rx
            })
            .unwrap()
    }

    fn settle(&mut self) {
        wait_until(&mut self.vcx, |v| v.update(|_, cx| !is_reading(cx)));
    }

    fn action(&self, title: &str) -> OverviewAction {
        self.win
            .read_with(&self.vcx, |ws, _| switch(ws, title))
            .unwrap()
    }

    fn dispatch(&mut self, action: OverviewAction) {
        self.win
            .update(&mut self.vcx, |ws, w, cx| {
                ws.handle_overview_action(action, w, cx)
            })
            .unwrap();
    }

    fn resume(&mut self) {
        self.dispatch(self.action("B original"));
        self.dispatch(self.action("B original"));
        self.win
            .read_with(&self.vcx, |ws, cx| {
                assert!(!ws.workspace.overview.routines[0].enabled);
                assert_eq!(
                    ws.live.cached_routines[&self.key],
                    rows("B original", false)
                );
                assert!(ws.live.cached_routines["default"][0].enabled);
                assert_eq!(cx.global::<PendingRoutineToggles>().0.len(), 1);
            })
            .unwrap();
    }
}

#[gpui::test]
fn success_survives_visible_home_sidebar_pass(cx: &mut gpui::TestAppContext) {
    let mut rig = Rig::new(cx, "routine-confirm");
    rig.resume();
    write_http(&mut take(&mut rig.vcx, &rig.away, RESUME), "200 OK", "{}");
    // No manual read: the successful POST itself must have sent this list request.
    let mut reply = take(&mut rig.vcx, &rig.away, LIST);
    rig.win
        .update(&mut rig.vcx, |ws, w, cx| {
            assert_eq!(cx.global::<PendingRoutineToggles>().0.len(), 1);
            assert!(is_reading(cx));
            let front = crate::remote_tabs::pause(cx);
            assert!(front.is_some());
            rest::drain_network_dirty_at(ws, false, true, std::time::Instant::now(), None, w, cx);
            crate::remote_tabs::resume(ws, front, cx);
            assert_eq!(ws.workspace.active_profile, rig.key);
            assert!(is_reading(cx), "home pass discarded B's confirmation");
        })
        .unwrap();
    write_http(&mut reply, "200 OK", CONFIRMED);
    drop(reply);
    rig.settle();
    rig.win
        .update(&mut rig.vcx, |ws, w, cx| {
            assert!(cx.global::<PendingRoutineToggles>().0.is_empty());
            assert_eq!(ws.live.cached_routines[&rig.key], rows("B confirmed", true));
            let stale = switch(ws, "B confirmed");
            assert!(ws.workspace.overview.routines[0].enabled);
            select(ws, cx, 0);
            assert_eq!(ws.workspace.overview.routines, rows("A only", true));
            ws.handle_overview_action(stale, w, cx);
            select(ws, cx, 1);
            let _ = switch(ws, "B confirmed");
        })
        .unwrap();
    assert!(requests(&mut rig.vcx, &rig.home, &rig.away).is_empty());
    rig.dispatch(rig.action("B confirmed"));
    assert_eq!(
        requests(&mut rig.vcx, &rig.home, &rig.away),
        ["B: POST /api/cron/jobs/daily/pause?profile=default HTTP/1.1"]
    );
}

#[gpui::test]
fn replacement_route_never_drives_previous_slot(cx: &mut gpui::TestAppContext) {
    let mut rig = Rig::new(cx, "routine-replacement");
    let (edited, b2) = machine();
    let before = rig.action("B original");
    rig.win
        .read_with(&rig.vcx, |ws, _| save(ws, &rig.key, &b2))
        .unwrap();
    // The saved address can change before the fleet reload updates its route.
    rig.dispatch(before.clone());
    assert!(requests(&mut rig.vcx, &rig.away, &edited).is_empty());
    remote_owner::register(&rig.key, &b2);
    rig.dispatch(before.clone());
    rig.read();
    assert!(!rig.vcx.update(|_, cx| is_reading(cx)));
    rig.win
        .update(&mut rig.vcx, |ws, _, cx| {
            ws.project_client_now(cx);
            assert!(ws.workspace.overview.routines.is_empty());
        })
        .unwrap();
    rig.dispatch(before.clone());
    assert!(requests(&mut rig.vcx, &rig.away, &edited).is_empty());
    assert!(rig.home.accept().is_err());
    rig.rebind(&b2);
    rig.read();
    write_http(
        &mut take(&mut rig.vcx, &edited, LIST),
        "200 OK",
        &INITIAL.replace("B original", "B replacement"),
    );
    rig.settle();
    rig.dispatch(before);
    assert!(requests(&mut rig.vcx, &rig.away, &edited).is_empty());
    rig.dispatch(rig.action("B replacement"));
    assert_eq!(
        requests(&mut rig.vcx, &rig.away, &edited),
        [format!("B: {RESUME}")]
    );
    assert!(rig.home.accept().is_err());
}

#[gpui::test]
fn a_late_post_cannot_refresh_or_roll_back_the_replacement(cx: &mut gpui::TestAppContext) {
    for (name, status) in [
        ("routine-old-ok", "200 OK"),
        ("routine-old-failed", "500 Internal Server Error"),
    ] {
        let mut rig = Rig::new(cx, name);
        rig.resume();
        let mut old = take(&mut rig.vcx, &rig.away, RESUME);
        let (edited, b2) = machine();
        rig.rebind(&b2);
        rig.read();
        write_http(&mut take(&mut rig.vcx, &edited, LIST), "200 OK", CONFIRMED);
        rig.settle();
        let fresh = rig.action("B confirmed");
        write_http(&mut old, status, "{}");
        drop(old);
        wait_until(&mut rig.vcx, |v| {
            v.read(|cx| cx.global::<PendingRoutineToggles>().0.is_empty())
        });
        assert_eq!(fresh, rig.action("B confirmed"));
        assert!(!rig.vcx.update(|_, cx| is_reading(cx)));
        assert!(requests(&mut rig.vcx, &rig.away, &edited).is_empty());
        assert!(rig.home.accept().is_err());
    }
}

#[gpui::test]
fn replaced_flights_do_not_accept_the_old_rows_or_job_profile(cx: &mut gpui::TestAppContext) {
    for (name, first) in [("routine-old-first", true), ("routine-old-last", false)] {
        let mut rig = Rig::new(cx, name);
        // Reset the shared read state at both starts: old code reused token 1.
        rig.vcx.update(|_, cx| sync::clear_shared(cx));
        let done = rig.tracked_read();
        let mut old = take(&mut rig.vcx, &rig.away, LIST);
        rig.win
            .update(&mut rig.vcx, |ws, _, cx| {
                ws.live.connection_generation += 1;
                sync::clear_shared(cx);
                ws.project_client_now(cx);
            })
            .unwrap();
        rig.read();
        let mut new = take(&mut rig.vcx, &rig.away, LIST);
        if !first {
            write_http(&mut new, "200 OK", CONFIRMED);
            rig.settle();
        }
        write_http(&mut old, "200 OK", INITIAL);
        drop(old);
        wait_until(&mut rig.vcx, |_| done.try_recv().is_ok());
        if first {
            assert!(
                rig.vcx.update(|_, cx| is_reading(cx)),
                "old response consumed replacement"
            );
            write_http(&mut new, "200 OK", CONFIRMED);
            rig.settle();
        }
        rig.dispatch(rig.action("B confirmed"));
        assert_eq!(
            requests(&mut rig.vcx, &rig.home, &rig.away),
            ["B: POST /api/cron/jobs/daily/pause?profile=default HTTP/1.1"]
        );
    }
}

#[gpui::test]
fn pinned_switch_checks_the_real_view_binding_and_reconciles_off_tab(
    cx: &mut gpui::TestAppContext,
) {
    let mut rig = Rig::new(cx, "routine-pinned");
    let stale = rig.action("B original");
    rig.win
        .update(&mut rig.vcx, |ws, w, cx| {
            cx.update_global::<Pcg, _>(|g, _| {
                let (view, binding) = (g.0.view_id, g.0.binding);
                g.0.refresh_chat();
                assert_eq!(g.0.view_id, view);
                assert_ne!(g.0.binding, binding);
            });
            ws.handle_overview_action(stale, w, cx);
            assert!(!ws.workspace.overview.routines[0].enabled);
            ws.project_client_now(cx);
            ws.live.multi_window_pinned = true;
            cx.update_global::<Pcg, _>(|g, _| assert!(g.0.select_silent(0)));
        })
        .unwrap();
    rig.resume();
    write_http(&mut take(&mut rig.vcx, &rig.away, RESUME), "200 OK", "{}");
    let mut refresh = take(&mut rig.vcx, &rig.away, LIST);
    rig.win
        .update(&mut rig.vcx, |ws, _, cx| {
            assert_eq!(cx.global::<Pcg>().0.selected, 0);
            ws.live.multi_window_pinned = false;
            ws.project_client_now(cx);
            assert_eq!(ws.workspace.overview.routines, rows("A only", true));
        })
        .unwrap();
    write_http(&mut refresh, "200 OK", CONFIRMED);
    drop(refresh);
    rig.settle();
    rig.win
        .update(&mut rig.vcx, |ws, _, cx| {
            assert_eq!(ws.workspace.overview.routines, rows("A only", true));
            select(ws, cx, 1);
            let _ = switch(ws, "B confirmed");
        })
        .unwrap();
    assert!(requests(&mut rig.vcx, &rig.home, &rig.away).is_empty());
}

#[gpui::test]
fn unchanged_then_coalesced_and_empty_lists_keep_one_owner(cx: &mut gpui::TestAppContext) {
    let mut rig = Rig::new(cx, "routine-conditional");
    let original = rig.action("B original");
    rig.read();
    let mut unchanged = take_conditional(&mut rig.vcx, &rig.away, LIST, true);
    write_http(&mut unchanged, "304 Not Modified", "");
    drop(unchanged);
    rig.settle();
    assert_eq!(original, rig.action("B original"));
    rig.read();
    let mut first = take_conditional(&mut rig.vcx, &rig.away, LIST, true);
    rig.read();
    rig.read();
    write_http(&mut first, "200 OK\r\nETag: \"jobs-2\"", CONFIRMED);
    drop(first);
    let mut trailing = take_version(&mut rig.vcx, &rig.away, LIST, Some(2));
    write_http(&mut trailing, "304 Not Modified", "");
    drop(trailing);
    rig.settle();
    let _ = rig.action("B confirmed");
    rig.read();
    write_http(
        &mut take(&mut rig.vcx, &rig.away, LIST),
        "200 OK",
        r#"{"jobs":[]}"#,
    );
    rig.settle();
    rig.win
        .read_with(&rig.vcx, |ws, _| {
            assert!(ws.workspace.overview.routines.is_empty());
            assert!(ws.live.cached_routines[&rig.key].is_empty());
        })
        .unwrap();
    assert!(requests(&mut rig.vcx, &rig.home, &rig.away).is_empty());
}

#[gpui::test]
fn moving_the_remote_chat_refreshes_that_slots_sidecars(cx: &mut gpui::TestAppContext) {
    use wings_protocol::api::Event;
    let mut rig = Rig::open(cx, "routine-move");
    let (slot, mut remote) = std::iter::from_fn(|| rig.commands.try_recv().ok())
        .find_map(|cmd| match cmd {
            Command::Fork { slot, commands } => Some((slot, commands)),
            _ => None,
        })
        .unwrap();
    rig.win
        .update(&mut rig.vcx, |ws, w, cx| {
            let view = cx.update_global::<Pcg, _>(|g, _| {
                g.0.chat.id = "live-far".into();
                g.0.chat.cwd = Some("/srv/previous".into());
                g.0.view_id
            });
            assert!(ws.change_session_cwd(view, "/srv/next", w, cx));
        })
        .unwrap();
    let id = std::iter::from_fn(|| remote.try_recv().ok())
        .find_map(|cmd| match cmd {
            Command::Rpc { id, method, params } if method == "session.mutate" => {
                assert_eq!(params["profile"], "default");
                assert_eq!(params["operation"], "workspace");
                Some(id)
            }
            _ => None,
        })
        .expect("workspace move on B");
    let receipt = json!({
        "session_id":"live-far", "operation":"workspace", "profile":"default",
        "cwd":"/srv/next", "revision":1
    });
    rig.vcx.update(|_, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            let event = Event::Result {
                id,
                result: Ok(receipt),
            };
            g.0.event(Event::Agent {
                slot,
                event: Box::new(event),
            });
        })
    });
    rig.vcx.run_until_parked();
    rig.win
        .read_with(&rig.vcx, |ws, cx| {
            assert_eq!(cx.global::<Pcg>().0.chat.cwd.as_deref(), Some("/srv/next"));
            assert_eq!(ws.live.projects_fetch_seq.get(&rig.key), Some(&1));
        })
        .unwrap();
    // Guards keep ambient REST off. Exercise the jobs leg with the explicit loopback client.
    rig.read();
    write_http(&mut take(&mut rig.vcx, &rig.away, LIST), "200 OK", INITIAL);
    rig.settle();
    let _ = rig.action("B original");
    assert!(requests(&mut rig.vcx, &rig.home, &rig.away).is_empty());
}

#[gpui::test]
fn edited_machine_drops_inflight_confirmation_and_its_profile_overrides(
    cx: &mut gpui::TestAppContext,
) {
    let mut rig = Rig::new(cx, "routine-edit-answer");
    rig.resume();
    write_http(&mut take(&mut rig.vcx, &rig.away, RESUME), "200 OK", "{}");
    let mut reply = take(&mut rig.vcx, &rig.away, LIST);
    let (edited, b2) = machine();
    remote_owner::register(&rig.key, &b2);
    write_http(&mut reply, "200 OK", CONFIRMED);
    drop(reply);
    rig.settle();
    rig.win
        .read_with(&rig.vcx, |ws, _| {
            assert_eq!(ws.live.cached_routines[&rig.key], rows("B original", false));
            assert_eq!(
                ws.workspace.overview.routine_sources[&rig.key].profiles["daily"],
                "ops"
            );
        })
        .unwrap();
    rig.dispatch(rig.action("B original"));
    assert!(requests(&mut rig.vcx, &rig.away, &edited).is_empty());
    assert!(rig.home.accept().is_err());
}
#[gpui::test]
fn newer_list_cannot_be_rolled_back_by_a_superseded_job(cx: &mut gpui::TestAppContext) {
    let mut rig = Rig::new(cx, "routine-new-job");
    rig.resume();
    let mut pending = take(&mut rig.vcx, &rig.away, RESUME);
    // Same machine, id and list, but this row now belongs to default instead of ops.
    rig.read();
    write_http(
        &mut take(&mut rig.vcx, &rig.away, LIST),
        "200 OK",
        CONFIRMED,
    );
    rig.settle();
    let current = rig.action("B confirmed");
    write_http(&mut pending, "500 Internal Server Error", "{}");
    drop(pending);
    wait_until(&mut rig.vcx, |v| {
        v.read(|cx| cx.global::<PendingRoutineToggles>().0.is_empty())
    });
    assert_eq!(current, rig.action("B confirmed"));
    assert!(requests(&mut rig.vcx, &rig.home, &rig.away).is_empty());
}

#[gpui::test]
fn identical_read_keeps_the_switch_but_a_new_job_owner_invalidates_it(
    cx: &mut gpui::TestAppContext,
) {
    let mut rig = Rig::new(cx, "routine-same");
    let before = rig.action("B original");
    rig.read();
    write_http(&mut take(&mut rig.vcx, &rig.away, LIST), "200 OK", INITIAL);
    rig.settle();
    assert_eq!(before, rig.action("B original"));
    rig.read();
    write_http(
        &mut take(&mut rig.vcx, &rig.away, LIST),
        "200 OK",
        &INITIAL.replace("ops", "lab"),
    );
    rig.settle();
    rig.dispatch(before);
    assert!(requests(&mut rig.vcx, &rig.home, &rig.away).is_empty());
    rig.dispatch(rig.action("B original"));
    assert_eq!(
        requests(&mut rig.vcx, &rig.home, &rig.away),
        ["B: POST /api/cron/jobs/daily/resume?profile=lab HTTP/1.1"]
    );
}
