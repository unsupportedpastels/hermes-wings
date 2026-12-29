use super::*;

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
