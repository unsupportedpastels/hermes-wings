use std::time::Duration;

use gpui::{EntityInputHandler, TestAppContext, VisualTestContext, WindowHandle};
use serde_json::{Value, json};
use tokio::sync::mpsc::unbounded_channel;
use wings_protocol::api::Event;
use wings_protocol::core::{Client, Phase};
use wings_ui::{tour_marks, work};

use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
use crate::live_client::live_pump;
use crate::live_client::stream_gate::Batch;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{LoadedWorkspace, RuntimeOptions, install_test_guards};

type Win = WindowHandle<WingsWorkspace>;

#[path = "cached_panes_renderfast_tests.rs"]
mod renderfast;

/// A connected window with a chat and the sidebar, the composer focused.
fn open(cx: &mut TestAppContext) -> (Win, VisualTestContext) {
    let (win, vcx, _rx) = open_with_rx(cx, false);
    (win, vcx)
}

fn open_with_rx(
    cx: &mut TestAppContext,
    connected_url: bool,
) -> (
    Win,
    VisualTestContext,
    tokio::sync::mpsc::UnboundedReceiver<wings_protocol::api::Command>,
) {
    install_test_guards();
    let (tx, rx) = unbounded_channel();
    let mut client = Client::new(tx);
    if connected_url {
        client.connect(wings_protocol::api::Connection {
            url: "https://gateway.invalid".into(),
            profile: "default".into(),
            ..Default::default()
        });
        client.event(Event::Connected);
    }
    client.phase = Phase::Online;
    client.tabs[0].chat.id = "s-1".into();
    client.tabs[0].chat.stored = "s-1".into();
    client.tabs[0].chat.push("user", "Hello".into());
    client.tabs[0].chat.push("assistant", "Hi there".into());
    let opts = RuntimeOptions::default();
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        cx.set_global(Pcg(client));
    });
    let win = cx.add_window(|_, cx| {
        let mode = ConnectionMode::Connected;
        WingsWorkspace::from_loaded(LoadedWorkspace::empty(None), mode, opts, cx)
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    win.update(&mut vcx, |ws, w, cx| {
        ws.shell.sidebar_open = true;
        ws.sync_live_after(w, cx);
        w.activate_window();
        ws.focus_composer(w, cx);
        cx.notify();
    })
    .unwrap();
    type_text(win, &mut vcx, "hello");
    vcx.run_until_parked();
    (win, vcx, rx)
}

fn type_text(win: Win, vcx: &mut VisualTestContext, text: &str) {
    win.update(vcx, |ws, w, cx| {
        ws.composer_input.update(cx, |input, cx| {
            EntityInputHandler::replace_text_in_range(input, None, text, w, cx);
        });
    })
    .unwrap();
    vcx.run_until_parked();
}

/// How often `change` had the sidebar, the chat and the window built.
fn builds(vcx: &mut VisualTestContext, change: impl FnOnce(&mut VisualTestContext)) -> [u64; 3] {
    let a = work::so_far();
    change(vcx);
    vcx.run_until_parked();
    let b = work::so_far();
    [
        b.sidebar_builds - a.sidebar_builds,
        b.chat_builds - a.chat_builds,
        b.window_builds - a.window_builds,
    ]
}

fn blink(vcx: &mut VisualTestContext) {
    vcx.executor().advance_clock(Duration::from_millis(530));
}

#[gpui::test]
fn typing_and_the_caret_leave_the_panes_alone(cx: &mut TestAppContext) {
    let (win, mut vcx) = open(cx);
    let typed = builds(&mut vcx, |vcx| type_text(win, vcx, "s"));
    assert_eq!((typed[0], typed[1]), (0, 0));
    assert!(typed[2] > 0);
    // First half-period switches solid typing caret into scene-sprite blink once.
    assert_eq!(builds(&mut vcx, blink), [0, 0, 1]);
    assert_eq!(
        win.read_with(&vcx, |ws, cx| ws.composer_input.read(cx).caret_phase())
            .unwrap(),
        wings_composer::caret_blink::CaretPhase::Blinking
    );
    // Subsequent blink ticks update only the caret sprite with zero window or pane rebuilds.
    for _ in 0..4 {
        assert_eq!(builds(&mut vcx, blink), [0, 0, 0]);
    }
    // After 10 s without input the caret settles steady and stays silent.
    let settle = builds(&mut vcx, |vcx| {
        vcx.executor().advance_clock(Duration::from_secs(10));
    });
    assert_eq!((settle[0], settle[1]), (0, 0));
    assert_eq!(
        win.read_with(&vcx, |ws, cx| ws.composer_input.read(cx).caret_phase())
            .unwrap(),
        wings_composer::caret_blink::CaretPhase::Steady
    );
    for _ in 0..4 {
        assert_eq!(builds(&mut vcx, blink), [0, 0, 0]);
    }
    // Typing again resets back to solid and restarts the cycle.
    type_text(win, &mut vcx, "!");
    vcx.run_until_parked();
    assert_eq!(
        win.read_with(&vcx, |ws, cx| ws.composer_input.read(cx).caret_phase())
            .unwrap(),
        wings_composer::caret_blink::CaretPhase::Solid
    );
}

/// Nobody types into a window in the background, so nothing in it moves.
#[gpui::test]
fn the_caret_rests_while_the_user_works_elsewhere(cx: &mut TestAppContext) {
    let (_, mut vcx) = open(cx);
    vcx.deactivate_window();
    vcx.run_until_parked();
    for _ in 0..4 {
        assert_eq!(builds(&mut vcx, blink), [0, 0, 0]);
    }
}

#[gpui::test]
fn a_change_of_the_workspace_draws_both_once(cx: &mut TestAppContext) {
    let (win, mut vcx) = open(cx);
    let told = builds(&mut vcx, |vcx| {
        win.update(vcx, |_, _, cx| cx.notify()).unwrap();
    });
    assert_eq!((told[0], told[1]), (1, 1));
    assert_eq!(builds(&mut vcx, blink), [0, 0, 1]);
}

/// Whatever redraws the window, a pane never shows what is no longer so.
#[gpui::test]
fn a_change_nobody_announced_is_drawn_with_the_next_frame(cx: &mut TestAppContext) {
    let (win, mut vcx) = open(cx);
    win.update(&mut vcx, |ws, _, _| {
        ws.workspace.transcript.messages[1].content = "Changed".into();
    })
    .unwrap();
    let redraw = |vcx: &mut VisualTestContext| {
        win.update(vcx, |ws, _, cx| super::redraw_chrome(ws, cx))
            .unwrap();
    };
    // The chat checks its scroll position after such a change, which can take a second drawing.
    let edited = builds(&mut vcx, redraw);
    assert!(edited[0] == 0 && edited[1] > 0, "{edited:?}");
    win.update(&mut vcx, |ws, _, _| {
        ws.workspace.sidebar.search_query = "x".into();
    })
    .unwrap();
    assert_eq!(builds(&mut vcx, redraw)[0], 1);
}

#[gpui::test]
fn a_tour_still_finds_what_a_kept_pane_holds(cx: &mut TestAppContext) {
    let (_, mut vcx) = open(cx);
    let at = |vcx: &mut VisualTestContext| {
        vcx.update(|w, _| {
            let find = |id| tour_marks::bounds_of(w, id);
            (find("sessions-sidebar"), find(super::NEW_SESSION_MARK))
        })
    };
    let before = at(&mut vcx);
    assert!(before.0.is_some() && before.1.is_some());
    for _ in 0..3 {
        blink(&mut vcx);
        vcx.run_until_parked();
    }
    assert_eq!(at(&mut vcx), before);
}

/// Delivers one event of the gateway, as the running app does.
fn receive(win: Win, vcx: &mut VisualTestContext, kind: &str, payload: Value) {
    let params = json!({ "type": kind, "session_id": "s-1", "payload": payload });
    let event = Event::Notification {
        method: "event".into(),
        params,
    };
    win.update(vcx, |ws, w, cx| {
        ws.live.stream.batch = Batch::of(std::slice::from_ref(&event));
        cx.global_mut::<Pcg>().0.event(event);
        live_pump::apply_drained(ws, true, None, false, false, w, cx);
    })
    .unwrap();
    vcx.run_until_parked();
}

/// Streams `text` and waits until the window shows it.
fn stream(win: Win, vcx: &mut VisualTestContext, text: &str) {
    receive(win, vcx, "message.delta", json!({ "text": text }));
    vcx.executor().advance_clock(Duration::from_millis(40));
    vcx.run_until_parked();
}

/// Tokens come faster than anybody reads. What cannot wait is shown at once, with the text so far.
#[gpui::test]
fn text_is_shown_25_times_a_second(cx: &mut TestAppContext) {
    let _clock = crate::live_project::reuse::pin_epoch_s(1_700_000_000);
    let (win, mut vcx) = open(cx);
    receive(win, &mut vcx, "message.start", json!({}));
    stream(win, &mut vcx, "One ");
    let before = work::so_far().rows_projected;
    for _ in 0..100 {
        receive(win, &mut vcx, "message.delta", json!({ "text": "more " }));
        vcx.executor().advance_clock(Duration::from_millis(10));
        vcx.run_until_parked();
    }
    let shown = work::so_far().rows_projected - before;
    assert!((20..=26).contains(&shown), "{shown}");
    let text = |vcx: &VisualTestContext| {
        win.read_with(vcx, |ws, _| {
            let last = ws.workspace.transcript.messages.last();
            last.map(|m| m.content.to_string()).unwrap_or_default()
        })
        .unwrap()
    };
    receive(win, &mut vcx, "message.delta", json!({ "text": "early " }));
    receive(win, &mut vcx, "message.delta", json!({ "text": "late" }));
    let tool = json!({ "tool_id": "t-1", "name": "terminal" });
    receive(win, &mut vcx, "tool.start", tool);
    let all = win.read_with(&vcx, |ws, _| {
        format!("{:?}", ws.workspace.transcript.messages)
    });
    assert!(all.unwrap().contains("early late"), "{}", text(&vcx));
}

/// Twenty subagents report all the time. The window follows a few times a second, and is right.
#[gpui::test]
fn the_progress_of_subagents_is_gathered(cx: &mut TestAppContext) {
    let (win, mut vcx) = open(cx);
    let one = |status: &str, n: usize| {
        json!({ "subagent_id": "a", "goal": "Look", "status": status, "task_count": 1,
            "task_index": 0, "tool_name": "terminal", "tool_preview": format!("ls {n}") })
    };
    receive(win, &mut vcx, "message.start", json!({}));
    receive(win, &mut vcx, "subagent.start", one("running", 0));
    let told = builds(&mut vcx, |vcx| {
        for n in 0..20 {
            receive(win, vcx, "subagent.tool", one("running", n));
        }
    });
    assert_eq!(told, [0, 0, 0]);
    vcx.executor().advance_clock(Duration::from_millis(250));
    vcx.run_until_parked();
    let subagents = |vcx: &VisualTestContext| {
        win.read_with(vcx, |ws, _| {
            format!("{:?}", ws.workspace.composer.subagents)
        })
        .unwrap()
    };
    assert!(subagents(&vcx).contains("ls 19"));
    // Finishing is told at once.
    receive(win, &mut vcx, "subagent.complete", one("completed", 20));
    assert!(subagents(&vcx).contains("Completed"));
}

#[gpui::test]
fn streamed_text_draws_the_chat_and_not_the_sidebar(cx: &mut TestAppContext) {
    let (win, mut vcx) = open(cx);
    receive(win, &mut vcx, "message.start", json!({}));
    for text in ["one ", "two "] {
        stream(win, &mut vcx, text);
    }
    let token = builds(&mut vcx, |vcx| {
        stream(win, vcx, "three");
    });
    assert!(token[0] == 0 && token[1] > 0, "{token:?}");
    // The cursor behind the text fades without the chat being drawn again.
    let fading = builds(&mut vcx, |vcx| {
        for _ in 0..12 {
            vcx.executor().advance_clock(Duration::from_millis(42));
            vcx.run_until_parked();
        }
    });
    assert_eq!((fading[0], fading[1]), (0, 0));
    let shown = win.read_with(&vcx, |ws, _| {
        let last = ws.workspace.transcript.messages.last();
        last.map(|m| m.content.clone())
    });
    assert_eq!(shown.unwrap().as_deref(), Some("one two three"));
}

/// The hundredth paragraph of an answer costs what the tenth did.
#[gpui::test]
fn a_word_of_a_long_answer_builds_the_paragraphs_near_it(cx: &mut TestAppContext) {
    let (win, mut vcx) = open(cx);
    receive(win, &mut vcx, "message.start", json!({}));
    let mut built = Vec::new();
    for _ in 0..4 {
        let more: String = (0..50).map(|i| format!("Step {i} is done.\n\n")).collect();
        for text in [more.as_str(), "and ", "then "] {
            stream(win, &mut vcx, text);
        }
        let before = work::so_far().blocks_built;
        stream(win, &mut vcx, "more ");
        built.push(work::so_far().blocks_built - before);
    }
    assert!(built[0] > 0 && built[1] < 120, "{built:?}");
    assert!(built[3] <= built[1], "{built:?}");
}

/// Permission, approval and password cards stay drawn and clickable while a reply streams, and
/// permission/password cards do not live inside the cached chat pane.
#[gpui::test]
fn cards_work_while_a_reply_streams(cx: &mut TestAppContext) {
    use gpui::{BorrowAppContext, Modifiers};
    use wings_platform::services::{DeviceAsk, DeviceView};
    use wings_protocol::api::Command;

    let (win, mut vcx, mut rx) = open_with_rx(cx, true);
    receive(win, &mut vcx, "message.start", json!({}));
    stream(win, &mut vcx, "Streaming ");
    let last_text = |vcx: &VisualTestContext| {
        win.read_with(vcx, |ws, _| {
            ws.workspace
                .transcript
                .messages
                .last()
                .map(|m| m.content.clone())
                .unwrap_or_default()
        })
        .unwrap()
    };
    assert!(last_text(&vcx).contains("Streaming "), "reply is streaming");

    // 1. Permission card: drawn outside the cached chat pane (caret blink leaves chat_builds at 0).
    let view = DeviceView {
        machine: Some("https://gateway.invalid".into()),
        asks: vec![DeviceAsk {
            key: 9,
            slot: 0,
            machine: "https://gateway.invalid".into(),
            profile: Some("default".into()),
            session: "s-1".into(),
            summary: "echo ok".into(),
        }],
        ..Default::default()
    };
    cx.update(|cx| crate::device_consent::show(view, cx));
    win.update(&mut vcx, |_, _, cx| cx.notify()).unwrap();
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("device-consent-card").is_some());
    assert_eq!(builds(&mut vcx, blink)[1], 0);
    assert!(vcx.debug_bounds("device-consent-card").is_some());
    cx.update(|cx| crate::device_consent::show(DeviceView::default(), cx));
    win.update(&mut vcx, |_, _, cx| cx.notify()).unwrap();
    vcx.run_until_parked();

    // 2. Password card: drawn outside the cached chat pane, clickable while streaming.
    let req = Event::Request {
        id: json!("pw-1"),
        method: "secret".into(),
        params: json!({"session_id": "s-1", "env_var": "TOKEN", "prompt": ""}),
    };
    win.update(&mut vcx, |ws, w, cx| {
        cx.update_global::<Pcg, _>(|g, _| g.0.event(req));
        ws.project_client_now(cx);
        w.refresh();
        cx.notify();
    })
    .unwrap();
    vcx.run_until_parked();
    stream(win, &mut vcx, "more ");
    assert!(vcx.debug_bounds("secret-prompt").is_some());
    assert_eq!(builds(&mut vcx, blink)[1], 0);
    let cancel = vcx
        .debug_bounds("secret-prompt-cancel")
        .expect("cancel button")
        .center();
    vcx.simulate_click(cancel, Modifiers::default());
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("secret-prompt").is_none());

    // 3. Approval card: clickable while a reply streams.
    win.update(&mut vcx, |ws, _, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            let chat = &mut g.0.tabs[0].chat;
            let generation = Some(chat.generation);
            chat.ask(
                json!("ap-1"),
                generation,
                true,
                json!({"command": "ls", "description": "list", "choices": ["once", "deny"]}),
            );
        });
        ws.project_client_now(cx);
        cx.notify();
    })
    .unwrap();
    vcx.run_until_parked();
    stream(win, &mut vcx, "text ");
    let allow = vcx
        .debug_bounds("approval-run")
        .expect("allow button")
        .center();
    vcx.simulate_click(allow, Modifiers::default());
    vcx.run_until_parked();
    let answered = std::iter::from_fn(|| rx.try_recv().ok()).any(|cmd| {
        matches!(cmd, Command::Rpc { ref method, ref params, .. }
            if method == "approval.respond" && params["choice"] == "once")
    });
    assert!(answered, "approval button clicked while streaming");
}

/// During 200 streamed pieces in a 30-turn chat, hidden hover bars are never built, hovering a
/// finished row builds only that row's bar without shifting its bounds, and leaving clears it.
#[gpui::test]
fn streaming_only_builds_hover_bars_for_active_rows(cx: &mut TestAppContext) {
    use gpui::{BorrowAppContext, Modifiers, point, px};

    let (win, mut vcx) = open(cx);
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            let chat = &mut g.0.tabs[0].chat;
            for i in 0..30 {
                chat.push(
                    "user",
                    format!("Question {i}: what is still open in the checklist?"),
                );
                chat.push(
                    "assistant",
                    format!("Answer {i}. Two steps are open: the signature and the page."),
                );
            }
        });
    });
    receive(win, &mut vcx, "message.start", json!({}));
    stream(win, &mut vcx, "One ");

    // Pointer away from the chat: zero hover bars built across 200 streamed pieces.
    vcx.simulate_mouse_move(point(px(2.0), px(2.0)), None, Modifiers::default());
    vcx.run_until_parked();
    stream(win, &mut vcx, " ");
    let away_before = work::so_far().bars_built;
    for _ in 0..200 {
        stream(win, &mut vcx, "more ");
    }
    let away_bars = work::so_far().bars_built - away_before;
    assert_eq!(away_bars, 0, "hidden hover bars rebuilt while pointer away");

    // Hover a finished assistant row: bounds do not shift and only that row's bar builds.
    let asst_bar = vcx
        .debug_bounds("aui_msg-actions")
        .expect("finished assistant hover bar slot");
    let asst_pt = point(asst_bar.center().x, asst_bar.top() - px(10.0));
    vcx.simulate_mouse_move(asst_pt, None, Modifiers::default());
    vcx.run_until_parked();
    assert_eq!(
        vcx.debug_bounds("aui_msg-actions"),
        Some(asst_bar),
        "revealing hover bar must not shift row bounds"
    );
    let hover_before = work::so_far().bars_built;
    for _ in 0..200 {
        stream(win, &mut vcx, "a");
    }
    let hover_bars = work::so_far().bars_built - hover_before;
    assert!(
        (1..=250).contains(&hover_bars),
        "expected only the hovered row's bar during 200 pieces, got {hover_bars} (asst_bar={asst_bar:?})"
    );

    // Hover a finished user prompt bubble: its Beside bar wakes and builds.
    let user_slot = vcx
        .debug_bounds("aui_user-msg-actions")
        .expect("finished user prompt action slot");
    let bubble_pt = point(user_slot.left() + px(12.0), user_slot.center().y);
    vcx.simulate_mouse_move(bubble_pt, None, Modifiers::default());
    vcx.run_until_parked();
    let user_before = work::so_far().bars_built;
    stream(win, &mut vcx, "b");
    let user_bars = work::so_far().bars_built - user_before;
    assert!(
        (1..=2).contains(&user_bars),
        "expected hovered prompt's bar to build once, got {user_bars}"
    );

    // Moving the pointer back away returns built bars to zero after one settling frame.
    vcx.simulate_mouse_move(point(px(2.0), px(2.0)), None, Modifiers::default());
    vcx.run_until_parked();
    stream(win, &mut vcx, "c");
    let cleared_before = work::so_far().bars_built;
    for _ in 0..10 {
        stream(win, &mut vcx, "d");
    }
    assert_eq!(
        work::so_far().bars_built - cleared_before,
        0,
        "hover bars stayed active after pointer left"
    );
}

/// A sync that brings nothing new leaves the chat alone. Whatever the chat shows beside its
/// messages draws it again.
#[gpui::test]
fn only_a_sync_that_changed_the_chat_draws_it(cx: &mut TestAppContext) {
    use crate::workspace::cached_panes::{ChatLook, redraw_after_sync};
    use wings_protocol::core::Phase::{Lost, Online};
    type Change = fn(&mut wings_transcript::model::TranscriptState);
    let (win, mut vcx) = open(cx);
    let mut drawn = |change: Change, phase| {
        let count = builds(&mut vcx, |vcx| {
            win.update(vcx, |ws, _, cx| {
                let before = Some(ChatLook::of(ws, Some(Online)));
                change(&mut ws.workspace.transcript);
                redraw_after_sync(ws, before, phase, cx);
            })
            .unwrap();
        });
        count[1] > 0
    };
    assert!(!drawn(|_| {}, Online));
    assert!(drawn(|_| {}, Lost), "answers wait for the connection");
    let changes: [Change; 6] = [
        |t| t.has_older = !t.has_older,
        |t| t.session_loading = !t.session_loading,
        |t| t.session_load_failed = !t.session_load_failed,
        |t| t.error_banner = Some("Lost".into()),
        |t| t.session_title.push('x'),
        |t| _ = t.prompt_ui.seconds.insert("m".into(), 3),
    ];
    for (at, change) in changes.into_iter().enumerate() {
        assert!(drawn(change, Online), "change {at}");
    }
}
