use super::*;
use gpui::{
    Context, IntoElement, ParentElement, Render, Styled, TestAppContext, VisualTestContext, Window,
    div, px, size,
};
use wings_ui::Theme;

struct FindRig {
    state: FindState,
    theme: Theme,
}

impl Render for FindRig {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let handler: FindActionHandler = Rc::new(|_, _, _| {});
        let input = div()
            .debug_selector(|| "test-find-input".to_owned())
            .size_full()
            .into_any_element();
        div()
            .size_full()
            .flex()
            .items_start()
            .child(build_find_bar_surface(
                &self.state,
                input,
                &self.theme,
                &handler,
            ))
    }
}

#[gpui::test]
fn find_bar_matches_desktop_portal_geometry_and_surface(cx: &mut TestAppContext) {
    assert_eq!(FIND_BAR_TOP_MARGIN_PX, 0.0);
    assert_eq!(
        super::find_bar_anchor_in_viewport(1273.0, 55.0, 1280.0),
        (1264.0, 54.0)
    );
    assert_eq!(
        super::find_bar_anchor_in_viewport(960.0, 55.0, 1280.0),
        (948.0, 54.0)
    );
    assert_eq!(FIND_BAR_BUTTON_SIZE_PX, 28.0);
    for (mode, theme) in [("dark", Theme::dark()), ("light", Theme::light())] {
        let mut state = FindState::default();
        state.open();
        let win = cx.add_window(|_, _| FindRig {
            state: state.clone(),
            theme,
        });
        let mut vcx = VisualTestContext::from_window(win.into(), cx);
        vcx.simulate_resize(size(px(800.0), px(200.0)));
        vcx.run_until_parked();
        vcx.update(|w, _| w.refresh());
        vcx.run_until_parked();

        let bar = vcx.debug_bounds("transcript-find-bar").expect("bar");
        let prev = vcx.debug_bounds("transcript-find-prev").expect("prev");
        let inp = vcx.debug_bounds("test-find-input").expect("input");
        assert_eq!(bar.size.height, px(42.0), "{mode} height");
        assert_eq!(
            bar.size.width,
            px(286.0),
            "{mode} empty width (no search icon)"
        );
        assert_eq!(prev.size.width, px(28.0), "{mode} button width");
        assert_eq!(prev.size.height, px(28.0), "{mode} button height");
        // No leading search icon: input begins at border(1) + px(8) = 9px from bar left.
        assert_eq!(inp.left() - bar.left(), px(9.0), "{mode} input inset");

        let handler: FindActionHandler = Rc::new(|_, _, _| {});
        let mut surf = build_find_bar_surface(&state, div().into_any_element(), &theme, &handler);
        assert_eq!(
            surf.style().background,
            Some(theme.elevated().into()),
            "{mode} uses elevated surface"
        );
        let _ = surf;

        // Filled query adds the 48px counter slot + 8px gap -> 286 + 56 = 342px.
        let mut filled = state.clone();
        filled.set_query("filter");
        let win_f = cx.add_window(|_, _| FindRig {
            state: filled,
            theme,
        });
        let mut vcx_f = VisualTestContext::from_window(win_f.into(), cx);
        vcx_f.simulate_resize(size(px(800.0), px(200.0)));
        vcx_f.run_until_parked();
        vcx_f.update(|w, _| w.refresh());
        vcx_f.run_until_parked();
        let bar_f = vcx_f.debug_bounds("transcript-find-bar").expect("bar_f");
        assert_eq!(bar_f.size.width, px(342.0), "{mode} filled width");
        assert!(
            vcx_f.debug_bounds("transcript-find-clear").is_some(),
            "{mode} clear x visible when query non-empty"
        );
        let counter = vcx_f
            .debug_bounds("transcript-find-counter")
            .expect("counter");
        assert!(counter.size.width >= px(48.0), "{mode} counter min-w");

        let mut focused_wrap = find_input_wrapper(div().into_any_element(), true, &theme);
        let shadows = focused_wrap
            .style()
            .box_shadow
            .as_ref()
            .expect("focused inset ring");
        assert_eq!(shadows.len(), 1);
        assert!(shadows[0].inset);
        assert_eq!(shadows[0].color, theme.focus_ring());
        assert_eq!(shadows[0].spread_radius, px(2.0));
        let mut blurred_wrap = find_input_wrapper(div().into_any_element(), false, &theme);
        assert!(blurred_wrap.style().box_shadow.is_none());
        let _ = (focused_wrap, blurred_wrap);
    }
}
