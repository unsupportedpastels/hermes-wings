use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::rc::Rc;

use gpui::{
    Context, IntoElement, ParentElement, Render, Styled, TestAppContext, VisualTestContext, Window,
    div, size,
};
use wings_ui::Theme;
use wings_ui::scale::{design, set_interface_scale};

use super::*;
use crate::model::{ShellState, StatusBarModel, noop_action_handler};
use crate::status_bar::{render_status_bar_band_for_state, status_chip};

struct Host(Rc<RefCell<ShellState>>);

impl Render for Host {
    fn render(&mut self, _: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let handler = noop_action_handler();
        let bar = render_status_bar_band_for_state(&self.0.borrow(), &Theme::dark(), &handler);
        div().size_full().child(bar)
    }
}

const TRACKED_SELECTORS: [(&str, &str); 12] = [
    ("workspace-cwd", "portal-status-bar-cwd"),
    ("running-timer", "portal-status-bar-running-timer"),
    ("context-usage", "portal-status-bar-context-usage"),
    ("cache-hit-rate", "portal-status-bar-cache-hit-rate"),
    ("prompt-cache", "portal-status-bar-prompt-cache"),
    ("tokens-per-second", "portal-status-bar-tokens-per-second"),
    ("session-timer", "portal-status-bar-session-timer"),
    ("plan-usage", "portal-status-bar-plan-usage"),
    ("system-resources", "portal-status-bar-system-resources"),
    ("approval-mode", "portal-status-bar-approval-mode"),
    ("version-client", "portal-status-bar-client-version"),
    ("version-backend", "portal-status-bar-backend-version"),
];

fn open_bar(
    cx: &mut TestAppContext,
    width: f32,
    state: ShellState,
) -> (
    Rc<RefCell<ShellState>>,
    gpui::WindowHandle<Host>,
    VisualTestContext,
) {
    let shared = Rc::new(RefCell::new(state));
    let handle = cx.open_window(size(gpui::px(width), gpui::px(80.0)), |_, _| {
        Host(Rc::clone(&shared))
    });
    let vcx = VisualTestContext::from_window(handle.into(), cx);
    vcx.run_until_parked();
    (shared, handle, vcx)
}

fn left_edges(vcx: &mut VisualTestContext) -> HashMap<&'static str, f32> {
    let mut out = HashMap::new();
    for (id, sel) in TRACKED_SELECTORS {
        if let Some(bounds) = vcx.debug_bounds(sel) {
            out.insert(id, design(bounds.origin.x));
        }
    }
    out
}

fn base_full_model() -> StatusBarModel {
    StatusBarModel {
        cwd: Some("/home/dev/hermes-wings".into()),
        context_used: Some(950),
        context_max: Some(1_000_000),
        context_estimated: true,
        cache_hit_pct: Some(5.0),
        cache_live: true,
        prompt_cache_label: Some("Cache live · 54m".into()),
        tokens_per_sec: Some(8.0),
        session_timer: Some("0:01".into()),
        plan_usage: Some("Today <1%".into()),
        system_resources: Some("GPU 0% · 0G/24G".into()),
        mode_label: Some("Off".into()),
        approvals_off: true,
        client_version: Some("0.1.0".into()),
        backend_version: Some("1.2.3".into()),
        ..StatusBarModel::default()
    }
}

#[test]
fn reserve_strings_cover_widest_digit_transitions() {
    assert_eq!(timer_reserve("0:01"), "88:88");
    assert_eq!(timer_reserve("59:59"), "88:88");
    assert_eq!(timer_reserve("1:00:00"), "8:88:88");
    assert_eq!(timer_reserve("10:00:00"), "88:88:88");

    assert_eq!(context_label_reserve("99.9k/1M"), "~888.8k/1M");
    assert_eq!(context_label_reserve("100k/1M"), "~888.8k/1M");
    assert_eq!(context_label_reserve("1M/1M"), "~888.8k/1M");
    assert_eq!(context_label_reserve("~4.2k tok"), "~888.8k tok");

    assert_eq!(prompt_cache_reserve("Cache live · 54m"), "Cache live · 59m");
    assert_eq!(prompt_cache_reserve("Cache live · 9m"), "Cache live · 59m");
    assert_eq!(prompt_cache_reserve("Cache live · <1m"), "Cache live · 59m");
    assert_eq!(prompt_cache_reserve("Cache cold"), "Cache live · 59m");
    assert_eq!(
        prompt_cache_reserve("Cache live · 1h"),
        "Cache live · 8h 59m"
    );
    assert_eq!(
        prompt_cache_reserve("Cache live · 1h 5m"),
        "Cache live · 8h 59m"
    );

    assert_eq!(tps_reserve("8 t/s"), "888 t/s");
    assert_eq!(tps_reserve("99 t/s"), "888 t/s");
    assert_eq!(tps_reserve("100 t/s"), "888 t/s");
    assert_eq!(tps_reserve("1050 t/s"), "8888 t/s");

    assert_eq!(plan_usage_reserve("Today <1%"), "Today 100%");
    assert_eq!(plan_usage_reserve("Today 9%"), "Today 100%");
    assert_eq!(plan_usage_reserve("Today 42%"), "Today 100%");

    assert_eq!(resources_reserve("GPU 0% · 0G/24G"), "GPU 100% · 88G/24G");
    assert_eq!(resources_reserve("GPU 9% · —/24G"), "GPU 100% · 88G/24G");
    assert_eq!(
        resources_reserve("GPU 85% · 128G/256G"),
        "GPU 100% · 888G/256G"
    );
    assert_eq!(resources_reserve("GPU 7%"), "GPU 100%");
    assert_eq!(resources_reserve("RAM 8G/64G"), "RAM 88G/64G");
}

#[test]
fn overflow_drops_in_fixed_priority_order_and_restores_with_hysteresis() {
    let mk = |id: &str, w: f32| StripItem {
        id: id.to_owned(),
        min_width: w,
        pinned: false,
    };
    let items = vec![
        mk("workspace-cwd", 64.0),
        mk("running-timer", 100.0),
        mk("context-usage", 200.0),
        mk("cache-hit-rate", 60.0),
        mk("prompt-cache", 120.0),
        mk("tokens-per-second", 80.0),
        mk("session-timer", 110.0),
        mk("plan-usage", 90.0),
        mk("system-resources", 130.0),
        mk("approval-mode", 60.0),
        mk("plugin:demo:status", 70.0),
    ];
    let gap = 9.0;
    // Unconstrained shows all.
    assert!(select_overflow_hidden(&items, None, gap, 24.0, &BTreeSet::new()).is_empty());
    // Zero available sheds every unpinned chip.
    assert_eq!(
        select_overflow_hidden(&items, Some(0.0), gap, 24.0, &BTreeSet::new()).len(),
        items.len()
    );

    // Gradually shrink and record the exact order chips drop.
    let mut dropped_order = Vec::new();
    let mut prev = BTreeSet::new();
    for w in (0..=1300).rev().step_by(5) {
        let next = select_overflow_hidden(&items, Some(w as f32), gap, 24.0, &prev);
        for id in next.difference(&prev) {
            dropped_order.push(id.clone());
        }
        prev = next;
    }
    assert_eq!(
        dropped_order,
        vec![
            "plugin:demo:status",
            "session-timer",
            "cache-hit-rate",
            "tokens-per-second",
            "system-resources",
            "prompt-cache",
            "plan-usage",
            "running-timer",
            "context-usage",
            "workspace-cwd",
            "approval-mode",
        ]
    );

    // Two-chip hysteresis check: exact fit is 100 + 9 + 60 = 169.
    let pair = vec![mk("approval-mode", 100.0), mk("cache-hit-rate", 60.0)];
    let shed = select_overflow_hidden(&pair, Some(168.0), gap, 24.0, &BTreeSet::new());
    assert!(shed.contains("cache-hit-rate"));
    // Widening by 10px (178 < 169 + 24 = 193) keeps it hidden — no flicker!
    let still_shed = select_overflow_hidden(&pair, Some(178.0), gap, 24.0, &shed);
    assert!(still_shed.contains("cache-hit-rate"));
    let restored = select_overflow_hidden(&pair, Some(193.0), gap, 24.0, &still_shed);
    assert!(restored.is_empty());

    // A pinned (lifted) chip is never shed even at zero width.
    let mut pinned = pair;
    pinned[1].pinned = true;
    let keep_pinned = select_overflow_hidden(&pinned, Some(0.0), gap, 24.0, &BTreeSet::new());
    assert!(!keep_pinned.contains("cache-hit-rate"));
    assert!(keep_pinned.contains("approval-mode"));
}

#[test]
fn status_chip_enables_tabular_nums() {
    let theme = Theme::dark();
    let mut chip = status_chip(&theme, theme.text_primary());
    let features = chip.style().text.font_features.clone().expect("tnum");
    assert_eq!(features, crate::status_chip::tabular_nums());
    let _ = chip.into_any_element();
}

#[gpui::test]
fn status_bar_simulated_one_hour_turn_records_left_edges(cx: &mut TestAppContext) {
    set_interface_scale(1.0);
    let mut state = ShellState::default();
    state.hidden_items.clear();
    state.rail_collapsed = true;
    state.status_bar = base_full_model();
    let (shared, handle, mut vcx) = open_bar(cx, 2000.0, state);

    let mut prev = left_edges(&mut vcx);
    let mut moves: Vec<(&'static str, &'static str, Option<f32>, Option<f32>)> = Vec::new();
    let mut step = |name: &'static str, mutate: Box<dyn FnOnce(&mut ShellState)>| {
        mutate(&mut shared.borrow_mut());
        handle
            .update(&mut vcx, |_, _, cx| cx.notify())
            .expect("upd");
        vcx.run_until_parked();
        let next = left_edges(&mut vcx);
        for (id, _) in TRACKED_SELECTORS {
            let a = prev.get(id).copied();
            let b = next.get(id).copied();
            let moved = match (a, b) {
                (Some(x), Some(y)) => (x - y).abs() > 0.5,
                (None, None) => false,
                _ => true,
            };
            if moved {
                moves.push((name, id, a, b));
            }
        }
        prev = next;
    };

    // 1. Turn start (justified: running-timer appears once, shifting workspace-cwd).
    step(
        "turn-start",
        Box::new(|s| s.status_bar.running_timer = Some("0:01".into())),
    );
    // 2. Every numeric transition within the hour should cause ZERO moves.
    type Step = (&'static str, Box<dyn FnOnce(&mut ShellState)>);
    let steady_steps: Vec<Step> = vec![
        (
            "run-9:59",
            Box::new(|s| s.status_bar.running_timer = Some("9:59".into())),
        ),
        (
            "run-10:00",
            Box::new(|s| s.status_bar.running_timer = Some("10:00".into())),
        ),
        (
            "run-59:59",
            Box::new(|s| s.status_bar.running_timer = Some("59:59".into())),
        ),
        (
            "ses-9:59",
            Box::new(|s| s.status_bar.session_timer = Some("9:59".into())),
        ),
        (
            "ses-10:00",
            Box::new(|s| s.status_bar.session_timer = Some("10:00".into())),
        ),
        (
            "ses-59:59",
            Box::new(|s| s.status_bar.session_timer = Some("59:59".into())),
        ),
        (
            "ctx-9.9k",
            Box::new(|s| {
                s.status_bar.context_used = Some(9_900);
                s.status_bar.context_estimated = false;
            }),
        ),
        (
            "ctx-10k",
            Box::new(|s| s.status_bar.context_used = Some(10_000)),
        ),
        (
            "ctx-99.9k",
            Box::new(|s| s.status_bar.context_used = Some(99_900)),
        ),
        (
            "ctx-100k",
            Box::new(|s| s.status_bar.context_used = Some(100_000)),
        ),
        (
            "ctx-100.1k",
            Box::new(|s| s.status_bar.context_used = Some(100_100)),
        ),
        (
            "ctx-347.8k",
            Box::new(|s| s.status_bar.context_used = Some(347_800)),
        ),
        (
            "ctx-999.9k",
            Box::new(|s| s.status_bar.context_used = Some(999_900)),
        ),
        (
            "ctx-1M",
            Box::new(|s| s.status_bar.context_used = Some(1_000_000)),
        ),
        (
            "hit-9",
            Box::new(|s| s.status_bar.cache_hit_pct = Some(9.0)),
        ),
        (
            "hit-10",
            Box::new(|s| s.status_bar.cache_hit_pct = Some(10.0)),
        ),
        (
            "hit-100",
            Box::new(|s| s.status_bar.cache_hit_pct = Some(100.0)),
        ),
        (
            "hit-99",
            Box::new(|s| s.status_bar.cache_hit_pct = Some(99.0)),
        ),
        (
            "pc-59m",
            Box::new(|s| s.status_bar.prompt_cache_label = Some("Cache live · 59m".into())),
        ),
        (
            "pc-10m",
            Box::new(|s| s.status_bar.prompt_cache_label = Some("Cache live · 10m".into())),
        ),
        (
            "pc-9m",
            Box::new(|s| s.status_bar.prompt_cache_label = Some("Cache live · 9m".into())),
        ),
        (
            "pc-1m",
            Box::new(|s| s.status_bar.prompt_cache_label = Some("Cache live · 1m".into())),
        ),
        (
            "pc-lt1m",
            Box::new(|s| s.status_bar.prompt_cache_label = Some("Cache live · <1m".into())),
        ),
        (
            "pc-cold",
            Box::new(|s| {
                s.status_bar.cache_live = false;
                s.status_bar.prompt_cache_label = Some("Cache cold".into());
            }),
        ),
        (
            "pc-warm",
            Box::new(|s| {
                s.status_bar.cache_live = true;
                s.status_bar.prompt_cache_label = Some("Cache live · 54m".into());
            }),
        ),
        (
            "tps-9",
            Box::new(|s| s.status_bar.tokens_per_sec = Some(9.0)),
        ),
        (
            "tps-10",
            Box::new(|s| s.status_bar.tokens_per_sec = Some(10.0)),
        ),
        (
            "tps-99",
            Box::new(|s| s.status_bar.tokens_per_sec = Some(99.0)),
        ),
        (
            "tps-102",
            Box::new(|s| s.status_bar.tokens_per_sec = Some(102.0)),
        ),
        (
            "tps-96",
            Box::new(|s| s.status_bar.tokens_per_sec = Some(96.0)),
        ),
        (
            "tps-999",
            Box::new(|s| s.status_bar.tokens_per_sec = Some(999.0)),
        ),
        (
            "plan-9",
            Box::new(|s| s.status_bar.plan_usage = Some("Today 9%".into())),
        ),
        (
            "plan-10",
            Box::new(|s| s.status_bar.plan_usage = Some("Today 10%".into())),
        ),
        (
            "plan-100",
            Box::new(|s| s.status_bar.plan_usage = Some("Today 100%".into())),
        ),
        (
            "gpu-9",
            Box::new(|s| s.status_bar.system_resources = Some("GPU 9% · 8G/24G".into())),
        ),
        (
            "gpu-10",
            Box::new(|s| s.status_bar.system_resources = Some("GPU 10% · 12G/24G".into())),
        ),
        (
            "gpu-100",
            Box::new(|s| s.status_bar.system_resources = Some("GPU 100% · 24G/24G".into())),
        ),
        (
            "gpu-dash",
            Box::new(|s| s.status_bar.system_resources = Some("GPU 0% · —/24G".into())),
        ),
    ];
    for (name, f) in steady_steps {
        step(name, f);
    }

    // 3. Genuine growth beyond the usual widest text: grows once, never shrinks mid-turn.
    step(
        "tps-1050",
        Box::new(|s| s.status_bar.tokens_per_sec = Some(1050.0)),
    );
    step(
        "tps-back-84",
        Box::new(|s| s.status_bar.tokens_per_sec = Some(84.0)),
    );
    step(
        "run-1:00:00",
        Box::new(|s| s.status_bar.running_timer = Some("1:00:00".into())),
    );
    step(
        "ses-1:00:00",
        Box::new(|s| s.status_bar.session_timer = Some("1:00:00".into())),
    );

    // 4. Turn end (justified: running-timer leaves once, and high-water resets).
    step(
        "turn-end",
        Box::new(|s| {
            s.status_bar.running_timer = None;
            s.status_bar_scope += 1;
        }),
    );

    let unexpected: Vec<_> = moves
        .iter()
        .filter(|(name, chip, _, _)| match *name {
            "turn-start" => !matches!(*chip, "workspace-cwd" | "running-timer"),
            "tps-1050" => !matches!(
                *chip,
                "workspace-cwd"
                    | "running-timer"
                    | "context-usage"
                    | "cache-hit-rate"
                    | "prompt-cache"
                    | "tokens-per-second"
            ),
            "run-1:00:00" => !matches!(*chip, "workspace-cwd" | "running-timer"),
            "ses-1:00:00" => !matches!(
                *chip,
                "workspace-cwd"
                    | "running-timer"
                    | "context-usage"
                    | "cache-hit-rate"
                    | "prompt-cache"
                    | "tokens-per-second"
                    | "session-timer"
            ),
            "turn-end" => !matches!(
                *chip,
                "workspace-cwd"
                    | "running-timer"
                    | "context-usage"
                    | "cache-hit-rate"
                    | "prompt-cache"
                    | "tokens-per-second"
            ),
            _ => true,
        })
        .copied()
        .collect();
    let total_steps_with_moves: BTreeSet<&str> = moves.iter().map(|(n, ..)| *n).collect();
    eprintln!(
        "ONE_HOUR_MOVES total={} steps={} unexpected={}",
        moves.len(),
        total_steps_with_moves.len(),
        unexpected.len()
    );
    for m in &moves {
        eprintln!("  MOVE step={} chip={} {:?} -> {:?}", m.0, m.1, m.2, m.3);
    }
    assert!(
        unexpected.is_empty(),
        "unexpected chip moves: {unexpected:?}"
    );

    // After turn-end scope bump, high-water from `1050 t/s` resets cleanly when returning to `84 t/s`.
    // Verify high-water held `1050 t/s` during `tps-back-84` (already checked as 0 unexpected moves).
}

#[gpui::test]
fn larger_text_size_stays_steady_and_narrow_window_sheds_cleanly(cx: &mut TestAppContext) {
    set_interface_scale(1.25);
    let mut state = ShellState::default();
    state.hidden_items.clear();
    state.rail_collapsed = true;
    state.status_bar = base_full_model();
    state.status_bar.running_timer = Some("9:59".into());
    let (shared, handle, mut vcx) = open_bar(cx, 2200.0, state);

    let before = left_edges(&mut vcx);
    shared.borrow_mut().status_bar.running_timer = Some("10:00".into());
    shared.borrow_mut().status_bar.context_used = Some(100_000);
    shared.borrow_mut().status_bar.cache_hit_pct = Some(100.0);
    shared.borrow_mut().status_bar.tokens_per_sec = Some(100.0);
    shared.borrow_mut().status_bar.system_resources = Some("GPU 100% · 24G/24G".into());
    handle
        .update(&mut vcx, |_, _, cx| cx.notify())
        .expect("upd");
    vcx.run_until_parked();
    let after = left_edges(&mut vcx);
    for (id, _) in TRACKED_SELECTORS {
        if let (Some(a), Some(b)) = (before.get(id), after.get(id)) {
            assert!((a - b).abs() <= 0.5, "chip {id} moved at 1.25x: {a} -> {b}");
        }
    }

    // Narrow window drops lower-priority diagnostics while keeping approval-mode and versions,
    // and changing digits does not cause any chip to flicker in or out.
    set_interface_scale(1.0);
    let mut narrow = ShellState::default();
    narrow.hidden_items.clear();
    narrow.rail_collapsed = true;
    narrow.status_bar = base_full_model();
    narrow.status_bar.running_timer = Some("9:59".into());
    let (n_shared, n_handle, mut n_vcx) = open_bar(cx, 760.0, narrow);
    let n_before = left_edges(&mut n_vcx);
    assert!(n_before.contains_key("approval-mode"));
    assert!(
        n_before.len() < TRACKED_SELECTORS.len(),
        "expected narrow window to shed chips, saw {:?}",
        n_before.keys().collect::<Vec<_>>()
    );
    assert!(
        !n_before.contains_key("session-timer"),
        "lowest-priority session-timer should shed first"
    );

    n_shared.borrow_mut().status_bar.running_timer = Some("10:00".into());
    n_shared.borrow_mut().status_bar.context_used = Some(100_000);
    n_handle
        .update(&mut n_vcx, |_, _, cx| cx.notify())
        .expect("upd");
    n_vcx.run_until_parked();
    let n_after = left_edges(&mut n_vcx);
    let keys_before: BTreeSet<_> = n_before.keys().copied().collect();
    let keys_after: BTreeSet<_> = n_after.keys().copied().collect();
    assert_eq!(
        keys_before, keys_after,
        "narrow chips flickered on digit change"
    );
}

#[gpui::test]
fn a_counted_cache_without_a_window_draws_a_plain_chip(cx: &mut TestAppContext) {
    let miss = Some(std::sync::Arc::default());
    let state = |label: Option<&str>| {
        let mut state = ShellState::default();
        state.status_bar.prompt_cache_label = label.map(str::to_owned);
        state.status_bar.cache_miss = miss.clone();
        state
    };
    let mut width = |state: ShellState| {
        let (_, _, mut vcx) = open_bar(cx, 1200.0, state);
        let chip = vcx.debug_bounds("portal-status-bar-prompt-cache");
        chip.map(|b| design(b.size.width))
    };
    let (plain, cold) = (width(state(None)), width(state(Some("Cache cold"))));
    let (plain, cold) = (plain.expect("plain"), cold.expect("cold"));
    // Less than the glyph and gap that only a known state has.
    assert!(plain > CHIP_PAD_X && plain + ICON_12 + CHIP_GAP < cold);
    let mut hidden = state(None);
    hidden.hidden_items.insert("prompt-cache".into());
    assert_eq!(width(hidden), None);
}
