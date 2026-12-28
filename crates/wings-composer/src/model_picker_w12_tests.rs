//! Regression tests for model picker composer behavior and keyboard selection.

use std::collections::BTreeSet;
use std::rc::Rc;

use gpui::{Bounds, IntoElement, Keystroke, Modifiers, MouseButton, point, px, size};
use wings_protocol::core::CatalogProvider;
use wings_ui::Theme;

use super::LiveKeyState;
use super::model_picker_header::build_filter_popover;
use super::model_picker_p2::{
    ExpiredProviderRow, PickerAction as PA, ProviderGroupNotice, RowEditCaps,
    compute_effective_visible_keys, edit_cap_scans, escape_sub_overlay_action,
    is_visibility_sentinel, reset_edit_cap_scans, resolve_visible_keys, strip_visibility_sentinels,
    visible_picker_rows,
};
use crate::menus::model_picker_sub::{
    build_model_menu_surface_at, is_submenu_row_active, render_row_submenu,
};
use crate::menus::{
    MODEL_MENU_WIDTH, MenuAnchor, TriggerBounds, should_dismiss_model_press,
    should_dismiss_outside, should_restore_focus_for_action,
};
use crate::model::model_picker_usage::{ModelRowMeta, picker_model_key};
use crate::model::{
    ActionHandler, ComposerAction as CA, ComposerMenu, ComposerState, EffortLevel as EL,
    ModelOption, record_click_actions,
};
use crate::view::apply_action_model_open;

fn mk(id: &str, name: &str, provider: &str, is_selected: bool) -> ModelOption {
    ModelOption {
        id: id.into(),
        display_name: name.into(),
        provider: provider.into(),
        context_label: String::new(),
        is_selected,
        badge: None,
    }
}

fn ks(key: &str) -> Keystroke {
    Keystroke {
        modifiers: Modifiers::none(),
        key: key.to_owned(),
        key_char: (key.len() == 1).then(|| key.to_owned()),
    }
}

fn noop() -> ActionHandler {
    Rc::new(|_, _, _| {})
}

#[test]
fn k1_submenu_active_requires_matching_provider_and_family() {
    let caps = RowEditCaps {
        reasoning: true,
        can_disable_reasoning: true,
        effort_levels: vec![EL::Low, EL::High],
        context_variant_id: Some("shared-900k".into()),
        fast_variant_id: Some("shared-fast".into()),
        ..RowEditCaps::default()
    };
    let mut st = ComposerState {
        model_id: "shared".into(),
        available_models: vec![
            mk("shared", "Shared", "Gateway", true),
            mk("shared", "Shared", "Gateway", false),
        ],
        ..ComposerState::default()
    };
    st.model_picker.slug_grouped = true;
    st.model_picker.available_slugs = vec!["gw-a".into(), "gw-b".into()];
    assert!(is_submenu_row_active(&st, "gw-a", "shared", &caps));
    assert!(!is_submenu_row_active(&st, "gw-b", "shared", &caps));

    // Collapsed active sibling in searchable pool stays scoped to its provider.
    st.available_models[0].is_selected = false;
    st.model_id = "shared-900k".into();
    st.searchable_models = vec![
        mk("shared", "Shared", "Gateway", false),
        mk("shared-900k", "Shared 900K", "Gateway", true),
        mk("shared", "Shared", "Gateway", false),
    ];
    st.model_picker.searchable_slugs = vec!["gw-a".into(), "gw-a".into(), "gw-b".into()];
    assert!(is_submenu_row_active(&st, "gw-a", "shared", &caps));
    assert!(!is_submenu_row_active(&st, "gw-b", "shared", &caps));

    // Rendered submenu wrapper stamps `active: false` into emitted `SetRowPreset` for `gw-b`.
    let theme = Theme::dark();
    let h = noop();
    let (_, acts_b) = record_click_actions(|| {
        render_row_submenu(&st, "gw-b::shared", &caps, None, None, &theme, &h)
            .unwrap()
            .into_any_element()
    });
    assert!(!acts_b.is_empty());
    assert!(acts_b.iter().all(|a| matches!(
        a,
        CA::Picker(PA::SetRowPreset {
            provider,
            active: false,
            ..
        }) if provider == "gw-b"
    )));
}

#[test]
fn k2_capture_and_plan_agree_on_edit_reauth_custom_warning_and_escape() {
    // 1. Edit mode with shared IDs: Enter emits ToggleModelVisibility and keeps menu open.
    let mut st = ComposerState {
        open_menu: ComposerMenu::Model,
        model_id: "shared".into(),
        model_filter: "gw-b".into(),
        available_models: vec![
            mk("shared", "Shared", "Gateway", true),
            mk("shared", "Shared", "Gateway", false),
        ],
        ..ComposerState::default()
    };
    st.model_picker.slug_grouped = true;
    st.model_picker.available_slugs = vec!["gw-a".into(), "gw-b".into()];
    st.model_picker.p2.edit_mode = true;
    let sink = TriggerBounds::new();
    sink.set_model_open(true);
    let mut live = LiveKeyState::from_state(&st);
    live.sync_sink(&sink);
    let (act, second, restore) = live.step_actions(&ks("enter"), Some(&sink)).unwrap();
    let want_toggle = CA::Picker(PA::ToggleModelVisibility {
        provider: "gw-b".into(),
        id: "shared".into(),
    });
    assert_eq!(
        (act.clone(), second, restore),
        (want_toggle.clone(), None, false)
    );
    assert_eq!(
        st.active_picker_actions(),
        Some((want_toggle.clone(), None))
    );
    apply_action_model_open(&sink, &act, true);
    assert!(sink.is_model_open());

    // Same-frame typing in Edit mode still resolves ToggleModelVisibility (never SelectModelFrom).
    st.model_filter.clear();
    let mut dirty = LiveKeyState::from_state(&st);
    for ch in ["g", "w", "-", "b"] {
        let _ = dirty.step_actions(&ks(ch), Some(&sink));
    }
    assert_eq!(
        dirty.step_actions(&ks("enter"), Some(&sink)),
        Some((want_toggle, None, false))
    );

    // 2. Expired provider row: Enter emits ReconnectProvider and restores focus / closes menu.
    st.model_picker.p2.edit_mode = false;
    st.model_picker
        .p2
        .expired_providers
        .push(ExpiredProviderRow {
            slug: "old".into(),
            name: "Old".into(),
            email: None,
        });
    let mut live = LiveKeyState::from_state(&st);
    assert_eq!(
        live.step_actions(&ks("up"), Some(&sink)),
        Some((CA::MoveModelCursor(-1), None, false))
    );
    assert_eq!(
        live.step_actions(&ks("enter"), Some(&sink)),
        Some((CA::Picker(PA::ReconnectProvider("old".into())), None, true))
    );
    sink.set_model_open(true);
    apply_action_model_open(
        &sink,
        &CA::Picker(PA::ReconnectProvider("old".into())),
        true,
    );
    assert!(!sink.is_model_open());

    // 3. Provider-menu Escape closes provider menu before DismissMenu (no double-toggle echo).
    st.model_picker.p2.expired_providers.clear();
    st.model_picker.p2.provider_menu_open = true;
    assert_eq!(
        escape_sub_overlay_action(&st),
        Some(CA::Picker(PA::ToggleProviderMenu))
    );
    let mut live = LiveKeyState::from_state(&st);
    let (esc1, _, r1) = live.step_actions(&ks("escape"), Some(&sink)).unwrap();
    assert_eq!(
        (esc1.clone(), r1),
        (CA::Picker(PA::ToggleProviderMenu), false)
    );
    live.sync_filter_action(&esc1, Some(&sink));
    let (esc2, _, r2) = live.step_actions(&ks("escape"), Some(&sink)).unwrap();
    assert_eq!((esc2, r2), (CA::DismissMenu, true));

    // 4. The initial scroll position must not replace the selected family highlight.
    let mut warn = ComposerState {
        open_menu: ComposerMenu::Model,
        model_id: "hermes-4-900k".into(),
        available_models: vec![
            mk("other", "Other", "Nous", false),
            mk("hermes-4", "Hermes 4", "Nous", true),
        ],
        ..ComposerState::default()
    };
    warn.model_picker.slug_grouped = true;
    warn.model_picker.available_slugs = vec!["nous".into(), "nous".into()];
    warn.model_picker.row_meta.insert(
        "nous::hermes-4".into(),
        ModelRowMeta {
            active_variant_id: Some("hermes-4-900k".into()),
            ..ModelRowMeta::default()
        },
    );
    warn.model_picker.p2.provider_notices.insert(
        "nous".into(),
        ProviderGroupNotice {
            warning: Some("paused".into()),
            ..ProviderGroupNotice::default()
        },
    );
    let mut live = LiveKeyState::from_state(&warn);
    assert_eq!(
        warn.active_model_index_in(&warn.ordered_filtered_models()),
        Some(1)
    );
    assert_eq!(
        live.step_actions(&ks("enter"), None),
        Some((CA::DismissMenu, None, true))
    );
    assert!(warn.apply_action(CA::SelectActiveModel));
    assert_eq!(warn.model_id, "hermes-4-900k");
    assert_eq!(warn.open_menu, ComposerMenu::None);

    // 5. Custom entry row: Enter emits SubmitCustomModel + SelectModelFrom + restore=true.
    let mut custom = ComposerState {
        open_menu: ComposerMenu::Model,
        model_filter: "openai/custom-1".into(),
        available_models: vec![mk("h4", "Hermes 4", "Nous", false)],
        ..ComposerState::default()
    };
    custom.model_picker.slug_grouped = true;
    custom.model_picker.available_slugs = vec!["nous".into()];
    custom.model_picker.p2.custom_entry_open = true;
    let mut live = LiveKeyState::from_state(&custom);
    let want_submit = CA::Picker(PA::SubmitCustomModel {
        provider: "nous".into(),
        id: "openai/custom-1".into(),
    });
    let want_sel = CA::SelectModelFrom {
        provider: "nous".into(),
        id: "openai/custom-1".into(),
    };
    assert_eq!(
        live.step_actions(&ks("enter"), None),
        Some((want_submit.clone(), Some(want_sel.clone()), true))
    );
    assert_eq!(
        custom.active_picker_actions(),
        Some((want_submit, Some(want_sel)))
    );
    assert!(custom.apply_action(CA::SelectActiveModel));
    assert_eq!(custom.model_picker.p2.pending_effects.custom_saves.len(), 1);
}

#[test]
fn k3_working_visibility_preserves_sentinels_and_display_strips_them() {
    let provider = |slug: &str, id: &str| CatalogProvider {
        slug: slug.into(),
        name: "Gateway".into(),
        models: vec![id.into()],
        ..CatalogProvider::default()
    };
    let cat = vec![provider("gw-a", "shared"), provider("gw-b", "shared")];
    let initial = BTreeSet::from(["gw-a::".to_owned(), "gw-b::shared".to_owned()]);

    let working = resolve_visible_keys(Some(&initial), None, &[], &cat, 4);
    assert_eq!(working, initial);
    assert!(is_visibility_sentinel("gw-a::"));
    assert!(!is_visibility_sentinel("gw-b::shared"));

    let mut st = ComposerState::default();
    st.model_picker.p2.visible_keys = working;
    assert!(st.apply_action(CA::Picker(PA::ToggleModelVisibility {
        provider: "gw-b".into(),
        id: "shared".into(),
    })));
    assert_eq!(
        st.model_picker.p2.pending_effects.visibility_save,
        Some(vec!["gw-a::".to_owned(), "gw-b::".to_owned()])
    );
    let projected =
        compute_effective_visible_keys(Some(&st.model_picker.p2.visible_keys), None, &[], &cat, 4);
    assert!(projected.is_empty());

    let mut stripped = st.model_picker.p2.visible_keys.clone();
    strip_visibility_sentinels(&mut stripped);
    assert!(stripped.is_empty());

    // Re-enabling gw-b::shared keeps gw-a:: hidden.
    assert!(st.apply_action(CA::Picker(PA::ToggleModelVisibility {
        provider: "gw-b".into(),
        id: "shared".into(),
    })));
    assert_eq!(
        st.model_picker.p2.pending_effects.visibility_save,
        Some(vec!["gw-a::".to_owned(), "gw-b::shared".to_owned()])
    );
}

#[test]
fn k4_edit_sibling_index_scopes_by_provider_and_scans_caps_once() {
    let mut st = ComposerState::default();
    st.model_picker.slug_grouped = true;
    st.model_picker.p2.edit_mode = true;
    st.model_picker.p2.row_caps.insert(
        "gw-a::m".into(),
        RowEditCaps {
            context_variant_id: Some("m-900k".into()),
            ..RowEditCaps::default()
        },
    );
    for (slug, id) in [("gw-a", "m"), ("gw-a", "m-900k"), ("gw-b", "m-900k")] {
        st.searchable_models.push(mk(id, id, slug, false));
        st.model_picker.searchable_slugs.push(slug.into());
    }
    let keys: Vec<String> = visible_picker_rows(&st)
        .into_iter()
        .map(|r| r.key)
        .collect();
    assert_eq!(keys, ["gw-a::m", "gw-b::m-900k"]);

    // 400-row Edit plan visits each row_caps entry once (400, not 160,000).
    let mut big = ComposerState::default();
    big.model_picker.slug_grouped = true;
    big.model_picker.p2.edit_mode = true;
    for i in 0..400 {
        let model = format!("m{i}");
        big.model_picker.p2.row_caps.insert(
            picker_model_key("nous", &model),
            RowEditCaps {
                reasoning: true,
                can_disable_reasoning: true,
                ..RowEditCaps::default()
            },
        );
        big.searchable_models
            .push(mk(&model, &model, "Nous", false));
        big.model_picker.searchable_slugs.push("nous".into());
    }
    reset_edit_cap_scans();
    let count = visible_picker_rows(&big).len();
    assert_eq!(count, 400);
    assert_eq!(edit_cap_scans(), 400);
}

#[test]
fn k9_outside_dismiss_excludes_attached_submenu_bounds() {
    let sink = TriggerBounds::new();
    let sub_rect = Bounds::new(
        point(px(MODEL_MENU_WIDTH - 6.0), px(40.0)),
        size(px(208.0), px(180.0)),
    );
    sink.record_model_sub_surface_bounds("nous::base", sub_rect);
    let excluded = sink.model_sub_surface_bounds_for("nous::base");
    assert!(!should_dismiss_outside(
        point(px(460.0), px(100.0)),
        excluded,
        None,
    ));
    assert!(should_dismiss_outside(
        point(px(700.0), px(100.0)),
        excluded,
        None,
    ));
    assert!(should_dismiss_outside(
        point(px(460.0), px(100.0)),
        sink.model_sub_surface_bounds_for("nous::other"),
        None,
    ));

    // Closing the submenu clears recorded surface bounds on the next surface render.
    let mut st = ComposerState {
        open_menu: ComposerMenu::Model,
        available_models: vec![mk("base", "Base", "Nous", false)],
        ..ComposerState::default()
    };
    let h = noop();
    let _ = build_model_menu_surface_at(
        &st,
        &[],
        MenuAnchor::InPlace,
        None,
        Some(&sink),
        &Theme::dark(),
        &h,
    )
    .into_any_element();
    assert_eq!(sink.model_sub_surface_bounds_for("nous::base"), None);

    // Pressing Escape with submenu open dismisses the whole picker and clears recorded bounds.
    st.model_picker.p2.open_submenu_key = Some("nous::base".into());
    sink.record_model_sub_surface_bounds("nous::base", sub_rect);
    let mut live = LiveKeyState::from_state(&st);
    assert_eq!(
        live.step_actions(&ks("escape"), Some(&sink)),
        Some((CA::DismissMenu, None, true))
    );
    assert_eq!(sink.model_sub_surface_bounds_for("nous::base"), None);
}

#[test]
fn lb5_live_key_refresh_tracks_slugs_favorites_expired_custom_and_focus_restore() {
    // Slug search updates has_active via aligned slugs so Enter restores focus.
    let mut st = ComposerState {
        open_menu: ComposerMenu::Model,
        available_models: vec![
            mk("shared", "Shared", "Gateway", true),
            mk("shared", "Shared", "Gateway", false),
        ],
        ..ComposerState::default()
    };
    st.model_picker.slug_grouped = true;
    st.model_picker.available_slugs = vec!["gw-a".into(), "gw-b".into()];
    let mut live = LiveKeyState::from_state(&st);
    for ch in ["g", "w", "-", "b"] {
        let _ = live.step_actions(&ks(ch), None);
    }
    assert_eq!(live.snapshot(), ("gw-b", true, true, true));
    assert_eq!(
        live.step_actions(&ks("enter"), None),
        Some((CA::SelectActiveModel, None, true))
    );

    // favorites_only filters non-favorites out of LiveKeyState::refresh_active.
    st.model_picker.favorites.push("gw-b::shared".into());
    st.model_picker.p2.favorites_only = true;
    let mut fav_live = LiveKeyState::from_state(&st);
    for ch in ["g", "w", "-", "a"] {
        let _ = fav_live.step_actions(&ks(ch), None);
    }
    assert_eq!(fav_live.snapshot(), ("gw-a", false, true, false));
    assert_eq!(
        fav_live.step_actions(&ks("enter"), None),
        Some((CA::SelectActiveModel, None, false))
    );

    // custom_entry_open with empty query has no active row until a valid slug is typed.
    let mut cust = ComposerState {
        open_menu: ComposerMenu::Model,
        available_models: vec![mk("h4", "Hermes 4", "Nous", false)],
        ..ComposerState::default()
    };
    cust.model_picker.slug_grouped = true;
    cust.model_picker.available_slugs = vec!["nous".into()];
    cust.model_picker.p2.custom_entry_open = true;
    let mut clive = LiveKeyState::from_state(&cust);
    assert_eq!(clive.snapshot(), ("", false, false, false));
    for ch in "openai/x1".chars() {
        let s = ch.to_string();
        let _ = clive.step_actions(&ks(&s), None);
    }
    assert_eq!(clive.snapshot(), ("openai/x1", true, true, true));
    let (first, second, restore) = clive.step_actions(&ks("enter"), None).unwrap();
    assert!(matches!(first, CA::Picker(PA::SubmitCustomModel { .. })));
    assert!(matches!(second, Some(CA::SelectModelFrom { .. })));
    assert!(restore);

    // Closing row actions restore composer focus; in-menu actions do not.
    assert!(should_restore_focus_for_action(&CA::SelectModel(
        "m".into()
    )));
    assert!(should_restore_focus_for_action(&CA::SelectModelFrom {
        provider: "p".into(),
        id: "m".into(),
    }));
    assert!(should_restore_focus_for_action(&CA::Picker(
        PA::FollowDefaultModel
    )));
    assert!(should_restore_focus_for_action(&CA::Picker(
        PA::ReconnectProvider("old".into())
    )));
    assert!(!should_restore_focus_for_action(&CA::Picker(
        PA::ToggleModelVisibility {
            provider: "p".into(),
            id: "m".into(),
        }
    )));
    assert!(!should_restore_focus_for_action(&CA::Picker(
        PA::ToggleFavoritesOnly
    )));
    assert!(!should_restore_focus_for_action(&CA::OpenModelSettings));

    // Smoke-build filter popover with optional focus handle.
    let h = noop();
    let _ = build_filter_popover(&st, None, &Theme::dark(), &h).into_any_element();

    // expired_providers stay searchable in LiveKeyState and clear restore on mismatch.
    let mut exp = ComposerState {
        open_menu: ComposerMenu::Model,
        ..ComposerState::default()
    };
    exp.model_picker
        .p2
        .expired_providers
        .push(ExpiredProviderRow {
            slug: "old".into(),
            name: "Old Provider".into(),
            email: None,
        });
    let mut elive = LiveKeyState::from_state(&exp);
    for ch in ["o", "l", "d"] {
        let _ = elive.step_actions(&ks(ch), None);
    }
    assert_eq!(elive.snapshot(), ("old", true, true, true));
    assert_eq!(
        elive.step_actions(&ks("enter"), None),
        Some((CA::Picker(PA::ReconnectProvider("old".into())), None, true))
    );
    let _ = elive.step_actions(&ks("x"), None);
    assert_eq!(elive.snapshot(), ("oldx", false, true, false));
    assert_eq!(
        elive.step_actions(&ks("enter"), None),
        Some((CA::SelectActiveModel, None, false))
    );
}

#[test]
fn k1_absent_active_provider_never_marks_other_keyed_provider_active() {
    let caps = RowEditCaps {
        reasoning: true,
        can_disable_reasoning: true,
        effort_levels: vec![EL::Low, EL::High],
        context_variant_id: Some("shared-900k".into()),
        ..RowEditCaps::default()
    };

    // Provider-keyed via aligned slugs (even with slug_grouped=false): projected=["gw-b"],
    // active=gw-a::shared (absent/unselected) -> gw-b must remain inactive.
    let mut st = ComposerState {
        model_id: "shared".into(),
        available_models: vec![mk("shared", "Shared", "", false)],
        ..ComposerState::default()
    };
    st.model_picker.available_slugs = vec!["gw-b".into()];
    assert!(!is_submenu_row_active(&st, "gw-b", "shared", &caps));

    // Structured catalog with expired gw-a also keeps gw-b inactive and stamps active=false.
    st.model_picker.slug_grouped = true;
    st.available_models[0].provider = "Gateway".into();
    st.model_picker
        .p2
        .expired_providers
        .push(ExpiredProviderRow {
            slug: "gw-a".into(),
            name: "Gateway".into(),
            email: None,
        });
    assert!(!is_submenu_row_active(&st, "gw-b", "shared", &caps));
    let (_, acts) = record_click_actions(|| {
        render_row_submenu(
            &st,
            "gw-b::shared",
            &caps,
            None,
            None,
            &Theme::dark(),
            &noop(),
        )
        .unwrap()
        .into_any_element()
    });
    assert!(!acts.is_empty());
    assert!(
        acts.iter()
            .all(|a| matches!(a, CA::Picker(PA::SetRowPreset { active: false, .. })))
    );

    // Keyed via searchable_slugs only, or empty slug_grouped catalog, stays inactive.
    let mut search_only = ComposerState {
        model_id: "shared-900k".into(),
        searchable_models: vec![mk("shared", "Shared", "", false)],
        ..ComposerState::default()
    };
    search_only.model_picker.searchable_slugs = vec!["gw-b".into()];
    assert!(!is_submenu_row_active(
        &search_only,
        "gw-b",
        "shared",
        &caps
    ));

    let mut empty_grouped = ComposerState {
        model_id: "shared".into(),
        ..ComposerState::default()
    };
    empty_grouped.model_picker.slug_grouped = true;
    assert!(!is_submenu_row_active(
        &empty_grouped,
        "gw-b",
        "shared",
        &caps
    ));

    // Explicit provider-qualified selection activates only the matching provider.
    st.available_models
        .push(mk("shared", "Shared", "Gateway", true));
    st.model_picker.available_slugs.push("gw-a".into());
    assert!(is_submenu_row_active(&st, "gw-a", "shared", &caps));
    assert!(!is_submenu_row_active(&st, "gw-b", "shared", &caps));
    st.available_models[0].is_selected = true;
    st.available_models.pop();
    st.model_picker.available_slugs.pop();
    assert!(is_submenu_row_active(&st, "gw-b", "shared", &caps));

    // Unkeyed single-provider and empty catalogs still match model_id/family cleanly.
    let unkeyed_single = ComposerState {
        model_id: "shared-900k".into(),
        available_models: vec![mk("shared", "Shared", "nous", false)],
        ..ComposerState::default()
    };
    assert!(is_submenu_row_active(
        &unkeyed_single,
        "nous",
        "shared",
        &caps
    ));
    assert!(!is_submenu_row_active(
        &unkeyed_single,
        "gw-b",
        "shared",
        &caps
    ));

    let unkeyed_empty = ComposerState {
        model_id: "shared".into(),
        ..ComposerState::default()
    };
    assert!(is_submenu_row_active(
        &unkeyed_empty,
        "nous",
        "shared",
        &caps
    ));
    assert!(!is_submenu_row_active(
        &unkeyed_empty,
        "nous",
        "other",
        &caps
    ));

    // Unkeyed catalog with two providers offering the same unselected family stays inactive.
    let unkeyed_ambig = ComposerState {
        model_id: "shared".into(),
        available_models: vec![
            mk("shared", "Shared", "gw-a", false),
            mk("shared", "Shared", "gw-b", false),
        ],
        ..ComposerState::default()
    };
    assert!(!is_submenu_row_active(
        &unkeyed_ambig,
        "gw-a",
        "shared",
        &caps
    ));
    assert!(!is_submenu_row_active(
        &unkeyed_ambig,
        "gw-b",
        "shared",
        &caps
    ));
}

#[test]
fn k9_outside_dismiss_excludes_model_trigger_pill_so_click_closes_once() {
    let sink = TriggerBounds::new();
    let pill = Bounds::new(point(px(80.0), px(520.0)), size(px(120.0), px(32.0)));
    let effort_pill = Bounds::new(point(px(210.0), px(520.0)), size(px(64.0), px(32.0)));
    let sub_rect = Bounds::new(point(px(420.0), px(40.0)), size(px(208.0), px(180.0)));
    sink.record(ComposerMenu::Model, pill);
    sink.record(ComposerMenu::Effort, effort_pill);
    sink.record_model_sub_surface_bounds("nous::base", sub_rect);

    let on_pill = point(px(120.0), px(536.0));
    let on_effort = point(px(240.0), px(536.0));
    let on_sub = point(px(460.0), px(100.0));
    let outside = point(px(700.0), px(100.0));

    assert!(!should_dismiss_outside(on_pill, None, Some(pill)));
    assert!(!should_dismiss_model_press(
        on_pill,
        MouseButton::Left,
        Some(&sink),
        Some("nous::base"),
    ));
    assert!(!should_dismiss_model_press(
        on_pill,
        MouseButton::Left,
        Some(&sink),
        None,
    ));
    assert!(!should_dismiss_model_press(
        on_sub,
        MouseButton::Left,
        Some(&sink),
        Some("nous::base"),
    ));
    // Non-left presses on the pill do not trigger on_click, so they still dismiss.
    assert!(should_dismiss_model_press(
        on_pill,
        MouseButton::Right,
        Some(&sink),
        None,
    ));
    assert!(should_dismiss_model_press(
        on_effort,
        MouseButton::Left,
        Some(&sink),
        None,
    ));
    assert!(should_dismiss_model_press(
        outside,
        MouseButton::Left,
        Some(&sink),
        Some("nous::base"),
    ));
    assert!(should_dismiss_model_press(
        on_pill,
        MouseButton::Left,
        None,
        None,
    ));

    // Clicking the open model pill runs only ToggleMenu(Model), closing once without reopening.
    let mut state = ComposerState {
        open_menu: ComposerMenu::Model,
        ..ComposerState::default()
    };
    let mut emitted = Vec::new();
    if should_dismiss_model_press(on_pill, MouseButton::Left, Some(&sink), Some("nous::base")) {
        emitted.push(CA::DismissMenu);
        state.apply_action(CA::DismissMenu);
    }
    emitted.push(CA::ToggleMenu(ComposerMenu::Model));
    state.apply_action(CA::ToggleMenu(ComposerMenu::Model));
    assert_eq!(emitted, [CA::ToggleMenu(ComposerMenu::Model)]);
    assert_eq!(state.open_menu, ComposerMenu::None);

    // Zero-sized or cleared model trigger bounds do not suppress dismissal.
    sink.record(
        ComposerMenu::Model,
        Bounds::new(on_pill, size(px(0.0), px(0.0))),
    );
    assert!(should_dismiss_model_press(
        on_pill,
        MouseButton::Left,
        Some(&sink),
        None,
    ));
    sink.record(ComposerMenu::Model, pill);
    sink.clear();
    assert!(should_dismiss_model_press(
        on_pill,
        MouseButton::Left,
        Some(&sink),
        None,
    ));
}
