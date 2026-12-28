//! Unit and GPUI render tests for [`super`] (`OPT-5` pane skipping and keystroke notify).

use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    Display, EntityInputHandler, Overflow, ScrollHandle, Styled, TestAppContext, VisualTestContext,
    WindowHandle,
};
use serde_json::json;
use tokio::sync::mpsc::unbounded_channel;
use wings_composer::model::{ComposerMenu, ComposerState};
use wings_protocol::core::{Client, Phase};
use wings_transcript::model::{MessageRole, TranscriptMessage};
use wings_ui::Theme;

use super::{
    COMPOSER_EXPAND_TEXT_LEN, ComposerChromeSnapshot, PaneRenderCounts, VisiblePanes,
    keystroke_needs_root_notify, take_pane_render_counts, transcript_scroll_container,
};
use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
use crate::prompt_suggestion_glue::sync_composer_input_suggestion;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{LoadedWorkspace, RuntimeOptions, install_test_guards};

fn snap(text: &str) -> ComposerChromeSnapshot {
    let state = ComposerState {
        text: text.to_owned(),
        ..ComposerState::default()
    };
    ComposerChromeSnapshot::from_state(&state, false)
}

fn draw(vcx: &mut VisualTestContext) {
    vcx.update(|w, cx| {
        w.refresh();
        w.draw(cx).clear(cx);
    });
    vcx.run_until_parked();
}

fn user_msg(id: &str, content: &str) -> TranscriptMessage {
    TranscriptMessage {
        id: id.to_owned(),
        role: MessageRole::User,
        content: content.to_owned(),
        ..TranscriptMessage::default()
    }
}

fn open_connected(
    cx: &mut TestAppContext,
    suggestion: Option<&str>,
) -> (WindowHandle<WingsWorkspace>, VisualTestContext) {
    install_test_guards();
    let (tx, _rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.phase = Phase::Online;
    client.tabs[0].chat.id = "s-1".into();
    client.tabs[0].chat.stored = "s-1".into();
    if let Some(text) = suggestion {
        let ps = &mut client.tabs[0].chat.prompt_suggestion;
        ps.note_start(&json!({ "turn_id": "t1" }));
        ps.note_complete();
        ps.note_suggestion(&json!({ "turn_id": "t1", "text": text }));
    }
    let opts = RuntimeOptions::default();
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        cx.set_global(Pcg(client));
    });
    let win = cx.add_window(|_, cx| {
        WingsWorkspace::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Connected,
            opts,
            cx,
        )
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    win.update(&mut vcx, |ws, w, cx| {
        ws.sync_live_after(w, cx);
        ws.workspace.transcript.messages = vec![user_msg("m-1", "seed")].into();
        sync_composer_input_suggestion(ws, cx);
        cx.notify();
    })
    .expect("seed connected workspace");
    draw(&mut vcx);
    (win, vcx)
}

#[test]
fn keystroke_needs_root_notify_matrix() {
    // Empty and blank (whitespace-only) transitions.
    assert!(keystroke_needs_root_notify(snap(""), snap("a")));
    assert!(keystroke_needs_root_notify(snap("a"), snap("")));
    assert!(keystroke_needs_root_notify(snap(""), snap(" ")));
    assert!(keystroke_needs_root_notify(snap(" "), snap("")));
    assert!(keystroke_needs_root_notify(snap(" "), snap(" a")));
    assert!(keystroke_needs_root_notify(snap(" a"), snap(" ")));
    assert!(!keystroke_needs_root_notify(snap(" "), snap("  ")));

    // Plain mid-sentence typing, mid-word slashes, and email addresses skip notify.
    assert!(!keystroke_needs_root_notify(
        snap("hello worl"),
        snap("hello world")
    ));
    assert!(!keystroke_needs_root_notify(
        snap("hello world"),
        snap("hello worl")
    ));
    assert!(!keystroke_needs_root_notify(
        snap("open src/lib.r"),
        snap("open src/lib.rs")
    ));
    assert!(!keystroke_needs_root_notify(
        snap("mail a@b.c"),
        snap("mail a@b.co")
    ));

    // Leading `/` command trigger open, update, and close.
    assert!(keystroke_needs_root_notify(snap(""), snap("/")));
    assert!(keystroke_needs_root_notify(snap("/"), snap("/h")));
    assert!(keystroke_needs_root_notify(snap("/help"), snap("/help ")));
    assert!(keystroke_needs_root_notify(snap("/"), snap("")));
    assert!(!keystroke_needs_root_notify(
        snap("/help x"),
        snap("/help xy")
    ));

    // Trailing `@` mention trigger open, update, and close (including after newline).
    assert!(keystroke_needs_root_notify(snap("hi "), snap("hi @")));
    assert!(keystroke_needs_root_notify(snap("hi @"), snap("hi @al")));
    assert!(keystroke_needs_root_notify(snap("hi @al"), snap("hi @al ")));
    assert!(keystroke_needs_root_notify(snap("hi @"), snap("hi ")));
    assert!(keystroke_needs_root_notify(snap("hi\n"), snap("hi\n@")));
    assert!(!keystroke_needs_root_notify(
        snap("hi @al x"),
        snap("hi @al xy")
    ));

    // Expanded layout threshold (72 chars, multibyte-safe) and newline toggle.
    let at_72 = "a".repeat(COMPOSER_EXPAND_TEXT_LEN);
    let at_73 = "a".repeat(COMPOSER_EXPAND_TEXT_LEN + 1);
    let at_74 = "a".repeat(COMPOSER_EXPAND_TEXT_LEN + 2);
    assert!(keystroke_needs_root_notify(snap(&at_72), snap(&at_73)));
    assert!(keystroke_needs_root_notify(snap(&at_73), snap(&at_72)));
    assert!(!keystroke_needs_root_notify(snap(&at_73), snap(&at_74)));
    assert!(!keystroke_needs_root_notify(
        snap(&"é".repeat(40)),
        snap(&"é".repeat(41))
    ));
    assert!(keystroke_needs_root_notify(
        snap(&"é".repeat(COMPOSER_EXPAND_TEXT_LEN)),
        snap(&"é".repeat(COMPOSER_EXPAND_TEXT_LEN + 1)),
    ));
    assert!(keystroke_needs_root_notify(snap("hi"), snap("hi\n")));
    assert!(keystroke_needs_root_notify(snap("hi\n"), snap("hi")));
    assert!(!keystroke_needs_root_notify(snap("hi\na"), snap("hi\nab")));

    // Prompt suggestion, history ghost, and open menu flips.
    let base = snap("mid");
    let mut with_ps = base;
    with_ps.prompt_suggestion_active = true;
    assert!(keystroke_needs_root_notify(base, with_ps));
    assert!(keystroke_needs_root_notify(with_ps, base));
    assert!(!keystroke_needs_root_notify(with_ps, with_ps));

    let mut with_ghost = base;
    with_ghost.history_ghost_visible = true;
    assert!(keystroke_needs_root_notify(base, with_ghost));
    assert!(keystroke_needs_root_notify(with_ghost, base));

    let mut with_menu = base;
    with_menu.open_menu = ComposerMenu::Model;
    assert!(keystroke_needs_root_notify(base, with_menu));
    assert!(keystroke_needs_root_notify(with_menu, base));
    assert!(!keystroke_needs_root_notify(with_menu, with_menu));
}

#[test]
fn visible_panes_matrix() {
    assert_eq!(
        VisiblePanes::for_native(false, false, true, true, false),
        VisiblePanes {
            sidebar: false,
            overview: false,
            transcript: false,
            centered_landing: true,
        }
    );
    // Uncentered landing (short viewport) keeps the docked transcript stage.
    assert_eq!(
        VisiblePanes::for_native(true, false, true, false, false),
        VisiblePanes {
            sidebar: true,
            overview: false,
            transcript: true,
            centered_landing: false,
        }
    );
    // Connect card skips transcript even when sidebar/overview are open.
    assert_eq!(
        VisiblePanes::for_native(true, true, false, false, true),
        VisiblePanes {
            sidebar: true,
            overview: true,
            transcript: false,
            centered_landing: false,
        }
    );
    // Session-loading / session-bound (QA-5) keeps transcript mounted.
    assert_eq!(
        VisiblePanes::for_native(false, true, false, true, false),
        VisiblePanes {
            sidebar: false,
            overview: true,
            transcript: true,
            centered_landing: false,
        }
    );
}

#[test]
fn transcript_scroll_container_keeps_block_layout() {
    let mut el = transcript_scroll_container(&ScrollHandle::new(), Theme::dark().stage());
    let style = el.style();
    assert_ne!(style.display, Some(Display::Flex));
    assert_eq!(style.overflow.y, Some(Overflow::Scroll));
}

#[gpui::test]
fn hidden_panes_are_skipped_and_dock_height_syncs(cx: &mut TestAppContext) {
    install_test_guards();
    let opts = RuntimeOptions {
        fixture_mode: true,
        ..RuntimeOptions::default()
    };
    let win = cx.add_window(|w, cx| WingsWorkspace::new_for_options(opts, w, cx));
    let mut vcx = VisualTestContext::from_window(win.into(), cx);

    // Centered landing with both side panes closed skips all three panes.
    win.update(&mut vcx, |ws, _, cx| {
        ws.shell.sidebar_open = false;
        ws.shell.overview_open = false;
        ws.workspace.transcript.messages.clear();
        ws.workspace.transcript.session_loading = false;
        ws.workspace.transcript.has_session = false;
        cx.notify();
    })
    .expect("set centered landing");
    let _ = take_pane_render_counts();
    draw(&mut vcx);
    assert_eq!(take_pane_render_counts(), PaneRenderCounts::ZERO);

    // Opening sidebar builds only sidebar.
    win.update(&mut vcx, |ws, _, cx| {
        ws.shell.sidebar_open = true;
        cx.notify();
    })
    .expect("open sidebar");
    let _ = take_pane_render_counts();
    draw(&mut vcx);
    assert_eq!(
        take_pane_render_counts(),
        PaneRenderCounts {
            sidebar: 1,
            overview: 0,
            transcript: 0,
        }
    );

    // Opening overview builds sidebar and overview, still skipping transcript.
    win.update(&mut vcx, |ws, _, cx| {
        ws.shell.overview_open = true;
        cx.notify();
    })
    .expect("open overview");
    let _ = take_pane_render_counts();
    draw(&mut vcx);
    assert_eq!(
        take_pane_render_counts(),
        PaneRenderCounts {
            sidebar: 1,
            overview: 1,
            transcript: 0,
        }
    );

    // QA-5: session_loading (empty transcript) mounts transcript without welcome flash.
    win.update(&mut vcx, |ws, _, cx| {
        ws.shell.sidebar_open = false;
        ws.shell.overview_open = false;
        ws.workspace.transcript.session_loading = true;
        cx.notify();
    })
    .expect("set session loading");
    let _ = take_pane_render_counts();
    draw(&mut vcx);
    assert!(take_pane_render_counts().transcript >= 1);

    // Active chat mounts transcript and populates dock height via `stage.children[1]`.
    win.update(&mut vcx, |ws, _, cx| {
        ws.workspace.transcript.session_loading = false;
        ws.workspace.transcript.messages = vec![user_msg("m-1", "hello")].into();
        cx.notify();
    })
    .expect("mount message");
    let _ = take_pane_render_counts();
    draw(&mut vcx);
    let counts = take_pane_render_counts();
    assert_eq!((counts.sidebar, counts.overview), (0, 0));
    assert!(counts.transcript >= 1);
    let dock_h = win
        .read_with(&vcx, |ws, _| {
            ws.transcript_follow.dock_height_cell().get().0
        })
        .expect("read dock height");
    assert!(
        dock_h > 0.0,
        "expected positive synced dock height, got {dock_h}"
    );

    // Disconnected live connect card skips transcript when side panes are closed.
    let live_opts = RuntimeOptions::default();
    let live_win = cx.add_window(|_, cx| {
        WingsWorkspace::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Disconnected,
            live_opts,
            cx,
        )
    });
    let mut live_vcx = VisualTestContext::from_window(live_win.into(), cx);
    live_win
        .update(&mut live_vcx, |ws, _, cx| {
            ws.shell.sidebar_open = false;
            ws.shell.overview_open = false;
            ws.workspace.transcript.messages.clear();
            ws.workspace.transcript.session_loading = false;
            assert!(ws.show_connect());
            cx.notify();
        })
        .expect("configure connect card");
    let _ = take_pane_render_counts();
    draw(&mut live_vcx);
    assert_eq!(take_pane_render_counts(), PaneRenderCounts::ZERO);
}

#[gpui::test]
fn plain_typing_skips_root_notify_and_flushes_live_draft(cx: &mut TestAppContext) {
    let (win, mut vcx) = open_connected(cx, Some("Run checks"));
    let notifies = Rc::new(Cell::new(0usize));
    let n_ref = Rc::clone(&notifies);
    let _sub = win
        .update(&mut vcx, |_, _, cx| {
            let entity = cx.entity();
            cx.observe(&entity, move |_, _, _| n_ref.set(n_ref.get() + 1))
        })
        .expect("observe root");

    let type_text = |vcx: &mut VisualTestContext, s: &str| {
        let s = s.to_owned();
        win.update(vcx, |ws, w, cx| {
            ws.composer_input.update(cx, |i, cx| {
                EntityInputHandler::replace_text_in_range(i, None, &s, w, cx);
            });
        })
        .expect("type text");
        vcx.run_until_parked();
    };
    let reset = || notifies.replace(0);
    let drafts = |vcx: &VisualTestContext| {
        win.read_with(vcx, |ws, cx| {
            (
                ws.workspace.composer.text.clone(),
                cx.global::<Pcg>().0.tabs[0].draft.clone(),
            )
        })
        .expect("read drafts")
    };

    // First char hides prompt suggestion and enables send -> notifies root.
    let _ = reset();
    type_text(&mut vcx, "h");
    assert!(reset() >= 1);
    assert_eq!(drafts(&vcx), ("h".into(), "h".into()));

    // Subsequent plain mid-sentence chars skip root notify while keeping `tab.draft` live.
    for ch in ["e", "l", "l", "o", " ", "w", "o", "r", "l", "d"] {
        type_text(&mut vcx, ch);
    }
    assert_eq!(reset(), 0);
    assert_eq!(drafts(&vcx), ("hello world".into(), "hello world".into()));

    // Mention trigger notifies root; trailing non-mention typing does not.
    type_text(&mut vcx, " @");
    assert!(reset() >= 1);
    type_text(&mut vcx, "a ");
    assert!(reset() >= 1);
    type_text(&mut vcx, "ok");
    assert_eq!(reset(), 0);

    // Newline triggers expansion notify.
    type_text(&mut vcx, "\n");
    assert!(reset() >= 1);

    // Clearing draft notifies root; whitespace -> non-blank flips send button.
    win.update(&mut vcx, |ws, w, cx| {
        ws.composer_input.update(cx, |i, cx| {
            i.select_all();
            EntityInputHandler::replace_text_in_range(i, None, "", w, cx);
        });
    })
    .expect("clear draft");
    vcx.run_until_parked();
    assert!(reset() >= 1);
    assert_eq!(drafts(&vcx), ("".into(), "".into()));

    type_text(&mut vcx, " ");
    assert!(reset() >= 1);
    type_text(&mut vcx, " ");
    assert_eq!(reset(), 0);
    type_text(&mut vcx, "x");
    assert!(reset() >= 1);
    assert_eq!(drafts(&vcx), ("  x".into(), "  x".into()));
}

#[gpui::test]
fn cross_lane_glue_dispatches_commands_picker_keys_reply_pulse_and_switch_indicator(
    cx: &mut TestAppContext,
) {
    use gpui::{BorrowAppContext, KeyDownEvent, Keystroke};
    use std::time::{Duration, Instant};
    use wings_composer::model::{ComposerAction as CA, ModelOption, PickerAction, RowEditCaps};
    use wings_protocol::api::Connection;
    use wings_protocol::core::profile_switch::SWITCH_STALLED;
    use wings_shell::context_compact_control::{
        COMPACT_CMD_REQUEST, CompactControlView, clear_compact_control, current_compact_view,
    };
    use wings_shell::model::ShellAction;
    use wings_shell::switch_indicator::SWITCH_INDICATOR_CMD_DISMISS;
    use wings_transcript::model::TranscriptAction;

    install_test_guards();
    clear_compact_control();
    cx.update(|cx| {
        crate::install_notification_response_handler(cx);
        crate::install_notification_response_handler(cx);
    });
    let (tx, mut rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.connect(Connection {
        url: "http://127.0.0.1:8642".into(),
        profile: "default".into(),
        token: "test-session-token".into(),
        ..Default::default()
    });
    while rx.try_recv().is_ok() {}
    client.phase = Phase::Online;
    client.refresh_agents();
    let roster_id = std::iter::from_fn(|| rx.try_recv().ok())
        .find_map(|c| match c {
            wings_protocol::api::Command::Rpc { id, .. } => Some(id),
            _ => None,
        })
        .expect("roster rpc");
    client.event(wings_protocol::api::Event::Result {
        id: roster_id,
        result: Ok(json!({
            "profiles": [
                {"name": "default", "last_session": null, "canonical_session": null, "worker_session": null},
                {"name": "lab", "last_session": null, "canonical_session": null, "worker_session": null}
            ]
        })),
    });
    client.chat = wings_protocol::core::Chat::snapshot(&json!({
        "session_id": "s-1",
        "stored_session_id": "s-1",
        "subscription_id": "sub-1",
        "revision": 3,
        "execution_generation": 7,
        "title": "Glue",
        "messages": [{"role": "user", "content": "hello"}],
        "info": {"usage": {"context_used": 6_000, "context_max": 10_000}}
    }));
    client.tabs[0].queue.canonical.reconcile(
        Some(&json!([{"admission_id": "a-1", "status": "queued", "text": "next"}])),
        None,
        None,
        &[],
    );

    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        cx.set_global(Pcg(client));
    });
    let mut loaded = LoadedWorkspace::empty(Some("http://127.0.0.1:8642".into()));
    loaded.create_new_chat(None);
    let win = cx.add_window(|_, cx| {
        WingsWorkspace::from_loaded(loaded, ConnectionMode::Connected, Default::default(), cx)
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    let key_ev = |spec: &'static str| KeyDownEvent {
        keystroke: Keystroke::parse(spec).unwrap(),
        is_held: false,
        prefer_character_input: false,
    };

    win.update(&mut vcx, |ws, w, cx| {
        // 1. Busy empty-Enter bypasses the empty-draft early return when only canonical rows exist.
        cx.update_global::<Pcg, _>(|g, _| g.0.tabs[0].chat.busy = true);
        ws.workspace.composer.text.clear();
        ws.workspace.composer.open_menu = ComposerMenu::Model;
        ws.submit_live_draft(cx);
        assert_eq!(ws.workspace.composer.open_menu, ComposerMenu::None);
        cx.update_global::<Pcg, _>(|g, _| g.0.tabs[0].chat.busy = false);

        // 2. ShellAction::RunCommand routes compact request into Confirm without unknown toast.
        let toasts_before = ws.shell.toasts.len();
        ws.handle_shell_action(ShellAction::RunCommand(COMPACT_CMD_REQUEST.into()), w, cx);
        assert_eq!(ws.shell.toasts.len(), toasts_before);
        assert!(matches!(
            current_compact_view(),
            Some(CompactControlView::Confirm { .. })
        ));

        // 3. Model picker keys: Shift+Enter toggles favorite, Right opens submenu (unless selected), Left closes.
        ws.workspace.composer.available_models = vec![ModelOption {
            id: "m1".into(),
            display_name: "M1".into(),
            provider: "Nous".into(),
            context_label: String::new(),
            is_selected: true,
            badge: None,
        }];
        ws.workspace.composer.model_picker.slug_grouped = true;
        ws.workspace.composer.model_picker.available_slugs = vec!["nous".into()];
        ws.workspace.composer.model_picker.p2.row_caps.insert(
            "nous::m1".into(),
            RowEditCaps {
                reasoning: true,
                effort_levels: vec![wings_composer::model::EffortLevel::High],
                ..RowEditCaps::default()
            },
        );
        ws.workspace.composer.open_menu = ComposerMenu::Model;
        ws.workspace.composer.model_cursor = Some(0);
        ws.workspace.composer.model_filter_selected = true;
        ws.handle_key_down(&key_ev("right"), w, cx);
        assert!(
            ws.workspace
                .composer
                .model_picker
                .p2
                .open_submenu_key
                .is_none()
        );
        ws.workspace.composer.model_filter_selected = false;
        ws.handle_key_down(&key_ev("right"), w, cx);
        assert_eq!(
            ws.workspace
                .composer
                .model_picker
                .p2
                .open_submenu_key
                .as_deref(),
            Some("nous::m1")
        );
        ws.handle_key_down(&key_ev("left"), w, cx);
        assert!(
            ws.workspace
                .composer
                .model_picker
                .p2
                .open_submenu_key
                .is_none()
        );
        ws.handle_key_down(&key_ev("shift-enter"), w, cx);
        let has_fav = |ws: &WingsWorkspace| {
            ws.workspace
                .composer
                .model_picker
                .favorites
                .iter()
                .any(|f| f == "nous::m1")
        };
        assert!(has_fav(ws));
        ws.handle_composer_action_in(CA::Picker(PickerAction::ToggleActiveFavorite), w, cx);
        assert!(!has_fav(ws));
        ws.handle_composer_action_in(CA::DismissMenu, w, cx);

        // 4. JumpToReply pulses target highlight on both transcript and composer actions.
        ws.workspace.transcript.messages = vec![
            TranscriptMessage {
                id: "m-1".into(),
                role: MessageRole::User,
                content: "hello".into(),
                ..TranscriptMessage::default()
            },
            TranscriptMessage {
                id: "m-2".into(),
                role: MessageRole::Assistant,
                content: "world".into(),
                ..TranscriptMessage::default()
            },
        ]
        .into();
        ws.handle_transcript_action_in(TranscriptAction::JumpToReply("m-1".into()), w, cx);
        assert_eq!(
            ws.workspace
                .transcript
                .selection
                .reply_highlight_target()
                .as_deref(),
            Some("m-1")
        );
        ws.handle_composer_action_in(CA::JumpToReply("m-2".into()), w, cx);
        assert_eq!(
            ws.workspace
                .transcript
                .selection
                .reply_highlight_target()
                .as_deref(),
            Some("m-2")
        );

        // 5. open_agent starts profile switch indicator, sync/render mounts it, dismiss clears it.
        ws.open_agent("lab".into(), false, w, cx);
        cx.update_global::<Pcg, _>(|g, _| {
            let pending =
                g.0.profile_switch
                    .pending
                    .as_mut()
                    .expect("open_agent should arm profile_switch.pending");
            pending.started = Instant::now() - SWITCH_STALLED - Duration::from_secs(1);
            g.0.phase = Phase::Lost;
        });
        ws.sync_from_client(w, cx);
        assert!(
            ws.render_profile_switch_indicator(
                &ws.theme,
                &wings_shell::model::action_handler(|_, _, _| {}),
                cx
            )
            .is_some()
        );
    })
    .unwrap();
    vcx.refresh().unwrap();
    let ind_bounds = vcx
        .debug_bounds("portal-switch-indicator")
        .expect("switch indicator mounted");
    if let Some(stage_bounds) = vcx.debug_bounds("portal-chat-stage") {
        assert!(ind_bounds.bottom() <= stage_bounds.origin.y);
    }

    win.update(&mut vcx, |ws, w, cx| {
        let toasts_before = ws.shell.toasts.len();
        ws.handle_shell_action(
            ShellAction::RunCommand(SWITCH_INDICATOR_CMD_DISMISS.into()),
            w,
            cx,
        );
        assert_eq!(ws.shell.toasts.len(), toasts_before);
        assert!(
            ws.render_profile_switch_indicator(
                &ws.theme,
                &wings_shell::model::action_handler(|_, _, _| {}),
                cx
            )
            .is_none()
        );
    })
    .unwrap();
    vcx.refresh().unwrap();
    assert!(vcx.debug_bounds("portal-switch-indicator").is_none());
    clear_compact_control();
}
