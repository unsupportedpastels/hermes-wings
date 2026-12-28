//! Window key-path tests for shared menu keyboard navigation (rows 10, 13, 14, 15)
//! and Clarify question card keyboard navigation (row 11).

use super::tests::{DRAFT, Rig};
use gpui::{TestAppContext, point};
use wings_composer::model::{ComposerAction, ComposerMenu, EffortLevel};
use wings_protocol::core::ClarifyQuestionItem;
use wings_shell::model::{EmptyPlace, ShellAction};
use wings_sidebar::model::{ContextSubmenu, SidebarAction};
use wings_transcript::model::{ClarifyCardModel, MessageRole, TranscriptMessage};
use wings_ui::{menu_nav, scale::px};

fn cur(rig: &mut Rig, id: &'static str) -> Option<usize> {
    rig.vcx.update(|w, cx| menu_nav::active_cursor(id, w, cx))
}

fn lbl(rig: &mut Rig, id: &'static str) -> Option<String> {
    rig.vcx.update(|w, cx| menu_nav::active_label(id, w, cx))
}

#[gpui::test]
fn row10_composer_effort_attach_more_and_context_menus_navigate_by_keyboard(
    cx: &mut TestAppContext,
) {
    let mut rig = Rig::open(cx);
    let before = rig.arm_draft();

    // Effort picker: Down/End/Home/typeahead + Enter selects effort, draft untouched.
    rig.win
        .update(&mut rig.vcx, |ws, _, cx| {
            ws.workspace.composer.effort_levels = vec![
                EffortLevel::Low,
                EffortLevel::Medium,
                EffortLevel::High,
                EffortLevel::Max,
            ];
            ws.workspace
                .composer
                .apply_action(ComposerAction::SelectEffort(EffortLevel::Low));
            ws.workspace.composer.open_menu = ComposerMenu::Effort;
            cx.notify();
        })
        .expect("open effort");
    rig.vcx.run_until_parked();
    rig.key("down");
    assert!(
        lbl(&mut rig, "composer-effort-menu").is_some(),
        "Down should highlight first effort/option row"
    );
    rig.key("end");
    assert_eq!(
        lbl(&mut rig, "composer-effort-menu").as_deref(),
        Some("Max")
    );
    rig.key("h");
    assert_eq!(
        lbl(&mut rig, "composer-effort-menu").as_deref(),
        Some("High")
    );
    rig.key("enter");
    let (effort, menu) = rig
        .win
        .read_with(&rig.vcx, |ws, _| {
            (
                ws.workspace.composer.active_effort(),
                ws.workspace.composer.open_menu,
            )
        })
        .expect("read");
    assert_eq!(effort, Some(EffortLevel::High));
    assert_eq!(menu, ComposerMenu::None);
    assert_eq!(rig.draft(), DRAFT);
    assert_eq!(rig.msg_count(), before);

    // Attach menu: Down highlights first row, End moves to last, Escape closes.
    rig.win
        .update(&mut rig.vcx, |ws, _, cx| {
            ws.workspace.composer.open_menu = ComposerMenu::Attach;
            cx.notify();
        })
        .expect("open attach");
    rig.vcx.run_until_parked();
    rig.key("down");
    assert_eq!(cur(&mut rig, "composer-attach-menu"), Some(0));
    rig.key("end");
    assert!(cur(&mut rig, "composer-attach-menu").is_some_and(|i| i >= 1));
    rig.key("escape");
    assert_eq!(rig.draft(), DRAFT);

    // More menu: typeahead "w" + Space invokes wake word (dismisses & pushes fixture toast),
    // and typeahead "e" + Right opens Effort submenu.
    rig.win
        .update(&mut rig.vcx, |ws, _, cx| {
            ws.shell.toasts.clear();
            ws.workspace.composer.open_menu = ComposerMenu::More;
            cx.notify();
        })
        .expect("open more");
    rig.vcx.run_until_parked();
    rig.key("w");
    rig.key("space");
    let (more_closed, toast_count) = rig
        .win
        .read_with(&rig.vcx, |ws, _| {
            (
                ws.workspace.composer.open_menu == ComposerMenu::None,
                ws.shell.toasts.len(),
            )
        })
        .expect("more");
    assert!(
        more_closed,
        "Space on wake word row should activate and close More menu"
    );
    assert!(
        toast_count >= 1,
        "Space on wake word should emit fixture voice toast"
    );

    rig.win
        .update(&mut rig.vcx, |ws, _, cx| {
            ws.workspace.composer.open_menu = ComposerMenu::More;
            cx.notify();
        })
        .expect("reopen more");
    rig.vcx.run_until_parked();
    rig.key("e");
    rig.key("right");
    assert_eq!(
        rig.win
            .read_with(&rig.vcx, |ws, _| ws.workspace.composer.open_menu)
            .expect("effort sub"),
        ComposerMenu::Effort,
        "Right on Effort row should open Effort picker"
    );
    rig.key("escape");

    // Composer context menu: skips disabled rows (Cut/Copy on empty selection) on Down.
    rig.win
        .update(&mut rig.vcx, |ws, _, cx| {
            ws.workspace.composer.open_menu = ComposerMenu::Context;
            ws.workspace.composer.menu_ui.context.position = point(px(300.0), px(500.0));
            ws.workspace.composer.menu_ui.context.has_selection = false;
            cx.notify();
        })
        .expect("open ctx");
    rig.vcx.run_until_parked();
    rig.key("down");
    let ctx_lbl = lbl(&mut rig, "composer-context-menu");
    assert!(ctx_lbl.is_some());
    assert_ne!(ctx_lbl.as_deref(), Some("Cut"));
    assert_ne!(ctx_lbl.as_deref(), Some("Copy"));
    rig.key("escape");
    assert_eq!(rig.draft(), DRAFT);
    assert_eq!(rig.msg_count(), before);
}

#[gpui::test]
fn row13_and_14_sidebar_context_submenu_tab_empty_and_status_bar_menus(cx: &mut TestAppContext) {
    let mut rig = Rig::open(cx);
    let sid = rig
        .win
        .read_with(&rig.vcx, |ws, _| {
            ws.shell.tabs.first().map(|t| t.id.clone()).expect("tab")
        })
        .expect("sid");

    // Sidebar context menu: typeahead "a" -> Appearance, Right opens submenu, Left closes it, Escape closes menu.
    let s1 = sid.clone();
    rig.win
        .update(&mut rig.vcx, |ws, _, cx| {
            ws.workspace.sidebar.apply(SidebarAction::OpenContextMenu {
                session_id: s1,
                pinned: false,
                anchor: point(px(120.0), px(200.0)),
            });
            cx.notify();
        })
        .expect("open sb ctx");
    rig.vcx.run_until_parked();
    rig.key("a");
    assert_eq!(
        lbl(&mut rig, "sidebar-context-menu").as_deref(),
        Some("Appearance")
    );
    rig.key("right");
    let sub = rig
        .win
        .read_with(&rig.vcx, |ws, _| ws.workspace.sidebar.active_submenu)
        .expect("sub");
    assert_eq!(sub, Some(ContextSubmenu::Appearance));
    rig.key("down");
    assert_eq!(cur(&mut rig, "sidebar-ctx-appearance-submenu"), Some(0));
    rig.key("left");
    let sub_after = rig
        .win
        .read_with(&rig.vcx, |ws, _| ws.workspace.sidebar.active_submenu)
        .expect("sub after");
    assert_eq!(sub_after, None);
    rig.key("escape");

    // Tab context menu: Down highlights, Right opens Appearance/Color flyout, Left closes flyout.
    rig.win
        .update(&mut rig.vcx, |ws, w, cx| {
            ws.shell.show_tab_bar = true;
            ws.handle_shell_action(ShellAction::OpenTabMenu(sid.clone(), None), w, cx);
            cx.notify();
        })
        .expect("open tab ctx");
    rig.vcx.run_until_parked();
    rig.key("down");
    assert!(cur(&mut rig, "portal-tab-context-menu").is_some());
    rig.key("a");
    rig.key("right");
    assert_eq!(
        rig.win
            .read_with(&rig.vcx, |ws, _| ws.shell.tab_chat.open)
            .expect("tab sub"),
        Some(wings_shell::model::TabSubmenu::Color)
    );
    rig.key("left");
    assert_eq!(
        rig.win
            .read_with(&rig.vcx, |ws, _| ws.shell.tab_chat.open)
            .expect("tab sub closed"),
        None
    );
    rig.key("escape");

    // Empty-area menu: Down -> Home -> Escape.
    rig.win
        .update(&mut rig.vcx, |ws, _, cx| {
            ws.shell.empty_menu = Some((EmptyPlace::Chrome, 200.0, 200.0));
            cx.notify();
        })
        .expect("open empty");
    rig.vcx.run_until_parked();
    rig.key("down");
    rig.key("down");
    rig.key("home");
    assert_eq!(cur(&mut rig, "portal-empty-menu"), Some(0));
    rig.key("escape");

    // Status bar customize menu: Down/End skips locked rows and Enter toggles item.
    rig.win
        .update(&mut rig.vcx, |ws, _, cx| {
            ws.shell.status_bar_open = true;
            ws.shell.status_bar_menu = Some((200.0, 700.0));
            cx.notify();
        })
        .expect("open sb menu");
    rig.vcx.run_until_parked();
    rig.key("down");
    let first_sb = cur(&mut rig, "portal-status-bar-menu");
    assert!(first_sb.is_some());
    rig.key("end");
    assert!(cur(&mut rig, "portal-status-bar-menu") > first_sb);
    rig.key("escape");

    // Notification tray: Down highlights Open introduction link, Escape closes.
    rig.win
        .update(&mut rig.vcx, |ws, _, cx| {
            ws.shell.notifications_open = true;
            cx.notify();
        })
        .expect("open notif");
    rig.vcx.run_until_parked();
    rig.key("down");
    assert!(cur(&mut rig, "portal-notification-tray").is_some());
    rig.key("escape");

    // Sidebar filter menu: Down highlights first row, End jumps to last, Escape closes.
    rig.win
        .update(&mut rig.vcx, |ws, _, cx| {
            ws.workspace.sidebar.filter.menu_open = true;
            cx.notify();
        })
        .expect("open filter");
    rig.vcx.run_until_parked();
    rig.key("down");
    assert_eq!(cur(&mut rig, "sidebar-filter-menu"), Some(0));
    rig.key("end");
    assert!(cur(&mut rig, "sidebar-filter-menu").is_some_and(|i| i >= 2));
    rig.key("escape");

    // Status bar customize menu scrolls highlighted row into view when stepping to bottom checkbox.
    rig.vcx.simulate_resize(gpui::size(px(1200.0), px(340.0)));
    rig.vcx.run_until_parked();
    rig.win
        .update(&mut rig.vcx, |ws, _, cx| {
            ws.shell.status_bar_open = true;
            ws.shell.status_bar_menu = Some((200.0, 300.0));
            cx.notify();
        })
        .expect("reopen sb menu");
    rig.vcx.run_until_parked();
    for _ in 0..8 {
        rig.key("down");
    }
    rig.vcx.run_until_parked();
    let offset_y = rig
        .vcx
        .update(|w, cx| menu_nav::scroll_offset_y("portal-status-bar-menu", w, cx));
    assert!(
        offset_y.is_some_and(|y| y < 0.0),
        "stepping past visible status-bar menu rows should scroll (offset_y={offset_y:?})"
    );
    rig.key("home");
    rig.vcx.run_until_parked();
    let top_y = rig
        .vcx
        .update(|w, cx| menu_nav::scroll_offset_y("portal-status-bar-menu", w, cx));
    assert_eq!(top_y, Some(0.0), "Home should scroll back to top");
    rig.key("escape");
}

#[gpui::test]
fn row15_effort_escape_without_composer_focus_returns_to_trigger_not_root(cx: &mut TestAppContext) {
    let mut rig = Rig::open(cx);
    // Open Effort picker while workspace root (NOT composer) is focused.
    rig.win
        .update(&mut rig.vcx, |ws, w, cx| {
            ws.workspace.composer.effort_levels = vec![EffortLevel::Low, EffortLevel::High];
            ws.workspace.composer.focused = false;
            ws.restore_root_focus(Some(w), cx);
            ws.workspace.composer.open_menu = ComposerMenu::Effort;
            cx.notify();
        })
        .expect("open effort unfocused");
    rig.vcx.run_until_parked();
    rig.key("escape");
    let (closed, trigger_focused, root_focused) = rig
        .win
        .update(&mut rig.vcx, |ws, w, cx| {
            (
                ws.workspace.composer.open_menu == ComposerMenu::None,
                menu_nav::is_trigger_focused("composer-effort-menu", w, cx),
                ws.focus.is_focused(w),
            )
        })
        .expect("read");
    assert!(closed);
    assert!(
        trigger_focused,
        "Escape should return focus to effort trigger"
    );
    assert!(!root_focused, "focus must not drop to workspace root");
    // Ctrl/Cmd+A must NOT select the entire chat transcript after Escape.
    rig.key("secondary-a");
    let has_sel = rig
        .win
        .read_with(&rig.vcx, |ws, _| {
            ws.workspace.transcript.selection.has_selection()
        })
        .expect("sel");
    assert!(
        !has_sel,
        "secondary-a must not select transcript after Escape"
    );
}

#[gpui::test]
fn row11_clarify_card_keys_match_desktop_and_never_steal_from_composer(cx: &mut TestAppContext) {
    let mut rig = Rig::open(cx);
    rig.win
        .update(&mut rig.vcx, |ws, _, cx| {
            ws.workspace.transcript.messages = vec![TranscriptMessage {
                id: "m-c".into(),
                role: MessageRole::Assistant,
                clarify: Some(ClarifyCardModel {
                    id: "c1".into(),
                    prompt: "Choose".into(),
                    questions: vec![ClarifyQuestionItem {
                        qid: "q1".into(),
                        question: "Transport?".into(),
                        choices: vec!["REST".into(), "GraphQL".into()],
                        multi_select: false,
                    }],
                }),
                ..Default::default()
            }]
            .into();
            cx.notify();
        })
        .expect("mount clarify");
    rig.vcx.run_until_parked();

    // When composer IS focused, '1' and Enter must go to composer, NOT the clarify card.
    rig.win
        .update(&mut rig.vcx, |ws, w, cx| {
            ws.composer_input.update(cx, |i, cx| i.set_text("hi", cx));
            ws.focus_composer(w, cx);
        })
        .expect("focus composer");
    rig.vcx.run_until_parked();
    rig.key("1");
    let (draft, sel) = rig
        .win
        .read_with(&rig.vcx, |ws, cx| {
            (
                ws.composer_input.read(cx).text().to_owned(),
                ws.workspace
                    .transcript
                    .clarify_selections
                    .get("c1")
                    .cloned(),
            )
        })
        .expect("read");
    assert_eq!(draft, "hi1");
    assert_eq!(
        sel, None,
        "key meant for composer must never pick clarify choice"
    );

    // When focus moves off composer to workspace root (Desktop body), arrows + 1-9 + Enter work.
    rig.win
        .update(&mut rig.vcx, |ws, w, cx| {
            ws.workspace.composer.focused = false;
            ws.restore_root_focus(Some(w), cx);
        })
        .expect("blur composer");
    rig.vcx.run_until_parked();
    rig.key("down");
    assert_eq!(
        rig.win
            .read_with(&rig.vcx, |ws, _| ws.clarify_slot.cursor.clone())
            .expect("cur"),
        Some(("c1".into(), 0, 1))
    );
    // Out-of-range digit '9' does not pick anything; it falls through to type-to-focus
    // into the composer (matching Desktop `lib/keybinds/composer-focus-keys.ts:118-153`).
    rig.key("9");
    assert_eq!(
        rig.win
            .read_with(&rig.vcx, |ws, _| {
                ws.workspace
                    .transcript
                    .clarify_selections
                    .get("c1")
                    .cloned()
            })
            .expect("sel"),
        None
    );
    assert_eq!(
        rig.win
            .update(&mut rig.vcx, |ws, w, cx| (
                gpui::Focusable::focus_handle(&ws.composer_input, cx).is_focused(w),
                ws.composer_input.read(cx).text().to_owned(),
            ))
            .expect("composer after out-of-range clarify key"),
        (true, "hi19".to_string())
    );
    rig.win
        .update(&mut rig.vcx, |ws, w, cx| {
            ws.workspace.composer.focused = false;
            ws.restore_root_focus(Some(w), cx);
        })
        .expect("re-blur composer");
    rig.vcx.run_until_parked();
    // Digit '2' stages "GraphQL".
    rig.key("2");
    assert_eq!(
        rig.win
            .read_with(&rig.vcx, |ws, _| {
                ws.workspace
                    .transcript
                    .clarify_selections
                    .get("c1")
                    .cloned()
            })
            .expect("sel"),
        Some("GraphQL".into())
    );
    // Enter confirms the staged single-select answer.
    rig.key("enter");
    assert_eq!(
        rig.win
            .read_with(&rig.vcx, |ws, _| { ws.clarify_slot.cursor.clone() })
            .expect("cur cleared"),
        None
    );
}

#[gpui::test]
fn voice_menu_navigates_and_activates_by_keyboard(cx: &mut TestAppContext) {
    let mut rig = Rig::open(cx);
    let before = rig.arm_draft();
    rig.win
        .update(&mut rig.vcx, |ws, _, cx| {
            ws.shell.toasts.clear();
            ws.workspace.composer.open_menu = ComposerMenu::Voice;
            cx.notify();
        })
        .expect("open voice menu");
    rig.vcx.run_until_parked();
    rig.key("down");
    assert_eq!(cur(&mut rig, "composer-voice-menu"), Some(0));
    rig.key("down");
    assert_eq!(cur(&mut rig, "composer-voice-menu"), Some(1));
    // In fixture mode ToggleSpeakReplies dismisses the menu and notifies voice unavailable.
    rig.key("enter");
    let (menu_after_toggle, toast_title) = rig
        .win
        .read_with(&rig.vcx, |ws, _| {
            (
                ws.workspace.composer.open_menu,
                ws.shell.toasts.last().map(|t| t.title.clone()),
            )
        })
        .expect("read after toggle");
    assert_eq!(menu_after_toggle, ComposerMenu::None);
    assert_eq!(
        toast_title.as_deref(),
        Some(wings_i18n::generated::strings::NOTIFICATIONS_VOICE_UNAVAILABLE)
    );
    // Reopen, jump to Voice settings with End, and activate with Enter.
    rig.win
        .update(&mut rig.vcx, |ws, _, cx| {
            ws.workspace.composer.open_menu = ComposerMenu::Voice;
            cx.notify();
        })
        .expect("reopen voice menu");
    rig.vcx.run_until_parked();
    rig.key("end");
    assert_eq!(cur(&mut rig, "composer-voice-menu"), Some(2));
    rig.key("enter");
    let menu = rig
        .win
        .read_with(&rig.vcx, |ws, _| ws.workspace.composer.open_menu)
        .expect("menu closed");
    assert_eq!(menu, ComposerMenu::None);
    assert_eq!(rig.draft(), DRAFT, "draft must stay untouched");
    assert_eq!(rig.msg_count(), before, "no message sent");
}
