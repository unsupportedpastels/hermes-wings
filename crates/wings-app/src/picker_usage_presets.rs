//! Per-model preset application, fenced rollback, preset restoration, and
//! fast-variant / daybreak / extended-context toggle routing.

use std::collections::{BTreeMap, HashMap, HashSet};

use gpui::{BorrowAppContext, Context};
use wings_composer::model::PendingPresetWrite;
use wings_composer::model::model_picker_usage::picker_model_key;
use wings_protocol::core::effort::{EffortWriteOutcome, ModelWriteOutcome, OptionToggle};
use wings_protocol::core::model_label::context_pick_base;
use wings_protocol::core::{Client, Model, Phase};

use super::effects::{
    ModelPickFinish, PendingPresetRestore, PickerOrigin, bump_prefs, finish_model_selection,
    origin_matches_live, persist_picker_raw, tab_model_matches_key,
};
use crate::globals::ProtocolClientGlobal;
use crate::prefs::prefs_aux::{
    PICKER_KEY_PRESETS as KEY_PRESETS, PendingActivePreset, PresetDimension, SavedModelPreset,
    picker_effort_wire as effort_wire, picker_encode_presets, picker_send_service_tier_for_view,
};
use crate::workspace::WingsWorkspace;

const DEFERRED_EFFORT_STATUS: &str = "Reasoning change queued for next turn";

fn resolve_catalog_slug(c: &Client, provider: &str) -> String {
    let prov = provider.trim();
    if prov.is_empty() {
        return String::new();
    }
    c.model_catalog
        .iter()
        .find(|p| p.slug.trim().eq_ignore_ascii_case(prov))
        .map_or_else(|| prov.to_owned(), |p| p.slug.clone())
}

fn row_fast_and_variants(
    ws: &WingsWorkspace,
    c: &Client,
    key: &str,
    provider: &str,
    id: &str,
) -> (bool, Option<String>, Option<String>) {
    if let Some(caps) = ws.workspace.composer.model_picker.p2.row_caps.get(key) {
        return (
            caps.fast_param,
            caps.fast_variant_id.clone(),
            caps.context_variant_id.clone(),
        );
    }
    let prov = c
        .model_catalog
        .iter()
        .find(|p| p.slug.trim().eq_ignore_ascii_case(provider.trim()));
    let fast_param = prov
        .and_then(|p| p.capabilities.get(id))
        .is_some_and(|mc| mc.fast);
    let fast_sib = format!("{id}-fast");
    let ctx_sib = format!("{id}-900k");
    let fast_var = prov
        .filter(|p| p.models.iter().any(|m| m == &fast_sib))
        .map(|_| fast_sib);
    let ctx_var = prov
        .filter(|p| p.models.iter().any(|m| m == &ctx_sib))
        .map(|_| ctx_sib);
    (fast_param, fast_var, ctx_var)
}

pub(super) fn apply_preset_write(
    ws: &mut WingsWorkspace,
    w: PendingPresetWrite,
    persist: bool,
    origin: Option<PickerOrigin>,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    let key = picker_model_key(&w.provider, &w.id);
    let prev = ws
        .live
        .project_cache
        .picker
        .prefs
        .presets
        .get(&key)
        .cloned();
    let eff_prev = if w.patch.effort.is_some() {
        supersede_dimension(
            &mut ws.live.project_cache.picker.pending_active_presets,
            &key,
            PresetDimension::Effort,
            prev.as_ref().and_then(|p| p.effort.clone()),
        )
    } else {
        None
    };
    let tier_prev = if w.patch.service_tier.is_some() {
        supersede_dimension(
            &mut ws.live.project_cache.picker.pending_active_presets,
            &key,
            PresetDimension::ServiceTier,
            prev.as_ref().and_then(|p| p.service_tier.clone()),
        )
    } else {
        None
    };
    let mut next = prev.clone().unwrap_or_default();
    if let Some(ref eff) = w.patch.effort {
        next.effort = eff.clone();
    }
    if let Some(ref tier) = w.patch.service_tier {
        next.service_tier = tier.clone();
    }
    if w.patch.effort.is_some() || w.patch.service_tier.is_some() {
        if next.effort.is_none() && next.service_tier.is_none() {
            ws.live.project_cache.picker.prefs.presets.remove(&key);
        } else {
            ws.live
                .project_cache
                .picker
                .prefs
                .presets
                .insert(key.clone(), next.clone());
        }
        let encoded = picker_encode_presets(&ws.live.project_cache.picker.prefs.presets);
        persist_picker_raw(ws, KEY_PRESETS, encoded, persist);
        bump_prefs(ws);
    }
    if !ws.is_live_mode() || !cx.has_global::<ProtocolClientGlobal>() {
        return false;
    }
    let Some(origin) = origin else {
        return false;
    };
    let (resolved_provider, fast_param, fast_variant_id, context_variant_id) = {
        let c = &cx.global::<ProtocolClientGlobal>().0;
        let (fp, fv, cv) = row_fast_and_variants(ws, c, &key, &w.provider, &w.id);
        (resolve_catalog_slug(c, &w.provider), fp, fv, cv)
    };
    let mut client_mutated = false;
    let mut model_swaps: Vec<(Model, bool, Option<String>)> = Vec::new();
    if w.active {
        let expected_effort = w.patch.effort.as_ref().and_then(Clone::clone);
        let is_ultrafast = w
            .patch
            .service_tier
            .as_ref()
            .is_some_and(|t| t.as_deref() == Some("ultrafast"));
        let fast_variant_only = w.patch.fast_variant.is_some() && !fast_param && !is_ultrafast;
        let (effort_out, tier_out) = cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
            let eff_out = match expected_effort.as_deref().and_then(effort_wire) {
                Some(lvl) => g.0.set_effort_for_view(origin.view_id, lvl, origin.binding),
                None => EffortWriteOutcome::Ignored,
            };
            let t_out = if fast_variant_only {
                EffortWriteOutcome::Ignored
            } else if let Some(ref tier) = w.patch.service_tier {
                picker_send_service_tier_for_view(
                    &mut g.0,
                    origin.view_id,
                    tier.as_deref(),
                    origin.binding,
                )
            } else {
                EffortWriteOutcome::Ignored
            };
            (eff_out, t_out)
        });
        if !matches!(effort_out, EffortWriteOutcome::Ignored)
            || !matches!(tier_out, EffortWriteOutcome::Ignored)
        {
            client_mutated = true;
        }
        if let EffortWriteOutcome::PendingRpc(rpc_id) = effort_out {
            push_pending_active(
                ws,
                &key,
                PresetDimension::Effort,
                eff_prev,
                next.effort.clone(),
                &origin,
                rpc_id,
            );
        }
        if let EffortWriteOutcome::PendingRpc(rpc_id) = tier_out {
            push_pending_active(
                ws,
                &key,
                PresetDimension::ServiceTier,
                tier_prev,
                next.service_tier,
                &origin,
                rpc_id,
            );
        }
        if fast_variant_only && let Some(fast_on) = w.patch.fast_variant {
            let base =
                w.id.strip_suffix("-fast")
                    .filter(|b| !b.is_empty())
                    .unwrap_or(&w.id);
            let target_id = if fast_on {
                fast_variant_id.unwrap_or_else(|| format!("{base}-fast"))
            } else {
                base.to_owned()
            };
            model_swaps.push((
                Model {
                    provider: resolved_provider.clone(),
                    model: target_id,
                },
                false,
                None,
            ));
        }
    }
    // Daybreak is profile-scoped, so both active and inactive rows dispatch it.
    if let Some(db) = w.patch.daybreak {
        let out = cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
            g.0.set_model_option_for_view(
                origin.view_id,
                OptionToggle::Daybreak(db),
                origin.binding,
            )
        });
        if !matches!(out, EffortWriteOutcome::Ignored) {
            client_mutated = true;
        }
    }
    // Extended context switches to/from the sibling model on both active and inactive rows.
    if let Some(ctx_on) = w.patch.extended_context {
        let base = context_pick_base(&w.id)
            .filter(|b| !b.is_empty())
            .unwrap_or(&w.id);
        let target_id = if ctx_on {
            context_variant_id.unwrap_or_else(|| format!("{base}-900k"))
        } else {
            base.to_owned()
        };
        let restore_key = (!w.active).then(|| key.clone());
        model_swaps.push((
            Model {
                provider: resolved_provider,
                model: target_id,
            },
            !w.active,
            restore_key,
        ));
    }
    for (chosen, restore_preset, restore_key) in model_swaps {
        let outcome = cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
            g.0.select_model_for_view_with_binding(
                origin.view_id,
                origin.binding,
                chosen.clone(),
                None,
            )
        });
        if finish_model_selection(
            ws,
            ModelPickFinish {
                origin: Some(origin.clone()),
                raw_provider: Some(&w.provider),
                chosen: &chosen,
                outcome,
                restore_preset,
                restore_key,
                persist,
            },
            cx,
        ) {
            client_mutated = true;
        }
    }
    client_mutated
}

fn supersede_dimension(
    pending: &mut [PendingActivePreset],
    key: &str,
    dim: PresetDimension,
    fallback_prev: Option<String>,
) -> Option<String> {
    let mut baseline = fallback_prev;
    let mut best_seq = 0;
    for item in pending.iter_mut() {
        if item.key == key && item.dimension == dim {
            if !item.superseded && item.write_seq >= best_seq {
                best_seq = item.write_seq;
                baseline = item.previous_value.clone();
            }
            item.superseded = true;
        }
    }
    baseline
}

fn push_pending_active(
    ws: &mut WingsWorkspace,
    key: &str,
    dimension: PresetDimension,
    previous_value: Option<String>,
    written_value: Option<String>,
    origin: &PickerOrigin,
    rpc_id: u64,
) {
    let picker = &mut ws.live.project_cache.picker;
    picker.preset_write_seq = picker.preset_write_seq.wrapping_add(1).max(1);
    let write_seq = picker.preset_write_seq;
    picker.pending_active_presets.push(PendingActivePreset {
        key: key.to_owned(),
        dimension,
        previous_value,
        written_value,
        view_id: origin.view_id,
        connection_id: origin.connection_id.clone(),
        connection_generation: origin.connection_generation,
        binding: origin.binding,
        rpc_id,
        write_seq,
        confirmed_seq: 0,
        superseded: false,
    });
}

fn preset_dim_value<'a>(
    presets: &'a BTreeMap<String, SavedModelPreset>,
    key: &str,
    dim: PresetDimension,
) -> Option<&'a str> {
    let entry = presets.get(key)?;
    match dim {
        PresetDimension::Effort => entry.effort.as_deref(),
        PresetDimension::ServiceTier => entry.service_tier.as_deref(),
    }
}

fn set_preset_dim_value(
    presets: &mut BTreeMap<String, SavedModelPreset>,
    key: &str,
    dim: PresetDimension,
    val: Option<String>,
) {
    let mut entry = presets.get(key).cloned().unwrap_or_default();
    match dim {
        PresetDimension::Effort => entry.effort = val,
        PresetDimension::ServiceTier => entry.service_tier = val,
    }
    if entry.effort.is_none() && entry.service_tier.is_none() {
        presets.remove(key);
    } else {
        presets.insert(key.to_owned(), entry);
    }
}

pub(super) fn reconcile_pending_active_presets(
    ws: &mut WingsWorkspace,
    persist: bool,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    if !cx.has_global::<ProtocolClientGlobal>()
        || ws
            .live
            .project_cache
            .picker
            .pending_active_presets
            .is_empty()
    {
        return false;
    }
    let speed_keys: HashSet<(u64, u64, u64)> = ws
        .live
        .project_cache
        .picker
        .pending_active_presets
        .iter()
        .filter(|i| {
            i.dimension == PresetDimension::ServiceTier
                && origin_matches_live(ws, &i.connection_id, i.connection_generation)
        })
        .map(|i| (i.view_id, i.binding, i.rpc_id))
        .collect();
    let opt_outcomes = if speed_keys.is_empty() {
        Vec::new()
    } else {
        cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
            g.0.take_matching_option_write_outcomes(&speed_keys)
        })
    };
    let opt_map: HashMap<(u64, u64, u64), bool> = opt_outcomes
        .into_iter()
        .map(|o| ((o.view_id, o.binding, o.rpc_id), o.accepted))
        .collect();
    let pending = std::mem::take(&mut ws.live.project_cache.picker.pending_active_presets);
    enum Verdict {
        Keep,
        Confirm,
        Rollback { unconfirmed_speed: bool },
        Drop,
    }
    let verdicts: Vec<Verdict> = {
        let c = &cx.global::<ProtocolClientGlobal>().0;
        pending
            .iter()
            .map(|item| {
                if !origin_matches_live(ws, &item.connection_id, item.connection_generation) {
                    return Verdict::Drop;
                }
                let Some(tab) = c.index_of(item.view_id).and_then(|i| c.tabs.get(i)) else {
                    return Verdict::Drop;
                };
                if tab.binding != item.binding {
                    return Verdict::Drop;
                }
                if c.has_pending_rpc_for_view(item.view_id, item.rpc_id) {
                    return Verdict::Keep;
                }
                match item.dimension {
                    PresetDimension::Effort => {
                        let has_err = !tab.error.trim().is_empty();
                        let deferred = tab.chat.status == DEFERRED_EFFORT_STATUS;
                        let confirmed = c.effort_options(tab).map(|e| e.current);
                        let mismatch = has_err
                            || (!deferred
                                && item.written_value.as_deref().is_some_and(|e| {
                                    confirmed.is_some_and(|cur| !cur.eq_ignore_ascii_case(e))
                                }));
                        if mismatch {
                            Verdict::Rollback {
                                unconfirmed_speed: false,
                            }
                        } else {
                            Verdict::Confirm
                        }
                    }
                    // Speed writes (`config.set`) drop errors without setting `tab.error`,
                    // so only an explicit acceptance confirms them; disappearance fails closed.
                    PresetDimension::ServiceTier => {
                        if c.phase != Phase::Online {
                            Verdict::Drop
                        } else {
                            match opt_map.get(&(item.view_id, item.binding, item.rpc_id)) {
                                Some(&true) => Verdict::Confirm,
                                Some(&false) => Verdict::Rollback {
                                    unconfirmed_speed: false,
                                },
                                None => Verdict::Rollback {
                                    unconfirmed_speed: true,
                                },
                            }
                        }
                    }
                }
            })
            .collect()
    };
    let (mut kept, mut rolled, mut speed_rolled) = (Vec::new(), false, false);
    let mut confirmed: Vec<(String, PresetDimension, u64, Option<String>)> = Vec::new();
    let mut revert_speeds: Vec<(u64, u64, u64)> = Vec::new();
    let presets = &mut ws.live.project_cache.picker.prefs.presets;
    for (item, verdict) in pending.into_iter().zip(verdicts) {
        match verdict {
            Verdict::Keep => kept.push(item),
            Verdict::Drop => {}
            Verdict::Confirm => {
                confirmed.push((item.key, item.dimension, item.write_seq, item.written_value));
            }
            Verdict::Rollback { unconfirmed_speed } => {
                if !item.superseded
                    && preset_dim_value(presets, &item.key, item.dimension)
                        == item.written_value.as_deref()
                {
                    set_preset_dim_value(presets, &item.key, item.dimension, item.previous_value);
                    rolled = true;
                }
                if item.dimension == PresetDimension::ServiceTier {
                    speed_rolled = true;
                    if unconfirmed_speed {
                        revert_speeds.push((item.view_id, item.binding, item.rpc_id));
                    }
                }
            }
        }
    }
    confirmed.sort_by_key(|(_, _, seq, _)| *seq);
    for (key, dim, seq, val) in confirmed {
        for other in &mut kept {
            if other.key == key
                && other.dimension == dim
                && other.write_seq > seq
                && other.confirmed_seq < seq
            {
                other.previous_value = val.clone();
                other.confirmed_seq = seq;
            }
        }
    }
    ws.live.project_cache.picker.pending_active_presets = kept;
    if !revert_speeds.is_empty() {
        cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
            for (view_id, binding, rpc_id) in revert_speeds {
                g.0.revert_speed_write_for_view(view_id, binding, rpc_id);
            }
        });
    }
    if rolled {
        let encoded = picker_encode_presets(&ws.live.project_cache.picker.prefs.presets);
        persist_picker_raw(ws, KEY_PRESETS, encoded, persist);
        bump_prefs(ws);
    }
    if rolled || speed_rolled {
        ws.live.project_cache.invalidate_models();
    }
    rolled || speed_rolled
}

pub(super) fn maybe_restore_saved_preset(
    ws: &mut WingsWorkspace,
    accepted_rpcs: &HashSet<(u64, u64, u64)>,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    if ws
        .live
        .project_cache
        .picker
        .pending_restore_presets
        .is_empty()
        || !ws.is_live_mode()
        || !cx.has_global::<ProtocolClientGlobal>()
    {
        return false;
    }
    let pending = std::mem::take(&mut ws.live.project_cache.picker.pending_restore_presets);
    enum Action {
        Keep,
        Drop,
        Apply,
    }
    let actions: Vec<Action> = {
        let c = &cx.global::<ProtocolClientGlobal>().0;
        pending
            .iter()
            .map(|entry| {
                if !origin_matches_live(ws, &entry.connection_id, entry.connection_generation) {
                    return Action::Drop;
                }
                let Some(tab) = c.index_of(entry.view_id).and_then(|i| c.tabs.get(i)) else {
                    return Action::Drop;
                };
                if tab.binding != entry.binding {
                    return Action::Drop;
                }
                if let Some(rpc_id) = entry.rpc_id {
                    if c.has_pending_rpc_for_view(entry.view_id, rpc_id) {
                        return Action::Keep;
                    }
                    let explicit_ok =
                        accepted_rpcs.contains(&(entry.view_id, entry.binding, rpc_id));
                    if !explicit_ok
                        && (tab.has_pending_confirmation()
                            || !tab.error.trim().is_empty()
                            || !tab_model_matches_key(c, tab, &entry.target_key))
                    {
                        return Action::Drop;
                    }
                } else if !tab_model_matches_key(c, tab, &entry.target_key) {
                    return Action::Keep;
                }
                if c.models_loading() {
                    Action::Keep
                } else {
                    Action::Apply
                }
            })
            .collect()
    };
    let (mut kept, mut mutated) = (Vec::new(), false);
    for (entry, act) in pending.into_iter().zip(actions) {
        match act {
            Action::Keep => kept.push(entry),
            Action::Drop => {}
            Action::Apply => {
                let Some(preset) = ws
                    .live
                    .project_cache
                    .picker
                    .prefs
                    .presets
                    .get(&entry.preset_key)
                    .cloned()
                else {
                    continue;
                };
                let (prov, id) = entry.preset_key.split_once("::").unwrap_or(("", ""));
                let (fast_param, fast_variant_id, resolved_prov) = {
                    let c = &cx.global::<ProtocolClientGlobal>().0;
                    let (fp, fv, _) = row_fast_and_variants(ws, c, &entry.preset_key, prov, id);
                    (fp, fv, resolve_catalog_slug(c, prov))
                };
                let is_variant_only = !fast_param && fast_variant_id.is_some();
                let fast_sibling = preset
                    .service_tier
                    .as_deref()
                    .filter(|&t| {
                        t == "priority" && is_variant_only && entry.target_key == entry.preset_key
                    })
                    .and(fast_variant_id);
                let mut follow_up_rpc = None;
                cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
                    // Select the Fast sibling before applying saved effort because
                    // switching models on a draft clears `chat.effort` (K10).
                    if let Some(ref fid) = fast_sibling {
                        match g.0.select_model_for_view_with_binding(
                            entry.view_id,
                            entry.binding,
                            Model {
                                provider: resolved_prov.clone(),
                                model: fid.clone(),
                            },
                            None,
                        ) {
                            ModelWriteOutcome::AppliedDraft { .. } => mutated = true,
                            ModelWriteOutcome::PendingRpc { rpc_id, binding } => {
                                follow_up_rpc = Some((rpc_id, binding, fid.clone()));
                                return;
                            }
                            ModelWriteOutcome::Ignored => return,
                        }
                    }
                    if let Some(eff) = preset.effort.as_deref().and_then(effort_wire)
                        && matches!(
                            g.0.set_effort_for_view(entry.view_id, eff, entry.binding),
                            EffortWriteOutcome::AppliedDraft
                        )
                    {
                        mutated = true;
                    }
                    if let Some(ref tier) = preset.service_tier
                        && (tier == "ultrafast" || !is_variant_only)
                        && matches!(
                            picker_send_service_tier_for_view(
                                &mut g.0,
                                entry.view_id,
                                Some(tier.as_str()),
                                entry.binding,
                            ),
                            EffortWriteOutcome::AppliedDraft
                        )
                    {
                        mutated = true;
                    }
                });
                if let Some((rpc_id, binding, fid)) = follow_up_rpc
                    && preset.effort.is_some()
                {
                    kept.push(PendingPresetRestore {
                        preset_key: entry.preset_key,
                        target_key: picker_model_key(&resolved_prov, &fid),
                        view_id: entry.view_id,
                        connection_id: entry.connection_id,
                        connection_generation: entry.connection_generation,
                        binding,
                        rpc_id: Some(rpc_id),
                    });
                }
            }
        }
    }
    ws.live.project_cache.picker.pending_restore_presets = kept;
    mutated
}
