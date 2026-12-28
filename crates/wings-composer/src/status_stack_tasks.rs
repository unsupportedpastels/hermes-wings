//! "2 tasks running": Simple mode folds subagents and background work into one line
//! (`status-stack/tasks-running-line.tsx`).

use super::*;
use crate::model::StatusAction;
use wings_i18n::templates;
use wings_protocol::core::status_stack::BackgroundState;

/// Subagents and background work running right now, as their own sections count them.
pub fn running(state: &ComposerState) -> usize {
    let background = undismissed_bg(state);
    let working = background
        .iter()
        .filter(|p| p.state == BackgroundState::Running)
        .count();
    let background = if background.is_empty() {
        if state.status_ui.background_placeholder {
            0
        } else {
            state.background_task_count
        }
    } else {
        working
    };
    state.subagents.count() + background
}

/// Whether subagents and background work are left out of the stack.
pub(crate) fn folded(state: &ComposerState) -> bool {
    let ui = &state.status_ui;
    ui.simple && !(ui.tasks_open && running(state) > 0)
}

/// Whether the line is there.
pub(crate) fn shown(state: &ComposerState) -> bool {
    state.status_ui.simple && running(state) > 0
}

pub(crate) fn has_subagents(state: &ComposerState) -> bool {
    state.subagents.has_items() && !folded(state)
}

pub(crate) fn render(state: &ComposerState, theme: &Theme, handler: &ActionHandler) -> Option<Div> {
    let open = state.status_ui.tasks_open;
    shown(state).then(|| {
        let caret = if open {
            Icon::ChevronDown
        } else {
            Icon::ChevronRight
        };
        let ink = theme.text_muted().opacity(SECTION_LABEL_OPACITY);
        let hover = theme.text_primary().opacity(SECTION_HOVER_OPACITY);
        let label = templates::tasks_running(running(state));
        let line = row_flex()
            .id("composer-status-tasks")
            .debug_selector(|| "status-tasks-running".to_owned())
            .role(gpui::accesskit::Role::Button)
            .aria_label(label.clone())
            .aria_expanded(open)
            .w_full()
            .min_w_0()
            .min_h(px(ROW_MIN_H))
            .gap(px(6.0))
            .cursor_pointer()
            .text_color(ink)
            .font_weight(Theme::weight_regular())
            .text_size(px(fs::PORTAL_TYPE_CAPTION_SIZE))
            .line_height(px(lh::PORTAL_BREADCRUMB_LINE))
            .hover(move |s| s.text_color(hover))
            .on_mouse_down(MouseButton::Left, stop_mouse_down)
            .on_click(on_click_action(
                handler,
                ComposerAction::Status(StatusAction::ToggleTasks),
            ));
        let line = rows::keyboard_stop(line, theme).px(px(7.0)).py(px(3.0));
        let spinner =
            rows::sized_spinner(ROW_ICON_PX, theme.text_muted().opacity(ROW_SPINNER_ALPHA));
        let line = line
            .child(icon(caret, CARET_ICON_SIZE_PX, ink))
            .child(spinner)
            .child(div().min_w_0().truncate().child(label));
        col().flex_none().child(line)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn working(simple: bool) -> ComposerState {
        let process = |id: &str, state| BackgroundProcess {
            id: id.into(),
            title: id.into(),
            state,
            exit_code: None,
            output: None,
        };
        let mut state = ComposerState::default();
        state.status_ui.simple = simple;
        state.subagents.seed_count = 1;
        state.status_stack.background = vec![
            process("a", BackgroundState::Running),
            process("b", BackgroundState::Done),
        ];
        state
    }

    #[test]
    fn simple_mode_folds_running_work_into_one_line_until_it_is_pressed() {
        assert_eq!(
            tray_section_keys(&working(false)),
            ["subagent", "background"]
        );
        let mut state = working(true);
        assert_eq!(running(&state), 2);
        assert_eq!(tray_section_keys(&state), ["tasks"]);
        assert!(state.apply_action(ComposerAction::Status(StatusAction::ToggleTasks)));
        assert_eq!(
            tray_section_keys(&state),
            ["tasks", "subagent", "background"]
        );
        assert!(state.subagents.expanded && state.status_stack_expanded);
        // Finished work alone is nothing to report.
        state.subagents.seed_count = 0;
        state.status_stack.background.remove(0);
        assert!(!has_status_stack_content(&state));
    }
}
