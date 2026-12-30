//! Two chats that open slowly side by side. Each waits, says so and sends on
//! its own; the one in front has no part in the other.
use super::*;
use std::time::Duration;

type Held = Vec<(u64, String)>;

/// Answers the resume of `name` alone.
fn answer(rig: &Rig, cx: &mut TestAppContext, name: &str, held: &mut Held) {
    let mut now = Vec::new();
    held.retain(|(id, chat)| {
        if chat != name {
            return true;
        }
        let result = json!({"session_id": format!("rt:{chat}"), "stored_session_id": chat,
            "messages": [{"row_id": 41, "role": "user", "content": "Original"}]});
        now.push(Event::Result {
            id: *id,
            result: Ok(result),
        });
        false
    });
    assert!(!now.is_empty(), "{name} was not asked for");
    events(rig, cx, now);
    sync(cx, rig.main);
}

/// The chats asked for, and the text that left, by session.
fn traffic(rig: &mut Rig) -> (Held, Vec<(String, String)>) {
    let (mut opened, mut sent) = (Vec::new(), Vec::new());
    while let Ok(command) = rig.wire.try_recv() {
        let Command::Rpc {
            id, method, params, ..
        } = command
        else {
            continue;
        };
        let text = |key: &str| params[key].as_str().unwrap_or_default().to_owned();
        match method.as_str() {
            "session.resume" => opened.push((id, text("session_id"))),
            "prompt.submit" => sent.push((text("session_id"), text("text"))),
            _ => {}
        }
    }
    (opened, sent)
}

fn notice(rig: &Rig, name: &str, cx: &TestAppContext) -> Option<String> {
    pane(rig, name, cx).read_with(cx, |ws, _| {
        let notice = ws.workspace.composer.connection_notice.as_ref();
        notice.map(|n| n.message.clone())
    })
}

#[gpui::test]
fn two_slow_chats_wait_say_so_and_send_apart(cx: &mut TestAppContext) {
    let window = divided(saved(&["a", "b"], 1, &[]), Edge::Right);
    let mut rig = launch(cx, "slow-pair", vec![window], true);
    resume(&mut rig, cx);
    sync(cx, rig.main);
    lose_and_redial(&rig, cx);
    let (mut held, sent) = traffic(&mut rig);
    assert!(sent.is_empty());

    let mut v = VisualTestContext::from_window(rig.main.into(), cx);
    for name in ["a", "b"] {
        let chat = pane(&rig, name, &v);
        v.update(|w, cx| w.focus(&chat.read(cx).composer_input.focus_handle(cx), cx));
        v.simulate_input(&format!("words for {name}"));
        v.simulate_keystrokes("enter");
        v.run_until_parked();
    }
    let (more, sent) = traffic(&mut rig);
    held.extend(more);
    assert_eq!(sent, [], "nothing may leave before the chat is open");
    cx.read_global::<Pcg, _>(|g, _| {
        for tab in &g.0.tabs {
            let own = format!("words for {}", tab.chat.stored);
            let queued: Vec<_> = tab.queue.entries.iter().map(|e| &e.text).collect();
            assert_eq!(queued, [&own]);
            assert_eq!(tab.draft, "");
        }
    });

    cx.executor().advance_clock(Duration::from_millis(2100));
    sync(cx, rig.main);
    let slow = wings_i18n::generated::strings::ASSISTANT_THREAD_WAITING_SLOW_RESPONSE;
    for name in ["a", "b"] {
        assert_eq!(notice(&rig, name, cx).as_deref(), Some(slow), "{name}");
    }

    answer(&rig, cx, "b", &mut held);
    let (_, sent) = traffic(&mut rig);
    assert_eq!(sent, [("rt:b".to_owned(), "words for b".to_owned())]);
    assert_eq!(notice(&rig, "b", cx), None);
    assert_eq!(notice(&rig, "a", cx).as_deref(), Some(slow));
    // The one that is not in front needs no click either.
    answer(&rig, cx, "a", &mut held);
    let (_, sent) = traffic(&mut rig);
    assert_eq!(sent, [("rt:a".to_owned(), "words for a".to_owned())]);
    assert_eq!(notice(&rig, "a", cx), None);
}

fn parked(cx: &TestAppContext, name: &str) -> bool {
    cx.read_global::<Pcg, _>(|g, _| {
        let tab = g.0.tabs.iter().find(|t| t.chat.stored == name).unwrap();
        assert_eq!(tab.queue.entries.len(), 1, "{name}");
        tab.queue.parked
    })
}

/// Two agents side by side; the chat of the first one still opens and has a
/// message waiting. The front is that chat.
fn waiting_pair(cx: &mut TestAppContext, name: &str) -> (Rig, Held) {
    let mut window = saved(&["a", "b"], 0, &[]);
    window.tabs[1].agent = "ops".into();
    let mut rig = launch(cx, name, vec![divided(window, Edge::Right)], true);
    sync(cx, rig.main);
    let (held, _) = traffic(&mut rig);
    let mut v = VisualTestContext::from_window(rig.main.into(), cx);
    act(&mut v, rig.main, Act::SelectTab("a".into()));
    let chat = pane(&rig, "a", &v);
    v.update(|w, cx| w.focus(&chat.read(cx).composer_input.focus_handle(cx), cx));
    v.simulate_input("words for a");
    v.simulate_keystrokes("enter");
    v.run_until_parked();
    assert!(!parked(cx, "a"));
    (rig, held)
}

/// Going to another agent pauses what waits in the chat that was left. A pane
/// that is still on screen was not left.
#[gpui::test]
fn a_click_into_another_agents_pane_leaves_the_waiting_one_alone(cx: &mut TestAppContext) {
    let (mut rig, mut held) = waiting_pair(cx, "slow-agents");
    let mut v = VisualTestContext::from_window(rig.main.into(), cx);
    act(&mut v, rig.main, Act::SelectTab("b".into()));
    sync(cx, rig.main);
    assert!(!parked(cx, "a"), "its pane is still there");
    let (more, _) = traffic(&mut rig);
    held.extend(more);
    answer(&rig, cx, "a", &mut held);
    let (_, sent) = traffic(&mut rig);
    assert_eq!(sent, [("rt:a".to_owned(), "words for a".to_owned())]);
}

#[gpui::test]
fn a_waiting_chat_that_leaves_the_screen_is_paused(cx: &mut TestAppContext) {
    let (mut rig, mut held) = waiting_pair(cx, "slow-left");
    // Its pane now shows a chat of the other agent.
    cx.update_global::<Pcg, _>(|g, _| assert!(g.0.open_agent_session("ops", "other")));
    sync(cx, rig.main);
    let shown = cx.read_global::<Pcg, _>(|g, _| {
        let tab = g.0.tabs.iter().find(|t| t.chat.stored == "a").unwrap();
        tab.view_id
    });
    let gone = rig.main.read_with(cx, |ws, _| {
        let layout = ws.live.splits.as_ref().unwrap();
        !layout
            .tree
            .on_screen()
            .contains(&shown.to_string().as_str())
    });
    assert!(gone.unwrap(), "the test needs the pane to be taken over");
    assert!(parked(cx, "a"));
    let (more, _) = traffic(&mut rig);
    held.extend(more);
    answer(&rig, cx, "a", &mut held);
    assert_eq!(traffic(&mut rig).1, []);
}

/// The jump a reader asked for in one pane outlasts a move to a pane whose chat
/// still opens, and never turns up there.
#[gpui::test]
fn a_wanted_message_stays_with_its_own_pane(cx: &mut TestAppContext) {
    use crate::workspace::workspace_scroll::timeline_glue::navigation as rail;
    let window = divided(saved(&["a", "b"], 0, &[]), Edge::Right);
    let mut rig = launch(cx, "wanted-pair", vec![window], true);
    sync(cx, rig.main);
    let (mut held, _) = traffic(&mut rig);
    let mut v = VisualTestContext::from_window(rig.main.into(), cx);
    act(&mut v, rig.main, Act::SelectTab("a".into()));
    let (more, _) = traffic(&mut rig);
    held.extend(more);
    let (id, _) = held.iter().find(|(_, chat)| chat == "a").unwrap();
    let long = json!({"session_id": "rt:a", "stored_session_id": "a", "message_count": 50,
        "messages_omitted": true, "messages": [{"row_id": 41, "role": "user", "content": "Late"}]});
    let result = Ok(long);
    events(&rig, cx, vec![Event::Result { id: *id, result }]);
    sync(cx, rig.main);
    let (a, b) = (pane(&rig, "a", cx), pane(&rig, "b", cx));
    a.update(cx, |ws, cx| rail::want_for_test(ws, 7, cx));
    let wanted =
        |cx: &TestAppContext| [&a, &b].map(|p| p.read_with(cx, |ws, _| rail::wanted_for_test(ws)));
    assert_eq!(wanted(cx), [true, false]);
    for front in ["b", "a", "b"] {
        act(&mut v, rig.main, Act::SelectTab(front.into()));
        sync(cx, rig.main);
        assert_eq!(wanted(cx), [true, false], "{front} in front");
    }
}
