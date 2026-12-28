//! Local models in the model picker: the offer to set one up, the ones on their way, and how far
//! one is with loading (`local-setup-menu-row.tsx`, `model-catalog-menu.tsx`).

use std::collections::BTreeMap;
use wings_ui::scale::px;

use gpui::{
    Div, InteractiveElement, MouseButton, ParentElement, SharedString, Stateful,
    StatefulInteractiveElement, Styled, div, relative,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
pub use wings_protocol::core::local_models::{LOCAL_PROVIDER, LocalDownload};
use wings_tokens::generated::{font_size, line_height_px, spacing};
use wings_ui::Theme;
use wings_ui::icon::icon;
use wings_ui::menu::menu_row_base;
use wings_ui::tooltip::{TipKind, TooltipTimingExt as _, tooltip_view};

use crate::menus::model_picker::model_picker_p2::PickerAction;
use crate::model::{ActionHandler, ComposerAction, ComposerState, on_click_action};

/// Height of the offer above the search, which the list below has to leave free.
pub(crate) const OFFER_H_PX: f32 = 54.0;
const BAR_W_PX: f32 = 56.0;
const BAR_H_PX: f32 = 4.0;

/// What the picker knows about models on the gateway's machine.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LocalModels {
    /// Percent by model id, for models being loaded into memory.
    pub loading: BTreeMap<String, u8>,
    pub downloads: Vec<LocalDownload>,
    /// The sentence under "Run locally", while this machine has no local model but could run one.
    pub offer: Option<String>,
}

/// The downloads the current search and provider filter leave.
pub(crate) fn shown_downloads(state: &ComposerState) -> Vec<&LocalDownload> {
    let only = state.model_provider_filter.as_deref().map(str::trim);
    let local = |p: &str| {
        p.eq_ignore_ascii_case(LOCAL_PROVIDER)
            || p.eq_ignore_ascii_case(strings::MODEL_PICKER_LOCAL_DOWNLOADS_HEADING)
    };
    let p2 = &state.model_picker.p2;
    if only.is_some_and(|p| !p.is_empty() && !local(p)) || p2.edit_mode || p2.custom_entry_open {
        return Vec::new();
    }
    let query = state.model_filter.trim().to_lowercase();
    let downloads = p2.local.downloads.iter();
    downloads
        .filter(|d| query.is_empty() || d.name.to_lowercase().contains(&query))
        .collect()
}

/// A thin bar with its percent, and what is going on as its tooltip.
pub(crate) fn progress(
    id: SharedString,
    percent: Option<u8>,
    paused: bool,
    what: &'static str,
    theme: &Theme,
) -> Stateful<Div> {
    let fill = if paused {
        theme.text_tertiary()
    } else {
        theme.primary()
    };
    let label = match percent {
        _ if paused => strings::SETTINGS_LOCAL_MODELS_DOWNLOAD_PAUSED_LABEL.to_owned(),
        Some(percent) => format!("{percent}%"),
        None => what.to_owned(),
    };
    let done = f32::from(percent.unwrap_or(0).max(2)) / 100.0;
    let tip = *theme;
    div()
        .id(id)
        .flex_none()
        .ml_auto()
        .flex()
        .items_center()
        .gap(px(6.0))
        .timed_tooltip(TipKind::Default, move |_, cx| tooltip_view(what, tip, cx))
        .child(
            div()
                .w(px(BAR_W_PX))
                .h(px(BAR_H_PX))
                .overflow_hidden()
                .rounded_full()
                .bg(theme.badge_neutral_fill())
                .child(div().h_full().rounded_full().w(relative(done)).bg(fill)),
        )
        .child(
            div()
                .text_size(px(font_size::PORTAL_TYPE_MICRO_SIZE))
                .text_color(theme.text_tertiary())
                .whitespace_nowrap()
                .child(label),
        )
}

/// A model on its way: listed, so the user knows it is coming, but not to be picked yet.
pub(crate) fn download_row(download: &LocalDownload, row_h: f32, theme: &Theme) -> Div {
    let (what, id) = (
        strings::MODEL_PICKER_DOWNLOADING,
        SharedString::from(format!("composer-local-{}", download.id)),
    );
    menu_row_base(theme)
        .min_h(px(row_h))
        .opacity(0.6)
        .debug_selector(|| "composer-local-download".to_owned())
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .child(download.name.clone()),
        )
        .child(progress(id, download.percent, download.paused, what, theme))
}

/// "Run locally", above the search.
pub(crate) fn offer_row(
    state: &ComposerState,
    theme: &Theme,
    handler: &ActionHandler,
) -> Option<Div> {
    let offer = state.model_picker.p2.local.offer.clone()?;
    let hover = theme.floating_hover();
    let open = PickerAction::ReconnectProvider(LOCAL_PROVIDER.to_owned());
    let line = |text: SharedString| {
        div()
            .truncate()
            .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
            .line_height(px(line_height_px::PORTAL_BREADCRUMB_LINE))
            .child(text)
    };
    let row = menu_row_base(theme)
        .id("composer-local-setup")
        .debug_selector(|| "composer-local-setup".to_owned())
        .h(px(OFFER_H_PX - 1.0))
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(on_click_action(handler, ComposerAction::Picker(open)))
        .child(icon(
            Icon::Cpu,
            spacing::PORTAL_ICON_SIZE,
            theme.text_brand(),
        ))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(
                    line(strings::SHELL_MODEL_MENU_LOCAL_SETUP_TITLE.into())
                        .font_weight(Theme::weight_medium())
                        .text_color(theme.text_primary()),
                )
                .child(line(offer.into()).text_color(theme.text_tertiary())),
        )
        .child(
            div()
                .flex_none()
                .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
                .text_color(theme.text_brand())
                .child(strings::SHELL_MODEL_MENU_LOCAL_SETUP_ACTION),
        );
    Some(
        div()
            .flex_none()
            .w_full()
            .border_b_1()
            .border_color(theme.border_hairline())
            .child(row),
    )
}

#[cfg(test)]
#[path = "local_models_tests.rs"]
mod tests;
