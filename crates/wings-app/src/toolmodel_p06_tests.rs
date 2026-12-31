use gpui::{
    Modifiers, MouseButton, ScrollDelta, ScrollEvent, ScrollSource, TouchPhase, VisualTestContext,
    WindowHandle, point,
};
use wings_transcript::find::marks::{debug_painted_marks, debug_sub_scroller_offsets};
use wings_transcript::model::{
    MessageRole, ToolCallItem, ToolCallStatus, ToolSearchHit, TranscriptMessage,
};
use wings_ui::scale::{design, px};
use wings_ui::work::{Work, so_far};

use crate::workspace::WingsWorkspace;

use super::{draw, msg, open_ws, send};

fn delta(before: Work, after: Work) -> Work {
    Work {
        rows_built: after.rows_built - before.rows_built,
        rows_projected: after.rows_projected - before.rows_projected,
        reply_targets_copied: after.reply_targets_copied - before.reply_targets_copied,
        parses: after.parses - before.parses,
        parsed_bytes: after.parsed_bytes - before.parsed_bytes,
        blocks_built: after.blocks_built - before.blocks_built,
        rows_planned: after.rows_planned - before.rows_planned,
        sidebar_builds: after.sidebar_builds - before.sidebar_builds,
        chat_builds: after.chat_builds - before.chat_builds,
        status_bar_builds: after.status_bar_builds - before.status_bar_builds,
        window_builds: after.window_builds - before.window_builds,
        bars_built: after.bars_built - before.bars_built,
        lines_shaped: after.lines_shaped - before.lines_shaped,
        transcript_lines_shaped: after.transcript_lines_shaped - before.transcript_lines_shaped,
        reaction_rows_hashed: after.reaction_rows_hashed - before.reaction_rows_hashed,
        reaction_candidates: after.reaction_candidates - before.reaction_candidates,
        reaction_setters: after.reaction_setters - before.reaction_setters,
    }
}

fn pump(vcx: &mut VisualTestContext) {
    vcx.run_until_parked();
    vcx.update(|w, app| {
        w.draw(app).clear(app);
    });
}

fn pump_n(vcx: &mut VisualTestContext, n: usize) {
    for _ in 0..n {
        pump(vcx);
    }
}

fn make_20k_output() -> String {
    let mut s = String::with_capacity(20_000);
    for i in 0..500 {
        let line = format!("line-{i:04}: payload-alpha-beta-gamma-012\n");
        debug_assert_eq!(line.len(), 40);
        s.push_str(&line);
    }
    debug_assert_eq!(s.len(), 20_000);
    s
}

fn make_4591_chat(open_far_drawer: bool) -> Vec<TranscriptMessage> {
    let mut out = Vec::with_capacity(4_591);
    for i in 0..4_591 {
        let m = match i % 5 {
            0 => msg(
                &format!("m{i}"),
                MessageRole::User,
                &format!("Prompt {i}: check **alpha** and `beta`"),
            ),
            1 => msg(
                &format!("m{i}"),
                MessageRole::Assistant,
                &format!("Reply {i} with **bold** text and a [link](https://example.test/{i})."),
            ),
            2 => msg(
                &format!("m{i}"),
                MessageRole::Assistant,
                &format!("```rust\nfn row_{i}() -> usize {{ let alpha = {i}; alpha + 1 }}\n```"),
            ),
            3 => msg(
                &format!("m{i}"),
                MessageRole::Assistant,
                &format!("| ColA | ColB |\n|---|---|\n| r{i} | val{i} |"),
            ),
            _ => {
                let mut m = msg(
                    &format!("m{i}"),
                    MessageRole::Assistant,
                    &format!("Done step {i}."),
                );
                m.tool_calls.push(ToolCallItem {
                    id: format!("t{i}"),
                    name: "terminal".into(),
                    title: format!("Run step {i}"),
                    expanded: open_far_drawer && i == 4,
                    stdout: Some(if i == 4 {
                        make_20k_output()
                    } else {
                        format!("closed-tool-output-{i}")
                    }),
                    ..ToolCallItem::default()
                });
                m
            }
        };
        out.push(m);
    }
    if let Some(last) = out.last_mut() {
        last.content = "Tail reply with **alpha** and `quartz` and quartz twice.".into();
    }
    out
}

fn drag_across(
    vcx: &mut VisualTestContext,
    from: gpui::Point<gpui::Pixels>,
    to: gpui::Point<gpui::Pixels>,
) {
    vcx.simulate_mouse_move(from, None, Modifiers::none());
    vcx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
    vcx.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::none());
    vcx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
    vcx.run_until_parked();
}

fn block_center_span(
    win: WindowHandle<WingsWorkspace>,
    vcx: &VisualTestContext,
    needle: &str,
) -> Option<(gpui::Point<gpui::Pixels>, gpui::Point<gpui::Pixels>)> {
    win.read_with(vcx, |ws, _| {
        ws.workspace
            .transcript
            .selection
            .debug_block_bounds()
            .into_iter()
            .find(|(_, text, _)| text.contains(needle))
            .map(|(_, _, b)| {
                let y = b.origin.y + px(4.0);
                let x0 = b.origin.x + px(2.0);
                let x1 = b.origin.x + b.size.width.min(px(260.0)) - px(2.0);
                (point(x0, y), point(x1, y))
            })
    })
    .unwrap()
}

#[gpui::test]
fn toolmodel_p06_counts_4591_and_20k(cx: &mut gpui::TestAppContext) {
    // (a) 4,591-row chat scrolled to tail: all tool drawers closed vs far-away drawer #4 open.
    let (w_closed, mut v_closed) = open_ws(cx, make_4591_chat(false));
    w_closed
        .update(&mut v_closed, |ws, _, cx| {
            let max_y = ws.transcript_scroll.max_offset().y;
            ws.transcript_scroll.set_offset(point(px(0.0), -max_y));
            cx.notify();
        })
        .unwrap();
    draw(&mut v_closed);
    pump_n(&mut v_closed, 2);
    let wk0 = so_far();
    w_closed
        .update(&mut v_closed, |_, _, cx| cx.notify())
        .unwrap();
    pump(&mut v_closed);
    let d_closed = delta(wk0, so_far());
    let s_closed = w_closed
        .read_with(&v_closed, |ws, _| {
            ws.workspace.transcript.selection.debug_selection_stats()
        })
        .unwrap();

    let (w_far, mut v_far) = open_ws(cx, make_4591_chat(true));
    w_far
        .update(&mut v_far, |ws, _, cx| {
            let max_y = ws.transcript_scroll.max_offset().y;
            ws.transcript_scroll.set_offset(point(px(0.0), -max_y));
            cx.notify();
        })
        .unwrap();
    draw(&mut v_far);
    pump_n(&mut v_far, 2);
    let wk1 = so_far();
    w_far.update(&mut v_far, |_, _, cx| cx.notify()).unwrap();
    pump(&mut v_far);
    let d_far = delta(wk1, so_far());
    let s_far = w_far
        .read_with(&v_far, |ws, _| {
            ws.workspace.transcript.selection.debug_selection_stats()
        })
        .unwrap();

    // (b) Single 20,000-char tool output: empty closed baseline vs 20k closed vs 20k open.
    let mut m_empty = msg("m0", MessageRole::Assistant, "");
    m_empty.tool_calls.push(ToolCallItem {
        id: "t0".into(),
        name: "terminal".into(),
        title: "Dump".into(),
        status: ToolCallStatus::Running,
        expanded: false,
        ..ToolCallItem::default()
    });
    let (w_emp, mut v_emp) = open_ws(cx, vec![m_empty]);
    pump_n(&mut v_emp, 2);
    let wk_e = so_far();
    w_emp.update(&mut v_emp, |_, _, cx| cx.notify()).unwrap();
    pump(&mut v_emp);
    let d_emp = delta(wk_e, so_far());

    let mut m_closed = msg("m0", MessageRole::Assistant, "");
    m_closed.tool_calls.push(ToolCallItem {
        id: "t20k".into(),
        name: "terminal".into(),
        title: "Dump".into(),
        status: ToolCallStatus::Running,
        expanded: false,
        stdout: Some(make_20k_output()),
        ..ToolCallItem::default()
    });
    let (w_20c, mut v_20c) = open_ws(cx, vec![m_closed]);
    pump_n(&mut v_20c, 2);
    let wk2 = so_far();
    w_20c.update(&mut v_20c, |_, _, cx| cx.notify()).unwrap();
    pump(&mut v_20c);
    let d_20c = delta(wk2, so_far());
    let s_20c = w_20c
        .read_with(&v_20c, |ws, _| {
            ws.workspace.transcript.selection.debug_selection_stats()
        })
        .unwrap();

    let mut m_open = msg("m0", MessageRole::Assistant, "");
    m_open.tool_calls.push(ToolCallItem {
        id: "t20k".into(),
        name: "terminal".into(),
        title: "Dump".into(),
        status: ToolCallStatus::Running,
        expanded: true,
        stdout: Some(make_20k_output()),
        ..ToolCallItem::default()
    });
    let (w_20o, mut v_20o) = open_ws(cx, vec![m_open]);
    pump_n(&mut v_20o, 2);
    let wk3 = so_far();
    w_20o.update(&mut v_20o, |_, _, cx| cx.notify()).unwrap();
    pump(&mut v_20o);
    let d_20o = delta(wk3, so_far());
    let s_20o = w_20o
        .read_with(&v_20o, |ws, _| {
            ws.workspace.transcript.selection.debug_selection_stats()
        })
        .unwrap();

    eprintln!(
        "P06_COUNTS 4591_closed: shaped={} rows_built={} stats={s_closed:?}",
        d_closed.transcript_lines_shaped, d_closed.rows_built
    );
    eprintln!(
        "P06_COUNTS 4591_far_open: shaped={} rows_built={} stats={s_far:?}",
        d_far.transcript_lines_shaped, d_far.rows_built
    );
    eprintln!(
        "P06_COUNTS 20k_closed: shaped={} stats={s_20c:?}",
        d_20c.transcript_lines_shaped
    );
    eprintln!(
        "P06_COUNTS 20k_open: shaped={} stats={s_20o:?}",
        d_20o.transcript_lines_shaped
    );

    assert_eq!(
        d_closed.transcript_lines_shaped, d_far.transcript_lines_shaped,
        "out-of-view expanded tool drawer must not add shaping"
    );
    assert_eq!(
        s_closed, s_far,
        "out-of-view expanded tool drawer must not add selection stats"
    );
    assert_eq!(
        d_20c.transcript_lines_shaped, d_emp.transcript_lines_shaped,
        "closed 20k drawer must not add shaping over empty closed drawer"
    );
    assert_eq!(
        s_20c,
        (0, 0, 0, 0, 0),
        "closed 20k drawer must retain zero selection memory"
    );
    let saved_before = format!(
        "{:?}",
        w_closed
            .read_with(&v_closed, |ws, _| {
                ws.transcript_follow
                    .window_metrics
                    .active()
                    .and_then(|m| m.capture_saved_heights(1.0, 0))
            })
            .unwrap()
            .expect("4591-row chat keeps saved heights")
    );
    w_closed
        .update(&mut v_closed, |_, _, cx| cx.notify())
        .unwrap();
    pump(&mut v_closed);
    let saved_after = format!(
        "{:?}",
        w_closed
            .read_with(&v_closed, |ws, _| {
                ws.transcript_follow
                    .window_metrics
                    .active()
                    .and_then(|m| m.capture_saved_heights(1.0, 0))
            })
            .unwrap()
            .expect("4591-row chat keeps saved heights after redraw")
    );
    assert_eq!(saved_before, saved_after);
    assert!(
        w_far
            .read_with(&v_far, |ws, _| {
                ws.transcript_follow
                    .window_metrics
                    .active()
                    .and_then(|m| m.capture_saved_heights(1.0, 0))
            })
            .unwrap()
            .is_some()
    );
}

#[gpui::test]
fn toolmodel_p06_select_copy_scroll_and_diff_300_lines(cx: &mut gpui::TestAppContext) {
    let mut m = msg("m0", MessageRole::Assistant, "Intro prose.");
    m.tool_calls.push(ToolCallItem {
        id: "t1".into(),
        name: "terminal".into(),
        title: "Run all".into(),
        status: ToolCallStatus::Running,
        expanded: true,
        command: Some("echo CMD_NEEDLE_42".into()),
        stdout: Some(format!("STDOUT_NEEDLE_99\n{}", make_20k_output())),
        stderr: Some("STDERR_NEEDLE_77".into()),
        search_hits: vec![ToolSearchHit {
            title: "HIT_TITLE_11".into(),
            url: "https://example.test/hit-11".into(),
            snippet: "HIT_SNIPPET_22".into(),
        }],
        ..ToolCallItem::default()
    });
    let mut diff_text = String::from("@@ -1,300 +1,300 @@\n");
    for i in 1..=300 {
        diff_text.push_str(&format!("+let line_{i:03} = {i};\n"));
    }
    m.tool_calls.push(ToolCallItem {
        id: "t2".into(),
        name: "patch".into(),
        title: "Edited big.rs".into(),
        status: ToolCallStatus::Running,
        expanded: true,
        args_json: Some(r#"{"path":"big.rs"}"#.into()),
        inline_diff: Some(diff_text),
        ..ToolCallItem::default()
    });
    let m_after = msg("m1", MessageRole::Assistant, "AFTER_PROSE_TOKEN");
    let (win, mut vcx) = open_ws(cx, vec![m, m_after]);
    pump_n(&mut vcx, 3);

    // 1. Command is selectable and excludes the `$ ` prefix (Desktop fallback.tsx:1062).
    let (c0, c1) =
        block_center_span(win, &vcx, "CMD_NEEDLE_42").expect("command block must be registered");
    drag_across(&mut vcx, c0, c1);
    let sel_cmd = win
        .read_with(&vcx, |ws, _| {
            ws.workspace
                .transcript
                .selection
                .selected_text(&ws.workspace.transcript.messages)
        })
        .unwrap();
    assert!(
        sel_cmd.contains("CMD_NEEDLE_42") && !sel_cmd.contains('$'),
        "expected command without '$ ', got {sel_cmd:?}"
    );
    // Copy via secondary-c writes to clipboard.
    send(win, &mut vcx, "secondary-c");
    vcx.run_until_parked();
    let clip = vcx.read(|app| app.read_from_clipboard().and_then(|c| c.text()));
    assert_eq!(clip.as_deref(), Some(sel_cmd.as_str()));

    // 2. stdout is registered, selectable, and bounded in retained VisualSpans (clipped to 80px box).
    let (o0, o1) =
        block_center_span(win, &vcx, "STDOUT_NEEDLE_99").expect("stdout block must be registered");
    let (blocks, _extra, spans, _tb, _sb) = win
        .read_with(&vcx, |ws, _| {
            ws.workspace.transcript.selection.debug_selection_stats()
        })
        .unwrap();
    assert!(blocks > 0);
    assert!(
        spans < 100,
        "20k-char stdout inside 80px scroll box must clip retained spans, got {spans}"
    );

    // Open Find briefly so the inner stdout scroll handle is tracked, verify drag does not scroll
    // while wheel scrolling does.
    send(win, &mut vcx, "secondary-f");
    pump(&mut vcx);
    win.update(&mut vcx, |ws, _, cx| {
        ws.find
            .input
            .update(cx, |inp, cx| inp.set_text("STDOUT_NEEDLE_99", cx));
        super::super::apply_query(ws, "STDOUT_NEEDLE_99".into(), true, cx);
    })
    .unwrap();
    pump_n(&mut vcx, 2);
    let marks = win
        .read_with(&vcx, |ws, _| {
            debug_painted_marks(&ws.workspace.transcript.selection)
        })
        .unwrap();
    assert_eq!(
        marks.len(),
        1,
        "find must paint exactly 1 mark (no duplicate extra_block), got {marks:?}"
    );
    let off_before = win
        .read_with(&vcx, |ws, _| {
            debug_sub_scroller_offsets(&ws.workspace.transcript.selection)
        })
        .unwrap();
    let out_y_before = off_before.first().map(|p| design(p.y)).unwrap_or(0.0);
    drag_across(&mut vcx, o0, o1);
    let off_after_drag = win
        .read_with(&vcx, |ws, _| {
            debug_sub_scroller_offsets(&ws.workspace.transcript.selection)
        })
        .unwrap();
    assert_eq!(
        off_before, off_after_drag,
        "dragging across stdout must not scroll the output box"
    );
    vcx.simulate_event(ScrollEvent {
        position: o0,
        delta: ScrollDelta::Pixels(point(px(0.0), px(-48.0))),
        modifiers: Modifiers::none(),
        touch_phase: TouchPhase::Moved,
        source: ScrollSource::Pointer,
    });
    pump(&mut vcx);
    let off_after_wheel = win
        .read_with(&vcx, |ws, _| {
            debug_sub_scroller_offsets(&ws.workspace.transcript.selection)
        })
        .unwrap();
    assert!(
        off_after_wheel.iter().any(|p| design(p.y) < out_y_before),
        "wheel scrolling inside stdout must move its scroll offset: before={off_before:?} after={off_after_wheel:?}"
    );
    send(win, &mut vcx, "escape");
    pump(&mut vcx);

    // 3. stderr and search hits are registered.
    assert!(block_center_span(win, &vcx, "STDERR_NEEDLE_77").is_some());
    assert!(block_center_span(win, &vcx, "HIT_TITLE_11").is_some());
    assert!(block_center_span(win, &vcx, "HIT_SNIPPET_22").is_some());

    // 4. Inline diff keeps all 300 lines (no 240-line cutoff, no inert ellipsis).
    let has_line_300 = win
        .read_with(&vcx, |ws, _| {
            ws.workspace
                .transcript
                .selection
                .debug_block_bounds()
                .iter()
                .any(|(_, t, _)| t.contains("line_300"))
        })
        .unwrap();
    assert!(has_line_300, "inline diff must render past 240 lines");
    let (d0, d1) =
        block_center_span(win, &vcx, "line_001").expect("diff line 1 must be selectable");
    drag_across(&mut vcx, d0, d1);
    let sel_diff = win
        .read_with(&vcx, |ws, _| {
            ws.workspace
                .transcript
                .selection
                .selected_text(&ws.workspace.transcript.messages)
        })
        .unwrap();
    assert!(sel_diff.contains("line_001"), "got {sel_diff:?}");

    // 5. Remembered row height and scroll extent stay unchanged across selection; Cmd+A excludes tool output.
    let saved_before = win
        .read_with(&vcx, |ws, _| {
            ws.transcript_follow
                .window_metrics
                .active()
                .and_then(|m| m.capture_saved_heights(1.0, 0))
        })
        .unwrap();
    let max_y_before = win
        .read_with(&vcx, |ws, _| design(ws.transcript_scroll.max_offset().y))
        .unwrap();
    send(win, &mut vcx, "secondary-a");
    vcx.run_until_parked();
    let (saved_after, max_y_after) = win
        .read_with(&vcx, |ws, _| {
            (
                ws.transcript_follow
                    .window_metrics
                    .active()
                    .and_then(|m| m.capture_saved_heights(1.0, 0)),
                design(ws.transcript_scroll.max_offset().y),
            )
        })
        .unwrap();
    assert_eq!(format!("{saved_before:?}"), format!("{saved_after:?}"));
    assert_eq!(max_y_before, max_y_after);
    let all = win
        .read_with(&vcx, |ws, _| {
            ws.workspace
                .transcript
                .selection
                .selected_text(&ws.workspace.transcript.messages)
        })
        .unwrap();
    assert!(all.contains("Intro prose.") && all.contains("AFTER_PROSE_TOKEN"));
    assert!(
        !all.contains("STDOUT_NEEDLE_99"),
        "Cmd+A must stay scoped to reply content"
    );

    // 6. Margin drag below the scrolled 20k tool card hits AFTER_PROSE_TOKEN, not clipped overflow.
    if let Some((a0, a1)) = block_center_span(win, &vcx, "AFTER_PROSE_TOKEN") {
        let margin_start = point(px(design(a0.x) - 18.0), a0.y);
        drag_across(&mut vcx, margin_start, a1);
        let sel_after = win
            .read_with(&vcx, |ws, _| {
                ws.workspace
                    .transcript
                    .selection
                    .selected_text(&ws.workspace.transcript.messages)
            })
            .unwrap();
        assert!(
            sel_after.contains("AFTER_PROSE_TOKEN"),
            "margin drag beside AFTER_PROSE_TOKEN must not snap to clipped tool overflow, got {sel_after:?}"
        );
    }
}

#[gpui::test]
fn int14_s4_tool_drawer_selection_isolated_from_room_selection(cx: &mut gpui::TestAppContext) {
    use wings_protocol::groups_room::CanonicalRoomEvent;
    use wings_sidebar::group_chat_section::{GroupChatAction, GroupChatRow};
    use wings_transcript::selection::TranscriptSelection;

    let mut m = msg("t1", MessageRole::Assistant, "Intro prose.");
    m.tool_calls = vec![ToolCallItem {
        id: "call-1".into(),
        name: "terminal".into(),
        title: "echo hi".into(),
        expanded: true,
        stdout: Some("TOOL_SECRET_OUTPUT_42".into()),
        status: ToolCallStatus::Running,
        ..ToolCallItem::default()
    }];
    let (win, mut vcx) = open_ws(cx, vec![m]);
    win.update(&mut vcx, |ws, _, cx| {
        ws.connection_mode = crate::workspace::ConnectionMode::Connected;
        ws.workspace.is_online = true;
        crate::workspace_mutations::group_chat_glue::sync_for_render(ws, cx);
    })
    .unwrap();
    pump_n(&mut vcx, 3);

    // Select text inside the 1:1 transcript's expanded tool drawer.
    let (p0, p1) =
        block_center_span(win, &vcx, "TOOL_SECRET_OUTPUT_42").expect("expanded tool output block");
    drag_across(&mut vcx, p0, p1);
    let dm_sel_before = win
        .read_with(&vcx, |ws, _| {
            ws.workspace
                .transcript
                .selection
                .selected_text(&ws.workspace.transcript.messages)
        })
        .unwrap();
    assert!(
        dm_sel_before.contains("TOOL_SECRET_OUTPUT_42"),
        "expected tool output selected, got {dm_sel_before:?}"
    );

    // Open a group room with its own message and select all in the room.
    let room_ev: CanonicalRoomEvent = serde_json::from_value(serde_json::json!({
        "seq": 1,
        "event_id": "re1",
        "room_id": "r-s4",
        "kind": "message.member",
        "actor": { "kind": "member", "member_id": "ada" },
        "payload": { "text": "ROOM_ONLY_LINE_99" }
    }))
    .unwrap();
    win.update(&mut vcx, |ws, w, cx| {
        let key = "canonical:local:default:r-s4".to_owned();
        let mut row = GroupChatRow::default();
        (row.key, row.room_id, row.name) = (key.clone(), "r-s4".into(), "Room".into());
        (row.member_count, row.is_canonical) = (2, true);
        ws.group_chats.sidebar.rooms.push(row);
        crate::workspace_mutations::group_chat_glue::handle_group_action(
            ws,
            GroupChatAction::OpenRoom(key),
            w,
            cx,
        );
        let active = ws.group_chats.active_room.as_mut().unwrap();
        active.selection = TranscriptSelection::default();
        active.events = vec![room_ev];
        w.focus(&ws.focus, cx);
        cx.notify();
    })
    .unwrap();
    draw(&mut vcx);
    assert!(
        win.read_with(&vcx, |ws, _| {
            ws.group_chats.active_room.is_some()
                && !ws.workspace.transcript.selection.has_selection()
        })
        .unwrap(),
        "opening a room keeps the room open and detaches the hidden 1:1 tool-drawer range selection"
    );

    // Even with a 1:1 select_all active behind the room, room Cmd/Ctrl+A+C copies only room text
    // (never tool output or 1:1 prose) and Escape clears only the room selection.
    win.update(&mut vcx, |ws, _, _| {
        assert!(
            ws.workspace
                .transcript
                .selection
                .select_all(&ws.workspace.transcript.messages)
        );
    })
    .unwrap();
    let mod_a = if cfg!(target_os = "macos") {
        "cmd-a"
    } else {
        "ctrl-a"
    };
    let mod_c = if cfg!(target_os = "macos") {
        "cmd-c"
    } else {
        "ctrl-c"
    };
    send(win, &mut vcx, mod_a);
    send(win, &mut vcx, mod_c);
    let copied = vcx.read(|cx| cx.read_from_clipboard().and_then(|c| c.text()));
    assert!(
        copied
            .as_deref()
            .is_some_and(|s| s.contains("ROOM_ONLY_LINE_99")),
        "room copy must include room text, got {copied:?}"
    );
    assert!(
        copied
            .as_deref()
            .is_none_or(|s| !s.contains("TOOL_SECRET_OUTPUT_42") && !s.contains("Intro prose.")),
        "room copy must never include 1:1 tool drawer or prose text, got {copied:?}"
    );

    send(win, &mut vcx, "escape");
    win.update(&mut vcx, |ws, w, cx| {
        assert!(
            !ws.group_chats
                .active_room
                .as_ref()
                .unwrap()
                .selection
                .has_selection()
        );
        assert!(ws.workspace.transcript.selection.has_selection());
        crate::workspace_mutations::group_chat_glue::close_active_room(ws, cx);
        w.focus(&ws.focus, cx);
        cx.notify();
    })
    .unwrap();
    pump_n(&mut vcx, 2);

    // Returning to the 1:1 chat lets the user drag-select the expanded tool drawer again cleanly.
    let (r0, r1) = block_center_span(win, &vcx, "TOOL_SECRET_OUTPUT_42")
        .expect("tool output after room close");
    drag_across(&mut vcx, r0, r1);
    let dm_after = win
        .read_with(&vcx, |ws, _| {
            ws.workspace
                .transcript
                .selection
                .selected_text(&ws.workspace.transcript.messages)
        })
        .unwrap();
    assert_eq!(dm_after, dm_sel_before);
}

#[gpui::test]
fn drag_across_sparse_table_preserves_empty_columns_and_rows(cx: &mut gpui::TestAppContext) {
    let source = "BEGIN\n\n| cat | dog | bird |\n|---|---|---|\n| A | | B |\n| | C | |\n| | | |\n| Z | Y | X |\n\nEND";
    let (win, mut vcx) = open_ws(cx, vec![msg("table", MessageRole::Assistant, source)]);
    let (start, _) = block_center_span(win, &vcx, "BEGIN").unwrap();
    let (_, end) = block_center_span(win, &vcx, "END").unwrap();
    drag_across(&mut vcx, start, end);
    send(win, &mut vcx, "secondary-c");
    assert_eq!(
        vcx.read_from_clipboard().unwrap().text().unwrap(),
        "BEGIN\ncat\tdog\tbird\nA\t\tB\n\tC\t\n\t\t\nZ\tY\tX\nEND"
    );
}

#[path = "clean_diff_tests.rs"]
mod clean_diff_tests;
