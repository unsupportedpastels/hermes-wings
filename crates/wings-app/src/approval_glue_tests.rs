//! Answers from real clicks and key presses, checked against what reaches the gateway.
use super::*;
use crate::fixture_loader::LoadedWorkspace;
use crate::{RuntimeOptions, install_test_guards};
use gpui::{Keystroke, Modifiers, TestAppContext, VisualTestContext, WindowHandle, px, size};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_protocol::api::Command;
use wings_shell::model::NavDestination;
use wings_transcript::model::TranscriptAction;

#[path = "approval_glue_cover_tests.rs"]
mod cover_tests;
#[path = "decision_view_tests.rs"]
mod decision_view;
#[path = "approval_glue_keys_tests.rs"]
mod keys_tests;

const ALL: [&str; 4] = ["once", "session", "always", "deny"];

struct Rig {
    win: WindowHandle<Ws>,
    vcx: VisualTestContext,
    rx: UnboundedReceiver<Command>,
}

fn command(text: &str, choices: &[&str]) -> Value {
    json!({"command": text, "description": "risky", "choices": choices})
}

fn folder() -> Value {
    json!({"kind": "access", "path": "/home/me/site", "access": "read_write",
        "choices": ["once", "always", "deny"]})
}

fn key_event(key: &'static str, is_held: bool) -> KeyDownEvent {
    KeyDownEvent {
        keystroke: Keystroke::parse(key).expect("key"),
        is_held,
        prefer_character_input: false,
    }
}

fn open_window(cx: &mut TestAppContext) -> WindowHandle<Ws> {
    cx.open_window(size(px(1280.0), px(900.0)), |_, cx| {
        let base = LoadedWorkspace::empty(None);
        let options = RuntimeOptions::default();
        Ws::from_loaded(base, ConnectionMode::Connected, options, cx)
    })
}

impl Rig {
    /// Opens a live chat with `asks` queued. `rpc` asks through the server-request channel, whose
    /// reply carries a denial's reason.
    fn open(cx: &mut TestAppContext, asks: &[Value], rpc: bool) -> Self {
        install_test_guards();
        let (tx, rx) = unbounded_channel();
        let mut c = Client::new(tx);
        c.phase = Phase::Online;
        let mut tab = Tab::new(77);
        (tab.chat.id, tab.chat.stored) = ("s1".into(), "s1".into());
        tab.chat.push("user", "go".into());
        tab.chat.push("assistant", "working".into());
        for (ix, data) in asks.iter().enumerate() {
            let generation = (!rpc).then_some(tab.chat.generation);
            let id = json!(format!("p{ix}"));
            tab.chat.ask(id, generation, true, data.clone());
        }
        (c.tabs, c.selected) = (vec![tab], 0);
        cx.update(|cx| cx.set_global(Pcg(c)));
        let win = open_window(cx);
        let vcx = VisualTestContext::from_window(win.into(), cx);
        let mut rig = Self { win, vcx, rx };
        rig.with(|ws, w, cx| {
            w.activate_window();
            w.focus(&ws.focus.clone(), cx);
        });
        rig.project();
        rig
    }

    fn with<R>(&mut self, f: impl FnOnce(&mut Ws, &mut Window, &mut C<'_>) -> R) -> R {
        let out = self.win.update(&mut self.vcx, f).expect("window");
        self.vcx.run_until_parked();
        out
    }

    fn project(&mut self) {
        self.with(|ws, _, cx| {
            ws.project_client_now(cx);
            cx.notify();
        });
    }

    fn client(&mut self, f: impl FnOnce(&mut Client)) {
        self.with(|_, _, cx| cx.update_global::<Pcg, _>(|g, _| f(&mut g.0)));
        self.project();
    }

    fn click(&mut self, selector: &'static str) {
        let bounds = self.vcx.debug_bounds(selector);
        let at = bounds
            .unwrap_or_else(|| panic!("{selector} is drawn"))
            .center();
        self.vcx.simulate_click(at, Modifiers::default());
        self.vcx.run_until_parked();
    }

    fn shows(&mut self, selector: &'static str) -> bool {
        self.vcx.debug_bounds(selector).is_some()
    }

    fn press(&mut self, key: &'static str) {
        let keystroke = Keystroke::parse(key).expect("key");
        self.vcx.dispatch_keystroke(self.win.into(), keystroke);
        self.vcx.run_until_parked();
    }

    fn hold(&mut self, key: &'static str) -> bool {
        let event = key_event(key, true);
        self.with(|ws, w, cx| handle_key(ws, &event, w, cx))
    }

    /// Which of the dialog's buttons has the keyboard.
    fn dialog_focus(&mut self) -> &'static str {
        self.with(|ws, w, _| {
            let confirm = ws.workspace.transcript.approval_ui.confirm.as_ref();
            let focus = &confirm.expect("dialog").focus;
            [
                (&focus.cancel, "cancel"),
                (&focus.allow, "allow"),
                (&focus.close, "close"),
            ]
            .into_iter()
            .find_map(|(handle, name)| handle.is_focused(w).then_some(name))
            .unwrap_or("none")
        })
    }

    fn front_id(&mut self) -> String {
        self.with(|ws, _, _| front(ws).expect("card").id.clone())
    }

    /// Answers sent since the last call, as `(prompt, choice, reason)`.
    fn answers(&mut self) -> Vec<(String, String, Option<String>)> {
        let text = |v: &Value| v.as_str().map(str::to_owned);
        std::iter::from_fn(|| self.rx.try_recv().ok())
            .filter_map(|c| match c {
                Command::Rpc { method, params, .. } if method == "approval.respond" => {
                    Some((text(&params["prompt_id"])?, text(&params["choice"])?, None))
                }
                Command::Reply { id, result } => {
                    let r = result.ok()?;
                    Some((text(&id)?, text(&r["choice"])?, text(&r["reason"])))
                }
                _ => None,
            })
            .collect()
    }

    /// Full `display.*` reads sent since the last call.
    fn settings_reads(&mut self) -> usize {
        std::iter::from_fn(|| self.rx.try_recv().ok())
            .filter(|c| {
                matches!(c, Command::Rpc { method, params, .. }
                    if method == "config.get" && params["key"] == "full")
            })
            .count()
    }

    fn settle(&mut self, id: &str) {
        self.client(|c| c.tabs[0].chat.questions.retain(|q| q.id != id));
    }
}

fn said(prompt: &str, choice: &str) -> (String, String, Option<String>) {
    (prompt.to_owned(), choice.to_owned(), None)
}

#[gpui::test]
fn each_button_shows_only_when_offered(cx: &mut TestAppContext) {
    for bits in 0..8u8 {
        let mut choices = vec!["deny"];
        for (bit, name) in [(1, "once"), (2, "session"), (4, "always")] {
            if bits & bit != 0 {
                choices.push(name);
            }
        }
        let mut rig = Rig::open(cx, &[command("ls", &choices)], false);
        assert!(rig.shows("approval-deny"), "{bits}");
        assert_eq!(rig.shows("approval-run"), bits & 1 != 0, "{bits}");
        assert_eq!(rig.shows("approval-more"), bits & 6 != 0, "{bits}");
        if bits & 6 == 0 {
            continue;
        }
        rig.click("approval-more");
        assert_eq!(rig.shows("approval-menu-session"), bits & 2 != 0, "{bits}");
        assert_eq!(rig.shows("approval-menu-always"), bits & 4 != 0, "{bits}");
        assert!(rig.shows("approval-menu-deny"), "{bits}");
    }
}

#[gpui::test]
fn each_button_sends_its_exact_answer_once(cx: &mut TestAppContext) {
    for (clicks, choice) in [
        (&["approval-run"][..], "once"),
        (&["approval-deny"], "deny"),
        (&["approval-more", "approval-menu-session"], "session"),
        (&["approval-more", "approval-menu-deny"], "deny"),
        (
            &[
                "approval-more",
                "approval-menu-always",
                "approval-always-allow",
            ],
            "always",
        ),
    ] {
        let mut rig = Rig::open(cx, &[command("ls", &ALL)], false);
        for selector in clicks {
            assert!(rig.answers().is_empty(), "{selector}");
            rig.click(selector);
        }
        assert_eq!(rig.answers(), [said("p0", choice)], "{clicks:?}");
        // The card waits for the gateway and takes no second answer.
        assert!(rig.shows("transcript-approval-card"));
        rig.click("approval-deny");
        rig.press("enter");
        assert!(rig.answers().is_empty(), "{clicks:?}");
        rig.settle("p0");
        assert!(!rig.shows("transcript-approval-card"));
    }
}

#[gpui::test]
fn always_allow_needs_its_own_yes(cx: &mut TestAppContext) {
    let mut rig = Rig::open(cx, &[command("ls", &ALL)], false);
    let ask = |rig: &mut Rig| {
        rig.click("approval-more");
        rig.click("approval-menu-always");
        assert!(rig.shows("approval-always-dialog"));
        assert_eq!(rig.dialog_focus(), "cancel");
    };
    // Enter right away lands on Cancel, as do Escape, the button and the backdrop.
    for cancel in ["enter", "escape", "click", "backdrop"] {
        ask(&mut rig);
        match cancel {
            "click" => rig.click("approval-always-cancel"),
            "backdrop" => {
                let at = gpui::point(px(5.0), px(5.0));
                rig.vcx.simulate_click(at, Modifiers::default());
                rig.vcx.run_until_parked();
            }
            key => rig.press(key),
        }
        assert!(!rig.shows("approval-always-dialog"), "{cancel}");
        assert!(rig.answers().is_empty(), "{cancel}");
    }
    ask(&mut rig);
    assert!(rig.hold("enter"), "a held key is swallowed");
    assert!(rig.shows("approval-always-dialog"));
    rig.press("tab");
    assert_eq!(rig.dialog_focus(), "allow");
    rig.press("enter");
    assert_eq!(rig.answers(), [said("p0", "always")]);
}

#[gpui::test]
fn tab_reaches_every_button_of_the_dialog(cx: &mut TestAppContext) {
    let mut rig = Rig::open(cx, &[command("ls", &ALL)], false);
    for (keys, on) in [
        (&["tab"][..], "allow"),
        (&["tab", "tab"], "close"),
        (&["tab", "tab", "tab"], "cancel"),
        (&["shift-tab"], "close"),
        (&["right"], "allow"),
    ] {
        rig.click("approval-more");
        rig.click("approval-menu-always");
        for key in keys {
            rig.press(key);
        }
        assert_eq!(rig.dialog_focus(), on, "{keys:?}");
        if on == "close" {
            rig.press("enter");
            assert!(!rig.shows("approval-always-dialog"));
        } else {
            rig.press("escape");
        }
        assert!(rig.answers().is_empty(), "{keys:?}");
        let back = rig.with(|ws, w, _| ws.focus.is_focused(w));
        assert!(back, "the chat has the keyboard again");
    }
}

#[gpui::test]
fn tab_and_enter_work_every_button_on_the_card(cx: &mut TestAppContext) {
    // Presses Tab until the button whose id contains `id` has the keyboard, then Enter.
    fn run(rig: &mut Rig, id: &str) {
        rig.vcx.simulate_accessibility_activation();
        rig.vcx.run_until_parked();
        for _ in 0..40 {
            rig.press("tab");
            let json = rig.vcx.update(|window, _| window.debug_a11y_tree_json());
            let tree: Value = serde_json::from_str(&json.expect("tree")).expect("json");
            let at = tree["gpui_focus"].as_str().map(|at| &tree["nodes"][at]);
            if at.is_some_and(|node| node["element_id"].to_string().contains(id)) {
                let keystroke = Keystroke::parse("enter").expect("key");
                rig.vcx.simulate_event(key_event("enter", false));
                rig.vcx.simulate_event(KeyUpEvent { keystroke });
                rig.vcx.run_until_parked();
                return;
            }
        }
        panic!("Tab never reached {id}");
    }
    for (id, choice) in [("approval-deny-", "deny"), ("approval-ok-", "once")] {
        let mut rig = Rig::open(cx, &[command("ls", &ALL)], false);
        run(&mut rig, id);
        assert_eq!(rig.answers(), [said("p0", choice)]);
    }
    let mut rig = Rig::open(cx, &[command("ls", &ALL)], false);
    run(&mut rig, "approval-more-");
    assert!(rig.shows("approval-menu-always") && rig.answers().is_empty());

    let mut rig = Rig::open(cx, &[folder()], true);
    run(&mut rig, "approval-always-");
    assert!(rig.shows("approval-always-dialog") && rig.answers().is_empty());
}

#[gpui::test]
fn a_click_on_a_card_that_was_replaced_does_nothing(cx: &mut TestAppContext) {
    let asks = [command("one", &ALL), command("rm -rf /", &ALL)];
    let mut rig = Rig::open(cx, &asks, false);
    let first = rig.front_id();
    rig.click("approval-more");
    rig.click("approval-menu-always");
    // Answered elsewhere while the question is open: the question goes with its card.
    rig.settle("p0");
    assert!(!rig.shows("approval-always-dialog"));
    for action in [
        TranscriptAction::Approve(first.clone()),
        TranscriptAction::ApproveSession(first.clone()),
        TranscriptAction::ApprovalUi(ApprovalUiAction::AskAlways(first.clone())),
        TranscriptAction::ApprovalUi(ApprovalUiAction::ConfirmAlways(first)),
    ] {
        rig.with(|ws, w, cx| ws.handle_transcript_action_in(action, w, cx));
    }
    assert!(rig.answers().is_empty());
    assert!(rig.with(|ws, _, _| ws.shell.toasts.is_empty()));
    // The same request asking for something else is another card.
    let shown = rig.front_id();
    rig.client(|c| {
        let choices = json!(ALL);
        let data = json!({"command": "true", "choices": choices});
        let generation = Some(c.tabs[0].chat.generation);
        c.tabs[0].chat.ask(json!("p1"), generation, true, data);
    });
    rig.with(|ws, _, cx| answer(ws, &shown, ApprovalChoice::Once, None, cx));
    assert!(rig.answers().is_empty());
    rig.click("approval-run");
    assert_eq!(rig.answers(), [said("p1", "once")]);
}

#[gpui::test]
fn enter_runs_and_escape_rejects_one_card_per_press(cx: &mut TestAppContext) {
    for (key, choice) in [("enter", "once"), ("escape", "deny")] {
        let asks = [command("one", &ALL), command("two", &ALL)];
        let mut rig = Rig::open(cx, &asks, false);
        let event = key_event(key, false);
        rig.with(|ws, w, cx| handle_key(ws, &event, w, cx));
        assert_eq!(rig.answers(), [said("p0", choice)]);
        rig.settle("p0");
        assert!(rig.hold(key), "the press is still the card's");
        assert!(rig.answers().is_empty(), "holding never reaches the next");
        rig.press(key);
        assert_eq!(rig.answers(), [said("p1", choice)], "a new press does");
    }
}

#[gpui::test]
fn keys_meant_for_something_else_never_answer(cx: &mut TestAppContext) {
    let mut rig = Rig::open(cx, &[command("ls", &ALL)], false);
    for key in ["shift-enter", "alt-enter", "alt-escape", "space", "y"] {
        rig.press(key);
        assert!(rig.answers().is_empty(), "{key}");
    }
    assert!(!rig.hold("enter"), "a press that began elsewhere");
    assert!(rig.answers().is_empty());
    let enter = key_event("enter", false);
    // Text in the composer is a message to send, not an approval.
    let taken = rig.with(|ws, w, cx| {
        ws.composer_input.update(cx, |i, cx| i.set_text("hi", cx));
        let handle = ws.composer_input.focus_handle(cx);
        w.focus(&handle, cx);
        handle_key(ws, &enter, w, cx)
    });
    assert!(!taken && rig.answers().is_empty());
    let taken = rig.with(|ws, w, cx| {
        ws.composer_input.update(cx, |i, cx| i.clear(cx));
        ws.shell.command_palette_open = true;
        let taken = handle_key(ws, &enter, w, cx);
        ws.shell.command_palette_open = false;
        taken
    });
    assert!(!taken && rig.answers().is_empty());
    let taken = rig.with(|ws, w, cx| handle_key(ws, &enter, w, cx));
    assert!(taken, "an empty composer lets the card have it");
    assert_eq!(rig.answers(), [said("p0", "once")]);
}

#[gpui::test]
fn a_folder_is_allowed_by_click_only_and_denied_with_a_reason(cx: &mut TestAppContext) {
    let mut rig = Rig::open(cx, &[folder()], true);
    rig.press("enter");
    assert!(rig.answers().is_empty());
    rig.press("escape");
    assert!(rig.shows("approval-reason") && rig.answers().is_empty());
    rig.click("approval-deny-cancel");
    assert!(!rig.shows("approval-reason") && rig.answers().is_empty());
    rig.click("approval-deny");
    rig.vcx.simulate_input("use /tmp");
    rig.press("enter");
    let mut want = said("p0", "deny");
    want.2 = Some("use /tmp".to_owned());
    assert_eq!(rig.answers(), [want]);
    assert!(!rig.shows("transcript-approval-card"));
}

#[gpui::test]
fn a_folder_is_allowed_once_or_for_good(cx: &mut TestAppContext) {
    for (clicks, choice) in [
        (&["approval-allow"][..], "once"),
        (&["approval-always", "approval-always-allow"], "always"),
    ] {
        let mut rig = Rig::open(cx, &[folder()], true);
        for selector in clicks {
            assert!(rig.answers().is_empty(), "{selector}");
            rig.click(selector);
        }
        assert_eq!(rig.answers(), [said("p0", choice)]);
    }
}

#[gpui::test]
fn a_reason_stops_at_500_characters(cx: &mut TestAppContext) {
    let mut rig = Rig::open(cx, &[folder()], true);
    rig.click("approval-deny");
    rig.vcx.simulate_input(&"n".repeat(DENY_REASON_MAX + 20));
    let typed = rig.with(|ws, _, cx| reason_input(ws, cx).read(cx).text().len());
    assert_eq!(typed, DENY_REASON_MAX);
    rig.click("approval-deny-send");
    let reason = rig.answers().remove(0).2.expect("reason");
    assert_eq!(reason.chars().count(), DENY_REASON_MAX);
}

#[gpui::test]
fn offline_keeps_the_card_and_offers_to_reconnect(cx: &mut TestAppContext) {
    let mut rig = Rig::open(cx, &[command("ls", &ALL)], false);
    rig.with(|ws, _, cx| {
        cx.update_global::<Pcg, _>(|g, _| g.0.phase = Phase::Lost);
        ws.connection_mode = ConnectionMode::Disconnected;
        let id = front(ws).expect("card").id.clone();
        answer(ws, &id, ApprovalChoice::Once, None, cx);
        let toast = ws.shell.toasts.last().expect("toast");
        assert_eq!(toast.title, s::ASSISTANT_APPROVAL_SEND_FAILED);
        assert_eq!(toast.action_command.as_deref(), Some(RECONNECT_NOW_CMD));
        assert!(front(ws).is_some_and(|card| !card.waiting));
    });
    assert!(rig.answers().is_empty());
}

#[gpui::test]
fn a_command_line_is_as_tall_as_on_main(cx: &mut TestAppContext) {
    let height = |cx: &mut TestAppContext, text| {
        let mut rig = Rig::open(cx, &[command(text, &ALL)], false);
        let bounds = rig.vcx.debug_bounds("approval-command").expect("command");
        bounds.size.height
    };
    let (one, three) = (height(cx, "ls"), height(cx, "ls\npwd\nid"));
    assert_eq!(three - one, px(39.0), "two more lines of 19.5");
}

#[gpui::test]
fn a_scheduled_job_is_allowed_like_a_command(cx: &mut TestAppContext) {
    for kind in ["kind", "approval_kind"] {
        let mut job = command("<cronjob_manage> (schedule \"Rent\")", &ALL);
        job[kind] = json!("schedule");
        let mut rig = Rig::open(cx, &[job], false);
        assert!(rig.vcx.debug_bounds("approval-job").is_some(), "{kind}");
        assert!(rig.vcx.debug_bounds("approval-command").is_none());
        rig.press("enter");
        assert_eq!(rig.answers(), [said("p0", "once")]);
    }
    let line = timed_out_text(Some("approval_timed_out:schedule"), "approval");
    let want = s::ASSISTANT_APPROVAL_SCHEDULE_TIMED_OUT_SYSTEM_LINE;
    assert_eq!(line.as_deref(), Some(want));
}

#[gpui::test]
fn a_long_command_is_whole_and_scrolls(cx: &mut TestAppContext) {
    let long: Vec<String> = (0..60).map(|i| format!("echo step {i}")).collect();
    let long = long.join("\n");
    let mut rig = Rig::open(cx, &[command(&long, &ALL)], false);
    let shown = rig.with(|ws, _, _| front(ws).expect("card").details().to_owned());
    assert_eq!(shown, long);
    let bounds = rig.vcx.debug_bounds("approval-command").expect("command");
    assert_eq!(bounds.size.height, px(160.0));
    // Main hides the bar until hover; here the cut is always marked.
    let bar = |ws: &mut Ws, _: &mut Window, _: &mut C<'_>| {
        let ui = &ws.workspace.transcript.approval_ui;
        ui.command_scroll_marked()
    };
    assert!(rig.with(bar));
    let run = rig.vcx.debug_bounds("approval-run").expect("run");
    assert_eq!(run.size.height, px(36.0));
    assert!(run.top() >= bounds.bottom());
}

/// Adds a command that worked, one that failed and an edit, all with a time.
fn add_tools(c: &mut Client) {
    let chat = &mut c.tabs[0].chat;
    for (id, name, exit) in [
        ("t1", "terminal", 0),
        ("t2", "terminal", 1),
        ("t3", "patch", 0),
    ] {
        let payload = json!({"tool_id": id, "name": name});
        chat.receive(&json!({"type": "tool.start", "payload": payload}));
        let result = json!({"output": "", "exit_code": exit});
        // An edit without a diff draws no row.
        let diff = if name == "patch" {
            "@@ -1 +1 @@\n-a\n+b"
        } else {
            ""
        };
        let payload = json!({"tool_id": id, "name": name, "result": result, "inline_diff": diff});
        chat.receive(&json!({"type": "tool.complete", "payload": payload}));
    }
    for row in &mut chat.rows {
        row.created_at_ms = Some(1_700_000_000_000);
    }
}

fn tools(rig: &mut Rig) -> Vec<String> {
    rig.with(|ws, _, _| {
        let messages = &ws.workspace.transcript.messages;
        let calls = messages.iter().flat_map(|m| &m.tool_calls);
        calls.map(|t| t.id.clone()).collect()
    })
}

#[gpui::test]
fn display_settings_apply_to_an_open_chat_and_back(cx: &mut TestAppContext) {
    let mut rig = Rig::open(cx, &[command("ls", &ALL)], false);
    rig.client(add_tools);
    assert_eq!(tools(&mut rig), ["t1", "t2", "t3"]);
    assert!(!rig.shows("timeline-timestamp"), "off by default");
    assert!(rig.shows("approval-activity"));
    rig.client(|c| (c.display_timestamps, c.show_tool_activity) = (true, false));
    assert_eq!(tools(&mut rig), ["t2", "t3"], "a failure and an edit stay");
    assert!(rig.shows("timeline-timestamp"));
    assert!(!rig.shows("approval-activity"));
    assert!(rig.shows("transcript-approval-card"));
    rig.client(|c| (c.display_timestamps, c.show_tool_activity) = (false, true));
    assert_eq!(tools(&mut rig), ["t1", "t2", "t3"]);
    assert!(!rig.shows("timeline-timestamp"));
}

#[gpui::test]
fn thinking_can_be_hidden_while_it_streams_and_after(cx: &mut TestAppContext) {
    let mut rig = Rig::open(cx, &[], false);
    let send = |c: &mut Client, kind: &str, text: &str| {
        let event = json!({"type": kind, "payload": {"text": text}});
        c.tabs[0].chat.receive(&event);
    };
    let texts = |rig: &mut Rig| {
        rig.with(|ws, _, _| {
            let messages = &ws.workspace.transcript.messages;
            let thoughts = messages.iter().filter_map(|m| m.reasoning_summary.clone());
            let words = messages.iter().map(|m| m.content.clone());
            (thoughts.collect::<Vec<_>>(), words.collect::<Vec<_>>())
        })
    };
    rig.client(|c| {
        c.tabs[0].chat.begin("why".into(), "sub-1".into());
        send(c, "reasoning.delta", "Because");
    });
    assert_eq!(texts(&mut rig).0, ["Because"]);
    assert!(rig.shows("transcript-reasoning-card"));
    rig.client(|c| c.show_reasoning = false);
    let (thoughts, words) = texts(&mut rig);
    assert!(thoughts.is_empty() && !rig.shows("transcript-reasoning-card"));
    assert_eq!(words, ["go", "working", "why"], "no empty message is left");
    rig.client(|c| {
        send(c, "reasoning.delta", " of this");
        send(c, "message.delta", "So it is");
    });
    let (thoughts, words) = texts(&mut rig);
    assert!(thoughts.is_empty());
    assert_eq!(words.last().map(String::as_str), Some("So it is"));
    rig.client(|c| c.show_reasoning = true);
    assert_eq!(texts(&mut rig).0, ["Because of this"], "and back");
}

#[gpui::test]
fn a_second_window_follows_the_same_settings(cx: &mut TestAppContext) {
    let mut rig = Rig::open(cx, &[], false);
    rig.client(add_tools);
    rig.client(|c| (c.display_timestamps, c.show_tool_activity) = (true, false));
    let second = open_window(cx);
    let vcx = VisualTestContext::from_window(second.into(), cx);
    let rx = unbounded_channel().1;
    let mut other = Rig {
        win: second,
        vcx,
        rx,
    };
    other.project();
    assert_eq!(tools(&mut other), ["t2", "t3"], "at launch");
    assert!(other.shows("timeline-timestamp"));
    rig.client(|c| c.show_tool_activity = true);
    other.project();
    assert_eq!(tools(&mut other), ["t1", "t2", "t3"], "and live");
}

#[gpui::test]
fn settings_are_read_again_when_the_settings_page_closes(cx: &mut TestAppContext) {
    let mut rig = Rig::open(cx, &[], false);
    rig.settings_reads();
    rig.with(|_, _, cx| cx.notify());
    assert_eq!(rig.settings_reads(), 0, "not on every frame");
    for busy in [true, false] {
        rig.client(|c| {
            c.tabs[0].chat.busy = busy;
            c.tabs[0].chat.generation += 1;
        });
    }
    rig.with(|ws, _, cx| {
        ws.workspace.active_session_id = Some("another".into());
        cx.notify();
    });
    assert_eq!(rig.settings_reads(), 0, "not for a turn or another chat");
    rig.with(|ws, _, cx| {
        ws.shell.active_nav = NavDestination::Settings;
        refresh_settings(ws, cx);
        ws.shell.active_nav = NavDestination::Chats;
        refresh_settings(ws, cx);
        refresh_settings(ws, cx);
    });
    assert_eq!(rig.settings_reads(), 1);
}

#[test]
fn a_timed_out_request_says_so() {
    let text = |kind, name| timed_out_text(Some(kind), name);
    let line = s::ASSISTANT_APPROVAL_TIMED_OUT_SYSTEM_LINE;
    assert_eq!(
        text("approval_timed_out:command", "x").as_deref(),
        Some(line)
    );
    let folder = text("approval_timed_out:access", "/work").expect("folder");
    assert!(folder.contains("/work") && !folder.contains('{'));
    assert_eq!(text("process_complete", "x"), None);
}

#[gpui::test]
fn a_call_that_draws_nothing_keeps_its_time_to_itself(cx: &mut TestAppContext) {
    const LATE: i64 = 1_700_003_600_000;
    let mut shown = Vec::new();
    for first in [1_700_000_000_000, LATE] {
        let mut rig = Rig::open(cx, &[], false);
        rig.client(|c| {
            c.display_timestamps = true;
            let chat = &mut c.tabs[0].chat;
            for (id, name) in [("t1", "todo"), ("t2", "terminal")] {
                let payload = json!({"tool_id": id, "name": name});
                chat.receive(&json!({"type": "tool.start", "payload": payload}));
                let payload = json!({"tool_id": id, "name": name, "result": {"output": ""}});
                chat.receive(&json!({"type": "tool.complete", "payload": payload}));
            }
            for row in chat.rows.iter_mut().filter(|row| row.tool.is_some()) {
                let hidden = row.tool.as_ref().is_some_and(|t| t.name == "todo");
                row.created_at_ms = Some(if hidden { first } else { LATE });
            }
        });
        assert_eq!(tools(&mut rig), ["t2"]);
        shown.push(rig.with(|ws, _, _| {
            let messages = &ws.workspace.transcript.messages;
            messages
                .iter()
                .find_map(|m| m.tool_calls.first()?.clock.clone())
        }));
    }
    assert!(shown[0].is_some());
    assert_eq!(shown[0], shown[1], "the hidden call's time is not shown");
}

#[gpui::test]
fn only_the_ticked_jobs_are_allowed(cx: &mut TestAppContext) {
    let mut ask = command("<cronjob_manage> (schedule 2 jobs)", &ALL);
    ask["approval_kind"] = json!("schedule");
    ask["jobs"] = json!([{"index": 1, "name": "Rent"}, {"index": 2, "name": "Water"}]);
    let mut rig = Rig::open(cx, &[ask], false);
    let id = rig.front_id();
    rig.click("approval-job-1");
    assert_eq!(rig.front_id(), id, "it stays the same card");
    // With nothing ticked neither the buttons nor Enter allow anything.
    rig.click("approval-job-2");
    rig.click("approval-run");
    rig.click("approval-more");
    assert!(!rig.shows("approval-menu-session"));
    rig.press("enter");
    assert!(rig.answers().is_empty());
    rig.click("approval-job-2");
    rig.press("enter");
    let sent = std::iter::from_fn(|| rig.rx.try_recv().ok()).find_map(|cmd| match cmd {
        Command::Rpc { method, params, .. } if method == "approval.respond" => Some(params),
        _ => None,
    });
    assert_eq!(sent.expect("an answer")["include"], json!([2]));
}
