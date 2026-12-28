//! Mounted switches and loopback only: each accepted request is answered explicitly.
use super::*;
use gpui::{Modifiers, MouseButton};

#[path = "routine_window_tests.rs"]
mod windows;

const PAUSE: &str = "POST /api/cron/jobs/daily/pause?profile=ops HTTP/1.1";
const FAIL: &str = "500 Internal Server Error";

impl Rig {
    fn mounted(cx: &mut gpui::TestAppContext, name: &str) -> Self {
        let mut r = Self::new(cx, name);
        r.win
            .update(&mut r.vcx, |ws, _, cx| {
                ws.shell.overview_open = true;
                cx.notify();
            })
            .unwrap();
        r
    }

    fn point(&mut self) -> gpui::Point<gpui::Pixels> {
        let _ = self.vcx.refresh();
        self.vcx.run_until_parked();
        self.vcx
            .debug_bounds("overview-routine-toggle")
            .unwrap()
            .center()
    }

    fn assert_thumb(&mut self, opacity: f32) {
        let bounds = self.vcx.debug_bounds("overview-routine-toggle").unwrap();
        self.win
            .update(&mut self.vcx, |ws, window, _| {
                let bounds = bounds.scale(window.scale_factor());
                let thumb = ws
                    .theme
                    .switch_thumb(ws.workspace.overview.routines[0].enabled)
                    .opacity(opacity);
                assert!(
                    window.painted_quads().iter().any(|q| {
                        bounds.contains(&q.bounds.center()) && q.background == thumb.into()
                    }),
                    "missing switch thumb at opacity {opacity}"
                );
            })
            .unwrap();
    }

    fn click(&mut self) {
        let p = self.point();
        self.vcx.simulate_click(p, Modifiers::none());
    }

    fn pending(&self, visible: usize, total: usize) {
        self.win
            .read_with(&self.vcx, |ws, cx| {
                let pane = &ws.workspace.overview;
                assert_eq!(
                    pane.pending_routines.iter().filter(|p| p.visible).count(),
                    visible
                );
                assert_eq!(cx.global::<PendingRoutineToggles>().0.len(), total);
            })
            .unwrap();
    }

    fn waiting(&mut self, count: usize) {
        wait_until(&mut self.vcx, |v| {
            v.read(|cx| routine::waiting(&self.key, cx) == count)
        });
    }

    fn quiet(&mut self) {
        self.vcx.run_until_parked();
        assert!(self.home.accept().is_err() && self.away.accept().is_err());
    }

    fn start_resume(&mut self) -> impl Write + use<> {
        self.click();
        let post = take(&mut self.vcx, &self.away, RESUME);
        self.pending(1, 1);
        post
    }
}

#[gpui::test]
fn no_reverse_click_before_the_confirming_list(cx: &mut gpui::TestAppContext) {
    for (name, status, next) in [
        ("confirm-ok", "200 OK", PAUSE),
        ("confirm-error", FAIL, RESUME),
        ("confirm-cached", "304 Not Modified", RESUME),
    ] {
        let mut r = Rig::mounted(cx, name);
        let mut post = r.start_resume();
        let listed = r.action("B original");
        assert!(matches!(
            listed,
            OverviewAction::ToggleOwnedRoutine { enabled: false, .. }
        ));
        let p = r.point();
        r.vcx
            .simulate_mouse_down(p, MouseButton::Left, Modifiers::none());
        write_http(&mut post, "200 OK", "{}");
        let mut held = take_conditional(&mut r.vcx, &r.away, LIST, true);
        assert_eq!(p, r.point());
        r.assert_thumb(0.5);
        r.vcx
            .simulate_mouse_up(p, MouseButton::Left, Modifiers::none());
        r.click();
        r.dispatch(listed.clone());
        assert_eq!(listed, r.action("B original"));
        r.pending(1, 1);
        r.quiet();
        // A press that starts disabled cannot complete on the newly active switch.
        // In particular a failed GET changes neither revision nor checked state.
        r.vcx
            .simulate_mouse_down(p, MouseButton::Left, Modifiers::none());
        let body = INITIAL.replace("paused", "scheduled");
        write_http(
            &mut held,
            status,
            if status == "200 OK" { &body } else { "" },
        );
        r.settle();
        r.pending(0, 0);
        assert_eq!(p, r.point());
        r.assert_thumb(1.0);
        r.vcx
            .simulate_mouse_up(p, MouseButton::Left, Modifiers::none());
        assert!(requests(&mut r.vcx, &r.home, &r.away).is_empty());
        r.click();
        write_http(&mut take(&mut r.vcx, &r.away, next), "200 OK", "{}");
        let mut second = take(&mut r.vcx, &r.away, LIST);
        r.pending(1, 1);
        write_http(
            &mut second,
            "200 OK",
            if next == PAUSE { INITIAL } else { &body },
        );
        r.settle();
        r.pending(0, 0);
        assert_eq!(
            r.win
                .read_with(&r.vcx, |ws, _| ws.workspace.overview.routines[0].enabled)
                .unwrap(),
            next == RESUME
        );
        r.quiet();
    }
}

#[gpui::test]
fn two_updates_join_one_trailing_confirmation(cx: &mut gpui::TestAppContext) {
    let mut r = Rig::open(cx, "confirm-joined");
    let jobs = json!({"jobs":[
        {"id":"daily", "profile":"ops", "state":"paused"},
        {"id":"weekly", "profile":"ops", "state":"paused"}
    ]})
    .to_string();
    r.read();
    write_http(&mut take(&mut r.vcx, &r.away, LIST), "200 OK", &jobs);
    r.settle();
    r.read();
    let mut earlier = take(&mut r.vcx, &r.away, LIST);
    let action = |r: &Rig, i: usize| {
        r.win
            .read_with(&r.vcx, |ws, _| {
                let pane = &ws.workspace.overview;
                pane.routine_toggle(&pane.routines[i])
            })
            .unwrap()
    };
    for (i, path) in [
        RESUME,
        "POST /api/cron/jobs/weekly/resume?profile=ops HTTP/1.1",
    ]
    .into_iter()
    .enumerate()
    {
        r.dispatch(action(&r, i));
        write_http(&mut take(&mut r.vcx, &r.away, path), "200 OK", "{}");
        r.waiting(i + 1);
    }
    r.pending(2, 2);
    r.quiet();
    write_http(
        &mut earlier,
        "200 OK\r\nETag: \"jobs-2\"",
        &jobs.replace("paused", "scheduled"),
    );
    let mut last = take_version(&mut r.vcx, &r.away, LIST, Some(2));
    r.pending(2, 2);
    for i in 0..2 {
        r.dispatch(action(&r, i));
    }
    r.quiet();
    write_http(&mut last, "304 Not Modified", "");
    r.settle();
    r.pending(0, 0);
    r.win
        .read_with(&r.vcx, |ws, _| {
            let rows = &ws.workspace.overview.routines;
            assert_eq!(rows.len(), 2);
            assert!(rows.iter().all(|r| r.enabled));
        })
        .unwrap();
    r.dispatch(action(&r, 0));
    assert_eq!(
        requests(&mut r.vcx, &r.home, &r.away),
        [format!("B: {PAUSE}")]
    );
}

#[gpui::test]
fn changing_machine_keeps_only_its_own_switch_pending(cx: &mut gpui::TestAppContext) {
    let mut r = Rig::mounted(cx, "confirm-tabs");
    write_http(&mut r.start_resume(), "200 OK", "{}");
    let mut held = take(&mut r.vcx, &r.away, LIST);
    let home = format!("http://{}", r.home.local_addr().unwrap());
    record_routine_profiles(&home, "default", &[json!({"id":"daily","profile":"ops"})]);
    r.win
        .update(&mut r.vcx, |ws, _, cx| select(ws, cx, 0))
        .unwrap();
    r.pending(0, 1);
    r.click();
    let mut local = take(&mut r.vcx, &r.home, PAUSE);
    // Guards disable ambient home REST. Give the home action an explicit
    // in-flight list to join; neither that read nor its completion belongs to B.
    r.win
        .update(&mut r.vcx, |ws, w, cx| {
            let http = ws.secondary.upstream().http_client().unwrap();
            rest::refresh_routines_with_http(ws, &http, "default", true, w, cx);
        })
        .unwrap();
    let mut home_list = take(&mut r.vcx, &r.home, LIST);
    write_http(&mut local, "200 OK", "{}");
    wait_until(&mut r.vcx, |v| {
        v.read(|cx| routine::waiting("default", cx) == 1)
    });
    r.pending(1, 2);
    r.win
        .update(&mut r.vcx, |ws, _, cx| select(ws, cx, 1))
        .unwrap();
    r.pending(1, 2);
    r.click();
    write_http(
        &mut home_list,
        "200 OK",
        &INITIAL.replace("B original", "A only"),
    );
    wait_until(&mut r.vcx, |v| {
        v.read(|cx| cx.global::<PendingRoutineToggles>().0.len() == 1)
    });
    r.pending(1, 1);
    r.quiet();
    write_http(&mut held, "200 OK", CONFIRMED);
    r.settle();
    r.pending(0, 0);
    r.action("B confirmed");
    r.quiet();
}

#[gpui::test]
fn same_id_new_job_profile_can_start_before_old_post_fails(cx: &mut gpui::TestAppContext) {
    let mut r = Rig::mounted(cx, "confirm-profiles");
    let mut old = r.start_resume();
    r.read();
    write_http(
        &mut take(&mut r.vcx, &r.away, LIST),
        "200 OK",
        &INITIAL.replace("ops", "lab"),
    );
    r.settle();
    r.pending(0, 1);
    r.click();
    let lab = "POST /api/cron/jobs/daily/resume?profile=lab HTTP/1.1";
    write_http(&mut take(&mut r.vcx, &r.away, lab), "200 OK", "{}");
    let mut held = take(&mut r.vcx, &r.away, LIST);
    write_http(&mut old, FAIL, "{}");
    wait_until(&mut r.vcx, |v| {
        v.read(|cx| cx.global::<PendingRoutineToggles>().0.len() == 1)
    });
    r.pending(1, 1);
    r.click();
    r.quiet();
    write_http(
        &mut held,
        "200 OK",
        &INITIAL.replace("ops", "lab").replace("paused", "scheduled"),
    );
    r.settle();
    r.pending(0, 0);
    r.click();
    assert_eq!(
        requests(&mut r.vcx, &r.home, &r.away),
        [format!("B: {}", lab.replace("resume", "pause"))]
    );
}

#[gpui::test]
fn replaced_read_cannot_release_the_new_machines_confirmation(cx: &mut gpui::TestAppContext) {
    let mut r = Rig::mounted(cx, "confirm-edited");
    let done = r.tracked_read();
    let mut old = take(&mut r.vcx, &r.away, LIST);
    write_http(&mut r.start_resume(), "200 OK", "{}");
    r.waiting(1);
    let (edited, b2) = machine();
    r.rebind(&b2);
    r.read();
    write_http(&mut take(&mut r.vcx, &edited, LIST), "200 OK", INITIAL);
    r.settle();
    r.pending(0, 0);
    r.click();
    write_http(&mut take(&mut r.vcx, &edited, RESUME), "200 OK", "{}");
    let mut held = take(&mut r.vcx, &edited, LIST);
    write_http(&mut old, "200 OK", CONFIRMED);
    wait_until(&mut r.vcx, |_| done.try_recv().is_ok());
    r.pending(1, 1);
    r.click();
    r.quiet();
    assert!(edited.accept().is_err());
    write_http(&mut held, "200 OK", &INITIAL.replace("paused", "scheduled"));
    r.settle();
    r.pending(0, 0);
    r.click();
    assert_eq!(
        requests(&mut r.vcx, &r.away, &edited),
        [format!("B: {PAUSE}")]
    );
    r.quiet();
}

#[gpui::test]
fn closing_the_origin_releases_the_switch_and_read(cx: &mut gpui::TestAppContext) {
    let mut r = Rig::mounted(cx, "confirm-close");
    write_http(&mut r.start_resume(), "200 OK", "{}");
    let mut held = take(&mut r.vcx, &r.away, LIST);
    r.pending(1, 1);
    r.read();
    r.vcx.update(|w, _| w.remove_window());
    write_http(&mut held, "200 OK", CONFIRMED);
    wait_until(&mut r.vcx, |_| cx.update(|app| !is_reading(app)));
    assert!(cx.read(|app| app.global::<PendingRoutineToggles>().0.is_empty()));
    r.quiet();
}

#[gpui::test]
fn sibling_304_preserves_the_listed_switch_in_the_joining_window(cx: &mut gpui::TestAppContext) {
    let mut r = Rig::mounted(cx, "confirm-sibling");
    let sibling = cx.add_window(|_, cx| {
        WingsWorkspace::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Connected,
            RuntimeOptions::default(),
            cx,
        )
    });
    sibling
        .update(&mut r.vcx, |ws, w, cx| {
            let a = cx.global::<Pcg>().0.home_rest_account().unwrap();
            ws.live.last_phase = Some(Phase::Online);
            ws.secondary.upstream().set_connection(Some(a));
            save(ws, &r.key, &remote_owner::account(&r.key).unwrap());
            ws.ensure_profile_sidecars(&r.key, w, cx);
            ws.project_client_now(cx);
            assert_eq!(ws.workspace.overview.routines, rows("B original", false));
            let http = ws.secondary.upstream().http_client().unwrap();
            rest::refresh_routines_with_http(ws, &http, &r.key, true, w, cx);
        })
        .unwrap();
    let mut earlier = take_conditional(&mut r.vcx, &r.away, LIST, true);
    write_http(&mut r.start_resume(), "200 OK", "{}");
    r.waiting(1);
    write_http(&mut earlier, "304 Not Modified", "");
    let mut trailing = take_conditional(&mut r.vcx, &r.away, LIST, true);
    r.pending(1, 1);
    r.click();
    r.quiet();
    write_http(&mut trailing, "304 Not Modified", "");
    r.settle();
    r.pending(0, 0);
    r.click();
    assert_eq!(
        requests(&mut r.vcx, &r.home, &r.away),
        [format!("B: {RESUME}")]
    );
}
