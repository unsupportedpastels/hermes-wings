use super::*;
use crate::delegate_card::DelegateCardRow;
use crate::model::MessageRole;
use crate::work_runs::work_runs;

fn call(name: &str) -> ToolCallItem {
    ToolCallItem {
        id: name.into(),
        name: name.into(),
        ..ToolCallItem::default()
    }
}

fn reply(id: &str, thought: &str, text: &str, calls: Vec<ToolCallItem>) -> TranscriptMessage {
    TranscriptMessage {
        id: id.into(),
        role: MessageRole::Assistant,
        content: text.into(),
        reasoning_summary: (!thought.is_empty()).then(|| thought.into()),
        tool_calls: calls,
        ..TranscriptMessage::default()
    }
}

/// The gaps Desktop's computed layout has at 1440 px, dark.
#[test]
fn settled_fold_gaps_match_desktops_measured_ones() {
    use BlockKind::{Activity, Content, Diff, Line, Picture, Tool};
    for (prev, next, want) in [
        (Picture, Content, 0.0),
        (Content, Picture, 20.0),
        (Activity, Content, 20.0),
        (Content, Tool, 20.0),
        (Tool, Content, 20.0),
        (Tool, Tool, 6.0),
        (Activity, Tool, 4.0),
        (Tool, Activity, 4.0),
        (Activity, Activity, 4.0),
        (Content, Content, 12.0),
        (Content, Diff, 20.0),
        (Diff, Content, 20.0),
        (Diff, Diff, 20.0),
        (Line, Content, 20.0),
        (Line, Tool, 20.0),
        (Line, Activity, 20.0),
        (Content, Line, 20.0),
        (Tool, Line, 20.0),
        (Tool, Diff, 20.0),
    ] {
        assert_eq!(block_gap(prev, next), want, "{prev:?} {next:?}");
    }
}

#[test]
fn a_row_is_spaced_by_what_it_draws() {
    let mut edit = call("patch");
    edit.inline_diff = Some("+a".into());
    assert_eq!(tool_kind(&edit), BlockKind::Activity);
    edit.expanded = true;
    assert_eq!(tool_kind(&edit), BlockKind::Diff);
    // Measured: 4 px between a run of steps and a card drawn on its own.
    assert_eq!(tool_kind(&call("image_generate")), BlockKind::Activity);
    let mut spawn = call("delegate_task");
    spawn.delegate_rows = vec![DelegateCardRow::default()];
    assert_eq!(tool_kind(&spawn), BlockKind::Activity);
    let mut msg = reply(
        "a",
        "why",
        "text",
        vec![call("terminal"), call("read_file")],
    );
    msg.tool_calls[0].dismissed = true;
    use BlockKind::{Activity, Content, Tool};
    assert_eq!(message_blocks(&msg), [Activity, Content, Tool]);
}

#[test]
fn folding_hides_steps_and_notes_but_keeps_answers_and_results() {
    let user = TranscriptMessage {
        role: MessageRole::User,
        ..TranscriptMessage::default()
    };
    let mut msgs = vec![
        user,
        reply("a", "why", "First.", vec![call("terminal")]),
        reply("b", "", "", vec![call("read_file")]),
        reply("c", "", "", vec![call("image_generate")]),
        reply("d", "", "Done.", vec![]),
    ];
    let runs = work_runs(&msgs);
    let plans = plan_rows(&msgs, &runs);
    let shown: Vec<bool> = plans.iter().map(|p| p.shown).collect();
    assert_eq!(shown, [true, false, false, true, true]);
    let kept = folded_message(&msgs[1], 1, runs_in(&runs, 1)).0;
    assert_eq!((kept.content.as_str(), kept.tool_calls.len()), ("", 0));
    assert!(!plans[1].inside && plans[1].summary.is_some());
    assert_eq!(plans[3].top, 20.0);
    assert_eq!(
        folded_message(&msgs[4], 4, runs_in(&runs, 4)).0.content,
        "Done."
    );

    msgs[1].work_open = true;
    let runs = work_runs(&msgs);
    let open = plan_rows(&msgs, &runs);
    assert!(open.iter().all(|p| p.shown));
    assert_eq!(folded_message(&msgs[1], 1, runs_in(&runs, 1)).0, msgs[1]);
    assert_eq!(
        [open[1].top, open[2].top, open[3].top, open[4].top],
        [20.0, 6.0, 4.0, 20.0]
    );

    // A running turn keeps its steps on screen.
    msgs[4].turn_live = true;
    assert!(work_runs(&msgs).is_empty());
}

#[test]
fn a_reply_has_one_action_bar_after_its_last_text() {
    let mut msgs = vec![
        reply("a", "", "First.", vec![call("terminal")]),
        reply("b", "", "Done.", vec![]),
        reply("c", "", "", vec![call("terminal")]),
    ];
    let bars = |msgs: &[TranscriptMessage]| [0, 1].map(|i| ends_reply(msgs, i));
    assert_eq!(bars(&msgs), [false, true]);
    // None while the turn runs, whatever has already been said.
    msgs[2].streaming = true;
    assert_eq!(bars(&msgs), [false, false]);
    msgs[2].streaming = false;
    for msg in &mut msgs {
        msg.turn_live = true;
    }
    assert_eq!(bars(&msgs), [false, false]);
}
