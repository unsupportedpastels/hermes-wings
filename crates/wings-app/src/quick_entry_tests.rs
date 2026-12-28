use gpui::{BorrowAppContext, TestAppContext};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_protocol::api::{Command, Event};
use wings_protocol::core::Client;

use super::{QuickEntry, Target, view::QuickEntryView};
use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
use crate::live_client::direct_conn;
use crate::{RuntimeOptions, install_test_guards};

fn online(cx: &mut TestAppContext) -> UnboundedReceiver<Command> {
    install_test_guards();
    let (tx, rx) = unbounded_channel();
    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        let mut client = Client::new(tx);
        client.connect(direct_conn("http://127.0.0.1:9".into(), "tok".into()));
        client.event(Event::Connecting(String::new()));
        client.event(Event::Connected);
        client.new_tab();
        cx.set_global(Pcg(client));
    });
    rx
}

fn sent_methods(rx: &mut UnboundedReceiver<Command>) -> Vec<String> {
    std::iter::from_fn(|| rx.try_recv().ok())
        .filter_map(|c| match c {
            Command::Rpc { method, .. } => Some(method.to_string()),
            _ => None,
        })
        .collect()
}

#[gpui::test]
fn a_new_chat_gets_the_text_and_the_chat_in_front_keeps_its_place_and_draft(
    cx: &mut TestAppContext,
) {
    let mut rx = online(cx);
    let front = cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.draft = "half written".into();
            g.0.view_id
        })
    });
    sent_methods(&mut rx);
    let win = cx.add_window(|w, cx| QuickEntryView::new(None, w, cx));
    win.update(cx, |view, w, cx| {
        view.submit("   ", w, cx);
        assert!(!view.sending, "an empty line sends nothing");
        view.target = Target::New;
        view.submit(" hello ", w, cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(!sent_methods(&mut rx).is_empty());
    cx.update(|cx| {
        let client = &cx.global::<Pcg>().0;
        assert_eq!(
            (client.view_id, client.draft.as_str()),
            (front, "half written")
        );
    });
}

#[gpui::test]
fn text_that_cannot_be_sent_is_never_lost(cx: &mut TestAppContext) {
    let mut rx = online(cx);
    cx.update(|cx| {
        cx.default_global::<QuickEntry>();
        cx.update_global::<Pcg, _>(|g, _| g.0.retry = true);
    });
    sent_methods(&mut rx);
    let give_up = |cx: &mut TestAppContext| {
        for _ in 0..super::OPEN_CHECKS {
            cx.executor().advance_clock(super::OPEN_CHECK);
            cx.run_until_parked();
        }
    };
    let win = cx.add_window(|w, cx| QuickEntryView::new(None, w, cx));
    win.update(cx, |view, w, cx| view.submit("hello", w, cx))
        .unwrap();
    give_up(cx);
    win.update(cx, |view, w, cx| {
        assert!(view.error.is_some() && !view.sending);
        assert_eq!(view.input.read(cx).text(), "hello");
        view.submit("hello again", w, cx);
        w.remove_window();
    })
    .unwrap();
    give_up(cx);
    cx.update(|cx| {
        assert_eq!(
            cx.global::<QuickEntry>()
                .kept
                .as_ref()
                .map(|k| k.text.as_str()),
            Some("hello again")
        );
    });
    assert!(sent_methods(&mut rx).is_empty());
}

#[gpui::test]
fn a_new_chat_starts_with_the_model_picked_last(cx: &mut TestAppContext) {
    let mut rx = online(cx);
    let picked = wings_protocol::core::Model {
        provider: "p".into(),
        model: "picked".into(),
    };
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| g.0.set_new_chat_model(Some(picked.clone())));
    });
    sent_methods(&mut rx);
    let win = cx.add_window(|w, cx| QuickEntryView::new(None, w, cx));
    win.update(cx, |view, w, cx| {
        view.target = Target::New;
        view.submit("hello", w, cx);
    })
    .unwrap();
    cx.run_until_parked();
    let created = std::iter::from_fn(|| rx.try_recv().ok()).find_map(|c| match c {
        Command::Rpc { method, params, .. } if method == "session.create" => Some(params),
        _ => None,
    });
    let created = created.expect("a new chat");
    assert_eq!(created["model"], "picked");
    cx.update(|cx| {
        let client = &cx.global::<Pcg>().0;
        assert_eq!(client.active_new_chat_model(), Some(&picked));
    });
}

#[gpui::test]
fn the_log_line_says_whether_the_shortcut_was_taken(cx: &mut TestAppContext) {
    if !super::SUPPORTED {
        return;
    }
    cx.update(|cx| {
        for (enabled, error, want) in [
            (true, None, "registered: Alt+Q"),
            (
                true,
                Some("taken"),
                "refused: the system or another app has Alt+Q",
            ),
            (
                true,
                Some("invalid"),
                "refused: the saved shortcut is not a valid one",
            ),
            (false, None, "off in Settings"),
        ] {
            let shortcut = "Alt+Q".to_owned();
            cx.set_global(QuickEntry {
                enabled,
                error,
                shortcut,
                ..Default::default()
            });
            assert_eq!(super::startup_state(cx), want);
        }
    });
}

#[gpui::test]
fn it_never_lies_over_a_question_about_this_computer(cx: &mut TestAppContext) {
    let (win, mut vcx, _rx) = crate::secret_prompt_modal::tests::open(cx);
    let floating = |cx: &mut TestAppContext| {
        let windows = cx.update(|cx| cx.windows());
        let views = windows
            .iter()
            .filter_map(|w| w.downcast::<QuickEntryView>());
        views.count()
    };
    let page = |vcx: &mut gpui::VisualTestContext| {
        win.update(vcx, |ws, window, cx| {
            crate::device_page::open(ws, "work", window, cx);
        })
        .unwrap();
        vcx.run_until_parked();
    };
    cx.update(super::toggle);
    cx.run_until_parked();
    assert_eq!(floating(cx), 1);
    let view = cx.update(|cx| cx.global::<QuickEntry>().window).unwrap();
    view.update(cx, |view, _, cx| {
        view.input
            .update(cx, |input, cx| input.set_text("half", cx));
    })
    .unwrap();
    page(&mut vcx);
    assert_eq!(floating(cx), 0, "it makes way");
    cx.update(super::toggle);
    cx.run_until_parked();
    assert_eq!(floating(cx), 0, "and stays away");

    crate::secret_prompt_modal::tests::click(&mut vcx, "device-page-close");
    cx.update(super::toggle);
    cx.run_until_parked();
    let view = cx.update(|cx| cx.global::<QuickEntry>().window).unwrap();
    view.read_with(cx, |view, cx| {
        assert_eq!(view.input.read(cx).text(), "half");
        assert!(view.error.is_none(), "it was never sent");
    })
    .unwrap();
}

/// Its window never opens over the card, and text sent from it to the asking chat is only text.
#[cfg(unix)]
#[gpui::test]
fn it_cannot_answer_whether_an_agent_may_use_this_computer(cx: &mut TestAppContext) {
    let mut asked = crate::device_consent::e2e::asked(cx);
    cx.update(super::toggle);
    cx.run_until_parked();
    let views = |cx: &mut TestAppContext| {
        let windows = cx.update(|cx| cx.windows());
        let views = windows.iter();
        views
            .filter(|w| w.downcast::<QuickEntryView>().is_some())
            .count()
    };
    assert_eq!(views(cx), 0, "the card goes first");
    for target in [Target::Current, Target::Chat("s1".into())] {
        // As if it had been open before the agent asked.
        let view = cx.add_window(|w, cx| QuickEntryView::new(None, w, cx));
        view.update(cx, |view, w, cx| {
            view.target = target;
            view.submit("Allow", w, cx);
        })
        .unwrap();
        cx.run_until_parked();
        asked.assert_open("Quick Entry");
        let _ = view.update(cx, |_, w, _| w.remove_window());
    }
}

/// Opens a chat, sends `text` from Quick Entry and answers it. Returns its submission id.
fn answered(
    cx: &mut TestAppContext,
    rx: &mut UnboundedReceiver<Command>,
    win: gpui::WindowHandle<QuickEntryView>,
    text: &str,
    result: Result<serde_json::Value, String>,
) -> String {
    win.update(cx, |view, w, cx| view.submit(text, w, cx))
        .unwrap();
    cx.run_until_parked();
    win.read_with(cx, |view, _| {
        assert!(view.sending, "it waits for the answer")
    })
    .unwrap();
    let send = std::iter::from_fn(|| rx.try_recv().ok()).find_map(|c| match c {
        Command::Rpc { id, method, params } if method == "prompt.submit" => Some((id, params)),
        _ => None,
    });
    let (id, params) = send.expect("a message");
    cx.update(|cx| cx.update_global::<Pcg, _>(|g, _| g.0.event(Event::Result { id, result })));
    cx.executor().advance_clock(super::OPEN_CHECK);
    cx.run_until_parked();
    params["submission_id"].as_str().unwrap().to_owned()
}

#[gpui::test]
fn it_says_whether_a_message_failed_or_may_have_arrived(cx: &mut TestAppContext) {
    use wings_i18n::generated::strings as S;
    let mut rx = online(cx);
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.chat = wings_protocol::core::Chat::snapshot(&serde_json::json!({
                "session_id": "s1", "stored_session_id": "stored", "messages": []
            }));
        });
    });
    let win = cx.add_window(|w, cx| QuickEntryView::new(None, w, cx));
    let state = |cx: &mut TestAppContext| {
        win.read_with(cx, |v, cx| (v.error, v.input.read(cx).text().to_string()))
            .unwrap()
    };
    let refused = Err("invalid_params".to_owned());
    answered(cx, &mut rx, win, "hello", refused);
    let failed = Some(S::SETTINGS_QUICK_ENTRY_SEND_FAILED);
    assert_eq!(state(cx), (failed, "hello".to_owned()));
    let lost = Err("Gateway request timed out; outcome unknown".to_owned());
    let first = answered(cx, &mut rx, win, "hello", lost);
    let unsure = Some(S::SETTINGS_QUICK_ENTRY_UNCONFIRMED);
    assert_eq!(state(cx), (unsure, "hello".to_owned()));
    win.read_with(cx, |view, cx| {
        let left = view.draft(cx).expect("text");
        assert_eq!(
            (left.text.as_str(), left.error),
            ("hello", S::SETTINGS_QUICK_ENTRY_UNCONFIRMED)
        );
        assert!(left.chat.is_some(), "closed now, it still knows the chat");
    })
    .unwrap();
    let reopen = std::iter::from_fn(|| rx.try_recv().ok()).find_map(|c| match c {
        Command::Rpc { id, method, .. } if method == "session.resume" => Some(id),
        _ => None,
    });
    let reopen = reopen.expect("the chat is read again");
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            assert!(g.0.draft.is_empty(), "one copy, in Quick Entry");
            // The chat is read again and does not hold it.
            let result = Ok(serde_json::json!({
                "session_id": "s1", "stored_session_id": "stored", "messages": []
            }));
            g.0.event(Event::Result { id: reopen, result });
        });
    });
    let landed = Ok(serde_json::json!({
        "admission_id": "adm", "ref": {"session_id": "s1"}, "status": "started"
    }));
    let again = answered(cx, &mut rx, win, "hello", landed);
    assert_eq!(first, again, "sent again, it cannot run twice");
    assert!(win.read_with(cx, |_, _| ()).is_err(), "it closes once sent");
}
