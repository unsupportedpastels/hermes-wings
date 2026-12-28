use super::*;
use crate::model::noop_action_handler;
use crate::status_bar::{
    STATUS_BAR_CMD_CLOSE, apply_status_bar_command, render_status_bar_for_state,
};
use wings_protocol::core::status::allowance::{AllowanceWindow, StaleReason};

fn win(id: &str, used_fraction: f64, resets_at_ms: Option<u64>) -> AllowanceWindow {
    AllowanceWindow {
        id: id.into(),
        title: None,
        used_fraction,
        resets_at_ms,
    }
}
fn ra(provider: &str, state: RouteAllowanceState) -> RouteAllowance {
    RouteAllowance {
        provider: provider.into(),
        state,
    }
}

#[test]
fn plan_allowance_projects_live_stale_unavailable_and_expiry() {
    use RouteAllowanceState as S;
    let now = 1_750_000_000_000u64;
    let mut exp = win("expired", 0.9, Some(now));
    exp.title = Some("Expired".into());
    let live = ra(
        "Nous",
        S::Live {
            windows: vec![
                win("day", 0.12, Some(now + 3 * 3_600_000 + 60_000)),
                win("week", 0.004, Some(now + 2 * 86_400_000)),
                exp,
                win("top_tier", 0.5, None),
            ],
        },
    );
    let view = project_plan_allowance(&live, now).expect("live allowance");
    let fresh = "Every chat on this plan shares it. A new chat frees context, not allowance.";
    assert_eq!(
        (view.title, view.provider.as_str(), view.fresh_chat),
        ("Plan allowance", "Nous", fresh)
    );
    let PlanAllowanceBody::Live { rows } = view.body else {
        panic!("expected live body")
    };
    let got: Vec<_> = rows
        .iter()
        .map(|r| {
            (
                r.label.as_str(),
                r.used_label.as_str(),
                r.resets_label.as_deref(),
            )
        })
        .collect();
    let want = vec![
        ("Today", "12% used", Some("resets in 3h")),
        ("Week", "<1% used", Some("resets in 2d")),
        ("Large models (monthly)", "50% used", None),
    ];
    assert_eq!(got, want);
    assert_eq!(
        allowance_window_label("month", Some("X")),
        strings::MODEL_PICKER_MONTH
    );
    assert_eq!(allowance_window_label("custom", Some("Session")), "Session");
    assert_eq!(allowance_window_label("custom", Some("")), "custom");
    assert_eq!(
        project_plan_allowance(
            &ra(
                "Nous",
                S::Live {
                    windows: vec![win("day", 1.0, Some(now))]
                }
            ),
            now
        ),
        None
    );

    let stale = ra(
        "Codex",
        S::Stale {
            windows: vec![win("Session", 0.2, Some(now + 3 * 3_600_000))],
            as_of_ms: now - 5 * 60_000,
            expires_at_ms: now + 3_600_000,
            retry_at_ms: Some(now + 9 * 60_000),
            reason: StaleReason::Throttled,
        },
    );
    let PlanAllowanceBody::Stale { rows, note } =
        project_plan_allowance(&stale, now).expect("stale").body
    else {
        panic!("expected stale body");
    };
    let want_note =
        "Last read 5 min. ago, not live. Usage reads are rate limited (next try in 9 min.)";
    assert_eq!(
        (rows[0].used_label.as_str(), note.as_str()),
        ("20% used", want_note)
    );
    assert_eq!(project_plan_allowance(&stale, now + 3_600_000), None);
    assert_eq!(
        project_plan_allowance(&ra("Anthropic", S::Unavailable), now)
            .expect("ua")
            .body,
        PlanAllowanceBody::Unavailable
    );
    assert_eq!(
        format_i18n("shell.statusbar.compressions", &[("{count}", "2")]),
        None
    );
}

#[test]
fn context_usage_header_and_absent_allowance_fallback() {
    let mk = |u, m, p, est| StatusBarModel {
        context_used: u,
        context_max: m,
        context_pct: p,
        context_estimated: est,
        ..StatusBarModel::default()
    };
    let empty = mk(None, None, None, false);
    let he = project_context_usage_header(&empty);
    assert_eq!(he.title, "Context Usage");
    assert!(he.token_summary.is_none() && he.percent_full.is_none());
    assert_eq!(he.empty_label, Some("No context data yet"));

    let measured = mk(Some(128_200), Some(272_000), Some(47.0), false);
    let hm = project_context_usage_header(&measured);
    assert_eq!(hm.token_summary.as_deref(), Some("128.2k / 272k Tokens"));
    assert_eq!(
        (hm.percent_full.as_deref(), hm.empty_label),
        (Some("47% Full"), None)
    );

    let est = project_context_usage_header(&mk(Some(128_200), Some(272_000), Some(47.0), true));
    assert_eq!(est.token_summary.as_deref(), Some("~128.2k / 272k Tokens"));
    assert_eq!(est.percent_full.as_deref(), Some("~47% Full"));
    let z = project_context_usage_header(&mk(Some(100), Some(0), None, false));
    assert_eq!(z.token_summary.as_deref(), Some("100 tok"));
    assert_eq!((z.percent_full, z.empty_label), (None, None));
    let zz = project_context_usage_header(&mk(Some(0), Some(0), None, false));
    assert_eq!(zz.token_summary, None);
    assert_eq!(zz.percent_full, None);
    assert_eq!(zz.empty_label, Some("No context data yet"));

    let mut with_ua = measured.clone();
    with_ua.route_allowance = Some(ra("Nous", RouteAllowanceState::Unavailable));
    for theme in [Theme::dark(), Theme::light()] {
        for model in [&empty, &measured, &with_ua] {
            let mut s = build_context_usage_panel_surface(model, &theme);
            let st = s.style();
            assert_eq!(st.min_size.width, Some(px(0.0).into()));
            assert_eq!(st.size.width, Some(px(288.0).into()));
            assert_eq!(st.max_size.width, Some(px(288.0).into()));
            assert_eq!(st.padding.left, Some(px(0.0).into()));
            assert_eq!(st.text.font_size, Some(px(12.0).into()));
            assert_eq!(st.background, Some(theme.floating().into()));
            assert_eq!(st.border_widths.top.is_some(), theme.is_dark());
            drop(s.into_any_element());
        }
    }
}

#[test]
fn context_usage_panel_render_commands_and_displayable_allowance() {
    use RouteAllowanceState as S;
    let mut st = ShellState::default();
    (st.status_bar.context_used, st.status_bar.context_max) = (Some(42_000), Some(200_000));
    let (th, h) = (Theme::dark(), noop_action_handler());
    st.context_usage_panel = Some((1200.0, 868.0));
    assert!(render_context_usage_panel(&st, &th, &h).is_empty());
    st.hidden_items.remove("context-usage");
    assert_eq!(render_context_usage_panel(&st, &th, &h).len(), 2);
    drop(render_status_bar_for_state(&st, &th, &h).into_any_element());
    st.context_usage_panel = Some((f32::NAN, 868.0));
    assert!(render_context_usage_panel(&st, &th, &h).is_empty());

    let cmds = [
        "statusbar:open:900:880",
        STATUS_BAR_CMD_CLOSE,
        "statusbar:hide-bar",
        "statusbar:toggle:context-usage",
    ];
    for cmd in cmds {
        let mut s = st.clone();
        s.context_usage_panel = Some((900.0, 868.0));
        assert!(apply_status_bar_command(&mut s, cmd) && s.context_usage_panel.is_none());
    }
    let cl = |p| clamp_context_panel_anchor(p, (1440.0, 900.0));
    assert_eq!(cl((1200.0, 868.0)), (1200.0, 852.0));
    assert_eq!(cl((f32::MAX, f32::MAX)), (1432.0, 852.0));
    assert_eq!(cl((20.0, 868.0)), (296.0, 852.0));
    assert_eq!(cl((f32::NAN, f32::INFINITY)), (1432.0, 852.0));

    let mut narrow = build_panel_sized(&st.status_bar, 0, 220.0, 180.0, &th);
    assert_eq!(narrow.style().min_size.width, Some(px(0.0).into()));
    assert_eq!(narrow.style().max_size.width, Some(px(220.0).into()));
    drop(narrow.into_any_element());

    let mut m = st.status_bar.clone();
    m.route_allowance = Some(ra("Nous", S::Live { windows: vec![] }));
    assert!(!has_displayable_allowance(&m));
    let ws = vec![win("day", 0.5, Some(100))];
    m.route_allowance = Some(ra("Nous", S::Live { windows: ws }));
    m.route_allowance_now_ms = Some(100);
    assert!(!has_displayable_allowance(&m));
    m.route_allowance_now_ms = Some(50);
    assert!(has_displayable_allowance(&m));

    let mut only_ra = ShellState::default();
    only_ra.hidden_items.remove("context-usage");
    only_ra.status_bar.route_allowance = Some(ra("Nous", S::Unavailable));
    only_ra.context_usage_panel = Some((1200.0, 868.0));
    assert_eq!(render_context_usage_panel(&only_ra, &th, &h).len(), 2);
    drop(
        build_context_usage_chip(
            ContextChipData {
                label: "—".into(),
                bar: None,
                compressions: None,
                min_w: None,
            },
            th.text_primary(),
            &th,
            &h,
        )
        .into_any_element(),
    );
    drop(
        build_context_usage_chip(
            ContextChipData {
                label: "462.5k/1M".into(),
                bar: Some("[████░░░░░░] 44%".into()),
                compressions: Some(2),
                min_w: None,
            },
            th.text_primary(),
            &th,
            &h,
        )
        .into_any_element(),
    );
}

#[test]
fn refresh_slot_guards_generation_edge_and_early_wake_rearm() {
    let mut slot: RefreshSlot<u32, &'static str> = RefreshSlot::new();
    let g1 = slot.next_gen();
    assert_eq!(slot.replace(1, g1, 60_000, "t1"), None);
    assert!(slot.is_active(1, g1, 60_000));
    assert!(!slot.is_active(2, g1, 60_000));
    assert!(!slot.is_active(1, g1 + 1, 60_000));
    assert!(!slot.is_active(1, g1, 120_000));

    // Completion removes the matching entry so an early wake on the same edge can re-arm.
    assert_eq!(slot.take_matching(1, g1 + 1, 60_000), None);
    assert_eq!(slot.take_matching(1, g1, 120_000), None);
    assert_eq!(slot.take_matching(2, g1, 60_000), None);
    assert_eq!(slot.take_matching(1, g1, 60_000), Some("t1"));
    assert!(!slot.is_active(1, g1, 60_000));

    let g2 = slot.next_gen();
    assert!(g2 > g1);
    assert_eq!(slot.replace(1, g2, 60_000, "t2"), None);
    // A late completion/drop from g1 must never disarm g2 on the same (handle, edge).
    assert_eq!(slot.take_matching(1, g1, 60_000), None);
    assert!(slot.is_active(1, g2, 60_000));

    let g3 = slot.next_gen();
    assert_eq!(slot.replace(1, g3, 120_000, "t3"), Some("t2"));
    assert_eq!(slot.clear(), Some("t3"));
    assert!(!slot.is_active(1, g3, 120_000));
}

#[test]
fn allowance_refresh_tick_skips_explicit_static_and_expired_entries() {
    use RouteAllowanceState as S;
    let mut m = StatusBarModel::default();
    assert!(!has_context_usage_slot(&m));
    assert_eq!(allowance_refresh_tick(&m, 65_000), None);

    m.route_allowance = Some(ra(
        "Nous",
        S::Live {
            windows: vec![win("day", 0.4, Some(200_000))],
        },
    ));
    assert!(has_context_usage_slot(&m));
    assert_eq!(allowance_refresh_tick(&m, 65_000), Some((120_000, 55_000)));
    // Expired live window produces no tick even when context_used keeps the panel open.
    m.context_used = Some(100);
    m.context_max = Some(1_000);
    assert_eq!(allowance_refresh_tick(&m, 200_000), None);

    // Explicit bucketed clock suppresses the fallback timer.
    m.route_allowance_now_ms = Some(60_000);
    assert_eq!(allowance_refresh_tick(&m, 65_000), None);

    // Static (no resets_at_ms) and Unavailable never tick.
    m.route_allowance_now_ms = None;
    m.route_allowance = Some(ra(
        "Nous",
        S::Live {
            windows: vec![win("top_tier", 0.5, None)],
        },
    ));
    assert_eq!(allowance_refresh_tick(&m, 65_000), None);
    m.route_allowance = Some(ra("Nous", S::Unavailable));
    assert_eq!(allowance_refresh_tick(&m, 65_000), None);
    // Mixed expired timed window + static window stays visible via static row without ticking.
    m.route_allowance = Some(ra(
        "Nous",
        S::Live {
            windows: vec![win("day", 0.4, Some(200_000)), win("top_tier", 0.5, None)],
        },
    ));
    assert_eq!(allowance_refresh_tick(&m, 65_000), Some((120_000, 55_000)));
    assert_eq!(allowance_refresh_tick(&m, 200_000), None);

    // Stale ticks on 15s cadence until expires_at_ms.
    m.route_allowance = Some(ra(
        "Codex",
        S::Stale {
            windows: vec![win("day", 0.2, Some(200_000))],
            as_of_ms: 10_000,
            expires_at_ms: 90_000,
            retry_at_ms: None,
            reason: StaleReason::Failed,
        },
    ));
    assert_eq!(allowance_refresh_tick(&m, 20_000), Some((30_000, 10_000)));
    assert_eq!(allowance_refresh_tick(&m, 90_000), None);
}

#[test]
fn popover_backdrops_sit_strictly_below_popover_layer() {
    const {
        assert!(z_order::POPOVER_BACKDROP == 54);
        assert!(z_order::POPOVER == 55);
        assert!(z_order::POPOVER_BACKDROP < z_order::POPOVER);
    }
    let compact = |s: &str| s.split_whitespace().collect::<String>();
    let cup = include_str!("context_usage_panel.rs");
    let cases: [(&str, &str, &str, &str, &[&str]); 4] = [
        (
            "context_usage_panel.rs",
            cup,
            "fn viewport_dismiss_backdrop(",
            "\npub(crate) fn build_context_usage_chip(",
            &["z_order::deferred_layer(layer,z_order::POPOVER_BACKDROP)"],
        ),
        (
            "context_usage_panel.rs",
            cup,
            "pub fn render_context_usage_panel(",
            "\n#[cfg(test)]",
            &["z_order::deferred_layer(panel,z_order::POPOVER+1)"],
        ),
        (
            "status_bar_menu.rs",
            include_str!("status_bar_menu.rs"),
            "fn render_menu_layers(",
            "\n/// Renders the transparent dismiss backdrop",
            &[
                "transparent_dismiss_backdrop(z_order::POPOVER_BACKDROP,",
                "deferred_anchored_menu(",
                "surface,z_order::POPOVER+1",
            ],
        ),
        (
            "tab_bar.rs",
            include_str!("tab_bar.rs"),
            "pub(crate) fn render_tab_menu(",
            "\nfn render_tab_bar_divider(",
            &[
                "transparent_dismiss_backdrop(z_order::POPOVER_BACKDROP,",
                "z_order::deferred_layer(AnchoredTabMenu{",
                "},z_order::POPOVER+1",
            ],
        ),
    ];
    for (file, src, start, end, needles) in cases {
        let body = src
            .split_once(start)
            .and_then(|(_, rest)| rest.split_once(end))
            .map(|(b, _)| compact(b));
        for needle in needles {
            assert!(
                body.as_deref().is_some_and(|b| b.contains(needle)),
                "{file} missing `{needle}`"
            );
        }
    }
}

#[test]
fn context_usage_header_shows_agentless_estimate_and_hides_pct_without_window() {
    let mk = |u, m, p, est| StatusBarModel {
        context_used: u,
        context_max: m,
        context_pct: p,
        context_estimated: est,
        ..StatusBarModel::default()
    };
    let est = project_context_usage_header(&mk(Some(3_200), None, None, true));
    assert_eq!(est.token_summary.as_deref(), Some("~3.2k tok"));
    assert_eq!((est.percent_full, est.empty_label), (None, None));

    let est_with_pct = project_context_usage_header(&mk(Some(3_200), None, Some(16.0), true));
    assert_eq!(est_with_pct.token_summary.as_deref(), Some("~3.2k tok"));
    assert_eq!(
        (est_with_pct.percent_full, est_with_pct.empty_label),
        (None, None)
    );

    let zero_max = project_context_usage_header(&mk(Some(3_200), Some(0), Some(50.0), true));
    assert_eq!(zero_max.token_summary.as_deref(), Some("~3.2k tok"));
    assert_eq!((zero_max.percent_full, zero_max.empty_label), (None, None));

    let no_used = project_context_usage_header(&mk(None, Some(200_000), Some(50.0), false));
    assert_eq!(no_used.token_summary, None);
    assert_eq!(no_used.percent_full, None);
    assert_eq!(no_used.empty_label, Some("No context data yet"));
}
