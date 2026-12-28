//! Effect draining, origin-bound dispatch, deferred custom/recent persistence,
//! and expired-provider reconnect routing for the native model picker.

use std::collections::{BTreeMap, HashMap, HashSet};

use gpui::{BorrowAppContext, Context, Window};
use wings_composer::model::model_picker_usage::picker_model_key;
use wings_composer::model::{ComposerAction, ComposerMenu, CustomModelEntry, PickerAction};
use wings_protocol::core::effort::ModelWriteOutcome;
use wings_protocol::core::{Client, Model, Tab};
use wings_protocol::credentials::os_keychain_denied;

use super::presets::apply_preset_write;
use super::{
    catalog_for_revert, is_provider_sentinel, normalize_visibility_list,
    on_model_picker_close_inner, revert_optimistic_custom, strip_pending_custom_visibility,
    sync_picker_lifecycle_inner,
};
use crate::globals::ProtocolClientGlobal;
use crate::prefs;
use crate::prefs::prefs_aux::{
    PICKER_KEY_CUSTOM as KEY_CUSTOM, PICKER_KEY_RECENTS as KEY_RECENTS,
    PICKER_KEY_VISIBLE as KEY_VISIBLE, picker_encode_custom_models, picker_encode_recent_models,
    picker_record_recent,
};
use crate::workspace::WingsWorkspace;

/// Immutable tab and connection identity captured when the picker opened or synced.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PickerOrigin {
    pub view_id: u64,
    pub binding: u64,
    pub connection_id: String,
    pub connection_generation: u64,
}

/// Saved-preset restore queued after a model selection, fenced to the owning tab and RPC.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PendingPresetRestore {
    pub preset_key: String,
    pub target_key: String,
    pub view_id: u64,
    pub connection_id: String,
    pub connection_generation: u64,
    pub binding: u64,
    pub rpc_id: Option<u64>,
}

/// Deferred custom-model save and recent write held until `Client::model` succeeds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PendingModelPick {
    pub key: String,
    pub provider: String,
    pub model_id: String,
    pub custom_save: Option<CustomModelEntry>,
    pub at_ms: u64,
    pub view_id: u64,
    pub connection_id: String,
    pub connection_generation: u64,
    pub binding: u64,
    pub rpc_id: u64,
    pub slug_grouped: bool,
}

pub(super) struct ModelPickFinish<'a> {
    pub origin: Option<PickerOrigin>,
    pub raw_provider: Option<&'a str>,
    pub chosen: &'a Model,
    pub outcome: ModelWriteOutcome,
    pub restore_preset: bool,
    pub restore_key: Option<String>,
    pub persist: bool,
}

pub(super) fn norm_conn(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        "local".to_owned()
    } else {
        trimmed.to_ascii_lowercase()
    }
}

pub(super) fn origin_matches_live(ws: &WingsWorkspace, conn_id: &str, conn_gen: u64) -> bool {
    conn_gen == ws.live.connection_generation && conn_id == norm_conn(&ws.workspace.connection_id)
}

pub(super) fn displayed_tab_for<'a>(ws: &WingsWorkspace, c: &'a Client) -> Option<&'a Tab> {
    crate::live_client::helpers::displayed_tab(c, ws.displayed_picker_view())
}

pub(super) fn current_client_origin(ws: &WingsWorkspace, c: &Client) -> Option<PickerOrigin> {
    let tab = displayed_tab_for(ws, c)?;
    Some(PickerOrigin {
        view_id: tab.view_id,
        binding: tab.binding,
        connection_id: norm_conn(&ws.workspace.connection_id),
        connection_generation: ws.live.connection_generation,
    })
}

pub(super) fn resolve_effect_origin(ws: &WingsWorkspace, c: &Client) -> Option<PickerOrigin> {
    let picker = &ws.live.project_cache.picker;
    if let Some(origin) = picker
        .picker_origin
        .as_ref()
        .or(picker.last_synced_origin.as_ref())
    {
        return origin_matches_live(ws, &origin.connection_id, origin.connection_generation)
            .then(|| origin.clone());
    }
    current_client_origin(ws, c)
}

pub(super) fn persist_picker_raw(
    ws: &mut WingsWorkspace,
    key: &str,
    val: Option<String>,
    persist: bool,
) {
    ws.secondary
        .shared_prefs
        .set_entry(key.to_owned(), val.clone());
    if persist
        && !cfg!(test)
        && !os_keychain_denied()
        && let Some(path) = prefs::default_path()
    {
        let mut updates = BTreeMap::new();
        updates.insert(key.to_owned(), val);
        let _ = prefs::schedule_shared_ui_prefs_update(&path, &updates);
    }
}

pub(super) fn persist_picker_json(
    ws: &mut WingsWorkspace,
    key: &str,
    items: &[String],
    persist: bool,
) {
    persist_picker_raw(ws, key, serde_json::to_string(items).ok(), persist);
}

pub(super) fn bump_prefs(ws: &mut WingsWorkspace) {
    ws.live.project_cache.picker.prefs_revision =
        ws.live.project_cache.picker.prefs_revision.wrapping_add(1);
}

/// Builds the Settings Providers route used to re-authenticate an expired provider.
///
/// Opens Desktop's Providers Accounts page (`/settings?tab=providers&pview=accounts`); the
/// explicit user click also sends `wings.startProviderOAuth` so the embedded page invokes
/// Desktop's normal `startManualProviderOAuth` flow directly for `slug`.
pub(crate) fn provider_reconnect_route(slug: &str) -> String {
    if super::local::is_local_provider(slug) {
        return super::local::SETUP_ROUTE.to_owned();
    }
    "/settings?tab=providers&pview=accounts".to_owned()
}

fn open_reconnect_provider(
    ws: &mut WingsWorkspace,
    slug: &str,
    origin: Option<&PickerOrigin>,
    window: Option<&mut Window>,
    cx: &mut Context<WingsWorkspace>,
) {
    use crate::secondary::bridge_push_glue as bpg;
    let route = provider_reconnect_route(slug);
    let view_conn = origin.map(|o| (o.view_id, o.connection_id.as_str()));
    let target = (!super::local::is_local_provider(slug))
        .then(|| slug.trim())
        .filter(|s| bpg::is_valid_provider_slug(s))
        .map(|s| bpg::provider_oauth_target(ws, s, view_conn, cx));
    bpg::open_provider_reconnect(ws, route, target, window, cx);
}

pub(super) fn tab_model_matches_key(c: &Client, tab: &Tab, key: &str) -> bool {
    let m = if tab.chat.model.model.is_empty() {
        c.default_for(tab)
    } else {
        &tab.chat.model
    };
    if m.model.is_empty() {
        return false;
    }
    if key.starts_with("::") {
        picker_model_key("", &m.model) == key
    } else {
        picker_model_key(&m.provider, &m.model) == key
    }
}

pub(crate) fn discard_staged_custom_saves(ws: &mut WingsWorkspace) {
    let orphaned = std::mem::take(&mut ws.live.project_cache.picker.staged_custom_saves);
    for entry in &orphaned {
        revert_optimistic_custom(ws, entry, None);
    }
}

fn take_matching_staged_custom(
    ws: &mut WingsWorkspace,
    raw_provider: Option<&str>,
    chosen: &Model,
) -> Option<CustomModelEntry> {
    let raw = raw_provider.map(str::trim).unwrap_or("");
    let staged = &mut ws.live.project_cache.picker.staged_custom_saves;
    let pos = staged.iter().position(|c| {
        c.model == chosen.model
            && (c.provider.eq_ignore_ascii_case(&chosen.provider)
                || (!raw.is_empty() && c.provider.eq_ignore_ascii_case(raw)))
    })?;
    Some(staged.remove(pos))
}

fn commit_custom_entry(ws: &mut WingsWorkspace, entry: CustomModelEntry, persist: bool) {
    let picker = &mut ws.live.project_cache.picker;
    let exists = picker
        .prefs
        .custom_models
        .iter()
        .any(|x| x.provider.eq_ignore_ascii_case(&entry.provider) && x.model == entry.model);
    if exists {
        return;
    }
    let key = picker_model_key(&entry.provider, &entry.model);
    if let Some(vis) = picker.prefs.visible.as_mut() {
        vis.retain(|k| !is_provider_sentinel(k, &entry.provider));
        vis.insert(key.clone());
    }
    picker.prefs.custom_models.push(entry.clone());
    let p2 = &mut ws.workspace.composer.model_picker.p2;
    if !p2
        .custom_models
        .iter()
        .any(|x| x.provider.eq_ignore_ascii_case(&entry.provider) && x.model == entry.model)
    {
        p2.custom_models.push(entry);
    }
    p2.visible_keys
        .retain(|k| !is_provider_sentinel(k, key.split_once("::").map_or("", |(p, _)| p)));
    p2.visible_keys.insert(key);
    let enc = picker_encode_custom_models(&ws.live.project_cache.picker.prefs.custom_models);
    persist_picker_raw(ws, KEY_CUSTOM, enc, persist);
    if let Some(vis) = ws.live.project_cache.picker.prefs.visible.as_ref() {
        let list: Vec<String> = vis.iter().cloned().collect();
        persist_picker_json(ws, KEY_VISIBLE, &list, persist);
    }
    bump_prefs(ws);
    ws.live.project_cache.invalidate_models();
}

fn commit_recent(ws: &mut WingsWorkspace, key: String, at_ms: u64, persist: bool) {
    picker_record_recent(
        &mut ws.live.project_cache.picker.prefs.recent_models,
        key,
        at_ms,
    );
    let enc = picker_encode_recent_models(&ws.live.project_cache.picker.prefs.recent_models);
    persist_picker_raw(ws, KEY_RECENTS, enc, persist);
    bump_prefs(ws);
}

fn commit_model_pick(ws: &mut WingsWorkspace, pick: PendingModelPick, persist: bool) {
    if let Some(entry) = pick.custom_save {
        commit_custom_entry(ws, entry, persist);
    }
    if pick.slug_grouped && !pick.provider.is_empty() && !pick.model_id.is_empty() {
        commit_recent(ws, pick.key, pick.at_ms, persist);
    }
}

fn discard_model_pick(
    ws: &mut WingsWorkspace,
    pick: PendingModelPick,
    catalog: &[wings_protocol::core::CatalogProvider],
) {
    ws.live
        .project_cache
        .picker
        .pending_restore_presets
        .retain(|r| {
            !(r.view_id == pick.view_id
                && r.binding == pick.binding
                && r.rpc_id == Some(pick.rpc_id))
        });
    if let Some(ref entry) = pick.custom_save {
        revert_optimistic_custom(ws, entry, Some(catalog));
    }
}

fn discard_pending_picks_for_view(
    ws: &mut WingsWorkspace,
    view_id: u64,
    catalog: &[wings_protocol::core::CatalogProvider],
) {
    ws.live
        .project_cache
        .picker
        .pending_restore_presets
        .retain(|r| r.view_id != view_id);
    let all = std::mem::take(&mut ws.live.project_cache.picker.pending_model_picks);
    let mut kept = Vec::new();
    for pick in all {
        if pick.view_id == view_id {
            discard_model_pick(ws, pick, catalog);
        } else {
            kept.push(pick);
        }
    }
    ws.live.project_cache.picker.pending_model_picks = kept;
}

/// Reconciles pending `Client::model` picks against explicit settled outcomes
/// and live tab state, returning accepted `(view_id, binding, rpc_id)` tuples.
pub(super) fn reconcile_pending_model_picks(
    ws: &mut WingsWorkspace,
    persist: bool,
    cx: &mut Context<WingsWorkspace>,
) -> HashSet<(u64, u64, u64)> {
    let mut accepted_rpcs = HashSet::new();
    if !cx.has_global::<ProtocolClientGlobal>() {
        let all = std::mem::take(&mut ws.live.project_cache.picker.pending_model_picks);
        for pick in all {
            discard_model_pick(ws, pick, &[]);
        }
        return accepted_rpcs;
    }
    let mut pick_keys: HashSet<(u64, u64, u64)> = ws
        .live
        .project_cache
        .picker
        .pending_model_picks
        .iter()
        .filter(|p| origin_matches_live(ws, &p.connection_id, p.connection_generation))
        .map(|p| (p.view_id, p.binding, p.rpc_id))
        .collect();
    pick_keys.extend(
        ws.live
            .project_cache
            .picker
            .pending_restore_presets
            .iter()
            .filter(|r| origin_matches_live(ws, &r.connection_id, r.connection_generation))
            .filter_map(|r| r.rpc_id.map(|id| (r.view_id, r.binding, id))),
    );
    let outcomes_vec = if pick_keys.is_empty() {
        Vec::new()
    } else {
        cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
            g.0.take_matching_model_pick_outcomes(&pick_keys)
        })
    };
    let mut outcomes: HashMap<(u64, u64, u64), bool> = HashMap::with_capacity(outcomes_vec.len());
    for o in outcomes_vec {
        let k = (o.view_id, o.binding, o.rpc_id);
        if o.accepted {
            accepted_rpcs.insert(k);
        } else {
            ws.live
                .project_cache
                .picker
                .pending_restore_presets
                .retain(|r| {
                    !(r.view_id == o.view_id
                        && r.binding == o.binding
                        && r.rpc_id == Some(o.rpc_id))
                });
        }
        outcomes.insert(k, o.accepted);
    }
    if ws.live.project_cache.picker.pending_model_picks.is_empty() {
        return accepted_rpcs;
    }
    let pending = std::mem::take(&mut ws.live.project_cache.picker.pending_model_picks);
    enum Decision {
        Keep,
        Commit,
        Discard,
    }
    let decisions: Vec<Decision> = {
        let c = &cx.global::<ProtocolClientGlobal>().0;
        pending
            .iter()
            .map(|pick| {
                if !origin_matches_live(ws, &pick.connection_id, pick.connection_generation) {
                    return Decision::Discard;
                }
                if let Some(&accepted) = outcomes.get(&(pick.view_id, pick.binding, pick.rpc_id)) {
                    return if accepted {
                        Decision::Commit
                    } else {
                        Decision::Discard
                    };
                }
                let Some(tab) = c.index_of(pick.view_id).and_then(|i| c.tabs.get(i)) else {
                    return Decision::Discard;
                };
                if tab.binding != pick.binding {
                    return Decision::Discard;
                }
                if c.has_pending_rpc_for_view(pick.view_id, pick.rpc_id) {
                    return Decision::Keep;
                }
                if tab.has_pending_confirmation() || !tab.error.trim().is_empty() {
                    return Decision::Discard;
                }
                let deferred_msg = format!("{} applies from your next message", pick.model_id);
                if tab_model_matches_key(c, tab, &pick.key) || tab.chat.status == deferred_msg {
                    Decision::Commit
                } else {
                    Decision::Discard
                }
            })
            .collect()
    };
    let has_discard = decisions.iter().any(|d| matches!(d, Decision::Discard));
    let cat = if has_discard {
        catalog_for_revert(ws, cx)
    } else {
        Vec::new()
    };
    let mut kept = Vec::new();
    for (pick, decision) in pending.into_iter().zip(decisions) {
        match decision {
            Decision::Keep => kept.push(pick),
            Decision::Commit => commit_model_pick(ws, pick, persist),
            Decision::Discard => discard_model_pick(ws, pick, &cat),
        }
    }
    ws.live.project_cache.picker.pending_model_picks = kept;
    accepted_rpcs
}

/// Drains queued Phase 2 composer picker effects into prefs and the live client,
/// staging custom saves until `Client::model` succeeds and binding session-affecting
/// effects to the captured origin `(view_id, connection_generation)`.
/// Returns `true` when live client model, effort, or option state was mutated locally.
pub(super) fn drain_picker_effects_in(
    ws: &mut WingsWorkspace,
    persist: bool,
    mut window: Option<&mut Window>,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    let eff = std::mem::take(&mut ws.workspace.composer.model_picker.p2.pending_effects);
    if eff.is_empty() {
        return false;
    }
    let origin = if ws.is_live_mode() && cx.has_global::<ProtocolClientGlobal>() {
        resolve_effect_origin(ws, &cx.global::<ProtocolClientGlobal>().0)
    } else {
        None
    };
    let mut client_mutated = false;
    for w in eff.presets {
        client_mutated |= apply_preset_write(ws, w, persist, origin.clone(), cx);
    }
    let mut just_staged = Vec::new();
    if !eff.custom_saves.is_empty() {
        let cat = catalog_for_revert(ws, cx);
        for entry in eff.custom_saves {
            let picker = &mut ws.live.project_cache.picker;
            let exists_saved = picker.prefs.custom_models.iter().any(|x| {
                x.provider.eq_ignore_ascii_case(&entry.provider) && x.model == entry.model
            });
            let exists_staged = picker.staged_custom_saves.iter().any(|x| {
                x.provider.eq_ignore_ascii_case(&entry.provider) && x.model == entry.model
            });
            if !exists_saved {
                if !exists_staged {
                    picker.staged_custom_saves.push(entry.clone());
                }
                // Keep optimistic custom entry and visibility out of the editable
                // set until the model-pick RPC is accepted.
                revert_optimistic_custom(ws, &entry, Some(&cat));
                just_staged.push(entry);
            }
        }
    }
    if eff.visibility_reset {
        ws.live.project_cache.picker.prefs.visible = None;
        persist_picker_raw(ws, KEY_VISIBLE, None, persist);
        bump_prefs(ws);
        ws.live.project_cache.invalidate_models();
    } else if let Some(list) = eff.visibility_save {
        let mut set = normalize_visibility_list(list);
        if !just_staged.is_empty()
            && strip_pending_custom_visibility(
                &mut set,
                ws.live.project_cache.picker.prefs.visible.as_ref(),
                &just_staged,
            )
        {
            ws.workspace.composer.model_picker.p2.visible_keys = set.clone();
        }
        let sorted: Vec<String> = set.iter().cloned().collect();
        ws.live.project_cache.picker.prefs.visible = Some(set);
        persist_picker_json(ws, KEY_VISIBLE, &sorted, persist);
        bump_prefs(ws);
        ws.live.project_cache.invalidate_models();
    }
    if eff.follow_default
        && ws.is_live_mode()
        && cx.has_global::<ProtocolClientGlobal>()
        && let Some(ref origin) = origin
    {
        let is_selected = displayed_tab_for(ws, &cx.global::<ProtocolClientGlobal>().0)
            .is_some_and(|t| t.view_id == origin.view_id);
        let cleared = cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
            let same =
                g.0.index_of(origin.view_id)
                    .and_then(|i| g.0.tabs.get(i))
                    .is_some_and(|t| t.binding == origin.binding);
            same && g.0.follow_default_model_for(origin.view_id)
        });
        let cat = catalog_for_revert(ws, cx);
        discard_pending_picks_for_view(ws, origin.view_id, &cat);
        if cleared {
            client_mutated = true;
        }
        if cleared || is_selected {
            ws.live.project_cache.invalidate_models();
        }
        if is_selected {
            ws.workspace.composer.model_picker.p2.can_follow_default = false;
        }
    }
    if let Some(slug) = eff.reconnect_provider {
        open_reconnect_provider(ws, &slug, origin.as_ref(), window.take(), cx);
    }
    client_mutated
}

pub(super) fn finish_model_selection(
    ws: &mut WingsWorkspace,
    req: ModelPickFinish<'_>,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    let custom_save = take_matching_staged_custom(ws, req.raw_provider, req.chosen);
    let prov = req.chosen.provider.trim();
    let model_id = req.chosen.model.trim();
    let key = picker_model_key(prov, model_id);
    let slug_grouped = ws.workspace.composer.model_picker.slug_grouped;
    let at_ms = if cx.has_global::<ProtocolClientGlobal>() {
        cx.global::<ProtocolClientGlobal>()
            .0
            .status_metrics()
            .now_ms
    } else {
        0
    };
    let cat = catalog_for_revert(ws, cx);
    let Some(origin) = req.origin else {
        if let Some(ref entry) = custom_save {
            revert_optimistic_custom(ws, entry, Some(&cat));
        }
        return false;
    };
    match req.outcome {
        ModelWriteOutcome::Ignored => {
            if let Some(ref entry) = custom_save {
                revert_optimistic_custom(ws, entry, Some(&cat));
            }
            false
        }
        ModelWriteOutcome::AppliedDraft { binding } => {
            discard_pending_picks_for_view(ws, origin.view_id, &cat);
            if let Some(entry) = custom_save {
                commit_custom_entry(ws, entry, req.persist);
            }
            if slug_grouped && !prov.is_empty() && !model_id.is_empty() {
                commit_recent(ws, key.clone(), at_ms, req.persist);
                queue_preset_restore(
                    ws,
                    &origin,
                    binding,
                    None,
                    req.restore_preset,
                    req.restore_key,
                    &key,
                );
            }
            let _ = super::presets::maybe_restore_saved_preset(ws, &HashSet::new(), cx);
            true
        }
        ModelWriteOutcome::PendingRpc { rpc_id, binding } => {
            discard_pending_picks_for_view(ws, origin.view_id, &cat);
            ws.live
                .project_cache
                .picker
                .pending_model_picks
                .push(PendingModelPick {
                    key: key.clone(),
                    provider: prov.to_owned(),
                    model_id: model_id.to_owned(),
                    custom_save,
                    at_ms,
                    view_id: origin.view_id,
                    connection_id: origin.connection_id.clone(),
                    connection_generation: origin.connection_generation,
                    binding,
                    rpc_id,
                    slug_grouped,
                });
            if slug_grouped && !prov.is_empty() && !model_id.is_empty() {
                queue_preset_restore(
                    ws,
                    &origin,
                    binding,
                    Some(rpc_id),
                    req.restore_preset,
                    req.restore_key,
                    &key,
                );
            }
            false
        }
    }
}

fn queue_preset_restore(
    ws: &mut WingsWorkspace,
    origin: &PickerOrigin,
    binding: u64,
    rpc_id: Option<u64>,
    restore_preset: bool,
    restore_key: Option<String>,
    target_key: &str,
) {
    if !restore_preset {
        return;
    }
    let preset_key = restore_key.unwrap_or_else(|| target_key.to_owned());
    if !ws
        .live
        .project_cache
        .picker
        .prefs
        .presets
        .contains_key(&preset_key)
    {
        return;
    }
    ws.live
        .project_cache
        .picker
        .pending_restore_presets
        .retain(|r| r.view_id != origin.view_id);
    ws.live
        .project_cache
        .picker
        .pending_restore_presets
        .push(PendingPresetRestore {
            preset_key,
            target_key: target_key.to_owned(),
            view_id: origin.view_id,
            connection_id: origin.connection_id.clone(),
            connection_generation: origin.connection_generation,
            binding,
            rpc_id,
        });
}

/// Immediate dispatch hook for `ComposerAction::Picker(_)` with optional window
/// for synchronous reconnect navigation and focus restore.
pub(crate) fn handle_picker_action_in(
    ws: &mut WingsWorkspace,
    action: ComposerAction,
    mut window: Option<&mut Window>,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    let was_open = ws.workspace.composer.open_menu == ComposerMenu::Model;
    if was_open && ws.is_stale_picker_action(&action, cx) {
        return false;
    }
    use {ComposerAction as A, PickerAction as P};
    let rows_changed = matches!(
        action,
        A::ToggleModelFavorite { .. }
            | A::ToggleProviderCollapse(_)
            | A::Picker(P::ToggleActiveFavorite | P::ToggleFavoritesOnly)
    );
    let prev_vis = matches!(action, A::Picker(P::SubmitCustomModel { .. }))
        .then(|| ws.workspace.composer.model_picker.p2.visible_keys.clone());
    let changed = ws.workspace.composer.apply_action(action);
    if changed {
        if rows_changed && let Some(session) = &ws.live.project_cache.picker.session {
            session.rows_changed(&mut ws.workspace.composer);
        }
        let persist = ws.options.state_preset.is_none();
        let had_vis_effect = {
            let eff = &ws.workspace.composer.model_picker.p2.pending_effects;
            eff.visibility_save.is_some() || eff.visibility_reset
        };
        let mut mutated = drain_picker_effects_in(ws, persist, window.as_deref_mut(), cx);
        if let Some(prev_vis) = prev_vis.filter(|_| !had_vis_effect) {
            ws.workspace.composer.model_picker.p2.visible_keys = prev_vis;
        }
        mutated |= sync_picker_lifecycle_inner(ws, cx);
        let closed = was_open && ws.workspace.composer.open_menu != ComposerMenu::Model;
        if closed {
            mutated |= on_model_picker_close_inner(ws, cx);
        }
        if mutated && ws.is_live_mode() && cx.has_global::<ProtocolClientGlobal>() {
            crate::project_rpcs_ext::reproject(ws, cx);
        }
        if closed {
            let _ = ws.restore_composer_focus_after_picker(window, cx);
        }
        cx.notify();
    }
    changed
}

/// Immediate dispatch hook for `ComposerAction::Picker(_)`.
pub(crate) fn handle_picker_action(
    ws: &mut WingsWorkspace,
    action: ComposerAction,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    handle_picker_action_in(ws, action, None, cx)
}

/// Stages pending picker effects and captures the originating `(view_id, binding, conn)`
/// before dispatching a live model selection.
pub(crate) fn prepare_model_selection(
    ws: &mut WingsWorkspace,
    cx: &mut Context<WingsWorkspace>,
) -> Option<PickerOrigin> {
    let persist = ws.options.state_preset.is_none();
    let _ = drain_picker_effects_in(ws, persist, None, cx);
    if ws.is_live_mode() && cx.has_global::<ProtocolClientGlobal>() {
        resolve_effect_origin(ws, &cx.global::<ProtocolClientGlobal>().0)
    } else {
        None
    }
}

/// Commits, holds, or discards custom-model and recent writes after `select_model_for_view`.
pub(crate) fn complete_model_selection(
    ws: &mut WingsWorkspace,
    origin: Option<PickerOrigin>,
    raw_provider: Option<&str>,
    chosen: &Model,
    outcome: ModelWriteOutcome,
    cx: &mut Context<WingsWorkspace>,
) {
    let persist = ws.options.state_preset.is_none();
    let _ = finish_model_selection(
        ws,
        ModelPickFinish {
            origin,
            raw_provider,
            chosen,
            outcome,
            restore_preset: true,
            restore_key: None,
            persist,
        },
        cx,
    );
}

/// Commits any matching staged custom model after a local fixture selection succeeds.
pub(crate) fn commit_staged_custom_for_fixture(
    ws: &mut WingsWorkspace,
    provider: Option<&str>,
    model_id: &str,
) {
    let chosen = Model {
        provider: provider.map(str::trim).unwrap_or("").to_owned(),
        model: model_id.to_owned(),
    };
    if let Some(entry) = take_matching_staged_custom(ws, provider, &chosen) {
        let persist = ws.options.state_preset.is_none();
        commit_custom_entry(ws, entry, persist);
    }
}
