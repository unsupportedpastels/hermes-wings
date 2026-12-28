use super::*;
use crate::turn_layout::{folded_message, plan_rows};

fn call(id: &str, name: &str) -> ToolCallItem {
    ToolCallItem {
        id: id.into(),
        name: name.into(),
        ..ToolCallItem::default()
    }
}

/// `thought | text | calls`, at second `at`.
fn reply(id: &str, thought: &str, text: &str, calls: &[&str], at: i64) -> TranscriptMessage {
    let calls = calls.iter().enumerate();
    TranscriptMessage {
        id: id.into(),
        role: MessageRole::Assistant,
        content: text.into(),
        reasoning_summary: (!thought.is_empty()).then(|| thought.into()),
        tool_calls: calls
            .map(|(n, name)| call(&format!("{id}-{n}"), name))
            .collect(),
        created_at_ms: (at > 0).then_some(at * 1_000),
        completed_at_ms: (at > 0).then_some(at * 1_000 + 5_000),
        ..TranscriptMessage::default()
    }
}

fn prompt(at: i64) -> TranscriptMessage {
    TranscriptMessage {
        id: "u".into(),
        role: MessageRole::User,
        content: "Go".into(),
        created_at_ms: Some(at * 1_000),
        ..TranscriptMessage::default()
    }
}

/// Start, call the line goes above, end.
fn shape(messages: &[TranscriptMessage]) -> Vec<(usize, Option<usize>, usize)> {
    let runs = work_runs(messages);
    runs.iter().map(|r| (r.start, r.at, r.end)).collect()
}

/// A delivered file breaks the fold in place (`turn-work-fold.tsx` `DELIVERS_MEDIA_RE`).
#[test]
fn each_unbroken_run_of_work_gets_its_line_where_it_began() {
    let msgs = vec![
        prompt(1),
        reply("a", "why", "", &["terminal", "read_file"], 10),
        reply("b", "", "", &["terminal"], 20),
        reply("c", "", "I found [it](#media:file).", &[], 30),
        reply("d", "", "", &["patch"], 40),
        reply("e", "sure", "", &[], 50),
        reply("f", "", "Done.", &[], 60),
    ];
    assert_eq!(shape(&msgs), [(1, None, 3), (4, None, 6)]);
    let runs = work_runs(&msgs);
    let plans = plan_rows(&msgs, &runs);
    let shown: Vec<bool> = plans.iter().map(|p| p.shown).collect();
    assert_eq!(shown, [true, false, false, true, false, false, true]);
    // The second line stands clear of the file above it, and heads the answer below it.
    assert_eq!(plans[4].summary.map(|(_, top)| top), Some(20.0));
    assert_eq!((plans[3].top, plans[6].top), (20.0, 20.0));
    // Each line counts and opens its own work only.
    assert_eq!(runs[0].calls(&msgs).count(), 3);
    assert_eq!(runs[1].calls(&msgs).count(), 1);
    assert_eq!((runs[0].owner(&msgs), runs[1].owner(&msgs)), ("a", "d"));
    let mut opened = msgs.clone();
    opened[4].work_open = true;
    let runs = work_runs(&opened);
    assert_eq!([runs[0].expanded, runs[1].expanded], [false, true]);
    let shown = plan_rows(&opened, &runs);
    let shown: Vec<bool> = shown.iter().map(|p| p.shown).collect();
    assert_eq!(shown, [true, false, false, true, true, true, true]);
}

#[test]
fn work_after_text_in_one_message_folds_below_that_text() {
    let msgs = vec![
        prompt(1),
        reply(
            "a",
            "why",
            "First. ![chart](plot.png)",
            &["terminal", "read_file"],
            10,
        ),
        reply("b", "", "", &["read_file"], 20),
        reply("c", "", "Done.", &[], 30),
    ];
    // The thought alone keeps its own line; the calls fold between the text and the answer.
    assert_eq!(shape(&msgs), [(1, Some(0), 3)]);
    let runs = work_runs(&msgs);
    let (kept, lines) = folded_message(&msgs[1], 1, runs_in(&runs, 1));
    assert!(kept.reasoning_summary.is_some() && kept.tool_calls.is_empty());
    assert_eq!(lines.iter().map(|l| l.0).collect::<Vec<_>>(), [0]);
    let plans = plan_rows(&msgs, &runs);
    assert!(plans[1].inside && plans[1].summary.is_none());
    assert!(plans[1].shown && !plans[2].shown);
    assert_eq!(plans[3].top, 20.0);
}

#[test]
fn a_result_card_ends_a_run_and_each_line_opens_alone() {
    let calls = ["terminal", "image_generate", "terminal", "read_file"];
    let mut msgs = vec![prompt(1), reply("a", "", "", &calls, 10)];
    assert_eq!(shape(&msgs), [(1, None, 2), (1, Some(2), 2)]);
    let runs = work_runs(&msgs);
    assert_eq!((runs[0].owner(&msgs), runs[1].owner(&msgs)), ("a", "a-2"));
    let (kept, lines) = folded_message(&msgs[1], 1, &runs);
    assert_eq!(kept.tool_calls.len(), 1);
    assert_eq!(lines.iter().map(|l| l.0).collect::<Vec<_>>(), [1]);
    msgs[1].tool_calls[2].work_open = true;
    let runs = work_runs(&msgs);
    assert_eq!([runs[0].expanded, runs[1].expanded], [false, true]);
    let (kept, lines) = folded_message(&msgs[1], 1, &runs);
    let names: Vec<&str> = kept.tool_calls.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, &calls[1..]);
    assert_eq!(lines.iter().map(|l| l.0).collect::<Vec<_>>(), [1]);
    // A card the reader closed no longer parts the work.
    msgs[1].tool_calls[1].dismissed = true;
    assert_eq!(shape(&msgs), [(1, None, 2)]);
}

#[test]
fn thoughts_alone_and_open_replies_never_fold() {
    let thoughts = vec![prompt(1), reply("a", "why", "Done.", &[], 10)];
    assert_eq!(shape(&thoughts), []);
    let mut msgs = vec![prompt(1), reply("a", "why", "", &["terminal"], 10)];
    assert_eq!(shape(&msgs), [(1, None, 2)]);
    msgs[1].turn_live = true;
    assert_eq!(shape(&msgs), []);
}

#[test]
fn a_lone_run_reports_the_turn_and_several_report_their_own_length() {
    let mut msgs = vec![
        prompt(1),
        reply("a", "why", "", &["terminal"], 10),
        reply("b", "", "", &["terminal"], 20),
        reply("c", "", "Done.", &[], 31),
    ];
    let seconds = |msgs: &[TranscriptMessage]| -> Vec<Option<u64>> {
        work_runs(msgs).iter().map(|r| r.seconds(msgs)).collect()
    };
    assert_eq!(seconds(&msgs), [Some(35)]);
    msgs.insert(2, reply("n", "", "Half way.", &[], 16));
    assert_eq!(seconds(&msgs), [Some(35)]);
    msgs[2].content.push_str(" [progress](#media:chart)");
    // From the thought to the end of its call, and from the note to the end of the next call.
    assert_eq!(seconds(&msgs), [Some(5), Some(9)]);
    msgs[1].completed_at_ms = None;
    assert_eq!(seconds(&msgs), [None, Some(9)]);
}

#[test]
fn runs_in_finds_every_run_that_touches_a_row() {
    let calls = ["terminal", "image_generate", "terminal"];
    let msgs = vec![
        prompt(1),
        reply("a", "", "", &calls, 0),
        reply("b", "", "", &["terminal"], 0),
        reply("c", "", "Done.", &[], 0),
        prompt(2),
        reply("d", "", "", &["terminal"], 0),
    ];
    let runs = work_runs(&msgs);
    let touching = |row| {
        let naive = runs.iter().filter(|r| r.start <= row && row < r.end);
        assert!(naive.eq(runs_in(&runs, row)));
        runs_in(&runs, row).len()
    };
    assert_eq!([0, 1, 2, 3, 4, 5, 6].map(touching), [0, 2, 1, 0, 0, 1, 0]);
    assert!(work_runs(&[]).is_empty() && runs_in(&[], 3).is_empty());
}

#[path = "settled_fold.rs"]
mod settled_fold;
