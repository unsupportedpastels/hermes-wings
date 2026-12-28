//! Keep the chosen and actually sent levels separate; only the owner knows clamps.
use super::new_chat_model::ModelChoice;
use super::*;
use std::collections::{HashSet, hash_map::Entry};
pub const LEVELS: [&str; 8] = [
    "none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra",
];
/// 8th active reasoning level (index 8 internally), strictly gated on
/// `capabilities.persistent_reasoning == true` (`28e866ada7`). Kept outside
/// [`LEVELS`] / [`Options::allowed`] so existing 8-slot callers keep compiling.
pub const PERSISTENT: &str = "persistent";
const PERSISTENT_IDX: usize = 8;
const DEFAULT_MASK: [bool; 9] = [true, true, true, true, true, true, true, true, false];
const SHORT: [&str; 8] = ["Off", "Min", "Low", "Med", "High", "XHigh", "Max", "Ultra"];
/// Filters out [`PERSISTENT`] unless `persistent_offered` is true
/// (`28e866ada7` `lib/reasoning-effort.ts:7-9`).
pub fn offered_efforts<'a>(values: &[&'a str], persistent_offered: bool) -> Vec<&'a str> {
    values
        .iter()
        .copied()
        .filter(|&v| v != PERSISTENT || persistent_offered)
        .collect()
}
pub(super) fn level(s: &str) -> Option<&'static str> {
    let trimmed = s.trim();
    if PERSISTENT.eq_ignore_ascii_case(trimmed) {
        return Some(PERSISTENT);
    }
    LEVELS.into_iter().find(|x| x.eq_ignore_ascii_case(trimmed))
}
fn short(s: &str) -> &'static str {
    if s == PERSISTENT {
        return "Persistent";
    }
    SHORT[LEVELS.iter().position(|&x| x == s).unwrap_or(3)]
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Options {
    pub binding: u64,
    pub current: &'static str,
    pub wire: Option<&'static str>,
    pub default: &'static str,
    pub allowed: [bool; 8],
    pub pending: bool,
}
impl Options {
    pub fn choices(self) -> impl Iterator<Item = &'static str> {
        LEVELS
            .into_iter()
            .zip(self.allowed)
            .filter_map(|(x, ok)| ok.then_some(x))
    }
    pub fn label(self) -> String {
        if self.pending {
            return "…".into();
        }
        if let Some(w) = self
            .wire
            .filter(|&w| w != self.current && w != "none" && self.current != "none")
        {
            format!("{}→{}", short(self.current), short(w))
        } else {
            short(self.current).into()
        }
    }
    pub fn checked(self) -> &'static str {
        if self.choices().any(|x| x == self.current) {
            self.current
        } else {
            self.wire
                .filter(|&w| w != "none" && self.choices().any(|x| x == w))
                .unwrap_or(self.current)
        }
    }
    /// Like [`Self::checked`], treating [`PERSISTENT`] as offered when
    /// `persistent_offered` is `true` so a clamped `wire` value (such as
    /// `"max"`) does not override an active `"persistent"` selection.
    pub fn checked_with_persistent(self, persistent_offered: bool) -> &'static str {
        let offered =
            |x: &str| self.choices().any(|c| c == x) || (persistent_offered && x == PERSISTENT);
        if offered(self.current) {
            self.current
        } else {
            self.wire
                .filter(|&w| w != "none" && offered(w))
                .unwrap_or(self.current)
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OptionToggle {
    Fast(bool),
    Ultrafast(bool),
    Daybreak(bool),
    ExtendedContext(bool),
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ModelToggles {
    pub fast: Option<bool>,
    pub ultrafast: Option<bool>,
    pub daybreak: Option<bool>,
    pub extended_context: Option<(bool, &'static str)>,
}
/// Synchronous outcome of a view-scoped effort or model-option write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EffortWriteOutcome {
    Ignored,
    AppliedDraft,
    PendingRpc(u64),
}
/// Synchronous outcome of a view-scoped model selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelWriteOutcome {
    Ignored,
    AppliedDraft { binding: u64 },
    PendingRpc { rpc_id: u64, binding: u64 },
}
#[derive(Clone, Copy, Default)]
struct ExtraCaps {
    fast: bool,
    ultrafast: bool,
    daybreak: bool,
}
/// Distinct names per provider (`slug`, `name`, and `aliases` combined).
const MAX_ALIASES_PER_PROVIDER: usize = 64;
const MAX_PROVIDER_NAME_BYTES: usize = 256;
const MAX_MODEL_ID_BYTES: usize = 512;
const MAX_TOTAL_ALIAS_MODELS: usize = 65_536;
const MAX_TOTAL_EFFORT_ENTRIES: usize = 65_536;
const MAX_CATALOG_BYTES: usize = 16 * 1024 * 1024;
const MODEL_KEY_OVERHEAD: usize = size_of::<(String, Vec<String>)>();
const CAP_ENTRY_OVERHEAD: usize =
    size_of::<((String, String), [bool; 9])>() + size_of::<((String, String), ExtraCaps)>();
#[derive(Default)]
pub(super) struct Catalog {
    efforts: HashMap<(String, String), [bool; 9]>,
    extras: HashMap<(String, String), ExtraCaps>,
    models: HashMap<String, Vec<String>>,
}
impl Catalog {
    pub(super) fn read(v: &Value) -> Self {
        const SS: usize = size_of::<String>();
        let (mut out, mut n_models, mut used) = (Self::default(), 0usize, 0usize);
        let (cap_m, cap_e) = (MAX_TOTAL_ALIAS_MODELS, MAX_TOTAL_EFFORT_ENTRIES);
        let cap_b = MAX_CATALOG_BYTES;
        for p in array(&v["providers"]) {
            let (m_open, c_open) = (n_models < cap_m, out.efforts.len() < cap_e);
            if (!m_open && !c_open) || used.saturating_add(MODEL_KEY_OVERHEAD) > cap_b {
                break;
            }
            let mut seen_n = HashSet::new();
            let names: Vec<_> = [field(p, "slug"), field(p, "name")]
                .into_iter()
                .chain(array(&p["aliases"]).iter().filter_map(Value::as_str))
                .filter(|s| {
                    !s.is_empty() && s.len() <= MAX_PROVIDER_NAME_BYTES && seen_n.insert(*s)
                })
                .take(MAX_ALIASES_PER_PROVIDER)
                .collect();
            if names.is_empty() {
                continue;
            }
            if m_open {
                let (mut seen, mut lb, rem_b) = (HashSet::new(), 0usize, cap_b - used);
                let list: Vec<_> = array(&p["models"])
                    .iter()
                    .filter_map(Value::as_str)
                    .filter(|s| !s.is_empty() && s.len() <= MAX_MODEL_ID_BYTES && seen.insert(*s))
                    .take(cap_m - n_models)
                    .take_while(|s| {
                        let next = lb.saturating_add(s.len() + SS);
                        (next <= rem_b).then(|| lb = next).is_some()
                    })
                    .collect();
                if let Some(&first) = list.first() {
                    let first_cost = first.len() + SS;
                    for &name in &names {
                        if out.models.contains_key(name) {
                            continue;
                        }
                        let kc = name.len() + MODEL_KEY_OVERHEAD;
                        if n_models >= cap_m || used.saturating_add(kc + first_cost) > cap_b {
                            break;
                        }
                        used += kc;
                        let mut owned = Vec::new();
                        for &m in &list {
                            let c = m.len() + SS;
                            if n_models >= cap_m || used.saturating_add(c) > cap_b {
                                break;
                            }
                            (used, n_models) = (used + c, n_models + 1);
                            owned.push(m.to_owned());
                        }
                        out.models.insert(name.to_owned(), owned);
                    }
                }
            }
            let Some(caps) = c_open.then(|| p["capabilities"].as_object()).flatten() else {
                continue;
            };
            'caps: for (model, c) in caps {
                if out.efforts.len() >= cap_e || used.saturating_add(CAP_ENTRY_OVERHEAD) > cap_b {
                    break;
                }
                if model.is_empty() || model.len() > MAX_MODEL_ID_BYTES {
                    continue;
                }
                let (declared, ok) = (array(&c["reasoning_efforts"]), c["reasoning"] != false);
                let mut allowed = [false; 9];
                for (slot, x) in LEVELS.into_iter().enumerate() {
                    allowed[slot] = ok
                        && if x == "none" {
                            c["can_disable_reasoning"] != false
                        } else {
                            declared.is_empty() || declared.iter().any(|v| v == x)
                        };
                }
                allowed[PERSISTENT_IDX] = ok
                    && c["persistent_reasoning"] == true
                    && (declared.is_empty() || declared.iter().any(|v| v == PERSISTENT));
                let extra = ExtraCaps {
                    fast: c["fast"] == true,
                    ultrafast: c["ultrafast"] == true,
                    daybreak: c["daybreak"] == true,
                };
                for &name in &names {
                    let cost = 2 * (name.len() + model.len()) + CAP_ENTRY_OVERHEAD;
                    if out.efforts.len() >= cap_e || used.saturating_add(cost) > cap_b {
                        break 'caps;
                    }
                    if let Entry::Vacant(e) = out.efforts.entry((name.to_owned(), model.clone())) {
                        out.extras.insert(e.key().clone(), extra);
                        e.insert(allowed);
                        used += cost;
                    }
                }
            }
        }
        out
    }
    fn lookup(&self, provider: &str, model: &str) -> Option<[bool; 9]> {
        let id = model.trim();
        if id.is_empty() {
            return None;
        }
        if let Some(&mask) = self.efforts.get(&(provider.to_owned(), id.to_owned())) {
            return Some(mask);
        }
        // `28e866ada7` `persistentReasoningOffered`: unlisted `-900k` falls back to its base model.
        let base = model_label::context_pick_base(id).filter(|b| !b.is_empty())?;
        if self
            .efforts
            .get(&(provider.to_owned(), base.to_owned()))
            .is_some_and(|mask| mask[PERSISTENT_IDX])
        {
            let mut mask = DEFAULT_MASK;
            mask[PERSISTENT_IDX] = true;
            return Some(mask);
        }
        None
    }
    fn fast_variant_state(&self, provider: &str, model_id: &str) -> (bool, bool, bool) {
        let extra_fast = self
            .extras
            .get(&(provider.to_owned(), model_id.to_owned()))
            .is_some_and(|e| e.fast);
        let siblings = self.models.get(provider);
        let has_sibling = |name: &str| siblings.is_some_and(|list| list.iter().any(|x| x == name));
        let variant_on = model_id
            .strip_suffix("-fast")
            .is_some_and(|base| !base.is_empty() && has_sibling(base));
        let variant_off = !model_id.ends_with("-fast") && has_sibling(&format!("{model_id}-fast"));
        (extra_fast, variant_on, variant_off)
    }
}
impl Client {
    // A custom endpoint can be identified only from the live policy. Store just
    // the matched mask on that chat, not a second copy of the whole catalog.
    pub(super) fn load_effort_caps(&mut self) {
        if self.chat.id.is_empty() || self.chat.model.model.trim().is_empty() {
            return;
        }
        self.chat.effort_caps = None;
        if let Some(v) = self.kept_options() {
            return self.accept_caps(self.binding, self.chat.model.clone(), &v);
        }
        self.will_keep_answer();
        self.rpc(
            Action::Capabilities(self.binding, self.chat.model.clone()),
            "model.options",
            json!({"session_id":self.chat.id,"explicit_only":true}),
        );
    }
    pub(super) fn accept_caps(&mut self, binding: u64, model: Model, v: &Value) {
        if self.binding != binding
            || self.chat.model != model
            || !self.in_scope(v)
            || v.get("session_id").is_some_and(|id| id != &self.chat.id)
        {
            return;
        }
        self.keep_options(&model, v);
        self.chat.metrics.catalog(v);
        let selected = Model::read(v);
        let provider = if (model.provider == "custom" || model.provider.is_empty())
            && model.model == selected.model
        {
            selected.provider
        } else {
            model.provider
        };
        self.chat.effort_caps = Catalog::read(v).lookup(&provider, &model.model);
    }
    fn effort_mask(&self, t: &Tab) -> Option<[bool; 9]> {
        let agent = self.parked.get(&t.slot);
        if self.phase_for(t) != Phase::Online
            || t.retry
            || self.mail_for(t).read_only(t)
            || self.opening_tab(t.view_id)
        {
            return None;
        }
        let m = if t.chat.model.model.trim().is_empty() {
            self.default_for(t)
        } else {
            &t.chat.model
        };
        if m.model.trim().is_empty() {
            return None;
        }
        // Desktop assumes reasoning when the catalog doesn't declare support;
        // `persistent` stays off unless explicitly offered.
        Some(
            t.chat
                .effort_caps
                .or_else(|| {
                    agent
                        .map_or(&self.effort_catalog, |a| &a.effort_catalog)
                        .lookup(&m.provider, &m.model)
                })
                .unwrap_or(DEFAULT_MASK),
        )
    }
    /// True when the active model explicitly offers `persistent` reasoning
    /// (`capabilities.persistent_reasoning == true`, with `-900k` base fallback
    /// when the `-900k` entry is omitted; `28e866ada7`).
    pub fn persistent_reasoning_offered(&self, t: &Tab) -> bool {
        self.effort_mask(t).is_some_and(|m| m[PERSISTENT_IDX])
    }
    pub fn effort_options(&self, t: &Tab) -> Option<Options> {
        let agent = self.parked.get(&t.slot);
        let default = agent.map_or(self.default_effort, |a| a.default_effort);
        let mask = self.effort_mask(t)?;
        if !mask[1..].contains(&true) {
            return None;
        }
        let allowed = [
            mask[0], mask[1], mask[2], mask[3], mask[4], mask[5], mask[6], mask[7],
        ];
        Some(Options {
            allowed,
            binding: t.binding,
            current: t.chat.effort.unwrap_or(default),
            wire: t.chat.effort_wire,
            default,
            pending: self.pending_for(t.slot).values().any(|p| {
                p.owner == Some(t.view_id)
                    && matches!(p.action, Action::Effort(_) | Action::Model(..))
            }),
        })
    }
    pub fn set_effort(&mut self, value: &'static str, binding: u64) {
        let Some(options) = self.effort_options(self) else {
            return;
        };
        let allowed = options.choices().any(|x| x == value)
            || (value == PERSISTENT
                && !self.chat.id.is_empty()
                && self.persistent_reasoning_offered(self));
        if options.pending || binding != options.binding || !allowed {
            return;
        }
        self.error.clear();
        if self.chat.id.is_empty() {
            self.chat.effort = Some(value);
            self.chat.effort_wire = None;
            return;
        }
        self.rpc(Action::Effort(binding),"session.mutate",json!({"session_id":self.chat.id,"request_id":uuid(),"operation":"reasoning","expected_revision":self.chat.revision,"expected_generation":self.chat.generation,"payload":{"effort":value}}));
    }
    pub fn model_toggles(&self, t: &Tab) -> ModelToggles {
        if self.phase_for(t) != Phase::Online
            || t.retry
            || self.mail_for(t).read_only(t)
            || self.opening_tab(t.view_id)
        {
            return ModelToggles::default();
        }
        let m = if t.chat.model.model.trim().is_empty() {
            self.default_for(t)
        } else {
            &t.chat.model
        };
        let model_id = m.model.trim();
        if model_id.is_empty() {
            return ModelToggles::default();
        }
        let agent = self.parked.get(&t.slot);
        let cat = agent.map_or(&self.effort_catalog, |a| &a.effort_catalog);
        let extra = cat
            .extras
            .get(&(m.provider.clone(), model_id.to_owned()))
            .copied()
            .unwrap_or_default();
        let siblings = cat.models.get(&m.provider);
        let has_sibling = |name: &str| siblings.is_some_and(|list| list.iter().any(|x| x == name));
        let (extra_fast, fast_variant_on, fast_variant_off) =
            cat.fast_variant_state(&m.provider, model_id);
        let fast = if extra_fast || (!fast_variant_on && !fast_variant_off && t.chat.fast_mode) {
            Some(t.chat.fast_mode && t.chat.service_tier != "ultrafast")
        } else if fast_variant_on {
            Some(true)
        } else if fast_variant_off {
            Some(false)
        } else {
            None
        };
        let ultrafast = extra
            .ultrafast
            .then_some(t.chat.service_tier == "ultrafast");
        let daybreak = extra
            .daybreak
            .then_some(agent.map_or(self.daybreak, |a| a.daybreak));
        let ctx_base = model_label::context_pick_base(model_id);
        let ctx_on = ctx_base.is_some_and(|base| !base.is_empty() && has_sibling(base));
        let ctx_off = ctx_base.is_none() && has_sibling(&format!("{model_id}-900k"));
        let extended_context = if ctx_on {
            Some((true, "900k context"))
        } else if ctx_off {
            Some((false, "900k context"))
        } else {
            None
        };
        ModelToggles {
            fast,
            ultrafast,
            daybreak,
            extended_context,
        }
    }
    /// Returns the profile-scoped `daybreak` flag owned by `t`'s slot.
    pub fn daybreak_for(&self, t: &Tab) -> bool {
        self.parked
            .get(&t.slot)
            .map_or(self.daybreak, |a| a.daybreak)
    }
    pub fn set_model_option(&mut self, toggle: OptionToggle, binding: u64) {
        if self.binding != binding
            || self.phase != Phase::Online
            || self.retry
            || self.mail.read_only(self)
            || self.opening()
        {
            return;
        }
        match toggle {
            OptionToggle::Fast(on) => {
                if let Some(target) = self.fast_variant_switch_target(on) {
                    if let Some(next_model) = target {
                        self.model(next_model, None);
                    }
                    return;
                }
                let prev = (self.chat.fast_mode, self.chat.service_tier.clone());
                let next_tier = if on { "priority" } else { "normal" };
                self.chat.fast_mode = on;
                self.chat.service_tier = next_tier.to_owned();
                if !self.chat.id.is_empty() {
                    let before_id = self.next_id;
                    self.rpc(
                        Action::DefaultEffort,
                        "config.set",
                        json!({
                            "key": "fast",
                            "session_id": self.chat.id,
                            "value": if on { "fast" } else { "normal" }
                        }),
                    );
                    self.record_speed_write_scope(before_id, prev, (on, next_tier));
                }
            }
            OptionToggle::Ultrafast(on) => {
                let prev = (self.chat.fast_mode, self.chat.service_tier.clone());
                let tier = if on { "ultrafast" } else { "normal" };
                self.chat.fast_mode = on;
                self.chat.service_tier = tier.to_owned();
                if !self.chat.id.is_empty() {
                    let before_id = self.next_id;
                    self.rpc(
                        Action::DefaultEffort,
                        "config.set",
                        json!({
                            "key": "fast",
                            "session_id": self.chat.id,
                            "value": tier
                        }),
                    );
                    self.record_speed_write_scope(before_id, prev, (on, tier));
                }
            }
            OptionToggle::Daybreak(on) => {
                self.daybreak = on;
                self.rpc(
                    Action::DefaultEffort,
                    "config.set",
                    json!({"key": "daybreak", "value": on}),
                );
            }
            OptionToggle::ExtendedContext(on) => {
                let mut target = if self.chat.model.model.trim().is_empty() {
                    self.default_for(self).clone()
                } else {
                    self.chat.model.clone()
                };
                let trimmed = target.model.trim();
                if trimmed.is_empty() {
                    return;
                }
                if on {
                    if model_label::context_pick_base(trimmed).is_some() {
                        return;
                    }
                    target.model = format!("{trimmed}-900k");
                } else {
                    let Some(base) =
                        model_label::context_pick_base(trimmed).filter(|b| !b.is_empty())
                    else {
                        return;
                    };
                    target.model = base.to_owned();
                }
                self.model(target, None);
            }
        }
    }
    fn record_speed_write_scope(
        &mut self,
        before_id: u64,
        prev: (bool, String),
        written: (bool, &str),
    ) {
        if self.next_id == before_id || !self.pending.contains_key(&self.next_id) {
            return;
        }
        let pending_ids: HashSet<u64> = self.pending.keys().copied().collect();
        let scope = picker_usage::OptionWriteScope {
            view_id: self.view_id,
            binding: self.binding,
            prev_fast_mode: prev.0,
            prev_service_tier: prev.1,
            written_fast_mode: written.0,
            written_service_tier: written.1.to_owned(),
        };
        self.picker_usage
            .record_option_write_scope(self.slot, self.next_id, scope, &pending_ids);
    }
    fn fast_variant_switch_target(&self, on: bool) -> Option<Option<Model>> {
        let mut target = if self.chat.model.model.trim().is_empty() {
            self.default_for(self).clone()
        } else {
            self.chat.model.clone()
        };
        let model_id = target.model.trim();
        if model_id.is_empty() {
            return None;
        }
        let (extra_fast, variant_on, variant_off) = self
            .effort_catalog
            .fast_variant_state(&target.provider, model_id);
        if extra_fast || (!variant_on && !variant_off) {
            return None;
        }
        if on && variant_off {
            target.model = format!("{model_id}-fast");
            Some(Some(target))
        } else if !on && variant_on {
            target.model = model_id.strip_suffix("-fast")?.to_owned();
            Some(Some(target))
        } else {
            Some(None)
        }
    }
    /// Clears an unsaved draft tab's pinned model and effort by immutable `view_id`
    /// without changing `self.selected` or touching any other tab.
    pub fn follow_default_model_for(&mut self, view_id: u64) -> bool {
        let Some(index) = self.index_of(view_id) else {
            return false;
        };
        let mut cleared = false;
        self.with_tab(index, |c| {
            if c.chat.id.is_empty()
                && (!c.chat.model.model.is_empty()
                    || !c.chat.model.provider.is_empty()
                    || c.chat.effort.is_some()
                    || c.chat.effort_wire.is_some()
                    || c.new_chat_model(c).is_some())
            {
                c.follow_default_model();
                cleared = true;
            }
        });
        cleared
    }
    /// Sets reasoning effort on the tab identified by `view_id` and `binding`
    /// without switching `self.selected`.
    pub fn set_effort_for_view(
        &mut self,
        view_id: u64,
        value: &'static str,
        binding: u64,
    ) -> EffortWriteOutcome {
        let Some(index) = self.index_of(view_id) else {
            return EffortWriteOutcome::Ignored;
        };
        let mut outcome = EffortWriteOutcome::Ignored;
        self.with_tab(index, |c| {
            let Some(options) = c.effort_options(c) else {
                return;
            };
            let allowed = options.choices().any(|x| x == value)
                || (value == PERSISTENT
                    && !c.chat.id.is_empty()
                    && c.persistent_reasoning_offered(c));
            if options.pending || binding != options.binding || !allowed {
                return;
            }
            if c.chat.id.is_empty() {
                c.set_effort(value, binding);
                outcome = EffortWriteOutcome::AppliedDraft;
                return;
            }
            let before_id = c.next_id;
            c.set_effort(value, binding);
            if c.next_id != before_id && c.pending.contains_key(&c.next_id) {
                outcome = EffortWriteOutcome::PendingRpc(c.next_id);
            }
        });
        outcome
    }
    /// Applies a model option toggle on the tab identified by `view_id` and `binding`
    /// without switching `self.selected`.
    pub fn set_model_option_for_view(
        &mut self,
        view_id: u64,
        toggle: OptionToggle,
        binding: u64,
    ) -> EffortWriteOutcome {
        let Some(index) = self.index_of(view_id) else {
            return EffortWriteOutcome::Ignored;
        };
        let mut outcome = EffortWriteOutcome::Ignored;
        self.with_tab(index, |c| {
            if c.binding != binding
                || c.phase != Phase::Online
                || c.retry
                || c.mail.read_only(c)
                || c.opening()
            {
                return;
            }
            let before_id = c.next_id;
            let is_draft = c.chat.id.is_empty();
            c.set_model_option(toggle, binding);
            if c.next_id != before_id && c.pending.contains_key(&c.next_id) {
                outcome = EffortWriteOutcome::PendingRpc(c.next_id);
            } else if is_draft && !matches!(toggle, OptionToggle::Daybreak(_)) {
                outcome = EffortWriteOutcome::AppliedDraft;
            }
        });
        outcome
    }
    /// Selects `model` on `view_id` without switching `self.selected`.
    pub fn select_model_for_view(
        &mut self,
        view_id: u64,
        model: Model,
        confirm: Option<String>,
    ) -> ModelWriteOutcome {
        let Some(index) = self.index_of(view_id) else {
            return ModelWriteOutcome::Ignored;
        };
        let mut outcome = ModelWriteOutcome::Ignored;
        self.with_tab(index, |c| {
            if c.phase != Phase::Online || c.opening() || c.retry || c.creating.is_some() {
                return;
            }
            let binding = c.binding;
            if c.chat.id.is_empty() {
                let pick = model.clone();
                c.model(model, confirm);
                c.choose_for_new_chats(ModelChoice::Picked(pick));
                outcome = ModelWriteOutcome::AppliedDraft { binding };
                return;
            }
            if model.model.trim().is_empty() {
                return;
            }
            let before_id = c.next_id;
            c.model(model, confirm);
            if c.next_id != before_id && c.pending.contains_key(&c.next_id) {
                c.expect_new_chat_pick(c.next_id);
                outcome = ModelWriteOutcome::PendingRpc {
                    rpc_id: c.next_id,
                    binding,
                };
            }
        });
        outcome
    }
    /// Selects `model` on `view_id` only when its binding still matches `expected_binding`.
    pub fn select_model_for_view_with_binding(
        &mut self,
        view_id: u64,
        expected_binding: u64,
        model: Model,
        confirm: Option<String>,
    ) -> ModelWriteOutcome {
        let matches = self
            .index_of(view_id)
            .and_then(|i| self.tabs.get(i))
            .is_some_and(|t| t.binding == expected_binding);
        if !matches {
            return ModelWriteOutcome::Ignored;
        }
        self.select_model_for_view(view_id, model, confirm)
    }
    /// Returns `true` while `rpc_id` is still pending on the slot owning `view_id`.
    pub fn has_pending_rpc_for_view(&self, view_id: u64, rpc_id: u64) -> bool {
        self.index_of(view_id)
            .and_then(|i| self.tabs.get(i))
            .is_some_and(|t| self.pending_for(t.slot).contains_key(&rpc_id))
    }
}
#[cfg(test)]
#[path = "effort_tests.rs"]
mod tests;
