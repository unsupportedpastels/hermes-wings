//! Profile-switch progress and failure indicator surfaces for the native chat stage.
//!
//! Renders the four visible [`SwitchIndicator`] states derived from
//! `wings_protocol::core::profile_switch`:
//! - `Slow` (`>= 2s`): compact rounded pill (`Switching to <profile>…`)
//! - `Stalled` (`>= 10s`): alert strip with queued-message reassurance
//! - `Syncing` (`< 30s`): compact hydration-sync badge (`Syncing <profile>…`)
//! - `Failed`: danger strip with `Retry` and `Dismiss` actions

use std::rc::Rc;
use wings_ui::scale::px;

use gpui::{Div, InteractiveElement, ParentElement, StatefulInteractiveElement, Styled, div};
use wings_i18n::generated::{function_signature, strings};
use wings_icons::generated::Icon;
pub use wings_protocol::core::profile_switch::SwitchIndicator;
use wings_tokens::generated::{font_size, radius};
use wings_ui::{
    Theme,
    controls::{ButtonSize, ButtonVariant, button},
    icon::icon,
};

use crate::model::{ShellAction, ShellActionHandler};

/// Prefix for `ShellAction::RunCommand` messages emitted by the switch indicator.
pub const SWITCH_INDICATOR_CMD_PREFIX: &str = "profile-switch:";
/// Command emitted when the user clicks `Retry` on a failed profile switch strip.
pub const SWITCH_INDICATOR_CMD_RETRY: &str = "profile-switch:retry";
/// Command emitted when the user clicks `Dismiss` on a failed profile switch strip.
pub const SWITCH_INDICATOR_CMD_DISMISS: &str = "profile-switch:dismiss";

const PILL_ICON_PX: f32 = 12.0;
const STRIP_ICON_PX: f32 = 14.0;
const DETAIL_TEXT_PX: f32 = 11.0;

/// Visual presentation kind for a visible profile-switch indicator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SwitchIndicatorKind {
    SlowPill,
    StalledStrip,
    SyncingBadge,
    FailedStrip,
}

/// Pure-data projection of a visible [`SwitchIndicator`] state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SwitchIndicatorView {
    pub kind: SwitchIndicatorKind,
    pub profile: String,
    pub label: String,
    pub detail: Option<&'static str>,
    pub show_actions: bool,
}

fn format_profile_label(key: &str, profile: &str, fallback_prefix: &str, suffix: &str) -> String {
    let trimmed = profile.trim();
    let name = if trimmed.is_empty() { "agent" } else { trimmed };
    function_signature(key)
        .and_then(|sig| sig.split_once("=>"))
        .map(|(_, template)| template.trim().replace("{profile}", name))
        .unwrap_or_else(|| format!("{fallback_prefix}{name}{suffix}"))
}

/// Projects `state` into a renderable [`SwitchIndicatorView`].
///
/// Returns `None` for `Idle` and `Pending` so fast switches stay visually quiet
/// until `SWITCH_SLOW` (2s) elapses.
pub fn project_switch_indicator(state: &SwitchIndicator) -> Option<SwitchIndicatorView> {
    match state {
        SwitchIndicator::Idle | SwitchIndicator::Pending => None,
        SwitchIndicator::Slow(profile) => Some(SwitchIndicatorView {
            kind: SwitchIndicatorKind::SlowPill,
            profile: profile.clone(),
            label: format_profile_label("composer.switchingProfile", profile, "Switching to ", "…"),
            detail: None,
            show_actions: false,
        }),
        SwitchIndicator::Stalled(profile) => Some(SwitchIndicatorView {
            kind: SwitchIndicatorKind::StalledStrip,
            profile: profile.clone(),
            label: format_profile_label("composer.switchingProfile", profile, "Switching to ", "…"),
            detail: Some(strings::COMPOSER_SWITCHING_PROFILE_SLOW),
            show_actions: false,
        }),
        SwitchIndicator::Syncing(profile) => Some(SwitchIndicatorView {
            kind: SwitchIndicatorKind::SyncingBadge,
            profile: profile.clone(),
            label: format_profile_label("desktop.hydrationSyncing", profile, "Syncing ", "…"),
            detail: None,
            show_actions: false,
        }),
        SwitchIndicator::Failed(profile) => Some(SwitchIndicatorView {
            kind: SwitchIndicatorKind::FailedStrip,
            profile: profile.clone(),
            label: format_profile_label(
                "composer.switchProfileFailed",
                profile,
                "Couldn’t switch to ",
                "",
            ),
            detail: None,
            show_actions: true,
        }),
    }
}

fn build_compact_pill(
    selector: &'static str,
    kind: Icon,
    label: &str,
    bg: gpui::Hsla,
    border: Option<gpui::Hsla>,
    fg: gpui::Hsla,
) -> Div {
    let mut pill = div()
        .debug_selector(move || selector.to_owned())
        .flex()
        .items_center()
        .gap(px(6.0))
        .px(px(10.0))
        .py(px(4.0))
        .rounded(px(radius::PORTAL_RADIUS_ROUND))
        .bg(bg)
        .text_color(fg)
        .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
        .font_weight(Theme::weight_medium())
        .whitespace_nowrap();
    if let Some(border_color) = border {
        pill = pill.border_1().border_color(border_color);
    }
    pill.child(icon(kind, PILL_ICON_PX, fg))
        .child(label.to_owned())
}

fn action_button(
    id: &'static str,
    label: &'static str,
    cmd: &'static str,
    variant: ButtonVariant,
    theme: &Theme,
    on_action: &Option<ShellActionHandler>,
) -> gpui::Stateful<Div> {
    let handler = on_action.as_ref().map(Rc::clone);
    button(id, label, variant, ButtonSize::Sm, theme)
        .debug_selector(move || id.to_owned())
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            if let Some(ref cb) = handler {
                cb(ShellAction::RunCommand(cmd.to_owned()), window, cx);
            }
        })
}

/// Builds the outer switch-indicator container for a projected `view`.
pub fn build_switch_indicator(
    view: &SwitchIndicatorView,
    theme: &Theme,
    on_action: Option<&ShellActionHandler>,
) -> Div {
    let on_action = on_action.cloned();
    let wrap = div()
        .debug_selector(|| "portal-switch-indicator".to_owned())
        .w_full()
        .flex()
        .justify_center()
        .px(px(12.0))
        .pt(px(8.0));
    let inner = match view.kind {
        SwitchIndicatorKind::SlowPill => build_compact_pill(
            "portal-switch-indicator-slow",
            Icon::StatusSpinner,
            &view.label,
            theme.floating(),
            Some(theme.border_floating()),
            theme.text_secondary(),
        ),
        SwitchIndicatorKind::SyncingBadge => build_compact_pill(
            "portal-switch-indicator-syncing",
            Icon::UpdatesSync,
            &view.label,
            theme.badge_neutral_fill(),
            None,
            theme.badge_neutral_ink(),
        ),
        SwitchIndicatorKind::StalledStrip => {
            let mut copy = div().min_w_0().flex().flex_col().gap(px(2.0)).child(
                div()
                    .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
                    .font_weight(Theme::weight_medium())
                    .text_color(theme.text_primary())
                    .child(view.label.clone()),
            );
            if let Some(detail) = view.detail {
                copy = copy.child(
                    div()
                        .text_size(px(DETAIL_TEXT_PX))
                        .text_color(theme.text_secondary())
                        .child(detail),
                );
            }
            div()
                .debug_selector(|| "portal-switch-indicator-stalled".to_owned())
                .w_full()
                .flex()
                .items_center()
                .gap(px(8.0))
                .px(px(12.0))
                .py(px(8.0))
                .rounded(px(radius::PORTAL_RADIUS_SURFACE))
                .bg(theme.alert_surface())
                .border_1()
                .border_color(theme.border_alert())
                .child(icon(
                    Icon::StatusSpinner,
                    STRIP_ICON_PX,
                    theme.status_warning(),
                ))
                .child(copy)
        }
        SwitchIndicatorKind::FailedStrip => {
            let left = div()
                .min_w_0()
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(icon(Icon::Error, STRIP_ICON_PX, theme.text_danger()))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
                        .font_weight(Theme::weight_medium())
                        .text_color(theme.text_danger())
                        .child(view.label.clone()),
                );
            let retry_btn = action_button(
                "portal-switch-indicator-retry",
                strings::COMMON_RETRY,
                SWITCH_INDICATOR_CMD_RETRY,
                ButtonVariant::Secondary,
                theme,
                &on_action,
            );
            let dismiss_btn = action_button(
                "portal-switch-indicator-dismiss",
                strings::STATUS_STACK_DISMISS,
                SWITCH_INDICATOR_CMD_DISMISS,
                ButtonVariant::Ghost,
                theme,
                &on_action,
            );
            let actions = div()
                .flex_none()
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(retry_btn)
                .child(dismiss_btn);
            div()
                .debug_selector(|| "portal-switch-indicator-failed".to_owned())
                .w_full()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .px(px(12.0))
                .py(px(8.0))
                .rounded(px(radius::PORTAL_RADIUS_SURFACE))
                .bg(theme.danger_surface())
                .border_1()
                .border_color(theme.border_danger())
                .child(left)
                .child(actions)
        }
    };
    wrap.child(inner)
}

/// Renders `state` when visible (`Slow`, `Stalled`, `Syncing`, or `Failed`).
pub fn render_switch_indicator(
    state: &SwitchIndicator,
    theme: &Theme,
    on_action: Option<&ShellActionHandler>,
) -> Option<Div> {
    project_switch_indicator(state).map(|view| build_switch_indicator(&view, theme, on_action))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::noop_action_handler;
    use gpui::IntoElement;

    #[test]
    fn projects_all_switch_indicator_stages_and_copy() {
        assert_eq!(project_switch_indicator(&SwitchIndicator::Idle), None);
        assert_eq!(project_switch_indicator(&SwitchIndicator::Pending), None);

        let slow = project_switch_indicator(&SwitchIndicator::Slow("lab".into())).expect("slow");
        assert_eq!(slow.kind, SwitchIndicatorKind::SlowPill);
        assert_eq!(slow.label, "Switching to lab…");
        assert_eq!(slow.detail, None);
        assert!(!slow.show_actions);

        let stalled =
            project_switch_indicator(&SwitchIndicator::Stalled("lab".into())).expect("stalled");
        assert_eq!(stalled.kind, SwitchIndicatorKind::StalledStrip);
        assert_eq!(stalled.label, "Switching to lab…");
        assert_eq!(
            stalled.detail,
            Some(strings::COMPOSER_SWITCHING_PROFILE_SLOW)
        );
        assert!(!stalled.show_actions);

        let syncing =
            project_switch_indicator(&SwitchIndicator::Syncing("atlas".into())).expect("syncing");
        assert_eq!(syncing.kind, SwitchIndicatorKind::SyncingBadge);
        assert_eq!(syncing.label, "Syncing atlas…");
        assert_eq!(syncing.detail, None);
        assert!(!syncing.show_actions);

        let failed =
            project_switch_indicator(&SwitchIndicator::Failed("atlas".into())).expect("failed");
        assert_eq!(failed.kind, SwitchIndicatorKind::FailedStrip);
        assert_eq!(failed.label, "Couldn’t switch to atlas");
        assert_eq!(failed.detail, None);
        assert!(failed.show_actions);

        let blank = project_switch_indicator(&SwitchIndicator::Slow("  ".into())).expect("blank");
        assert_eq!(blank.label, "Switching to agent…");
    }

    #[test]
    fn renders_visible_variants_in_dark_and_light_themes() {
        let handler = noop_action_handler();
        let states = [
            SwitchIndicator::Slow("lab".into()),
            SwitchIndicator::Stalled("lab".into()),
            SwitchIndicator::Syncing("atlas".into()),
            SwitchIndicator::Failed("atlas".into()),
        ];
        for theme in [Theme::dark(), Theme::light()] {
            assert!(render_switch_indicator(&SwitchIndicator::Idle, &theme, None).is_none());
            assert!(render_switch_indicator(&SwitchIndicator::Pending, &theme, None).is_none());
            for state in &states {
                let mut el =
                    render_switch_indicator(state, &theme, Some(&handler)).expect("visible");
                assert_eq!(el.style().padding.top, Some(px(8.0).into()));
                drop(el.into_any_element());
            }
        }
        assert!(SWITCH_INDICATOR_CMD_RETRY.starts_with(SWITCH_INDICATOR_CMD_PREFIX));
        assert!(SWITCH_INDICATOR_CMD_DISMISS.starts_with(SWITCH_INDICATOR_CMD_PREFIX));
    }
}
