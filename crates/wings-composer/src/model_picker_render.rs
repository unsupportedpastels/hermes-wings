//! Rendering helpers for the Portal model picker: viewport-sized list region,
//! interactive favorite stars, density-aware rows/footer, Favorites section,
//! and collapsible provider groups.

use std::rc::Rc;
use wings_ui::scale::{design, px};

use gpui::{
    AnyElement, App, Bounds, Div, Element, ElementId, Empty, GlobalElementId, InspectorElementId,
    InteractiveElement, IntoElement, LayoutId, MouseButton, ParentElement, Pixels, ScrollHandle,
    SharedString, Stateful, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder, relative,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_protocol::core::model_label::picker_provider_display_name;
use wings_tokens::generated::{colors, font_size, line_height_px, spacing};
use wings_ui::Theme;
use wings_ui::controls::{BadgeStyle, BadgeTone, badge};
use wings_ui::icon::icon;
use wings_ui::menu::menu_row_base;

use crate::local_models;
use crate::menus::model_picker::model_picker_header::{
    build_custom_target_row, build_expired_provider_row, build_provider_notice_line,
};
use crate::menus::model_picker::model_picker_p2::{
    ModelPickerSort, ModelRowTagTone, PickerAction, PickerPlan, build_highlighted_label,
    resolve_row_select_action,
};
use crate::menus::{
    MODEL_ROW_LINE_HEIGHT, MODEL_ROW_STAR_MARGIN_X_PX, MODEL_ROW_STAR_SLOT_PX, MenuAnchor,
    TriggerBounds, build_model_setting_chip, model_row_label, model_row_settings,
};
use crate::model::model_picker_usage::model_picker_price::build_price;
use crate::model::model_picker_usage::{
    ModelRowMeta, ProviderHeadingSpec, build_provider_group_heading, catalog_heading,
    compare_picker_providers, model_menu_available_list_height, model_menu_list_max_height,
    picker_model_key,
};
use crate::model::{ActionHandler, ComposerAction, ComposerState, ModelOption, on_click_action};

const STAR_ICON_SIZE: f32 = 12.0;
const ROW_GROUP: &str = "mp-model-row";

/// One entry in the picker's single canonical visible row sequence.
#[derive(Clone, Copy)]
pub(crate) struct VisibleModelEntry<'a> {
    pub model: &'a ModelOption,
    pub slug: &'a str,
}

/// Computes `(favorite_entries, provider_groups)` matching the exact visible row order.
///
/// - When idle (`!searching`): Favorites appear once above groups; groups are ordered
///   Nous first then by provider display name when `slug_grouped` (else first-seen);
///   collapsed groups still return their header with `collapsed = true` so the caller
///   can render the heading while omitting child rows from the visible sequence.
/// - When searching: restores all matches in their provider groups, bypassing both
///   Favorites split and collapse state.
pub(crate) struct ProviderGroup<'a> {
    pub slug: &'a str,
    pub display: &'a str,
    pub collapsed: bool,
    pub rows: Vec<VisibleModelEntry<'a>>,
}

pub(crate) fn partition_picker_rows<'a>(
    state: &'a ComposerState,
    filtered: &[(usize, &'a ModelOption)],
    pool_is_searchable: bool,
) -> (Vec<VisibleModelEntry<'a>>, Vec<ProviderGroup<'a>>) {
    let searching = !state.model_filter.trim().is_empty();
    let mp = &state.model_picker;
    let mut fav_by_key: Vec<(usize, VisibleModelEntry<'a>)> = Vec::new();
    let mut fav_seen = std::collections::HashSet::<String>::new();
    let mut groups: Vec<ProviderGroup<'a>> = Vec::new();
    let mut group_idx: std::collections::HashMap<String, usize> = std::collections::HashMap::new();

    let pool_len = state.model_pool().len();
    for &(pool_idx, model) in filtered {
        let slug = mp.slug_at(pool_idx, pool_len, pool_is_searchable, model);
        let entry = VisibleModelEntry { model, slug };
        if !searching && mp.is_favorite(slug, &model.id) {
            let key = picker_model_key(slug, &model.id);
            if fav_seen.insert(key) {
                let order = mp
                    .favorites
                    .iter()
                    .position(|k| {
                        k.split_once("::").is_some_and(|(p, m)| {
                            m == model.id && p.trim().eq_ignore_ascii_case(slug)
                        })
                    })
                    .unwrap_or(usize::MAX);
                fav_by_key.push((order, entry));
            }
            continue;
        }
        let gkey = if mp.slug_grouped {
            slug.to_ascii_lowercase()
        } else {
            model.provider.trim().to_ascii_lowercase()
        };
        let slot = *group_idx.entry(gkey).or_insert_with(|| {
            let next = groups.len();
            groups.push(ProviderGroup {
                slug,
                display: model.provider.trim(),
                collapsed: !searching && mp.is_collapsed(slug),
                rows: Vec::new(),
            });
            next
        });
        groups[slot].rows.push(entry);
    }

    fav_by_key.sort_by_key(|(order, _)| *order);
    let favorites: Vec<VisibleModelEntry<'a>> = fav_by_key.into_iter().map(|(_, e)| e).collect();
    if mp.slug_grouped {
        groups.sort_by(|a, b| compare_picker_providers(a.slug, a.display, b.slug, b.display));
    }
    (favorites, groups)
}

/// Lazily sizes the scrolling model list during `request_layout` from `window.viewport_size()`
/// without touching `window.text_style()` or `request_measured_layout` (R11-safe).
pub(crate) struct ViewportSizedList {
    list: Option<Stateful<Div>>,
    anchor_y: (Option<f32>, Option<f32>),
    row_h: f32,
    filter_open: bool,
    /// Height taken by a row above the list that the menu's sizes do not know.
    reserved: f32,
    child: Option<AnyElement>,
}

impl ViewportSizedList {
    pub(crate) fn new(
        list: Stateful<Div>,
        anchor: MenuAnchor,
        row_h: f32,
        filter_open: bool,
    ) -> Self {
        let anchor_y = match anchor {
            MenuAnchor::Bounds(b) => (Some(design(b.origin.y)), Some(design(b.bottom()))),
            MenuAnchor::Point(p) => (Some(design(p.y)), None),
            MenuAnchor::InPlace => (None, None),
        };
        Self {
            list: Some(list),
            anchor_y,
            row_h,
            filter_open,
            reserved: 0.0,
            child: None,
        }
    }

    pub(crate) fn reserve(self, reserved: f32) -> Self {
        Self { reserved, ..self }
    }
}

impl Element for ViewportSizedList {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let vh = design(window.viewport_size().height);
        let avail = model_menu_available_list_height(
            vh,
            self.anchor_y.0,
            self.anchor_y.1,
            self.row_h,
            self.filter_open,
        );
        // A share of the window, as on Desktop, but never more than there is room for.
        let max_h = model_menu_list_max_height(vh).min((avail - self.reserved).max(0.0));
        let child = self.child.get_or_insert_with(|| {
            self.list.take().map_or_else(
                || Empty.into_any_element(),
                |el| el.max_h(px(max_h)).into_any_element(),
            )
        });
        (child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(child) = self.child.as_mut() {
            child.prepaint(window, cx);
        }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(child) = self.child.as_mut() {
            child.paint(window, cx);
        }
    }
}

/// Independent clickable favorite-star toggle emitted without selecting the row.
pub(crate) fn build_interactive_star_slot(
    flat_idx: usize,
    slug: &str,
    model_id: &str,
    favorite: bool,
    active: bool,
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    let (glyph, fg) = if favorite {
        (Icon::StarFilled, theme.text_primary())
    } else {
        (Icon::Star, theme.text_tertiary())
    };
    let act = ComposerAction::ToggleModelFavorite {
        provider: slug.to_owned(),
        id: model_id.to_owned(),
    };
    let mut btn = div()
        .id("composer-model-star")
        .flex_none()
        .size(px(MODEL_ROW_STAR_SLOT_PX))
        .mx(px(MODEL_ROW_STAR_MARGIN_X_PX))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .debug_selector(move || format!("composer-model-star-{flat_idx}"))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(on_click_action(handler, act))
        .child(icon(glyph, STAR_ICON_SIZE, fg));
    if !favorite && !active {
        btn = btn
            .opacity(0.0)
            .group_hover(SharedString::new_static(ROW_GROUP), |s| s.opacity(1.0));
    }
    btn
}

/// Selection action using the canonical provider slug when non-empty.
pub(crate) fn select_model_action_with_slug(slug: &str, model: &ModelOption) -> ComposerAction {
    let provider = slug.trim();
    if provider.is_empty() {
        ComposerAction::SelectModel(model.id.clone())
    } else {
        ComposerAction::SelectModelFrom {
            provider: provider.to_owned(),
            id: model.id.clone(),
        }
    }
}

pub(crate) struct ModelRowSpec<'a> {
    pub flat_idx: usize,
    pub model: &'a ModelOption,
    pub slug: &'a str,
    pub row_h: f32,
    pub selected: bool,
    pub active: bool,
    pub favorite: bool,
    pub settings: &'a [&'a str],
    pub meta: Option<&'a ModelRowMeta>,
    pub query: &'a str,
    pub edit_mode: bool,
    pub visible_checked: bool,
    pub has_submenu: bool,
    pub submenu_open: bool,
    pub click_action: ComposerAction,
}

fn tag_color(tone: ModelRowTagTone, theme: &Theme) -> gpui::Hsla {
    match tone {
        ModelRowTagTone::Neutral => theme.text_tertiary(),
        ModelRowTagTone::Success => theme.status_success(),
        ModelRowTagTone::Warning => theme.status_warning(),
        ModelRowTagTone::Danger => theme.status_danger(),
    }
}

#[cfg(test)]
pub(crate) fn build_model_row(
    spec: ModelRowSpec<'_>,
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    build_model_row_inner(spec, false, theme, handler)
}

fn build_model_row_inner(
    spec: ModelRowSpec<'_>,
    stand_in: bool,
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    let act_bg = theme.token_color(
        "ui-control-active-background",
        colors::UI_CONTROL_ACTIVE_BACKGROUND,
    );
    let hover_bg = theme.floating_hover();
    let ink_90 = theme.token_color("portal-raw-ink-90", colors::PORTAL_RAW_INK_90);
    let sz = spacing::PORTAL_ICON_SIZE;
    let dimmed = !spec.selected && spec.meta.is_some_and(|m| m.dimmed);
    let raw_lbl = model_row_label(spec.model);
    let lbl = if spec.query.trim().is_empty() {
        div().min_w_0().truncate().child(raw_lbl.to_owned())
    } else {
        div().min_w_0().truncate().child(build_highlighted_label(
            raw_lbl,
            spec.query,
            theme.text_brand(),
        ))
    };
    let mut title = div().min_w_0().flex_1().flex().items_center().gap(px(6.0));
    let notes = wings_ui::plugin_marks::current();
    let key = (spec.slug.to_owned(), spec.model.id.clone());
    let note = notes.models.get(&key).filter(|_| !spec.edit_mode);
    let shown = |text: &str| (!text.is_empty()).then(|| text.to_owned());
    let (mark, extra) = (
        note.and_then(|n| shown(&n.icon)),
        note.and_then(|n| shown(&n.badge)),
    );
    title = title
        .when_some(mark, |el, mark| {
            // `size-4`, one fixed box before the name.
            let slot = div().flex_none().w(px(spacing::PORTAL_ICON_SIZE));
            el.child(slot.overflow_hidden().text_center().child(mark))
        })
        .child(lbl)
        .when_some(spec.model.badge.clone(), |el, tag| {
            el.child(badge(tag, BadgeTone::Neutral, BadgeStyle::FormatTag, theme))
        });
    title = title.when_some(extra, |el, text| {
        el.child(badge(
            text,
            BadgeTone::Neutral,
            BadgeStyle::FormatTag,
            theme,
        ))
    });
    if let Some(meta) = spec.meta
        && let Some(tag) = meta.tag.as_ref()
    {
        title = title.child(
            div()
                .flex_none()
                .text_size(px(font_size::PORTAL_TYPE_MICRO_SIZE))
                .line_height(px(line_height_px::PORTAL_BREADCRUMB_LINE))
                .text_color(tag_color(meta.tag_tone, theme))
                .whitespace_nowrap()
                .child(tag.clone()),
        );
    }
    let lead = if spec.edit_mode {
        let (glyph, fg) = if spec.visible_checked {
            (Icon::CheckboxOn, theme.text_brand())
        } else {
            (Icon::Square, theme.text_tertiary())
        };
        div()
            .id(("composer-model-vis", spec.flat_idx))
            .flex_none()
            .size(px(MODEL_ROW_STAR_SLOT_PX))
            .mx(px(MODEL_ROW_STAR_MARGIN_X_PX))
            .flex()
            .items_center()
            .justify_center()
            .child(icon(glyph, STAR_ICON_SIZE, fg))
    } else {
        build_interactive_star_slot(
            spec.flat_idx,
            spec.slug,
            &spec.model.id,
            spec.favorite,
            spec.active,
            theme,
            handler,
        )
    };
    let h_click = Rc::clone(handler);
    let fav_act = ComposerAction::ToggleModelFavorite {
        provider: spec.slug.to_owned(),
        id: spec.model.id.clone(),
    };
    let primary_act = spec.click_action;
    let edit_mode = spec.edit_mode;
    let current = spec.selected && !edit_mode && !stand_in;
    let mut r = menu_row_base(theme)
        // The star is a child, so it inherits this provider/family identity.
        .id(format!(
            "model:{edit_mode}:{}::{}",
            spec.slug, spec.model.id
        ))
        .group(SharedString::new_static(ROW_GROUP))
        .min_h(px(spec.row_h))
        .line_height(relative(MODEL_ROW_LINE_HEIGHT))
        .font_weight(Theme::weight_medium())
        .text_color(if dimmed {
            theme.text_tertiary()
        } else {
            ink_90
        })
        .cursor_pointer()
        .when(spec.active || spec.submenu_open, |el| el.bg(act_bg))
        .hover(move |s| s.bg(hover_bg))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |event, window, cx| {
            cx.stop_propagation();
            let act = if !edit_mode && event.modifiers().shift {
                fav_act.clone()
            } else if current {
                h_click(ComposerAction::DismissMenu, window, cx);
                ComposerAction::Focus
            } else {
                primary_act.clone()
            };
            h_click(act, window, cx);
        })
        .child(lead)
        .child(title);
    let inactive_chips: &[String] = if spec.selected || spec.edit_mode {
        &[]
    } else {
        spec.meta.map_or(&[], |m| m.preset_chips.as_slice())
    };
    let price = spec.meta.and_then(|meta| meta.price.as_ref());
    let loading = spec.meta.and_then(|meta| meta.loading);
    if (!spec.edit_mode && !spec.settings.is_empty())
        || !inactive_chips.is_empty()
        || price.is_some()
        || loading.is_some()
    {
        let mut ch = div()
            .flex_none()
            .ml_auto()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_end()
            .gap_x(px(8.0))
            .gap_y(px(2.0))
            .children(loading.map(|percent| {
                let id = format!("composer-model-loading-{}", spec.flat_idx).into();
                let what = strings::MODEL_PICKER_LOADING_INTO_MEMORY;
                local_models::progress(id, Some(percent), false, what, theme)
            }))
            .children(price.map(|price| build_price(spec.flat_idx, price, theme)));
        if !spec.edit_mode {
            ch = ch.children(
                spec.settings
                    .iter()
                    .map(|s| build_model_setting_chip(s, theme)),
            );
        }
        ch = ch.children(
            inactive_chips
                .iter()
                .map(|s| build_model_setting_chip(s, theme)),
        );
        r = r.child(ch);
    }
    if spec.selected && !spec.edit_mode {
        r = r.child(
            div()
                .flex_none()
                .size(px(sz))
                .flex()
                .items_center()
                .justify_center()
                .child(icon(Icon::Check, sz, theme.text_primary())),
        );
    }
    if !spec.edit_mode && spec.has_submenu {
        // The arrow advertises a submenu. It is not a separate click target.
        let index = spec.flat_idx;
        let chev = div()
            .debug_selector(move || format!("composer-model-chevron-{index}"))
            .flex_none()
            .size(px(sz))
            .flex()
            .items_center()
            .justify_center()
            .child(icon(Icon::ChevronRight, sz, theme.text_tertiary()));
        r.child(chev)
    } else {
        r.child(div().flex_none().size(px(sz)))
    }
}

#[cfg(test)]
pub(crate) fn build_model_list_groups(
    state: &ComposerState,
    active_idx: Option<usize>,
    scroll_for_active: Option<ScrollHandle>,
    theme: &Theme,
    handler: &ActionHandler,
) -> (Div, bool) {
    let plan = crate::menus::model_picker::model_picker_p2::build_visible_picker_plan(state);
    build_model_list_from_plan(
        state,
        &plan,
        active_idx,
        scroll_for_active,
        None,
        theme,
        handler,
    )
}

/// Builds the expired-reconnect, Favorites, provider-group (with Nous notices),
/// and custom-slug rows strictly aligned with `plan.rows`.
pub(crate) fn build_model_list_from_plan(
    state: &ComposerState,
    plan: &PickerPlan<'_>,
    active_idx: Option<usize>,
    scroll_for_active: Option<ScrollHandle>,
    bounds_sink: Option<&TriggerBounds>,
    theme: &Theme,
    handler: &ActionHandler,
) -> (Div, bool) {
    let options = bounds_sink
        .map(|s| s.model_search().options())
        .unwrap_or_default();
    let downloads = local_models::shown_downloads(state);
    if plan.expired.is_empty()
        && plan.favorites.is_empty()
        && plan.groups.is_empty()
        && plan.custom_slug.is_none()
        && downloads.is_empty()
    {
        return (div().flex().flex_col().w_full(), true);
    }
    let mp = &state.model_picker;
    let p2 = &mp.p2;
    let row_h = mp.row_height_px();
    let query = state.model_filter.trim();
    let has_explicit = !state.model_id.is_empty() && state.has_explicit_model_selection();
    let mut flat_idx = 0usize;
    let mut inner = div().flex().flex_col().w_full();

    let plain = |row| options.plain_row(row, handler, p2.open_submenu_key.is_some());
    let guarded = options.guarded(handler);
    for exp in &plan.expired {
        let act = active_idx == Some(flat_idx);
        let row = build_expired_provider_row(flat_idx, exp, row_h, act, theme, &guarded);
        flat_idx += 1;
        inner = inner.child(plain(row));
    }

    let mut push_row = |container: Div, entry: VisibleModelEntry<'_>, favorite: bool| -> Div {
        let sel = state.is_model_selected_with(entry.model, has_explicit);
        let act = active_idx == Some(flat_idx);
        let settings = model_row_settings(state, sel);
        let meta = mp.meta_for(entry.slug, &entry.model.id);
        let loading = p2.local.loading.get(&entry.model.id).map(|&percent| {
            let mut meta = meta.cloned().unwrap_or_default();
            meta.loading = Some(percent);
            meta
        });
        let meta = loading.as_ref().or(meta);
        let rkey = SharedString::from(picker_model_key(entry.slug, &entry.model.id));
        let has_submenu = !plan.edit_mode;
        let submenu_open = p2.open_submenu_key.as_deref() == Some(rkey.as_ref());
        let visible_checked = p2.visible_keys.contains(rkey.as_ref())
            || (p2.visible_keys.is_empty() && !p2.pending_effects.visibility_reset);
        let click_action = if plan.edit_mode {
            ComposerAction::Picker(PickerAction::ToggleModelVisibility {
                provider: entry.slug.to_owned(),
                id: entry.model.id.clone(),
            })
        } else {
            resolve_row_select_action(state, entry.slug, entry.model)
        };
        let row = build_model_row_inner(
            ModelRowSpec {
                flat_idx,
                model: entry.model,
                slug: entry.slug,
                row_h,
                selected: sel,
                active: act,
                favorite,
                settings: &settings,
                meta,
                query: if p2.custom_entry_open { "" } else { query },
                edit_mode: plan.edit_mode,
                visible_checked,
                has_submenu,
                submenu_open,
                click_action,
            },
            p2.current_is_stand_in,
            theme,
            &guarded,
        );
        let row = row.when(has_submenu, |el| {
            let move_options = options.clone();
            let leave_options = options.clone();
            let on_action = guarded.clone();
            let key = rkey.clone();
            let left_key = key.clone();
            el.on_mouse_move(move |_, window, cx| {
                if submenu_open {
                    move_options.cancel();
                } else {
                    move_options.hover(Some(&key), &on_action, window, cx);
                }
            })
            .on_hover(move |hovered, _, _| {
                if !hovered {
                    leave_options.leave(&left_key);
                }
            })
        });
        flat_idx += 1;
        let wrapped = if submenu_open && let Some(sink) = bounds_sink.cloned() {
            div()
                .w_full()
                .on_children_prepainted(move |children, window, cx| {
                    if let Some(&b) = children.first()
                        && sink.model_sub_bounds_for(&rkey) != Some(b)
                    {
                        sink.record_model_sub_bounds(&rkey, b);
                        window.defer(cx, |w, _| w.refresh());
                    }
                })
                .child(row)
                .into_any_element()
        } else {
            row.into_any_element()
        };
        if act && let Some(sh) = scroll_for_active.clone() {
            container.child(crate::view::scroll_child_into_view(wrapped, sh, 2.0))
        } else {
            container.child(wrapped)
        }
    };

    if !plan.favorites.is_empty() {
        let span_providers = plan
            .favorites
            .windows(2)
            .any(|w| !w[0].slug.eq_ignore_ascii_case(w[1].slug));
        let mut fav_group = div()
            .flex_none()
            .flex()
            .flex_col()
            .py(px(2.0))
            .debug_selector(|| "composer-model-favorites".to_owned())
            .child(catalog_heading(theme).child(strings::SHELL_MODEL_MENU_FAVORITES));
        let mut prev_slug: Option<&str> = None;
        for &entry in &plan.favorites {
            if span_providers && prev_slug.is_none_or(|p| !p.eq_ignore_ascii_case(entry.slug)) {
                let name = entry.model.provider.trim();
                let lbl =
                    picker_provider_display_name(if name.is_empty() { entry.slug } else { name });
                if !lbl.is_empty() {
                    fav_group = fav_group.child(build_provider_notice_line(lbl, false, theme));
                }
            }
            prev_slug = Some(entry.slug);
            fav_group = push_row(fav_group, entry, true);
        }
        inner = inner.child(fav_group);
    }

    let is_local = |g: &ProviderGroup<'_>| {
        let slug = g.slug.trim();
        slug.eq_ignore_ascii_case(local_models::LOCAL_PROVIDER)
    };
    let download_rows = || {
        let rows = downloads.iter();
        rows.map(|d| local_models::download_row(d, row_h, theme))
            .collect::<Vec<_>>()
    };
    for (g_idx, group) in plan.groups.iter().enumerate() {
        let mut col = div().flex_none().flex().flex_col().py(px(2.0));
        let raw_label = if group.display.is_empty() {
            group.slug
        } else {
            group.display
        };
        let notice = p2
            .provider_notices
            .get(&group.slug.trim().to_ascii_lowercase());
        if !raw_label.is_empty() {
            let lbl = picker_provider_display_name(raw_label).to_owned();
            let chip = mp.chip_for(group.slug);
            col = col.child(build_provider_group_heading(
                ProviderHeadingSpec {
                    group_idx: g_idx,
                    slug: group.slug,
                    label: lbl,
                    collapsed: group.collapsed,
                    searching: plan.searching || plan.edit_mode,
                    chip,
                    warning: notice.and_then(|n| n.warning.as_deref()),
                },
                theme,
                handler,
            ));
        }
        if !group.collapsed {
            if let Some(n) = notice {
                if let Some(ref lim) = n.limit_line {
                    col = col.child(build_provider_notice_line(lim, n.limit_is_wait, theme));
                }
                if let Some(ref basis) = n.basis_line {
                    col = col.child(build_provider_notice_line(basis, false, theme));
                }
            }
            let split_rec = !plan.searching
                && !plan.edit_mode
                && p2.sort == ModelPickerSort::Alphabetical
                && notice.is_some_and(|n| !n.recommended_ids.is_empty());
            if split_rec && let Some(n) = notice {
                let is_rec =
                    |e: &VisibleModelEntry<'_>| n.recommended_ids.iter().any(|r| r == &e.model.id);
                let any_rec = group.rows.iter().any(is_rec);
                let any_other = group.rows.iter().any(|e| !is_rec(e));
                let mut printed_other = false;
                for &entry in &group.rows {
                    if any_rec && any_other && !printed_other && !is_rec(&entry) {
                        col = col.child(catalog_heading(theme).child("Other models"));
                        printed_other = true;
                    }
                    let fav = mp.is_favorite(entry.slug, &entry.model.id);
                    col = push_row(col, entry, fav);
                }
            } else {
                for &entry in &group.rows {
                    let fav = mp.is_favorite(entry.slug, &entry.model.id);
                    col = push_row(col, entry, fav);
                }
            }
            if is_local(group) {
                col = col.children(download_rows());
            }
        }
        inner = inner.child(col);
    }
    if !downloads.is_empty() && !plan.groups.iter().any(is_local) {
        let heading = catalog_heading(theme).child(strings::MODEL_PICKER_LOCAL_DOWNLOADS_HEADING);
        let group = div().flex_none().flex().flex_col().py(px(2.0));
        inner = inner.child(group.child(heading).children(download_rows()));
    }

    if let Some(ref slug_id) = plan.custom_slug {
        let mut ccol = div().flex_none().flex().flex_col().py(px(2.0));
        ccol = ccol.child(catalog_heading(theme).child("Custom model"));
        for (pslug, pname) in &plan.custom_targets {
            let act = active_idx == Some(flat_idx);
            let row = build_custom_target_row(
                flat_idx,
                (pslug, pname),
                slug_id,
                row_h,
                act,
                theme,
                (&options, handler),
            );
            flat_idx += 1;
            ccol = ccol.child(plain(row));
        }
        inner = inner.child(ccol);
    }
    (inner, false)
}
