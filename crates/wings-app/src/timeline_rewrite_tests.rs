//! A tick whose prompt a compaction, an undo or an edit changed after the index was read.
use super::*;

/// The answer below the prompt at the reader's place: equal prompts differ only there.
fn answer_shown(rig: &mut Rig) -> Option<String> {
    frames(&mut rig.v, 1);
    rig.win
        .read_with(&rig.v, |ws, _| {
            let tr = &ws.workspace.transcript;
            let tops = tr.message_tops.borrow();
            let at = tr.messages.iter().position(|m| {
                let top = tops.get(&m.id);
                m.role == wings_transcript::model::MessageRole::User
                    && top.is_some_and(|top| (-0.5..=9.).contains(&top))
            })?;
            let said = tr.messages[at..]
                .iter()
                .find(|m| m.content.contains("answer "))?;
            said.content.split(" paragraph").next().map(str::to_owned)
        })
        .unwrap()
}

/// Rows of turn `turn` in [`turns`] with one tool call.
fn rows_of(turn: usize) -> std::ops::Range<usize> {
    turn * 4..turn * 4 + 4
}

fn same_text(mut chat: Vec<Value>, turns: std::ops::Range<usize>) -> Vec<Value> {
    for turn in turns {
        chat[turn * 4]["content"] = "continue".into();
    }
    chat
}

#[gpui::test]
fn ten_equal_prompts_are_told_apart_after_a_compaction(cx: &mut TestAppContext) {
    // Three of the equal prompts are undone as well, so the places in the index shift.
    for (turn, undone) in [(4, 0), (6, 3), (10, 3)] {
        let chat = same_text(turns(24, 1), 2..12);
        let mut rig = Rig::new(cx, chat.clone());
        let mut after = compacted(chat, rows_of(5).start);
        if turn == 4 {
            after = compacted(after, 0);
        }
        after.drain(rows_of(0).start..rows_of(undone).start);
        rig.script(|s| s.rewritten = Some(after));
        rig.click(turn, 24);
        rig.idle(60);
        assert_eq!(rig.toast(), None);
        assert_eq!(answer_shown(&mut rig), Some(format!("answer {turn}")));
        rig.close();
    }
}

#[gpui::test]
fn a_new_index_does_not_list_the_loaded_prompts_twice(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx, turns(16, 6));
    let before = rig.ticks();
    assert_eq!(before.0 + before.1, 16);
    rig.script(|s| s.rewritten = Some(compacted(turns(16, 6), 0)));
    rig.click(5, 16);
    rig.at("compaction", 5);
    rig.win
        .update(&mut rig.v, |ws, _, cx| {
            super::super::super::super::super::hold::scroll_to_bottom(ws);
            cx.notify();
        })
        .unwrap();
    rig.idle(20);
    assert_eq!(rig.ticks(), before);
    rig.click(9, 16);
    rig.at("the next tick", 9);
    rig.close();
}

#[gpui::test]
fn an_undone_prompt_among_equal_ones_gives_the_notice(cx: &mut TestAppContext) {
    let chat = same_text(turns(24, 1), 2..12);
    let mut rig = Rig::new(cx, chat.clone());
    let mut after = compacted(chat, 0);
    after.drain(rows_of(6));
    rig.script(|s| s.rewritten = Some(after));
    rig.click(6, 24);
    rig.idle(60);
    assert_eq!(rig.toast().as_deref(), Some("Couldn't go to that message"));
    let (_, end, following) = rig.place("ask 23");
    assert!(end && following, "the reader stays where he was");
    rig.close();
}

#[gpui::test]
fn prompts_that_nothing_tells_apart_give_the_notice(cx: &mut TestAppContext) {
    // Sent at the same moment, or by a gateway that does not say when.
    for (turn, sent, reached) in [
        (6, json!(1_790_000_000.0), false),
        (6, Value::Null, false),
        (1, Value::Null, true),
    ] {
        let mut chat = same_text(turns(24, 1), 2..12);
        for row in chat.iter_mut().filter(|r| r["role"] == "user") {
            row["timestamp"] = sent.clone();
        }
        let mut rig = Rig::new(cx, chat.clone());
        rig.script(|s| s.rewritten = Some(compacted(chat, 0)));
        rig.click(turn, 24);
        rig.idle(60);
        assert_eq!(rig.toast().is_none(), reached, "turn {turn}, sent {sent}");
        if reached {
            assert_eq!(answer_shown(&mut rig), Some(format!("answer {turn}")));
        }
        rig.close();
    }
}

/// A chat of 1,200 prompts with its whole index read.
fn long(cx: &mut TestAppContext) -> Rig {
    let mut rig = Rig::new(cx, turns(1200, 0));
    while rig.ticks().0 + rig.ticks().1 < 1200 {
        let before = rig.ticks();
        let at = rig.bring(0);
        rig.press(at, |_| {});
        for _ in 0..100 {
            rig.idle(5);
            if rig.ticks() != before {
                break;
            }
        }
        assert_ne!(
            rig.ticks(),
            before,
            "'Show earlier' reads the next page of the index"
        );
    }
    rig
}

#[gpui::test]
fn a_compacted_prompt_beyond_the_first_page_of_the_index_is_found(cx: &mut TestAppContext) {
    let mut rig = long(cx);
    rig.script(|s| s.rewritten = Some(compacted(turns(1200, 0), 0)));
    let (prefix, loaded) = rig.ticks();
    let at = rig.bring(1100 + prefix + loaded - 1200);
    rig.press(at, |_| {});
    rig.at("third page of the index", 1100);
    let read = rig.answers.0.lock().unwrap().asked.clone();
    let index = read.iter().filter(|r| r.contains("/timeline?")).count();
    assert_eq!(index, 3 + 3, "every page once per reading");
    rig.close();
}

#[gpui::test]
fn the_next_click_stops_the_search_and_keeps_the_ticks(cx: &mut TestAppContext) {
    let mut rig = long(cx);
    let ticks = rig.ticks();
    rig.script(|s| {
        s.rewritten = Some(compacted(turns(1200, 0), 1000 * 2));
        s.slow_index = Duration::from_millis(150);
    });
    let at = rig.bring(1100 + ticks.0 + ticks.1 - 1200);
    rig.press(at, |_| {});
    rig.idle(20);
    assert!(rig.loading().is_some());
    assert_eq!(rig.ticks(), ticks, "the old ticks stay during the search");
    let at = rig.bring(700 + ticks.0 + ticks.1 - 1200);
    rig.press(at, |_| {});
    rig.at("the newer click", 700);
    rig.close();
}

#[gpui::test]
fn a_compaction_while_the_click_is_served_is_no_dead_end(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx, turns(16, 6));
    rig.script(|s| s.slow = Duration::from_millis(60));
    let at = rig.tick(5);
    rig.press(at, |rig| {
        rig.receive(
            "status.update",
            json!({"kind":"compacting","text":"Compacting"}),
        );
    });
    rig.script(|s| s.rewritten = Some(compacted(turns(16, 6), 0)));
    rig.receive(
        "status.update",
        json!({"kind":"compacted","text":"Compacted"}),
    );
    rig.at("compaction runs", 5);
    rig.close();
}
