use super::{ProtocolClientGlobal as Pcg, WingsWorkspace, image_lightbox, thumbs};
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::register_globals;
use crate::workspace::ConnectionMode;
use crate::{RuntimeOptions, install_test_guards};
use gpui::{TestAppContext, VisualTestContext};
use serde_json::json;
use std::time::Duration;
use tokio::sync::mpsc::unbounded_channel;
use wings_composer::{attachments::attachment_preview, model::ComposerAction as Action};
use wings_protocol::api::{Command, Event};
use wings_protocol::core::{Attachment, Client, Phase, queue::QueuedPrompt};

// One opaque pixel. Vary only the first palette entry; every file has the same name and size.
fn image(red: u8) -> Vec<u8> {
    let mut gif =
        b"GIF89a\x01\0\x01\0\x80\0\0\0\0\0\0\0\0,\0\0\0\0\x01\0\x01\0\0\x02\x02D\x01\0;".to_vec();
    gif[13] = red;
    gif
}

fn stage_images(client: &mut Client, reds: impl IntoIterator<Item = u8>) {
    // Stage before binding the chat so no pre-upload can resolve the test's pending send.
    let (wake, done) = std::sync::mpsc::channel();
    let files = reds.into_iter().map(|red| Attachment::Bytes {
        name: "same.gif".into(),
        data: image(red),
    });
    client.stage_files(client.view_id, files.collect(), move || {
        wake.send(()).unwrap()
    });
    done.recv_timeout(Duration::from_secs(15)).unwrap();
    assert!(client.poll_files());
}

fn seed(client: &mut Client) -> [String; 3] {
    client.phase = Phase::Online;
    stage_images(client, [16, 32, 64]);
    let ids = [0, 1, 2].map(|i| thumbs::live_chip_id(client.files.items()[i].id()));
    for id in ["sender", "editor"] {
        let file = client.files.items()[0].clone();
        client.remove_file(0);
        client.queue.entries.push(QueuedPrompt {
            id: id.into(),
            text: id.into(),
            attachments: vec![file],
            ..Default::default()
        });
    }
    client.queue.parked = true;
    client.chat.id = "chat".into();
    client.chat.stored = "chat".into();
    ids
}

#[gpui::test]
fn edit_before_upload_keeps_preview_until_cancel(cx: &mut TestAppContext) {
    queued_upload(cx, true);
}

#[gpui::test]
fn edit_during_upload_decodes_and_survives_rejection(cx: &mut TestAppContext) {
    queued_upload(cx, false);
}

fn mount(
    cx: &mut TestAppContext,
    client: Client,
) -> (gpui::WindowHandle<WingsWorkspace>, VisualTestContext) {
    let options = RuntimeOptions {
        state_preset: Some("empty".into()),
        ..Default::default()
    };
    cx.update(|cx| {
        register_globals(cx, options.clone(), None);
        cx.set_global(Pcg(client));
    });
    let win = cx.add_window(|_, cx| {
        let mut ws = WingsWorkspace::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Connected,
            options,
            cx,
        );
        ws.project_client_now(cx);
        ws
    });
    (win, VisualTestContext::from_window(win.into(), cx))
}

fn queued_upload(cx: &mut TestAppContext, edit_first: bool) {
    install_test_guards();
    let (tx, mut commands) = unbounded_channel();
    let mut client = Client::new(tx);
    let [sender, editor, prior] = seed(&mut client);
    let (win, mut v) = mount(cx, client);
    v.run_until_parked();
    let mut rpc = |expected: &str| {
        let Command::Rpc { id, method, params } = commands.try_recv().unwrap() else {
            panic!("expected {expected}")
        };
        assert_eq!(method, expected);
        assert!(commands.is_empty());
        (id, params)
    };
    rpc("session.control.read");
    let act = |v: &mut VisualTestContext, a| {
        win.update(v, |ws, w, cx| ws.handle_composer_action_in(a, w, cx))
            .unwrap()
    };
    let check = |v: &mut VisualTestContext, id: &str, red| {
        win.update(v, |ws, w, cx| {
            let chips = &ws.workspace.composer.attachments;
            assert_eq!(chips.len(), 1);
            assert_eq!(chips[0].id, id);
            let thumb = attachment_preview(id).expect("live thumbnail");
            let pixel = wings_ui::image_memory::solid_1x1_color(&thumb).unwrap();
            assert_eq!((pixel.r * 255.).round() as u8, red);
            ws.handle_composer_action_in(Action::PreviewAttachment(id.into()), w, cx);
            let open = ws.image_lightbox.open.as_ref().expect("live preview");
            assert_eq!(open.image.as_ref().unwrap().bytes, image(red));
            image_lightbox::close(ws, Some(w), cx);
        })
        .unwrap();
    };
    let edit = || Action::EditQueuedMessage("editor".into());
    let send = Action::SendQueuedNow("sender".into());
    if edit_first {
        act(&mut v, edit());
        v.run_until_parked();
        let cached = attachment_preview(&editor).unwrap();
        act(&mut v, send);
        assert!(std::sync::Arc::ptr_eq(
            &cached,
            &attachment_preview(&editor).unwrap()
        ));
    } else {
        act(&mut v, send);
        // Cancel before the deferred decode can publish its result.
        win.update(&mut v, |ws, w, cx| {
            ws.handle_composer_action_in(edit(), w, cx);
            assert_eq!(thumbs::pending_decode_count(cx), 1);
            ws.handle_composer_action_in(Action::CancelQueuedEdit, w, cx);
        })
        .unwrap();
        v.run_until_parked();
        assert!(attachment_preview(&editor).is_none());
        check(&mut v, &prior, 64);
        act(&mut v, edit());
    }
    let (id, params) = rpc("image.attach_bytes");
    assert_eq!(
        params["content_base64"],
        "R0lGODlhAQABAIAAABAAAAAAACwAAAAAAQABAAACAkQBADs="
    );
    v.run_until_parked();
    check(&mut v, &editor, 32);
    assert!(attachment_preview(&sender).is_none());
    assert!(attachment_preview(&prior).is_none());
    act(&mut v, Action::RemoveAttachment(editor.clone()));
    if edit_first {
        act(&mut v, Action::CancelQueuedEdit);
        v.run_until_parked();
        assert!(attachment_preview(&editor).is_none());
        check(&mut v, &prior, 64);
    }
    win.update(&mut v, |ws, _, cx| {
        let client = &mut cx.global_mut::<Pcg>().0;
        assert_eq!(client.files.items()[0].bytes(), image(16));
        let reply = if edit_first {
            json!({"attached":true,"mime":"image/gif","path":"sent","session_id":"chat"})
        } else {
            json!({"attached":false,"message":"retry"})
        };
        client.event(Event::Result {
            id,
            result: Ok(reply),
        });
        ws.project_client_now(cx);
    })
    .unwrap();
    if edit_first {
        let (_, params) = rpc("prompt.submit");
        assert_eq!(params["submission_id"], "sender");
        assert_eq!(
            params["attachments"],
            json!([{"path":"sent","mime":"image/gif"}])
        );
        check(&mut v, &prior, 64);
    } else {
        check(&mut v, &editor, 32);
        act(&mut v, Action::RemoveAttachment(editor.clone()));
        assert!(attachment_preview(&editor).is_none());
        act(&mut v, Action::CancelQueuedEdit);
        v.run_until_parked();
        check(&mut v, &prior, 64);
    }
    assert!(commands.is_empty());
    wings_composer::attachments::clear_attachment_preview(&prior);
}

// A held send may leave after a new, fileless draft was typed. The first file can
// still be previewed during create, but must not become the next draft's file.
#[gpui::test]
fn held_create_keeps_the_visible_file_with_its_sender(cx: &mut TestAppContext) {
    use wings_composer::ComposerInputEvent;
    use wings_protocol::core::send_gate::SendGate;
    install_test_guards();
    let (tx, mut commands) = unbounded_channel();
    let mut client = Client::new(tx);
    client.phase = Phase::Online;
    stage_images(&mut client, [16]);
    let file = client.files.items()[0].id();
    let chip = thumbs::live_chip_id(file);
    let (win, mut v) = mount(cx, client);
    v.simulate_resize(gpui::size(gpui::px(1400.), gpui::px(900.)));
    v.run_until_parked();
    let type_text = |v: &mut VisualTestContext, text: &str, submit| {
        win.update(v, |ws, _, cx| {
            ws.composer_input.update(cx, |i, cx| {
                i.set_text(text, cx);
                cx.emit(if submit {
                    ComposerInputEvent::Submit(text.into())
                } else {
                    ComposerInputEvent::Changed(text.into())
                });
            });
        })
        .unwrap();
        v.run_until_parked();
    };
    v.update(|_, cx| cx.global_mut::<Pcg>().0.set_send_gate(SendGate::Wait));
    type_text(&mut v, "first", true);
    type_text(&mut v, "second", false);
    win.update(&mut v, |ws, _, cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        assert!(c.has_waiting());
        assert_eq!(c.draft, "second");
        assert!(c.files.items().is_empty());
        c.set_send_gate(SendGate::Open);
        assert!(c.files_locked());
        ws.project_client_now(cx);
        cx.notify();
    })
    .unwrap();
    v.run_until_parked();
    let Command::Rpc { id, method, params } = commands.try_recv().unwrap() else {
        panic!()
    };
    assert_eq!(method, "session.create");
    assert_eq!(params["profile"], "default");
    assert!(commands.is_empty());
    win.update(&mut v, |ws, _, cx| {
        // Creation is not a busy turn; the Queue shortcut must not steal the chip.
        assert!(!ws.workspace.composer.busy);
        assert!(!ws.workspace.composer.send_disabled);
        ws.composer_input.update(cx, |_, cx| {
            cx.emit(ComposerInputEvent::Queue("second".into()))
        });
    })
    .unwrap();
    v.run_until_parked();
    let bounds = v.debug_bounds("composer-attachment-0").unwrap();
    v.simulate_click(bounds.center(), gpui::Modifiers::none());
    v.run_until_parked();
    win.update(&mut v, |ws, w, cx| {
        let cp = &ws.workspace.composer;
        assert_eq!(cp.text, "second");
        assert_eq!(cp.attachments.len(), 1);
        assert_eq!(cp.attachments[0].id, chip);
        assert_eq!(
            ws.image_lightbox
                .open
                .as_ref()
                .unwrap()
                .image
                .as_ref()
                .unwrap()
                .bytes,
            image(16)
        );
        image_lightbox::close(ws, Some(w), cx);
        ws.handle_composer_action_in(Action::RemoveAttachment(chip.clone()), w, cx);
        let c = &mut cx.global_mut::<Pcg>().0;
        assert!(c.queue.entries.is_empty());
        assert_eq!(c.files.items()[0].id(), file);
        assert_eq!(c.files.items()[0].bytes(), image(16));
        assert_eq!(c.draft, "second");
        assert!(commands.is_empty());
        c.event(Event::Result {
            id,
            result: Err("refused".into()),
        });
        ws.project_client_now(cx);
        cx.notify();
    })
    .unwrap();
    v.run_until_parked();
    win.read_with(&v, |ws, cx| {
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.draft, "second");
        assert!(c.files.items().is_empty());
        assert_eq!(c.failed_submissions().len(), 1);
        let held = &c.failed_submissions()[0];
        assert_eq!(held.text, "first");
        assert_eq!(held.attachments.len(), 1);
        assert_eq!(held.attachments[0].id(), file);
        assert_eq!(held.attachments[0].bytes(), image(16));
        assert_eq!(ws.workspace.composer.text, "second");
        assert!(ws.workspace.composer.attachments.is_empty());
    })
    .unwrap();
    assert!(commands.is_empty());
}

#[gpui::test]
fn submit_live_draft_waits_for_running_preupload_without_duplicate(cx: &mut TestAppContext) {
    install_test_guards();
    let (tx, mut commands) = unbounded_channel();
    let mut client = Client::new(tx);
    client.phase = Phase::Online;
    client.chat.id = "chat".into();
    client.chat.stored = "chat".into();
    stage_images(&mut client, [42]);
    let pre_id = match commands.try_recv().unwrap() {
        Command::Rpc { id, method, .. } if method == "image.attach_bytes" => id,
        _ => panic!("expected pre-upload image.attach_bytes"),
    };
    assert!(commands.try_recv().is_err());
    assert!(client.files.items()[0].pre_uploading);

    let (win, mut v) = mount(cx, client);
    // Drain any non-upload startup/projection RPCs emitted during mount.
    while let Ok(cmd) = commands.try_recv() {
        if let Command::Rpc { method, .. } = cmd {
            assert_ne!(method, "image.attach_bytes", "unexpected mount attach");
            assert_ne!(method, "prompt.submit", "unexpected mount submit");
        }
    }
    win.update(&mut v, |ws, _, cx| {
        ws.workspace.composer.text = "send now".into();
        ws.sync_live_attachments(cx);
        assert!(ws.submit_live_draft_admitted(cx));
        // Second submit while waiting on the in-flight upload must be rejected.
        ws.workspace.composer.text = "again".into();
        assert!(!ws.submit_live_draft_admitted(cx));
    })
    .unwrap();
    assert!(
        commands.try_recv().is_err(),
        "live submit must wait on pre-upload instead of emitting a duplicate RPC"
    );

    win.update(&mut v, |ws, _, cx| {
        cx.global_mut::<Pcg>().0.event(Event::Result {
            id: pre_id,
            result: Ok(json!({
                "attached": true,
                "session_id": "chat",
                "path": "/cache/same.gif",
                "mime": "image/gif"
            })),
        });
        ws.project_client_now(cx);
    })
    .unwrap();
    match commands.try_recv().unwrap() {
        Command::Rpc { method, params, .. } => {
            assert_eq!(method, "prompt.submit");
            assert_eq!(params["text"], "send now");
            assert_eq!(
                params["attachments"],
                json!([{"path": "/cache/same.gif", "mime": "image/gif"}])
            );
        }
        _ => panic!("expected prompt.submit"),
    }
    assert!(commands.try_recv().is_err());
}

#[gpui::test]
fn upload_indicator_cancel_via_stop_and_failure_notice_keep_box(cx: &mut TestAppContext) {
    use wings_composer::attachments::{AttachmentUploadState, attachment_upload_state};
    install_test_guards();
    let (tx, mut commands) = unbounded_channel();
    let mut client = Client::new(tx);
    client.phase = Phase::Online;
    client.chat.id = "chat".into();
    client.chat.stored = "chat".into();
    stage_images(&mut client, [77]);
    let chip_id = thumbs::live_chip_id(client.files.items()[0].id());
    let pre_id = match commands.try_recv().unwrap() {
        Command::Rpc { id, method, .. } if method == "image.attach_bytes" => id,
        _ => panic!("expected image.attach_bytes"),
    };

    let (win, mut v) = mount(cx, client);
    while commands.try_recv().is_ok() {}
    win.update(&mut v, |ws, _, cx| {
        ws.workspace.composer.text = "keep me".into();
        ws.sync_live_attachments(cx);
        assert_eq!(
            attachment_upload_state(&chip_id),
            AttachmentUploadState::Uploading
        );
        assert!(ws.submit_live_draft_admitted(cx));
        // Stop (also bound to Escape via on_composer_escape) cancels the waiting upload.
        ws.on_composer_escape(cx);
        ws.project_client_now(cx);
        assert_eq!(ws.workspace.composer.text, "keep me");
        assert_eq!(ws.workspace.composer.attachments.len(), 1);
    })
    .unwrap();
    assert!(commands.try_recv().is_err());

    // Failing the idle pre-upload marks the chip Error, names the file, and keeps text + chip.
    win.update(&mut v, |ws, _, cx| {
        cx.global_mut::<Pcg>().0.event(Event::Result {
            id: pre_id,
            result: Err("disk full".into()),
        });
        ws.sync_live_attachments(cx);
        assert_eq!(
            attachment_upload_state(&chip_id),
            AttachmentUploadState::Error("disk full".into())
        );
        assert!(
            ws.shell.toasts.iter().any(|t| {
                t.message
                    .as_deref()
                    .is_some_and(|b| b.contains("same.gif") && b.contains("disk full"))
            }),
            "expected toast naming file, got {:?}",
            ws.shell.toasts
        );
        assert_eq!(ws.workspace.composer.text, "keep me");
        assert_eq!(ws.workspace.composer.attachments.len(), 1);
        // Removing clears cached upload state back to Idle.
        ws.remove_composer_attachment(chip_id.clone(), cx);
        ws.sync_live_attachments(cx);
        assert_eq!(
            attachment_upload_state(&chip_id),
            AttachmentUploadState::Idle
        );
        assert!(ws.workspace.composer.attachments.is_empty());
    })
    .unwrap();
}

#[gpui::test]
fn new_chat_behind_a_file_uses_the_wire_deadline_not_its_enqueue_time(cx: &mut TestAppContext) {
    install_test_guards();
    let (tx, mut commands) = unbounded_channel();
    let mut client = Client::new(tx);
    client.phase = Phase::Online;
    client.chat.id = "other".into();
    client.chat.stored = "other".into();
    stage_images(&mut client, [77]);
    assert!(
        matches!(commands.try_recv(), Ok(Command::Rpc { method, .. }) if method == "image.attach_bytes")
    );
    client.new_tab();
    client.draft = "new chat behind a file".into();
    assert!(client.send_checked());
    let mut creates = Vec::new();
    while let Ok(cmd) = commands.try_recv() {
        if let Command::Rpc { id, method, .. } = cmd
            && method == "session.create"
        {
            creates.push(id);
        }
    }
    assert_eq!(creates.len(), 1);
    let (win, mut v) = mount(cx, client);
    win.update(&mut v, |ws, w, cx| {
        assert!(cx.global::<Pcg>().0.opening());
        ws.poll_live_housekeeping(w, cx);
    })
    .unwrap();
    v.run_until_parked();
    // The earlier WebSocket message may still be flushing. Only its writer
    // knows when the create left, so the UI must not declare a timeout.
    v.executor().advance_clock(Duration::from_secs(121));
    v.run_until_parked();
    win.update(&mut v, |_, _, cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        assert!(c.opening(), "UI expired the create before the wire did");
        c.event(Event::Result {
            id: creates[0],
            result: Ok(json!({"session_id":"fresh"})),
        });
        assert!(c.take_create_failures().is_empty());
        assert!(c.take_create_deadlines().is_empty());
    })
    .unwrap();
    let mut sent = Vec::new();
    while let Ok(cmd) = commands.try_recv() {
        if let Command::Rpc { method, params, .. } = cmd {
            assert_ne!(method, "session.create");
            if method == "prompt.submit" {
                sent.push(params["text"].clone());
            }
        }
    }
    assert_eq!(sent, [json!("new chat behind a file")]);
}
