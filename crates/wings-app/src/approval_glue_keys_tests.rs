//! Modified-chord isolation, palette stacking, and held-key latch tests for approval cards.

use gpui::{Keystroke, TestAppContext};

use super::super::handle_key;
use super::{ALL, Rig, command, key_event};
use crate::RuntimeOptions;

#[gpui::test]
fn modified_chords_and_held_key_do_not_leak_or_stack_palette(cx: &mut TestAppContext) {
    let mut rig = Rig::open(cx, &[command("ls", &ALL)], false);
    let os = rig.vcx.update(|_, cx| {
        crate::globals::register_globals(cx, RuntimeOptions::default(), None);
        crate::bootstrap::install_app_menus(cx);
        cx.platform_info().os
    });
    // Open dropdown menu: modified chords return false and leave menu/answers untouched.
    rig.click("approval-more");
    for key in [
        "ctrl-down",
        "cmd-down",
        "ctrl-enter",
        "cmd-enter",
        "ctrl-escape",
        "alt-enter",
        "ctrl-k",
        "cmd-k",
    ] {
        let taken = rig.with(|ws, w, cx| handle_key(ws, &key_event(key, false), w, cx));
        assert!(
            !taken,
            "{key} must not be swallowed while approval menu is open"
        );
    }
    rig.with(|ws, _, _| {
        let menu = ws
            .workspace
            .transcript
            .approval_ui
            .menu
            .as_ref()
            .expect("menu stays open");
        assert_eq!(menu.selected, None);
    });
    assert!(rig.answers().is_empty());

    // Plain non-Enter/Escape keys inside the menu must not latch `approval.held`.
    rig.press("down");
    rig.press("a");
    rig.press("shift-enter");
    assert!(rig.answers().is_empty(), "shift-enter must not answer menu");
    assert!(
        !rig.with(|ws, _, _| ws.approval.held),
        "non-enter/escape must not set held"
    );
    rig.press("tab");
    assert!(rig.with(|ws, _, _| ws.workspace.transcript.approval_ui.menu.is_none()));
    assert!(
        !rig.with(|ws, _, _| ws.approval.held),
        "tab must not leave held latched"
    );

    // Pressing secondary-k (ToggleCommandPalette) while the approval menu is open dismisses it.
    rig.click("approval-more");
    rig.vcx.dispatch_keystroke(
        rig.win.into(),
        Keystroke::parse_with_os("secondary-k", os).expect("secondary-k"),
    );
    rig.vcx.run_until_parked();
    rig.with(|ws, _, _| {
        assert!(ws.shell.command_palette_open, "palette should open");
        assert!(
            ws.workspace.transcript.approval_ui.menu.is_none(),
            "menu must close"
        );
    });
    rig.vcx
        .dispatch_action(crate::bootstrap::ToggleCommandPalette);
    rig.vcx.run_until_parked();

    // "Always allow" modal dialog blocks ToggleCommandPalette and ignores modified chords.
    rig.click("approval-more");
    rig.click("approval-menu-always");
    rig.press("right");
    assert!(
        !rig.with(|ws, _, _| ws.approval.held),
        "arrow in confirm must not latch held"
    );
    for key in ["ctrl-enter", "cmd-enter", "ctrl-escape", "cmd-k"] {
        let taken = rig.with(|ws, w, cx| handle_key(ws, &key_event(key, false), w, cx));
        assert!(!taken, "{key} must not be swallowed in confirm dialog");
    }
    rig.press("shift-enter");
    rig.vcx
        .dispatch_action(crate::bootstrap::ToggleCommandPalette);
    rig.vcx.run_until_parked();
    rig.with(|ws, _, _| {
        assert!(
            !ws.shell.command_palette_open,
            "confirm modal blocks palette"
        );
        assert!(ws.workspace.transcript.approval_ui.confirm.is_some());
    });
    assert!(rig.answers().is_empty());
}

#[gpui::test]
fn approval_command_and_job_text_can_be_selected_and_copied(cx: &mut TestAppContext) {
    let mut rig = Rig::open(cx, &[command("echo alpha-beta-gamma", &ALL)], false);
    rig.vcx.update(|_, cx| {
        crate::globals::register_globals(cx, RuntimeOptions::default(), None);
        crate::bootstrap::install_app_menus(cx);
    });
    let _ = rig.vcx.refresh();
    rig.vcx.run_until_parked();
    let bounds = rig
        .vcx
        .debug_bounds("approval-command")
        .expect("approval-command bounds");
    let start = gpui::point(bounds.left() + gpui::px(14.0), bounds.center().y);
    let end = gpui::point(bounds.right() - gpui::px(14.0), bounds.center().y);
    rig.vcx
        .simulate_mouse_move(start, None, gpui::Modifiers::none());
    rig.vcx
        .simulate_mouse_down(start, gpui::MouseButton::Left, gpui::Modifiers::none());
    rig.vcx
        .simulate_mouse_move(end, gpui::MouseButton::Left, gpui::Modifiers::none());
    rig.vcx
        .simulate_mouse_up(end, gpui::MouseButton::Left, gpui::Modifiers::none());
    rig.vcx.run_until_parked();
    let selected = rig.with(|ws, _, _| {
        let tr = &ws.workspace.transcript;
        tr.selection.selected_text(&tr.messages)
    });
    assert!(
        selected.contains("alpha"),
        "dragging across approval-command should select text, got {selected:?}"
    );
    rig.vcx.dispatch_action(crate::bootstrap::Copy);
    rig.vcx.run_until_parked();
    let clip = rig
        .vcx
        .read_from_clipboard()
        .and_then(|c| c.text())
        .unwrap_or_default();
    assert!(
        clip.contains("alpha"),
        "Copy should copy selected command text, got {clip:?}"
    );
    assert!(
        rig.answers().is_empty(),
        "selecting command must not answer"
    );

    // Scheduled job prose is also selectable.
    let job = serde_json::json!({
        "kind": "schedule",
        "command": "<cronjob_manage> (schedule)",
        "description": "Every morning run backup job",
        "choices": ["once", "deny"]
    });
    let mut jrig = Rig::open(cx, &[job], false);
    let _ = jrig.vcx.refresh();
    jrig.vcx.run_until_parked();
    let jb = jrig
        .vcx
        .debug_bounds("approval-job")
        .expect("approval-job bounds");
    let js = gpui::point(jb.left() + gpui::px(14.0), jb.center().y);
    let je = gpui::point(jb.right() - gpui::px(14.0), jb.center().y);
    jrig.vcx
        .simulate_mouse_move(js, None, gpui::Modifiers::none());
    jrig.vcx
        .simulate_mouse_down(js, gpui::MouseButton::Left, gpui::Modifiers::none());
    jrig.vcx
        .simulate_mouse_move(je, gpui::MouseButton::Left, gpui::Modifiers::none());
    jrig.vcx
        .simulate_mouse_up(je, gpui::MouseButton::Left, gpui::Modifiers::none());
    jrig.vcx.run_until_parked();
    let jsel = jrig.with(|ws, _, _| {
        let tr = &ws.workspace.transcript;
        tr.selection.selected_text(&tr.messages)
    });
    assert!(
        jsel.contains("morning"),
        "dragging across approval-job should select text, got {jsel:?}"
    );
}

#[gpui::test]
fn bare_card_mod_enter_matches_pin_queues_with_text_and_held_enter_skips_job(
    cx: &mut TestAppContext,
) {
    // Pin `approval-keys.ts` refuses only Alt and Shift on a bare card:
    // Cmd/Ctrl+Enter approve once, Cmd+Escape denies.
    for (spec, want) in [
        ("cmd-enter", "once"),
        ("ctrl-enter", "once"),
        ("cmd-escape", "deny"),
        ("ctrl-escape", "deny"),
    ] {
        let mut rig = Rig::open(cx, &[command("ls", &ALL)], false);
        let taken = rig.with(|ws, w, cx| handle_key(ws, &key_event(spec, false), w, cx));
        assert!(taken, "{spec} should be handled on bare approval card");
        let answers = rig.answers();
        assert_eq!(answers.len(), 1, "{spec} should send one answer");
        assert_eq!(answers[0].1, want, "{spec} choice mismatch");
    }

    // With text in the focused composer, Cmd+Enter / Ctrl+Enter queues instead of approving.
    for spec in ["cmd-enter", "ctrl-enter"] {
        let mut rig = Rig::open(cx, &[command("ls", &ALL)], false);
        let queued = std::rc::Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
        let queued_cb = std::rc::Rc::clone(&queued);
        rig.with(|ws, w, cx| {
            let input = ws.composer_input.clone();
            cx.subscribe(
                &input,
                move |_, _, ev: &wings_composer::ComposerInputEvent, _| {
                    if let wings_composer::ComposerInputEvent::Queue(text) = ev {
                        queued_cb.borrow_mut().push(text.clone());
                    }
                },
            )
            .detach();
            ws.composer_input
                .update(cx, |i, cx| i.set_text("queue me", cx));
            ws.focus_composer(w, cx);
        });
        rig.vcx.run_until_parked();
        let taken = rig.with(|ws, w, cx| handle_key(ws, &key_event(spec, false), w, cx));
        assert!(
            !taken,
            "{spec} with non-empty composer must not answer card"
        );
        rig.press(spec);
        assert!(
            rig.answers().is_empty(),
            "{spec} with non-empty composer must never approve"
        );
        assert_eq!(
            queued.borrow().as_slice(),
            &["queue me".to_owned()],
            "{spec} with non-empty composer must emit Queue"
        );
    }

    // A held Enter that just answered a command card must not approve the next scheduled job card.
    let job = serde_json::json!({
        "kind": "schedule",
        "command": "<cronjob_manage> (schedule)",
        "description": "Every morning run backup job",
        "choices": ["once", "deny"]
    });
    let mut rig = Rig::open(cx, &[command("ls", &ALL), job], false);
    assert!(rig.with(|ws, w, cx| handle_key(ws, &key_event("enter", false), w, cx)));
    assert_eq!(rig.answers().len(), 1);
    assert!(rig.with(|ws, _, _| ws.approval.held));
    rig.settle("p0");
    assert!(rig.shows("approval-job"));
    assert!(
        rig.hold("enter"),
        "held Enter must stay latched on job card"
    );
    assert!(
        rig.answers().is_empty(),
        "held Enter must not approve the following job card"
    );
    rig.press("enter");
    assert_eq!(rig.answers().len(), 1, "fresh Enter approves the job card");
}

#[gpui::test]
fn combined_card_terminal_lightbox_and_clipboard_key_matrix(cx: &mut TestAppContext) {
    use super::super::{front, handle_ui};
    use gpui::{ClipboardItem, Focusable, point};
    use std::sync::Arc;
    use wings_protocol::core::ClarifyQuestionItem;
    use wings_transcript::model::{
        ApprovalUiAction, AttachmentImage, AttachmentImageFormat, ClarifyCardModel, MessageRole,
        TranscriptAction, TranscriptMessage,
    };
    use wings_ui::field_menu::{self, FieldMenuState};
    use wings_ui::scale::px;

    const PNG_1X1: &[u8] = &[
        137, 80, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 4, 0,
        0, 0, 181, 28, 12, 2, 0, 0, 0, 11, 73, 68, 65, 84, 120, 218, 99, 252, 255, 31, 0, 3, 3, 2,
        0, 239, 162, 167, 91, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
    ];
    let mod_v = if cfg!(target_os = "macos") {
        "cmd-v"
    } else {
        "ctrl-v"
    };
    let mod_enter = if cfg!(target_os = "macos") {
        "cmd-enter"
    } else {
        "ctrl-enter"
    };
    let clear_draft = |rig: &mut Rig| {
        rig.with(|ws, w, cx| {
            ws.composer_input.update(cx, |i, cx| i.clear(cx));
            ws.workspace.composer.text.clear();
            ws.workspace.composer.focused = false;
            w.focus(&ws.focus.clone(), cx);
            cx.notify();
        });
    };
    let draft = |rig: &mut Rig| -> String {
        rig.with(|ws, _, cx| ws.composer_input.read(cx).text().to_owned())
    };
    let assert_no_answers = |rig: &mut Rig, label: &str| {
        assert!(rig.answers().is_empty(), "{label}: card was answered");
    };

    // 1. Bare approval card on root focus: printable keys, Space, and paste (even containing
    //    "\n", "y", "1", ESC) never answer a card (matching Desktop approval-keys.ts:55, only
    //    Enter/Escape answer; keysfocus intentionally routes typing/Space on unfocused root).
    let mut rig = Rig::open(cx, &[command("ls", &ALL)], false);
    rig.vcx
        .write_to_clipboard(ClipboardItem::new_string("y\n1\x1b".into()));
    for k in ["a", "space", "/", "1", mod_v] {
        clear_draft(&mut rig);
        rig.press(k);
        assert_no_answers(&mut rig, k);
    }

    // 2. Approval card with dropdown menu open (no row selected): a, space, enter, /, 1, paste
    //    neither land in composer nor answer.
    clear_draft(&mut rig);
    rig.click("approval-more");
    for k in ["a", "space", "enter", "/", "1", mod_v, mod_enter] {
        rig.press(k);
        assert_eq!(draft(&mut rig), "", "approval menu {k}: leaked to draft");
        assert_no_answers(&mut rig, k);
    }
    rig.press("escape");
    assert_no_answers(&mut rig, "approval menu escape");

    // 3. Approval card with "Always allow" dialog open: a, /, 1, paste, cmd/ctrl-enter stay out
    //    of composer and do not answer; Enter/Space while Cancel is focused cancel, never approve.
    clear_draft(&mut rig);
    rig.with(|ws, w, cx| {
        let id = front(ws).expect("card").id.clone();
        handle_ui(ws, ApprovalUiAction::AskAlways(id), Some(w), cx);
    });
    assert_eq!(rig.dialog_focus(), "cancel");
    for k in ["a", "/", "1", mod_v, mod_enter] {
        rig.press(k);
        assert_eq!(draft(&mut rig), "", "always dialog {k}: leaked to draft");
        assert_no_answers(&mut rig, k);
    }
    // Viewer must refuse to open on top of the Always allow dialog.
    rig.with(|ws, w, cx| {
        ws.workspace.transcript.attachment_images.insert(
            "img-1".into(),
            AttachmentImage {
                format: AttachmentImageFormat::Png,
                bytes: Arc::from(PNG_1X1),
            },
        );
        crate::workspace_actions::session_actions::image_lightbox::try_open(
            ws,
            "img-1",
            Some(w),
            cx,
        );
        assert!(
            !ws.image_lightbox.is_open(),
            "lightbox must not open over Always allow dialog"
        );
    });
    rig.press("space");
    assert_no_answers(&mut rig, "always dialog space on cancel");
    assert_eq!(draft(&mut rig), "");

    // 4. Bare approval covered by 4A/4F floating menus (field_menu, files menu, overview more):
    //    Enter and Escape must never approve or deny the waiting command.
    for menu_kind in ["field", "files", "overview", "browser"] {
        clear_draft(&mut rig);
        rig.with(|ws, w, cx| match menu_kind {
            "field" => {
                let fh = ws.find.input.focus_handle(cx);
                field_menu::open(
                    FieldMenuState {
                        position: point(px(120.0), px(120.0)),
                        has_selection: false,
                        has_text: false,
                        masked: false,
                    },
                    fh,
                    |_| true,
                    |_, _, _| {},
                    w,
                    cx,
                );
                w.focus(&ws.focus.clone(), cx);
            }
            "files" => {
                crate::right_panel::RightPanelState::open_menu_for_test(
                    ws,
                    "files",
                    point(px(120.0), px(120.0)),
                    cx,
                );
            }
            "overview" => {
                ws.workspace.overview.more_open = true;
            }
            "browser" => {
                ws.browser_pane.extras.more_menu = Some(point(px(120.0), px(120.0)));
            }
            _ => unreachable!(),
        });
        rig.press("enter");
        assert_no_answers(&mut rig, menu_kind);
        rig.press("escape");
        assert_no_answers(&mut rig, menu_kind);
        rig.with(|ws, w, cx| {
            let _ = field_menu::dismiss(w, cx);
            ws.browser_pane.tools.dismiss_menus();
            ws.browser_pane.extras.more_menu = None;
            ws.workspace.overview.more_open = false;
        });
    }

    // 5. Image viewer over a waiting approval (even if approval menu was open first):
    //    a, space, enter, /, 1, paste neither land in composer nor answer.
    clear_draft(&mut rig);
    rig.click("approval-more");
    rig.with(|ws, w, cx| {
        assert!(
            crate::workspace_actions::session_actions::image_lightbox::try_open(
                ws,
                "img-1",
                Some(w),
                cx,
            )
        );
        assert!(
            ws.workspace.transcript.approval_ui.menu.is_none(),
            "opening viewer clears approval dropdown"
        );
    });
    for k in ["a", "space", "enter", "/", "1", mod_v, mod_enter] {
        rig.press(k);
        assert_eq!(draft(&mut rig), "", "lightbox over approval {k}: leaked");
        assert_no_answers(&mut rig, k);
    }
    rig.press("escape");
    assert_no_answers(&mut rig, "lightbox over approval escape");
    assert!(rig.with(|ws, _, _| !ws.image_lightbox.is_open()));

    // 6. Live terminal focused over a waiting approval: a, space, enter, /, 1, paste
    //    neither land in composer nor answer the approval.
    clear_draft(&mut rig);
    rig.with(|ws, w, cx| {
        crate::right_panel::terminal::open_fake_live_tab_for_test(ws, w, cx);
        assert!(crate::right_panel::terminal::has_focus(ws, w, cx));
    });
    for k in ["a", "space", "enter", "/", "1", mod_v] {
        rig.press(k);
        assert_eq!(draft(&mut rig), "", "live terminal {k}: leaked to draft");
        assert_no_answers(&mut rig, k);
    }

    // 7. Question card (clarify) without and with its text field focused: paste never submits,
    //    and focused clarify input keeps all keys out of composer without submitting.
    let mut crig = Rig::open(cx, &[], false);
    crig.vcx
        .write_to_clipboard(ClipboardItem::new_string("1\n".into()));
    crig.with(|ws, w, cx| {
        ws.workspace.transcript.messages = vec![TranscriptMessage {
            id: "cm1".into(),
            role: MessageRole::Assistant,
            clarify: Some(ClarifyCardModel {
                id: "cl-1".into(),
                prompt: "Pick".into(),
                questions: vec![ClarifyQuestionItem {
                    qid: "q1".into(),
                    question: "Which?".into(),
                    choices: vec!["One".into(), "Two".into()],
                    multi_select: true,
                }],
            }),
            ..TranscriptMessage::default()
        }]
        .into();
        w.focus(&ws.focus.clone(), cx);
    });
    let clarify_open = |rig: &mut Rig| -> bool {
        rig.with(|ws, _, _| {
            ws.workspace
                .transcript
                .messages
                .iter()
                .any(|m| m.clarify.is_some())
        })
    };
    // Without text field focused: '1' and 'a' stay in clarify (never leak to composer);
    // space, '/', and paste ("1\n") from root focus never submit/answer the card.
    for k in ["1", "a"] {
        crig.press(k);
        assert_eq!(draft(&mut crig), "", "clarify choice {k} leaked to draft");
        assert!(clarify_open(&mut crig), "clarify choice {k} submitted card");
    }
    for k in ["space", "/", mod_v] {
        clear_draft(&mut crig);
        crig.press(k);
        assert!(
            clarify_open(&mut crig),
            "clarify choices {k} submitted card"
        );
    }
    // With text field focused: a, space, /, 1, and paste stay in clarify input, never land in
    // composer, and never submit/emit an RPC. Plain Enter advances/submits clarify (per pin)
    // without leaking into the composer.
    clear_draft(&mut crig);
    crig.with(|ws, w, cx| {
        ws.handle_transcript_action_in(
            TranscriptAction::FocusClarifyInput("cl-1".into(), "q1".into()),
            w,
            cx,
        );
        let h = ws.clarify_input.focus_handle(cx);
        w.focus(&h, cx);
    });
    while crig.rx.try_recv().is_ok() {}
    for k in ["a", "space", "/", "1", mod_v] {
        crig.press(k);
        assert_eq!(draft(&mut crig), "", "clarify input {k}: leaked to draft");
        assert!(
            crig.with(|ws, _, _| ws.clarify_slot.target.is_some()),
            "clarify input {k} unexpectedly deactivated slot"
        );
        assert!(
            crig.rx.try_recv().is_err(),
            "clarify input {k} must not submit/emit RPC"
        );
    }
    crig.press("enter");
    assert_eq!(draft(&mut crig), "", "clarify input enter leaked to draft");
}

#[gpui::test]
fn approval_dropdown_clears_on_settings_and_room_and_native_view_blocks_keys(
    cx: &mut TestAppContext,
) {
    use gpui::ClipboardItem;
    use std::time::Instant;
    use wings_shell::model::NavDestination;
    use wings_sidebar::group_chat_section::{GroupChatAction, GroupChatRow};
    use wings_transcript::approval_state::ApprovalMenu;

    let mut rig = Rig::open(cx, &[command("rm -rf /tmp/x", &ALL)], false);
    let mod_v = if cfg!(target_os = "macos") {
        "cmd-v"
    } else {
        "ctrl-v"
    };
    rig.vcx.update(|_, cx| {
        crate::globals::register_globals(cx, RuntimeOptions::default(), None);
        crate::bootstrap::install_app_menus(cx);
        cx.write_to_clipboard(ClipboardItem::new_string("pasted-secret".into()));
    });

    // 1. Open approval dropdown, select a row, then navigate to Settings: dropdown clears
    //    and Enter/Space/Down do not answer the hidden approval card or leak typing to 1:1 draft.
    rig.click("approval-more");
    rig.press("down");
    rig.with(|ws, w, cx| {
        assert!(ws.workspace.transcript.approval_ui.menu.is_some());
        ws.navigate_to(NavDestination::Settings, Instant::now(), w, cx);
        assert!(
            ws.workspace.transcript.approval_ui.menu.is_none(),
            "navigating to Settings must clear approval dropdown"
        );
        w.focus(&ws.focus.clone(), cx);
    });
    for k in [
        "enter",
        "space",
        "down",
        "a",
        mod_v,
        "cmd-enter",
        "ctrl-enter",
    ] {
        rig.press(k);
    }
    assert!(
        rig.answers().is_empty(),
        "keys on Settings must not answer hidden card"
    );
    assert_eq!(
        rig.with(|ws, _, cx| ws.composer_input.read(cx).text().to_owned()),
        "",
        "typing/paste on Settings must not leak to hidden 1:1 composer"
    );

    // 2. Same-frame race: even if approval_ui.menu is still Some while active_nav is Settings,
    //    handle_key drops it and refuses to answer.
    rig.with(|ws, w, cx| {
        ws.workspace.transcript.approval_ui.menu = Some(ApprovalMenu {
            card: "ap-1".into(),
            selected: Some(0),
        });
        assert!(!handle_key(ws, &key_event("enter", false), w, cx));
        assert!(ws.workspace.transcript.approval_ui.menu.is_none());
    });
    assert!(rig.answers().is_empty());

    // 3. Return to Chats, focus a marked text/NativeView handle (simulating BrowserPane focus):
    //    bare approval Enter/Escape and typing/paste do not answer the card or leak to draft.
    rig.with(|ws, w, cx| {
        ws.navigate_to(NavDestination::Chats, Instant::now(), w, cx);
        let nv_focus = cx.focus_handle();
        wings_ui::text_focus::mark(nv_focus.clone(), cx);
        w.focus(&nv_focus, cx);
    });
    for k in ["enter", "escape", "cmd-enter", "ctrl-enter", "a", mod_v] {
        rig.press(k);
    }
    assert!(
        rig.answers().is_empty(),
        "focused NativeView must not answer bare card"
    );
    assert_eq!(
        rig.with(|ws, _, cx| ws.composer_input.read(cx).text().to_owned()),
        ""
    );

    // 4. Open approval dropdown, then open a group room: dropdown clears and Enter/Space
    //    do not answer the hidden 1:1 approval card.
    rig.click("approval-more");
    rig.press("down");
    rig.with(|ws, w, cx| {
        assert!(ws.workspace.transcript.approval_ui.menu.is_some());
        let key = "canonical:local:default:r-int14".to_owned();
        let mut row = GroupChatRow::default();
        (row.key, row.room_id, row.name) = (key.clone(), "r-int14".into(), "Room".into());
        (row.member_count, row.is_canonical) = (2, true);
        ws.group_chats.sidebar.rooms.push(row);
        crate::workspace_mutations::group_chat_glue::handle_group_action(
            ws,
            GroupChatAction::OpenRoom(key),
            w,
            cx,
        );
        assert!(
            ws.workspace.transcript.approval_ui.menu.is_none(),
            "opening a group room must clear approval dropdown"
        );
        w.focus(&ws.focus.clone(), cx);
    });
    for k in ["enter", "space", "down", "a", mod_v] {
        rig.press(k);
    }
    assert!(
        rig.answers().is_empty(),
        "keys in room must not answer hidden approval card"
    );
    assert_eq!(
        rig.with(|ws, _, cx| ws.composer_input.read(cx).text().to_owned()),
        "",
        "typing/paste in room must not leak to hidden 1:1 composer"
    );
}

#[gpui::test]
fn draft_blocks_implicit_run_but_not_approval_button(cx: &mut TestAppContext) {
    use wings_protocol::core::Attachment;
    for with_file in [false, true] {
        let mut rig = Rig::open(cx, &[command("ls", &ALL)], false);
        if with_file {
            rig.client(|client| {
                let (tx, rx) = std::sync::mpsc::channel();
                let item = Attachment::Bytes {
                    name: "draft.txt".into(),
                    data: b"keep".to_vec(),
                };
                client.stage_files(client.view_id, vec![item], move || {
                    let _ = tx.send(());
                });
                rx.recv_timeout(std::time::Duration::from_secs(15)).unwrap();
                assert!(client.poll_files());
            });
        } else {
            rig.with(|ws, _, cx| {
                ws.composer_input
                    .update(cx, |input, cx| input.set_text("draft", cx));
                ws.workspace.composer.text = "draft".into();
                cx.notify();
            });
        }
        rig.with(|ws, w, cx| ws.restore_root_focus(Some(w), cx));
        for key in ["enter", "cmd-enter", "ctrl-enter"] {
            rig.with(|ws, w, cx| {
                assert!(ws.focus.is_focused(w));
                assert_eq!(
                    ws.workspace.composer.attachments.len(),
                    usize::from(with_file)
                );
                assert_eq!(
                    ws.composer_input.read(cx).text(),
                    if with_file { "" } else { "draft" }
                );
            });
            rig.press(key);
            assert!(rig.answers().is_empty(), "{key}, file={with_file}");
        }
        rig.click("approval-run");
        assert_eq!(rig.answers(), [super::said("p0", "once")]);
    }
}
