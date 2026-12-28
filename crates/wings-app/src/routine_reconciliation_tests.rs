//! One job can appear as a profile override in one list and a native row in another.
use super::*;

const HYDRATED: &str = "200 OK\r\nETag: \"jobs-10\"";
const REVISED: &str = "200 OK\r\nETag: \"jobs-11\"";
const WEEKLY_OPS: &str = "POST /api/cron/jobs/weekly/resume?profile=ops HTTP/1.1";

fn read_ops(h: WindowHandle<WingsWorkspace>, v: &mut VisualTestContext) {
    h.update(v, |ws, w, cx| {
        let home = ws.secondary.upstream().http_client().unwrap();
        let profile = ws.workspace.active_profile.clone();
        rest::refresh_routines_with_http(ws, &home, &profile, true, w, cx);
    })
    .unwrap();
}

fn click(v: &mut VisualTestContext) {
    let p = spot(v);
    v.simulate_click(p, Modifiers::none());
}

fn pending_count(v: &mut VisualTestContext, count: usize) {
    wait_until(v, |v| {
        v.read(|cx| cx.global::<PendingRoutineToggles>().0.len() == count)
    });
}

#[derive(Clone, Copy, PartialEq)]
enum Peer {
    Open,
    ClosedOrigin,
    FirstLoad,
    Replacement,
    NotModified,
    Failed,
}

fn late(cx: &mut gpui::TestAppContext, name: &str, case: Peer) {
    let mut r = Rig::mounted(cx, name);
    let (h, mut v) = ops_window(cx, name, &mut r);
    let own = INITIAL.replace("\"profile\":\"ops\",", "");
    let mut old = if case == Peer::FirstLoad {
        take_version(&mut v, &r.away, OPS, None)
    } else {
        write_http(&mut take(&mut v, &r.away, OPS), HYDRATED, &own);
        r.settle();
        switch_paint(h, &mut v, false, false);
        read_ops(h, &mut v);
        take_version(&mut v, &r.away, OPS, Some(10))
    };
    write_http(&mut r.start_resume(), "200 OK", "{}");
    let mut confirm = take_version(&mut r.vcx, &r.away, LIST, Some(1));
    if case != Peer::FirstLoad {
        switch_paint(h, &mut v, false, true);
        click(&mut v);
        r.quiet();
    }
    if case == Peer::ClosedOrigin {
        r.vcx.update(|w, cx| {
            crate::window_tabs::window_closing(w, cx);
            w.remove_window();
        });
    }
    write_http(
        &mut confirm,
        CHANGED,
        &INITIAL.replace("paused", "scheduled"),
    );
    pending_count(&mut v, 0);
    if case != Peer::FirstLoad {
        switch_paint(h, &mut v, true, false);
    }
    let revised = own.replace("B original", "Revised");
    match case {
        Peer::NotModified => write_http(&mut old, SAME, ""),
        Peer::Failed => write_http(&mut old, FAIL, ""),
        Peer::Replacement => write_http(&mut old, REVISED, &INITIAL.replace("ops", "lab")),
        _ => write_http(&mut old, REVISED, &revised),
    }
    wait_until(&mut v, |v| v.update(|_, cx| !is_reading(cx)));
    if case != Peer::ClosedOrigin {
        switch_paint(r.win, &mut r.vcx, true, false);
    }
    let title = if matches!(case, Peer::ClosedOrigin | Peer::Open | Peer::FirstLoad) {
        "Revised"
    } else {
        "B original"
    };
    h.read_with(&v, |ws, _| {
        switch(ws, title);
    })
    .unwrap();
    assert!(r.away.accept().is_err() && r.home.accept().is_err());
    click(&mut v);
    let next = if case == Peer::Replacement {
        LAB
    } else {
        PAUSE
    };
    assert_eq!(requests(&mut v, &r.home, &r.away), [format!("B: {next}")]);
    switch_paint(h, &mut v, case != Peer::Replacement, false);
}

#[gpui::test]
fn older_body_keeps_the_newer_switch(cx: &mut gpui::TestAppContext) {
    late(cx, "order-open", Peer::Open);
}
#[gpui::test]
fn older_body_after_origin_closes(cx: &mut gpui::TestAppContext) {
    late(cx, "order-close", Peer::ClosedOrigin);
}
#[gpui::test]
fn older_hydration_uses_the_confirmed_switch(cx: &mut gpui::TestAppContext) {
    late(cx, "order-first", Peer::FirstLoad);
}
#[gpui::test]
fn older_body_can_replace_the_job_owner(cx: &mut gpui::TestAppContext) {
    late(cx, "order-profile", Peer::Replacement);
}
#[gpui::test]
fn older_unchanged_list_keeps_the_newer_switch(cx: &mut gpui::TestAppContext) {
    late(cx, "order-same", Peer::NotModified);
}
#[gpui::test]
fn older_error_keeps_the_newer_switch(cx: &mut gpui::TestAppContext) {
    late(cx, "order-error", Peer::Failed);
}

fn dual(cx: &mut gpui::TestAppContext, name: &str, reversed: bool) {
    let mut r = Rig::mounted(cx, name);
    let (h, mut v) = ops_window(cx, name, &mut r);
    let jobs = |state: &str| {
        json!({"jobs":[
            {"id":"daily", "state":"paused"},
            {"id":"weekly", "state":state}
        ]})
        .to_string()
    };
    let send = |v: &mut VisualTestContext, index: usize| {
        h.update(v, |ws, w, cx| {
            let pane = &ws.workspace.overview;
            let action = pane.routine_toggle(&pane.routines[index]);
            ws.handle_overview_action(action, w, cx);
        })
        .unwrap();
    };
    let state = |v: &VisualTestContext| {
        h.read_with(v, |ws, _| {
            let pane = &ws.workspace.overview;
            let [daily, weekly] = &pane.routines[..] else {
                panic!("expected both jobs")
            };
            assert_eq!((daily.id.as_str(), weekly.id.as_str()), ("daily", "weekly"));
            (
                daily.enabled,
                weekly.enabled,
                pane.pending_routines.iter().filter(|p| p.visible).count(),
            )
        })
        .unwrap()
    };
    write_http(&mut take(&mut v, &r.away, OPS), HYDRATED, &jobs("paused"));
    r.settle();
    assert_eq!(state(&v), (false, false, 0));
    send(&mut v, 1);
    write_http(&mut take(&mut v, &r.away, WEEKLY_OPS), "200 OK", "{}");
    let mut old = take_version(&mut v, &r.away, OPS, Some(10));
    r.click();
    write_http(&mut take(&mut r.vcx, &r.away, RESUME), "200 OK", "{}");
    let mut new = take_version(&mut r.vcx, &r.away, LIST, Some(1));
    assert_eq!(state(&v), (false, false, 2));
    r.pending(1, 2);
    send(&mut v, 0);
    send(&mut v, 1);
    r.click();
    r.quiet();
    if !reversed {
        write_http(&mut old, REVISED, &jobs("scheduled"));
        pending_count(&mut v, 1);
        assert_eq!(state(&v), (false, true, 1));
    }
    write_http(&mut new, CHANGED, &INITIAL.replace("paused", "scheduled"));
    if reversed {
        pending_count(&mut v, 1);
        assert_eq!(state(&v), (true, false, 1));
        write_http(&mut old, REVISED, &jobs("scheduled"));
    }
    r.settle();
    r.pending(0, 0);
    r.quiet();
    switch_paint(r.win, &mut r.vcx, true, false);
    assert_eq!(state(&v), (true, true, 0));
    // The next real pause can bring the list back to its own cached body.
    // Do not use the merged display as the body for this newer 304.
    send(&mut v, 0);
    write_http(&mut take(&mut v, &r.away, PAUSE), "200 OK", "{}");
    write_http(&mut take_version(&mut v, &r.away, OPS, Some(11)), SAME, "");
    r.settle();
    assert_eq!(state(&v), (false, true, 0));
    switch_paint(r.win, &mut r.vcx, false, false);
    r.click();
    assert_eq!(
        requests(&mut r.vcx, &r.home, &r.away),
        [format!("B: {RESUME}")]
    );
}

#[gpui::test]
fn both_automatic_confirmations_in_order(cx: &mut gpui::TestAppContext) {
    dual(cx, "order-normal", false);
}
#[gpui::test]
fn both_automatic_confirmations_reversed(cx: &mut gpui::TestAppContext) {
    dual(cx, "order-reverse", true);
}

// A later successful validation supersedes an earlier read, even if it reuses
// its own response body. A still newer full read must be able to change it.
fn revalidate(cx: &mut gpui::TestAppContext, name: &str, reversed: bool) {
    let mut r = Rig::mounted(cx, name);
    let (h, mut v) = ops_window(cx, name, &mut r);
    let own = INITIAL.replace("\"profile\":\"ops\",", "");
    write_http(&mut take(&mut v, &r.away, OPS), HYDRATED, &own);
    r.settle();
    write_http(&mut r.start_resume(), "200 OK", "{}");
    write_http(
        &mut take_version(&mut r.vcx, &r.away, LIST, Some(1)),
        CHANGED,
        &INITIAL.replace("paused", "scheduled"),
    );
    r.settle();
    switch_paint(h, &mut v, true, false);
    read_ops(h, &mut v);
    let mut old = take_version(&mut v, &r.away, OPS, Some(10));
    let done = r.tracked_read();
    let mut new = take_version(&mut r.vcx, &r.away, LIST, Some(2));
    if reversed {
        write_http(&mut new, SAME, "");
        wait_until(&mut v, |_| done.try_recv().is_ok());
    }
    write_http(&mut old, REVISED, &own.replace("B original", "Late"));
    if !reversed {
        wait_until(&mut v, |v| {
            h.read_with(v, |ws, _| ws.workspace.overview.routines[0].name == "Late")
                .unwrap()
        });
        write_http(&mut new, SAME, "");
    }
    r.settle();
    switch_paint(r.win, &mut r.vcx, true, false);
    switch_paint(h, &mut v, true, false);
    r.quiet();
    read_ops(h, &mut v);
    write_http(
        &mut take_version(&mut v, &r.away, OPS, Some(11)),
        "200 OK",
        &own,
    );
    r.settle();
    switch_paint(h, &mut v, false, false);
    switch_paint(r.win, &mut r.vcx, false, false);
    r.click();
    assert_eq!(
        requests(&mut r.vcx, &r.home, &r.away),
        [format!("B: {RESUME}")]
    );
}

#[gpui::test]
fn newer_304_arrives_before_an_older_alias_body(cx: &mut gpui::TestAppContext) {
    revalidate(cx, "order-revalidated", true);
}

#[gpui::test]
fn newer_304_uses_the_validated_body_not_an_intervening_patch(cx: &mut gpui::TestAppContext) {
    revalidate(cx, "order-revalidated-last", false);
}

#[gpui::test]
fn replacement_address_does_not_patch_the_previous_machines_ops_list(
    cx: &mut gpui::TestAppContext,
) {
    let name = "order-address";
    let mut r = Rig::mounted(cx, name);
    let (_, mut v) = ops_window(cx, name, &mut r);
    let own = INITIAL.replace("\"profile\":\"ops\",", "");
    write_http(&mut take(&mut v, &r.away, OPS), HYDRATED, &own);
    r.settle();
    let ops = remote_owner::encode(name, "ops");
    let check = |r: &Rig| {
        r.win
            .read_with(&r.vcx, |ws, _| {
                assert_eq!(ws.live.cached_routines[&ops], rows("B original", false));
            })
            .unwrap()
    };
    check(&r);
    r.vcx
        .update(|_, cx| cx.update_global::<Pcg, _>(|g, _| assert!(g.0.select_silent(1))));
    let (replacement, b2) = machine();
    r.rebind(&b2);
    r.read();
    write_http(&mut take(&mut r.vcx, &replacement, LIST), HYDRATED, INITIAL);
    r.settle();
    r.click();
    write_http(&mut take(&mut r.vcx, &replacement, RESUME), "200 OK", "{}");
    write_http(
        &mut take_version(&mut r.vcx, &replacement, LIST, Some(10)),
        REVISED,
        &INITIAL.replace("paused", "scheduled"),
    );
    r.settle();
    check(&r);
    switch_paint(r.win, &mut r.vcx, true, false);
    r.click();
    assert_eq!(
        requests(&mut r.vcx, &r.away, &replacement),
        [format!("B: {PAUSE}")]
    );
    r.quiet();
}

#[gpui::test]
fn newer_read_before_first_confirmation_wins_in_both_lists(cx: &mut gpui::TestAppContext) {
    let name = "order-newer-peer";
    let mut r = Rig::mounted(cx, name);
    let (h, mut v) = ops_window(cx, name, &mut r);
    let own = INITIAL.replace("\"profile\":\"ops\",", "");
    write_http(&mut take(&mut v, &r.away, OPS), HYDRATED, &own);
    r.settle();
    write_http(&mut r.start_resume(), "200 OK", "{}");
    let mut older = take_version(&mut r.vcx, &r.away, LIST, Some(1));
    read_ops(h, &mut v);
    write_http(
        &mut take_version(&mut v, &r.away, OPS, Some(10)),
        REVISED,
        &own.replace("B original", "Newer"),
    );
    wait_until(&mut v, |v| {
        h.read_with(v, |ws, _| ws.workspace.overview.routines[0].name == "Newer")
            .unwrap()
    });
    switch_paint(h, &mut v, false, true);
    write_http(&mut older, CHANGED, &INITIAL.replace("paused", "scheduled"));
    r.settle();
    switch_paint(h, &mut v, false, false);
    r.click();
    assert_eq!(
        requests(&mut r.vcx, &r.home, &r.away),
        [format!("B: {RESUME}")]
    );
}

#[path = "routine_home_tests.rs"]
mod home;
