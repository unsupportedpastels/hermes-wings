//! The Overview's routine row and the keyboard.

use gpui::{
    Context, IntoElement, ParentElement, Render, Styled, TestAppContext, VisualTestContext, Window,
    div, px, size,
};

use wings_overview::model::{OverviewState, RoutineRowModel};
use wings_overview::sections::render_routines_section;
use wings_ui::Theme;

struct Page(Theme);

impl Render for Page {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let routine = RoutineRowModel {
            id: "daily".into(),
            name: "Daily digest".into(),
            enabled: true,
            ..Default::default()
        };
        let state = OverviewState {
            routines: vec![routine],
            ..OverviewState::default()
        };
        let section = render_routines_section(&state, &self.0, |_, _, _| {});
        div().size_full().child(section)
    }
}

#[gpui::test]
fn the_whole_row_is_filled_while_tab_is_in_it(cx: &mut TestAppContext) {
    let theme = Theme::dark();
    let win = cx.add_window(|_, _| Page(theme));
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    vcx.simulate_resize(size(px(300.0), px(200.0)));
    let filled = |vcx: &mut VisualTestContext| {
        let _ = vcx.refresh();
        vcx.run_until_parked();
        let row = vcx.debug_bounds("overview-routine-row").unwrap();
        let row = row.scale(vcx.update(|window, _| window.scale_factor()));
        let fill = theme.row_hover();
        vcx.update(|window, _| {
            let quads = window.painted_quads();
            quads
                .iter()
                .any(|q| q.bounds == row && q.background == fill.into())
        })
    };
    assert!(!filled(&mut vcx));
    // The name, then the switch.
    for _ in 0..2 {
        vcx.simulate_keystrokes("a");
        win.update(&mut vcx, |_, window, cx| window.focus_next(cx))
            .unwrap();
        assert!(filled(&mut vcx));
    }
}
