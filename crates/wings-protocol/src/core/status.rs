//! The subscription owns usage; only an idle focused chat needs a breakdown.
//! A request id is also a single-use lease: changing model, starting a turn,
//! compacting, or replacing the snapshot retires the outstanding read.
use super::*;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
pub mod allowance;
mod cache_miss;
#[cfg(test)]
mod hardening_tests;
#[cfg(test)]
mod storm_tests;
pub use cache_miss::{CacheMiss, CacheMissChildren, CacheMissReport};
#[path = "local_hardware.rs"]
pub mod local_hardware;
#[cfg(test)]
mod tests;
#[path = "usage.rs"]
mod usage;
#[derive(Clone, Debug, Default)]
pub struct StatusMetrics {
    pub compact: compact::CompactAction,
    pub context_label: String,
    pub context_bar: String,
    pub context_used: Option<u64>,
    pub context_max: Option<u64>,
    pub context_percent: Option<u8>,
    pub context_estimated: bool,
    pub context_source: Option<String>,
    pub compressions: Option<u64>,
    pub cache_hit_label: String,
    pub tps_label: String,
    pub prompt_cache_label: String,
    pub prompt_cache_live: Option<bool>,
    pub cache_warm_until: Option<f64>,
    /// What the gateway knows about this chat's prompt-cache misses.
    pub cache_miss: Option<Arc<CacheMiss>>,
    pub plan_label: Option<String>,
    pub plan_used_bp: Option<u64>,
    pub plan_resets_at_ms: Option<u64>,
    pub route_allowance: Option<allowance::RouteAllowance>,
    pub now_ms: u64,
    pub running_timer: Option<String>,
    pub session_timer: Option<String>,
    pub categories: Vec<Category>,
    pub estimated_total: Option<u64>,
    pub loading: bool,
    pub total: Option<u64>,
    pub active_subagents: Option<u64>,
}
#[derive(Clone, Debug)]
pub struct Category {
    pub id: String,
    pub label: String,
    pub color: String,
    pub tokens: u64,
}
#[derive(Default)]
struct Breakdown {
    gauge: Option<Gauge>,
    categories: Vec<Category>,
    estimated_total: Option<u64>,
    request: Option<u64>,
    retry: Option<Instant>,
    attempt: usize,
    settled: bool,
}
#[derive(Default)]
pub(super) struct Status {
    live: Option<Gauge>,
    idle: Breakdown,
    pub(super) focused_since: Option<Instant>,
    pub(super) turn: Option<Instant>,
    compressions: Option<u64>,
    total: Option<u64>,
    cache_hit: Option<f64>,
    tps: Option<f64>,
    warm: Option<f64>,
    miss: Option<Arc<CacheMiss>>,
    plan: Option<Plan>,
    catalog: Option<Arc<CatalogMeta>>,
    agents: Option<u64>,
    usage: usage::Usage,
}
struct Gauge {
    used: u64,
    max: u64,
    pct: f64,
    estimated: bool,
    source: Option<String>,
}
fn number(v: &Value) -> Option<f64> {
    v.as_f64().filter(|x| x.is_finite() && *x >= 0.)
}
fn ratio(n: u64, d: u64) -> f64 {
    if d == 0 {
        return 0.;
    }
    (n as f64 / d as f64 * 100.).round().min(100.)
}
impl Gauge {
    fn parse(v: &Value, flat: bool) -> Option<Self> {
        let (used, max) = if flat {
            ("last_prompt_tokens", "context_length")
        } else {
            ("context_used", "context_max")
        };
        let max = v[max].as_u64().filter(|x| *x > 0)?;
        // Flat zero is the gateway's not-measured sentinel. An explicit
        // nested context_used: 0 against a known capacity is a reading.
        let used = v[used].as_u64().filter(|x| !flat || *x > 0)?.min(max);
        let source = v["context_source"]
            .as_str()
            .filter(|s| !s.is_empty())
            .or(flat.then_some("provider_usage"));
        let estimated = v["context_estimated"]
            .as_bool()
            .unwrap_or_else(|| source.is_some_and(|s| s != "provider_usage"));
        let pct = if flat {
            None
        } else {
            number(&v["context_percent"])
        }
        .unwrap_or_else(|| ratio(used, max))
        .min(100.);
        Some(Self {
            used,
            max,
            pct,
            estimated,
            source: source.map(str::to_owned),
        })
    }
    fn paint(&self, out: &mut StatusMetrics) {
        out.context_used = Some(self.used);
        out.context_max = Some(self.max);
        out.context_source = self.source.clone();
        out.context_estimated = self.estimated;
        let mark = if self.estimated { "~" } else { "" };
        let pct = if self.pct.is_finite() {
            self.pct.clamp(0., 100.)
        } else {
            0.
        };
        let percent = pct.round() as u8;
        out.context_percent = Some(percent);
        let n = ((pct / 100. * 10.).round() as usize).min(10);
        out.context_label = format!("{mark}{}/{}", compact(self.used), compact(self.max));
        out.context_bar = format!("[{}{}] {mark}{percent}%", "█".repeat(n), "░".repeat(10 - n));
    }
}
pub fn compact(x: u64) -> String {
    let (scale, suffix) = match x {
        0..=999 => return x.to_string(),
        1000..=999949 => (1000., "k"),
        _ => (1000000., "M"),
    };
    // JS toFixed rounds exact ties up (Rust formatting ties to even).
    let v = x as f64 / scale;
    let s = if v.fract() == 0.25 {
        format!("{:.0}.3", v.floor())
    } else {
        format!("{v:.1}")
    };
    format!("{}{suffix}", s.trim_end_matches(".0"))
}
fn elapsed(s: u64) -> String {
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}
fn cache_label(left: f64) -> String {
    if !left.is_finite() || left <= 0. {
        return "Cache cold".into();
    }
    let m = left as u64 / 60;
    let t = match (m / 60, m % 60) {
        (0, 0) => "<1m".into(),
        (0, m) => format!("{m}m"),
        (h, 0) => format!("{h}h"),
        (h, m) => format!("{h}h {m}m"),
    };
    format!("Cache live · {t}")
}
#[derive(Clone)]
struct Plan {
    name: String,
    bp: u64,
    reset: Option<u64>,
    day: bool,
}
impl Plan {
    fn read(v: &Value, account: bool) -> Option<Self> {
        let (id, title, bp) = if account {
            if !v["scope"].is_null() && v["scope"] != "all" {
                return None;
            }
            (
                field(v, "label"),
                field(v, "title"),
                ((1. - v["left_fraction"].as_f64().filter(|x| x.is_finite())?).clamp(0., 1.)
                    * 10000.)
                    .round() as u64,
            )
        } else {
            (
                field(v, "id"),
                field(v, "label"),
                v["used_bp"].as_u64()?.min(10000),
            )
        };
        let name = match id {
            "day" => "Today",
            "week" => "Week",
            "month" => "Month",
            "top_tier" => "Large models (monthly)",
            _ if !title.is_empty() => title,
            _ => id,
        };
        (!name.is_empty()).then(|| Self {
            name: name.into(),
            bp,
            day: id == "day",
            reset: number(&v["resets_at_ms"]).map(|t| t as u64),
        })
    }
    fn rank(&self) -> (u8, u64) {
        if self.bp == 10000 {
            (2, self.reset.unwrap_or(0))
        } else if self.day {
            (1, 0)
        } else {
            (0, self.bp)
        }
    }
    fn label(&self) -> String {
        let pct = match self.bp {
            1..=99 => "<1%".into(),
            b => format!("{}%", b / 100),
        };
        format!("{} {pct}", self.name)
    }
}
fn matches_model(v: &Value, m: &Model) -> bool {
    [("provider", &m.provider), ("model", &m.model)]
        .iter()
        .all(|(k, s)| s.is_empty() || field(v, k).is_empty() || field(v, k) == s.as_str())
}
type Allowance = allowance::RouteAllowance;
#[derive(Clone, Default)]
pub(super) struct CatalogMeta {
    account: Option<Plan>,
    provider_slug: Option<String>,
    primary: Option<Allowance>,
    fallback: Option<Allowance>,
}
impl CatalogMeta {
    pub(super) fn parse(v: &Value) -> Option<Arc<Self>> {
        let providers = array(&v["providers"]);
        let primary = allowance::parse_route_allowance(v, 0);
        let fallback = primary.as_ref().and_then(|p| {
            let allowance::RouteAllowanceState::Live { windows } = &p.state else {
                return None;
            };
            let max_r = windows
                .iter()
                .try_fold(0u64, |m, w| Some(m.max(w.resets_at_ms?)))?;
            let has_last = providers.iter().any(|r| {
                r["plan_usage"]["kind"] != "usage_window" && r["usage"]["last_known"].is_object()
            });
            has_last
                .then(|| allowance::parse_route_allowance(v, max_r))
                .flatten()
        });
        let account = providers
            .iter()
            .find(|p| p["slug"] == "nous")
            .map(|p| &p["plan_usage"])
            .filter(|u| u["kind"] == "usage_window")
            .and_then(|u| {
                array(&u["gauges"])
                    .iter()
                    .filter_map(|g| Plan::read(g, true))
                    .rev()
                    .max_by_key(Plan::rank)
            });
        (account.is_some() || primary.is_some()).then(|| {
            let provider_slug = allowance::route_provider_slug(v);
            Arc::new(Self {
                account,
                provider_slug,
                primary,
                fallback,
            })
        })
    }
    pub(super) fn route_provider_slug(&self) -> Option<&str> {
        self.provider_slug.as_deref()
    }
    fn allowance(&self, now_ms: u64) -> Option<Allowance> {
        let f = |a| allowance::filter_allowance(a, now_ms);
        self.primary
            .as_ref()
            .and_then(f)
            .or_else(|| self.fallback.as_ref().and_then(f))
    }
}
impl Status {
    pub(super) fn catalog(&mut self, v: &Value) {
        self.catalog = CatalogMeta::parse(v);
    }
    pub(super) fn set_catalog(&mut self, meta: Option<&Arc<CatalogMeta>>) {
        self.catalog = meta.cloned();
    }
    pub(super) fn update_shared_account(&mut self, incoming: Option<&Arc<CatalogMeta>>) {
        let mut next = self.catalog.as_deref().cloned().unwrap_or_default();
        next.account = incoming.and_then(|m| m.account.clone());
        let any = next.account.is_some() || next.primary.is_some() || next.fallback.is_some();
        self.catalog = any.then(|| Arc::new(next));
    }
    pub(super) fn start(&mut self) {
        self.idle = Breakdown::default();
        self.turn.get_or_insert_with(Instant::now);
    }
    pub(super) fn finish(&mut self) {
        self.turn = None;
        self.idle = Breakdown::default();
    }
    pub(super) fn info(&mut self, p: &Value, changed: bool, m: &Model) {
        match field(p, "operation") {
            "reset" => {
                *self = Self {
                    focused_since: self.focused_since,
                    catalog: self.catalog.take(),
                    ..Default::default()
                }
            }
            _ if changed => {
                *self = Self {
                    focused_since: self.focused_since,
                    turn: self.turn,
                    catalog: self.catalog.take(),
                    ..Default::default()
                }
            }
            "compress" | "rewind" => {
                self.live = None;
                self.idle = Breakdown::default();
                self.warm = None;
            }
            _ => {}
        }
        if p["usage"].is_object() {
            self.merge(p, m, false);
        }
        if p["info"]["usage"].is_object() {
            self.merge(&p["info"], m, false);
        }
    }
    pub(super) fn merge(&mut self, p: &Value, m: &Model, tick: bool) {
        let flat = tick && !p["usage"].is_object();
        let v = if flat { p } else { &p["usage"] };
        if !v.is_object() || !matches_model(v, m) || !matches_model(p, m) {
            return;
        }
        self.usage.merge(v, flat);
        let key = |nested, owner| if flat { owner } else { nested };
        let comp = key("compressions", "compression_count");
        if let Some(n) = v[comp].as_u64()
            && self.compressions != Some(n)
        {
            if n > 0 || self.compressions.is_some() {
                self.live = None;
                self.idle = Breakdown::default();
            }
            self.compressions = Some(n);
        }
        if let Some(g) = Gauge::parse(v, flat) {
            self.live = Some(g);
        }
        if let Some(total) = v[key("total", "total_tokens")].as_u64() {
            self.total = Some(total);
        }
        let full = v[key("calls", "api_calls")].is_number();
        if full && !v[comp].is_null() && v[key("context_used", "last_prompt_tokens")].is_null() {
            self.live = None;
            self.idle = Breakdown::default();
        }
        if full || v.get("active_subagents").is_some() {
            self.agents = v["active_subagents"].as_u64();
        }
        if let Some(tps) = number(&v[key("avg_tps", "tokens_per_s")]).filter(|t| *t > 0.) {
            self.tps = Some(if flat {
                let rounded = (tps * 10.).round() / 10.;
                if rounded.is_finite() { rounded } else { tps }
            } else {
                tps
            });
        }
        if flat {
            if let (Some(read), Some(prompt)) =
                (v["cache_read_tokens"].as_u64(), v["prompt_tokens"].as_u64())
                && read > 0
                && prompt > 0
            {
                self.cache_hit = Some(ratio(read, prompt));
            }
        } else if let Some(hit) = number(&v["cache_hit_pct"]) {
            self.cache_hit = Some(hit.min(100.));
        }
        let warm = key("cache_warm_until", "prompt_cache_warm_until");
        if full || v.get(warm).is_some() {
            self.warm = number(&v[warm]);
        }
        let miss = key("cache_miss", "prompt_cache_miss");
        if full || v.get(miss).is_some_and(|m| !m.is_null()) {
            self.miss = CacheMiss::read(&v[miss]).map(Arc::new);
        }
        if full || v.get("plan_gauge").is_some() {
            self.plan = Plan::read(&v["plan_gauge"], false);
        }
    }
    pub(super) fn metrics(&self, busy: bool, now: f64) -> StatusMetrics {
        let now = if now.is_finite() {
            now.max(0.)
        } else {
            f64::NAN
        };
        let now_ms = if now.is_finite() {
            (now * 1000.).round() as u64
        } else {
            0
        };
        let mut out = StatusMetrics {
            compressions: self.compressions,
            cache_warm_until: self.warm,
            cache_miss: self.miss.clone(),
            total: self.total,
            active_subagents: self.agents,
            now_ms,
            ..Default::default()
        };
        if !busy {
            out.categories = self.idle.categories.clone();
            out.estimated_total = self.idle.estimated_total;
            out.loading = self.idle.request.is_some() || self.idle.retry.is_some();
        } else {
            out.running_timer = self.turn.map(|t| elapsed(t.elapsed().as_secs()));
        }
        if let Some(g) = self
            .idle
            .gauge
            .as_ref()
            .filter(|_| !busy)
            .or(self.live.as_ref())
        {
            g.paint(&mut out);
        } else if let Some(est) = self.idle.estimated_total.filter(|t| !busy && *t > 0) {
            out.context_used = Some(est);
            out.context_estimated = true;
            out.context_label = format!("~{} tok", compact(est));
        }
        if let Some(hit) = self.cache_hit.filter(|h| h.is_finite()) {
            out.cache_hit_label = format!("{}%", hit.round());
        }
        if let Some(tps) = self.tps.filter(|t| t.is_finite() && *t > 0.) {
            out.tps_label = format!("{} t/s", tps.round());
        }
        if let Some(warm) = self.warm {
            out.prompt_cache_live = Some(warm.is_finite() && now.is_finite() && warm > now);
            out.prompt_cache_label = cache_label(warm - now);
        }
        let meta = self.catalog.as_deref();
        out.route_allowance = meta.and_then(|c| c.allowance(now_ms));
        let account = meta.and_then(|c| c.account.as_ref());
        if let Some(p) = self.plan.as_ref().or(account).filter(|p| {
            p.reset
                .is_none_or(|r| r == 0 || (now.is_finite() && r > now_ms))
        }) {
            out.plan_label = Some(p.label());
            out.plan_used_bp = Some(p.bp);
            out.plan_resets_at_ms = p.reset;
        }
        out
    }
}

impl Client {
    pub fn status_metrics(&self) -> StatusMetrics {
        self.tabs
            .get(self.selected)
            .map_or_else(StatusMetrics::default, |tab| {
                self.status_metrics_for(tab.view_id)
            })
    }
    pub fn status_metrics_for(&self, view: u64) -> StatusMetrics {
        let Some(tab) = self.tabs.iter().find(|t| t.view_id == view) else {
            return StatusMetrics::default();
        };
        let compact = if self
            .tabs
            .get(self.routing.unwrap_or(self.selected))
            .is_some_and(|active| active.view_id == view)
        {
            self.compact_action()
        } else {
            Default::default()
        };
        if self.phase_for(tab) != Phase::Online
            || tab.retry
            || tab.chat.id.is_empty()
            || self.opening_tab(view)
        {
            return StatusMetrics {
                compact,
                ..Default::default()
            };
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs_f64();
        let mut out = tab.chat.metrics.metrics(tab.chat.busy, now);
        let live_sub = self.live_subagents_total() as u64;
        let tracked_sub = self
            .tabs
            .iter()
            .any(|t| !t.chat.subagents.is_empty() || !t.chat.retired_subagents.is_empty());
        if live_sub > 0 || tracked_sub {
            out.active_subagents = Some(live_sub);
        }
        out.compact = compact;
        if let Some(since) = tab.chat.metrics.focused_since {
            out.session_timer = Some(elapsed(since.elapsed().as_secs()));
        }
        out
    }
    /// Call after the event batch and focus/visibility changes. No periodic RPC.
    pub fn status_tick(&mut self, enabled: bool) {
        self.tick_at(enabled, Instant::now());
    }
    fn tick_at(&mut self, enabled: bool, now: Instant) {
        let Some(tab) = self.tabs.get(self.routing.unwrap_or(self.selected)) else {
            self.status_focus = None;
            return;
        };
        let view = tab.view_id;
        if self.phase != Phase::Online || self.retry || self.chat.id.is_empty() || self.opening() {
            self.status_focus = None;
            return;
        }
        // Breakdown state lives per tab and resets only on real chat changes (start,
        // finish, reset, model/provider change, compress, rewind, snapshot, or drop).
        // Alternating windows, tab switches, empty tabs, or display toggles must not
        // wipe an in-flight lease, retry backoff, or settled breakdown.
        let since = *self.chat.metrics.focused_since.get_or_insert(now);
        self.status_focus = Some((view, since, enabled));
        if !enabled || self.chat.busy || self.compact_action().pending {
            return;
        }
        let idle = &self.chat.metrics.idle;
        if idle.settled || idle.request.is_some() || idle.retry.is_some_and(|t| t > now) {
            return;
        }
        let id = self.next_id + 1;
        if self.rpc_sent(
            Action::Breakdown(id),
            "session.context_breakdown",
            json!({"session_id": self.chat.id}),
        ) {
            self.chat.metrics.idle.request = Some(id);
            self.chat.metrics.idle.retry = None;
        }
    }
    pub(super) fn breakdown_reply(&mut self, id: u64, v: &Value) {
        if self.chat.busy || self.chat.metrics.idle.request != Some(id) {
            return;
        }
        let valid = self.in_scope(v)
            && v.get("session_id").is_none_or(|sid| sid == &self.chat.id)
            && matches_model(v, &self.chat.model);
        let idle = &mut self.chat.metrics.idle;
        idle.request = None;
        let gauge = Gauge::parse(v, false);
        let categories: Vec<_> = array(&v["categories"])
            .iter()
            .filter_map(|c| {
                Some(Category {
                    id: c["id"].as_str()?.into(),
                    label: c["label"].as_str()?.into(),
                    color: field(c, "color").into(),
                    tokens: c["tokens"].as_u64()?,
                })
            })
            .collect();
        let est = v["estimated_total"].as_u64();
        if valid && (gauge.is_some() || !categories.is_empty() || est.is_some_and(|t| t > 0)) {
            idle.gauge = gauge;
            idle.categories = categories;
            idle.estimated_total = est;
            idle.settled = true;
        } else if let Some(delay) = [1, 4, 12].get(idle.attempt) {
            idle.retry = Some(Instant::now() + Duration::from_secs(*delay));
            idle.attempt += 1;
        } else {
            *idle = Breakdown {
                settled: true,
                ..Default::default()
            };
        }
    }
}
