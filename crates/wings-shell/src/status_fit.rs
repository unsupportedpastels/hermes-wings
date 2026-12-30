//! Width reservation, per-turn high-water marks, and narrow-window overflow with
//! hysteresis for the bottom Portal status bar.
//!
//! Chips that count keep room for their usual widest text so changing digits do
//! not shift neighbors to their left. When a chip grows past that reservation it
//! holds its wider width until the active turn ends or the scope changes.

use std::collections::{BTreeSet, HashMap};

use gpui::{Font, FontStyle, Hsla, TextRun, Window};
use wings_i18n::generated::strings;
use wings_tokens::generated::{font_size, spacing};
use wings_ui::direction::TextDirection;
use wings_ui::scale::{cache_key, design, px};
use wings_ui::{Theme, faces};

use crate::model::{ClientUpdateState, StatusBarModel};
use crate::plugin_contrib::plugin_status_specs;
use crate::status_bar::status_bar_items::{
    STATUSBAR_WAITING, StatusItemSlot, context_usage_bar_label, context_usage_chip_label,
    format_cache_hit_rate, format_tokens_per_second, non_empty_trimmed, non_empty_version,
    prompt_cache_chip_label, prompt_cache_glyph, timer_detail, workspace_chip_label,
};
use crate::status_bar::{STATUS_CHIP_HEIGHT, format_version, format_version_with_hint};
use crate::status_chip::tabular_nums;
use crate::status_version::client_update_candidates;

/// Slack (in design px) required before a shed chip returns on a wider bar.
pub(crate) const OVERFLOW_HYSTERESIS_PX: f32 = 24.0;
/// Minimum width the folder chip keeps while lower-priority chips give way.
pub(crate) const MIN_CWD_WIDTH_PX: f32 = 64.0;

const CHIP_PAD_X: f32 = 12.0;
const CHIP_GAP: f32 = 4.0;
const ICON_12: f32 = 12.0;
const ICON_14: f32 = 14.0;
const COMP_GAP: f32 = 6.0;
const COMP_ICON: f32 = 11.0;
const COMP_INNER_GAP: f32 = 2.0;
const WIDTH_EPSILON: f32 = 1.0;
const CLIENT_VERSION_KEY: &str = "__version-client";
const BACKEND_VERSION_KEY: &str = "__version-backend";

/// Resolved per-chip width floors and narrow-window exclusions for one draw.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct FitPlan {
    pub(crate) min_widths: HashMap<String, f32>,
    pub(crate) overflow_hidden: BTreeSet<String>,
    pub(crate) client_update_label: Option<Option<&'static str>>,
}

impl FitPlan {
    pub(crate) fn min_width(&self, id: &str) -> Option<f32> {
        self.min_widths.get(id).copied()
    }

    pub(crate) fn client_version_width(&self) -> Option<f32> {
        self.min_widths.get(CLIENT_VERSION_KEY).copied()
    }

    pub(crate) fn backend_version_width(&self) -> Option<f32> {
        self.min_widths.get(BACKEND_VERSION_KEY).copied()
    }
}

/// Drop priority when the bar is too narrow (lower leaves first, higher stays longest).
pub(crate) fn drop_priority(id: &str) -> u8 {
    match id {
        "session-timer" => 1,
        "cache-hit-rate" => 2,
        "tokens-per-second" => 3,
        "system-resources" => 4,
        "prompt-cache" => 5,
        "plan-usage" => 6,
        "running-timer" => 7,
        "context-usage" => 8,
        "workspace-cwd" => 9,
        "approval-mode" => 10,
        _ => 0,
    }
}

/// One movable chip measured for overflow selection.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct StripItem {
    pub(crate) id: String,
    pub(crate) min_width: f32,
    pub(crate) pinned: bool,
}

/// Picks which movable chips to hide so the kept chips fit inside `available`,
/// shedding lowest-priority chips first and restoring them only with `hysteresis`
/// of spare room in strict reverse-drop order. `None` leaves the strip unconstrained.
pub(crate) fn select_overflow_hidden(
    items: &[StripItem],
    available: Option<f32>,
    gap: f32,
    hysteresis: f32,
    prev_hidden: &BTreeSet<String>,
) -> BTreeSet<String> {
    let Some(available) = available.filter(|w| w.is_finite()) else {
        return BTreeSet::new();
    };
    let available = available.max(0.0);
    if items.is_empty() {
        return BTreeSet::new();
    }
    let present: BTreeSet<&str> = items.iter().map(|i| i.id.as_str()).collect();
    let mut hidden: BTreeSet<String> = prev_hidden
        .iter()
        .filter(|id| present.contains(id.as_str()))
        .cloned()
        .collect();
    for item in items {
        if item.pinned {
            hidden.remove(&item.id);
        }
    }

    let used = |excluded: &BTreeSet<String>| -> f32 {
        let mut total = 0.0;
        let mut count = 0usize;
        for item in items {
            if !excluded.contains(&item.id) {
                total += item.min_width;
                count += 1;
            }
        }
        if count > 1 {
            total += gap * (count - 1) as f32;
        }
        total
    };

    // Shed lowest-priority unpinned chips while overflowing; tie-break leftmost first.
    while used(&hidden) > available {
        let victim = items
            .iter()
            .enumerate()
            .filter(|(_, item)| !item.pinned && !hidden.contains(&item.id))
            .min_by_key(|(idx, item)| (drop_priority(&item.id), *idx))
            .map(|(_, item)| item.id.clone());
        match victim {
            Some(id) => {
                hidden.insert(id);
            }
            None => break,
        }
    }

    // Restore highest-priority hidden chips only when spare room covers `hysteresis`.
    let mut candidates: Vec<(usize, &StripItem)> = items
        .iter()
        .enumerate()
        .filter(|(_, item)| hidden.contains(&item.id))
        .collect();
    candidates.sort_by(|(ai, a), (bi, b)| {
        drop_priority(&b.id)
            .cmp(&drop_priority(&a.id))
            .then_with(|| bi.cmp(ai))
    });
    for (_, item) in candidates {
        let mut trial = hidden.clone();
        trial.remove(&item.id);
        if used(&trial) + hysteresis <= available {
            hidden = trial;
        } else {
            break;
        }
    }
    hidden
}

struct ChipSpec {
    chrome: f32,
    actual: Vec<String>,
    reserved: Option<Vec<String>>,
    /// Extra alternative reserved segments measured in full when glyph widths may differ.
    alt_reserved: Option<Vec<String>>,
    track_high_water: bool,
    shrinks: bool,
}

fn repeat_eights(n: usize) -> String {
    "8".repeat(n)
}

pub(crate) fn timer_reserve(detail: &str) -> String {
    let len = detail.trim().chars().count();
    if len <= 5 {
        "88:88".to_owned()
    } else if len <= 7 {
        "8:88:88".to_owned()
    } else if len <= 8 {
        "88:88:88".to_owned()
    } else {
        detail
            .chars()
            .map(|c| if c.is_ascii_digit() { '8' } else { c })
            .collect()
    }
}

pub(crate) fn context_label_reserve(label: &str) -> String {
    if let Some((_, max)) = label.split_once('/') {
        format!("~888.8k/{max}")
    } else if label.ends_with(" tok") {
        "~888.8k tok".to_owned()
    } else if label.ends_with('%') {
        "~100%".to_owned()
    } else {
        label.to_owned()
    }
}

pub(crate) fn prompt_cache_reserve(label: &str) -> String {
    let live = strings::SHELL_STATUSBAR_PROMPT_CACHE_LIVE;
    if let Some((_, tail)) = label.split_once(" · ")
        && let Some((hours, _)) = tail.split_once('h')
        && !hours.is_empty()
        && hours.bytes().all(|b| b.is_ascii_digit())
    {
        return format!("{live} · {}h 59m", repeat_eights(hours.len()));
    }
    format!("{live} · 59m")
}

pub(crate) fn tps_reserve(label: &str) -> String {
    let digits = label
        .split_whitespace()
        .next()
        .map_or(3, |s| s.chars().count().max(3));
    format!("{} t/s", repeat_eights(digits))
}

pub(crate) fn plan_usage_reserve(label: &str) -> String {
    if let Some(tail) = label.split_whitespace().last()
        && (tail == "<1%"
            || tail
                .strip_suffix('%')
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())))
    {
        let prefix = label.strip_suffix(tail).unwrap_or("");
        return format!("{prefix}100%");
    }
    label.to_owned()
}

pub(crate) fn resources_reserve(label: &str) -> String {
    if let Some((head, total)) = label.rsplit_once('/') {
        let total_digits = total.bytes().take_while(u8::is_ascii_digit).count();
        let unit = &total[total_digits..];
        let used = format!("{}{unit}", repeat_eights(total_digits.max(2)));
        if let Some((prefix, _)) = head.split_once(" · ") {
            let wide_prefix = if prefix.contains('%') {
                replace_percent(prefix, "100%")
            } else {
                prefix.to_owned()
            };
            return format!("{wide_prefix} · {used}/{total}");
        }
        if let Some(space) = head.rfind(' ') {
            return format!("{} {used}/{total}", &head[..space]);
        }
        return format!("{used}/{total}");
    }
    if label.contains('%') {
        return replace_percent(label, "100%");
    }
    label.to_owned()
}

fn replace_percent(text: &str, replacement: &str) -> String {
    if let Some(pct_idx) = text.find('%') {
        let before = &text[..pct_idx];
        let num_start = before
            .rfind(|c: char| !c.is_ascii_digit() && c != '.')
            .map_or(0, |i| i + 1);
        format!(
            "{}{replacement}{}",
            &text[..num_start],
            &text[pct_idx + 1..]
        )
    } else {
        text.to_owned()
    }
}

fn chip_spec(
    id: &str,
    model: &StatusBarModel,
    plugins: &[(String, bool, String)],
) -> Option<ChipSpec> {
    let spec = match id {
        "workspace-cwd" => ChipSpec {
            chrome: CHIP_PAD_X + ICON_12 + CHIP_GAP,
            actual: vec![workspace_chip_label(model)?],
            reserved: None,
            alt_reserved: None,
            track_high_water: false,
            shrinks: true,
        },
        "running-timer" => {
            let raw = non_empty_trimmed(model.running_timer.as_deref())?;
            let label = strings::SHELL_STATUSBAR_TURN_RUNNING;
            let detail = timer_detail(label, raw);
            let mut actual = vec![label.to_owned()];
            let mut reserved = vec![label.to_owned()];
            let mut chrome = CHIP_PAD_X + ICON_12 + CHIP_GAP;
            if let Some(d) = detail {
                chrome += CHIP_GAP;
                actual.push(d.to_owned());
                reserved.push(timer_reserve(d));
            }
            ChipSpec {
                chrome,
                actual,
                reserved: Some(reserved),
                alt_reserved: None,
                track_high_water: true,
                shrinks: false,
            }
        }
        "session-timer" => {
            let raw = non_empty_trimmed(model.session_timer.as_deref())?;
            let label = strings::SHELL_STATUSBAR_FOCUSED_SINCE;
            let detail = timer_detail(label, raw);
            let mut actual = vec![label.to_owned()];
            let mut reserved = vec![label.to_owned()];
            let mut chrome = CHIP_PAD_X;
            if let Some(d) = detail {
                chrome += CHIP_GAP;
                actual.push(d.to_owned());
                reserved.push(timer_reserve(d));
            }
            ChipSpec {
                chrome,
                actual,
                reserved: Some(reserved),
                alt_reserved: None,
                track_high_water: true,
                shrinks: false,
            }
        }
        "context-usage" => {
            let label = context_usage_chip_label(model)?;
            let bar = context_usage_bar_label(model);
            let comp = model.compressions.filter(|&c| c > 0);
            let mut chrome = CHIP_PAD_X;
            let mut actual = vec![label.clone()];
            let mut reserved =
                (label != STATUSBAR_WAITING).then(|| vec![context_label_reserve(&label)]);
            let mut alt_reserved = reserved.clone();
            if let Some(ref b) = bar {
                chrome += CHIP_GAP;
                actual.push(b.clone());
                if let Some(ref mut r) = reserved {
                    r.push("[██████████] ~100%".to_owned());
                }
                if let Some(ref mut a) = alt_reserved {
                    a.push("[░░░░░░░░░░] ~100%".to_owned());
                }
                if let Some(c) = comp {
                    chrome += COMP_GAP + COMP_ICON + COMP_INNER_GAP;
                    let s = c.to_string();
                    let w = repeat_eights(s.len());
                    actual.push(s);
                    if let Some(ref mut r) = reserved {
                        r.push(w.clone());
                    }
                    if let Some(ref mut a) = alt_reserved {
                        a.push(w);
                    }
                }
            }
            ChipSpec {
                chrome,
                actual,
                reserved,
                alt_reserved,
                track_high_water: true,
                shrinks: false,
            }
        }
        "cache-hit-rate" => ChipSpec {
            chrome: CHIP_PAD_X + ICON_12 + CHIP_GAP,
            actual: vec![model.cache_hit_pct.and_then(format_cache_hit_rate)?],
            reserved: Some(vec!["100%".to_owned()]),
            alt_reserved: None,
            track_high_water: true,
            shrinks: false,
        },
        "prompt-cache" => {
            let label = prompt_cache_chip_label(model)?;
            // Without a countdown there is no glyph and nothing that grows.
            let known = prompt_cache_glyph(model).is_some();
            let glyph = if known { ICON_12 + CHIP_GAP } else { 0.0 };
            ChipSpec {
                chrome: CHIP_PAD_X + glyph,
                actual: vec![label.to_owned()],
                reserved: known.then(|| vec![prompt_cache_reserve(label)]),
                alt_reserved: None,
                track_high_water: true,
                shrinks: false,
            }
        }
        "tokens-per-second" => {
            let label = model.tokens_per_sec.and_then(format_tokens_per_second)?;
            let res = tps_reserve(&label);
            ChipSpec {
                chrome: CHIP_PAD_X + ICON_12 + CHIP_GAP,
                actual: vec![label],
                reserved: Some(vec![res]),
                alt_reserved: None,
                track_high_water: true,
                shrinks: false,
            }
        }
        "plan-usage" => {
            let label = non_empty_trimmed(model.plan_usage.as_deref())?;
            ChipSpec {
                chrome: CHIP_PAD_X + ICON_12 + CHIP_GAP,
                actual: vec![label.to_owned()],
                reserved: Some(vec![plan_usage_reserve(label)]),
                alt_reserved: None,
                track_high_water: true,
                shrinks: false,
            }
        }
        "system-resources" => {
            let label = non_empty_trimmed(model.system_resources.as_deref())?;
            ChipSpec {
                chrome: CHIP_PAD_X + ICON_12 + CHIP_GAP,
                actual: vec![label.to_owned()],
                reserved: Some(vec![resources_reserve(label)]),
                alt_reserved: None,
                track_high_water: true,
                shrinks: false,
            }
        }
        "approval-mode" => {
            let raw = non_empty_trimmed(model.mode_label.as_deref())?;
            let label = if model.approvals_per_agent {
                strings::SHELL_APPROVAL_MODE_PER_PROFILE
            } else {
                raw
            };
            ChipSpec {
                chrome: CHIP_PAD_X + ICON_14 + CHIP_GAP,
                actual: vec![label.to_owned()],
                reserved: None,
                alt_reserved: None,
                track_high_water: true,
                shrinks: false,
            }
        }
        _ => {
            let (_, has_icon, text) = plugins.iter().find(|(k, _, _)| k == id)?;
            ChipSpec {
                chrome: CHIP_PAD_X + if *has_icon { ICON_12 + CHIP_GAP } else { 0.0 },
                actual: vec![text.clone()],
                reserved: None,
                alt_reserved: None,
                track_high_water: true,
                shrinks: false,
            }
        }
    };
    Some(spec)
}

/// Per-window memory holding shaped text widths, turn high-water marks, and overflow state.
#[derive(Default)]
pub(crate) struct FitMemory {
    scope: u64,
    was_busy: bool,
    scale_key: Option<(u32, u16, u32, TextDirection)>,
    high_water: HashMap<String, f32>,
    overflow_hidden: BTreeSet<String>,
    width_cache: HashMap<String, f32>,
}

impl FitMemory {
    fn sync_epoch(&mut self, scope: u64, busy: bool, key: (u32, u16, u32, TextDirection)) {
        if self.scale_key != Some(key) {
            self.scale_key = Some(key);
            self.width_cache.clear();
            self.high_water.clear();
            self.overflow_hidden.clear();
        }
        let turn_ended = self.was_busy && !busy;
        if self.scope != scope || turn_ended {
            self.scope = scope;
            self.high_water.clear();
        }
        self.was_busy = busy;
    }

    fn text_width(&mut self, text: &str, window: &Window) -> f32 {
        if let Some(&cached) = self.width_cache.get(text) {
            return cached;
        }
        let font = Font {
            family: faces::signal(),
            features: tabular_nums(),
            fallbacks: None,
            weight: Theme::weight_display(),
            style: FontStyle::Normal,
        };
        let run = TextRun {
            len: text.len(),
            font,
            color: Hsla::default(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let size = px(font_size::PORTAL_TYPE_MICRO_SIZE);
        let line = window
            .text_system()
            .shape_line(text.to_owned().into(), size, &[run], None);
        let w = design(line.width).ceil();
        if self.width_cache.len() >= 256 {
            self.width_cache.clear();
        }
        self.width_cache.insert(text.to_owned(), w);
        w
    }

    fn segments_width(&mut self, chrome: f32, parts: &[String], window: &Window) -> f32 {
        let mut sum = chrome + WIDTH_EPSILON;
        for part in parts {
            sum += self.text_width(part, window);
        }
        sum.ceil()
    }

    fn resolve_width(
        &mut self,
        id: &str,
        spec: &ChipSpec,
        busy: bool,
        window: &Window,
    ) -> (f32, bool) {
        let actual = self.segments_width(spec.chrome, &spec.actual, window);
        let mut target = actual;
        if let Some(ref res) = spec.reserved {
            target = target.max(self.segments_width(spec.chrome, res, window));
        }
        if let Some(ref alt) = spec.alt_reserved {
            target = target.max(self.segments_width(spec.chrome, alt, window));
        }
        let hold = spec.track_high_water && (busy || spec.reserved.is_some());
        if hold {
            let entry = self.high_water.entry(id.to_owned()).or_insert(0.0);
            if target > *entry {
                *entry = target;
            }
            target = *entry;
        } else {
            self.high_water.remove(id);
        }
        // Only apply a `min_w` floor to non-reserved chips when high-water exceeds their
        // current width, so turning `busy` on/off never shifts idle neighbors by `WIDTH_EPSILON`.
        let apply_floor = !spec.shrinks && (spec.reserved.is_some() || target > actual);
        (target, apply_floor)
    }

    fn version_width(
        &mut self,
        (key, role): (&str, &str),
        raw: Option<&str>,
        (has_update, hint): (bool, Option<&str>),
        busy: bool,
        window: &Window,
    ) -> Option<(f32, bool)> {
        let v = non_empty_version(raw)?;
        let label = format_version_with_hint(role, v, has_update, hint);
        let spec = ChipSpec {
            chrome: CHIP_PAD_X + ICON_12 + CHIP_GAP,
            actual: vec![label],
            reserved: None,
            alt_reserved: None,
            track_high_water: true,
            shrinks: false,
        };
        Some(self.resolve_width(key, &spec, busy, window))
    }

    /// Computes width floors and overflow exclusions for `model` and `shown` inside `surface_w`.
    pub(crate) fn plan(
        &mut self,
        model: &StatusBarModel,
        shown: &[String],
        lifted: Option<&str>,
        surface_w: f32,
        scope: u64,
        window: &Window,
    ) -> FitPlan {
        let busy = non_empty_trimmed(model.running_timer.as_deref()).is_some();
        self.sync_epoch(scope, busy, cache_key());
        let plugins = plugin_status_specs(model);
        let mut min_widths = HashMap::with_capacity(shown.len() + 2);
        let mut strip = Vec::with_capacity(shown.len());
        let mut strip_full = Vec::with_capacity(shown.len());

        for id in shown {
            let Some(spec) = chip_spec(id, model, &plugins) else {
                continue;
            };
            let (w, apply_floor) = self.resolve_width(id, &spec, busy, window);
            if apply_floor {
                min_widths.insert(id.clone(), w);
            }
            let min_width = if spec.shrinks {
                w.min(MIN_CWD_WIDTH_PX)
            } else {
                w
            };
            strip_full.push(w);
            strip.push(StripItem {
                id: id.clone(),
                min_width,
                pinned: lifted == Some(id.as_str()),
            });
        }

        let gap = spacing::PORTAL_STATUS_BAR_GAP;
        let mut other_trailing = STATUS_CHIP_HEIGHT + gap;
        let backend_update = model.backend_update_available || model.update_available;
        if let Some((bw, apply_floor)) = self.version_width(
            (BACKEND_VERSION_KEY, "backend"),
            model.backend_version.as_deref(),
            (backend_update, model.backend_update_hint.as_deref()),
            busy,
            window,
        ) {
            if apply_floor {
                min_widths.insert(BACKEND_VERSION_KEY.to_owned(), bw);
            }
            other_trailing += bw + gap;
        }
        let client_update = model.client_update_available || model.update_available;
        let (trailing, client_update_label) =
            if model.client_update_state == ClientUpdateState::Idle {
                let mut trailing = other_trailing;
                if let Some((cw, apply_floor)) = self.version_width(
                    (CLIENT_VERSION_KEY, "client"),
                    model.client_version.as_deref(),
                    (client_update, model.client_update_hint.as_deref()),
                    busy,
                    window,
                ) {
                    if apply_floor {
                        min_widths.insert(CLIENT_VERSION_KEY.to_owned(), cw);
                    }
                    trailing += cw + gap;
                }
                (trailing, None)
            } else {
                self.high_water.remove(CLIENT_VERSION_KEY);
                let (label, cw) = self.fit_client_update_chip(
                    model,
                    &strip,
                    &strip_full,
                    (other_trailing, surface_w, gap),
                    window,
                );
                (other_trailing + cw + gap, Some(label))
            };

        let items_avail =
            (surface_w.is_finite() && surface_w > 0.0).then_some(surface_w - trailing);
        let overflow_hidden = select_overflow_hidden(
            &strip,
            items_avail,
            gap,
            OVERFLOW_HYSTERESIS_PX,
            &self.overflow_hidden,
        );
        self.overflow_hidden = overflow_hidden.clone();
        FitPlan {
            min_widths,
            overflow_hidden,
            client_update_label,
        }
    }

    fn fit_client_update_chip(
        &mut self,
        model: &StatusBarModel,
        strip: &[StripItem],
        strip_full: &[f32],
        (other_trailing, surface_w, gap): (f32, f32, f32),
        window: &Window,
    ) -> (Option<&'static str>, f32) {
        let icon_only_w = (CHIP_PAD_X + ICON_12 + WIDTH_EPSILON).ceil();
        let candidates = client_update_candidates(model.client_update_state);
        let measured: Vec<(Option<&'static str>, f32)> = candidates
            .iter()
            .map(|&cand| {
                let w = match cand {
                    Some(text) => self.segments_width(
                        CHIP_PAD_X + ICON_12 + CHIP_GAP,
                        &[text.to_owned()],
                        window,
                    ),
                    None => icon_only_w,
                };
                (cand, w)
            })
            .collect();
        if !surface_w.is_finite() || surface_w <= 0.0 {
            return measured.first().copied().unwrap_or((None, icon_only_w));
        }
        let base_cw = non_empty_version(model.client_version.as_deref()).map_or(0.0, |v| {
            self.segments_width(
                CHIP_PAD_X + ICON_12 + CHIP_GAP,
                &[format_version("client", v)],
                window,
            )
        });
        let base_trailing = other_trailing + if base_cw > 0.0 { base_cw + gap } else { 0.0 };
        let base_avail = surface_w - base_trailing;
        let base_hidden = select_overflow_hidden(
            strip,
            Some(base_avail),
            gap,
            OVERFLOW_HYSTERESIS_PX,
            &self.overflow_hidden,
        );
        let mut base_full_w = 0.0;
        let mut kept = 0usize;
        for (item, &full_w) in strip.iter().zip(strip_full) {
            if !base_hidden.contains(&item.id) {
                base_full_w += full_w;
                kept += 1;
            }
        }
        if kept > 1 {
            base_full_w += gap * (kept - 1) as f32;
        }
        for &(cand, w) in &measured {
            if base_cw > 0.0 && w <= base_cw {
                return (cand, w);
            }
            let cand_trailing = other_trailing + w + gap;
            let cand_avail = surface_w - cand_trailing;
            let cand_hidden = select_overflow_hidden(
                strip,
                Some(cand_avail),
                gap,
                OVERFLOW_HYSTERESIS_PX,
                &self.overflow_hidden,
            );
            if cand_hidden.is_subset(&base_hidden)
                && cand_avail >= base_full_w
                && (base_trailing > surface_w || cand_trailing <= surface_w)
            {
                return (cand, w);
            }
        }
        measured.last().copied().unwrap_or((None, icon_only_w))
    }
}

/// Whether `slot` spreads its two inner groups across a reserved minimum width so its
/// trailing numeric text stays pinned to the right inside the chip pill.
pub(crate) const fn spreads_inner(slot: StatusItemSlot) -> bool {
    matches!(
        slot,
        StatusItemSlot::RunningTimer
            | StatusItemSlot::SessionTimer
            | StatusItemSlot::CacheHitRate
            | StatusItemSlot::TokensPerSecond
    )
}

#[cfg(test)]
#[path = "status_fit_tests.rs"]
mod tests;
