use super::super::step::{self, BuildStep};
use super::*;
use gpui::{TestAppContext, VisualTestContext, WindowVisibility};
use wings_shell::model::{ClientUpdateState, StatusBarModel};
use wings_ui::{anim, work};

const SPINNER: &str = "wings-update-spinner";
const SPINNER_STILL: &str = "wings-update-spinner-still";
const META: &str = "wings-update-meta";

struct ResetBarState;
impl Drop for ResetBarState {
    fn drop(&mut self) {
        let _ = super::super::set_bar_state(ClientUpdateState::Idle);
    }
}

fn open_view_with(
    cx: &mut TestAppContext,
    state: State,
) -> (gpui::AnyWindowHandle, VisualTestContext) {
    cx.update(|cx| {
        cx.set_global(Theme::light());
        cx.set_global(state);
        show(cx);
    });
    cx.run_until_parked();
    let handle = cx
        .windows()
        .into_iter()
        .find(|w| w.downcast::<View>().is_some())
        .expect("update window open");
    let mut vcx = VisualTestContext::from_window(handle, cx);
    vcx.update(|w, app| {
        w.refresh();
        w.draw(app).clear(app);
    });
    vcx.run_until_parked();
    (handle, vcx)
}

fn draw_state(cx: &mut TestAppContext, state: State) -> (bool, bool, bool) {
    let (_, mut vcx) = open_view_with(cx, state);
    let out = (
        vcx.debug_bounds(SPINNER).is_some(),
        vcx.debug_bounds(SPINNER_STILL).is_some(),
        vcx.debug_bounds(META).is_some(),
    );
    vcx.update(|w, _| w.remove_window());
    vcx.run_until_parked();
    out
}

#[gpui::test]
fn update_window_spinner_present_and_absent_per_state(cx: &mut TestAppContext) {
    let _guard = ResetBarState;
    assert!(!draw_state(cx, State::default()).0, "idle");
    assert!(
        !draw_state(
            cx,
            State {
                status: json!({"updateAvailable": false}),
                ..State::default()
            },
        )
        .0,
        "up to date"
    );
    assert!(
        !draw_state(
            cx,
            State {
                status: json!({"updateAvailable": true, "behind": 2}),
                ..State::default()
            },
        )
        .0,
        "offer"
    );
    assert!(
        !draw_state(
            cx,
            State {
                confirming: true,
                restarting: false,
                ..State::default()
            },
        )
        .0,
        "confirm public prompt is not restarting"
    );
    assert!(
        draw_state(
            cx,
            State {
                checking: true,
                ..State::default()
            },
        )
        .0,
        "checking"
    );
    let (spin, still, meta) = draw_state(
        cx,
        State {
            cancel: Some(Arc::new(AtomicBool::new(false))),
            step: BuildStep {
                label: "Building the app".into(),
                step: Some((4, 5)),
            },
            ..State::default()
        },
    );
    assert!(spin && !still && meta, "building with step");
    assert!(
        !draw_state(
            cx,
            State {
                cancel: Some(Arc::new(AtomicBool::new(true))),
                ..State::default()
            },
        )
        .0,
        "canceling stops spinner immediately"
    );
    assert!(
        !draw_state(
            cx,
            State {
                seal: Some("seal".into()),
                ..State::default()
            },
        )
        .0,
        "ready"
    );
    assert!(
        draw_state(
            cx,
            State {
                seal: Some("seal".into()),
                confirming: true,
                restarting: true,
                ..State::default()
            },
        )
        .0,
        "restarting waiting for helper or confirmation"
    );
    assert!(
        draw_state(
            cx,
            State {
                seal: Some("seal".into()),
                confirming: false,
                restarting: true,
                ..State::default()
            },
        )
        .0,
        "restarting exiting"
    );
    assert!(
        !draw_state(
            cx,
            State {
                error: Some("Failed.".into()),
                ..State::default()
            },
        )
        .0,
        "failed"
    );
    assert!(
        !draw_state(
            cx,
            State {
                check_error: Some("Offline.".into()),
                ..State::default()
            },
        )
        .0,
        "check failed"
    );
}

#[gpui::test]
fn reduced_motion_and_hidden_window_pause_spinner_and_timer(cx: &mut TestAppContext) {
    let _guard = ResetBarState;
    let started = cx.update(|cx| cx.background_executor().now());
    let (handle, mut vcx) = open_view_with(
        cx,
        State {
            cancel: Some(Arc::new(AtomicBool::new(false))),
            build_started: Some(started),
            ..State::default()
        },
    );
    assert!(vcx.debug_bounds(SPINNER).is_some());
    assert!(vcx.debug_bounds(SPINNER_STILL).is_none());
    assert!(vcx.update(|_, cx| cx.global::<State>().elapsed_task.is_some()));

    vcx.update(|_, cx| cx.set_reduce_motion(true));
    vcx.run_until_parked();
    assert!(vcx.debug_bounds(SPINNER).is_some());
    assert!(
        vcx.debug_bounds(SPINNER_STILL).is_some(),
        "reduced motion must hold the spinner still"
    );
    assert!(vcx.update(|w, cx| anim::is_window_paused(w, cx)));

    vcx.update(|_, cx| cx.set_reduce_motion(false));
    vcx.run_until_parked();
    assert!(vcx.debug_bounds(SPINNER_STILL).is_none());

    cx.simulate_window_visibility_change(handle, WindowVisibility::Hidden);
    vcx.update(|w, app| {
        w.draw(app).clear(app);
    });
    vcx.run_until_parked();
    assert!(
        vcx.debug_bounds(SPINNER_STILL).is_some(),
        "hidden window must hold the spinner still"
    );
    assert!(
        vcx.update(|_, cx| cx.global::<State>().elapsed_task.is_none()),
        "hidden window must drop the minute timer"
    );

    cx.simulate_window_visibility_change(handle, WindowVisibility::Visible);
    vcx.update(|w, app| {
        w.draw(app).clear(app);
    });
    vcx.run_until_parked();
    assert!(vcx.debug_bounds(SPINNER_STILL).is_none());
    assert!(vcx.update(|_, cx| cx.global::<State>().elapsed_task.is_some()));

    vcx.update(|w, _| w.remove_window());
    vcx.run_until_parked();
}

#[gpui::test]
fn minute_counter_ticks_once_per_minute_and_leaves_no_timer_after_end(cx: &mut TestAppContext) {
    let _guard = ResetBarState;
    let started = cx.update(|cx| cx.background_executor().now());
    let (_, mut vcx) = open_view_with(
        cx,
        State {
            cancel: Some(Arc::new(AtomicBool::new(false))),
            build_started: Some(started),
            step: BuildStep {
                label: "Building the app".into(),
                step: Some((4, 5)),
            },
            ..State::default()
        },
    );
    assert_eq!(vcx.update(|_, cx| cx.global::<State>().elapsed_min), 0);
    assert_eq!(
        vcx.update(|_, cx| cx.global::<State>().step.meta(0))
            .as_deref(),
        Some("Step 4 of 5")
    );
    let gen0 = vcx.update(|_, cx| cx.global::<State>().elapsed_gen);
    vcx.executor().advance_clock(Duration::from_secs(59));
    vcx.run_until_parked();
    assert_eq!(vcx.update(|_, cx| cx.global::<State>().elapsed_min), 0);
    assert_eq!(vcx.update(|_, cx| cx.global::<State>().elapsed_gen), gen0);

    vcx.executor().advance_clock(Duration::from_secs(1));
    vcx.run_until_parked();
    assert_eq!(vcx.update(|_, cx| cx.global::<State>().elapsed_min), 1);
    assert_eq!(
        vcx.update(|_, cx| cx.global::<State>().step.meta(1))
            .as_deref(),
        Some("Step 4 of 5 · 1 min")
    );

    for _ in 0..3 {
        vcx.executor().advance_clock(Duration::from_secs(60));
        vcx.run_until_parked();
    }
    assert_eq!(vcx.update(|_, cx| cx.global::<State>().elapsed_min), 4);
    assert_eq!(BuildStep::default().meta(4).as_deref(), Some("4 min"));
    assert_eq!(BuildStep::default().meta(0), None);

    // Ready stops spinner and drops the timer immediately.
    vcx.update(|_, cx| handle(Event::Done(Ok("seal".into())), cx));
    vcx.run_until_parked();
    assert!(vcx.debug_bounds(SPINNER).is_none());
    assert!(vcx.update(|_, cx| cx.global::<State>().elapsed_task.is_none()));
    assert!(vcx.update(|_, cx| cx.global::<State>().build_started.is_none()));
    let gen_done = vcx.update(|_, cx| cx.global::<State>().elapsed_gen);
    vcx.executor().advance_clock(Duration::from_secs(600));
    vcx.run_until_parked();
    assert_eq!(
        vcx.update(|_, cx| cx.global::<State>().elapsed_gen),
        gen_done
    );
    assert!(vcx.update(|_, cx| cx.global::<State>().elapsed_task.is_none()));

    // Failure also clears spinner and leaves no timer.
    let started2 = vcx.update(|_, cx| cx.background_executor().now());
    vcx.update(|_, cx| {
        let s = cx.global_mut::<State>();
        s.seal = None;
        s.cancel = Some(Arc::new(AtomicBool::new(false)));
        s.build_started = Some(started2);
        sync_elapsed_timer(Some(true), cx);
        refresh_view(cx);
    });
    vcx.run_until_parked();
    assert!(vcx.debug_bounds(SPINNER).is_some());
    assert!(vcx.update(|_, cx| cx.global::<State>().elapsed_task.is_some()));
    vcx.update(|_, cx| handle(Event::Done(Err("Build failed.".into())), cx));
    vcx.run_until_parked();
    assert!(vcx.debug_bounds(SPINNER).is_none());
    assert!(vcx.update(|_, cx| cx.global::<State>().elapsed_task.is_none()));

    // Cancel stops spinner and timer immediately even before Event::Done arrives.
    let started3 = vcx.update(|_, cx| cx.background_executor().now());
    vcx.update(|_, cx| {
        let s = cx.global_mut::<State>();
        s.error = None;
        s.cancel = Some(Arc::new(AtomicBool::new(false)));
        s.build_started = Some(started3);
        sync_elapsed_timer(Some(true), cx);
        refresh_view(cx);
    });
    vcx.run_until_parked();
    assert!(vcx.debug_bounds(SPINNER).is_some());
    vcx.update(|_, cx| cancel_build(cx));
    vcx.run_until_parked();
    assert!(vcx.update(|_, cx| cx.global::<State>().cancel.is_some()));
    assert!(vcx.debug_bounds(SPINNER).is_none());
    assert!(vcx.update(|_, cx| cx.global::<State>().elapsed_task.is_none()));

    vcx.update(|w, _| w.remove_window());
    vcx.run_until_parked();
}

#[gpui::test]
fn closed_window_projects_updating_and_ready_to_status_bar_and_reopen_catches_up(
    cx: &mut TestAppContext,
) {
    let _guard = ResetBarState;
    let started = cx.update(|cx| cx.background_executor().now());
    let (_, mut vcx) = open_view_with(
        cx,
        State {
            cancel: Some(Arc::new(AtomicBool::new(false))),
            build_started: Some(started),
            ..State::default()
        },
    );
    let projected = || {
        let mut bar = StatusBarModel::default();
        super::super::project(&mut bar);
        bar.client_update_state
    };
    // Open update window: no duplicate spinner in status bar.
    assert_eq!(projected(), ClientUpdateState::Idle);

    // Closing the update window moves the spinner to the status bar and drops the minute timer.
    vcx.update(|w, _| w.remove_window());
    vcx.run_until_parked();
    assert_eq!(projected(), ClientUpdateState::Updating);
    assert!(cx.update(|cx| cx.global::<State>().elapsed_task.is_none()));

    // Elapsed time continues counting and catches up immediately on reopen.
    let before = work::so_far();
    cx.executor().advance_clock(Duration::from_secs(150));
    cx.run_until_parked();
    let after = work::so_far();
    assert_eq!(after.window_builds - before.window_builds, 0);
    assert_eq!(after.status_bar_builds - before.status_bar_builds, 0);

    cx.update(show);
    cx.run_until_parked();
    assert_eq!(projected(), ClientUpdateState::Idle);
    assert_eq!(cx.update(|cx| cx.global::<State>().elapsed_min), 2);
    assert!(cx.update(|cx| cx.global::<State>().elapsed_task.is_some()));

    // Closing and finishing sets Ready on the status bar.
    let handle = cx
        .windows()
        .into_iter()
        .find(|w| w.downcast::<View>().is_some())
        .unwrap();
    let _ = handle.update(cx, |_, w, _| w.remove_window());
    cx.run_until_parked();
    assert_eq!(projected(), ClientUpdateState::Updating);

    cx.update(|cx| handle_event_for_test(Event::Done(Ok("seal".into())), cx));
    assert_eq!(projected(), ClientUpdateState::Ready);

    // Reopening while Ready keeps Ready, and canceling or failing clears Updating.
    assert_eq!(
        step::desired_bar_state(true, false, false),
        ClientUpdateState::Updating
    );
    assert_eq!(
        step::desired_bar_state(true, false, true),
        ClientUpdateState::Idle
    );
    assert_eq!(
        step::desired_bar_state(false, true, false),
        ClientUpdateState::Ready
    );
    assert_eq!(
        step::desired_bar_state(false, true, true),
        ClientUpdateState::Ready
    );
    assert_eq!(
        step::desired_bar_state(false, false, false),
        ClientUpdateState::Idle
    );
}

fn handle_event_for_test(event: Event, cx: &mut App) {
    handle(event, cx);
}

#[gpui::test]
fn workspace_status_bar_shows_spinner_on_close_and_pauses_when_hidden_or_reduced_motion(
    cx: &mut TestAppContext,
) {
    let _guard = ResetBarState;
    crate::install_test_guards();
    let opts = crate::RuntimeOptions::default();
    cx.update(|cx| {
        crate::globals::register_globals(cx, opts.clone(), None);
        cx.set_global(Theme::light());
    });
    let ws_win = cx.add_window(|_, cx| {
        WingsWorkspace::from_loaded(
            crate::LoadedWorkspace::empty(None),
            crate::workspace::ConnectionMode::Fixture,
            opts,
            cx,
        )
    });
    let mut ws_vcx = VisualTestContext::from_window(ws_win.into(), cx);
    ws_win
        .update(&mut ws_vcx, |ws, _, cx| {
            ws.shell.status_bar_open = true;
            ws.shell.status_bar.client_version = Some("0.1.0".into());
            cx.notify();
        })
        .unwrap();
    ws_vcx.run_until_parked();
    assert!(
        ws_vcx
            .debug_bounds("portal-status-bar-client-update-spinner")
            .is_none()
    );

    let started = cx.update(|cx| cx.background_executor().now());
    let (_, mut upd_vcx) = open_view_with(
        cx,
        State {
            cancel: Some(Arc::new(AtomicBool::new(false))),
            build_started: Some(started),
            ..State::default()
        },
    );
    ws_vcx.run_until_parked();
    assert!(
        ws_vcx
            .debug_bounds("portal-status-bar-client-update-spinner")
            .is_none(),
        "no status bar spinner while update window is open"
    );

    // Step events do not rebuild the main workspace.
    let before = work::so_far();
    cx.update(|cx| {
        handle(
            Event::Step(BuildStep {
                label: "Building the app".into(),
                step: Some((4, 5)),
            }),
            cx,
        );
    });
    cx.run_until_parked();
    assert_eq!(work::so_far().window_builds - before.window_builds, 0);

    // Closing the update window activates the status bar spinner.
    upd_vcx.update(|w, _| w.remove_window());
    upd_vcx.run_until_parked();
    ws_vcx.update(|w, app| {
        w.draw(app).clear(app);
    });
    ws_vcx.run_until_parked();
    assert!(
        ws_vcx
            .debug_bounds("portal-status-bar-client-update-spinner")
            .is_some()
    );
    assert!(
        ws_vcx
            .debug_bounds("portal-status-bar-client-update-spinner-still")
            .is_none()
    );

    // Reduced motion pauses the status bar spinner.
    ws_vcx.update(|_, cx| cx.set_reduce_motion(true));
    ws_vcx.run_until_parked();
    assert!(
        ws_vcx
            .debug_bounds("portal-status-bar-client-update-spinner-still")
            .is_some()
    );
    ws_vcx.update(|_, cx| cx.set_reduce_motion(false));
    ws_vcx.run_until_parked();
    assert!(
        ws_vcx
            .debug_bounds("portal-status-bar-client-update-spinner-still")
            .is_none()
    );

    // Hiding the main window pauses the status bar spinner.
    cx.simulate_window_visibility_change(ws_win.into(), WindowVisibility::Hidden);
    ws_vcx.update(|w, app| {
        w.draw(app).clear(app);
    });
    ws_vcx.run_until_parked();
    assert!(
        ws_vcx
            .debug_bounds("portal-status-bar-client-update-spinner-still")
            .is_some()
    );
    cx.simulate_window_visibility_change(ws_win.into(), WindowVisibility::Visible);
    ws_vcx.update(|w, app| {
        w.draw(app).clear(app);
    });
    ws_vcx.run_until_parked();
    assert!(
        ws_vcx
            .debug_bounds("portal-status-bar-client-update-spinner-still")
            .is_none()
    );

    // Finishing switches to Ready without a spinner.
    cx.update(|cx| handle(Event::Done(Ok("seal".into())), cx));
    ws_vcx.update(|w, app| {
        w.draw(app).clear(app);
    });
    ws_vcx.run_until_parked();
    assert!(
        ws_vcx
            .debug_bounds("portal-status-bar-client-update-spinner")
            .is_none()
    );
    assert!(
        ws_vcx
            .debug_bounds("portal-status-bar-client-update-ready")
            .is_some()
    );

    ws_vcx.update(|w, _| w.remove_window());
    ws_vcx.run_until_parked();
}
