//! The keyboard side of a routine's row in the Overview (`portal-overview-row`).

use std::rc::Rc;

use gpui::{
    App, Div, InteractiveElement, IntoElement, MouseButton, RenderOnce, Stateful, Styled, Window,
    prelude::FluentBuilder,
};
use wings_i18n::generated::strings;
use wings_ui::Theme;

use crate::model::{ActionHandler, OverviewAction, RoutineRowModel};
use crate::needs_you::scoped_element_id as row_id;
use crate::screen_thumb::routine_inline_button;
use crate::sections::render_routine_row;

/// A routine whose fill also follows the keyboard into the row (`:focus-within`).
#[derive(IntoElement)]
pub(crate) struct RoutineRow {
    occ: usize,
    routine: RoutineRowModel,
    theme: Theme,
    handler: ActionHandler,
}

impl RoutineRow {
    pub(crate) fn new(
        occ: usize,
        routine: &RoutineRowModel,
        theme: &Theme,
        handler: &ActionHandler,
    ) -> Self {
        Self {
            occ,
            routine: routine.clone(),
            theme: *theme,
            handler: Rc::clone(handler),
        }
    }
}

impl RenderOnce for RoutineRow {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let key = row_id("overview-routine-focus", &self.routine.id, self.occ);
        let focus = window.use_keyed_state(key, cx, |_, cx| cx.focus_handle());
        let focus = focus.read(cx).clone();
        let inside = focus.contains_focused(window, cx) && window.last_input_was_keyboard();
        render_routine_row(self.occ, &self.routine, &self.theme, &self.handler)
            .track_focus(&focus)
            .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
            .when(inside, |row| row.bg(self.theme.row_hover()))
    }
}

pub(crate) fn render_retry_routines_button(
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    let act = OverviewAction::RetryRoutines;
    routine_inline_button(
        "overview-routines-retry",
        strings::COMMON_RETRY,
        false,
        act,
        theme,
        handler,
    )
}
