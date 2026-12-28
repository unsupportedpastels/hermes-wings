//! Background job and output rows of the status stack (`status-stack/status-row.tsx`,
//! `status-stack/preview-row.tsx`).

use gpui::{
    AnyElement, ClickEvent, Div, InteractiveElement, IntoElement, MouseButton, SharedString,
    Stateful, StatefulInteractiveElement, Styled,
};
use wings_i18n::generated::strings as s;
use wings_icons::generated::Icon;
use wings_protocol::core::status_stack::{BackgroundProcess, BackgroundState, PreviewArtifact};
use wings_ui::Theme;
use wings_ui::controls::status_dot;
use wings_ui::tooltip::{TipKind, TooltipTimingExt as _, tooltip_view};

use super::rows::{Row, RowText, badge_el, dismiss_button, glyph_el, keyboard_stop, row_line};
use super::{
    ROW_DOT_PX, ROW_SPINNER_ALPHA, SECTION_HOVER_OPACITY, SECTION_ICON_OPACITY, exit_code_label,
    muted_spinner, non_empty_or,
};
use crate::menus::model_picker::stop_mouse_down;
use crate::model::{ActionHandler, ComposerAction, StatusAction, on_click_action};

/// Renders one background job. `interactive` adds Stop while it runs and Dismiss afterwards.
pub(super) fn render_bg_row(
    idx: usize,
    p: &BackgroundProcess,
    interactive: bool,
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    let danger = theme.status_danger();
    let lead: AnyElement = match p.state {
        BackgroundState::Running => muted_spinner(theme),
        BackgroundState::Done => status_dot(ROW_DOT_PX, theme.status_success()).into_any_element(),
        BackgroundState::Failed => {
            status_dot(ROW_DOT_PX, danger.opacity(ROW_SPINNER_ALPHA)).into_any_element()
        }
    };
    let failed = p.state == BackgroundState::Failed;
    let text = if failed {
        RowText::tinted(danger.opacity(SECTION_HOVER_OPACITY))
    } else {
        RowText::normal(theme)
    };
    let badge = p
        .exit_code
        .filter(|&code| failed && code != 0)
        .map(|code| badge_el(exit_code_label(code), theme));
    let mut row = Row::new(format!("status-bg-{idx}-{}", p.id)).leading(lead);
    if interactive && !p.id.trim().is_empty() {
        let (kind, tip, selector, action) = if p.state == BackgroundState::Running {
            let stop = ComposerAction::stop_background_process(&p.id);
            ("stop", s::STATUS_STACK_STOP, "status-bg-stop", stop)
        } else {
            let hide = ComposerAction::dismiss_background_process(&p.id);
            let tip = s::STATUS_STACK_DISMISS;
            ("dismiss", tip, "status-bg-dismiss", hide)
        };
        let id = format!("status-bg-{kind}-{idx}-{}", p.id);
        row.dismiss = Some(dismiss_button(
            id,
            tip,
            selector,
            Some(action),
            theme,
            handler,
        ));
    }
    let label = non_empty_or(&p.title, s::STATUS_STACK_BACKGROUND_TASK);
    let row = row.build(row_line(label, text, badge), theme);
    if !interactive || p.id.trim().is_empty() {
        return row;
    }
    let show = ComposerAction::open_background_process(&p.id);
    // No ring here: its border would move the row's columns.
    let focused = theme.row_hover();
    row.tab_index(0)
        .focus_visible(move |s| s.bg(focused))
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, stop_mouse_down)
        .on_click(on_click_action(handler, show))
}

/// Renders one output the agent made. A click opens it; with Cmd/Ctrl it opens inside the app.
pub(super) fn render_preview_row(
    idx: usize,
    p: &PreviewArtifact,
    interactive: bool,
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    let globe = theme.text_muted().opacity(SECTION_ICON_OPACITY);
    let id = format!("status-preview-{idx}-{}", p.id);
    let mut row = Row::new(id).leading(glyph_el(Icon::Globe, globe));
    row.in_section = false;
    let live = interactive && !p.id.trim().is_empty();
    if live {
        row.dismiss = Some(dismiss_button(
            format!("status-preview-dismiss-{idx}-{}", p.id),
            s::STATUS_STACK_DISMISS,
            "status-preview-dismiss",
            Some(ComposerAction::dismiss_preview_artifact(&p.id)),
            theme,
            handler,
        ));
    }
    let label = non_empty_or(&p.label, &p.target);
    let line = row_line(label, RowText::normal(theme), None);
    let row = row.build(line, theme);
    if !live {
        return row;
    }
    let tip = SharedString::from(format!("{}\n{}", p.target, s::PREVIEW_LINK_HINT));
    let (tip_theme, id, handler) = (*theme, p.id.clone(), handler.clone());
    keyboard_stop(row, theme)
        .cursor_pointer()
        .timed_tooltip(TipKind::Default, move |_, cx| {
            tooltip_view(tip.clone(), tip_theme, cx)
        })
        .on_mouse_down(MouseButton::Left, stop_mouse_down)
        .on_click(move |event: &ClickEvent, window, cx| {
            cx.stop_propagation();
            let (id, in_app) = (id.clone(), event.modifiers().secondary(cx));
            let open = StatusAction::OpenPreview { id, in_app };
            handler(ComposerAction::Status(open), window, cx);
        })
}

#[cfg(test)]
#[path = "status_stack_actions_tests.rs"]
mod tests;
