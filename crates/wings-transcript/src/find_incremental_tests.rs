//! Compare every edit with the standalone full search, which builds fresh work runs.

use crate::cards::{ToolDrawerPrefs, set_tool_drawer_prefs, tool_drawer_prefs};
use crate::model::{MessageRole, ToolCallItem, ToolCallStatus, TranscriptMessage, TranscriptState};

use super::search::SEARCHED;
use super::{FindCache, MAX_FIND_MATCHES, recompute_transcript};

fn row(id: usize, role: MessageRole, text: &str) -> TranscriptMessage {
    TranscriptMessage {
        id: format!("row-{id}"),
        role,
        content: text.into(),
        ..Default::default()
    }
}

fn history(turns: usize) -> TranscriptState {
    let mut state = TranscriptState {
        messages: (0..turns)
            .flat_map(|i| {
                [
                    row(2 * i, MessageRole::User, "question"),
                    row(2 * i + 1, MessageRole::Assistant, "🌍 ΟΔΟΣ 東京"),
                ]
            })
            .collect(),
        ..Default::default()
    };
    state.find.open();
    state.find.set_query("οδος");
    state
}

/// Count the real search loop only, not the oracle. Start both at the same cursor.
fn check(cache: &mut FindCache, state: &mut TranscriptState) -> usize {
    let mut oracle = state.clone();
    recompute_transcript(&mut oracle);
    let before = SEARCHED.get();
    cache.refresh(state);
    let rows = SEARCHED.get() - before;
    assert_eq!(state.find, oracle.find);
    assert_eq!(state.find.active_match(), oracle.find.active_match());
    assert_eq!(state.find.counter_label(), oracle.find.counter_label());
    rows
}

#[test]
fn stream_searches_only_the_last_turn_and_keeps_the_selected_occurrence() {
    let mut state = history(97);
    let mut cache = FindCache::default();
    let n = state.messages.len();
    assert_eq!(check(&mut cache, &mut state), n);
    state.find.next_match();
    let selected = state.find.active_match().unwrap().clone();
    assert_eq!(check(&mut cache, &mut state), 0);
    for delta in [" 🗺️ ", "ΟΔ", "Ο", "Σ", " οδος", " 東京"] {
        state.messages.edit_from(n - 1)[n - 1]
            .content
            .push_str(delta);
        assert_eq!(check(&mut cache, &mut state), 2);
        assert_eq!(state.find.active_match(), Some(&selected));
    }
    assert_eq!(state.find.counter_label(), "2 / 99");
    // Two edits before refresh: start at prompt 6, strictly before edited prompt 8.
    state.messages.edit_from(8)[8].content = "ΟΔΟΣ".into();
    state.messages.edit_from(n - 1)[n - 1].content.clear();
    assert_eq!(check(&mut cache, &mut state), n - 6);
    state.messages.insert(0, row(n, MessageRole::User, "οΔοΣ"));
    assert_eq!(check(&mut cache, &mut state), n + 1);
    assert_eq!(state.find.active_index, 2);
    assert_eq!(
        state.find.active_match().unwrap().message_id,
        selected.message_id
    );
    state.messages.edit_from(3).truncate(3);
    check(&mut cache, &mut state);
    assert_eq!(state.find.counter_label(), "2 / 2");
    state.messages.clear();
    check(&mut cache, &mut state);
    assert!(state.find.active_match().is_none());
}

#[test]
fn unrelated_revisions_expired_edits_and_changed_queries_start_over() {
    let mut state = history(19);
    let mut cache = FindCache::default();
    let len = state.messages.len();
    check(&mut cache, &mut state);
    let mut other = history(19);
    other.messages[1].content = "東京 ΟΔΟΣ 🌍".into();
    state.messages = other.messages;
    assert_eq!(check(&mut cache, &mut state), len);
    assert_eq!(state.find.matches[0].byte_start, "東京 ".len());
    state.messages.edit_from(1)[1].content.clear();
    for _ in 0..20 {
        state.messages.edit_from(len - 1)[len - 1].content.push('!');
    }
    assert_eq!(check(&mut cache, &mut state), len);
    state.find.set_query("東京");
    assert_eq!(check(&mut cache, &mut state), len);
    state.find.set_query("new hit");
    assert_eq!(check(&mut cache, &mut state), len);
    assert!(state.find.matches.is_empty());
    state.find.set_query("another");
    assert_eq!(check(&mut cache, &mut state), len);
    for part in ["an", "other"] {
        state.messages.edit_from(len - 1)[len - 1]
            .content
            .push_str(part);
        assert_eq!(check(&mut cache, &mut state), 2);
    }
    assert_eq!(state.find.counter_label(), "1 / 1");
    state.find.matches.clear();
    assert_eq!(check(&mut cache, &mut state), len);
    state.find.set_query("");
    assert_eq!(check(&mut cache, &mut state), 0);
    state.find.set_query("another");
    assert_eq!(check(&mut cache, &mut state), len);
    state.find.close();
    state.messages[0].content = "another".into();
    assert_eq!(check(&mut cache, &mut state), 0);
    state.find.open();
    state.find.set_query("another");
    assert_eq!(check(&mut cache, &mut state), len);
    assert_eq!(state.find.counter_label(), "1 / 2");
}

#[test]
fn live_reasoning_tracks_tail_visibility_overrides_and_appearance() {
    let mut state = history(4);
    let mut cache = FindCache::default();
    state.find.set_query("quartz");
    state.reasoning_collapsed_by_default = false;
    let tail = &mut state.messages[7];
    tail.content.clear();
    tail.reasoning_summary = Some("live quartz".into());
    check(&mut cache, &mut state);
    assert!(state.find.matches.is_empty());
    state.busy = true;
    assert_eq!(check(&mut cache, &mut state), 2);
    assert_eq!(state.find.active_message_index(), Some(7));
    state
        .messages
        .edit_from(8)
        .push(row(8, MessageRole::User, "next"));
    check(&mut cache, &mut state);
    assert!(state.find.matches.is_empty());
    state.messages.edit_from(8).truncate(8);
    check(&mut cache, &mut state);
    assert_eq!(state.find.active_message_index(), Some(7));
    state.reasoning_collapsed_by_default = true;
    check(&mut cache, &mut state);
    assert!(state.find.matches.is_empty());
    for visible in [true, false] {
        state.reasoning_overrides.insert("row-7".into(), visible);
        check(&mut cache, &mut state);
        assert_eq!(state.find.matches.len(), usize::from(visible));
    }
    state.reasoning_collapsed_by_default = false;
    state.reasoning_overrides.clear();
    check(&mut cache, &mut state);
    state.messages.edit_from(7)[7]
        .content
        .push_str("now answering");
    check(&mut cache, &mut state);
    assert!(state.find.matches.is_empty());
}

#[test]
fn settling_the_reply_refolds_earlier_calls_and_diff_visibility_changes_without_edits() {
    let mut state = history(3);
    let mut cache = FindCache::default();
    state.find.set_query("quartz");
    state.messages[5].tool_calls.push(ToolCallItem {
        name: "edit_file".into(),
        title: "Edit".into(),
        inline_diff: Some("+ quartz".into()),
        status: ToolCallStatus::Done,
        ..Default::default()
    });
    let mut reply = row(6, MessageRole::Assistant, "ok");
    reply.streaming = true;
    state.messages.push(reply);
    let original = tool_drawer_prefs();
    set_tool_drawer_prefs(ToolDrawerPrefs::default());
    check(&mut cache, &mut state);
    assert_eq!(state.find.active_message_index(), Some(5));
    state.messages.edit_from(6)[6].streaming = false;
    assert_eq!(check(&mut cache, &mut state), 3);
    assert!(state.find.matches.is_empty());
    state.messages.edit_from(5)[5].work_open = true;
    check(&mut cache, &mut state);
    assert_eq!(state.find.active_message_index(), Some(5));
    for hidden in [true, false] {
        set_tool_drawer_prefs(ToolDrawerPrefs {
            hide_code_diffs: hidden,
            technical: false,
        });
        assert_eq!(check(&mut cache, &mut state), 7);
        assert_eq!(state.find.matches.is_empty(), hidden);
    }
    set_tool_drawer_prefs(original);
}

#[test]
fn a_full_prefix_skips_tail_work_but_deleting_hits_backfills_the_cap() {
    let mut state = history(4);
    let mut cache = FindCache::default();
    state.find.set_query("xx");
    state.messages[1].content = "xx ".repeat(MAX_FIND_MATCHES);
    assert_eq!(check(&mut cache, &mut state), 2);
    state.find.prev_match();
    assert_eq!(state.find.active_index, MAX_FIND_MATCHES - 1);
    state.messages.edit_from(7)[7].content = "xx xx xx".into();
    assert_eq!(check(&mut cache, &mut state), 0);
    state.messages.edit_from(1)[1]
        .content
        .truncate((MAX_FIND_MATCHES - 2) * 3);
    assert_eq!(check(&mut cache, &mut state), 8);
    assert_eq!(state.find.matches.len(), MAX_FIND_MATCHES);
    assert_eq!(state.find.active_message_index(), Some(7));
    assert_eq!(state.find.active_match().unwrap().byte_start, 3);
    state.messages.edit_from(1)[1].content.clear();
    check(&mut cache, &mut state);
    assert_eq!(state.find.counter_label(), "2 / 3");
}
