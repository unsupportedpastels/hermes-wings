use serde_json::{Value, json};
use wings_transcript::WaitRowModel;
use wings_transcript::wait_status::{format_elapsed, resolve_wait_status};

use super::*;
use crate::subagent_glue::{SubagentPollState, project_wait_row_at};
use wings_protocol::core::{Client, Model};

const fn s(n: u64) -> Duration {
    Duration::from_secs(n)
}

/// One chat with a running turn, looked at only when the test says so.
struct Bench {
    client: Client,
    polls: SubagentPollState,
    t0: Instant,
}

impl Bench {
    fn new() -> Self {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut client = Client::new(tx);
        client.default_model = Model {
            provider: "anthropic".into(),
            model: "anthropic/claude-opus-4-6".into(),
        };
        client.tabs[0].chat.begin("Hello".into(), "sub-1".into());
        let t0 = client.tabs[0].chat.turn_started().expect("running turn");
        Self {
            client,
            polls: SubagentPollState::default(),
            t0,
        }
    }
    fn send(&mut self, kind: &str, payload: Value) {
        let event = json!({"type": kind, "payload": payload});
        self.client.tabs[0].chat.receive(&event);
    }
    fn tool(&mut self, id: &str, phase: &str) {
        let payload = json!({"name": "terminal", "tool_id": id, "call_id": id});
        self.send(&format!("tool.{phase}"), payload);
    }
    fn at(&mut self, secs: u64) -> WaitRowModel {
        self.at_ms(secs * 1_000)
    }
    fn at_ms(&mut self, ms: u64) -> WaitRowModel {
        let mut out = WaitRowModel::default();
        let now = self.t0 + Duration::from_millis(ms);
        let tab = &self.client.tabs[0];
        project_wait_row_at(&self.client, tab, &mut self.polls, &mut out, now);
        out
    }
}

/// The words and clock a reader sees, or `None` while no row shows.
fn seen(w: &WaitRowModel) -> Option<(String, String)> {
    let model = w.model_display.as_deref().unwrap_or("");
    let staged = if w.kind == WaitPhaseKind::HiddenThinking {
        w.thinking_elapsed_s
    } else {
        w.elapsed_s
    };
    (!w.settling).then(|| {
        let label = resolve_wait_status(w.kind, staged, model).label;
        (label, format_elapsed(w.elapsed_s))
    })
}

fn row(label: &str, clock: &str) -> Option<(String, String)> {
    Some((label.into(), clock.into()))
}

#[test]
fn a_wait_after_tools_counts_from_the_last_one() {
    let mut b = Bench::new();
    for (i, done_at) in [(0, 20), (1, 25), (2, 28), (3, 62)] {
        b.tool(&format!("c{i}"), "start");
        b.at(done_at - 1);
        b.tool(&format!("c{i}"), "complete");
        b.at(done_at);
    }
    // The turn is 71 s old and its last call settled 9 s ago.
    assert_eq!(seen(&b.at(71)), row("Reviewing tool output", "9s"));
    assert_eq!(seen(&b.at(62 + 24)), row("Reviewing tool output", "24s"));
    assert_eq!(seen(&b.at(62 + 25)), row("Continuing with Opus 4.6", "25s"));
    assert_eq!(seen(&b.at(62 + 44)), row("Continuing with Opus 4.6", "44s"));
    let slow = "Waiting for Opus 4.6 \u{b7} taking longer than usual";
    assert_eq!(seen(&b.at(62 + 45)), row(slow, "45s"));
}

#[test]
fn the_first_two_quiet_seconds_show_no_row() {
    let mut b = Bench::new();
    b.tool("c1", "start");
    b.at(60);
    b.tool("c1", "complete");
    for ms in [61_000, 61_500, 62_999] {
        assert_eq!(seen(&b.at_ms(ms)), None, "{ms}");
    }
    assert_eq!(seen(&b.at(63)), row("Reviewing tool output", "2s"));
}

#[test]
fn a_reconnect_or_reload_leaves_the_clock_alone() {
    let mut b = Bench::new();
    b.tool("c1", "start");
    b.tool("c1", "complete");
    b.at(60);
    // The same rows under new keys, as a history re-read leaves them.
    for r in &mut b.client.tabs[0].chat.rows {
        r.key += 100;
    }
    b.at(65);
    assert_eq!(seen(&b.at(70)), row("Reviewing tool output", "10s"));
    // The turn's start restated a little earlier or later does not date the silence.
    let clock = b.polls.quiet;
    for shift in [s(1), s(3)] {
        let mut moved = clock;
        moved.turn = Some(b.t0 + shift);
        moved.observe(&b.client.tabs[0], b.t0 + s(71), true);
        assert_eq!(moved.quiet_since(b.t0 + s(71)), Some(b.t0 + s(60)));
    }
}

#[test]
fn another_chat_starts_its_own_silence_as_desktop_does() {
    let mut b = Bench::new();
    b.tool("c1", "start");
    b.tool("c1", "complete");
    b.at(60);
    let view = b.client.tabs[0].view_id;
    b.client.tabs[0].view_id = view + 1;
    b.at(64);
    b.client.tabs[0].view_id = view;
    // Back again: nothing at first, then counted from the return, never the whole turn.
    assert_eq!(seen(&b.at(70)), None);
    assert_eq!(seen(&b.at(73)), row("Reviewing tool output", "3s"));
}

#[test]
fn a_second_window_keeps_its_own_clock() {
    let mut b = Bench::new();
    b.tool("c1", "start");
    b.tool("c1", "complete");
    b.at(60);
    let first = std::mem::take(&mut b.polls);
    assert_eq!(seen(&b.at(80)), None);
    b.polls = first;
    assert_eq!(seen(&b.at(80)), row("Reviewing tool output", "20s"));
}

#[test]
fn named_waits_show_at_once_with_their_own_clock() {
    // Drafting a call: from the draft, then from the silence once it qualifies.
    let mut b = Bench::new();
    b.tool("c1", "start");
    b.tool("c1", "complete");
    b.at(0);
    b.send("tool.generating", json!({"name": "write_file"}));
    let w = b.at_ms(1_500);
    assert_eq!((w.settling, w.elapsed_s), (false, 1));
    assert_eq!(w.drafting_verb.as_deref(), Some("Editing"));
    // A provider's own message shows without the pause, timed from the last progress.
    b.client.phase = wings_protocol::core::Phase::Online;
    b.tool("c2", "start");
    b.tool("c2", "complete");
    b.at(30);
    b.client.tabs[0].chat.provider_wait = "Rate limited".into();
    let w = b.at(36);
    assert!(!w.settling);
    assert_eq!(
        (w.provider_wait.as_deref(), w.elapsed_s),
        (Some("Rate limited"), 6)
    );
    // Compaction owns the whole turn.
    b.send("status.update", json!({"kind": "compacting"}));
    let w = b.at(50);
    assert!(w.compacting && !w.settling);
    assert_eq!(w.elapsed_s, 50);
}

#[test]
fn unseen_thinking_names_itself_and_keeps_the_turn_clock() {
    let mut b = Bench::new();
    b.send("reasoning.delta", json!({"text": "x"}));
    let chat = &mut b.client.tabs[0].chat;
    let thought = chat.rows.last_mut().expect("thought");
    thought.text.clear();
    b.at(30);
    assert_eq!(seen(&b.at(40)), row("Thinking", "40s"));
    assert_eq!(seen(&b.at(56)), row("Still thinking", "56s"));
}

#[test]
fn stalled_text_counts_from_its_last_word() {
    let mut b = Bench::new();
    b.send("message.delta", json!({"text": "Partial"}));
    b.at(40);
    b.send("message.delta", json!({"text": " answer"}));
    assert_eq!(seen(&b.at(41)), None);
    let w = b.at(47);
    assert!(w.stalled);
    assert_eq!(seen(&w), row("Continuing with Opus 4.6", "6s"));
}

#[test]
fn an_answered_question_restarts_the_clock_at_once() {
    let mut b = Bench::new();
    b.tool("c1", "start");
    b.tool("c1", "complete");
    b.at(1);
    let question = json!({"kind": "approval", "command": "ls"});
    let chat = &mut b.client.tabs[0].chat;
    chat.ask(json!("q1"), None, true, question);
    assert!(!b.client.tabs[0].chat.questions.is_empty());
    assert_eq!(seen(&b.at(90)), None);
    b.client.tabs[0].chat.questions.clear();
    assert_eq!(seen(&b.at(91)), row("Reviewing tool output", "0s"));
}

#[test]
fn hidden_thinking_is_a_wait_and_not_progress() {
    let mut b = Bench::new();
    b.client.show_reasoning = false;
    b.send("reasoning.delta", json!({"text": "Weighing"}));
    b.at(30);
    assert_eq!(seen(&b.at(40)), row("Thinking", "40s"));
    // Between two calls it neither names the wait nor restarts its clock.
    b.tool("c1", "start");
    b.tool("c1", "complete");
    b.at(50);
    b.send("reasoning.delta", json!({"text": "Reading the output"}));
    assert_eq!(seen(&b.at(56)), row("Reviewing tool output", "6s"));
    b.client.show_reasoning = true;
    b.at(57);
    assert_eq!(seen(&b.at(60)), row("Reviewing tool output", "3s"));
}
