//! Small marks after a chat's title: its branch, "Archived", and the platform it came from.

use gpui::{
    Div, Hsla, InteractiveElement, ParentElement, Role, SharedString, Stateful,
    StatefulInteractiveElement, Styled, div, prelude::FluentBuilder, relative, svg,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_icons::platforms::Mark;
use wings_tokens::generated::{colors, font_size, line_height_px, opacity, radius};
use wings_ui::Theme;
use wings_ui::icon::icon;
use wings_ui::scale::px;
use wings_ui::tooltip::{TipKind, TooltipTimingExt as _};

use crate::model::ChatRowModel;
use crate::rows::tabular_nums;
use crate::tip::{text_with, tip};

const CHIP_PAD_X: f32 = 6.0;
const CHIP_PAD_Y: f32 = 1.0;
const CHIP_MAX: f32 = 0.45;
const META_MAX: f32 = 0.5;
const META_GAP_PX: f32 = 6.0;
const BADGE_PX: f32 = 14.0;
const BADGE_GLYPH_PX: f32 = 12.0;
const LETTER_PX: f32 = 13.0;
const SHARED_GAP_PX: f32 = 2.0;
const SHARED_ICON_PX: f32 = 12.0;

/// The branch a project's chat works on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BranchTag {
    pub branch: String,
    /// The checkout's folder, as shown to people.
    pub folder: String,
}

/// Title of an archived chat among active ones.
pub(crate) fn quiet_ink(theme: &Theme) -> Hsla {
    let quiet = opacity("portal-text-quiet-opacity").map_or(1.0, |pair| theme.scalar(pair));
    theme.text_primary().opacity(quiet)
}

fn chip(id: &'static str, text: String, theme: &Theme) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .max_w(relative(CHIP_MAX))
        .px(px(CHIP_PAD_X))
        .py(px(CHIP_PAD_Y))
        .truncate()
        .rounded(px(radius::PORTAL_RADIUS_CARD))
        .bg(theme.token_color("portal-raw-ink-5", colors::PORTAL_RAW_INK_5))
        .font_family(wings_ui::faces::body())
        .font_weight(Theme::weight_medium())
        .text_size(px(font_size::PORTAL_TYPE_MICRO_SIZE))
        .line_height(px(line_height_px::PORTAL_SIDEBAR_LABEL_LINE))
        .text_color(theme.sidebar_meta())
        .child(text)
}

/// Branch and "Archived", whichever the row has.
pub(crate) fn chips(row: &ChatRowModel, theme: &Theme) -> Vec<Stateful<Div>> {
    let branch = row.branch_tag.as_ref().map(|tag| {
        let id = row.id.clone();
        let spoken = text_with("sidebar.row.branchTag", &[("branch", &tag.branch)]);
        chip("tag", tag.branch.clone(), theme)
            .debug_selector(move || format!("sidebar-branch-tag-{id}"))
            .aria_label(spoken)
            .when(!tag.folder.is_empty(), |el| {
                el.timed_tooltip(TipKind::Instant, tip(tag.folder.clone(), theme))
            })
    });
    let archived = row.archived_tag.then(|| {
        let id = row.id.clone();
        chip(
            "archived",
            strings::SIDEBAR_FILTER_ARCHIVED.to_owned(),
            theme,
        )
        .debug_selector(move || format!("sidebar-archived-tag-{id}"))
    });
    branch.into_iter().chain(archived).collect()
}

/// Holds agent, badge and time, together at most half the row (`.portal-session-meta`).
pub(crate) fn meta_group() -> Div {
    div()
        .flex_none()
        .debug_selector(|| "sidebar-chat-meta".to_owned())
        .max_w(relative(META_MAX))
        .min_w_0()
        .flex()
        .items_center()
        .gap(px(META_GAP_PX))
}

/// The messaging platform the chat came from.
pub(crate) fn source_badge(row: &ChatRowModel, theme: &Theme) -> Option<Stateful<Div>> {
    let platform = wings_icons::platform_for(&row.source)?;
    let id = row.id.clone();
    let ink = theme.sidebar_meta();
    let badge = div()
        .id("source")
        .debug_selector(move || format!("sidebar-source-{id}"))
        .role(Role::Image)
        .aria_label(platform.name)
        .timed_tooltip(TipKind::Instant, tip(platform.name, theme))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .size(px(BADGE_PX));
    Some(match platform.mark {
        Mark::Svg { path, .. } => badge.child(
            svg()
                .path(SharedString::new_static(path))
                .size(px(BADGE_GLYPH_PX))
                .text_color(ink),
        ),
        Mark::Icon(glyph) => badge.child(icon(glyph, BADGE_GLYPH_PX, ink)),
        Mark::Letter(letter) => badge.child(
            div()
                .flex()
                .items_center()
                .justify_center()
                .size(px(LETTER_PX))
                .rounded(px(radius::PORTAL_RADIUS_CONTROL))
                .bg(ink)
                .font_family(wings_ui::faces::body())
                .font_weight(Theme::weight_semibold())
                .text_size(px(font_size::PORTAL_TYPE_MICRO_SIZE))
                .line_height(relative(1.0))
                .text_color(theme.sidebar_background())
                .child(letter),
        ),
    })
}

/// How many agents see the project; its tip names them (`.portal-project-shared`).
pub(crate) fn shared_badge(names: &[String], id: &str, theme: &Theme) -> Option<Stateful<Div>> {
    if names.is_empty() {
        return None;
    }
    let label = text_with(
        "sidebar.projects.sharedWith",
        &[("agents", &names.join(", "))],
    );
    let selector = format!("sidebar-project-shared-{id}");
    Some(
        div()
            .id("shared")
            .debug_selector(move || selector.clone())
            .aria_label(label.clone())
            .timed_tooltip(TipKind::Instant, tip(label, theme))
            .flex_none()
            .flex()
            .items_center()
            .gap(px(SHARED_GAP_PX))
            .font_features(tabular_nums())
            .text_size(px(font_size::PORTAL_SIDEBAR_CAPTION))
            .line_height(px(line_height_px::PORTAL_SIDEBAR_LABEL_LINE))
            .text_color(theme.sidebar_meta())
            .child(icon(Icon::Users, SHARED_ICON_PX, theme.sidebar_meta()))
            .child(names.len().to_string()),
    )
}

#[cfg(test)]
#[path = "row_tags_tests.rs"]
mod tests;
