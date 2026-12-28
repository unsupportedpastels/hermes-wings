//! Headless GPUI tests for transcript selection, copy/select-all isolation, link clicks,
//! right-click quote-reply, Escape priority, scope reset, and auto-scroll hold.

use gpui::{
    ClipboardItem, Focusable, KeyDownEvent, Keystroke, Modifiers, MouseButton, MouseDownEvent,
    MouseUpEvent, Pixels, Point, VisualTestContext, WindowHandle, point, px,
};
use wings_composer::model::ComposerMenu;
use wings_shell::model::ShellAction;
use wings_transcript::model::{MessageRole, TranscriptMessage};

use super::{can_handle_transcript_selection_key, dismiss};
use crate::bootstrap::{Copy, SelectAll, install_app_menus};
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::register_globals;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{RuntimeOptions, install_test_guards};

pub(super) fn msg(id: &str, role: MessageRole, content: &str) -> TranscriptMessage {
    TranscriptMessage {
        id: id.into(),
        role,
        content: content.into(),
        ..Default::default()
    }
}

pub(super) fn open_workspace(
    cx: &mut gpui::TestAppContext,
    messages: Vec<TranscriptMessage>,
    with_menus: bool,
) -> (WindowHandle<WingsWorkspace>, VisualTestContext) {
    install_test_guards();
    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        if with_menus {
            install_app_menus(cx);
        }
    });
    let win = cx.add_window(|_, cx| {
        let mut loaded = LoadedWorkspace::empty(Some("fixture".into()));
        loaded.create_new_chat(None);
        loaded.transcript.messages = messages.into();
        WingsWorkspace::from_loaded(
            loaded,
            ConnectionMode::Fixture,
            RuntimeOptions::default(),
            cx,
        )
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    win.update(&mut vcx, |ws, w, cx| {
        w.activate_window();
        w.focus(&ws.focus.clone(), cx);
        ws.workspace.composer.focused = false;
    })
    .unwrap();
    pump(&mut vcx);
    (win, vcx)
}

fn click_n(
    vcx: &mut VisualTestContext,
    position: Point<Pixels>,
    click_count: usize,
    modifiers: Modifiers,
) {
    vcx.simulate_mouse_move(position, None, modifiers);
    vcx.simulate_event(MouseDownEvent {
        button: MouseButton::Left,
        position,
        modifiers,
        click_count,
        first_mouse: false,
    });
    vcx.simulate_event(MouseUpEvent {
        button: MouseButton::Left,
        position,
        modifiers,
        click_count,
    });
}

fn primary_mod() -> Modifiers {
    if cfg!(target_os = "macos") {
        Modifiers {
            platform: true,
            ..Default::default()
        }
    } else {
        Modifiers {
            control: true,
            ..Default::default()
        }
    }
}

#[gpui::test]
fn drag_select_copy_link_suppression_and_cmd_click(cx: &mut gpui::TestAppContext) {
    let msgs = vec![
        msg("u1", MessageRole::User, "alpha beta gamma"),
        msg(
            "a1",
            MessageRole::Assistant,
            "Visit [docs](https://example.com/docs) today.",
        ),
    ];
    let (win, mut vcx) = open_workspace(cx, msgs, false);
    let blocks = win
        .read_with(&vcx, |ws, _| {
            ws.workspace.transcript.selection.debug_block_bounds()
        })
        .unwrap();
    let (_, _, user_bounds) = blocks
        .iter()
        .find(|(_, t, _)| t == "alpha beta gamma")
        .expect("user block");
    let mid_y = user_bounds.origin.y + user_bounds.size.height * 0.5;
    let start = point(user_bounds.origin.x + px(1.0), mid_y);
    let end = point(
        user_bounds.origin.x + user_bounds.size.width + px(4.0),
        mid_y,
    );

    drag_n(&mut vcx, start, end, 1);

    let (selected, toasts_before) = win
        .read_with(&vcx, |ws, _| {
            let s = &ws.workspace.transcript.selection;
            (
                s.selected_text(&ws.workspace.transcript.messages),
                ws.shell.toasts.len(),
            )
        })
        .unwrap();
    assert_eq!(selected, "alpha beta gamma");

    // Cmd/Ctrl+C copies silently (no toast).
    win.update(&mut vcx, |ws, w, cx| {
        let ev = KeyDownEvent {
            keystroke: Keystroke {
                modifiers: primary_mod(),
                key: "c".into(),
                key_char: None,
            },
            is_held: false,
            prefer_character_input: false,
        };
        ws.handle_key_down(&ev, w, cx);
    })
    .unwrap();
    assert_eq!(
        vcx.read(|cx| cx.read_from_clipboard().and_then(|c| c.text())),
        Some("alpha beta gamma".to_owned())
    );
    assert_eq!(
        win.read_with(&vcx, |ws, _| ws.shell.toasts.len()).unwrap(),
        toasts_before
    );

    // Drag across link suppresses OpenUrl; subsequent zero-drag click opens the link.
    let links = win
        .read_with(&vcx, |ws, _| {
            ws.workspace.transcript.selection.debug_link_bounds()
        })
        .unwrap();
    let (_, link_bounds) = links
        .iter()
        .find(|(u, _)| u == "https://example.com/docs")
        .expect("link hit bounds");
    let ly = link_bounds.origin.y + link_bounds.size.height * 0.5;
    let l_start = point(link_bounds.origin.x + px(1.0), ly);
    let l_end = point(link_bounds.origin.x + px(12.0), ly);
    drag_n(&mut vcx, l_start, l_end, 1);
    assert!(
        !win.read_with(&vcx, |ws, _| ws.browser_pane.is_active())
            .unwrap(),
        "drag across link must suppress click"
    );

    // Zero-drag click on the same link now succeeds (no stuck pending_mouse_down).
    let l_mid = point(link_bounds.origin.x + link_bounds.size.width * 0.5, ly);
    click_n(&mut vcx, l_mid, 1, Modifiers::default());
    vcx.run_until_parked();
    assert!(
        win.read_with(&vcx, |ws, _| ws.browser_pane.is_active())
            .unwrap(),
        "zero-drag click must still open link"
    );

    // Cmd/Ctrl+Click emits external open without reopening/breaking selection.
    // Re-read link bounds because opening browser_pane above splits and shifts the transcript.
    let (_, link_bounds_after) = win
        .read_with(&vcx, |ws, _| {
            ws.workspace.transcript.selection.debug_link_bounds()
        })
        .unwrap()
        .into_iter()
        .find(|(u, _)| u == "https://example.com/docs")
        .expect("link hit bounds after pane open");
    let l_mid_after = point(
        link_bounds_after.origin.x + link_bounds_after.size.width * 0.5,
        link_bounds_after.origin.y + link_bounds_after.size.height * 0.5,
    );
    let _ = crate::workspace_actions::browser_pane::hotkey_tests::take_external_opens();
    click_n(&mut vcx, l_mid_after, 1, primary_mod());
    vcx.run_until_parked();
    assert_eq!(
        crate::workspace_actions::browser_pane::hotkey_tests::take_external_opens(),
        vec!["https://example.com/docs"]
    );
}

#[gpui::test]
fn double_triple_click_shift_click_and_gutter_clear(cx: &mut gpui::TestAppContext) {
    let msgs = vec![msg("a1", MessageRole::Assistant, "hello world again")];
    let (win, mut vcx) = open_workspace(cx, msgs, false);
    let (_, _, bounds) = win
        .read_with(&vcx, |ws, _| {
            ws.workspace.transcript.selection.debug_block_bounds()
        })
        .unwrap()
        .into_iter()
        .find(|(_, t, _)| t == "hello world again")
        .unwrap();
    let y = bounds.origin.y + bounds.size.height * 0.5;
    let p_start = point(bounds.origin.x + px(4.0), y);
    let p_end = point(bounds.origin.x + bounds.size.width + px(4.0), y);

    // Double-click selects the first word ("hello").
    click_n(&mut vcx, p_start, 1, Modifiers::default());
    click_n(&mut vcx, p_start, 2, Modifiers::default());
    vcx.run_until_parked();
    let word = win
        .read_with(&vcx, |ws, _| {
            ws.workspace.transcript.selection.selected_text(&[])
        })
        .unwrap();
    assert_eq!(word, "hello");

    // Shift+Click at end extends selection across the full block.
    vcx.simulate_mouse_move(p_end, None, Modifiers::shift());
    vcx.simulate_click(
        point(bounds.origin.x + bounds.size.width - px(1.0), y),
        Modifiers::shift(),
    );
    vcx.run_until_parked();
    let ext = win
        .read_with(&vcx, |ws, _| {
            ws.workspace.transcript.selection.selected_text(&[])
        })
        .unwrap();
    assert!(
        ext.starts_with("hello") && ext.len() > "hello".len(),
        "ext={ext:?}"
    );

    // Clicking blank gutter clears selection.
    let gutter = point(px(2.0), px(2.0));
    vcx.simulate_mouse_move(gutter, None, Modifiers::default());
    vcx.simulate_click(gutter, Modifiers::default());
    vcx.run_until_parked();
    assert!(
        !win.read_with(&vcx, |ws, _| ws
            .workspace
            .transcript
            .selection
            .has_selection())
            .unwrap()
    );

    // Triple-click selects the whole block.
    for count in 1..=3 {
        click_n(&mut vcx, p_start, count, Modifiers::default());
    }
    vcx.run_until_parked();
    assert_eq!(
        win.read_with(&vcx, |ws, _| ws
            .workspace
            .transcript
            .selection
            .selected_text(&[]))
            .unwrap(),
        "hello world again"
    );
}

#[gpui::test]
fn right_click_reply_and_copy_with_escape_priority_and_scroll_hold(cx: &mut gpui::TestAppContext) {
    let msgs = vec![
        msg("u1", MessageRole::User, "first question"),
        msg("a1", MessageRole::Assistant, "second detailed answer"),
    ];
    let (win, mut vcx) = open_workspace(cx, msgs, false);
    let blocks = win
        .read_with(&vcx, |ws, _| {
            ws.workspace.transcript.selection.debug_block_bounds()
        })
        .unwrap();
    let (_, _, a_bounds) = blocks
        .iter()
        .find(|(_, t, _)| t == "second detailed answer")
        .unwrap();
    let y = a_bounds.origin.y + a_bounds.size.height * 0.5;
    let p0 = point(a_bounds.origin.x + px(4.0), y);

    // Double-click "second", verify scroll-hold reports active.
    click_n(&mut vcx, p0, 1, Modifiers::default());
    click_n(&mut vcx, p0, 2, Modifiers::default());
    vcx.run_until_parked();
    assert!(
        win.read_with(&vcx, |ws, cx| ws.has_transcript_text_selection(cx))
            .unwrap()
    );

    // Right-click opens context menu with single-message excerpt and Copy text.
    let menu = rclick_menu(win, &mut vcx, p0);
    assert_eq!(menu.selection_text, "second");
    let reply = menu.reply.clone().expect("reply target");
    assert_eq!(reply.message_id.as_deref(), Some("a1"));
    assert_eq!(reply.excerpt, "second");

    // Escape dismisses context menu first, keeping selection; second Escape clears selection.
    win.update(&mut vcx, |ws, _, cx| {
        ws.workspace.composer.busy = true;
        ws.workspace.transcript.busy = true;
        assert!(dismiss(ws));
        assert!(!ws.workspace.transcript.selection.has_context_menu());
        assert!(ws.workspace.transcript.selection.has_selection());
        assert!(ws.workspace.composer.busy);
        assert!(dismiss(ws));
        assert!(!ws.workspace.transcript.selection.has_selection());
        assert!(ws.workspace.composer.busy);
        assert!(!ws.has_transcript_text_selection(cx));
    })
    .unwrap();

    // Emitting ReplyTo installs pending_reply and focuses composer.
    win.update(&mut vcx, |ws, w, cx| {
        ws.handle_transcript_action_in(
            wings_transcript::model::TranscriptAction::ReplyTo(reply.clone()),
            w,
            cx,
        );
        assert!(ws.workspace.composer.pending_reply.is_some());
        assert!(ws.composer_input.focus_handle(cx).is_focused(w));
        assert!(!ws.workspace.transcript.selection.has_selection());
    })
    .unwrap();

    // Right-click after select_all falls back to clicked message's own full content.
    win.update(&mut vcx, |ws, w, cx| {
        w.focus(&ws.focus.clone(), cx);
        ws.workspace.composer.focused = false;
    })
    .unwrap();
    pump(&mut vcx);
    win.update(&mut vcx, |ws, _, _| {
        assert!(
            ws.workspace
                .transcript
                .selection
                .select_all(&ws.workspace.transcript.messages)
        );
    })
    .unwrap();
    let fallback = rclick_menu(win, &mut vcx, p0);
    assert_eq!(fallback.reply.unwrap().excerpt, "second detailed answer");
}

#[gpui::test]
fn shortcuts_propagate_when_inputs_or_overlays_focused_and_clear_on_scope_reset(
    cx: &mut gpui::TestAppContext,
) {
    let msgs = vec![msg("a1", MessageRole::Assistant, "transcript body")];
    let (win, mut vcx) = open_workspace(cx, msgs, true);

    // Focusing each accessible ComposerInput declines transcript shortcuts (and propagates actions).
    for which in 0..8 {
        win.update(&mut vcx, |ws, w, cx| {
            let inp = match which {
                0 => ws.composer_input.clone(),
                1 => ws.gateway_input.clone(),
                2 => ws.token_input.clone(),
                3 => ws.rename_input.clone(),
                4 => ws.clarify_input.clone(),
                5 => ws.browser_pane.url_input.clone(),
                6 => ws.group_chats.search_input.clone(),
                _ => ws.group_chats.name_input.clone(),
            };
            w.focus(&inp.focus_handle(cx), cx);
            assert!(
                !can_handle_transcript_selection_key(ws, w, cx),
                "input={which}"
            );
        })
        .unwrap();
    }

    // With composer focused and text selected, Copy/SelectAll do not steal transcript.
    win.update(&mut vcx, |ws, w, cx| {
        cx.write_to_clipboard(ClipboardItem::new_string("sentinel".into()));
        ws.composer_input.update(cx, |i, cx| {
            i.set_text("draft", cx);
            i.select_all();
            cx.notify();
        });
        w.focus(&ws.composer_input.focus_handle(cx), cx);
    })
    .unwrap();
    vcx.dispatch_action(SelectAll);
    vcx.dispatch_action(Copy);
    assert!(
        !win.read_with(&vcx, |ws, _| ws
            .workspace
            .transcript
            .selection
            .has_selection())
            .unwrap()
    );
    assert_ne!(
        vcx.read(|cx| cx.read_from_clipboard().and_then(|c| c.text())),
        Some("transcript body".to_owned())
    );

    // Overlay guards decline shortcuts (sidebar search, command palette, model picker).
    win.update(&mut vcx, |ws, w, cx| {
        w.focus(&ws.focus.clone(), cx);
        ws.workspace.composer.focused = false;
        assert!(can_handle_transcript_selection_key(ws, w, cx));
        ws.workspace.sidebar.search_focused = true;
        assert!(!can_handle_transcript_selection_key(ws, w, cx));
        ws.workspace.sidebar.search_focused = false;
        ws.shell.command_palette_open = true;
        assert!(!can_handle_transcript_selection_key(ws, w, cx));
        ws.shell.command_palette_open = false;
        ws.workspace.composer.open_menu = ComposerMenu::Model;
        assert!(!can_handle_transcript_selection_key(ws, w, cx));
        ws.workspace.composer.open_menu = ComposerMenu::None;
    })
    .unwrap();

    // SelectAll + Copy work when root is focused, then clear on tab switch & preset apply.
    win.update(&mut vcx, |ws, w, cx| {
        w.focus(&ws.focus.clone(), cx);
    })
    .unwrap();
    vcx.dispatch_action(SelectAll);
    assert!(
        win.read_with(&vcx, |ws, _| ws
            .workspace
            .transcript
            .selection
            .has_selection())
            .unwrap()
    );
    vcx.dispatch_action(Copy);
    assert_eq!(
        vcx.read(|cx| cx.read_from_clipboard().and_then(|c| c.text())),
        Some("transcript body".to_owned())
    );
    win.update(&mut vcx, |ws, w, cx| {
        ws.handle_shell_action(ShellAction::NewTab, w, cx);
    })
    .unwrap();
    pump(&mut vcx);
    assert!(
        !win.read_with(&vcx, |ws, _| ws
            .workspace
            .transcript
            .selection
            .has_selection())
            .unwrap()
    );
}

#[gpui::test]
fn nested_list_and_github_link_register_blocks_and_drag_selects_across(
    cx: &mut gpui::TestAppContext,
) {
    let (win, mut vcx) = open_workspace(
        cx,
        vec![
            msg("u1", MessageRole::User, "hi there"),
            msg(
                "a1",
                MessageRole::Assistant,
                "- parent item\n  - child item\n\nSee [repo](https://github.com/nousresearch/hermes).",
            ),
        ],
        false,
    );
    let (blocks, links, has_sel) = win
        .read_with(&vcx, |ws, _| {
            let s = &ws.workspace.transcript.selection;
            (
                s.debug_block_bounds(),
                s.debug_link_bounds(),
                s.has_selection(),
            )
        })
        .unwrap();
    assert!(!has_sel);
    let texts: Vec<&str> = blocks.iter().map(|(_, t, _)| t.as_str()).collect();
    assert!(texts.contains(&"hi there"), "blocks={texts:?}");
    let parent = blocks
        .iter()
        .find(|(_, t, _)| t == "parent item")
        .expect("parent item block")
        .2;
    let child = blocks
        .iter()
        .find(|(_, t, _)| t == "child item")
        .expect("child item block")
        .2;
    assert!(
        links
            .iter()
            .any(|(u, _)| u == "https://github.com/nousresearch/hermes"),
        "links={links:?}"
    );
    let p0 = point(parent.origin.x + px(1.0), parent.origin.y + px(4.0));
    let p1 = point(
        child.origin.x + child.size.width + px(2.0),
        child.origin.y + px(4.0),
    );
    drag_n(&mut vcx, p0, p1, 1);
    let selected = win
        .read_with(&vcx, |ws, _| {
            ws.workspace
                .transcript
                .selection
                .selected_text(&ws.workspace.transcript.messages)
        })
        .unwrap();
    assert!(
        selected.contains("parent item") && selected.contains("child item"),
        "selected={selected:?}"
    );
}

pub(super) fn pump(vcx: &mut VisualTestContext) {
    vcx.refresh().unwrap();
    vcx.run_until_parked();
}

fn drag_n(vcx: &mut VisualTestContext, a: Point<Pixels>, b: Point<Pixels>, click_count: usize) {
    let m = Modifiers::default();
    vcx.simulate_mouse_move(a, None, m);
    vcx.simulate_event(MouseDownEvent {
        button: MouseButton::Left,
        position: a,
        modifiers: m,
        click_count,
        first_mouse: false,
    });
    vcx.simulate_mouse_move(b, Some(MouseButton::Left), m);
    vcx.simulate_mouse_up(b, MouseButton::Left, m);
    vcx.run_until_parked();
}

fn rclick_menu(
    win: WindowHandle<WingsWorkspace>,
    vcx: &mut VisualTestContext,
    p: Point<Pixels>,
) -> wings_transcript::TranscriptContextMenu {
    vcx.simulate_mouse_move(p, None, Modifiers::default());
    vcx.simulate_mouse_down(p, MouseButton::Right, Modifiers::default());
    vcx.simulate_mouse_up(p, MouseButton::Right, Modifiers::default());
    vcx.run_until_parked();
    win.read_with(vcx, |ws, _| {
        ws.workspace.transcript.selection.debug_context_menu()
    })
    .unwrap()
    .expect("context menu")
}

#[gpui::test]
fn pass2_granular_drag_link_menu_reasoning_pulse_and_indent_copy(cx: &mut gpui::TestAppContext) {
    use std::time::Duration;
    use wings_transcript::model::TranscriptAction;
    use wings_transcript::reply_header::REPLY_HIGHLIGHT_MS;
    let body = "alpha beta gamma\n\ndelta epsilon\n\nSee [docs](https://example.com/docs).\n\n```\n    let x = 1;\n    x + 1\n```";
    let mut reasoned = msg("a1", MessageRole::Assistant, body);
    reasoned.reasoning_summary = Some("internal thought trace".into());
    reasoned.reasoning_expanded = true;
    let (win, mut vcx) = open_workspace(cx, vec![reasoned], false);
    let blocks = win
        .read_with(&vcx, |ws, _| {
            ws.workspace.transcript.selection.debug_block_bounds()
        })
        .unwrap();
    let find_b = |s: &str| blocks.iter().find(|(_, t, _)| t == s).expect(s).2;
    let (b_a, b_d, b_t) = (
        find_b("alpha beta gamma"),
        find_b("delta epsilon"),
        find_b("internal thought trace"),
    );
    let (b_c0, b_c1) = (find_b("    let x = 1;"), find_b("    x + 1"));
    let mid = |b: gpui::Bounds<Pixels>, dx: Pixels| {
        point(b.origin.x + dx, b.origin.y + b.size.height * 0.5)
    };
    let sel = |v: &VisualTestContext| {
        win.read_with(v, |ws, _| {
            ws.workspace.transcript.selection.selected_text(&[])
        })
        .unwrap()
    };

    // Drag-after-double-click snaps to words; drag-after-triple-click snaps to blocks.
    let p_a0 = mid(b_a, px(4.0));
    drag_n(&mut vcx, p_a0, mid(b_a, b_a.size.width * 0.45), 2);
    let word_drag = sel(&vcx);
    assert!(
        word_drag == "alpha beta" || word_drag == "alpha beta gamma",
        "got={word_drag:?}"
    );
    drag_n(&mut vcx, mid(b_d, px(4.0)), p_a0, 3);
    assert_eq!(sel(&vcx), "alpha beta gamma\ndelta epsilon");

    // Reasoning body is selectable, omits Reply, and Reply fallback on prose excludes it.
    let p_t0 = mid(b_t, px(1.0));
    drag_n(&mut vcx, p_t0, mid(b_t, b_t.size.width + px(4.0)), 1);
    let r_menu = rclick_menu(win, &mut vcx, p_t0);
    assert!(r_menu.reply.is_none() && r_menu.selection_text == "internal thought trace");
    win.update(&mut vcx, |ws, _, _| {
        let s = &ws.workspace.transcript.selection;
        let _ = (
            s.dismiss_context_menu(),
            s.select_all(&ws.workspace.transcript.messages),
        );
    })
    .unwrap();
    let prose_reply = rclick_menu(win, &mut vcx, p_a0).reply.expect("prose reply");
    assert!(!prose_reply.excerpt.contains("internal thought trace"));
    win.update(&mut vcx, |ws, w, cx| {
        ws.workspace.transcript.selection.clear();
        w.refresh();
        cx.notify();
    })
    .unwrap();
    pump(&mut vcx);

    // Right-click on link exposes URL; Copy link & Open in browser rows work; code keeps indent.
    let lb = win
        .read_with(&vcx, |ws, _| {
            ws.workspace.transcript.selection.debug_link_bounds()
        })
        .unwrap()
        .into_iter()
        .find(|(u, _)| u == "https://example.com/docs")
        .expect("link")
        .1;
    let p_l = mid(lb, lb.size.width * 0.5);
    assert_eq!(
        rclick_menu(win, &mut vcx, p_l).link_url.as_deref(),
        Some("https://example.com/docs")
    );
    pump(&mut vcx);
    let toasts0 = win.read_with(&vcx, |ws, _| ws.shell.toasts.len()).unwrap();
    let copy_lb = vcx
        .debug_bounds("transcript-ctx-copy-link")
        .expect("copy link")
        .center();
    click_n(&mut vcx, copy_lb, 1, Modifiers::default());
    pump(&mut vcx);
    assert_eq!(
        vcx.read(|cx| cx.read_from_clipboard().and_then(|c| c.text()))
            .as_deref(),
        Some("https://example.com/docs")
    );
    assert_eq!(
        win.read_with(&vcx, |ws, _| ws.shell.toasts.len()).unwrap(),
        toasts0
    );
    let _ = rclick_menu(win, &mut vcx, p_l);
    pump(&mut vcx);
    let take_ext = crate::workspace_actions::browser_pane::hotkey_tests::take_external_opens;
    let _ = take_ext();
    let open_lb = vcx
        .debug_bounds("transcript-ctx-open-link")
        .expect("open link")
        .center();
    click_n(&mut vcx, open_lb, 1, Modifiers::default());
    pump(&mut vcx);
    assert_eq!(take_ext(), vec!["https://example.com/docs"]);
    let c0 = mid(b_c0, px(0.5));
    drag_n(&mut vcx, c0, mid(b_c1, b_c1.size.width + px(4.0)), 1);
    assert_eq!(
        rclick_menu(win, &mut vcx, c0).selection_text,
        "    let x = 1;\n    x + 1"
    );

    // JumpToReply pulse ignores missing IDs, arms on valid ID, and clears cleanly on expiry.
    win.update(&mut vcx, |ws, w, cx| {
        assert!(!super::pulse_reply_target(ws, "missing", cx));
        super::handle(ws, TranscriptAction::JumpToReply("a1".into()), Some(w), cx);
        assert_eq!(
            ws.workspace
                .transcript
                .selection
                .reply_highlight_target()
                .as_deref(),
            Some("a1")
        );
    })
    .unwrap();
    pump(&mut vcx);
    assert!(
        win.read_with(&vcx, |ws, _| ws
            .workspace
            .transcript
            .selection
            .debug_has_reply_highlight_task())
            .unwrap()
    );
    vcx.background_executor
        .advance_clock(Duration::from_millis(REPLY_HIGHLIGHT_MS + 50));
    vcx.run_until_parked();
    vcx.refresh().unwrap();
    let (target, task) = win
        .read_with(&vcx, |ws, _| {
            let s = &ws.workspace.transcript.selection;
            (
                s.reply_highlight_target(),
                s.debug_has_reply_highlight_task(),
            )
        })
        .unwrap();
    assert!(target.is_none() && !task);
}

#[gpui::test]
fn drag_edge_auto_scroll_nudges_scroll_and_stops_on_release(cx: &mut gpui::TestAppContext) {
    use std::time::Duration;
    let msgs: Vec<_> = (0..45)
        .map(|i| {
            msg(
                &format!("m{i}"),
                MessageRole::Assistant,
                &format!("Row {i} long line for vertical overflow."),
            )
        })
        .collect();
    let (win, mut vcx) = open_workspace(cx, msgs, false);
    win.update(&mut vcx, |ws, _, cx| {
        ws.transcript_scroll.set_offset(point(px(0.0), px(0.0)));
        cx.notify();
    })
    .unwrap();
    pump(&mut vcx);
    let (vp, max_y, b0) = win
        .read_with(&vcx, |ws, _| {
            (
                ws.transcript_scroll.bounds(),
                ws.transcript_scroll.max_offset().y,
                ws.workspace.transcript.selection.debug_block_bounds()[0].2,
            )
        })
        .unwrap();
    assert!(max_y > px(100.0), "max_y={max_y:?}");
    let start = point(b0.origin.x + px(4.0), b0.origin.y + b0.size.height * 0.5);
    let edge = point(start.x, vp.origin.y + vp.size.height - px(4.0));
    let m = Modifiers::default();
    vcx.simulate_mouse_move(start, None, m);
    vcx.simulate_mouse_down(start, MouseButton::Left, m);
    vcx.simulate_mouse_move(edge, Some(MouseButton::Left), m);
    vcx.background_executor
        .advance_clock(Duration::from_millis(64));
    vcx.run_until_parked();
    let after = win
        .read_with(&vcx, |ws, _| ws.transcript_scroll.offset().y)
        .unwrap();
    assert!(after < px(0.0), "expected downward scroll, got {after:?}");
    vcx.simulate_mouse_up(edge, MouseButton::Left, m);
    vcx.run_until_parked();
    let (stopped, active) = win
        .read_with(&vcx, |ws, _| {
            (
                ws.transcript_scroll.offset().y,
                ws.workspace.transcript.selection.debug_is_auto_scrolling(),
            )
        })
        .unwrap();
    assert!(!active);
    vcx.background_executor
        .advance_clock(Duration::from_millis(120));
    vcx.run_until_parked();
    assert_eq!(
        win.read_with(&vcx, |ws, _| ws.transcript_scroll.offset().y)
            .unwrap(),
        stopped
    );
}
