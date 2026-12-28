//! Where the Overview panel puts things, and its three-dot menu, in the real workspace.

use gpui::{Bounds, Modifiers, Pixels, TestAppContext, VisualTestContext, WindowHandle, px, size};

use crate::globals::register_globals;
use crate::workspace::WingsWorkspace;
use crate::{RuntimeOptions, install_test_guards};

fn open(cx: &mut TestAppContext) -> (WindowHandle<WingsWorkspace>, VisualTestContext) {
    install_test_guards();
    let fixture = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/golden-state.json"
    );
    let opts = RuntimeOptions {
        fixture_mode: true,
        fixture_path: Some(fixture.into()),
        state_preset: Some("overview-plain-agent-1-item".to_owned()),
        single_instance_enabled: false,
        ..RuntimeOptions::default()
    };
    cx.update(|cx| register_globals(cx, opts.clone(), None));
    let win = cx.add_window(|window, cx| WingsWorkspace::new_for_options(opts, window, cx));
    let vcx = VisualTestContext::from_window(win.into(), cx);
    (win, vcx)
}

fn bounds(vcx: &mut VisualTestContext, selector: &'static str) -> Bounds<Pixels> {
    let _ = vcx.refresh();
    vcx.run_until_parked();
    let bounds = vcx.debug_bounds(selector);
    bounds.unwrap_or_else(|| panic!("{selector} is not on screen"))
}

#[gpui::test]
fn the_avatar_stays_at_the_top_however_tall_the_panel_is(cx: &mut TestAppContext) {
    let (_, mut vcx) = open(cx);
    for height in [620.0, 900.0, 1_400.0] {
        vcx.simulate_resize(size(px(1_440.0), px(height)));
        let bar = bounds(&mut vcx, "overview-more");
        let orb = bounds(&mut vcx, "portal-overview-orb");
        // On Desktop the avatar is at y = 83 and the button's center at y = 31.
        assert_eq!(orb.top() - bar.center().y, px(52.0), "{height}");
    }
}

#[gpui::test]
fn the_three_dot_menu_hides_the_panel(cx: &mut TestAppContext) {
    let (win, mut vcx) = open(cx);
    vcx.simulate_resize(size(px(1_440.0), px(900.0)));
    let more = bounds(&mut vcx, "overview-more").center();
    vcx.simulate_click(more, Modifiers::none());
    let hide = bounds(&mut vcx, "overview-more-hide").center();
    // A press on the button closes the menu again instead of reopening it.
    vcx.simulate_click(more, Modifiers::none());
    let _ = vcx.refresh();
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("overview-more-hide").is_none());
    vcx.simulate_click(more, Modifiers::none());
    bounds(&mut vcx, "overview-more-hide");
    vcx.simulate_click(hide, Modifiers::none());
    vcx.run_until_parked();
    let state = win.read_with(&vcx, |ws, _| {
        (ws.shell.overview_open, ws.workspace.overview.more_open)
    });
    assert_eq!(state.unwrap(), (false, false));
}
