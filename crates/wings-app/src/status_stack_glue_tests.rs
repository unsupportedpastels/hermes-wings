use gpui::{IntoElement, Styled};
use tokio::sync::mpsc::unbounded_channel;
use wings_composer::model::{ComposerAction, ComposerState, EditingMessage, QueuedMessageItem};
use wings_composer::view::render_composer;
use wings_protocol::api::Command;
use wings_protocol::core::queue::QueuedPrompt;
use wings_protocol::core::{Client, Phase, Tab};
use wings_shell::model::ShellState;
use wings_ui::Theme;

use super::{handle_queue_action, has_dock, project_queued_messages};
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::ProtocolClientGlobal;
use crate::live_client::LiveState;
use crate::live_project::project_client;
use crate::upstream::GatewayPortalUpstream;
use crate::workspace::ConnectionMode;
use crate::{RuntimeOptions, WingsWorkspace, install_test_guards};

fn queued(id: &str, text: &str) -> QueuedPrompt {
    QueuedPrompt {
        id: id.into(),
        text: text.into(),
        ..QueuedPrompt::default()
    }
}

#[test]
fn projects_queued_items_gating_steer_and_clearing_on_switch_or_offline() {
    install_test_guards();
    let (tx, _rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.phase = Phase::Online;
    client.tabs[0].chat.id = "sess-q".into();
    client.tabs[0].chat.busy = true;
    client.tabs[0].queue.entries = vec![
        queued("q-ok", "  Run checks  "),
        queued("q-slash", "/status"),
        queued("q-empty", "   "),
        queued("q-steer", "In flight"),
    ];
    client.tabs[0].queue.steering_ids.push("q-steer".into());
    client.tabs.push(Tab::new(2));

    let items = project_queued_messages(&client.tabs[0]);
    assert_eq!(
        items,
        vec![
            QueuedMessageItem {
                id: "q-ok".into(),
                preview: "Run checks".into(),
                attachment_count: 0,
                can_steer: true,
                ..QueuedMessageItem::default()
            },
            QueuedMessageItem {
                id: "q-slash".into(),
                preview: "/status".into(),
                attachment_count: 0,
                can_steer: false,
                ..QueuedMessageItem::default()
            },
            QueuedMessageItem {
                id: "q-empty".into(),
                preview: "Empty turn".into(),
                attachment_count: 0,
                can_steer: false,
                ..QueuedMessageItem::default()
            },
            QueuedMessageItem {
                id: "q-steer".into(),
                preview: "In flight".into(),
                attachment_count: 0,
                can_steer: false,
                is_steering: true,
                ..QueuedMessageItem::default()
            },
        ]
    );

    // Idle or unbound tab disables can_steer while preserving projected rows.
    client.tabs[0].chat.busy = false;
    assert!(
        project_queued_messages(&client.tabs[0])
            .iter()
            .all(|i| !i.can_steer)
    );
    client.tabs[0].chat.busy = true;
    client.tabs[0].chat.id.clear();
    assert!(
        project_queued_messages(&client.tabs[0])
            .iter()
            .all(|i| !i.can_steer)
    );
    client.tabs[0].chat.id = "sess-q".into();

    let up = GatewayPortalUpstream::offline();
    let mut live = LiveState::new(up.shared_client());
    let (mut ws, mut sh) = (LoadedWorkspace::empty(None), ShellState::default());

    project_client(&client, &mut live, &mut ws, &mut sh);
    assert_eq!(ws.composer.queued_messages.len(), 4);
    assert!(ws.composer.show_status_grip);
    assert!(has_dock(&ws.composer));

    // has_dock stays true when only queued_messages is populated (grip false).
    let queue_only = ComposerState {
        queued_messages: vec![QueuedMessageItem {
            id: "q-only".into(),
            preview: "Wait".into(),
            attachment_count: 1,
            can_steer: false,
            ..QueuedMessageItem::default()
        }],
        ..ComposerState::default()
    };
    assert!(has_dock(&queue_only));
    let mut dock = render_composer(&queue_only, &Theme::dark(), |_, _, _| {});
    assert_eq!(dock.style().background, None);
    let _ = dock.into_any_element();

    // Switching to an empty tab or going offline clears queued_messages.
    client.selected = 1;
    project_client(&client, &mut live, &mut ws, &mut sh);
    assert!(ws.composer.queued_messages.is_empty());
    assert!(!has_dock(&ws.composer));

    client.selected = 0;
    project_client(&client, &mut live, &mut ws, &mut sh);
    assert_eq!(ws.composer.queued_messages.len(), 4);
    for offline in [Phase::Lost, Phase::Connecting] {
        client.phase = offline;
        project_client(&client, &mut live, &mut ws, &mut sh);
        assert!(ws.composer.queued_messages.is_empty());
        assert!(!has_dock(&ws.composer));
        client.phase = Phase::Online;
    }

    client.tabs.clear();
    project_client(&client, &mut live, &mut ws, &mut sh);
    assert!(ws.composer.queued_messages.is_empty());
}

#[gpui::test]
fn handle_queue_action_toggles_removes_steers_and_sends(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let (tx, mut rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.phase = Phase::Online;
    client.tabs[0].chat.id = "sess-live".into();
    client.tabs[0].chat.busy = true;
    client.tabs[0].chat.generation = 7;
    client.tabs[0].draft = "prior draft".into();
    client.tabs[0].queue.entries = vec![
        queued("q-1", "First queued"),
        queued("q-2", "Second queued"),
        queued("q-edit", "Edited queued"),
        queued("q-slash", "/help"),
    ];
    assert!(client.begin_queued_edit("q-edit"));
    cx.update(|cx| cx.set_global(ProtocolClientGlobal(client)));

    let window = cx.add_window(|w, cx| {
        let mut ws = WingsWorkspace::new_for_options(RuntimeOptions::default(), w, cx);
        ws.connection_mode = ConnectionMode::Connected;
        ws
    });
    let mut vcx = gpui::VisualTestContext::from_window(window.into(), cx);

    assert!(
        window
            .update(&mut vcx, |ws, _w, cx| {
                ws.project_client_now(cx);
                assert!(!ws.workspace.composer.queue_expanded);
                assert_eq!(ws.workspace.composer.queued_messages.len(), 4);
                // Entry being edited is not steerable.
                assert!(!ws.workspace.composer.queued_messages[2].can_steer);

                // Non-queue action returns false.
                assert!(!ws.handle_queue_action(ComposerAction::Submit, cx));

                // ToggleQueueSection works both via handle_queue_action and handle_composer_action.
                assert!(ws.handle_queue_action(ComposerAction::ToggleQueueSection, cx));
                assert!(ws.workspace.composer.queue_expanded);
                ws.handle_composer_action(ComposerAction::ToggleQueueSection, cx);
                assert!(!ws.workspace.composer.queue_expanded);
                assert!(handle_queue_action(
                    ws,
                    ComposerAction::ToggleQueueSection,
                    cx
                ));
                assert!(ws.workspace.composer.queue_expanded);
            })
            .is_ok()
    );

    // Exercise GPUI layout/paint with expanded queue mounted.
    vcx.run_until_parked();
    assert!(vcx.refresh().is_ok());
    vcx.run_until_parked();
    // Showing the chat read the display settings.
    while rx.try_recv().is_ok() {}

    assert!(
        window
            .update(&mut vcx, |ws, _w, cx| {
                // Removing the entry currently being edited restores prior_draft via handle_composer_action.
                ws.handle_composer_action(ComposerAction::RemoveQueuedMessage("q-edit".into()), cx);
                assert_eq!(ws.workspace.composer.text, "prior draft");
                assert_eq!(ws.workspace.composer.queued_messages.len(), 3);
                assert_eq!(
                    cx.global::<ProtocolClientGlobal>().0.tabs[0]
                        .queue
                        .entries
                        .len(),
                    3
                );
                // Queue expansion stays preserved across removal.
                assert!(ws.workspace.composer.queue_expanded);

                // Non-steerable slash command emits no RPC.
                while rx.try_recv().is_ok() {}
                assert!(
                    ws.handle_queue_action(
                        ComposerAction::SteerQueuedMessage("q-slash".into()),
                        cx
                    )
                );
                assert!(rx.try_recv().is_err());

                // Steerable entry dispatches `session.steer` via handle_composer_action too.
                ws.handle_composer_action(ComposerAction::SteerQueuedMessage("q-2".into()), cx);
            })
            .is_ok()
    );
    let mut saw_steer = false;
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { method, params, .. } = cmd
            && method == "session.steer"
        {
            assert_eq!(params["session_id"], "sess-live");
            assert_eq!(params["text"], "Second queued");
            assert_eq!(params["execution_generation"], 7);
            saw_steer = true;
        }
    }
    assert!(saw_steer);

    // SendQueuedNow via handle_composer_action promotes entry and calls `session.interrupt`.
    assert!(
        window
            .update(&mut vcx, |ws, _w, cx| {
                ws.handle_composer_action(ComposerAction::SendQueuedNow("q-slash".into()), cx);
            })
            .is_ok()
    );
    let head_id = cx.read(|cx| {
        cx.global::<ProtocolClientGlobal>().0.tabs[0].queue.entries[0]
            .id
            .clone()
    });
    assert_eq!(head_id, "q-slash");
    let mut saw_interrupt = false;
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { method, params, .. } = cmd
            && method == "session.interrupt"
        {
            assert_eq!(params["session_id"], "sess-live");
            assert_eq!(params["execution_generation"], 7);
            saw_interrupt = true;
        }
    }
    assert!(saw_interrupt);

    // Offline (Phase::Lost) ignores remove and send/steer RPCs.
    cx.update(|cx| {
        cx.global_mut::<ProtocolClientGlobal>().0.phase = Phase::Lost;
    });
    assert!(
        window
            .update(&mut vcx, |ws, _w, cx| {
                assert!(
                    ws.handle_queue_action(ComposerAction::RemoveQueuedMessage("q-1".into()), cx)
                );
                assert!(ws.handle_queue_action(ComposerAction::SendQueuedNow("q-1".into()), cx));
            })
            .is_ok()
    );
    assert!(rx.try_recv().is_err());
    assert_eq!(
        cx.read(|cx| cx.global::<ProtocolClientGlobal>().0.tabs[0]
            .queue
            .entries
            .len()),
        3
    );

    // Fixture mode removes queued item locally from ComposerState.
    assert!(
        window
            .update(&mut vcx, |ws, _w, cx| {
                ws.connection_mode = ConnectionMode::Fixture;
                ws.workspace.composer.queued_messages = vec![QueuedMessageItem {
                    id: "f-1".into(),
                    preview: "Fixture".into(),
                    attachment_count: 0,
                    can_steer: false,
                    ..QueuedMessageItem::default()
                }];
                assert!(
                    ws.handle_queue_action(ComposerAction::RemoveQueuedMessage("f-1".into()), cx)
                );
                assert!(ws.workspace.composer.queued_messages.is_empty());
            })
            .is_ok()
    );
}

#[test]
fn has_dock_tracks_message_and_queue_edit_banners() {
    let bare = ComposerState::default();
    assert!(!has_dock(&bare));

    let editing_msg = ComposerState {
        editing_message: Some(EditingMessage {
            id: "m-1".into(),
            original_preview: "Original".into(),
        }),
        ..ComposerState::default()
    };
    assert!(has_dock(&editing_msg));

    let mut editing_queued = ComposerState::default();
    editing_queued.queue_ui.editing_id = Some("q-1".into());
    assert!(has_dock(&editing_queued));

    editing_queued.queue_ui.editing_id = None;
    assert!(!has_dock(&editing_queued));
}
