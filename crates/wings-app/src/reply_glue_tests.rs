//! Deterministic unit and headless GPUI tests for [`super`] (`reply_glue`).

use std::collections::HashSet;

use gpui::{BorrowAppContext, Focusable, KeyDownEvent, Keystroke, Modifiers, Window, px};
use tokio::sync::mpsc::unbounded_channel;
use wings_composer::model::{ComposerAction, ComposerState};
use wings_protocol::api::Command;
use wings_protocol::core::queue::{BusyInputMode, QueuedPrompt};
use wings_protocol::core::{Client, Phase, ReplyTo, ReplyToAuthor, Tab};
use wings_shell::model::{NavDestination, ShellAction};
use wings_transcript::model::{MessageRole, TranscriptAction, TranscriptMessage};
use wings_transcript::reply_header::REPLY_ICON;

use super::ReplyScopeMap;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_project_rows::project_rows;
use crate::status_stack_glue::has_dock;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{RuntimeOptions, install_test_guards};

fn sample_reply(id: &str, excerpt: &str) -> ReplyTo {
    ReplyTo {
        author: ReplyToAuthor::Assistant,
        excerpt: excerpt.into(),
        message_id: Some(id.into()),
        row_id: None,
    }
}

fn esc_event() -> KeyDownEvent {
    KeyDownEvent {
        keystroke: Keystroke {
            modifiers: Modifiers::default(),
            key: "escape".into(),
            key_char: None,
        },
        is_held: false,
        prefer_character_input: false,
    }
}

fn online_client_with_session() -> (Client, tokio::sync::mpsc::UnboundedReceiver<Command>) {
    let (tx, rx) = unbounded_channel();
    let mut c = Client::new(tx);
    c.phase = Phase::Online;
    c.tabs[0].chat.id = "sess-1".into();
    c.tabs[0].chat.stored = "sess-1".into();
    let a0 = c.tabs[0].chat.push("assistant", "Original answer".into());
    c.tabs[0].chat.rows[a0].durable_id = Some(420);
    (c, rx)
}

fn draw(vcx: &mut gpui::VisualTestContext) {
    vcx.update(|w, a| {
        w.refresh();
        w.draw(a).clear(a);
    });
}

#[test]
fn scope_map_rotates_on_session_id_prefers_destination_and_clears_on_close_or_reset() {
    let mut map = ReplyScopeMap::default();
    let r1 = sample_reply("m1", "first");
    let r2 = sample_reply("m2", "second");
    let r3 = sample_reply("m3", "third");

    assert!(!map.set("", r1.clone()));
    assert!(map.is_empty());

    // Blank tab -> real session migration via bind_view.
    assert!(!map.bind_view(1, "default:view-1"));
    assert!(map.set("default:view-1", r1.clone()));
    assert!(map.bind_view(1, "default:sess-1"));
    assert_eq!(map.get("default:view-1"), None);
    assert_eq!(map.get("default:sess-1"), Some(&r1));

    // Existing destination wins and source is always removed.
    assert!(map.set("default:view-2", r2.clone()));
    assert!(map.set("default:sess-2", r3.clone()));
    assert!(map.migrate("default:view-2", "default:sess-2"));
    assert_eq!(map.get("default:view-2"), None);
    assert_eq!(map.get("default:sess-2"), Some(&r3));

    // Self-migration and empty keys are no-ops.
    assert!(!map.migrate("default:sess-1", "default:sess-1"));
    assert!(!map.migrate("", "default:sess-1"));
    assert_eq!(map.get("default:sess-1"), Some(&r1));

    // restore_if_absent does not overwrite a newer quote.
    assert!(!map.restore_if_absent("default:sess-1", r2.clone()));
    assert_eq!(map.get("default:sess-1"), Some(&r1));
    assert_eq!(map.remove("default:sess-1"), Some(r1.clone()));
    assert!(map.restore_if_absent("default:sess-1", r2.clone()));
    assert_eq!(map.get("default:sess-1"), Some(&r2));

    // Closing a view removes its unreferenced scope; retaining live views drops stale ones.
    map.bind_view(2, "default:sess-2");
    assert_eq!(map.remove_view(1), Some(r2));
    assert_eq!(map.get("default:sess-1"), None);
    let keep = HashSet::from([99u64]);
    map.retain_views(&keep);
    assert_eq!(map.get("default:sess-2"), None);
    assert!(map.is_empty());

    // Disconnect / reset clear wipes all entries.
    map.set("default:sess-9", r1);
    map.clear();
    assert!(map.is_empty());
}

#[test]
fn reply_icon_has_dock_and_durable_id_projection() {
    assert_eq!(REPLY_ICON, wings_icons::generated::Icon::CornerUpLeft);

    let mut composer = ComposerState::default();
    assert!(!has_dock(&composer));
    composer.pending_reply = Some(sample_reply("m1", "quote"));
    assert!(has_dock(&composer));
    composer.pending_reply = None;
    assert!(!has_dock(&composer));

    let mut chat = wings_protocol::core::Chat::default();
    let a0 = chat.push("assistant", "Persisted answer".into());
    let key0 = chat.rows[a0].key;
    let dur0 = key0 + 5_000;
    chat.rows[a0].durable_id = Some(dur0);

    let u_ok = chat.push("user", "Matches durable_id".into());
    chat.rows[u_ok].reply_to = Some(ReplyTo {
        author: ReplyToAuthor::Assistant,
        excerpt: "Persisted answer".into(),
        message_id: None,
        row_id: Some(dur0),
    });

    let u_key_only = chat.push("user", "Uses ephemeral row.key".into());
    chat.rows[u_key_only].reply_to = Some(ReplyTo {
        author: ReplyToAuthor::Assistant,
        excerpt: "Wrong domain".into(),
        message_id: None,
        row_id: Some(key0),
    });

    let msgs = project_rows(&chat.rows, 100);
    let ok = msgs[1].reply_to.as_ref().expect("durable preview");
    assert_eq!(ok.message_id, format!("row-{key0}"));
    assert!(!ok.unavailable);

    let bad = msgs[2].reply_to.as_ref().expect("ephemeral preview");
    assert!(bad.unavailable);
    assert_eq!(
        bad.message_id,
        format!("history-synthetic-reply-row-{key0}")
    );
}

#[gpui::test]
fn live_reply_queues_instead_of_steering_restores_on_reject_and_escapes_before_stop(
    cx: &mut gpui::TestAppContext,
) {
    install_test_guards();
    let (mut client, mut rx) = online_client_with_session();
    client.busy_input_mode = Some(BusyInputMode::Steer);
    client.tabs[0].chat.busy = true;
    let row_key = client.tabs[0].chat.rows[0].key;
    cx.update(|cx| cx.set_global(Pcg(client)));

    let window = cx.add_window(|w, cx| {
        let mut ws = WingsWorkspace::new_for_options(RuntimeOptions::default(), w, cx);
        ws.connection_mode = ConnectionMode::Connected;
        ws.project_client_now(cx);
        ws
    });
    let mut vcx = gpui::VisualTestContext::from_window(window.into(), cx);

    // 1. ReplyTo enriches durable row_id, installs pending_reply, and focuses composer.
    window
        .update(&mut vcx, |ws, w, cx| {
            ws.handle_transcript_action_in(
                TranscriptAction::ReplyTo(sample_reply(
                    &format!("row-{row_key}"),
                    "  Original\nanswer  ",
                )),
                w,
                cx,
            );
            let pending = ws
                .workspace
                .composer
                .pending_reply
                .as_ref()
                .expect("pending");
            assert_eq!(pending.excerpt, "Original answer");
            assert_eq!(pending.row_id, Some(420));
            assert_eq!(pending.message_id, None);
            assert!(ws.composer_input.focus_handle(cx).is_focused(w));
        })
        .unwrap();

    // 2. Escape cancels pending_reply BEFORE halting the busy turn (even with root focus).
    window
        .update(&mut vcx, |ws, w, cx| {
            let root = ws.focus_handle(cx);
            w.focus(&root, cx);
            ws.workspace.composer.focused = false;
            ws.handle_key_down(&esc_event(), w, cx);
            assert_eq!(ws.workspace.composer.pending_reply, None);
        })
        .unwrap();
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { method, .. } = cmd {
            assert_ne!(method, "session.interrupt");
            assert_ne!(method, "prompt.cancel");
        }
    }

    // Second Escape with no pending_reply now halts the busy turn.
    window
        .update(&mut vcx, |ws, w, cx| {
            ws.handle_key_down(&esc_event(), w, cx);
        })
        .unwrap();
    let mut saw_interrupt = false;
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { method, .. } = cmd
            && method == "session.interrupt"
        {
            saw_interrupt = true;
        }
    }
    assert!(saw_interrupt, "second Escape must halt busy turn");

    // 3. Escape on a secondary nav route navigates back to Chats without dropping pending_reply.
    window
        .update(&mut vcx, |ws, w, cx| {
            ws.handle_transcript_action_in(
                TranscriptAction::ReplyTo(sample_reply(&format!("row-{row_key}"), "Keep me")),
                w,
                cx,
            );
            ws.shell.select_nav(NavDestination::Settings);
            ws.handle_key_down(&esc_event(), w, cx);
            assert_eq!(ws.shell.active_nav, NavDestination::Chats);
            assert!(ws.workspace.composer.pending_reply.is_some());
        })
        .unwrap();

    // 4. Busy submit with pending_reply queues instead of steering and clears pending_reply.
    window
        .update(&mut vcx, |ws, _w, cx| {
            ws.workspace.composer.text = "Follow-up".into();
            ws.handle_composer_action(ComposerAction::Submit, cx);
            assert_eq!(ws.workspace.composer.pending_reply, None);
            assert!(ws.workspace.composer.text.is_empty());
        })
        .unwrap();
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { method, .. } = cmd {
            assert_ne!(method, "session.steer");
            assert_ne!(method, "session.redirect");
            assert_ne!(method, "prompt.steer");
        }
    }
    cx.update(|cx| {
        let q = &cx.global::<Pcg>().0.tabs[0].queue.entries;
        assert_eq!(q.len(), 1);
        assert_eq!(q[0].text, "Follow-up");
        assert_eq!(q[0].reply_to.as_ref().and_then(|r| r.row_id), Some(420));
    });

    // 5. Synchronous rejection (queue full) restores pending_reply and draft.
    cx.update(|cx| {
        let tab = &mut cx.global_mut::<Pcg>().0.tabs[0];
        while tab.queue.entries.len() < wings_protocol::core::queue::MAX_QUEUED {
            tab.queue.entries.push(QueuedPrompt {
                id: format!("q-{}", tab.queue.entries.len()),
                text: "filler".into(),
                attachments: Vec::new(),
                expanded: false,
                reply_to: None,
            });
        }
    });
    window
        .update(&mut vcx, |ws, w, cx| {
            ws.handle_transcript_action_in(
                TranscriptAction::ReplyTo(sample_reply(&format!("row-{row_key}"), "Restore me")),
                w,
                cx,
            );
            ws.workspace.composer.text = "Blocked draft".into();
            ws.handle_composer_action(ComposerAction::Submit, cx);
            let restored = ws
                .workspace
                .composer
                .pending_reply
                .as_ref()
                .expect("restored on reject");
            assert_eq!(restored.excerpt, "Restore me");
            assert_eq!(ws.workspace.composer.text, "Blocked draft");

            // CancelReply clears it again.
            ws.handle_composer_action(ComposerAction::CancelReply, cx);
            assert_eq!(ws.workspace.composer.pending_reply, None);

            // Ephemeral row-{key} without a durable_id is rejected; paired row_id drops row-{key}.
            ws.handle_transcript_action_in(
                TranscriptAction::ReplyTo(sample_reply("row-9999", "Unpersisted")),
                w,
                cx,
            );
            assert_eq!(ws.workspace.composer.pending_reply, None);
            ws.handle_transcript_action_in(
                TranscriptAction::ReplyTo(ReplyTo {
                    author: ReplyToAuthor::Assistant,
                    excerpt: "Paired durable".into(),
                    message_id: Some(format!("row-{row_key}")),
                    row_id: Some(420),
                }),
                w,
                cx,
            );
            let paired = ws
                .workspace
                .composer
                .pending_reply
                .as_ref()
                .expect("paired");
            assert_eq!(paired.row_id, Some(420));
            assert_eq!(paired.message_id, None);
            ws.handle_composer_action(ComposerAction::CancelReply, cx);
        })
        .unwrap();

    // 6. Per-tab isolation and disconnect clear.
    cx.update(|cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        let mut t2 = Tab::new(2);
        t2.chat.id = "sess-2".into();
        t2.chat.stored = "sess-2".into();
        c.tabs.push(t2);
    });
    window
        .update(&mut vcx, |ws, w, cx| {
            ws.project_client_now(cx);
            ws.handle_transcript_action_in(
                TranscriptAction::ReplyTo(sample_reply(&format!("row-{row_key}"), "Tab 1 quote")),
                w,
                cx,
            );
            ws.handle_shell_action(ShellAction::SelectTab("sess-2".into()), w, cx);
            assert_eq!(ws.workspace.composer.pending_reply, None);
            ws.handle_shell_action(ShellAction::SelectTab("sess-1".into()), w, cx);
            assert_eq!(
                ws.workspace
                    .composer
                    .pending_reply
                    .as_ref()
                    .map(|r| r.excerpt.as_str()),
                Some("Tab 1 quote")
            );
            // Focused composer Escape (dismiss_transient_overlays) cancels pending_reply without stopping.
            ws.focus_composer(w, cx);
            assert!(ws.dismiss_transient_overlays(cx));
            assert_eq!(ws.workspace.composer.pending_reply, None);
            // CloseTab clears the closed tab's pending reply including when parked in Client::closed.
            ws.handle_shell_action(ShellAction::SelectTab("sess-2".into()), w, cx);
            ws.workspace.composer.text = "keep draft".into();
            cx.update_global::<Pcg, _>(|g, _| {
                g.0.tabs[g.0.selected].draft = "keep draft".into();
            });
            ws.handle_transcript_action_in(
                TranscriptAction::ReplyTo(sample_reply("m-tab2", "Tab 2 quote")),
                w,
                cx,
            );
            assert!(ws.workspace.composer.pending_reply.is_some());
            ws.handle_shell_action(ShellAction::CloseTab("sess-2".into()), w, cx);
            assert_eq!(ws.workspace.composer.pending_reply, None);
            cx.update_global::<Pcg, _>(|g, _| {
                assert!(g.0.open_session_in_new_tab("default", "sess-2"));
                let idx = g.0.selected;
                let reopened = &g.0.tabs[idx];
                assert_eq!(reopened.draft, "keep draft");
                assert_eq!(reopened.pending_reply(), None);
                g.0.tabs.remove(idx);
                let s1 =
                    g.0.tabs
                        .iter()
                        .position(|t| t.chat.id == "sess-1")
                        .expect("sess-1");
                g.0.selected = s1;
            });
            ws.project_client_now(cx);
            super::sync_active(ws, cx);
            // Protected (busy) tab declined by Client::close keeps its pending reply.
            ws.handle_transcript_action_in(
                TranscriptAction::ReplyTo(sample_reply(&format!("row-{row_key}"), "Keep busy")),
                w,
                cx,
            );
            assert!(ws.workspace.composer.pending_reply.is_some());
            ws.handle_shell_action(ShellAction::CloseTab("sess-1".into()), w, cx);
            assert_eq!(
                ws.workspace
                    .composer
                    .pending_reply
                    .as_ref()
                    .map(|r| r.excerpt.as_str()),
                Some("Keep busy")
            );
            ws.handle_composer_action(ComposerAction::CancelReply, cx);
            // Live session-id rotation preserves pending reply on the same tab.
            ws.handle_transcript_action_in(
                TranscriptAction::ReplyTo(sample_reply(&format!("row-{row_key}"), "Rotate me")),
                w,
                cx,
            );
            cx.update_global::<Pcg, _>(|g, _| {
                g.0.tabs[0].chat.id = "sess-rotated".into();
                g.0.tabs[0].chat.stored = "sess-rotated".into();
            });
            super::sync_active(ws, cx);
            assert_eq!(
                ws.workspace
                    .composer
                    .pending_reply
                    .as_ref()
                    .map(|r| r.excerpt.as_str()),
                Some("Rotate me")
            );
            ws.disconnect(cx);
            assert_eq!(ws.workspace.composer.pending_reply, None);
        })
        .unwrap();
}

#[gpui::test]
fn jump_to_reply_uses_measured_message_tops_in_single_child_scroller(
    cx: &mut gpui::TestAppContext,
) {
    install_test_guards();
    let mut loaded = LoadedWorkspace::empty(None);
    loaded.active_session_id = Some("jump-sess".into());
    for i in 0..20 {
        let role = if i % 2 == 0 {
            MessageRole::User
        } else {
            MessageRole::Assistant
        };
        loaded.transcript.messages.push(TranscriptMessage {
            id: format!("m-{i}"),
            role,
            content: format!("Message {i}\n\nLine two\n\nLine three"),
            ..TranscriptMessage::default()
        });
    }
    let window = cx.open_window(gpui::size(px(1000.0), px(420.0)), |_w: &mut Window, cx| {
        WingsWorkspace::from_loaded(
            loaded,
            ConnectionMode::Fixture,
            RuntimeOptions::default(),
            cx,
        )
    });
    let mut vcx = gpui::VisualTestContext::from_window(window.into(), cx);
    draw(&mut vcx);

    // Scroll to the bottom first, then jump back to user message m-4 via ComposerAction::JumpToReply.
    let (max_y, rel_m4_before) = window
        .update(&mut vcx, |ws, _w, _cx| {
            let max_y = f32::from(ws.transcript_scroll.max_offset().y);
            assert!(max_y > 100.0, "expected scrollable transcript, got {max_y}");
            ws.transcript_scroll
                .set_offset(gpui::point(px(0.0), px(-max_y)));
            max_y
        })
        .map(|max_y| {
            draw(&mut vcx);
            let rel = window
                .read_with(&vcx, |ws, _| {
                    ws.workspace.transcript.message_tops.borrow().get("m-4")
                })
                .unwrap();
            (max_y, rel)
        })
        .unwrap();
    let rel_m4 = rel_m4_before.expect("MessageTops populated for user message m-4");
    assert!(
        rel_m4 < 0.0,
        "m-4 should be above viewport when scrolled to bottom, got {rel_m4}"
    );
    // Center the message itself, not its top or the gap before the next turn.
    // This prompt is clamped: the selectable text extends past the bubble.
    let (viewport, prompt, answer) = window
        .read_with(&vcx, |ws, _| {
            let tr = &ws.workspace.transcript;
            let gap = wings_tokens::generated::spacing::PORTAL_CONVERSATION_TURN_GAP
                - wings_tokens::generated::spacing::PORTAL_CONVERSATION_PROMPT_CLEARANCE;
            let prompt = tr.message_tops.borrow().get("m-5").unwrap() - rel_m4 - gap;
            let answer = wings_transcript::find::measured_message_height_px(tr, 5).unwrap();
            (
                f32::from(ws.transcript_scroll.bounds().size.height),
                prompt,
                answer,
            )
        })
        .unwrap();
    let center_m4 = (viewport - prompt) / 2.0;
    assert!(center_m4 > 0.0);
    let expected_y = (-max_y - rel_m4 + center_m4).clamp(-max_y, 0.0);

    window
        .update(&mut vcx, |ws, w, cx| {
            ws.handle_composer_action_in(ComposerAction::JumpToReply("m-4".into()), w, cx);
            let got = f32::from(ws.transcript_scroll.offset().y);
            assert!(
                (got - expected_y).abs() <= 1.0,
                "expected offset {expected_y}, got {got}"
            );
            // Back-to-back jump before prepaint stays idempotent.
            ws.handle_composer_action_in(ComposerAction::JumpToReply("m-4".into()), w, cx);
            let got2 = f32::from(ws.transcript_scroll.offset().y);
            assert!(
                (got2 - expected_y).abs() <= 1.0,
                "expected idempotent offset {expected_y}, got {got2}"
            );
        })
        .unwrap();
    draw(&mut vcx);
    let rel_m4_after = window
        .read_with(&vcx, |ws, _| {
            assert_eq!(
                ws.workspace
                    .transcript
                    .selection
                    .reply_highlight_target()
                    .as_deref(),
                Some("m-4")
            );
            ws.workspace.transcript.message_tops.borrow().get("m-4")
        })
        .unwrap()
        .expect("m-4 still measured after jump");
    assert!(
        (rel_m4_after - center_m4).abs() <= 1.0,
        "m-4 expected centered at {center_m4}, got {rel_m4_after}"
    );

    // Jump to assistant message m-5 via TranscriptAction::JumpToReply using measured MessageTops.
    let rel_m5_before = window
        .update(&mut vcx, |ws, _w, _cx| {
            ws.transcript_scroll
                .set_offset(gpui::point(px(0.0), px(-max_y)));
        })
        .map(|()| {
            draw(&mut vcx);
            window
                .read_with(&vcx, |ws, _| {
                    ws.workspace.transcript.message_tops.borrow().get("m-5")
                })
                .unwrap()
        })
        .unwrap()
        .expect("MessageTops populated for assistant message m-5");
    assert!(
        rel_m5_before < 0.0,
        "m-5 above viewport, got {rel_m5_before}"
    );
    // The pinned prompt covers the center in this small viewport. Clear its
    // entire measured height plus the 1px inset and a pixel for snapping.
    let center_m5 = (viewport - answer) / 2.0;
    assert!(center_m5 < prompt);
    let clear_m5 = prompt + 2.0;
    let expected_m5 = (-max_y - rel_m5_before + clear_m5).clamp(-max_y, 0.0);
    window
        .update(&mut vcx, |ws, w, cx| {
            ws.handle_transcript_action_in(TranscriptAction::JumpToReply("m-5".into()), w, cx);
            let got = f32::from(ws.transcript_scroll.offset().y);
            assert!(
                (got - expected_m5).abs() <= 1.0,
                "want {expected_m5}, got {got}"
            );
            ws.handle_transcript_action_in(TranscriptAction::JumpToReply("m-5".into()), w, cx);
            assert!((f32::from(ws.transcript_scroll.offset().y) - expected_m5).abs() <= 1.0);
        })
        .unwrap();
    draw(&mut vcx);
    let rel_m5_after = window
        .read_with(&vcx, |ws, _| {
            assert_eq!(
                ws.workspace
                    .transcript
                    .selection
                    .reply_highlight_target()
                    .as_deref(),
                Some("m-5")
            );
            ws.workspace.transcript.message_tops.borrow().get("m-5")
        })
        .unwrap()
        .expect("m-5 still measured after jump");
    assert!(
        (rel_m5_after - clear_m5).abs() <= 1.0 && rel_m5_after + answer <= viewport,
        "expected m-5 below the {prompt}px prompt, got {rel_m5_after}"
    );

    // Off-Chats and mismatched-session state_preset must not consume stale message_tops.
    window
        .update(&mut vcx, |ws, _w, _cx| {
            ws.transcript_scroll
                .set_offset(gpui::point(px(0.0), px(-max_y)));
            ws.shell.select_nav(NavDestination::Settings);
            crate::workspace::workspace_scroll::scroll_to_message_index(ws, 4);
            assert_eq!(f32::from(ws.transcript_scroll.offset().y), -max_y);
            ws.shell.select_nav(NavDestination::Chats);
            ws.workspace.active_session_id = Some("other-sess".into());
            crate::workspace::workspace_scroll::scroll_to_message_index(ws, 4);
            assert_eq!(f32::from(ws.transcript_scroll.offset().y), -max_y);
        })
        .unwrap();
}

#[gpui::test]
fn message_tops_clear_before_reply_store_init_and_sync_on_branch_and_open_session(
    cx: &mut gpui::TestAppContext,
) {
    install_test_guards();
    let (mut client, _rx) = online_client_with_session();
    let mut t2 = Tab::new(2);
    t2.chat.id = "sess-2".into();
    t2.chat.stored = "sess-2".into();
    client.tabs.push(t2);
    cx.update(|cx| cx.set_global(Pcg(client)));

    let window = cx.open_window(gpui::size(px(1000.0), px(420.0)), |w, cx| {
        let mut ws = WingsWorkspace::new_for_options(RuntimeOptions::default(), w, cx);
        ws.connection_mode = ConnectionMode::Connected;
        ws.project_client_now(cx);
        ws
    });
    let mut vcx = gpui::VisualTestContext::from_window(window.into(), cx);
    draw(&mut vcx);

    window
        .update(&mut vcx, |ws, w, cx| {
            assert!(!cx.has_global::<super::ReplyStore>());
            assert!(!ws.workspace.transcript.message_tops.borrow().is_empty());
            // Off-Chats / show_connect / state_preset mismatch must not trust stale message_tops.
            ws.shell.select_nav(NavDestination::Settings);
            ws.transcript_scroll
                .set_offset(gpui::point(px(0.0), px(0.0)));
            crate::workspace::workspace_scroll::scroll_to_message_index(ws, 0);
            ws.shell.select_nav(NavDestination::Chats);
            // Switching tabs before ReplyStore is initialized clears stale message_tops.
            ws.handle_shell_action(ShellAction::SelectTab("sess-2".into()), w, cx);
            assert!(!cx.has_global::<super::ReplyStore>());
            assert!(ws.workspace.transcript.message_tops.borrow().is_empty());
            // sync_active_read also clears stale message_tops before ReplyStore init on tab change.
            ws.workspace
                .transcript
                .message_tops
                .borrow_mut()
                .insert("stale".into(), 40.0);
            super::sync_active_read(ws, cx);
            assert!(ws.workspace.transcript.message_tops.borrow().is_empty());

            // Switch to fixture mode and verify BranchFrom and OpenSession sync pending_reply + tops.
            ws.connection_mode = ConnectionMode::Fixture;
            ws.workspace.active_session_id = Some("fix-1".into());
            ws.shell.tabs = vec![wings_shell::model::TabItem::new("fix-1", "Fix 1")];
            ws.shell.select_tab("fix-1");
            ws.workspace.transcript.messages = vec![TranscriptMessage {
                id: "m-1".into(),
                role: MessageRole::Assistant,
                content: "Branch target".into(),
                ..TranscriptMessage::default()
            }]
            .into();
            super::prepare_message_tops_for_render(ws);
            ws.workspace
                .transcript
                .message_tops
                .borrow_mut()
                .insert("m-1".into(), 50.0);
            ws.handle_transcript_action_in(
                TranscriptAction::ReplyTo(sample_reply("m-1", "Fix quote")),
                w,
                cx,
            );
            assert!(ws.workspace.composer.pending_reply.is_some());
            ws.handle_transcript_action_in(TranscriptAction::BranchFrom("m-1".into()), w, cx);
            assert_eq!(ws.workspace.composer.pending_reply, None);
            assert!(ws.workspace.transcript.message_tops.borrow().is_empty());

            // Return to fix-1 (quote still saved there), then OpenSession clears pending_reply + tops.
            ws.handle_shell_action(ShellAction::SelectTab("fix-1".into()), w, cx);
            assert!(ws.workspace.composer.pending_reply.is_some());
            super::prepare_message_tops_for_render(ws);
            ws.workspace
                .transcript
                .message_tops
                .borrow_mut()
                .insert("m-1".into(), 50.0);
            ws.handle_transcript_action_in(TranscriptAction::OpenSession("child-1".into()), w, cx);
            assert_eq!(ws.workspace.composer.pending_reply, None);
            assert!(ws.workspace.transcript.message_tops.borrow().is_empty());
        })
        .unwrap();
}

#[path = "reply_close_edit_tests.rs"]
mod close_edit_tests;
