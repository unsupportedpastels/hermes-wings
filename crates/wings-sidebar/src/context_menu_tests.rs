use super::*;
use gpui::{CursorStyle, FontWeight, IntoElement, relative};
use wings_tokens::generated::line_height_ratio;

fn sample_menu(pinned: bool, archived: bool) -> SidebarContextMenu {
    SidebarContextMenu {
        session_id: "s-1".into(),
        pinned,
        archived,
        anchor: point(px(180.0), px(220.0)),
    }
}

#[test]
fn archive_row_label_switches_on_archived_flag() {
    assert_eq!(archive_row_label(false), strings::SIDEBAR_ROW_ARCHIVE);
    assert_eq!(archive_row_label(false), "Archive");
    assert_eq!(archive_row_label(true), strings::SIDEBAR_ROW_UNARCHIVE);
    assert_eq!(archive_row_label(true), "Unarchive");
}

#[test]
fn archive_row_action_switches_on_archived_flag() {
    assert_eq!(
        archive_row_action("s-1", false),
        SidebarAction::ArchiveSession("s-1".into())
    );
    assert_eq!(
        archive_row_action("s-1", true),
        SidebarAction::UnarchiveSession("s-1".into())
    );
}

#[test]
fn context_menu_surface_typography_width_and_mode_border_match_portal() {
    let handler: SidebarActionHandler = Rc::new(|_, _, _| {});
    assert_eq!(wings_ui::theme::FONT_BODY, "Wings Sans");
    assert_eq!(CONTEXT_MENU_MIN_WIDTH, 256.0);
    assert_eq!(MENU_OFFSET_Y_PX, 4.0);
    assert_eq!(SUBMENU_CHEVRON_PX, 16.0);

    for theme in [Theme::dark(), Theme::light()] {
        for pinned in [false, true] {
            for archived in [false, true] {
                for unread in [false, true] {
                    let menu = sample_menu(pinned, archived);
                    let mut surface = build_context_menu_surface(&menu, unread, &theme, &handler);
                    assert_eq!(
                        surface.style().min_size.width,
                        Some(px(CONTEXT_MENU_MIN_WIDTH).into())
                    );
                    assert_eq!(
                        surface.style().text.font_family.as_deref(),
                        Some(wings_ui::theme::FONT_BODY)
                    );
                    assert_eq!(surface.style().text.font_weight, Some(FontWeight(500.0)));
                    assert_eq!(surface.style().text.font_size, Some(px(14.0).into()));
                    assert_eq!(
                        surface.style().text.line_height,
                        Some(relative(line_height_ratio::TEXT_DS_UI_LINE_HEIGHT))
                    );
                    assert_eq!(surface.style().background, Some(theme.floating().into()));
                    assert_eq!(surface.style().padding.left, Some(px(MENU_PADDING).into()));
                    if theme.is_dark() {
                        assert_eq!(surface.style().border_widths.top, Some(px(1.0).into()));
                        assert_eq!(
                            surface.style().border_color,
                            Some(theme.border_floating_menu())
                        );
                    } else {
                        assert_eq!(surface.style().border_widths.top, None);
                        assert_eq!(surface.style().border_color, None);
                    }
                    let _ = surface.into_any_element();
                    let _ = render_context_menu_with_handler(&menu, unread, &theme, &handler)
                        .into_any_element();
                }
            }
        }
    }
}

#[test]
fn context_menu_separator_bleeds_edge_to_edge_and_icon_tints_match_portal() {
    let handler: SidebarActionHandler = Rc::new(|_, _, _| {});
    for theme in [Theme::dark(), Theme::light()] {
        let mut sep = build_context_menu_separator(&theme);
        assert_eq!(sep.style().size.width, None);
        assert_eq!(sep.style().size.height, Some(px(1.0).into()));
        assert_eq!(sep.style().margin.left, Some(px(-MENU_PADDING).into()));
        assert_eq!(sep.style().margin.right, Some(px(-MENU_PADDING).into()));
        assert_eq!(sep.style().margin.top, Some(px(MENU_PADDING).into()));
        assert_eq!(sep.style().margin.bottom, Some(px(MENU_PADDING).into()));
        assert_eq!(sep.style().background, Some(theme.border_hairline().into()));
        let _ = sep.into_any_element();

        assert_eq!(submenu_icon_color(&theme), theme.text_tertiary());
        assert_ne!(submenu_icon_color(&theme), theme.text_secondary());
        assert_eq!(copy_id_icon_color(&theme), theme.text_primary());
        assert_ne!(copy_id_icon_color(&theme), theme.text_tertiary());

        let mut sub = render_submenu_trigger(
            "sidebar-ctx-appearance",
            strings::SIDEBAR_PROJECTS_MENU_APPEARANCE,
            Icon::Sparkle,
            false,
            &theme,
        );
        assert_eq!(sub.style().mouse_cursor, Some(CursorStyle::PointingHand));
        assert_eq!(sub.style().text.font_weight, Some(Theme::weight_regular()));
        assert_eq!(sub.style().min_size.height, Some(px(32.0).into()));
        let _ = sub.into_any_element();

        let mut active_sub = render_submenu_trigger(
            "sidebar-ctx-move-project",
            strings::SIDEBAR_PROJECTS_MOVE_TO_PROJECT,
            Icon::Folder,
            true,
            &theme,
        );
        assert_eq!(
            active_sub.style().background,
            Some(theme.floating_hover().into())
        );
        let _ = active_sub.into_any_element();

        let mut copy = render_copy_id_row("s-1", &theme, &handler);
        assert_eq!(copy.style().mouse_cursor, Some(CursorStyle::PointingHand));
        assert_eq!(copy.style().text.font_weight, Some(Theme::weight_regular()));
        assert_eq!(copy.style().min_size.height, Some(px(32.0).into()));
        let _ = copy.into_any_element();

        let mut delete = render_delete_row("s-1", &theme, &handler);
        assert_eq!(delete.style().mouse_cursor, Some(CursorStyle::PointingHand));
        assert_eq!(delete.style().text.color, Some(theme.text_danger()));
        assert_eq!(
            delete.style().text.font_weight,
            Some(Theme::weight_regular())
        );
        assert_eq!(delete.style().min_size.height, Some(px(32.0).into()));
        let _ = delete.into_any_element();

        let mut state = SidebarState {
            active_submenu: Some(ContextSubmenu::MoveToProject),
            ..Default::default()
        };
        let menu = sample_menu(false, false);
        assert_eq!(
            open_submenu(ContextSubmenu::Appearance),
            SidebarAction::SetContextSubmenu(Some(ContextSubmenu::Appearance))
        );
        for sub_state in [
            Some(ContextSubmenu::MoveToProject),
            Some(ContextSubmenu::Appearance),
            None,
        ] {
            state.active_submenu = sub_state;
            for can_open in [false, true] {
                state.can_open_in_terminal = can_open;
                let _ = render_context_menu_with_state(&state, &menu, &theme, &handler)
                    .into_any_element();
            }
        }
    }
}

#[test]
fn row_context_menu_omits_tab_only_entries_and_uses_desktop_icons() {
    assert_eq!(read_row_icon(true), Icon::MailOpen);
    assert_eq!(read_row_icon(false), Icon::Mail);
    let src = include_str!("context_menu.rs");
    assert!(!src.contains("sidebar-ctx-reload"));
    assert!(!src.contains("sidebar-ctx-hide-tab-bar"));
    assert!(!src.contains("render_reload_row"));
    assert!(!src.contains("render_hide_tab_bar_row"));
    assert!(src.contains("Icon::ColorsSwatch"));
    assert!(src.contains("Icon::Updates"));
    assert!(!src.contains("Icon::Download"));
    assert!(!src.contains("Icon::Sparkle"));
    assert!(!src.contains("Icon::ArrowDown"));
    assert_eq!(
        src.matches(".child(build_context_menu_separator(theme))")
            .count(),
        3
    );
}
