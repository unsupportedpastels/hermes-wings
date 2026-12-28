use gpui::{CursorStyle, IntoElement, JustifyContent, px};
use wings_icons::generated::Icon;

use super::status_bar_items::status_slot_action;
use super::status_bar_items::{context_usage_bar_label, format_context_bar, workspace_chip_label};
use super::status_bar_menu::is_default_hidden;
use super::*;
use crate::model::{ShellState, noop_action_handler};

#[test]
fn status_bar_formatters_order_and_render() {
    let model = StatusBarModel {
        host: Some("workstation".to_string()),
        user: Some("dev".to_string()),
        context_used: Some(42_000),
        context_max: Some(200_000),
        context_pct: None,
        compressions: Some(1),
        cache_live: true,
        cache_hit_pct: Some(88.0),
        tokens_per_sec: Some(64.5),
        branch: Some("main".to_string()),
        cwd: Some("~/projects/wings".to_string()),
        mode_label: Some("Off".to_string()),
        approvals_off: true,
        client_version: Some("0.1.0".to_string()),
        backend_version: Some("v0.2.3".to_string()),
        client_update_available: true,
        ..StatusBarModel::default()
    };

    assert_eq!(format_context_usage(&model).as_deref(), Some("42k/200k"));
    assert_eq!(
        context_usage_bar_label(&model).as_deref(),
        Some("[██░░░░░░░░] 21%")
    );
    let big = StatusBarModel {
        context_used: Some(462_500),
        context_max: Some(1_000_000),
        context_pct: Some(44.0),
        ..StatusBarModel::default()
    };
    assert_eq!(format_context_usage(&big).as_deref(), Some("462.5k/1M"));
    assert_eq!(
        context_usage_bar_label(&big).as_deref(),
        Some("[████░░░░░░] 44%")
    );
    let estimated = StatusBarModel {
        context_used: Some(462_500),
        context_max: Some(1_000_000),
        context_pct: Some(44.0),
        context_estimated: true,
        ..StatusBarModel::default()
    };
    assert_eq!(
        format_context_usage(&estimated).as_deref(),
        Some("~462.5k/1M")
    );
    assert_eq!(
        context_usage_bar_label(&estimated).as_deref(),
        Some("[████░░░░░░] ~44%")
    );
    let tok_only = StatusBarModel {
        context_used: Some(3_200),
        context_estimated: true,
        ..StatusBarModel::default()
    };
    assert_eq!(
        format_context_usage(&tok_only).as_deref(),
        Some("~3.2k tok")
    );
    assert_eq!(context_usage_bar_label(&tok_only), None);
    let preset_bar = StatusBarModel {
        context_used: Some(10),
        context_max: Some(100),
        context_bar: Some("[█░░░░░░░░░] 10%".to_owned()),
        ..StatusBarModel::default()
    };
    assert_eq!(
        context_usage_bar_label(&preset_bar).as_deref(),
        Some("[█░░░░░░░░░] 10%")
    );
    assert_eq!(format_context_bar(f32::NAN, false), None);
    assert_eq!(
        format_context_bar(150.0, false).as_deref(),
        Some("[██████████] 100%")
    );
    assert_eq!(
        format_context_bar(-5.0, false).as_deref(),
        Some("[░░░░░░░░░░] 0%")
    );

    assert_eq!(
        format_cache_status(&model).as_deref(),
        Some("cache live · 88%")
    );
    assert_eq!(format_tokens_compact(1_000_000), "1M");
    assert_eq!(format_tokens_compact(1_500_000), "1.5M");
    assert_eq!(format_tokens_compact(42_000), "42k");
    assert_eq!(format_tokens_compact(512), "512");
    assert_eq!(
        all_chat_status_slots(&model),
        vec![
            StatusItemSlot::WorkspaceCwd,
            StatusItemSlot::ContextUsage,
            StatusItemSlot::CacheHitRate,
            StatusItemSlot::PromptCache,
            StatusItemSlot::TokensPerSecond,
            StatusItemSlot::ApprovalMode,
        ]
    );
    // Matches 6ecdb1f5 store/statusbar-prefs.ts:52-63.
    assert_eq!(
        filter_chat_status_slots(&model, is_default_hidden),
        vec![
            StatusItemSlot::WorkspaceCwd,
            StatusItemSlot::PromptCache,
            StatusItemSlot::ApprovalMode,
        ]
    );
    assert_eq!(
        filter_chat_status_slots(&model, |_| false),
        all_chat_status_slots(&model)
    );
    let cold_cache = StatusBarModel {
        cache_live: false,
        cache_hit_pct: Some(72.0),
        cwd: Some("/srv/workspaces/home".to_string()),
        mode_label: Some("Manual".to_string()),
        approvals_off: false,
        ..StatusBarModel::default()
    };
    assert_eq!(
        filter_chat_status_slots(&cold_cache, is_default_hidden),
        vec![StatusItemSlot::WorkspaceCwd, StatusItemSlot::ApprovalMode]
    );

    assert_eq!(workspace_cwd_label("/srv/workspaces/home"), "home");
    assert_eq!(workspace_cwd_label("~/projects/wings/"), "wings");
    assert_eq!(workspace_cwd_label(r"C:\Users\dev\app\"), "app");
    assert_eq!(workspace_cwd_label(r"C:\"), "C:/");
    assert_eq!(workspace_cwd_label("/"), "/");
    assert_eq!(workspace_cwd_label("~"), "~");
    assert_eq!(workspace_cwd_label("   "), "");
    assert_eq!(workspace_chip_icon(true), Icon::Home);
    assert_eq!(workspace_chip_icon(false), Icon::Folder);
    let home = StatusBarModel {
        cwd_is_home: true,
        ..StatusBarModel::default()
    };
    assert_eq!(workspace_chip_label(&home).as_deref(), Some("Home"));
    assert_eq!(
        all_chat_status_slots(&home),
        vec![StatusItemSlot::WorkspaceCwd]
    );
    let named = StatusBarModel {
        cwd: Some("/srv/workspaces/repo".to_owned()),
        project_name: Some("Portal Core".to_owned()),
        ..StatusBarModel::default()
    };
    assert_eq!(workspace_chip_label(&named).as_deref(), Some("Portal Core"));
    assert_eq!(STATUS_BAR_BAND_HEIGHT, 40.0);

    let handler = noop_action_handler();
    for theme in [Theme::dark(), Theme::light()] {
        assert_eq!(status_bar_rest_opacity(&theme), 0.95);

        let mut bar = render_status_bar(&model, &theme, &handler);
        assert_eq!(
            bar.style().size.height,
            Some(px(STATUS_BAR_BAND_HEIGHT).into())
        );
        assert_eq!(bar.style().background, None);
        assert_eq!(bar.style().border_widths.top, None);
        let _ = bar.into_any_element();

        // Matches 6ecdb1f5 portal-status-bar.css:38-40 rest opacity on the bar surface.
        let mut surface =
            build_status_bar_surface(&model, is_default_hidden, (&[], None), &theme, &handler);
        assert_eq!(surface.style().background, None);
        assert_eq!(surface.style().border_widths.top, None);
        assert_eq!(surface.style().justify_content, Some(JustifyContent::End));
        assert_eq!(
            surface.style().opacity,
            Some(status_bar_rest_opacity(&theme))
        );
        assert_eq!(surface.style().padding.top, Some(px(8.0).into()));
        assert_eq!(surface.style().padding.bottom, Some(px(12.0).into()));
        let _ = surface.into_any_element();

        let mut chip = status_chip(&theme, theme.text_primary());
        assert_eq!(
            chip.style().text.font_family.as_deref(),
            Some(wings_ui::theme::FONT_MONO)
        );
        let _ = chip.into_any_element();

        let _ = render_status_bar(&cold_cache, &theme, &handler).into_any_element();
        let _ = render_status_bar(&home, &theme, &handler).into_any_element();
        let _ = render_collapsed_status_bar_toggle(&theme, &handler).into_any_element();
    }
}

#[test]
fn status_chip_fill_follows_custom_skins_without_portal_navy() {
    use gpui::Rgba;
    use wings_ui::ThemeSkin;

    let portal_dark = Theme::dark();
    let portal_light = Theme::light();
    assert_eq!(
        status_chip_fill(&portal_dark),
        portal_dark.color(colors::PORTAL_STATUS_CHIP_FILL)
    );
    assert_eq!(
        status_chip_fill(&portal_light),
        portal_light.color(colors::PORTAL_STATUS_CHIP_FILL)
    );

    let handler = noop_action_handler();
    let model = StatusBarModel {
        cwd: Some("~/projects/wings".to_string()),
        ..StatusBarModel::default()
    };
    for skin in [ThemeSkin::Noir, ThemeSkin::Mono] {
        for base in [Theme::dark(), Theme::light()] {
            let theme = base.with_skin(skin);
            let fill = status_chip_fill(&theme);
            assert_ne!(fill, theme.color(colors::PORTAL_STATUS_CHIP_FILL));
            let rgb = Rgba::from(fill);
            assert!((rgb.r - rgb.b).abs() <= 0.02);

            let mut chip = status_chip(&theme, theme.text_primary());
            assert_eq!(chip.style().background, Some(fill.into()));
            let _ = chip.into_any_element();
            let _ = render_status_bar(&model, &theme, &handler).into_any_element();
            let _ = render_collapsed_status_bar_toggle(&theme, &handler).into_any_element();
        }
    }
}

#[test]
fn clickable_status_chips_set_pointer_cursor_actions_and_keep_rest_styles() {
    let (act, nav) = (status_slot_action, ShellAction::SelectNav);
    use StatusItemSlot as S;
    assert_eq!((act(S::WorkspaceCwd), act(S::ApprovalMode)), (None, None));
    let billing = ShellAction::OpenSettingsRoute("/settings?tab=billing");
    assert_eq!(act(S::PlanUsage), Some(billing));
    let toggle = ShellAction::ToggleContextUsagePanel(None);
    assert_eq!(act(S::ContextUsage), Some(toggle));
    assert_eq!(act(S::CacheHitRate), None);
    assert_eq!(act(S::PromptCache), None);
    assert_eq!(act(S::TokensPerSecond), None);
    assert_eq!(version_chip_action(), nav(NavDestination::Updates));

    let mut state = ShellState::default();
    state.apply_action(&version_chip_action());
    assert_eq!(state.active_nav, NavDestination::Updates);

    assert_eq!(
        format_version_with_hint("client", "1.0.6+242", false, None),
        "client v1.0.6+242"
    );
    assert_eq!(
        format_version_with_hint("client", "1.0.6+242", true, None),
        "client v1.0.6+242 (update)"
    );
    assert_eq!(
        format_version_with_hint("backend", "1.0.4", true, Some("(+5)")),
        "backend v1.0.4 (+5)"
    );
    assert_eq!(
        format_version_with_hint("backend", "1.0.4", false, Some("· restart")),
        "backend v1.0.4 · restart"
    );

    let handler = noop_action_handler();
    for theme in [Theme::dark(), Theme::light()] {
        let (fg, fill) = (theme.text_primary(), status_chip_fill(&theme));
        assert_eq!(version_chip_fg(false, &theme), fg);
        assert_eq!(version_chip_fg(true, &theme), theme.text_brand());
        let (h20, ptr) = (
            Some(px(STATUS_CHIP_HEIGHT).into()),
            Some(CursorStyle::PointingHand),
        );
        let off = StatusBarModel {
            approvals_off: true,
            ..StatusBarModel::default()
        };
        let rest = StatusBarModel::default();
        let warn = fill.blend(theme.status_warning().opacity(0.14));
        assert_eq!(approval_mode_off_fill(&theme), warn);
        for model in [&rest, &off] {
            let _ = build_cwd_chip("wings".to_string(), model, fg, &theme, &handler);
            let _ = build_approval_mode_chip("Off", model, None, fg, &theme, &handler);
        }

        for (role, ver, upd, hint) in [
            ("client", "0.1.0", true, Some("(update)")),
            ("backend", "0.2.3", false, None),
        ] {
            let vfg = version_chip_fg(upd, &theme);
            let mut chip =
                build_version_chip((role, ver), (upd, hint), None, vfg, &theme, &handler);
            let s = chip.style();
            assert_eq!((s.mouse_cursor, s.size.height), (ptr, h20));
            assert_eq!(s.background, Some(fill.into()));
            assert_eq!(s.text.color, Some(vfg));
            assert_eq!(s.gap.width, Some(px(4.0).into()));
        }
    }
}

#[test]
fn effective_context_pct_clamps_fallback_ratio_and_guards_zero_max() {
    let mk = |u, m, p| StatusBarModel {
        context_used: u,
        context_max: m,
        context_pct: p,
        ..StatusBarModel::default()
    };
    let pct = |u, m, p| effective_context_pct(&mk(u, m, p));
    let over = mk(Some(250_000), Some(200_000), None);
    assert_eq!(
        (
            effective_context_pct(&over),
            format_context_usage(&over).as_deref()
        ),
        (Some(100.0), Some("250k/200k"))
    );
    let cases = [
        (Some(u64::MAX), Some(1), None, Some(100.0)),
        (Some(1), Some(8), None, Some(12.5)),
        (Some(100), Some(0), None, None),
        (Some(0), Some(0), None, None),
        (None, Some(100), None, None),
        (Some(100), None, None, None),
        (Some(300), Some(100), Some(f32::NAN), Some(100.0)),
        (None, None, Some(150.0), Some(100.0)),
        (None, None, Some(-5.0), Some(0.0)),
    ];
    for (u, m, p, want) in cases {
        assert_eq!(pct(u, m, p), want);
    }
    let zero = pct(Some(0), Some(100), None).expect("zero");
    assert!(zero == 0.0 && !zero.is_sign_negative());
}

#[test]
fn plugin_status_items_follow_chat_slots_before_versions() {
    use std::rc::Rc;

    use crate::{PluginStatusItem, PluginStatusSide};

    let mk = |id: &str, side: PluginStatusSide, clickable: bool| PluginStatusItem {
        id: id.to_owned(),
        plugin_id: "p-demo".to_owned(),
        side,
        text: id.to_owned(),
        tooltip: None,
        icon: None,
        order: 0,
        clickable,
    };
    let h = noop_action_handler();
    for theme in [Theme::dark(), Theme::light()] {
        let clones = |items: Vec<PluginStatusItem>| {
            let model = StatusBarModel {
                cwd: Some("~/projects/wings".to_owned()),
                client_version: Some("1.0.0".to_owned()),
                backend_version: Some("1.0.0".to_owned()),
                plugin_status_items: items,
                ..StatusBarModel::default()
            };
            let before = Rc::strong_count(&h);
            let shown = status_order::shown(&model, &default_hidden_status_items(), &[], None);
            let first = shown.first().map(String::as_str);
            assert_eq!(first, Some("workspace-cwd"), "the chat's chips come first");
            let el =
                build_status_bar_surface(&model, is_default_hidden, (&shown, None), &theme, &h);
            let delta = Rc::strong_count(&h) - before;
            drop(el);
            delta
        };
        // Each chip can be moved, and a clickable one runs its command as well.
        let base = clones(Vec::new());
        assert_eq!(
            clones(vec![mk("l", PluginStatusSide::Left, true)]),
            base + 2
        );
        assert_eq!(
            clones(vec![
                mk("l", PluginStatusSide::Left, true),
                mk("r", PluginStatusSide::Right, true),
            ]),
            base + 4
        );
        assert_eq!(
            clones(vec![
                mk("l", PluginStatusSide::Left, false),
                mk("r", PluginStatusSide::Right, false),
            ]),
            base + 2
        );
    }
}
