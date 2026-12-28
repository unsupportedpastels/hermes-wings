use std::collections::BTreeSet;

use gpui::{CursorStyle, px};

use super::*;
use crate::model::{ShellState, noop_action_handler};
use crate::status_bar::{
    STATUS_CHIP_HEIGHT, apply_status_bar_command, default_hidden_status_items,
    render_status_bar_with_hidden, status_bar_toggle_command, visible_status_item_ids,
};

fn full_readouts_model() -> StatusBarModel {
    StatusBarModel {
        cwd: Some("~/projects/wings".to_owned()),
        running_timer: Some("0:12".to_owned()),
        context_used: Some(10_000),
        context_max: Some(100_000),
        cache_live: true,
        tokens_per_sec: Some(50.0),
        session_timer: Some("4:18".to_owned()),
        plan_usage: Some("Today 42%".to_owned()),
        system_resources: Some("GPU 34% · 18G/32G".to_owned()),
        mode_label: Some("Manual".to_owned()),
        ..StatusBarModel::default()
    }
}

#[test]
fn optional_readouts_order_visibility_and_blank_filtering() {
    let model = full_readouts_model();
    let ids: Vec<&str> = all_chat_status_slots(&model)
        .into_iter()
        .map(StatusItemSlot::id)
        .collect();
    assert_eq!(
        ids,
        vec![
            "workspace-cwd",
            "running-timer",
            "context-usage",
            "prompt-cache",
            "tokens-per-second",
            "session-timer",
            "plan-usage",
            "system-resources",
            "approval-mode",
        ]
    );

    let default_hidden = default_hidden_status_items();
    assert_eq!(
        visible_status_item_ids(&model, &default_hidden),
        vec![
            "workspace-cwd",
            "prompt-cache",
            "plan-usage",
            "approval-mode"
        ]
    );

    let mut state = ShellState {
        status_bar: model.clone(),
        ..ShellState::default()
    };
    for id in [
        "running-timer",
        "session-timer",
        "system-resources",
        "plan-usage",
    ] {
        assert!(apply_status_bar_command(
            &mut state,
            &status_bar_toggle_command(id)
        ));
    }
    assert_eq!(
        visible_status_item_ids(&state.status_bar, &state.hidden_items),
        vec![
            "workspace-cwd",
            "running-timer",
            "prompt-cache",
            "session-timer",
            "system-resources",
            "approval-mode",
        ]
    );

    let blank = StatusBarModel {
        running_timer: Some("   ".to_owned()),
        session_timer: Some(String::new()),
        plan_usage: Some("\t".to_owned()),
        system_resources: None,
        ..StatusBarModel::default()
    };
    assert!(all_chat_status_slots(&blank).is_empty());
    assert!(visible_status_item_ids(&blank, &BTreeSet::new()).is_empty());

    assert_eq!(timer_detail("Running", "0:12"), Some("0:12"));
    assert_eq!(timer_detail("Running", "Running 0:12"), Some("0:12"));
    assert_eq!(timer_detail("Running", "Running"), None);
    assert_eq!(timer_detail("Focused for", "   "), None);
    assert_eq!(
        status_slot_action(StatusItemSlot::PlanUsage),
        Some(ShellAction::OpenSettingsRoute("/settings?tab=billing"))
    );
    assert_eq!(status_slot_action(StatusItemSlot::RunningTimer), None);
    assert_eq!(status_slot_action(StatusItemSlot::SessionTimer), None);
    assert_eq!(status_slot_action(StatusItemSlot::SystemResources), None);
}

#[test]
fn branch_never_renders_status_bar_slot_or_no_branch_pill() {
    let handler = noop_action_handler();
    for branch in [None, Some(""), Some("   "), Some("No branch"), Some("main")] {
        let model = StatusBarModel {
            branch: branch.map(str::to_owned),
            ..StatusBarModel::default()
        };
        assert!(all_chat_status_slots(&model).is_empty());
        assert!(visible_status_item_ids(&model, &BTreeSet::new()).is_empty());
        for theme in [Theme::dark(), Theme::light()] {
            let _ = render_status_bar_with_hidden(
                &model,
                &BTreeSet::new(),
                (&[], None),
                &theme,
                &handler,
            )
            .into_any_element();
        }
    }
}

#[test]
fn optional_readout_chips_render_with_expected_height_and_cursor() {
    let handler = noop_action_handler();
    let model = full_readouts_model();
    for theme in [Theme::dark(), Theme::light()] {
        let fg = theme.text_primary();
        let mut running = build_running_timer_chip("0:12", fg, &theme);
        let mut session = build_session_timer_chip("4:18", fg, &theme);
        let mut plan = build_plan_usage_chip("Today 42%", fg, &theme, &handler);
        let mut resources = build_system_resources_chip("GPU 34% · 18G/32G", fg, &theme);
        assert_eq!(plan.style().mouse_cursor, Some(CursorStyle::PointingHand));
        for chip in [&mut running, &mut session, &mut plan, &mut resources] {
            assert_eq!(
                chip.style().size.height,
                Some(px(STATUS_CHIP_HEIGHT).into())
            );
        }
        let _ = running.into_any_element();
        let _ = session.into_any_element();
        let _ = plan.into_any_element();
        let _ = resources.into_any_element();
        let _ =
            render_status_bar_with_hidden(&model, &BTreeSet::new(), (&[], None), &theme, &handler)
                .into_any_element();
    }
}

#[test]
fn cache_slots_are_independent_and_tps_version_format_match_desktop() {
    assert_eq!(format_tokens_per_second(42.0).as_deref(), Some("42 t/s"));
    assert_eq!(format_tokens_per_second(42.4).as_deref(), Some("42 t/s"));
    assert_eq!(format_tokens_per_second(64.5).as_deref(), Some("65 t/s"));
    assert_eq!(format_tokens_per_second(63.5).as_deref(), Some("64 t/s"));
    assert_eq!(format_tokens_per_second(0.4).as_deref(), Some("0 t/s"));
    for invalid in [0.0, -0.0, -1.5, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(format_tokens_per_second(invalid), None);
    }

    assert_eq!(strings::SHELL_STATUSBAR_PROMPT_CACHE_LIVE, "Cache live");
    assert_eq!(format_cache_hit_rate(49.0).as_deref(), Some("49%"));
    assert_eq!(format_cache_hit_rate(49.5).as_deref(), Some("50%"));
    assert_eq!(format_cache_hit_rate(0.0).as_deref(), Some("0%"));
    assert_eq!(format_cache_hit_rate(-0.0).as_deref(), Some("0%"));
    assert_eq!(format_cache_hit_rate(-0.2).as_deref(), Some("0%"));
    assert_eq!(format_cache_hit_rate(-12.0).as_deref(), Some("0%"));
    assert_eq!(format_cache_hit_rate(f32::MIN).as_deref(), Some("0%"));
    assert_eq!(format_cache_hit_rate(100.0).as_deref(), Some("100%"));
    assert_eq!(format_cache_hit_rate(100.4).as_deref(), Some("100%"));
    assert_eq!(format_cache_hit_rate(150.0).as_deref(), Some("100%"));
    assert_eq!(format_cache_hit_rate(f32::MAX).as_deref(), Some("100%"));
    for invalid in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(format_cache_hit_rate(invalid), None);
    }

    assert_eq!(short_version("0.1.0"), "0.1.0");
    assert_eq!(short_version("v1.0.4"), "1.0.4");
    assert_eq!(short_version("0.21.5+1913.gabc1234"), "0.21.5+1913");
    assert_eq!(short_version("v0.21.5+1913.gDEADbeef.dirty"), "0.21.5+1913");
    assert_eq!(short_version("0.21.5.dirty"), "0.21.5.dirty");
    assert_eq!(short_version("0.21.5+1913.g"), "0.21.5+1913.g");
    assert_eq!(short_version("0.21.5+1913.gxyz"), "0.21.5+1913.gxyz");
    assert_eq!(short_version("v0.1.0-ééé"), "0.1.0-ééé");
    assert_eq!(
        super::super::format_version("client", "0.1.0"),
        "client v0.1.0"
    );
    assert_eq!(
        super::super::format_version("backend", "v0.21.5+1913.gabc123.dirty"),
        "backend v0.21.5+1913"
    );

    let both = StatusBarModel {
        cache_live: true,
        cache_hit_pct: Some(49.0),
        ..StatusBarModel::default()
    };
    assert_eq!(
        all_chat_status_slots(&both),
        vec![StatusItemSlot::CacheHitRate, StatusItemSlot::PromptCache]
    );
    let default_hidden = default_hidden_status_items();
    assert_eq!(
        visible_status_item_ids(&both, &default_hidden),
        vec!["prompt-cache"]
    );
    assert_eq!(
        visible_status_item_ids(&both, &BTreeSet::from(["prompt-cache".to_owned()])),
        vec!["cache-hit-rate"]
    );
    assert_eq!(
        visible_status_item_ids(&both, &BTreeSet::new()),
        vec!["cache-hit-rate", "prompt-cache"]
    );

    let invalid_metrics = StatusBarModel {
        cache_hit_pct: Some(f32::NAN),
        tokens_per_sec: Some(0.0),
        ..StatusBarModel::default()
    };
    assert!(all_chat_status_slots(&invalid_metrics).is_empty());

    assert_eq!(prompt_cache_icon(true), Icon::Fire);
    assert_eq!(prompt_cache_icon(false), Icon::Snowflake);
    assert_eq!(tokens_per_second_icon(), Icon::Skills);
    assert_eq!(plan_usage_icon(), Icon::Activity);
    assert_eq!(system_resources_icon(), Icon::Activity);

    for theme in [Theme::dark(), Theme::light()] {
        let fg = theme.text_primary();
        let mut hit = build_cache_hit_chip("49%".to_owned(), fg, &theme);
        let mut live = build_prompt_cache_chip(
            strings::SHELL_STATUSBAR_PROMPT_CACHE_LIVE,
            Some(prompt_cache_icon(true)),
            fg,
            &theme,
        );
        let mut tps = build_tokens_per_second_chip("65 t/s".to_owned(), fg, &theme);
        for chip in [&mut hit, &mut live, &mut tps] {
            assert_eq!(
                chip.style().size.height,
                Some(px(STATUS_CHIP_HEIGHT).into())
            );
            assert_eq!(chip.style().text.color, Some(fg));
        }
        let _ = (
            hit.into_any_element(),
            live.into_any_element(),
            tps.into_any_element(),
        );
    }
}

#[test]
fn prompt_cache_tristate_label_icon_and_menu_toggles() {
    let mk = |live, label: Option<&str>| StatusBarModel {
        cache_live: live,
        prompt_cache_label: label.map(str::to_owned),
        ..StatusBarModel::default()
    };
    assert_eq!(prompt_cache_chip_label(&mk(false, None)), None);
    assert_eq!(prompt_cache_chip_label(&mk(false, Some("   "))), None);
    assert!(all_chat_status_slots(&mk(false, None)).is_empty());
    assert!(all_chat_status_slots(&mk(false, Some(""))).is_empty());

    assert_eq!(prompt_cache_chip_label(&mk(true, None)), Some("Cache live"));
    assert_eq!(
        prompt_cache_chip_label(&mk(true, Some("  "))),
        Some("Cache live")
    );
    assert_eq!(
        prompt_cache_chip_label(&mk(true, Some("Cache live · 4m"))),
        Some("Cache live · 4m")
    );
    assert_eq!(
        prompt_cache_chip_label(&mk(true, Some("  Cache live · <1m  "))),
        Some("Cache live · <1m")
    );
    assert_eq!(
        prompt_cache_chip_label(&mk(false, Some("Cache cold"))),
        Some("Cache cold")
    );
    assert_eq!(
        all_chat_status_slots(&mk(false, Some("Cache cold"))),
        vec![StatusItemSlot::PromptCache]
    );
    assert_eq!(
        all_chat_status_slots(&mk(true, Some("Cache live · 4m"))),
        vec![StatusItemSlot::PromptCache]
    );

    // A route with no known window: a plain name, and no glyph to claim live or cold.
    let counted = |live, label| StatusBarModel {
        cache_miss: Some(std::sync::Arc::default()),
        ..mk(live, label)
    };
    for (model, label, glyph) in [
        (counted(false, None), "Cache", None),
        (
            counted(false, Some("Cache cold")),
            "Cache cold",
            Some(Icon::Snowflake),
        ),
        (counted(true, None), "Cache live", Some(Icon::Fire)),
    ] {
        assert_eq!(prompt_cache_chip_label(&model), Some(label));
        assert_eq!(prompt_cache_glyph(&model), glyph);
        assert_eq!(all_chat_status_slots(&model), [StatusItemSlot::PromptCache]);
    }

    let mut state = ShellState {
        status_bar: StatusBarModel {
            cache_live: false,
            prompt_cache_label: Some("Cache cold".to_owned()),
            cache_hit_pct: Some(74.0),
            ..StatusBarModel::default()
        },
        ..ShellState::default()
    };
    assert_eq!(
        visible_status_item_ids(&state.status_bar, &state.hidden_items),
        vec!["prompt-cache"]
    );
    assert!(apply_status_bar_command(
        &mut state,
        &status_bar_toggle_command("cache-hit-rate")
    ));
    assert_eq!(
        visible_status_item_ids(&state.status_bar, &state.hidden_items),
        vec!["cache-hit-rate", "prompt-cache"]
    );
    assert!(apply_status_bar_command(
        &mut state,
        &status_bar_toggle_command("prompt-cache")
    ));
    assert_eq!(
        visible_status_item_ids(&state.status_bar, &state.hidden_items),
        vec!["cache-hit-rate"]
    );
    assert!(apply_status_bar_command(
        &mut state,
        &status_bar_toggle_command("prompt-cache")
    ));
    assert!(apply_status_bar_command(
        &mut state,
        &status_bar_toggle_command("cache-hit-rate")
    ));
    assert_eq!(
        visible_status_item_ids(&state.status_bar, &state.hidden_items),
        vec!["prompt-cache"]
    );

    assert_ne!(prompt_cache_icon(true), prompt_cache_icon(false));
    for theme in [Theme::dark(), Theme::light()] {
        let fg = theme.text_primary();
        let mut warm =
            build_prompt_cache_chip("Cache live · 4m", Some(prompt_cache_icon(true)), fg, &theme);
        let mut cold =
            build_prompt_cache_chip("Cache cold", Some(prompt_cache_icon(false)), fg, &theme);
        for chip in [&mut warm, &mut cold] {
            assert_eq!(
                chip.style().size.height,
                Some(px(STATUS_CHIP_HEIGHT).into())
            );
            assert_eq!(chip.style().text.color, Some(fg));
        }
        let _ = (warm.into_any_element(), cold.into_any_element());
        let _ = render_status_bar_with_hidden(
            &state.status_bar,
            &BTreeSet::new(),
            (&[], None),
            &theme,
            &noop_action_handler(),
        )
        .into_any_element();
    }
}

#[test]
fn status_bar_rejects_non_finite_metrics_and_blank_versions() {
    use std::rc::Rc;

    use super::super::{
        build_status_bar_surface, effective_context_pct, format_cache_status, format_version,
    };

    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let only_pct = StatusBarModel {
            context_pct: Some(bad),
            ..StatusBarModel::default()
        };
        assert_eq!(effective_context_pct(&only_pct), None);
        assert_eq!(format_context_usage(&only_pct), None);

        let with_counts = StatusBarModel {
            context_used: Some(40_000),
            context_max: Some(200_000),
            context_pct: Some(bad),
            ..StatusBarModel::default()
        };
        assert_eq!(effective_context_pct(&with_counts), Some(20.0));
        assert_eq!(
            format_cache_status(&StatusBarModel {
                cache_live: true,
                cache_hit_pct: Some(bad),
                ..StatusBarModel::default()
            })
            .as_deref(),
            Some("cache live")
        );
        assert_eq!(
            format_cache_status(&StatusBarModel {
                cache_live: false,
                cache_hit_pct: Some(bad),
                ..StatusBarModel::default()
            }),
            None
        );
    }
    let neg_zero = StatusBarModel {
        context_pct: Some(-0.0),
        cache_hit_pct: Some(-0.2),
        ..StatusBarModel::default()
    };
    assert_eq!(format_context_usage(&neg_zero).as_deref(), Some("0%"));
    assert_eq!(format_cache_status(&neg_zero).as_deref(), Some("cache 0%"));

    let (theme, h) = (Theme::dark(), noop_action_handler());
    let clones = |m: &StatusBarModel| {
        let before = Rc::strong_count(&h);
        let el = build_status_bar_surface(m, |_| false, (&[], None), &theme, &h);
        let delta = Rc::strong_count(&h) - before;
        drop(el);
        delta
    };
    let empty = StatusBarModel::default();
    let blank = StatusBarModel {
        client_version: Some("   ".to_owned()),
        backend_version: Some("v".to_owned()),
        ..StatusBarModel::default()
    };
    let double_v = StatusBarModel {
        client_version: Some("vv1.0".to_owned()),
        ..StatusBarModel::default()
    };
    assert_eq!(clones(&blank), clones(&empty));
    assert_eq!(clones(&double_v), clones(&empty) + 1);
    assert_eq!(format_version("client", "vv1.0"), "client vv1.0");
}
