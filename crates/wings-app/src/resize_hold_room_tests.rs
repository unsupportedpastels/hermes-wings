//! Mounted regression tests for holding the reading anchor and keeping resize work `O(visible)`
//! in a 2,000-message canonical group room across window resize, right panel, sidebar, page text
//! size, 20-step edge drag, and active selection + arriving message.

use std::time::Instant;

use gpui::{Modifiers, MouseButton, TestAppContext, VisualTestContext, WindowHandle, point, size};
use serde_json::{Value, json};
use wings_protocol::groups_room::CanonicalRoomEvent;
use wings_ui::scale::{self, DEFAULT_CHAT_TEXT_PERCENT, design, px};
use wings_ui::work;

use super::attachments::tests::upd;
use super::history::with_selection_messages;
use super::parity_tests::{Live, draw, room};
use crate::right_panel::{self, Tool};
use crate::workspace::WingsWorkspace as Ws;

const MAX_CACHE_ENTRIES: usize = 4;
const MAX_CACHE_BYTES: usize = 1024 * 1024;
const TOL_PX: f32 = 1.0;

fn mixed_ev(i: usize) -> Value {
    let seq = (i + 1) as u64;
    let text = if i % 8 == 7 {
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
    if i.is_multiple_of(2) {
        json!({
            "seq": seq, "event_id": format!("e{seq}"), "room_id": "r1",
            "kind": "message.user", "actor": { "kind": "user", "id": "u1" },
            "payload": { "text": text }
        })
    } else {
        json!({
            "seq": seq, "event_id": format!("e{seq}"), "room_id": "r1",
            "kind": "message.member", "actor": { "kind": "member", "member_id": "ada" },
            "payload": { "text": text }
        })
    }
}

fn vis_tags(ws: &Ws) -> Vec<(usize, f32)> {
    let Some(a) = ws.group_chats.active_room.as_ref() else {
        return Vec::new();
    };
    let vp = a.scroll.handle().bounds();
    let mut visible_msgs: Vec<(usize, f32)> = Vec::new();
    let all = a.selection.debug_block_bounds();
    for (id, _, b) in &all {
        if b.bottom() > vp.top() + px(1.0)
            && b.top() < vp.bottom()
            && !visible_msgs.iter().any(|(m, _)| *m == id.msg_idx)
        {
            let top = all
                .iter()
                .filter(|(oid, _, _)| oid.msg_idx == id.msg_idx)
                .map(|(_, _, ob)| design(ob.top() - vp.top()))
                .reduce(f32::min)
                .unwrap_or(0.0);
            visible_msgs.push((id.msg_idx, top));
        }
    }
    visible_msgs.sort_by(|a, b| a.1.total_cmp(&b.1));
    visible_msgs
}

fn tag_y(ws: &Ws, idx: usize) -> Option<f32> {
    let a = ws.group_chats.active_room.as_ref()?;
    let vp = a.scroll.handle().bounds();
    a.selection
        .debug_block_bounds()
        .into_iter()
        .filter(|(id, _, _)| id.msg_idx == idx)
        .map(|(_, _, b)| design(b.top() - vp.top()))
        .reduce(f32::min)
}

fn rsnap(ws: &Ws) -> (Option<usize>, f32, f32, f32, usize, bool, f32) {
    let a = ws.group_chats.active_room.as_ref().unwrap();
    let tags = vis_tags(ws);
    let first = tags.first().map(|x| x.0);
    let y = tags.first().map_or(-9999.0, |x| x.1);
    let max_y = design(a.scroll.handle().max_offset().y);
    let gap = max_y + design(a.scroll.handle().offset().y);
    let fol = a.scroll.is_following();
    let vp_w = design(a.scroll.handle().bounds().size.width);
    (first, y, gap, max_y, tags.len(), fol, vp_w)
}

fn pos_room(win: WindowHandle<Ws>, vcx: &mut VisualTestContext, pos: &str) {
    upd(win, vcx, |ws, cx| {
        let a = ws.group_chats.active_room.as_ref().unwrap();
        let max_y = design(a.scroll.handle().max_offset().y).max(0.0);
        match pos {
            "top" => a.scroll.restore_offset(px(0.0), false),
            "mid" => a.scroll.restore_offset(px(-(max_y * 0.50).round()), false),
            "near_end" => a
                .scroll
                .restore_offset(px(-(max_y - 400.0).max(0.0)), false),
            "follow_end" => a.scroll.to_end(),
            _ => unreachable!(),
        }
        cx.notify();
    });
    for _ in 0..3 {
        draw(win, vcx);
    }
}

fn assert_rstep(
    win: WindowHandle<Ws>,
    vcx: &mut VisualTestContext,
    label: &str,
    is_f: bool,
    act: impl FnOnce(WindowHandle<Ws>, &mut VisualTestContext),
) {
    let (r0, y0, gap0, max0, _, fol0, w0_vp) = win.read_with(vcx, |ws, _| rsnap(ws)).unwrap();
    let wk0 = work::so_far();
    act(win, vcx);
    draw(win, vcx);
    let (r1, y1, gap1, max1, vb1, fol1, w1_vp) = win.read_with(vcx, |ws, _| rsnap(ws)).unwrap();
    let ay1 = r0.and_then(|i| win.read_with(vcx, |ws, _| tag_y(ws, i)).unwrap());
    let wk1 = work::so_far();
    draw(win, vcx);
    draw(win, vcx);
    let (rs, ys, gaps, maxs, vbs, fols, _) = win.read_with(vcx, |ws, _| rsnap(ws)).unwrap();
    let ays = r0.and_then(|i| win.read_with(vcx, |ws, _| tag_y(ws, i)).unwrap());
    let f1_rows = wk1.rows_built - wk0.rows_built;
    let tot_rows = work::so_far().rows_built - wk0.rows_built;
    assert!(vb1 > 0 && vbs > 0, "{label}: empty frame vb={vb1}/{vbs}");
    assert!(f1_rows <= 160, "{label}: unbounded f1_rows={f1_rows}");
    let (clen, cbytes) = win
        .read_with(vcx, |ws, _| {
            let m = &ws.group_chats.active_room.as_ref().unwrap().metrics;
            (m.width_cache_len(), m.width_cache_bytes())
        })
        .unwrap();
    assert!(clen <= MAX_CACHE_ENTRIES && cbytes <= MAX_CACHE_BYTES);
    if is_f {
        println!(
            "RH_R {label}: w={w0_vp:.0}->{w1_vp:.0} fol={fol0}->{fol1}->{fols} gap={gap0:.1}->{gap1:.1}->{gaps:.1} vb={vb1}/{vbs} f1_rows={f1_rows} tot_rows={tot_rows} max={max0:.0}->{max1:.0}->{maxs:.0}"
        );
        assert!(
            fol1 && fols && gap1.abs() <= TOL_PX && gaps.abs() <= TOL_PX,
            "{label}: follow lost end fol={fol1}->{fols} gap={gap1}->{gaps}"
        );
    } else {
        let dy1 = ay1.map_or(99999.0, |v| v - y0);
        let dys = ays.map_or(99999.0, |v| v - y0);
        let corr = ay1.zip(ays).map_or((ys - y1).abs(), |(a, b)| (b - a).abs());
        println!(
            "RH_R {label}: w={w0_vp:.0}->{w1_vp:.0} r={r0:?}->{r1:?}->{rs:?} y0={y0:.1} dy={dy1:.1}/{dys:.1} corr={corr:.1} vb={vb1}/{vbs} f1_rows={f1_rows} tot_rows={tot_rows} max={max0:.0}->{max1:.0}->{maxs:.0}"
        );
        assert!(
            dy1.abs() <= TOL_PX && dys.abs() <= TOL_PX && corr <= TOL_PX,
            "{label}: anchor drifted r0={r0:?} y0={y0:.1} dy={dy1:.1}/{dys:.1} corr={corr:.1}"
        );
    }
}

#[gpui::test]
fn resize_hold_room_2000_all_triggers_and_drag(cx: &mut TestAppContext) {
    let _live = Live::on();
    scale::set_interface_scale(1.0);
    scale::set_chat_text_percent(DEFAULT_CHAT_TEXT_PERCENT);
    let events: Vec<Value> = (0..2000).map(mixed_ev).collect();
    let (win, mut vcx, _rx) = room(cx, json!({ "running": true }), Value::Array(events));
    vcx.simulate_window_resize(win.into(), size(px(1200.0), px(800.0)));
    upd(win, &mut vcx, |ws, cx| {
        ws.shell.sidebar_open = false;
        cx.notify();
    });
    for _ in 0..3 {
        draw(win, &mut vcx);
    }

    for pos in ["top", "mid", "near_end", "follow_end"] {
        let is_f = pos == "follow_end";
        scale::set_chat_text_percent(100);
        vcx.simulate_window_resize(win.into(), size(px(1200.0), px(800.0)));
        win.update(&mut vcx, |ws, w, cx| {
            ws.shell.sidebar_open = false;
            right_panel::close(ws, Tool::Files, w, cx);
            cx.notify();
        })
        .unwrap();
        for _ in 0..3 {
            draw(win, &mut vcx);
        }
        pos_room(win, &mut vcx, pos);

        assert_rstep(
            win,
            &mut vcx,
            &format!("r2k {pos} win_1200->720"),
            is_f,
            |w, v| {
                v.simulate_window_resize(w.into(), size(px(720.0), px(800.0)));
                upd(w, v, |_, cx| cx.notify());
            },
        );
        assert_rstep(
            win,
            &mut vcx,
            &format!("r2k {pos} win_720->1200"),
            is_f,
            |w, v| {
                v.simulate_window_resize(w.into(), size(px(1200.0), px(800.0)));
                upd(w, v, |_, cx| cx.notify());
            },
        );
        vcx.simulate_window_resize(win.into(), size(px(1050.0), px(800.0)));
        for _ in 0..3 {
            draw(win, &mut vcx);
        }
        pos_room(win, &mut vcx, pos);
        assert_rstep(
            win,
            &mut vcx,
            &format!("r2k {pos} rpanel_open"),
            is_f,
            |w, v| {
                w.update(v, |ws, win, cx| {
                    right_panel::open(ws, Tool::Files, win, cx);
                    cx.notify();
                })
                .unwrap();
            },
        );
        assert_rstep(
            win,
            &mut vcx,
            &format!("r2k {pos} rpanel_close"),
            is_f,
            |w, v| {
                w.update(v, |ws, win, cx| {
                    right_panel::close(ws, Tool::Files, win, cx);
                    cx.notify();
                })
                .unwrap();
            },
        );
        assert_rstep(
            win,
            &mut vcx,
            &format!("r2k {pos} sidebar_open"),
            is_f,
            |w, v| {
                upd(w, v, |ws, cx| {
                    ws.shell.sidebar_open = true;
                    cx.notify();
                });
            },
        );
        assert_rstep(
            win,
            &mut vcx,
            &format!("r2k {pos} sidebar_close"),
            is_f,
            |w, v| {
                upd(w, v, |ws, cx| {
                    ws.shell.sidebar_open = false;
                    cx.notify();
                });
            },
        );
        let max_before_text = win.read_with(&vcx, |ws, _| rsnap(ws).3).unwrap();
        assert_rstep(
            win,
            &mut vcx,
            &format!("r2k {pos} text_100->150"),
            is_f,
            |w, v| {
                assert!(scale::set_chat_text_percent(150));
                upd(w, v, |_, cx| cx.notify());
            },
        );
        let max_after_text = win.read_with(&vcx, |ws, _| rsnap(ws).3).unwrap();
        assert!(
            max_after_text > max_before_text,
            "room ignored chat_text_percent 100->150"
        );
        assert_rstep(
            win,
            &mut vcx,
            &format!("r2k {pos} text_150->100"),
            is_f,
            |w, v| {
                scale::set_chat_text_percent(100);
                upd(w, v, |_, cx| cx.notify());
            },
        );
    }

    // 20-step edge drag on room at top, mid, near_end, follow_end.
    for pos in ["top", "mid", "near_end", "follow_end"] {
        let is_f = pos == "follow_end";
        vcx.simulate_window_resize(win.into(), size(px(1200.0), px(800.0)));
        for _ in 0..3 {
            draw(win, &mut vcx);
        }
        pos_room(win, &mut vcx, pos);
        let (r0, y0, _, _, _, _, _) = win.read_with(&vcx, |ws, _| rsnap(ws)).unwrap();
        let mut tot_rows = 0u64;
        let mut max_rows = 0u64;
        let mut max_dy = 0.0f32;
        let mut empty = 0usize;
        let t0 = Instant::now();
        for step in 1..=20 {
            let nw = 1200.0 - (step as f32) * 24.0;
            let wk0 = work::so_far();
            vcx.simulate_window_resize(win.into(), size(px(nw), px(800.0)));
            upd(win, &mut vcx, |_, cx| cx.notify());
            draw(win, &mut vcx);
            let rb = work::so_far().rows_built - wk0.rows_built;
            tot_rows += rb;
            max_rows = max_rows.max(rb);
            let (_, _, _, _, vb, _, _) = win.read_with(&vcx, |ws, _| rsnap(ws)).unwrap();
            if vb == 0 {
                empty += 1;
            }
            if !is_f && let Some(a) = r0 {
                let dy = win
                    .read_with(&vcx, |ws, _| tag_y(ws, a))
                    .unwrap()
                    .map_or(99999.0, |v| (v - y0).abs());
                max_dy = max_dy.max(dy);
            }
        }
        let gap = win.read_with(&vcx, |ws, _| rsnap(ws).2).unwrap();
        println!(
            "RH_R2K {pos} drag20: ms={:.1} tot_rows={tot_rows} max_rows={max_rows} max_dy={max_dy:.1} empty={empty} gap={gap:.1}",
            t0.elapsed().as_secs_f64() * 1000.0
        );
        assert_eq!(empty, 0, "{pos}: empty frame");
        assert!(max_rows <= 160, "{pos}: max_rows={max_rows}");
        if is_f {
            assert!(gap.abs() <= TOL_PX, "follow_end drag20 gap={gap}");
        } else {
            assert!(max_dy <= TOL_PX, "{pos} drag20 max_dy={max_dy}");
        }
    }

    // Active selection + arriving message during resize at mid.
    vcx.simulate_window_resize(win.into(), size(px(1200.0), px(800.0)));
    for _ in 0..3 {
        draw(win, &mut vcx);
    }
    pos_room(win, &mut vcx, "mid");
    let none = Modifiers::none();
    vcx.simulate_mouse_move(point(px(280.0), px(220.0)), None, none);
    vcx.simulate_mouse_down(point(px(280.0), px(220.0)), MouseButton::Left, none);
    vcx.simulate_mouse_move(point(px(620.0), px(380.0)), Some(MouseButton::Left), none);
    vcx.simulate_mouse_up(point(px(620.0), px(380.0)), MouseButton::Left, none);
    draw(win, &mut vcx);
    let sel0 = win
        .read_with(&vcx, |ws, _| {
            let a = ws.group_chats.active_room.as_ref().unwrap();
            with_selection_messages(a, |m| a.selection.selected_text(m))
        })
        .unwrap();
    assert!(!sel0.is_empty());
    assert_rstep(
        win,
        &mut vcx,
        "r2k mid sel+arrive_1200->720",
        false,
        |w, v| {
            v.simulate_window_resize(w.into(), size(px(720.0), px(800.0)));
            let ev: CanonicalRoomEvent = serde_json::from_value(mixed_ev(2000)).unwrap();
            upd(w, v, |ws, cx| {
                let a = ws.group_chats.active_room.as_mut().unwrap();
                a.events.push(ev);
                a.last_seq = 2001;
                cx.notify();
            });
        },
    );
    let sel1 = win
        .read_with(&vcx, |ws, _| {
            let a = ws.group_chats.active_room.as_ref().unwrap();
            with_selection_messages(a, |m| a.selection.selected_text(m))
        })
        .unwrap();
    assert_eq!(sel0, sel1, "room selection changed during resize");
    scale::set_chat_text_percent(DEFAULT_CHAT_TEXT_PERCENT);
}
