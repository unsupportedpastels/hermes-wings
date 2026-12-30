//! Headless GPUI tests proving quoted originals land visible and selectable beneath a pinned prompt.
use super::*;
use crate::workspace::tl::navigation;
use gpui::{Bounds, MouseButton, Pixels, ScrollDelta, ScrollEvent, ScrollSource, TouchPhase};
use wings_transcript::model::{MessageRole, TranscriptMessage};
use wings_ui::scale::design;

#[path = "timeline_sticky_jump_edges_tests.rs"]
mod edges;
#[path = "quote_jump_owner_tests.rs"]
mod owner;

pub(super) fn uq(id: u64) -> String {
    format!("uq-{id:04}-end")
}

pub(super) fn uq_rows(first: u64, n: u64) -> Vec<Value> {
    (first..first + n)
        .map(|id| {
            let role = if id % 2 == 0 { "user" } else { "assistant" };
            json!({"id": id, "role": role, "content": uq(id)})
        })
        .collect()
}

pub(super) fn uq_rows_sized(first: u64, n: u64, lines: usize) -> Vec<Value> {
    let extra: String = (1..lines)
        .map(|k| format!("\n\npadding line {k} synthetic"))
        .collect();
    (first..first + n)
        .map(|id| {
            let role = if id % 2 == 0 { "user" } else { "assistant" };
            json!({"id": id, "role": role, "content": format!("{}{extra}", uq(id))})
        })
        .collect()
}

pub(super) fn frames(v: &mut VisualTestContext, count: usize) {
    for _ in 0..count {
        v.executor().advance_clock(Duration::from_millis(16));
        draw(v);
    }
}

pub(super) fn wheel(w: Win, v: &mut VisualTestContext, dy: f32) {
    let position = w
        .read_with(v, |ws, _| ws.transcript_scroll.bounds().center())
        .unwrap();
    v.simulate_event(ScrollEvent {
        position,
        delta: ScrollDelta::Pixels(point(px(0.), px(dy))),
        modifiers: Modifiers::none(),
        touch_phase: TouchPhase::Moved,
        source: ScrollSource::Pointer,
    });
    draw(v);
}

pub(super) fn open_live_with_tail(
    cx: &mut TestAppContext,
    tail: Vec<Value>,
    total: u64,
    win_size: (f32, f32),
) -> (TcpListener, Win, VisualTestContext, Commands) {
    open_live_with_agents(cx, tail, total, win_size, None)
}

/// `agents` answers the agent list the client asks for when it connects.
pub(super) fn open_live_with_agents(
    cx: &mut TestAppContext,
    tail: Vec<Value>,
    total: u64,
    win_size: (f32, f32),
    agents: Option<Value>,
) -> (TcpListener, Win, VisualTestContext, Commands) {
    install_test_guards();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    c.connect(Connection {
        url: format!("http://{}", listener.local_addr().unwrap()),
        profile: PROFILE.into(),
        token: "synthetic-token".into(),
        ..Default::default()
    });
    c.event(Event::Connecting(String::new()));
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({"type":"gateway.ready","payload":{
            "session_authority":true,"resumed_handshake":true
        }}),
    });
    c.event(Event::Connected);
    c.list_settled = true;
    c.resume_last_session = Some(false);
    let asked = drain_rpcs(&mut rx);
    if let Some(agents) = agents {
        let list = asked.iter().find(|r| r.1 == "profiles.list");
        let id = list.expect("agent list").0;
        let result = Ok(agents);
        c.event(Event::Result { id, result });
        drain_rpcs(&mut rx);
    }
    c.open_session_in_place(SID);
    let (id, _, _) = drain_rpcs(&mut rx)
        .into_iter()
        .find(|(_, m, _)| m == "session.resume")
        .expect("resume");
    let has_more = total > tail.len() as u64;
    let resumed = json!({
        "session_id":"rt:chat-history","stored_session_id":SID,"profile":PROFILE,
        "subscription_id":"sub","replay_epoch":"ep","last_sequence":1,"revision":1,
        "execution_generation":1,"message_count":total,"messages":[],
        "messages_omitted":true,"running":false
    });
    c.event(Event::Result {
        id,
        result: Ok(resumed),
    });
    let (wtx, wait) = std::sync::mpsc::channel();
    c.poll_history(move || {
        let _ = wtx.send(());
    });
    let returned = tail.len();
    let page = if has_more {
        json!({"limit":returned,"returned":returned,"order":"latest","has_more":true,"next_cursor":"before"})
    } else {
        json!({"limit":returned,"returned":returned,"order":"latest","has_more":false})
    };
    answer(
        take(&listener, "/chat-history/messages?"),
        json!({"session_id":SID,"profile":PROFILE,"messages":tail,"pagination":page}),
    );
    wait.recv_timeout(Duration::from_secs(5)).unwrap();
    c.poll_history(|| {});
    let opts = RuntimeOptions::default();
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        cx.set_global(Pcg(c));
    });
    let win = cx.open_window(size(px(win_size.0), px(win_size.1)), |_, cx| {
        WingsWorkspace::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Connected,
            opts.clone(),
            cx,
        )
    });
    let mut v = VisualTestContext::from_window(win.into(), cx);
    v.background_executor.allow_parking();
    win.update(&mut v, |ws, w, cx| {
        w.activate_window();
        ws.project_client_now(cx);
        crate::live_client::live_pump::sync_for_window(ws, w, cx, false);
        cx.notify();
    })
    .unwrap();
    draw(&mut v);
    draw(&mut v);
    drain_rpcs(&mut rx);
    assert!(listener.accept().is_err());
    (listener, win, v, rx)
}

pub(super) fn set_unpinned(w: Win, v: &mut VisualTestContext, unpinned: bool) {
    w.update(v, |ws, _, cx| {
        ws.workspace.transcript.prompt_ui.unpinned = unpinned;
        ws.workspace.transcript.refresh_facts();
        cx.notify();
    })
    .unwrap();
    draw(v);
}

pub(super) fn is_opaque_solid(bg: &gpui::Background) -> bool {
    let text = format!("{bg:?}");
    let Some(rest) = text.strip_prefix("Solid(") else {
        return false;
    };
    rest.rsplit_once("a:")
        .and_then(|(_, tail)| {
            tail.trim()
                .trim_end_matches(|c: char| !c.is_ascii_digit() && c != '.')
                .parse::<f32>()
                .ok()
        })
        .is_some_and(|a| a >= 0.99)
}

pub(super) fn sticky_band_bottom(v: &mut VisualTestContext, vp: Bounds<Pixels>) -> Option<Pixels> {
    v.update(|window, _| {
        let scale = window.scale_factor();
        let screen = vp.scale(scale);
        let mut bottom: Option<f32> = None;
        for q in window.painted_quads() {
            let r = q.bounds;
            if is_opaque_solid(&q.background)
                && (r.origin.x.as_f32() - screen.origin.x.as_f32()).abs() <= 1.0
                && (r.origin.y.as_f32() - screen.origin.y.as_f32()).abs() <= 1.0
                && (r.size.width.as_f32() - screen.size.width.as_f32()).abs() <= 1.0
                && r.size.height.as_f32() > 0.0
                && r.size.height.as_f32() < screen.size.height.as_f32()
            {
                let b = r.bottom().as_f32() / scale;
                bottom = Some(bottom.map_or(b, |prev| prev.max(b)));
            }
        }
        bottom.map(px)
    })
}

pub(super) struct TargetCheck {
    pub(super) block: Bounds<Pixels>,
    pub(super) vp: Bounds<Pixels>,
    pub(super) sticky_bottom: Option<Pixels>,
    pub(super) rel_top: f32,
}

pub(super) fn assert_visible_and_selectable(
    w: Win,
    v: &mut VisualTestContext,
    needle: &str,
    expect_sticky: Option<bool>,
    exact_match: bool,
    label: &str,
) -> TargetCheck {
    let (block, vp, rel_top, pulse, msg_id) = w
        .read_with(v, |ws, _| {
            let tr = &ws.workspace.transcript;
            let matches: Vec<_> = tr
                .selection
                .debug_block_bounds()
                .into_iter()
                .filter(|(_, t, _)| t.contains(needle))
                .collect();
            assert_eq!(
                matches.len(),
                1,
                "{label}: expected unique block for {needle:?}, got {}",
                matches.len()
            );
            let msg = tr
                .messages
                .iter()
                .find(|m| m.content.contains(needle))
                .unwrap_or_else(|| panic!("{label}: missing message for {needle:?}"));
            (
                matches[0].2,
                ws.transcript_scroll.bounds(),
                tr.message_tops
                    .borrow()
                    .get(&msg.id)
                    .unwrap_or_else(|| panic!("{label}: missing message_top for {}", msg.id)),
                tr.selection.reply_highlight_target().map(|s| s.to_string()),
                msg.id.clone(),
            )
        })
        .unwrap();
    assert_eq!(pulse.as_deref(), Some(msg_id.as_str()), "{label}: pulse");
    let sticky_bottom = sticky_band_bottom(v, vp);
    if let Some(want) = expect_sticky {
        assert_eq!(
            sticky_bottom.is_some(),
            want,
            "{label}: sticky band presence (sticky_bottom={sticky_bottom:?}, vp={vp:?})"
        );
    }
    let min_y = sticky_bottom.unwrap_or(vp.origin.y);
    assert!(
        design(block.origin.y) >= design(min_y) - 0.5,
        "{label}: target top {:?} occluded above {:?} (vp={vp:?}, rel_top={rel_top})",
        block.origin.y,
        min_y
    );
    let drag_y = block.origin.y + px(design(block.size.height).min(18.0) * 0.5);
    assert!(
        design(drag_y) >= design(min_y) && design(drag_y) < design(vp.bottom()),
        "{label}: drag_y={drag_y:?} outside [{min_y:?}, {:?})",
        vp.bottom()
    );
    let start = point(block.origin.x + px(1.0), drag_y);
    let end = point(block.right() + px(3.0), drag_y);
    v.simulate_mouse_move(start, None, Modifiers::none());
    v.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    v.simulate_mouse_move(end, Some(MouseButton::Left), Modifiers::none());
    v.simulate_mouse_up(end, MouseButton::Left, Modifiers::none());
    draw(v);
    let selected = w
        .read_with(v, |ws, _| {
            let tr = &ws.workspace.transcript;
            tr.selection.selected_text(&tr.messages)
        })
        .unwrap();
    if exact_match {
        assert_eq!(selected, needle, "{label}: drag selection");
    } else {
        assert!(
            selected.contains(needle),
            "{label}: drag selection {selected:?} missing {needle:?}"
        );
    }
    TargetCheck {
        block,
        vp,
        sticky_bottom,
        rel_top,
    }
}

pub(super) fn click_quote_header_and_load_whole(
    l: &TcpListener,
    w: Win,
    v: &mut VisualTestContext,
    full: &[Value],
) {
    let at = v.debug_bounds(HEADER).expect("quote header").center();
    v.simulate_click(at, Modifiers::none());
    v.run_until_parked();
    let (tx, wait) = std::sync::mpsc::channel();
    w.update(v, |_, _, cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        assert!(c.history.is_reading_whole());
        c.poll_history(move || {
            let _ = tx.send(());
        });
    })
    .unwrap();
    let socket = take(l, "before_cursor=before");
    answer(
        socket,
        json!({"session_id":SID,"profile":PROFILE,"messages":full,
            "pagination":{"limit":500,"returned":full.len(),"order":"latest","has_more":false}}),
    );
    wait.recv_timeout(Duration::from_secs(5)).unwrap();
    w.update(v, |ws, win, cx| {
        cx.global_mut::<Pcg>().0.poll_history(|| {});
        crate::live_client::live_pump::sync_for_window(ws, win, cx, false);
        cx.notify();
    })
    .unwrap();
    frames(v, 16);
}

pub(super) fn return_via_latest(
    l: &TcpListener,
    w: Win,
    v: &mut VisualTestContext,
    rx: &mut Commands,
    expected_last: &str,
) {
    w.update(v, |ws, _, cx| {
        ws.workspace.transcript.selection.clear();
        cx.notify();
    })
    .unwrap();
    draw(v);
    let at = v.debug_bounds(LATEST).expect("Latest pill").center();
    v.simulate_click(at, Modifiers::none());
    frames(v, 4);
    w.read_with(v, |ws, _| {
        assert!(!navigation::historical(ws));
        assert!(ws.transcript_follow.can_auto_follow());
        assert_eq!(
            ws.workspace.transcript.messages.last().unwrap().content,
            expected_last
        );
    })
    .unwrap();
    assert!(v.debug_bounds(LATEST).is_none());
    assert!(drain_rpcs(rx).is_empty() && l.accept().is_err());
}

#[gpui::test]
fn pinned_live_and_history_quote_clears_sticky_band_and_selects(cx: &mut TestAppContext) {
    // 1. Live tail -> whole-history fetch to row 7 (index 1, right after user row 6).
    let mut tail = uq_rows(1000, 30);
    tail[28]["display_metadata"] =
        json!({"reply_to":{"author":"assistant","row_id":7,"excerpt":uq(7)}});
    let (l, w, mut v, mut rx) = open_live_with_tail(cx, tail, 152, (1280., 640.));
    let full = uq_rows(6, 122);
    click_quote_header_and_load_whole(&l, w, &mut v, &full);
    assert_visible_and_selectable(w, &mut v, &uq(7), None, true, "live-pinned-row7");
    assert!(drain_rpcs(&mut rx).is_empty() && l.accept().is_err());
    return_via_latest(&l, w, &mut v, &mut rx, &uq(1029));

    // 2. Long detached historical page -> same-page quote jump (0 extra GETs), then Latest.
    let (l2, w2, mut v2, mut rx2) =
        open_live_with_tail(cx, uq_rows(1000, 30), 10000, (1280., 640.));
    let mut page = uq_rows(8, 120);
    page[0]["content"] = json!("turn 8");
    page[118]["display_metadata"] =
        json!({"reply_to":{"author":"assistant","row_id":51,"excerpt":uq(51)}});
    index(&mut v2, &l2);
    click(&mut v2, 2);
    answer(
        take(&l2, "around?row_id=8&"),
        json!({"session_id":SID,"profile":PROFILE,"messages":page,
            "pagination":{"offset":2,"returned":120,"has_older":true,"has_newer":true}}),
    );
    settle(w2, &mut v2, "turn 8");
    drain_rpcs(&mut rx2);
    wheel(w2, &mut v2, -30000.);
    frames(&mut v2, 3);
    let at = v2.debug_bounds(HEADER).expect("same-page header").center();
    v2.simulate_click(at, Modifiers::none());
    frames(&mut v2, 8);
    assert_visible_and_selectable(w2, &mut v2, &uq(51), None, true, "hist-same-page-row51");
    w2.read_with(&v2, |ws, _| assert!(navigation::historical(ws)))
        .unwrap();
    assert!(drain_rpcs(&mut rx2).is_empty() && l2.accept().is_err());
    return_via_latest(&l2, w2, &mut v2, &mut rx2, &uq(1029));
}

#[gpui::test]
fn unpinned_quote_centers_and_selects_without_sticky_band(cx: &mut TestAppContext) {
    let mut tail = uq_rows(1000, 30);
    tail[28]["display_metadata"] =
        json!({"reply_to":{"author":"assistant","row_id":7,"excerpt":uq(7)}});
    let (l, w, mut v, mut rx) = open_live_with_tail(cx, tail, 152, (1280., 640.));
    set_unpinned(w, &mut v, true);
    let mut full = uq_rows(6, 122);
    full[120]["display_metadata"] =
        json!({"reply_to":{"author":"assistant","row_id":51,"excerpt":uq(51)}});
    click_quote_header_and_load_whole(&l, w, &mut v, &full);
    let chk = assert_visible_and_selectable(w, &mut v, &uq(7), Some(false), true, "unpinned-row7");
    assert!(chk.rel_top >= 0.0);

    // Jump to mid-chat row 51 while unpinned: must center inside viewport.
    w.update(&mut v, |ws, win, cx| {
        ws.workspace.transcript.selection.clear();
        ws.handle_transcript_action_in(
            Action::JumpToReply("history-synthetic-reply-row-51".into()),
            win,
            cx,
        );
    })
    .unwrap();
    frames(&mut v, 10);
    let mid = assert_visible_and_selectable(w, &mut v, &uq(51), None, true, "unpinned-row51");
    let vp_mid = design(mid.vp.size.height) * 0.5;
    let blk_mid = design(mid.block.center().y - mid.vp.origin.y);
    assert!(
        (blk_mid - vp_mid).abs() <= 40.0,
        "unpinned mid row expected centered near {vp_mid}, got {blk_mid}"
    );
    assert!(drain_rpcs(&mut rx).is_empty() && l.accept().is_err());
}

#[gpui::test]
fn tall_prompt_and_tall_target_stay_visible_and_selectable(cx: &mut TestAppContext) {
    // A. Multi-message turn: tall clamped prompt u-50, tall intervening reply a-51, short target a-52.
    let mut loaded = LoadedWorkspace::empty(None);
    (loaded.active_profile, loaded.active_session_id) = ("default".into(), Some("tall-1".into()));
    let tall_prompt = (0..12)
        .map(|k| format!("prompt line {k}"))
        .collect::<Vec<_>>()
        .join("\n");
    let tall_reply = (0..28)
        .map(|k| format!("filler reply paragraph {k}"))
        .collect::<Vec<_>>()
        .join("\n\n");
    for i in 0..48usize {
        loaded.transcript.messages.push(TranscriptMessage {
            id: format!("m-{i}"),
            role: if i % 2 == 0 {
                MessageRole::User
            } else {
                MessageRole::Assistant
            },
            content: format!("filler-{i:02}"),
            ..Default::default()
        });
    }
    loaded.transcript.messages.push(TranscriptMessage {
        id: "u-tall".into(),
        role: MessageRole::User,
        content: tall_prompt,
        reply_to: Some(wings_transcript::ReplyTargetPreview {
            message_id: "m-1".into(),
            author: Some("assistant".into()),
            excerpt: "earlier quote".into(),
            unavailable: false,
        }),
        ..Default::default()
    });
    loaded.transcript.messages.push(TranscriptMessage {
        id: "a-mid".into(),
        role: MessageRole::Assistant,
        content: tall_reply.clone(),
        ..Default::default()
    });
    loaded.transcript.messages.push(TranscriptMessage {
        id: "a-short-under-tall".into(),
        role: MessageRole::Assistant,
        content: "uq-under-tall-prompt".into(),
        ..Default::default()
    });
    loaded.transcript.messages.push(TranscriptMessage {
        id: "a-huge".into(),
        role: MessageRole::Assistant,
        content: format!("uq-huge-head\n\n{tall_reply}"),
        ..Default::default()
    });
    for i in 60..80usize {
        loaded.transcript.messages.push(TranscriptMessage {
            id: format!("m-{i}"),
            role: if i % 2 == 0 {
                MessageRole::User
            } else {
                MessageRole::Assistant
            },
            content: format!("tail-{i:02}"),
            ..Default::default()
        });
    }
    loaded.transcript.refresh_facts();
    install_test_guards();
    let opts = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, opts.clone(), None));
    // Tight viewport where pure centering would land behind the clamped sticky prompt.
    let w = cx.open_window(size(px(1000.), px(420.)), |_, cx| {
        WingsWorkspace::from_loaded(loaded, ConnectionMode::Connected, opts.clone(), cx)
    });
    let mut v = VisualTestContext::from_window(w.into(), cx);
    frames(&mut v, 4);

    // Jump to short assistant reply under active tall clamped prompt.
    w.update(&mut v, |ws, win, cx| {
        ws.handle_transcript_action_in(Action::JumpToReply("a-short-under-tall".into()), win, cx);
    })
    .unwrap();
    frames(&mut v, 8);
    assert_visible_and_selectable(
        w,
        &mut v,
        "uq-under-tall-prompt",
        Some(true),
        true,
        "short-under-tall-clamped-prompt",
    );

    // Jump to huge assistant reply (> viewport height): its first line must sit below sticky band.
    w.update(&mut v, |ws, win, cx| {
        ws.workspace.transcript.selection.clear();
        ws.handle_transcript_action_in(Action::JumpToReply("a-huge".into()), win, cx);
    })
    .unwrap();
    frames(&mut v, 8);
    assert_visible_and_selectable(
        w,
        &mut v,
        "uq-huge-head",
        Some(true),
        false,
        "huge-target-under-tall-prompt",
    );

    // A file below the prompt scrolls away. It must not become part of the
    // opaque band or push a short original out of this narrow viewport.
    w.update(&mut v, |ws, _, cx| {
        let tr = &mut ws.workspace.transcript;
        tr.selection.clear();
        tr.messages[48]
            .attachments
            .push(wings_transcript::model::MessageAttachment {
                id: "notes".into(),
                label: "notes.txt".into(),
                ..Default::default()
            });
        tr.refresh_facts();
        cx.notify();
    })
    .unwrap();
    frames(&mut v, 3);
    w.update(&mut v, |ws, win, cx| {
        ws.handle_transcript_action_in(Action::JumpToReply("a-short-under-tall".into()), win, cx);
    })
    .unwrap();
    frames(&mut v, 4);
    let attached = assert_visible_and_selectable(
        w,
        &mut v,
        "uq-under-tall-prompt",
        Some(true),
        true,
        "attachment-below-prompt",
    );
    assert!((attached.block.origin.y - attached.sticky_bottom.unwrap()).abs() <= px(2.0));

    // B. Expanded (`opened`) pinned prompt (~240px) in 1000x520 viewport.
    v.simulate_resize(size(px(1000.), px(560.)));
    w.update(&mut v, |ws, _, cx| {
        ws.workspace.transcript.selection.clear();
        ws.workspace.transcript.messages[48].attachments.clear();
        ws.workspace
            .transcript
            .prompt_ui
            .opened
            .insert("u-tall".into());
        ws.workspace.transcript.refresh_facts();
        cx.notify();
    })
    .unwrap();
    frames(&mut v, 4);
    w.update(&mut v, |ws, win, cx| {
        ws.handle_transcript_action_in(Action::JumpToReply("a-short-under-tall".into()), win, cx);
    })
    .unwrap();
    frames(&mut v, 8);
    let exp = assert_visible_and_selectable(
        w,
        &mut v,
        "uq-under-tall-prompt",
        Some(true),
        true,
        "short-under-expanded-prompt",
    );
    assert!(
        design(exp.sticky_bottom.unwrap() - exp.vp.origin.y) > 130.0,
        "expanded sticky band must exceed 4-line clamp"
    );
}

#[gpui::test]
fn heterogeneous_prepend_heights_settle_below_sticky_band(cx: &mut TestAppContext) {
    // 1. Tall live tail (12 lines/row) -> jump to short prepended row 51.
    let mut tall_tail = uq_rows_sized(1000, 30, 12);
    tall_tail[28]["display_metadata"] =
        json!({"reply_to":{"author":"assistant","row_id":51,"excerpt":uq(51)}});
    let (l, w, mut v, mut rx) = open_live_with_tail(cx, tall_tail, 152, (1280., 640.));
    let short_hist = uq_rows(6, 122);
    click_quote_header_and_load_whole(&l, w, &mut v, &short_hist);
    assert_visible_and_selectable(w, &mut v, &uq(51), None, true, "short-after-tall-tail");
    assert!(drain_rpcs(&mut rx).is_empty() && l.accept().is_err());

    // 2. Short live tail (1 line/row) -> jump to prepended row 51 preceded by tall rows 48..50.
    let mut short_tail = uq_rows(1000, 30);
    short_tail[28]["display_metadata"] =
        json!({"reply_to":{"author":"assistant","row_id":51,"excerpt":uq(51)}});
    let (l2, w2, mut v2, mut rx2) = open_live_with_tail(cx, short_tail, 152, (1280., 640.));
    let mut mixed = uq_rows(6, 122);
    let big = (0..12)
        .map(|k| format!("tall-pre-{k}"))
        .collect::<Vec<_>>()
        .join("\n\n");
    for id in [48usize, 49, 50] {
        mixed[id - 6]["content"] = json!(format!("{} {big}", uq(id as u64)));
    }
    click_quote_header_and_load_whole(&l2, w2, &mut v2, &mixed);
    assert_visible_and_selectable(w2, &mut v2, &uq(51), None, true, "mixed-after-short-tail");
    assert!(drain_rpcs(&mut rx2).is_empty() && l2.accept().is_err());
}
