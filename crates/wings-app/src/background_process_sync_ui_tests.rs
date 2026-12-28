use super::*;

#[gpui::test]
fn simple_and_advanced_modes_and_unchanged_answer_no_chat_redraw(cx: &mut TestAppContext) {
    install_test_guards();
    let (mut client, mut rx, _) = setup_client(&[("s-1", "")]);
    push_roster(
        &mut client,
        &mut rx,
        json!({"sessions": [{"session_id": "s-1", "background": 2}]}),
    );
    cx.update(|app| {
        register_globals(app, RuntimeOptions::default(), None);
        app.set_global(Pcg(client));
    });
    let (win, mut vcx) = open_live_window(cx, None);

    // In Simple mode, placeholder is excluded from running count and does not show stray grip.
    win.update(&mut vcx, |ws, _, cx| {
        ws.workspace.composer.status_ui.simple = true;
        let mut polls = SubagentPollState::default();
        sync_client_status_stack(
            &cx.global::<Pcg>().0,
            &mut polls,
            &mut ws.workspace.composer,
            0,
        );
        assert!(ws.workspace.composer.status_ui.background_placeholder);
        assert_eq!(ws.workspace.composer.background_task_count, 2);
        assert!(!ws.workspace.composer.show_status_grip);
        let _ = render_composer(&ws.workspace.composer, &Theme::dark(), |_, _, _| {});

        // In Advanced mode, placeholder IS shown and renders 2 fallback rows when expanded.
        ws.workspace.composer.status_ui.simple = false;
        ws.workspace.composer.status_stack_expanded = true;
        sync_client_status_stack(
            &cx.global::<Pcg>().0,
            &mut polls,
            &mut ws.workspace.composer,
            0,
        );
        assert!(ws.workspace.composer.show_status_grip);
        let _ = render_composer(&ws.workspace.composer, &Theme::dark(), |_, _, _| {});
    })
    .unwrap();

    // Hydrate 2 real running rows; both modes show them and output churn does not mutate composer.
    cx.update(|app| {
        let c = &mut app.global_mut::<Pcg>().0;
        let tab = &mut c.tabs[0];
        tab.chat.id = "rt-1".into();
        tab.chat.status_stack = StatusStack {
            background: vec![
                BackgroundProcess {
                    id: "p1".into(),
                    title: "a".into(),
                    state: BackgroundState::Running,
                    exit_code: None,
                    output: Some("line 1".into()),
                },
                BackgroundProcess {
                    id: "p2".into(),
                    title: "b".into(),
                    state: BackgroundState::Running,
                    exit_code: None,
                    output: Some("line 1".into()),
                },
            ],
            ..StatusStack::default()
        };
        for (kind, payload) in [
            ("message.start", json!({"turn_id": "t-1"})),
            (
                "message.delta",
                json!({"turn_id": "t-1", "text": "hello", "segment": 0, "offset": 0}),
            ),
            (
                "message.complete",
                json!({"turn_id": "t-1", "status": "ok", "text": "hello"}),
            ),
        ] {
            c.event(Event::Notification {
                method: "event".into(),
                params: json!({"type": kind, "profile": "default", "session_id": "rt-1", "payload": payload}),
            });
        }
    });
    win.update(&mut vcx, |ws, w, cx| {
        ws.sync_from_client(w, cx);
        assert_eq!(ws.workspace.composer.background_task_count, 2);
        assert!(
            ws.workspace.composer.status_stack.background[0]
                .output
                .is_none()
        );
        ws.workspace.composer.status_ui.simple = true;
        let _ = render_composer(&ws.workspace.composer, &Theme::dark(), |_, _, _| {});
    })
    .unwrap();
    // Let initial session.control.read watermark settle into composer.status_stack once.
    win.update(&mut vcx, |ws, w, cx| {
        ws.sync_from_client(w, cx);
        assert!(
            !ws.workspace.transcript.messages.is_empty(),
            "transcript must be non-empty for cached chat-pane check"
        );
    })
    .unwrap();
    let _ = drain_rpcs(&mut rx);
    vcx.run_until_parked();

    // Update only output_tail and re-sync: neither composer.status_stack nor chat_builds changes.
    let before = work::so_far();
    cx.update(|app| {
        app.global_mut::<Pcg>().0.tabs[0]
            .chat
            .status_stack
            .background[0]
            .output = Some("line 1\nline 2\nline 3".into());
    });
    win.update(&mut vcx, |ws, w, cx| {
        let ptr_before = ws.workspace.composer.status_stack.background.as_ptr();
        ws.sync_from_client(w, cx);
        assert_eq!(
            ws.workspace.composer.status_stack.background.as_ptr(),
            ptr_before,
            "output-only churn must not reallocate composer.status_stack.background"
        );
    })
    .unwrap();
    vcx.run_until_parked();
    let after = work::so_far();
    assert_eq!(after.chat_builds - before.chat_builds, 0);
}

#[gpui::test]
fn chat_switch_collapses_expansion_and_auto_dismiss_timer_clears_finished_row(
    cx: &mut TestAppContext,
) {
    install_test_guards();
    let (client, mut rx, _) = setup_client(&[("s-a", "rt-a"), ("s-b", "rt-b")]);
    cx.update(|app| {
        register_globals(app, RuntimeOptions::default(), None);
        app.set_global(Pcg(client));
    });
    let (win, mut vcx) = open_live_window(cx, None);

    // First sync binds visit to tab A; expand both toggles.
    win.update(&mut vcx, |ws, w, cx| {
        ws.sync_from_client(w, cx);
        ws.workspace.composer.status_stack_expanded = true;
        ws.workspace.composer.status_ui.tasks_open = true;
    })
    .unwrap();
    let id_a = drain_process_lists(&mut rx)[0].0;

    // Rebinding tab A to a new runtime id with the same stored id keeps it expanded.
    cx.update(|app| {
        let tab = &mut app.global_mut::<Pcg>().0.tabs[0];
        tab.chat.id = "rt-a2".into();
        tab.binding = 9;
    });
    win.update(&mut vcx, |ws, w, cx| {
        ws.sync_from_client(w, cx);
        assert!(ws.workspace.composer.status_stack_expanded);
        assert!(ws.workspace.composer.status_ui.tasks_open);
    })
    .unwrap();
    let id_a2 = drain_process_lists(&mut rx)[0].0;
    let _ = id_a;

    // Switching to tab B collapses both expanded flags.
    cx.update(|app| app.global_mut::<Pcg>().0.selected = 1);
    win.update(&mut vcx, |ws, w, cx| {
        ws.sync_from_client(w, cx);
        assert!(!ws.workspace.composer.status_stack_expanded);
        assert!(!ws.workspace.composer.status_ui.tasks_open);
    })
    .unwrap();
    let _ = drain_process_lists(&mut rx);

    // Switch back to tab A and deliver a finished (done) process.
    cx.update(|app| {
        let c = &mut app.global_mut::<Pcg>().0;
        c.selected = 0;
        c.event(Event::Result {
            id: id_a2,
            result: Ok(json!({
                "processes": [{"session_id": "p-done", "command": "build", "status": "exited", "exit_code": 0}]
            })),
        });
    });
    win.update(&mut vcx, |ws, w, cx| {
        ws.sync_from_client(w, cx);
        assert_eq!(ws.workspace.composer.status_stack.background.len(), 1);
    })
    .unwrap();
    let _ = drain_process_lists(&mut rx);

    // Advancing the fake clock by 4s triggers the one-shot auto-dismiss timer.
    vcx.executor().advance_clock(Duration::from_secs(4));
    vcx.run_until_parked();
    win.update(&mut vcx, |ws, _, _| {
        assert!(ws.workspace.composer.status_stack.background.is_empty());
        assert_eq!(ws.workspace.composer.background_task_count, 0);
        assert!(!ws.workspace.composer.show_status_grip);
    })
    .unwrap();
}

#[gpui::test]
fn opening_tab_keeps_held_row_non_interactive_until_resume_finishes(cx: &mut TestAppContext) {
    install_test_guards();
    let (client, mut rx, _) = setup_client(&[("s-a", "rt-a")]);
    cx.update(|app| {
        register_globals(app, RuntimeOptions::default(), None);
        app.set_global(Pcg(client));
    });
    let (win, mut vcx) = open_live_window(cx, None);

    // Seed running process on s-a so it enters background_holds.
    win.update(&mut vcx, |ws, w, cx| ws.sync_from_client(w, cx))
        .unwrap();
    let id1 = drain_process_lists(&mut rx)[0].0;
    cx.update(|app| {
        app.global_mut::<Pcg>().0.event(Event::Result {
            id: id1,
            result: Ok(json!({
                "processes": [{"session_id": "p1", "command": "watch", "status": "running"}]
            })),
        });
    });

    // Disconnect and reconnect while s-a is resuming (opening_tab == true).
    cx.update(|app| {
        let c = &mut app.global_mut::<Pcg>().0;
        c.event(Event::Disconnected("drop".into()));
        c.dial();
        c.event(Event::Connecting(String::new()));
        c.event(Event::Connected);
    });
    let _ = drain_process_lists(&mut rx);
    win.update(&mut vcx, |ws, w, cx| {
        ws.sync_from_client(w, cx);
        let c = &cx.global::<Pcg>().0;
        assert!(c.opening_tab(c.tabs[0].view_id));
        assert!(!ws.workspace.composer.subagents.has_runtime);
        assert_eq!(ws.workspace.composer.background_task_count, 1);
        assert_eq!(ws.workspace.composer.status_stack.background.len(), 1);
        assert!(!ws.workspace.composer.status_ui.background_placeholder);
    })
    .unwrap();
}
