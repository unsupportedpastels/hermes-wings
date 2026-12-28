//! Window key-path tests for feel audit Part 2 rows 16, 18, 25, 27, and 28.

use super::tests::{DRAFT, Rig};
use gpui::{Focusable, TestAppContext};
use std::time::Instant;
use wings_composer::model::ComposerMenu;
use wings_shell::model::NavDestination;
use wings_sidebar::model::SidebarAction;

#[gpui::test]
fn row16_cmd_ctrl_enter_while_idle_does_not_submit_draft(cx: &mut TestAppContext) {
    let mut rig = Rig::open(cx);
    let before = rig.arm_draft();
    rig.key("secondary-enter");
    assert_eq!(rig.draft(), DRAFT, "idle secondary-enter altered draft");
    assert_eq!(rig.msg_count(), before, "idle secondary-enter sent message");
}

#[gpui::test]
fn row18_model_picker_closes_on_single_escape_with_query_or_row_submenu(cx: &mut TestAppContext) {
    let mut rig = Rig::open(cx);
    rig.arm_draft();

    // With typed search query: 1 Escape closes the whole picker.
    rig.win
        .update(&mut rig.vcx, |ws, _, cx| {
            ws.workspace.composer.open_menu = ComposerMenu::Model;
            ws.workspace.composer.model_filter = "abc".into();
            cx.notify();
        })
        .expect("open model");
    rig.vcx.run_until_parked();
    rig.key("escape");
    assert_eq!(
        rig.win
            .read_with(&rig.vcx, |ws, _| ws.workspace.composer.open_menu)
            .expect("read"),
        ComposerMenu::None,
        "1 Escape with query should close model picker"
    );

    // With row edit submenu open: 1 Escape closes the whole picker (Desktop model-catalog-menu.tsx:640).
    rig.win
        .update(&mut rig.vcx, |ws, _, cx| {
            ws.workspace.composer.open_menu = ComposerMenu::Model;
            ws.workspace.composer.model_picker.p2.open_submenu_key = Some("nous::hermes-4".into());
            cx.notify();
        })
        .expect("open model submenu");
    rig.vcx.run_until_parked();
    rig.key("escape");
    assert_eq!(
        rig.win
            .read_with(&rig.vcx, |ws, _| ws.workspace.composer.open_menu)
            .expect("read"),
        ComposerMenu::None,
        "1 Escape inside row submenu should close whole model picker"
    );

    // With portalled filter or provider menu open: 1 Escape closes only that child menu.
    rig.win
        .update(&mut rig.vcx, |ws, _, cx| {
            ws.workspace.composer.open_menu = ComposerMenu::Model;
            ws.workspace.composer.model_filter_open = true;
            cx.notify();
        })
        .expect("open filter");
    rig.vcx.run_until_parked();
    rig.key("escape");
    let (menu, filter_open) = rig
        .win
        .read_with(&rig.vcx, |ws, _| {
            (
                ws.workspace.composer.open_menu,
                ws.workspace.composer.model_filter_open,
            )
        })
        .expect("read");
    assert_eq!(menu, ComposerMenu::Model);
    assert!(!filter_open);
}

#[gpui::test]
fn row25_escape_leaves_only_desktop_overlay_views_not_workspace_pages(cx: &mut TestAppContext) {
    let mut rig = Rig::open(cx);
    for dest in [
        NavDestination::Settings,
        NavDestination::Agents,
        NavDestination::Routines,
        NavDestination::Updates,
        NavDestination::Account,
        NavDestination::LocalModels,
    ] {
        rig.win
            .update(&mut rig.vcx, |ws, w, cx| {
                ws.navigate_to(dest, Instant::now(), w, cx);
                ws.restore_root_focus(Some(w), cx);
                cx.notify();
            })
            .expect("nav overlay");
        rig.vcx.run_until_parked();
        rig.key("escape");
        let after = rig
            .win
            .read_with(&rig.vcx, |ws, _| ws.shell.active_nav)
            .expect("nav");
        assert_eq!(after, NavDestination::Chats, "Escape should close {dest:?}");
    }
    for dest in [
        NavDestination::Connections,
        NavDestination::Market,
        NavDestination::Library,
        NavDestination::Inbox,
        NavDestination::Notifications,
        NavDestination::Onboarding,
        NavDestination::Plugins,
    ] {
        rig.win
            .update(&mut rig.vcx, |ws, w, cx| {
                ws.navigate_to(dest, Instant::now(), w, cx);
                ws.restore_root_focus(Some(w), cx);
                cx.notify();
            })
            .expect("nav page");
        rig.vcx.run_until_parked();
        rig.key("escape");
        let after = rig
            .win
            .read_with(&rig.vcx, |ws, _| ws.shell.active_nav)
            .expect("nav");
        assert_eq!(after, dest, "Escape must keep workspace page {dest:?} open");
    }
}

#[gpui::test]
fn row28_escape_in_sidebar_search_clears_then_closes_and_focuses_toggle(cx: &mut TestAppContext) {
    let mut rig = Rig::open(cx);
    rig.arm_draft();
    rig.win
        .update(&mut rig.vcx, |ws, w, cx| {
            ws.open_sidebar_search(w, cx);
            ws.workspace
                .sidebar
                .apply(SidebarAction::SetSearch("alpha".into()));
            cx.notify();
        })
        .expect("open search");
    rig.vcx.run_until_parked();

    // 1st Escape clears the query while leaving search open and focused.
    rig.key("escape");
    let (q, open, focused) = rig
        .win
        .read_with(&rig.vcx, |ws, _| {
            let sb = &ws.workspace.sidebar;
            (
                sb.search_query.clone(),
                sb.is_search_visible(),
                sb.search_focused,
            )
        })
        .expect("read search");
    assert_eq!(q, "");
    assert!(open && focused);

    // 2nd Escape closes search and returns focus to sidebar-search-toggle (portal-sidebar-head.tsx:177).
    rig.key("escape");
    let (open, toggle_focused, composer_focused) = rig
        .win
        .update(&mut rig.vcx, |ws, w, cx| {
            (
                ws.workspace.sidebar.is_search_visible(),
                wings_sidebar::is_search_toggle_focused(w, cx),
                ws.composer_input.focus_handle(cx).is_focused(w),
            )
        })
        .expect("read closed");
    assert!(!open);
    assert!(
        toggle_focused,
        "focus should return to sidebar search toggle"
    );
    assert!(!composer_focused);
}

#[gpui::test]
fn row27_closing_delete_and_rename_and_lightbox_restores_opener_focus(cx: &mut TestAppContext) {
    let mut rig = Rig::open(cx);
    let sid = rig
        .win
        .read_with(&rig.vcx, |ws, _| {
            ws.shell.tabs.first().map(|t| t.id.clone()).expect("tab")
        })
        .expect("sid");

    // Delete modal opened while composer is focused -> Escape returns focus to composer.
    rig.arm_draft();
    let s1 = sid.clone();
    rig.win
        .update(&mut rig.vcx, |ws, w, cx| {
            ws.begin_delete_session(&s1, w, cx);
        })
        .expect("open delete");
    rig.vcx.run_until_parked();
    assert!(!rig.composer_focused());
    rig.key("escape");
    assert!(
        rig.composer_focused(),
        "delete Escape should restore composer"
    );

    // Rename modal opened while composer is focused -> Escape and Enter save restore composer.
    let s2 = sid.clone();
    rig.win
        .update(&mut rig.vcx, |ws, w, cx| {
            ws.begin_rename_session(&s2, w, cx);
        })
        .expect("open rename");
    rig.vcx.run_until_parked();
    assert!(!rig.composer_focused());
    rig.key("escape");
    assert!(
        rig.composer_focused(),
        "rename Escape should restore composer"
    );

    let s3 = sid.clone();
    rig.win
        .update(&mut rig.vcx, |ws, w, cx| {
            ws.begin_rename_session(&s3, w, cx);
            ws.rename_input
                .update(cx, |i, cx| i.set_text("Renamed", cx));
            ws.confirm_rename_session(cx);
        })
        .expect("confirm rename");
    rig.vcx.run_until_parked();
    assert!(
        rig.composer_focused(),
        "rename confirm should restore composer"
    );

    // Image lightbox opened while sidebar search toggle is focused -> Escape restores toggle.
    rig.win
        .update(&mut rig.vcx, |ws, w, cx| {
            assert!(wings_sidebar::focus_search_toggle(w, cx));
            ws.workspace.transcript.attachment_images.insert(
                "img-1".into(),
                wings_transcript::model::AttachmentImage {
                    format: wings_transcript::model::AttachmentImageFormat::Png,
                    bytes: std::sync::Arc::from([]),
                },
            );
            assert!(
                crate::workspace_actions::session_actions::image_lightbox::try_open(
                    ws,
                    "img-1",
                    Some(w),
                    cx
                )
            );
        })
        .expect("open lightbox");
    rig.vcx.run_until_parked();
    rig.key("escape");
    let restored = rig
        .win
        .update(&mut rig.vcx, |_, w, cx| {
            wings_sidebar::is_search_toggle_focused(w, cx)
        })
        .expect("read");
    assert!(
        restored,
        "lightbox Escape should restore search toggle focus"
    );
}
