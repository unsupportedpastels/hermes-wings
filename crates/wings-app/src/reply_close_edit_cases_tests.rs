use super::*;
use gpui::BorrowAppContext;

#[gpui::test]
fn denied_close_during_edit_preserves_quotes_and_held_failures(cx: &mut TestAppContext) {
    let mut old_file_id = 0u64;
    let mut rig = Rig::open(cx, true, |c| {
        let old_file = pop_bytes(c, "old.txt", b"old-bytes");
        old_file_id = old_file.id();
        c.draft.clear();
        c.set_pending_reply(Some(quote("DRAFT")));
        c.queue.failed_submissions.push(FailedQueuedSubmission {
            text: "old failed".into(),
            attachments: vec![old_file],
            reply_to: Some(quote("OLD")),
        });
        c.queue.entries.push(QueuedPrompt {
            id: "edit".into(),
            text: "queued".into(),
            attachments: Vec::new(),
            expanded: false,
            reply_to: Some(quote("EDIT")),
        });
    });
    rig.act(cx, Action::EditQueuedMessage("edit".into()));
    assert_eq!(rig.shown_reply(cx), Some(quote("EDIT")));

    // 1. UI close-tab confirmation canceled with Escape.
    let id = rig.beta_tab_id(cx);
    rig.second
        .update(cx, |ws, w, cx| {
            ws.handle_shell_action(ShellAction::CloseTab(id), w, cx);
            assert_eq!(close_tab::asked(ws).len(), 1);
        })
        .unwrap();
    cx.dispatch_keystroke(rig.second.into(), Keystroke::parse("escape").unwrap());
    cx.run_until_parked();
    rig.second
        .read_with(cx, |ws, _| assert!(close_tab::asked(ws).is_empty()))
        .unwrap();

    // 2. Direct close_tab_clearing_reply(working=false) declined while busy.
    // 3. Direct close_tab_clearing_reply(working=true) declined while offline.
    cx.update(|cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        reply_glue::close_tab_clearing_reply(c, rig.view, false);
        assert!(c.index_of(rig.view).is_some());
        let idx = c.index_of(rig.view).unwrap();
        assert!(c.select_silent(idx));
        c.phase = Phase::Lost;
        assert!(c.select_silent(0));
        reply_glue::close_tab_clearing_reply(c, rig.view, true);
        let idx = c.index_of(rig.view).expect("offline close must decline");
        assert!(c.select_silent(idx));
        c.phase = Phase::Online;
        assert!(c.select_silent(0));
    });
    assert!(rig.drain_beta().is_empty());
    rig.beta_mut(cx, |c| {
        assert_eq!(c.queue.editing_id(), Some("edit"));
        assert_eq!(c.pending_reply(), Some(&quote("EDIT")));
        assert_eq!(c.failed_submissions().len(), 1);
    });

    // Canceling edit proves prior_reply survived every refusal without promoting held failure.
    rig.act(cx, Action::CancelQueuedEdit);
    rig.beta_mut(cx, |c| {
        assert_eq!(c.pending_reply(), Some(&quote("DRAFT")));
        assert_eq!(c.queue.entries[0].reply_to, Some(quote("EDIT")));
        assert_eq!(c.failed_submissions().len(), 1);
    });

    // Explicit removal + refused close preserves removal and still restores prior_reply on cancel.
    rig.act(cx, Action::EditQueuedMessage("edit".into()));
    rig.act(cx, Action::CancelReply);
    cx.update(|cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        reply_glue::close_tab_clearing_reply(c, rig.view, false);
    });
    rig.beta_mut(cx, |c| {
        assert_eq!(c.pending_reply(), None);
        assert_eq!(c.failed_submissions().len(), 1);
    });
    rig.act(cx, Action::CancelQueuedEdit);
    rig.beta_mut(cx, |c| assert_eq!(c.pending_reply(), Some(&quote("DRAFT"))));

    // Refused close followed by Save keeps Q_EDIT on the row and restores Q_DRAFT.
    rig.act(cx, Action::EditQueuedMessage("edit".into()));
    rig.input(cx, "queued saved", false);
    cx.update(|cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        reply_glue::close_tab_clearing_reply(c, rig.view, false);
    });
    rig.act(cx, Action::SaveQueuedEdit);
    rig.beta_mut(cx, |c| {
        assert_eq!(c.pending_reply(), Some(&quote("DRAFT")));
        assert_eq!(c.queue.entries[0].text, "queued saved");
        assert_eq!(c.queue.entries[0].reply_to, Some(quote("EDIT")));
    });

    // Confirmed close drops Q_DRAFT, keeps Q_EDIT, and promotes held failed submission on reopen.
    rig.act(cx, Action::EditQueuedMessage("edit".into()));
    rig.close_beta(cx, true);
    rig.reopen_beta(cx, false, json!([]));
    rig.beta_mut(cx, |c| {
        assert_eq!(c.queue.entries[0].reply_to, Some(quote("EDIT")));
        assert_eq!(c.draft, "old failed");
        assert_eq!(c.files.items()[0].id(), old_file_id);
        assert_eq!(c.pending_reply(), Some(&quote("OLD")));
        assert!(c.failed_submissions().is_empty());
    });
    rig.assert_alpha_untouched(cx);
}

#[gpui::test]
fn close_during_local_edit_explicit_remove(cx: &mut TestAppContext) {
    let mut rig = Rig::open(cx, false, |c| {
        c.queue.entries.push(QueuedPrompt {
            id: "edit".into(),
            text: "before".into(),
            attachments: Vec::new(),
            expanded: false,
            reply_to: Some(quote("EDIT")),
        });
        c.set_pending_reply(Some(quote("DRAFT")));
    });
    rig.act(cx, Action::EditQueuedMessage("edit".into()));
    rig.act(cx, Action::CancelReply);
    rig.input(cx, "after-remove", false);
    rig.close_beta(cx, false);
    rig.reopen_beta(cx, false, json!([]));
    rig.beta_mut(cx, |c| {
        assert_eq!(c.queue.entries[0].text, "after-remove");
        assert_eq!(c.queue.entries[0].reply_to, None);
        assert_eq!(c.pending_reply(), None);
    });
    rig.act(cx, Action::SendQueuedNow("edit".into()));
    let sent = rig.drain_beta();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].1, "prompt.submit");
    assert!(sent[0].2.get("reply_to").is_none());
    rig.assert_alpha_untouched(cx);
}

#[gpui::test]
fn close_during_local_edit_explicit_change(cx: &mut TestAppContext) {
    let mut rig = Rig::open(cx, false, |c| {
        c.queue.entries.push(QueuedPrompt {
            id: "edit".into(),
            text: "before".into(),
            attachments: Vec::new(),
            expanded: false,
            reply_to: Some(quote("EDIT")),
        });
        c.set_pending_reply(Some(quote("DRAFT")));
    });
    rig.act(cx, Action::EditQueuedMessage("edit".into()));
    rig.second
        .update(cx, |ws, w, cx| {
            let idx = cx.global::<Pcg>().0.index_of(rig.view).unwrap();
            assert!(cx.global_mut::<Pcg>().0.select_silent(idx));
            ws.handle_transcript_action_in(TranscriptAction::ReplyTo(quote("CHANGED")), w, cx);
            assert!(cx.global_mut::<Pcg>().0.select_silent(0));
            reply_glue::sync_active(ws, cx);
        })
        .unwrap();
    rig.input(cx, "after-change", false);
    rig.close_beta(cx, false);
    rig.reopen_beta(cx, false, json!([]));
    rig.beta_mut(cx, |c| {
        assert_eq!(c.queue.entries[0].text, "after-change");
        assert_eq!(c.queue.entries[0].reply_to, Some(quote("CHANGED")));
        assert_eq!(c.pending_reply(), None);
    });
    rig.act(cx, Action::SendQueuedNow("edit".into()));
    let sent = rig.drain_beta();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].1, "prompt.submit");
    assert_eq!(sent[0].2["reply_to"], quote_json("CHANGED"));
    rig.assert_alpha_untouched(cx);
}

#[gpui::test]
fn close_during_local_edit_empty_with_attachment(cx: &mut TestAppContext) {
    let mut pic_id = 0u64;
    let mut rig = Rig::open(cx, false, |c| {
        let pic = pop_bytes(c, "only.txt", b"only-bytes");
        pic_id = pic.id();
        c.queue.entries.push(QueuedPrompt {
            id: "edit".into(),
            text: "had text".into(),
            attachments: vec![pic],
            expanded: false,
            reply_to: Some(quote("EDIT")),
        });
        c.set_pending_reply(Some(quote("DRAFT")));
    });
    rig.act(cx, Action::EditQueuedMessage("edit".into()));
    rig.input(cx, "", false);
    rig.close_beta(cx, false);
    rig.reopen_beta(cx, false, json!([]));
    rig.beta_mut(cx, |c| {
        assert_eq!(c.queue.entries[0].text, "");
        assert_eq!(c.queue.entries[0].attachments[0].id(), pic_id);
        assert_eq!(c.queue.entries[0].reply_to, Some(quote("EDIT")));
        assert_eq!(c.pending_reply(), None);
    });
    rig.assert_alpha_untouched(cx);
}

#[gpui::test]
fn close_during_local_edit_whitespace_fileless(cx: &mut TestAppContext) {
    let mut rig = Rig::open(cx, false, |c| {
        c.queue.entries.push(QueuedPrompt {
            id: "edit".into(),
            text: "original".into(),
            attachments: Vec::new(),
            expanded: false,
            reply_to: Some(quote("EDIT")),
        });
        c.set_pending_reply(Some(quote("DRAFT")));
    });
    rig.act(cx, Action::EditQueuedMessage("edit".into()));
    rig.input(cx, "  ", false);
    rig.close_beta(cx, false);
    rig.reopen_beta(cx, false, json!([]));
    rig.beta_mut(cx, |c| {
        assert!(c.queue.entries[0].attachments.is_empty());
        assert_eq!(c.queue.entries[0].reply_to, Some(quote("EDIT")));
        assert_eq!(c.pending_reply(), None);
        assert_eq!(c.draft, "draft b");
    });
}

#[gpui::test]
fn close_during_canonical_edit_unquoted(cx: &mut TestAppContext) {
    run_canonical_edit_close(cx, false, "server edited", None);
}

#[gpui::test]
fn close_during_canonical_edit_quoted(cx: &mut TestAppContext) {
    run_canonical_edit_close(cx, false, "server quoted", Some("CANON"));
}

#[gpui::test]
fn close_during_canonical_edit_empty(cx: &mut TestAppContext) {
    run_canonical_edit_close(cx, false, "", None);
}

#[gpui::test]
fn close_during_canonical_edit_empty_prior_quoted(cx: &mut TestAppContext) {
    run_canonical_edit_close(cx, true, "server quoted", Some("CANON"));
}

fn run_canonical_edit_close(
    cx: &mut TestAppContext,
    prior_empty: bool,
    edit_text: &str,
    edit_quote: Option<&str>,
) {
    let pending = json!([{
        "admission_id": "adm-1",
        "text": "server row",
        "status": "queued",
        "controls": ["steer", "replace"],
        "execution_generation": 7,
    }]);
    let mut rig = Rig::open(cx, true, |c| {
        c.chat = Chat::snapshot(&snapshot(true, pending.clone()));
        c.queue
            .canonical
            .reconcile(Some(&pending), None, Some(true), &[]);
        if prior_empty {
            c.draft.clear();
        }
        c.set_pending_reply(Some(quote("DRAFT")));
    });
    rig.act(cx, Action::EditQueuedMessage("adm-1".into()));
    if let Some(tag) = edit_quote {
        rig.beta_mut(cx, |c| c.set_pending_reply(Some(quote(tag))));
    }
    rig.input(cx, edit_text, false);
    rig.close_beta(cx, true);
    rig.reopen_beta(cx, true, pending.clone());
    rig.beta_mut(cx, |c| {
        if prior_empty {
            assert_eq!(c.draft, edit_text);
            assert_eq!(c.pending_reply(), edit_quote.map(quote).as_ref());
            assert!(c.failed_submissions().is_empty());
        } else {
            assert_eq!(c.draft, "draft b");
            assert_eq!(c.pending_reply(), None);
            if edit_text.is_empty() && edit_quote.is_none() {
                assert!(c.failed_submissions().is_empty());
            } else {
                assert_eq!(c.failed_submissions().len(), 1);
                assert_eq!(c.failed_submissions()[0].text, edit_text);
                assert_eq!(c.failed_submissions()[0].reply_to, edit_quote.map(quote));
            }
        }
    });
    rig.assert_alpha_untouched(cx);
}

#[gpui::test]
fn close_during_edit_preserves_held_send(cx: &mut TestAppContext) {
    let mut rig = Rig::open(cx, false, |c| {
        c.draft = "held msg".into();
        c.set_send_gate(SendGate::Ask);
        c.send_with_reply(Some(quote("HELD")));
        assert_eq!(c.queue.held.sends.len(), 1);
        c.draft.clear();
        c.set_pending_reply(Some(quote("DRAFT")));
        c.queue.entries.push(QueuedPrompt {
            id: "edit".into(),
            text: "edit body".into(),
            attachments: Vec::new(),
            expanded: false,
            reply_to: Some(quote("EDIT")),
        });
    });
    rig.act(cx, Action::EditQueuedMessage("edit".into()));
    rig.close_beta(cx, false);
    rig.reopen_beta(cx, false, json!([]));
    rig.beta_mut(cx, |c| {
        assert_eq!(c.queue.entries[0].reply_to, Some(quote("EDIT")));
        assert_eq!(c.draft, "held msg");
        assert_eq!(c.pending_reply(), Some(&quote("HELD")));
        assert!(c.failed_submissions().is_empty());
    });
    rig.assert_alpha_untouched(cx);
}

#[gpui::test]
fn close_during_edit_canceled_edit_control(cx: &mut TestAppContext) {
    let mut rig = Rig::open(cx, false, |c| {
        c.queue.entries.push(QueuedPrompt {
            id: "edit".into(),
            text: "edit body".into(),
            attachments: Vec::new(),
            expanded: false,
            reply_to: Some(quote("EDIT")),
        });
        c.set_pending_reply(Some(quote("DRAFT")));
    });
    rig.act(cx, Action::EditQueuedMessage("edit".into()));
    rig.input(cx, "discard me", false);
    rig.act(cx, Action::CancelQueuedEdit);
    assert_eq!(rig.shown_reply(cx), Some(quote("DRAFT")));
    rig.close_beta(cx, false);
    rig.reopen_beta(cx, false, json!([]));
    rig.beta_mut(cx, |c| {
        assert_eq!(c.queue.entries[0].text, "edit body");
        assert_eq!(c.queue.entries[0].reply_to, Some(quote("EDIT")));
        assert_eq!(c.pending_reply(), None);
    });
    rig.assert_alpha_untouched(cx);
}

#[gpui::test]
fn close_during_edit_inactive_tab_isolation(cx: &mut TestAppContext) {
    let mut rig = Rig::open(cx, false, |c| {
        c.queue.entries.push(QueuedPrompt {
            id: "edit-b".into(),
            text: "inactive edit".into(),
            attachments: Vec::new(),
            expanded: false,
            reply_to: Some(quote("EDIT-B")),
        });
        c.set_pending_reply(Some(quote("DRAFT-B")));
    });
    rig.act(cx, Action::EditQueuedMessage("edit-b".into()));
    let beta_id = rig.beta_tab_id(cx);
    // Open a fresh active tab on beta in window B so beta stays inactive while the new tab is shown.
    let active_view = rig
        .second
        .update(cx, |ws, w, cx| {
            let vid = cx.update_global::<Pcg, _>(|g, _| {
                assert!(g.0.new_agent_tab("beta"));
                let vid = g.0.view_id;
                g.0.chat.id = "live-b2".into();
                g.0.chat.stored = "other-b".into();
                g.0.draft = "active draft".into();
                g.0.set_pending_reply(Some(quote("ACTIVE")));
                vid
            });
            open_window_live_session(ws, "beta", "other-b", w, cx);
            assert_eq!(displayed_view_id(ws), Some(vid));
            reply_glue::sync_active(ws, cx);
            assert!(ws.shell.tabs.iter().any(|t| t.id == beta_id));
            vid
        })
        .unwrap();
    cx.run_until_parked();
    rig.clear_all_sockets();
    rig.second
        .update(cx, |ws, w, cx| {
            ws.handle_shell_action(ShellAction::CloseTab(beta_id), w, cx);
        })
        .unwrap();
    cx.run_until_parked();
    let rpcs = rig.drain_beta();
    assert_eq!(
        rpcs.iter()
            .filter(|(_, m, _)| m == "session.detach")
            .count(),
        1
    );
    assert!(
        rpcs.iter().all(|(_, m, _)| matches!(
            m.as_str(),
            "session.detach"
                | "session.control.read"
                | "subagent.list"
                | "process.list"
                | "session.list"
                | "projects.tree"
                | "session.context_breakdown"
                | "config.get"
                | "approval.pending"
        )),
        "unexpected beta RPCs on inactive close: {rpcs:?}"
    );
    cx.read(|cx| {
        let c = &cx.global::<Pcg>().0;
        let active = &c.tabs[c.index_of(active_view).expect("active tab stays")];
        assert_eq!(active.draft, "active draft");
        assert_eq!(active.pending_reply(), Some(&quote("ACTIVE")));
    });
    assert_eq!(rig.shown_reply(cx), Some(quote("ACTIVE")));
    rig.assert_alpha_untouched(cx);
    rig.reopen_beta(cx, false, json!([]));
    rig.beta_mut(cx, |c| {
        assert_eq!(c.queue.entries[0].reply_to, Some(quote("EDIT-B")));
        assert_eq!(c.pending_reply(), None);
    });
    rig.assert_alpha_untouched(cx);
}

#[gpui::test]
fn close_during_edit_with_active_inflight_send(cx: &mut TestAppContext) {
    let mut rig = Rig::open(cx, false, |c| {
        c.queue.entries.push(QueuedPrompt {
            id: "edit".into(),
            text: "edit body".into(),
            attachments: Vec::new(),
            expanded: false,
            reply_to: Some(quote("EDIT")),
        });
        c.draft = "in flight".into();
        c.set_pending_reply(Some(quote("SEND")));
    });
    rig.input(cx, "in flight", true);
    let sent = rig.drain_beta();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].1, "prompt.submit");
    assert_eq!(sent[0].2["reply_to"], quote_json("SEND"));

    // Arm a new transient draft quote while the send is in flight, then edit "edit" and close.
    rig.beta_mut(cx, |c| {
        c.draft = "after send".into();
        c.set_pending_reply(Some(quote("DRAFT")));
    });
    rig.project_beta(cx);
    rig.act(cx, Action::EditQueuedMessage("edit".into()));
    rig.input(cx, "edit during send", false);
    rig.close_beta(cx, true);
    rig.reopen_beta(cx, true, json!([]));
    rig.beta_mut(cx, |c| {
        let edit = c.queue.entries.iter().find(|e| e.id == "edit").unwrap();
        assert_eq!(edit.text, "edit during send");
        assert_eq!(edit.reply_to, Some(quote("EDIT")));
        assert_eq!(c.draft, "after send");
        assert_eq!(c.pending_reply(), None);
    });
    rig.assert_alpha_untouched(cx);
}
