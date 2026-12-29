//! A stacked tab is hidden, not closed. Exercise replacement of a complete
//! editor, not just the interaction of two still-mounted panes.
use super::*;
use gpui::{EntityInputHandler, VisualTestContext};
use wings_transcript::model::TranscriptAction;

#[gpui::test]
fn stacking_keeps_an_inline_edit_and_find_without_reusing_the_editor(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_global(splits::entry::SplitChats));
    let window = divided(saved(&["a", "b", "c"], 1, &[]), Edge::Right);
    let mut rig = launch(cx, "split-unfinished", vec![window], true);
    let win = rig.main;
    resume(&mut rig, cx);
    sync(cx, win);
    let get = |cx: &TestAppContext| {
        win.read_with(cx, |ws, cx| ws.front_pane(cx).unwrap())
            .unwrap()
    };
    let chat = get(cx);
    let mut v = VisualTestContext::from_window(win.into(), cx);
    v.update(|w, cx| {
        chat.update(cx, |ws, cx| {
            let id = ws.workspace.transcript.messages[0].id.clone();
            ws.handle_transcript_action_in(TranscriptAction::EditMessage(id), w, cx);
        })
    });
    v.run_until_parked();
    v.update(|w, cx| {
        chat.update(cx, |ws, cx| {
            assert!(ws.prompts.shown.is_some());
            ws.prompts
                .input
                .update(cx, |i, cx| i.replace_text_in_range(None, " changed", w, cx));
        })
    });
    v.run_until_parked();
    let edited = chat.read_with(cx, |ws, cx| ws.prompts.input.read(cx).text().to_owned());
    assert!(edited.contains("changed"));
    v.update(|w, cx| {
        chat.update(cx, |ws, cx| {
            crate::workspace::find_glue::open_or_refocus(ws, w, cx);
            ws.find
                .input
                .update(cx, |i, cx| i.replace_text_in_range(None, "needle", w, cx));
        })
    });
    v.run_until_parked();
    chat.read_with(cx, |ws, _| {
        assert_eq!(ws.workspace.transcript.find.query, "needle")
    });
    settings_round_trip(win, cx);
    act(cx, win, Act::SelectTab("c".into()));
    v.run_until_parked();
    get(cx).read_with(cx, |ws, _| {
        assert!(!ws.workspace.transcript.find.open);
        assert!(ws.prompts.shown.is_none());
    });
    act(cx, win, Act::SelectTab("b".into()));
    v.run_until_parked();
    let back = get(cx);
    assert_ne!(back.entity_id(), chat.entity_id());
    back.read_with(cx, |ws, cx| {
        assert_eq!(ws.prompts.input.read(cx).text(), edited);
        assert!(ws.prompts.shown.is_some());
        assert_eq!(ws.workspace.transcript.find.query, "needle");
        assert_eq!(ws.find.input.read(cx).text(), "needle");
    });
}
fn resume(rig: &mut Rig, cx: &mut TestAppContext) {
    cx.update_global::<Pcg, _>(|g, _| {
        while let Ok(cmd) = rig.wire.try_recv() {
            if let Command::Rpc {
                id, method, params, ..
            } = cmd
                && method == "session.resume"
            {
                let key = params["session_id"].as_str().unwrap();
                let result = json!({"session_id":format!("rt:{key}"),"stored_session_id":key,
                    "messages":[{"row_id":41,"role":"user","content":"Original"}]});
                g.0.event(Event::Result {
                    id,
                    result: Ok(result),
                });
            }
        }
    });
}

#[gpui::test]
fn draft_and_half_an_answer_survive_a_stack_then_a_group_close(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton};
    use wings_protocol::core::queue::QueuedPrompt;
    cx.update(|cx| cx.set_global(splits::entry::SplitChats));
    let window = divided(saved(&["a", "b", "c"], 1, &[]), Edge::Right);
    let mut rig = launch(cx, "split-answer", vec![window], true);
    let win = rig.main;
    resume(&mut rig, cx);
    let view = win.read_with(cx, |ws, _| ws.front_chat().unwrap()).unwrap();
    cx.update_global::<Pcg, _>(|g, _| {
        let at = g.0.index_of(view).unwrap();
        let t = &mut g.0.tabs[at];
        t.chat.ask(
            json!("p0"),
            Some(t.chat.generation),
            false,
            json!({"question":"Where?"}),
        );
        t.queue.entries.push(QueuedPrompt {
            id: "q1".into(),
            text: "waiting".into(),
            ..Default::default()
        });
        t.invalidate_pane();
    });
    sync(cx, win);
    let mut v = VisualTestContext::from_window(win.into(), cx);
    let chat = win
        .read_with(cx, |ws, cx| ws.front_pane(cx).unwrap())
        .unwrap();
    let key = v.update(|w, cx| {
        chat.update(cx, |ws, cx| {
            ws.handle_composer_action_in(
                wings_composer::model::ComposerAction::EditQueuedMessage("q1".into()),
                w,
                cx,
            );
            ws.composer_input
                .update(cx, |i, cx| i.replace_text_in_range(None, " longer", w, cx));
            let card = ws
                .workspace
                .transcript
                .messages
                .iter()
                .find_map(|m| m.clarify.as_ref())
                .unwrap();
            let key = (card.id.clone(), card.questions[0].qid.clone());
            crate::clarify_input_glue::focus(ws, key.0.clone(), key.1.clone(), Some(w), cx);
            ws.clarify_input
                .update(cx, |i, cx| i.replace_text_in_range(None, "part way", w, cx));
            key
        })
    });
    v.run_until_parked();
    let verify = |ws: &Ws, cx: &gpui::App| {
        assert_eq!(
            ws.workspace
                .transcript
                .clarify_drafts
                .get(&key)
                .map(String::as_str),
            Some("part way")
        );
        assert_eq!(
            ws.workspace.composer.queue_ui.editing_id.as_deref(),
            Some("q1")
        );
        assert_eq!(ws.composer_input.read(cx).text(), "waiting longer");
    };
    chat.read_with(cx, verify);
    settings_round_trip(win, cx);
    act(cx, win, Act::SelectTab("c".into()));
    act(cx, win, Act::SelectTab("b".into()));
    v.run_until_parked();
    win.read_with(cx, |ws, cx| verify(ws.front_pane(cx).unwrap().read(cx), cx))
        .unwrap();
    let p = v.debug_bounds("close-chat-group").unwrap().center();
    v.simulate_mouse_move(p, None, Modifiers::none());
    v.simulate_mouse_down(p, MouseButton::Left, Modifiers::none());
    v.simulate_mouse_up(p, MouseButton::Left, Modifiers::none());
    v.run_until_parked();
    assert!(v.debug_bounds("close-chat-group").is_none());
    act(cx, win, Act::SelectTab("b".into()));
    v.run_until_parked();
    win.read_with(cx, verify).unwrap();
}

#[gpui::test]
fn closing_a_window_keeps_the_unsent_edit_with_its_view(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_global(splits::entry::SplitChats));
    let mut rig = launch(
        cx,
        "split-close-work",
        vec![
            saved(&["a"], 0, &[]),
            divided(saved(&["b", "c"], 1, &[]), Edge::Right),
        ],
        true,
    );
    let second = others(cx, rig.main)[0];
    resume(&mut rig, cx);
    sync(cx, second);
    let chat = second
        .read_with(cx, |ws, cx| ws.front_pane(cx).unwrap())
        .unwrap();
    let mut v = VisualTestContext::from_window(second.into(), cx);
    v.update(|w, cx| {
        chat.update(cx, |ws, cx| {
            let id = ws.workspace.transcript.messages[0].id.clone();
            ws.handle_transcript_action_in(TranscriptAction::EditMessage(id), w, cx);
        })
    });
    v.run_until_parked();
    v.update(|w, cx| {
        chat.update(cx, |ws, cx| {
            assert!(ws.prompts.shown.is_some());
            ws.prompts
                .input
                .update(cx, |i, cx| i.replace_text_in_range(None, " partial", w, cx));
        })
    });
    v.run_until_parked();
    v.update(|w, cx| {
        chat.update(cx, |ws, cx| {
            crate::workspace::find_glue::open_or_refocus(ws, w, cx);
            ws.find
                .input
                .update(cx, |i, cx| i.replace_text_in_range(None, "needle", w, cx));
        })
    });
    v.run_until_parked();
    second
        .update(cx, |_, w, cx| {
            w.defer(cx, crate::window_bounds::close_window)
        })
        .unwrap();
    cx.run_until_parked();
    sync(cx, rig.main);
    assert!(others(cx, rig.main).is_empty());
    assert_eq!(strip(cx, rig.main), ["*a", "c"]);
    act(cx, rig.main, Act::SelectTab("c".into()));
    cx.run_until_parked();
    rig.main
        .read_with(cx, |ws, cx| {
            assert_eq!(ws.prompts.input.read(cx).text(), "Original partial");
            assert_eq!(ws.find.input.read(cx).text(), "needle");
            assert_eq!(ws.workspace.transcript.find.query, "needle");
            assert!(ws.prompts.shown.is_some());
        })
        .unwrap();
}

fn settings_round_trip(win: gpui::WindowHandle<Ws>, cx: &mut TestAppContext) {
    use wings_shell::model::NavDestination;
    for target in [NavDestination::Settings, NavDestination::Chats] {
        win.update(cx, |ws, w, cx| {
            ws.navigate_to(target, std::time::Instant::now(), w, cx)
        })
        .unwrap();
        cx.run_until_parked();
        win.read_with(cx, |ws, _| assert_eq!(ws.shell.active_nav, target))
            .unwrap();
    }
}
