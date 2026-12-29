use std::time::Duration;

use gpui::{BorrowAppContext, TestAppContext};
use serde_json::{Value, json};
use wings_composer::ComposerInputEvent;
use wings_composer::model::ComposerAction;

use super::split_note;
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::plugin_host::tests::{Live, live, starting};

pub(in crate::plugin_host) fn enter(live: &mut Live, text: &str) {
    live.edit(|ws, _, cx| {
        ws.composer_input.update(cx, |input, cx| {
            input.set_text(text, cx);
            cx.emit(ComposerInputEvent::Submit(text.into()));
        });
    });
}

pub(super) fn composer(live: &mut Live) -> String {
    live.edit(|ws, _, cx| ws.composer_input.read(cx).text().to_owned())
}

/// `(text, api_text)` of every message that went out.
pub(in crate::plugin_host) fn sent(live: &mut Live) -> Vec<(Value, Value)> {
    let all = live.requests().into_iter();
    all.filter(|(method, _)| method == "prompt.submit")
        .map(|(_, p)| (p["text"].clone(), p["api_text"].clone()))
        .collect()
}

pub(in crate::plugin_host) fn with_middleware(cx: &mut TestAppContext) -> Live {
    let mut live = live(cx);
    live.report(json!({ "op": "contributions", "middleware": 1 }));
    live
}

pub(in crate::plugin_host) fn asked(live: &Live) -> Vec<Value> {
    live.posted("middleware")
}

fn answer(live: &mut Live, seq: &Value, draft: Value) {
    live.report(json!({ "op": "middleware", "seq": seq, "draft": draft }));
}

/// Ids of the rows shown as waiting.
fn waiting(live: &mut Live) -> Vec<String> {
    live.edit(|ws, _, _| ws.workspace.composer.queue_ui.waiting.clone())
}

#[gpui::test]
fn a_stalled_loader_without_message_plugins_releases_the_draft(cx: &mut TestAppContext) {
    let mut live = starting(cx);
    let disk = crate::plugin_host::store::tests::Disk::new();
    disk.plugin("plain");
    let found = crate::plugin_host::store::scan_in(&disk.root, &disk.config, "");
    live.edit(|ws, window, cx| crate::plugin_host::apply(ws, found, window, cx));
    enter(&mut live, "early");
    assert!(sent(&mut live).is_empty());
    live.wait(Duration::from_secs(5));
    assert_eq!(sent(&mut live), [(json!("early"), Value::Null)]);
    live.report(json!({ "op": "ready" }));
    assert!(sent(&mut live).is_empty());
}

#[gpui::test]
fn a_possible_handler_waits_for_ready_or_an_explicit_click(cx: &mut TestAppContext) {
    use crate::plugin_host::{apply, log, store};
    let mut live = starting(cx);
    let disk = store::tests::Disk::new();
    let file = disk.plugin("filter");
    std::fs::write(file, "const area = 'composer.middleware'").unwrap();
    let found = store::scan_in(&disk.root, &disk.config, "");
    log::LINES.take();
    live.edit(|ws, window, cx| {
        apply(ws, found, window, cx);
        log::watch_start(7, cx);
        log::progress(
            &json!({"op":"bridge", "method":"readPluginSourceTicket", "args":["private"]}),
            cx,
        );
    });
    enter(&mut live, "first");
    enter(&mut live, "second");
    live.wait(Duration::from_secs(11));
    assert!(sent(&mut live).is_empty());
    let ui = live.edit(|ws, _, _| ws.workspace.composer.queue_ui.clone());
    let (view, name) = ui.plugin_delay.unwrap();
    assert_eq!(name, "filter");
    assert_eq!(ui.skip_plugins.as_ref(), ui.waiting.first());
    let click = ComposerAction::SendWithoutPlugins(view, ui.waiting[0].clone());
    live.edit(|ws, _, cx| ws.handle_composer_action(click.clone(), cx));
    assert_eq!(sent(&mut live), [(json!("first"), Value::Null)]);
    live.edit(|ws, _, cx| ws.handle_composer_action(click, cx));
    assert!(sent(&mut live).is_empty());
    live.report(json!({"op":"contributions", "middleware":1, "middlewareBy":["filter"]}));
    live.report(json!({"op":"ready"}));
    let questions = asked(&live);
    assert_eq!(questions.len(), 1);
    assert_eq!(questions[0]["draft"]["text"], "second");
    let lines = log::LINES.take().join(" ");
    assert!(lines.contains("after 10 s: reading or starting a plugin"));
    assert!(lines.contains("ready after") && !lines.contains("private"));
}

#[gpui::test]
fn a_slow_handler_is_waited_for_and_never_blocks_typing(cx: &mut TestAppContext) {
    let mut live = with_middleware(cx);
    enter(&mut live, "my password is hunter2");
    let ask = asked(&live);
    assert_eq!(ask[0]["draft"], json!({ "text": "my password is hunter2" }));
    assert_eq!(waiting(&mut live).len(), 1);
    live.edit(|ws, _, cx| {
        ws.composer_input.update(cx, |i, cx| i.set_text("next", cx));
        ws.workspace.composer.text = "next".into();
        ws.flush_live_draft(cx);
    });
    for _ in 0..60 {
        live.wait(Duration::from_secs(5));
    }
    assert!(sent(&mut live).is_empty(), "five minutes later");
    answer(
        &mut live,
        &ask[0]["seq"],
        json!({ "text": "my password is ***" }),
    );
    assert_eq!(
        sent(&mut live),
        [(json!("my password is ***"), Value::Null)]
    );
    assert_eq!(
        (composer(&mut live).as_str(), waiting(&mut live).len()),
        ("next", 0)
    );
}

#[gpui::test]
fn context_for_the_agent_stays_out_of_the_chat(cx: &mut TestAppContext) {
    let mut live = with_middleware(cx);
    enter(&mut live, "hi");
    let seq = asked(&live)[0]["seq"].clone();
    let draft = json!({ "text": "hi\n[time: noon]", "userText": "hi" });
    answer(&mut live, &seq, draft);
    assert_eq!(sent(&mut live), [(json!("hi"), json!("hi\n[time: noon]"))]);

    let note = |text: &str, typed: Option<&str>| split_note(text.into(), typed.map(str::to_owned));
    assert_eq!(note("ab", Some("a")), ("a".into(), "b".into()));
    assert_eq!(note("xb", Some("a")), ("xb".into(), String::new()));
    assert_eq!(note("a", Some("a")), ("a".into(), String::new()));
}

#[gpui::test]
fn the_user_can_take_a_waiting_message_back(cx: &mut TestAppContext) {
    let mut live = with_middleware(cx);
    enter(&mut live, "secret");
    let seq = asked(&live)[0]["seq"].clone();
    let id = waiting(&mut live).remove(0);
    live.edit(|ws, _, cx| ws.handle_queue_action(ComposerAction::RemoveQueuedMessage(id), cx));
    assert_eq!(composer(&mut live), "secret");
    answer(&mut live, &seq, json!({ "text": "secret" }));
    assert!(sent(&mut live).is_empty(), "the late answer sends nothing");
}

#[gpui::test]
fn a_handler_that_cancels_returns_the_message(cx: &mut TestAppContext) {
    let mut live = with_middleware(cx);
    enter(&mut live, "secret");
    let seq = asked(&live)[0]["seq"].clone();
    live.report(json!({ "op": "middleware", "seq": seq, "cancelled": true }));
    assert_eq!(composer(&mut live), "secret");
    assert!(sent(&mut live).is_empty() && waiting(&mut live).is_empty());
}

#[gpui::test]
fn a_crash_returns_the_message_unsent(cx: &mut TestAppContext) {
    let mut live = with_middleware(cx);
    enter(&mut live, "crash");
    assert_eq!(asked(&live).len(), 1);
    live.edit(|_, window, cx| crate::plugin_host::restart(window, cx));
    assert_eq!(composer(&mut live), "crash");
    assert!(sent(&mut live).is_empty());
    // Sent again before the page is back, it waits for the page.
    enter(&mut live, "crash");
    assert_eq!(waiting(&mut live).len(), 1);
    assert!(sent(&mut live).is_empty());
}

#[gpui::test]
fn a_message_sent_while_plugins_start_waits_for_them(cx: &mut TestAppContext) {
    let mut live = starting(cx);
    enter(&mut live, "early");
    assert!(asked(&live).is_empty() && sent(&mut live).is_empty());
    live.report(json!({ "op": "contributions", "middleware": 1 }));
    live.report(json!({ "op": "ready" }));
    let ask = asked(&live);
    assert_eq!(ask[0]["draft"]["text"], "early");
    answer(&mut live, &ask[0]["seq"], json!({ "text": "early!" }));
    assert_eq!(sent(&mut live), [(json!("early!"), Value::Null)]);
}

#[gpui::test]
fn without_a_handler_a_startup_message_goes_out_unasked(cx: &mut TestAppContext) {
    let mut live = starting(cx);
    enter(&mut live, "early");
    live.report(json!({ "op": "ready" }));
    assert_eq!(sent(&mut live), [(json!("early"), Value::Null)]);
    assert!(asked(&live).is_empty());
}

#[gpui::test]
fn a_second_window_waits_and_shows_its_own_message(cx: &mut TestAppContext) {
    let mut live = with_middleware(cx);
    let other = live.second_window();
    other
        .update(&mut live.cx, |ws, window, cx| {
            cx.update_global::<Pcg, _>(|g, _| {
                g.0.new_tab();
                let at = g.0.selected;
                g.0.tabs[at].chat.id = "sess-2".into();
            });
            ws.sync_live_after(window, cx);
            ws.composer_input.update(cx, |input, cx| {
                input.set_text("from two", cx);
                cx.emit(ComposerInputEvent::Submit("from two".into()));
            });
        })
        .expect("window");
    live.cx.run_until_parked();
    let ask = asked(&live);
    assert_eq!(
        (ask.len(), &ask[0]["draft"]["text"]),
        (1, &json!("from two"))
    );
    answer(&mut live, &ask[0]["seq"], json!({ "text": "TWO" }));
    let all = live.requests();
    let out: Vec<_> = all.iter().filter(|(m, _)| m == "prompt.submit").collect();
    assert_eq!(out.len(), 1);
    assert_eq!(
        (&out[0].1["session_id"], &out[0].1["text"]),
        (&json!("sess-2"), &json!("TWO"))
    );
}

fn send_in_room(live: &mut Live, text: &str) {
    use crate::workspace_mutations::group_chat_glue::room_tests;
    live.edit(|ws, _, _| ws.workspace.is_online = true);
    assert!(live.edit(|ws, window, cx| room_tests::send_in_room(ws, text, window, cx)));
}

fn sent_to_rooms(live: &mut Live) -> Vec<Value> {
    let mut all = live.requests();
    all.retain(|(method, _)| method == "groups.send");
    all.iter()
        .map(|(_, p)| p["payload"]["text"].clone())
        .collect()
}

#[gpui::test]
fn a_group_chat_message_waits_for_the_handler_too(cx: &mut TestAppContext) {
    let mut live = with_middleware(cx);
    send_in_room(&mut live, "my secret");
    assert!(
        sent_to_rooms(&mut live).is_empty(),
        "it left without asking"
    );
    let ask = asked(&live);
    assert_eq!(ask[0]["draft"]["text"], "my secret");
    answer(&mut live, &ask[0]["seq"], json!({ "text": "[removed]" }));
    assert_eq!(sent_to_rooms(&mut live), [json!("[removed]")]);
}

#[gpui::test]
fn a_cancelled_group_chat_message_stays_in_the_room(cx: &mut TestAppContext) {
    let mut live = with_middleware(cx);
    send_in_room(&mut live, "my secret");
    let seq = asked(&live)[0]["seq"].clone();
    live.report(json!({ "op": "middleware", "seq": seq, "cancelled": true }));
    assert!(sent_to_rooms(&mut live).is_empty());
    live.edit(|ws, _, _| {
        let room = ws.group_chats.active_room.as_ref().unwrap();
        assert_eq!((room.sending, room.draft.as_str()), (false, "my secret"));
        assert!(room.error.is_some());
    });
}

#[gpui::test]
fn quick_entry_text_waits_for_the_handler_too(cx: &mut TestAppContext) {
    use crate::quick_entry::{Target, deliver};
    let mut live = with_middleware(cx);
    live.edit(|_, _, cx| {
        let send = |app: &mut gpui::App| {
            deliver(Target::Current, None, "my secret".into(), app, |kept, _| {
                assert!(kept.is_none(), "it was sent");
            });
        };
        cx.defer(send);
    });
    assert!(sent(&mut live).is_empty(), "it left without asking");
    let ask = asked(&live);
    assert_eq!(ask[0]["draft"]["text"], "my secret");
    answer(&mut live, &ask[0]["seq"], json!({ "text": "[removed]" }));
    assert_eq!(sent(&mut live), [(json!("[removed]"), Value::Null)]);

    // With plugins that crashed for good, nothing goes out.
    live.edit(|_, _, cx| {
        crate::plugin_host::with(cx, |host| {
            (host.gave_up, host.had_middleware) = (true, Some(true));
        });
        cx.defer(|app| {
            deliver(Target::New, None, "my secret".into(), app, |kept, _| {
                assert!(kept.is_some(), "the window keeps the words");
            });
        });
    });
    assert!(sent(&mut live).is_empty());
}
