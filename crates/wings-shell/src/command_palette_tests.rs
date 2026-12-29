use gpui::point;

use super::*;
use crate::model::noop_action_handler;
use wings_ui::theme::FONT_BODY;

#[test]
fn command_palette_builds_cleanly() {
    assert_eq!(
        (COMMAND_PALETTE_MAX_WIDTH, COMMAND_PALETTE_TOP_OFFSET),
        (544.0, 12.0)
    );
    let no_res = strings::COMMAND_CENTER_NO_RESULTS;
    assert_eq!(no_res, "No matching results found.");
    let h = noop_action_handler();
    let mut state = ShellState::default();
    assert!(render_command_palette(&state, &Theme::dark(), &h).is_empty());
    let mut cmd = CommandItem::new("new-chat", "New Chat");
    cmd.category = Some("Chats".into());
    cmd.shortcut = vec!["Cmd".into(), "N".into()];
    cmd.icon = Some(Icon::MessagePlus);
    let mut disabled = CommandItem::new("offline", "Reconnect");
    disabled.enabled = false;
    state.commands = vec![cmd, disabled];
    state.command_palette_open = true;
    state.command_query = "chat".into();
    let w_reg = Some(Theme::weight_regular());
    for t in [Theme::dark(), Theme::light()] {
        let mut card = build_command_palette_card(&state, None, &t, &h);
        assert_eq!(card.style().text.font_family.as_deref(), Some(FONT_BODY));
        assert_eq!(card.style().text.font_weight, w_reg);
        let mut sr = render_command_search_row("", None, None, &t);
        let (s, p1, p12) = (sr.style(), Some(px(1.0).into()), Some(px(12.0).into()));
        assert_eq!(s.mouse_cursor, Some(gpui::CursorStyle::IBeam));
        assert_eq!(s.text.font_family.as_deref(), Some(FONT_BODY));
        assert_eq!(s.text.font_weight, w_reg);
        assert!(s.text.font_size == p12 && s.text.line_height == Some(px(16.0).into()));
        assert!(s.size.height == Some(px(44.0).into()) && s.border_widths.bottom == p1);
        assert_eq!(s.border_color, Some(t.border_hairline()));
        let mut sc = render_command_shortcut(&["Alt".into(), "N".into()], &t);
        assert_eq!(sc.style().opacity, Some(COMMAND_SHORTCUT_OPACITY));
        let mut em = render_command_empty_state(no_res, &t);
        assert_eq!(em.text_style().font_size, Some(px(14.0).into()));
        assert_eq!(em.text_style().font_weight, w_reg);
        drop((card, sr, sc, em));
        let layers = render_command_palette(&state, &t, &h);
        assert_eq!(layers.len(), 2);
        drop(layers);
    }
}

#[test]
fn command_groups_preserve_flat_indices_and_match_heading_tokens() {
    let mk = |id: &str, cat: Option<&str>| {
        let mut item = CommandItem::new(id, id);
        item.category = cat.map(str::to_string);
        item
    };
    let items = [
        mk("new", Some("Chats")),
        mk("sb", Some("View")),
        mk("ov", Some(" View ")),
        mk("bare", None),
        mk("blank", Some("   ")),
        mk("again", Some("Chats")),
    ];
    let refs: Vec<&CommandItem> = items.iter().collect();
    let summary: Vec<_> = group_filtered_commands(&refs)
        .into_iter()
        .map(|(h, r)| (h, r.into_iter().map(|(i, c)| (i, c.id.as_str())).collect()))
        .collect();
    let want: Vec<(_, Vec<_>)> = vec![
        (Some("Chats"), vec![(0, "new")]),
        (Some("View"), vec![(1, "sb"), (2, "ov")]),
        (None, vec![(3, "bare"), (4, "blank")]),
        (Some("Chats"), vec![(5, "again")]),
    ];
    assert_eq!(summary, want);

    let handler = noop_action_handler();
    let mut state = ShellState {
        command_palette_open: true,
        command_selected_index: 2,
        commands: items.to_vec(),
        ..ShellState::default()
    };
    let dp = |v: f32| Some(gpui::DefiniteLength::from(px(v)));
    let w_reg = Some(Theme::weight_regular());
    for theme in [Theme::dark(), Theme::light()] {
        let mut h = render_command_group_heading("Go to", &theme);
        let p = &h.style().padding;
        assert_eq!(
            (p.top, p.left, p.right, p.bottom),
            (dp(8.0), dp(10.0), dp(10.0), dp(4.0))
        );
        let ts = h.text_style();
        let lh = relative(line_height_ratio::TEXT_DS_CAPTION_LINE_HEIGHT);
        assert_eq!(ts.color, Some(theme.text_tertiary()));
        assert_eq!(
            ts.font_size,
            Some(px(font_size::PORTAL_TYPE_CAPTION_SIZE).into())
        );
        assert_eq!((ts.font_weight, ts.line_height), (w_reg, Some(lh)));
        let _ = h.into_any_element();
        assert_eq!(render_command_palette(&state, &theme, &handler).len(), 2);
    }
    state.command_selected_index = 99;
    assert_eq!(
        render_command_palette(&state, &Theme::dark(), &handler).len(),
        2
    );
}

#[test]
fn palette_scroll_tracks_slot_changes_only_and_resets() {
    let mk = |id: &str, cat: Option<&str>| {
        let mut item = CommandItem::new(id, id);
        item.category = cat.map(str::to_string);
        item
    };
    let items = [
        mk("a", Some("Chats")),
        mk("b", Some("View")),
        mk("c", Some("View")),
        mk("d", None),
    ];
    let refs: Vec<&CommandItem> = items.iter().collect();
    let (theme, h) = (Theme::dark(), noop_action_handler());
    // Slots: [0: heading Chats, 1: a, 2: heading View, 3: b, 4: c, 5: d].
    let (slots, s0) = build_command_slots(&refs, 0, RowLook::default(), &theme, &h);
    assert_eq!((slots.len(), s0), (6, 0));
    let (_, s1) = build_command_slots(&refs, 1, RowLook::default(), &theme, &h);
    let (_, s2) = build_command_slots(&refs, 2, RowLook::default(), &theme, &h);
    let (_, s3) = build_command_slots(&refs, 3, RowLook::default(), &theme, &h);
    assert_eq!((s1, s2, s3), (3, 4, 5));

    let mut scroll = PaletteScroll::default();
    assert_eq!(scroll.sync(0, "", 4), Some(0));
    // Unchanged selection/query/count leaves manual scroll untouched.
    assert_eq!(scroll.sync(0, "", 4), None);
    assert_eq!(scroll.sync(4, "", 4), Some(4));
    assert_eq!(scroll.sync(4, "", 4), None);
    assert_eq!(scroll.sync(4, "v", 2), Some(4));
    scroll.handle.set_offset(point(px(0.0), px(-120.0)));
    scroll.reset();
    assert_eq!(scroll.handle.offset(), point(px(0.0), px(0.0)));
    assert_eq!(scroll.sync(4, "v", 2), Some(4));
}

#[test]
fn disabled_selected_command_row_omits_hover_background() {
    let handler = noop_action_handler();
    let enabled = CommandItem::new("open", "Open");
    let mut disabled = CommandItem::new("locked", "Locked");
    disabled.enabled = false;
    for theme in [Theme::dark(), Theme::light()] {
        let mut en_sel =
            render_command_row(0, &enabled, true, RowLook::default(), &theme, &handler);
        assert_eq!(
            en_sel.style().background,
            Some(theme.floating_hover().into())
        );
        assert_eq!(
            en_sel.style().mouse_cursor,
            Some(gpui::CursorStyle::PointingHand)
        );
        let before = std::rc::Rc::strong_count(&handler);
        let mut dis_sel =
            render_command_row(0, &disabled, true, RowLook::default(), &theme, &handler);
        assert_eq!(std::rc::Rc::strong_count(&handler), before);
        assert_eq!(dis_sel.style().background, Some(theme.transparent().into()));
        assert_ne!(
            dis_sel.style().background,
            Some(theme.floating_hover().into())
        );
        assert_eq!(dis_sel.style().opacity, Some(theme.opacity_disabled()));
        assert_eq!(dis_sel.style().mouse_cursor, None);
        let mut dis_idle =
            render_command_row(1, &disabled, false, RowLook::default(), &theme, &handler);
        assert_eq!(
            dis_idle.style().background,
            Some(theme.transparent().into())
        );
        let mut en_idle =
            render_command_row(1, &enabled, false, RowLook::default(), &theme, &handler);
        assert_eq!(en_idle.style().background, Some(theme.transparent().into()));
    }
}

#[test]
fn pages_step_back_with_an_empty_search() {
    let mut state = ShellState::default();
    state.apply_action(&ShellAction::OpenCommandPalette);
    state.open_palette_page(Some(PalettePage::Theme));
    state.command_query = "drac".into();
    state.apply_action(&ShellAction::HighlightCommand(3));
    assert_eq!(state.command_selected_index, 3);
    state.apply_action(&ShellAction::CommandPaletteBack);
    assert!(state.command_query.is_empty() && state.command_selected_index == 0);
    assert!(state.command_page.is_none() && state.command_palette_open);
    state.open_palette_page(Some(PalettePage::ColorMode));
    state.apply_action(&ShellAction::CloseCommandPalette);
    assert_eq!(state.command_page, None);
}

#[test]
fn command_palette_list_max_height_caps_at_56vh() {
    let (h, inf) = (command_palette_list_max_height, f32::INFINITY);
    for vh in [900.0, 800.0, 572.0, 0.0, -1.0, f32::NAN, inf, -inf] {
        assert_eq!(h(vh), 320.0);
    }
    assert_eq!(h(520.0), 291.2);
}

#[test]
fn a_plain_note_is_fainter_than_muted_text() {
    for theme in [Theme::dark(), Theme::light()] {
        let mut note = row_note("Appearance".into(), false, &theme);
        let faint = theme.text_muted().opacity(NOTE_OPACITY);
        assert_eq!(note.style().text.color, Some(faint));
        assert_ne!(faint, theme.text_muted());
    }
}

struct PaletteText(&'static str);

impl gpui::Render for PaletteText {
    fn render(&mut self, _: &mut gpui::Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
        let mut item = CommandItem::new("a", self.0);
        item.description = Some(self.0.to_owned());
        let text = row_text(&item, None, "notes", &Theme::dark());
        let text = text.debug_selector(|| "palette-text".to_owned());
        div().size_full().child(div().w(px(300.0)).child(text))
    }
}

#[gpui::test]
fn a_chat_title_with_line_breaks_keeps_its_row_height(cx: &mut gpui::TestAppContext) {
    let mut heights = [
        "Read the notes",
        "Read the notes\r\n\tand write\nthe answer",
    ]
    .map(|text| {
        let window = cx.add_window(|_, _| PaletteText(text));
        let mut vcx = gpui::VisualTestContext::from_window(window.into(), cx);
        vcx.run_until_parked();
        vcx.debug_bounds("palette-text").expect("row").size.height
    });
    heights.sort_by(|a, b| a.partial_cmp(b).expect("finite"));
    assert_eq!(heights[0], heights[1]);
}
