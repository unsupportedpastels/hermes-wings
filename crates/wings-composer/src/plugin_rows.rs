//! What plugins add to the composer: rows in its Attach menu and lines above it.

use std::collections::HashSet;

use gpui::{
    Div, InteractiveElement, ParentElement, SharedString, StatefulInteractiveElement, Styled, div,
    prelude::FluentBuilder,
};
use wings_icons::generated::Icon;
use wings_tokens::generated::{font_size, spacing};
use wings_ui::Theme;
use wings_ui::icon::icon;
use wings_ui::menu::menu_row_base;
use wings_ui::menu_nav::NavRow;
use wings_ui::plugin_marks::{PluginMark, current};
use wings_ui::scale::px;

use super::AttachAction;
use crate::menu_nav::{self, ATTACH_MENU_ID};
use crate::model::{ActionHandler, ComposerAction, on_click_action};
use crate::view::COMPOSER_MAX_WIDTH_PX;

pub(crate) const ATTACH_AREA: &str = "composer.attachments";
pub(crate) const TOP_AREA: &str = "composer.top";
/// Upper bound on plugin attachment rows shown in the Attach menu (untrusted input cap).
pub(crate) const MAX_ATTACH_ROWS: usize = 32;
/// Upper bound on characters kept in a single plugin attachment row label.
pub(crate) const MAX_ATTACH_LABEL_CHARS: usize = 80;

fn run(area: &'static str, mark: &PluginMark) -> ComposerAction {
    ComposerAction::Attach(AttachAction::Plugin {
        area,
        plugin: mark.plugin.clone(),
        id: mark.id.clone(),
    })
}

fn element_id(area: &str, mark: &PluginMark) -> SharedString {
    format!("{area}-{}-{}", mark.plugin, mark.id).into()
}

const fn is_bidi_control(c: char) -> bool {
    matches!(
        c,
        '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
    )
}

/// Strips control and BiDi override characters, trims, and bounds an untrusted plugin label.
pub(crate) fn sanitize_attach_label(raw: &str) -> Option<String> {
    let clean: String = raw
        .chars()
        .filter(|c| !c.is_control() && !is_bidi_control(*c))
        .collect();
    let trimmed: String = clean.trim().chars().take(MAX_ATTACH_LABEL_CHARS).collect();
    (!trimmed.is_empty()).then_some(trimmed)
}

/// Renders sanitized, bounded plugin attachment provider rows for the `+` menu.
///
/// Labels are plain text and truncated; handlers fire only on click or keyboard activation.
pub(super) fn attach(theme: &Theme, handler: &ActionHandler) -> Vec<NavRow> {
    let marks = current();
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let hover = theme.floating_hover();
    let icon_color = theme.text_tertiary();
    for mark in &marks.attach {
        if out.len() >= MAX_ATTACH_ROWS {
            break;
        }
        if mark.plugin.is_empty()
            || mark.id.is_empty()
            || !seen.insert((mark.plugin.as_str(), mark.id.as_str()))
        {
            continue;
        }
        let Some(label) = sanitize_attach_label(&mark.text) else {
            continue;
        };
        let id = element_id(ATTACH_AREA, mark);
        let selector = id.to_string();
        let action = run(ATTACH_AREA, mark);
        let row = menu_row_base(theme)
            .id(id)
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .on_click(on_click_action(handler, action.clone()))
            .child(icon(Icon::Plug, spacing::PORTAL_ICON_SIZE, icon_color))
            .child(div().min_w_0().flex_1().truncate().child(label.clone()))
            .debug_selector(move || selector)
            .role(gpui::accesskit::Role::MenuItem)
            .aria_label(label.clone());
        out.push(menu_nav::row(
            ATTACH_MENU_ID,
            label,
            action,
            theme,
            handler,
            row,
        ));
    }
    out
}

/// Puts the lines of `marks` above the composer.
pub(crate) fn wrap_with_top(
    root: Div,
    marks: &[PluginMark],
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    if marks.is_empty() {
        return root;
    }
    let line = |mark: &PluginMark| {
        let id = element_id(TOP_AREA, mark);
        let selector = id.to_string();
        let hover = theme.control_hover();
        div()
            .id(id)
            .debug_selector(move || selector)
            .min_w_0()
            .truncate()
            .px(px(8.0))
            .py(px(3.0))
            .rounded(px(6.0))
            .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
            .text_color(theme.text_secondary())
            .child(mark.text.clone())
            .when(mark.clickable, |el| {
                el.cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .on_click(on_click_action(handler, run(TOP_AREA, mark)))
            })
    };
    let column = || {
        let el = div().flex().flex_col().w_full().min_w_0();
        el.max_w(px(COMPOSER_MAX_WIDTH_PX))
    };
    let strip = column()
        .px(px(5.0))
        .pb(px(4.0))
        .children(marks.iter().map(line));
    column().child(strip).child(root)
}

#[cfg(test)]
#[path = "plugin_rows_tests.rs"]
mod tests;
