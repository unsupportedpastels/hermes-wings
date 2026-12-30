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
