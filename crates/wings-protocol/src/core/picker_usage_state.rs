//! Instance-scoped state for `picker_usage` generations, `model.options` scopes,
//! and settled `Action::Model` / `config.set` option outcomes consumed by the picker.

use serde_json::Value;
use std::collections::{HashMap, HashSet};

use super::{Client, field};
use crate::core::Model;
use crate::core::new_chat_model::ModelChoice;

const MAX_MODELS_SCOPES: usize = 64;
const MAX_MODEL_PICK_OUTCOMES: usize = 128;
const MAX_OPTION_WRITE_OUTCOMES: usize = 128;
const MAX_OPTION_SCOPES: usize = 64;

/// Requesting tab/session/binding metadata for an in-flight `Action::Models` RPC.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::core) struct ModelsScope {
    pub view_id: Option<u64>,
    pub binding: u64,
    pub session_id: String,
    pub profile: String,
}

/// Settled outcome of a `session.mutate { operation: "model" }` RPC, fenced by
/// `(rpc_id, view_id, binding)` so custom-model and recent writes wait for acceptance.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelPickOutcome {
    pub rpc_id: u64,
    pub view_id: u64,
    pub binding: u64,
    pub provider: String,
    pub model: String,
    pub accepted: bool,
}

/// Settled outcome of a tracked `config.set` speed (`fast`) RPC, fenced by
/// `(rpc_id, view_id, binding)` so rejected writes roll back instead of confirming.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelOptionOutcome {
    pub rpc_id: u64,
    pub view_id: u64,
    pub binding: u64,
    pub accepted: bool,
}

/// Dispatch-time tab ownership and rollback baseline for an in-flight speed RPC.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::core) struct OptionWriteScope {
    pub view_id: u64,
    pub binding: u64,
    pub prev_fast_mode: bool,
    pub prev_service_tier: String,
    pub written_fast_mode: bool,
    pub written_service_tier: String,
}

/// Instance-scoped tracking for `picker_usage` generations, `model.options` scopes,
/// and settled `Action::Model` / speed-option outcomes.
#[derive(Clone, Debug, Default)]
pub(in crate::core) struct PickerUsageState {
    pub revision: u64,
    pub open_gen: u64,
    pub is_open: bool,
    /// The chat that the usage read under way names.
    pub asked_chat: Option<String>,
    /// When each agent slot's model list arrived.
    pub catalog_at: HashMap<u64, std::time::Instant>,
    /// The model picked for new chats, by agent slot.
    pub new_chat_models: HashMap<u64, Model>,
    /// Picks from the menu that wait for the gateway, as `(slot, rpc)`.
    pub new_chat_picks: HashSet<(u64, u64)>,
    pub new_chat_changes: Vec<super::super::new_chat_model::NewChatModelChange>,
    pub models_scopes: HashMap<(u64, u64), ModelsScope>,
    pub model_pick_outcomes: Vec<ModelPickOutcome>,
    pub option_write_scopes: HashMap<(u64, u64), OptionWriteScope>,
    pub latest_speed_rpc: HashMap<(u64, u64, u64), u64>,
    pub confirmed_speed_rpc: HashMap<(u64, u64, u64), u64>,
    pub option_write_outcomes: Vec<ModelOptionOutcome>,
    /// Sanitized single-line error from the latest failed `model.options` RPC for this profile.
    pub models_error: Option<String>,
}

fn drain_matching_outcomes<T, F>(
    outcomes: &mut Vec<T>,
    keys: &HashSet<(u64, u64, u64)>,
    key_of: F,
) -> Vec<T>
where
    F: Fn(&T) -> (u64, u64, u64),
{
    if keys.is_empty() || outcomes.is_empty() {
        return Vec::new();
    }
    let (mut matched, mut kept) = (Vec::new(), Vec::with_capacity(outcomes.len()));
    for item in std::mem::take(outcomes) {
        if keys.contains(&key_of(&item)) {
            matched.push(item);
        } else {
            kept.push(item);
        }
    }
    *outcomes = kept;
    matched
}

fn cap_rpc_map<K: Copy + Eq + std::hash::Hash>(map: &mut HashMap<K, u64>, key: K, val: u64) {
    if !map.contains_key(&key)
        && map.len() >= MAX_OPTION_SCOPES
        && let Some(oldest) = map.iter().min_by_key(|(_, id)| **id).map(|(k, _)| *k)
    {
        map.remove(&oldest);
    }
    map.insert(key, val);
}

impl PickerUsageState {
    pub fn reset(&mut self) {
        self.open_gen = self.open_gen.wrapping_add(1);
        self.is_open = false;
        self.models_scopes.clear();
        self.model_pick_outcomes.clear();
        self.option_write_scopes.clear();
        self.latest_speed_rpc.clear();
        self.confirmed_speed_rpc.clear();
        self.option_write_outcomes.clear();
        self.new_chat_picks.clear();
        self.models_error = None;
    }

    pub fn bump_revision(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }

    pub fn invalidate_open(&mut self) {
        self.open_gen = self.open_gen.wrapping_add(1);
    }

    pub fn record_models_scope(&mut self, slot: u64, rpc_id: u64, scope: ModelsScope) {
        if self.models_scopes.len() >= MAX_MODELS_SCOPES
            && let Some(oldest) = self.models_scopes.keys().min_by_key(|(_, id)| *id).copied()
        {
            self.models_scopes.remove(&oldest);
        }
        self.models_scopes.insert((slot, rpc_id), scope);
    }

    pub fn take_models_scope(&mut self, slot: u64, rpc_id: u64) -> Option<ModelsScope> {
        self.models_scopes.remove(&(slot, rpc_id))
    }
}

fn sanitize_models_error(raw: &str) -> String {
    const MAX_CHARS: usize = 240;
    let mut out = String::new();
    let mut prev_space = true;
    let mut count = 0usize;
    for ch in raw.chars() {
        let mapped = if ch.is_control() || ch.is_whitespace() {
            ' '
        } else {
            ch
        };
        if mapped == ' ' {
            if !prev_space && count < MAX_CHARS {
                out.push(' ');
                count += 1;
            }
            prev_space = true;
        } else {
            if count >= MAX_CHARS {
                out.truncate(out.trim_end().len());
                out.push('\u{2026}');
                return out;
            }
            out.push(mapped);
            count += 1;
            prev_space = false;
        }
    }
    out.truncate(out.trim_end().len());
    out
}

impl Client {
    /// Returns the sanitized single-line error from the latest failed `model.options` RPC, if any.
    pub fn models_error(&self) -> Option<&str> {
        self.picker_usage.models_error.as_deref()
    }

    pub(in crate::core) fn clear_models_error(&mut self) {
        if self.picker_usage.models_error.take().is_some() {
            self.picker_usage.bump_revision();
        }
    }

    pub(in crate::core) fn record_models_error(&mut self, rpc_id: u64, raw: &str) {
        let scope = self.picker_usage.take_models_scope(self.slot, rpc_id);
        if scope.as_ref().is_some_and(|s| s.profile != self.profile()) {
            return;
        }
        let redacted = self.redact(raw);
        let clean = sanitize_models_error(&redacted);
        let msg = if clean.is_empty() {
            "Model list unavailable".to_owned()
        } else {
            clean
        };
        if self.picker_usage.models_error.as_deref() != Some(msg.as_str()) {
            self.picker_usage.models_error = Some(msg);
            self.picker_usage.bump_revision();
        }
    }
}

impl PickerUsageState {
    pub fn retain_pending_slot(&mut self, slot: u64, pending_ids: &HashSet<u64>) {
        self.models_scopes
            .retain(|(s, id), _| *s != slot || pending_ids.contains(id));
    }

    pub fn record_model_pick_outcome(&mut self, outcome: ModelPickOutcome) {
        self.model_pick_outcomes.retain(|o| {
            !(o.rpc_id == outcome.rpc_id
                && o.view_id == outcome.view_id
                && o.binding == outcome.binding)
        });
        if self.model_pick_outcomes.len() >= MAX_MODEL_PICK_OUTCOMES {
            self.model_pick_outcomes.remove(0);
        }
        self.model_pick_outcomes.push(outcome);
    }

    pub fn record_option_write_scope(
        &mut self,
        slot: u64,
        rpc_id: u64,
        mut scope: OptionWriteScope,
        pending_ids: &HashSet<u64>,
    ) {
        if let Some((_, prior)) = self
            .option_write_scopes
            .iter()
            .filter(|((s, id), sc)| {
                *s == slot
                    && sc.view_id == scope.view_id
                    && sc.binding == scope.binding
                    && pending_ids.contains(id)
            })
            .max_by_key(|((_, id), _)| *id)
        {
            scope.prev_fast_mode = prior.prev_fast_mode;
            scope.prev_service_tier = prior.prev_service_tier.clone();
        }
        let owner = (slot, scope.view_id, scope.binding);
        if self.option_write_scopes.len() >= MAX_OPTION_SCOPES
            && let Some(oldest) = self
                .option_write_scopes
                .keys()
                .min_by_key(|(_, id)| *id)
                .copied()
        {
            self.option_write_scopes.remove(&oldest);
        }
        self.option_write_scopes.insert((slot, rpc_id), scope);
        let latest = self.latest_speed_rpc.get(&owner).copied().unwrap_or(0);
        if rpc_id >= latest {
            cap_rpc_map(&mut self.latest_speed_rpc, owner, rpc_id);
        }
    }

    pub fn settle_option_write_scope(
        &mut self,
        slot: u64,
        rpc_id: u64,
        accepted: bool,
        record_outcome: bool,
    ) -> Option<(OptionWriteScope, bool)> {
        let scope = self.option_write_scopes.remove(&(slot, rpc_id))?;
        let owner = (slot, scope.view_id, scope.binding);
        if record_outcome {
            self.option_write_outcomes.retain(|o| {
                !(o.rpc_id == rpc_id && o.view_id == scope.view_id && o.binding == scope.binding)
            });
            if self.option_write_outcomes.len() >= MAX_OPTION_WRITE_OUTCOMES {
                self.option_write_outcomes.remove(0);
            }
            self.option_write_outcomes.push(ModelOptionOutcome {
                rpc_id,
                view_id: scope.view_id,
                binding: scope.binding,
                accepted,
            });
        }
        let should_revert = if accepted {
            let confirmed = self.confirmed_speed_rpc.get(&owner).copied().unwrap_or(0);
            if rpc_id > confirmed {
                cap_rpc_map(&mut self.confirmed_speed_rpc, owner, rpc_id);
                for ((s, other_id), other) in &mut self.option_write_scopes {
                    if *s == slot
                        && other.view_id == scope.view_id
                        && other.binding == scope.binding
                        && *other_id > rpc_id
                    {
                        other.prev_fast_mode = scope.written_fast_mode;
                        other.prev_service_tier = scope.written_service_tier.clone();
                    }
                }
            }
            false
        } else {
            self.latest_speed_rpc.get(&owner).copied() == Some(rpc_id)
        };
        let has_more = self.option_write_scopes.iter().any(|((s, _), sc)| {
            *s == slot && sc.view_id == scope.view_id && sc.binding == scope.binding
        });
        if !has_more {
            self.latest_speed_rpc.remove(&owner);
            self.confirmed_speed_rpc.remove(&owner);
        }
        Some((scope, should_revert))
    }
}

impl Client {
    fn settle_option_write_on_slot(
        &mut self,
        slot: u64,
        rpc_id: u64,
        accepted: bool,
        record_outcome: bool,
    ) {
        let Some(scope_ref) = self.picker_usage.option_write_scopes.get(&(slot, rpc_id)) else {
            return;
        };
        let matches_tab = self.tabs.iter().any(|t| {
            t.slot == slot && t.view_id == scope_ref.view_id && t.binding == scope_ref.binding
        });
        let Some((scope, should_revert)) = self.picker_usage.settle_option_write_scope(
            slot,
            rpc_id,
            accepted,
            record_outcome && matches_tab,
        ) else {
            return;
        };
        if should_revert
            && matches_tab
            && let Some(tab) = self.tabs.iter_mut().find(|t| {
                t.slot == slot && t.view_id == scope.view_id && t.binding == scope.binding
            })
            && tab.chat.fast_mode == scope.written_fast_mode
            && tab.chat.service_tier == scope.written_service_tier
        {
            tab.chat.fast_mode = scope.prev_fast_mode;
            tab.chat.service_tier = scope.prev_service_tier;
        }
    }

    /// Records the settled outcome of an `Action::DefaultEffort` RPC on the active
    /// slot, ignoring untracked reads (such as `config.get`) and restoring the last
    /// confirmed live speed when the newest speed write for that tab is rejected.
    pub fn record_option_write_outcome(&mut self, rpc_id: u64, accepted: bool) {
        self.settle_option_write_on_slot(self.slot, rpc_id, accepted, true);
    }

    /// Reverts a tracked speed write that left `pending` without an explicit
    /// acceptance outcome (fail-closed guard for reconcilers).
    pub fn revert_speed_write_for_view(&mut self, view_id: u64, binding: u64, rpc_id: u64) {
        let Some(slot) = self
            .index_of(view_id)
            .and_then(|i| self.tabs.get(i))
            .filter(|t| t.binding == binding)
            .map(|t| t.slot)
        else {
            return;
        };
        self.settle_option_write_on_slot(slot, rpc_id, false, false);
    }

    /// Drains settled `Action::DefaultEffort` speed-write outcomes recorded since
    /// the last poll.
    pub fn take_option_write_outcomes(&mut self) -> Vec<ModelOptionOutcome> {
        std::mem::take(&mut self.picker_usage.option_write_outcomes)
    }

    /// Drains settled `Action::DefaultEffort` speed-write outcomes matching `keys`
    /// (`(view_id, binding, rpc_id)`), keeping unmatched outcomes for other windows.
    pub fn take_matching_option_write_outcomes(
        &mut self,
        keys: &HashSet<(u64, u64, u64)>,
    ) -> Vec<ModelOptionOutcome> {
        drain_matching_outcomes(&mut self.picker_usage.option_write_outcomes, keys, |o| {
            (o.view_id, o.binding, o.rpc_id)
        })
    }

    /// Drains settled `Action::Model` outcomes matching `keys`
    /// (`(view_id, binding, rpc_id)`), keeping unmatched outcomes for other windows.
    pub fn take_matching_model_pick_outcomes(
        &mut self,
        keys: &HashSet<(u64, u64, u64)>,
    ) -> Vec<ModelPickOutcome> {
        drain_matching_outcomes(&mut self.picker_usage.model_pick_outcomes, keys, |o| {
            (o.view_id, o.binding, o.rpc_id)
        })
    }

    pub(in crate::core) fn apply_model_receipt(
        &mut self,
        rpc_id: u64,
        binding: u64,
        model: Model,
        v: &Value,
    ) {
        if self.binding != binding
            || !self.info_in_scope(v)
            || field(v, "session_id") != self.chat.id
        {
            return;
        }
        let accepted = v["status"] != "confirmation_required";
        self.record_model_pick_outcome(rpc_id, binding, &model, accepted);
        let from_menu = self.end_new_chat_pick(rpc_id);
        if !accepted {
            self.model_switch.from_menu = from_menu;
            return self.model_guarded(rpc_id, model, v);
        }
        self.model_applied(rpc_id);
        if from_menu {
            // A pick made during a turn can still be refused when the turn ends.
            self.model_switch.queued = (v["status"] == "deferred").then(|| model.clone());
            self.choose_for_new_chats(ModelChoice::Picked(model.clone()));
        }
        if v["status"] == "deferred" {
            self.chat.status = crate::core::model_switch::deferred_status(&model.model);
        } else {
            let before = self.chat.model.clone();
            self.chat.info(v);
            if self.chat.model != before {
                self.load_effort_caps()
            }
        }
    }
}
