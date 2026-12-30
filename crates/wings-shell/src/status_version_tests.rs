use std::cell::RefCell;
use std::collections::BTreeSet;
use std::rc::Rc;

use gpui::{
    Context, IntoElement, MouseButton, ParentElement, Render, Styled, TestAppContext,
    VisualTestContext, Window, div, size,
};
use wings_ui::{Theme, anim};

use crate::model::{
    ClientUpdateState, ShellAction, ShellActionHandler, ShellState, StatusBarModel,
};
use crate::status_bar::render_status_bar_band_for_state;

const UPDATE_ROUTE: &str = "/settings?tab=about&page=wings-update";
const SPINNER_SEL: &str = "portal-status-bar-client-update-spinner";
const SPINNER_STILL_SEL: &str = "portal-status-bar-client-update-spinner-still";
const READY_SEL: &str = "portal-status-bar-client-update-ready";
const CLIENT_VER_SEL: &str = "portal-status-bar-client-version";

const OTHER_CHIPS: [&str; 11] = [
    "portal-status-bar-cwd",
    "portal-status-bar-running-timer",
    "portal-status-bar-context-usage",
    "portal-status-bar-cache-hit-rate",
    "portal-status-bar-prompt-cache",
    "portal-status-bar-tokens-per-second",
    "portal-status-bar-session-timer",
    "portal-status-bar-plan-usage",
    "portal-status-bar-system-resources",
    "portal-status-bar-approval-mode",
    "portal-status-bar-backend-version",
];

struct Host {
    state: Rc<RefCell<ShellState>>,
    paused: Rc<RefCell<bool>>,
    handler: ShellActionHandler,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let paused = *self.paused.borrow();
        let state = self.state.borrow().clone();
        let handler = self.handler.clone();
        let bar = anim::with_paused(paused, || {
            render_status_bar_band_for_state(&state, &Theme::dark(), &handler)
        });
        div().size_full().child(bar)
    }
}

fn full_model(state: ClientUpdateState) -> StatusBarModel {
    StatusBarModel {
        cwd: Some("/srv/work/hermes-wings".into()),
        context_used: Some(42_000),
        context_max: Some(200_000),
        cache_live: true,
        prompt_cache_label: Some("Cache live · 4m".into()),
        mode_label: Some("Manual".into()),
        client_version: Some("0.1.0".into()),
        backend_version: Some("0.2.0".into()),
        client_update_state: state,
        ..StatusBarModel::default()
    }
}

type BarRig = (
    Rc<RefCell<ShellState>>,
    Rc<RefCell<bool>>,
    Rc<RefCell<Vec<ShellAction>>>,
    gpui::WindowHandle<Host>,
    VisualTestContext,
);

fn open_bar(cx: &mut TestAppContext, width: f32, model: StatusBarModel, paused: bool) -> BarRig {
    let shell = ShellState {
        status_bar: model,
        ..ShellState::default()
    };
    let state = Rc::new(RefCell::new(shell));
    let paused = Rc::new(RefCell::new(paused));
    let actions = Rc::new(RefCell::new(Vec::new()));
    let sink = Rc::clone(&actions);
    let handler: ShellActionHandler = Rc::new(move |act, _, _| sink.borrow_mut().push(act));
    let host_state = Rc::clone(&state);
    let host_paused = Rc::clone(&paused);
    let win = cx.open_window(size(gpui::px(width), gpui::px(60.0)), move |_, _| Host {
        state: host_state,
        paused: host_paused,
        handler,
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    vcx.update(|w, app| {
        w.refresh();
        w.draw(app).clear(app);
    });
    vcx.run_until_parked();
    (state, paused, actions, win, vcx)
}

#[gpui::test]
fn client_version_chip_shows_spinner_while_updating_still_mark_when_ready_and_opens_window(
    cx: &mut TestAppContext,
) {
    let (state, paused, actions, win, mut vcx) =
        open_bar(cx, 1200.0, full_model(ClientUpdateState::Idle), false);
    assert!(vcx.debug_bounds(CLIENT_VER_SEL).is_some());
    assert!(vcx.debug_bounds(SPINNER_SEL).is_none());
    assert!(vcx.debug_bounds(READY_SEL).is_none());

    state.borrow_mut().status_bar.client_update_state = ClientUpdateState::Updating;
    win.update(&mut vcx, |_, _, cx| cx.notify()).unwrap();
    vcx.run_until_parked();
    assert!(vcx.debug_bounds(SPINNER_SEL).is_some());
    assert!(vcx.debug_bounds(SPINNER_STILL_SEL).is_none());
    assert!(vcx.debug_bounds(READY_SEL).is_none());

    let chip = vcx
        .debug_bounds(CLIENT_VER_SEL)
        .expect("updating chip visible");
    vcx.simulate_click(chip.center(), gpui::Modifiers::none());
    vcx.run_until_parked();
    assert!(
        actions
            .borrow()
            .contains(&ShellAction::OpenSettingsRoute(UPDATE_ROUTE)),
        "click while updating must open update route: {:?}",
        actions.borrow()
    );

    *paused.borrow_mut() = true;
    win.update(&mut vcx, |_, _, cx| cx.notify()).unwrap();
    vcx.run_until_parked();
    assert!(vcx.debug_bounds(SPINNER_SEL).is_some());
    assert!(vcx.debug_bounds(SPINNER_STILL_SEL).is_some());

    *paused.borrow_mut() = false;
    actions.borrow_mut().clear();
    state.borrow_mut().status_bar.client_update_state = ClientUpdateState::Ready;
    win.update(&mut vcx, |_, _, cx| cx.notify()).unwrap();
    vcx.run_until_parked();
    assert!(vcx.debug_bounds(SPINNER_SEL).is_none());
    assert!(vcx.debug_bounds(READY_SEL).is_some());

    let chip = vcx
        .debug_bounds(CLIENT_VER_SEL)
        .expect("ready chip visible");
    vcx.simulate_mouse_down(chip.center(), MouseButton::Left, gpui::Modifiers::none());
    vcx.simulate_mouse_up(chip.center(), MouseButton::Left, gpui::Modifiers::none());
    vcx.run_until_parked();
    assert!(
        actions
            .borrow()
            .contains(&ShellAction::OpenSettingsRoute(UPDATE_ROUTE)),
        "click while ready must open update route: {:?}",
        actions.borrow()
    );
}

#[gpui::test]
fn updating_and_ready_never_push_other_entries_out_of_narrow_status_bar(cx: &mut TestAppContext) {
    let visible = |vcx: &mut VisualTestContext| -> BTreeSet<&'static str> {
        OTHER_CHIPS
            .iter()
            .copied()
            .filter(|sel| vcx.debug_bounds(sel).is_some())
            .collect()
    };
    for width in [260.0_f32, 320.0, 380.0, 440.0, 500.0, 560.0, 640.0, 800.0] {
        let (_, _, _, _, mut idle_vcx) =
            open_bar(cx, width, full_model(ClientUpdateState::Idle), false);
        let idle_vis = visible(&mut idle_vcx);
        let idle_cwd_w = idle_vcx
            .debug_bounds("portal-status-bar-cwd")
            .map(|b| b.size.width);
        for target in [ClientUpdateState::Updating, ClientUpdateState::Ready] {
            let (_, _, _, _, mut vcx) = open_bar(cx, width, full_model(target), false);
            let now_vis = visible(&mut vcx);
            assert!(
                idle_vis.is_subset(&now_vis),
                "width={width} state={target:?} pushed out chips: idle={idle_vis:?} now={now_vis:?}"
            );
            assert!(
                vcx.debug_bounds(CLIENT_VER_SEL).is_some(),
                "width={width} state={target:?} hid client version chip"
            );
            let mark = match target {
                ClientUpdateState::Updating => SPINNER_SEL,
                ClientUpdateState::Ready => READY_SEL,
                ClientUpdateState::Idle => unreachable!(),
            };
            assert!(
                vcx.debug_bounds(mark).is_some(),
                "width={width} state={target:?} missing update indicator"
            );
            if let (Some(iw), Some(nw)) = (
                idle_cwd_w,
                vcx.debug_bounds("portal-status-bar-cwd")
                    .map(|b| b.size.width),
            ) {
                assert!(
                    nw + gpui::px(1.0) >= iw,
                    "width={width} state={target:?} squeezed cwd from {iw:?} to {nw:?}"
                );
            }
        }
    }
}

#[gpui::test]
fn updating_spinner_caps_fps_for_this_entry_only(cx: &mut TestAppContext) {
    let inner_20 = anim::with_scope(false, 20.0, || {
        let capped = super::with_updating_spinner_scope(false, anim::indicator_fps);
        assert_eq!(anim::indicator_fps(), 20.0);
        capped
    });
    assert_eq!(inner_20, super::UPDATING_SPINNER_MAX_FPS);
    assert_eq!(inner_20, 4.0);

    let inner_24 = anim::with_scope(false, 24.0, || {
        super::with_updating_spinner_scope(false, anim::indicator_fps)
    });
    assert_eq!(inner_24, 4.0);

    // A stricter outer limit and paused state remain intact.
    let (inner_2, inner_paused) = anim::with_scope(true, 2.0, || {
        super::with_updating_spinner_scope(anim::is_paused(), || {
            (anim::indicator_fps(), anim::is_paused())
        })
    });
    assert_eq!(inner_2, 2.0);
    assert!(inner_paused);

    // Rendering the full Updating status bar leaves sibling scope FPS untouched.
    let handler: ShellActionHandler = Rc::new(|_, _, _| {});
    let state = ShellState {
        status_bar: full_model(ClientUpdateState::Updating),
        ..Default::default()
    };
    anim::with_scope(false, 20.0, || {
        let _ = render_status_bar_band_for_state(&state, &Theme::dark(), &handler);
        assert_eq!(anim::indicator_fps(), 20.0);
        assert!(!anim::is_paused());
    });

    // Spinner still renders when active and switches to still when paused.
    let (_, _, _, _, mut active) =
        open_bar(cx, 800.0, full_model(ClientUpdateState::Updating), false);
    assert!(active.debug_bounds(SPINNER_SEL).is_some());
    assert!(active.debug_bounds(SPINNER_STILL_SEL).is_none());
    let (_, _, _, _, mut paused) =
        open_bar(cx, 800.0, full_model(ClientUpdateState::Updating), true);
    assert!(paused.debug_bounds(SPINNER_STILL_SEL).is_some());
}
