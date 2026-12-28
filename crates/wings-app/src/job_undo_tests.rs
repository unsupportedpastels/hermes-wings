use super::*;
use crate::fixture_loader::LoadedWorkspace;
use crate::workspace::ConnectionMode;
use crate::{RuntimeOptions, install_test_guards};
use gpui::{Modifiers, TestAppContext, VisualTestContext, WindowHandle};
use serde_json::json;
use std::cell::RefCell;
use wings_protocol::core::chat::Chat;

type Asked = Rc<RefCell<Vec<(Ask, Key, async_channel::Sender<Answer>)>>>;

fn chat(id: &str) -> Chat {
    let saved =
        json!({"success": true, "name": "Rent", "saved_without_card": {"job_id": "abc123"}});
    Chat::snapshot(
        &json!({"session_id": id, "stored_session_id": id, "messages": [
            {"role": "user", "text": "Remind me", "row_id": 1},
            {"role": "assistant", "text": "", "row_id": 2,
                "tool_calls": [{"id": "c1", "function": {"name": "cronjob", "arguments": "{}"}}]},
            {"role": "tool", "name": "cronjob", "tool_call_id": "c1", "row_id": 3,
                "content": saved.to_string()},
            {"role": "assistant", "text": "I saved it.", "row_id": 4},
        ]}),
    )
}

fn open(cx: &mut TestAppContext) -> (WindowHandle<Ws>, VisualTestContext, Asked) {
    install_test_guards();
    let asked = Asked::default();
    let log = Rc::clone(&asked);
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    cx.update(|cx| {
        let mut c = Client::new(tx);
        c.connect(wings_protocol::api::Connection {
            url: "https://one.example.test".into(),
            profile: "default".into(),
            ..Default::default()
        });
        c.phase = Phase::Online;
        let mut tabs = vec![Tab::new(1), Tab::new(2)];
        (tabs[0].chat, tabs[1].chat) = (chat("s1"), chat("s2"));
        (c.tabs, c.selected) = (tabs, 0);
        cx.set_global(Pcg(c));
        cx.set_global(JobUndo {
            send: Some(Rc::new(move |ask, key, _| {
                let (tx, rx) = async_channel::bounded(1);
                log.borrow_mut().push((ask, key.clone(), tx));
                rx
            })),
            ..JobUndo::default()
        });
    });
    let win = cx.add_window(|_, cx| {
        let base = LoadedWorkspace::empty(None);
        Ws::from_loaded(
            base,
            ConnectionMode::Connected,
            RuntimeOptions::default(),
            cx,
        )
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    show(win, &mut vcx, 0);
    (win, vcx, asked)
}

fn show(win: WindowHandle<Ws>, vcx: &mut VisualTestContext, ix: usize) {
    win.update(vcx, |ws, _, cx| {
        cx.update_global::<Pcg, _>(|g, _| g.0.selected = ix);
        ws.project_client_now(cx);
        cx.notify();
    })
    .unwrap();
    for _ in 0..3 {
        win.update(vcx, |_, _, cx| cx.notify()).unwrap();
        vcx.run_until_parked();
    }
}

fn state(win: WindowHandle<Ws>, vcx: &VisualTestContext) -> JobState {
    win.read_with(vcx, |ws, _| {
        let messages = &ws.workspace.transcript.messages;
        let reply = messages.iter().find(|m| m.content == "I saved it.");
        let jobs = &reply.expect("the reply").saved_jobs;
        assert_eq!((jobs.len(), jobs[0].name.as_str()), (1, "Rent"));
        jobs[0].state
    })
    .unwrap()
}

fn click(vcx: &mut VisualTestContext) {
    let at = vcx
        .debug_bounds("cron-undo")
        .expect("Undo is drawn")
        .center();
    vcx.simulate_click(at, Modifiers::default());
    vcx.run_until_parked();
}

fn answer(asked: &Asked, vcx: &mut VisualTestContext, at: usize, say: Answer) {
    asked.borrow()[at].2.try_send(say).unwrap();
    vcx.run_until_parked();
}

#[gpui::test]
fn a_job_is_read_once_and_undone_in_its_own_chat(cx: &mut TestAppContext) {
    let (win, mut vcx, asked) = open(cx);
    show(win, &mut vcx, 0);
    let asks = |asked: &Asked| asked.borrow().iter().map(|a| a.0).collect::<Vec<_>>();
    assert_eq!(
        asks(&asked),
        [Ask::Read],
        "one read, however often it is drawn"
    );
    answer(&asked, &mut vcx, 0, Answer::Done);
    click(&mut vcx);
    assert_eq!(state(win, &vcx), JobState::Removing);
    assert_eq!(asks(&asked), [Ask::Read, Ask::Remove]);
    assert_eq!(asked.borrow()[1].1.chat, "s1");
    // A copy of the chat with the same job keeps its own Undo.
    show(win, &mut vcx, 1);
    assert_eq!(state(win, &vcx), JobState::Saved);
    // The click is settled while its chat is off screen.
    answer(&asked, &mut vcx, 1, Answer::Gone);
    show(win, &mut vcx, 0);
    assert_eq!(state(win, &vcx), JobState::Removed);
    assert!(vcx.debug_bounds("cron-undo").is_none());
    assert!(vcx.debug_bounds("cron-undo-reply").is_some());
}

#[gpui::test]
fn a_failed_undo_can_be_tried_again_and_a_job_removed_elsewhere_has_none(cx: &mut TestAppContext) {
    let (win, mut vcx, asked) = open(cx);
    answer(&asked, &mut vcx, 0, Answer::Failed);
    assert_eq!(
        state(win, &vcx),
        JobState::Saved,
        "a failed read says nothing"
    );
    click(&mut vcx);
    answer(&asked, &mut vcx, 1, Answer::Failed);
    assert_eq!(state(win, &vcx), JobState::Failed);
    click(&mut vcx);
    assert_eq!(asked.borrow().len(), 3);
    show(win, &mut vcx, 1);
    answer(&asked, &mut vcx, 3, Answer::Gone);
    show(win, &mut vcx, 1);
    assert_eq!(state(win, &vcx), JobState::Gone);
    assert!(vcx.debug_bounds("cron-undo-reply").is_none());
}

#[test]
fn a_job_is_only_removed_on_the_machine_its_chat_is_on() {
    assert!(same_machine("https://a.test", "wss://a.test/api/ws"));
    assert!(!same_machine("https://a.test", "https://b.test"));
    assert!(!same_machine(
        "http://localhost:9119",
        "http://localhost:9120"
    ));
}

/// A job of another machine's chat is read and removed there, never here.
#[gpui::test]
fn a_job_on_another_machine_is_asked_there(cx: &mut TestAppContext) {
    let (win, mut vcx, asked) = open(cx);
    asked.borrow_mut().clear();
    let far = remote_owner::encode("undo-far", "default");
    let account = wings_protocol::api::Connection {
        url: "https://two.example.test".into(),
        ..Default::default()
    };
    remote_owner::register(&far, &account);
    vcx.update(|_, cx| {
        cx.update_global::<Pcg, _>(|g, _| g.0.tabs[1].profile.clone_from(&far));
    });
    show(win, &mut vcx, 1);
    let undo = |ws: &mut Ws, _: &mut gpui::Window, cx: &mut Cx<'_>| undo(ws, "abc123", cx);
    win.update(&mut vcx, undo).unwrap();
    let all = asked.borrow();
    assert!(!all.is_empty());
    for (_, key, _) in all.iter() {
        assert_eq!(
            (key.gateway.as_str(), &key.profile),
            ("https://two.example.test", &far)
        );
    }
}
