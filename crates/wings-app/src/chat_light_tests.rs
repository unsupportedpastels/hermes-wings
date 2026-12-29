use super::*;

#[gpui::test]
fn a_retained_command_needs_the_same_connection_epoch(cx: &mut TestAppContext) {
    use wings_transcript::model::TranscriptAction;
    let rig = launch(
        cx,
        "split-redial",
        vec![divided(saved(&["a", "b"], 1, &[]), Edge::Right)],
        true,
    );
    rig.main
        .update(cx, |root, _, cx| {
            root.live.splits.as_mut().unwrap().host = Some(Default::default());
            cx.notify();
        })
        .unwrap();
    sync(cx, rig.main);
    let chat = rig
        .main
        .read_with(cx, |root, _| {
            root.live
                .splits
                .as_ref()
                .unwrap()
                .host
                .as_ref()
                .unwrap()
                .chat(root.live.tab_view_ids["b"])
        })
        .unwrap();
    chat.update(cx, |ws, cx| {
        assert!(ws.chat_current(cx));
        cx.update_global::<Pcg, _>(|g, _| {
            assert!(!g.0.sidebar_epoch.is_nil());
            g.0.sidebar_epoch = Default::default();
        });
        ws.handle_transcript_action(TranscriptAction::CopyCode("late".into()), cx);
        assert!(ws.shell.toasts.is_empty());
    });
}

#[gpui::test]
fn an_effort_click_and_clipboard_toast_stay_with_their_owner(cx: &mut TestAppContext) {
    use wings_composer::model::{ComposerAction, EffortLevel};
    use wings_transcript::model::TranscriptAction;
    let mut rig = launch(
        cx,
        "split-commands",
        vec![divided(saved(&["a", "b"], 1, &[]), Edge::Right)],
        true,
    );
    rig.main
        .update(cx, |root, _, cx| {
            root.live.splits.as_mut().unwrap().host = Some(Default::default());
            cx.notify();
        })
        .unwrap();
    sync(cx, rig.main);
    cx.update_global::<Pcg,_>(|g,_|{
        while let Ok(cmd)=rig.wire.try_recv(){
            if let Command::Rpc{id,method,params,..}=cmd && method=="session.resume" {
                let name=params["session_id"].as_str().unwrap();
                g.0.event(Event::Result{id,result:Ok(json!({"stored_session_id":name,"session_id":format!("rt:{name}"),"model":"test-model","messages":[{"role":"user","content":"Start"}]}))});
            }
        }
    });
    sync(cx, rig.main);
    let chat = rig
        .main
        .read_with(cx, |root, cx| {
            let host = root.live.splits.as_ref().unwrap().host.as_ref().unwrap();
            let c = &cx.global::<Pcg>().0;
            assert_eq!(c.chat.id, "rt:b");
            assert!(c.effort_options(&c.tabs[0]).is_some());
            host.chat(c.tabs[0].view_id)
        })
        .unwrap();
    chat.update(cx, |ws, cx| {
        ws.handle_composer_action(ComposerAction::SelectEffort(EffortLevel::High), cx);
        ws.handle_transcript_action(TranscriptAction::CopyCode("clip".into()), cx);
    });
    cx.run_until_parked();
    let mut actions = Vec::new();
    while let Ok(cmd) = rig.wire.try_recv() {
        if let Command::Rpc { method, params, .. } = cmd
            && method == "session.mutate"
        {
            actions.push((params["session_id"].clone(), params["operation"].clone()));
        }
    }
    assert_eq!(actions, [(json!("rt:a"), json!("reasoning"))]);
    rig.main
        .read_with(cx, |root, cx| {
            assert_eq!(cx.global::<Pcg>().0.chat.id, "rt:b");
            assert!(root.shell.toasts.iter().any(|t| t.title == "Copied code"));
            assert!(chat.read(cx).shell.toasts.is_empty());
        })
        .unwrap();
}

#[gpui::test]
fn chats_share_the_window_but_not_the_editor(cx: &mut TestAppContext) {
    let first = divided(saved(&["a", "b"], 1, &[]), Edge::Right);
    let rig = launch(cx, "pane-shell", vec![first], true);
    rig.main
        .update(cx, |ws, _, cx| {
            ws.live.splits.as_mut().unwrap().host = Some(Default::default());
            cx.notify();
        })
        .unwrap();
    sync(cx, rig.main);
    rig.main
        .read_with(cx, |root, cx| {
            let host = root.live.splits.as_ref().unwrap().host.as_ref().unwrap();
            let [left, right] = ["a", "b"].map(|key| host.chat(root.live.tab_view_ids[key]));
            assert_ne!(
                left.read(cx).composer_input.entity_id(),
                right.read(cx).composer_input.entity_id()
            );
            for pane in [left, right] {
                let chat = pane.read(cx);
                assert!(std::sync::Arc::ptr_eq(
                    &chat.secondary.upstream_arc(),
                    &root.secondary.upstream_arc()
                ));
                assert_eq!(
                    chat.gateway_input.entity_id(),
                    root.gateway_input.entity_id()
                );
                assert_eq!(chat.token_input.entity_id(), root.token_input.entity_id());
                assert_eq!(chat.rename_input.entity_id(), root.rename_input.entity_id());
                assert_eq!(
                    chat.first_run.url_input.entity_id(),
                    root.first_run.url_input.entity_id()
                );
                assert_eq!(
                    chat.group_chats.search_input.entity_id(),
                    root.group_chats.search_input.entity_id()
                );
                assert_eq!(
                    chat.browser_pane.url_input.entity_id(),
                    root.browser_pane.url_input.entity_id()
                );
                assert!(chat.shell.tabs.is_empty());
            }
        })
        .unwrap();
}
