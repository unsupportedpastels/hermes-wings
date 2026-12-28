//! A turn reloaded from history and the same parts in separate live bubbles.
use super::*;
use crate::find::{message_searchable_len_in, message_searchable_text_in, search_transcript};
use crate::model::{TranscriptAction, TranscriptState};
use crate::turn_layout::{BlockKind, blocks_of};

#[test]
fn a_note_joins_both_steps_and_toggle_restores_the_original_order() {
    for joined in [false, true] {
        let mut rows = vec![
            prompt(1),
            reply("read", "", "", &["read_file"], 3),
            reply("note", "thinking", "Checking totals.", &[], 5),
            reply("answer", "", "Done.", &[], 10),
        ];
        if joined {
            rows[2].tool_calls.push(call("t", "terminal"));
        } else {
            rows.insert(3, reply("shell", "", "", &["terminal"], 7));
        }
        let mut state = TranscriptState {
            messages: rows.into(),
            ..Default::default()
        };
        let last = state.messages.len() - 1;
        let toggle = TranscriptAction::ToggleWork("read".into());
        for open in [false, true, false] {
            let facts = crate::row_facts::of(&state.messages);
            let facts = facts.borrow();
            assert_eq!(shape(&state.messages), [(1, None, last)]);
            assert_eq!(facts.runs[0].expanded, open);
            assert_eq!(facts.children[1], if open { 2 } else { 1 });
            assert_eq!(facts.plans[last].top, 20.0);
            assert_eq!(facts.line_row(2), Some(1));
            let children: Vec<_> = facts.child_ids().flatten().map(String::as_str).collect();
            assert!(
                children
                    .iter()
                    .copied()
                    .eq(state.messages.iter().map(|m| m.id.as_str()))
            );
            let drawn: Vec<_> = (1..=last)
                .flat_map(|i| blocks_of(&state.messages[i], i, runs_in(&facts.runs, i)))
                .collect();
            use BlockKind::{Activity, Content, Tool};
            if open {
                assert_eq!(drawn, [Tool, Activity, Content, Tool, Content]);
                assert_eq!(facts.plans[1].top, 20.0);
            } else {
                assert_eq!(drawn, [Content]);
                assert!(facts.children[2..last].iter().all(|&n| n == 0));
            }
            drop(facts);
            assert_eq!(
                search_transcript(&state, "checking").len(),
                usize::from(open)
            );
            assert_eq!(search_transcript(&state, "done")[0].message_index, last);
            assert_eq!(
                message_searchable_text_in(&state, 2),
                if open { "Checking totals." } else { "" }
            );
            assert_eq!(
                message_searchable_len_in(&state, 2),
                message_searchable_text_in(&state, 2).len()
            );
            assert!(state.apply_action(&toggle));
        }
    }
}

#[test]
fn work_durations_stop_at_hidden_prompts_in_both_directions() {
    let mut rows = [
        prompt(100),
        reply("first", "", "", &["terminal"], 101),
        reply("answer", "", "First", &[], 103),
        reply("wake", "", "", &["terminal"], 701),
        reply("later", "", "Second", &[], 703),
    ];
    for row in &mut rows[3..] {
        row.work_stretch = 42;
    }
    let seconds = |rows: &[TranscriptMessage]| {
        work_runs(rows)
            .iter()
            .map(|r| r.seconds(rows))
            .collect::<Vec<_>>()
    };
    assert_eq!(seconds(&rows), [Some(8), Some(7)]);
    rows[4].facts.seconds = Some(12);
    assert_eq!(seconds(&rows), [Some(8), Some(12)]);
    // Two runs in the wake: even the first call must not borrow the preceding answer's time.
    rows[4].tool_calls.push(call("late", "terminal"));
    assert_eq!(seconds(&rows), [Some(8), Some(5), None]);
    rows[4].turn_live = true;
    assert!(work_runs(&rows).is_empty());
}

#[test]
fn a_boundary_only_edit_replans_the_tail_like_a_cold_load() {
    let mut state = TranscriptState::default();
    for n in 0..100 {
        state.messages.extend([
            TranscriptMessage {
                id: format!("user{n}"),
                ..prompt(1)
            },
            reply(&format!("answer{n}"), "", "Earlier", &[], 3),
        ]);
    }
    state.messages.extend([
        prompt(10),
        reply("first", "", "", &["terminal"], 11),
        reply("partial", "", "Original", &[], 13),
        reply("second", "", "", &["terminal"], 60),
        reply("final", "", "Later", &[], 63),
    ]);
    assert_eq!(message_searchable_text_in(&state, 202), "");
    let mut cache = crate::find::FindCache::default();
    state.find.open();
    state.find.set_query("Original");
    assert!(cache.refresh(&mut state));
    assert!(state.find.matches.is_empty());
    for (key, expected) in [(42, "Original"), (0, "")] {
        for row in &mut state.messages.edit_from(203)[203..] {
            row.work_stretch = key;
        }
        let before = wings_ui::work::so_far();
        assert!(cache.refresh(&mut state));
        assert_eq!(state.find.active_message_index(), (key != 0).then_some(202));
        assert!(!cache.refresh(&mut state));
        assert_eq!(message_searchable_text_in(&state, 202), expected);
        let warm = crate::row_facts::of(&state.messages);
        assert_eq!(
            wings_ui::work::so_far().rows_planned - before.rows_planned,
            7
        );
        let cold = crate::row_facts::of(&state.messages.to_vec().into());
        assert_eq!(warm.borrow().runs, cold.borrow().runs);
        assert_eq!(warm.borrow().plans, cold.borrow().plans);
    }
}

#[test]
fn error_copy_does_not_outweigh_a_long_answer() {
    let mut error = reply("error", "", &"x".repeat(900), &[], 4);
    error.error_card = Some(Default::default());
    let rows = [
        reply("a", "", &"x".repeat(601), &["terminal"], 1),
        reply("b", "", "Signoff", &[], 2),
        error,
    ];
    assert_eq!(shape(&rows), [(0, Some(0), 1)]);
}

#[test]
fn only_the_last_longer_answer_survives_before_a_signoff() {
    let mut rows = vec![
        reply("a", "", &"x".repeat(800), &["terminal"], 1),
        reply("b", "considering", &"x".repeat(601), &["terminal"], 2),
        reply("c", "", &"x".repeat(600), &["terminal"], 3),
        reply(
            "d",
            "",
            &format!("[log]({})", "x".repeat(900)),
            &["terminal"],
            4,
        ),
        reply(
            "e",
            "",
            &format!("<THINK>{}</think>ok", "x".repeat(900)),
            &["terminal"],
            5,
        ),
        reply(
            "f",
            "",
            &format!("ok{}yes", "\n ".repeat(900)),
            &["terminal"],
            6,
        ),
        reply("g", "", "Done.", &[], 7),
    ];
    assert_eq!(shape(&rows), [(0, None, 2), (1, Some(0), 6)]);
    let visible = |rows: &[TranscriptMessage]| {
        let runs = work_runs(rows);
        rows.iter()
            .enumerate()
            .filter_map(|(i, m)| {
                let kept = folded_message(m, i, runs_in(&runs, i)).0;
                (!kept.content.is_empty()).then_some(i)
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(visible(&rows), [1, 6]);
    rows[6].content = "x".repeat(601);
    assert_eq!(visible(&rows), [0, 6]);
    rows.push(reply("h", "", &"x".repeat(199), &[], 8));
    assert_eq!(visible(&rows), [6, 7]);
    rows[1].content = format!("{}a", "😀".repeat(400));
    assert_eq!(visible(&rows), [1, 6, 7]);
}

#[test]
fn a_kept_card_in_the_notes_row_stays_findable_without_the_note() {
    let mut row = reply(
        "a",
        "",
        "Progress",
        &["terminal", "manage_catalog", "read_file"],
        1,
    );
    row.tool_calls[1].title = "Choose app".into();
    let state = TranscriptState {
        messages: vec![row, reply("b", "", "Done", &[], 2)].into(),
        ..Default::default()
    };
    let hits = search_transcript(&state, "app");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].byte_start, 7);
    assert_eq!(message_searchable_text_in(&state, 0), "Choose app");
    assert_eq!(message_searchable_len_in(&state, 0), 10);
    assert!(search_transcript(&state, "progress").is_empty());
}

#[test]
fn a_delivery_or_an_interactive_card_keeps_its_own_place() {
    let answer = reply("answer", "", "Done", &[], 10);
    for text in [
        "![plot](graph.png)",
        "[report](  #media:sheet)",
        "File\nMEDIA:/report.pdf",
    ] {
        let rows = [reply("a", "", text, &["read_file"], 1), answer.clone()];
        assert_eq!(shape(&rows), [(0, Some(0), 1)]);
    }
    let mut first = reply("a", "", "Here", &["read_file"], 1);
    first.attachments.push(Default::default());
    assert_eq!(shape(&[first, answer.clone()]), [(0, Some(0), 1)]);
    for name in ["manage_connections", "manage_connections:card"] {
        let mut rows = [
            reply("a", "", "", &["read_file", name, "terminal"], 1),
            answer.clone(),
        ];
        for result in [None, Some(r#"{"said":"Use this folder"}"#)] {
            rows[0].tool_calls[1].result_json = result.map(str::to_owned);
            assert_eq!(shape(&rows), [(0, None, 1), (0, Some(2), 1)]);
            assert_eq!(
                folded_message(&rows[0], 0, &work_runs(&rows)).0.tool_calls[0].name,
                name
            );
        }
        rows[0].tool_calls[1].result_json = Some("{}".into());
        assert_eq!(shape(&rows), [(0, None, 1)]);
    }
    let mut rows = [reply("a", "", "Saving", &["cronjob"], 1), answer];
    rows[0].saved_jobs.push(Default::default());
    let plans = plan_rows(&rows, &work_runs(&rows));
    assert!(plans[0].shown && plans[0].summary.is_some());
}

#[test]
fn only_a_finished_turn_folds_and_late_calls_do_not_take_its_last_text() {
    let rows = [
        reply("a", "", "Progress", &["terminal"], 1),
        reply("b", "thought", "Answer", &["read_file"], 2),
    ];
    for change in [
        (|r: &mut TranscriptMessage| r.turn_live = true) as fn(&mut TranscriptMessage),
        |r| r.streaming = true,
        |r| r.keep_unfolded = true,
        |r| r.tool_calls[0].status = ToolCallStatus::Running,
        |r| r.approval = Some(Default::default()),
        |r| r.clarify = Some(Default::default()),
    ] {
        let mut live = rows.clone();
        change(&mut live[1]);
        assert!(work_runs(&live).is_empty());
    }
    let runs = work_runs(&rows);
    assert_eq!(shape(&rows), [(0, None, 2), (1, Some(0), 2)]);
    let (kept, lines) = folded_message(&rows[1], 1, &runs);
    assert_eq!(kept.content, "Answer");
    assert!(kept.reasoning_summary.is_none() && kept.tool_calls.is_empty());
    assert_eq!(lines.len(), 1);
}

#[test]
fn windowed_heights_and_anchors_follow_hidden_notes_after_toggle() {
    use crate::view::sticky_prompt::ColumnChildMeta;
    use crate::windowing::{Viewport, WindowMetrics, begin_window_frame, take_window_plan};
    use gpui::{Bounds, ListOffset, point, px, size};
    let mut state = TranscriptState::default();
    for n in 0..12 {
        state.messages.extend([
            reply(&format!("step{n}"), "", "", &["terminal"], 1),
            reply(&format!("note{n}"), "", "Looking", &["read_file"], 2),
            reply(&format!("answer{n}"), "", "Done", &[], 3),
            TranscriptMessage {
                id: format!("user{n}"),
                ..prompt(5)
            },
        ]);
    }
    let metrics = WindowMetrics::new();
    let vp = Viewport {
        size: size(px(720.), px(200.)),
        anchor: Some(ListOffset {
            item_ix: 0,
            offset_in_item: px(0.),
        }),
    };
    let rect = |y: f32, h: f32| Bounds::new(point(px(0.), px(y)), size(px(720.), px(h)));
    let (_, guard, _) = begin_window_frame(&metrics, &state, vp);
    let plan = take_window_plan(false).0.unwrap();
    let children: Vec<_> = (0..36).map(|i| rect(40. * i as f32, 20.)).collect();
    let metas: Vec<_> = (0..36).map(|_| ColumnChildMeta::plain(1)).collect();
    assert!(!plan.record_prepaint(&children, &metas, None, None, rect(0., 200.), None));
    drop(guard);
    assert_eq!(metrics.measured_len(), 48);
    assert_eq!(metrics.row_body_top(2), 40.);
    assert_eq!(metrics.row_top_offset(1), metrics.row_top_offset(2));
    assert!(state.apply_action(&TranscriptAction::ToggleWork("step9".into())));
    let (_, _guard, _) = begin_window_frame(&metrics, &state, vp);
    let snapshot = metrics.last_slice().unwrap();
    assert!(snapshot.is_virtualized());
    assert_eq!(snapshot.unmeasured_start, 36);
    assert_eq!(
        crate::row_facts::of(&state.messages).borrow().children[36..40],
        [2, 1, 1, 1]
    );
}
