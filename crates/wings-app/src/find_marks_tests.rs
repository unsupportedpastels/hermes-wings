use gpui::{Hsla, Modifiers, MouseButton, VisualTestContext, WindowHandle, point};
use wings_tokens::generated::colors;
use wings_transcript::find::marks::{
    FindMark, debug_painted_marks, debug_sub_scroller_offsets, has_find_frame, mark_colors,
};
use wings_transcript::model::{MessageRole, ToolCallItem, TranscriptMessage};
use wings_ui::Theme;
use wings_ui::scale::{design, px};
use wings_ui::work::{Work, so_far};

use crate::workspace::WingsWorkspace;

use super::{msg, open_ws, send};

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

fn realistic_long_chat(count: usize) -> Vec<TranscriptMessage> {
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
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
                    stdout: Some(format!("ok {i}")),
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

fn read_marks(win: WindowHandle<WingsWorkspace>, vcx: &VisualTestContext) -> Vec<FindMark> {
    win.read_with(vcx, |ws, _| {
        debug_painted_marks(&ws.workspace.transcript.selection)
    })
    .unwrap()
}

fn set_query(win: WindowHandle<WingsWorkspace>, vcx: &mut VisualTestContext, q: &str) {
    win.update(vcx, |ws, _, cx| {
        ws.find.input.update(cx, |inp, cx| inp.set_text(q, cx));
        super::super::apply_query(ws, q.to_owned(), true, cx);
    })
    .unwrap();
}

fn click_selector(vcx: &mut VisualTestContext, selector: &'static str) {
    let bounds = vcx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("missing selector {selector}"));
    let center = bounds.center();
    vcx.simulate_mouse_move(center, None, Modifiers::none());
    vcx.simulate_mouse_down(center, MouseButton::Left, Modifiers::none());
    vcx.simulate_mouse_up(center, MouseButton::Left, Modifiers::none());
    pump(vcx);
}

fn relative_luminance(c: Hsla) -> f64 {
    let rgba = c.to_rgb();
    let lin = |ch: f32| {
        let v = f64::from(ch);
        if v <= 0.03928 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * lin(rgba.r) + 0.7152 * lin(rgba.g) + 0.0722 * lin(rgba.b)
}

fn contrast_ratio(a: Hsla, b: Hsla) -> f64 {
    let (la, lb) = (relative_luminance(a), relative_luminance(b));
    let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

#[gpui::test]
fn find_marks_4591_rows_keystroke_and_stream_counters(cx: &mut gpui::TestAppContext) {
    let msgs = realistic_long_chat(4_591);
    let (win, mut vcx) = open_ws(cx, msgs);
    win.update(&mut vcx, |ws, _, cx| {
        let max_y = ws.transcript_scroll.max_offset().y;
        ws.transcript_scroll.set_offset(point(px(0.0), -max_y));
        cx.notify();
    })
    .unwrap();
    super::draw(&mut vcx);
    super::draw(&mut vcx);
    pump(&mut vcx);

    // Closed state: zero find tracking or painted marks.
    win.read_with(&vcx, |ws, _| {
        assert!(!has_find_frame(&ws.workspace.transcript.selection));
        assert!(debug_painted_marks(&ws.workspace.transcript.selection).is_empty());
        assert!(debug_sub_scroller_offsets(&ws.workspace.transcript.selection).is_empty());
    })
    .unwrap();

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
    let scroll_before = win
        .read_with(&vcx, |ws, _| design(ws.transcript_scroll.offset().y))
        .unwrap();

    // Open Find bar.
    let w0 = so_far();
    send(win, &mut vcx, "secondary-f");
    pump(&mut vcx);
    let w_open = delta(w0, so_far());

    // Keystroke 1: "qu" (2 matches on visible tail row).
    let w1 = so_far();
    set_query(win, &mut vcx, "qu");
    pump(&mut vcx);
    let w_k1 = delta(w1, so_far());
    let marks_k1 = read_marks(win, &vcx);
    assert_eq!(marks_k1.len(), 2, "positive control: 2 marks for 'qu'");
    let active_w_k1 = design(
        marks_k1
            .iter()
            .find(|m| m.active)
            .unwrap()
            .bounds
            .size
            .width,
    );

    // Keystroke 2: "qua".
    let w2 = so_far();
    set_query(win, &mut vcx, "qua");
    pump(&mut vcx);
    let w_k2 = delta(w2, so_far());

    // Keystroke 3: "quartz" (wider than "qu").
    let w3 = so_far();
    set_query(win, &mut vcx, "quartz");
    pump(&mut vcx);
    let w_k3 = delta(w3, so_far());
    let marks_k3 = read_marks(win, &vcx);
    assert_eq!(marks_k3.len(), 2, "positive control: 2 marks for 'quartz'");
    let active_k3 = marks_k3.iter().find(|m| m.active).unwrap();
    let inactive_k3 = marks_k3.iter().find(|m| !m.active).unwrap();
    assert_ne!(active_k3.bg, inactive_k3.bg);
    assert!(
        design(active_k3.bounds.size.width) > active_w_k1,
        "mark width must grow from 'qu' ({active_w_k1}) to 'quartz' ({})",
        design(active_k3.bounds.size.width)
    );
    let active_x_before_step = design(active_k3.bounds.origin.x);

    // Step Next within the same visible row.
    let w4 = so_far();
    send(win, &mut vcx, "enter");
    pump(&mut vcx);
    let w_step = delta(w4, so_far());
    let marks_step = read_marks(win, &vcx);
    assert_eq!(marks_step.iter().filter(|m| m.active).count(), 1);
    let active_x_after_step = design(
        marks_step
            .iter()
            .find(|m| m.active)
            .unwrap()
            .bounds
            .origin
            .x,
    );
    assert!(
        active_x_after_step > active_x_before_step,
        "active mark must advance ({active_x_before_step} -> {active_x_after_step})"
    );

    let active_row_border = vcx.debug_bounds("transcript-find-active-row").is_some();
    let max_y_during = win
        .read_with(&vcx, |ws, _| design(ws.transcript_scroll.max_offset().y))
        .unwrap();
    let scroll_during = win
        .read_with(&vcx, |ws, _| design(ws.transcript_scroll.offset().y))
        .unwrap();
    let saved_during = win
        .read_with(&vcx, |ws, _| {
            ws.transcript_follow
                .window_metrics
                .active()
                .and_then(|m| m.capture_saved_heights(1.0, 0))
        })
        .unwrap();

    // Streaming delta on tail row while Find is open (negative control: must still work).
    let w5 = so_far();
    win.update(&mut vcx, |ws, _, cx| {
        let last = ws.workspace.transcript.messages.len() - 1;
        ws.workspace.transcript.messages.edit_from(last)[last]
            .content
            .push_str(" streaming quartz delta");
        crate::workspace::cached_panes::redraw_chat(ws, cx);
    })
    .unwrap();
    pump(&mut vcx);
    let w_stream = delta(w5, so_far());
    assert_eq!(
        read_marks(win, &vcx).len(),
        3,
        "streamed match must be marked"
    );

    // Close Find bar.
    let w6 = so_far();
    send(win, &mut vcx, "escape");
    pump(&mut vcx);
    let w_close = delta(w6, so_far());
    assert!(read_marks(win, &vcx).is_empty(), "close must clear marks");

    eprintln!(
        "FIND_4591 open=(chat={},rows={},blocks={},shaped={},tshaped={}) k1=(chat={},rows={},blocks={},shaped={},tshaped={}) k2=(chat={},rows={},blocks={},shaped={},tshaped={}) k3=(chat={},rows={},blocks={},shaped={},tshaped={}) step=(chat={},rows={},blocks={},shaped={},tshaped={}) stream=(chat={},rows={},blocks={},shaped={},tshaped={}) close=(chat={},rows={},blocks={},shaped={},tshaped={}) active_row_border={} max_y_before={} max_y_during={} scroll_before={} scroll_during={}",
        w_open.chat_builds,
        w_open.rows_built,
        w_open.blocks_built,
        w_open.lines_shaped,
        w_open.transcript_lines_shaped,
        w_k1.chat_builds,
        w_k1.rows_built,
        w_k1.blocks_built,
        w_k1.lines_shaped,
        w_k1.transcript_lines_shaped,
        w_k2.chat_builds,
        w_k2.rows_built,
        w_k2.blocks_built,
        w_k2.lines_shaped,
        w_k2.transcript_lines_shaped,
        w_k3.chat_builds,
        w_k3.rows_built,
        w_k3.blocks_built,
        w_k3.lines_shaped,
        w_k3.transcript_lines_shaped,
        w_step.chat_builds,
        w_step.rows_built,
        w_step.blocks_built,
        w_step.lines_shaped,
        w_step.transcript_lines_shaped,
        w_stream.chat_builds,
        w_stream.rows_built,
        w_stream.blocks_built,
        w_stream.lines_shaped,
        w_stream.transcript_lines_shaped,
        w_close.chat_builds,
        w_close.rows_built,
        w_close.blocks_built,
        w_close.lines_shaped,
        w_close.transcript_lines_shaped,
        active_row_border,
        max_y_before,
        max_y_during,
        scroll_before,
        scroll_during,
    );

    assert!(!active_row_border, "must not add whole-row tint/border");
    assert_eq!(
        format!("{saved_before:?}"),
        format!("{saved_during:?}"),
        "warm heights must stay identical during find"
    );
    assert_eq!(
        max_y_before, max_y_during,
        "max scroll height must stay identical"
    );
    assert_eq!(
        scroll_before, scroll_during,
        "in-view match must not shift scroll position"
    );
    for (label, w) in [("k1", w_k1), ("k2", w_k2), ("k3", w_k3), ("step", w_step)] {
        assert_eq!(w.chat_builds, 0, "{label}: must not rebuild chat pane");
        assert_eq!(w.rows_built, 0, "{label}: must not rebuild rows");
        assert_eq!(w.blocks_built, 0, "{label}: must not rebuild blocks");
        assert_eq!(w.parses, 0, "{label}: must not re-parse markdown");
        assert_eq!(
            w.transcript_lines_shaped, 0,
            "{label}: must not reshape transcript text"
        );
    }
    assert!(
        w_stream.chat_builds >= 1,
        "negative control: stream must rebuild chat"
    );
    assert!(
        w_stream.transcript_lines_shaped >= 1,
        "negative control: stream must shape text"
    );
}

#[gpui::test]
fn find_marks_scrolls_wide_code_block_and_wide_table_horizontally(cx: &mut gpui::TestAppContext) {
    let long_line = format!("let x = \"{}HORIZ_CODE_NEEDLE_suffix\";", "pad_".repeat(60));
    let code_msg = msg(
        "m0",
        MessageRole::Assistant,
        &format!("```rust\n{long_line}\n```"),
    );
    let (headers, sep, row): (Vec<String>, Vec<&str>, Vec<String>) = (0..12).fold(
        (Vec::new(), Vec::new(), Vec::new()),
        |(mut h, mut s, mut r), i| {
            h.push(format!("ColumnHeader{i}"));
            s.push("---");
            r.push(if i == 11 {
                "FAR_TABLE_NEEDLE".to_owned()
            } else {
                format!("wide_cell_value_{i}_padding")
            });
            (h, s, r)
        },
    );
    let table_md = format!(
        "| {} |\n| {} |\n| {} |",
        headers.join(" | "),
        sep.join(" | "),
        row.join(" | ")
    );
    let table_msg = msg("m1", MessageRole::Assistant, &table_md);
    let (win, mut vcx) = open_ws(cx, vec![code_msg, table_msg]);
    pump_n(&mut vcx, 2);

    // Closed: zero tracked sub-scrollers.
    win.read_with(&vcx, |ws, _| {
        assert!(debug_sub_scroller_offsets(&ws.workspace.transcript.selection).is_empty());
    })
    .unwrap();

    send(win, &mut vcx, "secondary-f");
    pump(&mut vcx);

    // 1. Wide code block horizontal scroll (case-insensitive).
    set_query(win, &mut vcx, "horiz_code_needle");
    pump_n(&mut vcx, 3);
    let (offsets, vp) = win
        .read_with(&vcx, |ws, _| {
            (
                debug_sub_scroller_offsets(&ws.workspace.transcript.selection),
                ws.transcript_scroll.bounds(),
            )
        })
        .unwrap();
    assert!(
        offsets.iter().any(|o| design(o.x) < -20.0),
        "expected wide code block to scroll horizontally, offsets={offsets:?}"
    );
    let marks = read_marks(win, &vcx);
    let active = marks
        .iter()
        .find(|m| m.active)
        .expect("active code mark painted");
    assert!(design(active.bounds.right()) <= design(vp.right()) + 1.0);
    assert!(design(active.bounds.origin.x) >= design(vp.origin.x) - 1.0);

    // 2. Wide table horizontal scroll (case-insensitive).
    set_query(win, &mut vcx, "far_table_needle");
    pump_n(&mut vcx, 3);
    let offsets = win
        .read_with(&vcx, |ws, _| {
            debug_sub_scroller_offsets(&ws.workspace.transcript.selection)
        })
        .unwrap();
    assert!(
        offsets.len() == 2 && offsets.iter().filter(|o| design(o.x) < -20.0).count() == 2,
        "expected both wide code block and wide table to scroll horizontally, offsets={offsets:?}"
    );
    let marks = read_marks(win, &vcx);
    assert!(
        marks.iter().any(|m| m.active && m.msg_idx == 1),
        "expected active table mark painted after horizontal scroll, marks={marks:?} offsets={offsets:?}"
    );
}

#[gpui::test]
fn find_marks_expands_collapsed_tool_drawer_and_skips_folded_work(cx: &mut gpui::TestAppContext) {
    let mut settled = msg("m0", MessageRole::Assistant, "Settled answer.");
    settled.tool_calls.push(ToolCallItem {
        id: "tool-folded".into(),
        name: "terminal".into(),
        title: "Old step".into(),
        expanded: false,
        stdout: Some("FOLDED_WORK_ONLY_TOKEN".into()),
        ..ToolCallItem::default()
    });
    let mut live = msg("m1", MessageRole::Assistant, "");
    live.tool_calls.push(ToolCallItem {
        id: "tool-live".into(),
        name: "terminal".into(),
        title: "Run check".into(),
        status: wings_transcript::model::ToolCallStatus::Running,
        expanded: false,
        stdout: Some("line one\nDRAWER_SECRET_TOKEN\nline three".into()),
        ..ToolCallItem::default()
    });
    let (win, mut vcx) = open_ws(
        cx,
        vec![settled, msg("u1", MessageRole::User, "next turn"), live],
    );
    pump_n(&mut vcx, 2);

    send(win, &mut vcx, "secondary-f");
    pump(&mut vcx);

    // Settled folded work run is skipped (matching Desktop's unmounted SettledTasks).
    set_query(win, &mut vcx, "folded_work_only_token");
    pump_n(&mut vcx, 2);
    win.read_with(&vcx, |ws, _| {
        assert!(ws.workspace.transcript.find.matches.is_empty());
        assert!(!ws.workspace.transcript.messages[0].tool_calls[0].expanded);
    })
    .unwrap();

    // Unfolded collapsed tool row is searched and auto-expanded when active match lands inside it.
    set_query(win, &mut vcx, "drawer_secret_token");
    pump_n(&mut vcx, 3);

    let (count, expanded) = win
        .read_with(&vcx, |ws, _| {
            (
                ws.workspace.transcript.find.matches.len(),
                ws.workspace.transcript.messages[2].tool_calls[0].expanded,
            )
        })
        .unwrap();
    assert_eq!(
        count, 1,
        "expected 1 match inside live collapsed tool drawer"
    );
    assert!(
        expanded,
        "collapsed tool drawer must expand when active match lands inside it"
    );
    let marks = read_marks(win, &vcx);
    assert!(
        marks.iter().any(|m| m.active && m.msg_idx == 2),
        "active match inside expanded tool output must be painted, got {marks:?}"
    );
}

#[gpui::test]
fn find_marks_mouse_buttons_wrap_and_close_and_overlaps_selection(cx: &mut gpui::TestAppContext) {
    let m0 = msg("m0", MessageRole::Assistant, "First needle and NEEDLE.");
    let m1 = msg(
        "m1",
        MessageRole::Assistant,
        "```rust\nlet v = \"Needle\";\n```",
    );
    let (win, mut vcx) = open_ws(cx, vec![m0, m1]);
    pump_n(&mut vcx, 2);

    send(win, &mut vcx, "secondary-f");
    pump(&mut vcx);
    set_query(win, &mut vcx, "needle");
    pump_n(&mut vcx, 2);

    let counter = |v: &VisualTestContext| {
        win.read_with(v, |ws, _| ws.workspace.transcript.find.counter_label())
            .unwrap()
    };
    assert_eq!(counter(&vcx), "1 / 3");
    let marks = read_marks(win, &vcx);
    assert_eq!(marks.len(), 3);
    let black = Theme::dark().token_color("portal-raw-black", colors::PORTAL_RAW_BLACK);
    assert!(
        marks.iter().all(|m| m.ink == black),
        "all marks repaint glyphs in black ink"
    );
    assert!(
        marks.iter().all(|m| (m.bg.a - 1.0).abs() < 0.01),
        "all marks are opaque over selection"
    );

    // Create a selection across all text while find is open: selection and opaque marks coexist.
    win.update(&mut vcx, |ws, _, _| {
        let _ = ws
            .workspace
            .transcript
            .selection
            .select_all(&ws.workspace.transcript.messages);
    })
    .unwrap();
    pump(&mut vcx);
    win.read_with(&vcx, |ws, _| {
        assert!(ws.workspace.transcript.selection.has_selection());
    })
    .unwrap();
    assert_eq!(read_marks(win, &vcx).len(), 3);

    // Mouse clicks on Next, Next, Next (wrap), Prev (wrap back), Close.
    click_selector(&mut vcx, "transcript-find-next");
    assert_eq!(counter(&vcx), "2 / 3");
    click_selector(&mut vcx, "transcript-find-next");
    assert_eq!(counter(&vcx), "3 / 3");
    assert_eq!(
        read_marks(win, &vcx)
            .iter()
            .find(|m| m.active)
            .unwrap()
            .msg_idx,
        1
    );
    click_selector(&mut vcx, "transcript-find-next");
    assert_eq!(counter(&vcx), "1 / 3");
    assert_eq!(
        read_marks(win, &vcx)
            .iter()
            .find(|m| m.active)
            .unwrap()
            .msg_idx,
        0
    );
    click_selector(&mut vcx, "transcript-find-prev");
    assert_eq!(counter(&vcx), "3 / 3");

    click_selector(&mut vcx, "transcript-find-close");
    win.read_with(&vcx, |ws, _| {
        assert!(!ws.workspace.transcript.find.open);
    })
    .unwrap();
    assert!(read_marks(win, &vcx).is_empty());
}

#[test]
fn find_marks_palette_wcag_aaa_contrast_in_light_and_dark() {
    for (name, theme) in [("light", Theme::light()), ("dark", Theme::dark())] {
        let c = mark_colors(&theme);
        let sel = theme.token_color("ui-selection-background", colors::UI_SELECTION_BACKGROUND);
        assert_ne!(c.inactive_bg, c.active_bg, "{name}: active vs inactive");
        assert_ne!(c.inactive_bg, sel, "{name}: inactive vs selection");
        assert_ne!(c.active_bg, sel, "{name}: active vs selection");
        assert!(
            (c.inactive_bg.a - 1.0).abs() < 0.001,
            "{name}: inactive opaque"
        );
        assert!((c.active_bg.a - 1.0).abs() < 0.001, "{name}: active opaque");
        let r_inactive = contrast_ratio(c.ink, c.inactive_bg);
        let r_active = contrast_ratio(c.ink, c.active_bg);
        eprintln!("FIND_CONTRAST {name} inactive={r_inactive:.2}:1 active={r_active:.2}:1");
        assert!(
            r_inactive >= 7.0,
            "{name}: inactive contrast {r_inactive:.2} < 7.0"
        );
        assert!(
            r_active >= 7.0,
            "{name}: active contrast {r_active:.2} < 7.0"
        );
    }
}

#[gpui::test]
fn find_marks_clears_tracking_on_close_and_isolates_two_windows(cx: &mut gpui::TestAppContext) {
    use wings_transcript::find::marks;
    let msgs = vec![
        msg(
            "m0",
            MessageRole::Assistant,
            "Alpha needle and Beta needle.",
        ),
        msg("m1", MessageRole::Assistant, "Beta again."),
    ];
    let (w1, mut v1) = open_ws(cx, msgs.clone());
    let (w2, mut v2) = open_ws(cx, msgs);
    pump_n(&mut v1, 2);
    pump_n(&mut v2, 2);

    // Closed find starts with zero tracking state.
    assert!(
        !w1.read_with(&v1, |ws, _| marks::has_find_frame(
            &ws.workspace.transcript.selection
        ))
        .unwrap()
    );

    // Different searches in two windows do not collide.
    send(w1, &mut v1, "secondary-f");
    pump(&mut v1);
    set_query(w1, &mut v1, "Alpha");
    pump_n(&mut v1, 2);
    send(w2, &mut v2, "secondary-f");
    pump(&mut v2);
    set_query(w2, &mut v2, "Beta");
    pump_n(&mut v2, 2);
    assert_eq!(read_marks(w1, &v1).len(), 1);
    assert_eq!(read_marks(w2, &v2).len(), 2);

    // Closing find in w1 clears painted marks AND find_frame_active without touching w2.
    send(w1, &mut v1, "escape");
    pump(&mut v1);
    assert!(read_marks(w1, &v1).is_empty());
    assert!(
        !w1.read_with(&v1, |ws, _| marks::has_find_frame(
            &ws.workspace.transcript.selection
        ))
        .unwrap(),
        "closing find must clear find_frame_active immediately"
    );
    assert!(
        w1.read_with(&v1, |ws, _| {
            marks::debug_sub_scroller_offsets(&ws.workspace.transcript.selection).is_empty()
        })
        .unwrap()
    );
    assert_eq!(read_marks(w2, &v2).len(), 2);
}

#[path = "find_marks_ext_tests.rs"]
mod find_marks_ext_tests;

#[gpui::test]
fn find_drawer_matches_follow_rendered_sections(cx: &mut gpui::TestAppContext) {
    use wings_transcript::model::{ToolCallStatus, ToolSearchHit};
    let mut m = msg("m", MessageRole::Assistant, "");
    let line = "pinecone from the terminal";
    m.tool_calls.push(ToolCallItem {
        id: "first".into(),
        name: "terminal".into(),
        title: "Run".into(),
        status: ToolCallStatus::Running,
        stdout: Some(line.into()),
        summary_lines: vec![line.into()],
        ..Default::default()
    });
    m.tool_calls.push(ToolCallItem {
        id: "second".into(),
        name: "web_search".into(),
        title: "Search".into(),
        status: ToolCallStatus::Running,
        search_hits: vec![ToolSearchHit {
            title: "Forest".into(),
            url: "https://example.test/forest".into(),
            snippet: "pinecone from a result".into(),
        }],
        ..Default::default()
    });
    let (win, mut v) = open_ws(cx, vec![m]);
    send(win, &mut v, "secondary-f");
    set_query(win, &mut v, "pinecone");
    pump_n(&mut v, 3);
    let expanded = |v: &VisualTestContext| {
        win.read_with(v, |ws, _| {
            let tr = &ws.workspace.transcript;
            assert_eq!(tr.find.matches.len(), 2);
            tr.messages[0]
                .tool_calls
                .iter()
                .map(|t| t.expanded)
                .collect::<Vec<_>>()
        })
        .unwrap()
    };
    assert_eq!(expanded(&v), [true, false]);
    let active = |v: &VisualTestContext| {
        read_marks(win, v)
            .into_iter()
            .find(|m| m.active)
            .unwrap()
            .bounds
    };
    let top = |v: &VisualTestContext, needle: &str| {
        win.read_with(v, |ws, _| {
            ws.workspace
                .transcript
                .selection
                .debug_block_bounds()
                .into_iter()
                .find(|(_, text, _)| text == needle)
                .unwrap()
                .2
        })
        .unwrap()
    };
    assert!(top(&v, line).contains(&active(&v).center()));
    send(win, &mut v, "enter");
    pump_n(&mut v, 3);
    assert_eq!(expanded(&v), [true, true]);
    assert!(top(&v, "pinecone from a result").contains(&active(&v).center()));
    send(win, &mut v, "shift-enter");
    pump_n(&mut v, 3);
    assert!(top(&v, line).contains(&active(&v).center()));
    for (query, n) in [("terminal", 1), ("forest", 2), ("from a result", 1)] {
        set_query(win, &mut v, query);
        pump_n(&mut v, 3);
        assert_eq!(
            win.read_with(&v, |ws, _| ws.workspace.transcript.find.matches.len())
                .unwrap(),
            n,
            "{query}"
        );
    }
}
