use std::time::Instant;

use gpui::{
    Focusable, KeyDownEvent, Keystroke, Modifiers, VisualTestContext, WindowHandle, point, px,
};
use wings_composer::model::{ComposerAction, ComposerMenu};
use wings_protocol::core::picker_usage::ProviderUsage;
use wings_protocol::core::queue::{BusyInputMode, QueuedPrompt};
use wings_protocol::core::{CatalogProvider, Client, Phase};
use wings_shell::model::{NavDestination, ShellAction};
use wings_sidebar::model::SidebarAction;
use wings_transcript::find::has_mounted_message_blocks;
use wings_transcript::model::{MessageRole, TranscriptMessage};

use crate::delete_modal::DeleteSessionState;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::{ProtocolClientGlobal, register_globals};
use crate::rename_modal::RenameSessionState;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{RuntimeOptions, install_test_guards};

fn msg(id: &str, role: MessageRole, content: &str) -> TranscriptMessage {
    TranscriptMessage {
        id: id.into(),
        role,
        content: content.into(),
        ..TranscriptMessage::default()
    }
}

fn open_ws(
    cx: &mut gpui::TestAppContext,
    messages: Vec<TranscriptMessage>,
) -> (WindowHandle<WingsWorkspace>, VisualTestContext) {
    install_test_guards();
    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        crate::bootstrap::install_app_menus(cx);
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
    })
    .expect("activate window");
    draw(&mut vcx);
    (win, vcx)
}

fn draw(vcx: &mut VisualTestContext) {
    vcx.run_until_parked();
    vcx.update(|w, app| {
        w.refresh();
        w.draw(app).clear(app);
    });
}

fn send(win: WindowHandle<WingsWorkspace>, vcx: &mut VisualTestContext, spec: &str) {
    let os = vcx.update(|_, cx| cx.platform_info().os);
    let ks = Keystroke::parse_with_os(spec, os).expect("valid keystroke");
    vcx.dispatch_keystroke(win.into(), ks);
    vcx.run_until_parked();
}

#[gpui::test]
fn mod_f_guards_surfaces_modals_and_opposite_modifier(cx: &mut gpui::TestAppContext) {
    let (win, mut vcx) = open_ws(cx, vec![msg("m0", MessageRole::User, "hello")]);
    let other_f = if cfg!(target_os = "macos") {
        "ctrl-f"
    } else {
        "cmd-f"
    };
    let is_open = |c: &VisualTestContext| {
        win.read_with(c, |ws, _| ws.workspace.transcript.find.open)
            .unwrap()
    };

    // Resting frame mounts no find bar and no active-row highlight.
    assert!(!is_open(&vcx));
    assert!(vcx.debug_bounds("transcript-find-bar").is_none());
    assert!(vcx.debug_bounds("transcript-find-active-row").is_none());

    // Opposite-OS modifier and alt modifier do not open find.
    for spec in [other_f, "secondary-alt-f"] {
        send(win, &mut vcx, spec);
        assert!(!is_open(&vcx), "spec={spec}");
    }

    // Held repeat does not open find.
    win.update(&mut vcx, |ws, w, cx| {
        let os = cx.platform_info().os;
        let ev = KeyDownEvent {
            keystroke: Keystroke::parse_with_os("secondary-f", os).unwrap(),
            is_held: true,
            prefer_character_input: false,
        };
        ws.handle_key_down(&ev, w, cx);
        assert!(!ws.workspace.transcript.find.open);
    })
    .unwrap();

    // Blocked on Settings, command palette, notifications, model picker, rename/delete modals.
    for mode in 0..6 {
        win.update(&mut vcx, |ws, _, _| {
            ws.shell.active_nav = if mode == 0 {
                NavDestination::Settings
            } else {
                NavDestination::Chats
            };
            ws.shell.command_palette_open = mode == 1;
            ws.shell.notifications_open = mode == 2;
            ws.workspace.composer.open_menu = if mode == 3 {
                ComposerMenu::Model
            } else {
                ComposerMenu::None
            };
            ws.rename = (mode == 4).then(|| RenameSessionState::new("s1".into(), "A".into()));
            ws.delete = (mode == 5).then(|| DeleteSessionState::new("s1".into(), "A".into()));
        })
        .unwrap();
        send(win, &mut vcx, "secondary-f");
        assert!(!is_open(&vcx), "blocked in mode={mode}");
    }
    win.update(&mut vcx, |ws, _, _| {
        ws.shell.active_nav = NavDestination::Chats;
        ws.shell.command_palette_open = false;
        ws.shell.notifications_open = false;
        ws.workspace.composer.open_menu = ComposerMenu::None;
        (ws.rename, ws.delete) = (None, None);
    })
    .unwrap();

    // Opens on Chats, focuses find input, and keeps sidebar search closed.
    send(win, &mut vcx, "secondary-f");
    draw(&mut vcx);
    assert!(is_open(&vcx));
    assert!(vcx.debug_bounds("transcript-find-bar").is_some());
    assert!(
        win.update(&mut vcx, |ws, w, cx| {
            ws.find.input.focus_handle(cx).is_focused(w) && !ws.workspace.sidebar.search_focused
        })
        .unwrap()
    );
}

#[gpui::test]
fn mod_f_prefills_short_single_line_selection_and_steps_keys_and_buttons(
    cx: &mut gpui::TestAppContext,
) {
    let (win, mut vcx) = open_ws(cx, vec![msg("m0", MessageRole::User, "needle")]);

    // Pre-fill from short single-line selection.
    win.update(&mut vcx, |ws, _, _| {
        let msgs = ws.workspace.transcript.messages.clone();
        assert!(ws.workspace.transcript.selection.select_all(&msgs));
    })
    .unwrap();
    send(win, &mut vcx, "secondary-f");
    draw(&mut vcx);
    win.update(&mut vcx, |ws, w, cx| {
        assert_eq!(ws.workspace.transcript.find.query, "needle");
        assert_eq!(ws.find.input.read(cx).text(), "needle");
        assert_eq!(ws.find.input.read(cx).selected_range(), 0..6);
        assert_eq!(ws.workspace.transcript.find.counter_label(), "1 / 1");
        assert!(!ws.workspace.transcript.selection.has_selection());
        assert!(ws.find.input.focus_handle(cx).is_focused(w));
        ws.workspace.transcript.messages.push(msg(
            "m1",
            MessageRole::Assistant,
            "second NEEDLE and third needle",
        ));
        cx.notify();
    })
    .unwrap();
    draw(&mut vcx);
    assert_eq!(
        win.read_with(&vcx, |ws, _| ws.workspace.transcript.find.counter_label())
            .unwrap(),
        "1 / 3"
    );
    assert!(vcx.debug_bounds("transcript-find-active-row").is_none());
    let marks = win
        .read_with(&vcx, |ws, _| {
            wings_transcript::find::marks::debug_painted_marks(&ws.workspace.transcript.selection)
        })
        .unwrap();
    assert_eq!(marks.len(), 3, "expected 3 inline marks, got {marks:?}");
    assert_eq!(marks.iter().filter(|m| m.active).count(), 1);
    let active_mark = marks.iter().find(|m| m.active).unwrap();
    let inactive_mark = marks.iter().find(|m| !m.active).unwrap();
    assert_ne!(active_mark.bg, inactive_mark.bg);

    // Enter / Shift+Enter in focused find input step forward and backward (wrapping).
    send(win, &mut vcx, "enter");
    assert_eq!(
        win.read_with(&vcx, |ws, _| ws.workspace.transcript.find.counter_label())
            .unwrap(),
        "2 / 3"
    );
    send(win, &mut vcx, "shift-enter");
    assert_eq!(
        win.read_with(&vcx, |ws, _| ws.workspace.transcript.find.counter_label())
            .unwrap(),
        "1 / 3"
    );
    send(win, &mut vcx, "shift-enter");
    assert_eq!(
        win.read_with(&vcx, |ws, _| ws.workspace.transcript.find.counter_label())
            .unwrap(),
        "3 / 3"
    );

    // Mod+G / Mod+Shift+G work even when composer holds focus; bare Enter there does not step.
    win.update(&mut vcx, |ws, w, cx| {
        ws.focus_composer(w, cx);
    })
    .unwrap();
    send(win, &mut vcx, "enter");
    assert_eq!(
        win.read_with(&vcx, |ws, _| ws.workspace.transcript.find.counter_label())
            .unwrap(),
        "3 / 3"
    );
    send(win, &mut vcx, "secondary-g");
    assert_eq!(
        win.read_with(&vcx, |ws, _| ws.workspace.transcript.find.counter_label())
            .unwrap(),
        "1 / 3"
    );
    send(win, &mut vcx, "secondary-shift-g");
    assert_eq!(
        win.read_with(&vcx, |ws, _| ws.workspace.transcript.find.counter_label())
            .unwrap(),
        "3 / 3"
    );

    // Re-pressing Mod+F preserves existing query and re-focuses find input.
    send(win, &mut vcx, "secondary-f");
    win.update(&mut vcx, |ws, w, cx| {
        assert_eq!(ws.workspace.transcript.find.query, "needle");
        assert!(ws.find.input.focus_handle(cx).is_focused(w));
    })
    .unwrap();

    // Appending a message while open recomputes matches on render, preserving active match.
    win.update(&mut vcx, |ws, _, cx| {
        ws.workspace
            .transcript
            .messages
            .push(msg("m2", MessageRole::User, "fourth needle"));
        cx.notify();
    })
    .unwrap();
    draw(&mut vcx);
    assert_eq!(
        win.read_with(&vcx, |ws, _| ws.workspace.transcript.find.counter_label())
            .unwrap(),
        "3 / 4"
    );

    // Clicking Next, Prev, and Close buttons drives FindAction directly.
    let next_pt = vcx
        .debug_bounds("transcript-find-next")
        .expect("next button")
        .center();
    vcx.simulate_click(next_pt, Modifiers::none());
    vcx.run_until_parked();
    assert_eq!(
        win.read_with(&vcx, |ws, _| ws.workspace.transcript.find.counter_label())
            .unwrap(),
        "4 / 4"
    );
    let prev_pt = vcx
        .debug_bounds("transcript-find-prev")
        .expect("prev button")
        .center();
    vcx.simulate_click(prev_pt, Modifiers::none());
    vcx.run_until_parked();
    assert_eq!(
        win.read_with(&vcx, |ws, _| ws.workspace.transcript.find.counter_label())
            .unwrap(),
        "3 / 4"
    );
    let close_pt = vcx
        .debug_bounds("transcript-find-close")
        .expect("close button")
        .center();
    vcx.simulate_click(close_pt, Modifiers::none());
    draw(&mut vcx);
    assert!(
        win.read_with(&vcx, |ws, cx| {
            !ws.workspace.transcript.find.open && ws.find.input.read(cx).text().is_empty()
        })
        .unwrap()
    );
    assert!(vcx.debug_bounds("transcript-find-bar").is_none());

    // Multiline and overly long selections are NOT pre-filled.
    for raw in ["line one\nline two", &"x".repeat(121)] {
        win.update(&mut vcx, |ws, _, _| {
            ws.workspace.transcript.messages = vec![msg("m0", MessageRole::User, raw)].into();
            let one = ws.workspace.transcript.messages.clone();
            assert!(ws.workspace.transcript.selection.select_all(&one));
        })
        .unwrap();
        send(win, &mut vcx, "secondary-f");
        assert_eq!(
            win.read_with(&vcx, |ws, _| ws.workspace.transcript.find.query.clone())
                .unwrap(),
            ""
        );
        send(win, &mut vcx, "escape");
    }
}

#[gpui::test]
fn escape_returns_focus_respects_selection_and_queued_edit_priority_and_busy_turn(
    cx: &mut gpui::TestAppContext,
) {
    let (win, mut vcx) = open_ws(cx, vec![msg("m0", MessageRole::User, "hello world")]);

    // Opened from composer -> Escape returns focus to composer and does not cancel busy turn.
    win.update(&mut vcx, |ws, w, cx| {
        ws.workspace.composer.busy = true;
        ws.workspace.transcript.busy = true;
        ws.focus_composer(w, cx);
    })
    .unwrap();
    send(win, &mut vcx, "secondary-f");
    send(win, &mut vcx, "escape");
    win.update(&mut vcx, |ws, w, cx| {
        assert!(!ws.workspace.transcript.find.open);
        assert!(ws.composer_input.focus_handle(cx).is_focused(w));
        assert!(ws.workspace.composer.busy && ws.workspace.transcript.busy);
    })
    .unwrap();

    // Opened from root -> selection takes Escape priority before closing find bar.
    win.update(&mut vcx, |ws, w, cx| {
        w.focus(&ws.focus.clone(), cx);
    })
    .unwrap();
    send(win, &mut vcx, "secondary-f");
    win.update(&mut vcx, |ws, _, _| {
        let msgs = ws.workspace.transcript.messages.clone();
        assert!(ws.workspace.transcript.selection.select_all(&msgs));
    })
    .unwrap();
    send(win, &mut vcx, "escape");
    win.update(&mut vcx, |ws, _, _| {
        assert!(!ws.workspace.transcript.selection.has_selection());
        assert!(ws.workspace.transcript.find.open);
    })
    .unwrap();
    send(win, &mut vcx, "escape");
    win.update(&mut vcx, |ws, w, _| {
        assert!(!ws.workspace.transcript.find.open);
        assert!(ws.focus.is_focused(w));
    })
    .unwrap();

    // Queued-edit takes Escape priority before closing find bar in live mode.
    win.update(&mut vcx, |ws, w, cx| {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut client = Client::new(tx);
        client.phase = Phase::Online;
        let tab = &mut client.tabs[0];
        (tab.chat.id, tab.chat.stored, tab.chat.busy) = ("s1".into(), "s1".into(), true);
        tab.busy_input_mode = Some(BusyInputMode::Queue);
        tab.queue.entries.push(QueuedPrompt {
            id: "q1".into(),
            text: "queued one".into(),
            ..QueuedPrompt::default()
        });
        cx.set_global(ProtocolClientGlobal(client));
        ws.connection_mode = ConnectionMode::Connected;
        ws.project_client_now(cx);
        ws.handle_composer_action(ComposerAction::EditQueuedMessage("q1".into()), cx);
        assert_eq!(
            ws.workspace.composer.queue_ui.editing_id.as_deref(),
            Some("q1")
        );
        w.focus(&ws.focus.clone(), cx);
    })
    .unwrap();
    send(win, &mut vcx, "secondary-f");
    assert!(
        win.read_with(&vcx, |ws, _| ws.workspace.transcript.find.open)
            .unwrap()
    );
    send(win, &mut vcx, "escape");
    win.update(&mut vcx, |ws, _, _| {
        assert!(ws.workspace.composer.queue_ui.editing_id.is_none());
        assert!(ws.workspace.transcript.find.open);
    })
    .unwrap();
    send(win, &mut vcx, "escape");
    assert!(
        win.read_with(&vcx, |ws, _| !ws.workspace.transcript.find.open)
            .unwrap()
    );
}

#[gpui::test]
fn scroll_to_match_unpins_follow_and_scope_changes_close_find_bar(cx: &mut gpui::TestAppContext) {
    let mut messages = Vec::new();
    for i in 0..30 {
        let body = if i == 1 {
            "early beacon match".repeat(20)
        } else if i == 28 {
            "late beacon match".repeat(20)
        } else {
            format!("filler line {i} ").repeat(18)
        };
        messages.push(msg(&format!("m{i}"), MessageRole::Assistant, &body));
    }
    let (win, mut vcx) = open_ws(cx, messages);
    win.update(&mut vcx, |ws, _, _| {
        ws.transcript_scroll.scroll_to_bottom();
    })
    .unwrap();
    draw(&mut vcx);

    send(win, &mut vcx, "secondary-f");
    win.update(&mut vcx, |ws, _, cx| {
        ws.find
            .input
            .update(cx, |inp, cx| inp.set_text("beacon", cx));
        super::apply_query(ws, "beacon".into(), true, cx);
    })
    .unwrap();
    draw(&mut vcx);
    let y_first = win
        .read_with(&vcx, |ws, _| {
            assert_eq!(ws.workspace.transcript.find.active_message_index(), Some(1));
            assert!(!ws.transcript_follow.is_following_bottom());
            f32::from(ws.transcript_scroll.offset().y)
        })
        .unwrap();

    // Stepping to the far match moves the scroll offset downward (more negative).
    while win
        .read_with(&vcx, |ws, _| {
            ws.workspace.transcript.find.active_message_index() == Some(1)
        })
        .unwrap()
    {
        send(win, &mut vcx, "secondary-g");
    }
    draw(&mut vcx);
    let y_late = win
        .read_with(&vcx, |ws, _| {
            assert_eq!(
                ws.workspace.transcript.find.active_message_index(),
                Some(28)
            );
            assert!(!ws.transcript_follow.is_following_bottom());
            f32::from(ws.transcript_scroll.offset().y)
        })
        .unwrap();
    assert!(
        y_late < y_first,
        "expected y_late ({y_late}) < y_first ({y_first})"
    );

    // Switching tabs closes and resets the find bar immediately.
    let (tab_a, tab_b) = win
        .update(&mut vcx, |ws, w, cx| {
            let first = ws
                .workspace
                .active_session_id
                .clone()
                .expect("active session");
            let second = ws.workspace.create_new_chat(Some(&mut ws.shell));
            ws.workspace
                .select_session(Some(&first), Some(&mut ws.shell));
            ws.shell.select_tab(&first);
            super::clear(ws, None, cx);
            super::open_or_refocus(ws, w, cx);
            assert!(ws.workspace.transcript.find.open);
            ws.handle_shell_action(ShellAction::SelectTab(second.clone()), w, cx);
            assert!(!ws.workspace.transcript.find.open);
            assert!(ws.find.input.read(cx).text().is_empty());
            (first, second)
        })
        .unwrap();

    // Switching session via sidebar action closes and resets the find bar.
    assert_ne!(tab_a, tab_b);
    send(win, &mut vcx, "secondary-f");
    win.update(&mut vcx, |ws, w, cx| {
        assert!(ws.workspace.transcript.find.open);
        ws.handle_sidebar_action(SidebarAction::SelectSession(tab_a.clone()), w, cx);
        assert!(!ws.workspace.transcript.find.open);
    })
    .unwrap();

    // Navigating away from Chats closes and resets the find bar.
    send(win, &mut vcx, "secondary-f");
    win.update(&mut vcx, |ws, w, cx| {
        assert!(ws.workspace.transcript.find.open);
        ws.navigate_to(NavDestination::Settings, Instant::now(), w, cx);
        assert!(!ws.workspace.transcript.find.open);
    })
    .unwrap();
}

#[gpui::test]
fn dismiss_menu_and_escape_retire_pending_picker_usage(cx: &mut gpui::TestAppContext) {
    let (win, mut vcx) = open_ws(cx, vec![msg("m0", MessageRole::User, "hi")]);
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    win.update(&mut vcx, |ws, w, cx| {
        let mut client = Client::new(tx);
        client.phase = Phase::Online;
        client.model_catalog.push(CatalogProvider {
            slug: "p".into(),
            name: "P".into(),
            models: vec!["m1".into()],
            authenticated: Some(true),
            usage: Some(ProviderUsage {
                on_demand: true,
                ..ProviderUsage::default()
            }),
            ..CatalogProvider::default()
        });
        cx.set_global(ProtocolClientGlobal(client));
        ws.connection_mode = ConnectionMode::Connected;
        ws.handle_composer_action_in(ComposerAction::ToggleMenu(ComposerMenu::Model), w, cx);
        assert!(cx.global::<ProtocolClientGlobal>().0.picker_usage_loading());
    })
    .unwrap();
    while rx.try_recv().is_ok() {}

    // Escape closes the model picker and retires the pending usage read.
    send(win, &mut vcx, "escape");
    win.update(&mut vcx, |ws, w, cx| {
        assert_eq!(ws.workspace.composer.open_menu, ComposerMenu::None);
        assert!(!cx.global::<ProtocolClientGlobal>().0.picker_usage_loading());
        // Immediate reopen sends a fresh usage read instead of deduplicating against the stale one.
        ws.handle_composer_action_in(ComposerAction::ToggleMenu(ComposerMenu::Model), w, cx);
        assert!(cx.global::<ProtocolClientGlobal>().0.picker_usage_loading());
        // Direct DismissMenu also retires the pending usage read.
        ws.handle_composer_action_in(ComposerAction::DismissMenu, w, cx);
        assert_eq!(ws.workspace.composer.open_menu, ComposerMenu::None);
        assert!(!cx.global::<ProtocolClientGlobal>().0.picker_usage_loading());
    })
    .unwrap();
    assert!(rx.try_recv().is_ok());
}

#[gpui::test]
fn tall_message_find_step_scrolls_to_later_hit_and_unmounted_falls_back(
    cx: &mut gpui::TestAppContext,
) {
    let body = format!("hit{}hit", "\n\nline".repeat(100));
    let (win, mut vcx) = open_ws(cx, vec![msg("m0", MessageRole::Assistant, &body)]);
    draw(&mut vcx);

    send(win, &mut vcx, "secondary-f");
    win.update(&mut vcx, |ws, _, cx| {
        ws.find.input.update(cx, |inp, cx| inp.set_text("hit", cx));
        super::apply_query(ws, "hit".into(), true, cx);
    })
    .unwrap();
    draw(&mut vcx);
    let (y_first, max_y) = win
        .read_with(&vcx, |ws, _| {
            assert_eq!(ws.workspace.transcript.find.counter_label(), "1 / 2");
            assert_eq!(
                ws.workspace
                    .transcript
                    .find
                    .active_match()
                    .map(|m| m.byte_start),
                Some(0)
            );
            (
                f32::from(ws.transcript_scroll.offset().y),
                f32::from(ws.transcript_scroll.max_offset().y),
            )
        })
        .unwrap();
    assert!(max_y > 500.0, "expected tall overflow, got max_y={max_y}");

    send(win, &mut vcx, "secondary-g");
    draw(&mut vcx);
    let y_second = win
        .read_with(&vcx, |ws, _| {
            assert_eq!(ws.workspace.transcript.find.counter_label(), "2 / 2");
            assert_eq!(
                ws.workspace
                    .transcript
                    .find
                    .active_match()
                    .map(|m| m.byte_start),
                Some(603)
            );
            let vp = ws.transcript_scroll.bounds();
            let vp_top = f32::from(vp.origin.y);
            let vp_bot = vp_top + f32::from(vp.size.height);
            let b = ws
                .workspace
                .transcript
                .selection
                .debug_block_bounds()
                .into_iter()
                .find(|(_, text, _)| text == "linehit")
                .map(|(_, _, b)| b)
                .expect("mounted tail block for second hit");
            let top = f32::from(b.origin.y);
            let bot = top + f32::from(b.size.height);
            assert!(
                bot > vp_top && top < vp_bot,
                "expected tail block [{top}, {bot}] inside viewport [{vp_top}, {vp_bot}]"
            );
            f32::from(ws.transcript_scroll.offset().y)
        })
        .unwrap();
    assert!(
        y_second < y_first - 100.0,
        "expected y_second ({y_second}) well below y_first ({y_first})"
    );

    send(win, &mut vcx, "secondary-shift-g");
    draw(&mut vcx);
    let y_back = win
        .read_with(&vcx, |ws, _| f32::from(ws.transcript_scroll.offset().y))
        .unwrap();
    assert!(
        y_back > y_second + 100.0,
        "expected y_back ({y_back}) above y_second ({y_second})"
    );

    // Unmounted fallback returns `false` without panicking and keeps follow unpinned.
    win.update(&mut vcx, |ws, _, _| {
        let mut hit = ws.workspace.transcript.find.matches[1].clone();
        ws.workspace.transcript.message_tops.borrow_mut().clear();
        assert!(!crate::workspace::workspace_scroll::scroll_to_message_find_match(ws, &hit));
        assert!(!ws.transcript_follow.is_following_bottom());
        hit.message_index = 999;
        assert!(!crate::workspace::workspace_scroll::scroll_to_message_find_match(ws, &hit));
    })
    .unwrap();
}

#[path = "find_incremental_tests.rs"]
mod incremental;

#[gpui::test]
fn off_window_synthetic_top_keeps_pending_scroll_until_mounted(cx: &mut gpui::TestAppContext) {
    let asst = |id: &str, s: &str| msg(id, MessageRole::Assistant, s);
    let tail = format!("\n\n{}", "0123456789".repeat(3)).repeat(30);
    let body = format!("{}hit{tail}", "line\n\n".repeat(100));
    let mut msgs = vec![asst("m0", &body)];
    msgs.extend((1..48).map(|i| asst(&format!("m{i}"), &format!("f{i}\n\nm"))));
    let (win, mut vcx) = open_ws(cx, msgs);
    let to_tail = |v: &mut VisualTestContext| {
        win.update(v, |ws, _, _| {
            let max_y = ws.transcript_scroll.max_offset().y;
            ws.transcript_scroll.set_offset(point(px(0.0), -max_y));
        })
        .unwrap();
        draw(v);
    };
    to_tail(&mut vcx);
    to_tail(&mut vcx);
    win.read_with(&vcx, |ws, _| {
        let tr = &ws.workspace.transcript;
        assert!(tr.message_tops.borrow().contains_key("m0"));
        assert!(!has_mounted_message_blocks(tr, 0));
    })
    .unwrap();
    send(win, &mut vcx, "secondary-f");
    let (y_coarse, hit) = win
        .update(&mut vcx, |ws, _, cx| {
            ws.find.input.update(cx, |inp, cx| inp.set_text("hit", cx));
            super::apply_query(ws, "hit".into(), true, cx);
            assert!(ws.find.pending_scroll.is_some());
            let y = f32::from(ws.transcript_scroll.offset().y);
            (y, ws.workspace.transcript.find.active_match().cloned())
        })
        .unwrap();
    let hit = hit.unwrap();
    // `win.update` flushes the dirty draw: `m0` mounts while `pending_scroll` stays armed.
    win.read_with(&vcx, |ws, _| {
        assert!(has_mounted_message_blocks(&ws.workspace.transcript, 0));
        assert!(
            ws.find.pending_scroll.is_some() && ws.find.pending_scroll_scheduled,
            "after update: pending={} sched={}",
            ws.find.pending_scroll.is_some(),
            ws.find.pending_scroll_scheduled
        );
    })
    .unwrap();
    draw(&mut vcx); // Next frame refines scroll offset to the measured `hit` block.
    win.read_with(&vcx, |ws, _| {
        assert!(ws.find.pending_scroll.is_none());
        let vp = ws.transcript_scroll.bounds();
        let blocks = ws.workspace.transcript.selection.debug_block_bounds();
        let b = blocks.into_iter().find(|(_, t, _)| t == "hit").unwrap().2;
        assert!(b.bottom() > vp.top() && b.top() < vp.bottom());
        let y_after = f32::from(ws.transcript_scroll.offset().y);
        assert!(y_after < y_coarse - 500.0, "{y_after} vs {y_coarse}");
    })
    .unwrap();
    // When blocks never mount, retries stay bounded at `MAX_PENDING_SCROLL_RETRIES`.
    to_tail(&mut vcx);
    win.update(&mut vcx, |ws, _, _| {
        assert!(!has_mounted_message_blocks(&ws.workspace.transcript, 0));
        super::scroll_to_hit(ws, &hit);
        let pinned_y = ws.transcript_scroll.offset().y;
        for _ in 0..super::MAX_PENDING_SCROLL_RETRIES {
            super::flush_pending_scroll(ws);
            assert!(ws.find.pending_scroll.is_some());
            assert_eq!(ws.transcript_scroll.offset().y, pinned_y);
        }
        super::flush_pending_scroll(ws);
        assert!(ws.find.pending_scroll.is_none());
    })
    .unwrap();
}
#[path = "find_marks_tests.rs"]
mod find_marks_tests;
#[path = "toolmodel_p06_tests.rs"]
mod toolmodel_p06_tests;
#[path = "turn_fold_tests.rs"]
mod turn_fold_tests;
#[gpui::test]
fn transcript_search_chords(cx: &mut gpui::TestAppContext) {
    let (win, mut v) = open_ws(cx, vec![msg("m0", MessageRole::User, "needle")]);
    send(win, &mut v, "secondary-f");
    draw(&mut v);
    crate::chat_search::input::tests::search_chords(&mut v, |v| {
        win.read_with(v, |ws, _| ws.workspace.transcript.find.query.clone())
            .unwrap()
    });
}
