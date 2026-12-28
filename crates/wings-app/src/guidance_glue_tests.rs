use gpui::{BorrowAppContext, TestAppContext, WindowHandle};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_platform::device_flags;
use wings_protocol::api::{Command, Event};
use wings_protocol::core::Client;
use wings_shell::model::{GuidanceDialog, NavDestination, ShellAction};

use super::{Guidance, note_finished};
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
use crate::live_client::direct_conn;
use crate::workspace::{ConnectionMode, WingsWorkspace as Ws};
use crate::{RuntimeOptions, install_test_guards};

fn open(cx: &mut TestAppContext) -> (WindowHandle<Ws>, UnboundedReceiver<Command>) {
    install_test_guards();
    let (tx, rx) = unbounded_channel();
    let opts = RuntimeOptions::default();
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        let mut client = Client::new(tx);
        client.connect(direct_conn("http://127.0.0.1:9".into(), "tok".into()));
        client.event(Event::Connecting(String::new()));
        client.event(Event::Connected);
        cx.set_global(Pcg(client));
    });
    let base = LoadedWorkspace::empty(None);
    let win = cx.add_window(|_, cx| Ws::from_loaded(base, ConnectionMode::Connected, opts, cx));
    (win, rx)
}

fn consent_calls(rx: &mut UnboundedReceiver<Command>) -> Vec<(u64, String, Value)> {
    std::iter::from_fn(|| rx.try_recv().ok())
        .filter_map(|c| match c {
            Command::Rpc { id, method, params } if method.starts_with("shared_metrics.") => {
                Some((id, method.to_string(), params))
            }
            _ => None,
        })
        .collect()
}

fn reply(cx: &mut TestAppContext, id: u64, result: Value) {
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Result {
                id,
                result: Ok(result),
            });
        });
    });
    cx.run_until_parked();
}

fn run(ws: WindowHandle<Ws>, cx: &mut TestAppContext, cmd: &str) {
    ws.update(cx, |ws, w, cx| {
        ws.handle_shell_action(ShellAction::RunCommand(cmd.into()), w, cx);
    })
    .unwrap();
}

#[gpui::test]
fn usage_stats_is_read_once_per_agent_and_only_a_click_answers_it(cx: &mut TestAppContext) {
    let (win, mut rx) = open(cx);
    let sync = |cx: &mut TestAppContext| win.update(cx, |ws, _, cx| ws.sync_guidance(cx)).unwrap();
    sync(cx);
    let calls = consent_calls(&mut rx);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].1, "shared_metrics.status");
    assert_eq!(calls[0].2["profile"], "default");
    reply(
        cx,
        calls[0].0,
        json!({ "decided": false, "enabled": false, "send": false }),
    );

    // So does going to another agent and back.
    cx.update(|cx| {
        let guidance = cx.global_mut::<Guidance>();
        guidance.asked = Some(("http://127.0.0.1:9".into(), "other".into()));
        guidance.usage_offer = None;
    });
    sync(cx);
    // Later syncs, opening the tray and a reconnect read nothing again.
    run(win, cx, "notif:introduction");
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Disconnected("drop".into()));
            g.0.dial();
            g.0.event(Event::Connecting(String::new()));
            g.0.event(Event::Connected);
        });
    });
    sync(cx);
    sync(cx);
    assert!(consent_calls(&mut rx).is_empty());

    win.read_with(cx, |ws, _| assert!(ws.shell.guidance.usage_stats_due))
        .unwrap();
    run(win, cx, "notif:activate:usage-stats");
    run(win, cx, "notif:guide:close");
    assert!(
        consent_calls(&mut rx).is_empty(),
        "closing is not an answer"
    );
    run(win, cx, "notif:activate:usage-stats");
    run(win, cx, "notif:guide:stats-off");
    run(win, cx, "notif:guide:stats-share");
    let calls = consent_calls(&mut rx);
    assert_eq!(calls.len(), 1, "one answer while it is being saved");
    let expected =
        json!({ "enabled": false, "send": false, "first_run": true, "profile": "default" });
    assert_eq!(calls[0].2, expected);
    reply(
        cx,
        calls[0].0,
        json!({ "decided": true, "enabled": false, "send": false }),
    );
    win.read_with(cx, |ws, _| {
        assert!(!ws.shell.guidance.usage_stats_due && ws.shell.guidance.open.is_none());
    })
    .unwrap();
}

#[gpui::test]
fn a_newcomer_is_asked_after_two_finished_chats_until_they_answer(cx: &mut TestAppContext) {
    let (win, _rx) = open(cx);
    let dir = std::env::temp_dir().join(format!("wings-guidance-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("guidance.json");
    let start = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            cx.set_global(Guidance {
                path: Some(path.clone()),
                ..Default::default()
            });
        });
    };
    let due = |cx: &mut TestAppContext| {
        win.update(cx, |ws, _, cx| {
            ws.sync_guidance(cx);
            ws.shell.guidance.check_in_due
        })
        .unwrap()
    };
    let finish =
        |cx: &mut TestAppContext, sid: &str| cx.update(|cx| note_finished([sid].into_iter(), cx));

    device_flags::write_json(&path, &json!({ "newcomer": true })).unwrap();
    start(cx);
    finish(cx, "a");
    finish(cx, "a");
    assert!(!due(cx), "the same chat counts once");
    finish(cx, "b");
    start(cx);
    assert!(due(cx), "the count survives a restart");
    run(win, cx, "notif:activate:check-in");
    run(win, cx, "notif:guide:close");
    assert!(due(cx), "dismissing leaves it in the tray");
    run(win, cx, "notif:activate:check-in");
    run(win, cx, "notif:guide:going-well");
    start(cx);
    assert!(!due(cx), "an answer is final");

    device_flags::write_json(
        &path,
        &json!({ "newcomer": false, "finishedTaskChats": ["a", "b"] }),
    )
    .unwrap();
    start(cx);
    assert!(!due(cx), "someone who already used Hermes is not asked");
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn the_introduction_opens_over_chats_and_escape_closes_it(cx: &mut TestAppContext) {
    let (win, _rx) = open(cx);
    for cmd in ["notif:introduction", "notif:activate:first-time-splash"] {
        win.update(cx, |ws, _, _| {
            ws.shell.active_nav = NavDestination::Routines
        })
        .unwrap();
        run(win, cx, cmd);
        win.update(cx, |ws, w, cx| {
            assert_eq!(ws.shell.guidance.open, Some(GuidanceDialog::Introduction));
            assert_eq!(ws.shell.active_nav, NavDestination::Chats);
            let escape = gpui::KeyDownEvent {
                keystroke: gpui::Keystroke::parse("escape").unwrap(),
                is_held: false,
                prefer_character_input: false,
            };
            ws.handle_key_down(&escape, w, cx);
            assert_eq!(ws.shell.guidance.open, None);
        })
        .unwrap();
    }
}

fn ask(win: WindowHandle<Ws>, rx: &mut UnboundedReceiver<Command>, cx: &mut TestAppContext) {
    win.update(cx, |ws, _, cx| ws.sync_guidance(cx)).unwrap();
    let calls = consent_calls(rx);
    assert_eq!(calls.len(), 1, "the card and the bell share one read");
    assert_eq!(calls[0].1, "shared_metrics.status");
    reply(cx, calls[0].0, json!({ "decided": false }));
}

/// Whether the card and the bell ask, with the sidebar on screen or not.
fn asking(win: WindowHandle<Ws>, sidebar: bool, cx: &mut TestAppContext) -> (bool, bool) {
    win.update(cx, |ws, _, _| {
        ws.shell.active_nav = NavDestination::Chats;
        ws.shell.sidebar_open = sidebar;
        crate::usage_offer::place(ws);
        ws.sync_notifications(None);
        let rows = &ws.shell.notification_items;
        (
            ws.shell.guidance.usage_card_shown,
            rows.iter().any(|row| row.id == super::USAGE_STATS_ID),
        )
    })
    .unwrap()
}

#[gpui::test]
fn the_usage_question_is_in_one_place_and_one_answer_settles_it(cx: &mut TestAppContext) {
    for from_card in [true, false] {
        for share in [true, false] {
            let (win, mut rx) = open(cx);
            cx.update(|cx| cx.set_global(Guidance::default()));
            ask(win, &mut rx, cx);
            assert_eq!(asking(win, true, cx), (true, false));
            assert_eq!(asking(win, false, cx), (false, true));
            assert!(
                consent_calls(&mut rx).is_empty(),
                "showing it sends nothing"
            );

            if from_card {
                win.update(cx, |ws, _, cx| ws.answer_usage_stats(share, cx))
                    .unwrap();
            } else {
                run(win, cx, "notif:activate:usage-stats");
                let answer = if share { "share" } else { "off" };
                run(win, cx, &format!("notif:guide:stats-{answer}"));
            }
            // The other place takes no second answer while the first is saved.
            win.update(cx, |ws, _, cx| ws.answer_usage_stats(!share, cx))
                .unwrap();
            let calls = consent_calls(&mut rx);
            assert_eq!(calls.len(), 1);
            assert_eq!(calls[0].1, "shared_metrics.set");
            assert_eq!(calls[0].2["send"], share, "only a yes shares");
            assert_eq!(calls[0].2["enabled"], share);
            reply(cx, calls[0].0, json!({ "decided": true }));
            for sidebar in [true, false] {
                assert_eq!(asking(win, sidebar, cx), (false, false));
            }
            win.update(cx, |ws, _, cx| {
                ws.recheck_usage_stats(cx);
                ws.answer_usage_stats(true, cx);
                ws.sync_guidance(cx);
            })
            .unwrap();
            assert!(consent_calls(&mut rx).is_empty(), "it is settled");
        }
    }
}

#[gpui::test]
fn closing_the_card_moves_the_question_and_only_the_bell_clears_it(cx: &mut TestAppContext) {
    for close in ["card", "dialog", "escape", "row"] {
        let (win, mut rx) = open(cx);
        cx.update(|cx| cx.set_global(Guidance::default()));
        ask(win, &mut rx, cx);
        match close {
            "card" => win.update(cx, |ws, _, cx| ws.close_usage_card(cx)).unwrap(),
            "row" => run(win, cx, "notif:dismiss:usage-stats"),
            "dialog" => {
                run(win, cx, "notif:activate:usage-stats");
                run(win, cx, "notif:guide:close");
            }
            _ => {
                run(win, cx, "notif:activate:usage-stats");
                win.update(cx, |ws, _, cx| ws.close_guidance(cx)).unwrap();
            }
        }
        cx.run_until_parked();
        for sidebar in [true, false] {
            let want = match close {
                "card" => (false, true),
                "row" => (false, false),
                _ => (sidebar, !sidebar),
            };
            assert_eq!(asking(win, sidebar, cx), want, "{close} {sidebar}");
        }
        if close != "row" {
            continue;
        }
        win.update(cx, |ws, _, cx| {
            ws.recheck_usage_stats(cx);
            ws.sync_guidance(cx);
        })
        .unwrap();
        assert!(consent_calls(&mut rx).is_empty(), "{close} sent something");
    }
}

#[gpui::test]
fn an_answer_given_in_settings_ends_the_question(cx: &mut TestAppContext) {
    let (win, mut rx) = open(cx);
    ask(win, &mut rx, cx);
    let look = |rx: &mut UnboundedReceiver<Command>, cx: &mut TestAppContext| {
        win.update(cx, |ws, _, cx| ws.recheck_usage_stats(cx))
            .unwrap();
        let calls = consent_calls(rx);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].1, "shared_metrics.status");
        calls[0].0
    };
    let id = look(&mut rx, cx);
    reply(cx, id, json!({ "decided": false }));
    assert_eq!(asking(win, true, cx), (true, false), "still open");
    let id = look(&mut rx, cx);
    reply(cx, id, json!({ "decided": true }));
    assert_eq!(asking(win, true, cx), (false, false));
}

#[test]
fn only_an_undecided_server_keeps_the_question_open() {
    let offer = |reply| super::offer_of(&Ok(reply));
    assert_eq!(
        offer(json!({ "decided": false, "enabled": false })),
        Some(false)
    );
    assert_eq!(
        offer(json!({ "decided": false, "reask": true })),
        Some(true)
    );
    assert_eq!(offer(json!({ "decided": true })), None);
    assert_eq!(offer(json!({ "decided": "false" })), None);
    assert_eq!(offer(Value::Null), None);
    assert_eq!(super::offer_of(&Err("no such method".into())), None);
}
