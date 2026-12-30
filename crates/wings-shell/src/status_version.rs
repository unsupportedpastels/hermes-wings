//! Client update indicator state and version chip rendering for the bottom status bar.

use gpui::{
    Div, Hsla, InteractiveElement, ParentElement, SharedString, Stateful,
    StatefulInteractiveElement, Styled, div, prelude::FluentBuilder,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_ui::{
    Theme, anim,
    icon::{icon, spinner},
};

use crate::model::{ShellAction, ShellActionHandler};
use crate::status_bar::{
    apply_min_w, format_version_with_hint, status_bar_items, status_chip, version_chip_action,
    version_chip_fg,
};
use crate::status_chip::reachable;

const UPDATE_ROUTE: &str = "/settings?tab=about&page=wings-update";
const VERSION_ICON_SIZE: f32 = 12.0;
const UPDATING_LABEL: &str = "Updating";
const RESTART_SHORT_LABEL: &str = "Restart";
/// Coarse step cap for the main-window status bar spinner during long background builds.
pub(crate) const UPDATING_SPINNER_MAX_FPS: f32 = 4.0;

pub(crate) fn with_updating_spinner_scope<R>(paused: bool, f: impl FnOnce() -> R) -> R {
    let fps = anim::indicator_fps().min(UPDATING_SPINNER_MAX_FPS);
    anim::with_scope(paused, fps, f)
}

/// Background update state shown on the client version chip when the native
/// update window is closed or an update is staged and waiting for restart.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ClientUpdateState {
    /// No active background build and no staged update awaiting restart.
    #[default]
    Idle,
    /// A source update is building in the background while the update window is closed.
    Updating,
    /// A staged update is verified and waiting for the user to restart.
    Ready,
}

/// Label candidates for `state`, ordered from most informative to icon-only (`None`).
pub(crate) fn client_update_candidates(
    state: ClientUpdateState,
) -> &'static [Option<&'static str>] {
    match state {
        ClientUpdateState::Idle => &[],
        ClientUpdateState::Updating => &[Some(UPDATING_LABEL), None],
        ClientUpdateState::Ready => &[
            Some(strings::UPDATES_RESTART_TO_UPDATE),
            Some(RESTART_SHORT_LABEL),
            None,
        ],
    }
}

pub(crate) fn client_update_default_label(state: ClientUpdateState) -> Option<&'static str> {
    client_update_candidates(state).first().copied().flatten()
}

pub(crate) fn build_version_chip(
    (role, version): (&'static str, &str),
    (has_update, hint): (bool, Option<&str>),
    min_w: Option<f32>,
    fg: Hsla,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Stateful<Div> {
    let handler = on_action.clone();
    let selector = format!("portal-status-bar-{role}-version");
    let chip = status_chip(theme, fg)
        .id(SharedString::from(selector.clone()))
        .debug_selector(move || selector.clone())
        .cursor_pointer()
        .on_click(move |_, window, cx| {
            let action = if role == "client" {
                ShellAction::OpenSettingsRoute(UPDATE_ROUTE)
            } else {
                version_chip_action()
            };
            handler(action, window, cx);
        })
        .child(icon(Icon::Hash, VERSION_ICON_SIZE, fg))
        .child(format_version_with_hint(role, version, has_update, hint));
    let name = if role == "client" {
        "Hermes Wings"
    } else {
        strings::SHELL_STATUSBAR_BACKEND
    };
    let tip = format!("{name} v{}", status_bar_items::short_version(version));
    let chip = apply_min_w(chip, min_w, false);
    reachable(chip, name, Some(tip), theme)
}

pub(crate) struct ClientVersionChip<'a> {
    pub(crate) version: Option<&'a str>,
    pub(crate) has_update: bool,
    pub(crate) hint: Option<&'a str>,
    pub(crate) state: ClientUpdateState,
    pub(crate) fitted_label: Option<Option<&'static str>>,
    pub(crate) min_w: Option<f32>,
}

pub(crate) fn build_client_version_chip(
    props: ClientVersionChip<'_>,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Option<Stateful<Div>> {
    if props.state == ClientUpdateState::Idle {
        let v = status_bar_items::non_empty_version(props.version)?;
        let fg = version_chip_fg(props.has_update, theme);
        return Some(build_version_chip(
            ("client", v),
            (props.has_update, props.hint),
            props.min_w,
            fg,
            theme,
            on_action,
        ));
    }
    let fg = theme.text_brand();
    let label = props
        .fitted_label
        .unwrap_or_else(|| client_update_default_label(props.state));
    let (glyph, name, suffix) = match props.state {
        ClientUpdateState::Idle => unreachable!(),
        ClientUpdateState::Updating => {
            let still = anim::is_paused();
            let mark = div()
                .debug_selector(|| "portal-status-bar-client-update-spinner".to_owned())
                .flex_none()
                .child(
                    div()
                        .when(still, |el| {
                            el.debug_selector(|| {
                                "portal-status-bar-client-update-spinner-still".to_owned()
                            })
                        })
                        .child(with_updating_spinner_scope(still, || {
                            spinner(VERSION_ICON_SIZE, fg)
                        })),
                );
            (mark, "Hermes Wings updating", UPDATING_LABEL)
        }
        ClientUpdateState::Ready => {
            let mark = div()
                .debug_selector(|| "portal-status-bar-client-update-ready".to_owned())
                .flex_none()
                .child(icon(Icon::CircleCheck, VERSION_ICON_SIZE, fg));
            (
                mark,
                strings::UPDATES_RESTART_TO_UPDATE,
                strings::UPDATES_RESTART_TO_UPDATE,
            )
        }
    };
    let handler = on_action.clone();
    let chip = status_chip(theme, fg)
        .id("portal-status-bar-client-version")
        .debug_selector(|| "portal-status-bar-client-version".to_owned())
        .cursor_pointer()
        .on_click(move |_, window, cx| {
            handler(ShellAction::OpenSettingsRoute(UPDATE_ROUTE), window, cx);
        })
        .child(glyph)
        .when_some(label, |el, text| el.child(text));
    let tip = match status_bar_items::non_empty_version(props.version) {
        Some(v) => format!(
            "Hermes Wings v{} — {suffix}",
            status_bar_items::short_version(v)
        ),
        None => format!("Hermes Wings — {suffix}"),
    };
    Some(reachable(chip, name, Some(tip), theme))
}

#[cfg(test)]
#[path = "status_version_tests.rs"]
mod tests;
