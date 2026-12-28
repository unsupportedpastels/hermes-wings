//! "Waiting on teammates" (`bot_delivery.list`) strip rendered above a Bot Chat's
//! composer, matching Hermes Desktop `6ecdb1f` `plugins/hermes-bots/teammate-waits.tsx`.
//!
//! Read-only by construction: displays unsettled deliveries, fronts the teammate's
//! chat via `Open`, and locally hides failed rows via `Dismiss`. Nothing here can resend.

use std::collections::HashSet;
use wings_ui::scale::px;
use wings_ui::tooltip::{TipKind, TooltipTimingExt as _};

use gpui::{
    AnyView, App, AppContext, Context, Div, InteractiveElement, IntoElement, MouseButton,
    ParentElement, Render, SharedString, Stateful, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder,
};
use wings_i18n::generated::strings as s;
use wings_icons::generated::Icon;
use wings_protocol::core::teammate_waits::{
    TeammateDelivery, compact_age, delivery_status_label, visible_deliveries,
};
use wings_tokens::generated::{font_size as fs, line_height_px as lh, radius, spacing};
use wings_ui::Theme;
use wings_ui::icon::icon;

use crate::menus::model_picker::stop_mouse_down;
use crate::model::{ActionHandler, ComposerAction, on_click_action};
use crate::status_stack_subagents::tabular_nums;
use crate::toolbar::build_voice_tooltip;

use super::{block_scroll, col, non_empty_or, row_flex, rows::dismiss_button};

const HEADER_ICON_PX: f32 = 12.0;
const BADGE_SIZE_PX: f32 = 18.0;
const BADGE_ICON_PX: f32 = 11.0;
const NAME_MAX_WIDTH_PX: f32 = 144.0;
const LIST_MAX_HEIGHT_PX: f32 = 200.0;
const STALE_LIST_OPACITY: f32 = 0.60;
const TOOLTIP_MAX_WIDTH_PX: f32 = 360.0;

struct DynamicTooltip {
    label: SharedString,
    theme: Theme,
}

impl Render for DynamicTooltip {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .max_w(px(TOOLTIP_MAX_WIDTH_PX))
            .px(px(spacing::PORTAL_SPACE_COMPACT))
            .py(px(spacing::PORTAL_SPACE_TIGHT))
            .rounded(px(radius::PORTAL_RADIUS_SURFACE))
            .bg(self.theme.floating())
            .border_1()
            .border_color(self.theme.border_floating())
            .shadow(self.theme.shadow_floating())
            .font_family(wings_ui::faces::body())
            .text_size(px(fs::PORTAL_TYPE_COMPACT_SIZE))
            .line_height(px(lh::PORTAL_SIDEBAR_LABEL_LINE))
            .font_weight(Theme::weight_regular())
            .text_color(self.theme.text_primary())
            .whitespace_normal()
            .child(self.label.clone())
    }
}

pub(crate) fn build_dynamic_tooltip(label: SharedString, theme: Theme, cx: &mut App) -> AnyView {
    cx.new(|_| DynamicTooltip { label, theme }).into()
}

fn row_display_name(row: &TeammateDelivery, resolved: &str) -> String {
    let fallback = non_empty_or(&row.target_handle, row.target.trim());
    non_empty_or(resolved, &fallback)
}

fn row_tooltip_text(row: &TeammateDelivery, status_label: &str) -> SharedString {
    let err = row
        .error
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty());
    let preview = (!row.preview.trim().is_empty()).then_some(row.preview.trim());
    SharedString::from(err.or(preview).unwrap_or(status_label).to_owned())
}

fn render_open_button(
    idx: usize,
    row: &TeammateDelivery,
    can_open: bool,
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    let target = row.target.trim();
    let enabled = can_open && !target.is_empty();
    let hover_bg = theme.control_hover();
    let btn = row_flex()
        .id(SharedString::from(format!(
            "teammate-wait-open-{idx}-{}",
            row.delivery_id
        )))
        .flex_none()
        .px(px(6.0))
        .py(px(1.0))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .text_size(px(fs::PORTAL_TYPE_KEYCAP_SIZE))
        .font_weight(Theme::weight_medium())
        .line_height(px(lh::PORTAL_BREADCRUMB_LINE))
        .text_color(theme.text_primary())
        .on_mouse_down(MouseButton::Left, stop_mouse_down)
        .debug_selector(|| "teammate-wait-open".to_owned())
        .child(s::BOTS_WAITING_OPEN);
    if enabled {
        btn.cursor_pointer()
            .hover(move |st| st.bg(hover_bg))
            .on_click(on_click_action(
                handler,
                ComposerAction::open_teammate_wait(target),
            ))
    } else {
        btn.opacity(theme.opacity_disabled()).cursor_default()
    }
}

fn render_delivery_row(
    idx: usize,
    row: &TeammateDelivery,
    now_secs: f64,
    resolved: (String, bool),
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    let (resolved_name, can_open) = resolved;
    let name = row_display_name(row, &resolved_name);
    let status = delivery_status_label(row);
    let tip_text = row_tooltip_text(row, &status);
    let tip_theme = *theme;
    let badge = row_flex()
        .flex_none()
        .justify_center()
        .size(px(BADGE_SIZE_PX))
        .rounded_full()
        .bg(theme.badge_neutral_fill())
        .child(icon(Icon::Bot, BADGE_ICON_PX, theme.badge_neutral_ink()));
    let name_el = div()
        .flex_none()
        .max_w(px(NAME_MAX_WIDTH_PX))
        .truncate()
        .font_weight(Theme::weight_medium())
        .text_color(theme.text_secondary())
        .child(name);
    let status_el = match row.state.as_str() {
        "waiting_on_you" => div()
            .min_w_0()
            .truncate()
            .font_weight(Theme::weight_medium())
            .text_color(theme.brand()),
        "failed" => div().min_w_0().truncate().text_color(theme.text_danger()),
        _ => div().min_w_0().truncate().text_color(theme.text_tertiary()),
    }
    .id(SharedString::from(format!(
        "teammate-wait-status-{idx}-{}",
        row.delivery_id
    )))
    .timed_tooltip(TipKind::Default, move |_, cx| {
        build_dynamic_tooltip(tip_text.clone(), tip_theme, cx)
    })
    .child(status);
    let age_el = div()
        .ml_auto()
        .flex_none()
        .font_features(tabular_nums())
        .text_color(theme.text_quaternary())
        .child(compact_age(row.since, now_secs));
    let open_btn = render_open_button(idx, row, can_open, theme, handler);
    let dismiss_btn = (row.state == "failed" && !row.delivery_id.trim().is_empty()).then(|| {
        dismiss_button(
            format!("teammate-wait-dismiss-{idx}-{}", row.delivery_id),
            s::BOTS_WAITING_DISMISS,
            "teammate-wait-dismiss",
            Some(ComposerAction::dismiss_teammate_wait(&row.delivery_id)),
            theme,
            handler,
        )
    });
    row_flex()
        .id(SharedString::from(format!(
            "teammate-wait-row-{idx}-{}",
            row.delivery_id
        )))
        .w_full()
        .min_w_0()
        .gap(px(8.0))
        .py(px(2.0))
        .debug_selector(|| "teammate-wait-row".to_owned())
        .child(badge)
        .child(name_el)
        .child(status_el)
        .child(age_el)
        .child(open_btn)
        .children(dismiss_btn)
}

fn render_delivery_list(list_rows: Vec<Stateful<Div>>, stale: bool) -> Stateful<Div> {
    let inner = col()
        .when(stale, |el| el.opacity(STALE_LIST_OPACITY))
        .children(list_rows);
    block_scroll("composer-teammate-waits-list", LIST_MAX_HEIGHT_PX)
        .debug_selector(|| "teammate-waits-list".to_owned())
        .child(inner)
}

/// Renders the "Waiting on teammates" card for `rows`, returning `None` when
/// no unsettled (non-dismissed) deliveries remain.
pub(crate) fn render_strip(
    rows: &[TeammateDelivery],
    dismissed: &HashSet<String>,
    stale: bool,
    now_secs: f64,
    resolve_target: &dyn Fn(&TeammateDelivery) -> (String, bool),
    theme: &Theme,
    handler: &ActionHandler,
) -> Option<Div> {
    let visible = visible_deliveries(rows, dismissed);
    if visible.is_empty() {
        return None;
    }
    let any_unknown = visible
        .iter()
        .any(|row| row.reason.as_deref() == Some("unknown_outcome"));
    let tip_theme = *theme;
    let header = row_flex()
        .id("teammate-waits-header")
        .flex_none()
        .gap(px(4.0))
        .font_weight(Theme::weight_medium())
        .text_color(theme.text_secondary())
        .timed_tooltip(TipKind::Default, move |_, cx| {
            build_voice_tooltip(s::BOTS_WAITING_NEVER_RESENT, tip_theme, cx)
        })
        .child(icon(Icon::Chats, HEADER_ICON_PX, theme.text_secondary()))
        .child(s::BOTS_WAITING_TITLE);
    let list_rows: Vec<Stateful<Div>> = visible
        .iter()
        .enumerate()
        .map(|(idx, row)| {
            render_delivery_row(idx, row, now_secs, resolve_target(row), theme, handler)
        })
        .collect();
    let list = render_delivery_list(list_rows, stale);
    let stale_note = stale.then(|| {
        div()
            .flex_none()
            .pt(px(2.0))
            .text_color(theme.text_tertiary())
            .whitespace_normal()
            .debug_selector(|| "teammate-waits-stale".to_owned())
            .child(s::BOTS_WAITING_STALE)
    });
    let unknown_note = any_unknown.then(|| {
        div()
            .flex_none()
            .pt(px(2.0))
            .text_color(theme.text_tertiary())
            .whitespace_normal()
            .debug_selector(|| "teammate-waits-never-resent".to_owned())
            .child(s::BOTS_WAITING_NEVER_RESENT)
    });
    Some(
        col()
            .flex_none()
            .overflow_hidden()
            .rounded(px(radius::PORTAL_RADIUS_CARD))
            .border_1()
            .border_color(theme.border_hairline())
            .bg(theme.card_inline())
            .px(px(8.0))
            .py(px(4.0))
            .text_size(px(fs::PORTAL_TYPE_CAPTION_SIZE))
            .line_height(px(lh::PORTAL_BREADCRUMB_LINE))
            .debug_selector(|| "teammate-waits".to_owned())
            .child(header)
            .child(list)
            .children(stale_note)
            .children(unknown_note),
    )
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::rc::Rc;

    use gpui::{CursorStyle, IntoElement, Styled};
    use wings_protocol::core::teammate_waits::TeammateDelivery;
    use wings_ui::Theme;

    use super::*;
    use crate::model::{ComposerAction as CA, record_click_actions};

    fn noop() -> ActionHandler {
        Rc::new(|_, _, _| {})
    }

    fn row(id: &str, target: &str, state: &str, reason: Option<&str>) -> TeammateDelivery {
        TeammateDelivery {
            delivery_id: id.into(),
            target: target.into(),
            target_handle: format!("@{target}"),
            state: state.into(),
            since: 100.0,
            preview: "Check build".into(),
            waiting_on: (state == "waiting_on_you").then(|| "approval".into()),
            reason: reason.map(str::to_owned),
            error: None,
        }
    }

    #[test]
    fn strip_hides_when_empty_or_all_failures_dismissed_and_never_dismisses_active() {
        let handler = noop();
        let theme = Theme::dark();
        let resolve = |r: &TeammateDelivery| (r.target.clone(), true);
        let empty = HashSet::new();
        assert!(render_strip(&[], &empty, false, 150.0, &resolve, &theme, &handler).is_none());

        let rows = vec![
            row("d-ok", "birch", "working", None),
            row("d-fail", "cedar", "failed", Some("delivery_timeout")),
        ];
        // Dismissing an active delivery id is ignored by `visible_deliveries`.
        let dismissed_active = HashSet::from(["d-ok".to_owned(), "d-fail".to_owned()]);
        let (strip, acts) = record_click_actions(|| {
            render_strip(
                &rows,
                &dismissed_active,
                false,
                220.0,
                &resolve,
                &theme,
                &handler,
            )
        });
        assert!(strip.is_some());
        assert_eq!(acts, vec![CA::open_teammate_wait("birch")]);

        // Once only dismissed failures remain, strip collapses to None.
        let dismissed_fail = HashSet::from(["d-fail".to_owned()]);
        assert!(
            render_strip(
                &rows[1..],
                &dismissed_fail,
                true,
                220.0,
                &resolve,
                &theme,
                &handler
            )
            .is_none()
        );
    }

    #[test]
    fn strip_gates_open_on_roster_availability_and_shows_dismiss_only_for_failed() {
        let handler = noop();
        let rows = vec![
            row("d-1", "birch", "waiting_on_you", None),
            row("d-2", "missing", "queued", None),
            row("d-3", "cedar", "failed", Some("unknown_outcome")),
        ];
        let resolve = |r: &TeammateDelivery| match r.target.as_str() {
            "birch" => ("Birch".into(), true),
            "cedar" => (String::new(), true),
            _ => (String::new(), false),
        };
        let empty = HashSet::new();
        for theme in [Theme::dark(), Theme::light()] {
            let (strip, acts) = record_click_actions(|| {
                CA::render_teammate_waits_strip(
                    &rows,
                    &empty,
                    true,
                    190.0,
                    &resolve,
                    &theme,
                    |_, _, _| {},
                )
            });
            let mut card = strip.expect("strip rendered");
            assert_eq!(card.style().background, Some(theme.card_inline().into()));
            assert_eq!(
                acts,
                vec![
                    CA::open_teammate_wait("birch"),
                    CA::open_teammate_wait("cedar"),
                    CA::dismiss_teammate_wait("d-3"),
                ]
            );
            let _ = card.into_any_element();

            let mut disabled_open = render_open_button(1, &rows[1], false, &theme, &handler);
            assert_eq!(
                disabled_open.style().opacity,
                Some(theme.opacity_disabled())
            );
            assert_eq!(disabled_open.style().mouse_cursor, Some(CursorStyle::Arrow));
            let _ = disabled_open.into_any_element();
        }
        assert_eq!(row_display_name(&rows[2], "  "), "@cedar");
        let mut with_err = rows[2].clone();
        with_err.error = Some("provider timeout".into());
        assert_eq!(row_tooltip_text(&with_err, "Failed"), "provider timeout");
        assert_eq!(row_tooltip_text(&rows[0], "Waiting"), "Check build");
    }

    #[test]
    fn strip_bounds_and_scrolls_1024_deliveries_in_block_layout() {
        let handler = noop();
        let theme = Theme::dark();
        let rows: Vec<TeammateDelivery> = (0..1_024)
            .map(|i| row(&format!("d-{i}"), &format!("bot-{i}"), "working", None))
            .collect();
        let resolve = |r: &TeammateDelivery| (r.target.clone(), true);
        let list_rows: Vec<Stateful<Div>> = rows
            .iter()
            .enumerate()
            .map(|(idx, r)| render_delivery_row(idx, r, 200.0, resolve(r), &theme, &handler))
            .collect();
        let mut list = render_delivery_list(list_rows, false);
        assert_eq!(
            list.interactivity().element_id,
            Some(gpui::ElementId::Name("composer-teammate-waits-list".into()))
        );
        assert_eq!(
            list.style().max_size.height,
            Some(gpui::Length::Definite(px(LIST_MAX_HEIGHT_PX).into()))
        );
        assert_eq!(
            list.style().min_size.height,
            Some(gpui::Length::Definite(px(0.0).into()))
        );
        assert_eq!(list.style().overflow.y, Some(gpui::Overflow::Scroll));
        assert_ne!(list.style().display, Some(gpui::Display::Flex));
        let _ = list.into_any_element();

        let empty = HashSet::new();
        let (strip, acts) = record_click_actions(|| {
            render_strip(&rows, &empty, false, 200.0, &resolve, &theme, &handler)
        });
        let mut card = strip.expect("1,024-row strip rendered");
        assert_eq!(card.style().overflow.y, Some(gpui::Overflow::Hidden));
        assert_eq!(acts.len(), 1_024);
        let _ = card.into_any_element();
    }
}
