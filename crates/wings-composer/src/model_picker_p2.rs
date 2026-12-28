//! Phase 2 model-picker state, actions, unified keyed row sequence, sort/filter
//! logic, folded substring match highlighting, and capability-gated effort options.
//!
//! Aligned with `6ecdb1f`:
//! - `apps/desktop/src/app/shell/model-picker/filter-state.ts`
//! - `apps/desktop/src/app/shell/model-catalog-menu.tsx`
//! - `apps/desktop/src/app/shell/model-edit-submenu.tsx`
//! - `apps/desktop/src/lib/text.ts` (`searchFold`, `foldIncludes`)

use std::collections::{BTreeMap, BTreeSet, HashSet};

use wings_protocol::core::model_label::picker_provider_display_name;
use wings_protocol::core::picker_usage::is_valid_custom_model_slug;

use crate::menus::model_picker_render::{
    ProviderGroup, VisibleModelEntry, partition_picker_rows, select_model_action_with_slug,
};
use crate::model::model_picker_usage::{ModelRowMeta, picker_model_key};
use crate::model::{ComposerAction, ComposerState, EffortLevel, ModelOption};

/// Narrow header switch threshold (`<= 360px` content width).
pub const MODEL_PICKER_NARROW_WIDTH_PX: f32 = 360.0;

/// Sort mode for the model picker's Filter popover (`filter-state.ts`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ModelPickerSort {
    #[default]
    Alphabetical,
    Recent,
    Coding,
    Everyday,
}

/// Semantic tone for a per-model trailing tag (`free`, multiplier, reset).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ModelRowTagTone {
    #[default]
    Neutral,
    Success,
    Warning,
    Danger,
}

/// One persisted user-added custom model (`hermes.desktop.custom-models`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct CustomModelEntry {
    pub provider: String,
    pub model: String,
}

/// One persisted recently selected model (`hermes.desktop.modelPicker.recents.v1`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct RecentModelEntry {
    pub key: String,
    pub at_ms: u64,
}

/// Provider row split to the top of the picker when `reauth_required` is set.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct ExpiredProviderRow {
    pub slug: String,
    pub name: String,
    pub email: Option<String>,
}

/// Optional per-provider group notices (Nous paused warning, limit/basis lines,
/// and curated recommended family IDs for `Recommended` / `Other models` split).
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct ProviderGroupNotice {
    pub warning: Option<String>,
    pub limit_line: Option<String>,
    pub limit_is_wait: bool,
    pub basis_line: Option<String>,
    pub recommended_ids: Vec<String>,
}

/// Capability-gated options and saved preset for one model family row submenu.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct RowEditCaps {
    pub reasoning: bool,
    pub can_disable_reasoning: bool,
    pub effort_levels: Vec<EffortLevel>,
    /// A nonempty declaration can filter down to zero recognized levels.
    pub effort_levels_declared: bool,
    pub persistent_supported: bool,
    pub fast_param: bool,
    pub ultrafast: bool,
    pub daybreak: bool,
    pub fast_variant_id: Option<String>,
    pub context_variant_id: Option<String>,
    pub context_tokens: Option<u64>,
    pub saved_effort: Option<String>,
    pub saved_service_tier: Option<String>,
}

impl RowEditCaps {
    pub(crate) fn uncatalogued() -> Self {
        Self {
            reasoning: true,
            can_disable_reasoning: true,
            ..Self::default()
        }
    }

    /// An absent ladder offers the standard levels; a declared one is restrictive.
    pub fn declared_effort_choices(&self) -> Vec<EffortLevel> {
        if !self.reasoning {
            return Vec::new();
        }
        let all = !self.effort_levels_declared && self.effort_levels.is_empty();
        EffortLevel::ALL
            .into_iter()
            .chain(self.persistent_supported.then_some(EffortLevel::Persistent))
            .filter(|level| all || self.effort_levels.contains(level))
            .collect()
    }

    /// Returns `true` when this row exposes at least one option or effort control.
    pub fn has_any_control(&self) -> bool {
        (self.reasoning && self.can_disable_reasoning)
            || self.fast_param
            || self.ultrafast
            || self.daybreak
            || self.fast_variant_id.is_some()
            || self.context_variant_id.is_some()
            || !self.declared_effort_choices().is_empty()
    }
}

/// Partial update to a model row's reasoning effort / speed / context toggles.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct RowPresetPatch {
    pub effort: Option<Option<String>>,
    pub service_tier: Option<Option<String>>,
    pub thinking: Option<bool>,
    pub daybreak: Option<bool>,
    pub extended_context: Option<bool>,
    pub fast_variant: Option<bool>,
}

/// Queued row-level preset edit drained by `picker_usage_glue`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct PendingPresetWrite {
    pub provider: String,
    pub id: String,
    pub active: bool,
    pub patch: RowPresetPatch,
}

/// Host-side persistence/RPC effects queued by `ComposerState::apply_action`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct PickerPendingEffects {
    pub presets: Vec<PendingPresetWrite>,
    pub custom_saves: Vec<CustomModelEntry>,
    pub visibility_save: Option<Vec<String>>,
    pub visibility_reset: bool,
    pub follow_default: bool,
    pub reconnect_provider: Option<String>,
}

impl PickerPendingEffects {
    pub fn is_empty(&self) -> bool {
        self.presets.is_empty()
            && self.custom_saves.is_empty()
            && self.visibility_save.is_none()
            && !self.visibility_reset
            && !self.follow_default
            && self.reconnect_provider.is_none()
    }
}

/// Phase 2 model-picker actions handled via `ComposerAction::Picker`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PickerAction {
    ToggleProviderMenu,
    ToggleFavoritesOnly,
    SetSort(ModelPickerSort),
    ToggleBenchmarkHelp,
    OpenSubmenu(String),
    ToggleSubmenu(String),
    CloseSubmenu,
    OpenActiveSubmenu,
    ToggleActiveFavorite,
    SetRowPreset {
        provider: String,
        id: String,
        active: bool,
        patch: RowPresetPatch,
    },
    ToggleCustomEntry,
    SelectCustomProvider(String),
    SubmitCustomModel {
        provider: String,
        id: String,
    },
    CancelCustomEntry,
    ToggleEditMode,
    ToggleModelVisibility {
        provider: String,
        id: String,
    },
    ResetVisibility,
    FollowDefaultModel,
    ReconnectProvider(String),
}

/// Phase 2 transient and projection-backed fields embedded in `ModelPickerState`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModelPickerExtras {
    pub sort: ModelPickerSort,
    pub favorites_only: bool,
    pub provider_menu_open: bool,
    pub benchmark_help_open: bool,
    pub recent_models: Vec<RecentModelEntry>,
    pub custom_models: Vec<CustomModelEntry>,
    pub custom_entry_open: bool,
    pub custom_provider: Option<String>,
    pub edit_mode: bool,
    /// Raw working visible keys (`slug_lower::id`, preserving `slug_lower::` hide-all sentinels).
    pub visible_keys: BTreeSet<String>,
    pub expired_providers: Vec<ExpiredProviderRow>,
    pub provider_notices: BTreeMap<String, ProviderGroupNotice>,
    pub row_caps: BTreeMap<String, RowEditCaps>,
    pub can_follow_default: bool,
    /// The picker shows a resolved target distinct from the session’s serving pair.
    pub current_is_stand_in: bool,
    pub open_submenu_key: Option<String>,
    pub active_row_key: Option<String>,
    pub active_row_cursor: Option<usize>,
    pub narrow_header_override: Option<bool>,
    pub active_effort_requested: Option<String>,
    pub active_effort_wire: Option<String>,
    pub active_service_tier: Option<String>,
    pub daybreak_enabled: bool,
    pub default_effort: String,
    pub hide_local_models: bool,
    pub local: crate::local_models::LocalModels,
    pub exclude_moa: bool,
    pub pending_effects: PickerPendingEffects,
}

impl ModelPickerExtras {
    /// Missing capability records differ from a route that explicitly offers no options.
    pub fn options_for(&self, key: &str) -> std::borrow::Cow<'_, RowEditCaps> {
        use std::borrow::Cow;
        self.row_caps
            .get(key)
            .map_or_else(|| Cow::Owned(RowEditCaps::uncatalogued()), Cow::Borrowed)
    }

    /// Clears transient sub-overlays when dismissing or re-scoping the picker.
    pub fn reset_transient(&mut self) {
        self.provider_menu_open = false;
        self.benchmark_help_open = false;
        self.open_submenu_key = None;
        self.custom_entry_open = false;
        self.edit_mode = false;
        self.active_row_key = None;
        self.active_row_cursor = None;
    }

    /// Returns `true` when any Phase 2 filter/sort/mode differs from resting defaults.
    pub fn has_non_default_layout(&self) -> bool {
        self.favorites_only
            || self.sort != ModelPickerSort::Alphabetical
            || self.edit_mode
            || self.custom_entry_open
            || !self.expired_providers.is_empty()
            || !self.provider_notices.is_empty()
    }
}

/// Discriminant for one row in the unified keyed picker sequence.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum VisiblePickerRowKind {
    Reauth {
        slug: String,
        name: String,
        email: Option<String>,
    },
    Family {
        slug: String,
        id: String,
        favorite: bool,
    },
    Custom {
        slug: String,
        provider_name: String,
        model_id: String,
    },
}

/// One stable keyed row shared by painting, arrows, `Enter`, `Shift+Enter`, and `Right`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VisiblePickerRow {
    pub key: String,
    pub kind: VisiblePickerRowKind,
}

/// Unified render + keyboard plan computed once from `ComposerState`.
pub(crate) struct PickerPlan<'a> {
    pub expired: Vec<&'a ExpiredProviderRow>,
    pub favorites: Vec<VisibleModelEntry<'a>>,
    pub groups: Vec<ProviderGroup<'a>>,
    pub custom_slug: Option<String>,
    pub custom_targets: Vec<(String, String)>,
    pub rows: Vec<VisiblePickerRow>,
    pub opens_at_top: bool,
    pub searching: bool,
    pub edit_mode: bool,
}

/// Eligible non-MoA `(slug, display_name)` targets for adding a custom model slug.
pub fn custom_slug_targets(state: &ComposerState) -> Vec<(String, String)> {
    let mp = &state.model_picker;
    let mut seen = BTreeSet::<String>::new();
    let mut out = Vec::<(String, String)>::new();
    let pools = [
        (&state.available_models, &mp.available_slugs),
        (&state.searchable_models, &mp.searchable_slugs),
    ];
    for (models, slugs) in pools {
        let aligned = slugs.len() == models.len();
        for (i, m) in models.iter().enumerate() {
            let slug = if aligned {
                slugs[i].trim()
            } else {
                m.provider.trim()
            };
            let lc = slug.to_ascii_lowercase();
            if lc.is_empty() || lc == "moa" || !seen.insert(lc) {
                continue;
            }
            let name = if m.provider.trim().is_empty() {
                picker_provider_display_name(slug).to_owned()
            } else {
                m.provider.trim().to_owned()
            };
            out.push((slug.to_owned(), name));
        }
    }
    if let Some(pref) = mp
        .p2
        .custom_provider
        .as_deref()
        .or_else(|| {
            state
                .available_models
                .iter()
                .find(|m| m.is_selected)
                .map(|m| state.slug_for_model(m))
        })
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && let Some(pos) = out.iter().position(|(s, _)| s.eq_ignore_ascii_case(pref))
    {
        let item = out.remove(pos);
        out.insert(0, item);
    }
    out
}

fn rank_for(meta: Option<&ModelRowMeta>, sort: ModelPickerSort) -> Option<u32> {
    match sort {
        ModelPickerSort::Coding => meta.and_then(|m| m.coding_rank_milli),
        ModelPickerSort::Everyday => meta.and_then(|m| m.everyday_rank_milli),
        ModelPickerSort::Alphabetical | ModelPickerSort::Recent => None,
    }
}

fn sort_entries(entries: &mut [VisibleModelEntry<'_>], state: &ComposerState) {
    let mp = &state.model_picker;
    match mp.p2.sort {
        ModelPickerSort::Alphabetical => {}
        ModelPickerSort::Recent => {
            if mp.p2.recent_models.is_empty() {
                return;
            }
            entries.sort_by(|a, b| {
                let ka = picker_model_key(a.slug, &a.model.id);
                let kb = picker_model_key(b.slug, &b.model.id);
                let pa = mp.p2.recent_models.iter().position(|r| r.key == ka);
                let pb = mp.p2.recent_models.iter().position(|r| r.key == kb);
                match (pa, pb) {
                    (Some(x), Some(y)) => x.cmp(&y),
                    (Some(_), None) => std::cmp::Ordering::Less,
                    (None, Some(_)) => std::cmp::Ordering::Greater,
                    (None, None) => a
                        .model
                        .id
                        .to_ascii_lowercase()
                        .cmp(&b.model.id.to_ascii_lowercase()),
                }
            });
        }
        sort @ (ModelPickerSort::Coding | ModelPickerSort::Everyday) => {
            let any_ranked = entries
                .iter()
                .any(|e| rank_for(mp.meta_for(e.slug, &e.model.id), sort).is_some());
            if !any_ranked {
                return;
            }
            entries.sort_by(|a, b| {
                let ra = rank_for(mp.meta_for(a.slug, &a.model.id), sort);
                let rb = rank_for(mp.meta_for(b.slug, &b.model.id), sort);
                match (ra, rb) {
                    (Some(x), Some(y)) => x.cmp(&y).then_with(|| {
                        a.model
                            .id
                            .to_ascii_lowercase()
                            .cmp(&b.model.id.to_ascii_lowercase())
                    }),
                    (Some(_), None) => std::cmp::Ordering::Less,
                    (None, Some(_)) => std::cmp::Ordering::Greater,
                    (None, None) => a
                        .model
                        .id
                        .to_ascii_lowercase()
                        .cmp(&b.model.id.to_ascii_lowercase()),
                }
            });
        }
    }
}

#[cfg(test)]
std::thread_local! {
    static EDIT_CAP_SCANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn reset_edit_cap_scans() {
    EDIT_CAP_SCANS.with(|c| c.set(0));
}

#[cfg(test)]
pub(crate) fn edit_cap_scans() -> usize {
    EDIT_CAP_SCANS.with(std::cell::Cell::get)
}

fn collect_edit_sibling_keys(row_caps: &BTreeMap<String, RowEditCaps>) -> HashSet<String> {
    let mut siblings = HashSet::new();
    for (key, caps) in row_caps {
        #[cfg(test)]
        EDIT_CAP_SCANS.with(|c| c.set(c.get() + 1));
        let Some((cap_slug, cap_id)) = key.split_once("::") else {
            continue;
        };
        for sib in [
            caps.fast_variant_id.as_deref(),
            caps.context_variant_id.as_deref(),
        ]
        .into_iter()
        .flatten()
        {
            if !sib.is_empty() && sib != cap_id {
                siblings.insert(picker_model_key(cap_slug, sib));
            }
        }
    }
    siblings
}

/// Builds the single canonical keyed row plan used by painting and keyboard navigation.
pub(crate) fn build_visible_picker_plan(state: &ComposerState) -> PickerPlan<'_> {
    let mp = &state.model_picker;
    let p2 = &mp.p2;
    let trimmed = state.model_filter.trim();
    let searching = !trimmed.is_empty();
    let edit_mode = p2.edit_mode;
    let active_prov = state
        .model_provider_filter
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let expired: Vec<&ExpiredProviderRow> = if edit_mode {
        Vec::new()
    } else {
        p2.expired_providers
            .iter()
            .filter(|e| active_prov.is_none_or(|p| e.slug.eq_ignore_ascii_case(p)))
            .filter(|e| {
                !searching
                    || !folded_match_ranges(&e.name, trimmed).is_empty()
                    || !folded_match_ranges(&e.slug, trimmed).is_empty()
            })
            .collect()
    };

    let (mut filtered, pool_is_searchable) = if p2.custom_entry_open && !searching {
        (Vec::new(), false)
    } else {
        state.indexed_filtered_models()
    };
    if p2.favorites_only && !edit_mode {
        let pool_len = state.model_pool().len();
        filtered.retain(|&(idx, m)| {
            let slug = mp.slug_at(idx, pool_len, pool_is_searchable, m);
            mp.is_favorite(slug, &m.id)
        });
    }
    if edit_mode && pool_is_searchable {
        let siblings = collect_edit_sibling_keys(&mp.p2.row_caps);
        let mut seen = HashSet::<String>::new();
        let pool_len = state.model_pool().len();
        filtered.retain(|&(idx, m)| {
            let slug = mp.slug_at(idx, pool_len, true, m);
            let key = picker_model_key(slug, &m.id);
            !siblings.contains(&key) && seen.insert(key)
        });
    }

    let (mut favorites, mut groups) = partition_picker_rows(state, &filtered, pool_is_searchable);
    if edit_mode && !favorites.is_empty() {
        let taken = std::mem::take(&mut favorites);
        for entry in taken {
            if let Some(g) = groups
                .iter_mut()
                .find(|g| g.slug.eq_ignore_ascii_case(entry.slug))
            {
                g.rows.push(entry);
            } else {
                groups.push(ProviderGroup {
                    slug: entry.slug,
                    display: entry.model.provider.trim(),
                    collapsed: false,
                    rows: vec![entry],
                });
            }
        }
    }
    if edit_mode {
        for g in &mut groups {
            g.collapsed = false;
        }
    } else {
        sort_entries(&mut favorites, state);
        for g in &mut groups {
            if !g.collapsed {
                sort_entries(&mut g.rows, state);
                if !searching
                    && p2.sort == ModelPickerSort::Alphabetical
                    && let Some(n) = p2.provider_notices.get(&g.slug.trim().to_ascii_lowercase())
                    && !n.recommended_ids.is_empty()
                {
                    let rec = &n.recommended_ids;
                    g.rows
                        .sort_by_key(|e| usize::from(!rec.iter().any(|r| r == &e.model.id)));
                }
            }
        }
    }

    let custom_targets = custom_slug_targets(state);
    let custom_slug = if !edit_mode
        && is_valid_custom_model_slug(trimmed)
        && !custom_targets.is_empty()
        && (p2.custom_entry_open || (mp.slug_grouped && trimmed.contains('/')))
    {
        Some(trimmed.to_owned())
    } else {
        None
    };

    let mut rows = Vec::new();
    for e in &expired {
        rows.push(VisiblePickerRow {
            key: format!("reauth:{}", e.slug.to_ascii_lowercase()),
            kind: VisiblePickerRowKind::Reauth {
                slug: e.slug.clone(),
                name: e.name.clone(),
                email: e.email.clone(),
            },
        });
    }
    for e in &favorites {
        rows.push(VisiblePickerRow {
            key: picker_model_key(e.slug, &e.model.id),
            kind: VisiblePickerRowKind::Family {
                slug: e.slug.to_owned(),
                id: e.model.id.clone(),
                favorite: true,
            },
        });
    }
    for g in &groups {
        if g.collapsed {
            continue;
        }
        for e in &g.rows {
            rows.push(VisiblePickerRow {
                key: picker_model_key(e.slug, &e.model.id),
                kind: VisiblePickerRowKind::Family {
                    slug: e.slug.to_owned(),
                    id: e.model.id.clone(),
                    favorite: mp.is_favorite(e.slug, &e.model.id),
                },
            });
        }
    }
    if let Some(ref slug_id) = custom_slug {
        for (prov_slug, prov_name) in &custom_targets {
            rows.push(VisiblePickerRow {
                key: format!("custom:{}", prov_slug.to_ascii_lowercase()),
                kind: VisiblePickerRowKind::Custom {
                    slug: prov_slug.clone(),
                    provider_name: prov_name.clone(),
                    model_id: slug_id.clone(),
                },
            });
        }
    }
    let opens_at_top = !expired.is_empty() || !p2.provider_notices.is_empty();
    PickerPlan {
        expired,
        favorites,
        groups,
        custom_slug,
        custom_targets,
        rows,
        opens_at_top,
        searching,
        edit_mode,
    }
}

/// Returns the flat keyed row sequence (`VisiblePickerRow`) for `state`.
pub fn visible_picker_rows(state: &ComposerState) -> Vec<VisiblePickerRow> {
    build_visible_picker_plan(state).rows
}

/// Resolves the action for a model row using its canonical slug and preserving
/// any active collapsed variant ID (e.g. `-900k`) when `model.is_selected`.
pub(crate) fn resolve_row_select_action(
    state: &ComposerState,
    slug: &str,
    model: &ModelOption,
) -> ComposerAction {
    let id = row_route_id(state, slug, model);
    if id == model.id {
        return select_model_action_with_slug(slug, model);
    }
    let id = id.to_owned();
    match slug.trim() {
        "" => ComposerAction::SelectModel(id),
        provider => ComposerAction::SelectModelFrom {
            provider: provider.into(),
            id,
        },
    }
}

pub(crate) fn row_route_id<'a>(
    state: &'a ComposerState,
    slug: &str,
    model: &'a ModelOption,
) -> &'a str {
    if model.is_selected
        && let Some(variant) = state
            .model_picker
            .meta_for(slug, &model.id)
            .and_then(|m| m.active_variant_id.as_deref())
            .filter(|id| !id.is_empty())
    {
        return variant;
    }
    &model.id
}

/// Resolves the highlighted row index in `plan.rows`.
pub(crate) fn active_plan_index(state: &ComposerState, plan: &PickerPlan<'_>) -> Option<usize> {
    if plan.rows.is_empty() {
        return None;
    }
    if state.model_cursor == state.model_picker.p2.active_row_cursor
        && let Some(ref key) = state.model_picker.p2.active_row_key
    {
        return plan.rows.iter().position(|r| &r.key == key);
    }
    if let Some(cursor) = state.model_cursor.filter(|&i| i < plan.rows.len()) {
        return Some(cursor);
    }
    if plan.searching
        || state.model_provider_filter.is_some()
        || state.model_picker.p2.favorites_only
        || plan.custom_slug.is_some()
    {
        return Some(0);
    }
    let has_explicit = state.has_explicit_model_selection();
    plan.families()
        .position(|entry| state.is_model_selected_with(entry.model, has_explicit))
        .map(|idx| idx + plan.expired.len())
}

impl PickerPlan<'_> {
    pub(crate) fn families(&self) -> impl Iterator<Item = &VisibleModelEntry<'_>> {
        self.favorites.iter().chain(
            self.groups
                .iter()
                .filter(|g| !g.collapsed)
                .flat_map(|g| &g.rows),
        )
    }
}

/// Returns the primary (and optional follow-up) action for `idx` in `plan`.
pub(crate) fn plan_row_actions(
    state: &ComposerState,
    plan: &PickerPlan<'_>,
    idx: usize,
) -> Option<(ComposerAction, Option<ComposerAction>)> {
    match &plan.rows.get(idx)?.kind {
        VisiblePickerRowKind::Reauth { slug, .. } => Some((
            ComposerAction::Picker(PickerAction::ReconnectProvider(slug.clone())),
            None,
        )),
        VisiblePickerRowKind::Custom { slug, model_id, .. } => Some((
            ComposerAction::Picker(PickerAction::SubmitCustomModel {
                provider: slug.clone(),
                id: model_id.clone(),
            }),
            Some(ComposerAction::SelectModelFrom {
                provider: slug.clone(),
                id: model_id.clone(),
            }),
        )),
        VisiblePickerRowKind::Family { slug, id, .. } => {
            let entry = plan
                .families()
                .find(|e| e.slug.eq_ignore_ascii_case(slug) && e.model.id == *id)?;
            let p2 = &state.model_picker.p2;
            let first = if plan.edit_mode {
                ComposerAction::Picker(PickerAction::ToggleModelVisibility {
                    provider: entry.slug.to_owned(),
                    id: entry.model.id.clone(),
                })
            } else if state.open_menu == crate::model::ComposerMenu::Model
                && entry.model.is_selected
                && !(p2.current_is_stand_in && (plan.searching || state.model_cursor.is_some()))
            {
                // Enter on the checked family is dismissal, not an explicit draft pick.
                ComposerAction::DismissMenu
            } else {
                resolve_row_select_action(state, entry.slug, entry.model)
            };
            Some((first, None))
        }
    }
}

/// Returns the `ComposerAction` for the currently highlighted row in `plan`.
pub(crate) fn active_plan_action(state: &ComposerState) -> Option<ComposerAction> {
    let (first, second) = active_plan_actions(state)?;
    Some(second.unwrap_or(first))
}

/// Returns the primary (and optional follow-up) action for the highlighted row.
pub(crate) fn active_plan_actions(
    state: &ComposerState,
) -> Option<(ComposerAction, Option<ComposerAction>)> {
    let plan = build_visible_picker_plan(state);
    let idx = active_plan_index(state, &plan)?;
    plan_row_actions(state, &plan, idx)
}

/// Moves the keyed picker cursor by `delta`, wrapping around `plan.rows`.
pub(crate) fn apply_move_cursor(state: &mut ComposerState, delta: isize) -> bool {
    actions::move_cursor(state, delta, |_, _, _| {})
}

#[path = "model_picker_p2_actions.rs"]
mod actions;
#[path = "model_picker_live.rs"]
pub(crate) mod live;
#[cfg(test)]
pub(crate) use actions::{active_model_index_with_hint, take_active_action_hint};
pub(crate) use actions::{
    active_submenu_key, apply_model_filter_action, apply_picker_action, build_highlighted_label,
    escape_sub_overlay_action, picker_action_closes_menu,
};
pub use actions::{
    compute_effective_visible_keys, folded_match_ranges, is_visibility_sentinel,
    resolve_visible_keys, strip_visibility_sentinels,
};
