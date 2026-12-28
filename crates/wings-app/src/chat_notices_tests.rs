use super::*;
use crate::fixture_loader::LoadedWorkspace;
use crate::workspace::ConnectionMode;
use crate::{RuntimeOptions, install_test_guards};
use gpui::{TestAppContext, WindowHandle};
use serde_json::{Value, json};

fn open(cx: &mut TestAppContext) -> WindowHandle<Ws> {
    install_test_guards();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    cx.update(|cx| {
        let mut c = Client::new(tx);
        c.tabs = vec![Tab::new(1), Tab::new(2), Tab::new(3)];
        cx.set_global(Pcg(c));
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
    look(win, cx);
    win
}

fn look(win: WindowHandle<Ws>, cx: &mut TestAppContext) -> Vec<(String, Option<String>)> {
    win.update(cx, |ws, _, cx| {
        ws.shell.toasts.clear();
        sync(ws, cx);
        let toasts = ws.shell.toasts.iter();
        toasts
            .map(|t| (t.title.to_string(), t.action_command.clone()))
            .collect()
    })
    .unwrap()
}

fn event(cx: &mut TestAppContext, tab: usize, seq: u64, kind: &str, payload: Value) {
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            let event = json!({"type": kind, "seq": seq, "payload": payload});
            g.0.tabs[tab].chat.receive(&event);
        });
    });
}

#[gpui::test]
fn an_error_is_told_once_and_only_for_a_chat_that_is_not_on_screen(cx: &mut TestAppContext) {
    let win = open(cx);
    for tab in 0..2 {
        event(cx, tab, 1, "error", json!({"message": "The model is gone"}));
    }
    let title = s::ASSISTANT_THREAD_ERROR_TOAST_TITLE.to_owned();
    assert_eq!(look(win, cx), [(title, None)]);
    assert!(look(win, cx).is_empty());
}

#[gpui::test]
fn a_full_disk_is_one_message_for_all_its_chats(cx: &mut TestAppContext) {
    let win = open(cx);
    for tab in 1..3 {
        event(
            cx,
            tab,
            1,
            "error",
            json!({"message": "No space left on device"}),
        );
    }
    let title = s::NOTIFICATIONS_ERRORS_DISK_FULL.to_owned();
    assert_eq!(look(win, cx), [(title, None)]);
}

#[gpui::test]
fn a_new_window_does_not_repeat_old_news(cx: &mut TestAppContext) {
    let win = open(cx);
    event(cx, 1, 1, "error", json!({"message": "The model is gone"}));
    win.update(cx, |ws, _, _| ws.chat_notices = ChatNotices::default())
        .unwrap();
    assert!(look(win, cx).is_empty());
}

#[gpui::test]
fn an_approval_that_ran_out_leads_to_its_setting(cx: &mut TestAppContext) {
    let win = open(cx);
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            let news = ChatNews::ApprovalTimedOut {
                kind: "approval_timed_out:command".into(),
                name: "approval".into(),
            };
            let tab = &g.0.tabs[0];
            let toast = super::news(tab, true, &news).expect("a message");
            assert_eq!(toast.action_command.as_deref(), Some("warning:safety"));
        });
    });
    assert!(look(win, cx).is_empty());
}

#[gpui::test]
fn a_queued_message_is_dropped_only_when_its_chat_is_gone(cx: &mut TestAppContext) {
    use wings_protocol::core::queue::{QUEUE_STUCK_ERROR, QueuedPrompt};
    let win = open(cx);
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            let tab = &mut g.0.tabs[1];
            (tab.error, tab.queue.parked) = (QUEUE_STUCK_ERROR.into(), true);
            tab.queue.entries.push(QueuedPrompt {
                id: "q1".into(),
                text: "later".into(),
                attachments: Vec::new(),
                expanded: false,
                reply_to: None,
            });
            assert_eq!(stuck(&g.0, Some(1)), [(2, "q1".to_owned())]);
            assert!(stuck(&g.0, Some(2)).is_empty(), "the user sees it there");
        });
    });
    let mut settle = |gone| {
        win.update(cx, |ws, _, cx| {
            ws.shell.toasts.clear();
            settle_stuck(ws, 2, "q1", gone, cx);
            let left = cx.global::<Pcg>().0.tabs[1].queue.entries.len();
            let title = ws.shell.toasts.first().map(|t| t.title.to_string());
            (left, title)
        })
        .unwrap()
    };
    assert_eq!(
        settle(false),
        (1, Some(s::COMPOSER_QUEUE_STUCK_TITLE.to_owned()))
    );
    assert_eq!(
        settle(true),
        (0, Some(s::COMPOSER_QUEUE_DROPPED_TITLE.to_owned()))
    );
    assert_eq!(settle(true), (0, None));
}

#[test]
fn a_full_disk_is_one_desktop_alert_for_an_agent() {
    use crate::live_bridge::native_notify::NativeNotifyKind;
    use crate::workspace::sounds_glue::{TabMeta, build_turn_request};
    let key = |chat: &str, error: &str| {
        let meta = TabMeta {
            error: error.into(),
            ..TabMeta::default()
        };
        build_turn_request(NativeNotifyKind::TurnError, chat, Some(&meta), "", &[]).coalesce_key
    };
    let full = "OSError: No space left on device";
    assert!(key("a", full).is_some());
    assert_eq!(key("a", full), key("b", full));
    assert_eq!(key("a", "The model is gone"), None);
}
