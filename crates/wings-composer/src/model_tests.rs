//! Unit tests for [`crate::model`] composer state transitions, effort options,
//! and provider-disambiguated model selection.

use std::rc::Rc;

use super::*;

fn sample_state() -> ComposerState {
    ComposerState {
        text: "Inspect the diff".into(),
        model_id: "mock/reasoning-pro".into(),
        model_display: "Mock Reasoning Pro".into(),
        effort_label: "Medium".into(),
        effort_levels: vec![EffortLevel::Low, EffortLevel::Medium, EffortLevel::High],
        selected_effort: Some(EffortLevel::Medium),
        options: vec![EffortOption::Thinking(true), EffortOption::Fast(false)],
        available_models: vec![
            ModelOption {
                id: "mock/reasoning-pro".into(),
                display_name: "Mock Reasoning Pro".into(),
                provider: "mock".into(),
                context_label: "200k".into(),
                is_selected: true,
                badge: Some("Pro".into()),
            },
            ModelOption {
                id: "mock/fast-lite".into(),
                display_name: "Mock Fast Lite".into(),
                provider: "mock".into(),
                context_label: "128k".into(),
                is_selected: false,
                badge: None,
            },
            ModelOption {
                id: "custom/hermes-4".into(),
                display_name: "Hermes 4 70B".into(),
                provider: "custom".into(),
                context_label: "128k".into(),
                is_selected: false,
                badge: Some("Local".into()),
            },
        ],
        attachments: vec![
            AttachmentChip {
                id: "a1".into(),
                label: "screenshot.png".into(),
                is_image: true,
                size_bytes: 2048,
                mime: "image/png".into(),
            },
            AttachmentChip {
                id: "a2".into(),
                label: "notes.md".into(),
                is_image: false,
                size_bytes: 512,
                mime: "text/markdown".into(),
            },
        ],
        ..ComposerState::default()
    }
}

#[test]
fn menu_toggle_and_dismiss_transitions() {
    let mut state = sample_state();
    assert_eq!(state.open_menu, ComposerMenu::None);
    assert!(!state.apply_action(ComposerAction::DismissMenu));

    assert!(state.apply_action(ComposerAction::ToggleMenu(ComposerMenu::Effort)));
    assert_eq!(state.open_menu, ComposerMenu::Effort);

    assert!(state.apply_action(ComposerAction::ToggleMenu(ComposerMenu::Model)));
    assert_eq!(state.open_menu, ComposerMenu::Model);

    assert!(state.apply_action(ComposerAction::ToggleMenu(ComposerMenu::Model)));
    assert_eq!(state.open_menu, ComposerMenu::None);

    assert!(state.apply_action(ComposerAction::ToggleMenu(ComposerMenu::More)));
    assert!(state.apply_action(ComposerAction::DismissMenu));
    assert_eq!(state.open_menu, ComposerMenu::None);
    assert!(!state.apply_action(ComposerAction::ToggleMenu(ComposerMenu::None)));
}

#[test]
fn select_effort_and_toggle_options() {
    let mut state = sample_state();
    state.open_menu = ComposerMenu::Effort;
    assert!(state.has_options());

    assert!(state.apply_action(ComposerAction::ToggleOption(EffortOption::Thinking(false))));
    assert_eq!(state.options[0], EffortOption::Thinking(false));
    assert!(!state.apply_action(ComposerAction::ToggleOption(EffortOption::Thinking(false))));
    assert!(!state.apply_action(ComposerAction::ToggleOption(EffortOption::Ultrafast(true))));

    assert!(!state.apply_action(ComposerAction::SelectEffort(EffortLevel::Ultra)));
    assert!(state.apply_action(ComposerAction::SelectEffort(EffortLevel::High)));
    assert_eq!(state.selected_effort, Some(EffortLevel::High));
    assert_eq!(state.effort_label, "High");
    assert_eq!(state.open_menu, ComposerMenu::None);

    state.options.clear();
    assert!(!state.has_options());
}

#[test]
fn filter_and_select_model_updates_selection_and_clears_filter() {
    let mut state = sample_state();
    state.open_menu = ComposerMenu::Model;

    assert!(state.apply_action(ComposerAction::SetModelFilter("HERMES".into())));
    let filtered = state.filtered_models();
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].id, "custom/hermes-4");

    assert!(state.apply_action(ComposerAction::SetModelFilter("mock".into())));
    assert_eq!(state.filtered_models().len(), 2);

    assert!(!state.apply_action(ComposerAction::SelectModel("missing/id".into())));
    assert!(state.apply_action(ComposerAction::SelectModel("custom/hermes-4".into())));
    assert_eq!(state.model_id, "custom/hermes-4");
    assert_eq!(state.model_display, "Hermes 4 70B");
    assert!(state.model_filter.is_empty());
    assert_eq!(state.open_menu, ComposerMenu::None);
    assert!(
        state
            .available_models
            .iter()
            .find(|m| m.id == "custom/hermes-4")
            .is_some_and(|m| m.is_selected)
    );
    assert!(
        state
            .available_models
            .iter()
            .find(|m| m.id == "mock/reasoning-pro")
            .is_some_and(|m| !m.is_selected)
    );
}

#[test]
fn attachment_removal_voice_focus_and_edge_opacity() {
    let mut state = sample_state();
    assert_eq!(state.edge_opacity(), COMPOSER_EDGE_OPACITY_IDLE);
    assert!(state.apply_action(ComposerAction::Focus));
    assert_eq!(state.edge_opacity(), COMPOSER_EDGE_OPACITY_FOCUSED);
    assert!(!state.apply_action(ComposerAction::Focus));
    state.dragging = true;
    assert_eq!(state.edge_opacity(), COMPOSER_EDGE_OPACITY_DRAGGING);
    assert!(state.apply_action(ComposerAction::DropFiles(vec!["a.txt".into()])));
    assert!(!state.dragging);
    assert!(!state.apply_action(ComposerAction::DropFiles(vec!["b.txt".into()])));

    assert!(state.apply_action(ComposerAction::ToggleVoice));
    assert!(state.voice_active);

    assert!(!state.apply_action(ComposerAction::RemoveAttachment("nope".into())));
    assert!(state.apply_action(ComposerAction::RemoveAttachment("a1".into())));
    assert_eq!(state.attachments.len(), 1);
    assert_eq!(state.attachments[0].id, "a2");
}

#[test]
fn busy_and_empty_control_can_submit() {
    let mut state = ComposerState::default();
    assert!(!state.can_submit());
    state.text = "   ".into();
    assert!(!state.can_submit());
    state.text = "Hello".into();
    assert!(state.can_submit());
    state.busy = true;
    assert!(!state.can_submit());
    state.busy = false;
    state.text.clear();
    state.attachments.push(AttachmentChip {
        id: "a1".into(),
        label: "pic.png".into(),
        is_image: true,
        size_bytes: 1_572_864,
        mime: "image/png".into(),
    });
    assert!(state.can_submit());
    assert_eq!(state.attachments[0].formatted_size(), "1.5 MB");
}

#[test]
fn remove_attachment_clears_only_removed_preview() {
    use crate::attachments::{
        attachment_preview, clear_attachment_preview, decode_attachment_preview,
        set_attachment_preview,
    };
    const PNG_1X1: [u8; 70] = [
        137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 6,
        0, 0, 0, 31, 21, 196, 137, 0, 0, 0, 13, 73, 68, 65, 84, 120, 218, 99, 176, 110, 250, 246,
        31, 0, 5, 98, 2, 179, 64, 188, 197, 79, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
    ];
    let img = decode_attachment_preview(gpui::ImageFormat::Png, &PNG_1X1).expect("decode 1x1 png");
    let (drop_id, keep_id) = ("w40-model-rm-drop", "w40-model-rm-keep");
    set_attachment_preview(drop_id, img.clone());
    set_attachment_preview(keep_id, img);
    let mut state = ComposerState {
        attachments: vec![AttachmentChip {
            id: drop_id.into(),
            label: "drop.png".into(),
            is_image: true,
            size_bytes: 70,
            mime: "image/png".into(),
        }],
        ..ComposerState::default()
    };
    assert!(!state.apply_action(ComposerAction::RemoveAttachment("w40-model-missing".into())));
    assert!(attachment_preview(drop_id).is_some());
    assert!(state.apply_action(ComposerAction::RemoveAttachment(drop_id.into())));
    assert!(attachment_preview(drop_id).is_none());
    assert!(attachment_preview(keep_id).is_some());
    clear_attachment_preview(keep_id);
}

#[test]
fn effort_level_bridges_protocol_options() {
    let opts = effort::Options {
        binding: 1,
        current: "high",
        wire: None,
        default: "medium",
        allowed: [true, false, true, true, true, true, false, false],
        pending: false,
    };
    assert_eq!(
        EffortLevel::from_protocol_options(opts),
        vec![
            EffortLevel::Low,
            EffortLevel::Medium,
            EffortLevel::High,
            EffortLevel::ExtraHigh,
        ]
    );
    assert_eq!(
        EffortLevel::from_wire(" PERSISTENT "),
        Some(EffortLevel::Persistent)
    );
    assert_eq!(EffortLevel::Persistent.wire_name(), effort::PERSISTENT);
    assert_eq!(EffortLevel::Persistent.label(), "Persistent");
    assert_eq!(EffortLevel::Persistent.short_label(), "Persistent");
    assert!(!EffortLevel::ALL.contains(&EffortLevel::Persistent));
}

#[test]
fn select_model_from_disambiguates_shared_id_and_checkmarks() {
    let mk = |provider: &str, name: &str, is_selected: bool| ModelOption {
        id: "shared/m".into(),
        display_name: name.into(),
        provider: provider.into(),
        context_label: "128k".into(),
        is_selected,
        badge: None,
    };
    let mut state = ComposerState {
        open_menu: ComposerMenu::Model,
        model_id: "shared/m".into(),
        model_display: "Shared Nous".into(),
        model_filter: "shared".into(),
        model_filter_open: true,
        model_filter_selected: true,
        model_cursor: Some(1),
        available_models: vec![
            mk("Nous", "Shared Nous", true),
            mk("OpenRouter", "Shared OR", false),
        ],
        ..ComposerState::default()
    };

    assert_eq!(
        select_model_action(&mk("  openrouter ", "Shared OR", false)),
        ComposerAction::SelectModelFrom {
            provider: "openrouter".into(),
            id: "shared/m".into(),
        }
    );
    assert_eq!(
        select_model_action(&mk("   ", "Bare", false)),
        ComposerAction::SelectModel("shared/m".into())
    );
    assert_eq!(
        state.active_model_action(),
        Some(ComposerAction::SelectModelFrom {
            provider: "OpenRouter".into(),
            id: "shared/m".into(),
        })
    );
    assert!(state.is_model_selected(&state.available_models[0]));
    assert!(!state.is_model_selected(&state.available_models[1]));

    // Wrong provider leaves state untouched.
    assert!(!state.apply_action(ComposerAction::SelectModelFrom {
        provider: "anthropic".into(),
        id: "shared/m".into(),
    }));

    // Selecting the second provider (case-insensitive, trimmed) moves checkmark & clears transient state.
    assert!(state.apply_action(ComposerAction::SelectModelFrom {
        provider: "  openrouter ".into(),
        id: "shared/m".into(),
    }));
    assert!(!state.available_models[0].is_selected);
    assert!(state.available_models[1].is_selected);
    assert!(!state.is_model_selected(&state.available_models[0]));
    assert!(state.is_model_selected(&state.available_models[1]));
    assert_eq!(state.model_display, "Shared OR");
    assert!(state.model_filter.is_empty());
    assert!(!state.model_filter_open && !state.model_filter_selected);
    assert_eq!(state.model_cursor, None);
    assert_eq!(state.open_menu, ComposerMenu::None);

    let ordered = state.ordered_filtered_models();
    assert_eq!(state.active_model_index_in(&ordered), Some(1));

    // SelectActiveModel with explicit cursor picks the first provider cleanly.
    state.model_cursor = Some(0);
    assert!(state.apply_action(ComposerAction::SelectActiveModel));
    assert!(state.available_models[0].is_selected);
    assert!(!state.available_models[1].is_selected);

    // When no row carries `is_selected`, fallback to `model_id` stays intact.
    for m in &mut state.available_models {
        m.is_selected = false;
    }
    assert!(state.is_model_selected(&state.available_models[0]));
    assert!(state.is_model_selected(&state.available_models[1]));

    // Blank provider in SelectModelFrom falls back to ID-only selection.
    assert!(state.apply_action(ComposerAction::SelectModelFrom {
        provider: "   ".into(),
        id: "shared/m".into(),
    }));
    assert_eq!(state.model_id, "shared/m");
}

#[test]
fn effort_option_daybreak_properties_and_menu_render() {
    use crate::menus::{MenuAnchor, render_effort_menu_with_handler};
    use wings_ui::Theme;

    let off = EffortOption::Daybreak(false);
    let on = EffortOption::Daybreak(true);
    assert!(!off.is_enabled());
    assert!(on.is_enabled());
    assert_eq!(off.toggled(), on);
    assert_eq!(on.toggled(), off);
    assert!(off.same_kind(on));
    assert!(!off.same_kind(EffortOption::Fast(false)));
    assert!(!off.same_kind(EffortOption::Ultrafast(false)));
    assert!(!off.same_kind(EffortOption::Thinking(false)));
    assert!(!off.same_kind(EffortOption::ExtendedContext(false)));
    assert_eq!(off.kind_key(), "daybreak");
    assert_eq!(off.label(), strings::SHELL_MODEL_OPTIONS_DAYBREAK);
    assert_eq!(off.label(), "Daybreak");

    let mut state = ComposerState {
        effort_levels: vec![EffortLevel::Low, EffortLevel::High],
        options: vec![EffortOption::Fast(false)],
        ..ComposerState::default()
    };
    let handler_without: ActionHandler = Rc::new(|_, _, _| {});
    let _menu_without = render_effort_menu_with_handler(
        &state,
        MenuAnchor::InPlace,
        &Theme::dark(),
        &handler_without,
    );
    let base_refs = Rc::strong_count(&handler_without);

    state.options.push(off);
    let handler_with: ActionHandler = Rc::new(|_, _, _| {});
    let _menu_with = render_effort_menu_with_handler(
        &state,
        MenuAnchor::InPlace,
        &Theme::light(),
        &handler_with,
    );
    assert_eq!(Rc::strong_count(&handler_with), base_refs + 1);

    assert!(state.apply_action(ComposerAction::ToggleOption(on)));
    assert_eq!(state.options[1], on);
    assert!(!state.apply_action(ComposerAction::ToggleOption(on)));
}

#[test]
fn live_model_key_state_tracks_cursor_empty_enter_and_provider_selection() {
    use crate::menus::TriggerBounds;
    use crate::menus::model_picker::LiveKeyState;
    use crate::view::{
        apply_action_model_open, is_expanded, render_composer_with_bounds,
        sample_composer_edge_srgb,
    };
    use gpui::{Keystroke, Modifiers, Rgba};
    use wings_ui::Theme;

    use ComposerAction as CA;
    let sf = |s: &str| CA::SetModelFilter(s.into());
    let ks = |k: &str| Keystroke {
        modifiers: Modifiers::none(),
        key: k.to_owned(),
        key_char: (k.len() == 1).then(|| k.to_owned()),
    };
    let (sel, dn) = (CA::SelectActiveModel, CA::MoveModelCursor(1));
    let ck = |l: &mut LiveKeyState, k, a, r| assert_eq!(l.step(&ks(k), None), Some((a, r)));
    let wf = |f: &str| {
        let mut s = sample_state();
        s.model_filter = f.into();
        LiveKeyState::from_state(&s)
    };
    let mut state = sample_state();
    // Down + Enter keeps SelectActiveModel; filter + Enter checks whether any model matches.
    let mut l = LiveKeyState::from_state(&state);
    ck(&mut l, "down", dn.clone(), false);
    ck(&mut l, "enter", sel.clone(), true);
    let mut l = LiveKeyState::from_state(&state);
    ck(&mut l, "z", sf("z"), false);
    ck(&mut l, "enter", sel.clone(), false);
    ck(&mut l, "down", dn.clone(), false);
    ck(&mut l, "enter", sel.clone(), false);
    let mut l = LiveKeyState::from_state(&state);
    ck(&mut l, "f", sf("f"), false);
    ck(&mut l, "enter", sel.clone(), true);
    let mut l = wf("fastx");
    ck(&mut l, "backspace", sf("fast"), false);
    ck(&mut l, "enter", sel.clone(), true);
    // Clearing filter with no selected model leaves no active row, so Enter keeps focus.
    let mut unsel = sample_state();
    (unsel.model_id, unsel.model_filter) = (String::new(), "f".into());
    for m in &mut unsel.available_models {
        m.is_selected = false;
    }
    let mut l = LiveKeyState::from_state(&unsel);
    ck(&mut l, "backspace", sf(""), false);
    ck(&mut l, "enter", sel.clone(), false);
    // Same-frame cursor/filter updates keep TriggerBounds::model_has_active live for Enter.
    let (theme, sink) = (Theme::dark(), TriggerBounds::new());
    let run = |st: &ComposerState, keys: &[&str]| {
        let _ = render_composer_with_bounds(st, None, &sink, &theme, |_, _, _| {});
        let (mut l, mut r) = (LiveKeyState::from_state(st), false);
        for &k in keys {
            let (a, next_r) = l.step(&ks(k), Some(&sink)).unwrap();
            apply_action_model_open(&sink, &a, true);
            r = next_r;
        }
        (sink.is_model_open(), sink.model_has_active(), r)
    };
    let mut u = unsel.clone();
    (u.open_menu, u.model_filter) = (ComposerMenu::Model, String::new());
    assert_eq!(run(&u, &[]), (true, false, false));
    assert_eq!(run(&u, &["down", "enter"]), (false, true, true));
    assert_eq!(run(&u, &["f", "enter"]), (false, true, true));
    let fb: &[&str] = &["f", "backspace", "enter"];
    assert_eq!(run(&u, fb), (true, false, false));
    let mut so = sample_state();
    so.open_menu = ComposerMenu::Model;
    assert_eq!(run(&so, &["z", "enter"]), (true, false, false));
    // Clean LiveKeyState keeps sibling-updated model_has_active; replacing selected " " clears it.
    let _ = render_composer_with_bounds(&u, None, &sink, &theme, |_, _, _| {});
    assert_eq!(
        LiveKeyState::from_state(&u).step(&ks("down"), Some(&sink)),
        Some((dn.clone(), false))
    );
    let mut sib = LiveKeyState::from_state(&u);
    let (a, r) = sib.step(&ks("enter"), Some(&sink)).unwrap();
    apply_action_model_open(&sink, &a, true);
    assert!(!sink.is_model_open() && sink.model_has_active() && !r);
    (u.model_filter, u.model_filter_selected) = (" ".into(), true);
    let ws: &[&str] = &["down", " ", "enter"];
    assert_eq!(run(&u, ws), (true, false, false));
    // Enter (and Down + Enter) on an empty result set must not steal focus back to composer.
    let mut l = wf("no-such-model");
    ck(&mut l, "enter", sel.clone(), false);
    ck(&mut l, "down", dn, false);
    ck(&mut l, "enter", sel, false);
    // Closing the provider popover clears selected-filter state so Backspace pops one char.
    state.model_filter = "foo".into();
    (state.model_filter_selected, state.model_filter_open) = (true, true);
    let mut l = LiveKeyState::from_state(&state);
    ck(&mut l, "escape", CA::ToggleModelFilter, false);
    ck(&mut l, "backspace", sf("fo"), false);
    // SetModelProviderFilter reports mutation when clearing model_filter_selected.
    (state.model_filter_open, state.model_filter_selected) = (false, true);
    assert!(state.apply_action(CA::SetModelProviderFilter(None)));
    assert!(!state.model_filter_selected);
    // Edge gradient clamps non-finite `t` / `alpha` and only a line break expands a draft by itself.
    let stops = Theme::dark().composer_gradient_stops();
    let sample = Rgba::from(sample_composer_edge_srgb(stops, f32::NAN, f32::NAN));
    assert!(sample.r.is_finite() && sample.g.is_finite() && sample.b.is_finite());
    assert_eq!(sample.a, 0.0);
    for (text, want) in [("é".repeat(73), false), ("a\nb".into(), true)] {
        let s = ComposerState {
            text,
            ..Default::default()
        };
        assert_eq!(is_expanded(&s), want);
    }
}

#[test]
fn trigger_bounds_rejects_non_finite_negative_and_overflowing_rects() {
    use crate::menus::{MenuAnchor, TriggerBounds};
    use gpui::{Bounds, point, px, size};

    let sink = TriggerBounds::new();
    let bad_rects = [
        Bounds::new(point(px(f32::NAN), px(10.0)), size(px(80.0), px(32.0))),
        Bounds::new(point(px(10.0), px(f32::INFINITY)), size(px(80.0), px(32.0))),
        Bounds::new(
            point(px(10.0), px(10.0)),
            size(px(f32::NEG_INFINITY), px(32.0)),
        ),
        Bounds::new(point(px(10.0), px(10.0)), size(px(-1.0), px(32.0))),
        Bounds::new(point(px(10.0), px(10.0)), size(px(80.0), px(-0.5))),
        Bounds::new(point(px(f32::MAX), px(0.0)), size(px(f32::MAX), px(10.0))),
        Bounds::new(point(px(0.0), px(f32::MAX)), size(px(10.0), px(f32::MAX))),
    ];
    for rect in bad_rects {
        sink.record(ComposerMenu::Model, rect);
        assert_eq!(sink.anchors().model, MenuAnchor::InPlace);
    }

    let good = Bounds::new(point(px(120.0), px(400.0)), size(px(96.0), px(32.0)));
    sink.record(ComposerMenu::Model, good);
    assert_eq!(sink.anchors().model, MenuAnchor::Bounds(good));
    for rect in bad_rects {
        sink.record(ComposerMenu::Model, rect);
        assert_eq!(sink.anchors().model, MenuAnchor::Bounds(good));
    }

    let zero = Bounds::new(point(px(5.0), px(6.0)), size(px(0.0), px(0.0)));
    sink.record(ComposerMenu::Effort, zero);
    assert_eq!(sink.anchors().effort, MenuAnchor::Bounds(zero));
}

#[test]
fn model_picker_grouping_counts_and_selection_preserve_order_at_scale() {
    use crate::menus::model_picker::{
        ProviderCount, distinct_provider_counts, order_models_by_provider,
    };

    let mk = |id: &str, provider: &str, is_selected: bool| ModelOption {
        id: id.into(),
        display_name: id.into(),
        provider: provider.into(),
        context_label: String::new(),
        is_selected,
        badge: None,
    };
    let interleaved = vec![
        mk("b1", "Beta", false),
        mk("a1", "Alpha", false),
        mk("b2", "Beta", false),
        mk("a2", "alpha", false),
        mk("c1", "custom", false),
        mk("blank", "   ", false),
    ];
    let refs: Vec<&ModelOption> = interleaved.iter().collect();
    let ordered: Vec<&str> = order_models_by_provider(&refs)
        .into_iter()
        .map(|m| m.id.as_str())
        .collect();
    assert_eq!(ordered, vec!["b1", "b2", "a1", "a2", "c1", "blank"]);

    assert_eq!(
        distinct_provider_counts(&interleaved, Some("ALPHA")),
        vec![
            ProviderCount {
                raw: "Beta".into(),
                label: "Beta".into(),
                count: 2,
            },
            ProviderCount {
                raw: "Alpha".into(),
                label: "Alpha".into(),
                count: 2,
            },
            ProviderCount {
                raw: "custom".into(),
                label: "Custom".into(),
                count: 1,
            },
        ]
    );
    assert_eq!(
        distinct_provider_counts(&interleaved, Some("stale-prov")).last(),
        Some(&ProviderCount {
            raw: "stale-prov".into(),
            label: "stale-prov".into(),
            count: 0,
        })
    );

    // Distinct providers at scale: order and counts stay exact.
    let many: Vec<ModelOption> = (0..2_000)
        .map(|i| mk(&format!("m-{i}"), &format!("prov-{i}"), i == 1_999))
        .collect();
    let many_refs: Vec<&ModelOption> = many.iter().collect();
    assert_eq!(order_models_by_provider(&many_refs).len(), 2_000);
    assert_eq!(distinct_provider_counts(&many, None).len(), 2_000);

    // Shared model_id with an explicit selection outside the rendered slice stays unselected.
    let mut state = ComposerState {
        model_id: "shared".into(),
        available_models: vec![
            mk("shared", "p1", false),
            mk("shared", "p2", false),
            mk("other", "p3", true),
        ],
        ..ComposerState::default()
    };
    let subset = [&state.available_models[0], &state.available_models[1]];
    assert_eq!(state.active_model_index_in(&subset), None);
    assert!(!state.is_model_selected_with(&state.available_models[0], true));
    assert!(state.is_model_selected_with(&state.available_models[0], false));
    state.available_models[2].is_selected = false;
    let subset = [&state.available_models[0], &state.available_models[1]];
    assert_eq!(state.active_model_index_in(&subset), Some(0));

    // Extreme cursor deltas wrap cleanly without overflow or panic.
    let mut cursor_state = sample_state();
    cursor_state.model_cursor = None;
    let _ = cursor_state.apply_action(ComposerAction::MoveModelCursor(isize::MIN));
    assert!(cursor_state.model_cursor.is_some_and(|i| i < 3));
    let _ = cursor_state.apply_action(ComposerAction::MoveModelCursor(isize::MAX));
    assert!(cursor_state.model_cursor.is_some_and(|i| i < 3));

    // Building the grouped model menu surface exercises chunk_by + precomputed selection.
    let handler: ActionHandler = Rc::new(|_, _, _| {});
    let _ = crate::menus::build_model_menu_surface(&state, &wings_ui::Theme::dark(), &handler);
}

#[test]
fn portal_placeholder_matches_default_and_agent_names() {
    assert_eq!(DEFAULT_PORTAL_PLACEHOLDER, "Ask Hermes anything");
    assert_eq!(ComposerState::default().placeholder, "Ask Hermes anything");
    assert_eq!(
        wings_i18n::generated::strings::COMPOSER_MESSAGE_HERMES,
        "Message Hermes"
    );
    for raw in ["", "   ", "\t\n", "default", "DEFAULT", "  Default  "] {
        assert_eq!(
            portal_placeholder(raw),
            "Ask Hermes anything",
            "raw={raw:?}"
        );
    }
    assert_eq!(portal_placeholder("Atlas"), "Ask Atlas anything");
    assert_eq!(portal_placeholder("  Atlas \t"), "Ask Atlas anything");
}

#[test]
fn preview_dimensions_cap_rejects_bombs_and_invalid_headers() {
    use crate::attachments::{
        MAX_IMAGE_DIM, MAX_IMAGE_PIXELS, decode_attachment_preview, parse_preview_dimensions,
        preview_dimensions_allowed,
    };
    use gpui::ImageFormat as F;

    assert_eq!(MAX_IMAGE_DIM, 16_384);
    assert_eq!(MAX_IMAGE_PIXELS, 64 * 1024 * 1024);

    let png = |w: u32, h: u32| {
        let mut b = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\0\0\0\0\0".to_vec();
        b[16..20].copy_from_slice(&w.to_be_bytes());
        b[20..24].copy_from_slice(&h.to_be_bytes());
        b
    };

    let (dim, parse, dec) = (
        preview_dimensions_allowed,
        parse_preview_dimensions,
        decode_attachment_preview,
    );
    let gif_bomb = b"GIF89a\xff\xff\xff\xff";
    assert_eq!(parse(F::Gif, gif_bomb), Some((65_535, 65_535)));
    assert!(!dim(F::Gif, gif_bomb) && dec(F::Gif, gif_bomb).is_none());
    let png_bomb = png(10_000, 10_000);
    assert!(!dim(F::Png, &png_bomb) && dec(F::Png, &png_bomb).is_none());
    assert!(dim(F::Png, &png(16_384, 4_096)) && !dim(F::Png, &png(16_384, 4_097)));
    assert!(!dim(F::Png, &png(16_385, 1)) && !dim(F::Png, &png(0, 1)) && !dim(F::Png, &png(1, 0)));
    assert!(!dim(F::Gif, b"GIF87a\0\0\x01\0") && dim(F::Gif, b"GIF87a\x01\0\x02\0"));
    // 8192x8192 == 64 Mi pixels (accepted for VP8X and VP8L); 8192x8193 exceeds cap.
    let webp_vp8x_ok = b"RIFF\x16\0\0\0WEBPVP8X\x0a\0\0\0\0\0\0\0\xff\x1f\0\xff\x1f\0";
    let webp_vp8x_over = b"RIFF\x16\0\0\0WEBPVP8X\x0a\0\0\0\0\0\0\0\xff\x1f\0\0\x20\0";
    let webp_vp8l_ok = b"RIFF\x11\0\0\0WEBPVP8L\x05\0\0\0\x2f\xff\xdf\xff\x07";
    let webp_vp8_ok = b"RIFF\x16\0\0\0WEBPVP8 \x0a\0\0\0\0\0\0\x9d\x01\x2a\x10\0\x08\0";
    let webp_vp8_inter = b"RIFF\x16\0\0\0WEBPVP8 \x0a\0\0\0\x01\0\0\x9d\x01\x2a\x10\0\x08\0";
    assert_eq!(parse(F::Webp, webp_vp8x_ok), Some((8_192, 8_192)));
    assert!(dim(F::Webp, webp_vp8x_ok) && !dim(F::Webp, webp_vp8x_over));
    assert_eq!(parse(F::Webp, webp_vp8l_ok), Some((8_192, 8_192)));
    assert!(dim(F::Webp, webp_vp8l_ok));
    assert_eq!(parse(F::Webp, webp_vp8_ok), Some((16, 8)));
    assert!(!dim(F::Webp, webp_vp8_inter));
    let jpeg_ok = [0xff, 0xd8, 0xff, 0xc0, 0, 7, 8, 0, 8, 0, 16];
    let jpeg_bomb = [0xff, 0xd8, 0xff, 0xc0, 0, 7, 8, 0x27, 0x10, 0x27, 0x10];
    let jpeg_zero = [0xff, 0xd8, 0xff, 0xc0, 0, 7, 8, 0, 0, 0, 16];
    assert_eq!(parse(F::Jpeg, &jpeg_ok), Some((16, 8)));
    assert!(dim(F::Jpeg, &jpeg_ok) && !dim(F::Jpeg, &jpeg_bomb) && !dim(F::Jpeg, &jpeg_zero));
    assert!(!dim(F::Jpeg, &[0xff, 0xd8, 0xff, 0x00, 0xff, 0xd9]));
    for fmt in [F::Png, F::Gif, F::Jpeg, F::Webp, F::Svg, F::Pnm] {
        assert!(!dim(fmt, b"headerless-garbage") && dec(fmt, b"headerless-garbage").is_none());
    }
    let mut bad_ihdr = png(1, 1);
    bad_ihdr[11] = 12;
    assert!(!dim(F::Png, &bad_ihdr));
}

#[test]
fn decode_preview_rejects_animated_gif_webp_and_byte_budget_bombs() {
    use crate::attachments::{decode_attachment_preview, preview_budget_allowed};
    use gpui::ImageFormat as F;

    // Static PNG > 64 MiB BGRA (4097x4096) rejected; 4096x4096 within budget.
    let png = |w: u32, h: u32| {
        let mut b = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\0\0\0\0\0".to_vec();
        b[16..20].copy_from_slice(&w.to_be_bytes());
        b[20..24].copy_from_slice(&h.to_be_bytes());
        b
    };
    assert!(preview_budget_allowed(F::Png, &png(4_096, 4_096)));
    assert!(!preview_budget_allowed(F::Png, &png(4_097, 4_096)));
    assert!(decode_attachment_preview(F::Png, &png(4_097, 4_096)).is_none());

    // 2048x2048 GIF: 1 frame = 16 MiB (ok), 2 frames = 32 MiB > 16 MiB (rejected).
    let gif1 = b"GIF89a\0\x08\0\x08\0\0\0,\0\0\0\0\x01\0\x01\0\0\x02\0;";
    assert!(preview_budget_allowed(F::Gif, gif1));
    let mut gif2 = gif1[..gif1.len() - 1].to_vec();
    gif2.extend_from_slice(b",\0\0\0\0\x01\0\x01\0\0\x02\0;");
    assert!(!preview_budget_allowed(F::Gif, &gif2));
    assert!(decode_attachment_preview(F::Gif, &gif2).is_none());
    // 1x1 logical screen GIF carrying a 65535x65535 image descriptor is rejected.
    let gif_big_frame = b"GIF89a\x01\0\x01\0\0\0\0,\0\0\0\0\xff\xff\xff\xff\0\x02\0;";
    assert!(!preview_budget_allowed(F::Gif, gif_big_frame));
    assert!(decode_attachment_preview(F::Gif, gif_big_frame).is_none());

    // WebP VP8X animated 2048x2048: 1 ANMF = 16 MiB (ok), 2 ANMF = 32 MiB (rejected).
    let webp_vp8x = |w: u32, h: u32, flags: u8, tail: &[u8]| {
        let mut b = b"RIFF\0\0\0\0WEBPVP8X\x0a\0\0\0".to_vec();
        b.extend_from_slice(&[flags, 0, 0, 0]);
        b.extend_from_slice(&(w - 1).to_le_bytes()[..3]);
        b.extend_from_slice(&(h - 1).to_le_bytes()[..3]);
        b.extend_from_slice(tail);
        let riff = (b.len() - 8) as u32;
        b[4..8].copy_from_slice(&riff.to_le_bytes());
        b
    };
    const ANMF_1X1: &[u8] =
        b"ANMF\x1e\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0VP8L\x05\0\0\0\x2f\0\0\0\0\0";
    let mut tail = b"ANIM\x06\0\0\0\0\0\0\0\0\0".to_vec();
    tail.extend_from_slice(ANMF_1X1);
    let (ok, dec) = (preview_budget_allowed, decode_attachment_preview);
    assert!(ok(F::Webp, &webp_vp8x(2_048, 2_048, 0x02, &tail)));
    tail.extend_from_slice(ANMF_1X1);
    let wp2 = webp_vp8x(2_048, 2_048, 0x02, &tail);
    assert!(!ok(F::Webp, &wp2) && dec(F::Webp, &wp2).is_none());
    // 1x1 static VP8X wrapping a 16383x16383 VP8 chunk is rejected.
    let vp8_big = b"VP8 \x0a\0\0\0\0\0\0\x9d\x01\x2a\xff\x3f\xff\x3f";
    let wp_vp8_bomb = webp_vp8x(1, 1, 0x00, vp8_big);
    assert!(!ok(F::Webp, &wp_vp8_bomb) && dec(F::Webp, &wp_vp8_bomb).is_none());
    // VP8X anim flag on 4096x4096 (64 MiB > 16 MiB) rejected even without ANMF.
    let wp_big = webp_vp8x(4_096, 4_096, 0x02, &[]);
    assert!(!ok(F::Webp, &wp_big) && dec(F::Webp, &wp_big).is_none());
    assert!(ok(F::Webp, &webp_vp8x(4_096, 4_096, 0x00, &[])));
}

#[test]
fn model_picker_normalizes_provider_grouping_case_and_whitespace() {
    use crate::menus::model_picker::{distinct_provider_counts, order_models_by_provider};
    let mk = |id: &str, provider: &str| ModelOption {
        id: id.into(),
        display_name: id.into(),
        provider: provider.into(),
        context_label: String::new(),
        is_selected: false,
        badge: None,
    };
    let models = vec![
        mk("m1", "OpenAI"),
        mk("m2", "Anthropic"),
        mk("m3", "openai"),
        mk("m4", " openai "),
        mk("m5", "ANTHROPIC"),
    ];
    let refs: Vec<&ModelOption> = models.iter().collect();
    let ordered = order_models_by_provider(&refs);
    let ids: Vec<&str> = ordered.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, vec!["m1", "m3", "m4", "m2", "m5"]);
    let groups = ordered
        .chunk_by(|a, b| a.provider.trim().eq_ignore_ascii_case(b.provider.trim()))
        .count();
    assert_eq!(groups, 2);
    assert_eq!(distinct_provider_counts(&models, None).len(), 2);
}
