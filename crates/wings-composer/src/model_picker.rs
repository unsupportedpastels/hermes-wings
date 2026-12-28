//! Portal model catalog picker: search folding, keyboard editing/navigation,
//! header search bar, inline provider filter popover, rows, empty state, and footer.
//!
//! Aligned with `519585b`:
//! - `apps/desktop/src/app/shell/model-picker/filter-controls.tsx`
//! - `apps/desktop/src/app/shell/model-picker/filter-state.ts`
//! - `apps/desktop/src/app/shell/model-picker/model-picker-filters.css`
//! - `apps/desktop/src/app/shell/model-catalog-menu.tsx`
//! - `apps/desktop/src/lib/text.ts` (`searchFold`, `foldIncludes`)

use std::collections::HashMap;
use std::rc::Rc;
use wings_ui::scale::px;

#[cfg(test)]
use gpui::IntoElement;
use gpui::{
    AnyElement, App, Bounds, Canvas, Div, FocusHandle, Hsla, InteractiveElement, Keystroke,
    MouseButton, ParentElement, SharedString, Stateful, StatefulInteractiveElement, Styled, Window,
    canvas, div, fill, prelude::FluentBuilder, size,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_protocol::core::model_label::{fold_model_search, picker_provider_display_name};
use wings_tokens::generated::{colors, font_size, line_height_px, radius, spacing};
use wings_ui::Theme;
use wings_ui::controls::icon_button;
use wings_ui::icon::icon;
use wings_ui::menu::menu_row_base;
#[cfg(test)]
use wings_ui::menu::menu_separator;

use crate::menus::MODEL_FILTER_CONTROL_HEIGHT;
#[cfg(test)]
use crate::menus::{
    FocusRing, MODEL_FILTER_BUTTON_MIN_WIDTH, MODEL_FILTER_MAX_WIDTH, MODEL_MENU_ROW_HEIGHT,
};
use crate::model::{ActionHandler, ComposerAction, ComposerMenu, ComposerState, ModelOption};

#[path = "model_picker_header.rs"]
pub(crate) mod model_picker_header;
#[path = "model_picker_p2.rs"]
pub(crate) mod model_picker_p2;
#[cfg(test)]
#[path = "model_picker_p2_tests.rs"]
mod p2_tests;
#[cfg(test)]
#[path = "model_picker_w12_tests.rs"]
mod w12_tests;

pub(crate) const SEARCH_CARET_WIDTH_PX: f32 = 1.0; // crisp 1px caret; painted zero-width
pub(crate) const SEARCH_CARET_HEIGHT_PX: f32 = 16.0;
// `519585b` `model-picker-filters.css:149-151`: outline-offset (1) + outline-width (2) = 3px.
pub(crate) const SEARCH_FOCUS_RING_OUTSET_PX: f32 =
    spacing::PORTAL_FOCUS_RING_OFFSET + spacing::PORTAL_FOCUS_RING_WIDTH;
pub(crate) const SEARCH_FOCUS_RING_RADIUS_PX: f32 =
    radius::PORTAL_RADIUS_FLOATING + SEARCH_FOCUS_RING_OUTSET_PX;
pub(super) const PROVIDER_MENU_MAX_HEIGHT_PX: f32 = 180.0;
pub(super) const PROVIDER_LABEL_MAX_WIDTH_PX: f32 = 120.0;
pub(super) const PROVIDER_CHECK_SIZE_PX: f32 = 14.0;
pub(super) const PROVIDER_CARET_SIZE_PX: f32 = 12.0;

pub(super) fn active_provider_slug(state: &ComposerState) -> Option<&str> {
    state
        .model_provider_filter
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn is_sep(ch: char) -> bool {
    matches!(ch, '.' | '-' | '_' | '/')
}

/// Applies model-picker filter and selection actions to `state`, returning
/// `true` when any field changed.
pub(crate) use model_picker_p2::apply_model_filter_action;

/// Normalizes a provider filter string, treating blank strings as `None`.
pub(crate) fn normalize_provider_filter(provider: Option<String>) -> Option<String> {
    provider.and_then(|raw| {
        let trimmed = raw.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    })
}

/// Catalog queries match a contiguous span of a family. Keep legacy flat-list
/// token and provider-label matching for ungrouped model sources.
pub(crate) fn filter_models_indexed<'a>(
    state: &ComposerState,
    models: &'a [ModelOption],
    searchable: bool,
) -> Vec<(usize, &'a ModelOption)> {
    let active_provider = active_provider_slug(state);
    let raw_query = state.model_filter.trim();
    let mp = &state.model_picker;
    let mut family = String::new();
    let catalog_query = mp
        .slug_grouped
        .then(|| crate::model::model_picker_usage::catalog_fold(raw_query).collect::<String>());
    let tokens: Vec<String> = if mp.slug_grouped { "" } else { raw_query }
        .split_whitespace()
        .map(fold_model_search)
        .filter(|t| !t.is_empty())
        .collect();
    let pure_sep = !raw_query.is_empty() && tokens.is_empty();

    models
        .iter()
        .enumerate()
        .filter(|&(idx, model)| {
            let slug = mp.slug_at(idx, models.len(), searchable, model);
            if let Some(provider) = active_provider
                && !slug.eq_ignore_ascii_case(provider)
                && !model.provider.trim().eq_ignore_ascii_case(provider)
            {
                return false;
            }
            if raw_query.is_empty() {
                return true;
            }
            if let Some(q) = &catalog_query {
                return mp.family_matches(model, slug, q, &mut family);
            }
            let dp = picker_provider_display_name(&model.provider);
            let ds = picker_provider_display_name(slug);
            if pure_sep {
                return [
                    model.display_name.as_str(),
                    model.id.as_str(),
                    model.provider.as_str(),
                    slug,
                    dp,
                    ds,
                ]
                .into_iter()
                .any(|f| f.contains(raw_query));
            }
            let fields = [
                fold_model_search(&model.display_name),
                fold_model_search(&model.id),
                fold_model_search(&model.provider),
                if slug.eq_ignore_ascii_case(&model.provider) {
                    String::new()
                } else {
                    fold_model_search(slug)
                },
                if dp == model.provider {
                    String::new()
                } else {
                    fold_model_search(dp)
                },
            ];
            tokens
                .iter()
                .all(|t| fields.iter().any(|f| f.contains(t.as_str())))
        })
        .collect()
}

/// Returns `filtered` flattened in first-seen normalized provider group order.
pub(crate) fn order_models_by_provider<'a>(filtered: &[&'a ModelOption]) -> Vec<&'a ModelOption> {
    let mut index: HashMap<String, usize> = HashMap::new();
    let mut groups: Vec<Vec<&'a ModelOption>> = Vec::new();
    for &model in filtered {
        let key = model.provider.trim().to_ascii_lowercase();
        let slot = *index.entry(key).or_insert_with(|| {
            let next = groups.len();
            groups.push(Vec::new());
            next
        });
        groups[slot].push(model);
    }
    groups.into_iter().flatten().collect()
}

/// Distinct provider entry shown inside the inline provider filter menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProviderCount {
    pub raw: String,
    pub label: String,
    pub count: usize,
}

/// Returns distinct non-empty providers from `models` in first-seen order
/// (case-insensitive) with total model counts. If `selected` names a provider
/// no longer present in `models`, appends it with count `0` so it stays clearable.
#[cfg(test)]
pub(crate) fn distinct_provider_counts(
    models: &[ModelOption],
    selected: Option<&str>,
) -> Vec<ProviderCount> {
    let mut out: Vec<ProviderCount> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    for model in models {
        let trimmed = model.provider.trim();
        if trimmed.is_empty() {
            continue;
        }
        let key = trimmed.to_ascii_lowercase();
        if let Some(&slot) = index.get(&key) {
            out[slot].count += 1;
        } else {
            index.insert(key, out.len());
            out.push(ProviderCount {
                raw: trimmed.to_owned(),
                label: picker_provider_display_name(trimmed).to_owned(),
                count: 1,
            });
        }
    }
    if let Some(active) = selected.map(str::trim).filter(|s| !s.is_empty())
        && !index.contains_key(&active.to_ascii_lowercase())
    {
        out.push(ProviderCount {
            raw: active.to_owned(),
            label: picker_provider_display_name(active).to_owned(),
            count: 0,
        });
    }
    out
}

fn delete_last_word(input: &str) -> String {
    let s = input.trim_end();
    let s = s.trim_end_matches(|c: char| !c.is_whitespace() && !is_sep(c));
    s.trim_end_matches(is_sep).to_owned()
}

/// Maps a keystroke inside an open model picker to a [`ComposerAction`].
///
/// `Escape` closes the inline provider-filter popover first, then clears a
/// non-empty search query, and finally dismisses the model picker. Returns
/// `None` for unrelated global shortcuts (such as `Cmd+K` or `Cmd+,`).
pub(crate) fn model_menu_key_action(
    ks: &Keystroke,
    current_filter: &str,
    filter_selected: bool,
    filter_open: bool,
) -> Option<ComposerAction> {
    let m = ks.modifiers;
    let cmd = m.platform || m.control;
    let key = ks.key.as_str();
    let clear = || ComposerAction::SetModelFilter(String::new());
    let word_del = || {
        ComposerAction::SetModelFilter(if filter_selected {
            String::new()
        } else {
            delete_last_word(current_filter)
        })
    };

    if cmd && !m.alt && !m.shift && !m.function {
        if key.eq_ignore_ascii_case("a") {
            return Some(ComposerAction::SelectAllModelFilter);
        }
        if key.eq_ignore_ascii_case("u") || (m.platform && key == "backspace") {
            return Some(clear());
        }
        if m.control && !m.platform && (key == "backspace" || key.eq_ignore_ascii_case("w")) {
            return Some(word_del());
        }
        return None;
    }
    if m.alt && !cmd && !m.function && key == "backspace" {
        return Some(word_del());
    }
    if cmd || m.alt || m.function {
        return None;
    }

    match key {
        "up" if !m.shift => Some(ComposerAction::MoveModelCursor(-1)),
        "down" if !m.shift => Some(ComposerAction::MoveModelCursor(1)),
        "enter" if m.shift => Some(ComposerAction::Picker(
            model_picker_p2::PickerAction::ToggleActiveFavorite,
        )),
        "enter" if !m.shift => Some(ComposerAction::SelectActiveModel),
        "right" if !m.shift && !filter_selected && !filter_open => Some(ComposerAction::Picker(
            model_picker_p2::PickerAction::OpenActiveSubmenu,
        )),
        "left" if !m.shift => Some(ComposerAction::Picker(
            model_picker_p2::PickerAction::CloseSubmenu,
        )),
        "escape" if filter_open => Some(ComposerAction::ToggleModelFilter),
        "escape" => Some(ComposerAction::DismissMenu),
        "backspace" if filter_selected => Some(clear()),
        "backspace" => {
            let mut s = current_filter.to_owned();
            s.pop();
            Some(ComposerAction::SetModelFilter(s))
        }
        "delete" if filter_selected => Some(clear()),
        "delete" => Some(ComposerAction::SetModelFilter(current_filter.to_owned())),
        _ => {
            let text = ks
                .key_char
                .as_deref()
                .filter(|t| !t.is_empty() && !t.chars().any(char::is_control))
                .or_else(|| (ks.key_char.is_none() && key == "space").then_some(" "))?;
            let next = if filter_selected {
                text.to_owned()
            } else {
                format!("{current_filter}{text}")
            };
            Some(ComposerAction::SetModelFilter(next))
        }
    }
}

#[cfg(test)]
pub(crate) use crate::live_key::LiveKeyState;
pub(crate) use crate::live_key::model_menu_key_handler;

pub(crate) fn focus_and_dispatch(
    handler: &ActionHandler,
    model_focus: Option<&FocusHandle>,
    action: ComposerAction,
    refocus: bool,
) -> impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static {
    let handler = Rc::clone(handler);
    let focus = model_focus.cloned();
    move |_, window, cx| {
        cx.stop_propagation();
        handler(action.clone(), window, cx);
        if refocus && let Some(fh) = focus.as_ref() {
            window.focus(fh, cx);
        }
    }
}

pub(crate) fn stop_mouse_down(_: &gpui::MouseDownEvent, _: &mut Window, cx: &mut App) {
    cx.stop_propagation();
}

pub(crate) struct PickerInks {
    pub(crate) i4: gpui::Hsla,
    pub(crate) i8: gpui::Hsla,
    pub(crate) i10: gpui::Hsla,
    pub(crate) i14: gpui::Hsla,
    pub(crate) i90: gpui::Hsla,
}

impl PickerInks {
    pub(crate) fn from_theme(theme: &Theme) -> Self {
        Self {
            i4: theme.token_color("portal-raw-ink-4", colors::PORTAL_RAW_INK_4),
            i8: theme.token_color("portal-raw-ink-8", colors::PORTAL_RAW_INK_8),
            i10: theme.token_color("portal-raw-ink-10", colors::PORTAL_RAW_INK_10),
            i14: theme.token_color("portal-raw-ink-14", colors::PORTAL_RAW_INK_14),
            i90: theme.token_color("portal-raw-ink-90", colors::PORTAL_RAW_INK_90),
        }
    }
}

#[cfg(test)]
pub(crate) fn build_model_filter_trigger(
    state: &ComposerState,
    model_focus: Option<&FocusHandle>,
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    let active_provider = active_provider_slug(state);
    let (has_provider, open, inks) = (
        active_provider.is_some(),
        state.model_filter_open,
        PickerInks::from_theme(theme),
    );

    let (bg, border, fg, hover_bg, active_bg) = if has_provider {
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
    };
    let label: SharedString = match active_provider {
        Some(provider) => SharedString::from(picker_provider_display_name(provider).to_owned()),
        None => SharedString::new_static(strings::MESSAGING_FILTER),
    };
    let caret_icon = if open {
        Icon::ChevronUp
    } else {
        Icon::ChevronDown
    };

    let mut b = div().id("composer-model-filter-trigger").flex_none().flex();
    b = b.items_center().justify_center().gap(px(6.0));
    b = b
        .h(px(MODEL_FILTER_CONTROL_HEIGHT))
        .min_w(px(MODEL_FILTER_BUTTON_MIN_WIDTH));
    b = b.px(px(10.0)).rounded(px(radius::PORTAL_RADIUS_FLOATING));
    b = b.bg(bg).border_1().border_color(border);
    b = b.text_size(px(font_size::PORTAL_TYPE_BODY_SIZE));
    b = b.line_height(px(line_height_px::PORTAL_SIDEBAR_ROW_LINE));
    b = b
        .font_weight(Theme::weight_semibold())
        .text_color(fg)
        .whitespace_nowrap();
    b = b.debug_selector(|| "composer-model-filter-trigger".to_owned());
    b = b.child(icon(Icon::Filter, spacing::PORTAL_ICON_SIZE, fg));
    let lbl = div()
        .min_w_0()
        .max_w(px(PROVIDER_LABEL_MAX_WIDTH_PX))
        .truncate();
    b = b
        .child(lbl.child(label))
        .when(show_filter_caret(has_provider), |el| {
            el.child(icon(caret_icon, PROVIDER_CARET_SIZE_PX, fg))
        });

    let (act, h) = (ComposerAction::ToggleModelFilter, handler);
    b.cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .active(move |s| s.bg(active_bg))
        .on_mouse_down(MouseButton::Left, stop_mouse_down)
        .on_click(focus_and_dispatch(h, model_focus, act, open))
}

#[cfg(test)]
pub(crate) const fn show_filter_caret(has_provider: bool) -> bool {
    has_provider
}

pub(crate) fn active_search_focus(
    s: &ComposerState,
    f: Option<&FocusHandle>,
) -> Option<FocusHandle> {
    (s.open_menu == ComposerMenu::Model && !s.model_filter_open).then(|| f.cloned())?
}

/// Paints the vertical caret only while `focus` holds window focus (zero layout width).
pub(crate) fn build_search_caret(focus: Option<FocusHandle>, color: Hsla) -> Canvas<()> {
    let sz = size(px(SEARCH_CARET_WIDTH_PX), px(SEARCH_CARET_HEIGHT_PX));
    let paint = move |b: Bounds<_>, (), w: &mut Window, _: &mut App| {
        if !wings_ui::capture_hide_caret() && focus.as_ref().is_some_and(|fh| fh.is_focused(w)) {
            w.paint_quad(fill(Bounds::new(b.origin, sz), color));
        }
    };
    canvas(|_, _, _| (), paint)
        .flex_none()
        .w_0()
        .h(px(SEARCH_CARET_HEIGHT_PX))
}

/// Builds `.mp-search` (`519585b` `model-picker-filters.css:29-40`): its 1px border stays
/// `--portal-raw-ink-10`; [`FocusRing`] paints the outer 2px ring at 1px offset when focused.
pub(crate) fn build_model_search_box(
    state: &ComposerState,
    model_focus: Option<&FocusHandle>,
    input: Option<AnyElement>,
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    let has_filter = !state.model_filter.is_empty();
    let active_focus = active_search_focus(state, model_focus);
    let selected = has_filter && state.model_filter_selected;
    let ink_10 = theme.token_color("portal-raw-ink-10", colors::PORTAL_RAW_INK_10);
    let ink_60 = theme.token_color("portal-raw-ink-60", colors::PORTAL_RAW_INK_60);
    let (caret_color, selection_bg) = (theme.focus_ring(), theme.text_selection());
    let focus_for_click = model_focus.cloned();
    let close_for_click =
        (state.model_filter_open || state.model_filter_selected).then(|| Rc::clone(handler));
    let (close_filter_on_click, current_filter) =
        (state.model_filter_open, state.model_filter.clone());

    let mut sb = div().id("composer-model-search").flex_1().min_w_0();
    sb = sb.flex().items_center().gap(px(8.0));
    sb = sb.h(px(MODEL_FILTER_CONTROL_HEIGHT)).px(px(10.0));
    sb = sb
        .rounded(px(radius::PORTAL_RADIUS_FLOATING))
        .bg(theme.transparent());
    let mut lbl = div()
        .min_w_0()
        .truncate()
        .rounded(px(radius::PORTAL_RADIUS_CHIP));
    lbl = lbl.when(selected, |el| el.bg(selection_bg).px(px(2.0)));
    lbl = lbl.text_size(px(font_size::PORTAL_TYPE_BODY_SIZE));
    lbl = lbl.line_height(px(line_height_px::PORTAL_SIDEBAR_ROW_LINE));
    lbl = lbl.font_weight(Theme::weight_regular());
    let fg = if has_filter {
        theme.text_primary()
    } else {
        ink_60
    };
    let text: SharedString = if has_filter {
        SharedString::from(state.model_filter.clone())
    } else if state.model_picker.p2.custom_entry_open {
        SharedString::new_static(strings::MODEL_PICKER_CUSTOM_MODEL_PLACEHOLDER)
    } else {
        SharedString::new_static(strings::SHELL_MODEL_MENU_SEARCH)
    };
    let mut inner = div()
        .min_w_0()
        .flex_1()
        .flex()
        .items_center()
        .overflow_hidden();
    if let Some(el) = input {
        inner = inner.child(
            div()
                .w_full()
                .min_w_0()
                .text_size(px(font_size::PORTAL_TYPE_BODY_SIZE))
                .line_height(px(line_height_px::PORTAL_SIDEBAR_ROW_LINE))
                .font_weight(Theme::weight_regular())
                .text_color(theme.text_primary())
                .child(el),
        );
    } else {
        inner = inner.when_some(active_focus.clone().filter(|_| !has_filter), |el, fh| {
            el.child(build_search_caret(Some(fh), caret_color))
        });
        inner = inner.child(lbl.text_color(fg).child(text));
        inner = inner.when_some(
            active_focus.filter(|_| has_filter && !selected),
            |el, fh| el.child(build_search_caret(Some(fh), caret_color)),
        );
    }

    // Keep the whole edit area when typing. The pointer clear action shares
    // the magnifier's slot on hover, never covering the query or its caret.
    const SEARCH_GROUP: &str = "composer-model-search";
    let size = spacing::PORTAL_ICON_SIZE;
    let search = icon(Icon::Search, size, ink_60);
    let leading = div().flex_none().size(px(size)).flex().items_center();
    let leading = if has_filter {
        let clear = icon_button(
            "composer-model-filter-clear",
            Icon::Close,
            12.0,
            20.0,
            theme,
        )
        .ml(px(-(size + 20.0) / 2.0))
        .invisible()
        .group_hover(SEARCH_GROUP, |s| s.visible())
        .debug_selector(|| "composer-model-filter-clear".to_owned())
        .on_mouse_down(MouseButton::Left, stop_mouse_down)
        .on_click(focus_and_dispatch(
            handler,
            model_focus,
            ComposerAction::SetModelFilter(String::new()),
            true,
        ));
        leading
            .child(search.group_hover(SEARCH_GROUP, |s| s.invisible()))
            .child(clear)
    } else {
        leading.child(search)
    };
    sb.group(SEARCH_GROUP)
        .border_1()
        .border_color(ink_10)
        .cursor_text()
        .debug_selector(|| "composer-model-search".to_owned())
        .on_mouse_down(MouseButton::Left, stop_mouse_down)
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            if let Some(fh) = focus_for_click.as_ref() {
                window.focus(fh, cx);
            }
            if let Some(h) = close_for_click.as_ref() {
                let act = if close_filter_on_click {
                    ComposerAction::ToggleModelFilter
                } else {
                    ComposerAction::SetModelFilter(current_filter.clone())
                };
                h(act, window, cx);
            }
        })
        .child(leading)
        .child(inner)
}

#[cfg(test)]
pub(crate) fn build_model_menu_header(
    state: &ComposerState,
    model_focus: Option<&FocusHandle>,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let sb = build_model_search_box(state, model_focus, None, theme, handler);
    let trig = build_model_filter_trigger(state, model_focus, theme, handler);
    let mut bar = div().flex_none().flex().items_center();
    bar = bar.gap(px(8.0)).w_full().max_w(px(MODEL_FILTER_MAX_WIDTH));
    bar = bar.p(px(8.0)).bg(theme.floating()).occlude();
    bar = bar.debug_selector(|| "composer-model-filter-bar".to_owned());
    match active_search_focus(state, model_focus) {
        Some(fh) => bar.child(FocusRing(sb.into_any_element(), fh, theme.focus_ring())),
        None => bar.child(sb),
    }
    .child(trig)
}

/// Builds a single `36px` trailing row in the Portal model-picker footer
/// (`519585b` `portal-floating.css:528-537`, `pixel-icon.css:10-27`).
#[cfg(test)]
pub(crate) fn build_model_footer_row(
    id: &'static str,
    glyph: Icon,
    label: &'static str,
    action: Option<ComposerAction>,
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    build_model_footer_row_h(
        FooterRowSpec {
            id,
            glyph,
            label,
            row_h: MODEL_MENU_ROW_HEIGHT,
            action,
        },
        None,
        theme,
        handler,
    )
}

pub(crate) struct FooterRowSpec {
    pub id: &'static str,
    pub glyph: Icon,
    pub label: &'static str,
    pub row_h: f32,
    pub action: Option<ComposerAction>,
}

pub(crate) fn build_model_footer_row_h(
    spec: FooterRowSpec,
    refocus: Option<&FocusHandle>,
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    let FooterRowSpec {
        id,
        glyph,
        label,
        row_h,
        action,
    } = spec;
    let ink_90 = theme.token_color("portal-raw-ink-90", colors::PORTAL_RAW_INK_90);
    let hover_bg = theme.floating_hover();
    let mut row = menu_row_base(theme).id(id).min_h(px(row_h));
    row = row.debug_selector(move || id.to_owned());
    row = row.font_weight(Theme::weight_medium()).text_color(ink_90);
    let row = row
        .child(icon(
            glyph,
            spacing::PORTAL_ICON_SIZE,
            theme.text_tertiary(),
        ))
        .child(label);
    match action {
        Some(act) => row
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .on_mouse_down(MouseButton::Left, stop_mouse_down)
            .on_click(focus_and_dispatch(handler, refocus, act, refocus.is_some())),
        None => row.opacity(theme.opacity_disabled()).cursor_default(),
    }
}

/// Builds the Portal model-picker footer (`519585b` `model-catalog-footer.tsx:27-45`):
/// `menu_separator` + `Refresh models`, `Add custom model…`, and `Edit models…`.
/// `Add custom model…` routes to `OpenModelSettings` until native inline slug entry exists.
#[cfg(test)]
pub(crate) fn build_model_menu_footer(theme: &Theme, handler: &ActionHandler) -> Div {
    let r = |id, g, l, a| build_model_footer_row(id, g, l, Some(a), theme, handler);
    let (open, refr) = (
        ComposerAction::OpenModelSettings,
        ComposerAction::RefreshModels,
    );
    let l1 = strings::SHELL_MODEL_MENU_REFRESH_MODELS;
    let l2 = strings::MODEL_PICKER_ADD_CUSTOM_MODEL_ACTION;
    let l3 = strings::SHELL_MODEL_MENU_EDIT_MODELS;
    let mut col = div().flex_none().flex().flex_col().w_full();
    col = col.debug_selector(|| "composer-model-footer".to_owned());
    col = col.child(menu_separator(theme));
    col = col.child(r("composer-model-refresh", Icon::UpdatesSync, l1, refr));
    col = col.child(r("composer-model-add-custom", Icon::Plus, l2, open.clone()));
    col.child(r("composer-model-edit", Icon::Settings, l3, open))
}

pub(super) struct ProviderRowSpec {
    pub(super) label: String,
    pub(super) count: usize,
    pub(super) selected: bool,
    pub(super) target: Option<String>,
}

pub(super) fn build_provider_option_row(
    id: impl Into<gpui::ElementId>,
    spec: ProviderRowSpec,
    model_focus: Option<&FocusHandle>,
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    let inks = PickerInks::from_theme(theme);
    let selected = spec.selected;
    let hover_bg = if selected { inks.i14 } else { inks.i4 };
    let active_bg = if selected { inks.i14 } else { inks.i8 };

    let fw = if selected {
        Theme::weight_semibold()
    } else {
        Theme::weight_medium()
    };
    let mut r = menu_row_base(theme)
        .id(id)
        .text_color(inks.i90)
        .font_weight(fw);
    r = r.when(selected, |el| el.bg(inks.i10)).cursor_pointer();
    r = r
        .hover(move |s| s.bg(hover_bg))
        .active(move |s| s.bg(active_bg));
    r = r.on_mouse_down(MouseButton::Left, stop_mouse_down);
    let act = ComposerAction::SetModelProviderFilter(spec.target);
    r = r.on_click(focus_and_dispatch(handler, model_focus, act, true));
    r = r.child(div().min_w_0().flex_1().truncate().child(spec.label));
    let mut cnt = div()
        .flex_none()
        .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE));
    cnt = cnt.line_height(px(line_height_px::PORTAL_BREADCRUMB_LINE));
    cnt = cnt.text_color(theme.text_tertiary()).whitespace_nowrap();
    let check_icon = icon(Icon::Check, PROVIDER_CHECK_SIZE_PX, theme.text_primary());
    let mut chk = div().flex_none().w(px(PROVIDER_CHECK_SIZE_PX)).flex();
    chk = chk
        .items_center()
        .justify_center()
        .when(selected, |el| el.child(check_icon));
    r.child(cnt.child(spec.count.to_string())).child(chk)
}

#[cfg(test)]
pub(crate) use model_picker_header::build_provider_filter_popover;

pub(crate) fn select_model(state: &mut ComposerState, provider: Option<&str>, id: String) -> bool {
    crate::model::model_picker_usage::select_model_by_slug(state, provider, id)
}

#[cfg(test)]
pub(crate) fn select_model_action(model: &ModelOption) -> ComposerAction {
    if let Some(hint) = model_picker_p2::take_active_action_hint(model) {
        return hint;
    }
    let provider = model.provider.trim();
    if provider.is_empty() {
        ComposerAction::SelectModel(model.id.clone())
    } else {
        ComposerAction::SelectModelFrom {
            provider: provider.to_owned(),
            id: model.id.clone(),
        }
    }
}
