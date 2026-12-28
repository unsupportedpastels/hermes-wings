//! Phase 2 model-picker header (search + separate Filter & Provider dropdowns,
//! narrow `<= 360px` adaptation), Filter popover (`Favorites only`, sort, task
//! ranks), slug-aware Provider radio dropdown, and footer (follow-default,
//! spinning disabled Refresh, inline Add custom slug input, Edit visibility mode).

use std::collections::HashMap;
use wings_ui::scale::px;

use gpui::{
    Div, FocusHandle, InteractiveElement, IntoElement, MouseButton, ParentElement, SharedString,
    Stateful, StatefulInteractiveElement, Styled, div, prelude::FluentBuilder,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_protocol::core::model_label::picker_provider_display_name;
use wings_tokens::generated::{font_size, line_height_px, radius, spacing};
use wings_ui::Theme;
use wings_ui::icon::icon;
use wings_ui::menu::{menu_row_base, menu_separator};

use super::model_picker_p2::{ModelPickerSort, PickerAction};
use super::{
    PROVIDER_CARET_SIZE_PX, PROVIDER_CHECK_SIZE_PX, PROVIDER_LABEL_MAX_WIDTH_PX,
    PROVIDER_MENU_MAX_HEIGHT_PX, PickerInks, ProviderCount, ProviderRowSpec, active_provider_slug,
    active_search_focus, build_model_search_box, build_provider_option_row, focus_and_dispatch,
    stop_mouse_down,
};
use crate::menus::{
    FocusRing, MODEL_FILTER_BUTTON_MIN_WIDTH, MODEL_FILTER_CONTROL_HEIGHT, MODEL_FILTER_MAX_WIDTH,
};
use crate::model::model_picker_usage::compare_picker_providers;
use crate::model::{ActionHandler, ComposerAction, ComposerState};

const NARROW_PROVIDER_WIDTH_PX: f32 = 108.0;

/// Original-case `13/16` medium section heading used across the model picker.
pub(crate) fn picker_section_heading(label: impl Into<SharedString>, theme: &Theme) -> Div {
    div()
        .w_full()
        .px(px(10.0))
        .pt(px(4.0))
        .pb(px(2.0))
        .text_size(px(font_size::PORTAL_TYPE_COMPACT_SIZE))
        .line_height(px(line_height_px::PORTAL_BREADCRUMB_LINE))
        .font_weight(Theme::weight_medium())
        .text_color(theme.text_tertiary())
        .child(label.into())
}

/// Computes distinct provider counts honoring aligned canonical slugs and
/// Nous-first-then-name ordering when `state.model_picker.slug_grouped` is set.
pub(crate) fn slug_aware_provider_counts(state: &ComposerState) -> Vec<ProviderCount> {
    let mp = &state.model_picker;
    let searching = state.model_pool_is_searchable();
    let pool = state.model_pool();
    let active = active_provider_slug(state);
    let mut out: Vec<ProviderCount> = Vec::new();
    let mut index = HashMap::<String, usize>::new();
    for (idx, m) in pool.iter().enumerate() {
        let slug = mp.slug_at(idx, pool.len(), searching, m);
        if slug.is_empty() {
            continue;
        }
        let key = if mp.slug_grouped {
            slug.to_ascii_lowercase()
        } else {
            m.provider.trim().to_ascii_lowercase()
        };
        if let Some(&slot) = index.get(&key) {
            out[slot].count += 1;
        } else {
            let raw = if mp.slug_grouped {
                slug.to_owned()
            } else {
                m.provider.trim().to_owned()
            };
            let display = if m.provider.trim().is_empty() {
                picker_provider_display_name(slug).to_owned()
            } else {
                picker_provider_display_name(m.provider.trim()).to_owned()
            };
            index.insert(key, out.len());
            out.push(ProviderCount {
                raw,
                label: display,
                count: 1,
            });
        }
    }
    if let Some(sel) = active
        && !index.contains_key(&sel.to_ascii_lowercase())
    {
        out.push(ProviderCount {
            raw: sel.to_owned(),
            label: picker_provider_display_name(sel).to_owned(),
            count: 0,
        });
    }
    if mp.slug_grouped {
        out.sort_by(|a, b| compare_picker_providers(&a.raw, &a.label, &b.raw, &b.label));
    }
    out
}

fn trigger_colors(
    active: bool,
    open: bool,
    theme: &Theme,
) -> (gpui::Hsla, gpui::Hsla, gpui::Hsla, gpui::Hsla, gpui::Hsla) {
    let inks = PickerInks::from_theme(theme);
    if active {
        (
            theme.control_toggled(),
            theme.text_brand().opacity(0.5),
            theme.text_brand(),
            theme.brand().opacity(0.24),
            theme.brand().opacity(0.32),
        )
    } else if open {
        (inks.i10, inks.i10, inks.i90, inks.i14, inks.i14)
    } else {
        (theme.transparent(), inks.i10, inks.i90, inks.i4, inks.i8)
    }
}

// Direct `lucide-react` `ListFilter` glyph (`model-picker/filter-controls.tsx:4,329`).
fn list_filter_icon(fg: gpui::Hsla) -> gpui::Svg {
    icon(Icon::ListFilter, spacing::PORTAL_ICON_SIZE, fg)
}

fn build_task_filter_button(
    state: &ComposerState,
    narrow: bool,
    model_focus: Option<&FocusHandle>,
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    let p2 = &state.model_picker.p2;
    let active = p2.favorites_only || p2.sort != ModelPickerSort::Alphabetical;
    let open = state.model_filter_open;
    let (bg, border, fg, hover_bg, active_bg) = trigger_colors(active, open, theme);
    let mut b = div()
        .id("composer-model-filter-trigger")
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .h(px(MODEL_FILTER_CONTROL_HEIGHT))
        .rounded(px(radius::PORTAL_RADIUS_FLOATING))
        .bg(bg)
        .border_1()
        .border_color(border)
        .text_size(px(font_size::PORTAL_TYPE_BODY_SIZE))
        .line_height(px(line_height_px::PORTAL_SIDEBAR_ROW_LINE))
        .font_weight(Theme::weight_semibold())
        .text_color(fg)
        .whitespace_nowrap()
        .debug_selector(|| "composer-model-filter-trigger".to_owned())
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .active(move |s| s.bg(active_bg))
        .on_mouse_down(MouseButton::Left, stop_mouse_down)
        .on_click(focus_and_dispatch(
            handler,
            model_focus,
            ComposerAction::ToggleModelFilter,
            true,
        ))
        .child(list_filter_icon(fg));
    if narrow {
        b = b.w(px(MODEL_FILTER_CONTROL_HEIGHT));
    } else {
        // Center the painted glyph and label one pixel farther right without
        // changing the 20px total inset, inter-control gap, or compact target.
        b = b
            .gap(px(6.0))
            .pl(px(11.0))
            .pr(px(9.0))
            .min_w(px(MODEL_FILTER_BUTTON_MIN_WIDTH))
            .child(strings::MESSAGING_FILTER);
    }
    b
}

fn build_provider_dropdown_button(
    state: &ComposerState,
    providers: &[ProviderCount],
    narrow: bool,
    model_focus: Option<&FocusHandle>,
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    let active = active_provider_slug(state);
    let open = state.model_picker.p2.provider_menu_open;
    let (bg, border, fg, hover_bg, active_bg) = trigger_colors(active.is_some(), open, theme);
    let label: SharedString = match active {
        Some(slug) => providers
            .iter()
            .find(|p| p.raw.eq_ignore_ascii_case(slug))
            .map(|p| SharedString::from(p.label.clone()))
            .unwrap_or_else(|| SharedString::from(picker_provider_display_name(slug).to_owned())),
        None if narrow => SharedString::new_static("Providers"),
        None => SharedString::new_static("All providers"),
    };
    let caret = if open {
        Icon::ChevronUp
    } else {
        Icon::ChevronDown
    };
    let mut b = div()
        .id("composer-model-provider-trigger")
        .flex_none()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(4.0))
        .h(px(MODEL_FILTER_CONTROL_HEIGHT))
        .px(px(10.0))
        .rounded(px(radius::PORTAL_RADIUS_FLOATING))
        .bg(bg)
        .border_1()
        .border_color(border)
        .text_size(px(font_size::PORTAL_TYPE_BODY_SIZE))
        .line_height(px(line_height_px::PORTAL_SIDEBAR_ROW_LINE))
        .font_weight(Theme::weight_semibold())
        .text_color(fg)
        .whitespace_nowrap()
        .debug_selector(|| "composer-model-provider-trigger".to_owned())
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .active(move |s| s.bg(active_bg))
        .on_mouse_down(MouseButton::Left, stop_mouse_down)
        .on_click(focus_and_dispatch(
            handler,
            model_focus,
            ComposerAction::Picker(PickerAction::ToggleProviderMenu),
            true,
        ));
    if narrow {
        b = b.w(px(NARROW_PROVIDER_WIDTH_PX));
    }
    b.child(
        div()
            .min_w_0()
            .max_w(px(PROVIDER_LABEL_MAX_WIDTH_PX))
            .truncate()
            .child(label),
    )
    .child(icon(caret, PROVIDER_CARET_SIZE_PX, fg))
}

/// Builds the Phase 2 picker header: Search + Filter trigger + separate Provider
/// radio dropdown trigger (when > 1 provider or a provider filter is active).
pub(crate) fn build_picker_header(
    state: &ComposerState,
    model_focus: Option<&FocusHandle>,
    bounds_sink: Option<&crate::menus::TriggerBounds>,
    narrow: bool,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let providers = slug_aware_provider_counts(state);
    let show_providers = providers.len() > 1 || active_provider_slug(state).is_some();
    let placeholder = if state.model_picker.p2.custom_entry_open {
        strings::MODEL_PICKER_CUSTOM_MODEL_PLACEHOLDER
    } else {
        strings::SHELL_MODEL_MENU_SEARCH
    };
    let input = bounds_sink.map(|sink| {
        crate::model_search::build_model_search_slot(
            sink,
            state.model_filter.clone(),
            placeholder,
            state.model_filter_open || state.model_picker.p2.provider_menu_open,
            handler,
        )
    });
    let sb = build_model_search_box(state, model_focus, input, theme, handler);
    let filter_btn = build_task_filter_button(state, narrow, model_focus, theme, handler);
    let mut bar = div()
        .flex_none()
        .flex()
        .items_center()
        .gap(px(8.0))
        .w_full()
        .max_w(px(MODEL_FILTER_MAX_WIDTH))
        .p(px(8.0))
        .bg(theme.floating())
        .occlude()
        .debug_selector(move || {
            if narrow {
                "composer-model-filter-bar composer-model-filter-bar-narrow".to_owned()
            } else {
                "composer-model-filter-bar".to_owned()
            }
        });
    bar = match active_search_focus(state, model_focus)
        .filter(|_| !state.model_picker.p2.provider_menu_open)
    {
        Some(fh) => bar.child(FocusRing(sb.into_any_element(), fh, theme.focus_ring())),
        None => bar.child(sb),
    };
    bar = bar.child(filter_btn);
    if show_providers {
        bar = bar.child(build_provider_dropdown_button(
            state,
            &providers,
            narrow,
            model_focus,
            theme,
            handler,
        ));
    }
    bar
}

struct ChoiceRowSpec {
    id: &'static str,
    label: &'static str,
    checked: bool,
    checkbox: bool,
    action: ComposerAction,
}

fn build_choice_row(
    spec: ChoiceRowSpec,
    model_focus: Option<&FocusHandle>,
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    let ChoiceRowSpec {
        id,
        label,
        checked,
        checkbox,
        action,
    } = spec;
    let inks = PickerInks::from_theme(theme);
    let hover_bg = if checked { inks.i14 } else { inks.i4 };
    let glyph = if checkbox {
        if checked {
            Icon::CheckboxOn
        } else {
            Icon::Square
        }
    } else {
        Icon::Check
    };
    let fg = if checked && checkbox {
        theme.text_brand()
    } else {
        theme.text_primary()
    };
    let mut row = menu_row_base(theme)
        .id(id)
        .debug_selector(move || id.to_owned())
        .text_color(inks.i90)
        .font_weight(if checked {
            Theme::weight_semibold()
        } else {
            Theme::weight_medium()
        })
        .when(checked && !checkbox, |el| el.bg(inks.i10))
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .on_mouse_down(MouseButton::Left, stop_mouse_down)
        .on_click(focus_and_dispatch(handler, model_focus, action, true));
    if checkbox {
        row = row
            .child(icon(glyph, PROVIDER_CHECK_SIZE_PX, fg))
            .child(div().min_w_0().flex_1().truncate().child(label));
    } else {
        row = row
            .child(div().min_w_0().flex_1().truncate().child(label))
            .child(
                div()
                    .flex_none()
                    .w(px(PROVIDER_CHECK_SIZE_PX))
                    .flex()
                    .items_center()
                    .justify_center()
                    .when(checked, |el| {
                        el.child(icon(Icon::Check, PROVIDER_CHECK_SIZE_PX, fg))
                    }),
            );
    }
    row
}

/// Builds the Filter popover (`Show -> Favorites only`, `Sort by`, `Best for`).
pub(crate) fn build_filter_popover(
    state: &ComposerState,
    model_focus: Option<&FocusHandle>,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let p2 = &state.model_picker.p2;
    let inks = PickerInks::from_theme(theme);
    let hover_fg = theme.text_primary();
    let choice = |id, label, checked, checkbox, action| {
        build_choice_row(
            ChoiceRowSpec {
                id,
                label,
                checked,
                checkbox,
                action,
            },
            model_focus,
            theme,
            handler,
        )
    };
    let best_for_hdr = div()
        .flex()
        .items_center()
        .justify_between()
        .px(px(10.0))
        .pt(px(4.0))
        .pb(px(2.0))
        .child(
            div()
                .text_size(px(font_size::PORTAL_TYPE_COMPACT_SIZE))
                .line_height(px(line_height_px::PORTAL_BREADCRUMB_LINE))
                .font_weight(Theme::weight_medium())
                .text_color(theme.text_tertiary())
                .child("Best for"),
        )
        .child(
            div()
                .id("composer-model-benchmark-help")
                .flex_none()
                .cursor_pointer()
                .text_color(theme.text_tertiary())
                .hover(move |s| s.text_color(hover_fg))
                .on_mouse_down(MouseButton::Left, stop_mouse_down)
                .on_click(focus_and_dispatch(
                    handler,
                    model_focus,
                    ComposerAction::Picker(PickerAction::ToggleBenchmarkHelp),
                    true,
                ))
                .child(icon(Icon::CircleQuestion, 13.0, theme.text_tertiary())),
        );
    div()
        .flex_none()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .mx(px(8.0))
        .mb(px(6.0))
        .p(px(6.0))
        .rounded(px(radius::PORTAL_RADIUS_FLOATING))
        .bg(inks.i4)
        .border_1()
        .border_color(inks.i10)
        .debug_selector(|| "composer-model-filter-menu".to_owned())
        .on_mouse_down(MouseButton::Left, stop_mouse_down)
        .child(picker_section_heading("Show", theme))
        .child(choice(
            "composer-model-filter-favorites",
            "Favorites only",
            p2.favorites_only,
            true,
            ComposerAction::Picker(PickerAction::ToggleFavoritesOnly),
        ))
        .child(menu_separator(theme))
        .child(picker_section_heading("Sort by", theme))
        .child(choice(
            "composer-model-sort-recent",
            "Most recently used",
            p2.sort == ModelPickerSort::Recent,
            false,
            ComposerAction::Picker(PickerAction::SetSort(ModelPickerSort::Recent)),
        ))
        .child(choice(
            "composer-model-sort-alpha",
            "Alphabetical order",
            p2.sort == ModelPickerSort::Alphabetical,
            false,
            ComposerAction::Picker(PickerAction::SetSort(ModelPickerSort::Alphabetical)),
        ))
        .child(menu_separator(theme))
        .child(best_for_hdr)
        .when(p2.benchmark_help_open, |el| {
            el.child(
                div()
                    .px(px(10.0))
                    .pb(px(4.0))
                    .text_size(px(font_size::PORTAL_TYPE_MICRO_SIZE))
                    .line_height(px(line_height_px::PORTAL_BREADCRUMB_LINE))
                    .text_color(theme.text_tertiary())
                    .child("Sorted by benchmark scores. Results may vary by task."),
            )
        })
        .child(choice(
            "composer-model-sort-coding",
            "Coding tasks",
            p2.sort == ModelPickerSort::Coding,
            false,
            ComposerAction::Picker(PickerAction::SetSort(ModelPickerSort::Coding)),
        ))
        .child(choice(
            "composer-model-sort-everyday",
            "Everyday tasks",
            p2.sort == ModelPickerSort::Everyday,
            false,
            ComposerAction::Picker(PickerAction::SetSort(ModelPickerSort::Everyday)),
        ))
}

/// Builds the separate slug-aware Provider radio dropdown popover.
pub(crate) fn build_provider_radio_popover(
    state: &ComposerState,
    model_focus: Option<&FocusHandle>,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let active = active_provider_slug(state);
    let providers = slug_aware_provider_counts(state);
    let total = state.model_pool().len();
    let inks = PickerInks::from_theme(theme);
    let row = |id: gpui::ElementId, spec| {
        build_provider_option_row(id, spec, model_focus, theme, handler)
    };
    let mut rows = div().flex().flex_col().gap(px(2.0)).w_full().child(row(
        "composer-model-provider-all".into(),
        ProviderRowSpec {
            label: "All providers".to_owned(),
            count: total,
            selected: active.is_none(),
            target: None,
        },
    ));
    for (idx, p) in providers.into_iter().enumerate() {
        let selected = active.is_some_and(|a| a.eq_ignore_ascii_case(&p.raw));
        rows = rows.child(row(
            ("composer-model-provider", idx).into(),
            ProviderRowSpec {
                label: p.label,
                count: p.count,
                selected,
                target: Some(p.raw),
            },
        ));
    }
    div()
        .flex_none()
        .flex()
        .flex_col()
        .gap(px(4.0))
        .mx(px(8.0))
        .mb(px(6.0))
        .p(px(6.0))
        .rounded(px(radius::PORTAL_RADIUS_FLOATING))
        .bg(inks.i4)
        .border_1()
        .border_color(inks.i10)
        .debug_selector(|| "composer-model-provider-menu".to_owned())
        .on_mouse_down(MouseButton::Left, stop_mouse_down)
        .child(picker_section_heading("Provider", theme))
        .child(
            div()
                .id("composer-model-provider-scroll")
                .w_full()
                .max_h(px(PROVIDER_MENU_MAX_HEIGHT_PX))
                .overflow_y_scroll()
                .child(rows),
        )
}

#[cfg(test)]
pub(crate) fn build_provider_filter_popover(
    state: &ComposerState,
    model_focus: Option<&FocusHandle>,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let active_provider = active_provider_slug(state);
    let pool = state.model_pool();
    let providers = super::distinct_provider_counts(pool, active_provider);
    let inks = PickerInks::from_theme(theme);
    let row = |id: gpui::ElementId, spec| {
        build_provider_option_row(id, spec, model_focus, theme, handler)
    };
    let mut rows = div().flex().flex_col().gap(px(2.0)).w_full().child(row(
        "composer-model-provider-all".into(),
        ProviderRowSpec {
            label: "All providers".to_owned(),
            count: pool.len(),
            selected: active_provider.is_none(),
            target: None,
        },
    ));
    for (idx, p) in providers.into_iter().enumerate() {
        let selected = active_provider.is_some_and(|a| a.eq_ignore_ascii_case(&p.raw));
        rows = rows.child(row(
            ("composer-model-provider", idx).into(),
            ProviderRowSpec {
                label: p.label,
                count: p.count,
                selected,
                target: Some(p.raw),
            },
        ));
    }
    div()
        .flex_none()
        .flex()
        .flex_col()
        .gap(px(4.0))
        .mx(px(8.0))
        .mb(px(6.0))
        .p(px(6.0))
        .rounded(px(radius::PORTAL_RADIUS_FLOATING))
        .bg(inks.i4)
        .border_1()
        .border_color(inks.i10)
        .debug_selector(|| "composer-model-provider-menu".to_owned())
        .on_mouse_down(MouseButton::Left, stop_mouse_down)
        .child(picker_section_heading(
            strings::SETTINGS_MODEL_SUBAGENTS_ROUTING_PROVIDER_PLACEHOLDER,
            theme,
        ))
        .child(
            div()
                .id("composer-model-provider-scroll")
                .w_full()
                .max_h(px(PROVIDER_MENU_MAX_HEIGHT_PX))
                .overflow_y_scroll()
                .child(rows),
        )
}

#[path = "model_picker_footer.rs"]
mod footer;
pub(crate) use footer::{
    build_custom_target_row, build_expired_provider_row, build_picker_footer,
    build_provider_notice_line,
};
