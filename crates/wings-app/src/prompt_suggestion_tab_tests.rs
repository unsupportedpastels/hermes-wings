use std::time::Duration;

use gpui::{
    BorrowAppContext, EntityInputHandler, Focusable, KeyDownEvent, Keystroke, Modifiers,
    PlatformInput, TestAppContext, VisualTestContext, WindowHandle,
};
use serde_json::json;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_composer::model::{CompletionItem, CompletionKind};
use wings_protocol::api::{Command, Event};
use wings_protocol::core::{Client, Phase};
use wings_transcript::model::{MessageRole, TranscriptMessage};

use super::super::sync_composer_input_suggestion;
use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{RuntimeOptions, install_test_guards};

fn key_down(key: &str, key_char: Option<&str>, modifiers: Modifiers) -> PlatformInput {
    PlatformInput::KeyDown(KeyDownEvent {
        keystroke: Keystroke {
            modifiers,
            key: key.to_owned(),
            key_char: key_char.map(str::to_owned),
        },
        is_held: false,
        prefer_character_input: false,
    })
}

fn press(vcx: &mut VisualTestContext, key: &str, modifiers: Modifiers) -> bool {
    let ch = (key == "tab" && modifiers == Modifiers::none()).then_some("\t");
    let res = vcx.update(|w, c| w.dispatch_event(key_down(key, ch, modifiers), c));
    vcx.run_until_parked();
    res.propagate
}

fn draw(vcx: &mut VisualTestContext) {
    vcx.update(|w, a| {
        w.refresh();
        w.draw(a).clear(a);
    });
    vcx.run_until_parked();
}

fn has_hint(vcx: &mut VisualTestContext) -> bool {
    vcx.debug_bounds("composer-prompt-suggestion-hint")
        .is_some()
}

fn is_focused(win: WindowHandle<WingsWorkspace>, vcx: &mut VisualTestContext) -> bool {
    win.update(vcx, |ws, w, cx| {
        ws.composer_input.read(cx).focus_handle(cx).is_focused(w)
    })
    .unwrap()
}

fn text_of(win: WindowHandle<WingsWorkspace>, vcx: &VisualTestContext) -> String {
    win.read_with(vcx, |ws, cx| ws.composer_input.read(cx).text().to_owned())
        .unwrap()
}

fn setup(
    cx: &mut TestAppContext,
) -> (
    WindowHandle<WingsWorkspace>,
    VisualTestContext,
    UnboundedReceiver<Command>,
) {
    install_test_guards();
    let (tx, rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.phase = Phase::Online;
    client.tabs[0].chat.id = "sess-tab".into();
    client.tabs[0].chat.stored = "sess-tab".into();
    client.tabs[0].chat.subscription = "sub-tab".into();
    let opts = RuntimeOptions::default();
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        cx.set_global(Pcg(client));
    });
    let win = cx.add_window(|w, cx| WingsWorkspace::new_for_options(opts, w, cx));
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    win.update(&mut vcx, |ws, w, cx| {
        w.activate_window();
        ws.connection_mode = ConnectionMode::Connected;
        ws.project_client_now(cx);
        ws.focus_composer(w, cx);
        cx.notify();
    })
    .unwrap();
    draw(&mut vcx);
    (win, vcx, rx)
}

fn seed_history(win: WindowHandle<WingsWorkspace>, vcx: &mut VisualTestContext, prompt: &str) {
    win.update(vcx, |ws, _, cx| {
        ws.workspace.composer.prompt_suggestion = None;
        ws.workspace.composer.history_ghost_disabled = false;
        ws.workspace.transcript.messages = vec![TranscriptMessage {
            id: "u-1".into(),
            role: MessageRole::User,
            content: prompt.to_owned(),
            ..TranscriptMessage::default()
        }]
        .into();
        sync_composer_input_suggestion(ws, cx);
        cx.notify();
    })
    .unwrap();
}

fn set_typed_draft(win: WindowHandle<WingsWorkspace>, vcx: &mut VisualTestContext, s: &str) {
    win.update(vcx, |ws, w, cx| {
        ws.composer_input.update(cx, |input, cx| {
            input.set_text(String::new(), cx);
            for ch in s.chars() {
                let mut buf = [0u8; 4];
                input.replace_text_in_range(None, ch.encode_utf8(&mut buf), w, cx);
            }
        });
        ws.workspace.composer.text = s.to_owned();
        ws.flush_live_draft(cx);
        ws.focus_composer(w, cx);
        sync_composer_input_suggestion(ws, cx);
        cx.notify();
    })
    .unwrap();
}

#[gpui::test]
fn history_ghost_tab_accepts_keeps_focus_undoes_and_respects_all_guards(cx: &mut TestAppContext) {
    let (win, mut vcx, _rx) = setup(cx);
    let cmd = vcx.update(|_, cx| Modifiers::secondary_key(cx));
    seed_history(win, &mut vcx, "deploy release candidate");

    // 1. Before painting, `history_ghost_suffix()` is `None` (only set by `paint()`).
    // If the input is scrolled/narrow so nothing paints (e.g. offscreen or no room on the line),
    // `Tab` must not accept. (GPUI's `dispatch_event` flushes dirty frames before delivering
    // input, so we verify the unpainted flag before flush and clear `painted` with no notify.)
    let entity = win.update(&mut vcx, |_, _, cx| cx.entity()).unwrap();
    set_typed_draft(win, &mut vcx, "deploy rel");
    vcx.update(|_, cx| {
        entity.update(cx, |ws, cx| {
            ws.composer_input.update(cx, |i, _| {
                // Simulate a frame where the ghost was not painted (e.g. did not fit on line).
                i.set_masked(true);
                i.set_masked(false);
            });
        });
    });
    vcx.update(|w, cx| {
        assert!(
            entity
                .read(cx)
                .composer_input
                .read(cx)
                .history_ghost_suffix()
                .is_none()
        );
        let _ = w.dispatch_event(key_down("tab", Some("\t"), Modifiers::none()), cx);
        assert_eq!(entity.read(cx).composer_input.read(cx).text(), "deploy rel");
    });
    win.update(&mut vcx, |ws, _, _| ws.suggestion_sync = Default::default())
        .unwrap();
    vcx.run_until_parked();

    // 2. After painting, Tab hint fits and is drawn; plain Tab accepts, keeps focus, 1 undo reverts.
    set_typed_draft(win, &mut vcx, "deploy rel");
    draw(&mut vcx);
    let (suffix, hint_drawn) = win
        .read_with(&vcx, |ws, cx| {
            let i = ws.composer_input.read(cx);
            (
                i.history_ghost_suffix().map(str::to_owned),
                i.history_ghost_tab_hint_painted(),
            )
        })
        .unwrap();
    assert_eq!(suffix.as_deref(), Some("ease candidate"));
    assert!(hint_drawn, "Tab hint should paint when it fits on the line");

    // An unrelated history entry added between paint and Tab must not drop the matching ghost.
    win.update(&mut vcx, |ws, _, cx| {
        ws.workspace.transcript.messages.push(TranscriptMessage {
            id: "u-2".into(),
            role: MessageRole::User,
            content: "unrelated newer prompt".into(),
            ..TranscriptMessage::default()
        });
        sync_composer_input_suggestion(ws, cx);
    })
    .unwrap();
    press(&mut vcx, "tab", Modifiers::none());
    assert_eq!(text_of(win, &vcx), "deploy release candidate");
    assert!(is_focused(win, &mut vcx));

    // One undo removes only the accepted suffix, leaving the typed prefix.
    press(&mut vcx, "z", cmd);
    assert_eq!(text_of(win, &vcx), "deploy rel");
    assert!(is_focused(win, &mut vcx));

    // 3. Very long suffix: ghost still paints, trailing Tab hint does not fit so is omitted.
    let long = format!("deploy {}", "segment ".repeat(40));
    seed_history(win, &mut vcx, &long);
    set_typed_draft(win, &mut vcx, "deploy seg");
    draw(&mut vcx);
    let (long_suffix, long_hint) = win
        .read_with(&vcx, |ws, cx| {
            let i = ws.composer_input.read(cx);
            (
                i.history_ghost_suffix().is_some(),
                i.history_ghost_tab_hint_painted(),
            )
        })
        .unwrap();
    assert!(long_suffix);
    assert!(!long_hint, "Tab hint must omit when it overflows the line");

    // 4. Right and End still accept.
    seed_history(win, &mut vcx, "deploy release");
    for key in ["right", "end"] {
        set_typed_draft(win, &mut vcx, "deploy rel");
        draw(&mut vcx);
        press(&mut vcx, key, Modifiers::none());
        assert_eq!(text_of(win, &vcx), "deploy release", "key={key}");
    }

    // 5. Shift+Tab does not accept and propagates to focus traversal (leaves composer when another
    // tab stop is visible, e.g. a second tab / rail handle / status bar chip).
    win.update(&mut vcx, |ws, _, cx| {
        ws.shell.sidebar_open = true;
        ws.shell.status_bar_open = true;
        ws.sync_status_bar(cx);
        cx.notify();
    })
    .unwrap();
    set_typed_draft(win, &mut vcx, "deploy rel");
    draw(&mut vcx);
    let shift_prop = press(&mut vcx, "tab", Modifiers::shift());
    assert_eq!(text_of(win, &vcx), "deploy rel");
    assert!(shift_prop, "Shift+Tab must propagate");
    assert!(
        !is_focused(win, &mut vcx),
        "Shift+Tab should move focus back"
    );

    // 6. Plain Tab without any matching suggestion propagates and moves focus away.
    set_typed_draft(win, &mut vcx, "zzz no match");
    draw(&mut vcx);
    let plain_prop = press(&mut vcx, "tab", Modifiers::none());
    assert_eq!(text_of(win, &vcx), "zzz no match");
    assert!(plain_prop, "plain Tab without ghost must propagate");
    assert!(!is_focused(win, &mut vcx), "plain Tab should move focus on");

    // 7. Caret not at end -> Tab does not accept.
    set_typed_draft(win, &mut vcx, "deploy rel");
    draw(&mut vcx);
    press(&mut vcx, "left", Modifiers::none());
    press(&mut vcx, "tab", Modifiers::none());
    assert_eq!(text_of(win, &vcx), "deploy rel");

    // 8. Non-empty selection -> Tab does not accept.
    set_typed_draft(win, &mut vcx, "deploy rel");
    draw(&mut vcx);
    press(&mut vcx, "left", Modifiers::shift());
    press(&mut vcx, "tab", Modifiers::none());
    assert_eq!(text_of(win, &vcx), "deploy rel");

    // 9. IME composition -> Tab does not accept.
    set_typed_draft(win, &mut vcx, "deploy rel");
    draw(&mut vcx);
    win.update(&mut vcx, |ws, w, cx| {
        ws.composer_input.update(cx, |i, cx| {
            i.replace_and_mark_text_in_range(None, "e", None, w, cx);
        });
    })
    .unwrap();
    press(&mut vcx, "tab", Modifiers::none());
    assert_eq!(text_of(win, &vcx), "deploy rele");
    win.update(&mut vcx, |ws, w, cx| {
        ws.composer_input.update(cx, |i, cx| i.unmark_text(w, cx));
    })
    .unwrap();

    // 10. Open `/` completion list owns Tab and suppresses history ghost.
    seed_history(win, &mut vcx, "/help me debug");
    set_typed_draft(win, &mut vcx, "/hel");
    win.update(&mut vcx, |ws, _, cx| {
        ws.workspace.composer.completion_open = true;
        ws.workspace.composer.completion_selected = 0;
        ws.workspace.composer.completion_range = Some(0..4);
        ws.workspace.composer.completion_cursor = 4;
        ws.workspace.composer.completion_items = vec![CompletionItem {
            trigger: '/',
            insert: "/help".into(),
            label: "/help".into(),
            description: None,
            kind: CompletionKind::Command,
        }];
        sync_composer_input_suggestion(ws, cx);
        cx.notify();
    })
    .unwrap();
    draw(&mut vcx);
    let ghost_with_menu = win
        .read_with(&vcx, |ws, cx| {
            ws.composer_input.read(cx).history_ghost_suffix().is_some()
        })
        .unwrap();
    assert!(!ghost_with_menu);
    press(&mut vcx, "tab", Modifiers::none());
    assert_ne!(text_of(win, &vcx), "/help me debug");
    assert!(text_of(win, &vcx).starts_with("/help"));

    // 11. Single-line and masked (password) inputs ignore history ghost on Tab.
    win.update(&mut vcx, |ws, w, cx| {
        for input in [&ws.gateway_input, &ws.token_input] {
            input.update(cx, |i, cx| {
                i.set_history_ghost(true, vec!["secret-token-value".into()], cx);
                i.set_text("secret", cx);
            });
            w.focus(&input.read(cx).focus_handle(cx), cx);
        }
    })
    .unwrap();
    draw(&mut vcx);
    press(&mut vcx, "tab", Modifiers::none());
    win.read_with(&vcx, |ws, cx| {
        assert_eq!(ws.token_input.read(cx).text(), "secret");
        assert_eq!(ws.gateway_input.read(cx).text(), "secret");
    })
    .unwrap();
}

#[gpui::test]
fn next_prompt_suggestion_tab_works_across_live_events_timers_attachments_and_drift(
    cx: &mut TestAppContext,
) {
    let (win, mut vcx, _rx) = setup(cx);

    let push_ev = |c: &mut Client, seq: u64, kind: &str, payload: serde_json::Value| {
        c.event(Event::Notification {
            method: "event".into(),
            params: json!({
                "type": kind,
                "seq": seq,
                "session_id": "sess-tab",
                "subscription_id": "sub-tab",
                "profile": c.profile(),
                "payload": payload,
            }),
        });
    };

    // 1. Live reply finishes, draws, then prompt.suggestion arrives via Client::event + sync.
    win.update(&mut vcx, |ws, w, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            push_ev(&mut g.0, 1, "message.start", json!({ "turn_id": "t-live" }));
            push_ev(
                &mut g.0,
                2,
                "message.complete",
                json!({ "turn_id": "t-live", "text": "Done." }),
            );
        });
        ws.sync_from_client_inner(w, cx, false);
        ws.focus_composer(w, cx);
    })
    .unwrap();
    draw(&mut vcx);
    win.update(&mut vcx, |ws, w, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            push_ev(
                &mut g.0,
                3,
                "prompt.suggestion",
                json!({ "turn_id": "t-live", "text": "Run the test suite" }),
            );
        });
        ws.sync_from_client_inner(w, cx, false);
    })
    .unwrap();
    vcx.run_until_parked();
    draw(&mut vcx);
    assert!(has_hint(&mut vcx), "hint painted after live reply ended");
    assert!(is_focused(win, &mut vcx));

    // 2. Status bar timers ticking do not disturb suggestion or steal Tab.
    win.update(&mut vcx, |ws, _, cx| {
        ws.shell.status_bar_open = true;
        ws.sync_status_bar(cx);
    })
    .unwrap();
    vcx.executor().advance_clock(Duration::from_secs(2));
    vcx.run_until_parked();
    win.update(&mut vcx, |ws, _, cx| ws.sync_status_bar(cx))
        .unwrap();
    draw(&mut vcx);
    assert!(has_hint(&mut vcx));

    // 3. Server updates suggestion between painting and key press (before next draw): Tab accepts.
    win.update(&mut vcx, |ws, w, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            push_ev(
                &mut g.0,
                4,
                "prompt.suggestion",
                json!({ "turn_id": "t-live", "text": "Check the logs" }),
            );
        });
        ws.sync_from_client_inner(w, cx, false);
    })
    .unwrap();
    press(&mut vcx, "tab", Modifiers::none());
    assert_eq!(text_of(win, &vcx), "Check the logs");
    assert!(is_focused(win, &mut vcx));

    // Clear draft -> same suggestion comes back.
    win.update(&mut vcx, |ws, w, cx| {
        ws.workspace.composer.text.clear();
        ws.sync_composer_input(cx);
        ws.flush_live_draft(cx);
        ws.focus_composer(w, cx);
        cx.notify();
    })
    .unwrap();
    draw(&mut vcx);
    assert!(has_hint(&mut vcx));

    // 4. Stale SuggestionSyncCache (input flipped externally): sync repairs it and Tab works.
    win.update(&mut vcx, |ws, _, cx| {
        ws.composer_input
            .update(cx, |i, cx| i.set_prompt_suggestion(false, cx));
        sync_composer_input_suggestion(ws, cx);
        assert!(ws.composer_input.read(cx).can_accept_prompt_suggestion());
    })
    .unwrap();

    // 5. Desync where cp.text is empty while input is non-empty: hint MUST NOT paint.
    win.update(&mut vcx, |ws, _, cx| {
        ws.composer_input
            .update(cx, |i, cx| i.set_text("typed", cx));
        ws.workspace.composer.text.clear();
        cx.notify();
    })
    .unwrap();
    draw(&mut vcx);
    assert!(
        !has_hint(&mut vcx),
        "never paint hint when accept() refuses"
    );

    // Restore empty input.
    win.update(&mut vcx, |ws, w, cx| {
        ws.composer_input.update(cx, |i, cx| i.set_text("", cx));
        ws.focus_composer(w, cx);
        cx.notify();
    })
    .unwrap();
    draw(&mut vcx);
    assert!(has_hint(&mut vcx));

    // 6. Blocking overlay suppresses hint and Tab accept.
    win.update(&mut vcx, |ws, _, cx| {
        ws.shell.tab_menu_open = true;
        cx.notify();
    })
    .unwrap();
    draw(&mut vcx);
    assert!(!has_hint(&mut vcx));
    win.update(&mut vcx, |ws, w, cx| {
        ws.shell.tab_menu_open = false;
        ws.focus_composer(w, cx);
        cx.notify();
    })
    .unwrap();
    draw(&mut vcx);
    assert!(has_hint(&mut vcx));

    // 7. With a real attached picture, next-prompt suggestion is not painted (matches Desktop),
    // while history ghost still works; removing the picture restores next-prompt Tab accept.
    seed_history(win, &mut vcx, "inspect screenshot");
    let png =
        b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01\x08\x06\0\0\0\x1f\x15\xc4\x89".to_vec();
    win.update(&mut vcx, |ws, w, cx| {
        ws.workspace.composer.prompt_suggestion = Some("Check the logs".into());
        crate::workspace_mutations::paste_image::stage_pasted_image(ws, "image/png", png, cx);
        ws.workspace.composer.text.clear();
        ws.sync_composer_input(cx);
        ws.focus_composer(w, cx);
        cx.notify();
    })
    .unwrap();
    for _ in 0..1_000 {
        let ready = win
            .update(&mut vcx, |ws, _, cx| {
                cx.update_global::<Pcg, _>(|g, _| {
                    let _ = g.0.poll_files();
                });
                ws.sync_live_attachments(cx);
                !ws.workspace.composer.attachments.is_empty()
            })
            .unwrap();
        if ready {
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
        vcx.run_until_parked();
    }
    draw(&mut vcx);
    assert!(
        !has_hint(&mut vcx),
        "next-prompt hint hidden while image attached"
    );
    assert!(
        !win.read_with(&vcx, |ws, cx| {
            ws.composer_input.read(cx).can_accept_prompt_suggestion()
        })
        .unwrap()
    );

    // History ghost still works via Tab while a picture is attached.
    set_typed_draft(win, &mut vcx, "inspect sc");
    draw(&mut vcx);
    press(&mut vcx, "tab", Modifiers::none());
    assert_eq!(text_of(win, &vcx), "inspect screenshot");
    assert!(is_focused(win, &mut vcx));

    // Remove the picture and clear text -> next-prompt hint returns and Tab accepts it.
    let att_id = win
        .read_with(&vcx, |ws, _| {
            ws.workspace.composer.attachments[0].id.clone()
        })
        .unwrap();
    win.update(&mut vcx, |ws, w, cx| {
        ws.handle_composer_action(
            wings_composer::model::ComposerAction::RemoveAttachment(att_id),
            cx,
        );
        ws.workspace.composer.text.clear();
        ws.sync_composer_input(cx);
        ws.flush_live_draft(cx);
        ws.project_client_now(cx);
        ws.focus_composer(w, cx);
        cx.notify();
    })
    .unwrap();
    draw(&mut vcx);
    assert!(has_hint(&mut vcx));
    press(&mut vcx, "tab", Modifiers::none());
    assert_eq!(text_of(win, &vcx), "Check the logs");
    assert!(is_focused(win, &mut vcx));

    // Clear text again so hint is painted before testing server-side clear.
    win.update(&mut vcx, |ws, w, cx| {
        ws.workspace.composer.text.clear();
        ws.sync_composer_input(cx);
        ws.flush_live_draft(cx);
        ws.focus_composer(w, cx);
        cx.notify();
    })
    .unwrap();
    draw(&mut vcx);
    assert!(has_hint(&mut vcx));

    // 8. Server clears suggestion between paint and Tab (without triggering a redraw yet):
    // mutate `prompt_suggestion = None` with no `cx.notify()` so the hint is still on screen.
    let entity = win.update(&mut vcx, |_, _, cx| cx.entity()).unwrap();
    let prop_while_painted = vcx.update(|w, cx| {
        entity.update(cx, |ws, cx| {
            ws.workspace.composer.prompt_suggestion = None;
            assert!(
                ws.composer_input.read(cx).painted_prompt_suggestion(),
                "must still report painted before next draw"
            );
        });
        w.dispatch_event(key_down("tab", Some("\t"), Modifiers::none()), cx)
            .propagate
    });
    vcx.run_until_parked();
    assert!(
        !prop_while_painted,
        "Tab must stop propagating while suggestion was still painted"
    );
    assert_eq!(text_of(win, &vcx), "");
    assert!(
        is_focused(win, &mut vcx),
        "focus must not jump away on the frame a suggestion was still painted"
    );
    // Once synced and repainted to hide the suggestion, Tab propagates and moves focus normally.
    win.update(&mut vcx, |ws, _, cx| {
        ws.shell.sidebar_open = true;
        ws.shell.status_bar_open = true;
        sync_composer_input_suggestion(ws, cx);
        cx.notify();
    })
    .unwrap();
    draw(&mut vcx);
    assert!(!has_hint(&mut vcx));
    let prop_after = press(&mut vcx, "tab", Modifiers::none());
    assert!(prop_after, "Tab must propagate after repaint");
    assert!(
        !is_focused(win, &mut vcx),
        "focus should leave composer after repaint"
    );
}
