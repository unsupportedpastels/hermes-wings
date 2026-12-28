//! First-frame reading-position restore and fallback guards for warm-opened chats.
use super::super::super::tests::{WsWin, draw_frame, open_ws, scroll_pos};
use super::{Pcg, WindowMetrics};
use crate::fixture_loader::LoadedWorkspace;
use crate::install_test_guards;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use gpui::{BorrowAppContext, TestAppContext, VisualTestContext, point, size};
use wings_protocol::api::{Connection, Event};
use wings_protocol::core::{Client, Phase};
use wings_transcript::model::{MessageRole, ToolCallItem, TranscriptAction, TranscriptMessage};
use wings_ui::scale::{self, DEFAULT_CHAT_TEXT_PERCENT, design, px};
use wings_ui::work;

const TOTAL: usize = 160;
const PEER_ROWS: usize = 24;

fn make_rows(prefix: &str, count: usize) -> Vec<TranscriptMessage> {
    (0..count)
        .map(|i| {
            let (role, content) = if i % 2 == 0 {
                (
                    MessageRole::User,
                    format!("{prefix} prompt {i}: Check the bridge survey and outline the route."),
                )
            } else {
                (
                    MessageRole::Assistant,
                    format!(
                        "{prefix} result {i}: **Survey** complete. {}",
                        "The stone bridge leads to a sheltered harbor; follow the marked trail. "
                            .repeat(1 + i % 7)
                            .trim_end()
                    ),
                )
            };
            TranscriptMessage {
                id: format!("{prefix}-{i}"),
                role,
                content,
                created_at_ms: Some(1_700_000_000_000 + i as i64),
                ..Default::default()
            }
        })
        .collect()
}

fn settle(v: &mut VisualTestContext) {
    (0..4).for_each(|_| draw_frame(v));
}

fn one_frame(v: &mut VisualTestContext) {
    v.update(|w, app| {
        w.refresh();
        w.draw(app).clear(app);
    });
}

fn block_top(ws: &WingsWorkspace, needle: &str) -> Option<f32> {
    let vp = ws.transcript_scroll.bounds();
    ws.workspace
        .transcript
        .selection
        .debug_block_bounds()
        .into_iter()
        .find(|(_, text, b)| {
            text.contains(needle) && b.bottom() > vp.top() && b.top() < vp.bottom()
        })
        .map(|(_, _, b)| design(b.top() - vp.top()))
}

struct Rig {
    w: WsWin,
    v: VisualTestContext,
    peer_view: u64,
    _rx: tokio::sync::mpsc::UnboundedReceiver<wings_protocol::api::Command>,
}

impl Rig {
    fn new(cx: &mut TestAppContext, rows: Vec<TranscriptMessage>) -> Self {
        install_test_guards();
        scale::set_interface_scale(1.0);
        scale::set_chat_text_percent(DEFAULT_CHAT_TEXT_PERCENT);
        let mut loaded = LoadedWorkspace::empty(None);
        loaded.active_profile = "default".into();
        loaded.active_session_id = Some("survey".into());
        loaded.transcript.messages = rows.into();
        loaded.transcript.has_session = true;
        loaded.transcript.has_older = true;
        let (w, mut v) = open_ws(loaded, ConnectionMode::Connected, (1120.0, 640.0), cx);
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut client = Client::new(tx);
        client.connect(Connection {
            url: "https://example.invalid".into(),
            token: "t1".into(),
            profile: "default".into(),
            oauth: false,
        });
        client.event(Event::Connecting("dial".into()));
        client.event(Event::Notification {
            method: "event".into(),
            params: serde_json::json!({
                "type": "gateway.ready",
                "payload": {"session_authority": true, "resumed_handshake": true}
            }),
        });
        client.event(Event::Connected);
        assert_eq!(client.phase, Phase::Online);
        let peer_view = client.tabs[0].view_id;
        client.tabs[0].profile = "default".into();
        client.tabs[0].chat.id = "pier".into();
        client.tabs[0].chat.stored = "pier".into();
        client.chat.id = "pier".into();
        client.chat.stored = "pier".into();
        client.new_tab();
        let survey_view = client.tabs[1].view_id;
        client.tabs[1].profile = "default".into();
        client.tabs[1].chat.id = "survey".into();
        client.tabs[1].chat.stored = "survey".into();
        client.chat.id = "survey".into();
        client.chat.stored = "survey".into();
        assert_eq!(client.view_id, survey_view);
        v.update(|_, cx| cx.set_global(Pcg(client)));
        v.simulate_scale_factor_change(2.0);
        w.update(&mut v, |ws, _, _| {
            ws.live.last_phase = Some(Phase::Online);
            ws.live.last_timeline_rev = Some((survey_view, 1, 1));
        })
        .unwrap();
        settle(&mut v);
        Self {
            w,
            v,
            peer_view,
            _rx,
        }
    }

    /// Loads `rows` by opening only the tail `tail_len` first and prepending the rest via
    /// `absorb_older`, so offscreen rows above the reader carry estimated heights — mirroring
    /// a real long warm-cached chat whose old `offset_y` disagrees with full measurement.
    fn with_estimated_prefix(
        cx: &mut TestAppContext,
        rows: Vec<TranscriptMessage>,
        tail_len: usize,
    ) -> Self {
        let split = rows.len() - tail_len;
        let rig = Self::new(cx, rows[split..].to_vec());
        rig.w
            .read_with(&rig.v, |ws, _| {
                assert!(
                    ws.transcript_follow
                        .window_metrics
                        .active()
                        .unwrap()
                        .measured_len()
                        == tail_len
                );
            })
            .unwrap();
        rig
    }

    fn prepend_all(&mut self, full: Vec<TranscriptMessage>) {
        self.w
            .update(&mut self.v, |ws, _, cx| {
                ws.workspace.transcript.messages = full.into();
                ws.workspace.transcript.has_older = false;
                cx.notify();
            })
            .unwrap();
        settle(&mut self.v);
    }

    fn jump_to(&mut self, idx: usize) {
        self.w
            .update(&mut self.v, |ws, _, cx| {
                let top = ws
                    .transcript_follow
                    .window_metrics
                    .active()
                    .unwrap()
                    .row_body_top(idx);
                let target = (top - 8.0).max(0.0);
                ws.transcript_scroll.set_offset(point(px(0.0), px(-target)));
                cx.notify();
            })
            .unwrap();
        settle(&mut self.v);
    }

    fn close_to_peer(&mut self) {
        self.w
            .update(&mut self.v, |ws, _, cx| {
                cx.update_global::<Pcg, _>(|g, _| {
                    let has_peer = g.0.tabs.iter().any(|t| t.view_id == self.peer_view);
                    assert!(has_peer, "peer tab disappeared: {:?}", g.0.tabs.len());
                    for _ in 0..16 {
                        let Some(i) = g.0.tabs.iter().position(|t| t.view_id != self.peer_view)
                        else {
                            break;
                        };
                        g.0.close_confirmed(i);
                    }
                    assert_eq!(g.0.tabs.len(), 1, "failed to close non-peer tabs");
                    assert_eq!(g.0.view_id, self.peer_view);
                    g.0.tabs[0].chat.id = "pier".into();
                    g.0.tabs[0].chat.stored = "pier".into();
                });
                ws.workspace.active_session_id = Some("pier".into());
                ws.workspace.transcript.messages = make_rows("pier", PEER_ROWS).into();
                ws.workspace.transcript.has_older = false;
                ws.live.last_timeline_rev = Some((self.peer_view, 1, 1));
                cx.notify();
            })
            .unwrap();
        settle(&mut self.v);
    }

    /// Reopens `survey` in a brand-new tab with `opening() == true` and runs **only Frame 1**.
    /// Reads `(frame1_rows_built, frame1_virtualized, frame1_offset_y, needle_y)` right after
    /// `w.draw` before deferred post-layout effects run.
    fn reopen_frame1(
        &mut self,
        rows: Vec<TranscriptMessage>,
        has_older: bool,
        needle: Option<&str>,
        mutate_ws: impl FnOnce(&mut WingsWorkspace),
    ) -> (u64, bool, f32, Option<f32>) {
        let entity = self.w.entity(&self.v).expect("workspace entity");
        let start = work::so_far().rows_built;
        self.v.update(|w, app| {
            let new_view = app.update_global::<Pcg, _>(|g, _| {
                g.0.open_session("survey");
                let sel = g.0.selected;
                let vid = g.0.tabs[sel].view_id;
                assert!(
                    g.0.opening(),
                    "fresh tab must be opening before resume (phase={:?} sel={sel} vid={vid} stored={:?})",
                    g.0.phase,
                    g.0.tabs[sel].chat.stored
                );
                vid
            });
            entity.update(app, |ws, _| {
                ws.workspace.active_session_id = Some("survey".into());
                ws.workspace.transcript.messages = rows.into();
                ws.workspace.transcript.has_older = has_older;
                ws.live.last_timeline_rev = Some((new_view, 1, 1));
                mutate_ws(ws);
            });
            w.refresh();
            w.draw(app).clear(app);
            let built = work::so_far().rows_built - start;
            let ws = entity.read(app);
            let sl = ws
                .transcript_follow
                .window_metrics
                .active()
                .and_then(|m| m.last_slice())
                .expect("window slice");
            let off = design(ws.transcript_scroll.offset().y);
            let y1 = needle.and_then(|n| block_top(ws, n));
            (built, sl.is_virtualized(), off, y1)
        })
    }

    fn finish_settle(&mut self) {
        self.v.run_until_parked();
        settle(&mut self.v);
    }

    fn read_top(&self, needle: &str) -> Option<f32> {
        self.w
            .read_with(&self.v, |ws, _| block_top(ws, needle))
            .unwrap()
    }

    fn saved_anchor(&self) -> (usize, f32) {
        self.w
            .read_with(&self.v, |ws, _| {
                let tr = &ws.workspace.transcript;
                let vp = ws.transcript_scroll.bounds();
                WindowMetrics::warm_reading_anchor(tr, vp).unwrap_or_else(|| {
                    panic!(
                        "expected warm reading anchor: busy={} find={} sel={} vp={vp:?} blocks={} tops_empty={} first_line={:?}",
                        tr.busy,
                        tr.find.open,
                        tr.selection.has_selection(),
                        tr.selection.debug_block_bounds().len(),
                        tr.message_tops.borrow().is_empty(),
                        tr.selection.first_line(vp),
                    )
                })
            })
            .unwrap()
    }
}

fn reset_scales() {
    scale::set_chat_text_percent(DEFAULT_CHAT_TEXT_PERCENT);
    scale::set_interface_scale(1.0);
}

#[gpui::test]
fn warm_reopen_restores_top_middle_and_end_on_first_frame_with_bounded_builds(
    cx: &mut TestAppContext,
) {
    for (label, jump_idx, expected_range) in [
        ("top", 0usize, 0..=4usize),
        ("middle", 90usize, 80..=100usize),
        ("end", 150usize, 140..=158usize),
    ] {
        let rows = make_rows("survey", TOTAL);
        let mut rig = Rig::with_estimated_prefix(cx, rows.clone(), 40);
        rig.prepend_all(rows.clone());
        rig.jump_to(jump_idx);
        let (idx, saved_y) = rig.saved_anchor();
        assert!(
            expected_range.contains(&idx),
            "{label}: anchor idx {idx} outside {expected_range:?}"
        );
        let needle_owned = format!("survey result {idx}:");
        let needle = needle_owned.as_str();
        assert!(
            rows[idx].content.contains(needle),
            "{label}: anchor row {idx} missing {needle}"
        );
        let visible_y = rig
            .read_top(needle)
            .unwrap_or_else(|| panic!("{label}: missing {needle}"));
        assert!(
            (visible_y - saved_y).abs() < 0.1,
            "{label}: visible_y={visible_y} != saved_y={saved_y}"
        );
        let stale_off = scroll_pos(&rig.w, &rig.v).1;

        // Reopen across a taller peer (24 rows, max_offset > 0) and a brief empty state.
        rig.close_to_peer();
        let peer_max = scroll_pos(&rig.w, &rig.v).0;
        assert!(
            peer_max > px(0.0),
            "{label}: peer must overflow to test stale clamp"
        );
        rig.w
            .update(&mut rig.v, |ws, _, cx| {
                ws.workspace.active_session_id = Some("survey".into());
                ws.workspace.transcript.messages = Vec::new().into();
                cx.notify();
            })
            .unwrap();
        one_frame(&mut rig.v);

        let (built, virt, off1, y1) = rig.reopen_frame1(rows.clone(), false, Some(needle), |_| {});
        let y1 = y1.unwrap_or_else(|| {
            panic!("{label}: {needle} missing on frame 1 (off={off1}, stale={stale_off:?})")
        });
        assert!(
            virt && built < 40,
            "{label}: expected bounded builds, got {built}"
        );
        assert!(
            (y1 - saved_y).abs() <= 0.5,
            "{label}: frame 1 y={y1} != saved={saved_y}"
        );

        rig.finish_settle();
        let y_settled = rig.read_top(needle).expect("settled anchor");
        assert!(
            (y_settled - saved_y).abs() <= 0.5,
            "{label}: settled y={y_settled} != saved={saved_y}"
        );
        let still_restoring = rig
            .w
            .read_with(&rig.v, |ws, _| ws.transcript_follow.reading.is_restoring())
            .unwrap();
        assert!(!still_restoring, "{label}: restore did not settle");

        // Second reopen without scrolling again stays cheap on frame 1 too.
        rig.close_to_peer();
        let (built2, virt2, _, y2) = rig.reopen_frame1(rows.clone(), false, Some(needle), |_| {});
        let y2 = y2.expect("second reopen frame 1");
        assert!(
            virt2 && built2 < 40,
            "{label}: second reopen built {built2}"
        );
        assert!(
            (y2 - saved_y).abs() <= 0.5,
            "{label}: second reopen y={y2} != {saved_y}"
        );
    }
    reset_scales();
}

#[gpui::test]
fn warm_reopen_adapts_to_width_text_size_zoom_dpr_and_edits_elsewhere(cx: &mut TestAppContext) {
    let rows = make_rows("survey", TOTAL);
    let needle = "survey result 91:";

    for (label, width, zoom, chat_pct, dpr) in [
        ("narrower", 760.0f32, 1.0f32, 110u16, 2.0f32),
        ("wider", 1360.0, 1.0, 110, 2.0),
        ("larger-text", 1120.0, 1.0, 150, 2.0),
        ("smaller-text", 1120.0, 1.0, 90, 2.0),
        ("zoom-125", 1120.0, 1.25, 110, 2.0),
        ("dpr-1x", 1120.0, 1.0, 110, 1.0),
        ("combo", 820.0, 1.25, 125, 1.0),
    ] {
        let mut rig = Rig::new(cx, rows.clone());
        rig.jump_to(90);
        let saved_y = rig.read_top(needle).expect("saved");
        rig.close_to_peer();
        scale::set_interface_scale(zoom);
        scale::set_chat_text_percent(chat_pct);
        rig.v.simulate_scale_factor_change(dpr);
        rig.v.simulate_resize(size(px(width), px(640.0)));
        settle(&mut rig.v);

        let (built, virt, _, y1) = rig.reopen_frame1(rows.clone(), false, Some(needle), |_| {});
        let y1 = y1.unwrap_or_else(|| panic!("{label}: missing on frame 1"));
        assert!(virt && built < 40, "{label}: built {built}");
        assert!(
            (y1 - saved_y).abs() <= 0.5,
            "{label}: frame 1 y={y1} != saved={saved_y}"
        );
        rig.finish_settle();
        let ys = rig.read_top(needle).expect("settled");
        assert!(
            (ys - saved_y).abs() <= 0.5,
            "{label}: settled y={ys} != saved={saved_y}"
        );
        reset_scales();
    }

    // Unsupported DPR (1.5x) falls back to full build.
    let mut rig = Rig::new(cx, rows.clone());
    rig.jump_to(90);
    rig.close_to_peer();
    rig.v.simulate_scale_factor_change(1.5);
    settle(&mut rig.v);
    let (built, virt, _, _) = rig.reopen_frame1(rows.clone(), false, None, |_| {});
    assert!(
        !virt && built >= TOTAL as u64,
        "1.5x DPR must fall back, built {built} virt {virt}"
    );
    rig.finish_settle();
    reset_scales();

    // An earlier row grows and a new tail row arrives while closed; saved row stays unchanged.
    let mut rig = Rig::new(cx, rows.clone());
    rig.jump_to(90);
    let saved_y = rig.read_top(needle).expect("saved");
    rig.close_to_peer();
    let mut modified = rows.clone();
    modified[11].content = "survey result 11: Expanded paragraph. ".repeat(40);
    modified.push(TranscriptMessage {
        id: "survey-tail-new".into(),
        role: MessageRole::Assistant,
        content: "Brand new trailing reply.".into(),
        created_at_ms: Some(1_700_000_999_000),
        ..Default::default()
    });
    let (built, virt, _, y1) = rig.reopen_frame1(modified, false, Some(needle), |_| {});
    let y1 = y1.expect("unchanged anchor on frame 1");
    assert!(
        virt && built < 40,
        "edit elsewhere should stay cheap, built {built}"
    );
    assert!(
        (y1 - saved_y).abs() <= 0.5,
        "edit elsewhere: {y1} != {saved_y}"
    );
    rig.finish_settle();
    reset_scales();
}

#[gpui::test]
fn warm_reopen_falls_back_on_changed_removed_duplicate_or_rich_rows(cx: &mut TestAppContext) {
    let base = make_rows("survey", TOTAL);

    // 1. Saved row text edited (same ID, same byte length, same timestamp).
    let mut same_len = base.clone();
    same_len[91].content = same_len[91].content.replacen("Survey", "Report", 1);
    assert_eq!(same_len[91].content.len(), base[91].content.len());

    // 2. Saved row timestamp changed.
    let mut bad_ts = base.clone();
    bad_ts[91].created_at_ms = Some(9_999_999_999_999);

    // 3. Duplicate saved row ID.
    let mut dup_id = base.clone();
    dup_id[10].id = dup_id[91].id.clone();

    // 4. Saved row removed (even when another row keeps its timestamp).
    let mut removed = base.clone();
    let ts = removed[91].created_at_ms;
    removed.remove(91);
    removed[90].created_at_ms = ts;

    // 5. Code block (inline and fenced).
    let mut code = base.clone();
    code[41].content = "See `let x = 1;` here.".into();
    let mut fenced = base.clone();
    fenced[41].content = "```rust\nlet x = 1;\n```".into();

    // 6. Tool call row and collapsed reasoning summary.
    let mut tool = base.clone();
    tool[41].tool_calls.push(ToolCallItem::default());
    let mut reasoning = base.clone();
    reasoning[41].reasoning_summary = Some("Checked steps.".into());

    // 7. Expanded prompt row (`facts.whole`).
    let mut expanded = base.clone();
    expanded[40].facts.whole = true;

    for (label, next_rows) in [
        ("same-len-edit", same_len),
        ("changed-ts", bad_ts),
        ("duplicate-id", dup_id),
        ("removed", removed),
        ("code-inline", code),
        ("code-fenced", fenced),
        ("tool-row", tool),
        ("collapsed-reasoning", reasoning),
        ("expanded-prompt", expanded),
    ] {
        let mut rig = Rig::new(cx, base.clone());
        rig.jump_to(90);
        rig.close_to_peer();
        let expected_min = next_rows.len() as u64;
        let (built, virt, _, _) = rig.reopen_frame1(next_rows, false, None, |_| {});
        assert!(
            !virt && built >= expected_min,
            "{label}: expected full fallback (>= {expected_min}), got built={built} virt={virt}"
        );
    }

    // 8. Find open during reopen falls back.
    let mut rig = Rig::new(cx, base.clone());
    rig.jump_to(90);
    rig.close_to_peer();
    let (built, virt, _, _) = rig.reopen_frame1(base.clone(), false, None, |ws| {
        ws.workspace.transcript.find.open = true;
    });
    assert!(
        !virt && built >= TOTAL as u64,
        "find open must fall back, built {built} virt {virt}"
    );

    // 9a. Active selection when leaving the chat forgets the saved anchor and falls back.
    let mut rig = Rig::new(cx, base.clone());
    rig.jump_to(90);
    rig.w
        .update(&mut rig.v, |ws, _, cx| {
            let msgs = ws.workspace.transcript.messages.clone();
            assert!(ws.workspace.transcript.selection.select_all(&msgs));
            cx.notify();
        })
        .unwrap();
    settle(&mut rig.v);
    rig.close_to_peer();
    let (built, virt, _, _) = rig.reopen_frame1(base.clone(), false, None, |_| {});
    assert!(
        !virt && built >= TOTAL as u64,
        "leaving with active selection must fall back, built {built} virt {virt}"
    );

    // 9b. Active selection already present on the opening tab (after scope reset) falls back.
    let mut rig = Rig::new(cx, base.clone());
    rig.jump_to(90);
    rig.close_to_peer();
    let entity = rig.w.entity(&rig.v).expect("workspace entity");
    let new_view = rig.v.update(|w, app| {
        let vid = app.update_global::<Pcg, _>(|g, _| {
            g.0.open_session("survey");
            assert!(g.0.opening());
            g.0.tabs[g.0.selected].view_id
        });
        entity.update(app, |ws, _| {
            ws.workspace.active_session_id = Some("survey".into());
            ws.workspace.transcript.messages = Vec::new().into();
            ws.live.last_timeline_rev = Some((vid, 1, 1));
        });
        w.refresh();
        w.draw(app).clear(app);
        vid
    });
    let start = work::so_far().rows_built;
    let (built, virt, kept_sel) = rig.v.update(|w, app| {
        entity.update(app, |ws, _| {
            ws.workspace.transcript.messages = base.clone().into();
            ws.workspace.transcript.has_older = false;
            ws.live.last_timeline_rev = Some((new_view, 1, 1));
            assert!(ws.workspace.transcript.selection.select_all(&base));
        });
        w.refresh();
        w.draw(app).clear(app);
        let built = work::so_far().rows_built - start;
        let ws = entity.read(app);
        let virt = ws
            .transcript_follow
            .window_metrics
            .active()
            .and_then(|m| m.last_slice())
            .is_some_and(|s| s.is_virtualized());
        (
            built,
            virt,
            ws.workspace.transcript.selection.has_selection(),
        )
    });
    assert!(
        kept_sel && !virt && built >= TOTAL as u64,
        "active selection on opening tab must fall back, kept_sel={kept_sel} built={built} virt={virt}"
    );

    // 10. Connection epoch switch clears saved position and falls back.
    let mut rig = Rig::new(cx, base.clone());
    rig.jump_to(90);
    rig.close_to_peer();
    let (built, virt, _, _) = rig.reopen_frame1(base.clone(), false, None, |ws| {
        ws.workspace.connection_id = "remote-other".into();
    });
    assert!(
        !virt && built >= TOTAL as u64,
        "epoch switch must fall back, built {built} virt {virt}"
    );
    reset_scales();
}

#[gpui::test]
fn warm_reopen_tall_row_jump_latest_older_prepend_and_follow_control(cx: &mut TestAppContext) {
    let mut rows = make_rows("survey", TOTAL);
    let tall_idx = 91;
    rows[tall_idx].content = format!(
        "TALL91 {}",
        "A long single-paragraph reply wrapping across many lines in the column. ".repeat(35)
    );
    // Also add a collapsed (clamped) user prompt right above it.
    rows[tall_idx - 1].content = "Long clamped user prompt bubble text. ".repeat(20);

    let mut rig = Rig::new(cx, rows.clone());
    rig.jump_to(tall_idx - 1);
    // Scroll partway into the tall assistant paragraph so its top sits above the viewport (`line_y < 0`).
    rig.w
        .update(&mut rig.v, |ws, _, cx| {
            let cur = ws.transcript_scroll.offset();
            ws.transcript_scroll
                .set_offset(point(cur.x, cur.y - px(220.0)));
            cx.notify();
        })
        .unwrap();
    settle(&mut rig.v);
    let saved_y = rig.read_top("TALL91").expect("tall row visible");
    assert!(
        saved_y < -40.0,
        "expected partial scroll into tall row, got {saved_y}"
    );

    rig.close_to_peer();
    let (built, virt, _, y1) = rig.reopen_frame1(rows.clone(), true, Some("TALL91"), |_| {});
    let y1 = y1.expect("tall row on frame 1");
    assert!(
        virt && built < 40,
        "tall row should stay cheap, built {built}"
    );
    assert!((y1 - saved_y).abs() <= 0.5, "tall row: {y1} != {saved_y}");
    rig.finish_settle();

    // Loading older messages right after reopening keeps the tall row anchored.
    let mut with_older = make_rows("old", 40);
    with_older.extend(rows.clone());
    rig.w
        .update(&mut rig.v, |ws, _, cx| {
            ws.workspace.transcript.messages = with_older.into();
            ws.workspace.transcript.has_older = false;
            cx.notify();
        })
        .unwrap();
    settle(&mut rig.v);
    let y_after_older = rig
        .read_top("TALL91")
        .expect("tall row after older prepend");
    assert!(
        (y_after_older - saved_y).abs() <= 1.0,
        "after older prepend: {y_after_older} != {saved_y}"
    );

    // Jumping to the latest reply reaches the bottom and re-pins follow.
    rig.w
        .update(&mut rig.v, |ws, win, cx| {
            ws.handle_transcript_action_in(TranscriptAction::ScrollToBottom, win, cx);
            cx.notify();
        })
        .unwrap();
    settle(&mut rig.v);
    let (max_y, off_y) = scroll_pos(&rig.w, &rig.v);
    assert_eq!(off_y, -max_y, "ScrollToBottom must reach the end");
    assert!(
        rig.w
            .read_with(&rig.v, |ws, _| ws.transcript_follow.is_following_bottom())
            .unwrap()
    );

    // Reopening after returning to bottom follows the tail cheaply (forgetting the old saved spot).
    rig.close_to_peer();
    let (built_tail, virt_tail, _, _) = rig.reopen_frame1(rows, false, None, |_| {});
    assert!(
        virt_tail && built_tail < 20,
        "following reader built {built_tail}"
    );
    let (mt, ot) = scroll_pos(&rig.w, &rig.v);
    assert_eq!(ot, -mt, "following reader must reopen at bottom");
    reset_scales();
}

#[gpui::test]
fn warm_reopen_supports_find_and_selection_after_reopen(cx: &mut TestAppContext) {
    let mut rows = make_rows("survey", TOTAL);
    rows[15].content = "UNIQUE_EARLY_BEACON_015 across the bay.".into();
    let mut rig = Rig::new(cx, rows.clone());
    rig.jump_to(110);
    let saved_y = rig.read_top("survey result 111:").expect("saved");

    rig.close_to_peer();
    let (built, virt, _, y1) =
        rig.reopen_frame1(rows.clone(), false, Some("survey result 111:"), |_| {});
    assert!(virt && built < 40, "built {built}");
    let y1 = y1.expect("frame 1");
    assert!((y1 - saved_y).abs() <= 0.5);
    rig.finish_settle();

    // Find an offscreen match above the restored viewport.
    rig.w
        .update(&mut rig.v, |ws, win, cx| {
            crate::workspace::find_glue::open_or_refocus(ws, win, cx);
            crate::workspace::find_glue::apply_query(
                ws,
                "UNIQUE_EARLY_BEACON_015".into(),
                true,
                cx,
            );
            cx.notify();
        })
        .unwrap();
    settle(&mut rig.v);
    let (matches, early_visible) = rig
        .w
        .read_with(&rig.v, |ws, _| {
            (
                ws.workspace.transcript.find.matches.len(),
                block_top(ws, "UNIQUE_EARLY_BEACON_015").is_some(),
            )
        })
        .unwrap();
    assert_eq!(
        matches, 1,
        "find must match offscreen row after warm reopen"
    );
    assert!(
        early_visible,
        "find must scroll to offscreen match after warm reopen"
    );

    // Select All and extract selected text across the full transcript after warm reopen.
    let copied = rig
        .w
        .update(&mut rig.v, |ws, _, _| {
            let tr = &ws.workspace.transcript;
            assert!(tr.selection.select_all(&tr.messages));
            tr.selection.selected_text(&tr.messages)
        })
        .unwrap();
    assert!(copied.contains("UNIQUE_EARLY_BEACON_015"));
    assert!(copied.contains("survey result 111:"));
    assert!(copied.contains("survey result 159:"));
    reset_scales();
}

#[path = "warm_open_edge_tests.rs"]
mod edge_tests;
#[path = "resize_hold_chat_tests.rs"]
mod resize_hold_chat_tests;
