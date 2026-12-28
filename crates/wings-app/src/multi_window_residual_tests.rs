//! Regression tests for multi-window E1 (queue/steer/stop) and E2 (attachments).

use gpui::{BorrowAppContext, TestAppContext, WindowHandle};
use serde_json::Value;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_composer::model::ComposerAction;
use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::core::queue::{BusyInputMode, FailedQueuedSubmission, QueueEdit, QueuedPrompt};
use wings_protocol::core::{Attachment, Client, Model, Phase, ReplyTo, ReplyToAuthor, Tab};

use crate::RuntimeOptions;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
use crate::install_test_guards;
use crate::workspace::{ConnectionMode, WingsWorkspace};

fn make_busy_tab(view_id: u64, sid: &str, draft: &str) -> Tab {
    let mut t = Tab::new(view_id);
    t.chat.stored = sid.into();
    t.chat.id = sid.into();
    t.chat.busy = true;
    t.chat.generation = 3;
    t.draft = draft.into();
    t.busy_input_mode = Some(BusyInputMode::Queue);
    t
}

fn spawn_two_window_live(
    cx: &mut TestAppContext,
) -> (
    WindowHandle<WingsWorkspace>,
    WindowHandle<WingsWorkspace>,
    UnboundedReceiver<Command>,
) {
    install_test_guards();
    let opts = RuntimeOptions {
        fixture_mode: false,
        ..RuntimeOptions::default()
    };
    let (tx, rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.phase = Phase::Online;
    client.tabs = vec![
        make_busy_tab(10, "sess-a", "draft-a"),
        make_busy_tab(20, "sess-b", "draft-b"),
    ];
    client.selected = 0;
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        cx.set_global(Pcg(client));
    });
    let w1 = cx.add_window(|w, cx| {
        let mut ws = WingsWorkspace::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Connected,
            opts,
            cx,
        );
        ws.sync_live_after(w, cx);
        ws
    });
    w1.update(cx, |ws, _, cx| {
        assert!(crate::bootstrap::open_session_from_workspace(
            ws,
            "sess-b".into(),
            "default".into(),
            cx,
        ));
    })
    .unwrap();
    cx.run_until_parked();
    let w2 = cx.update(|cx| {
        cx.windows()
            .into_iter()
            .filter_map(|h| h.downcast::<WingsWorkspace>())
            .find(|h| h.window_id() != w1.window_id())
            .expect("second window")
    });
    (w1, w2, rx)
}

fn drain_rpcs(rx: &mut UnboundedReceiver<Command>) -> Vec<(String, Value)> {
    let mut out = Vec::new();
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { method, params, .. } = cmd {
            out.push((method, params));
        }
    }
    out
}

#[gpui::test]
fn e1_queue_steer_and_stop_in_second_window_target_displayed_view(cx: &mut TestAppContext) {
    let (_w1, w2, mut rx) = spawn_two_window_live(cx);
    let _ = drain_rpcs(&mut rx);

    // Queue in window B targets view 20 and leaves A selected & untouched.
    w2.update(cx, |ws, _, cx| {
        ws.composer_input
            .update(cx, |i, cx| i.set_text("queued-in-b", cx));
        ws.workspace.composer.text = "queued-in-b".into();
        ws.handle_composer_action(ComposerAction::QueueDraft, cx);
    })
    .unwrap();
    cx.read(|cx| {
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.selected, 0);
        assert_eq!(c.tabs[0].draft, "draft-a");
        assert!(c.tabs[0].queue.entries.is_empty());
        assert_eq!(c.tabs[1].queue.entries.len(), 1);
        assert_eq!(c.tabs[1].queue.entries[0].text, "queued-in-b");
    });

    // Steer in window B emits session.steer for sess-b and leaves A untouched.
    w2.update(cx, |ws, _, cx| {
        ws.composer_input
            .update(cx, |i, cx| i.set_text("steer-in-b", cx));
        ws.workspace.composer.text = "steer-in-b".into();
        ws.handle_composer_action(ComposerAction::SteerDraft, cx);
    })
    .unwrap();
    let rpcs = drain_rpcs(&mut rx);
    assert!(
        rpcs.iter()
            .any(|(m, p)| m == "session.steer" && p["session_id"] == "sess-b"),
        "expected session.steer for sess-b, got {rpcs:?}"
    );
    assert_eq!(cx.read(|cx| cx.global::<Pcg>().0.selected), 0);
    assert_eq!(
        cx.read(|cx| cx.global::<Pcg>().0.tabs[0].draft.clone()),
        "draft-a"
    );

    // Stop in window B interrupts sess-b, never sess-a.
    w2.update(cx, |ws, _, cx| {
        ws.handle_composer_action(ComposerAction::Stop, cx);
    })
    .unwrap();
    let rpcs = drain_rpcs(&mut rx);
    assert!(
        rpcs.iter()
            .any(|(m, p)| m == "session.interrupt" && p["session_id"] == "sess-b"),
        "expected session.interrupt for sess-b, got {rpcs:?}"
    );
    assert_eq!(cx.read(|cx| cx.global::<Pcg>().0.selected), 0);

    // Closing view 20 prevents stale window B from mutating view 10.
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.tabs.retain(|t| t.view_id != 20);
            g.0.selected = 0;
        });
    });
    w2.update(cx, |ws, _, cx| {
        ws.composer_input
            .update(cx, |i, cx| i.set_text("stale-b", cx));
        ws.workspace.composer.text = "stale-b".into();
        ws.handle_composer_action(ComposerAction::QueueDraft, cx);
        ws.handle_composer_action(ComposerAction::Stop, cx);
    })
    .unwrap();
    assert!(drain_rpcs(&mut rx).is_empty());
    cx.read(|cx| {
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.tabs[0].draft, "draft-a");
        assert!(c.tabs[0].queue.entries.is_empty());
    });
}

#[gpui::test]
fn e2_attachments_in_second_window_target_displayed_view(cx: &mut TestAppContext) {
    let (_w1, w2, _rx) = spawn_two_window_live(cx);
    let png_bytes = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];

    // Paste image into window B: must stage onto view 20, not view 10.
    w2.update(cx, |ws, _, cx| {
        crate::workspace_mutations::paste_image::stage_pasted_image(ws, "image/png", png_bytes, cx);
    })
    .unwrap();
    cx.run_until_parked();
    for _ in 0..3_000 {
        let ready = cx.update(|cx| {
            cx.update_global::<Pcg, _>(|g, _| {
                let _ = g.0.poll_files();
                !g.0.tabs[1].files.items().is_empty()
            })
        });
        if ready {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
        cx.run_until_parked();
    }
    w2.update(cx, |ws, _, cx| {
        ws.sync_live_attachments(cx);
        assert_eq!(ws.workspace.composer.attachments.len(), 1);
    })
    .unwrap();
    cx.read(|cx| {
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.selected, 0);
        assert!(c.tabs[0].files.items().is_empty());
        assert_eq!(c.tabs[1].files.items().len(), 1);
    });

    // Chip removal in window B removes from view 20 while keeping A selected.
    w2.update(cx, |ws, _, cx| {
        let chip_id = ws.workspace.composer.attachments[0].id.clone();
        ws.handle_composer_action(ComposerAction::RemoveAttachment(chip_id), cx);
        assert!(ws.workspace.composer.attachments.is_empty());
    })
    .unwrap();
    cx.read(|cx| {
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.selected, 0);
        assert!(c.tabs[0].files.items().is_empty());
        assert!(c.tabs[1].files.items().is_empty());
    });
}

fn reply(id: &str, excerpt: &str) -> ReplyTo {
    ReplyTo {
        author: ReplyToAuthor::Assistant,
        excerpt: excerpt.into(),
        message_id: Some(id.into()),
        row_id: None,
    }
}

#[gpui::test]
fn save_edit_and_queue_reply_in_second_window_stay_isolated_from_selected_tab(
    cx: &mut TestAppContext,
) {
    let (_w1, w2, _rx) = spawn_two_window_live(cx);

    // P1 #1: Saving B's queued edit while A holds an unsent draft leaves A untouched.
    cx.update(|cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        c.tabs[0].draft = "A unsent".into();
        c.tabs[1].queue.entries.push(QueuedPrompt {
            id: "q-b".into(),
            text: "before".into(),
            attachments: Vec::new(),
            expanded: false,
            reply_to: None,
        });
        c.tabs[1].queue.editing = Some(QueueEdit {
            entry_id: "q-b".into(),
            prior_draft: "B prior".into(),
            prior_files: Vec::new(),
        });
        c.selected = 0;
    });
    w2.update(cx, |ws, _, cx| {
        ws.composer_input
            .update(cx, |i, cx| i.set_text("B edit", cx));
        ws.workspace.composer.text = "B edit".into();
        assert!(crate::queue_glue::exit_queued_edit(ws, true, cx));
        // Second save when B is no longer editing refuses without touching A.
        ws.composer_input
            .update(cx, |i, cx| i.set_text("should ignore", cx));
        ws.workspace.composer.text = "should ignore".into();
        assert!(!crate::queue_glue::exit_queued_edit(ws, true, cx));
    })
    .unwrap();
    cx.read(|cx| {
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.selected, 0);
        assert_eq!(c.tabs[0].draft, "A unsent");
        assert!(c.tabs[1].queue.editing.is_none());
        assert_eq!(c.tabs[1].queue.entries[0].text, "B edit");
        assert_eq!(c.tabs[1].draft, "B prior");
    });

    // P1 #2: Initializing ReplyStore in B then arming a quote in A never leaks A's quote into B.
    w2.update(cx, |ws, _, cx| {
        let _ = crate::workspace_actions::reply_glue::cancel_reply(ws, cx);
    })
    .unwrap();
    cx.update(|cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        c.tabs[0].set_pending_reply(Some(reply("m-a", "quote A")));
        c.tabs[1].clear_pending_reply();
        c.tabs[1].queue.entries.clear();
        c.selected = 0;
    });
    w2.update(cx, |ws, _, cx| {
        crate::workspace_actions::reply_glue::sync_active_read(ws, cx);
        assert_eq!(ws.workspace.composer.pending_reply, None);
        crate::workspace_actions::reply_glue::sync_active(ws, cx);
        assert_eq!(ws.workspace.composer.pending_reply, None);
        // Even with a stale composer.pending_reply, queueing B never imports it.
        ws.workspace.composer.pending_reply = Some(reply("m-a", "quote A"));
        ws.composer_input
            .update(cx, |i, cx| i.set_text("message B", cx));
        ws.workspace.composer.text = "message B".into();
        ws.handle_composer_action(ComposerAction::QueueDraft, cx);
        assert_eq!(ws.workspace.composer.pending_reply, None);
    })
    .unwrap();
    cx.read(|cx| {
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.selected, 0);
        assert_eq!(c.tabs[1].queue.entries.len(), 1);
        assert_eq!(c.tabs[1].queue.entries[0].text, "message B");
        assert_eq!(c.tabs[1].queue.entries[0].reply_to, None);
        assert_eq!(
            c.tabs[0].pending_reply().map(|r| r.excerpt.as_str()),
            Some("quote A")
        );
    });
}

#[gpui::test]
fn escape_confirmation_reply_cancel_refused_close_and_repeated_submit(cx: &mut TestAppContext) {
    let (_w1, w2, _rx) = spawn_two_window_live(cx);

    // P2 #3: Escape confirmation cancel acts on B and keeps B projected (never replacing with A).
    cx.update(|cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        let m = Model {
            provider: "nous".into(),
            model: "m1".into(),
        };
        c.tabs[0].set_confirmation(m.clone(), "tok-a".into(), "confirm a".into());
        c.tabs[1].set_confirmation(m, "tok-b".into(), "confirm b".into());
        c.tabs[0].set_pending_reply(Some(reply("m-a", "quote A")));
        c.tabs[1].set_pending_reply(Some(reply("m-b", "quote B")));
        c.selected = 0;
    });
    w2.update(cx, |ws, _, cx| {
        ws.workspace.composer.pending_reply = Some(reply("m-b", "quote B"));
        assert!(ws.dismiss_transient_overlays(cx));
        assert_eq!(ws.workspace.active_session_id.as_deref(), Some("sess-b"));
    })
    .unwrap();
    cx.read(|cx| {
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.selected, 0);
        assert!(c.tabs[0].has_pending_confirmation());
        assert!(!c.tabs[1].has_pending_confirmation());
    });

    // P2 #3: CancelReply acts on B, preserves A's quote, and keeps B projected.
    w2.update(cx, |ws, _, cx| {
        ws.handle_composer_action(ComposerAction::CancelReply, cx);
        assert_eq!(ws.workspace.active_session_id.as_deref(), Some("sess-b"));
        assert_eq!(ws.workspace.composer.pending_reply, None);
    })
    .unwrap();
    cx.read(|cx| {
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.selected, 0);
        assert_eq!(
            c.tabs[0].pending_reply().map(|r| r.excerpt.as_str()),
            Some("quote A")
        );
        assert_eq!(c.tabs[1].pending_reply(), None);
    });

    // P2 #4: Refused busy tab close preserves empty draft, new quote, and held failed item.
    cx.update(|cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        let t = &mut c.tabs[1];
        t.chat.busy = true;
        t.draft.clear();
        t.set_pending_reply(Some(reply("m-new", "new quote")));
        t.queue.failed_submissions.push(FailedQueuedSubmission {
            text: "old text".into(),
            attachments: Vec::new(),
            reply_to: Some(reply("m-old", "old quote")),
        });
        crate::workspace_actions::reply_glue::close_tab_clearing_reply(c, 20, false);
        let t = &mut c.tabs[1];
        assert_eq!(t.draft, "");
        assert_eq!(
            t.pending_reply().map(|r| r.excerpt.as_str()),
            Some("new quote")
        );
        assert_eq!(t.queue.failed_submissions.len(), 1);
        assert_eq!(t.queue.failed_submissions[0].text, "old text");
        assert_eq!(
            t.queue.failed_submissions[0]
                .reply_to
                .as_ref()
                .map(|r| r.excerpt.as_str()),
            Some("old quote")
        );
        // Explicit clear still promotes the held failed submission.
        t.clear_pending_reply();
        assert_eq!(t.draft, "old text");
        assert_eq!(
            t.pending_reply().map(|r| r.excerpt.as_str()),
            Some("old quote")
        );
        assert!(t.queue.failed_submissions.is_empty());
    });

    // P3 #9: Successful busy queue send promoting identical held text emits no unavailable toast.
    cx.update(|cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        let t = &mut c.tabs[1];
        t.clear_pending_reply();
        t.queue.entries.clear();
        t.draft = "same".into();
        t.queue.failed_submissions.push(FailedQueuedSubmission {
            text: "same".into(),
            attachments: Vec::new(),
            reply_to: None,
        });
        c.selected = 0;
    });
    w2.update(cx, |ws, _, cx| {
        ws.shell.toasts.clear();
        ws.composer_input.update(cx, |i, cx| {
            i.set_text("same", cx);
        });
        ws.workspace.composer.text = "same".into();
        ws.submit_live_draft(cx);
        assert!(
            !ws.shell
                .toasts
                .iter()
                .any(|t| t.title == wings_i18n::generated::strings::DESKTOP_SESSION_UNAVAILABLE),
            "unexpected unavailable toast: {:?}",
            ws.shell.toasts.iter().map(|t| &t.title).collect::<Vec<_>>()
        );
        assert_eq!(ws.composer_input.read(cx).prompt_history().len(), 1);
    })
    .unwrap();
    cx.read(|cx| {
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.selected, 0);
        assert_eq!(c.tabs[1].queue.entries.len(), 1);
        assert_eq!(c.tabs[1].queue.entries[0].text, "same");
        assert_eq!(c.tabs[1].draft, "same");
        assert!(c.tabs[1].queue.failed_submissions.is_empty());
    });

    // P2 #3 stale-view guard: closing view 20 prevents Escape & cancel_reply from mutating A.
    cx.update(|cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        c.tabs.retain(|t| t.view_id != 20);
        c.selected = 0;
    });
    w2.update(cx, |ws, _, cx| {
        assert!(!crate::live_client::helpers::cancel_pending_confirmation(
            ws, cx
        ));
        assert!(!crate::workspace_actions::reply_glue::cancel_reply_and_sync(ws, cx));
    })
    .unwrap();
    cx.read(|cx| {
        let c = &cx.global::<Pcg>().0;
        assert!(c.tabs[0].has_pending_confirmation());
        assert_eq!(
            c.tabs[0].pending_reply().map(|r| r.excerpt.as_str()),
            Some("quote A")
        );
    });
}

#[gpui::test]
fn f1_reply_submit_and_edit_in_second_window_stay_isolated_from_selected_tab(
    cx: &mut TestAppContext,
) {
    let (_w1, w2, _rx) = spawn_two_window_live(cx);
    // Initialize ReplyStore on w2, then arm distinct quotes on A (selected) and B (displayed).
    w2.update(cx, |ws, _, cx| {
        let _ = crate::workspace_actions::reply_glue::cancel_reply(ws, cx);
    })
    .unwrap();
    cx.update(|cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        c.tabs[0].set_pending_reply(Some(reply("m-a", "A")));
        c.tabs[1].set_pending_reply(Some(reply("m-b", "B")));
        c.selected = 0;
    });
    w2.update(cx, |ws, _, cx| {
        crate::workspace_actions::reply_glue::sync_active_read(ws, cx);
        assert_eq!(ws.workspace.composer.pending_reply, Some(reply("m-b", "B")));
        ws.composer_input
            .update(cx, |i, cx| i.set_text("message B", cx));
        ws.workspace.composer.text = "message B".into();
        ws.handle_composer_action(ComposerAction::Submit, cx);
        assert_eq!(ws.workspace.composer.pending_reply, None);
        assert_eq!(ws.workspace.active_session_id.as_deref(), Some("sess-b"));
    })
    .unwrap();
    cx.update(|cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        assert_eq!(c.selected, 0);
        assert_eq!(c.tabs[1].queue.entries.len(), 1);
        assert_eq!(c.tabs[1].queue.entries[0].reply_to, Some(reply("m-b", "B")));
        assert_eq!(c.tabs[1].pending_reply(), None);
        assert_eq!(c.tabs[0].pending_reply(), Some(&reply("m-a", "A")));
        // A's next queue consumes A's own quote, not B's.
        c.tabs[0].draft = "next A".into();
        assert!(c.queue_current_draft());
        assert_eq!(c.tabs[0].queue.entries[0].reply_to, Some(reply("m-a", "A")));
        assert_eq!(c.tabs[0].pending_reply(), None);

        // Edit in B with only B quoted must never copy B's quote into selected A.
        c.tabs[0].draft = "A keep".into();
        c.tabs[1].set_pending_reply(Some(reply("m-b", "B")));
        c.tabs[1].queue.entries.push(QueuedPrompt {
            id: "q-b".into(),
            text: "row B".into(),
            attachments: Vec::new(),
            expanded: false,
            reply_to: None,
        });
        c.selected = 0;
    });
    w2.update(cx, |ws, _, cx| {
        crate::workspace_actions::reply_glue::sync_active_read(ws, cx);
        assert_eq!(ws.workspace.composer.pending_reply, Some(reply("m-b", "B")));
        ws.handle_composer_action(ComposerAction::EditQueuedMessage("missing".into()), cx);
    })
    .unwrap();
    cx.read(|cx| {
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.selected, 0);
        assert_eq!(c.tabs[0].pending_reply(), None);
        assert_eq!(c.tabs[0].draft, "A keep");
        assert_eq!(c.tabs[1].queue.editing_id(), None);
    });
    w2.update(cx, |ws, _, cx| {
        ws.handle_composer_action(ComposerAction::EditQueuedMessage("q-b".into()), cx);
        assert_eq!(ws.workspace.active_session_id.as_deref(), Some("sess-b"));
    })
    .unwrap();
    cx.read(|cx| {
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.selected, 0);
        assert_eq!(c.tabs[0].pending_reply(), None);
        assert_eq!(c.tabs[0].draft, "A keep");
        assert_eq!(c.tabs[1].queue.editing_id(), Some("q-b"));
        assert_eq!(c.tabs[1].draft, "row B");
        assert_eq!(c.tabs[1].pending_reply(), None);
    });
    w2.update(cx, |ws, _, cx| {
        ws.handle_composer_action(ComposerAction::CancelQueuedEdit, cx);
    })
    .unwrap();
    cx.update(|cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        assert_eq!(c.selected, 0);
        assert_eq!(c.tabs[0].pending_reply(), None);
        assert_eq!(c.tabs[1].pending_reply(), Some(&reply("m-b", "B")));
        // Closing view 20 prevents stale submit/edit in B from mutating A.
        c.tabs.retain(|t| t.view_id != 20);
        c.selected = 0;
    });
    w2.update(cx, |ws, _, cx| {
        ws.workspace.composer.pending_reply = Some(reply("m-b", "B"));
        ws.workspace.composer.text = "stale".into();
        ws.handle_composer_action(ComposerAction::Submit, cx);
        ws.handle_composer_action(ComposerAction::EditQueuedMessage("q-b".into()), cx);
    })
    .unwrap();
    cx.read(|cx| {
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.tabs[0].pending_reply(), None);
        assert_eq!(c.tabs[0].draft, "A keep");
        assert_eq!(c.tabs[0].queue.entries.len(), 1);
    });
}

#[gpui::test]
fn f2_idle_close_restores_held_failure_and_attachment_without_new_quote(cx: &mut TestAppContext) {
    let (_w1, _w2, _rx) = spawn_two_window_live(cx);
    cx.update(|cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        let (dtx, drx) = std::sync::mpsc::channel();
        let bytes = vec![Attachment::Bytes {
            name: "old.txt".into(),
            data: b"hi".to_vec(),
        }];
        c.stage_files_capped(20, 25, bytes, move || _ = dtx.send(()));
        drx.recv_timeout(std::time::Duration::from_secs(15))
            .unwrap();
        assert!(c.poll_files());
        let file = c.tabs[1].files.items()[0].clone();
        let t = &mut c.tabs[1];
        t.files = Default::default();
        t.draft.clear();
        t.set_pending_reply(Some(reply("m-new", "new quote")));
        t.queue.failed_submissions.push(FailedQueuedSubmission {
            text: "old text".into(),
            attachments: vec![file],
            reply_to: Some(reply("m-old", "old quote")),
        });
        // Refused busy close keeps empty draft, new quote, and held item.
        t.chat.busy = true;
        crate::workspace_actions::reply_glue::close_tab_clearing_reply(c, 20, false);
        let t = &mut c.tabs[1];
        assert!(t.draft.is_empty() && t.files.items().is_empty());
        assert_eq!(t.pending_reply(), Some(&reply("m-new", "new quote")));
        assert_eq!(t.queue.failed_submissions.len(), 1);

        // Idle close succeeds and reopen restores old text + file without resurrecting new quote.
        t.chat.busy = false;
        crate::workspace_actions::reply_glue::close_tab_clearing_reply(c, 20, false);
        assert!(c.index_of(20).is_none());
        c.reopen();
        assert_eq!(c.draft, "old text");
        assert_eq!(c.files.items().len(), 1);
        assert_eq!(c.files.items()[0].name, "old.txt");
        assert_eq!(c.pending_reply(), Some(&reply("m-old", "old quote")));
        assert!(c.failed_submissions().is_empty());
    });
}

#[gpui::test]
fn f3_sync_create_refusal_keeps_whitespace_toasts_and_skips_history(cx: &mut TestAppContext) {
    install_test_guards();
    let opts = RuntimeOptions {
        fixture_mode: false,
        ..RuntimeOptions::default()
    };
    let (tx, mut rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.connect(Connection {
        url: "https://host.invalid".into(),
        ..Connection::default()
    });
    let _ = rx.try_recv();
    client.event(Event::Connecting(String::new()));
    client.event(Event::Connected);
    while rx.try_recv().is_ok() {}
    assert_eq!(client.phase, Phase::Online);
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        cx.set_global(Pcg(client));
    });
    let win = cx.add_window(|w, cx| {
        let mut ws = WingsWorkspace::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Connected,
            opts,
            cx,
        );
        ws.sync_live_after(w, cx);
        ws
    });
    while rx.try_recv().is_ok() {}
    drop(rx);
    win.update(cx, |ws, _, cx| {
        assert_eq!(cx.global::<Pcg>().0.phase, Phase::Online);
        ws.shell.toasts.clear();
        ws.composer_input
            .update(cx, |i, cx| i.set_text("  same  ", cx));
        ws.workspace.composer.text = "  same  ".into();
        ws.submit_live_draft(cx);
        assert_eq!(ws.workspace.composer.text, "  same  ");
        assert!(ws.shell.toasts.iter().any(|t| {
            t.title == wings_i18n::generated::strings::DESKTOP_SESSION_UNAVAILABLE
                && t.tone == wings_shell::model::ToastTone::Warning
        }));
        assert!(ws.composer_input.read(cx).prompt_history().is_empty());
    })
    .unwrap();
    cx.read(|cx| {
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.phase, Phase::Lost);
        assert_eq!(c.tabs[0].draft, "  same  ");
        assert!(c.tabs[0].creating.is_none());
    });
}

#[gpui::test]
fn f1_quoted_submit_does_not_reattach_quote_to_identical_promoted_draft(cx: &mut TestAppContext) {
    let (_w1, w2, mut rx) = spawn_two_window_live(cx);
    w2.update(cx, |ws, _, cx| {
        let _ = crate::workspace_actions::reply_glue::cancel_reply(ws, cx);
    })
    .unwrap();
    while rx.try_recv().is_ok() {}
    cx.update(|cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        let (dtx, drx) = std::sync::mpsc::channel();
        let bytes = vec![Attachment::Bytes {
            name: "held.txt".into(),
            data: b"same".to_vec(),
        }];
        c.stage_files_capped(20, 25, bytes, move || _ = dtx.send(()));
        drx.recv_timeout(std::time::Duration::from_secs(15))
            .unwrap();
        assert!(c.poll_files());
        while let Ok(cmd) = rx.try_recv() {
            if let Command::Rpc { id, method, .. } = cmd
                && method == "file.attach"
            {
                c.event(Event::Result {
                    id,
                    result: Ok(serde_json::json!({
                        "attached": true,
                        "session_id": "sess-b",
                        "ref_text": "@file:held.txt",
                    })),
                });
            }
        }
        assert!(!c.tabs[1].files.uploading());
        let file = c.tabs[1].files.items()[0].clone();
        c.tabs[0].set_pending_reply(Some(reply("m-a", "A")));
        let b = &mut c.tabs[1];
        b.files = Default::default();
        b.draft = "same".into();
        b.set_pending_reply(Some(reply("m-b", "B")));
        b.queue.failed_submissions.push(FailedQueuedSubmission {
            text: "same".into(),
            attachments: vec![file],
            reply_to: None,
        });
        c.selected = 0;
    });
    w2.update(cx, |ws, _, cx| {
        crate::workspace_actions::reply_glue::sync_active_read(ws, cx);
        assert_eq!(ws.workspace.composer.pending_reply, Some(reply("m-b", "B")));
        ws.composer_input.update(cx, |i, cx| i.set_text("same", cx));
        ws.workspace.composer.text = "same".into();
        ws.handle_composer_action(ComposerAction::Submit, cx);
        assert_eq!(ws.workspace.composer.pending_reply, None);
        assert_eq!(ws.workspace.composer.text, "same");
        crate::workspace_actions::reply_glue::sync_active_read(ws, cx);
        assert_eq!(ws.workspace.composer.pending_reply, None);
    })
    .unwrap();
    cx.read(|cx| {
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.selected, 0);
        assert_eq!(c.tabs[0].pending_reply(), Some(&reply("m-a", "A")));
        let b = &c.tabs[1];
        assert_eq!(b.queue.entries.len(), 1);
        assert_eq!(b.queue.entries[0].text, "same");
        assert_eq!(b.queue.entries[0].reply_to, Some(reply("m-b", "B")));
        assert_eq!(b.draft, "same");
        assert_eq!(b.files.items().len(), 1);
        assert_eq!(b.files.items()[0].name, "held.txt");
        assert_eq!(b.pending_reply(), None);
        assert!(b.queue.failed_submissions.is_empty());
    });
    w2.update(cx, |ws, _, cx| {
        ws.handle_composer_action(ComposerAction::Submit, cx);
        assert_eq!(ws.workspace.composer.pending_reply, None);
    })
    .unwrap();
    cx.read(|cx| {
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.selected, 0);
        assert_eq!(c.tabs[0].pending_reply(), Some(&reply("m-a", "A")));
        let b = &c.tabs[1];
        assert_eq!(b.queue.entries.len(), 2);
        assert_eq!(b.queue.entries[1].reply_to, None);
        assert_eq!(b.queue.entries[1].attachments[0].name, "held.txt");
    });
}
