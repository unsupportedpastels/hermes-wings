//! Copy a range while its middle has no mounted blocks.
use super::*;
use crate::model::{ToolCallItem, TranscriptAction, TranscriptState};
use crate::selection::TranscriptSelection;
use crate::selection_overlay::extract_mounted_text;

fn chat() -> TranscriptState {
    let mut rows: Vec<_> = ["before α", "**私**", "", "**β**", "γ after"]
        .into_iter()
        .enumerate()
        .map(|(i, content)| TranscriptMessage {
            id: i.to_string(),
            role: if i == 0 || i == 4 {
                MessageRole::User
            } else {
                MessageRole::Assistant
            },
            content: content.into(),
            ..Default::default()
        })
        .collect();
    rows[2].tool_calls.push(ToolCallItem {
        id: "step".into(),
        name: "terminal".into(),
        ..Default::default()
    });
    TranscriptState {
        messages: rows.into(),
        ..Default::default()
    }
}

fn pin(sel: &TranscriptSelection, first: usize) {
    let mut inner = sel.0.borrow_mut();
    for (msg_idx, text, byte) in [
        (
            first,
            if first == 0 { "before α" } else { "私" },
            if first == 0 { 7 } else { 0 },
        ),
        (4, "γ after", 2),
    ] {
        let id = SelectionBlockId {
            msg_idx,
            block_seq: 0,
        };
        let msg_id: Arc<str> = msg_idx.to_string().into();
        inner.pinned_blocks.push(CachedBlock {
            id,
            msg_idx,
            msg_id: msg_id.clone(),
            kind: BlockKind::Flow,
            text: text.into(),
        });
        let pt = Some(SelectionPoint { id, msg_id, byte });
        if msg_idx == first {
            inner.head = pt;
        } else {
            inner.anchor = pt;
        }
    }
}

#[test]
fn folded_range_fallback_keeps_both_partial_ends_and_visible_markdown() {
    let mut tr = chat();
    pin(&tr.selection, 0);
    for want in ["α\n\nβ\n\nγ", "α\n\n私\n\nβ\n\nγ", "α\n\nβ\n\nγ"] {
        assert_eq!(tr.selection.selected_text(&tr.messages), want);
        assert!(tr.apply_action(&TranscriptAction::ToggleWork("1".into())));
    }
}

#[test]
fn folded_range_drag_and_finished_cache_follow_the_note() {
    let mut tr = chat();
    pin(&tr.selection, 0);
    let sel = tr.selection.clone();
    sel.0.borrow_mut().dragging = true;
    sel.sync_window(&tr.messages, 4..5, 0..0);
    {
        let mut inner = sel.0.borrow_mut();
        inner.dragging = false;
        inner.update_cached_text();
    }
    for want in ["α\n\nβ\n\nγ", "α\n\n私\n\nβ\n\nγ", "α\n\nβ\n\nγ"] {
        assert_eq!(extract_mounted_text(&sel.0.borrow()), want);
        assert_eq!(sel.selected_text(&tr.messages), want);
        assert!(tr.apply_action(&TranscriptAction::ToggleWork("1".into())));
        sel.sync_window(&tr.messages, 0..0, 0..0);
    }
}

#[test]
fn folded_range_pinned_endpoint_does_not_survive_a_live_turn() {
    let mut tr = chat();
    tr.messages[3].turn_live = true;
    pin(&tr.selection, 1);
    tr.selection.sync_window(&tr.messages, 0..0, 0..0);
    assert_eq!(tr.selection.selected_text(&tr.messages), "私\n\nβ\n\nγ");
    tr.messages[3].turn_live = false;
    assert_eq!(tr.selection.selected_text(&tr.messages), "β\n\nγ");
    tr.selection.sync_window(&tr.messages, 0..0, 0..0);
    assert_eq!(extract_mounted_text(&tr.selection.0.borrow()), "β\n\nγ");
}

#[test]
fn copy_single_note_checks_the_call_and_live_answer_outside_the_range() {
    let mut tr = chat();
    pin(&tr.selection, 1);
    {
        let mut inner = tr.selection.0.borrow_mut();
        let mut end = inner.head.clone().unwrap();
        end.byte = "私".len();
        inner.anchor = Some(end);
    }
    assert_eq!(tr.selection.selected_text(&tr.messages), "");
    tr.messages[3].turn_live = true;
    tr.selection.sync_window(&tr.messages, 0..0, 0..0);
    assert_eq!(tr.selection.selected_text(&tr.messages), "私");
    let menu = crate::selection_overlay::resolve_context_menu_at(
        &tr.selection.0.borrow(),
        Default::default(),
        None,
    )
    .unwrap();
    assert_eq!(menu.selection_text, "私");
    tr.selection.0.borrow_mut().context_menu = Some(menu);
    tr.messages[3].turn_live = false;
    assert_eq!(tr.selection.selected_text(&tr.messages), "");
    tr.selection.sync_window(&tr.messages, 0..0, 0..0);
    assert!(!tr.selection.has_context_menu());
}

#[test]
fn large_select_all_does_not_rejoin_the_text_on_unchanged_frames() {
    let mut tr = chat();
    let rows: Vec<_> = (0..1_000)
        .flat_map(|_| tr.messages.iter().cloned())
        .collect();
    tr.messages = rows.into();
    let sel = &tr.selection;
    sel.sync_window(&tr.messages, 0..5, 0..0);
    assert!(sel.select_all(&tr.messages));
    let snapshot = sel.0.borrow().cached_text.as_ptr();
    let before = wings_ui::work::so_far();
    for i in 0..32 {
        sel.sync_window(&tr.messages, i..i + 5, 0..0);
        assert_eq!(sel.0.borrow().cached_text.as_ptr(), snapshot);
    }
    assert_eq!(before, wings_ui::work::so_far());
    let copied = sel.selected_text(&tr.messages);
    assert_eq!(copied.matches('β').count(), 1_000);
    assert!(!copied.contains('私'));
}

fn selection_menu(sel: &TranscriptSelection) -> crate::TranscriptContextMenu {
    crate::selection_overlay::resolve_context_menu_at(&sel.0.borrow(), Default::default(), None)
        .unwrap()
}

#[test]
fn select_all_stream_reuses_prefix_and_updates_open_menu() {
    let mut tr = chat();
    tr.messages.truncate(4);
    tr.messages[3].streaming = true;
    let sel = &tr.selection;
    sel.sync_window(&tr.messages, 3..4, 0..0);
    assert!(sel.select_all(&tr.messages));
    sel.sync_window(&tr.messages, 3..4, 0..0);
    let mut menu = selection_menu(sel);
    menu.selection_text.reserve(64);
    let menu_buffer = menu.selection_text.as_ptr();
    sel.0.borrow_mut().context_menu = Some(menu);
    sel.0.borrow_mut().cached_text.reserve(64);
    let buffer = sel.0.borrow().cached_text.as_ptr();
    for tail in ["β two", " ", "🦋"] {
        tr.messages.edit_from(3)[3].content = tail.into();
        let current = sel.selected_text(&tr.messages);
        assert!(current.contains("**私**"));
        let before = wings_ui::work::so_far();
        sel.sync_window(&tr.messages, 3..4, 0..0);
        let inner = sel.0.borrow();
        let menu = inner.context_menu.as_ref().unwrap();
        assert_eq!(inner.cached_text, current);
        assert_eq!(menu.selection_text, current);
        assert_eq!(
            inner.cached_text.as_ptr(),
            buffer,
            "replaced the whole selection"
        );
        assert_eq!(menu.selection_text.as_ptr(), menu_buffer);
        assert_eq!(before, wings_ui::work::so_far());
    }
    tr.messages.edit_from(3)[3].streaming = false;
    sel.sync_window(&tr.messages, 3..4, 0..0);
    assert_eq!(
        sel.debug_context_menu().unwrap().selection_text,
        "before α\n\n🦋"
    );
    tr.messages.edit_from(3)[3].turn_live = true;
    sel.sync_window(&tr.messages, 3..4, 0..0);
    assert_eq!(sel.selected_text(&[]), "before α\n\n**私**\n\n🦋");
    tr.messages.edit_from(0)[0].content = "same IDs".into();
    sel.sync_window(&tr.messages, 3..4, 0..0);
    assert_eq!(
        sel.debug_context_menu().unwrap().selection_text,
        "same IDs\n\n**私**\n\n🦋"
    );
}
#[test]
fn select_all_resets_tail_after_replacement_and_empty_selection() {
    let mut tr = chat();
    tr.messages.truncate(4);
    tr.messages[3].turn_live = true;
    let sel = &tr.selection;
    assert!(sel.select_all(&tr.messages));
    sel.sync_window(&tr.messages, 3..4, 0..0);
    let mut menu = selection_menu(sel);
    // Copy can disappear while a link keeps this menu open.
    menu.link_url = Some("https://example.test/".into());
    sel.0.borrow_mut().context_menu = Some(menu);
    let original = tr.messages.clone();
    for msg in &mut tr.messages {
        msg.content.clear();
    }
    sel.sync_window(&tr.messages, 3..4, 0..0);
    assert!(sel.debug_context_menu().unwrap().selection_text.is_empty());
    tr.messages = original;
    sel.sync_window(&tr.messages, 3..4, 0..0);
    assert_eq!(
        sel.debug_context_menu().unwrap().selection_text,
        sel.selected_text(&tr.messages)
    );
    let mut next = tr.messages[3].clone();
    next.id = "next".into();
    next.content = "new tail".into();
    tr.messages.edit_from(3).push(next);
    sel.sync_window(&tr.messages, 4..5, 0..0);
    assert_eq!(sel.selected_text(&[]), sel.selected_text(&tr.messages));
}

#[test]
fn unmounted_range_includes_open_work_only_once_and_obeys_both_folds() {
    let mut tr = chat();
    pin(&tr.selection, 0);
    let call = &mut tr.messages[2].tool_calls[0];
    call.expanded = true;
    call.command = Some(" list ".into());
    call.stdout = Some("\x1b[31mred\x1b[0m\n\nblue".into());
    call.summary_lines = vec!["red".into(), String::new(), "blue".into()];
    assert_eq!(tr.selection.selected_text(&tr.messages), "α\n\nβ\n\nγ");
    assert!(tr.apply_action(&TranscriptAction::ToggleWork("1".into())));
    assert_eq!(
        tr.selection.selected_text(&tr.messages),
        "α\n\n私\n\nlist\nred\n\nblue\n\nβ\n\nγ"
    );
    tr.messages[2].tool_calls[0].expanded = false;
    assert_eq!(
        tr.selection.selected_text(&tr.messages),
        "α\n\n私\n\nβ\n\nγ"
    );
}
