//! Two synthetic machines share a profile name and a job id. Only loopback records writes.
use super::tests::{wait_until, write_http};

use super::*;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
use crate::live_rest::parse_routines;
use crate::{RuntimeOptions, install_test_guards};
use gpui::VisualTestContext;
use serde_json::json;
use std::io::{BufRead, BufReader};
use std::net::TcpListener;
use std::time::Duration;
use tokio::sync::mpsc::unbounded_channel;
use wings_overview::model::OverviewAction;
use wings_protocol::api::Connection;
use wings_protocol::core::{Client, Phase};
use wings_protocol::remote_owner;

#[path = "routine_route_tests.rs"]
mod routine_route;

fn machine() -> (TcpListener, Connection) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    // Poll accept, but clear inherited nonblocking mode on each stream so read timeouts work.
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    (
        listener,
        Connection {
            url,
            ..Default::default()
        },
    )
}

fn rows(name: &str, enabled: bool) -> Vec<wings_overview::model::RoutineRowModel> {
    parse_routines(&json!({"jobs":[{"id":"daily", "name":name, "enabled":enabled}]}))
}

fn seed_source(ws: &mut WingsWorkspace, key: &str, b: &Connection, jobs: &[Value]) {
    ws.workspace.overview.routine_sources.insert(
        key.to_owned(),
        wings_overview::model::RoutineSource {
            revision: 1,
            address: normalize_base_url(&b.url),
            identity: wings_protocol::http_proxy::connection_identity_digest(b),
            profiles: job_profiles(jobs).collect(),
        }
        .into(),
    );
}

fn switch(ws: &WingsWorkspace, title: &str) -> OverviewAction {
    let state = &ws.workspace.overview;
    assert_eq!(state.routines.len(), 1);
    assert_eq!(state.routines[0].name, title);
    state.routine_toggle(&state.routines[0])
}

fn select(ws: &mut WingsWorkspace, cx: &mut Context<WingsWorkspace>, at: usize) {
    cx.update_global::<Pcg, _>(|g, _| assert!(g.0.select_silent(at)));
    ws.project_client_now(cx);
}

fn requests(vcx: &mut VisualTestContext, home: &TcpListener, away: &TcpListener) -> Vec<String> {
    let mut sent = Vec::new();
    wait_until(vcx, |vcx| {
        for (name, listener) in [("A", home), ("B", away)] {
            while let Ok((mut stream, _)) = listener.accept() {
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut line = String::new();
                BufReader::new(&stream).read_line(&mut line).unwrap();
                sent.push(format!("{name}: {}", line.trim()));
                write_http(&mut stream, "500 Internal Server Error", "{}");
            }
        }
        vcx.read(|cx| {
            cx.try_global::<PendingRoutineToggles>()
                .is_none_or(|p| p.0.is_empty())
        })
    });
    sent
}

#[gpui::test]
fn a_home_switch_never_posts_to_another_machines_daily(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let (home, a) = machine();
    let (away, b) = machine();
    let key = remote_owner::encode("routine-away", "default");
    let (tx, _commands) = unbounded_channel();
    let opts = RuntimeOptions::default();
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        let mut client = Client::new(tx);
        client.connect(a.clone());
        client.phase = Phase::Online;
        client.chat.stored = "near".into();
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
    let shown = win
        .update(&mut vcx, |ws, w, cx| {
            ws.secondary.upstream().set_connection(Some(a.clone()));
            routine_route::save(ws, &key, &b);
            let items = rows("A only", true);
            ws.live.cached_routines.insert("default".into(), items);
            ws.project_client_now(cx);
            let click = switch(ws, "A only");
            // A proxy replacement can precede the next projection, even with two local URLs.
            ws.secondary.upstream().set_connection(Some(b.clone()));
            ws.handle_overview_action(click.clone(), w, cx);
            assert!(ws.workspace.overview.routines[0].enabled);
            ws.secondary.upstream().set_connection(Some(a.clone()));
            cx.update_global::<Pcg, _>(|g, _| {
                assert!(g.0.open_remote_session(&key, b.clone(), "far"));
                g.0.phase = Phase::Online;
            });
            ws.project_client_now(cx);
            assert_eq!(ws.workspace.active_profile, key);
            let names = ws
                .workspace
                .overview
                .routines
                .iter()
                .map(|r| r.name.clone())
                .collect::<Vec<_>>();
            ws.handle_overview_action(click, w, cx);
            names
        })
        .unwrap();
    assert_eq!((shown, requests(&mut vcx, &home, &away)), (vec![], vec![]));
    let (near, far) = win
        .update(&mut vcx, |ws, w, cx| {
            assert!(!ws.workspace.overview.shows_add_routine());
            ws.live
                .cached_routines
                .insert(key.clone(), rows("B daily", false));
            // A normal wire job.profile must not discard the machine in the list's lookup key.
            seed_source(ws, &key, &b, &[json!({"id":"daily","profile":"default"})]);
            ws.project_client_now(cx);
            let far = switch(ws, "B daily");
            ws.project_client_now(cx);
            assert_eq!(far, switch(ws, "B daily"));
            select(ws, cx, 0);
            let near = switch(ws, "A only");
            assert!(ws.workspace.overview.shows_add_routine());
            ws.handle_overview_action(far.clone(), w, cx);
            assert!(ws.workspace.overview.routines[0].enabled);
            select(ws, cx, 1);
            ws.handle_overview_action(near.clone(), w, cx);
            assert!(!ws.workspace.overview.routines[0].enabled);
            (near, far)
        })
        .unwrap();
    assert!(requests(&mut vcx, &home, &away).is_empty());
    win.update(&mut vcx, |ws, w, cx| {
        ws.handle_overview_action(far.clone(), w, cx);
        assert!(ws.workspace.overview.routines[0].enabled);
        assert!(ws.live.cached_routines["default"][0].enabled);
        select(ws, cx, 0);
    })
    .unwrap();
    assert_eq!(
        requests(&mut vcx, &home, &away),
        ["B: POST /api/cron/jobs/daily/resume?profile=default HTTP/1.1"]
    );
    win.update(&mut vcx, |ws, w, cx| {
        assert!(!ws.live.cached_routines[&key][0].enabled);
        ws.handle_overview_action(switch(ws, "A only"), w, cx);
        assert!(!ws.workspace.overview.routines[0].enabled);
        select(ws, cx, 1);
    })
    .unwrap();
    assert_eq!(
        requests(&mut vcx, &home, &away),
        ["A: POST /api/cron/jobs/daily/pause?profile=default HTTP/1.1"]
    );
    win.update(&mut vcx, |ws, w, cx| {
        assert!(!ws.workspace.overview.routines[0].enabled);
        assert!(ws.live.cached_routines["default"][0].enabled);
        let other = remote_owner::encode("routine-away", "ops");
        cx.update_global::<Pcg, _>(|g, _| {
            assert!(g.0.open_remote_session(&other, b.clone(), "far"));
            g.0.phase = Phase::Online;
        });
        seed_source(ws, &other, &b, &[]);
        ws.live
            .cached_routines
            .insert(other, rows("B daily", false));
        ws.project_client_now(cx);
        ws.handle_overview_action(far, w, cx);
        assert!(!ws.workspace.overview.routines[0].enabled);
        ws.handle_overview_action(switch(ws, "B daily"), w, cx);
    })
    .unwrap();
    assert_eq!(
        requests(&mut vcx, &home, &away),
        ["B: POST /api/cron/jobs/daily/resume?profile=ops HTTP/1.1"]
    );
    win.update(&mut vcx, |ws, w, cx| {
        select(ws, cx, 0);
        let before = switch(ws, "A only");
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.new_tab();
            g.0.chat.stored = "second".into();
        });
        ws.project_client_now(cx);
        ws.handle_overview_action(before, w, cx);
        assert!(ws.workspace.overview.routines[0].enabled);
        select(ws, cx, 0);
        ws.live.connection_generation += 1;
        ws.project_client_now(cx);
        ws.handle_overview_action(near, w, cx);
        assert!(ws.workspace.overview.routines[0].enabled);
    })
    .unwrap();
    assert!(requests(&mut vcx, &home, &away).is_empty());

    // Finish the actual home GET only after switching back to B. The response should
    // replace A's snapshot without changing B's row, even on a repeated projection.
    win.update(&mut vcx, |ws, w, cx| {
        ws.live.last_phase = Some(Phase::Online);
        let http = ws.secondary.upstream().http_client().unwrap();
        crate::live_client::sync::rest::refresh_routines_with_http(
            ws, &http, "default", true, w, cx,
        );
        select(ws, cx, 1);
    })
    .unwrap();
    let mut request = None;
    wait_until(&mut vcx, |_| {
        request = home.accept().ok();
        request.is_some()
    });
    let (mut stream, _) = request.unwrap();
    stream.set_nonblocking(false).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut line = String::new();
    BufReader::new(&stream).read_line(&mut line).unwrap();
    assert_eq!(line.trim(), "GET /api/cron/jobs?profile=default HTTP/1.1");
    write_http(
        &mut stream,
        "200 OK",
        r#"{"jobs":[{"id":"daily","name":"A updated","enabled":false}]}"#,
    );
    wait_until(&mut vcx, |vcx| {
        win.read_with(vcx, |ws, _| {
            ws.live.cached_routines["default"][0].name == "A updated"
        })
        .unwrap()
    });
    win.update(&mut vcx, |ws, w, cx| {
        assert_eq!(ws.workspace.active_profile, key);
        let shown = switch(ws, "B daily");
        ws.project_client_now(cx);
        assert_eq!(shown, switch(ws, "B daily"));
        select(ws, cx, 0);
        assert_eq!(ws.workspace.overview.routines, rows("A updated", false));
        ws.handle_overview_action(shown, w, cx);
        assert!(!ws.workspace.overview.routines[0].enabled);
    })
    .unwrap();
    assert!(requests(&mut vcx, &home, &away).is_empty());
}

#[gpui::test]
fn same_id_press_cannot_finish_on_the_replacement_machine(cx: &mut gpui::TestAppContext) {
    use gpui::{IntoElement, Modifiers, MouseButton, Render};
    use std::cell::RefCell;
    use std::rc::Rc;
    use wings_overview::model::OverviewState;
    use wings_overview::sections::render_routines_section;
    use wings_ui::Theme;

    install_test_guards();
    struct Pane(OverviewState, Rc<RefCell<Vec<OverviewAction>>>);
    impl Render for Pane {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let log = self.1.clone();
            render_routines_section(&self.0, &Theme::dark(), move |a, _, _| {
                log.borrow_mut().push(a)
            })
        }
    }
    let state = |connection: &str| OverviewState {
        routines: rows("Daily", true),
        routine_scope: Some(
            RoutineScope {
                connection: connection.into(),
                profile: "default".into(),
                generation: 0,
                tab: Some((1, 1)),
                revision: 0,
            }
            .into(),
        ),
        ..Default::default()
    };
    let log = Rc::new(RefCell::new(Vec::new()));
    let win = cx.add_window(|_, _| Pane(state("A"), log.clone()));
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    let _ = vcx.refresh();
    vcx.run_until_parked();
    let button = vcx
        .debug_bounds("overview-routine-toggle")
        .unwrap()
        .center();
    vcx.simulate_mouse_down(button, MouseButton::Left, Modifiers::none());
    win.update(&mut vcx, |pane, _, cx| {
        pane.0 = state("B");
        cx.notify();
    })
    .unwrap();
    let _ = vcx.refresh();
    vcx.run_until_parked();
    vcx.simulate_mouse_up(button, MouseButton::Left, Modifiers::none());
    assert!(log.borrow().is_empty());
    vcx.simulate_click(button, Modifiers::none());
    let b = state("B");
    assert_eq!(*log.borrow(), [b.routine_toggle(&b.routines[0])]);
}
