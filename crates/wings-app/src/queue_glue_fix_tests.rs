use gpui::{TestAppContext, VisualTestContext, WindowHandle};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_composer::ComposerInputEvent;
use wings_protocol::api::{Command, Event};
use wings_protocol::core::queue::BusyInputMode;
use wings_protocol::core::{Client, Phase};

use super::{drain_next_queued_shortcut, project_queued_messages};
use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{RuntimeOptions, install_test_guards};

fn canonical_workspace(
    cx: &mut TestAppContext,
) -> (
    WindowHandle<WingsWorkspace>,
    VisualTestContext,
    UnboundedReceiver<Command>,
) {
    install_test_guards();
    let (tx, mut rx) = unbounded_channel();
    let mut c = Client::new(tx);
    c.phase = Phase::Connecting;
    c.event(Event::Notification {
        method: "event".into(),
        params: serde_json::json!({
            "type": "gateway.ready",
            "payload": {"session_authority": true, "resumed_handshake": true},
        }),
    });
    c.phase = Phase::Online;
    c.tabs[0].chat.id = "sess-1".into();
    c.tabs[0].chat.stored = "sess-1".into();
    c.tabs[0].chat.epoch = "ep-1".into();
    c.tabs[0].chat.seq = 1;
    c.tabs[0].chat.generation = 4;
    c.tabs[0].chat.busy = true;
    c.tabs[0].chat.hold_supported = true;
    c.tabs[0].busy_input_mode = Some(BusyInputMode::Queue);
    while rx.try_recv().is_ok() {}
    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        cx.set_global(Pcg(c));
    });
    let win = cx.add_window(|w, cx| {
        let mut ws = WingsWorkspace::new_for_options(RuntimeOptions::default(), w, cx);
        ws.connection_mode = ConnectionMode::Connected;
        ws.project_client_now(cx);
        ws
    });
    let vcx = VisualTestContext::from_window(win.into(), cx);
    (win, vcx, rx)
}

fn drain_rpcs(rx: &mut UnboundedReceiver<Command>) -> Vec<(u64, String, serde_json::Value)> {
    let mut out = Vec::new();
    while let Ok(cmd) = rx.try_recv() {
        // Showing a chat reads its goal, loop and heartbeat once; that is not under test here.
        if let Command::Rpc { id, method, params } = cmd
            && method != "session.control.read"
        {
            out.push((id, method, params));
        }
    }
    out
}

#[gpui::test]
fn q6_q7_empty_enter_steers_server_head_idle_shortcut_resumes_and_projects_optimistic(
    cx: &mut TestAppContext,
) {
    let (win, mut vcx, mut rx) = canonical_workspace(cx);
    cx.update(|cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        c.event(Event::Notification {
            method: "event".into(),
            params: serde_json::json!({
                "type": "session.info",
                "session_id": "sess-1",
                "replay_epoch": "ep-1",
                "seq": 2,
                "payload": {
                    "queue_held": false,
                    "pending": [
                        {"admission_id": "a-1", "status": "queued", "text": "steer head", "controls": ["steer"]},
                    ],
                },
            }),
        });
    });
    let _ = drain_rpcs(&mut rx);

    // Busy empty Enter with server-only steerable row dispatches prompt.steer_queued.
    win.update(&mut vcx, |ws, _, cx| {
        ws.project_client_now(cx);
        assert!(ws.workspace.composer.queued_messages[0].is_server_owned);
        assert!(!ws.workspace.composer.queued_messages[0].is_optimistic);
        ws.composer_input.update(cx, |_, cx| {
            cx.emit(ComposerInputEvent::Submit(String::new()));
        });
    })
    .unwrap();
    let rpcs = drain_rpcs(&mut rx);
    assert!(
        rpcs.iter()
            .any(|(_, m, p)| m == "prompt.steer_queued" && p["admission_id"] == "a-1")
    );

    // Optimistic canonical submission projects with is_optimistic = true.
    cx.update(|cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        c.draft = "pending opt".into();
        assert!(c.queue_current_draft());
        let projected = project_queued_messages(&c.tabs[0]);
        assert_eq!(projected.len(), 2);
        assert!(projected[1].is_optimistic);
        assert!(projected[1].is_server_owned);
    });
    let _ = drain_rpcs(&mut rx);

    // Idle Cmd/Ctrl+Shift+K with held server row dispatches prompt.resume_queue, not prompt.submit.
    cx.update(|cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        c.tabs[0].chat.busy = false;
        c.tabs[0].chat.queue_held = true;
        c.tabs[0].chat.hold_supported = true;
        c.tabs[0].queue.parked = true;
    });
    win.update(&mut vcx, |ws, _, cx| {
        ws.project_client_now(cx);
        drain_next_queued_shortcut(ws, cx);
    })
    .unwrap();
    let rpcs = drain_rpcs(&mut rx);
    assert!(rpcs.iter().any(|(_, m, _)| m == "prompt.resume_queue"));
    assert!(rpcs.iter().all(|(_, m, _)| m != "prompt.submit"));
}

#[gpui::test]
fn q1_q4_clearing_or_queueing_newer_draft_promotes_failed_submission_without_sending(
    cx: &mut TestAppContext,
) {
    use wings_protocol::core::queue::FailedQueuedSubmission;
    use wings_protocol::core::{ReplyTo, ReplyToAuthor};

    let (win, mut vcx, mut rx) = canonical_workspace(cx);
    cx.update(|cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        c.tabs[0].draft = "newer".into();
        c.tabs[0]
            .queue
            .failed_submissions
            .push(FailedQueuedSubmission {
                text: "recovered old".into(),
                attachments: Vec::new(),
                reply_to: None,
            });
    });

    // Clearing the newer draft via composer edit promotes the held item without sending.
    win.update(&mut vcx, |ws, _, cx| {
        ws.workspace.composer.text = "newer".into();
        ws.composer_input.update(cx, |_, cx| {
            cx.emit(ComposerInputEvent::Changed(String::new()));
        });
    })
    .unwrap();
    win.update(&mut vcx, |ws, _, cx| {
        assert_eq!(ws.workspace.composer.text, "recovered old");
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.tabs[0].draft, "recovered old");
        assert!(c.tabs[0].failed_submissions().is_empty());
    })
    .unwrap();
    assert!(drain_rpcs(&mut rx).is_empty());

    // Queueing the current draft keeps the newly promoted failed submission in composer.
    cx.update(|cx| {
        cx.global_mut::<Pcg>().0.tabs[0]
            .queue
            .failed_submissions
            .push(FailedQueuedSubmission {
                text: "recovered next".into(),
                attachments: Vec::new(),
                reply_to: None,
            });
    });
    win.update(&mut vcx, |ws, _, cx| {
        super::queue_live_draft(ws, cx);
        assert_eq!(ws.workspace.composer.text, "recovered next");
    })
    .unwrap();
    let rpcs = drain_rpcs(&mut rx);
    assert_eq!(rpcs.len(), 1);
    assert_eq!(rpcs[0].1, "prompt.submit");
    assert_eq!(rpcs[0].2["text"], "recovered old");

    // An armed reply blocks automatic promotion when draft text is cleared.
    let reply = ReplyTo {
        author: ReplyToAuthor::User,
        excerpt: "quote".into(),
        message_id: Some("m-1".into()),
        row_id: None,
    };
    cx.update(|cx| {
        let tab = &mut cx.global_mut::<Pcg>().0.tabs[0];
        tab.set_pending_reply(Some(reply.clone()));
        tab.queue.failed_submissions.push(FailedQueuedSubmission {
            text: "held behind quote".into(),
            attachments: Vec::new(),
            reply_to: None,
        });
    });
    win.update(&mut vcx, |ws, _, cx| {
        ws.workspace.composer.pending_reply = Some(reply);
        ws.composer_input.update(cx, |_, cx| {
            cx.emit(ComposerInputEvent::Changed(String::new()));
        });
    })
    .unwrap();
    win.update(&mut vcx, |ws, _, cx| {
        assert!(ws.workspace.composer.text.is_empty());
        assert_eq!(cx.global::<Pcg>().0.tabs[0].failed_submissions().len(), 1);
    })
    .unwrap();
}

#[gpui::test]
fn typed_steer_across_turn_boundaries_and_pending_queue(cx: &mut TestAppContext) {
    use gpui::Focusable;
    use serde_json::json;

    let (win, mut v, mut rx) = canonical_workspace(cx);
    win.update(&mut v, |ws, w, cx| {
        w.activate_window();
        w.focus(&ws.composer_input.focus_handle(cx), cx);
        cx.global_mut::<Pcg>().0.tabs[0].busy_input_mode = None;
        ws.project_client_now(cx);
    })
    .unwrap();
    v.run_until_parked();
    let notifications = [
        ("start", "session.info", json!({"running":true})),
        ("stream", "message.delta", json!({"text":"partial"})),
        (
            "waiting",
            "session.info",
            json!({"pending":[
                {"admission_id":"prev", "status":"queued", "text":"earlier", "controls":["steer"]}
            ]}),
        ),
        ("ending", "message.delta", json!({"text":"tail"})),
        ("idle", "message.complete", json!({"text":"partial tail"})),
    ];
    for (i, (body, kind, payload)) in notifications.into_iter().enumerate() {
        win.update(&mut v, |ws, _, cx| {
            let c = &mut cx.global_mut::<Pcg>().0;
            if i == 1 {
                c.tabs[0].busy_input_mode = Some(BusyInputMode::Queue);
            }
            c.event(Event::Notification {
                method: "event".into(),
                params: json!({"type":kind,"session_id":"sess-1","replay_epoch":"ep-1",
                    "seq":i+2,"execution_generation":4,"payload":payload}),
            });
            assert_eq!(c.tabs[0].chat.busy, body != "idle", "{body}");
            ws.project_client_now(cx);
            if matches!(body, "waiting" | "idle") {
                assert_eq!(ws.workspace.composer.queued_messages.len(), 1);
            }
        })
        .unwrap();
        v.run_until_parked();
        v.simulate_input(&format!("/steer {body}"));
        v.simulate_keystrokes("enter");
        v.run_until_parked();
        let sent: Vec<_> = drain_rpcs(&mut rx)
            .into_iter()
            .filter(|(_, m, _)| m.starts_with("prompt.") || m == "session.steer")
            .collect();
        assert_eq!(sent.len(), 1, "{body} {sent:?}");
        let (id, method, params) = &sent[0];
        assert_eq!(params["session_id"], "sess-1");
        assert_eq!(params["text"], body);
        if body == "idle" {
            assert_eq!(method, "prompt.submit");
            assert_eq!(params["queued"], true);
            win.read_with(&v, |ws, cx| {
                let rows = &ws.workspace.composer.queued_messages;
                assert_eq!(rows.len(), 2);
                assert_eq!(rows[0].preview, "earlier");
                assert_eq!(rows[1].preview, body);
                assert!(ws.composer_input.read(cx).text().is_empty());
            })
            .unwrap();
            break;
        }
        assert_eq!(method, "session.steer");
        assert_eq!(params["execution_generation"], 4);
        win.update(&mut v, |ws, _, cx| {
            cx.global_mut::<Pcg>().0.event(Event::Result {
                id: *id,
                result: Ok(json!({"status":"queued","execution_generation":4})),
            });
            ws.project_client_now(cx);
            assert!(ws.composer_input.read(cx).text().is_empty());
        })
        .unwrap();
    }
}

#[gpui::test]
fn typed_steer_receipt_after_completion_queues_only_a_definite_refusal(cx: &mut TestAppContext) {
    use serde_json::json;

    for (busy, delivered) in [(false, None), (true, Some(false)), (true, None)] {
        let (win, mut v, mut rx) = canonical_workspace(cx);
        win.update(&mut v, |ws, w, cx| {
            w.activate_window();
            cx.global_mut::<Pcg>().0.tabs[0].chat.busy = busy;
            ws.project_client_now(cx);
            ws.focus_composer(w, cx);
        })
        .unwrap();
        v.run_until_parked();
        v.simulate_input("/steer next");
        v.simulate_keystrokes("enter");
        v.run_until_parked();
        let writes = |rx: &mut UnboundedReceiver<Command>| {
            drain_rpcs(rx)
                .into_iter()
                .filter(|(_, m, _)| {
                    m.starts_with("prompt.")
                        || matches!(m.as_str(), "session.steer" | "session.resume")
                })
                .collect::<Vec<_>>()
        };
        if busy {
            let sent = writes(&mut rx);
            assert_eq!(sent.len(), 1);
            assert_eq!(sent[0].1, "session.steer");
            win.update(&mut v, |ws, _, cx| {
                let c = &mut cx.global_mut::<Pcg>().0;
                c.event(Event::Notification {
                    method: "event".into(),
                    params: json!({"type":"message.complete", "session_id":"sess-1",
                        "replay_epoch":"ep-1", "seq":2,"execution_generation":4,
                        "payload":{"text":"done"}}),
                });
                assert!(!c.chat.busy);
                let mut receipt = json!({"status":"rejected"});
                if let Some(d) = delivered {
                    receipt["delivered"] = json!(d);
                }
                c.event(Event::Result {
                    id: sent[0].0,
                    result: Ok(receipt),
                });
                ws.project_client_now(cx);
            })
            .unwrap();
            v.run_until_parked();
        }
        let sent = writes(&mut rx);
        let ambiguous = busy && delivered.is_none();
        if ambiguous {
            assert!(sent.is_empty());
        } else {
            assert_eq!(sent.len(), 1);
            assert_eq!(sent[0].1, "prompt.submit");
            assert_eq!(sent[0].2["queued"], true);
            assert_eq!(sent[0].2["text"], "next");
        }
        win.update(&mut v, |ws, w, cx| {
            assert_eq!(
                ws.composer_input.read(cx).text(),
                if ambiguous { "/steer next" } else { "" }
            );
            w.remove_window();
        })
        .unwrap();
        v.run_until_parked();
    }
}

fn opening_queue_workspace(
    dir: &std::path::Path,
    cx: &mut TestAppContext,
) -> (
    WindowHandle<WingsWorkspace>,
    VisualTestContext,
    UnboundedReceiver<Command>,
) {
    use crate::workspace::draft_store::{DRAFTS_FILE_NAME, DraftStoreGlobal};
    use gpui::BorrowAppContext;
    use wings_protocol::api::Connection;
    install_test_guards();
    let (tx, mut rx) = unbounded_channel();
    let mut c = Client::new(tx);
    c.connect(Connection {
        url: "https://one.test".into(),
        token: "tok".into(),
        profile: "default".into(),
        oauth: false,
    });
    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        cx.set_global(Pcg(c));
        cx.set_global(DraftStoreGlobal::for_path(dir.join(DRAFTS_FILE_NAME)));
        crate::unsent_glue::start_at(dir.join("wings-unsent"), cx);
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Connecting(String::new()));
            g.0.event(Event::Connected);
            while rx.try_recv().is_ok() {}
            g.0.open_session("waiting");
        });
    });
    let win = cx.add_window(|w, cx| {
        let mut ws = WingsWorkspace::new_for_options(RuntimeOptions::default(), w, cx);
        ws.connection_mode = ConnectionMode::Connected;
        ws.project_client_now(cx);
        ws
    });
    let vcx = VisualTestContext::from_window(win.into(), cx);
    (win, vcx, rx)
}

#[gpui::test]
fn queue_live_draft_writes_opening_journal_before_clearing_draft(cx: &mut TestAppContext) {
    use crate::unsent_disk::tests::Dir;
    use crate::workspace::draft_store::{DRAFTS_FILE_NAME, DraftStore};
    let dir = Dir::new("queue-live-open");
    let (win, mut vcx, _rx) = opening_queue_workspace(&dir.0, cx);
    win.update(&mut vcx, |ws, _, cx| {
        ws.workspace.composer.text = "queued via shortcut".into();
        ws.flush_live_draft_now(cx);
        crate::unsent_glue::finish_writes(cx);
    })
    .unwrap();
    let drafts = || DraftStore::load_from(&dir.0.join(DRAFTS_FILE_NAME));
    assert_eq!(drafts().get("default:waiting"), Some("queued via shortcut"));
    win.update(&mut vcx, |ws, _, cx| {
        super::queue_live_draft(ws, cx);
    })
    .unwrap();
    // Without draining background writes, the journal row must already be on disk.
    let journal_files = std::fs::read_dir(dir.0.join("wings-unsent"))
        .unwrap()
        .flatten()
        .filter_map(|d| std::fs::read_dir(d.path()).ok())
        .flatten()
        .flatten()
        .filter(|f| f.path().extension().is_some_and(|e| e == "json"))
        .count();
    assert_eq!(
        journal_files, 1,
        "opening journal row not flushed synchronously"
    );
    assert_eq!(drafts().get("default:waiting"), None);
    cx.update(crate::unsent_glue::reset_for_test);
}

#[cfg(unix)]
#[gpui::test]
fn queue_live_draft_keeps_saved_draft_when_opening_journal_write_fails(cx: &mut TestAppContext) {
    use crate::unsent_disk::tests::Dir;
    use crate::workspace::draft_store::{DRAFTS_FILE_NAME, DraftStore};
    use std::os::unix::fs::PermissionsExt;
    let dir = Dir::new("queue-live-fail");
    let (win, mut vcx, _rx) = opening_queue_workspace(&dir.0, cx);
    win.update(&mut vcx, |ws, _, cx| {
        ws.workspace.composer.text = "keep me on failure".into();
        ws.flush_live_draft_now(cx);
        crate::unsent_glue::finish_writes(cx);
    })
    .unwrap();
    let sub = std::fs::read_dir(dir.0.join("wings-unsent"))
        .unwrap()
        .flatten()
        .find(|e| e.path().is_dir())
        .unwrap()
        .path();
    std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o500)).unwrap();
    win.update(&mut vcx, |ws, _, cx| {
        super::queue_live_draft(ws, cx);
        crate::unsent_glue::finish_writes(cx);
    })
    .unwrap();
    std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o700)).unwrap();
    let drafts = DraftStore::load_from(&dir.0.join(DRAFTS_FILE_NAME));
    assert_eq!(
        drafts.get("default:waiting"),
        Some("keep me on failure"),
        "saved draft must stay on disk when journal write fails"
    );
    cx.update(crate::unsent_glue::reset_for_test);
}
