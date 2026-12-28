//! Copy, close and "Show all" controls of a tool row (`tool/fallback.tsx:722-760, 985-998`,
//! `tool/tool-output-preview.tsx:150-200`).

use gpui::{
    Div, ElementId, InteractiveElement, IntoElement, ParentElement, SharedString, Styled, div,
    prelude::FluentBuilder,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_protocol::core::history::OutputState;
use wings_protocol::tool_title::tool_arg_text;
use wings_tokens::generated::radius;
use wings_ui::Theme;
use wings_ui::icon::icon;
use wings_ui::reveal::{RevealBar, RevealButton};
use wings_ui::scale::px;

use crate::model::{ActionHandler, ToolCallItem, TranscriptAction, on_click_action};

/// Side of the square controls (`size-5`).
const CONTROL_PX: f32 = 20.0;
const CONTROL_ICON_PX: f32 = 12.0;
/// Opacity of a control once its row is hovered or open.
const CONTROL_VISIBLE_OPACITY: f32 = 0.8;
/// The copy control is barely there until the card is hovered (`opacity-5`).
const COPY_REST_OPACITY: f32 = 0.05;
/// Output this short is copied as its command or path instead (`index.ts:1272`).
const MIN_OUTPUT_CHARS: usize = 16;

/// Face of a square icon control; hovering it brings it to full strength.
fn control_face(_id: &str, glyph: Icon, theme: &Theme) -> Div {
    let hover_ink = theme.text_primary();
    let group = SharedString::new_static("transcript-tool-action-btn");
    div()
        .group(group.clone())
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .size(px(CONTROL_PX))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .cursor_pointer()
        .hover(|s| s.opacity(1.0))
        .child(
            icon(glyph, CONTROL_ICON_PX, theme.text_tertiary())
                .group_hover(group, move |s| s.text_color(hover_ink)),
        )
}

/// Closes a settled row. It keeps its place at rest so the row does not shift on hover.
pub(crate) fn build_dismiss_button(
    item: &ToolCallItem,
    row_group: SharedString,
    expanded: bool,
    theme: &Theme,
    handler: &ActionHandler,
) -> RevealBar {
    let id = format!("tool-dismiss-{}", item.id);
    let face = control_face(&id, Icon::Close, theme).opacity(CONTROL_VISIBLE_OPACITY);
    let act = on_click_action(handler, TranscriptAction::DismissTool(item.id.clone()));
    let id = ElementId::Name(id.into());
    let button = RevealButton::new(id.clone(), strings::STATUS_STACK_DISMISS, face, act);
    // The control is taller than a closed row; the negative margins keep the row's own height.
    let place = div()
        .flex_none()
        .my(px(-2.0))
        .when(expanded, |el| el.ml_auto())
        .debug_selector(|| "transcript-tool-dismiss".to_owned());
    let bar = RevealBar::new((id, "bar"), row_group, place, theme)
        .button(button)
        .inset_ring();
    if expanded { bar.always_shown() } else { bar }
}

/// What the copy control of `item` puts on the clipboard, and its name
/// (`fallback-model/index.ts:1256-1362`).
pub fn tool_copy_payload(item: &ToolCallItem) -> Option<(&'static str, String)> {
    use strings as s;
    let arg = |keys: &[&str]| tool_arg_text(item.args_json.as_deref(), keys);
    let filled = |t: Option<&str>| t.filter(|t| !t.trim().is_empty()).map(str::to_owned);
    let streams = [
        filled(item.stdout.as_deref()),
        filled(item.stderr.as_deref()),
    ];
    let mut detail = streams.into_iter().flatten().collect::<Vec<_>>().join("\n");
    if detail.is_empty() {
        detail = item.summary_lines.join("\n");
    }
    let detail = detail.trim().to_owned();
    let output = (detail.chars().count() > MIN_OUTPUT_CHARS).then(|| detail.clone());
    let named = match item.name.as_str() {
        "terminal" | "execute_code" => {
            output
                .map(|t| (s::ASSISTANT_TOOL_COPY_OUTPUT, t))
                .or_else(|| {
                    let command =
                        filled(item.command.as_deref()).or_else(|| arg(&["command", "code"]));
                    command.map(|t| (s::ASSISTANT_TOOL_COPY_COMMAND, t))
                })
        }
        "web_extract" => output
            .map(|t| (s::ASSISTANT_TOOL_COPY_CONTENT, t))
            .or_else(|| arg(&["url", "target"]).map(|t| (s::ASSISTANT_TOOL_COPY_URL, t))),
        "browser_navigate" => arg(&["url", "target"]).map(|t| (s::ASSISTANT_TOOL_COPY_URL, t)),
        "web_search" if !item.search_hits.is_empty() => {
            let hits = item.search_hits.iter().map(|h| {
                let parts = [&h.title, &h.url, &h.snippet];
                let parts = parts.into_iter().filter(|p| !p.is_empty()).cloned();
                parts.collect::<Vec<_>>().join("\n")
            });
            let text = hits.collect::<Vec<_>>().join("\n\n");
            Some((s::ASSISTANT_TOOL_COPY_RESULTS, text))
        }
        "web_search" => arg(&["search_term", "query"]).map(|t| (s::ASSISTANT_TOOL_COPY_QUERY, t)),
        "read_file" => output
            .map(|t| (s::ASSISTANT_TOOL_COPY_FILE, t))
            .or_else(|| {
                arg(&["path", "file", "filepath"]).map(|t| (s::ASSISTANT_TOOL_COPY_PATH, t))
            }),
        "edit_file" | "patch" | "write_file" => filled(item.inline_diff.as_deref())
            .map(|t| (s::ASSISTANT_TOOL_COPY_FILE, t))
            .or_else(|| arg(&["path", "file"]).map(|t| (s::ASSISTANT_TOOL_COPY_PATH, t))),
        _ => None,
    };
    named.or_else(|| (!detail.is_empty()).then_some((s::COMMON_COPY, detail)))
}

/// The copy control in the drawer's top corner. A clipped output is loaded whole before it is
/// copied, so the clipboard never holds a silent cut.
pub(crate) fn build_copy_button(
    item: &ToolCallItem,
    theme: &Theme,
    handler: &ActionHandler,
) -> Option<RevealBar> {
    let (label, _) = tool_copy_payload(item)?;
    let id = format!("tool-copy-{}", item.id);
    let face = control_face(&id, Icon::Copy, theme)
        .opacity(COPY_REST_OPACITY)
        .group_hover(super::TOOL_BODY_GROUP, |s| s.opacity(1.0));
    let act = on_click_action(handler, TranscriptAction::CopyToolOutput(item.id.clone()));
    let id = ElementId::Name(id.into());
    let button = RevealButton::new(id.clone(), label, face, act).tooltip(label);
    // It takes no width of its own and reaches left over the drawer (fallback.tsx:985-998).
    let place = div()
        .flex_none()
        .flex()
        .justify_end()
        .w_0()
        .ml(px(-16.0))
        .mr(px(16.0))
        .mt(px(6.0))
        .debug_selector(|| "transcript-tool-copy".to_owned());
    let bar = RevealBar::new((id, "bar"), super::TOOL_BODY_GROUP, place, theme);
    Some(bar.button(button).inset_ring().always_shown())
}

/// Label and button text of the bar under a clipped output, or `None` for a whole one.
pub(crate) fn preview_bar_copy(state: OutputState) -> Option<(&'static str, &'static str)> {
    use strings as s;
    match state {
        OutputState::Whole => None,
        OutputState::Clipped => Some((
            s::ASSISTANT_TOOL_PREVIEW_SUMMARY_UNKNOWN,
            s::ASSISTANT_TOOL_SHOW_ALL_OUTPUT,
        )),
        OutputState::Loading => Some((
            s::ASSISTANT_TOOL_PREVIEW_SUMMARY_UNKNOWN,
            s::ASSISTANT_TOOL_LOADING_FULL_OUTPUT,
        )),
        OutputState::Failed => Some((
            s::ASSISTANT_TOOL_LOAD_FULL_OUTPUT_FAILED,
            s::ASSISTANT_TOOL_RETRY_LOAD_FULL_OUTPUT,
        )),
    }
}

/// The bar under a clipped output (server-clipped or locally clamped to `MAX_RENDER_CHARS`)
/// that loads or reveals the rest of it.
pub(crate) fn build_preview_bar(
    item: &ToolCallItem,
    display_clamped: bool,
    theme: &Theme,
    handler: &ActionHandler,
) -> Option<Div> {
    let effective = if item.output == OutputState::Whole && display_clamped {
        OutputState::Clipped
    } else {
        item.output
    };
    let (summary, action) = preview_bar_copy(effective)?;
    let failed = item.output == OutputState::Failed;
    let hover_bg = theme.row_hover();
    let face = div()
        .flex_none()
        .px(px(8.0))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .debug_selector(|| "transcript-tool-show-all".to_owned())
        .child(action);
    let button = if item.output == OutputState::Loading {
        face.into_any_element()
    } else {
        let id = ElementId::Name(format!("tool-show-all-{}", item.id).into());
        let act = on_click_action(handler, TranscriptAction::ShowFullOutput(item.id.clone()));
        let face = face.cursor_pointer().hover(move |s| s.bg(hover_bg));
        let group = super::TOOL_BODY_GROUP;
        RevealBar::new((id.clone(), "bar"), group, div().flex_none(), theme)
            .button(RevealButton::new(id, action, face, act))
            .inset_ring()
            .always_shown()
            .into_any_element()
    };
    Some(
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .w_full()
            .mt(px(6.0))
            .pt(px(6.0))
            .border_t_1()
            .border_color(theme.border_hairline())
            .text_color(if failed {
                theme.status_danger()
            } else {
                theme.text_tertiary()
            })
            .debug_selector(|| "transcript-tool-preview-bar".to_owned())
            .child(div().min_w_0().truncate().child(summary))
            .child(button),
    )
}

#[cfg(test)]
#[path = "tool_drawer_actions_tests.rs"]
mod tests;
