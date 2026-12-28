use gpui::{Modifiers, MouseButton, TestAppContext, VisualTestContext, WindowHandle, point, px};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_composer::model::{ComposerAction, ControlConfirm};
use wings_protocol::api::{Command, Event};
use wings_protocol::core::Client;

use super::*;
use crate::globals::register_globals;
use crate::workspace::ConnectionMode;
use crate::{RuntimeOptions, install_test_guards};

struct Rig {
    win: WindowHandle<Ws>,
    vcx: VisualTestContext,
    rx: UnboundedReceiver<Command>,
    view: u64,
}

fn control(goal: &str) -> Value {
    json!({ "control": {
        "goal": {
            "title": goal, "status": "active", "turns_used": 1, "max_turns": 4, "created_at": 5.0,
            // Later than any test clock, so the goal never counts as abandoned.
            "updated_at": 9e9,
            "contract": { "outcome": "Released" }, "subgoals": ["Tests pass", "Docs"], "gates": [],
        },
        "loop": { "prompt": "Poll", "status": "paused", "mode": "interval", "interval_seconds": 60 },
        "heartbeat": { "prompt": "Ping", "status": "active", "interval_seconds": 60 },
    } })
}

impl Rig {
    fn new(cx: &mut TestAppContext) -> Self {
        install_test_guards();
        let (tx, mut rx) = unbounded_channel();
        let mut client = Client::new(tx);
        client.phase = Phase::Online;
        client.tabs[0].chat.id = "sess-a".into();
        client.tabs[0]
            .chat
            .status_stack
            .apply_control_snapshot(&control("Ship"));
        let view = client.tabs[0].view_id;
        while rx.try_recv().is_ok() {}
        cx.update(|cx| {
            register_globals(cx, RuntimeOptions::default(), None);
            cx.set_global(Pcg(client));
        });
        let win = cx.add_window(|w, cx| {
            let mut ws = Ws::new_for_options(RuntimeOptions::default(), w, cx);
            ws.connection_mode = ConnectionMode::Connected;
            ws.project_client_now(cx);
            ws
        });
        let vcx = VisualTestContext::from_window(win.into(), cx);
        let mut rig = Self { win, vcx, rx, view };
        rig.settle();
        rig.sent();
        rig
    }

    fn settle(&mut self) {
        let _ = self.vcx.refresh();
        self.vcx.run_until_parked();
    }

    /// The gateway requests sent since the last call, as (id, method, params).
    fn sent(&mut self) -> Vec<(u64, String, Value)> {
        let mut out = Vec::new();
        while let Ok(cmd) = self.rx.try_recv() {
            if let Command::Rpc { id, method, params } = cmd {
                out.push((id, method, params));
            }
        }
        out
    }

    /// The `session.control` actions among them.
    fn actions(&mut self) -> Vec<(String, Value)> {
        let sent = self.sent().into_iter();
        sent.filter(|(_, method, _)| method == "session.control")
            .map(|(_, _, p)| {
                assert_eq!(p["session_id"], "sess-a");
                (p["action"].as_str().unwrap().to_owned(), p["args"].clone())
            })
            .collect()
    }

    fn shows(&mut self, selector: &'static str) -> bool {
        self.settle();
        self.vcx.debug_bounds(selector).is_some()
    }

    fn click(&mut self, selector: &'static str) {
        self.settle();
        let bounds = self.vcx.debug_bounds(selector);
        let at = bounds.unwrap_or_else(|| panic!("{selector} is not on screen"));
        self.vcx.simulate_click(at.center(), Modifiers::none());
        self.settle();
    }

    fn keys(&mut self, keys: &'static str) {
        self.vcx.simulate_keystrokes(keys);
        // A focused button answers when the key comes up.
        let last = keys.split(' ').next_back().unwrap();
        let keystroke = gpui::Keystroke::parse(last).unwrap();
        self.vcx.simulate_event(gpui::KeyUpEvent { keystroke });
        self.settle();
    }

    fn act(&mut self, action: StatusAction) {
        let act = |ws: &mut Ws, w: &mut Window, cx: &mut Cx<'_>| {
            ws.handle_composer_action_in(ComposerAction::Status(action), w, cx);
        };
        self.win.update(&mut self.vcx, act).unwrap();
        self.settle();
    }

    fn client(&mut self, change: impl FnOnce(&mut Client)) {
        let project = |ws: &mut Ws, _: &mut Window, cx: &mut Cx<'_>| {
            cx.update_global::<Pcg, _>(|g, _| change(&mut g.0));
            ws.project_client_now(cx);
        };
        self.win.update(&mut self.vcx, project).unwrap();
        self.settle();
    }

    fn reply(&mut self, id: u64, result: Result<Value, String>) {
        self.client(|c| c.event(Event::Result { id, result }));
    }

    fn type_text(&mut self, text: &str) {
        let (view, text) = (self.view, text.to_owned());
        let set = |ws: &mut Ws, _: &mut Window, cx: &mut Cx<'_>| {
            let input = ws.status_card.dialogs[&view].input.clone().unwrap();
            input.update(cx, |input, cx| input.set_text(text, cx));
            cx.notify();
        };
        self.win.update(&mut self.vcx, set).unwrap();
        self.settle();
    }

    fn dialog_text(&mut self) -> Option<String> {
        let view = self.view;
        let read = |ws: &mut Ws, _: &mut Window, cx: &mut Cx<'_>| {
            let dialog = ws.status_card.dialogs.get(&view)?;
            Some(dialog.input.as_ref()?.read(cx).text().to_owned())
        };
        self.win.update(&mut self.vcx, read).unwrap()
    }
}

#[gpui::test]
fn stopping_a_goal_asks_first_and_enter_never_destroys(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    rig.click("goal-stop");
    assert!(rig.shows("status-dialog"));
    // Cancel has the focus, so a stray Enter backs out.
    rig.keys("enter");
    assert!(!rig.shows("status-dialog"));
    assert!(rig.actions().is_empty());
    rig.click("goal-stop");
    rig.keys("escape");
    assert!(!rig.shows("status-dialog"));
    assert!(rig.actions().is_empty());
    rig.click("goal-stop");
    rig.click("status-dialog-accept");
    assert_eq!(rig.actions(), [("goal.clear".to_owned(), json!({}))]);
    assert!(!rig.shows("status-dialog"));
}

#[gpui::test]
fn right_click_and_three_dots_open_menus_driven_by_the_keyboard(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    // The right-click menu of the loop: its first line is Resume, as the loop is paused.
    let more = rig.vcx.debug_bounds("status-ctl-loop-more").unwrap();
    let at = point(more.left() - px(60.0), more.center().y);
    rig.vcx
        .simulate_mouse_down(at, MouseButton::Right, Modifiers::none());
    assert!(rig.shows("status-menu"));
    assert_eq!(rig.vcx.debug_bounds("status-menu").unwrap().origin, at);
    rig.keys("down enter");
    assert!(!rig.shows("status-menu"));
    assert_eq!(rig.actions(), [("loop.resume".to_owned(), json!({}))]);

    let mut rig = Rig::new(cx);
    rig.click("status-ctl-loop-more");
    // Up from nothing picks the last line, Stop, which asks.
    rig.keys("up enter");
    assert!(rig.actions().is_empty());
    rig.click("status-dialog-accept");
    assert_eq!(rig.actions(), [("loop.stop".to_owned(), json!({}))]);

    let mut rig = Rig::new(cx);
    rig.click("status-ctl-heartbeat-more");
    rig.keys("escape");
    assert!(!rig.shows("status-menu"));
    rig.click("status-ctl-heartbeat-more");
    rig.click("status-menu-Clear heartbeat");
    rig.click("status-dialog-accept");
    assert_eq!(rig.actions(), [("heartbeat.clear".to_owned(), json!({}))]);
}

#[gpui::test]
fn a_confirmation_does_nothing_once_its_subject_changed(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    rig.act(StatusAction::Confirm(ControlConfirm::RemoveCriterion(1)));
    // Another device removes criterion 1, so number 1 now names the other one.
    let mut other = control("Ship");
    other["control"]["goal"]["subgoals"] = json!(["Docs"]);
    rig.client(|c| c.tabs[0].chat.status_stack.apply_control_snapshot(&other));
    rig.click("status-dialog-accept");
    assert!(rig.actions().is_empty());
    rig.act(StatusAction::Confirm(ControlConfirm::RemoveCriterion(1)));
    rig.click("status-dialog-accept");
    let want = ("subgoal.remove".to_owned(), json!({ "index": 1 }));
    assert_eq!(rig.actions(), [want]);
}

#[gpui::test]
fn editing_a_goal_survives_a_lost_connection_and_a_refusal(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    rig.act(StatusAction::EditGoal);
    assert_eq!(rig.dialog_text().as_deref(), Some("Ship"));
    // Unchanged text cannot be saved.
    rig.click("status-dialog-accept");
    assert!(rig.sent().is_empty());
    rig.type_text("Ship it");
    rig.client(|c| c.phase = Phase::Lost);
    assert!(rig.shows("status-dialog-waiting"));
    rig.click("status-dialog-accept");
    assert!(rig.sent().is_empty());
    rig.client(|c| c.phase = Phase::Online);
    rig.sent();
    assert_eq!(rig.dialog_text().as_deref(), Some("Ship it"));

    rig.click("status-dialog-accept");
    let read = rig.sent();
    assert_eq!(read[0].1, "session.control.read");
    rig.reply(read[0].0, Ok(control("Ship")));
    let write = rig.sent().remove(0);
    let args = json!({ "text": "Ship it", "expected_title": "Ship", "expected_created_at": 5.0 });
    assert_eq!(
        (&write.2["action"], &write.2["args"]),
        (&json!("goal.edit"), &args)
    );
    rig.reply(write.0, Err("goal is locked".into()));
    assert!(rig.shows("status-dialog-error"));
    assert_eq!(rig.dialog_text().as_deref(), Some("Ship it"));

    rig.click("status-dialog-accept");
    let read = rig.sent().remove(0).0;
    rig.reply(read, Ok(control("Ship")));
    let write = rig.sent().remove(0).0;
    rig.reply(write, Ok(control("Ship it")));
    assert!(!rig.shows("status-dialog"));
}

#[gpui::test]
fn enter_in_the_goal_text_starts_a_line(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    rig.act(StatusAction::EditGoal);
    rig.keys("end enter x");
    assert_eq!(rig.dialog_text().as_deref(), Some("Ship\nx"));
    assert!(rig.sent().is_empty());
}

#[gpui::test]
fn copy_shows_a_check_mark_for_a_moment(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    rig.act(StatusAction::Copy("Ship".into()));
    let text = rig.vcx.read_from_clipboard().and_then(|c| c.text());
    assert_eq!(text.as_deref(), Some("Ship"));
    let copied = |rig: &mut Rig| {
        let read = |ws: &mut Ws, _: &mut Window, _: &mut Cx<'_>| {
            ws.workspace.composer.status_ui.copied.clone()
        };
        rig.win.update(&mut rig.vcx, read).unwrap()
    };
    assert_eq!(copied(&mut rig).as_deref(), Some("Ship"));
    rig.vcx.executor().advance_clock(COPIED_FOR);
    rig.settle();
    assert_eq!(copied(&mut rig), None);
}

#[gpui::test]
fn idle_and_streaming_cost_no_control_reads(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    for step in 0..50 {
        rig.client(|c| c.tabs[0].chat.busy = step % 2 == 0);
    }
    rig.vcx.executor().advance_clock(Duration::from_secs(600));
    rig.settle();
    let reads = rig.sent().into_iter();
    let reads = reads.filter(|(_, method, _)| method.starts_with("session.control"));
    assert_eq!(reads.count(), 0);
}

#[gpui::test]
fn rows_use_desktops_columns(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    rig.act(StatusAction::Toggle(
        wings_composer::model::ControlKind::Loop,
    ));
    rig.client(|c| {
        let stack = &mut c.tabs[0].chat.status_stack;
        stack.background = vec![wings_protocol::core::status_stack::BackgroundProcess {
            id: "bg".into(),
            title: "build".into(),
            state: wings_protocol::core::status_stack::BackgroundState::Running,
            exit_code: None,
            output: None,
        }];
    });
    rig.act(StatusAction::Toggle(
        wings_composer::model::ControlKind::Loop,
    ));
    let expand = |ws: &mut Ws, _: &mut Window, cx: &mut Cx<'_>| {
        ws.workspace.composer.status_stack_expanded = true;
        cx.notify();
    };
    rig.win.update(&mut rig.vcx, expand).unwrap();
    rig.settle();
    let row = rig.vcx.debug_bounds("status-row").unwrap();
    let text = rig.vcx.debug_bounds("status-row-text").unwrap();
    let stop = rig.vcx.debug_bounds("status-bg-stop").unwrap();
    // 12 inset, 12 close column, 6 gap, 12.8 icon column, 6 gap.
    let offset = f32::from(text.left() - row.left());
    assert!((offset - 48.8).abs() < 0.6, "{offset}");
    assert_eq!(f32::from(row.right() - text.right()), 10.0);
    // The 16 px button is centered on the 12 px first column.
    let center = f32::from(stop.center().x - row.left());
    assert!((center - 18.0).abs() < 0.6, "{center}");
    assert_eq!(f32::from(row.size.height), 24.0);
}

#[gpui::test]
fn queued_text_takes_two_lines_and_its_buttons_wait_for_hover(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    let long = "Compare the timing numbers with last week and write a summary. ".repeat(12);
    let queue = |ws: &mut Ws, _: &mut Window, cx: &mut Cx<'_>| {
        let composer = &mut ws.workspace.composer;
        composer.queue_expanded = true;
        composer.queued_messages = vec![wings_composer::model::QueuedMessageItem {
            id: "q".into(),
            preview: long,
            ..Default::default()
        }];
        cx.notify();
    };
    rig.win.update(&mut rig.vcx, queue).unwrap();
    rig.settle();
    let text = rig.vcx.debug_bounds("composer-queue-text").unwrap();
    assert_eq!(f32::from(text.size.height), 32.0);
    assert!(!rig.shows("composer-queue-edit"));
    rig.vcx
        .simulate_mouse_move(text.center(), None, Modifiers::none());
    assert!(rig.shows("composer-queue-edit"));
}

#[gpui::test]
fn dialogs_have_desktops_size_and_dim_the_window(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    let size = |rig: &mut Rig, selector: &'static str| {
        assert!(rig.shows(selector), "{selector}");
        rig.vcx.debug_bounds(selector).unwrap()
    };
    rig.act(StatusAction::EditGoal);
    let card = size(&mut rig, "status-dialog");
    let title = size(&mut rig, "status-dialog-title");
    assert_eq!(f32::from(card.size.width), 512.0);
    assert_eq!(f32::from(title.top() - card.top()), 25.0);
    assert_eq!(f32::from(title.size.height), 33.0);
    assert_eq!(
        f32::from(size(&mut rig, "status-dialog-field").size.height),
        138.0
    );
    let save = size(&mut rig, "status-dialog-accept");
    assert_eq!(f32::from(save.size.height), 28.0);
    // Within the rounding of the half point above the buttons.
    let below = f32::from(card.bottom() - save.bottom());
    assert!((25.0..=26.0).contains(&below), "{below}");
    rig.keys("escape");

    rig.act(StatusAction::Confirm(ControlConfirm::ClearGoal));
    let card = size(&mut rig, "status-dialog");
    assert_eq!(f32::from(card.size.width), 448.0);
    let clear = size(&mut rig, "status-dialog-accept");
    assert_eq!(f32::from(clear.size.height), 44.0);
}
