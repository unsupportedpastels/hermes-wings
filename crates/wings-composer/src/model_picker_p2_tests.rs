//! Phase 1 render-regression and Phase 2 model-picker unit tests.

use std::rc::Rc;

use gpui::{IntoElement, Keystroke, Modifiers, Styled, px};
use wings_ui::Theme;

use super::LiveKeyState;
use super::model_picker_header::{
    build_filter_popover, build_picker_footer, build_picker_header, build_provider_radio_popover,
};
use super::model_picker_p2::{
    CustomModelEntry, ExpiredProviderRow, ModelPickerSort, PickerAction, ProviderGroupNotice,
    RecentModelEntry, RowEditCaps, RowPresetPatch, VisiblePickerRowKind, build_visible_picker_plan,
    folded_match_ranges, visible_picker_rows,
};
use crate::menus::model_picker::model_menu_key_action;
use crate::menus::model_picker_render::{ModelRowSpec, build_model_list_groups, build_model_row};
use crate::menus::model_picker_sub::{
    build_model_menu_surface_at, build_row_submenu_surface, checked_effort_for_row,
};
use crate::menus::{MenuAnchor, TriggerBounds};
use crate::model::model_picker_usage::{
    ModelPickerDensity, ModelRowMeta, PoolAccountBar, ProviderUsageChip, UsageChipTone,
    model_menu_available_list_height, model_menu_list_max_height,
};
use crate::model::{
    ActionHandler, ComposerAction as CA, ComposerMenu, ComposerState, EffortLevel as EL,
    ModelOption,
};

fn mk(id: &str, name: &str, provider: &str) -> ModelOption {
    ModelOption {
        id: id.into(),
        display_name: name.into(),
        provider: provider.into(),
        context_label: String::new(),
        is_selected: false,
        badge: None,
    }
}

fn noop() -> ActionHandler {
    Rc::new(|_, _, _| {})
}

#[test]
fn picker_visual_star_follows_active_row_and_keeps_its_slot() {
    use crate::menus::model_picker_render::build_interactive_star_slot;
    let theme = Theme::dark();
    for (favorite, active, opacity) in [(false, false, 0.0), (false, true, 1.0), (true, false, 1.0)]
    {
        let mut star =
            build_interactive_star_slot(0, "nous", "a", favorite, active, &theme, &noop());
        assert_eq!(star.style().size.width, Some(px(16.0).into()));
        assert_eq!(star.style().opacity.unwrap_or(1.0), opacity);
    }
}

#[test]
fn picker_visual_provider_heading_has_uniform_block_padding() {
    use crate::model::model_picker_usage::{ProviderHeadingSpec, build_provider_group_heading};
    for group_idx in [0, 1] {
        let mut heading = build_provider_group_heading(
            ProviderHeadingSpec {
                group_idx,
                slug: "nous",
                label: "Nous".into(),
                collapsed: false,
                searching: false,
                chip: None,
                warning: None,
            },
            &Theme::light(),
            &noop(),
        );
        let pad = &heading.style().padding;
        assert_eq!(
            (pad.top, pad.bottom),
            (Some(px(8.0).into()), Some(px(4.0).into()))
        );
    }
}

#[path = "model_picker_options_tests.rs"]
mod options;
#[path = "model_picker_rows_tests.rs"]
mod rows;

#[test]
fn live_arrow_resolves_a_single_plan_and_keeps_the_exact_edit_target() {
    use super::model_picker_p2::{edit_cap_scans, reset_edit_cap_scans};
    let mut state = ComposerState {
        open_menu: ComposerMenu::Model,
        ..Default::default()
    };
    state.model_picker.slug_grouped = true;
    state.model_picker.p2.edit_mode = true;
    for i in 0..137 {
        let id = format!("family-{i:03}");
        state.searchable_models.push(mk(&id, &id, "Remote"));
        state.model_picker.searchable_slugs.push("route".into());
        state
            .model_picker
            .p2
            .row_caps
            .insert(format!("route::{id}"), RowEditCaps::default());
    }
    let mut live = LiveKeyState::from_state(&state);
    let key = |s: &str| Keystroke {
        modifiers: Modifiers::none(),
        key: s.into(),
        key_char: None,
    };
    reset_edit_cap_scans();
    for (direction, target) in [
        ("down", "family-000"),
        ("up", "family-136"),
        ("up", "family-135"),
    ] {
        assert!(live.step(&key(direction), None).is_some());
        let (act, close) = live.step(&key("enter"), None).unwrap();
        assert_eq!(
            act,
            CA::Picker(PickerAction::ToggleModelVisibility {
                provider: "route".into(),
                id: target.into()
            })
        );
        assert!(!close);
    }
    let scans = edit_cap_scans();
    reset_edit_cap_scans();
    live.sync_filter_action(&CA::SetModelFilter("136".into()), None);
    let (act, _) = live.step(&key("enter"), None).unwrap();
    assert_eq!(
        act,
        CA::Picker(PickerAction::ToggleModelVisibility {
            provider: "route".into(),
            id: "family-136".into()
        })
    );
    println!(
        "3 arrow/enter pairs: {scans} cap visits; changed query: {} visits",
        edit_cap_scans()
    );
    assert_eq!(edit_cap_scans(), 137);
    assert_eq!(scans, 3 * 137);
}

#[test]
fn density_and_list_max_height_match_contract() {
    assert_eq!(ModelPickerDensity::Compact.row_height_px(), 28.0);
    assert_eq!(ModelPickerDensity::Comfortable.row_height_px(), 36.0);
    assert_eq!(model_menu_list_max_height(1000.0), 300.0);
    assert_eq!(model_menu_list_max_height(400.0), 150.0);
    assert_eq!(model_menu_list_max_height(100.0), 100.0);
    assert_eq!(model_menu_list_max_height(0.0), 0.0);
    assert_eq!(model_menu_list_max_height(f32::NAN), 320.0);

    let avail = model_menu_available_list_height(900.0, Some(800.0), Some(836.0), 36.0, false);
    assert!(avail > 500.0 && avail < 800.0);
    let h = noop();
    let theme = Theme::dark();
    let mut r = build_model_row(
        ModelRowSpec {
            flat_idx: 0,
            model: &mk("m1", "M1", "Nous"),
            slug: "nous",
            row_h: 28.0,
            selected: false,
            active: false,
            favorite: true,
            settings: &[],
            meta: None,
            query: "",
            edit_mode: false,
            visible_checked: true,
            has_submenu: false,
            submenu_open: false,
            click_action: CA::SelectModel("m1".into()),
        },
        &theme,
        &h,
    );
    assert_eq!(r.style().min_size.height, Some(px(28.0).into()));
}

#[test]
fn favorites_collapse_search_and_slug_disambiguation_work() {
    let mut st = ComposerState {
        available_models: vec![
            mk("shared", "Shared A", "Gateway"),
            mk("shared", "Shared B", "Gateway"),
            mk("h4", "Hermes 4", "Nous"),
        ],
        ..ComposerState::default()
    };
    st.model_picker.slug_grouped = true;
    st.model_picker.available_slugs = vec!["gw-a".into(), "gw-b".into(), "nous".into()];
    let ordered = st.ordered_filtered_models();
    let names: Vec<&str> = ordered.iter().map(|m| m.display_name.as_str()).collect();
    assert_eq!(names, ["Hermes 4", "Shared A", "Shared B"]);
    assert_eq!(
        st.select_model_action_for(ordered[2]),
        CA::SelectModelFrom {
            provider: "gw-b".into(),
            id: "shared".into(),
        }
    );
    assert!(st.apply_action(CA::ToggleModelFavorite {
        provider: "gw-b".into(),
        id: "shared".into(),
    }));
    let names: Vec<&str> = st
        .ordered_filtered_models()
        .iter()
        .map(|m| m.display_name.as_str())
        .collect();
    assert_eq!(names, ["Shared B", "Hermes 4", "Shared A"]);
    assert!(st.apply_action(CA::ToggleProviderCollapse("gw-a".into())));
    let names: Vec<&str> = st
        .ordered_filtered_models()
        .iter()
        .map(|m| m.display_name.as_str())
        .collect();
    assert_eq!(names, ["Shared B", "Hermes 4"]);
    st.model_filter = "shared".into();
    let names: Vec<&str> = st
        .ordered_filtered_models()
        .iter()
        .map(|m| m.display_name.as_str())
        .collect();
    assert_eq!(names, ["Shared A", "Shared B"]);
    st.model_filter.clear();
    st.model_picker.provider_chips.insert(
        "gw-a".into(),
        ProviderUsageChip {
            label: "1/2 accounts limited".into(),
            remaining_pct: 0,
            tone: UsageChipTone::Muted,
            persistent: false,
            tooltip_lines: vec![],
            pool_accounts: vec![PoolAccountBar {
                id: "a1".into(),
                label: "Work".into(),
                status: "5h: 70% left".into(),
                remaining_pct: 70,
                low: false,
                limited: false,
                unavailable: false,
            }],
        },
    );
    let h = noop();
    for theme in [Theme::dark(), Theme::light()] {
        let (el, empty) = build_model_list_groups(&st, Some(0), None, &theme, &h);
        assert!(!empty);
        let _ = el.into_any_element();
    }
}

/// Regression: Enter after slug search selects `gw-b`, not `gw-a`.
#[test]
fn live_key_enter_after_slug_search_selects_matching_slug() {
    let mut st = ComposerState {
        available_models: vec![
            mk("shared", "Shared", "Gateway"),
            mk("shared", "Shared", "Gateway"),
        ],
        model_filter: "gw-b".into(),
        open_menu: ComposerMenu::Model,
        ..ComposerState::default()
    };
    st.model_picker.slug_grouped = true;
    st.model_picker.available_slugs = vec!["gw-a".into(), "gw-b".into()];
    let mut lk = LiveKeyState::from_state(&st);
    let enter = Keystroke {
        modifiers: Modifiers::none(),
        key: "enter".into(),
        key_char: None,
    };
    let (act, restore) = lk.step(&enter, None).expect("enter action");
    assert!(restore);
    assert_eq!(
        act,
        CA::SelectModelFrom {
            provider: "gw-b".into(),
            id: "shared".into(),
        }
    );
}

/// The row and its controls belong to the family; the active route is still exact.
#[test]
fn idle_and_searched_enter_keep_active_context_without_reselection() {
    let mut base = mk("hermes-4", "Hermes 4", "Nous");
    base.is_selected = true;
    let mut st = ComposerState {
        available_models: vec![base],
        model_id: "hermes-4-900k".into(),
        open_menu: ComposerMenu::Model,
        ..ComposerState::default()
    };
    st.model_picker.slug_grouped = true;
    st.model_picker.available_slugs = vec!["nous".into()];
    st.model_picker.row_meta.insert(
        "nous::hermes-4".into(),
        ModelRowMeta {
            active_variant_id: Some(st.model_id.clone()),
            ..ModelRowMeta::default()
        },
    );
    st.model_picker.p2.row_caps.insert(
        "nous::hermes-4".into(),
        RowEditCaps {
            context_variant_id: Some(st.model_id.clone()),
            ..Default::default()
        },
    );
    let enter = Keystroke {
        modifiers: Modifiers::none(),
        key: "enter".into(),
        key_char: None,
    };
    for query in ["", "hermes-4", "hermes-4-900k"] {
        st.model_filter = query.into();
        let ordered = st.ordered_filtered_models();
        assert_eq!(ordered.len(), 1);
        assert!(ordered[0].is_selected);
        assert_eq!(ordered[0].id, "hermes-4");
        assert_eq!(
            st.select_model_action_for(ordered[0]),
            CA::SelectModelFrom {
                provider: "nous".into(),
                id: "hermes-4-900k".into(),
            }
        );
        let mut lk = LiveKeyState::from_state(&st);
        assert_eq!(
            lk.step_actions(&enter, None),
            Some((CA::DismissMenu, None, true))
        );
        let mut confirmed = st.clone();
        assert!(confirmed.apply_action(CA::SelectActiveModel));
        assert_eq!(confirmed.model_id, "hermes-4-900k");
        assert_eq!(confirmed.open_menu, ComposerMenu::None);
    }
}

#[test]
fn unified_keyed_sequence_arrows_shift_enter_and_right_submenu() {
    let mut st = ComposerState {
        available_models: vec![mk("a", "Alpha", "Nous"), mk("b", "Beta", "Nous")],
        open_menu: ComposerMenu::Model,
        ..ComposerState::default()
    };
    st.model_picker.slug_grouped = true;
    st.model_picker.available_slugs = vec!["nous".into(), "nous".into()];
    st.model_picker
        .p2
        .expired_providers
        .push(ExpiredProviderRow {
            slug: "codex".into(),
            name: "Codex".into(),
            email: Some("me@example.test".into()),
        });
    st.model_picker.p2.row_caps.insert(
        "nous::b".into(),
        RowEditCaps {
            reasoning: true,
            effort_levels: vec![EL::Low, EL::Medium],
            ..RowEditCaps::default()
        },
    );
    let rows = visible_picker_rows(&st);
    let keys: Vec<&str> = rows.iter().map(|r| r.key.as_str()).collect();
    assert_eq!(keys, ["reauth:codex", "nous::a", "nous::b"]);
    assert!(matches!(rows[0].kind, VisiblePickerRowKind::Reauth { .. }));
    assert!(build_visible_picker_plan(&st).opens_at_top);

    // Opening at the top does not highlight a recovery row. Down reaches it first.
    assert!(st.active_picker_actions().is_none());
    assert!(st.apply_action(CA::MoveModelCursor(1)));
    assert_eq!(st.model_cursor, Some(0));
    assert!(!st.apply_action(CA::Picker(PickerAction::OpenActiveSubmenu)));
    // Move cursor to `nous::b` (index 2).
    assert!(st.apply_action(CA::MoveModelCursor(2)));
    assert_eq!(
        st.model_picker.p2.active_row_key.as_deref(),
        Some("nous::b")
    );

    // Shift+Enter toggles favorite and keeps `active_row_key` pinned to `nous::b` (now index 1).
    let shift_enter = Keystroke {
        modifiers: Modifiers {
            shift: true,
            ..Modifiers::none()
        },
        key: "enter".into(),
        key_char: None,
    };
    let fav_act = model_menu_key_action(&shift_enter, "", false, false).expect("shift+enter");
    assert_eq!(fav_act, CA::Picker(PickerAction::ToggleActiveFavorite));
    assert!(st.apply_action(fav_act));
    assert!(st.model_picker.is_favorite("nous", "b"));
    assert_eq!(
        st.model_picker.p2.active_row_key.as_deref(),
        Some("nous::b")
    );
    assert_eq!(st.model_cursor, Some(1));

    // Right arrow opens submenu on active row; Left closes it.
    let right = Keystroke {
        modifiers: Modifiers::none(),
        key: "right".into(),
        key_char: None,
    };
    let open_act = model_menu_key_action(&right, "", false, false).expect("right");
    assert!(st.apply_action(open_act));
    assert_eq!(
        st.model_picker.p2.open_submenu_key.as_deref(),
        Some("nous::b")
    );
    let left = Keystroke {
        modifiers: Modifiers::none(),
        key: "left".into(),
        key_char: None,
    };
    assert!(st.apply_action(model_menu_key_action(&left, "", false, false).unwrap()));
    assert_eq!(st.model_picker.p2.open_submenu_key, None);
}

#[test]
fn capability_gated_submenu_never_hardcodes_max_or_persistent() {
    let caps = RowEditCaps {
        reasoning: true,
        can_disable_reasoning: true,
        effort_levels: vec![EL::Low, EL::High, EL::Persistent],
        persistent_supported: false,
        fast_param: true,
        saved_effort: Some("high".into()),
        saved_service_tier: Some("priority".into()),
        ..RowEditCaps::default()
    };
    let choices = caps.declared_effort_choices();
    assert_eq!(choices, [EL::Low, EL::High]);
    assert!(!choices.contains(&EL::Max));
    assert!(!choices.contains(&EL::Persistent));

    let mut st = ComposerState::default();
    assert_eq!(
        checked_effort_for_row(&st, &caps, false, &choices),
        Some(EL::High)
    );
    st.model_picker.p2.active_effort_requested = Some("high".into());
    st.model_picker.p2.active_effort_wire = Some("low".into());
    assert_eq!(
        checked_effort_for_row(&st, &caps, true, &choices),
        Some(EL::High)
    );

    // Inactive preset edit updates chips/caps and queues pending write without switching model_id.
    st.model_id = "other".into();
    st.model_picker
        .p2
        .row_caps
        .insert("nous::m1".into(), caps.clone());
    assert!(st.apply_action(CA::Picker(PickerAction::SetRowPreset {
        provider: "nous".into(),
        id: "m1".into(),
        active: false,
        patch: RowPresetPatch {
            effort: Some(Some("low".into())),
            ..RowPresetPatch::default()
        },
    })));
    assert_eq!(st.model_id, "other");
    assert_eq!(
        st.model_picker.p2.row_caps["nous::m1"]
            .saved_effort
            .as_deref(),
        Some("low")
    );
    assert_eq!(
        st.model_picker.row_meta["nous::m1"].preset_chips,
        ["LOW", "FAST"]
    );
    assert_eq!(st.model_picker.p2.pending_effects.presets.len(), 1);

    let h = noop();
    for theme in [Theme::dark(), Theme::light()] {
        let _ = build_row_submenu_surface(&st, ("nous", "m1"), true, None, &caps, &theme, &h);
    }
}

#[test]
fn sort_modes_preserve_order_when_ranks_absent_and_rank_when_present() {
    let mut st = ComposerState {
        available_models: vec![
            mk("z", "Zeta", "Nous"),
            mk("a", "Alpha", "Nous"),
            mk("m", "Mid", "Nous"),
        ],
        ..ComposerState::default()
    };
    st.model_picker.slug_grouped = true;
    st.model_picker.available_slugs = vec!["nous".into(); 3];

    // Coding sort with NO ranks preserves catalog order (`z, a, m`).
    assert!(st.apply_action(CA::Picker(PickerAction::SetSort(ModelPickerSort::Coding))));
    let ids: Vec<&str> = st
        .ordered_filtered_models()
        .iter()
        .map(|m| m.id.as_str())
        .collect();
    assert_eq!(ids, ["z", "a", "m"]);

    // Adding ranks orders ascending (`m` = 1.0, `z` = 2.0, unranked `a` last).
    st.model_picker.row_meta.insert(
        "nous::m".into(),
        ModelRowMeta {
            coding_rank_milli: Some(1_000),
            ..ModelRowMeta::default()
        },
    );
    st.model_picker.row_meta.insert(
        "nous::z".into(),
        ModelRowMeta {
            coding_rank_milli: Some(2_000),
            ..ModelRowMeta::default()
        },
    );
    let ids: Vec<&str> = st
        .ordered_filtered_models()
        .iter()
        .map(|m| m.id.as_str())
        .collect();
    assert_eq!(ids, ["m", "z", "a"]);

    // Recent sort orders newest first, unvisited alphabetical.
    st.model_picker.p2.recent_models = vec![RecentModelEntry {
        key: "nous::a".into(),
        at_ms: 100,
    }];
    assert!(st.apply_action(CA::Picker(PickerAction::SetSort(ModelPickerSort::Recent))));
    let ids: Vec<&str> = st
        .ordered_filtered_models()
        .iter()
        .map(|m| m.id.as_str())
        .collect();
    assert_eq!(ids, ["a", "m", "z"]);

    // Favorites only filters down to starred models.
    st.model_picker.favorites.push("nous::z".into());
    assert!(st.apply_action(CA::Picker(PickerAction::ToggleFavoritesOnly)));
    let ids: Vec<&str> = st
        .ordered_filtered_models()
        .iter()
        .map(|m| m.id.as_str())
        .collect();
    assert_eq!(ids, ["z"]);

    // ClearModelFilters resets favorites_only and sort back to Alphabetical.
    assert!(st.apply_action(CA::ClearModelFilters));
    assert!(!st.model_picker.p2.favorites_only);
    assert_eq!(st.model_picker.p2.sort, ModelPickerSort::Alphabetical);
}

#[test]
fn folded_match_ranges_handle_separators_and_unicode_safely() {
    let text = "Gemini 9 Sample-M_Dev";
    let ranges = folded_match_ranges(text, "sample m");
    assert_eq!(ranges, vec![9..17]);
    assert_eq!(&text[ranges[0].clone()], "Sample-M");

    // Multi-byte Turkish İ (expands to i + combining dot on lowercase) must stay on char boundaries.
    let uni = "İstanbul-café";
    let ur = folded_match_ranges(uni, "cafe");
    assert!(ur.is_empty());
    let ur2 = folded_match_ranges(uni, "café");
    assert_eq!(ur2.len(), 1);
    assert_eq!(&uni[ur2[0].clone()], "café");
    let ur3 = folded_match_ranges(uni, "istanbul");
    assert!(
        ur3.iter()
            .all(|r| uni.is_char_boundary(r.start) && uni.is_char_boundary(r.end))
    );
}

#[test]
fn custom_entry_edit_visibility_follow_default_and_narrow_surface_render() {
    let mut st = ComposerState {
        available_models: vec![mk("h4", "Hermes 4", "Nous"), mk("gpt", "GPT 5", "OpenAI")],
        searchable_models: vec![
            mk("h4", "Hermes 4", "Nous"),
            mk("h4-hidden", "Hermes 4 Hidden", "Nous"),
            mk("gpt", "GPT 5", "OpenAI"),
        ],
        open_menu: ComposerMenu::Model,
        ..ComposerState::default()
    };
    st.model_picker.slug_grouped = true;
    st.model_picker.available_slugs = vec!["nous".into(), "openai".into()];
    st.model_picker.searchable_slugs = vec!["nous".into(), "nous".into(), "openai".into()];
    st.model_picker.p2.visible_keys = ["nous::h4".into(), "openai::gpt".into()].into();
    st.model_picker.p2.can_follow_default = true;
    st.model_picker.p2.provider_notices.insert(
        "nous".into(),
        ProviderGroupNotice {
            warning: Some("paused".into()),
            limit_line: Some("Daily limit reached".into()),
            limit_is_wait: true,
            basis_line: Some("1\u{00d7} = Mini".into()),
            recommended_ids: vec!["h4".into()],
        },
    );

    // Inline Add custom entry opens, cancels, and submits valid custom model.
    assert!(st.apply_action(CA::Picker(PickerAction::ToggleCustomEntry)));
    assert!(st.model_picker.p2.custom_entry_open);
    st.model_filter = "openai/custom-1".into();
    let rows = visible_picker_rows(&st);
    assert!(
        rows.iter()
            .any(|r| matches!(r.kind, VisiblePickerRowKind::Custom { .. }))
    );
    assert!(st.apply_action(CA::Picker(PickerAction::CancelCustomEntry)));
    assert!(!st.model_picker.p2.custom_entry_open);
    assert!(st.model_filter.is_empty());

    assert!(
        !st.apply_action(CA::Picker(PickerAction::SubmitCustomModel {
            provider: "openai".into(),
            id: "bad space".into(),
        }))
    );
    assert!(st.apply_action(CA::Picker(PickerAction::SubmitCustomModel {
        provider: "openai".into(),
        id: "my/custom".into(),
    })));
    assert_eq!(
        st.model_picker.p2.custom_models,
        vec![CustomModelEntry {
            provider: "openai".into(),
            model: "my/custom".into(),
        }]
    );

    // Edit visibility mode toggles last model of `nous` -> inserts `nous::` sentinel.
    assert!(st.apply_action(CA::Picker(PickerAction::ToggleEditMode)));
    assert!(
        st.apply_action(CA::Picker(PickerAction::ToggleModelVisibility {
            provider: "nous".into(),
            id: "h4".into(),
        }))
    );
    assert!(st.model_picker.p2.visible_keys.contains("nous::"));
    assert!(st.apply_action(CA::Picker(PickerAction::ResetVisibility)));
    assert!(st.model_picker.p2.pending_effects.visibility_reset);
    assert!(
        st.model_picker
            .p2
            .visible_keys
            .contains("openai::my/custom")
    );

    // Follow-default queues effect and dismisses menu.
    assert!(st.apply_action(CA::Picker(PickerAction::ToggleEditMode)));
    assert!(st.apply_action(CA::Picker(PickerAction::FollowDefaultModel)));
    assert!(st.model_picker.p2.pending_effects.follow_default);
    assert_eq!(st.open_menu, ComposerMenu::None);

    // Smoke-render narrow/wide headers, popovers, refreshing footer, and full surface in both themes.
    st.open_menu = ComposerMenu::Model;
    st.model_picker.refreshing = true;
    st.model_picker.p2.narrow_header_override = Some(true);
    let sink = TriggerBounds::new();
    let h = noop();
    for theme in [Theme::dark(), Theme::light()] {
        let _ = build_picker_header(&st, None, None, true, &theme, &h);
        let _ = build_picker_header(&st, None, None, false, &theme, &h);
        let _ = build_filter_popover(&st, None, &theme, &h);
        let _ = build_provider_radio_popover(&st, None, &theme, &h);
        let _ = build_picker_footer(&st, None, &sink.model_search().options(), 36.0, &theme, &h);
        let _ = build_model_menu_surface_at(
            &st,
            &[],
            MenuAnchor::InPlace,
            None,
            Some(&sink),
            &theme,
            &h,
        );
    }
}
