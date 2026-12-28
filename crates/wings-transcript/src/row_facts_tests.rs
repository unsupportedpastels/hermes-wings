use super::*;
use crate::model::{ToolCallItem, ToolCallStatus};

fn message(seed: usize, n: usize) -> TranscriptMessage {
    let role = match seed % 7 {
        0 | 1 => MessageRole::User,
        6 => MessageRole::System,
        _ => MessageRole::Assistant,
    };
    let call = ToolCallItem {
        id: format!("t{n}"),
        name: "terminal".into(),
        status: ToolCallStatus::Done,
        ..ToolCallItem::default()
    };
    TranscriptMessage {
        id: format!("m{n}"),
        role,
        content: if seed.is_multiple_of(3) { "" } else { "words" }.into(),
        tool_calls: if role == MessageRole::Assistant && seed.is_multiple_of(2) {
            vec![call]
        } else {
            Vec::new()
        },
        work_open: seed.is_multiple_of(5),
        ..TranscriptMessage::default()
    }
}

fn fresh(messages: &Messages) -> RowFacts {
    let mut facts = RowFacts::default();
    facts.extend(messages, 0, 0);
    facts
}

fn same(kept: &RowFacts, new: &RowFacts) {
    assert_eq!(kept.runs, new.runs);
    assert_eq!(kept.plans, new.plans);
    assert_eq!(kept.below, new.below);
    assert_eq!(kept.children, new.children);
    assert_eq!(kept.weights, new.weights);
    assert_eq!(kept.tops, new.tops);
    assert_eq!(kept.timeline, new.timeline);
    assert_eq!(kept.index, new.index);
    assert_eq!(kept.ids, new.ids);
    assert_eq!(kept.all_children, new.all_children);
}

#[test]
fn kept_rows_match_a_fresh_plan_after_any_edit() {
    let mut seed = 7_usize;
    let mut next = move || {
        seed = (seed * 1_103_515_245 + 12_345) % 2_147_483_648;
        seed >> 8
    };
    let mut messages: Messages = (0..60).map(|n| message(next(), n)).collect();
    for step in 0..400 {
        let at = next() % (messages.len() + 1);
        let new = message(next(), 100 + step);
        let list = messages.edit_from(at);
        match next() % 4 {
            0 => list.truncate(at.max(3)),
            1 => list.insert(at, new),
            2 if at < list.len() => list[at] = new,
            _ => list.push(new),
        }
        // Several edits may come between two frames.
        if next() % 3 > 0 {
            same(&of(&messages).borrow(), &fresh(&messages));
        }
    }
}

#[test]
fn a_change_in_the_last_turn_reads_no_earlier_turn() {
    let turn = |n: usize| [message(1, 2 * n), message(2, 2 * n + 1)];
    let mut messages: Messages = (0..500).flat_map(turn).collect();
    let _ = of(&messages);
    let last = messages.len() - 1;
    messages.edit_from(last)[last].content.push_str(" more");
    let before = wings_ui::work::so_far();
    let _ = of(&messages);
    let _ = of(&messages);
    assert_eq!(
        wings_ui::work::so_far().rows_planned - before.rows_planned,
        4
    );
}

#[test]
fn delayed_readers_match_fresh_plans_and_find_after_bursts_and_bulk_changes() {
    use crate::find::{FindCache, recompute_transcript};
    use crate::model::TranscriptState;

    let mut state = TranscriptState {
        messages: (0..32)
            .flat_map(|n| [message(1, 2 * n), message(5, 2 * n + 1)])
            .collect(),
        ..Default::default()
    };
    state.find.open();
    state.find.set_query("words");
    let mut cache = FindCache::default();
    let mut check = |state: &mut TranscriptState| {
        same(&of(&state.messages).borrow(), &fresh(&state.messages));
        let mut oracle = state.clone();
        recompute_transcript(&mut oracle);
        cache.refresh(state);
        assert_eq!(state.find, oracle.find);
    };
    check(&mut state);
    state.find.next_match();
    for change in 0..4 {
        let rows = &mut state.messages;
        match change {
            0 => (),
            1 => rows.edit_from(6)[6] = message(3, 100),
            2 => {
                rows.splice(..0, (101..125).map(|n| message(n, n)));
            }
            _ => rows.edit_from(31).truncate(31),
        }
        let tail = rows.len() - 1;
        for _ in 0..32 {
            rows.edit_from(tail)[tail].content.push_str(" words");
        }
        check(&mut state);
    }
}

#[test]
fn a_plain_edit_and_a_preference_start_over() {
    let mut messages: Messages = (0..9).map(|n| message(2, n)).collect();
    let first = of(&messages);
    assert!(Rc::ptr_eq(&first, &of(&messages.clone())));
    messages[0].role = MessageRole::User;
    assert!(!Rc::ptr_eq(&first, &of(&messages)));
    let second = of(&messages);
    let was = tool_drawer_prefs();
    let other = ToolDrawerPrefs {
        hide_code_diffs: !was.hide_code_diffs,
        ..was
    };
    crate::cards::set_tool_drawer_prefs(other);
    assert!(!Rc::ptr_eq(&second, &of(&messages)));
    crate::cards::set_tool_drawer_prefs(was);
}

#[test]
fn prepend_reuses_only_complete_turns_without_rewriting_shared_facts() {
    let mut rows: Messages = (0..60)
        .map(|i| message(if i % 3 == 0 { 1 } else { 5 }, i))
        .collect();
    // The first prompt gains a gap, and duplicate IDs must resolve to the first row.
    let old = of(&rows);
    let original = fresh(&rows);
    rows.replace_head(0, vec![message(1, 7), message(5, 8)]);
    rows.edit_from(59)[59] = message(2, 59);
    let before = wings_ui::work::so_far();
    let next = of(&rows);
    let planned = wings_ui::work::so_far().rows_planned - before.rows_planned;
    same(&old.borrow(), &original);
    same(&next.borrow(), &fresh(&rows));
    assert_eq!(next.borrow().row_of("m7"), Some(0));
    assert!(!next.borrow().runs.is_empty());
    assert!(
        planned < 16,
        "planned {planned} rows for two older messages"
    );
}

#[test]
fn prepend_replans_a_changed_middle_or_an_existing_work_line() {
    for work_line in [false, true] {
        let mut rows: Messages = (0..50)
            .map(|i| message(if i % 2 == 0 { 1 } else { 5 }, i))
            .collect();
        if work_line {
            rows[11] = message(2, 11);
        }
        let _ = of(&rows);
        rows.replace_head(0, vec![message(1, 71), message(5, 72)]);
        if !work_line {
            rows.update_rows(|rows, changed| {
                rows[0].content.push('!');
                changed(0);
                rows[12].content.replace_range(..1, "\n");
                changed(12);
            });
        }
        let before = wings_ui::work::so_far();
        let next = of(&rows);
        assert_eq!(
            wings_ui::work::so_far().rows_planned - before.rows_planned,
            52
        );
        same(&next.borrow(), &fresh(&rows));
    }
}

#[test]
fn prepend_with_a_new_tail_prompt_keeps_cold_storage_bounds() {
    let row = |i| message(if i % 2 == 0 { 1 } else { 5 }, i);
    let mut rows: Messages = (120..270).map(row).collect();
    let _ = of(&rows);
    rows.replace_head(0, (0..120).map(row).collect());
    // A fresh tick after the copied ones must not double a bulk reservation.
    rows.edit_from(268)[268].content.push('!');
    let next = of(&rows);
    let cold = fresh(&rows);
    same(&next.borrow(), &cold);
    assert!(next.borrow().timeline.capacity() <= cold.timeline.capacity());
    rows.edit_from(270).push(row(270));
    let grown = of(&rows);
    let cold = fresh(&rows);
    same(&grown.borrow(), &cold);
    assert!(grown.borrow().ids.capacity() <= cold.ids.capacity());
}

#[test]
fn prepend_replans_tail_work_without_replanning_plain_history() {
    for expanded in [false, true] {
        let mut rows: Messages = (0..40)
            .map(|i| message(if i % 2 == 0 { 1 } else { 5 }, i))
            .collect();
        rows.extend([
            message(1, 40),
            message(2, 41),
            message(5, 42),
            message(2, 43),
            message(5, 44),
        ]);
        rows[41].content.clear();
        rows[43].content.clear();
        rows[41].work_open = expanded;
        let old = of(&rows);
        let original = fresh(&rows);
        assert_eq!(original.runs.len(), 1);
        assert_eq!(original.plans[42].shown, expanded);

        rows.replace_head(0, vec![message(1, 80), message(6, 81)]);
        // Projection rewrites the last turn, even when only one call changed.
        let tail = rows.edit_from(42);
        tail[43].work_open = !expanded;
        tail[45].tool_calls[0].title = "Checked the route".into();
        let before = wings_ui::work::so_far();
        let next = of(&rows);
        let planned = wings_ui::work::so_far().rows_planned - before.rows_planned;
        same(&old.borrow(), &original);
        let cold = fresh(&rows);
        same(&next.borrow(), &cold);
        assert_eq!(next.borrow().plans[44].shown, !expanded);
        assert_eq!(next.borrow().line_row(44), Some(43));
        assert_eq!(planned, 10); // Three through the seam, seven from the last intact prompt.

        // A new prompt moves that Work into history. A later run in the tail
        // must not hide the earlier one from the splice guard.
        rows.edit_from(47).extend([message(1, 45), message(2, 46)]);
        assert_eq!(of(&rows).borrow().runs.len(), 2);
        rows.replace_head(0, vec![message(1, 82)]);
        let before = wings_ui::work::so_far();
        let next = of(&rows);
        assert_eq!(
            wings_ui::work::so_far().rows_planned - before.rows_planned,
            50
        );
        same(&next.borrow(), &fresh(&rows));
    }
}
