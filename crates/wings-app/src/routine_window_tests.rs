//! Two pinned windows, different views of one machine, real switch input and loopback HTTP.
use super::*;

fn sibling(
    cx: &mut gpui::TestAppContext,
    r: &mut Rig,
) -> (WindowHandle<WingsWorkspace>, VisualTestContext) {
    let h = cx.add_window(|_, cx| {
        WingsWorkspace::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Connected,
            RuntimeOptions::default(),
            cx,
        )
    });
    let mut v = VisualTestContext::from_window(h.into(), cx);
    v.background_executor.allow_parking();
    h.update(&mut v, |ws, w, cx| {
        let a = cx.global::<Pcg>().0.home_rest_account().unwrap();
        cx.update_global::<Pcg, _>(|g, _| {
            let first = g.0.view_id;
            assert!(g.0.open_remote_session(
                &r.key,
                remote_owner::account(&r.key).unwrap(),
                "far-sibling"
            ));
            assert_ne!(first, g.0.view_id);
        });
        ws.live.last_phase = Some(Phase::Online);
        ws.secondary.upstream().set_connection(Some(a));
        save(ws, &r.key, &remote_owner::account(&r.key).unwrap());
        ws.ensure_profile_sidecars(&r.key, w, cx);
        ws.project_client_now(cx);
        ws.shell.overview_open = true;
        ws.live.multi_window_pinned = true;
        cx.notify();
        assert_eq!(ws.workspace.overview.routines, rows("B original", false));
    })
    .unwrap();
    r.win
        .update(&mut r.vcx, |ws, _, _| ws.live.multi_window_pinned = true)
        .unwrap();
    (h, v)
}
#[track_caller]
fn spot(v: &mut VisualTestContext) -> gpui::Point<gpui::Pixels> {
    let _ = v.refresh();
    v.run_until_parked();
    v.debug_bounds("overview-routine-toggle").unwrap().center()
}

const CHANGED: &str = "200 OK\r\nETag: \"jobs-2\"";
const SAME: &str = "304 Not Modified";

#[derive(Clone, Copy, PartialEq)]
enum Close {
    Never,
    DuringPost,
    DuringList,
}

fn confirm(cx: &mut gpui::TestAppContext, name: &str, close: Close, later: &str) {
    let mut r = Rig::mounted(cx, name);
    let (_, mut v) = sibling(cx, &mut r);
    let p = spot(&mut v);
    v.simulate_click(p, Modifiers::none());
    let mut post = take(&mut v, &r.away, RESUME);
    r.win
        .update(&mut r.vcx, |ws, w, cx| {
            cx.update_global::<Pcg, _>(|g, _| assert!(g.0.select_silent(1)));
            crate::live_client::live_pump::sync_for_window(ws, w, cx, false);
        })
        .unwrap();
    let remove = |v: &mut VisualTestContext| {
        v.update(|w, cx| {
            crate::window_tabs::window_closing(w, cx);
            w.remove_window();
        })
    };
    if close == Close::DuringPost {
        remove(&mut v);
    }
    write_http(&mut post, "200 OK", "{}");
    // No injected repair: this GET is the successful write's own confirmation.
    let mut read = take_conditional(&mut r.vcx, &r.away, LIST, true);
    if close == Close::DuringList {
        remove(&mut v);
    }
    let body = INITIAL.replace("paused", "scheduled");
    write_http(&mut read, CHANGED, &body);
    r.settle();
    r.pending(0, 0);
    let confirmed = r.action("B original");
    let tick = |r: &mut Rig| {
        r.win
            .update(&mut r.vcx, |ws, w, cx| {
                assert_eq!(ws.workspace.active_profile, r.key);
                assert_eq!(cx.global::<Pcg>().0.profile(), r.key);
                let home = ws.secondary.upstream().http_client().unwrap();
                crate::live_client::sync::repair::tick_at(
                    ws,
                    true,
                    std::time::Instant::now(),
                    Some(&home),
                    w,
                    cx,
                );
                is_reading(cx)
            })
            .unwrap()
    };
    let retry = tick(&mut r);
    if !retry {
        r.read();
    }
    let mut check = take_version(&mut r.vcx, &r.away, LIST, Some(2));
    write_http(&mut check, later, if later == SAME { "" } else { &body });
    r.settle();
    assert!(!tick(&mut r));
    r.quiet();
    r.point();
    r.assert_thumb(1.0);
    r.click();
    assert_eq!(
        requests(&mut r.vcx, &r.home, &r.away),
        [format!("B: {PAUSE}")]
    );
    assert_eq!(
        confirmed,
        r.action("B original"),
        "the confirmation must reach the survivor before a subsequent read"
    );
    assert!(!retry, "already confirmed, no repair GET needed");
}

#[gpui::test]
fn survivor_applies_confirmation_before_304(cx: &mut gpui::TestAppContext) {
    confirm(cx, "survives-304", Close::DuringList, SAME);
}
#[gpui::test]
fn survivor_and_open_origin_agree_after_revalidation(cx: &mut gpui::TestAppContext) {
    confirm(cx, "survives-200", Close::DuringList, CHANGED);
    confirm(cx, "open-304", Close::Never, SAME);
}
#[gpui::test]
fn survivor_confirms_even_if_origin_closed_during_post(cx: &mut gpui::TestAppContext) {
    confirm(cx, "survives-post", Close::DuringPost, SAME);
}
#[track_caller]
fn switch_paint(
    h: WindowHandle<WingsWorkspace>,
    v: &mut VisualTestContext,
    on: bool,
    pending: bool,
) {
    h.read_with(v, |ws, _| {
        assert!(
            ws.shell.overview_open,
            "closed Overview for {}",
            ws.workspace.active_profile
        );
        assert!(
            !ws.workspace.overview.routines.is_empty(),
            "missing row for {}, cached keys: {:?}",
            ws.workspace.active_profile,
            ws.live.cached_routines.keys().collect::<Vec<_>>()
        );
    })
    .unwrap();
    spot(v);
    let bounds = v.debug_bounds("overview-routine-toggle").unwrap();
    h.update(v, |ws, window, _| {
        let bounds = bounds.scale(window.scale_factor());
        let opacity = if pending { 0.5 } else { 1.0 };
        let thumb = ws.theme.switch_thumb(on).opacity(opacity);
        let q = window
            .painted_quads()
            .into_iter()
            .find(|q| bounds.contains(&q.bounds.center()) && q.background == thumb.into())
            .expect("listed switch thumb at the expected opacity");
        assert_eq!(
            q.bounds.center().x > bounds.center().x,
            on,
            "painted switch position"
        );
        let pane = &ws.workspace.overview;
        assert_eq!(pane.routines[0].enabled, on);
        assert_eq!(
            pane.pending_routines.iter().filter(|p| p.visible).count(),
            usize::from(pending)
        );
    })
    .unwrap();
}

#[gpui::test]
fn same_job_is_disabled_in_both_windows_until_the_list_settles(cx: &mut gpui::TestAppContext) {
    let mut r = Rig::mounted(cx, "two-windows");
    let (h, mut v) = sibling(cx, &mut r);
    let p = spot(&mut v);
    let retained = h.read_with(&v, |ws, _| switch(ws, "B original")).unwrap();
    v.simulate_mouse_down(p, MouseButton::Left, Modifiers::none());
    let mut post = r.start_resume();
    switch_paint(h, &mut v, false, true);
    switch_paint(r.win, &mut r.vcx, false, true);
    write_http(&mut post, "200 OK", "{}");
    let mut read = take_conditional(&mut r.vcx, &r.away, LIST, true);
    h.update(&mut v, |ws, w, cx| {
        cx.update_global::<Pcg, _>(|g, _| assert!(g.0.select_silent(0)));
        crate::live_client::live_pump::sync_for_window(ws, w, cx, false);
        ws.handle_overview_action(retained, w, cx);
    })
    .unwrap();
    assert_eq!(spot(&mut v), p);
    v.simulate_mouse_up(p, MouseButton::Left, Modifiers::none());
    v.simulate_click(p, Modifiers::none());
    r.click();
    r.pending(1, 1);
    switch_paint(h, &mut v, false, true);
    switch_paint(r.win, &mut r.vcx, false, true);
    r.quiet();
    v.simulate_mouse_down(p, MouseButton::Left, Modifiers::none());
    write_http(&mut read, CHANGED, &INITIAL.replace("paused", "scheduled"));
    r.settle();
    r.pending(0, 0);
    switch_paint(h, &mut v, true, false);
    switch_paint(r.win, &mut r.vcx, true, false);
    assert_eq!(spot(&mut v), p);
    v.simulate_mouse_up(p, MouseButton::Left, Modifiers::none());
    r.quiet();
    v.simulate_click(p, Modifiers::none());
    let mut next = take(&mut v, &r.away, PAUSE);
    switch_paint(r.win, &mut r.vcx, true, true);
    write_http(&mut next, FAIL, "{}");
    assert!(requests(&mut v, &r.home, &r.away).is_empty());
    switch_paint(r.win, &mut r.vcx, true, false);
    switch_paint(h, &mut v, true, false);
    assert_eq!(v.read(|cx| cx.global::<Pcg>().0.selected), 0);
}

#[gpui::test]
fn sibling_opened_while_confirming_inherits_pending_and_releases_on_error(
    cx: &mut gpui::TestAppContext,
) {
    let mut r = Rig::mounted(cx, "late-sibling");
    write_http(&mut r.start_resume(), "200 OK", "{}");
    let mut read = take_conditional(&mut r.vcx, &r.away, LIST, true);
    let (h, mut v) = sibling(cx, &mut r);
    switch_paint(h, &mut v, false, true);
    let p = spot(&mut v);
    v.simulate_mouse_down(p, MouseButton::Left, Modifiers::none());
    write_http(&mut read, FAIL, "{}");
    r.settle();
    r.pending(0, 0);
    switch_paint(h, &mut v, false, false);
    switch_paint(r.win, &mut r.vcx, false, false);
    v.simulate_mouse_up(p, MouseButton::Left, Modifiers::none());
    assert!(requests(&mut v, &r.home, &r.away).is_empty());
    v.simulate_click(p, Modifiers::none());
    assert_eq!(requests(&mut v, &r.home, &r.away), [format!("B: {RESUME}")]);
}

const LAB: &str = "POST /api/cron/jobs/daily/resume?profile=lab HTTP/1.1";
fn explicit_home(r: &mut Rig, body: &str, status: &str, conditional: bool) {
    r.win
        .update(&mut r.vcx, |ws, w, cx| {
            let home = ws.secondary.upstream().http_client().unwrap();
            rest::refresh_routines_with_http(ws, &home, "default", true, w, cx);
        })
        .unwrap();
    let mut s = take_conditional(&mut r.vcx, &r.home, LIST, conditional);
    write_http(&mut s, status, body);
    drop(s);
    r.settle();
}
fn home(cx: &mut gpui::TestAppContext, name: &str) -> Rig {
    let mut r = Rig::open(cx, name);
    r.win
        .update(&mut r.vcx, |ws, _, cx| {
            select(ws, cx, 0);
            ws.shell.overview_open = true;
            cx.notify();
        })
        .unwrap();
    explicit_home(&mut r, INITIAL, "200 OK\r\nETag: \"jobs-1\"", false);
    r.action("B original");
    r.quiet();
    r
}
fn bit(r: &Rig) -> bool {
    r.win
        .read_with(&r.vcx, |ws, _| ws.workspace.overview.routines[0].enabled)
        .unwrap()
}
fn pressed(r: &mut Rig) -> gpui::Point<gpui::Pixels> {
    let p = r.point();
    r.vcx
        .simulate_mouse_down(p, MouseButton::Left, Modifiers::none());
    p
}
fn release(r: &mut Rig, p: gpui::Point<gpui::Pixels>) {
    assert_eq!(r.point(), p);
    r.vcx
        .simulate_mouse_up(p, MouseButton::Left, Modifiers::none());
}
#[gpui::test]
fn retained_home_press_requires_unchanged_job_profile(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let mut r = home(cx, "window-home");
    let p = pressed(&mut r);
    explicit_home(&mut r, "", "304 Not Modified", true);
    release(&mut r, p);
    let control = requests(&mut r.vcx, &r.home, &r.away);
    assert_eq!(control, [format!("A: {RESUME}")]);
    let p = pressed(&mut r);
    let old = r.action("B original");
    explicit_home(&mut r, &INITIAL.replace("ops", "lab"), "200 OK", true);
    assert_ne!(old, r.action("B original"));
    r.dispatch(old);
    release(&mut r, p);
    let sent = requests(&mut r.vcx, &r.home, &r.away);
    r.click();
    let fresh = requests(&mut r.vcx, &r.home, &r.away);
    assert_eq!(fresh, [format!("A: {LAB}")]);
    assert!(sent.is_empty(), "retained release: {sent:?}");
}
#[gpui::test]
fn late_home_error_does_not_revert_replacement(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let mut r = home(cx, "window-home-stale");
    r.click();
    let mut old = take(&mut r.vcx, &r.home, RESUME);
    r.pending(1, 1);
    switch_paint(r.win, &mut r.vcx, false, true);
    explicit_home(
        &mut r,
        &INITIAL
            .replace("ops", "lab")
            .replace("paused", "scheduled")
            .replace("B original", "New owner"),
        "200 OK",
        true,
    );
    r.action("New owner");
    assert!(bit(&r));
    r.pending(0, 1);
    write_http(&mut old, FAIL, "{}");
    drop(old);
    let extra = requests(&mut r.vcx, &r.home, &r.away);
    assert!(extra.is_empty());
    r.action("New owner");
    r.pending(0, 0);
    assert!(bit(&r));
    r.point();
    r.assert_thumb(1.0);
    r.click();
    let sent = requests(&mut r.vcx, &r.home, &r.away);
    assert_eq!(sent, [format!("A: {}", LAB.replace("resume", "pause"))]);
}

const WEEKLY: &str = "POST /api/cron/jobs/weekly/resume?profile=lab HTTP/1.1";

fn overlapping(cx: &mut gpui::TestAppContext, name: &str, first: &str, last: &str) {
    let mut r = Rig::mounted(cx, name);
    let (h, mut v) = sibling(cx, &mut r);
    let jobs = json!({"jobs":[
        {"id":"daily","profile":"ops","state":"paused"},
        {"id":"weekly","profile":"lab","state":"paused"}
    ]})
    .to_string();
    r.read();
    write_http(
        &mut take_conditional(&mut r.vcx, &r.away, LIST, true),
        CHANGED,
        &jobs,
    );
    r.settle();
    let toggle = |index: usize| {
        move |ws: &mut WingsWorkspace, w: &mut gpui::Window, cx: &mut Context<WingsWorkspace>| {
            let pane = &ws.workspace.overview;
            let action = pane.routine_toggle(&pane.routines[index]);
            ws.handle_overview_action(action, w, cx);
        }
    };
    r.win.update(&mut r.vcx, toggle(0)).unwrap();
    write_http(&mut take(&mut r.vcx, &r.away, RESUME), "200 OK", "{}");
    let mut earlier = take_version(&mut r.vcx, &r.away, LIST, Some(2));
    r.waiting(1);
    h.update(&mut v, toggle(1)).unwrap();
    write_http(&mut take(&mut v, &r.away, WEEKLY), "200 OK", "{}");
    r.waiting(2);
    r.pending(2, 2);
    h.read_with(&v, |ws, _| {
        assert_eq!(
            ws.workspace
                .overview
                .pending_routines
                .iter()
                .filter(|p| p.visible)
                .count(),
            2
        )
    })
    .unwrap();
    r.quiet();
    let on = jobs.replace("paused", "scheduled");
    write_http(&mut earlier, first, if first == FAIL { "{}" } else { &on });
    // A successful weekly write joined an older read, so that read cannot
    // confirm weekly, even when the server sends an error rather than rows.
    let mut trailing = take_version(
        &mut r.vcx,
        &r.away,
        LIST,
        Some(if first == FAIL { 2 } else { 3 }),
    );
    r.pending(2, 2);
    for i in 0..2 {
        r.win.update(&mut r.vcx, toggle(i)).unwrap();
        h.update(&mut v, toggle(i)).unwrap();
    }
    r.quiet();
    if last == FAIL {
        // An ordinary force must not bypass failure backoff.
        r.read();
    }
    write_http(&mut trailing, last, "");
    r.settle();
    r.pending(0, 0);
    let check = |ws: &WingsWorkspace, _: &App| {
        let pane = &ws.workspace.overview;
        assert!(pane.pending_routines.is_empty());
        assert_eq!(
            pane.routines
                .iter()
                .map(|row| row.enabled)
                .collect::<Vec<_>>(),
            [first != FAIL; 2]
        );
    };
    h.read_with(&v, check).unwrap();
    r.win.read_with(&r.vcx, check).unwrap();
    r.quiet();
    h.update(&mut v, toggle(1)).unwrap();
    let verb = if first == FAIL { "resume" } else { "pause" };
    assert_eq!(
        requests(&mut v, &r.home, &r.away),
        [format!("B: {}", WEEKLY.replace("resume", verb))]
    );
}

#[gpui::test]
fn newer_job_needs_its_own_confirmation_after_failure(cx: &mut gpui::TestAppContext) {
    overlapping(cx, "overlap-failed", FAIL, SAME);
    overlapping(cx, "overlap-backoff", FAIL, FAIL);
}

#[gpui::test]
fn newer_job_joins_one_trailing_read_on_success(cx: &mut gpui::TestAppContext) {
    overlapping(cx, "overlap-ok", "200 OK\r\nETag: \"jobs-3\"", SAME);
}
#[gpui::test]
fn same_job_listed_under_its_own_profile_shares_the_confirmation(cx: &mut gpui::TestAppContext) {
    two_lists(cx, "same-owner", true, CHANGED);
}

#[gpui::test]
fn independent_job_stays_pending_when_the_other_confirmation_settles(
    cx: &mut gpui::TestAppContext,
) {
    two_lists(cx, "different-owner", false, CHANGED);
}

#[gpui::test]
fn independent_job_stays_pending_after_the_other_confirmation_fails(cx: &mut gpui::TestAppContext) {
    two_lists(cx, "different-error", false, FAIL);
}

#[path = "routine_reconciliation_tests.rs"]
mod reconciliation;

const OPS: &str = "GET /api/cron/jobs?profile=ops HTTP/1.1";

fn ops_window(
    cx: &mut gpui::TestAppContext,
    name: &str,
    r: &mut Rig,
) -> (WindowHandle<WingsWorkspace>, VisualTestContext) {
    let (h, mut v) = sibling(cx, r);
    let other = remote_owner::encode(name, "ops");
    h.update(&mut v, |ws, w, cx| {
        let b = remote_owner::account(&r.key).unwrap();
        cx.update_global::<Pcg, _>(|g, _| {
            assert!(g.0.open_remote_session(&other, b, "ops-chat"));
            g.0.phase = Phase::Online;
        });
        ws.project_client_now(cx);
        let home = ws.secondary.upstream().http_client().unwrap();
        rest::refresh_routines_with_http(ws, &home, &other, true, w, cx);
    })
    .unwrap();
    (h, v)
}

fn two_lists(cx: &mut gpui::TestAppContext, name: &str, same: bool, status: &str) {
    let mut r = Rig::mounted(cx, name);
    let (h, mut v) = ops_window(cx, name, &mut r);
    write_http(
        &mut take(&mut v, &r.away, OPS),
        "200 OK",
        &if same {
            INITIAL.replace("\"profile\":\"ops\",", "")
        } else {
            INITIAL.replace("ops", "lab")
        },
    );
    r.settle();
    switch_paint(h, &mut v, false, false);
    write_http(&mut r.start_resume(), "200 OK", "{}");
    let mut read = take_conditional(&mut r.vcx, &r.away, LIST, true);
    switch_paint(h, &mut v, false, same);
    let p = spot(&mut v);
    v.simulate_click(p, Modifiers::none());
    let independent = (!same).then(|| take(&mut v, &r.away, LAB));
    let waiting = usize::from(!same);
    r.pending(1, 1 + waiting);
    r.quiet();
    write_http(&mut read, status, &INITIAL.replace("paused", "scheduled"));
    r.settle();
    r.pending(0, waiting);
    switch_paint(r.win, &mut r.vcx, status != FAIL, false);
    r.quiet();
    if let Some(mut held) = independent {
        switch_paint(h, &mut v, false, true);
        v.simulate_click(p, Modifiers::none());
        r.pending(0, 1);
        r.quiet();
        write_http(&mut held, FAIL, "{}");
        assert!(requests(&mut v, &r.home, &r.away).is_empty());
    }
    v.simulate_click(p, Modifiers::none());
    let next = if same { PAUSE } else { LAB };
    assert_eq!(requests(&mut v, &r.home, &r.away), [format!("B: {next}")]);
    switch_paint(h, &mut v, same, false);
}
