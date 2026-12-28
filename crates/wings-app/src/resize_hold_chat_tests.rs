//! Mounted regression tests for holding the reading anchor and keeping resize work `O(visible)`
//! across one-to-one transcripts (2,000 mixed-height messages and 4,591-row fixture):
//! window narrow/wide, right panel open/close, sidebar expand/collapse, page text size, 20-step
//! edge drag, streaming reply, active selection, and bounded per-width height caching.

use std::time::Instant;

use gpui::{Modifiers, MouseButton, TestAppContext, point, size};
use wings_transcript::model::{MessageRole, TranscriptMessage};
use wings_ui::scale::{self, DEFAULT_CHAT_TEXT_PERCENT, design, px};
use wings_ui::work;

use super::{Rig, make_rows, one_frame, settle};
use crate::right_panel::{self, Tool};
use crate::workspace::WingsWorkspace;

const MAX_CACHE_ENTRIES: usize = 4;
const MAX_CACHE_BYTES: usize = 1024 * 1024;
const TOL_PX: f32 = 1.0;

fn mixed_msg(i: usize) -> TranscriptMessage {
    let content = if i % 8 == 7 {
        let mut s = format!(
            "MH-{i:04} multi-paragraph summary with enough prose words to wrap cleanly across narrower viewports when resizing the window from 1200 to 720 pixels or opening a side panel.\n\nSecond paragraph explaining layout reflow, scroll anchoring, and remembered heights across row {i} with extra descriptive wording so line count changes visibly on narrow widths.\n\n```rust\n"
        );
        for line in 0..12 {
            s.push_str(&format!(
                "fn row_{i}_{line}(x: usize) -> usize {{ x + {line} }}\n"
            ));
        }
        s.push_str("```");
        s
    } else if i.is_multiple_of(2) {
        format!(
            "MH-{i:04} user prompt asking to verify behavior of row {i} across width changes, sidebar toggling, and right panel opening."
        )
    } else {
        format!(
            "MH-{i:04} assistant reply explaining item {i}: {}",
            "The layout engine wraps prose paragraphs cleanly across columns when the available width narrows. "
                .repeat(1 + i % 4)
                .trim_end()
        )
    };
    TranscriptMessage {
        id: format!("m-{i}"),
        role: if i.is_multiple_of(2) {
            MessageRole::User
        } else {
            MessageRole::Assistant
        },
        content,
        created_at_ms: Some(1_700_000_000_000 + i as i64),
        ..Default::default()
    }
}

fn parse_tag_idx(txt: &str, prefix: &str) -> Option<usize> {
    if prefix == "SURVEY" {
        for pat in ["survey prompt ", "survey result "] {
            if let Some(p) = txt.find(pat) {
                let digits: String = txt[p + pat.len()..]
                    .chars()
                    .take_while(|c| c.is_ascii_digit())
                    .collect();
                if let Ok(n) = digits.parse() {
                    return Some(n);
                }
            }
        }
        return None;
    }
    let p = txt.find(prefix)?;
    let digits: String = txt[p + prefix.len()..]
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    digits.parse().ok()
}

fn visible_tags(ws: &WingsWorkspace, prefix: &str) -> Vec<(usize, f32)> {
    let vp = ws.transcript_scroll.bounds();
    let mut out: Vec<(usize, f32)> = ws
        .workspace
        .transcript
        .selection
        .debug_block_bounds()
        .into_iter()
        .filter(|(_, _, b)| b.bottom() > vp.top() + px(1.0) && b.top() < vp.bottom())
        .filter_map(|(_, txt, b)| Some((parse_tag_idx(&txt, prefix)?, design(b.top() - vp.top()))))
        .collect();
    out.sort_by(|a, b| a.1.total_cmp(&b.1));
    out
}

fn find_tag_y(ws: &WingsWorkspace, prefix: &str, idx: usize) -> Option<f32> {
    let vp = ws.transcript_scroll.bounds();
    ws.workspace
        .transcript
        .selection
        .debug_block_bounds()
        .into_iter()
        .find(|(_, txt, _)| parse_tag_idx(txt, prefix) == Some(idx))
        .map(|(_, _, b)| design(b.top() - vp.top()))
}

fn snap(ws: &WingsWorkspace, prefix: &str) -> (Option<usize>, f32, f32, f32, usize, bool, f32) {
    let tags = visible_tags(ws, prefix);
    let first = tags.first().map(|x| x.0);
    let y = tags.first().map_or(-9999.0, |x| x.1);
    let max_y = design(ws.transcript_scroll.max_offset().y);
    let gap = max_y + design(ws.transcript_scroll.offset().y);
    let fol = ws.transcript_follow.is_following_bottom();
    let vp_w = design(ws.transcript_scroll.bounds().size.width);
    (first, y, gap, max_y, tags.len(), fol, vp_w)
}

fn assert_step(
    rig: &mut Rig,
    label: &str,
    prefix: &str,
    is_follow: bool,
    max_f1_rows: u64,
    act: impl FnOnce(&mut Rig),
) {
    let (r0, y0, gap0, max0, _, fol0, w0_vp) =
        rig.w.read_with(&rig.v, |ws, _| snap(ws, prefix)).unwrap();
    let wk0 = work::so_far();
    act(rig);
    one_frame(&mut rig.v);
    let (r1, y1, gap1, max1, vb1, fol1, w1_vp) =
        rig.w.read_with(&rig.v, |ws, _| snap(ws, prefix)).unwrap();
    let ay1 = r0.and_then(|i| {
        rig.w
            .read_with(&rig.v, |ws, _| find_tag_y(ws, prefix, i))
            .unwrap()
    });
    let wk1 = work::so_far();
    for _ in 0..3 {
        one_frame(&mut rig.v);
    }
    let (rs, ys, gaps, maxs, vbs, fols, _) =
        rig.w.read_with(&rig.v, |ws, _| snap(ws, prefix)).unwrap();
    let ays = r0.and_then(|i| {
        rig.w
            .read_with(&rig.v, |ws, _| find_tag_y(ws, prefix, i))
            .unwrap()
    });
    let wks = work::so_far();
    let f1_rows = wk1.rows_built - wk0.rows_built;
    let tot_rows = wks.rows_built - wk0.rows_built;
    let f1_tsh = wk1.transcript_lines_shaped - wk0.transcript_lines_shaped;
    assert!(vb1 > 0 && vbs > 0, "{label}: empty frame vb={vb1}/{vbs}");
    assert!(
        f1_rows <= max_f1_rows,
        "{label}: expected bounded f1_rows <= {max_f1_rows}, got {f1_rows}"
    );
    if let Some(m) = rig
        .w
        .read_with(&rig.v, |ws, _| ws.transcript_follow.window_metrics.active())
        .unwrap()
    {
        assert!(
            m.width_cache_len() <= MAX_CACHE_ENTRIES && m.width_cache_bytes() <= MAX_CACHE_BYTES,
            "{label}: width cache exceeded cap ({} entries, {} bytes)",
            m.width_cache_len(),
            m.width_cache_bytes()
        );
    }
    if is_follow {
        println!(
            "RH_C {label}: w={w0_vp:.0}->{w1_vp:.0} fol={fol0}->{fol1}->{fols} gap={gap0:.1}->{gap1:.1}->{gaps:.1} vb={vb1}/{vbs} f1_rows={f1_rows} tot_rows={tot_rows} f1_tsh={f1_tsh} max={max0:.0}->{max1:.0}->{maxs:.0}"
        );
        assert!(
            fol1 && fols && gap1.abs() <= TOL_PX && gaps.abs() <= TOL_PX,
            "{label}: follow lost end fol={fol1}->{fols} gap={gap1}->{gaps}"
        );
    } else {
        let dr1 = r0.zip(r1).map_or(99999, |(a, b)| b as isize - a as isize);
        let drs = r0.zip(rs).map_or(99999, |(a, b)| b as isize - a as isize);
        let dy1 = ay1.map_or(99999.0, |v| v - y0);
        let dys = ays.map_or(99999.0, |v| v - y0);
        let corr = ay1.zip(ays).map_or((ys - y1).abs(), |(a, b)| (b - a).abs());
        println!(
            "RH_C {label}: w={w0_vp:.0}->{w1_vp:.0} r={r0:?}->{r1:?}->{rs:?}(dr={dr1}/{drs}) y0={y0:.1} dy={dy1:.1}/{dys:.1} corr={corr:.1} vb={vb1}/{vbs} f1_rows={f1_rows} tot_rows={tot_rows} f1_tsh={f1_tsh} max={max0:.0}->{max1:.0}->{maxs:.0}"
        );
        assert!(
            dy1.abs() <= TOL_PX && dys.abs() <= TOL_PX && corr <= TOL_PX,
            "{label}: anchor drifted r0={r0:?} y0={y0:.1} dy={dy1:.1}/{dys:.1} corr={corr:.1}"
        );
    }
}

fn position_chat(rig: &mut Rig, pos: &str) {
    rig.w
        .update(&mut rig.v, |ws, _, cx| {
            let max_y = design(ws.transcript_scroll.max_offset().y).max(0.0);
            match pos {
                "top" => {
                    ws.transcript_scroll.set_offset(point(px(0.0), px(0.0)));
                    ws.set_reader_hold(true);
                }
                "mid" => {
                    ws.transcript_scroll
                        .set_offset(point(px(0.0), px(-(max_y * 0.50).round())));
                    ws.set_reader_hold(true);
                }
                "near_end" => {
                    ws.transcript_scroll
                        .set_offset(point(px(0.0), px(-(max_y - 400.0).max(0.0))));
                    ws.set_reader_hold(true);
                }
                "follow_end" => {
                    ws.set_reader_hold(false);
                    ws.transcript_scroll.scroll_to_bottom();
                }
                _ => unreachable!(),
            }
            cx.notify();
        })
        .unwrap();
    settle(&mut rig.v);
}

#[gpui::test]
fn resize_hold_chat_2000_all_triggers_and_cache(cx: &mut TestAppContext) {
    scale::set_interface_scale(1.0);
    scale::set_chat_text_percent(DEFAULT_CHAT_TEXT_PERCENT);
    let rows: Vec<TranscriptMessage> = (0..2000).map(mixed_msg).collect();
    let mut rig = Rig::with_estimated_prefix(cx, rows.clone(), 40);
    rig.v
        .simulate_window_resize(rig.w.into(), size(px(1200.0), px(800.0)));
    rig.w
        .update(&mut rig.v, |ws, _, cx| {
            ws.shell.sidebar_open = false;
            cx.notify();
        })
        .unwrap();
    rig.prepend_all(rows);

    for pos in ["top", "mid", "near_end", "follow_end"] {
        let is_f = pos == "follow_end";
        scale::set_chat_text_percent(100);
        rig.v
            .simulate_window_resize(rig.w.into(), size(px(1200.0), px(800.0)));
        rig.w
            .update(&mut rig.v, |ws, w, cx| {
                ws.shell.sidebar_open = false;
                right_panel::close(ws, Tool::Files, w, cx);
                cx.notify();
            })
            .unwrap();
        settle(&mut rig.v);
        position_chat(&mut rig, pos);

        assert_step(
            &mut rig,
            &format!("c2k {pos} win_1200->720"),
            "MH-",
            is_f,
            160,
            |r| {
                r.v.simulate_window_resize(r.w.into(), size(px(720.0), px(800.0)));
                r.w.update(&mut r.v, |_, _, cx| cx.notify()).unwrap();
            },
        );
        assert_step(
            &mut rig,
            &format!("c2k {pos} win_720->1200"),
            "MH-",
            is_f,
            160,
            |r| {
                r.v.simulate_window_resize(r.w.into(), size(px(1200.0), px(800.0)));
                r.w.update(&mut r.v, |_, _, cx| cx.notify()).unwrap();
            },
        );

        scale::set_chat_text_percent(100);
        rig.v
            .simulate_window_resize(rig.w.into(), size(px(1050.0), px(800.0)));
        settle(&mut rig.v);
        position_chat(&mut rig, pos);
        assert_step(
            &mut rig,
            &format!("c2k {pos} rpanel_open"),
            "MH-",
            is_f,
            160,
            |r| {
                r.w.update(&mut r.v, |ws, w, cx| {
                    right_panel::open(ws, Tool::Files, w, cx);
                    cx.notify();
                })
                .unwrap();
            },
        );
        assert_step(
            &mut rig,
            &format!("c2k {pos} rpanel_close"),
            "MH-",
            is_f,
            160,
            |r| {
                r.w.update(&mut r.v, |ws, w, cx| {
                    right_panel::close(ws, Tool::Files, w, cx);
                    cx.notify();
                })
                .unwrap();
            },
        );
        assert_step(
            &mut rig,
            &format!("c2k {pos} sidebar_open"),
            "MH-",
            is_f,
            160,
            |r| {
                r.w.update(&mut r.v, |ws, _, cx| {
                    ws.shell.sidebar_open = true;
                    cx.notify();
                })
                .unwrap();
            },
        );
        assert_step(
            &mut rig,
            &format!("c2k {pos} sidebar_close"),
            "MH-",
            is_f,
            160,
            |r| {
                r.w.update(&mut r.v, |ws, _, cx| {
                    ws.shell.sidebar_open = false;
                    cx.notify();
                })
                .unwrap();
            },
        );
        assert_step(
            &mut rig,
            &format!("c2k {pos} text_100->150"),
            "MH-",
            is_f,
            160,
            |r| {
                assert!(scale::set_chat_text_percent(150));
                r.w.update(&mut r.v, |_, _, cx| cx.notify()).unwrap();
            },
        );
        assert_step(
            &mut rig,
            &format!("c2k {pos} text_150->100"),
            "MH-",
            is_f,
            160,
            |r| {
                scale::set_chat_text_percent(100);
                r.w.update(&mut r.v, |_, _, cx| cx.notify()).unwrap();
            },
        );
    }

    // Streaming reply during resize at mid & follow_end.
    rig.v
        .simulate_window_resize(rig.w.into(), size(px(1200.0), px(800.0)));
    settle(&mut rig.v);
    for pos in ["mid", "follow_end"] {
        position_chat(&mut rig, pos);
        rig.w
            .update(&mut rig.v, |ws, _, cx| {
                ws.workspace.transcript.busy = true;
                if let Some(last) = ws.workspace.transcript.messages.edit_from(1999).last_mut() {
                    last.content.push_str(" streaming token one");
                }
                cx.notify();
            })
            .unwrap();
        one_frame(&mut rig.v);
        assert_step(
            &mut rig,
            &format!("c2k {pos} stream_1200->720"),
            "MH-",
            pos == "follow_end",
            160,
            |r| {
                r.v.simulate_window_resize(r.w.into(), size(px(720.0), px(800.0)));
                r.w.update(&mut r.v, |ws, _, cx| {
                    if let Some(last) = ws.workspace.transcript.messages.edit_from(1999).last_mut()
                    {
                        last.content.push_str(" streaming token two");
                    }
                    cx.notify();
                })
                .unwrap();
            },
        );
        rig.w
            .update(&mut rig.v, |ws, _, cx| {
                ws.workspace.transcript.busy = false;
                cx.notify();
            })
            .unwrap();
        rig.v
            .simulate_window_resize(rig.w.into(), size(px(1200.0), px(800.0)));
        settle(&mut rig.v);
    }

    // Active selection preserved across resize at mid.
    position_chat(&mut rig, "mid");
    let (p0, p1) = rig
        .w
        .read_with(&rig.v, |ws, _| {
            let vp = ws.transcript_scroll.bounds();
            let mut vis: Vec<_> = ws
                .workspace
                .transcript
                .selection
                .debug_block_bounds()
                .into_iter()
                .filter(|(_, txt, b)| {
                    txt.contains("MH-")
                        && b.bottom() > vp.top() + px(40.0)
                        && b.top() < vp.bottom() - px(40.0)
                })
                .map(|(_, _, b)| b)
                .collect();
            vis.sort_by(|a, b| design(a.top()).total_cmp(&design(b.top())));
            let f = vis[0];
            let l = vis[vis.len().min(2) - 1];
            (
                point(f.left() + px(8.0), f.center().y),
                point(l.left() + px(180.0), l.center().y),
            )
        })
        .unwrap();
    let none = Modifiers::none();
    rig.v.simulate_mouse_move(p0, None, none);
    rig.v.simulate_mouse_down(p0, MouseButton::Left, none);
    rig.v.simulate_mouse_move(p1, Some(MouseButton::Left), none);
    rig.v.simulate_mouse_up(p1, MouseButton::Left, none);
    one_frame(&mut rig.v);
    let sel0 = rig
        .w
        .read_with(&rig.v, |ws, _| {
            ws.workspace
                .transcript
                .selection
                .selected_text(&ws.workspace.transcript.messages)
        })
        .unwrap();
    assert!(!sel0.is_empty());
    assert_step(&mut rig, "c2k mid sel_1200->720", "MH-", false, 160, |r| {
        r.v.simulate_window_resize(r.w.into(), size(px(720.0), px(800.0)));
        r.w.update(&mut r.v, |_, _, cx| cx.notify()).unwrap();
    });
    let sel1 = rig
        .w
        .read_with(&rig.v, |ws, _| {
            ws.workspace
                .transcript
                .selection
                .selected_text(&ws.workspace.transcript.messages)
        })
        .unwrap();
    assert_eq!(sel0, sel1, "selection changed during resize");
    scale::set_chat_text_percent(DEFAULT_CHAT_TEXT_PERCENT);
}

#[gpui::test]
fn resize_hold_chat_4591_drag20_and_width_cache(cx: &mut TestAppContext) {
    scale::set_interface_scale(1.0);
    scale::set_chat_text_percent(DEFAULT_CHAT_TEXT_PERCENT);
    let rows = make_rows("survey", 4_591);
    let mut rig = Rig::with_estimated_prefix(cx, rows.clone(), 40);
    rig.v
        .simulate_window_resize(rig.w.into(), size(px(1200.0), px(800.0)));
    rig.w
        .update(&mut rig.v, |ws, _, cx| {
            ws.shell.sidebar_open = false;
            cx.notify();
        })
        .unwrap();
    rig.prepend_all(rows);

    for pos in ["top", "mid", "near_end", "follow_end"] {
        let is_f = pos == "follow_end";
        rig.v
            .simulate_window_resize(rig.w.into(), size(px(1200.0), px(800.0)));
        settle(&mut rig.v);
        position_chat(&mut rig, pos);
        let proven_1200 = rig
            .w
            .read_with(&rig.v, |ws, _| {
                ws.transcript_follow
                    .window_metrics
                    .active()
                    .unwrap()
                    .proven_len()
            })
            .unwrap();
        let (r0, y0, _, _, _, _, _) = rig.w.read_with(&rig.v, |ws, _| snap(ws, "SURVEY")).unwrap();
        let mut tot_rows = 0u64;
        let mut max_rows = 0u64;
        let mut tot_sh = 0u64;
        let mut max_sh = 0u64;
        let mut tot_tsh = 0u64;
        let mut max_tsh = 0u64;
        let mut max_dy = 0.0f32;
        let mut empty = 0usize;
        let t0 = Instant::now();
        for step in 1..=20 {
            let nw = 1200.0 - (step as f32) * 24.0;
            let wk0 = work::so_far();
            rig.v
                .simulate_window_resize(rig.w.into(), size(px(nw), px(800.0)));
            rig.w.update(&mut rig.v, |_, _, cx| cx.notify()).unwrap();
            one_frame(&mut rig.v);
            let wk1 = work::so_far();
            tot_rows += wk1.rows_built - wk0.rows_built;
            max_rows = max_rows.max(wk1.rows_built - wk0.rows_built);
            tot_sh += wk1.lines_shaped - wk0.lines_shaped;
            max_sh = max_sh.max(wk1.lines_shaped - wk0.lines_shaped);
            tot_tsh += wk1.transcript_lines_shaped - wk0.transcript_lines_shaped;
            max_tsh = max_tsh.max(wk1.transcript_lines_shaped - wk0.transcript_lines_shaped);
            let (_, _, _, _, vb, _, _) =
                rig.w.read_with(&rig.v, |ws, _| snap(ws, "SURVEY")).unwrap();
            if vb == 0 {
                empty += 1;
            }
            if !is_f && let Some(a) = r0 {
                let dy = rig
                    .w
                    .read_with(&rig.v, |ws, _| find_tag_y(ws, "SURVEY", a))
                    .unwrap()
                    .map_or(99999.0, |v| (v - y0).abs());
                max_dy = max_dy.max(dy);
            }
            let (clen, cbytes, proven_now) = rig
                .w
                .read_with(&rig.v, |ws, _| {
                    let m = ws.transcript_follow.window_metrics.active().unwrap();
                    (m.width_cache_len(), m.width_cache_bytes(), m.proven_len())
                })
                .unwrap();
            assert!(clen <= MAX_CACHE_ENTRIES && cbytes <= MAX_CACHE_BYTES);
            // Fresh intermediate widths must never reuse 1200's proven rows as measured.
            if pos == "mid" && step == 20 {
                assert!(
                    proven_now < 200,
                    "720px drag endpoint kept {proven_now} proven rows from prior width"
                );
            }
        }
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        let gap = rig
            .w
            .read_with(&rig.v, |ws, _| {
                design(ws.transcript_scroll.max_offset().y + ws.transcript_scroll.offset().y)
            })
            .unwrap();
        println!(
            "RH_C4591 {pos} drag20: ms={ms:.1} tot_rows={tot_rows} max_rows={max_rows} tot_sh={tot_sh} max_sh={max_sh} tot_tsh={tot_tsh} max_tsh={max_tsh} max_dy={max_dy:.1} empty={empty} gap={gap:.1}"
        );
        assert_eq!(empty, 0, "{pos}: empty frame during drag20");
        assert!(max_rows <= 160, "{pos}: max_rows={max_rows} > 160");
        assert!(max_tsh <= 100, "{pos}: max_tsh={max_tsh} > 100");
        if is_f {
            assert!(gap.abs() <= TOL_PX, "follow_end drag20 gap={gap}");
        } else {
            assert!(max_dy <= TOL_PX, "{pos} drag20 max_dy={max_dy}");
        }
        // Returning directly to 1200 after a 20-step drag must still hit the cached 1200 snapshot.
        if pos == "mid" {
            assert_step(
                &mut rig,
                "c4591 mid return_720->1200",
                "SURVEY",
                false,
                160,
                |r| {
                    r.v.simulate_window_resize(r.w.into(), size(px(1200.0), px(800.0)));
                    r.w.update(&mut r.v, |_, _, cx| cx.notify()).unwrap();
                },
            );
            let proven_back = rig
                .w
                .read_with(&rig.v, |ws, _| {
                    ws.transcript_follow
                        .window_metrics
                        .active()
                        .unwrap()
                        .proven_len()
                })
                .unwrap();
            assert!(
                proven_back >= proven_1200,
                "returning to 1200 after 20-step drag lost cached heights: {proven_back} < {proven_1200}"
            );
        }
    }

    // Also single-step right panel, sidebar, and text size at mid on 4,591.
    for pos in ["mid", "near_end"] {
        scale::set_chat_text_percent(100);
        rig.v
            .simulate_window_resize(rig.w.into(), size(px(1050.0), px(800.0)));
        settle(&mut rig.v);
        position_chat(&mut rig, pos);
        assert_step(
            &mut rig,
            &format!("c4591 {pos} rpanel_open"),
            "SURVEY",
            false,
            160,
            |r| {
                r.w.update(&mut r.v, |ws, w, cx| {
                    right_panel::open(ws, Tool::Files, w, cx);
                    cx.notify();
                })
                .unwrap();
            },
        );
        assert_step(
            &mut rig,
            &format!("c4591 {pos} rpanel_close"),
            "SURVEY",
            false,
            160,
            |r| {
                r.w.update(&mut r.v, |ws, w, cx| {
                    right_panel::close(ws, Tool::Files, w, cx);
                    cx.notify();
                })
                .unwrap();
            },
        );
        assert_step(
            &mut rig,
            &format!("c4591 {pos} sidebar_open"),
            "SURVEY",
            false,
            160,
            |r| {
                r.w.update(&mut r.v, |ws, _, cx| {
                    ws.shell.sidebar_open = true;
                    cx.notify();
                })
                .unwrap();
            },
        );
        assert_step(
            &mut rig,
            &format!("c4591 {pos} sidebar_close"),
            "SURVEY",
            false,
            160,
            |r| {
                r.w.update(&mut r.v, |ws, _, cx| {
                    ws.shell.sidebar_open = false;
                    cx.notify();
                })
                .unwrap();
            },
        );
        assert_step(
            &mut rig,
            &format!("c4591 {pos} text_100->150"),
            "SURVEY",
            false,
            160,
            |r| {
                assert!(scale::set_chat_text_percent(150));
                r.w.update(&mut r.v, |_, _, cx| cx.notify()).unwrap();
            },
        );
        assert_step(
            &mut rig,
            &format!("c4591 {pos} text_150->100"),
            "SURVEY",
            false,
            160,
            |r| {
                scale::set_chat_text_percent(100);
                r.w.update(&mut r.v, |_, _, cx| cx.notify()).unwrap();
            },
        );
    }
    scale::set_chat_text_percent(DEFAULT_CHAT_TEXT_PERCENT);
}

#[gpui::test]
fn resize_hold_lightbox_during_drag_and_close_mid_resize(cx: &mut TestAppContext) {
    use crate::workspace_actions::session_actions::image_lightbox;
    use std::sync::Arc;
    use wings_transcript::model::{AttachmentImage, AttachmentImageFormat};

    const PNG: &[u8] = &[
        137, 80, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 4, 0,
        0, 0, 181, 28, 12, 2, 0, 0, 0, 11, 73, 68, 65, 84, 120, 218, 99, 252, 255, 31, 0, 3, 3, 2,
        0, 239, 162, 167, 91, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
    ];
    scale::set_interface_scale(1.0);
    scale::set_chat_text_percent(DEFAULT_CHAT_TEXT_PERCENT);
    let rows: Vec<_> = (0..120).map(mixed_msg).collect();
    let mut rig = Rig::with_estimated_prefix(cx, rows.clone(), 40);
    rig.v
        .simulate_window_resize(rig.w.into(), size(px(1200.0), px(800.0)));
    rig.w
        .update(&mut rig.v, |ws, _, cx| {
            ws.shell.sidebar_open = false;
            ws.workspace.transcript.attachment_images.insert(
                "img-r".into(),
                AttachmentImage {
                    format: AttachmentImageFormat::Png,
                    bytes: Arc::from(PNG),
                },
            );
            cx.notify();
        })
        .unwrap();
    rig.prepend_all(rows);
    settle(&mut rig.v);
    position_chat(&mut rig, "mid");
    let before = rig.w.read_with(&rig.v, |ws, _| snap(ws, "MH-")).unwrap();
    rig.v
        .simulate_window_resize(rig.w.into(), size(px(900.0), px(800.0)));
    one_frame(&mut rig.v);
    rig.w
        .update(&mut rig.v, |ws, w, cx| {
            assert!(image_lightbox::try_open(ws, "img-r", Some(w), cx));
        })
        .unwrap();
    one_frame(&mut rig.v);
    rig.w
        .update(&mut rig.v, |ws, w, cx| {
            image_lightbox::close(ws, Some(w), cx)
        })
        .unwrap();
    settle(&mut rig.v);
    let after_y = rig
        .w
        .read_with(&rig.v, |ws, _| find_tag_y(ws, "MH-", before.0.unwrap()))
        .unwrap();
    assert!(
        after_y.is_some_and(|y| (y - before.1).abs() <= 4.0),
        "lightbox during resize shifted anchor: before={before:?} after_y={after_y:?}"
    );
    rig.v
        .simulate_window_resize(rig.w.into(), size(px(720.0), px(800.0)));
    one_frame(&mut rig.v);
    rig.w
        .update(&mut rig.v, |_, w, _| w.remove_window())
        .unwrap();
    rig.v.run_until_parked();
}
