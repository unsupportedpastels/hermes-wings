//! Unit and GPUI integration tests for `prompt.suggestion` §1 (`PS-2C`) app wiring.

use std::path::PathBuf;

use gpui::{
    App, BorrowAppContext, EntityInputHandler, Focusable, KeyDownEvent, Keystroke, Modifiers,
    PlatformInput, TestAppContext, VisualTestContext, WindowHandle,
};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_composer::model::{AttachmentChip, ComposerAction, ComposerMenu, ComposerState};
use wings_protocol::api::{Command, Event};
use wings_protocol::core::queue::QueueEdit;
use wings_protocol::core::{Client, Model, Phase, Question};
use wings_shell::model::{NavDestination, ShellState};
use wings_webview::{BrowserHost, RecordingWebView, SecondarySurface, WebViewConfig};

use crate::delete_modal::DeleteSessionState;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::{ProtocolClientGlobal as Pcg, WebViewHostGlobal, register_globals};
use crate::live_client::LiveState;
use crate::live_project::project_client;
use crate::prefs::{PREFS_FILE_NAME, load_composer_autopredict_from};
use crate::prompt_suggestion_glue::{
    SuggestionBlockFlags, accept, apply_autopredict_pref, block_flags, dismiss,
    has_blocking_overlay, project_tab_suggestion, sync_composer_input_suggestion,
};
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{RuntimeOptions, install_test_guards};

type CmdRx = UnboundedReceiver<Command>;

fn seed_track(client: &mut Client, tab_idx: usize, turn_id: &str, text: &str) {
    let ps = &mut client.tabs[tab_idx].chat.prompt_suggestion;
    ps.note_start(&json!({ "turn_id": turn_id }));
    ps.note_complete();
    ps.note_suggestion(&json!({ "turn_id": turn_id, "text": text }));
}

fn online_client() -> (Client, CmdRx) {
    let (tx, rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.phase = Phase::Online;
    client.tabs[0].chat.id = "sess-1".into();
    client.tabs[0].chat.stored = "sess-1".into();
    client.tabs[0].chat.subscription = "sub-1".into();
    (client, rx)
}

fn live_window(
    cx: &mut TestAppContext,
) -> (WindowHandle<WingsWorkspace>, VisualTestContext, CmdRx) {
    install_test_guards();
    let (client, mut rx) = online_client();
    let opts = RuntimeOptions::default();
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        cx.set_global(Pcg(client));
    });
    let win = cx.add_window(|w, cx| WingsWorkspace::new_for_options(opts, w, cx));
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    let _ = win.update(&mut vcx, |ws, w, cx| {
        ws.connection_mode = ConnectionMode::Connected;
        ws.project_client_now(cx);
        ws.focus_composer(w, cx);
        cx.notify();
    });
    vcx.run_until_parked();
    while rx.try_recv().is_ok() {}
    (win, vcx, rx)
}

fn key_down(key: &str, modifiers: Modifiers) -> PlatformInput {
    PlatformInput::KeyDown(KeyDownEvent {
        keystroke: Keystroke {
            modifiers,
            key: key.to_owned(),
            key_char: None,
        },
        is_held: false,
        prefer_character_input: false,
    })
}

fn has_send_cmd(rx: &mut CmdRx) -> bool {
    std::iter::from_fn(|| rx.try_recv().ok()).any(|cmd| {
        matches!(
            cmd,
            Command::Rpc { method, .. } if method == "prompt.submit" || method == "session.create"
        )
    })
}

fn mount_recording(ws: &mut WingsWorkspace, cx: &mut App) -> RecordingWebView {
    let bh = BrowserHost::recording(Default::default(), Default::default(), None);
    let rec = RecordingWebView::new(&WebViewConfig::default(), bh);
    let cl = rec.clone();
    ws.secondary.slot_handle = Some(
        cx.update_global::<WebViewHostGlobal, _>(move |g, _| {
            g.test_host_mut()
                .ensure_surface_with(SecondarySurface::Settings, || Ok((Box::new(cl), None)))
        })
        .expect("mount recording webview"),
    );
    rec
}

fn theme_changed_count(rec: &RecordingWebView) -> usize {
    const PFX: &str = "evaluate_script window.__wingsRecv&&window.__wingsRecv(";
    rec.calls()
        .into_iter()
        .filter_map(|c| serde_json::from_str::<Value>(c.strip_prefix(PFX)?.strip_suffix(')')?).ok())
        .filter(|v| v["type"] == "host.themeChanged")
        .count()
}

fn temp_prefs_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("wings-ps2c-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

#[test]
fn all_nine_block_flags_suppress_independently() {
    let base = SuggestionBlockFlags::default();
    assert!(!base.any());
    assert!(!base.voice_conversation_active);

    let setters: [fn(&mut SuggestionBlockFlags); 9] = [
        |f| f.awaiting_input = true,
        |f| f.blocking_prompt = true,
        |f| f.compacting = true,
        |f| f.voice_busy = true,
        |f| f.input_disabled = true,
        |f| f.queue_edit = true,
        |f| f.session_loading = true,
        |f| f.voice_conversation_active = true,
        |f| f.autopredict_disabled = true,
    ];
    for set in setters {
        let mut flags = base;
        set(&mut flags);
        assert!(flags.any(), "expected {flags:?} to block");
    }

    let (mut client, _rx) = online_client();
    let mut live = LiveState::default();
    let mut cp = ComposerState::default();
    seed_track(&mut client, 0, "t1", "  Run cargo check  ");

    let clear = block_flags(&client, &client.tabs[0], &live, &cp);
    assert_eq!(clear, SuggestionBlockFlags::default());
    project_tab_suggestion(&client, &client.tabs[0], &live, &mut cp);
    assert_eq!(cp.prompt_suggestion.as_deref(), Some("Run cargo check"));

    // 1. awaiting_input (+ attention)
    client.tabs[0].chat.questions.push_back(Question {
        id: json!("q1"),
        generation: None,
        approval: false,
        data: json!({}),
        answer: String::new(),
        answers: json!({}),
        waiting: false,
    });
    assert!(block_flags(&client, &client.tabs[0], &live, &cp).awaiting_input);
    project_tab_suggestion(&client, &client.tabs[0], &live, &mut cp);
    assert_eq!(cp.prompt_suggestion, None);
    client.tabs[0].chat.questions.clear();

    // 2. blocking_prompt independently (confirmation without questions)
    client.tabs[0].set_confirmation(Model::default(), "m".into(), "reason".into());
    let f = block_flags(&client, &client.tabs[0], &live, &cp);
    assert!(!f.awaiting_input && f.blocking_prompt);
    project_tab_suggestion(&client, &client.tabs[0], &live, &mut cp);
    assert_eq!(cp.prompt_suggestion, None);
    client.tabs[0].clear_confirmation();

    // 3. compacting
    client.tabs[0]
        .chat
        .receive(&json!({ "type": "status.update", "payload": { "kind": "compacting" } }));
    assert!(block_flags(&client, &client.tabs[0], &live, &cp).compacting);
    project_tab_suggestion(&client, &client.tabs[0], &live, &mut cp);
    assert_eq!(cp.prompt_suggestion, None);
    client.tabs[0]
        .chat
        .receive(&json!({ "type": "status.update", "payload": { "kind": "compacted" } }));

    // 4. voice_busy (voice_active and transcribing)
    cp.voice_active = true;
    assert!(block_flags(&client, &client.tabs[0], &live, &cp).voice_busy);
    cp.voice_active = false;
    cp.transcribing = true;
    assert!(block_flags(&client, &client.tabs[0], &live, &cp).voice_busy);
    cp.transcribing = false;

    // 5. input_disabled (offline and retry)
    client.phase = Phase::Lost;
    assert!(block_flags(&client, &client.tabs[0], &live, &cp).input_disabled);
    client.phase = Phase::Online;
    client.tabs[0].retry = true;
    assert!(block_flags(&client, &client.tabs[0], &live, &cp).input_disabled);
    client.tabs[0].retry = false;

    // 6. queue_edit
    client.tabs[0].queue.editing = Some(QueueEdit {
        entry_id: "e1".into(),
        prior_draft: String::new(),
        prior_files: Vec::new(),
    });
    assert!(block_flags(&client, &client.tabs[0], &live, &cp).queue_edit);
    client.tabs[0].queue.editing = None;

    // 9. autopredict_disabled
    live.composer_autopredict_disabled = true;
    assert!(block_flags(&client, &client.tabs[0], &live, &cp).autopredict_disabled);
    live.composer_autopredict_disabled = false;

    // 7. session_loading (via open_session_in_place, checked last as it replaces chat)
    client.open_session_in_place("sess-2");
    assert!(block_flags(&client, &client.tabs[0], &live, &cp).session_loading);
}

#[test]
fn projection_updates_before_rev_cache_and_isolates_tabs_and_busy() {
    let (mut client, _rx) = online_client();
    let mut live = LiveState::default();
    let mut ws = LoadedWorkspace::empty(None);
    let mut shell = ShellState::default();

    // Prime projection cache (`last_timeline_rev` + `last_projection_key`).
    let _ = project_client(&client, &mut live, &mut ws, &mut shell);
    assert!(live.last_timeline_rev.is_some());
    assert!(live.last_projection_key.is_some());
    assert_eq!(ws.composer.prompt_suggestion, None);

    // `prompt.suggestion` does not bump `timeline_revision`, yet must project immediately.
    seed_track(&mut client, 0, "t1", "Summarize diff");
    let _ = project_client(&client, &mut live, &mut ws, &mut shell);
    assert_eq!(
        ws.composer.prompt_suggestion.as_deref(),
        Some("Summarize diff")
    );

    // Busy / queued / queued_submission / creating suppress projection.
    client.tabs[0].chat.busy = true;
    let _ = project_client(&client, &mut live, &mut ws, &mut shell);
    assert_eq!(ws.composer.prompt_suggestion, None);
    client.tabs[0].chat.busy = false;

    client.tabs[0].chat.queued = 1;
    let _ = project_client(&client, &mut live, &mut ws, &mut shell);
    assert_eq!(ws.composer.prompt_suggestion, None);
    client.tabs[0].chat.queued = 0;

    client.tabs[0].chat.queued_submission = true;
    let _ = project_client(&client, &mut live, &mut ws, &mut shell);
    assert_eq!(ws.composer.prompt_suggestion, None);
    client.tabs[0].chat.queued_submission = false;

    client.tabs[0].creating = Some("pending".into());
    let _ = project_client(&client, &mut live, &mut ws, &mut shell);
    assert_eq!(ws.composer.prompt_suggestion, None);
    client.tabs[0].creating = None;

    // Inactive tab suggestion must not leak into active tab; switching swaps cleanly.
    client.new_tab();
    assert_eq!(client.tabs.len(), 2);
    seed_track(&mut client, 1, "t2", "Tab two hint");
    client.select(0);
    let _ = project_client(&client, &mut live, &mut ws, &mut shell);
    assert_eq!(
        ws.composer.prompt_suggestion.as_deref(),
        Some("Summarize diff")
    );
    client.select(1);
    let _ = project_client(&client, &mut live, &mut ws, &mut shell);
    assert_eq!(
        ws.composer.prompt_suggestion.as_deref(),
        Some("Tab two hint")
    );
    client.select(0);
    let _ = project_client(&client, &mut live, &mut ws, &mut shell);
    assert_eq!(
        ws.composer.prompt_suggestion.as_deref(),
        Some("Summarize diff")
    );

    // `session.reclaimed` clears the suggestion.
    client.event(Event::Notification {
        method: "event".into(),
        params: json!({
            "type": "session.reclaimed",
            "session_id": "sess-1",
            "subscription_id": "sub-1",
        }),
    });
    let _ = project_client(&client, &mut live, &mut ws, &mut shell);
    assert_eq!(ws.composer.prompt_suggestion, None);

    // No active tab clears suggestion.
    client.tabs.clear();
    ws.composer.prompt_suggestion = Some("stale".into());
    let _ = project_client(&client, &mut live, &mut ws, &mut shell);
    assert_eq!(ws.composer.prompt_suggestion, None);
}

#[gpui::test]
fn accept_via_tab_right_and_click_without_sending_and_undo_restores(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = live_window(cx);
    let seed = |win: WindowHandle<WingsWorkspace>, vcx: &mut VisualTestContext, text: &str| {
        let text = text.to_owned();
        win.update(vcx, |ws, w, cx| {
            cx.update_global::<Pcg, _>(|g, _| seed_track(&mut g.0, 0, "t1", &text));
            ws.project_client_now(cx);
            sync_composer_input_suggestion(ws, cx);
            ws.focus_composer(w, cx);
            cx.notify();
        })
        .expect("seed");
        vcx.run_until_parked();
    };

    // 1. Tab accepts, caret at end, does not send, survives `sync_live_draft`, undo restores.
    seed(win, &mut vcx, "Inspect logs");
    vcx.simulate_keystrokes("tab");
    vcx.run_until_parked();
    assert!(!has_send_cmd(&mut rx));
    win.update(&mut vcx, |ws, _, cx| {
        assert_eq!(ws.workspace.composer.text, "Inspect logs");
        assert_eq!(ws.composer_input.read(cx).text(), "Inspect logs");
        assert_eq!(
            ws.composer_input.read(cx).cursor_offset(),
            "Inspect logs".len()
        );
        assert_eq!(ws.workspace.composer.active_prompt_suggestion(), None);
        ws.sync_live_draft(cx);
        assert_eq!(ws.workspace.composer.text, "Inspect logs");
    })
    .expect("verify tab accept");

    vcx.simulate_keystrokes("secondary-z");
    vcx.run_until_parked();
    win.update(&mut vcx, |ws, _, cx| {
        assert_eq!(ws.workspace.composer.text, "");
        assert_eq!(ws.composer_input.read(cx).text(), "");
        assert_eq!(
            ws.workspace.composer.active_prompt_suggestion(),
            Some("Inspect logs")
        );
    })
    .expect("verify undo restores suggestion");

    // 2. Plain Right accepts without sending.
    vcx.simulate_keystrokes("right");
    vcx.run_until_parked();
    assert!(!has_send_cmd(&mut rx));
    win.update(&mut vcx, |ws, _, cx| {
        assert_eq!(ws.workspace.composer.text, "Inspect logs");
        assert_eq!(ws.composer_input.read(cx).text(), "Inspect logs");
    })
    .expect("verify right accept");

    // 3. `AcceptPromptSuggestion` (Tab pill click) accepts and focuses composer without sending.
    vcx.simulate_keystrokes("secondary-z");
    vcx.run_until_parked();
    win.update(&mut vcx, |ws, w, cx| {
        ws.restore_root_focus(Some(w), cx);
        ws.handle_composer_action_in(ComposerAction::AcceptPromptSuggestion, w, cx);
        assert_eq!(ws.workspace.composer.text, "Inspect logs");
        assert!(ws.composer_input.read(cx).focus_handle(cx).is_focused(w));
    })
    .expect("verify action accept");
    assert!(!has_send_cmd(&mut rx));

    // Submitting accepted draft clears suggestion once live client marks busy/sending.
    win.update(&mut vcx, |ws, _, cx| {
        ws.handle_composer_action(ComposerAction::Submit, cx);
    })
    .expect("submit accepted draft");
    assert!(has_send_cmd(&mut rx));
    win.update(&mut vcx, |ws, _, _| {
        assert_eq!(ws.workspace.composer.prompt_suggestion, None);
    })
    .expect("suggestion cleared on submit");
}

#[gpui::test]
fn guards_modifiers_ime_open_menu_and_tab_propagation(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = live_window(cx);

    // Without a suggestion, plain Tab must not stop propagation, and Enter must not send.
    let prop = vcx.update(|w, cx| {
        w.dispatch_event(key_down("tab", Modifiers::none()), cx)
            .propagate
    });
    assert!(prop, "plain Tab should propagate when no suggestion");
    vcx.simulate_keystrokes("enter");
    assert!(!has_send_cmd(&mut rx));

    // Seed suggestion and verify modifier guards + Enter on empty do not accept/dismiss/send.
    win.update(&mut vcx, |ws, w, cx| {
        cx.update_global::<Pcg, _>(|g, _| seed_track(&mut g.0, 0, "t1", "Keep going"));
        ws.project_client_now(cx);
        sync_composer_input_suggestion(ws, cx);
        ws.focus_composer(w, cx);
        cx.notify();
    })
    .expect("seed");
    vcx.run_until_parked();

    for (key, mods) in [
        ("tab", Modifiers::shift()),
        ("tab", Modifiers::control()),
        ("right", Modifiers::alt()),
        ("escape", Modifiers::shift()),
        ("enter", Modifiers::none()),
    ] {
        win.update(&mut vcx, |ws, w, cx| {
            ws.focus_composer(w, cx);
            assert!(ws.composer_input.read(cx).focus_handle(cx).is_focused(w));
        })
        .expect("focus composer");
        let _ = vcx.update(|w, cx| w.dispatch_event(key_down(key, mods), cx));
        vcx.run_until_parked();
    }
    assert!(!has_send_cmd(&mut rx));
    win.update(&mut vcx, |ws, _, _| {
        assert_eq!(ws.workspace.composer.text, "");
        assert_eq!(
            ws.workspace.composer.active_prompt_suggestion(),
            Some("Keep going")
        );
    })
    .expect("modifiers and enter must leave suggestion intact");

    // IME composition (`marked_range().is_some()`) blocks `accept` and `Escape`/`Tab`.
    win.update(&mut vcx, |ws, w, cx| {
        ws.focus_composer(w, cx);
        ws.composer_input.update(cx, |input, cx| {
            EntityInputHandler::replace_and_mark_text_in_range(input, None, "a", None, w, cx);
            assert!(input.marked_range().is_some());
        });
        assert!(!accept(ws, Some(w), cx));
        assert!(ws.composer_input.read(cx).focus_handle(cx).is_focused(w));
    })
    .expect("ime blocks accept");
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    win.update(&mut vcx, |ws, w, cx| {
        ws.workspace.composer.text.clear();
        ws.sync_composer_input(cx);
        ws.focus_composer(w, cx);
        assert_eq!(
            ws.workspace.composer.active_prompt_suggestion(),
            Some("Keep going")
        );
    })
    .expect("ime did not dismiss or accept");

    // Open `ComposerMenu::Model` blocks accept & dismiss; Tab does not accept while open.
    win.update(&mut vcx, |ws, w, cx| {
        ws.workspace.composer.open_menu = ComposerMenu::Model;
        sync_composer_input_suggestion(ws, cx);
        assert!(!accept(ws, Some(w), cx));
        assert!(!dismiss(ws, cx));
        ws.focus_composer(w, cx);
        cx.notify();
    })
    .expect("open menu blocks accept/dismiss");
    vcx.run_until_parked();
    vcx.simulate_keystrokes("tab");
    vcx.run_until_parked();
    win.update(&mut vcx, |ws, _, _| {
        assert_eq!(ws.workspace.composer.text, "");
        assert_eq!(ws.workspace.composer.open_menu, ComposerMenu::Model);
        assert_eq!(
            ws.workspace.composer.active_prompt_suggestion(),
            Some("Keep going")
        );
    })
    .expect("tab with open menu does not accept");

    // Also verify `DismissSuggestion` respects `dismiss_transient_overlays` (notifications).
    win.update(&mut vcx, |ws, w, cx| {
        ws.workspace.composer.open_menu = ComposerMenu::None;
        ws.shell.status_lift = None;
        ws.shell.notifications_open = true;
        sync_composer_input_suggestion(ws, cx);
        ws.focus_composer(w, cx);
        cx.notify();
    })
    .expect("open notifications");
    vcx.run_until_parked();
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    win.update(&mut vcx, |ws, _, _| {
        assert!(!ws.shell.notifications_open);
        assert_eq!(
            ws.workspace.composer.active_prompt_suggestion(),
            Some("Keep going")
        );
    })
    .expect("first escape closes overlay");

    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    win.update(&mut vcx, |ws, _, cx| {
        assert_eq!(ws.workspace.composer.prompt_suggestion, None);
        assert!(
            cx.global::<Pcg>().0.tabs[0]
                .chat
                .prompt_suggestion
                .dismissed
        );
        // Next turn restores a new suggestion.
        cx.update_global::<Pcg, _>(|g, _| seed_track(&mut g.0, 0, "t2", "Next turn"));
        ws.project_client_now(cx);
        assert_eq!(
            ws.workspace.composer.prompt_suggestion.as_deref(),
            Some("Next turn")
        );
        // Explicit `DismissPromptSuggestion` action dismisses it too.
        ws.handle_composer_action(ComposerAction::DismissPromptSuggestion, cx);
        assert_eq!(ws.workspace.composer.prompt_suggestion, None);
    })
    .expect("second escape dismisses and next turn restores");
}

#[gpui::test]
fn draft_edits_attachments_drag_disconnect_and_autopredict_pref(cx: &mut TestAppContext) {
    let dir = temp_prefs_dir("pref");
    let path = dir.join(PREFS_FILE_NAME);
    let (win, mut vcx, _rx) = live_window(cx);

    win.update(&mut vcx, |ws, w, cx| {
        cx.update_global::<Pcg, _>(|g, _| seed_track(&mut g.0, 0, "t1", "Check status"));
        ws.project_client_now(cx);
        sync_composer_input_suggestion(ws, cx);
        ws.focus_composer(w, cx);
        cx.notify();
    })
    .expect("seed");
    vcx.run_until_parked();

    // Typing whitespace or text hides immediately (even across `project_client_now`); backspace restores.
    for ch in ["space", "x"] {
        vcx.simulate_keystrokes(ch);
        vcx.run_until_parked();
        win.update(&mut vcx, |ws, _, cx| {
            ws.project_client_now(cx);
            assert_eq!(ws.workspace.composer.active_prompt_suggestion(), None);
        })
        .expect("hidden while non-empty");
        vcx.simulate_keystrokes("backspace");
        vcx.run_until_parked();
        win.update(&mut vcx, |ws, _, _| {
            assert_eq!(
                ws.workspace.composer.active_prompt_suggestion(),
                Some("Check status")
            );
        })
        .expect("restored when empty");
    }

    // Attachments and dragging hide and restore.
    win.update(&mut vcx, |ws, _, _| {
        ws.workspace.composer.attachments.push(AttachmentChip {
            id: "a1".into(),
            label: "f.txt".into(),
            is_image: false,
            size_bytes: 4,
            mime: "text/plain".into(),
        });
        assert_eq!(ws.workspace.composer.active_prompt_suggestion(), None);
        ws.workspace.composer.attachments.clear();
        ws.workspace.composer.dragging = true;
        assert_eq!(ws.workspace.composer.active_prompt_suggestion(), None);
        ws.workspace.composer.dragging = false;
        assert_eq!(
            ws.workspace.composer.active_prompt_suggestion(),
            Some("Check status")
        );
    })
    .expect("attachment/drag gating");

    // `uiPreferences.write` toggling `composerAutopredict` hides/restores without `host.themeChanged`.
    win.update(&mut vcx, |ws, w, cx| {
        let rec = mount_recording(ws, cx);
        let before = theme_changed_count(&rec);
        let off = [json!({"values": {"hermes.desktop.composerAutopredict.v1": false}})];
        assert!(!ws.apply_guest_ui_preferences_at(&off, w, cx, Some(&path)));
        assert_eq!(theme_changed_count(&rec), before);
        assert!(ws.live.composer_autopredict_disabled);
        assert_eq!(ws.workspace.composer.prompt_suggestion, None);
        assert!(!load_composer_autopredict_from(&path));

        // `None` or identical write is a no-op; `reset_for_offline` preserves disabled flag.
        apply_autopredict_pref(ws, None, cx);
        apply_autopredict_pref(ws, Some(false), cx);
        assert!(ws.live.composer_autopredict_disabled);
        ws.live.reset_for_offline();
        assert!(ws.live.composer_autopredict_disabled);

        // Toggle back on restores immediately from active tab without `host.themeChanged`.
        let on = [json!({"values": {"hermes.desktop.composerAutopredict.v1": true}})];
        assert!(!ws.apply_guest_ui_preferences_at(&on, w, cx, Some(&path)));
        assert_eq!(theme_changed_count(&rec), before);
        assert!(!ws.live.composer_autopredict_disabled);
        assert_eq!(
            ws.workspace.composer.prompt_suggestion.as_deref(),
            Some("Check status")
        );
        assert!(load_composer_autopredict_from(&path));

        // Disconnect clears projected suggestion.
        ws.disconnect(cx);
        assert_eq!(ws.workspace.composer.prompt_suggestion, None);
    })
    .expect("autopredict toggle and disconnect");

    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn rendered_hint_pill_bounds_stay_inside_editor_and_hide_on_type_or_dismiss(
    cx: &mut TestAppContext,
) {
    let (win, mut vcx, _rx) = live_window(cx);
    assert!(
        vcx.debug_bounds("composer-prompt-suggestion-hint")
            .is_none()
    );

    win.update(&mut vcx, |ws, w, cx| {
        cx.update_global::<Pcg, _>(|g, _| seed_track(&mut g.0, 0, "t1", "Explain this error"));
        ws.project_client_now(cx);
        sync_composer_input_suggestion(ws, cx);
        ws.focus_composer(w, cx);
        cx.notify();
    })
    .expect("seed");
    vcx.run_until_parked();

    let editor = vcx
        .debug_bounds("composer-rich-input")
        .expect("composer-rich-input bounds");
    let hint = vcx
        .debug_bounds("composer-prompt-suggestion-hint")
        .expect("composer-prompt-suggestion-hint bounds");
    assert!(hint.left() >= editor.left(), "{hint:?} vs {editor:?}");
    assert!(hint.right() <= editor.right(), "{hint:?} vs {editor:?}");
    assert!(hint.top() >= editor.top(), "{hint:?} vs {editor:?}");
    assert!(hint.bottom() <= editor.bottom(), "{hint:?} vs {editor:?}");

    vcx.simulate_keystrokes("x");
    vcx.run_until_parked();
    assert!(
        vcx.debug_bounds("composer-prompt-suggestion-hint")
            .is_none()
    );

    vcx.simulate_keystrokes("backspace");
    vcx.run_until_parked();
    assert!(
        vcx.debug_bounds("composer-prompt-suggestion-hint")
            .is_some()
    );

    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    assert!(
        vcx.debug_bounds("composer-prompt-suggestion-hint")
            .is_none()
    );
}

#[gpui::test]
fn shell_popovers_and_overlays_hide_and_block_suggestion_accept(cx: &mut TestAppContext) {
    type Cm = ComposerMenu;
    type Nav = NavDestination;
    type Mode = ConnectionMode;
    let (win, mut vcx, _rx) = live_window(cx);
    let hint =
        |v: &mut VisualTestContext| v.debug_bounds("composer-prompt-suggestion-hint").is_some();
    win.update(&mut vcx, |ws, w, cx| {
        cx.update_global::<Pcg, _>(|g, _| seed_track(&mut g.0, 0, "t1", "Run checks"));
        ws.project_client_now(cx);
        sync_composer_input_suggestion(ws, cx);
        ws.focus_composer(w, cx);
        cx.notify();
    })
    .expect("seed");
    vcx.run_until_parked();
    assert!(hint(&mut vcx));
    // Pre-sync stale frame: `notifications_open` still blocks Tab and Right.
    let _ = win.update(&mut vcx, |ws, _, _| ws.shell.notifications_open = true);
    let _ = vcx.update(|w, c| w.dispatch_event(key_down("tab", Modifiers::none()), c));
    let _ = vcx.update(|w, c| w.dispatch_event(key_down("right", Modifiers::none()), c));
    vcx.run_until_parked();
    let _ = win.update(&mut vcx, |ws, _, _| {
        assert_eq!(ws.workspace.composer.text, "");
        ws.shell.notifications_open = false;
    });
    vcx.run_until_parked();

    let p = Some((16.0, 16.0));
    type PopSet = fn(&mut WingsWorkspace, Option<(f32, f32)>);
    let popovers: &[(&str, PopSet)] = &[
        ("notif", |w, o| w.shell.notifications_open = o.is_some()),
        ("ctx", |w, o| w.shell.context_usage_panel = o),
        ("sbar", |w, o| w.shell.status_bar_menu = o),
        ("tab", |w, o| w.shell.tab_menu_open = o.is_some()),
        ("pal", |w, o| w.shell.command_palette_open = o.is_some()),
        ("flt", |w, o| {
            w.workspace.sidebar.filter.menu_open = o.is_some()
        }),
        ("eff", |w, o| {
            w.workspace.composer.open_menu = o.map_or(Cm::None, |_| Cm::Effort)
        }),
    ];
    for &(label, set) in popovers {
        let _ = win.update(&mut vcx, |ws, w, cx| {
            set(ws, p);
            ws.focus_composer(w, cx);
            assert!(has_blocking_overlay(ws) && !accept(ws, Some(w), cx) && !dismiss(ws, cx));
            cx.notify();
        });
        vcx.run_until_parked();
        assert!(!hint(&mut vcx), "{label} should hide hint pill");
        let prop = vcx.update(|w, c| {
            w.dispatch_event(key_down("tab", Modifiers::none()), c)
                .propagate
        });
        assert!(
            label != "notif" || prop,
            "Tab propagates with notifications open"
        );
        vcx.simulate_keystrokes("right");
        vcx.run_until_parked();
        let _ = win.update(&mut vcx, |ws, _, cx| {
            let cp = &ws.workspace.composer;
            assert_eq!(
                (cp.text.as_str(), cp.active_prompt_suggestion()),
                ("", Some("Run checks"))
            );
            set(ws, None);
            cx.notify();
        });
        vcx.run_until_parked();
    }
    let others: [fn(&mut WingsWorkspace, bool); 5] = [
        |w, b| w.clarify_slot.target = b.then(|| ("c1".into(), "q1".into())),
        |w, b| {
            w.delete =
                b.then(|| DeleteSessionState::with_profile("s".into(), "T".into(), "d".into()))
        },
        |w, b| w.shell.active_nav = if b { Nav::Settings } else { Nav::Chats },
        |w, b| (w.shell.sidebar_open, w.workspace.sidebar.search_focused) = (true, b),
        |w, b| {
            w.connection_mode = if b {
                Mode::Disconnected
            } else {
                Mode::Connected
            }
        },
    ];
    let _ = win.update(&mut vcx, |ws, w, cx| {
        for set in others {
            set(ws, true);
            assert!(has_blocking_overlay(ws) && !accept(ws, Some(w), cx) && !dismiss(ws, cx));
            set(ws, false);
        }
        assert!(!has_blocking_overlay(ws));
        ws.focus_composer(w, cx);
        cx.notify();
    });
    vcx.run_until_parked();
    vcx.simulate_keystrokes("tab");
    vcx.run_until_parked();
    let _ = win.update(&mut vcx, |ws, _, _| {
        assert_eq!(ws.workspace.composer.text, "Run checks")
    });
}
