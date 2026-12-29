//! Row-level capability-gated effort/speed/context submenu for the model picker.
//!
//! Rendered via `z_order::deferred_layer(..., z_order::POPOVER)` (through
//! `wings_ui::menu::deferred_attached_menu` or `deferred_layer` directly) with
//! zero `.absolute()` positioning. Never hardcodes `MAX` or `Persistent`.

use std::f32::consts::TAU;
use std::time::Duration;

use crate::model::ModelOption;
use gpui::{
    Anchor, Bounds, Deferred, Div, InteractiveElement, IntoElement, MouseButton, ParentElement,
    Pixels, Stateful, StatefulInteractiveElement, Styled, div, point, prelude::FluentBuilder,
};
use gpui::{Animation, AnimationExt, FocusHandle};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_tokens::generated::{colors, radius};
use wings_tokens::generated::{font_size, line_height_px};
use wings_ui::Theme;
use wings_ui::icon::icon;
use wings_ui::menu::menu_heading;
use wings_ui::menu::{
    deferred_attached_menu, menu_row_base, menu_separator, menu_surface, menu_toggle_row,
};
use wings_ui::scale::{design, px};
use wings_ui::z_order;

use crate::menus::model_picker::model_picker_header::picker_section_heading;
use crate::menus::model_picker::model_picker_p2::{PickerAction, RowEditCaps, RowPresetPatch};
use crate::menus::model_picker::stop_mouse_down;
use crate::model::{
    ActionHandler, ComposerAction, ComposerState, EffortLevel, EffortOption, on_click_action,
};

const SUBMENU_WIDTH_PX: f32 = 208.0;
const SUBMENU_OFFSET_X_PX: f32 = 4.0;
const CHECK_SIZE_PX: f32 = 14.0;

/// Resolves the live/saved checked effort choice for a submenu row.
pub(crate) fn checked_effort_for_row(
    state: &ComposerState,
    caps: &RowEditCaps,
    active: bool,
    choices: &[EffortLevel],
) -> Option<EffortLevel> {
    let raw = if active {
        if let Some(lvl) = state.selected_effort
            && choices.contains(&lvl)
        {
            return Some(lvl);
        }
        state
            .model_picker
            .p2
            .active_effort_requested
            .as_deref()
            .or(state.model_picker.p2.active_effort_wire.as_deref())
            .or(Some(state.effort_label.as_str()))
    } else {
        caps.saved_effort.as_deref().or_else(|| {
            let def = state.model_picker.p2.default_effort.trim();
            (!def.is_empty()).then_some(def)
        })
    };
    raw.and_then(EffortLevel::from_wire)
        .filter(|lvl| choices.contains(lvl))
}

fn build_effort_radio_row(
    idx: usize,
    level: EffortLevel,
    label: String,
    checked: bool,
    action: ComposerAction,
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    let ink_90 = theme.token_color("portal-raw-ink-90", colors::PORTAL_RAW_INK_90);
    let hover_bg = theme.floating_hover();
    menu_row_base(theme)
        .id(("composer-model-sub-effort", level as usize))
        .debug_selector(move || format!("composer-model-sub-effort-{idx}"))
        .text_color(ink_90)
        .font_weight(if checked {
            Theme::weight_semibold()
        } else {
            Theme::weight_medium()
        })
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .on_mouse_down(MouseButton::Left, stop_mouse_down)
        .on_click(on_click_action(handler, action))
        .child(div().min_w_0().flex_1().truncate().child(label))
        .child(
            div()
                .flex_none()
                .w(px(CHECK_SIZE_PX))
                .flex()
                .items_center()
                .justify_center()
                .when(checked, |el| {
                    el.child(icon(Icon::Check, CHECK_SIZE_PX, theme.text_primary()))
                }),
        )
}

/// Builds the surface `Div` for one model family row's capability-gated submenu.
pub(crate) fn build_row_submenu_surface(
    state: &ComposerState,
    target: (&str, &str),
    active: bool,
    sink: Option<&crate::menus::TriggerBounds>,
    caps: &RowEditCaps,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let p2 = &state.model_picker.p2;
    let (provider, model_id) = target;
    let options = sink.map(|s| s.model_search().options()).unwrap_or_default();
    let guarded = options.guarded(handler);
    let mut actions = Vec::new();
    let choices = caps.declared_effort_choices();
    let checked = checked_effort_for_row(state, caps, active, &choices);
    let has_opt = |opt| state.options.contains(&opt);
    let tier = if active {
        p2.active_service_tier.as_deref()
    } else {
        caps.saved_service_tier.as_deref()
    };
    let thinking_on = if active {
        has_opt(EffortOption::Thinking(true)) || checked.is_some()
    } else {
        caps.saved_effort.as_deref() != Some("none")
    };
    let fast_on = if active {
        has_opt(EffortOption::Fast(true))
            || tier == Some("priority")
            || caps.fast_variant_id.as_deref() == Some(state.model_id.as_str())
    } else {
        tier == Some("priority")
    };
    let ultrafast_on = if active {
        has_opt(EffortOption::Ultrafast(true)) || tier == Some("ultrafast")
    } else {
        tier == Some("ultrafast")
    };
    let daybreak_on = p2.daybreak_enabled || has_opt(EffortOption::Daybreak(true));
    let ctx_on = active
        && (has_opt(EffortOption::ExtendedContext(true))
            || caps.context_variant_id.as_deref() == Some(state.model_id.as_str()));

    let mk_patch = |patch: RowPresetPatch| {
        ComposerAction::Picker(PickerAction::SetRowPreset {
            provider: provider.to_owned(),
            id: model_id.to_owned(),
            active,
            patch,
        })
    };

    let mut toggles: Vec<Stateful<Div>> = Vec::new();
    let mut push_toggle = |id: &'static str, label: &'static str, on: bool, act: ComposerAction| {
        actions.push((id, act.clone()));
        let row = menu_toggle_row(id, label, None, on, theme)
            .debug_selector(move || id.to_owned())
            .on_mouse_down(MouseButton::Left, stop_mouse_down)
            .on_click(on_click_action(&guarded, act));
        toggles.push(row);
    };

    if caps.reasoning && caps.can_disable_reasoning {
        push_toggle(
            "composer-model-sub-thinking",
            strings::SHELL_MODEL_OPTIONS_THINKING,
            thinking_on,
            mk_patch(RowPresetPatch {
                thinking: Some(!thinking_on),
                effort: Some(if thinking_on {
                    Some("none".to_owned())
                } else {
                    Some("medium".to_owned())
                }),
                ..RowPresetPatch::default()
            }),
        );
    }
    if caps.fast_param || caps.fast_variant_id.is_some() {
        let next = !fast_on;
        push_toggle(
            "composer-model-sub-fast",
            strings::SHELL_MODEL_OPTIONS_FAST,
            fast_on,
            mk_patch(RowPresetPatch {
                service_tier: Some(if next {
                    Some("priority".to_owned())
                } else {
                    Some("normal".to_owned())
                }),
                fast_variant: caps.fast_variant_id.as_ref().map(|_| next),
                ..RowPresetPatch::default()
            }),
        );
    }
    if caps.ultrafast {
        let next = !ultrafast_on;
        push_toggle(
            "composer-model-sub-ultrafast",
            strings::SHELL_MODEL_OPTIONS_ULTRAFAST,
            ultrafast_on,
            mk_patch(RowPresetPatch {
                service_tier: Some(if next {
                    Some("ultrafast".to_owned())
                } else {
                    Some("normal".to_owned())
                }),
                ..RowPresetPatch::default()
            }),
        );
    }
    if caps.daybreak {
        push_toggle(
            "composer-model-sub-daybreak",
            strings::SHELL_MODEL_OPTIONS_DAYBREAK,
            daybreak_on,
            mk_patch(RowPresetPatch {
                daybreak: Some(!daybreak_on),
                ..RowPresetPatch::default()
            }),
        );
    }
    if caps.context_variant_id.is_some() {
        push_toggle(
            "composer-model-sub-context",
            "Extended context",
            ctx_on,
            mk_patch(RowPresetPatch {
                extended_context: Some(!ctx_on),
                ..RowPresetPatch::default()
            }),
        );
    }

    let mut surface = menu_surface(theme)
        .w(px(SUBMENU_WIDTH_PX))
        .p(px(4.0))
        .rounded(px(radius::PORTAL_RADIUS_FLOATING))
        .border_1()
        .border_color(theme.border_floating_menu())
        .debug_selector(|| "composer-model-row-submenu".to_owned())
        .on_mouse_down(MouseButton::Left, stop_mouse_down);

    if toggles.is_empty() && choices.is_empty() {
        surface = surface.p_0().child(
            div()
                .px(px(10.))
                .py(px(12.))
                .debug_selector(|| "composer-model-no-options".to_owned())
                .text_size(px(font_size::PORTAL_TYPE_COMPACT_SIZE))
                .line_height(px(16.))
                .text_color(theme.text_tertiary())
                .child(strings::SHELL_MODEL_OPTIONS_NO_OPTIONS),
        );
    } else {
        surface = surface.child(picker_section_heading(
            strings::SHELL_MODEL_OPTIONS_OPTIONS,
            theme,
        ));
        for (idx, row) in toggles.into_iter().enumerate() {
            surface = surface.child(options.decorate(row, actions[idx].0, theme));
        }
    }
    if !choices.is_empty() {
        surface = surface.child(menu_separator(theme));
        surface = surface.child(picker_section_heading(
            strings::SHELL_MODEL_OPTIONS_EFFORT,
            theme,
        ));
        let wire = if active {
            p2.active_effort_wire.as_deref().filter(|w| !w.is_empty())
        } else {
            None
        };
        for (idx, level) in choices.iter().copied().enumerate() {
            let is_checked = checked == Some(level);
            let label = if is_checked
                && let Some(w) = wire
                && !w.eq_ignore_ascii_case(level.wire_name())
            {
                let w_lbl: &str = EffortLevel::from_wire(w).map_or(w, |l| l.label());
                format!("{} (sends {w_lbl})", level.label())
            } else {
                level.label().to_owned()
            };
            let act = mk_patch(RowPresetPatch {
                effort: Some(Some(level.wire_name().to_owned())),
                ..RowPresetPatch::default()
            });
            let row =
                build_effort_radio_row(idx, level, label, is_checked, act.clone(), theme, &guarded);
            surface = surface.child(options.decorate(row, level.wire_name(), theme));
            actions.push((level.wire_name(), act));
        }
    }
    options.bind(
        surface,
        actions,
        sink.and_then(crate::menus::TriggerBounds::model_focus),
        handler,
    )
}

/// Returns `true` when `(provider, model_id)` (or one of its collapsed siblings) matches
/// the currently selected provider-qualified model.
pub(crate) fn is_submenu_row_active(
    state: &ComposerState,
    provider: &str,
    model_id: &str,
    caps: &RowEditCaps,
) -> bool {
    let target_prov = provider.trim();
    if target_prov.is_empty() || model_id.is_empty() {
        return false;
    }
    let matches_family = |id: &str| {
        !id.is_empty()
            && (id == model_id
                || caps.fast_variant_id.as_deref() == Some(id)
                || caps.context_variant_id.as_deref() == Some(id))
    };
    let mp = &state.model_picker;
    let pools = [
        (&state.available_models, false),
        (&state.searchable_models, true),
    ];
    if state.has_explicit_model_selection() {
        return pools.into_iter().any(|(models, searchable)| {
            models.iter().enumerate().any(|(idx, m)| {
                if !m.is_selected {
                    return false;
                }
                let slug = mp.slug_at(idx, models.len(), searchable, m);
                slug.eq_ignore_ascii_case(target_prov)
                    && (matches_family(&m.id)
                        || mp
                            .meta_for(slug, &m.id)
                            .and_then(|rm| rm.active_variant_id.as_deref())
                            .is_some_and(matches_family))
            })
        });
    }
    let has_explicit_slugs = |models: &[ModelOption], slugs: &[String]| {
        slugs.len() == models.len() && slugs.iter().any(|s| !s.trim().is_empty())
    };
    let provider_keyed = mp.slug_grouped
        || !mp.p2.expired_providers.is_empty()
        || has_explicit_slugs(&state.available_models, &mp.available_slugs)
        || has_explicit_slugs(&state.searchable_models, &mp.searchable_slugs);
    if provider_keyed || state.model_id.is_empty() || !matches_family(&state.model_id) {
        return false;
    }
    if state.available_models.is_empty() && state.searchable_models.is_empty() {
        return true;
    }
    let mut matched = false;
    for (models, searchable) in pools {
        for (idx, m) in models.iter().enumerate() {
            if !matches_family(&m.id) {
                continue;
            }
            let slug = mp.slug_at(idx, models.len(), searchable, m);
            if slug.eq_ignore_ascii_case(target_prov) {
                matched = true;
            } else if !slug.is_empty() {
                return false;
            }
        }
    }
    matched
}

/// Renders the open row-level submenu inside `z_order::deferred_layer(..., POPOVER)`.
pub(crate) fn render_row_submenu(
    state: &ComposerState,
    key: &str,
    caps: &RowEditCaps,
    row_bounds: Option<Bounds<Pixels>>,
    bounds_sink: Option<&crate::menus::TriggerBounds>,
    theme: &Theme,
    handler: &ActionHandler,
) -> Option<Deferred> {
    let (provider, model_id) = key.split_once("::")?;
    let active = is_submenu_row_active(state, provider, model_id, caps);
    let options = bounds_sink
        .map(|s| s.model_search().options())
        .unwrap_or_default();
    let surface = build_row_submenu_surface(
        state,
        (provider, model_id),
        active,
        bounds_sink,
        caps,
        theme,
        handler,
    )
    .id(format!("model-sub:{}:{active}:{key}", options.scope()));
    let content = match bounds_sink.cloned() {
        Some(sink) => {
            let sub_key = key.to_owned();
            div()
                .on_children_prepainted(move |children, _, _| {
                    if let Some(&b) = children.first() {
                        sink.record_model_sub_surface_bounds(&sub_key, b);
                    }
                })
                .child(surface)
                .into_any_element()
        }
        None => surface.into_any_element(),
    };
    Some(match row_bounds {
        Some(bounds) => deferred_attached_menu(
            bounds,
            Anchor::TopRight,
            Anchor::TopLeft,
            Some(point(px(SUBMENU_OFFSET_X_PX), px(0.0))),
            content,
            z_order::POPOVER,
        ),
        None => z_order::deferred_layer(content, z_order::POPOVER),
    })
}

/// Builds Desktop's 4 pulsing skeleton rows shown while the initial `model.options` catalog load
/// is pending with no cached catalog (`model-catalog-menu.tsx:794-806`, `skeleton.tsx:4`).
pub(crate) fn build_model_loading_state(theme: &Theme) -> Div {
    let fill = theme.skeleton();
    let paused = wings_ui::anim::is_paused();
    let mut group = div()
        .flex_none()
        .flex()
        .flex_col()
        .w_full()
        .py(px(4.0))
        .debug_selector(|| "composer-model-loading".to_owned());
    for i in 0..4usize {
        let bar = div()
            .w_full()
            .h(px(16.0))
            .rounded(px(6.0))
            .bg(fill)
            .debug_selector(move || format!("composer-model-skeleton-{i}"));
        let row = div()
            .flex_none()
            .w_full()
            .px(px(10.0))
            .py(px(4.0))
            .child(if paused {
                bar.into_any_element()
            } else {
                bar.with_animation(
                    ("composer-model-skeleton", i),
                    Animation::new(Duration::from_millis(2000))
                        .repeat_synced()
                        .with_max_fps(24.0),
                    |el, delta| {
                        let t = if delta.is_finite() {
                            0.5 - 0.5 * (delta.rem_euclid(1.0) * TAU).cos()
                        } else {
                            0.0
                        };
                        el.opacity(1.0 - 0.5 * t)
                    },
                )
                .into_any_element()
            });
        group = group.child(row);
    }
    group
}

/// What stands in place of the rows when no list was ever received: why, which model is in use
/// all the same, and a way to ask again.
pub(crate) fn build_model_error_state(
    error: &str,
    in_use: &str,
    model_focus: Option<&FocusHandle>,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let line = |text: String| {
        div()
            .w_full()
            .min_w_0()
            .text_size(px(12.0))
            .line_height(px(16.0))
            .font_weight(Theme::weight_regular())
            .text_color(theme.text_tertiary())
            .whitespace_normal()
            .child(text)
    };
    let mut col = div().flex_none().flex().flex_col().items_start();
    col = col.w_full().min_w_0().gap(px(6.0)).px(px(10.0)).py(px(6.0));
    col = col
        .debug_selector(|| "composer-model-error".to_owned())
        .child(line(error.to_owned()));
    if !in_use.trim().is_empty() {
        col = col.child(line(format!("Model in use: {in_use}")));
    }
    let again = ("composer-model-retry", strings::CATALOG_RETRY);
    let action = ComposerAction::RefreshModels;
    col.child(build_state_button(
        again,
        action,
        model_focus,
        theme,
        handler,
    ))
}

const OUTDATED_H_PX: f32 = 24.0;

/// The quiet line above a list whose last read failed.
fn build_model_outdated_line(theme: &Theme) -> Div {
    div()
        .flex_none()
        .flex()
        .items_center()
        .w_full()
        .h(px(OUTDATED_H_PX))
        .px(px(10.0))
        .text_size(px(12.0))
        .line_height(px(16.0))
        .font_weight(Theme::weight_regular())
        .text_color(theme.text_tertiary())
        .debug_selector(|| "composer-model-outdated".to_owned())
        .child("This list may be out of date.")
}

/// Builds the empty-catalog or filtered-empty (`"No models match"` +
/// `"Clear filters"`) state inside the model picker.
pub(crate) fn build_model_empty_state(
    has_filters: bool,
    model_focus: Option<&FocusHandle>,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    if !has_filters {
        return menu_heading(strings::SHELL_MODEL_MENU_NO_MODELS, theme);
    }
    let mut msg = div().text_size(px(font_size::PORTAL_TYPE_BODY_SIZE));
    msg = msg.line_height(px(line_height_px::PORTAL_SIDEBAR_ROW_LINE));
    msg = msg
        .font_weight(Theme::weight_regular())
        .text_color(theme.text_tertiary());
    let clear = (
        "composer-model-clear-filters",
        strings::CATALOG_CLEAR_FILTERS,
    );
    let action = ComposerAction::ClearModelFilters;
    let btn = build_state_button(clear, action, model_focus, theme, handler);
    let mut wrap = div().flex_none().flex().flex_col();
    wrap = wrap.items_center().justify_center().gap(px(8.0));
    wrap = wrap.w_full().px(px(16.0)).py(px(20.0));
    wrap = wrap.debug_selector(|| "composer-model-empty".to_owned());
    wrap = wrap.child(msg.child("No models match"));
    wrap.child(btn)
}

/// The outlined button of a state without rows, as `(id, label)`.
fn build_state_button(
    (id, label): (&'static str, &'static str),
    action: ComposerAction,
    model_focus: Option<&FocusHandle>,
    theme: &Theme,
    handler: &ActionHandler,
) -> gpui::Stateful<Div> {
    let ink_4 = theme.token_color("portal-raw-ink-4", colors::PORTAL_RAW_INK_4);
    let ink_8 = theme.token_color("portal-raw-ink-8", colors::PORTAL_RAW_INK_8);
    let ink_10 = theme.token_color("portal-raw-ink-10", colors::PORTAL_RAW_INK_10);
    let mut btn = div().id(id).debug_selector(move || id.to_owned());
    btn = btn.flex().items_center().justify_center();
    btn = btn.h(px(30.0)).px(px(12.0));
    btn = btn.rounded(px(radius::PORTAL_RADIUS_CONTROL));
    btn = btn.bg(theme.transparent()).border_1().border_color(ink_10);
    btn = btn.text_size(px(font_size::PORTAL_TYPE_COMPACT_SIZE));
    btn = btn.line_height(px(line_height_px::PORTAL_BREADCRUMB_LINE));
    btn = btn.font_weight(Theme::weight_semibold());
    btn = btn.text_color(theme.text_primary()).cursor_pointer();
    btn = btn.hover(move |s| s.bg(ink_4)).active(move |s| s.bg(ink_8));
    btn = btn.on_mouse_down(
        MouseButton::Left,
        crate::menus::model_picker::stop_mouse_down,
    );
    let click = crate::menus::model_picker::focus_and_dispatch(handler, model_focus, action, true);
    btn.on_click(click).child(label)
}

pub(crate) fn build_model_menu_surface_at(
    state: &ComposerState,
    _ordered: &[&ModelOption],
    anchor: crate::menus::MenuAnchor,
    model_focus: Option<&FocusHandle>,
    bounds_sink: Option<&crate::menus::TriggerBounds>,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    use crate::menus::model_picker::model_picker_header::{
        build_filter_popover, build_picker_footer, build_picker_header,
        build_provider_radio_popover,
    };
    use crate::menus::model_picker::model_picker_p2::{
        ModelPickerSort, active_plan_index, build_visible_picker_plan,
    };
    use gpui::IntoElement;
    let p2 = &state.model_picker.p2;
    let narrow = p2.narrow_header_override.unwrap_or_else(|| {
        bounds_sink.is_some_and(crate::menus::TriggerBounds::is_model_menu_narrow)
    });
    let plan = build_visible_picker_plan(state);
    let options = bounds_sink
        .map(|s| s.model_search().options())
        .unwrap_or_default();
    let open = p2
        .open_submenu_key
        .as_deref()
        .filter(|key| plan.has_submenu(key));
    options.sync(open);
    let filter_bar = build_picker_header(state, model_focus, bounds_sink, narrow, theme, handler);
    let has_filters = !state.model_filter.trim().is_empty()
        || state.model_provider_filter.is_some()
        || p2.favorites_only
        || p2.sort != ModelPickerSort::Alphabetical;
    let active_idx = active_plan_index(state, &plan);
    let model_scroll = bounds_sink.map(crate::menus::TriggerBounds::model_scroll);
    let scroll_for_active = bounds_sink
        .filter(|_| {
            !plan.opens_at_top
                || state.model_cursor.is_some()
                || plan.searching
                || options.owns_keys()
        })
        .filter(|s| s.should_scroll_model_to(active_idx))
        .map(crate::menus::TriggerBounds::model_scroll);
    let has_catalog = !state.available_models.is_empty()
        || !state.searchable_models.is_empty()
        || !p2.expired_providers.is_empty()
        || state.model_picker.slug_grouped;
    let loading = state.model_picker.refreshing && !has_catalog;
    let outdated = has_catalog && state.model_picker.outdated && !p2.custom_entry_open;
    let load_error = state
        .model_picker
        .error
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !has_catalog);
    let list_inner = if !p2.custom_entry_open && loading {
        build_model_loading_state(theme)
    } else if !p2.custom_entry_open
        && let Some(err) = load_error
    {
        build_model_error_state(err, &state.model_display, model_focus, theme, handler)
    } else {
        let (mut inner, empty) = crate::menus::model_picker_render::build_model_list_from_plan(
            state,
            &plan,
            active_idx,
            scroll_for_active,
            bounds_sink,
            theme,
            handler,
        );
        if empty && !p2.custom_entry_open {
            inner = inner.child(build_model_empty_state(
                has_filters,
                model_focus,
                theme,
                handler,
            ));
        }
        inner
    };
    let row_h = state.model_picker.row_height_px();
    let close = handler.clone();
    let opened = open.is_some();
    let footer_options = options.clone();
    let scroll = model_scroll.clone().unwrap_or_default();
    let offset = scroll.offset();
    let list = div()
        .id(("composer-model-list", options.scope()))
        .on_scroll(move |_, window, cx| {
            let (options, scroll, close) = (options.clone(), scroll.clone(), close.clone());
            window.defer(cx, move |window, cx| {
                // GPUI applies the raw wheel delta before the next prepaint clamps it.
                let y = scroll.offset().y.clamp(-scroll.max_offset().y, px(0.));
                if offset.y != y {
                    options.cancel();
                    if opened {
                        close(
                            ComposerAction::Picker(PickerAction::CloseSubmenu),
                            window,
                            cx,
                        );
                    }
                }
            });
        })
        .debug_selector(|| "composer-model-list".to_owned())
        .w_full()
        .py(px(2.0))
        .overflow_y_scroll()
        .when_some(model_scroll, |el, s| el.track_scroll(&s))
        .child(list_inner);
    let offer = crate::local_models::offer_row(state, theme, handler);
    let reserved = offer
        .as_ref()
        .map_or(0.0, |_| crate::local_models::OFFER_H_PX)
        + if outdated { OUTDATED_H_PX } else { 0.0 };
    let any_panel = state.model_filter_open || p2.provider_menu_open;
    let list_el = match state.model_picker.available_height_px {
        Some(avail) => list
            .max_h(px(crate::menus::model_menu_list_max_height(
                avail as f32 - reserved,
            )))
            .into_any_element(),
        None => crate::menus::model_picker_render::ViewportSizedList::new(
            list, anchor, row_h, any_panel,
        )
        .reserve(reserved)
        .into_any_element(),
    };
    let rendered_sub = open.and_then(|key| {
        let anchor = bounds_sink.and_then(|bs| bs.model_sub_bounds_for(key));
        // Wait for the row's first prepaint rather than flashing at the in-place origin.
        if bounds_sink.is_some() && anchor.is_none() {
            return None;
        }
        let caps = p2.options_for(key);
        let sub = render_row_submenu(state, key, &caps, anchor, bounds_sink, theme, handler)?;
        Some((key.to_owned(), sub))
    });
    if rendered_sub.is_none()
        && let Some(sink) = bounds_sink
    {
        sink.clear_model_sub_surface_bounds();
    }
    let open_sub_key = rendered_sub.as_ref().map(|(k, _)| k.clone());
    let mut s = menu_surface(theme)
        .w(px(crate::menus::MODEL_MENU_WIDTH))
        .max_w(px(crate::menus::MODEL_FILTER_MAX_WIDTH))
        .overflow_hidden()
        .rounded(px(radius::PORTAL_RADIUS_FLOATING))
        .border_1()
        .border_color(theme.border_floating_menu())
        .debug_selector(|| "composer-model-menu".to_owned())
        .on_mouse_down(
            MouseButton::Left,
            crate::menus::model_picker::stop_mouse_down,
        )
        .on_mouse_down_out(crate::menus::dismiss_model_on_outside(
            handler,
            bounds_sink.cloned(),
            open_sub_key,
        ))
        .children(offer)
        .child(filter_bar);
    if let Some(sink) = bounds_sink.cloned() {
        let mounted = footer_options.clone();
        s = s.on_children_prepainted(move |children, window, cx| {
            mounted.restore_search(&sink, window, cx);
            if let Some(&b) = children.first() {
                sink.record_model_menu_width(design(b.size.width));
            }
        });
    }
    if state.model_filter_open {
        s = s.child(build_filter_popover(state, model_focus, theme, handler));
    } else if p2.provider_menu_open {
        s = s.child(build_provider_radio_popover(
            state,
            model_focus,
            theme,
            handler,
        ));
    }
    s = s.child(menu_separator(theme));
    s = s.children(outdated.then(|| build_model_outdated_line(theme)));
    s = s.child(list_el).child(
        build_picker_footer(state, model_focus, &footer_options, row_h, theme, handler)
            .id(("picker-footer", footer_options.scope())),
    );
    if let Some((_, sub)) = rendered_sub {
        s = s.child(sub);
    }
    s
}
