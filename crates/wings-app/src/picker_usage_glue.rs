//! Model-picker preference projection, visibility resolution, cache-key hashing,
//! Phase 2 lifecycle bridging, and `picker_usage: true` wiring.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::hash::{Hash, Hasher};

use gpui::{BorrowAppContext, Context};
#[cfg(test)]
pub(crate) use wings_composer::model::model_picker_usage::model_picker_chips::collapse_model_families;
use wings_composer::model::model_picker_usage::model_picker_chips::collapse_model_families as collapse_fams;
pub(crate) use wings_composer::model::model_picker_usage::model_picker_chips::{
    build_provider_notice, build_row_caps_for_variant, build_row_meta, hash_catalog_usage,
    merged_provider_models,
};
use wings_composer::model::model_picker_usage::model_picker_price::row_price;
use wings_composer::model::model_picker_usage::{
    compare_picker_providers, compute_provider_usage_chip, picker_model_key, resolve_visible_keys,
};
use wings_composer::model::{
    ComposerMenu, CustomModelEntry, ExpiredProviderRow, ModelOption, ModelPickerExtras,
    ModelPickerState, ModelRowMeta, ProviderGroupNotice, ProviderUsageChip, RowEditCaps,
};
use wings_protocol::core::model_label::{display_model_name, picker_provider_display_name};
use wings_protocol::core::{CatalogProvider, Client, Model, Tab};
use wings_protocol::credentials::os_keychain_denied;

#[path = "picker_usage_catch_up.rs"]
mod catch_up;
#[path = "picker_usage_effects.rs"]
mod effects;
#[path = "picker_usage_local.rs"]
mod local;
#[path = "picker_usage_presets.rs"]
mod presets;

#[cfg(test)]
pub(crate) use effects::provider_reconnect_route;
use effects::{
    PendingModelPick, PendingPresetRestore, PickerOrigin, bump_prefs, current_client_origin,
    drain_picker_effects_in, norm_conn, persist_picker_json, reconcile_pending_model_picks,
};
pub(crate) use effects::{
    commit_staged_custom_for_fixture, complete_model_selection, discard_staged_custom_saves,
    handle_picker_action, handle_picker_action_in, prepare_model_selection,
};
use presets::{maybe_restore_saved_preset, reconcile_pending_active_presets};

use crate::fixture_loader::LoadedWorkspace;
use crate::fixture_parse::{DEFAULT_VISIBLE_PER_PROVIDER, friendly_model_name};
use crate::globals::ProtocolClientGlobal;
use crate::live_client::LiveState;
#[cfg(test)]
pub(crate) use crate::prefs::prefs_aux::PickerPrefs;
use crate::prefs::prefs_aux::PickerPrefs as Prefs;
pub(crate) use crate::prefs::prefs_aux::is_picker_pref_key;
use crate::prefs::prefs_aux::{
    PICKER_KEY_COLLAPSED as KEY_COLLAPSED, PICKER_KEY_FAVORITES as KEY_FAVORITES,
    PendingActivePreset, picker_make_option as make_option, picker_non_empty as non_empty,
};
use crate::prefs::{self, SharedPrefsHostState, SharedUiPrefs};
use crate::workspace::WingsWorkspace;

const USAGE_CLOCK_BUCKET_MS: u64 = 60_000;

/// Owner-scoped picker projection state stored inside `ProjectCache`.
#[derive(Clone, Debug, Default)]
pub(crate) struct PickerProjectionState {
    pub prefs: Prefs,
    pub prefs_revision: u64,
    loaded_disk: bool,
    was_menu_open: bool,
    session: Option<wings_composer::model::model_picker_usage::PickerSession>,
    pending_usage_fetch: bool,
    catch_up: catch_up::CatchUp,
    local: local::LocalReads,
    has_projected: bool,
    catalog_revision: u64,
    last_projected_favorites: Vec<String>,
    last_projected_collapsed: BTreeSet<String>,
    pub(super) picker_origin: Option<PickerOrigin>,
    pub(super) last_synced_origin: Option<PickerOrigin>,
    pub(super) pending_active_presets: Vec<PendingActivePreset>,
    pub(super) pending_restore_presets: Vec<PendingPresetRestore>,
    pub(super) pending_model_picks: Vec<PendingModelPick>,
    pub(super) staged_custom_saves: Vec<CustomModelEntry>,
    pub(crate) pending_reconnect_route: Option<(
        String,
        Option<crate::secondary::bridge_push_glue::ProviderOAuthTarget>,
    )>,
    pub(super) preset_write_seq: u64,
}

impl PickerProjectionState {
    #[cfg(test)]
    pub(crate) fn set_prefs_for_test(&mut self, next: PickerPrefs) {
        self.loaded_disk = true;
        if self.prefs != next {
            self.prefs = next;
            self.prefs_revision = self.prefs_revision.wrapping_add(1);
            self.has_projected = false;
        }
    }

    fn ensure_disk_loaded(&mut self) {
        if self.loaded_disk || cfg!(test) || os_keychain_denied() {
            return;
        }
        self.loaded_disk = true;
        let next = Prefs::from_shared(&prefs::load_shared_ui_prefs());
        if self.prefs != next {
            self.prefs = next;
            self.prefs_revision = self.prefs_revision.wrapping_add(1);
        }
    }

    pub(crate) fn sync_from_host(
        &mut self,
        host: &SharedPrefsHostState,
        include_disk: bool,
    ) -> bool {
        self.loaded_disk = true;
        let mut map = if include_disk {
            prefs::load_shared_ui_prefs()
        } else {
            SharedUiPrefs::new()
        };
        host.apply_to_prefs(&mut map);
        let next = Prefs::from_shared(&map);
        if self.prefs == next {
            return false;
        }
        self.prefs = next;
        self.prefs_revision = self.prefs_revision.wrapping_add(1);
        self.has_projected = false;
        true
    }
}

pub(super) fn is_provider_sentinel(raw: &str, provider: &str) -> bool {
    raw.split_once("::")
        .is_some_and(|(p, m)| m.trim().is_empty() && p.trim().eq_ignore_ascii_case(provider.trim()))
}

fn vis_pref_contains_key(vis: &BTreeSet<String>, provider: &str, model: &str) -> bool {
    let prov = provider.trim();
    vis.iter().any(|k| {
        k.split_once("::")
            .is_some_and(|(p, m)| p.trim().eq_ignore_ascii_case(prov) && m == model)
    })
}

pub(super) fn strip_pending_custom_visibility(
    set: &mut BTreeSet<String>,
    prefs_vis: Option<&BTreeSet<String>>,
    pending: &[CustomModelEntry],
) -> bool {
    let mut changed = false;
    for entry in pending {
        let key = picker_model_key(&entry.provider, &entry.model);
        let saved =
            prefs_vis.is_some_and(|v| vis_pref_contains_key(v, &entry.provider, &entry.model));
        if !saved && set.remove(&key) {
            changed = true;
        }
        if prefs_vis.is_some_and(|v| v.iter().any(|k| is_provider_sentinel(k, &entry.provider))) {
            let has_any = set.iter().any(|k| {
                k.split_once("::").is_some_and(|(p, m)| {
                    !m.trim().is_empty() && p.trim().eq_ignore_ascii_case(entry.provider.trim())
                })
            });
            let sentinel = format!("{}::", entry.provider.trim().to_ascii_lowercase());
            if !has_any && set.insert(sentinel) {
                changed = true;
            }
        }
    }
    changed
}

pub(super) fn normalize_visibility_list(list: Vec<String>) -> BTreeSet<String> {
    list.into_iter()
        .filter_map(|raw| {
            let (prov, model) = raw.split_once("::")?;
            let slug = prov.trim().to_ascii_lowercase();
            if slug.is_empty() {
                return None;
            }
            Some(if model.trim().is_empty() {
                format!("{slug}::")
            } else {
                picker_model_key(&slug, model)
            })
        })
        .collect()
}

pub(super) fn catalog_for_revert(
    ws: &WingsWorkspace,
    cx: &Context<WingsWorkspace>,
) -> Vec<CatalogProvider> {
    if ws.live.project_cache.picker.prefs.visible.is_none()
        && cx.has_global::<ProtocolClientGlobal>()
    {
        cx.global::<ProtocolClientGlobal>().0.model_catalog.clone()
    } else {
        Vec::new()
    }
}

pub(super) fn revert_optimistic_custom(
    ws: &mut WingsWorkspace,
    entry: &CustomModelEntry,
    catalog: Option<&[CatalogProvider]>,
) {
    let saved = ws
        .live
        .project_cache
        .picker
        .prefs
        .custom_models
        .iter()
        .any(|c| c.provider.eq_ignore_ascii_case(&entry.provider) && c.model == entry.model);
    if saved {
        return;
    }
    ws.workspace
        .composer
        .model_picker
        .p2
        .custom_models
        .retain(|c| !(c.provider.eq_ignore_ascii_case(&entry.provider) && c.model == entry.model));
    let key = picker_model_key(&entry.provider, &entry.model);
    let sentinel = format!("{}::", entry.provider.trim().to_ascii_lowercase());
    let vis_p2 = &mut ws.workspace.composer.model_picker.p2.visible_keys;
    let prefs = &ws.live.project_cache.picker.prefs;
    if let Some(ref vis_pref) = prefs.visible {
        if !vis_pref_contains_key(vis_pref, &entry.provider, &entry.model) {
            vis_p2.remove(&key);
        }
        if vis_pref
            .iter()
            .any(|k| is_provider_sentinel(k, &entry.provider))
        {
            vis_p2.insert(sentinel);
        }
    } else if let Some(cat) = catalog.filter(|c| !c.is_empty()) {
        *vis_p2 = working_visible_keys(prefs, cat);
    } else {
        vis_p2.remove(&key);
    }
    ws.live.project_cache.invalidate_models();
}

/// Computes the normalized working visibility set across `catalog`, preserving
/// `slug_lower::` hide-all sentinels for the visibility editor and persistence.
pub(crate) fn working_visible_keys(prefs: &Prefs, catalog: &[CatalogProvider]) -> BTreeSet<String> {
    let mut out = resolve_visible_keys(
        prefs.visible.as_ref(),
        prefs.known.as_ref(),
        &prefs.custom_models,
        catalog,
        DEFAULT_VISIBLE_PER_PROVIDER,
    );
    out.retain(|k| k != "::");
    out
}

/// Computes the normalized (`slug_lower::model_id`) display-visible key set across
/// `catalog` with `slug_lower::` hide-all sentinels stripped.
#[cfg(test)]
pub(crate) fn effective_visible_keys(
    prefs: &Prefs,
    catalog: &[CatalogProvider],
) -> BTreeSet<String> {
    let mut out = working_visible_keys(prefs, catalog);
    out.retain(|k| !k.ends_with("::"));
    out
}

/// Projects `client.model_catalog` (or fallback `client.models`) into `ws.composer`.
pub(crate) fn project_models_catalog(
    c: &Client,
    active: &Model,
    l: &mut LiveState,
    ws: &mut LoadedWorkspace,
    now_ms: u64,
) {
    l.project_cache.picker.ensure_disk_loaded();
    let prefs = l.project_cache.picker.prefs.clone();
    let (hide_local, exclude_moa) = (
        ws.composer.model_picker.p2.hide_local_models,
        ws.composer.model_picker.p2.exclude_moa,
    );
    l.model_lookup.clear();
    let (mut out, mut out_slugs, mut all, mut all_slugs) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut seen_all = HashSet::<(String, String)>::new();
    let mut provider_chips = BTreeMap::<String, ProviderUsageChip>::new();
    let mut provider_notices = BTreeMap::<String, ProviderGroupNotice>::new();
    let (mut expired_providers, mut expired_slugs) = (Vec::new(), HashSet::new());
    let (mut row_meta, mut row_caps) = (
        BTreeMap::<String, ModelRowMeta>::new(),
        BTreeMap::<String, RowEditCaps>::new(),
    );
    let mut visible_keys = BTreeSet::<String>::new();

    if !c.model_catalog.is_empty() {
        let mut order: Vec<usize> = (0..c.model_catalog.len()).collect();
        order.sort_by(|&a, &b| {
            let (pa, pb) = (&c.model_catalog[a], &c.model_catalog[b]);
            let na = non_empty(&pa.name, picker_provider_display_name(&pa.slug));
            let nb = non_empty(&pb.name, picker_provider_display_name(&pb.slug));
            compare_picker_providers(&pa.slug, &na, &pb.slug, &nb).then_with(|| a.cmp(&b))
        });
        visible_keys = working_visible_keys(&prefs, &c.model_catalog);
        for idx in order {
            let p = &c.model_catalog[idx];
            let slug_lc = p.slug.trim().to_ascii_lowercase();
            if (hide_local && local::is_local_provider(&slug_lc))
                || (exclude_moa && slug_lc == "moa")
            {
                continue;
            }
            let pname = non_empty(&p.name, picker_provider_display_name(&p.slug));
            if p.reauth_required {
                if expired_slugs.insert(slug_lc) {
                    expired_providers.push(ExpiredProviderRow {
                        slug: p.slug.clone(),
                        name: pname,
                        email: p.reauth_email.clone(),
                    });
                }
                continue;
            }
            let same = active.provider.is_empty() || active.provider.eq_ignore_ascii_case(&p.slug);
            if let Some(chip) = compute_provider_usage_chip(p, now_ms) {
                provider_chips.entry(slug_lc.clone()).or_insert(chip);
            }
            let merged = merged_provider_models(p, &prefs.custom_models);
            let mut vis_ids = Vec::<String>::new();
            for fam in &collapse_fams(&p.slug, &merged) {
                if fam.id.is_empty() || !seen_all.insert((slug_lc.clone(), fam.id.clone())) {
                    continue;
                }
                l.model_lookup.entry(fam.id.clone()).or_insert(Model {
                    provider: p.slug.clone(),
                    model: fam.id.clone(),
                });
                let family_sel = same && fam.contains_id(&active.model);
                let active_variant =
                    (family_sel && active.model != fam.id).then(|| active.model.clone());
                let key = picker_model_key(&p.slug, &fam.id);
                let pr = prefs.presets.get(&key);
                let (se, st) = (
                    pr.and_then(|x| x.effort.as_deref()),
                    pr.and_then(|x| x.service_tier.as_deref()),
                );
                // Keep an explicit negative, but do not allocate a default ladder for every
                // undeclared family. Search-only rows use the same provider-qualified map.
                if p.capabilities.contains_key(&fam.id)
                    || fam.fast_id.is_some()
                    || fam.context_id.is_some()
                    || pr.is_some()
                {
                    let caps =
                        build_row_caps_for_variant(p, fam, active_variant.as_deref(), se, st);
                    row_caps.insert(key.clone(), caps);
                }
                let meta = build_row_meta(p, fam, se, st, active_variant, now_ms);
                let price = prefs.show_prices.then(|| row_price(p, fam)).flatten();
                if meta.is_some() || price.is_some() {
                    let mut meta = meta.unwrap_or_default();
                    meta.price = price;
                    row_meta.insert(key.clone(), meta);
                }
                if (!key.ends_with("::") && visible_keys.contains(&key)) || family_sel {
                    out.push(make_option(p, &pname, &fam.id, family_sel));
                    out_slugs.push(p.slug.clone());
                    vis_ids.push(fam.id.clone());
                }
                // Search and visibility editing address the same family. Sibling IDs
                // remain exact route targets and search terms, not independent rows.
                all.push(make_option(p, &pname, &fam.id, family_sel));
                all_slugs.push(p.slug.clone());
                for sib in [fam.fast_id.as_deref(), fam.context_id.as_deref()]
                    .into_iter()
                    .flatten()
                {
                    l.model_lookup.entry(sib.to_owned()).or_insert(Model {
                        provider: p.slug.clone(),
                        model: sib.to_owned(),
                    });
                }
            }
            let refs: Vec<&str> = vis_ids.iter().map(String::as_str).collect();
            if let Some(notice) = build_provider_notice(p, &refs, now_ms).or_else(|| {
                p.plan_usage
                    .as_ref()
                    .map(|_| ProviderGroupNotice::default())
            }) {
                provider_notices.insert(slug_lc, notice);
            }
        }
    } else {
        let mut counts = HashMap::<String, usize>::new();
        for m in &c.models {
            let key = m.provider.trim().to_ascii_lowercase();
            if m.model.is_empty() || !seen_all.insert((key.clone(), m.model.clone())) {
                continue;
            }
            l.model_lookup.entry(m.model.clone()).or_insert(m.clone());
            let vis = *counts.entry(key).and_modify(|n| *n += 1).or_insert(1)
                <= DEFAULT_VISIBLE_PER_PROVIDER;
            let same =
                active.provider.is_empty() || active.provider.eq_ignore_ascii_case(&m.provider);
            let sel = active.model == m.model && same;
            let opt = ModelOption {
                id: m.model.clone(),
                display_name: non_empty(
                    &display_model_name(&m.model),
                    &friendly_model_name(&m.model),
                ),
                provider: picker_provider_display_name(&m.provider).to_owned(),
                context_label: String::new(),
                is_selected: sel,
                badge: None,
            };
            if vis || sel {
                out.push(opt.clone());
                out_slugs.push(m.provider.clone());
            }
            all.push(opt);
            all_slugs.push(m.provider.clone());
        }
    }

    let (searchable, searchable_slugs) = if all.len() > out.len() {
        (all, all_slugs)
    } else {
        (Vec::new(), Vec::new())
    };
    let favorites: Vec<String> = prefs
        .favorites
        .iter()
        .filter(|k| {
            k.split_once("::")
                .is_none_or(|(p, _)| !expired_slugs.contains(&p.trim().to_ascii_lowercase()))
        })
        .cloned()
        .collect();
    let tab = target_tab(c, l);
    let can_follow_default = tab.is_some_and(|t| c.has_picked_model(t));
    let (am, cp) = (&active.model, &mut ws.composer);
    let picker = &mut l.project_cache.picker;
    let origin = || {
        tab.map(|tab| PickerOrigin {
            view_id: tab.view_id,
            binding: tab.binding,
            connection_id: norm_conn(&ws.connection_id),
            connection_generation: l.connection_generation,
        })
    };
    if let Some(session) = &picker.session
        && cp.open_menu == ComposerMenu::Model
    {
        let next = origin();
        if picker.picker_origin != next {
            session.retire();
            cp.model_picker.p2.reset_transient();
            cp.model_cursor = None;
            picker.picker_origin = next;
        } else {
            session.pin_search_target(cp);
        }
    }
    ws.default_model_id = c.default_model.model.clone();
    cp.searchable_models = searchable;
    (ws.available_models, cp.available_models) = (out.clone(), out);
    cp.model_id = am.clone();
    cp.model_display = if am.is_empty() {
        String::new()
    } else {
        non_empty(&display_model_name(am), &friendly_model_name(am))
    };
    let prev = std::mem::take(&mut cp.model_picker);
    let p2 = ModelPickerExtras {
        recent_models: prefs.recent_models.clone(),
        custom_models: prefs.custom_models.clone(),
        visible_keys,
        expired_providers,
        provider_notices,
        row_caps,
        can_follow_default,
        // Compare the resolved picker pair with the complete session pair, not
        // with the profile default or the collapsed family's base ID.
        current_is_stand_in: tab.is_some_and(|tab| {
            let stored = &tab.chat.model;
            !stored.provider.trim().is_empty()
                && !stored.model.is_empty()
                && !active.provider.trim().is_empty()
                && !active.model.is_empty()
                && (!stored
                    .provider
                    .trim()
                    .eq_ignore_ascii_case(active.provider.trim())
                    || stored.model != active.model)
        }),
        default_effort: if prev.p2.default_effort.is_empty() {
            "medium".to_owned()
        } else {
            prev.p2.default_effort
        },
        ..prev.p2
    };
    cp.model_picker = ModelPickerState {
        density: prefs.density,
        available_slugs: out_slugs,
        searchable_slugs,
        favorites: favorites.clone(),
        collapsed_providers: prefs.collapsed.clone(),
        provider_chips,
        row_meta,
        slug_grouped: !c.model_catalog.is_empty(),
        refreshing: c.models_loading(),
        error: c.models_error().map(str::to_owned),
        available_height_px: prev.available_height_px,
        p2,
    };
    if let Some(session) = &picker.session
        && cp.open_menu == ComposerMenu::Model
    {
        // Reuse the deduplicated family index from this projection, including
        // search-only rows and providers with no capability metadata.
        session.reconcile(cp, |key| {
            key.split_once("::")
                .is_some_and(|(slug, id)| seen_all.contains(&(slug.to_owned(), id.to_owned())))
        });
    }
    if picker.picker_origin.is_none()
        && cp.model_picker.p2.pending_effects.is_empty()
        && cp.open_menu != ComposerMenu::Model
        && let Some(current) = origin()
    {
        picker.last_synced_origin = Some(current);
    }
    picker.last_projected_favorites = favorites;
    picker.last_projected_collapsed = prefs.collapsed;
    picker.catalog_revision = c.picker_usage_revision();
    picker.has_projected = true;
}

fn target_tab<'a>(c: &'a Client, l: &LiveState) -> Option<&'a Tab> {
    let view = l
        .last_timeline_rev
        .map(|(v, _, _)| v)
        .filter(|_| l.multi_window_pinned);
    crate::live_client::helpers::displayed_tab(c, view)
}

fn live_authority_valid(ws: &WingsWorkspace, c: &Client) -> bool {
    let (Some(owner), Some(tab)) = (
        &ws.live.project_cache.picker.picker_origin,
        effects::displayed_tab_for(ws, c),
    ) else {
        return false;
    };
    c.picker_usage_revision() == ws.live.project_cache.picker.catalog_revision
        && effects::origin_matches_live(ws, &owner.connection_id, owner.connection_generation)
        && (tab.view_id, tab.binding) == (owner.view_id, owner.binding)
}

pub(crate) fn is_picker_authority_fresh(ws: &WingsWorkspace, cx: &gpui::App) -> bool {
    !ws.is_live_mode()
        || ws.live.project_cache.picker.session.is_none()
        || cx
            .try_global::<ProtocolClientGlobal>()
            .is_some_and(|g| live_authority_valid(ws, &g.0))
}

/// Computes a deterministic 64-bit digest of usage, limit, pricing, and pref state.
pub(crate) fn models_usage_and_pref_digest(c: &Client, l: &LiveState) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    let tab = target_tab(c, l);
    let pinned_draft = tab.is_some_and(|t| c.has_picked_model(t));
    (
        c.picker_usage_revision(),
        tab.map(|tab| (tab.view_id, tab.binding)),
        l.connection_generation,
        c.models_loading(),
        c.models_error(),
        l.project_cache.picker.prefs_revision,
        pinned_draft,
    )
        .hash(&mut h);
    let has_timed = hash_catalog_usage(&mut h, &c.model_catalog);
    if has_timed && !cfg!(test) {
        (c.status_metrics().now_ms / USAGE_CLOCK_BUCKET_MS).hash(&mut h);
    }
    h.finish()
}

fn try_fetch_picker_usage(ws: &mut WingsWorkspace, cx: &mut Context<WingsWorkspace>) {
    if !ws.live.project_cache.picker.pending_usage_fetch
        || !ws.is_live_mode()
        || !cx.has_global::<ProtocolClientGlobal>()
    {
        return;
    }
    let Some(saved) = ws.pin_picker_view(cx) else {
        return;
    };
    let done = cx.update_global::<ProtocolClientGlobal, bool>(|g, _| {
        g.0.load_picker_usage()
            || g.0.picker_usage_loading()
            || (!g.0.model_catalog.is_empty()
                && !g.0.models_loading()
                && !g.0.has_on_demand_picker_usage())
    });
    WingsWorkspace::restore_picker_view(saved, cx);
    if done {
        ws.live.project_cache.picker.pending_usage_fetch = false;
    }
}

/// Marks the model picker open, captures origin `(view_id, binding, connection)`,
/// and schedules/issues `model.options { picker_usage: true }`.
pub(crate) fn on_model_picker_open(ws: &mut WingsWorkspace, cx: &mut Context<WingsWorkspace>) {
    if ws.live.project_cache.picker.was_menu_open && cx.has_global::<ProtocolClientGlobal>() {
        cx.update_global::<ProtocolClientGlobal, _>(|g, _| g.0.close_picker_usage());
    }
    ws.live.project_cache.picker.picker_origin =
        if ws.is_live_mode() && cx.has_global::<ProtocolClientGlobal>() {
            current_client_origin(ws, &cx.global::<ProtocolClientGlobal>().0)
        } else {
            None
        };
    let weak = cx.weak_entity();
    ws.live.project_cache.picker.session =
        Some(ws.trigger_bounds.begin_picker_session(move |cx, action| {
            let Some(view) = weak.upgrade() else {
                return false;
            };
            let ws = view.read(cx);
            let cp = &ws.workspace.composer;
            if cp.open_menu != ComposerMenu::Model || cp.send_disabled {
                return false;
            }
            if ws.is_live_mode()
                && !cx
                    .try_global::<ProtocolClientGlobal>()
                    .is_some_and(|g| live_authority_valid(ws, &g.0))
            {
                return false;
            }
            action.is_none_or(|action| cp.picker_target_present(action))
        }));
    ws.live.project_cache.picker.was_menu_open = true;
    ws.live.project_cache.picker.pending_usage_fetch = true;
    ws.live.project_cache.picker.catch_up.restart();
    catch_up::read_late_prices(ws, cx);
    local::open(ws, cx);
    try_fetch_picker_usage(ws, cx);
}

pub(super) fn on_model_picker_close_inner(
    ws: &mut WingsWorkspace,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    let persist = ws.options.state_preset.is_none();
    let mutated = drain_picker_effects_in(ws, persist, None, cx);
    discard_staged_custom_saves(ws);
    if let Some(session) = ws.live.project_cache.picker.session.take() {
        session.retire();
    }
    ws.live.project_cache.picker.picker_origin = None;
    ws.live.project_cache.picker.was_menu_open = false;
    ws.live.project_cache.picker.catch_up.restart();
    local::close(ws);
    ws.live.project_cache.picker.pending_usage_fetch = false;
    if cx.has_global::<ProtocolClientGlobal>() {
        cx.update_global::<ProtocolClientGlobal, _>(|g, _| g.0.close_picker_usage());
    }
    mutated
}

/// Closes the model picker scope, flushes origin-bound effects, drops orphaned
/// staged custom saves, and retires any pending `picker_usage` read.
pub(crate) fn on_model_picker_close(ws: &mut WingsWorkspace, cx: &mut Context<WingsWorkspace>) {
    if on_model_picker_close_inner(ws, cx) && ws.is_live_mode() {
        crate::project_rpcs_ext::reproject(ws, cx);
    }
}

/// Syncs `shared_ui_prefs` after a guest `uiPreferences.write` when any picker key changed.
pub(crate) fn notify_shared_prefs_updated(ws: &mut WingsWorkspace, persist: bool) {
    let include_disk = persist && !cfg!(test) && !os_keychain_denied();
    if ws
        .live
        .project_cache
        .picker
        .sync_from_host(&ws.secondary.shared_prefs, include_disk)
    {
        ws.live.project_cache.invalidate_models();
    }
}

/// Syncs `shared_ui_prefs`, reconciles pending model picks and active preset
/// rollbacks, drains Phase 2 effects, persists favorite/collapse toggles,
/// restores fenced saved presets, and bridges open/close usage reads.
pub(super) fn sync_picker_lifecycle_inner(
    ws: &mut WingsWorkspace,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    let persist = ws.options.state_preset.is_none();
    let accepted_rpcs = reconcile_pending_model_picks(ws, persist, cx);
    let mut mutated = reconcile_pending_active_presets(ws, persist, cx);
    mutated |= drain_picker_effects_in(ws, persist, None, cx);
    let include_disk = persist && !cfg!(test) && !os_keychain_denied();
    let host_changed = ws
        .live
        .project_cache
        .picker
        .sync_from_host(&ws.secondary.shared_prefs, include_disk);
    if !host_changed
        && ws.live.project_cache.picker.has_projected
        && ws.workspace.composer.model_picker.slug_grouped
    {
        let cur_fav = ws.workspace.composer.model_picker.favorites.clone();
        if cur_fav != ws.live.project_cache.picker.last_projected_favorites {
            ws.live.project_cache.picker.prefs.favorites = cur_fav.clone();
            ws.live.project_cache.picker.last_projected_favorites = cur_fav.clone();
            bump_prefs(ws);
            persist_picker_json(ws, KEY_FAVORITES, &cur_fav, persist);
        }
        let cur_col = ws
            .workspace
            .composer
            .model_picker
            .collapsed_providers
            .clone();
        if cur_col != ws.live.project_cache.picker.last_projected_collapsed {
            let list: Vec<String> = cur_col.iter().cloned().collect();
            ws.live.project_cache.picker.prefs.collapsed = cur_col.clone();
            ws.live.project_cache.picker.last_projected_collapsed = cur_col;
            bump_prefs(ws);
            persist_picker_json(ws, KEY_COLLAPSED, &list, persist);
        }
    }
    mutated |= maybe_restore_saved_preset(ws, &accepted_rpcs, cx);
    crate::new_chat_models::sync(ws, cx);
    let is_open = ws.workspace.composer.open_menu == ComposerMenu::Model;
    if is_open != ws.live.project_cache.picker.was_menu_open {
        if is_open {
            on_model_picker_open(ws, cx);
        } else {
            mutated |= on_model_picker_close_inner(ws, cx);
        }
    } else if is_open && ws.live.project_cache.picker.pending_usage_fetch {
        try_fetch_picker_usage(ws, cx);
    }
    if is_open {
        catch_up::sync(ws, cx);
    }
    if !is_open && ws.is_live_mode() && cx.has_global::<ProtocolClientGlobal>() {
        ws.live.project_cache.picker.last_synced_origin =
            current_client_origin(ws, &cx.global::<ProtocolClientGlobal>().0);
    }
    mutated
}

/// Syncs `shared_ui_prefs`, reconciles pending model picks and active preset
/// rollbacks, drains Phase 2 effects, persists favorite/collapse toggles,
/// restores fenced saved presets, and bridges open/close usage reads.
pub(crate) fn sync_picker_lifecycle(ws: &mut WingsWorkspace, cx: &mut Context<WingsWorkspace>) {
    let _ = sync_picker_lifecycle_inner(ws, cx);
}

#[cfg(test)]
#[path = "picker_usage_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "picker_usage_press_tests.rs"]
mod press_tests;

#[cfg(test)]
#[path = "picker_usage_family_tests.rs"]
mod family_tests;

#[cfg(test)]
#[path = "picker_usage_w12_tests.rs"]
mod w12_tests;

#[cfg(test)]
#[path = "picker_usage_price_tests.rs"]
mod price_tests;

#[cfg(test)]
#[path = "picker_usage_batch_d_tests.rs"]
mod batch_d_tests;
