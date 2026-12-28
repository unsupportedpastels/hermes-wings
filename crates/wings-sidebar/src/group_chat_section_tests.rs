use std::rc::Rc;

use gpui::{CursorStyle, Display, FontWeight, IntoElement, Overflow, Refineable, Style, point, px};
use wings_i18n::generated::strings;
use wings_protocol::groups::{CanonicalRoom, CanonicalRoomMember};
use wings_tokens::generated::{font_size, line_height_px, radius, spacing};
use wings_ui::Theme;
use wings_ui::menu::{MENU_MIN_WIDTH, MENU_PADDING};
use wings_ui::theme::FONT_BODY;

use super::*;
use crate::model::{SidebarActionHandler, SidebarState, item_id};
use crate::view::{
    pinned_scroll_container, render_sidebar_with_groups, render_sidebar_with_handler,
    sidebar_sections_container,
};

fn noop_group() -> GroupChatActionHandler {
    group_chat_action_handler(|_, _, _| {})
}

fn noop_sidebar() -> SidebarActionHandler {
    Rc::new(|_, _, _| {})
}

fn sample_row(id: &str, name: &str, members: usize) -> GroupChatRow {
    GroupChatRow {
        key: format!("canonical:local:default:{id}"),
        room_id: id.to_owned(),
        name: name.to_owned(),
        member_count: members,
        relative_time: "2m".to_owned(),
        updated_at_bits: encode_sort_f64(1_700_000_000.0),
        live_state: GroupChatLiveState::Idle,
        is_canonical: true,
    }
}

#[test]
fn empty_and_unloaded_and_unmatched_search_hide_section() {
    let theme = Theme::dark();
    let handler = noop_group();

    let empty = GroupChatSidebarState::default();
    assert!(empty.bot_mode_loaded);
    assert!(empty.open);
    assert!(!empty.is_visible(""));
    assert!(render_group_chats_section(&empty, "", &theme, &handler).is_none());

    let unloaded = GroupChatSidebarState {
        bot_mode_loaded: false,
        rooms: vec![sample_row("r-1", "Research", 3)],
        ..GroupChatSidebarState::default()
    };
    assert!(!unloaded.is_visible(""));
    assert!(render_group_chats_section(&unloaded, "", &theme, &handler).is_none());

    let populated = GroupChatSidebarState {
        rooms: vec![
            sample_row("r-1", "Research", 3),
            sample_row("r-2", "Incident Triage", 2),
        ],
        ..GroupChatSidebarState::default()
    };
    assert!(populated.is_visible(""));
    assert!(populated.is_visible("  triage "));
    assert!(!populated.is_visible("nonexistent"));
    assert!(render_group_chats_section(&populated, "nonexistent", &theme, &handler).is_none());
    let matched = populated.visible_rooms("  RES ");
    assert_eq!(matched.len(), 1);
    assert_eq!(matched[0].room_id, "r-1");
}

#[test]
fn scroll_containers_use_block_layout_and_group_cap_is_12rem() {
    let mut main = sidebar_sections_container();
    let mut ms = Style::default();
    ms.refine(main.style());
    assert_eq!(
        (ms.display, ms.overflow.y),
        (Display::Block, Overflow::Scroll)
    );
    assert_eq!((ms.flex_grow, ms.min_size.height), (1.0, px(0.0).into()));

    let mut pinned = pinned_scroll_container();
    let mut ps = Style::default();
    ps.refine(pinned.style());
    assert_eq!(
        (ps.display, ps.overflow.y),
        (Display::Block, Overflow::Scroll)
    );
    assert_eq!((ps.flex_shrink, ps.min_size.height), (1.0, px(0.0).into()));

    assert_eq!(GROUP_CHATS_MAX_HEIGHT_PX, 192.0);
    let mut groups = group_chats_scroll_container();
    let mut gs = Style::default();
    gs.refine(groups.style());
    assert_eq!(
        (gs.display, gs.overflow.y),
        (Display::Block, Overflow::Scroll)
    );
    assert_eq!(gs.max_size.height, px(192.0).into());
    assert_eq!((gs.flex_shrink, gs.min_size.height), (1.0, px(0.0).into()));
}

#[test]
fn actions_update_disclosure_selection_and_sanitized_menu_state() {
    let mut state = GroupChatSidebarState {
        rooms: vec![
            sample_row("r-1", "Research", 3),
            sample_row("r-2", "Ops", 2),
        ],
        ..GroupChatSidebarState::default()
    };

    assert!(state.apply(&GroupChatAction::OpenRowMenu {
        room_id: "r-1".to_owned(),
        anchor: point(px(f32::NAN), px(f32::INFINITY)),
    }));
    assert_eq!(state.menu_room_id.as_deref(), Some("r-1"));
    assert_eq!(state.menu_anchor, Some(point(px(0.0), px(0.0))));

    assert!(state.apply(&GroupChatAction::ToggleSection));
    assert!(!state.open);
    assert!(state.menu_room_id.is_none());
    assert!(state.menu_anchor.is_none());

    assert!(state.apply(&GroupChatAction::ToggleSection));
    assert!(state.open);

    assert!(state.apply(&GroupChatAction::OpenRowMenu {
        room_id: "r-2".to_owned(),
        anchor: point(px(140.0), px(220.0)),
    }));
    assert!(!state.apply(&GroupChatAction::OpenRowMenu {
        room_id: "r-2".to_owned(),
        anchor: point(px(140.0), px(220.0)),
    }));

    assert!(state.apply(&GroupChatAction::OpenRoom(
        "canonical:local:default:r-2".to_owned()
    )));
    assert_eq!(
        state.selected_key.as_deref(),
        Some("canonical:local:default:r-2")
    );
    assert!(state.menu_room_id.is_none());

    assert!(state.apply(&GroupChatAction::OpenRowMenu {
        room_id: "r-1".to_owned(),
        anchor: point(px(50.0), px(60.0)),
    }));
    assert!(state.apply(&GroupChatAction::DisbandRoom("r-1".to_owned())));
    assert!(state.menu_room_id.is_none());

    assert!(state.apply(&GroupChatAction::OpenRowMenu {
        room_id: "r-1".to_owned(),
        anchor: point(px(50.0), px(60.0)),
    }));
    assert!(state.apply(&GroupChatAction::NewGroupChat));
    assert!(state.menu_room_id.is_none());
    assert!(!state.apply(&GroupChatAction::DismissRowMenu));
}

#[test]
fn labels_header_button_tooltip_and_deferred_menu_match_tokens() {
    assert_eq!(NEW_GROUP_CHAT_LABEL, strings::BOTS_GROUP_NEW_TITLE);
    assert_eq!(NEW_GROUP_CHAT_LABEL, "New group chat");
    assert_eq!(GROUP_ACTION_ICON_PX, 14.0);
    assert_eq!(GROUP_ROW_ACTION_PX, 28.0);
    assert_eq!(GROUP_SECTION_ACTION_MARGIN_Y_PX, -4.0);
    assert_eq!(format_member_count(0), "0 agents");
    assert_eq!(format_member_count(1), "1 agent");
    assert_eq!(format_member_count(3), "3 agents");

    let canonical = CanonicalRoom {
        room_id: "r-42".to_owned(),
        name: "  Design Review  ".to_owned(),
        members: vec![
            CanonicalRoomMember {
                member_id: "a".to_owned(),
                profile: "a".to_owned(),
                handle: "a".to_owned(),
                ..CanonicalRoomMember::default()
            },
            CanonicalRoomMember {
                member_id: "b".to_owned(),
                profile: "b".to_owned(),
                handle: "b".to_owned(),
                ..CanonicalRoomMember::default()
            },
        ],
        updated_at: Some(1_700_000_123.0),
        ..CanonicalRoom::default()
    };
    let row = GroupChatRow::from_canonical("canonical:local:default:r-42", &canonical, "5m");
    assert_eq!(row.display_name(), "Design Review");
    assert_eq!(row.member_count_label(), "2 agents");
    assert_eq!(row.updated_at(), 1_700_000_123.0);
    assert!(row.is_canonical);
    assert!(row.matches_query("design"));
    assert!(!row.matches_query("billing"));

    let mut unnamed = row.clone();
    unnamed.name = "   ".to_owned();
    assert_eq!(unnamed.display_name(), "r-42");
    unnamed.room_id = " ".to_owned();
    assert_eq!(
        unnamed.display_name(),
        strings::SIDEBAR_ROW_UNTITLED_PLACEHOLDER
    );

    let g_handler = noop_group();
    let s_handler = noop_sidebar();

    for theme in [
        Theme::dark(),
        Theme::light(),
        Theme::noir_dark(),
        Theme::mono_light(),
    ] {
        let mut btn = render_new_group_button(true, &theme, &g_handler);
        assert_eq!(
            btn.style().size.width,
            Some(px(spacing::PORTAL_TARGET_MIN).into())
        );
        assert_eq!(
            btn.style().size.height,
            Some(px(spacing::PORTAL_TARGET_MIN).into())
        );
        assert_eq!(btn.style().margin.top, Some(px(-4.0).into()));
        assert_eq!(btn.style().margin.bottom, Some(px(-4.0).into()));
        assert_eq!(
            btn.style().corner_radii.top_left,
            Some(px(radius::PORTAL_RADIUS_CONTROL).into())
        );
        assert_eq!(btn.style().mouse_cursor, Some(CursorStyle::PointingHand));
        let _ = btn.into_any_element();

        let mut tip = new_group_chat_tooltip_surface(&theme);
        assert_eq!(tip.style().background, Some(theme.floating().into()));
        assert_eq!(tip.style().text.font_family.as_deref(), Some(FONT_BODY));
        assert_eq!(
            tip.style().text.font_size,
            Some(px(font_size::PORTAL_TYPE_COMPACT_SIZE).into())
        );
        assert_eq!(
            tip.style().text.line_height,
            Some(px(line_height_px::PORTAL_SIDEBAR_LABEL_LINE).into())
        );
        let _ = tip.into_any_element();

        let mut surface = build_group_chat_row_menu_surface(&row, &theme, &g_handler);
        assert_eq!(
            surface.style().min_size.width,
            Some(px(MENU_MIN_WIDTH).into())
        );
        assert_eq!(surface.style().padding.left, Some(px(MENU_PADDING).into()));
        assert_eq!(surface.style().text.font_family.as_deref(), Some(FONT_BODY));
        assert_eq!(surface.style().text.font_weight, Some(FontWeight(500.0)));
        if theme.is_dark() {
            assert_eq!(surface.style().border_widths.top, Some(px(1.0).into()));
            assert_eq!(
                surface.style().border_color,
                Some(theme.border_floating_menu())
            );
        } else {
            assert_eq!(surface.style().border_widths.top, None);
        }
        let _ = surface.into_any_element();
        let _ =
            render_group_chat_row_menu(&row, Some(point(px(10.0), px(20.0))), &theme, &g_handler)
                .into_any_element();
        let _ = render_group_chat_row_menu(&row, None, &theme, &g_handler).into_any_element();

        let mut state = GroupChatSidebarState {
            rooms: vec![
                row.clone(),
                GroupChatRow {
                    live_state: GroupChatLiveState::Working,
                    ..sample_row("r-w", "Working Room", 2)
                },
                GroupChatRow {
                    live_state: GroupChatLiveState::Failed,
                    ..sample_row("r-f", "Failed Room", 2)
                },
                GroupChatRow {
                    live_state: GroupChatLiveState::NeedsYou,
                    ..sample_row("r-n", "Needs You", 2)
                },
            ],
            selected_key: Some(row.key.clone()),
            menu_room_id: Some(row.room_id.clone()),
            menu_anchor: Some(point(px(120.0), px(180.0))),
            ..GroupChatSidebarState::default()
        };
        let rendered = render_group_chats_section(&state, "", &theme, &g_handler)
            .expect("expanded section mounts");
        let _ = rendered.into_any_element();

        state.open = false;
        let collapsed = render_group_chats_section(&state, "", &theme, &g_handler)
            .expect("collapsed header still mounts");
        let _ = collapsed.into_any_element();

        let sidebar = SidebarState::default();
        let _ = render_sidebar_with_handler(&sidebar, &theme, &s_handler).into_any_element();
        let _ =
            render_sidebar_with_groups(&sidebar, Some((&state, &g_handler)), &theme, &s_handler)
                .into_any_element();
        let _ = crate::render_sidebar_with_groups(&sidebar, None, &theme, &s_handler)
            .into_any_element();
    }
}

#[test]
fn group_row_uses_static_hover_group_and_key_consistent_more_id() {
    use std::collections::HashSet;

    let src = concat!(
        include_str!("group_chat_section.rs"),
        "\n",
        include_str!("group_chat_row.rs"),
    );
    assert!(
        src.contains("let row_group = SharedString::new_static(\"sidebar-group-row\");"),
        "group rows must reuse a single static hover group"
    );
    assert!(
        src.contains(".group(row_group.clone())") || src.contains(".group(row_group)"),
        "group row must bind the static row_group"
    );
    for line in src.lines().map(str::trim) {
        if line.starts_with(".group(") {
            assert!(
                line == ".group(row_group)"
                    || line == ".group(row_group.clone())"
                    || line == ".group(\"sidebar-group-chats-new\")",
                "unexpected dynamic .group(...) call leaks into GPUI GroupHitboxes: {line}"
            );
        }
    }
    assert!(
        src.contains("item_id(\"sidebar-group-more\", &row.key, occ)"),
        "sidebar-group-more must key on row.key to match key-based occ"
    );
    assert!(
        !src.contains("item_id(\"sidebar-group-more\", &row.room_id"),
        "sidebar-group-more must not mix room_id with key-based occ"
    );

    // Two rows sharing room_id under distinct keys plus a duplicate key produce unique IDs.
    let rows = vec![
        GroupChatRow {
            key: "canonical:local:alice:shared-room".to_owned(),
            ..sample_row("shared-room", "Alpha", 2)
        },
        GroupChatRow {
            key: "canonical:local:bob:shared-room".to_owned(),
            ..sample_row("shared-room", "Beta", 2)
        },
        GroupChatRow {
            key: "canonical:local:alice:shared-room".to_owned(),
            ..sample_row("shared-room", "Alpha Dup", 2)
        },
    ];
    let theme = Theme::dark();
    let handler = noop_group();
    let mut ids = IdCounter::default();
    let mut seen_rows = HashSet::new();
    let mut seen_more = HashSet::new();
    for row in &rows {
        let occ = ids.next(&row.key);
        let el = row_view::render_group_chat_row(row, &[], occ, false, false, &theme, &handler);
        let row_id = gpui::Element::id(&el).expect("row element id");
        assert!(seen_rows.insert(row_id));
        assert!(seen_more.insert(item_id("sidebar-group-more", &row.key, occ)));
    }
    assert_eq!(seen_rows.len(), 3);
    assert_eq!(seen_more.len(), 3);

    let state = GroupChatSidebarState {
        rooms: rows,
        ..GroupChatSidebarState::default()
    };
    let _ = render_group_chats_section(&state, "", &theme, &handler)
        .expect("section renders shared room_id rows")
        .into_any_element();
}

#[test]
fn tooltip_suppression_defaults_off_and_renders_cleanly_when_enabled() {
    let mut state = GroupChatSidebarState {
        rooms: vec![sample_row("r-1", "Ops", 2)],
        ..GroupChatSidebarState::default()
    };
    assert!(!state.tooltip_suppressed);
    let theme = Theme::dark();
    let handler = noop_group();
    let _ = render_new_group_button(false, &theme, &handler).into_any_element();
    state.tooltip_suppressed = true;
    let _ = render_group_chats_section(&state, "", &theme, &handler)
        .expect("section renders with tooltip suppressed")
        .into_any_element();
}

#[test]
fn canonical_row_faces_cap_at_four_and_render_in_both_modes() {
    let members = (0..6)
        .map(|i| CanonicalRoomMember {
            member_id: format!("m{i}"),
            handle: format!("h{i}"),
            profile: format!("p{i}"),
            ..CanonicalRoomMember::default()
        })
        .collect::<Vec<_>>();
    let room = CanonicalRoom {
        room_id: "r-cap".to_owned(),
        name: "Ops".to_owned(),
        members,
        updated_at: Some(1_700_000_000.0),
        ..CanonicalRoom::default()
    };
    let faces = member_faces_from_canonical(&room);
    assert_eq!(faces.len(), 4);
    assert_eq!(faces[0].seed, "p0");
    let row = GroupChatRow::from_canonical("canonical:local:default:r-cap", &room, "2m");
    let mut state = GroupChatSidebarState::default();
    state.member_faces.insert(row.key.clone(), faces);
    state.rooms.push(row);
    state.selected_key = Some("canonical:local:default:r-cap".into());
    let handler = noop_group();
    for theme in [Theme::light(), Theme::dark()] {
        let _ = render_group_chats_section(&state, "", &theme, &handler)
            .expect("canonical section renders")
            .into_any_element();
    }
}
