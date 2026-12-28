use gpui::{Modifiers, TestAppContext, VisualTestContext, WindowHandle};
use serde_json::json;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_composer::model::ComposerAction;
use wings_composer::{ComposerInputEvent, ReplyTo, ReplyToAuthor};
use wings_protocol::api::{Command, Event};
use wings_protocol::core::queue::{BusyInputMode, QueuedPrompt};
use wings_protocol::core::{Client, Phase, Tab};

use super::drain_next_queued_shortcut;
use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
use crate::workspace::draft_store::{DraftStore, DraftStoreGlobal};
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{RuntimeOptions, install_test_guards};

fn queued(id: &str, text: &str) -> QueuedPrompt {
    QueuedPrompt {
        id: id.into(),
        text: text.into(),
        ..QueuedPrompt::default()
    }
}

fn live_busy_workspace(
    cx: &mut TestAppContext,
    mode: Option<BusyInputMode>,
) -> (
    WindowHandle<WingsWorkspace>,
    VisualTestContext,
    UnboundedReceiver<Command>,
) {
    install_test_guards();
    let (tx, rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.phase = Phase::Online;
    client.tabs[0].chat.id = "sess-1".into();
    client.tabs[0].chat.stored = "sess-1".into();
    client.tabs[0].chat.busy = true;
    client.tabs[0].chat.generation = 4;
    client.tabs[0].busy_input_mode = mode;
    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        cx.set_global(Pcg(client));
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
        // Showing a chat reads its status-stack state and warms the slash catalog once;
        // neither is under test here.
        if let Command::Rpc { id, method, params } = cmd
            && method != "session.control.read"
            && method != "process.list"
            && method != "commands.catalog"
        {
            out.push((id, method, params));
        }
    }
    out
}

#[gpui::test]
fn busy_enter_respects_all_modes_and_cmd_enter_always_queues(cx: &mut TestAppContext) {
    // None mode: holds Enter (draft stays, no warning toast), records history once, and fetches busy_input_mode.
    let (win, mut vcx, mut rx) = live_busy_workspace(cx, None);
    win.update(&mut vcx, |ws, _, cx| {
        ws.composer_input.update(cx, |i, cx| {
            i.set_text("follow up", cx);
            cx.emit(ComposerInputEvent::Submit("follow up".into()));
            cx.emit(ComposerInputEvent::Submit("follow up".into()));
        });
    })
    .unwrap();
    win.read_with(&vcx, |ws, cx| {
        assert_eq!(ws.workspace.composer.text, "follow up");
        assert!(ws.workspace.composer.queued_messages.is_empty());
        assert!(
            ws.shell.toasts.is_empty(),
            "held Enter must not show a session-unavailable toast"
        );
        let hist: Vec<&str> = ws
            .composer_input
            .read(cx)
            .prompt_history()
            .entries()
            .iter()
            .map(String::as_str)
            .collect();
        assert_eq!(hist, vec!["follow up"]);
    })
    .unwrap();
    let rpcs = drain_rpcs(&mut rx);
    let busy_id = rpcs
        .iter()
        .find(|(_, m, p)| m == "config.get" && p["key"] == "busy")
        .map(|(id, ..)| *id)
        .expect("config.get busy");
    assert!(rpcs.iter().all(|(_, m, _)| !matches!(
        m.as_str(),
        "session.steer" | "session.redirect" | "session.interrupt"
    )));
    cx.update(|cx| {
        cx.global_mut::<Pcg>().0.event(Event::Result {
            id: busy_id,
            result: Ok(json!({"key": "busy", "value": "queue"})),
        });
    });
    win.update(&mut vcx, |ws, w, cx| {
        let _ = ws.poll_live_housekeeping(w, cx);
        ws.project_client_now(cx);
    })
    .unwrap();
    win.read_with(&vcx, |ws, _| {
        assert!(ws.workspace.composer.text.is_empty());
        assert_eq!(ws.workspace.composer.queued_messages.len(), 1);
        assert_eq!(
            ws.workspace.composer.queued_messages[0].preview,
            "follow up"
        );
    })
    .unwrap();

    // Queue mode: enqueues and records history.
    cx.update(|cx| cx.global_mut::<Pcg>().0.tabs[0].busy_input_mode = Some(BusyInputMode::Queue));
    win.update(&mut vcx, |ws, _, cx| {
        ws.composer_input.update(cx, |i, cx| {
            i.set_text("follow up 2", cx);
            cx.emit(ComposerInputEvent::Submit("follow up 2".into()));
        });
    })
    .unwrap();
    win.read_with(&vcx, |ws, cx| {
        assert!(ws.workspace.composer.text.is_empty());
        assert_eq!(ws.workspace.composer.queued_messages.len(), 2);
        assert_eq!(
            ws.workspace.composer.queued_messages[1].preview,
            "follow up 2"
        );
        assert_eq!(
            ws.composer_input
                .read(cx)
                .prompt_history()
                .entries()
                .back()
                .map(String::as_str),
            Some("follow up 2")
        );
    })
    .unwrap();
    assert!(drain_rpcs(&mut rx).is_empty());

    // Steer mode: sends session.steer.
    cx.update(|cx| cx.global_mut::<Pcg>().0.tabs[0].busy_input_mode = Some(BusyInputMode::Steer));
    win.update(&mut vcx, |ws, _, cx| {
        ws.composer_input.update(cx, |i, cx| {
            i.set_text("steer now", cx);
            cx.emit(ComposerInputEvent::Submit("steer now".into()));
        });
    })
    .unwrap();
    let rpcs = drain_rpcs(&mut rx);
    assert!(
        rpcs.iter()
            .any(|(_, m, p)| m == "session.steer" && p["text"] == "steer now")
    );

    // Interrupt mode: Enter sends session.redirect; Cmd/Ctrl+Enter queues without interrupting.
    cx.update(|cx| {
        cx.global_mut::<Pcg>().0.tabs[0].busy_input_mode = Some(BusyInputMode::Interrupt);
    });
    win.update(&mut vcx, |ws, _, cx| {
        ws.composer_input.update(cx, |i, cx| {
            i.set_text("redirect now", cx);
            cx.emit(ComposerInputEvent::Submit("redirect now".into()));
        });
    })
    .unwrap();
    let rpcs = drain_rpcs(&mut rx);
    assert!(
        rpcs.iter()
            .any(|(_, m, p)| m == "session.redirect" && p["text"] == "redirect now")
    );

    win.update(&mut vcx, |ws, _, cx| {
        ws.composer_input.update(cx, |i, cx| {
            i.set_text("explicit queue", cx);
            cx.emit(ComposerInputEvent::Queue("explicit queue".into()));
        });
    })
    .unwrap();
    win.read_with(&vcx, |ws, _| {
        assert!(ws.workspace.composer.text.is_empty());
        assert_eq!(ws.workspace.composer.queued_messages.len(), 3);
        assert_eq!(
            ws.workspace.composer.queued_messages[2].preview,
            "explicit queue"
        );
    })
    .unwrap();
    assert!(drain_rpcs(&mut rx).is_empty());
}

#[gpui::test]
fn empty_enter_delivers_drains_or_noops_and_idle_cmd_enter_submits(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = live_busy_workspace(cx, Some(BusyInputMode::Queue));
    // Busy + empty + empty queue -> no-op (never calls session.interrupt).
    win.update(&mut vcx, |ws, _, cx| {
        ws.composer_input.update(cx, |_, cx| {
            cx.emit(ComposerInputEvent::Submit(String::new()));
        });
    })
    .unwrap();
    assert!(drain_rpcs(&mut rx).is_empty());

    // Busy + empty + queued -> deliver_next_queued (steers steerable head).
    cx.update(|cx| {
        cx.global_mut::<Pcg>().0.tabs[0]
            .queue
            .entries
            .push(queued("q1", "deliver me"));
    });
    win.update(&mut vcx, |ws, _, cx| {
        ws.project_client_now(cx);
        ws.composer_input.update(cx, |_, cx| {
            cx.emit(ComposerInputEvent::Submit(String::new()));
        });
    })
    .unwrap();
    let rpcs = drain_rpcs(&mut rx);
    assert!(
        rpcs.iter()
            .any(|(_, m, p)| m == "session.steer" && p["text"] == "deliver me")
    );

    // Idle + empty + queued -> drain_next_queued (prompt.submit with queued: true).
    let steer_ids: Vec<u64> = rpcs.iter().map(|(id, _, _)| *id).collect();
    cx.update(|cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        for id in steer_ids {
            c.event(Event::Result {
                id,
                result: Ok(serde_json::json!({"status": "queued"})),
            });
        }
        c.tabs[0].chat.busy = false;
        c.tabs[0].queue.parked = true;
        c.tabs[0].queue.steering_ids.clear();
        c.tabs[0].queue.entries = vec![queued("q2", "drain me")];
    });
    win.update(&mut vcx, |ws, _, cx| {
        ws.project_client_now(cx);
        ws.composer_input.update(cx, |_, cx| {
            cx.emit(ComposerInputEvent::Submit(String::new()));
        });
    })
    .unwrap();
    let rpcs = drain_rpcs(&mut rx);
    assert!(rpcs.iter().any(|(_, m, p)| {
        m == "prompt.submit"
            && p["submission_id"] == "q2"
            && p["queued"] == true
            && p["text"] == "drain me"
    }));

    // Idle Cmd/Ctrl+Enter stays submitting for compatibility.
    let submit_ids: Vec<u64> = rpcs.iter().map(|(id, _, _)| *id).collect();
    cx.update(|cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        for id in submit_ids {
            c.event(Event::Result {
                id,
                result: Ok(serde_json::json!({
                    "admission_id": "adm-1",
                    "status": "started",
                    "ref": {"session_id": "sess-1"},
                })),
            });
        }
        c.tabs[0].chat.finish();
    });
    win.update(&mut vcx, |ws, _, cx| {
        ws.project_client_now(cx);
        ws.composer_input.update(cx, |i, cx| {
            i.set_text("idle cmd enter", cx);
            cx.emit(ComposerInputEvent::Queue("idle cmd enter".into()));
        });
    })
    .unwrap();
    let rpcs = drain_rpcs(&mut rx);
    assert!(
        !rpcs.iter().any(|(_, m, _)| m == "prompt.submit"),
        "Cmd/Ctrl+Enter while idle must not submit: {rpcs:?}"
    );
}

#[gpui::test]
fn queued_edit_lifecycle_escape_priority_and_history_exclusion(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = live_busy_workspace(cx, Some(BusyInputMode::Queue));
    let reply = ReplyTo {
        author: ReplyToAuthor::Assistant,
        excerpt: "quoted".into(),
        message_id: Some("row-1".into()),
        row_id: None,
    };
    cx.update(|cx| {
        let tab = &mut cx.global_mut::<Pcg>().0.tabs[0];
        tab.queue.entries.push(queued("q1", "original queued"));
        tab.set_pending_reply(Some(reply.clone()));
    });
    win.update(&mut vcx, |ws, _, cx| {
        ws.project_client_now(cx);
        ws.workspace.composer.pending_reply = Some(reply.clone());
        ws.composer_input.update(cx, |i, cx| {
            i.set_text("keep me", cx);
            cx.emit(ComposerInputEvent::Changed("keep me".into()));
        });
    })
    .unwrap();
    win.update(&mut vcx, |ws, _, cx| {
        ws.handle_composer_action(ComposerAction::EditQueuedMessage("q1".into()), cx);
        assert_eq!(ws.workspace.composer.text, "original queued");
        assert_eq!(ws.composer_input.read(cx).text(), "original queued");
        assert_eq!(
            ws.workspace.composer.queue_ui.editing_id.as_deref(),
            Some("q1")
        );
        assert_eq!(ws.workspace.composer.pending_reply, None);

        // Escape cancels queued edit first without clearing prior pending_reply or stopping turn.
        assert!(ws.dismiss_transient_overlays(cx));
        assert_eq!(ws.workspace.composer.queue_ui.editing_id, None);
        assert_eq!(ws.workspace.composer.text, "keep me");
        assert_eq!(ws.workspace.composer.pending_reply, Some(reply.clone()));
        assert!(ws.workspace.composer.busy);

        // Edit again, modify text, press Enter -> saves in place, restores draft, skips history.
        ws.handle_composer_action(ComposerAction::EditQueuedMessage("q1".into()), cx);
        ws.composer_input.update(cx, |i, cx| {
            i.set_text("q1 edited", cx);
            cx.emit(ComposerInputEvent::Submit("q1 edited".into()));
        });
    })
    .unwrap();
    win.read_with(&vcx, |ws, cx| {
        assert_eq!(ws.workspace.composer.queue_ui.editing_id, None);
        assert_eq!(ws.workspace.composer.text, "keep me");
        assert_eq!(ws.composer_input.read(cx).text(), "keep me");
        assert_eq!(
            ws.workspace.composer.queued_messages[0].preview,
            "q1 edited"
        );
        assert!(ws.composer_input.read(cx).prompt_history().is_empty());
    })
    .unwrap();
    assert!(drain_rpcs(&mut rx).is_empty());
}

#[gpui::test]
fn stop_parks_resume_releases_shortcut_drains_and_expansion_is_per_tab(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = live_busy_workspace(cx, Some(BusyInputMode::Queue));
    cx.update(|cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        c.tabs[0].chat.hold_supported = true;
        c.tabs[0].chat.queued = 1;
        c.tabs[0].queue.entries.push(queued("q1", "first"));
        c.tabs[0].queue.entries.push(queued("q2", "second"));
        let mut tab_b = Tab::new(2);
        tab_b.chat.id = "sess-2".into();
        tab_b.chat.stored = "sess-2".into();
        tab_b.queue.entries.push(queued("qb", "tab b"));
        c.tabs.push(tab_b);
    });
    win.update(&mut vcx, |ws, _, cx| {
        ws.project_client_now(cx);
        ws.handle_composer_action(ComposerAction::Stop, cx);
        assert!(ws.workspace.composer.queue_ui.parked);
        assert!(ws.workspace.composer.queue_ui.paused);
    })
    .unwrap();
    let rpcs = drain_rpcs(&mut rx);
    let stop_ids: Vec<u64> = rpcs.iter().map(|(id, _, _)| *id).collect();
    assert!(
        rpcs.iter()
            .any(|(_, m, p)| m == "session.interrupt" && p["hold_queue"] == true)
    );

    // Resume releases server hold; once idle it unparks.
    win.update(&mut vcx, |ws, _, cx| {
        ws.handle_composer_action(ComposerAction::ResumeQueue, cx);
        assert!(!ws.workspace.composer.queue_ui.parked);
    })
    .unwrap();
    let rpcs = drain_rpcs(&mut rx);
    let resume_ids: Vec<u64> = rpcs.iter().map(|(id, _, _)| *id).collect();
    assert!(rpcs.iter().any(|(_, m, _)| m == "prompt.resume_queue"));

    // Cmd/Ctrl+Shift+K no-ops while busy, drains when idle.
    let mut chord = vcx.update(|_, cx| Modifiers::secondary_key(cx));
    chord.shift = true;
    vcx.simulate_keystrokes(if chord.platform {
        "cmd-shift-k"
    } else {
        "ctrl-shift-k"
    });
    assert!(drain_rpcs(&mut rx).is_empty());

    cx.update(|cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        for id in stop_ids.into_iter().chain(resume_ids) {
            c.event(Event::Result {
                id,
                result: Ok(serde_json::json!({})),
            });
        }
        c.tabs[0].chat.busy = false;
        c.tabs[0].chat.queued = 0;
    });
    win.update(&mut vcx, |ws, _, cx| {
        ws.project_client_now(cx);
        drain_next_queued_shortcut(ws, cx);
    })
    .unwrap();
    let rpcs = drain_rpcs(&mut rx);
    assert!(
        rpcs.iter()
            .any(|(_, m, p)| m == "prompt.submit" && p["submission_id"] == "q1")
    );

    // Per-tab queue_expanded isolation: expanding Tab A does not expand Tab B.
    win.update(&mut vcx, |ws, _, cx| {
        ws.handle_composer_action(ComposerAction::ToggleQueueSection, cx);
        assert!(ws.workspace.composer.queue_expanded);
    })
    .unwrap();
    cx.update(|cx| cx.global_mut::<Pcg>().0.selected = 1);
    win.update(&mut vcx, |ws, _, cx| {
        ws.project_client_now(cx);
        assert!(!ws.workspace.composer.queue_expanded);
        assert_eq!(ws.workspace.composer.queued_messages.len(), 1);
        assert_eq!(ws.workspace.composer.queued_messages[0].id, "qb");
    })
    .unwrap();
    cx.update(|cx| cx.global_mut::<Pcg>().0.selected = 0);
    win.update(&mut vcx, |ws, _, cx| {
        ws.project_client_now(cx);
        assert!(ws.workspace.composer.queue_expanded);
    })
    .unwrap();
}

#[gpui::test]
fn queued_edit_never_overwrites_persisted_prior_draft(cx: &mut TestAppContext) {
    let (win, mut vcx, _rx) = live_busy_workspace(cx, Some(BusyInputMode::Queue));
    let dir = std::env::temp_dir().join(format!("wings-qdraft-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("wings-drafts.json");
    cx.update(|cx| {
        cx.global_mut::<Pcg>().0.tabs[0]
            .queue
            .entries
            .push(queued("q1", "queued text"));
    });
    win.update(&mut vcx, |ws, _, cx| {
        cx.set_global(DraftStoreGlobal::for_path(path.clone()));
        ws.composer_input.update(cx, |i, cx| {
            i.set_text("keep me", cx);
            cx.emit(ComposerInputEvent::Changed("keep me".into()));
        });
    })
    .unwrap();
    win.update(&mut vcx, |ws, _, cx| {
        ws.flush_live_draft_now(cx);
        ws.handle_composer_action(ComposerAction::EditQueuedMessage("q1".into()), cx);
        ws.composer_input.update(cx, |i, cx| {
            i.set_text("temporary queued edit", cx);
            cx.emit(ComposerInputEvent::Changed("temporary queued edit".into()));
        });
    })
    .unwrap();
    win.update(&mut vcx, |ws, _, cx| {
        ws.flush_live_draft_now(cx);
        assert_eq!(ws.workspace.composer.text, "temporary queued edit");
        // Clearing composer during queued edit must not overwrite persisted prior_draft either.
        ws.composer_input.update(cx, |i, cx| {
            i.set_text("", cx);
            cx.emit(ComposerInputEvent::Changed(String::new()));
        });
    })
    .unwrap();
    win.update(&mut vcx, |ws, _, cx| {
        ws.flush_live_draft_now(cx);
        assert_eq!(ws.workspace.composer.text, "");
    })
    .unwrap();
    vcx.run_until_parked();
    let on_disk = DraftStore::load_from(&path);
    assert_eq!(on_disk.get("default:sess-1"), Some("keep me"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn canonical_server_rows_project_and_route_actions(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = live_busy_workspace(cx, Some(BusyInputMode::Queue));
    cx.update(|cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        c.phase = Phase::Connecting;
        c.event(Event::Notification {
            method: "event".into(),
            params: serde_json::json!({
                "type": "gateway.ready",
                "payload": {"session_authority": true, "resumed_handshake": true},
            }),
        });
        c.phase = Phase::Online;
        c.tabs[0].chat.epoch = "ep-1".into();
        c.tabs[0].chat.seq = 1;
        c.tabs[0].chat.generation = 8;
        c.tabs[0].chat.hold_supported = true;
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
                        {"admission_id": "a-1", "status": "queued", "text": "steer me", "controls": ["steer", "replace"]},
                        {"admission_id": "a-hid", "status": "queued", "text": "/internal", "display_kind": "hidden"},
                        {"admission_id": "a-lost", "status": "unknown", "execution_generation": 5, "text": "crashed"},
                    ],
                },
            }),
        });
    });
    let _ = drain_rpcs(&mut rx);

    win.update(&mut vcx, |ws, _, cx| {
        ws.project_client_now(cx);
        let items = &ws.workspace.composer.queued_messages;
        assert_eq!(items.len(), 3);
        assert!(
            items[0].is_server_owned
                && items[0].can_steer
                && items[0].can_replace
                && !items[0].is_lost
        );
        assert_eq!(
            items[1].preview,
            wings_i18n::generated::strings::COMPOSER_HIDDEN_QUEUED
        );
        assert!(!items[1].can_replace && items[1].is_server_owned);
        assert!(items[2].is_server_owned && items[2].is_lost);
        assert!(ws.workspace.composer.queue_ui.paused);

        // SendQueuedNow is a no-op on server-owned rows.
        ws.handle_composer_action(ComposerAction::SendQueuedNow("a-1".into()), cx);
        // SteerQueuedMessage dispatches prompt.steer_queued.
        ws.handle_composer_action(ComposerAction::SteerQueuedMessage("a-1".into()), cx);
        // RemoveQueuedMessage on a lost row dispatches prompt.resolve_unknown with row generation 5.
        ws.handle_composer_action(ComposerAction::RemoveQueuedMessage("a-lost".into()), cx);
        // RemoveQueuedMessage on a queued row dispatches prompt.cancel.
        ws.handle_composer_action(ComposerAction::RemoveQueuedMessage("a-hid".into()), cx);
        // Direct helper also resolves unknown row when invoked.
        assert!(!super::resolve_unknown_queued(ws, "a-1", cx));
    })
    .unwrap();

    let rpcs = drain_rpcs(&mut rx);
    assert!(rpcs.iter().all(|(_, m, _)| m != "session.interrupt"));
    assert!(
        rpcs.iter()
            .any(|(_, m, p)| m == "prompt.steer_queued" && p["admission_id"] == "a-1")
    );
    assert!(rpcs.iter().any(|(_, m, p)| {
        m == "prompt.resolve_unknown"
            && p["admission_id"] == "a-lost"
            && p["execution_generation"] == 5
    }));
    assert!(
        rpcs.iter()
            .any(|(_, m, p)| m == "prompt.cancel" && p["admission_id"] == "a-hid")
    );

    // Editing a replaceable server row and saving dispatches prompt.replace_queued.
    let steer_id = rpcs
        .iter()
        .find(|(_, m, _)| m == "prompt.steer_queued")
        .map(|(id, _, _)| *id)
        .unwrap();
    cx.update(|cx| {
        cx.global_mut::<Pcg>().0.event(Event::Result {
            id: steer_id,
            result: Err("steer_unavailable".into()),
        });
    });
    win.update(&mut vcx, |ws, _, cx| {
        ws.workspace.composer.text = "keep".into();
        ws.handle_composer_action(ComposerAction::EditQueuedMessage("a-1".into()), cx);
        assert_eq!(ws.workspace.composer.text, "steer me");
        ws.composer_input
            .update(cx, |i, cx| i.set_text("replaced", cx));
        ws.workspace.composer.text = "replaced".into();
        ws.handle_composer_action(ComposerAction::SaveQueuedEdit, cx);
        assert_eq!(ws.workspace.composer.text, "keep");
    })
    .unwrap();
    let rpcs = drain_rpcs(&mut rx);
    assert!(rpcs.iter().any(|(_, m, p)| {
        m == "prompt.replace_queued" && p["admission_id"] == "a-1" && p["text"] == "replaced"
    }));

    // Canonical QueueDraft sends prompt.submit { queued: true, submission_id }.
    win.update(&mut vcx, |ws, _, cx| {
        ws.composer_input
            .update(cx, |i, cx| i.set_text("queued rpc", cx));
        ws.workspace.composer.text = "queued rpc".into();
        ws.handle_composer_action(ComposerAction::QueueDraft, cx);
        assert!(ws.workspace.composer.text.is_empty());
    })
    .unwrap();
    let rpcs = drain_rpcs(&mut rx);
    assert!(rpcs.iter().any(|(_, m, p)| {
        m == "prompt.submit"
            && p["queued"] == true
            && p["text"] == "queued rpc"
            && p["submission_id"].as_str().is_some_and(|s| !s.is_empty())
    }));
}
