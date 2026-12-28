use wings_transcript::DelegateCardRow;
use wings_transcript::model::{MessageRole, ToolCallItem};

use super::super as glue;
use super::{draw, msg, open_ws, send};

#[gpui::test]
fn find_glue_tracks_effective_reasoning_and_delegate_row_cache_invalidation(
    cx: &mut gpui::TestAppContext,
) {
    let mut reasoning_msg = msg("r0", MessageRole::Assistant, "");
    reasoning_msg.streaming = true;
    reasoning_msg.reasoning_summary = Some("visible reasoning".into());
    let (win, mut vcx) = open_ws(cx, vec![reasoning_msg]);
    win.update(&mut vcx, |ws, _, cx| {
        ws.workspace.transcript.reasoning_collapsed_by_default = false;
        cx.notify();
    })
    .unwrap();
    draw(&mut vcx);

    send(win, &mut vcx, "secondary-f");
    win.update(&mut vcx, |ws, _, cx| {
        ws.find
            .input
            .update(cx, |inp, cx| inp.set_text("visible", cx));
        glue::apply_query(ws, "visible".into(), true, cx);
        assert_eq!(ws.workspace.transcript.find.counter_label(), "1 / 1");
        ws.workspace.transcript.reasoning_collapsed_by_default = true;
        cx.notify();
    })
    .unwrap();
    draw(&mut vcx);
    assert_eq!(
        win.read_with(&vcx, |ws, _| ws.workspace.transcript.find.counter_label())
            .unwrap(),
        "0 / 0"
    );

    // A delegate update and opening the work span are separate invalidations.
    win.update(&mut vcx, |ws, _, cx| {
        let mut tool_msg = msg("a1", MessageRole::Assistant, "");
        tool_msg.tool_calls.push(ToolCallItem {
            id: "t".into(),
            title: "Delegated".into(),
            ..ToolCallItem::default()
        });
        ws.workspace.transcript.messages = vec![
            msg("a0", MessageRole::Assistant, "intermediate"),
            tool_msg,
            msg("a2", MessageRole::Assistant, "answer"),
        ]
        .into();
        let input = ws.find.input.clone();
        input.update(cx, |inp, cx| inp.set_text("delegated", cx));
        glue::apply_query(ws, "delegated".into(), true, cx);
        assert_eq!(ws.workspace.transcript.find.counter_label(), "0 / 0");
    })
    .unwrap();
    draw(&mut vcx);
    win.update(&mut vcx, |ws, _, cx| {
        assert!(!glue::recompute_if_dirty(ws, false));
        ws.workspace.transcript.messages[1].tool_calls[0]
            .delegate_rows
            .push(DelegateCardRow {
                goal: "Audit the sidebar".into(),
                status: wings_transcript::model::DelegateCardStatus::Running,
                ..DelegateCardRow::default()
            });
        assert!(
            glue::recompute_if_dirty(ws, false),
            "delegate row addition must invalidate cache"
        );
        assert_eq!(ws.workspace.transcript.find.counter_label(), "0 / 0");
        ws.workspace.transcript.messages[1].work_open = true;
        ws.workspace.transcript.messages[0].work_open = true;
        assert!(
            glue::recompute_if_dirty(ws, false),
            "disclosure alone must reveal the tool"
        );
        assert_eq!(ws.workspace.transcript.find.active_message_index(), Some(1));
        assert!(!glue::recompute_if_dirty(ws, false));
        cx.notify();
    })
    .unwrap();
    draw(&mut vcx);
    assert_eq!(
        win.read_with(&vcx, |ws, _| ws.workspace.transcript.find.counter_label())
            .unwrap(),
        "1 / 1"
    );
}

#[gpui::test]
fn same_length_replacement_and_owner_changes_do_not_reuse_another_chat(
    cx: &mut gpui::TestAppContext,
) {
    let messages = |body: &str| {
        vec![
            msg("same", MessageRole::User, body),
            msg("tail", MessageRole::Assistant, "hit"),
        ]
    };
    let (win, mut vcx) = open_ws(cx, messages("hit ..."));
    send(win, &mut vcx, "secondary-f");
    win.update(&mut vcx, |ws, _, cx| {
        glue::apply_query(ws, "hit".into(), false, cx);
        assert_eq!(ws.workspace.transcript.find.matches[0].byte_start, 0);
        ws.workspace.transcript.messages = messages("... hit").into();
        cx.notify();
    })
    .unwrap();
    draw(&mut vcx);
    win.update(&mut vcx, |ws, w, cx| {
        assert_eq!(ws.workspace.transcript.find.matches[0].byte_start, 4);
        for change in 0..3 {
            glue::step(ws, true, cx);
            assert_eq!(ws.workspace.transcript.find.counter_label(), "2 / 2");
            match change {
                0 => ws.workspace.active_profile = "other".into(),
                1 => ws.live.connection_generation += 1,
                _ => ws.workspace.active_session_id = Some("another".into()),
            }
            glue::sync_for_render(ws, w, cx);
            assert_eq!(ws.workspace.transcript.find, Default::default());
            assert!(ws.find.pending_scroll.is_none());
            assert!(ws.find.input.read(cx).text().is_empty());
            glue::open_or_refocus(ws, w, cx);
            glue::apply_query(ws, "hit".into(), false, cx);
            assert_eq!(ws.workspace.transcript.find.counter_label(), "1 / 2");
            assert_eq!(
                ws.workspace
                    .transcript
                    .find
                    .active_match()
                    .unwrap()
                    .byte_start,
                4
            );
        }
    })
    .unwrap();
}

#[gpui::test]
fn streaming_offscreen_keeps_the_active_hit_and_scroll_until_the_next_step(
    cx: &mut gpui::TestAppContext,
) {
    let mut rows = Vec::new();
    for i in 0..40 {
        let mut body = "a paragraph of wrapped text ".repeat(15);
        if i == 2 || i == 10 {
            body.push_str("beacon");
        }
        rows.push(msg(
            &format!("m{i}"),
            if i % 2 == 0 {
                MessageRole::User
            } else {
                MessageRole::Assistant
            },
            &body,
        ));
    }
    let (win, mut vcx) = open_ws(cx, rows);
    send(win, &mut vcx, "secondary-f");
    win.update(&mut vcx, |ws, _, cx| {
        glue::apply_query(ws, "beacon".into(), true, cx);
    })
    .unwrap();
    draw(&mut vcx);
    send(win, &mut vcx, "secondary-g");
    draw(&mut vcx);
    let (offset, selected) = win
        .read_with(&vcx, |ws, _| {
            let find = &ws.workspace.transcript.find;
            assert_eq!(find.counter_label(), "2 / 2");
            assert!(!ws.transcript_follow.is_following_bottom());
            assert!(ws.find.pending_scroll.is_none());
            (
                ws.transcript_scroll.offset(),
                find.active_match().unwrap().clone(),
            )
        })
        .unwrap();
    for chunk in [" 🌊 Bea", "CoN", " later beacon"] {
        let oracle = win
            .update(&mut vcx, |ws, _, cx| {
                let tr = &mut ws.workspace.transcript;
                tr.messages.edit_from(39)[39].content.push_str(chunk);
                let mut fresh = tr.clone();
                wings_transcript::find::recompute_transcript(&mut fresh);
                cx.notify();
                fresh.find
            })
            .unwrap();
        draw(&mut vcx);
        win.read_with(&vcx, |ws, _| {
            assert_eq!(ws.workspace.transcript.find, oracle);
            assert_eq!(ws.workspace.transcript.find.active_match(), Some(&selected));
            assert_eq!(ws.transcript_scroll.offset(), offset);
            assert!(ws.find.pending_scroll.is_none());
        })
        .unwrap();
    }
    send(win, &mut vcx, "secondary-g");
    draw(&mut vcx);
    win.read_with(&vcx, |ws, _| {
        assert_eq!(ws.workspace.transcript.find.counter_label(), "3 / 4");
        assert_eq!(
            ws.workspace.transcript.find.active_message_index(),
            Some(39)
        );
        assert!(ws.transcript_scroll.offset().y < offset.y);
    })
    .unwrap();
}
