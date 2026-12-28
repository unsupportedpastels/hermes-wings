use super::*;

fn click_card(v: &mut VisualTestContext) {
    v.run_until_parked();
    let at = v
        .debug_bounds("portal-agent-chat-default")
        .unwrap()
        .center();
    v.simulate_click(at, gpui::Modifiers::none());
    v.run_until_parked();
}

#[gpui::test]
fn mounted_agent_card_in_a_fresh_second_window_preserves_first_chat(cx: &mut TestAppContext) {
    let _bot = force_bot_mode(true);
    let (first, mut v1, mut rx) = setup_online(cx);
    let shared = first
        .update(&mut v1, |ws, _, cx| {
            ws.live.multi_window_pinned = true;
            let view = cx.global::<Pcg>().0.tabs[0].view_id;
            ws.live_draft = Some((ws.live.connection_generation, view, String::new()));
            view
        })
        .unwrap();
    let second = cx.open_window(gpui::size(gpui::px(1440.), gpui::px(900.)), |w, cx| {
        let mut ws = WingsWorkspace::new_for_options(RuntimeOptions::default(), w, cx);
        ws.connection_mode = ConnectionMode::Connected;
        ws.live.multi_window_pinned = true;
        ws.live_draft = Some((ws.live.connection_generation, shared, String::new()));
        ws.sync_from_client(w, cx);
        ws
    });
    let mut v2 = VisualTestContext::from_window(second.into(), cx);
    while rx.try_recv().is_ok() {}
    click_card(&mut v2);
    complete_bot_open(cx, second, &mut v2, &mut rx, None, ("root", "tip", "sub"));
    for (win, v, expected) in [(second, &mut v2, "tip"), (first, &mut v1, "sess-1")] {
        win.update(v, |ws, w, cx| {
            ws.sync_from_client(w, cx);
            let c = &cx.global::<Pcg>().0;
            assert_eq!(c.tabs.len(), 2);
            let view = ws.live_draft.as_ref().unwrap().1;
            let tab = c.tabs.iter().find(|t| t.view_id == view).unwrap();
            assert_eq!(tab.chat.id, expected);
            assert_eq!(
                tab.bot_root.as_deref(),
                (expected == "tip").then_some("root")
            );
        })
        .unwrap();
    }
}

#[gpui::test]
fn mounted_agent_card_offline_does_not_replace_chat_then_retries(cx: &mut TestAppContext) {
    let _bot = force_bot_mode(true);
    let (win, mut v, mut rx) = setup_online(cx);
    win.update(&mut v, |ws, w, cx| {
        cx.global_mut::<Pcg>().0.phase = Phase::Lost;
        ws.sync_from_client(w, cx);
        cx.notify();
    })
    .unwrap();
    while rx.try_recv().is_ok() {}
    click_card(&mut v);
    assert!(drain_rpcs(&mut rx, "session.list").is_empty());
    win.update(&mut v, |ws, w, cx| {
        assert!(!toast_titles(ws).is_empty());
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.tabs.len(), 1);
        assert_eq!(c.tabs[0].chat.id, "sess-1");
        assert!(c.bot_pending().is_none());
        cx.global_mut::<Pcg>().0.phase = Phase::Online;
        ws.sync_from_client(w, cx);
        cx.notify();
    })
    .unwrap();
    click_card(&mut v);
    complete_bot_open(cx, win, &mut v, &mut rx, None, ("root", "tip", "sub"));
    cx.update(|cx| assert_eq!(cx.global::<Pcg>().0.tabs[0].chat.id, "tip"));
}
