//! Unit tests for [`crate::menus`] popover surfaces and active-row highlighting.

use super::*;
use crate::model::{EffortLevel, EffortOption, ModelOption};

fn noop_handler() -> ActionHandler {
    Rc::new(|_, _, _| {})
}

fn model_opt(
    id: &str,
    name: &str,
    prov: &str,
    ctx: &str,
    sel: bool,
    b: Option<&str>,
) -> ModelOption {
    let (id, display_name, provider) = (id.into(), name.into(), prov.into());
    ModelOption {
        id,
        display_name,
        provider,
        context_label: ctx.into(),
        is_selected: sel,
        badge: b.map(str::to_owned),
    }
}

fn sample_models() -> Vec<ModelOption> {
    let (m, pro, pn) = (model_opt, "mock/reasoning-pro", "Mock Reasoning Pro");
    vec![
        m("mock/fast", "Mock Fast", "mock", "128k", false, None),
        m(pro, pn, "mock", "200k", true, Some("Pro")),
        m(
            "custom/hermes-4",
            "Hermes 4 70B",
            "custom",
            "128k",
            false,
            None,
        ),
    ]
}

#[test]
fn effort_and_model_surfaces_respect_rim_and_width_rules() {
    let handler = noop_handler();
    let state = ComposerState {
        model_display: "Mock Reasoning Pro".into(),
        effort_levels: vec![EffortLevel::Low, EffortLevel::Medium, EffortLevel::High],
        options: vec![EffortOption::Thinking(true)],
        ..ComposerState::default()
    };

    let one = Some(px(1.0).into());
    for theme in [Theme::dark(), Theme::light()] {
        let mut effort = build_effort_menu_surface(&state, &theme, &handler);
        let es = effort.style();
        let eb = &es.border_widths;
        assert_eq!([eb.top, eb.right, eb.bottom, eb.left], [one; 4]);
        assert_eq!(es.border_color, Some(theme.border_floating_menu()));
        let mut eh = build_effort_menu_heading("Effort · Mock Reasoning Pro", &theme);
        let (ehs, p4, p8) = (eh.style(), Some(px(4.0).into()), Some(px(8.0).into()));
        let (ep, et, p12) = (&ehs.padding, &ehs.text, Some(px(12.0).into()));
        assert!([ep.top, ep.bottom, ep.left, ep.right] == [p4, p4, p8, p8]);
        assert!(et.font_size == p12 && et.line_height == Some(px(16.0).into()));
        assert!(et.font_weight == Some(Theme::weight_medium()));
        assert_eq!(et.color, Some(theme.text_tertiary()));
        let mut model = build_model_menu_surface(&state, &theme, &handler);
        let ms = model.style();
        assert_eq!(ms.size.width, Some(px(MODEL_MENU_WIDTH).into()));
        assert_eq!(ms.max_size.width, Some(px(MODEL_FILTER_MAX_WIDTH).into()));
        let mb = &ms.border_widths;
        assert_eq!([mb.top, mb.right, mb.bottom, mb.left], [one; 4]);
        assert_eq!(ms.border_color, Some(theme.border_floating_menu()));
    }
}

#[test]
fn effort_surface_builds_without_options_section_when_empty() {
    let handler = noop_handler();
    let mut state = ComposerState {
        model_display: "Mock Model".into(),
        effort_levels: vec![EffortLevel::Low, EffortLevel::High],
        options: Vec::new(),
        ..ComposerState::default()
    };
    assert!(!state.has_options());
    let mut surface = build_effort_menu_surface(&state, &Theme::dark(), &handler);
    assert_eq!(surface.style().border_widths.top, Some(px(1.0).into()));
    state.options.push(EffortOption::Thinking(true));
    assert!(state.has_options());
    let mut with_options = build_effort_menu_surface(&state, &Theme::dark(), &handler);
    assert_eq!(with_options.style().border_widths.top, Some(px(1.0).into()));
}

#[test]
fn active_model_row_index_tracks_selection_and_filter_query() {
    let models = sample_models();
    let ordered: Vec<&ModelOption> = models.iter().collect();

    // Empty filter: highlights the selected model (`is_selected == true`).
    let mut state = ComposerState::default();
    assert_eq!(active_model_row_index(&state, &ordered), Some(1));
    assert_eq!(active_model_row_index(&state, &[]), None);

    // Non-empty filter: snaps keyboard highlight to index 0 even when another row is selected.
    state.model_filter = "mock".into();
    assert_eq!(active_model_row_index(&state, &ordered), Some(0));

    // Whitespace-only filter counts as empty.
    state.model_filter = "   ".into();
    assert_eq!(active_model_row_index(&state, &ordered), Some(1));

    // Matches `state.model_id` when no `is_selected` flag is set; returns `None` if unmatched.
    let mut unselected = sample_models();
    for model in &mut unselected {
        model.is_selected = false;
    }
    let ordered_unselected: Vec<&ModelOption> = unselected.iter().collect();
    state.model_filter.clear();
    assert_eq!(active_model_row_index(&state, &ordered_unselected), None);
    state.model_id = "custom/hermes-4".into();
    assert_eq!(active_model_row_index(&state, &ordered_unselected), Some(2));
}

#[test]
fn model_menu_row_applies_active_highlight_token_and_effort_row_stays_clear() {
    let (models, h) = (sample_models(), noop_handler());
    let p16 = Some(px(16.0).into());
    let pm2 = Some(px(-2.0).into());
    let p4 = Some(px(4.0).into());
    for t in [
        Theme::dark(),
        Theme::light(),
        Theme::noir_dark(),
        Theme::mono_light(),
    ] {
        let ab = t.token_color(
            "ui-control-active-background",
            colors::UI_CONTROL_ACTIVE_BACKGROUND,
        );
        let ink = t.token_color("portal-raw-ink-90", colors::PORTAL_RAW_INK_90);
        let bdr = t.token_color("ui-stroke-secondary", colors::UI_STROKE_SECONDARY);
        let mut r1 = build_model_menu_row(1, &models[1], true, true, &["Med"], &t, &h);
        let s1 = r1.style();
        assert!(s1.background == Some(ab.into()) && s1.min_size.height == Some(px(36.0).into()));
        assert_eq!(s1.text.line_height, Some(relative(MODEL_ROW_LINE_HEIGHT)));
        assert_eq!(
            s1.corner_radii.top_left,
            Some(px(radius::PORTAL_RADIUS_CONTROL).into())
        );
        assert_eq!(s1.text.color, Some(ink));
        let mut r2 = build_model_menu_row(0, &models[0], false, true, &[], &t, &h);
        let mut r3 = build_model_menu_row(0, &models[0], false, false, &[], &t, &h);
        assert!(r2.style().background == Some(ab.into()) && r3.style().background.is_none());
        let mut star = build_model_star_slot();
        let ss = star.style();
        assert_eq!([ss.size.width, ss.size.height], [p16; 2]);
        assert_eq!([ss.margin.left, ss.margin.right], [pm2; 2]);
        let mut chip = build_model_setting_chip("Med", &t);
        let cs = chip.style();
        assert_eq!([cs.padding.left, cs.padding.right], [p4; 2]);
        assert!(cs.border_widths.top == Some(px(1.0).into()) && cs.border_color == Some(bdr));
        assert!(
            cs.text.color == Some(t.text_tertiary()) && cs.text.font_size == Some(px(12.0).into())
        );
        assert_eq!(cs.text.line_height, Some(relative(MODEL_ROW_LINE_HEIGHT)));
        let mut eff = menu_row(("effort-choice", 0usize), "Medium", None, true, &t);
        assert_eq!(eff.style().background, None);
    }
    use EffortOption as EO;
    let mut st = ComposerState {
        effort_label: "Medium".into(),
        effort_levels: vec![EffortLevel::Medium],
        options: vec![EO::Thinking(true), EO::Fast(true), EO::Daybreak(true)],
        ..Default::default()
    };
    assert_eq!(model_row_settings(&st, true), ["Fast", "Daybreak", "Med"]);
    assert!(model_row_settings(&st, false).is_empty());
    st.options.push(EO::Ultrafast(true));
    st.effort_label = "…".into();
    assert_eq!(model_row_settings(&st, true), ["Ultrafast", "Daybreak"]);
    assert!(model_row_settings(&ComposerState::default(), true).is_empty());
}

#[test]
fn more_menu_toggles_voice_prefs_and_wires_click_handlers() {
    use crate::more_menu::{build_more_checkbox, build_more_menu_surface};
    use gpui::IntoElement;

    let mut state = ComposerState {
        open_menu: ComposerMenu::More,
        effort_levels: vec![EffortLevel::Low, EffortLevel::High],
        ..ComposerState::default()
    };
    assert!(!state.speak_replies);
    assert!(!state.wake_word_enabled);

    assert!(state.apply_action(ComposerAction::ToggleSpeakReplies));
    assert!(state.speak_replies);
    assert_eq!(state.open_menu, ComposerMenu::More);
    assert!(state.apply_action(ComposerAction::ToggleSpeakReplies));
    assert!(!state.speak_replies);

    assert!(state.apply_action(ComposerAction::ToggleWakeWord));
    assert!(state.wake_word_enabled);
    assert_eq!(state.open_menu, ComposerMenu::More);
    assert!(state.apply_action(ComposerAction::ToggleWakeWord));
    assert!(!state.wake_word_enabled);

    // Checked rows render with brand fill; unchecked rows render bordered without fill.
    for theme in [Theme::dark(), Theme::light()] {
        let mut off = build_more_checkbox(false, &theme);
        assert_eq!(off.style().background, None);
        assert_eq!(off.style().border_widths.top, Some(px(1.0).into()));
        let _ = off.into_any_element();

        let mut on = build_more_checkbox(true, &theme);
        assert_eq!(on.style().background, Some(theme.brand().into()));
        assert_eq!(on.style().border_widths.top, None);
        let _ = on.into_any_element();

        let mut enabled = state.clone();
        enabled.speak_replies = true;
        enabled.wake_word_enabled = true;
        let handler = noop_handler();
        let surface = build_more_menu_surface(&enabled, &theme, &handler);
        // dismiss + Change model + Wake word + Read replies aloud + Effort + Voice settings = 6 (+1).
        assert_eq!(Rc::strong_count(&handler), 7);
        let _ = surface.into_any_element();
    }

    // Voice settings dismisses the open menu and is a no-op when already closed.
    assert!(state.apply_action(ComposerAction::OpenVoiceSettings));
    assert_eq!(state.open_menu, ComposerMenu::None);
    assert!(!state.apply_action(ComposerAction::OpenVoiceSettings));
}

#[test]
fn model_picker_cursor_navigation_selection_and_footer_actions() {
    use gpui::{CursorStyle, Keystroke, Modifiers};

    let mut state = ComposerState {
        open_menu: ComposerMenu::Model,
        available_models: vec![
            model_opt("alpha/1", "Alpha One", "alpha", "128k", false, None),
            model_opt("beta/1", "Beta One", "beta", "128k", false, None),
            model_opt("alpha/2", "Alpha Two", "alpha", "200k", true, None),
        ],
        model_id: "alpha/2".into(),
        ..ComposerState::default()
    };

    // Provider-grouped order is [alpha/1 (0), alpha/2 (1, selected), beta/1 (2)].
    let ordered = state.ordered_filtered_models();
    assert_eq!(active_model_row_index(&state, &ordered), Some(1));
    assert!(!state.apply_action(ComposerAction::MoveModelCursor(0)));

    assert!(state.apply_action(ComposerAction::MoveModelCursor(1)));
    assert_eq!(state.model_cursor, Some(2));
    // Wraps from last back to first.
    assert!(state.apply_action(ComposerAction::MoveModelCursor(1)));
    assert_eq!(state.model_cursor, Some(0));
    // Wraps from first back to last.
    assert!(state.apply_action(ComposerAction::MoveModelCursor(-1)));
    assert_eq!(state.model_cursor, Some(2));
    // Extreme deltas never overflow.
    let _ = state.apply_action(ComposerAction::MoveModelCursor(isize::MIN));
    assert!(state.model_cursor.is_some_and(|i| i < 3));

    // Explicit cursor is reflected in active_model_row_index and cleared on filter change.
    state.model_cursor = Some(0);
    assert_eq!(
        active_model_row_index(&state, &state.ordered_filtered_models()),
        Some(0)
    );
    assert!(state.apply_action(ComposerAction::SetModelFilter("alpha".into())));
    assert_eq!(state.model_cursor, None);
    assert!(state.apply_action(ComposerAction::MoveModelCursor(1)));
    assert_eq!(state.model_cursor, Some(1));

    // Out-of-bounds cursor (e.g. external filter mutation) falls back safely.
    state.model_cursor = Some(99);
    assert_eq!(
        active_model_row_index(&state, &state.ordered_filtered_models()),
        Some(0)
    );

    // SelectActiveModel picks alpha/1 (index 0 under "alpha" filter), clears filter/cursor, closes.
    assert!(state.apply_action(ComposerAction::SelectActiveModel));
    assert_eq!(state.model_id, "alpha/1");
    assert_eq!(state.model_display, "Alpha One");
    assert!(state.model_filter.is_empty());
    assert_eq!(state.model_cursor, None);
    assert_eq!(state.open_menu, ComposerMenu::None);

    // Unselected list: Down -> 0, Up -> len - 1.
    let mut none_sel = ComposerState {
        available_models: sample_models(),
        ..ComposerState::default()
    };
    for m in &mut none_sel.available_models {
        m.is_selected = false;
    }
    assert!(!none_sel.apply_action(ComposerAction::SelectActiveModel));
    assert!(none_sel.apply_action(ComposerAction::MoveModelCursor(1)));
    assert_eq!(none_sel.model_cursor, Some(0));
    none_sel.model_cursor = None;
    assert!(none_sel.apply_action(ComposerAction::MoveModelCursor(-1)));
    assert_eq!(none_sel.model_cursor, Some(2));

    // Empty and single-item lists.
    let mut empty = ComposerState {
        model_cursor: Some(1),
        ..ComposerState::default()
    };
    assert!(empty.apply_action(ComposerAction::MoveModelCursor(1)));
    assert_eq!(empty.model_cursor, None);
    assert!(!empty.apply_action(ComposerAction::MoveModelCursor(1)));
    assert!(!empty.apply_action(ComposerAction::SelectActiveModel));

    let mut single = ComposerState {
        available_models: vec![sample_models()[1].clone()],
        ..ComposerState::default()
    };
    assert!(!single.apply_action(ComposerAction::MoveModelCursor(1)));

    // OpenModelSettings dismisses menu; ToggleMenu and DismissMenu clear cursor.
    none_sel.open_menu = ComposerMenu::Model;
    none_sel.model_cursor = Some(1);
    assert!(none_sel.apply_action(ComposerAction::OpenModelSettings));
    assert_eq!(none_sel.open_menu, ComposerMenu::None);
    assert_eq!(none_sel.model_cursor, None);
    assert!(!none_sel.apply_action(ComposerAction::OpenModelSettings));

    none_sel.open_menu = ComposerMenu::Model;
    none_sel.model_cursor = Some(2);
    assert!(none_sel.apply_action(ComposerAction::DismissMenu));
    assert_eq!(none_sel.model_cursor, None);

    // Add custom model and Edit models rows are pointer-clickable and attach handlers.
    let handler = noop_handler();
    for (id, glyph, label) in [
        (
            "composer-model-add-custom",
            Icon::Plus,
            strings::MODEL_PICKER_ADD_CUSTOM_MODEL_ACTION,
        ),
        (
            "composer-model-edit",
            Icon::Settings,
            strings::SHELL_MODEL_MENU_EDIT_MODELS,
        ),
    ] {
        let mut row = build_model_footer_row(
            id,
            glyph,
            label,
            Some(ComposerAction::OpenModelSettings),
            &Theme::dark(),
            &handler,
        );
        assert_eq!(row.style().mouse_cursor, Some(CursorStyle::PointingHand));
        assert_eq!(Rc::strong_count(&handler), 2);
        drop(row);
    }
    let footer_h = noop_handler();
    let footer = build_model_menu_footer(&Theme::dark(), &footer_h);
    assert_eq!(Rc::strong_count(&footer_h), 4);
    drop(footer);

    let stroke = |k: &str, m| Keystroke {
        modifiers: m,
        key: k.to_owned(),
        key_char: None,
    };
    let nav = |k, m| model_menu_key_action(&stroke(k, m), "", false, false);
    let (none, cmd) = (
        Modifiers::none(),
        Modifiers {
            platform: true,
            ..Modifiers::none()
        },
    );
    assert_eq!(nav("up", none), Some(ComposerAction::MoveModelCursor(-1)));
    assert_eq!(nav("down", none), Some(ComposerAction::MoveModelCursor(1)));
    assert_eq!(nav("enter", none), Some(ComposerAction::SelectActiveModel));
    assert_eq!(nav("escape", none), Some(ComposerAction::DismissMenu));
    assert_eq!(nav("up", cmd), None);
    assert_eq!(nav("a", none), None);
}

#[test]
fn model_picker_key_editing_shortcuts_and_staged_escape() {
    use gpui::{Keystroke, Modifiers};

    let ks = |key: &str, ch: Option<&str>, modifiers: Modifiers| Keystroke {
        modifiers,
        key: key.to_owned(),
        key_char: ch.map(str::to_owned),
    };
    let cmd = Modifiers {
        platform: true,
        ..Modifiers::none()
    };
    let ctrl = Modifiers {
        control: true,
        ..Modifiers::none()
    };
    let alt = Modifiers {
        alt: true,
        ..Modifiers::none()
    };

    let act = |k, c, m, f, s, o| model_menu_key_action(&ks(k, c, m), f, s, o);
    let set = |s: &str| Some(ComposerAction::SetModelFilter(s.into()));
    let esc = || Some(ComposerAction::DismissMenu);
    let none = Modifiers::none();
    let cases = [
        ("q", Some("q"), none, "", false, false, set("q")),
        ("3", Some("3"), none, "qwen", false, false, set("qwen3")),
        ("space", None, none, "qwen3", false, false, set("qwen3 ")),
        ("tab", Some("\t"), none, "a", false, false, None),
        ("backspace", None, none, "ab", false, false, set("a")),
        ("backspace", None, none, "", false, false, set("")),
        ("backspace", None, cmd, "qwen 3", false, false, set("")),
        ("u", None, cmd, "qwen 3", false, false, set("")),
        ("u", None, ctrl, "qwen 3", false, false, set("")),
        (
            "backspace",
            None,
            alt,
            "qwen3.8-flash",
            false,
            false,
            set("qwen3.8"),
        ),
        (
            "a",
            None,
            cmd,
            "qwen",
            false,
            false,
            Some(ComposerAction::SelectAllModelFilter),
        ),
        ("g", Some("g"), none, "qwen", true, false, set("g")),
        ("backspace", None, none, "qwen", true, false, set("")),
        (
            "escape",
            None,
            none,
            "qwen",
            false,
            true,
            Some(ComposerAction::ToggleModelFilter),
        ),
        ("escape", None, none, "qwen", false, false, esc()),
        ("escape", None, none, "", false, false, esc()),
        ("k", None, cmd, "", false, false, None),
        (",", None, cmd, "a", false, false, None),
        ("x", Some("x"), alt, "", false, false, None),
    ];
    for (k, c, m, f, s, o, expected) in cases {
        assert_eq!(act(k, c, m, f, s, o), expected, "{k} on {f:?}");
    }
}

#[test]
fn model_picker_search_folding_matches_separators_and_provider_labels() {
    use wings_protocol::core::model_label::fold_model_search;

    assert_eq!(fold_model_search("qwen3.8-flash"), "qwen3 8 flash");
    assert_eq!(fold_model_search("GPT-9.3-sample"), "gpt 9 3 sample");
    assert_eq!(
        fold_model_search("openai/gpt_5.1  pro"),
        "openai gpt 5 1 pro"
    );

    let mk = |id, name, provider| model_opt(id, name, provider, "", false, None);
    let mut state = ComposerState {
        available_models: vec![
            mk("qwen/qwen3.8-flash", "Qwen3.8 Flash", "OpenRouter"),
            mk("openai/gpt-9.3-sample", "GPT-9.3-sample", "OpenAI"),
            mk("local/hermes_4_70b", "Hermes 4 70B", "custom"),
        ],
        ..ComposerState::default()
    };

    let ids = |s: &mut ComposerState, q: &str| -> Vec<String> {
        s.model_filter = q.into();
        s.filtered_models()
            .into_iter()
            .map(|m| m.id.clone())
            .collect()
    };

    assert_eq!(ids(&mut state, "qwen3 8"), vec!["qwen/qwen3.8-flash"]);
    assert_eq!(ids(&mut state, "qwen3.8-flash"), vec!["qwen/qwen3.8-flash"]);
    assert_eq!(ids(&mut state, "gpt 9 3"), vec!["openai/gpt-9.3-sample"]);
    assert_eq!(
        ids(&mut state, "openai gpt 9"),
        vec!["openai/gpt-9.3-sample"]
    );
    assert_eq!(ids(&mut state, "hermes 4 70b"), vec!["local/hermes_4_70b"]);
    assert_eq!(ids(&mut state, "Custom"), vec!["local/hermes_4_70b"]);
    assert_eq!(ids(&mut state, "   ").len(), 3);
    assert!(ids(&mut state, "!!!").is_empty());
    assert!(ids(&mut state, "...").is_empty());
    assert!(ids(&mut state, "///").is_empty());
    assert_eq!(ids(&mut state, "/").len(), 3);
    assert_eq!(
        ids(&mut state, "sample openai"),
        vec!["openai/gpt-9.3-sample"]
    );
    state
        .available_models
        .push(mk("gemini-4", "Gemini 4", "google-ai-ultra"));
    assert_eq!(ids(&mut state, "/").len(), 3);
    assert_eq!(ids(&mut state, "ultra plan"), vec!["gemini-4"]);
}

#[test]
fn model_picker_provider_filter_toggle_combine_and_clear() {
    use super::model_picker::{ProviderCount, distinct_provider_counts};

    let mut state = ComposerState {
        open_menu: ComposerMenu::Model,
        available_models: sample_models(),
        ..ComposerState::default()
    };
    assert_eq!(state.model_provider_filter, None);
    assert!(!state.model_filter_open);
    assert!(!state.model_filter_selected);

    assert_eq!(
        distinct_provider_counts(&state.available_models, None),
        vec![
            ProviderCount {
                raw: "mock".into(),
                label: "mock".into(),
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
        distinct_provider_counts(&state.available_models, Some("stale")).len(),
        3
    );

    // Toggle popover open, then reset on close/switch/select.
    assert!(state.apply_action(ComposerAction::ToggleModelFilter));
    assert!(state.model_filter_open);
    assert!(state.apply_action(ComposerAction::ToggleMenu(ComposerMenu::Effort)));
    assert!(!state.model_filter_open);
    assert!(state.apply_action(ComposerAction::ToggleMenu(ComposerMenu::Model)));
    assert!(state.apply_action(ComposerAction::ToggleModelFilter));
    assert!(state.apply_action(ComposerAction::DismissMenu));
    assert!(!state.model_filter_open);

    // Selecting a provider closes the popover, resets active index to 0, and filters.
    state.open_menu = ComposerMenu::Model;
    state.model_cursor = Some(2);
    state.model_filter_open = true;
    assert!(
        state.apply_action(ComposerAction::SetModelProviderFilter(Some(
            "  custom  ".into()
        )))
    );
    assert_eq!(state.model_provider_filter.as_deref(), Some("custom"));
    assert!(!state.model_filter_open);
    assert_eq!(state.model_cursor, None);
    let ordered = state.ordered_filtered_models();
    assert_eq!(ordered.len(), 1);
    assert_eq!(ordered[0].id, "custom/hermes-4");
    assert_eq!(active_model_row_index(&state, &ordered), Some(0));

    // Combining provider + text search (case-insensitive provider match).
    assert!(state.apply_action(ComposerAction::SetModelProviderFilter(Some("MOCK".into()))));
    assert!(state.apply_action(ComposerAction::SetModelFilter("reasoning pro".into())));
    let combined = state.filtered_models();
    assert_eq!(combined.len(), 1);
    assert_eq!(combined[0].id, "mock/reasoning-pro");

    // Non-matching combo + SelectAll + ClearModelFilters.
    assert!(state.apply_action(ComposerAction::SetModelFilter("hermes".into())));
    assert!(state.filtered_models().is_empty());
    assert!(state.apply_action(ComposerAction::SelectAllModelFilter));
    assert!(state.model_filter_selected);
    assert!(!state.apply_action(ComposerAction::SelectAllModelFilter));
    assert!(state.apply_action(ComposerAction::ClearModelFilters));
    assert!(state.model_filter.is_empty());
    assert_eq!(state.model_provider_filter, None);
    assert!(!state.model_filter_open);
    assert!(!state.model_filter_selected);
    assert_eq!(state.filtered_models().len(), 3);
    assert!(!state.apply_action(ComposerAction::ClearModelFilters));

    // Blank provider normalizes to None; SelectModel clears filter_open & selection.
    assert!(state.apply_action(ComposerAction::SetModelProviderFilter(Some("mock".into()))));
    assert!(state.apply_action(ComposerAction::SetModelProviderFilter(Some("   ".into()))));
    assert_eq!(state.model_provider_filter, None);
    state.model_filter_open = true;
    state.model_filter = "mock".into();
    state.model_filter_selected = true;
    assert!(state.apply_action(ComposerAction::SelectModel("mock/fast".into())));
    assert!(!state.model_filter_open);
    assert!(!state.model_filter_selected);
    assert!(state.model_filter.is_empty());
    assert!(!state.apply_action(ComposerAction::SelectAllModelFilter));
}

#[test]
fn model_picker_renders_interactive_header_popover_and_empty_state() {
    use super::model_picker::{build_model_filter_trigger, build_provider_filter_popover};
    use gpui::{CursorStyle, IntoElement};

    for theme in [Theme::dark(), Theme::light()] {
        let mut state = ComposerState {
            open_menu: ComposerMenu::Model,
            available_models: sample_models(),
            ..ComposerState::default()
        };

        // Idle filter trigger attaches click handler and uses pointer cursor.
        let trig_h = noop_handler();
        let mut idle = build_model_filter_trigger(&state, None, &theme, &trig_h);
        assert_eq!(Rc::strong_count(&trig_h), 2);
        assert_eq!(idle.style().mouse_cursor, Some(CursorStyle::PointingHand));
        assert_eq!(idle.style().background, Some(theme.transparent().into()));
        let _ = idle.into_any_element();

        // Active provider filter highlights trigger with brand toggle tint.
        state.model_provider_filter = Some("custom".into());
        let active_h = noop_handler();
        let mut active = build_model_filter_trigger(&state, None, &theme, &active_h);
        assert_eq!(
            active.style().background,
            Some(theme.control_toggled().into())
        );
        assert_eq!(active.style().text.color, Some(theme.text_brand()));
        let _ = active.into_any_element();

        // Header wires Filter (+1), clear button (+1) when typed, and search close (+1) when open.
        let hdr_refs = |s: &ComposerState| {
            let h = noop_handler();
            let _ = model_picker::build_model_menu_header(s, None, &theme, &h).into_any_element();
            Rc::strong_count(&h)
        };
        assert_eq!(hdr_refs(&state), 2);
        state.model_filter = "mock".into();
        assert_eq!(hdr_refs(&state), 3);

        // Provider popover renders All providers + 2 distinct providers (3 handlers).
        state.model_filter_open = true;
        let pop_h = noop_handler();
        let _ = build_provider_filter_popover(&state, None, &theme, &pop_h).into_any_element();
        assert_eq!(Rc::strong_count(&pop_h), 4);
        assert_eq!(hdr_refs(&state), 4);

        let surf_h = noop_handler();
        let mut surf = build_model_menu_surface(&state, &theme, &surf_h);
        assert_eq!(surf.style().size.width, Some(px(MODEL_MENU_WIDTH).into()));
        assert!(Rc::strong_count(&surf_h) > 6);
        let _ = surf.into_any_element();

        for (filtered, expected) in [(true, 2), (false, 1)] {
            let h = noop_handler();
            let _ = build_model_empty_state(filtered, None, &theme, &h).into_any_element();
            assert_eq!(Rc::strong_count(&h), expected);
        }

        // Blank display_name falls back to raw model id.
        let mut blank = sample_models()[0].clone();
        blank.display_name = "   ".into();
        assert_eq!(model_row_label(&blank), "mock/fast");
        blank.display_name = "Mock Fast".into();
        assert_eq!(model_row_label(&blank), "Mock Fast");
    }
}

#[test]
fn model_picker_header_and_filter_trigger_match_portal_tokens() {
    use super::model_picker as mp;
    use gpui::{IntoElement, size};

    fn p<T: From<Pixels>>(v: f32) -> Option<T> {
        Some(px(v).into())
    }
    assert_eq!(mp::SEARCH_CARET_WIDTH_PX, 1.0);
    assert_eq!(mp::SEARCH_CARET_HEIGHT_PX, 16.0);
    assert_eq!(mp::SEARCH_FOCUS_RING_OUTSET_PX, 3.0);
    assert_eq!(mp::SEARCH_FOCUS_RING_RADIUS_PX, 11.0);
    assert!(!mp::show_filter_caret(false) && mp::show_filter_caret(true));
    let ring = Bounds::new(point(px(853.0), px(508.0)), size(px(286.0), px(40.0)))
        .dilate(px(mp::SEARCH_FOCUS_RING_OUTSET_PX));
    assert_eq!(ring.origin, point(px(850.0), px(505.0)));
    assert_eq!(ring.size, size(px(292.0), px(46.0)));

    for theme in [Theme::dark(), Theme::light()] {
        let ink_10 = theme.token_color("portal-raw-ink-10", colors::PORTAL_RAW_INK_10);
        let ink_90 = theme.token_color("portal-raw-ink-90", colors::PORTAL_RAW_INK_90);
        let (h, tr) = (noop_handler(), Some(theme.transparent().into()));
        let mut caret = mp::build_search_caret(None, theme.focus_ring());
        assert_eq!(caret.style().size.width, p(0.0));
        assert_eq!(caret.style().size.height, p(16.0));
        let _ = caret.into_any_element();

        for (open_menu, model_filter_open, q) in [
            (ComposerMenu::Model, false, ""),
            (ComposerMenu::Model, false, "hermes"),
            (ComposerMenu::Model, true, ""),
            (ComposerMenu::None, false, ""),
        ] {
            let mut st = ComposerState {
                open_menu,
                model_filter_open,
                ..Default::default()
            };
            st.model_filter = q.into();
            let mut sb = mp::build_model_search_box(&st, None, None, &theme, &h);
            let s = sb.style();
            assert_eq!(s.border_widths.top, p(1.0));
            assert_eq!(s.border_color, Some(ink_10));
            assert_ne!(s.border_color, Some(theme.focus_ring()));
            assert_ne!(s.border_color, Some(theme.brand()));
            assert_eq!(s.background, tr.clone());
            assert_eq!(s.size.height, p(40.0));
            assert_eq!((s.padding.left, s.padding.right), (p(10.0), p(10.0)));
            assert_eq!(s.corner_radii.top_left, p(radius::PORTAL_RADIUS_FLOATING));
            let _ = sb.into_any_element();
        }

        let mut st = ComposerState {
            open_menu: ComposerMenu::Model,
            available_models: sample_models(),
            ..ComposerState::default()
        };
        let mut rest = mp::build_model_filter_trigger(&st, None, &theme, &h);
        let rs = rest.style();
        assert_eq!((rs.background.clone(), rs.border_color), (tr, Some(ink_10)));
        assert_eq!(
            (rs.border_widths.top, rs.text.color),
            (p(1.0), Some(ink_90))
        );
        assert_eq!((rs.size.height, rs.min_size.width), (p(40.0), p(96.0)));
        assert_eq!(rs.padding.left, p(10.0));
        let _ = rest.into_any_element();

        st.model_filter_open = true;
        let mut open = mp::build_model_filter_trigger(&st, None, &theme, &h);
        assert_eq!(open.style().background, Some(ink_10.into()));
        assert_eq!(open.style().border_color, Some(ink_10));
        let _ = open.into_any_element();

        let mut bar = mp::build_model_menu_header(&st, None, &theme, &h);
        assert_eq!(bar.style().background, Some(theme.floating().into()));
        assert_eq!(
            (bar.style().padding.top, bar.style().gap.width),
            (p(8.0), p(8.0))
        );
        let _ = bar.into_any_element();
    }
}

#[test]
fn resting_composer_geometry_constants_remain_unchanged() {
    use crate::status_stack::CODING_ROW_MIN_HEIGHT_PX;
    use crate::view::{
        COMPOSER_EDGE_HEIGHT_PX, COMPOSER_EDITOR_MIN_HEIGHT_PX, COMPOSER_MIN_HEIGHT_PX,
        COMPOSER_SURFACE_PAD_PX,
    };

    // 1px top border + 7px pad + 36px editor + 7px pad + 2px edge + 1px bottom border = 54px.
    let single_row = 2.0
        + 2.0 * COMPOSER_SURFACE_PAD_PX
        + COMPOSER_EDITOR_MIN_HEIGHT_PX
        + COMPOSER_EDGE_HEIGHT_PX;
    assert_eq!(single_row, COMPOSER_MIN_HEIGHT_PX);
    assert_eq!(COMPOSER_MIN_HEIGHT_PX, 54.0);
    // With CodingStatusRow (28px + 1px bottom border = 29px): 83px.
    assert_eq!(single_row + CODING_ROW_MIN_HEIGHT_PX + 1.0, 83.0);
}
