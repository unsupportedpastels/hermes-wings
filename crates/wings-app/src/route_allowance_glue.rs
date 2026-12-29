//! `route_allowance` projection and live tab-switch dismissal helpers for
//! [`StatusBarModel`] and [`ShellState`], split out of `live_project_glue` to
//! keep sibling files comfortably below the 800-LOC gate.

use wings_protocol::core::status::StatusMetrics;
use wings_protocol::core::status::allowance::RouteAllowanceState;
use wings_shell::context_usage_panel::{
    allowance_clock_bucket_ms, can_display_context_usage_panel, has_context_usage_slot,
};
use wings_shell::model::{RouteAllowance, ShellState, StatusBarModel, TabItem};

#[path = "compact_glue.rs"]
pub(crate) mod compact_glue;
#[path = "profile_switch_glue.rs"]
pub(crate) mod profile_switch_glue;
#[path = "system_resources_poll.rs"]
pub(crate) mod system_resources_poll;
#[path = "version_status.rs"]
pub(crate) mod version_status;

/// Floors `now_ms` to the cadence bucket required by `allowance` (`60s` for
/// `Live` reset countdowns, `15s` for `Stale` readings, clamped to `>= as_of_ms`
/// so stale readings never format as future times), returning `None` when no
/// relative clock is rendered or `now_ms` is unset (`0`).
pub(crate) fn quantize_allowance_now_ms(
    allowance: Option<&RouteAllowance>,
    now_ms: u64,
) -> Option<u64> {
    if now_ms == 0 {
        return None;
    }
    let allowance = allowance?;
    let bucket = allowance_clock_bucket_ms(allowance)?;
    let floored = now_ms - (now_ms % bucket);
    let min_ms = match allowance.state {
        RouteAllowanceState::Stale { as_of_ms, .. } => as_of_ms,
        _ => 0,
    };
    Some(floored.max(min_ms))
}

/// Projects `route_allowance` and `context_estimated` onto `next`, and clears
/// `context_max`/`context_pct` when `m.context_max` is `None`.
///
/// Leaves `route_allowance_now_ms` as `None` whenever `panel_open` is `false`
/// so `StatusBarModel: PartialEq` never triggers workspace `cx.notify()` churn
/// on 1s/5s housekeeping polls while the popover is closed or hidden.
pub(crate) fn apply_route_allowance(
    next: &mut StatusBarModel,
    m: &StatusMetrics,
    panel_open: bool,
) {
    next.context_estimated =
        m.context_estimated || (m.context_used.is_none() && m.estimated_total.is_some());
    next.compressions = m.compressions;
    next.context_bar =
        (m.context_max.is_some() && !m.context_bar.is_empty()).then(|| m.context_bar.clone());
    if m.context_max.is_none() {
        next.context_max = None;
        next.context_pct = None;
    }
    next.route_allowance = m.route_allowance.clone();
    next.route_allowance_now_ms = if panel_open {
        quantize_allowance_now_ms(m.route_allowance.as_ref(), m.now_ms)
    } else {
        None
    };
}

/// Applies status-bar metadata & `m:ss` timers (`status.rs:338,419`, `519585b:statusbar.tsx:8-17`).
pub(crate) fn apply_live_status_bar(
    next: &mut StatusBarModel,
    client: &wings_protocol::core::Client,
    prev_branch: Option<&str>,
    server_version: Option<&str>,
    connected: bool,
) {
    let trim = |raw: Option<&str>| {
        raw.map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    let clean = |raw: Option<&str>| trim(raw).filter(|s| !s.eq_ignore_ascii_case("unknown"));
    if next.branch.is_none() && connected {
        next.branch = trim(prev_branch);
    }
    next.backend_version = clean(server_version)
        .or_else(|| clean(next.backend_version.as_deref()))
        .or_else(|| super::tab_server_version(client));
    let m = client.status_metrics();
    next.running_timer = trim(m.running_timer.as_deref());
    next.session_timer = trim(m.session_timer.as_deref());
    next.plan_usage = trim(m.plan_label.as_deref());
    let plan_meta = m
        .plan_used_bp
        .map(|bp| wings_shell::status_bar::PlanUsageMeta {
            used_bp: Some(bp),
            resets_at_ms: m.plan_resets_at_ms,
            now_ms: m.now_ms,
        });
    wings_shell::status_bar::sync_plan_usage_meta(next.plan_usage.as_deref(), plan_meta);
    next.system_resources =
        system_resources_poll::label_for_client(client, connected, next.system_resources.take());
    let behind = version_status::behind(client);
    next.backend_update_available = behind.is_some();
    next.backend_update_hint = behind.and_then(|n| (n > 0).then(|| format!("(+{n})")));
    crate::self_update::project(next);
    version_status::sync_version_updates(next, connected);
    compact_glue::sync_from_client(client, connected);
    profile_switch_glue::sync_snapshot(client, std::time::Instant::now());
    let keep_clock = next.route_allowance_now_ms.is_some();
    apply_route_allowance(next, &m, keep_clock);
    if next.route_allowance_now_ms.is_some() && !has_context_usage_slot(next) {
        next.route_allowance_now_ms = None;
    }
}

/// 1s while a live timer chip is visible (`519585b:statusbar.tsx:81`), else 5s.
pub(crate) fn status_tick_interval(shell: &ShellState) -> std::time::Duration {
    let b = &shell.status_bar;
    let vis = |id, v: &Option<String>| v.is_some() && !shell.hidden_items.contains(id);
    let fast = (shell.status_bar_open
        && (vis("running-timer", &b.running_timer) || vis("session-timer", &b.session_timer)))
        || profile_switch_glue::has_pending_transition();
    std::time::Duration::from_secs(if fast { 1 } else { 5 })
}

/// Projects `route_allowance` onto `shell.status_bar`, quantizing `now_ms` only
/// when `context_usage_panel` is open and visible, and clears the popover if
/// the `context-usage` slot disappears or becomes suppressed.
pub(crate) fn sync_shell_route_allowance(shell: &mut ShellState, m: &StatusMetrics) {
    apply_route_allowance(&mut shell.status_bar, m, false);
    if !can_display_context_usage_panel(shell) {
        shell.context_usage_panel = None;
        compact_glue::clear_confirming();
        return;
    }
    let open = shell.context_usage_panel.is_some();
    compact_glue::sync_from_metrics(&m.compact, open);
    if open {
        shell.status_bar.route_allowance_now_ms =
            quantize_allowance_now_ms(m.route_allowance.as_ref(), m.now_ms);
    }
}

/// Replaces `shell.tabs` during live projection, dismissing
/// `context_usage_panel` whenever the active tab changes or disappears.
pub(crate) fn replace_shell_tabs(shell: &mut ShellState, tabs: Vec<TabItem>) {
    let prev = shell.active_tab().map(|t| t.id.as_str());
    let next = tabs.iter().find(|t| t.active).map(|t| t.id.as_str());
    if prev != next {
        shell.context_usage_panel = None;
        compact_glue::clear_confirming();
    }
    shell.tabs = tabs;
    shell.prune_tab_context_menu();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::live_project::LiveState;
    use crate::live_project::{live_project_glue::apply_live_status_bar, project_client};
    use crate::{GatewayPortalUpstream, LoadedWorkspace, install_test_guards};
    use serde_json::{Value, json};
    use wings_protocol::api::{Command, Event};
    use wings_protocol::core::status::allowance::{
        AllowanceWindow, RouteAllowanceState, StaleReason,
    };
    use wings_protocol::core::{Client, Phase};
    use wings_shell::context_usage_panel::{ALLOWANCE_LIVE_BUCKET_MS, ALLOWANCE_STALE_BUCKET_MS};

    fn feed_models(
        client: &mut Client,
        rx: &mut tokio::sync::mpsc::UnboundedReceiver<Command>,
        payload: Value,
    ) {
        client.load_models_refresh(true);
        let id = std::iter::from_fn(|| rx.try_recv().ok())
            .find_map(|cmd| match cmd {
                Command::Rpc { id, method, .. } if method == "model.options" => Some(id),
                _ => None,
            })
            .expect("model.options rpc");
        client.event(Event::Result {
            id,
            result: Ok(payload),
        });
    }

    fn live_metrics(now_ms: u64, resets_at_ms: Option<u64>) -> StatusMetrics {
        StatusMetrics {
            now_ms,
            route_allowance: Some(RouteAllowance {
                provider: "Nous".to_owned(),
                state: RouteAllowanceState::Live {
                    windows: vec![AllowanceWindow {
                        id: "day".to_owned(),
                        title: None,
                        used_fraction: 0.25,
                        resets_at_ms,
                    }],
                },
            }),
            ..StatusMetrics::default()
        }
    }

    #[test]
    fn apply_route_allowance_suppresses_clock_when_closed_and_quantizes_when_open() {
        let m1 = live_metrics(1_750_000_012_345, Some(1_750_010_000_000));
        let m2 = live_metrics(1_750_000_017_890, Some(1_750_010_000_000));
        let m_next = live_metrics(1_750_000_060_100, Some(1_750_010_000_000));

        let (mut closed1, mut closed2) = (StatusBarModel::default(), StatusBarModel::default());
        apply_route_allowance(&mut closed1, &m1, false);
        apply_route_allowance(&mut closed2, &m2, false);
        assert_eq!(closed1.route_allowance_now_ms, None);
        assert_eq!(closed1, closed2);

        let (mut open1, mut open2, mut open_next): (StatusBarModel, _, _) = Default::default();
        apply_route_allowance(&mut open1, &m1, true);
        apply_route_allowance(&mut open2, &m2, true);
        apply_route_allowance(&mut open_next, &m_next, true);
        assert_eq!(open1.route_allowance_now_ms, open2.route_allowance_now_ms);
        assert_eq!(
            open1.route_allowance_now_ms,
            Some(m1.now_ms - (m1.now_ms % ALLOWANCE_LIVE_BUCKET_MS))
        );
        assert_ne!(
            open1.route_allowance_now_ms,
            open_next.route_allowance_now_ms
        );

        let no_reset = live_metrics(1_750_000_012_345, None);
        apply_route_allowance(&mut open1, &no_reset, true);
        assert_eq!(open1.route_allowance_now_ms, None);

        let stale = StatusMetrics {
            now_ms: 1_750_000_029_999,
            route_allowance: Some(RouteAllowance {
                provider: "Codex".to_owned(),
                state: RouteAllowanceState::Stale {
                    windows: vec![],
                    as_of_ms: 1_750_000_000_000,
                    expires_at_ms: 1_750_003_600_000,
                    retry_at_ms: None,
                    reason: StaleReason::Failed,
                },
            }),
            estimated_total: Some(4_200),
            ..StatusMetrics::default()
        };
        apply_route_allowance(&mut open1, &stale, true);
        assert_eq!(
            open1.route_allowance_now_ms,
            Some(stale.now_ms - (stale.now_ms % ALLOWANCE_STALE_BUCKET_MS))
        );
        assert!(open1.context_estimated);
    }

    #[test]
    fn sync_shell_and_replace_tabs_prevent_zombie_popover_and_live_poll_churn() {
        install_test_guards();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut client = Client::new(tx);
        client.phase = Phase::Online;
        client.tabs[0].chat.id = "s-ra".into();
        feed_models(
            &mut client,
            &mut rx,
            json!({"provider":"nous","providers":[{"slug":"nous","name":"Nous","plan_usage":{"kind":"usage_window","gauges":[{"label":"day","left_fraction":0.25,"resets_at_ms":9_999_999_999_000u64}]}}]}),
        );

        let mut bar = StatusBarModel::default();
        apply_live_status_bar(&mut bar, &client, None, None, true);
        assert_eq!(
            bar.route_allowance.as_ref().map(|a| a.provider.as_str()),
            Some("Nous")
        );
        assert_eq!(bar.route_allowance_now_ms, None);

        let mut live = LiveState::new(GatewayPortalUpstream::offline().shared_client());
        let (mut ws, mut shell) = (LoadedWorkspace::empty(None), ShellState::default());
        shell.hidden_items.remove("context-usage");
        project_client(&client, &mut live, &mut ws, &mut shell);
        assert_eq!(shell.status_bar.route_allowance_now_ms, None);

        shell.context_usage_panel = Some((1200.0, 868.0));
        project_client(&client, &mut live, &mut ws, &mut shell);
        assert!(shell.status_bar.route_allowance_now_ms.is_some());
        assert_eq!(
            shell
                .status_bar
                .route_allowance_now_ms
                .map(|t| t % ALLOWANCE_LIVE_BUCKET_MS),
            Some(0)
        );

        // Same active tab preserves popover; switching active tab clears it.
        let mut t1 = TabItem::new("t1", "One");
        t1.active = true;
        let mut t2 = TabItem::new("t2", "Two");
        replace_shell_tabs(&mut shell, vec![t1.clone(), t2.clone()]);
        shell.context_usage_panel = Some((1200.0, 868.0));
        replace_shell_tabs(&mut shell, vec![t1.clone(), t2.clone()]);
        assert!(shell.context_usage_panel.is_some());
        t1.active = false;
        t2.active = true;
        replace_shell_tabs(&mut shell, vec![t1, t2]);
        assert_eq!(shell.context_usage_panel, None);

        // Hidden item, notifications, or missing slot clears popover and clock.
        shell.context_usage_panel = Some((1200.0, 868.0));
        shell.notifications_open = true;
        sync_shell_route_allowance(
            &mut shell,
            &live_metrics(1_750_000_012_000, Some(9_999_999_999_000)),
        );
        assert_eq!(shell.context_usage_panel, None);
        assert_eq!(shell.status_bar.route_allowance_now_ms, None);

        shell.notifications_open = false;
        shell.context_usage_panel = Some((1200.0, 868.0));
        client.phase = Phase::Lost;
        project_client(&client, &mut live, &mut ws, &mut shell);
        assert_eq!(shell.status_bar.route_allowance, None);
        assert_eq!(shell.context_usage_panel, None);
    }

    #[test]
    fn route_allowance_stale_clamps_to_as_of_and_live_bar_preserves_clock() {
        use wings_protocol::core::status::allowance::stale_allowance_note;
        install_test_guards();
        let base = 1_750_000_000_000u64 - (1_750_000_000_000u64 % ALLOWANCE_STALE_BUCKET_MS);
        let as_of = base + 10_000;
        let stale = RouteAllowance {
            provider: "Codex".to_owned(),
            state: RouteAllowanceState::Stale {
                windows: vec![AllowanceWindow {
                    id: "day".to_owned(),
                    title: None,
                    used_fraction: 0.2,
                    resets_at_ms: Some(base + 10_000_000),
                }],
                as_of_ms: as_of,
                expires_at_ms: base + 3_600_000,
                retry_at_ms: None,
                reason: StaleReason::Failed,
            },
        };
        // Same 15s bucket after as_of_ms and backward clock skew both clamp to as_of_ms.
        for now in [base + 5_000, base + 10_000, base + 12_000, base + 14_999] {
            let q = quantize_allowance_now_ms(Some(&stale), now);
            assert_eq!(q, Some(as_of));
            let note = stale_allowance_note(as_of, None, StaleReason::Failed, q.unwrap_or(0));
            assert!(note.starts_with("Last read now, not live."), "{note}");
        }
        // Next bucket advances cleanly once the floored edge passes as_of_ms.
        assert_eq!(
            quantize_allowance_now_ms(Some(&stale), base + 16_000),
            Some(base + 15_000)
        );

        // `apply_live_status_bar` preserves the bucketed clock set by `project_client`
        // (matching `sync_from_client`) instead of clobbering `Some(bucket)` to `None`.
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut client = Client::new(tx);
        client.phase = Phase::Online;
        client.tabs[0].chat.id = "s-preserve".into();
        feed_models(
            &mut client,
            &mut rx,
            json!({"provider":"nous","providers":[{"slug":"nous","name":"Nous","plan_usage":{"kind":"usage_window","gauges":[{"label":"day","left_fraction":0.25,"resets_at_ms":9_999_999_999_000u64}]}}]}),
        );
        let mut live = LiveState::new(GatewayPortalUpstream::offline().shared_client());
        let (mut ws, mut shell) = (LoadedWorkspace::empty(None), ShellState::default());
        shell.hidden_items.remove("context-usage");
        project_client(&client, &mut live, &mut ws, &mut shell);
        shell.context_usage_panel = Some((1200.0, 868.0));
        let before_now = client.status_metrics().now_ms;
        let before_bucket = before_now - (before_now % ALLOWANCE_LIVE_BUCKET_MS);
        project_client(&client, &mut live, &mut ws, &mut shell);
        let projected = shell.status_bar.route_allowance_now_ms;
        apply_live_status_bar(&mut shell.status_bar, &client, None, None, true);
        let after_now = client.status_metrics().now_ms;
        let after_bucket = after_now - (after_now % ALLOWANCE_LIVE_BUCKET_MS);
        let (Some(proj), Some(got)) = (projected, shell.status_bar.route_allowance_now_ms) else {
            panic!("expected preserved bucketed clock");
        };
        assert!(before_bucket <= proj && proj <= got && got <= after_bucket);

        // Once the panel closes, `sync_shell_route_allowance` clears the clock to `None`,
        // and `apply_live_status_bar` keeps it `None`.
        shell.context_usage_panel = None;
        sync_shell_route_allowance(&mut shell, &client.status_metrics());
        assert_eq!(shell.status_bar.route_allowance_now_ms, None);
        apply_live_status_bar(&mut shell.status_bar, &client, None, None, true);
        assert_eq!(shell.status_bar.route_allowance_now_ms, None);

        // When `context-usage` vanishes (e.g. phase Lost), `apply_live_status_bar` clears it.
        shell.status_bar.route_allowance_now_ms = projected;
        client.phase = Phase::Lost;
        apply_live_status_bar(&mut shell.status_bar, &client, None, None, false);
        assert_eq!(shell.status_bar.route_allowance_now_ms, None);
    }

    #[gpui::test]
    fn route_allowance_refresh_rearms_and_disarms_on_collapse_and_close(
        cx: &mut gpui::TestAppContext,
    ) {
        install_test_guards();
        use gpui::{Context, IntoElement, Render, Window, div, px, size};
        use std::{cell::Cell, rc::Rc, time::Duration};
        use wings_shell::{frame::ShellFrame, model::action_handler};

        struct Host {
            shell: ShellState,
            renders: Rc<Cell<usize>>,
        }
        impl Render for Host {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                self.renders.set(self.renders.get() + 1);
                let h = action_handler(|_, _, _| {});
                ShellFrame::new().build(&self.shell, div(), &wings_ui::Theme::dark(), &h)
            }
        }

        let renders = Rc::new(Cell::new(0));
        let mut shell = ShellState::default();
        shell.hidden_items.remove("context-usage");
        shell.context_usage_panel = Some((190.0, 260.0));
        shell.status_bar.route_allowance = Some(RouteAllowance {
            provider: "Nous".to_owned(),
            state: RouteAllowanceState::Live {
                windows: vec![AllowanceWindow {
                    id: "day".to_owned(),
                    title: None,
                    used_fraction: 0.2,
                    resets_at_ms: Some(u64::MAX / 2),
                }],
            },
        });
        let win = cx.open_window(size(px(200.0), px(300.0)), |_, _| Host {
            shell,
            renders: Rc::clone(&renders),
        });
        let mut vx = gpui::VisualTestContext::from_window(win.into(), cx);
        let draw = |vx: &mut gpui::VisualTestContext| {
            vx.update(|w, a| {
                w.refresh();
                w.draw(a).clear(a);
            });
            vx.run_until_parked();
        };
        draw(&mut vx);
        assert!(renders.get() >= 1);
        // Narrow viewport (`200 - 16 = 184 < 224`) shrinks past `menu_surface`'s `min_w(224)`.
        let Some(bounds) = vx.debug_bounds("portal-context-usage-panel") else {
            panic!("missing portal-context-usage-panel debug bounds");
        };
        assert!(f32::from(bounds.size.width) <= 184.0, "{bounds:?}");

        // First timer fires; because real `SystemTime::now()` stays in the same 60s bucket,
        // the second advance proves `ALLOWANCE_REFRESH` cleared on completion and re-armed.
        let before1 = renders.get();
        vx.background_executor
            .advance_clock(Duration::from_secs(61));
        vx.run_until_parked();
        assert!(renders.get() > before1);

        let before2 = renders.get();
        vx.background_executor
            .advance_clock(Duration::from_secs(61));
        vx.run_until_parked();
        assert!(renders.get() > before2);

        // Collapsing the status bar skips `render_status_bar_for_state` and disarms via mount drop.
        let _ = win.update(&mut vx, |host, _, cx| {
            host.shell.status_bar_open = false;
            cx.notify();
        });
        draw(&mut vx);
        let collapsed = renders.get();
        vx.background_executor
            .advance_clock(Duration::from_secs(180));
        vx.run_until_parked();
        assert_eq!(renders.get(), collapsed);

        // Reopen, re-arm, then close the panel directly and confirm disarm.
        let _ = win.update(&mut vx, |host, _, cx| {
            host.shell.status_bar_open = true;
            cx.notify();
        });
        draw(&mut vx);
        let reopened = renders.get();
        vx.background_executor
            .advance_clock(Duration::from_secs(61));
        vx.run_until_parked();
        assert!(renders.get() > reopened);

        let _ = win.update(&mut vx, |host, _, cx| {
            host.shell.context_usage_panel = None;
            cx.notify();
        });
        draw(&mut vx);
        let panel_closed = renders.get();
        vx.background_executor
            .advance_clock(Duration::from_secs(180));
        vx.run_until_parked();
        assert_eq!(renders.get(), panel_closed);

        // Reopen, re-arm, then remove the window and confirm no pending refresh fires.
        let _ = win.update(&mut vx, |host, _, cx| {
            host.shell.context_usage_panel = Some((190.0, 260.0));
            cx.notify();
        });
        draw(&mut vx);
        let closed = renders.get();
        vx.update(|w, _| w.remove_window());
        vx.run_until_parked();
        vx.background_executor
            .advance_clock(Duration::from_secs(180));
        vx.run_until_parked();
        assert_eq!(renders.get(), closed);
    }

    #[test]
    fn apply_route_allowance_clears_window_and_pct_when_metrics_max_missing() {
        let mut bar = StatusBarModel {
            context_used: Some(3_200),
            context_max: Some(200_000),
            context_pct: Some(2.0),
            ..StatusBarModel::default()
        };
        let unknown = StatusMetrics {
            context_used: Some(3_200),
            context_estimated: true,
            estimated_total: Some(3_200),
            ..StatusMetrics::default()
        };
        apply_route_allowance(&mut bar, &unknown, false);
        assert_eq!(
            (bar.context_used, bar.context_max, bar.context_pct),
            (Some(3_200), None, None)
        );
        assert!(bar.context_estimated);

        let mut known_bar = StatusBarModel {
            context_used: Some(10_000),
            context_max: Some(200_000),
            context_pct: Some(5.0),
            ..StatusBarModel::default()
        };
        let known = StatusMetrics {
            context_used: Some(10_000),
            context_max: Some(200_000),
            context_percent: Some(5),
            ..StatusMetrics::default()
        };
        apply_route_allowance(&mut known_bar, &known, false);
        let k = &known_bar;
        let got = (k.context_used, k.context_max, k.context_pct);
        assert_eq!(got, (Some(10_000), Some(200_000), Some(5.0)));
        assert!(!known_bar.context_estimated);
    }

    #[test]
    fn route_allowance_forwards_compressions_context_bar_and_clears_offline_resources() {
        let mut bar = StatusBarModel {
            system_resources: Some("GPU 10% · 4G/24G".into()),
            client_version: Some("0.1.0".into()),
            backend_version: Some("1.0.4".into()),
            client_update_available: true,
            backend_update_available: true,
            ..StatusBarModel::default()
        };
        let with_bar = StatusMetrics {
            context_used: Some(440_000),
            context_max: Some(1_000_000),
            context_bar: "[████░░░░░░] 44%".into(),
            compressions: Some(2),
            ..StatusMetrics::default()
        };
        apply_route_allowance(&mut bar, &with_bar, false);
        assert_eq!(bar.compressions, Some(2));
        assert_eq!(bar.context_bar.as_deref(), Some("[████░░░░░░] 44%"));

        let no_max = StatusMetrics {
            context_used: Some(3_000),
            context_bar: "stale".into(),
            compressions: Some(0),
            ..StatusMetrics::default()
        };
        apply_route_allowance(&mut bar, &no_max, false);
        assert_eq!(bar.compressions, Some(0));
        assert_eq!(bar.context_bar, None);

        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let client = Client::new(tx);
        apply_live_status_bar(&mut bar, &client, None, None, false);
        assert_eq!(bar.system_resources, None);
        assert_eq!(bar.client_update_hint.as_deref(), Some("(update)"));
        assert!(!bar.backend_update_available && bar.backend_update_hint.is_none());
    }
}
