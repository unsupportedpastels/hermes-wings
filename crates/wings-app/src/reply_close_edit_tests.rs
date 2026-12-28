//! Mounted close/reopen regression tests for closing a tab while editing a queued message.
//!
//! Verifies that `close_tab_clearing_reply` discards only the transient composer draft quote
//! (stashed in `queue.prior_reply` during an edit) while keeping the edited queued message's
//! own quote intact, and restores the exact slot when a close is declined.

use std::time::Duration;

use gpui::{Keystroke, TestAppContext, WindowHandle};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_composer::ComposerInputEvent;
use wings_composer::model::ComposerAction as Action;
use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::core::attachments::Local;
use wings_protocol::core::queue::{FailedQueuedSubmission, QueuedPrompt};
use wings_protocol::core::send_gate::SendGate;
use wings_protocol::core::{Attachment, Chat, Client, Phase, ReplyTo, ReplyToAuthor};
use wings_shell::model::ShellAction;
use wings_transcript::model::TranscriptAction;

use crate::fixture_loader::LoadedWorkspace;
use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
use crate::live_client::helpers::open_window_live_session;
use crate::secret_prompt_modal::close_tab;
use crate::workspace::ConnectionMode;
use crate::workspace::draft_store::displayed_view_id;
use crate::workspace_actions::reply_glue;
use crate::{RuntimeOptions, WingsWorkspace, install_test_guards};

fn quote(tag: &str) -> ReplyTo {
    ReplyTo {
        author: ReplyToAuthor::Assistant,
        excerpt: format!("excerpt-{tag}"),
        message_id: Some(format!("msg-{tag}")),
        row_id: None,
    }
}

fn quote_json(tag: &str) -> Value {
    json!({
        "author": "assistant",
        "excerpt": format!("excerpt-{tag}"),
        "message_id": format!("msg-{tag}"),
    })
}

fn stage_bytes(c: &mut Client, name: &str, data: &[u8]) -> Local {
    let sid = std::mem::take(&mut c.chat.id);
    let (tx, rx) = std::sync::mpsc::channel();
    c.stage_files(
        c.view_id,
        vec![Attachment::Bytes {
            name: name.into(),
            data: data.to_vec(),
        }],
        move || {
            let _ = tx.send(());
        },
    );
    rx.recv_timeout(Duration::from_secs(15)).unwrap();
    assert!(c.poll_files());
    assert!(!c.files.reading());
    c.chat.id = sid;
    c.files.items().last().unwrap().clone()
}

fn pop_bytes(c: &mut Client, name: &str, data: &[u8]) -> Local {
    let item = stage_bytes(c, name, data);
    let last = c.files.items().len() - 1;
    c.remove_file(last);
    item
}

fn agent_event(c: &mut Client, slot: u64, event: Event) {
    c.event(Event::Agent {
        slot,
        event: Box::new(event),
    });
}

fn handshake_beta(c: &mut Client) {
    let slot = c.agent_slot();
    agent_event(c, slot, Event::Connecting(String::new()));
    agent_event(
        c,
        slot,
        Event::Notification {
            method: "event".into(),
            params: json!({
                "type": "gateway.ready",
                "payload": {"session_authority": true, "resumed_handshake": true},
            }),
        },
    );
    agent_event(c, slot, Event::Connected);
}

fn snapshot(busy: bool, pending: Value) -> Value {
    json!({
        "session_id": "live-b",
        "stored_session_id": "shared",
        "subscription_id": "sub-b",
        "replay_epoch": "epoch",
        "last_sequence": 9,
        "revision": 3,
        "execution_generation": 7,
        "running": busy,
        "queue_held": false,
        "pending": pending,
        "messages": [
            {"role": "user", "content": "hello"},
            {"role": "assistant", "content": "answer"},
        ],
    })
}

struct Rig {
    first: WindowHandle<WingsWorkspace>,
    second: WindowHandle<WingsWorkspace>,
    view: u64,
    slot: u64,
    sockets: Vec<(&'static str, UnboundedReceiver<Command>)>,
    alpha_file_id: u64,
}

impl Rig {
    fn open(cx: &mut TestAppContext, busy: bool, seed: impl FnOnce(&mut Client)) -> Self {
        install_test_guards();
        let (tx, mut rx) = unbounded_channel();
        let mut client = Client::new(tx);
        // Inert channel only; no transport is started.
        client.connect(Connection {
            url: "http://127.0.0.1:1".into(),
            profile: "alpha".into(),
            token: "synthetic".into(),
            oauth: false,
        });
        client.event(Event::Connecting(String::new()));
        client.event(Event::Connected);
        let list_id = std::iter::from_fn(|| rx.try_recv().ok())
            .find_map(|cmd| match cmd {
                Command::Rpc { id, method, .. } if method == "profiles.list" => Some(id),
                _ => None,
            })
            .unwrap();
        let rows = ["alpha", "beta"].map(|name| {
            json!({
                "name": name,
                "canonical_session": null,
                "worker_session": null,
                "last_session": null,
            })
        });
        client.event(Event::Result {
            id: list_id,
            result: Ok(json!({"profiles": rows})),
        });
        while rx.try_recv().is_ok() {}
        assert!(client.new_agent_tab("beta"));
        let Ok(Command::Fork {
            commands: beta_rx, ..
        }) = rx.try_recv()
        else {
            panic!("missing beta fork channel");
        };
        handshake_beta(&mut client);
        assert_eq!(client.phase, Phase::Online);
        assert!(client.is_canonical_gateway());
        let mut sockets = vec![("beta", beta_rx), ("alpha", rx)];
        let slot = client.agent_slot();
        let view = client.tabs[1].view_id;

        // Seed sibling alpha tab (index 0, kept selected globally).
        assert!(client.select_silent(0));
        client.chat.id = "live-a".into();
        client.chat.stored = "shared".into();
        client.draft = "draft a".into();
        client.queue.parked = true;
        client.set_pending_reply(Some(quote("A")));
        let alpha_file = stage_bytes(&mut client, "same.txt", b"alpha-bytes");
        let alpha_file_id = alpha_file.id();
        client.queue.entries.push(QueuedPrompt {
            id: "row".into(),
            text: "alpha queued".into(),
            attachments: Vec::new(),
            expanded: false,
            reply_to: Some(quote("A-ROW")),
        });

        // Seed beta tab (index 1, displayed in window B).
        assert!(client.select_silent(1));
        client.chat = Chat::snapshot(&snapshot(busy, json!([])));
        client.draft = "draft b".into();
        client.queue.parked = true;
        seed(&mut client);
        assert!(client.select_silent(0));

        let opts = RuntimeOptions {
            state_preset: Some("empty".into()),
            ..Default::default()
        };
        cx.update(|cx| {
            register_globals(cx, opts.clone(), None);
            cx.set_global(Pcg(client));
        });
        let make_ws = |cx: &mut gpui::Context<WingsWorkspace>| {
            WingsWorkspace::from_loaded(
                LoadedWorkspace::empty(None),
                ConnectionMode::Connected,
                opts.clone(),
                cx,
            )
        };
        let first = cx.add_window(|_, cx| {
            let mut ws = make_ws(cx);
            ws.project_client_now(cx);
            reply_glue::sync_active(&mut ws, cx);
            ws
        });
        let second = cx.add_window(|w, cx| {
            let mut ws = make_ws(cx);
            open_window_live_session(&mut ws, "beta", "shared", w, cx);
            reply_glue::sync_active(&mut ws, cx);
            ws
        });
        for (_, sock_rx) in &mut sockets {
            while sock_rx.try_recv().is_ok() {}
        }
        let mut rig = Self {
            first,
            second,
            view,
            slot,
            sockets,
            alpha_file_id,
        };
        rig.project_beta(cx);
        rig.clear_all_sockets();
        rig.assert_alpha_untouched(cx);
        rig
    }

    fn drain_all(&mut self) -> Vec<(&'static str, u64, String, Value)> {
        let mut out = Vec::new();
        for (sock, rx) in &mut self.sockets {
            while let Ok(cmd) = rx.try_recv() {
                if let Command::Rpc { id, method, params } = cmd {
                    out.push((*sock, id, method, params));
                }
            }
        }
        out
    }

    fn drain_beta(&mut self) -> Vec<(u64, String, Value)> {
        self.drain_all()
            .into_iter()
            .map(|(sock, id, method, params)| {
                assert_eq!(sock, "beta", "unexpected {sock} RPC {method} {params}");
                (id, method, params)
            })
            .collect()
    }

    fn clear_all_sockets(&mut self) {
        for (_, rx) in &mut self.sockets {
            while rx.try_recv().is_ok() {}
        }
    }

    fn beta_mut<R>(&self, cx: &mut TestAppContext, f: impl FnOnce(&mut Client) -> R) -> R {
        cx.update(|cx| {
            let c = &mut cx.global_mut::<Pcg>().0;
            let idx = c.index_of(self.view).expect("beta tab open");
            assert!(c.select_silent(idx));
            let res = f(c);
            assert!(c.select_silent(0));
            res
        })
    }

    fn project_beta(&self, cx: &mut TestAppContext) {
        self.second
            .update(cx, |ws, _, cx| {
                let c = &mut cx.global_mut::<Pcg>().0;
                let idx = c.index_of(self.view).expect("beta tab open");
                assert!(c.select_silent(idx));
                ws.live.last_timeline_rev = None;
                ws.project_client_now(cx);
                let _ = cx.global_mut::<Pcg>().0.select_silent(0);
                reply_glue::sync_active(ws, cx);
                cx.notify();
            })
            .unwrap();
        cx.run_until_parked();
    }

    fn act(&self, cx: &mut TestAppContext, action: Action) {
        self.second
            .update(cx, |ws, w, cx| {
                assert_eq!(displayed_view_id(ws), Some(self.view));
                ws.handle_composer_action_in(action, w, cx);
                reply_glue::sync_active(ws, cx);
                assert_eq!(cx.global::<Pcg>().0.selected, 0);
            })
            .unwrap();
        cx.run_until_parked();
    }

    fn input(&self, cx: &mut TestAppContext, text: &str, submit: bool) {
        self.second
            .update(cx, |ws, _, cx| {
                ws.composer_input.update(cx, |i, cx| {
                    i.set_text(text, cx);
                    if submit {
                        cx.emit(ComposerInputEvent::Submit(text.into()));
                    } else {
                        cx.emit(ComposerInputEvent::Changed(text.into()));
                    }
                });
            })
            .unwrap();
        cx.run_until_parked();
    }

    fn shown_reply(&self, cx: &TestAppContext) -> Option<ReplyTo> {
        self.second
            .read_with(cx, |ws, _| ws.workspace.composer.pending_reply.clone())
            .unwrap()
    }

    fn beta_tab_id(&self, cx: &TestAppContext) -> String {
        self.second
            .read_with(cx, |ws, _| {
                ws.live
                    .tab_view_ids
                    .iter()
                    .find_map(|(id, &v)| (v == self.view).then(|| id.clone()))
                    .expect("beta tab id")
            })
            .unwrap()
    }

    fn close_beta(&mut self, cx: &mut TestAppContext, expect_modal: bool) {
        let id = self.beta_tab_id(cx);
        self.second
            .update(cx, |ws, w, cx| {
                assert_eq!(cx.global::<Pcg>().0.asks_to_close(self.view), expect_modal);
                ws.handle_shell_action(ShellAction::CloseTab(id), w, cx);
                assert_eq!(close_tab::asked(ws).len(), usize::from(expect_modal));
            })
            .unwrap();
        if expect_modal {
            cx.dispatch_keystroke(self.second.into(), Keystroke::parse("tab").unwrap());
            cx.dispatch_keystroke(self.second.into(), Keystroke::parse("enter").unwrap());
        }
        cx.run_until_parked();
        cx.read(|cx| {
            let c = &cx.global::<Pcg>().0;
            assert!(c.index_of(self.view).is_none(), "beta tab should close");
        });
        let rpcs = self.drain_beta();
        assert_eq!(
            rpcs.iter()
                .filter(|(_, m, _)| m == "session.detach")
                .count(),
            1,
            "expected one session.detach on close: {rpcs:?}"
        );
        assert!(
            rpcs.iter().all(|(_, m, _)| {
                !m.starts_with("prompt.")
                    && m != "session.interrupt"
                    && m != "file.attach"
                    && m != "image.attach_bytes"
            }),
            "unexpected close RPCs: {rpcs:?}"
        );
    }

    fn reopen_beta(&mut self, cx: &mut TestAppContext, busy: bool, pending: Value) {
        self.reopen_receipt(cx, busy, pending, None);
    }
    fn reopen_receipt(
        &mut self,
        cx: &mut TestAppContext,
        busy: bool,
        pending: Value,
        receipt: Option<(&str, &str)>,
    ) {
        let old_view = self.view;
        self.second
            .update(cx, |ws, w, cx| {
                ws.handle_shell_action(ShellAction::ReopenClosedTab, w, cx);
                let c = &mut cx.global_mut::<Pcg>().0;
                assert_eq!(c.profile(), "beta");
                assert_ne!(c.view_id, old_view);
                self.view = c.view_id;
                assert!(c.select_silent(0));
            })
            .unwrap();
        let mut resumed = 0usize;
        for _ in 0..4 {
            let rpcs = self.drain_beta();
            if rpcs.is_empty() {
                break;
            }
            for (id, method, params) in rpcs {
                match method.as_str() {
                    "session.resume" => {
                        assert_eq!(params["session_id"], "shared");
                        resumed += 1;
                        let mut snap = snapshot(busy, pending.clone());
                        if let Some((sid, text)) = receipt {
                            snap["messages"].as_array_mut().unwrap().push(json!({
                                "role": "user", "content": text,
                                "display_metadata": {"submission_id": sid}
                            }));
                        }
                        cx.update(|cx| {
                            agent_event(
                                &mut cx.global_mut::<Pcg>().0,
                                self.slot,
                                Event::Result {
                                    id,
                                    result: Ok(snap),
                                },
                            );
                        });
                    }
                    "session.control.read"
                    | "subagent.list"
                    | "process.list"
                    | "approval.pending"
                    | "session.list" => {}
                    "config.get" if params["key"] == "busy" => {}
                    other => panic!("unexpected reopen RPC {other}: {params}"),
                }
            }
        }
        assert_eq!(resumed, 1, "expected exactly one session.resume");
        self.project_beta(cx);
        let hydrate = self.drain_beta();
        assert!(
            hydrate.iter().all(|(_, m, _)| matches!(
                m.as_str(),
                "session.control.read" | "subagent.list" | "process.list" | "config.get"
            )),
            "unexpected post-reopen RPCs: {hydrate:?}"
        );
        self.second
            .update(cx, |ws, _, cx| reply_glue::sync_active_read(ws, cx))
            .unwrap();
    }

    fn assert_alpha_untouched(&self, cx: &TestAppContext) {
        cx.read(|cx| {
            let c = &cx.global::<Pcg>().0;
            assert_eq!(c.tabs[0].profile, "alpha");
            assert_eq!(c.tabs[0].draft, "draft a");
            assert_eq!(c.tabs[0].pending_reply(), Some(&quote("A")));
            assert_eq!(c.tabs[0].files.items().len(), 1);
            assert_eq!(c.tabs[0].files.items()[0].id(), self.alpha_file_id);
            assert_eq!(c.tabs[0].queue.entries[0].reply_to, Some(quote("A-ROW")));
        });
        self.first.read_with(cx, |_, _| ()).unwrap();
    }

    fn reply_ok(&self, cx: &mut TestAppContext, id: u64, value: Value) {
        cx.update(|cx| {
            agent_event(
                &mut cx.global_mut::<Pcg>().0,
                self.slot,
                Event::Result {
                    id,
                    result: Ok(value),
                },
            );
        });
    }
}

#[gpui::test]
fn close_during_local_edit_normal_preserves_quote_and_drops_draft_quote(cx: &mut TestAppContext) {
    run_local_edit_close_reopen(cx, false);
}

#[gpui::test]
fn close_during_local_edit_confirmed_preserves_quote_and_drops_draft_quote(
    cx: &mut TestAppContext,
) {
    run_local_edit_close_reopen(cx, true);
}

fn run_local_edit_close_reopen(cx: &mut TestAppContext, busy: bool) {
    let mut edit_id = 0u64;
    let mut next_id = 0u64;
    let mut draft_id = 0u64;
    let mut rig = Rig::open(cx, busy, |c| {
        let edit_file = pop_bytes(c, "same.txt", b"edit-bytes");
        let next_file = pop_bytes(c, "same.txt", b"next-bytes");
        let draft_file = stage_bytes(c, "same.txt", b"draft-bytes");
        (edit_id, next_id, draft_id) = (edit_file.id(), next_file.id(), draft_file.id());
        c.queue.entries.push(QueuedPrompt {
            id: "edit".into(),
            text: "edit body".into(),
            attachments: vec![edit_file],
            expanded: false,
            reply_to: Some(quote("EDIT")),
        });
        c.queue.entries.push(QueuedPrompt {
            id: "next".into(),
            text: "next body".into(),
            attachments: vec![next_file],
            expanded: false,
            reply_to: Some(quote("NEXT")),
        });
        c.set_pending_reply(Some(quote("DRAFT")));
    });
    assert_eq!(rig.shown_reply(cx), Some(quote("DRAFT")));
    rig.act(cx, Action::EditQueuedMessage("edit".into()));
    assert_eq!(rig.shown_reply(cx), Some(quote("EDIT")));
    rig.input(cx, "edit-updated", false);
    assert!(rig.drain_beta().is_empty());

    rig.close_beta(cx, busy);
    rig.reopen_beta(cx, false, json!([]));

    let shown = rig.shown_reply(cx);
    rig.beta_mut(cx, |c| {
            let edit_reply = c.queue.entries.iter().find(|e| e.id == "edit").and_then(|e| e.reply_to.clone());
            println!("reopened busy={busy}: edit.reply_to={edit_reply:?} tab.pending_reply={:?} shown_reply={shown:?}", c.pending_reply());
        });
    assert_eq!(shown, None, "busy={busy} revived draft quote");
    rig.beta_mut(cx, |c| {
        assert!(c.queue.parked);
        assert_eq!(c.queue.editing_id(), None);
        assert_eq!(c.draft, "draft b");
        assert_eq!(c.pending_reply(), None, "busy={busy} tab kept draft quote");
        assert_eq!(c.files.items().len(), 1);
        assert_eq!(c.files.items()[0].id(), draft_id);
        assert_eq!(c.files.items()[0].bytes(), b"draft-bytes");
        let edit = c.queue.entries.iter().find(|e| e.id == "edit").unwrap();
        assert_eq!(edit.text, "edit-updated");
        assert_eq!(edit.attachments[0].id(), edit_id);
        assert_eq!(edit.attachments[0].bytes(), b"edit-bytes");
        assert_eq!(
            edit.reply_to,
            Some(quote("EDIT")),
            "busy={busy} lost edit quote"
        );
        let next = c.queue.entries.iter().find(|e| e.id == "next").unwrap();
        assert_eq!(next.attachments[0].id(), next_id);
        assert_eq!(next.reply_to, Some(quote("NEXT")));
    });

    // Re-opening and canceling the edit exposes Q_EDIT and never resurfaces Q_DRAFT.
    rig.act(cx, Action::EditQueuedMessage("edit".into()));
    assert_eq!(rig.shown_reply(cx), Some(quote("EDIT")));
    rig.act(cx, Action::CancelQueuedEdit);
    assert_eq!(rig.shown_reply(cx), None);
    assert!(rig.drain_beta().is_empty());

    // Sending the reopened edited entry records its own reply_to and no extra RPCs.
    rig.act(cx, Action::SendQueuedNow("edit".into()));
    let up = rig.drain_beta();
    assert_eq!(up.len(), 1, "expected file.attach: {up:?}");
    assert_eq!(up[0].1, "file.attach");
    rig.reply_ok(
        cx,
        up[0].0,
        json!({"attached": true, "ref_text": "@file:edit", "session_id": "live-b"}),
    );
    let sent = rig.drain_beta();
    assert_eq!(sent.len(), 1, "expected prompt.submit: {sent:?}");
    assert_eq!(sent[0].1, "prompt.submit");
    assert_eq!(sent[0].2["submission_id"], "edit");
    assert_eq!(sent[0].2["text"], "@file:edit\n\nedit-updated");
    assert_eq!(sent[0].2["reply_to"], quote_json("EDIT"));
    rig.reply_ok(cx, sent[0].0, json!({"status": "cancelled"}));
    let _ = rig.drain_beta();

    // Submitting the restored draft must omit reply_to (discarded draft quote never sent).
    rig.beta_mut(cx, |c| {
        c.chat.busy = false;
        c.queue.parked = true;
        c.remove_file(0);
    });
    rig.project_beta(cx);
    let _ = rig.drain_beta();
    rig.input(cx, "draft b", true);
    let draft_rpc = rig.drain_beta();
    assert_eq!(draft_rpc.len(), 1, "expected draft submit: {draft_rpc:?}");
    assert_eq!(draft_rpc[0].1, "prompt.submit");
    assert_eq!(draft_rpc[0].2["text"], "draft b");
    assert!(draft_rpc[0].2.get("reply_to").is_none());
    rig.assert_alpha_untouched(cx);
}

#[gpui::test]
fn close_during_local_edit_direct_unquoted_row_drops_draft_quote(cx: &mut TestAppContext) {
    run_direct_one_sided(cx, None, Some("DRAFT"));
}

#[gpui::test]
fn close_during_local_edit_direct_quoted_row_keeps_quote_without_draft_quote(
    cx: &mut TestAppContext,
) {
    run_direct_one_sided(cx, Some("EDIT"), None);
}

fn run_direct_one_sided(cx: &mut TestAppContext, row_q: Option<&str>, draft_q: Option<&str>) {
    let mut rig = Rig::open(cx, false, |c| {
        c.queue.entries.push(QueuedPrompt {
            id: "edit".into(),
            text: "body".into(),
            attachments: Vec::new(),
            expanded: false,
            reply_to: row_q.map(quote),
        });
        c.set_pending_reply(draft_q.map(quote));
    });
    rig.act(cx, Action::EditQueuedMessage("edit".into()));
    cx.update(|cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        reply_glue::close_tab_clearing_reply(c, u64::MAX, false);
        reply_glue::close_tab_clearing_reply(c, rig.view, false);
        assert!(c.index_of(rig.view).is_none());
        assert!(c.open_session_in_new_tab("beta", "shared"));
        let idx = c.selected;
        let reopened = &c.tabs[idx];
        assert_eq!(reopened.pending_reply(), None);
        assert_eq!(reopened.queue.entries[0].reply_to, row_q.map(quote));
        assert_eq!(reopened.draft, "draft b");
        assert!(c.select_silent(0));
    });
    let rpcs = rig.drain_beta();
    assert_eq!(
        rpcs.iter().map(|(_, m, _)| m.as_str()).collect::<Vec<_>>(),
        vec!["session.detach", "session.resume"]
    );
    rig.assert_alpha_untouched(cx);
}

#[path = "reply_close_edit_cases_tests.rs"]
mod cases;

#[gpui::test]
fn quoted_recovery_late_receipt_behind_an_edit(cx: &mut TestAppContext) {
    quoted_recovery(cx, true, true);
}

#[gpui::test]
fn quoted_recovery_late_receipt_without_edit(cx: &mut TestAppContext) {
    quoted_recovery(cx, false, true);
}

#[gpui::test]
fn quoted_recovery_retry_without_receipt(cx: &mut TestAppContext) {
    quoted_recovery(cx, false, false);
}

#[gpui::test]
fn quoted_recovery_retry_after_closing_an_edit(cx: &mut TestAppContext) {
    quoted_recovery(cx, true, false);
}

fn quoted_recovery(cx: &mut TestAppContext, editing: bool, delivered: bool) {
    let mut rig = Rig::open(cx, false, |c| {
        c.draft = "cobalt".into();
        c.set_pending_reply(Some(quote("DIRECT")));
    });
    rig.input(cx, "cobalt", true);
    let first = rig.drain_beta();
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].1, "prompt.submit");
    let sid = first[0].2["submission_id"].as_str().unwrap();
    assert!(!sid.is_empty());
    assert_eq!(
        first[0].2,
        json!({
            "profile":"beta", "session_id":"live-b", "submission_id":sid,
            "text":"cobalt", "reply_to":quote_json("DIRECT")
        })
    );
    let slot = rig.slot;
    cx.update(|cx| {
        agent_event(
            &mut cx.global_mut::<Pcg>().0,
            slot,
            Event::Notification {
                method: "event".into(),
                params: json!({"session_id":"live-b","type":"session.replay_gap","payload":{}}),
            },
        )
    });
    let before = rig.drain_beta();
    let res = before
        .iter()
        .find(|(_, m, _)| m == "session.resume")
        .unwrap_or_else(|| panic!("gap RPCs: {before:?}"));
    assert!(!before.iter().any(|(_, m, _)| m == "prompt.submit"));
    let mut resumed = snapshot(false, json!([]));
    resumed["replay_epoch"] = json!("gap");
    rig.reply_ok(cx, res.0, resumed);
    rig.beta_mut(cx, |c| {
        assert_eq!(c.draft, "cobalt");
        assert_eq!(c.pending_reply(), Some(&quote("DIRECT")));
        if editing {
            c.queue.entries.push(QueuedPrompt {
                id: "row".into(),
                text: "other".into(),
                reply_to: Some(quote("ROW")),
                ..Default::default()
            });
            c.queue.parked = true;
        }
    });
    rig.project_beta(cx);
    if editing {
        rig.act(cx, Action::EditQueuedMessage("row".into()));
        assert_eq!(rig.shown_reply(cx), Some(quote("ROW")));
    }
    assert!(
        !rig.drain_beta()
            .iter()
            .any(|(_, m, _)| m == "prompt.submit")
    );
    let modal = cx.read(|cx| cx.global::<Pcg>().0.asks_to_close(rig.view));
    rig.close_beta(cx, modal);
    rig.reopen_receipt(cx, false, json!([]), delivered.then_some((sid, "cobalt")));
    rig.assert_alpha_untouched(cx);
    let draft = rig.beta_mut(cx, |c| {
        if editing {
            assert_eq!(c.queue.entries.len(), 1);
            assert_eq!(c.queue.entries[0].reply_to, Some(quote("ROW")));
            assert_eq!(c.queue.entries[0].text, "other");
        }
        assert!(c.pending_reply().is_none());
        c.draft.clone()
    });
    // Try sending whatever survived through the window that actually reopened it.
    if !draft.is_empty() {
        rig.input(cx, &draft, true);
    }
    let sends = rig.drain_beta();
    assert_eq!(draft, if delivered { "" } else { "cobalt" });
    assert_eq!(sends.len(), usize::from(!delivered));
    if !delivered {
        assert_eq!(sends[0].1, "prompt.submit");
        assert_eq!(
            sends[0].2,
            json!({
                "profile":"beta", "session_id":"live-b", "submission_id":sid, "text":"cobalt"
            })
        );
    }
    rig.assert_alpha_untouched(cx);
}
