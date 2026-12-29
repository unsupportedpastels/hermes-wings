//! Model-picker density, viewport sizing, slug/favorite/collapse state, and
//! provider subscription usage heading chips (zero `.absolute()` / raw colors).
//!
//! Aligned with `6ecdb1f`:
//! - `apps/desktop/src/components/provider-status-chip.tsx`
//! - `apps/desktop/src/components/provider-usage-heading.tsx`
//! - `apps/desktop/src/app/shell/model-catalog-menu.tsx`
//! - `apps/desktop/src/app/redesign/portal-floating.css`

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use wings_ui::scale::px;
use wings_ui::tooltip::{TipKind, TooltipTimingExt as _};

use gpui::{
    AnyView, App, AppContext, Context, Div, Hsla, InteractiveElement, IntoElement, MouseButton,
    ParentElement, Render, SharedString, Stateful, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder, relative,
};
use wings_icons::generated::Icon;
use wings_tokens::generated::{colors, font_size, line_height_px, radius, spacing};
use wings_ui::Theme;
use wings_ui::icon::icon;

pub use crate::menus::model_picker::model_picker_p2::{
    CustomModelEntry, ExpiredProviderRow, MODEL_PICKER_NARROW_WIDTH_PX, ModelPickerExtras,
    ModelPickerSort, ModelRowTagTone, PendingPresetWrite, PickerAction, PickerPendingEffects,
    ProviderGroupNotice, RecentModelEntry, RowEditCaps, RowPresetPatch, VisiblePickerRow,
    VisiblePickerRowKind, compute_effective_visible_keys, custom_slug_targets, folded_match_ranges,
    is_visibility_sentinel, resolve_visible_keys, strip_visibility_sentinels, visible_picker_rows,
};
use crate::model::{ActionHandler, ComposerAction, ComposerState, ModelOption, on_click_action};

/// Keeps the current menu's interaction state available to projection and close hooks.
#[derive(Clone)]
pub struct PickerSession(pub(crate) std::rc::Rc<crate::model_search::Options>);

impl std::fmt::Debug for PickerSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PickerSession").finish_non_exhaustive()
    }
}

#[path = "model_picker_chips.rs"]
pub mod model_picker_chips;
#[path = "model_picker_price.rs"]
pub mod model_picker_price;
pub use model_picker_chips::{compute_provider_usage_chip, format_reset_phrase};

/// Comfortable row and footer height (`2.25rem` / `36px`).
pub const MODEL_MENU_COMFORTABLE_ROW_HEIGHT: f32 = 36.0;
/// Compact row and footer height (`28px`).
pub const MODEL_MENU_COMPACT_ROW_HEIGHT: f32 = 28.0;
/// Minimum preferred height of the scrolling model list (`150px`).
pub const MODEL_MENU_MIN_LIST_HEIGHT: f32 = 150.0;
/// Default fallback max list height when viewport height is unavailable.
const DEFAULT_LIST_MAX_HEIGHT: f32 = 320.0;
const LIST_HEIGHT_VIEWPORT_RATIO: f32 = 0.30;
const HEADER_CHROME_HEIGHT: f32 = 57.0; // 40px control + 16px pad + 1px separator
const FOOTER_CHROME_OVERHEAD: f32 = 5.0; // 1px separator + 4px list py
const FILTER_PANEL_ESTIMATE: f32 = 200.0;
const VIEWPORT_MARGIN: f32 = 8.0;
const MENU_GAP: f32 = 8.0;
const HEADING_CARET_SIZE: f32 = 12.0;
const CHIP_BAR_HEIGHT: f32 = 2.0;
const POOL_BAR_HEIGHT: f32 = 4.0;
const POOL_TIP_WIDTH: f32 = 240.0;
const HEADING_GROUP: &str = "mp-provider-hdr";

/// Row density matching Desktop `portalDensity.v1` (`28px` Compact / `36px` Comfortable).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ModelPickerDensity {
    #[default]
    Comfortable,
    Compact,
}

impl ModelPickerDensity {
    /// Returns logical pixel row height (shared by catalog rows and footer rows).
    pub const fn row_height_px(self) -> f32 {
        match self {
            Self::Comfortable => MODEL_MENU_COMFORTABLE_ROW_HEIGHT,
            Self::Compact => MODEL_MENU_COMPACT_ROW_HEIGHT,
        }
    }
}

/// Computes scrolling model list max height: `max(150px, 30% of available height)`
/// clamped to `available_h` (`6ecdb1f` `model-catalog-menu.tsx:811`).
pub fn model_menu_list_max_height(available_h: f32) -> f32 {
    if !available_h.is_finite() {
        return DEFAULT_LIST_MAX_HEIGHT;
    }
    if available_h <= 0.0 {
        return 0.0;
    }
    (available_h * LIST_HEIGHT_VIEWPORT_RATIO)
        .max(MODEL_MENU_MIN_LIST_HEIGHT)
        .min(available_h)
}

/// Computes available vertical space for the scrolling list region inside `viewport_h`,
/// accounting for anchor clearance, header, footer (3 rows of `row_h`), and optional filter panel.
pub fn model_menu_available_list_height(
    viewport_h: f32,
    anchor_top_y: Option<f32>,
    anchor_bottom_y: Option<f32>,
    row_h: f32,
    filter_open: bool,
) -> f32 {
    if !viewport_h.is_finite() || viewport_h <= 0.0 {
        return DEFAULT_LIST_MAX_HEIGHT;
    }
    let outer = match (anchor_top_y, anchor_bottom_y) {
        (Some(top), Some(bot)) if top.is_finite() && bot.is_finite() => {
            let above = (top - MENU_GAP - VIEWPORT_MARGIN).max(0.0);
            let below = (viewport_h - bot - MENU_GAP - VIEWPORT_MARGIN).max(0.0);
            above.max(below)
        }
        (Some(top), None) if top.is_finite() => (top - MENU_GAP - VIEWPORT_MARGIN).max(0.0),
        _ => (viewport_h - 2.0 * VIEWPORT_MARGIN).max(0.0),
    };
    let filter_h = if filter_open {
        FILTER_PANEL_ESTIMATE
    } else {
        0.0
    };
    let chrome = HEADER_CHROME_HEIGHT + FOOTER_CHROME_OVERHEAD + row_h * 3.0 + 2.0 + filter_h;
    (outer - chrome).max(0.0)
}

/// Semantic tone for a provider usage heading chip.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum UsageChipTone {
    #[default]
    Muted,
    Success,
    Warning,
    Danger,
}

impl UsageChipTone {
    fn color(self, theme: &Theme) -> Hsla {
        match self {
            Self::Muted => theme.text_tertiary(),
            Self::Success => theme.status_success(),
            Self::Warning => theme.status_warning(),
            Self::Danger => theme.status_danger(),
        }
    }
}

/// One account's per-credential bar inside a pooled provider's hover tooltip
/// (never a fabricated average across accounts).
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct PoolAccountBar {
    pub id: String,
    pub label: String,
    pub status: String,
    pub remaining_pct: u8,
    pub low: bool,
    pub limited: bool,
    pub unavailable: bool,
}

/// Rendered heading chip state for one provider group.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct ProviderUsageChip {
    pub label: String,
    pub remaining_pct: u8,
    pub tone: UsageChipTone,
    pub persistent: bool,
    pub tooltip_lines: Vec<String>,
    pub pool_accounts: Vec<PoolAccountBar>,
}

/// Token prices of one model, as the gateway formats them (per million tokens).
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct ModelRowPrice {
    pub free: bool,
    pub input: String,
    pub output: String,
    pub cache: String,
    pub discount_percent: Option<u32>,
}

/// Optional per-model row metadata (saved inactive preset chips, multiplier/free/reset tag).
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct ModelRowMeta {
    pub tag: Option<String>,
    pub tag_tone: ModelRowTagTone,
    pub preset_chips: Vec<String>,
    /// Shown when Settings, Appearance, Model prices is on.
    pub price: Option<ModelRowPrice>,
    /// Percent, while the model is being loaded into memory.
    pub loading: Option<u8>,
    pub dimmed: bool,
    /// Exact active sibling ID (e.g. `-900k` / `-fast`) represented by a collapsed family row.
    pub active_variant_id: Option<String>,
    /// Optional benchmark coding rank scaled by 1,000 for lossless `Eq + Hash` ordering.
    pub coding_rank_milli: Option<u32>,
    /// Optional benchmark everyday rank scaled by 1,000 for lossless `Eq + Hash` ordering.
    pub everyday_rank_milli: Option<u32>,
}

/// Projection-supplied picker metadata attached to [`crate::model::ComposerState`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModelPickerState {
    pub density: ModelPickerDensity,
    /// Optional canonical provider slugs index-aligned with `ComposerState::available_models`.
    pub available_slugs: Vec<String>,
    /// Optional canonical provider slugs index-aligned with `ComposerState::searchable_models`.
    pub searchable_slugs: Vec<String>,
    /// Ordered `"slug::model_id"` favorite keys (first starred first).
    pub favorites: Vec<String>,
    /// Lowercase provider slugs currently collapsed.
    pub collapsed_providers: BTreeSet<String>,
    /// Conditional provider heading usage chips keyed by lowercase provider slug.
    pub provider_chips: BTreeMap<String, ProviderUsageChip>,
    /// Per-model row metadata keyed by `"slug_lower::model_id"`.
    pub row_meta: BTreeMap<String, ModelRowMeta>,
    /// Enables slug-based grouping and Nous-first-then-name ordering.
    pub slug_grouped: bool,
    /// `true` while a `model.options` refresh request is in flight.
    pub refreshing: bool,
    /// Sanitized single-line error from the latest failed `model.options` RPC, if any.
    pub error: Option<String>,
    /// The list is the last one known; the latest read of it failed.
    pub outdated: bool,
    /// Optional explicit available-height override (logical px) for deterministic tests.
    pub available_height_px: Option<u32>,
    /// Phase 2 sort/filter, submenu, custom/recent, edit-mode, and notice state.
    pub p2: ModelPickerExtras,
}

/// Canonical lowercase-slug `provider::model` key used across favorites and row metadata.
pub fn picker_model_key(slug: &str, id: &str) -> String {
    format!("{}::{id}", slug.trim().to_ascii_lowercase())
}

/// Orders providers Nous first, then case-insensitive display name, then slug
/// (`6ecdb1f` `model-options.ts:51-56` `compareCatalogProviders`).
pub fn compare_picker_providers(
    a_slug: &str,
    a_name: &str,
    b_slug: &str,
    b_name: &str,
) -> Ordering {
    let a_nous = a_slug.trim().eq_ignore_ascii_case("nous");
    let b_nous = b_slug.trim().eq_ignore_ascii_case("nous");
    b_nous
        .cmp(&a_nous)
        .then_with(|| {
            a_name
                .trim()
                .to_ascii_lowercase()
                .cmp(&b_name.trim().to_ascii_lowercase())
        })
        .then_with(|| a_name.trim().cmp(b_name.trim()))
        .then_with(|| {
            a_slug
                .trim()
                .to_ascii_lowercase()
                .cmp(&b_slug.trim().to_ascii_lowercase())
        })
}

/// Case and separators fold, but neither slash nor repeated spaces disappear.
pub(crate) fn catalog_fold(text: &str) -> impl Iterator<Item = char> {
    text.chars()
        .flat_map(char::to_lowercase)
        .map(|ch| match ch {
            '-' | '_' | '.' => ' ',
            other => other,
        })
}

impl ModelPickerState {
    /// Reuse one buffer per filter pass. Only real siblings of this provider
    /// participate; orphan IDs and MoA labels have no variant metadata.
    pub(crate) fn family_matches(
        &self,
        model: &ModelOption,
        slug: &str,
        query: &str,
        text: &mut String,
    ) -> bool {
        let caps = self.p2.row_caps.get(&picker_model_key(slug, &model.id));
        text.clear();
        text.extend(catalog_fold(&model.id));
        for field in [
            caps.and_then(|c| c.fast_variant_id.as_deref()),
            caps.and_then(|c| c.context_variant_id.as_deref()),
            Some(model.provider.as_str()),
            Some(slug),
            Some(model.display_name.as_str()),
        ]
        .into_iter()
        .flatten()
        {
            text.push(' ');
            text.extend(catalog_fold(field));
        }
        text.contains(query)
    }

    /// Logical row height for the active density (`28px` Compact / `36px` Comfortable).
    pub const fn row_height_px(&self) -> f32 {
        self.density.row_height_px()
    }

    /// Returns `true` when `(slug, id)` is starred in `favorites` (case-insensitive on slug).
    pub fn is_favorite(&self, slug: &str, id: &str) -> bool {
        let want = picker_model_key(slug, id);
        self.favorites.iter().any(|k| {
            k == &want
                || k.split_once("::")
                    .is_some_and(|(p, m)| m == id && p.trim().eq_ignore_ascii_case(slug.trim()))
        })
    }

    /// Toggles `(slug, id)` in `favorites`, returning `true` when mutated.
    pub fn toggle_favorite(&mut self, slug: &str, id: &str) -> bool {
        let trimmed_slug = slug.trim();
        if id.is_empty() {
            return false;
        }
        let before = self.favorites.len();
        self.favorites.retain(|k| {
            !k.split_once("::")
                .is_some_and(|(p, m)| m == id && p.trim().eq_ignore_ascii_case(trimmed_slug))
        });
        if self.favorites.len() == before {
            self.favorites.push(picker_model_key(trimmed_slug, id));
        }
        true
    }

    /// Returns `true` when `slug` is collapsed.
    pub fn is_collapsed(&self, slug: &str) -> bool {
        let key = slug.trim().to_ascii_lowercase();
        !key.is_empty() && self.collapsed_providers.contains(&key)
    }

    /// Toggles collapse state for `slug`, returning `true` when mutated.
    pub fn toggle_collapsed(&mut self, slug: &str) -> bool {
        let key = slug.trim().to_ascii_lowercase();
        if key.is_empty() {
            return false;
        }
        if !self.collapsed_providers.remove(&key) {
            self.collapsed_providers.insert(key);
        }
        true
    }

    /// Returns `true` when custom projection state (slug grouping, favorites, or collapse) is set.
    pub fn has_custom_layout(&self) -> bool {
        self.slug_grouped
            || !self.favorites.is_empty()
            || !self.collapsed_providers.is_empty()
            || self.p2.has_non_default_layout()
    }

    /// Resolves the provider chip for `slug` (case-insensitive).
    pub fn chip_for(&self, slug: &str) -> Option<&ProviderUsageChip> {
        let key = slug.trim().to_ascii_lowercase();
        self.provider_chips.get(&key)
    }

    /// Resolves optional per-model metadata for `(slug, id)`.
    pub fn meta_for(&self, slug: &str, id: &str) -> Option<&ModelRowMeta> {
        self.row_meta.get(&picker_model_key(slug, id))
    }

    /// Resolves the aligned slug for index `idx` in a pool of length `pool_len`,
    /// ignoring stale side-vectors whose length no longer matches `pool_len`.
    pub(crate) fn slug_at<'a>(
        &'a self,
        idx: usize,
        pool_len: usize,
        searching: bool,
        opt: &'a ModelOption,
    ) -> &'a str {
        let list = if searching {
            &self.searchable_slugs
        } else {
            &self.available_slugs
        };
        if list.len() == pool_len
            && let Some(s) = list.get(idx).map(String::as_str).map(str::trim)
            && !s.is_empty()
        {
            return s;
        }
        opt.provider.trim()
    }
}

struct UsageTooltipView {
    lines: Vec<String>,
    pool_accounts: Vec<PoolAccountBar>,
    theme: Theme,
}

impl Render for UsageTooltipView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let t = &self.theme;
        let mut box_el = div()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .px(px(10.0))
            .py(px(8.0))
            .rounded(px(radius::PORTAL_RADIUS_FLOATING))
            .bg(t.elevated())
            .border_1()
            .border_color(t.border_floating_menu())
            .shadow(t.shadow_floating())
            .font_family(wings_ui::faces::body())
            .text_size(px(font_size::PORTAL_TYPE_COMPACT_SIZE))
            .line_height(px(line_height_px::PORTAL_SIDEBAR_LABEL_LINE))
            .font_weight(Theme::weight_regular())
            .text_color(t.text_primary());
        if !self.pool_accounts.is_empty() {
            box_el = box_el.w(px(POOL_TIP_WIDTH)).gap(px(8.0));
            for acct in &self.pool_accounts {
                let status_fg = if acct.limited {
                    t.status_warning()
                } else {
                    t.text_tertiary()
                };
                let bar_fg = if acct.low {
                    t.status_warning()
                } else {
                    t.text_primary().opacity(0.6)
                };
                let header = div()
                    .flex()
                    .items_baseline()
                    .justify_between()
                    .gap(px(8.0))
                    .min_w_0()
                    .child(div().min_w_0().truncate().child(acct.label.clone()))
                    .child(
                        div()
                            .flex_none()
                            .text_color(status_fg)
                            .whitespace_nowrap()
                            .child(acct.status.clone()),
                    );
                let frac = f32::from(acct.remaining_pct.min(100)) / 100.0;
                let mut track = div()
                    .w_full()
                    .h(px(POOL_BAR_HEIGHT))
                    .rounded_full()
                    .overflow_hidden()
                    .flex();
                track = if acct.unavailable {
                    track.border_1().border_color(t.border_edge())
                } else {
                    track.bg(t.text_primary().opacity(0.15))
                };
                if acct.remaining_pct > 0 && !acct.limited && !acct.unavailable {
                    track = track.child(div().h_full().w(relative(frac)).rounded_full().bg(bar_fg));
                }
                box_el = box_el.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(3.0))
                        .child(header)
                        .child(track),
                );
            }
        }
        for line in &self.lines {
            box_el = box_el.child(div().child(line.clone()));
        }
        box_el
    }
}

fn build_usage_tooltip(
    lines: Vec<String>,
    pool_accounts: Vec<PoolAccountBar>,
    theme: Theme,
    cx: &mut App,
) -> AnyView {
    cx.new(|_| UsageTooltipView {
        lines,
        pool_accounts,
        theme,
    })
    .into()
}

/// Builds a conditional provider usage heading chip with optional bottom remaining bar
/// (flex column, zero `.absolute()`) and hover tooltip showing all windows / pool bars.
pub(crate) fn build_provider_usage_chip(
    group_idx: usize,
    chip: &ProviderUsageChip,
    theme: &Theme,
) -> Stateful<Div> {
    let fg = chip.tone.color(theme);
    let bg = if chip.persistent || chip.tone != UsageChipTone::Muted {
        fg.opacity(0.12)
    } else {
        theme.token_color("portal-raw-ink-8", colors::PORTAL_RAW_INK_8)
    };
    let show_bar = chip.remaining_pct > 0;
    let frac = f32::from(chip.remaining_pct.min(100)) / 100.0;
    let mut pill = div()
        .id(("composer-provider-usage", group_idx))
        .flex_none()
        .flex()
        .flex_col()
        .overflow_hidden()
        .rounded(px(radius::PORTAL_RADIUS_CHIP))
        .bg(bg)
        .text_color(fg)
        .text_size(px(font_size::PORTAL_TYPE_MICRO_SIZE))
        .line_height(px(line_height_px::PORTAL_BREADCRUMB_LINE))
        .font_weight(if chip.persistent {
            Theme::weight_semibold()
        } else {
            Theme::weight_medium()
        })
        .whitespace_nowrap()
        .debug_selector(move || format!("composer-provider-usage-{group_idx}"))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            div()
                .px(px(6.0))
                .py(px(if chip.persistent { 2.0 } else { 1.0 }))
                .child(chip.label.clone()),
        );
    if show_bar {
        pill = pill.child(
            div()
                .w_full()
                .h(px(CHIP_BAR_HEIGHT))
                .bg(fg.opacity(0.2))
                .flex()
                .child(div().h_full().w(relative(frac)).bg(fg)),
        );
    }
    if !chip.tooltip_lines.is_empty() || !chip.pool_accounts.is_empty() {
        let lines = chip.tooltip_lines.clone();
        let accounts = chip.pool_accounts.clone();
        let tip_theme = *theme;
        pill = pill.timed_tooltip(TipKind::Default, move |_, cx| {
            build_usage_tooltip(lines.clone(), accounts.clone(), tip_theme, cx)
        });
    }
    pill
}

/// Parameters for rendering a collapsible provider group heading.
pub(crate) struct ProviderHeadingSpec<'a> {
    pub group_idx: usize,
    pub slug: &'a str,
    pub label: String,
    pub collapsed: bool,
    pub searching: bool,
    pub chip: Option<&'a ProviderUsageChip>,
    pub warning: Option<&'a str>,
}

/// Catalog labels and collapsible providers share the same 13/16 type and 28px box.
pub(crate) fn catalog_heading(theme: &Theme) -> Div {
    div()
        .w_full()
        .min_w_0()
        .px(px(10.0))
        .pt(px(8.0))
        .pb(px(4.0))
        .text_size(px(font_size::PORTAL_TYPE_COMPACT_SIZE))
        .line_height(px(line_height_px::PORTAL_BREADCRUMB_LINE))
        .font_weight(Theme::weight_medium())
        .text_color(theme.text_tertiary())
}

/// Builds a collapsible provider group heading with hover caret (no inter-group dividers)
/// and an optional trailing [`ProviderUsageChip`].
pub(crate) fn build_provider_group_heading(
    spec: ProviderHeadingSpec<'_>,
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    let ProviderHeadingSpec {
        group_idx,
        slug,
        label,
        collapsed,
        searching,
        chip,
        warning,
    } = spec;
    let fg = theme.text_tertiary();
    let hover_fg = theme.text_primary();
    let mut row = catalog_heading(theme)
        .id(("composer-provider-heading", group_idx))
        .group(SharedString::new_static(HEADING_GROUP))
        .flex()
        .items_center()
        .gap(px(4.0))
        .debug_selector(move || format!("composer-provider-heading-{group_idx}"));
    if !searching && !slug.is_empty() {
        let caret = if collapsed {
            Icon::ChevronRight
        } else {
            Icon::ChevronDown
        };
        let caret_wrap = div()
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .size(px(HEADING_CARET_SIZE))
            .child(icon(caret, HEADING_CARET_SIZE, fg))
            .when(!collapsed, |el| {
                el.opacity(0.0)
                    .group_hover(SharedString::new_static(HEADING_GROUP), |s| s.opacity(1.0))
            });
        row = row
            .cursor_pointer()
            .hover(move |s| s.text_color(hover_fg))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(on_click_action(
                handler,
                ComposerAction::ToggleProviderCollapse(slug.to_owned()),
            ))
            .child(div().min_w_0().truncate().child(label))
            .child(caret_wrap);
    } else {
        row = row.child(div().min_w_0().truncate().child(label));
    }
    row.when_some(warning, |el, warn| {
        el.child(
            div()
                .flex_none()
                .text_size(px(font_size::PORTAL_TYPE_MICRO_SIZE))
                .line_height(px(line_height_px::PORTAL_BREADCRUMB_LINE))
                .text_color(theme.status_warning())
                .whitespace_nowrap()
                .child(format!("\u{00b7} {warn}")),
        )
    })
    .when_some(chip, |el, c| {
        el.child(
            div()
                .ml_auto()
                .flex_none()
                // The chip is taller than the line. It arrives late, and must not move the list.
                .h(px(line_height_px::PORTAL_BREADCRUMB_LINE))
                .flex()
                .items_center()
                .pl(px(spacing::PORTAL_ICON_SIZE * 0.25))
                .child(build_provider_usage_chip(group_idx, c, theme)),
        )
    })
}

pub(crate) fn resolve_model_slug<'a>(state: &'a ComposerState, model: &'a ModelOption) -> &'a str {
    let pools = [
        (&state.available_models, &state.model_picker.available_slugs),
        (
            &state.searchable_models,
            &state.model_picker.searchable_slugs,
        ),
    ];
    for (models, slugs) in pools {
        if let Some(idx) = models.iter().position(|m| std::ptr::eq(m, model)) {
            if slugs.len() == models.len()
                && let Some(s) = slugs.get(idx).map(|s| s.trim()).filter(|s| !s.is_empty())
            {
                return s;
            }
            return model.provider.trim();
        }
    }
    model.provider.trim()
}

pub(crate) fn indexed_filtered(state: &ComposerState) -> (Vec<(usize, &ModelOption)>, bool) {
    let searchable = state.model_pool_is_searchable();
    let pool = state.model_pool();
    let rows = crate::menus::model_picker::filter_models_indexed(state, pool, searchable);
    (rows, searchable)
}

pub(crate) fn ordered_filtered(state: &ComposerState) -> Vec<&ModelOption> {
    if state.model_picker.has_custom_layout() {
        let plan = crate::menus::model_picker::model_picker_p2::build_visible_picker_plan(state);
        plan.favorites
            .into_iter()
            .chain(
                plan.groups
                    .into_iter()
                    .filter(|g| !g.collapsed)
                    .flat_map(|g| g.rows),
            )
            .map(|e| e.model)
            .collect()
    } else {
        crate::menus::model_picker::order_models_by_provider(&state.filtered_models())
    }
}

fn row_slug<'a>(slugs: &'a [String], idx: usize, m: &'a ModelOption) -> &'a str {
    slugs
        .get(idx)
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| m.provider.trim())
}

fn aligned_slugs<'a>(models: &[ModelOption], slugs: &'a [String]) -> &'a [String] {
    if slugs.len() == models.len() {
        slugs
    } else {
        &[]
    }
}

pub(crate) fn select_model_by_slug(
    state: &mut ComposerState,
    provider: Option<&str>,
    id: String,
) -> bool {
    let matches_slug = |m: &ModelOption, slug: &str| {
        m.id == id && provider.is_none_or(|p| slug.eq_ignore_ascii_case(p))
    };
    let matches_label = |m: &ModelOption| {
        m.id == id && provider.is_none_or(|p| m.provider.trim().eq_ignore_ascii_case(p))
    };
    let avail_s = aligned_slugs(&state.available_models, &state.model_picker.available_slugs);
    let search_s = aligned_slugs(
        &state.searchable_models,
        &state.model_picker.searchable_slugs,
    );
    let by_slug = state
        .available_models
        .iter()
        .enumerate()
        .any(|(i, m)| matches_slug(m, row_slug(avail_s, i, m)))
        || state
            .searchable_models
            .iter()
            .enumerate()
            .any(|(i, m)| matches_slug(m, row_slug(search_s, i, m)));
    let is_hit = |i: usize, m: &ModelOption, slugs: &[String]| {
        if by_slug {
            matches_slug(m, row_slug(slugs, i, m))
        } else {
            matches_label(m)
        }
    };
    let Some(display) = state
        .available_models
        .iter()
        .enumerate()
        .find(|&(i, m)| is_hit(i, m, avail_s))
        .or_else(|| {
            state
                .searchable_models
                .iter()
                .enumerate()
                .find(|&(i, m)| is_hit(i, m, search_s))
        })
        .map(|(_, m)| m.display_name.clone())
    else {
        return false;
    };
    for (i, m) in state.available_models.iter_mut().enumerate() {
        m.is_selected = is_hit(i, m, avail_s);
    }
    for (i, m) in state.searchable_models.iter_mut().enumerate() {
        m.is_selected = is_hit(i, m, search_s);
    }
    state.model_id = id;
    state.model_display = display;
    state.model_filter.clear();
    state.reset_model_menu_transient();
    state.open_menu = crate::model::ComposerMenu::None;
    true
}
