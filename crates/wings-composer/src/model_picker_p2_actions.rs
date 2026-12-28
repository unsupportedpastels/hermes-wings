//! Phase 2 model-picker action transitions, single-shot live-key hint, and
//! Unicode-safe folded substring match highlighting.

#[cfg(test)]
use std::cell::RefCell;
use std::ops::Range;

use gpui::{HighlightStyle, Hsla, StyledText};
use wings_protocol::core::picker_usage::is_valid_custom_model_slug;

use super::{
    CustomModelEntry, PendingPresetWrite, PickerAction, PickerPlan, RowEditCaps,
    VisiblePickerRowKind, active_plan_index, build_visible_picker_plan, custom_slug_targets,
};
#[cfg(test)]
use crate::model::ModelOption;
use crate::model::model_picker_usage::picker_model_key;
use crate::model::{ComposerAction, ComposerMenu, ComposerState};

#[cfg(test)]
struct ActiveActionHint {
    ptr: usize,
    provider: String,
    id: String,
    display_name: String,
    action: ComposerAction,
}

#[cfg(test)]
thread_local! {
    static ACTIVE_ACTION_HINT: RefCell<Option<ActiveActionHint>> = const { RefCell::new(None) };
}

#[cfg(test)]
fn raw_select_action(model: &ModelOption) -> ComposerAction {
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

/// Consumes a single-shot slug/variant-disambiguated action recorded by
/// `active_model_index_with_hint` for test helpers.
#[cfg(test)]
pub(crate) fn take_active_action_hint(model: &ModelOption) -> Option<ComposerAction> {
    let hint = ACTIVE_ACTION_HINT.with(|slot| slot.borrow_mut().take())?;
    let ptr = (model as *const ModelOption) as usize;
    (hint.ptr == ptr
        && hint.provider == model.provider
        && hint.id == model.id
        && hint.display_name == model.display_name)
        .then_some(hint.action)
}

/// Resolves the active index in `ordered` against the keyed visible plan and records a
/// single-shot hint when the resolved action differs from `(model.provider.trim(), model.id)`.
#[cfg(test)]
pub(crate) fn active_model_index_with_hint(
    state: &ComposerState,
    ordered: &[&ModelOption],
) -> Option<usize> {
    ACTIVE_ACTION_HINT.with(|slot| *slot.borrow_mut() = None);
    if ordered.is_empty() {
        return None;
    }
    let idx = if state.model_picker.has_custom_layout()
        && (!state.available_models.is_empty() || !state.searchable_models.is_empty())
    {
        let plan = build_visible_picker_plan(state);
        let pos = active_plan_index(state, &plan)?;
        match &plan.rows[pos].kind {
            VisiblePickerRowKind::Family { slug, id, .. } => ordered
                .iter()
                .position(|m| state.slug_for_model(m).eq_ignore_ascii_case(slug) && m.id == *id),
            VisiblePickerRowKind::Reauth { .. } | VisiblePickerRowKind::Custom { .. } => None,
        }
    } else if state.model_cursor == state.model_picker.p2.active_row_cursor
        && let Some(ref key) = state.model_picker.p2.active_row_key
    {
        ordered
            .iter()
            .position(|m| picker_model_key(state.slug_for_model(m), &m.id) == *key)
    } else if let Some(cursor) = state.model_cursor.filter(|&i| i < ordered.len()) {
        Some(cursor)
    } else if !state.model_filter.trim().is_empty() || state.model_provider_filter.is_some() {
        Some(0)
    } else {
        ordered
            .iter()
            .position(|model| model.is_selected)
            .or_else(|| {
                if state.model_id.is_empty() || state.has_explicit_model_selection() {
                    return None;
                }
                ordered.iter().position(|model| model.id == state.model_id)
            })
    }?;
    if let Some(&model) = ordered.get(idx) {
        let resolved = if state.model_picker.p2.edit_mode {
            ComposerAction::Picker(PickerAction::ToggleModelVisibility {
                provider: state.slug_for_model(model).to_owned(),
                id: model.id.clone(),
            })
        } else {
            state.select_model_action_for(model)
        };
        if resolved != raw_select_action(model) {
            let hint = ActiveActionHint {
                ptr: (model as *const ModelOption) as usize,
                provider: model.provider.clone(),
                id: model.id.clone(),
                display_name: model.display_name.clone(),
                action: resolved,
            };
            ACTIVE_ACTION_HINT.with(|slot| *slot.borrow_mut() = Some(hint));
        }
    }
    Some(idx)
}

fn format_preset_chips(effort: Option<&str>, tier: Option<&str>) -> Vec<String> {
    let mut chips = Vec::new();
    if let Some(eff) = effort.filter(|s| !s.is_empty()) {
        chips.push(eff.to_ascii_uppercase());
    }
    match tier {
        Some("ultrafast") => chips.push("ULTRAFAST".to_owned()),
        Some("priority") => chips.push("FAST".to_owned()),
        _ => {}
    }
    chips
}

impl PickerPlan<'_> {
    pub(crate) fn has_submenu(&self, key: &str) -> bool {
        !self.edit_mode
            && self.rows.iter().any(|row| {
                row.key == key && matches!(row.kind, VisiblePickerRowKind::Family { .. })
            })
    }
}

pub(crate) fn active_submenu_key(state: &ComposerState) -> Option<String> {
    if state.model_picker.p2.edit_mode {
        return None;
    }
    let plan = build_visible_picker_plan(state);
    let row = &plan.rows[active_plan_index(state, &plan)?];
    matches!(row.kind, VisiblePickerRowKind::Family { .. }).then(|| row.key.clone())
}

pub(super) fn move_cursor(
    state: &mut ComposerState,
    delta: isize,
    mut visit: impl FnMut(&ComposerState, &PickerPlan<'_>, usize),
) -> bool {
    let plan = build_visible_picker_plan(state);
    let len = plan.rows.len();
    if len == 0 {
        let p2 = &mut state.model_picker.p2;
        p2.active_row_cursor = None;
        return state.model_cursor.take().is_some() | p2.active_row_key.take().is_some();
    }
    if delta == 0 {
        return false;
    }
    let current = active_plan_index(state, &plan);
    let len_i = len as isize;
    let next = match current {
        Some(idx) => (idx + delta.rem_euclid(len_i) as usize) % len,
        None if delta > 0 => (delta - 1).rem_euclid(len_i) as usize,
        None => delta.rem_euclid(len_i) as usize,
    };
    visit(state, &plan, next);
    let next_key = plan.rows[next].key.clone();
    state.model_cursor = Some(next);
    state.model_picker.p2.active_row_key = Some(next_key);
    state.model_picker.p2.active_row_cursor = Some(next);
    current != Some(next)
}

fn clear_active_row(state: &mut ComposerState) {
    state.model_cursor = None;
    state.model_picker.p2.active_row_key = None;
    state.model_picker.p2.active_row_cursor = None;
}

/// Applies model-picker filter and selection actions to `state`, returning
/// `true` when any field changed.
pub(crate) fn apply_model_filter_action(state: &mut ComposerState, action: ComposerAction) -> bool {
    use ComposerAction as CA;
    let had_mode = |s: &ComposerState| {
        let p = &s.model_picker.p2;
        p.edit_mode || p.custom_entry_open || p.open_submenu_key.is_some()
    };
    let mut notify_view = false;
    let changed = match action {
        CA::SetModelFilter(filter)
            if state.model_filter == filter && !state.model_filter_selected =>
        {
            return false;
        }
        CA::SetModelFilter(filter) => {
            let p2 = &mut state.model_picker.p2;
            notify_view = state.model_filter != filter || p2.open_submenu_key.is_some();
            state.model_filter = filter;
            state.model_filter_selected = false;
            p2.open_submenu_key = None;
            clear_active_row(state);
            true
        }
        CA::ToggleModelFilter => {
            state.model_filter_open = !state.model_filter_open;
            state.model_filter_selected = false;
            if state.model_filter_open {
                state.model_picker.p2.provider_menu_open = false;
                notify_view = state.model_picker.p2.open_submenu_key.take().is_some();
            }
            true
        }
        CA::SetModelProviderFilter(provider) => {
            let next = crate::menus::model_picker::normalize_provider_filter(provider);
            let p2 = &state.model_picker.p2;
            let changed = state.model_provider_filter != next
                || state.model_filter_open
                || p2.provider_menu_open
                || state.model_filter_selected
                || state.model_cursor.is_some();
            notify_view = changed || had_mode(state);
            state.model_provider_filter = next;
            state.reset_model_menu_transient();
            changed
        }
        CA::ClearModelFilters => {
            let p2 = &state.model_picker.p2;
            let changed = !state.model_filter.is_empty()
                || state.model_provider_filter.is_some()
                || state.model_filter_open
                || p2.provider_menu_open
                || p2.favorites_only
                || p2.sort != super::ModelPickerSort::Alphabetical
                || state.model_filter_selected
                || state.model_cursor.is_some();
            notify_view = changed || had_mode(state);
            state.model_filter.clear();
            state.model_provider_filter = None;
            state.model_picker.p2.favorites_only = false;
            state.model_picker.p2.sort = super::ModelPickerSort::Alphabetical;
            state.reset_model_menu_transient();
            changed
        }
        CA::SelectAllModelFilter => {
            let next = !state.model_filter.is_empty();
            std::mem::replace(&mut state.model_filter_selected, next) != next
        }
        _ => false,
    };
    if notify_view {
        crate::model_search::Options::note_view_changed();
    }
    changed
}

/// Applies a Phase 2 [`PickerAction`] to `state`, returning `true` when mutated.
pub(crate) fn apply_picker_action(state: &mut ComposerState, action: PickerAction) -> bool {
    let notify_view = !matches!(action, PickerAction::ToggleBenchmarkHelp);
    let changed = apply_picker_action_inner(state, action);
    if changed && notify_view {
        crate::model_search::Options::note_view_changed();
    }
    changed
}

fn apply_picker_action_inner(state: &mut ComposerState, action: PickerAction) -> bool {
    use PickerAction as PA;
    match action {
        PA::ToggleProviderMenu => {
            let next = !state.model_picker.p2.provider_menu_open;
            state.model_picker.p2.provider_menu_open = next;
            if next {
                state.model_filter_open = false;
                state.model_picker.p2.benchmark_help_open = false;
                state.model_picker.p2.open_submenu_key = None;
            }
            true
        }
        PA::ToggleFavoritesOnly => {
            state.model_picker.p2.favorites_only = !state.model_picker.p2.favorites_only;
            clear_active_row(state);
            true
        }
        PA::SetSort(sort) => {
            if state.model_picker.p2.sort == sort {
                return false;
            }
            state.model_picker.p2.sort = sort;
            clear_active_row(state);
            true
        }
        PA::ToggleBenchmarkHelp => {
            state.model_picker.p2.benchmark_help_open = !state.model_picker.p2.benchmark_help_open;
            true
        }
        PA::ToggleSubmenu(key)
            if state.model_picker.p2.open_submenu_key.as_deref() == Some(&key) =>
        {
            state.model_picker.p2.open_submenu_key = None;
            true
        }
        PA::OpenSubmenu(key) | PA::ToggleSubmenu(key) => {
            if state.open_menu != ComposerMenu::Model
                || state.model_filter_open
                || state.model_picker.p2.provider_menu_open
                || state.model_picker.p2.open_submenu_key.as_deref() == Some(&key)
                || !build_visible_picker_plan(state).has_submenu(&key)
            {
                return false;
            }
            state.model_picker.p2.open_submenu_key = Some(key);
            true
        }
        PA::CloseSubmenu => state.model_picker.p2.open_submenu_key.take().is_some(),
        PA::OpenActiveSubmenu => {
            let Some(key) = active_submenu_key(state) else {
                return false;
            };
            state.model_picker.p2.active_row_key = Some(key.clone());
            state.model_picker.p2.active_row_cursor = state.model_cursor;
            state.model_picker.p2.open_submenu_key = Some(key);
            true
        }
        PA::ToggleActiveFavorite => {
            let plan = build_visible_picker_plan(state);
            let Some(idx) = active_plan_index(state, &plan) else {
                return false;
            };
            let VisiblePickerRowKind::Family { slug, id, .. } = plan.rows[idx].kind.clone() else {
                return false;
            };
            let key = picker_model_key(&slug, &id);
            let changed = state.model_picker.toggle_favorite(&slug, &id);
            if changed {
                state.model_picker.p2.active_row_key = Some(key);
                state.model_picker.p2.active_row_cursor = state.model_cursor;
                let next_plan = build_visible_picker_plan(state);
                let next_idx = active_plan_index(state, &next_plan);
                state.model_cursor = next_idx;
                state.model_picker.p2.active_row_cursor = next_idx;
            }
            changed
        }
        PA::SetRowPreset {
            provider,
            id,
            active,
            patch,
        } => {
            let key = picker_model_key(&provider, &id);
            if !active {
                let caps = state
                    .model_picker
                    .p2
                    .row_caps
                    .entry(key.clone())
                    .or_insert_with(RowEditCaps::uncatalogued);
                if let Some(ref eff) = patch.effort {
                    caps.saved_effort = eff.clone();
                }
                if let Some(ref tier) = patch.service_tier {
                    caps.saved_service_tier = tier.clone();
                }
                let chips = format_preset_chips(
                    caps.saved_effort.as_deref(),
                    caps.saved_service_tier.as_deref(),
                );
                state
                    .model_picker
                    .row_meta
                    .entry(key)
                    .or_default()
                    .preset_chips = chips;
            }
            state
                .model_picker
                .p2
                .pending_effects
                .presets
                .push(PendingPresetWrite {
                    provider,
                    id,
                    active,
                    patch,
                });
            true
        }
        PA::ToggleCustomEntry => {
            let next = !state.model_picker.p2.custom_entry_open;
            state.model_picker.p2.custom_entry_open = next;
            state.model_filter_open = false;
            state.model_picker.p2.provider_menu_open = false;
            state.model_picker.p2.open_submenu_key = None;
            state.model_picker.p2.edit_mode = false;
            if next && state.model_picker.p2.custom_provider.is_none() {
                state.model_picker.p2.custom_provider = custom_slug_targets(state)
                    .into_iter()
                    .next()
                    .map(|(s, _)| s);
            }
            if !next {
                state.model_filter.clear();
            }
            clear_active_row(state);
            true
        }
        PA::CancelCustomEntry => {
            if !state.model_picker.p2.custom_entry_open {
                return false;
            }
            state.model_picker.p2.custom_entry_open = false;
            state.model_filter.clear();
            clear_active_row(state);
            true
        }
        PA::SelectCustomProvider(slug) => {
            let trimmed = slug.trim().to_owned();
            if trimmed.is_empty()
                || state.model_picker.p2.custom_provider.as_deref() == Some(&trimmed)
            {
                return false;
            }
            state.model_picker.p2.custom_provider = Some(trimmed);
            true
        }
        PA::SubmitCustomModel { provider, id } => {
            let prov = provider.trim().to_owned();
            let slug = id.trim().to_owned();
            if prov.is_empty() || !is_valid_custom_model_slug(&slug) {
                return false;
            }
            let key = picker_model_key(&prov, &slug);
            let exists = state
                .model_picker
                .p2
                .custom_models
                .iter()
                .any(|c| c.provider.eq_ignore_ascii_case(&prov) && c.model == slug);
            if !exists {
                let entry = CustomModelEntry {
                    provider: prov.clone(),
                    model: slug.clone(),
                };
                state.model_picker.p2.custom_models.push(entry.clone());
                state
                    .model_picker
                    .p2
                    .pending_effects
                    .custom_saves
                    .push(entry);
            }
            let sentinel = format!("{}::", prov.to_ascii_lowercase());
            state
                .model_picker
                .p2
                .visible_keys
                .retain(|k| !k.eq_ignore_ascii_case(&sentinel));
            state.model_picker.p2.visible_keys.insert(key);
            state.model_picker.p2.custom_entry_open = false;
            state.model_filter.clear();
            clear_active_row(state);
            true
        }
        PA::ToggleEditMode => {
            let next = !state.model_picker.p2.edit_mode;
            state.model_picker.p2.edit_mode = next;
            state.model_filter_open = false;
            state.model_picker.p2.provider_menu_open = false;
            state.model_picker.p2.open_submenu_key = None;
            state.model_picker.p2.custom_entry_open = false;
            clear_active_row(state);
            true
        }
        PA::ToggleModelVisibility { provider, id } => {
            let slug_lc = provider.trim().to_ascii_lowercase();
            if slug_lc.is_empty() || id.is_empty() {
                return false;
            }
            let key = picker_model_key(&provider, &id);
            let sentinel = format!("{slug_lc}::");
            let vis = &mut state.model_picker.p2.visible_keys;
            if vis.remove(&key) {
                let any_left = vis.iter().any(|k| {
                    k.split_once("::").is_some_and(|(p, m)| {
                        !m.is_empty() && p.trim().eq_ignore_ascii_case(&slug_lc)
                    })
                });
                if !any_left {
                    vis.insert(sentinel);
                }
            } else {
                vis.retain(|k| !k.eq_ignore_ascii_case(&sentinel));
                vis.insert(key);
            }
            let snapshot: Vec<String> = vis.iter().cloned().collect();
            state.model_picker.p2.pending_effects.visibility_save = Some(snapshot);
            state.model_picker.p2.pending_effects.visibility_reset = false;
            true
        }
        PA::ResetVisibility => {
            state.model_picker.p2.visible_keys.clear();
            for c in &state.model_picker.p2.custom_models {
                state
                    .model_picker
                    .p2
                    .visible_keys
                    .insert(picker_model_key(&c.provider, &c.model));
            }
            state.model_picker.p2.pending_effects.visibility_save = None;
            state.model_picker.p2.pending_effects.visibility_reset = true;
            true
        }
        PA::FollowDefaultModel => {
            if !state.model_picker.p2.can_follow_default {
                return false;
            }
            state.model_picker.p2.pending_effects.follow_default = true;
            state.open_menu = ComposerMenu::None;
            state.reset_model_menu_transient();
            true
        }
        PA::ReconnectProvider(slug) => {
            let trimmed = slug.trim().to_owned();
            if trimmed.is_empty() {
                return false;
            }
            state.model_picker.p2.pending_effects.reconnect_provider = Some(trimmed);
            state.open_menu = ComposerMenu::None;
            state.reset_model_menu_transient();
            true
        }
    }
}

/// Returns `true` when `act` closes the model picker popover.
pub(crate) const fn picker_action_closes_menu(act: &PickerAction) -> bool {
    matches!(
        act,
        PickerAction::FollowDefaultModel | PickerAction::ReconnectProvider(_)
    )
}

/// Returns `Escape` action for Phase 2 sub-overlays before `model_menu_key_action`.
pub(crate) fn escape_sub_overlay_action(state: &ComposerState) -> Option<ComposerAction> {
    let p2 = &state.model_picker.p2;
    // Matches Desktop: row edit submenus close the whole menu on Escape (only ArrowLeft
    // closes the submenu; `model-catalog-menu.tsx:640`), while portalled provider menu,
    // custom entry, and edit mode close first (`filter-controls.tsx:227`).
    if p2.provider_menu_open {
        Some(ComposerAction::Picker(PickerAction::ToggleProviderMenu))
    } else if p2.custom_entry_open {
        Some(ComposerAction::Picker(PickerAction::CancelCustomEntry))
    } else if p2.edit_mode {
        Some(ComposerAction::Picker(PickerAction::ToggleEditMode))
    } else {
        None
    }
}

fn fold_char(ch: char) -> char {
    if matches!(ch, '-' | '_' | '.' | '/') {
        ' '
    } else {
        ch
    }
}

fn fold_with_spans(text: &str) -> (Vec<char>, Vec<(usize, usize)>) {
    let mut chars = Vec::with_capacity(text.len());
    let mut spans = Vec::with_capacity(text.len());
    for (start, ch) in text.char_indices() {
        let end = start + ch.len_utf8();
        for lc in fold_char(ch).to_lowercase() {
            chars.push(lc);
            spans.push((start, end));
        }
    }
    (chars, spans)
}

/// Computes merged UTF-8 byte ranges in `text` matching `query` under separator
/// folding (`-`, `_`, `.`, `/` -> `' '`, case-insensitive, Unicode-safe).
pub fn folded_match_ranges(text: &str, query: &str) -> Vec<Range<usize>> {
    let trimmed = query.trim();
    if trimmed.is_empty() || text.is_empty() {
        return Vec::new();
    }
    let (hay, spans) = fold_with_spans(text);
    let scan = |needle: &[char]| -> Vec<Range<usize>> {
        let mut hits = Vec::new();
        if needle.is_empty() || needle.len() > hay.len() {
            return hits;
        }
        let mut i = 0;
        while i + needle.len() <= hay.len() {
            if hay[i..i + needle.len()] == needle[..] {
                hits.push(spans[i].0..spans[i + needle.len() - 1].1);
                i += needle.len();
            } else {
                i += 1;
            }
        }
        hits
    };
    let full: Vec<char> = trimmed
        .chars()
        .flat_map(|c| fold_char(c).to_lowercase())
        .collect();
    let mut raw = scan(&full);
    if raw.is_empty() {
        for tok in trimmed.split(|c: char| c.is_whitespace() || matches!(c, '-' | '_' | '.' | '/'))
        {
            let n: Vec<char> = tok.chars().flat_map(char::to_lowercase).collect();
            raw.extend(scan(&n));
        }
    }
    if raw.is_empty() {
        return raw;
    }
    raw.sort_by_key(|r| (r.start, r.end));
    let mut merged: Vec<Range<usize>> = Vec::with_capacity(raw.len());
    for r in raw {
        if let Some(last) = merged.last_mut()
            && r.start <= last.end
        {
            last.end = last.end.max(r.end);
        } else {
            merged.push(r);
        }
    }
    merged
}

/// Returns `true` when `key` is a hide-all provider sentinel (`"slug::"`).
pub fn is_visibility_sentinel(key: &str) -> bool {
    key.ends_with("::")
}

/// Removes hide-all provider sentinels (`"slug::"`) from a working visibility set for display.
pub fn strip_visibility_sentinels(keys: &mut std::collections::BTreeSet<String>) {
    keys.retain(|k| !is_visibility_sentinel(k));
}

/// Resolves the canonical raw working visibility set across `catalog`, preserving
/// `"slug_lower::"` hide-all sentinels so toggling one provider never re-enables another.
pub fn resolve_visible_keys(
    visible: Option<&std::collections::BTreeSet<String>>,
    known_raw: Option<&std::collections::BTreeSet<String>>,
    custom: &[CustomModelEntry],
    catalog: &[wings_protocol::core::CatalogProvider],
    default_per_provider: usize,
) -> std::collections::BTreeSet<String> {
    use crate::model::model_picker_usage::model_picker_chips::{
        ModelFamily, collapse_model_families, merged_provider_models,
    };
    use std::collections::{BTreeSet, HashMap, HashSet};
    let norm = |key: &str| match key.split_once("::") {
        Some((p, m)) => picker_model_key(p, m),
        None => key.trim().to_owned(),
    };
    let expand = |p: &wings_protocol::core::CatalogProvider,
                  fams: &[ModelFamily],
                  counts: &mut HashMap<String, usize>,
                  target: &mut BTreeSet<String>,
                  known: Option<&BTreeSet<String>>| {
        let slug_lc = p.slug.trim().to_ascii_lowercase();
        let feat: HashSet<&str> = p.featured_models.iter().map(String::as_str).collect();
        for fam in fams {
            let keep = if p.has_featured() {
                feat.contains(fam.id.as_str())
            } else {
                let n = counts
                    .entry(slug_lc.clone())
                    .and_modify(|c| *c += 1)
                    .or_insert(1);
                *n <= default_per_provider
            };
            if keep {
                let key = picker_model_key(&p.slug, &fam.id);
                if known.is_none_or(|k| !k.contains(&key)) {
                    target.insert(key);
                }
            }
        }
    };
    let mut counts = HashMap::<String, usize>::new();
    let Some(stored_raw) = visible else {
        let mut out = BTreeSet::new();
        for p in catalog {
            let fams = collapse_model_families(&p.slug, &merged_provider_models(p, custom));
            expand(p, &fams, &mut counts, &mut out, None);
            for c in custom {
                if c.provider.trim().eq_ignore_ascii_case(p.slug.trim()) {
                    out.insert(picker_model_key(&p.slug, &c.model));
                }
            }
        }
        return out;
    };
    if stored_raw.is_empty() {
        return BTreeSet::new();
    }
    let stored: BTreeSet<String> = stored_raw.iter().map(|k| norm(k)).collect();
    let known: Option<BTreeSet<String>> = known_raw.map(|ks| ks.iter().map(|k| norm(k)).collect());
    let mut next = stored.clone();
    for p in catalog {
        let fams = collapse_model_families(&p.slug, &merged_provider_models(p, custom));
        let prefix = format!("{}::", p.slug.trim().to_ascii_lowercase());
        for fam in &fams {
            if let Some(ref ctx_id) = fam.context_id
                && next.remove(&picker_model_key(&p.slug, ctx_id))
            {
                next.insert(picker_model_key(&p.slug, &fam.id));
            }
        }
        if stored.contains(&prefix) {
            continue;
        }
        let has_stored = stored
            .iter()
            .any(|k| k.starts_with(&prefix) && !k.ends_with("::"));
        if !has_stored {
            expand(p, &fams, &mut counts, &mut next, None);
        } else if let Some(ref k) = known {
            expand(p, &fams, &mut counts, &mut next, Some(k));
        }
    }
    next
}

/// Computes the display-projected (`slug_lower::model_id`) effective visible key set across
/// `catalog`, stripping `"slug_lower::"` hide-all sentinels only for display.
pub fn compute_effective_visible_keys(
    visible: Option<&std::collections::BTreeSet<String>>,
    known_raw: Option<&std::collections::BTreeSet<String>>,
    custom: &[CustomModelEntry],
    catalog: &[wings_protocol::core::CatalogProvider],
    default_per_provider: usize,
) -> std::collections::BTreeSet<String> {
    let mut next = resolve_visible_keys(visible, known_raw, custom, catalog, default_per_provider);
    strip_visibility_sentinels(&mut next);
    next
}

/// Builds a `StyledText` highlighting folded substring matches in `text`.
pub(crate) fn build_highlighted_label(text: &str, query: &str, accent: Hsla) -> StyledText {
    let ranges = folded_match_ranges(text, query);
    if ranges.is_empty() {
        return StyledText::new(text.to_owned());
    }
    let style = HighlightStyle {
        color: Some(accent),
        // Inherit the row's medium weight and fill; only change the matching ink.
        ..HighlightStyle::default()
    };
    StyledText::new(text.to_owned()).with_highlights(ranges.into_iter().map(|r| (r, style)))
}
