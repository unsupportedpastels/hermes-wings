//! Mounted GPUI tests for parity13b Finding 7 (per-tool `tool.progress`, coalescing, and
//! in-place per-row label repaint without rebuilding the cached chat pane).

use gpui::{VisualTestContext, px, size};
use serde_json::json;
use wings_protocol::api::Event;

use super::{Hidden, Pump, TestAppContext, Visible, Win, event, since, tick, work};
use crate::live_client::stream_gate::Batch;

fn progress_ev(session: &str, tool_id: &str, percent: Option<u64>, message: Option<&str>) -> Event {
    event(
        session,
        "tool.progress",
        json!({
            "tool_id": tool_id,
            "percent": percent,
            "message": message,
        }),
    )
}

fn slot_text(win: Win, cx: &TestAppContext, call_id: &str) -> Option<String> {
    win.read_with(cx, |ws, cx| {
        ws.workspace
            .transcript
            .tool_progress_slots
            .iter()
            .find(|(id, _)| id.as_str() == call_id || id.starts_with(&format!("{call_id}:")))
            .map(|(_, e)| e.read(cx).text().to_owned())
    })
    .unwrap()
}

fn slot_renders(win: Win, cx: &TestAppContext, call_id: &str) -> usize {
    win.read_with(cx, |ws, cx| {
        ws.workspace
            .transcript
            .tool_progress_slots
            .iter()
            .find(|(id, _)| id.as_str() == call_id || id.starts_with(&format!("{call_id}:")))
            .map_or(0, |(_, e)| e.read(cx).render_count())
    })
    .unwrap()
}

fn slot_count(win: Win, cx: &TestAppContext) -> usize {
    win.read_with(cx, |ws, _| {
        ws.workspace.transcript.tool_progress_slots.len()
    })
    .unwrap()
}

fn draw(win: Win, cx: &mut TestAppContext) {
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    vcx.refresh().unwrap();
    vcx.run_until_parked();
}

#[gpui::test]
fn toolmodel_p07_app_parallel_progress_coalesces_and_updates_in_place(cx: &mut TestAppContext) {
    assert_eq!(
        Batch::of(&[progress_ev("a", "c1", Some(10), Some("hi"))]),
        Batch::ToolProgress
    );
    let p = Pump::new(cx);
    // Size the visible window so tool rows paint with realistic bounds.
    cx.simulate_window_resize(p.a.into(), size(px(1200.0), px(800.0)));
    cx.run_until_parked();

    // Start a turn with two running tools in parallel.
    p.send(
        cx,
        [
            event("a", "message.start", json!({})),
            event(
                "a",
                "tool.start",
                json!({"tool_id": "c1", "name": "mcp_mesh", "arguments": {}}),
            ),
            event(
                "a",
                "tool.start",
                json!({"tool_id": "c2", "name": "mcp_fetch", "arguments": {}}),
            ),
        ],
    );
    // Also populate session "b" in the hidden window with one running tool.
    p.send(
        cx,
        [
            event("b", "message.start", json!({})),
            event(
                "b",
                "tool.start",
                json!({"tool_id": "c9", "name": "mcp_sync", "arguments": {}}),
            ),
        ],
    );
    draw(p.a, cx);
    assert_eq!(slot_count(p.a, cx), 0);

    // First progress event for each tool (None -> Some) is coalesced onto the 250 ms slot.
    let w0 = work(p.a, cx);
    p.send(
        cx,
        [
            progress_ev("a", "c1", Some(42), Some("refining mesh")),
            progress_ev("a", "c2", Some(80), Some("Downloading")),
        ],
    );
    // Must not sync synchronously inside the 250 ms PROGRESS gate.
    assert_eq!(
        since(p.a, cx, w0)[2],
        0,
        "first progress burst should wait for 250 ms gate"
    );
    assert_eq!(slot_count(p.a, cx), 0);

    // Advance past the 250 ms snapped gate and draw.
    tick(cx, 320);
    draw(p.a, cx);
    assert_eq!(
        slot_text(p.a, cx, "c1").as_deref(),
        Some("42% \u{00b7} refining mesh")
    );
    assert_eq!(
        slot_text(p.a, cx, "c2").as_deref(),
        Some("80% \u{00b7} Downloading")
    );
    assert_eq!(slot_count(p.a, cx), 2);

    // Verify rendered label bounds exist and stay within Desktop max-w-64 (256 px).
    {
        let mut vcx = VisualTestContext::from_window(p.a.into(), cx);
        vcx.refresh().unwrap();
        vcx.run_until_parked();
        let b1 = vcx
            .debug_bounds("transcript-tool-progress-c1")
            .or_else(|| vcx.debug_bounds("transcript-tool-progress-c1:0"))
            .expect("c1 progress label must paint");
        assert!(b1.size.width > px(0.0) && b1.size.height > px(0.0));
        assert!(b1.size.width <= px(257.0), "width={:?}", b1.size.width);
    }

    // Quiet baseline over 330 ms with zero tool.progress events (no background sync expected).
    let q0 = wings_ui::work::so_far();
    tick(cx, 330);
    let q1 = wings_ui::work::so_far();
    eprintln!(
        "P07_COUNTS quiet_330ms: chat_builds={} rows_built={} window={}",
        q1.chat_builds - q0.chat_builds,
        q1.rows_built - q0.rows_built,
        q1.window_builds - q0.window_builds,
    );

    // Burst 50 rapid tool.progress events for c1 spaced 1 ms apart (total 50 ms).
    // All 50 coalesce into a single 250 ms wake; the fast path updates c1's slot entity without
    // running sync_from_client_inner, bumping messages.revision(), or rebuilding sidebar/status bar.
    // On stock GPUI 0.3.0, notifying a nested view inside `.cached()` Pane runs 1 chat pane draw
    // (visible windowed rows only) per coalesced wake instead of 50.
    let ui0 = wings_ui::work::so_far();
    let rev0 =
        p.a.read_with(cx, |ws, _| ws.workspace.transcript.messages.revision())
            .unwrap();
    let p0 = work(p.a, cx);
    let r1_0 = slot_renders(p.a, cx, "c1");
    let r2_0 = slot_renders(p.a, cx, "c2");
    for step in 1..=50u64 {
        let msg = format!("step {step}");
        p.send(cx, [progress_ev("a", "c1", Some(step), Some(&msg))]);
        tick(cx, 1);
    }
    let ui_mid = wings_ui::work::so_far();
    assert_eq!(
        slot_renders(p.a, cx, "c1") - r1_0,
        0,
        "burst inside 50 ms should still be coalesced"
    );
    assert_eq!(ui_mid.chat_builds - ui0.chat_builds, 0);

    // Advance past the 250 ms snapped gate (staying below 1 s timer tick).
    tick(cx, 280);
    let ui1 = wings_ui::work::so_far();
    let rev1 =
        p.a.read_with(cx, |ws, _| ws.workspace.transcript.messages.revision())
            .unwrap();
    let p1 = since(p.a, cx, p0);
    let r1_d = slot_renders(p.a, cx, "c1") - r1_0;
    let r2_d = slot_renders(p.a, cx, "c2") - r2_0;
    eprintln!(
        "P07_COUNTS burst50_in_place: arms={} wakes={} chat_builds={} rows_built={} rows_projected={} parses={} sidebar={} status={} window={} syncs={} r1={} r2={}",
        p1[0],
        p1[1],
        ui1.chat_builds - ui0.chat_builds,
        ui1.rows_built - ui0.rows_built,
        ui1.rows_projected - ui0.rows_projected,
        ui1.parses - ui0.parses,
        ui1.sidebar_builds - ui0.sidebar_builds,
        ui1.status_bar_builds - ui0.status_bar_builds,
        ui1.window_builds - ui0.window_builds,
        p1[2],
        r1_d,
        r2_d,
    );
    assert_eq!(
        slot_text(p.a, cx, "c1").as_deref(),
        Some("50% \u{00b7} step 50")
    );
    assert_eq!(
        slot_text(p.a, cx, "c2").as_deref(),
        Some("80% \u{00b7} Downloading")
    );
    assert_eq!(
        p1[0], 1,
        "50 rapid events must arm 1 coalesced 250 ms timer"
    );
    assert_eq!(p1[1], 1, "50 rapid events must fire 1 coalesced wake");
    assert_eq!(
        ui1.chat_builds - ui0.chat_builds,
        1,
        "at most 1 visible-pane draw per 250 ms wake"
    );
    assert_eq!(
        ui1.rows_projected - ui0.rows_projected,
        0,
        "must not re-project rows"
    );
    assert_eq!(rev1, rev0, "must not bump messages.revision()");
    assert_eq!(ui1.sidebar_builds - ui0.sidebar_builds, 0);
    assert_eq!(ui1.status_bar_builds - ui0.status_bar_builds, 0);
    assert_eq!(p1[2], 0, "must not run full sync_from_client");
    assert_eq!(
        r1_d, 1,
        "c1 label renders once for the coalesced 50-event burst"
    );
    assert_eq!(r2_d, 1, "c2 label renders once with the single pane draw");

    // Duplicate progress update triggers zero renders and zero chat builds.
    let ui_dup0 = wings_ui::work::so_far();
    let r1_dup0 = slot_renders(p.a, cx, "c1");
    p.send(cx, [progress_ev("a", "c1", Some(50), Some("step 50"))]);
    tick(cx, 320);
    let ui_dup1 = wings_ui::work::so_far();
    assert_eq!(slot_renders(p.a, cx, "c1") - r1_dup0, 0);
    assert_eq!(ui_dup1.chat_builds - ui_dup0.chat_builds, 0);

    // Hidden window does not mount slots or rebuild while hidden, and catches up when revealed.
    let hb0 = work(p.b, cx);
    for step in 1..=10u64 {
        p.send(cx, [progress_ev("b", "c9", Some(step * 10), Some("bg"))]);
    }
    tick(cx, 320);
    assert_eq!(since(p.b, cx, hb0)[2], 0);
    assert_eq!(slot_count(p.b, cx), 0);
    cx.simulate_window_visibility_change(p.b.into(), Visible);
    cx.run_until_parked();
    assert_eq!(
        slot_text(p.b, cx, "c9").as_deref(),
        Some("100% \u{00b7} bg")
    );
    cx.simulate_window_visibility_change(p.b.into(), Hidden);

    // Completing c1 removes only c1's slot; message.complete removes c2's slot.
    p.send(
        cx,
        [event(
            "a",
            "tool.complete",
            json!({"tool_id": "c1", "name": "mcp_mesh", "result": "ok"}),
        )],
    );
    assert_eq!(slot_text(p.a, cx, "c1"), None);
    assert_eq!(
        slot_text(p.a, cx, "c2").as_deref(),
        Some("80% \u{00b7} Downloading")
    );
    p.send(
        cx,
        [event("a", "message.complete", json!({"text": "done"}))],
    );
    assert_eq!(slot_count(p.a, cx), 0);
}

#[gpui::test]
fn int14_s4_tool_progress_updates_two_visible_windows_on_same_chat(cx: &mut TestAppContext) {
    let p = Pump::new(cx);
    cx.simulate_window_resize(p.a.into(), size(px(1200.0), px(800.0)));
    cx.simulate_window_resize(p.b.into(), size(px(1200.0), px(800.0)));
    cx.simulate_window_visibility_change(p.b.into(), Visible);
    // Point both windows at the same shared chat tab ("a", view_id 11).
    p.b.update(cx, |ws, w, cx| {
        cx.global_mut::<super::Pcg>().0.select(0);
        ws.live.multi_window_pinned = false;
        ws.live.last_timeline_rev = None;
        ws.live.last_projection_key = None;
        ws.sync_from_client_inner(w, cx, false);
        ws.live.multi_window_pinned = true;
    })
    .unwrap();
    draw(p.a, cx);
    draw(p.b, cx);
    assert_eq!(
        p.a.read_with(cx, |ws, _| ws.live.last_timeline_rev.map(|x| x.0))
            .unwrap(),
        Some(11)
    );
    assert_eq!(
        p.b.read_with(cx, |ws, _| ws.live.last_timeline_rev.map(|x| x.0))
            .unwrap(),
        Some(11)
    );

    p.send(
        cx,
        [
            event("a", "message.start", json!({})),
            event(
                "a",
                "tool.start",
                json!({"tool_id": "c1", "name": "mcp_mesh", "arguments": {}}),
            ),
        ],
    );
    p.send(cx, [progress_ev("a", "c1", Some(10), Some("step 10"))]);
    p.send(cx, [progress_ev("a", "c1", Some(50), Some("step 50"))]);
    tick(cx, 320);
    assert_eq!(
        slot_text(p.a, cx, "c1").as_deref(),
        Some("50% \u{00b7} step 50")
    );
    assert_eq!(
        slot_text(p.b, cx, "c1").as_deref(),
        Some("50% \u{00b7} step 50")
    );

    // Subsequent in-place updates reach both visible windows without full syncs.
    let (sa0, sb0) = (work(p.a, cx), work(p.b, cx));
    for step in 51..=80u64 {
        p.send(
            cx,
            [progress_ev(
                "a",
                "c1",
                Some(step),
                Some(&format!("step {step}")),
            )],
        );
    }
    tick(cx, 320);
    assert_eq!(
        slot_text(p.a, cx, "c1").as_deref(),
        Some("80% \u{00b7} step 80")
    );
    assert_eq!(
        slot_text(p.b, cx, "c1").as_deref(),
        Some("80% \u{00b7} step 80")
    );
    assert_eq!(
        since(p.a, cx, sa0)[2],
        0,
        "w1 should update tool.progress in place"
    );
    assert_eq!(
        since(p.b, cx, sb0)[2],
        0,
        "w2 should update tool.progress in place"
    );

    // Completing removes the slot from both windows.
    p.send(
        cx,
        [event(
            "a",
            "tool.complete",
            json!({"tool_id": "c1", "name": "mcp_mesh", "result": "ok"}),
        )],
    );
    assert_eq!(slot_count(p.a, cx), 0);
    assert_eq!(slot_count(p.b, cx), 0);
}
