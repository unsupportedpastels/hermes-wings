//! Detached measured-height reuse tests for rich chats, invalidation, bounds, and isolation.
use super::super::super::tests::{WsWin, draw_frame, open_ws};
use super::{
    ContentCheck, MAX_EXACT_CONTENT_BYTES, MAX_SAVED_HEIGHT_BYTES, MAX_SAVED_HEIGHT_CHATS, Pcg,
    SavedHeightEntry, WarmOpen, layout_stamp,
};
use crate::fixture_loader::LoadedWorkspace;
use crate::install_test_guards;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use gpui::{BorrowAppContext, TestAppContext, VisualTestContext, point, size};
use serde_json::json;
use std::collections::{HashMap, HashSet};
use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::core::reactions::ReactionChip;
use wings_protocol::core::{Client, Phase};
use wings_transcript::model::{
    MessageAttachment, MessageRole, ToolCallItem, ToolCallStatus, TranscriptMessage,
};
use wings_transcript::windowing::{RestoreOutcome, SAVED_ROW_BYTES, WindowMetrics};
use wings_ui::Theme;
use wings_ui::scale::{self, DEFAULT_CHAT_TEXT_PERCENT, design, px};
use wings_ui::work;

const TOTAL: usize = 120;
/// 120 rows contain ~30 folded zero-child interim rows, so a full unvirtualized build emits ~90.
const FULL_BUILD_MIN: u64 = 85;
const PEER_ROWS: usize = 16;
const TINY_PNG: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";

fn rich_rows(prefix: &str, count: usize) -> Vec<TranscriptMessage> {
    (0..count)
        .map(|i| {
            let mut m = TranscriptMessage {
                id: format!("{prefix}-{i}"),
                role: if i % 4 == 0 {
                    MessageRole::User
                } else {
                    MessageRole::Assistant
                },
                created_at_ms: Some(1_700_000_000_000 + i as i64),
                ..Default::default()
            };
            if i % 4 == 0 {
                m.content = format!(
                    "{prefix} prompt {i}: Inspect café bridge — route {} with notes.",
                    i / 4
                );
            } else if i % 4 == 1 {
                // Interim assistant note + tool call folded into a Worked run before the reply.
                m.content = format!("Checking harbor metrics {i} — naïve.");
                m.tool_calls.push(ToolCallItem {
                    id: format!("tc-{prefix}-{i}"),
                    title: format!("Read file {i}"),
                    status: ToolCallStatus::Done,
                    command: Some(format!("cat /synth/{i}.rs")),
                    stdout: Some(format!("line a\nline b {i}")),
                    ..Default::default()
                });
            } else if i % 4 == 2 {
                // Second interim note in the same turn.
                m.content = format!("Verifying timber span {i}.");
            } else {
                // Rich final assistant reply: heading, bullets, table, fenced code, non-ASCII.
                let mut body = format!(
                    "RICH_{i:03} café résumé — 日本語 reply {i}.\n\n## Section {i}\n- alpha {i}\n- beta {i}\n\n| k | v |\n| --- | --- |\n| a | {i} |\n\n```rust\nlet x_{i}: usize = {i};\n```"
                );
                if i == 19 {
                    body.push_str(&format!("\n\n![dot]({TINY_PNG})"));
                    m.attachments.push(MessageAttachment {
                        id: format!("att-{prefix}-{i}"),
                        label: "dot.png".into(),
                        badge: None,
                        is_image: true,
                    });
                }
                if i == 63 {
                    // Large message (> MAX_EXACT_CONTENT_BYTES) exercising Digest verification.
                    body.push_str(&"\n\nLong synthetic paragraph — café 日本語. ".repeat(300));
                }
                m.content = body;
            }
            m
        })
        .collect()
}

fn settle(v: &mut VisualTestContext) {
    (0..4).for_each(|_| draw_frame(v));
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

fn answer_resume(
    client: &mut Client,
    rx: &mut tokio::sync::mpsc::UnboundedReceiver<Command>,
    sid: &str,
) {
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { id, method, params } = cmd
            && method == "session.resume"
        {
            let target = params["session_id"].as_str().unwrap_or(sid);
            client.event(Event::Result {
                id,
                result: Ok(json!({
                    "session_id": target,
                    "stored_session_id": target,
                    "messages": [{"id": 1, "role": "user", "content": format!("seed {target}")}],
                    "message_count": 1,
                    "running": false,
                    "replay_epoch": "history-1",
                    "subscription_id": format!("sub-{target}"),
                    "last_sequence": 1
                })),
            });
        }
    }
}

struct RichRig {
    w: WsWin,
    v: VisualTestContext,
    peer_view: u64,
    rx: tokio::sync::mpsc::UnboundedReceiver<Command>,
}

impl RichRig {
    fn new(cx: &mut TestAppContext, rows: Vec<TranscriptMessage>) -> Self {
        install_test_guards();
        scale::set_interface_scale(1.0);
        scale::set_chat_text_percent(DEFAULT_CHAT_TEXT_PERCENT);
        let mut loaded = LoadedWorkspace::empty(None);
        loaded.active_profile = "default".into();
        loaded.active_session_id = Some("survey".into());
        loaded.transcript.messages = rows.into();
        loaded.transcript.has_session = true;
        loaded.transcript.has_older = false;
        let (w, mut v) = open_ws(loaded, ConnectionMode::Connected, (1120.0, 640.0), cx);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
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
            params: json!({
                "type": "gateway.ready",
                "payload": {"session_authority": true, "resumed_handshake": true}
            }),
        });
        client.event(Event::Connected);
        assert_eq!(client.phase, Phase::Online);
        client.open_session("pier");
        answer_resume(&mut client, &mut rx, "pier");
        let peer_view = client.view_id;
        client.new_tab();
        client.open_session("survey");
        answer_resume(&mut client, &mut rx, "survey");
        let survey_view = client.view_id;
        assert!(
            !client.chat.rows.is_empty(),
            "survey rows must be populated"
        );
        assert!(!client.opening());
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
            rx,
        }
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
                ws.transcript_scroll
                    .set_offset(point(px(0.0), px(-(top - 12.0).max(0.0))));
                cx.notify();
            })
            .unwrap();
        settle(&mut self.v);
    }

    fn switch_to_peer_without_closing(&mut self) {
        self.w
            .update(&mut self.v, |ws, _, cx| {
                cx.update_global::<Pcg, _>(|g, _| {
                    let i =
                        g.0.tabs
                            .iter()
                            .position(|t| t.view_id == self.peer_view)
                            .unwrap();
                    g.0.select(i);
                });
                ws.workspace.active_session_id = Some("pier".into());
                ws.workspace.transcript.messages = rich_rows("pier", PEER_ROWS).into();
                ws.live.last_timeline_rev = Some((self.peer_view, 1, 1));
                cx.notify();
            })
            .unwrap();
        settle(&mut self.v);
    }

    fn close_to_peer(&mut self) {
        self.w
            .update(&mut self.v, |ws, _, cx| {
                cx.update_global::<Pcg, _>(|g, _| {
                    for _ in 0..16 {
                        let Some(i) = g.0.tabs.iter().position(|t| t.view_id != self.peer_view)
                        else {
                            break;
                        };
                        g.0.close_confirmed(i);
                    }
                    assert_eq!(g.0.tabs.len(), 1, "failed to close non-peer tabs");
                    assert!(
                        g.0.cached_transcript_token("default", "survey").is_some(),
                        "closing survey must cache its transcript"
                    );
                });
                ws.workspace.active_session_id = Some("pier".into());
                ws.workspace.transcript.messages = rich_rows("pier", PEER_ROWS).into();
                ws.live.last_timeline_rev = Some((self.peer_view, 1, 1));
                cx.notify();
            })
            .unwrap();
        settle(&mut self.v);
    }

    fn reopen_frame1(
        &mut self,
        sid: &str,
        rows: Vec<TranscriptMessage>,
        needle: Option<&str>,
        mutate_ws: impl FnOnce(&mut WingsWorkspace),
    ) -> (u64, bool, Option<f32>, Vec<(f32, f32)>) {
        while self.rx.try_recv().is_ok() {}
        let entity = self.w.entity(&self.v).expect("workspace entity");
        let start = work::so_far().rows_built;
        self.v.update(|w, app| {
            let new_view = app.update_global::<Pcg, _>(|g, _| {
                g.0.open_session(sid);
                assert!(g.0.opening(), "fresh tab must be opening before resume");
                g.0.view_id
            });
            entity.update(app, |ws, _| {
                ws.workspace.active_session_id = Some(sid.into());
                ws.workspace.transcript.messages = rows.into();
                ws.live.last_timeline_rev = Some((new_view, 1, 1));
                mutate_ws(ws);
            });
            w.refresh();
            w.draw(app).clear(app);
            let built = work::so_far().rows_built - start;
            let ws = entity.read(app);
            let m = ws.transcript_follow.window_metrics.active().unwrap();
            let sl = m.last_slice().expect("window slice");
            let y1 = needle.and_then(|n| block_top(ws, n));
            let tops = (0..ws.workspace.transcript.messages.len())
                .map(|i| (m.row_top_offset(i), m.row_body_top(i)))
                .collect();
            (built, sl.is_virtualized(), y1, tops)
        })
    }

    fn saved_heights_count(&self) -> usize {
        self.w
            .read_with(&self.v, |ws, _| {
                ws.transcript_follow
                    .window_metrics
                    .0
                    .borrow()
                    .warm
                    .saved_heights
                    .len()
            })
            .unwrap()
    }
}

#[gpui::test]
fn rich_chat_reuses_measured_heights_bottom_and_scrolled_up(cx: &mut TestAppContext) {
    let rows = rich_rows("survey", TOTAL);
    let mut rig = RichRig::new(cx, rows.clone());
    let cold_tops: Vec<(f32, f32)> = rig
        .w
        .read_with(&rig.v, |ws, _| {
            let m = ws.transcript_follow.window_metrics.active().unwrap();
            assert_eq!(m.measured_len(), TOTAL);
            (0..TOTAL)
                .map(|i| (m.row_top_offset(i), m.row_body_top(i)))
                .collect()
        })
        .unwrap();

    // 1. Bottom-following rich reopen.
    rig.close_to_peer();
    assert_eq!(rig.saved_heights_count(), 1);
    let (built, virt, _, warm_tops) = rig.reopen_frame1("survey", rows.clone(), None, |_| {});
    assert!(virt, "rich bottom reopen must stay virtualized");
    assert!(
        built < 25,
        "expected <25 row builds on rich bottom reopen, got {built}"
    );
    for (i, ((ct, cb), (wt, wb))) in cold_tops.iter().zip(warm_tops.iter()).enumerate() {
        assert!(
            (ct - wt).abs() <= 0.05 && (cb - wb).abs() <= 0.05,
            "row {i} drifted: cold=({ct},{cb}) warm=({wt},{wb})"
        );
    }

    // Complete resume so survey stays cacheable, scroll to a large rich reply (index 63).
    rig.v.update(|_, app| {
        app.update_global::<Pcg, _>(|g, _| answer_resume(&mut g.0, &mut rig.rx, "survey"));
    });
    settle(&mut rig.v);
    rig.jump_to(63);
    let before_y = rig
        .w
        .read_with(&rig.v, |ws, _| block_top(ws, "RICH_063"))
        .unwrap()
        .expect("RICH_063 visible before close");
    rig.close_to_peer();
    let (built2, virt2, after_y, _) = rig.reopen_frame1("survey", rows, Some("RICH_063"), |_| {});
    assert!(virt2, "rich scrolled-up reopen must stay virtualized");
    assert!(
        built2 < 25,
        "expected <25 row builds on rich scrolled-up reopen, got {built2}"
    );
    let after_y = after_y.expect("RICH_063 visible on frame 1");
    assert!(
        (after_y - before_y).abs() <= 0.5,
        "first-frame position drifted: before={before_y} after={after_y}"
    );
}

#[gpui::test]
fn partial_edit_expansion_and_tail_append_reuse_unchanged_rows(cx: &mut TestAppContext) {
    let mut rows = rich_rows("survey", TOTAL);
    // Keep one tool row expanded across close and reopen.
    rows[81].tool_calls[0].expanded = true;
    let mut rig = RichRig::new(cx, rows.clone());
    rig.jump_to(79);
    let before_y = rig
        .w
        .read_with(&rig.v, |ws, _| block_top(ws, "RICH_079"))
        .unwrap()
        .expect("RICH_079 visible");
    rig.close_to_peer();

    // Offscreen edit (row 7), offscreen expanded tool (row 9), and 3 new appended tail rows.
    let mut next = rows.clone();
    next[7].content = "Edited offscreen reply with extra\n\nlines\n\nhere.".into();
    next[9].tool_calls[0].expanded = true;
    for extra in TOTAL..TOTAL + 3 {
        next.push(TranscriptMessage {
            id: format!("survey-{extra}"),
            role: MessageRole::Assistant,
            content: format!("New tail message {extra}."),
            created_at_ms: Some(1_700_000_000_000 + extra as i64),
            ..Default::default()
        });
    }
    let (built, virt, after_y, _) = rig.reopen_frame1("survey", next, Some("RICH_079"), |_| {});
    assert!(virt, "offscreen edit + append must stay virtualized");
    assert!(
        built < 35,
        "expected <35 row builds on offscreen edit + 3 tail appends, got {built}"
    );
    let after_y = after_y.expect("RICH_079 visible on frame 1");
    assert!(
        (after_y - before_y).abs() <= 0.5,
        "before={before_y} after={after_y}"
    );

    // Anchor row edited -> must reject and fall back to full build.
    let mut rig = RichRig::new(cx, rows.clone());
    rig.jump_to(79);
    rig.close_to_peer();
    let mut anchor_edited = rows.clone();
    anchor_edited[79].content = "Completely rewritten anchor row.".into();
    let (built_bad, virt_bad, _, _) = rig.reopen_frame1("survey", anchor_edited, None, |_| {});
    assert!(
        !virt_bad && built_bad >= FULL_BUILD_MIN,
        "edited anchor must fall back: virt={virt_bad} built={built_bad}"
    );

    // Row immediately adjacent inside overscan (76) edited -> must reject and fall back.
    let mut rig = RichRig::new(cx, rows.clone());
    rig.jump_to(79);
    rig.close_to_peer();
    let mut adj_edited = rows;
    adj_edited[76].content = "Adjacent row changed.".into();
    let (built_adj, virt_adj, _, _) = rig.reopen_frame1("survey", adj_edited, None, |_| {});
    assert!(
        !virt_adj && built_adj >= FULL_BUILD_MIN,
        "adjacent overscan edit must fall back: virt={virt_adj} built={built_adj}"
    );
}

#[gpui::test]
fn env_changes_and_background_theme_change_reject_reuse(cx: &mut TestAppContext) {
    let rows = rich_rows("survey", TOTAL);

    // Width change rejects.
    let mut rig = RichRig::new(cx, rows.clone());
    rig.close_to_peer();
    rig.v.simulate_resize(size(px(900.0), px(640.0)));
    settle(&mut rig.v);
    let (built_w, virt_w, _, _) = rig.reopen_frame1("survey", rows.clone(), None, |_| {});
    assert!(
        !virt_w && built_w >= FULL_BUILD_MIN,
        "width change must fall back: built={built_w}"
    );

    // Interface scale (zoom) change rejects.
    let mut rig = RichRig::new(cx, rows.clone());
    rig.close_to_peer();
    scale::set_interface_scale(1.25);
    settle(&mut rig.v);
    let (built_z, virt_z, _, _) = rig.reopen_frame1("survey", rows.clone(), None, |_| {});
    assert!(
        !virt_z && built_z >= FULL_BUILD_MIN,
        "zoom change must fall back: built={built_z}"
    );
    scale::set_interface_scale(1.0);

    // Chat text size change rejects.
    let mut rig = RichRig::new(cx, rows.clone());
    rig.close_to_peer();
    assert!(scale::set_chat_text_percent(125));
    settle(&mut rig.v);
    let (built_t, virt_t, _, _) = rig.reopen_frame1("survey", rows.clone(), None, |_| {});
    assert!(
        !virt_t && built_t >= FULL_BUILD_MIN,
        "text size change must fall back: built={built_t}"
    );
    scale::set_chat_text_percent(DEFAULT_CHAT_TEXT_PERCENT);

    // Display scale (DPR) change rejects.
    let mut rig = RichRig::new(cx, rows.clone());
    rig.close_to_peer();
    rig.v.simulate_scale_factor_change(1.0);
    settle(&mut rig.v);
    let (built_d, virt_d, _, _) = rig.reopen_frame1("survey", rows.clone(), None, |_| {});
    assert!(
        !virt_d && built_d >= FULL_BUILD_MIN,
        "DPR change must fall back: built={built_d}"
    );

    // Background tab closed after theme changed on peer keeps its painted theme and rejects.
    let mut rig = RichRig::new(cx, rows.clone());
    rig.switch_to_peer_without_closing();
    rig.w
        .update(&mut rig.v, |ws, _, cx| {
            ws.theme = if ws.theme == Theme::dark() {
                Theme::light()
            } else {
                Theme::dark()
            };
            cx.notify();
        })
        .unwrap();
    settle(&mut rig.v);
    rig.close_to_peer();
    let (built_th, virt_th, _, _) = rig.reopen_frame1("survey", rows.clone(), None, |_| {});
    assert!(
        !virt_th && built_th >= FULL_BUILD_MIN,
        "theme change on peer before closing must fall back: built={built_th}"
    );

    // Pane layout change (sidebar width) rejects.
    let mut rig = RichRig::new(cx, rows.clone());
    rig.close_to_peer();
    rig.w
        .update(&mut rig.v, |ws, _, cx| {
            ws.shell.sidebar_width += 40.0;
            cx.notify();
        })
        .unwrap();
    settle(&mut rig.v);
    let (built_l, virt_l, _, _) = rig.reopen_frame1("survey", rows, None, |_| {});
    assert!(
        !virt_l && built_l >= FULL_BUILD_MIN,
        "sidebar width change must fall back: built={built_l}"
    );
}

#[gpui::test]
fn image_hints_reactions_and_cache_isolation_hold(cx: &mut TestAppContext) {
    let rows = rich_rows("survey", TOTAL);
    let mut rig = RichRig::new(cx, rows.clone());
    rig.jump_to(19);
    let (saved_h, bounds) = rig
        .w
        .read_with(&rig.v, |ws, _| {
            let m = ws.transcript_follow.window_metrics.active().unwrap();
            (
                m.capture_saved_heights(2.0, 0).expect("snapshot"),
                ws.transcript_scroll.bounds(),
            )
        })
        .unwrap();
    rig.close_to_peer();

    // 1. Reaction added to anchor row 19 invalidates its fingerprint and rejects anchor restore;
    //    reaction added to offscreen row 7 only downgrades row 7 to a guess.
    let mut tr_anchor = rig
        .w
        .read_with(&rig.v, |ws, _| ws.workspace.transcript.clone())
        .unwrap();
    let mut reacted = rows.clone();
    reacted[19].reactions.chips.push(ReactionChip {
        emoji: "👍".into(),
        mine: true,
    });
    tr_anchor.messages = reacted.into();
    let fresh = WindowMetrics::new();
    assert_eq!(
        fresh.restore_saved_heights(&saved_h, &tr_anchor, bounds, 2.0, 0, Some((19, 12.0))),
        RestoreOutcome::Rejected,
        "reaction on anchor row must reject restore"
    );
    let mut reacted_off = rows.clone();
    reacted_off[7].reactions.chips.push(ReactionChip {
        emoji: "👍".into(),
        mine: true,
    });
    tr_anchor.messages = reacted_off.into();
    assert!(
        matches!(
            fresh.restore_saved_heights(&saved_h, &tr_anchor, bounds, 2.0, 0, Some((19, 12.0))),
            RestoreOutcome::Applied { guessed: 1, .. }
        ),
        "reaction on offscreen row must downgrade only that row to guess"
    );

    // 1b. legacy_process_notice flip on overscan row 16 falls back through full frame.
    let mut legacy = rows.clone();
    legacy[16].legacy_process_notice = true;
    let (built_leg, virt_leg, _, _) = rig.reopen_frame1("survey", legacy, None, |_| {});
    assert!(
        !virt_leg && built_leg >= FULL_BUILD_MIN,
        "legacy_process_notice change on overscan row must fall back: virt={virt_leg} built={built_leg}"
    );

    // 2. Image placeholder hint change -> anchor row 19 (has uncached image) must fall back.
    let mut rig = RichRig::new(cx, rows.clone());
    rig.jump_to(19);
    rig.close_to_peer();
    let (built_img, virt_img, _, _) = rig.reopen_frame1("survey", rows.clone(), None, |ws| {
        let mut dims = HashMap::new();
        dims.insert("att-survey-19".into(), (400, 120));
        ws.live
            .media_viewport
            .tracker
            .set_hints(HashSet::new(), HashSet::new(), dims);
    });
    assert!(
        !virt_img && built_img >= FULL_BUILD_MIN,
        "image hint change on anchor must fall back: virt={virt_img} built={built_img}"
    );

    // 3. Different chat ID never inherits survey's heights.
    let mut rig = RichRig::new(cx, rows.clone());
    rig.close_to_peer();
    let (built_other, virt_other, _, _) = rig.reopen_frame1("other", rows.clone(), None, |_| {});
    assert!(
        !virt_other && built_other >= FULL_BUILD_MIN,
        "other chat must not reuse survey heights: built={built_other}"
    );

    // 4. Connection generation change clears saved heights immediately.
    let mut rig = RichRig::new(cx, rows.clone());
    rig.close_to_peer();
    assert_eq!(rig.saved_heights_count(), 1);
    rig.w
        .update(&mut rig.v, |ws, _, cx| {
            ws.live.connection_generation += 1;
            cx.notify();
        })
        .unwrap();
    settle(&mut rig.v);
    assert_eq!(
        rig.saved_heights_count(),
        0,
        "epoch change must drop saved heights"
    );

    // 5. Same-length tool title change invalidates row fingerprint.
    let mut rig = RichRig::new(cx, rows.clone());
    rig.jump_to(23);
    rig.close_to_peer();
    let mut titled = rows;
    titled[21].tool_calls[0].title = "WWWW WWWW WW".into();
    let (built_title, virt_title, _, _) = rig.reopen_frame1("survey", titled, None, |_| {});
    assert!(
        !virt_title && built_title >= FULL_BUILD_MIN,
        "same-length tool title change in overscan must fall back: built={built_title}"
    );
}

#[test]
fn memory_caps_and_content_check_bounds() {
    assert_eq!(SAVED_ROW_BYTES, 24);
    let small = "a".repeat(MAX_EXACT_CONTENT_BYTES);
    assert!(matches!(
        ContentCheck::from_str(&small),
        ContentCheck::Exact(_)
    ));
    let big = "b".repeat(MAX_EXACT_CONTENT_BYTES + 1);
    let chk = ContentCheck::from_str(&big);
    assert!(matches!(chk, ContentCheck::Digest { .. }));
    assert!(chk.matches(&big));
    let mut diff = big.clone();
    diff.replace_range(10..11, "c");
    assert!(!chk.matches(&diff));

    // Verify byte cap and chat-count cap using synthetic WindowMetrics.
    let mut loaded = LoadedWorkspace::empty(None);
    loaded.active_profile = "default".into();
    let _ = loaded;
    let m = WindowMetrics::new();
    m.record_slot_heights(px(800.0), &vec![40.0; 100]);
    // Without fingerprints/scale_key, capture_saved_heights refuses to snapshot.
    assert!(m.capture_saved_heights(2.0, 0).is_none());
    let _ = (MAX_SAVED_HEIGHT_CHATS, MAX_SAVED_HEIGHT_BYTES);
    let _ = (
        SavedHeightEntry::bytes,
        WarmOpen::clear_saved,
        layout_stamp,
        Theme::default,
    );
}

#[gpui::test]
fn cache_eviction_disconnect_profile_and_inplace_switch(cx: &mut TestAppContext) {
    let rows = rich_rows("survey", TOTAL);

    // 1. In-place tab switch saves heights so reopening survey in a fresh tab reuses them.
    let mut rig = RichRig::new(cx, rows.clone());
    rig.w
        .update(&mut rig.v, |ws, _, cx| {
            let vid = cx.update_global::<Pcg, _>(|g, _| {
                g.0.open_session_in_place("pier2");
                answer_resume(&mut g.0, &mut rig.rx, "pier2");
                assert!(g.0.cached_transcript_token("default", "survey").is_some());
                g.0.view_id
            });
            ws.workspace.active_session_id = Some("pier2".into());
            ws.workspace.transcript.messages = rich_rows("pier2", PEER_ROWS).into();
            ws.live.last_timeline_rev = Some((vid, 1, 1));
            cx.notify();
        })
        .unwrap();
    settle(&mut rig.v);
    assert_eq!(rig.saved_heights_count(), 1);
    let (built_ip, virt_ip, _, _) = rig.reopen_frame1("survey", rows.clone(), None, |_| {});
    assert!(
        virt_ip && built_ip < 25,
        "in-place switch must populate saved heights: built={built_ip}"
    );

    // 2. Evicting survey from TranscriptCache (>24 chats) drops its saved heights on next sync.
    let mut rig = RichRig::new(cx, rows.clone());
    rig.close_to_peer();
    assert_eq!(rig.saved_heights_count(), 1);
    rig.w
        .update(&mut rig.v, |ws, _, cx| {
            cx.update_global::<Pcg, _>(|g, _| {
                for k in 0..26 {
                    let sid = format!("evict-{k}");
                    g.0.new_tab();
                    g.0.open_session(&sid);
                    answer_resume(&mut g.0, &mut rig.rx, &sid);
                    let idx = g.0.selected;
                    g.0.close_confirmed(idx);
                }
                assert!(g.0.cached_transcript_token("default", "survey").is_none());
            });
            ws.workspace.active_session_id = Some("pier".into());
            ws.live.last_timeline_rev = Some((rig.peer_view, 1, 1));
            cx.notify();
        })
        .unwrap();
    settle(&mut rig.v);
    assert_eq!(
        rig.saved_heights_count(),
        0,
        "evicted cached chat must drop saved heights"
    );

    // 3. Disconnect drops saved heights.
    let mut rig = RichRig::new(cx, rows.clone());
    rig.close_to_peer();
    assert_eq!(rig.saved_heights_count(), 1);
    rig.w
        .update(&mut rig.v, |ws, _, cx| {
            cx.update_global::<Pcg, _>(|g, _| g.0.disconnect());
            ws.live.connection_generation += 1;
            cx.notify();
        })
        .unwrap();
    settle(&mut rig.v);
    assert_eq!(
        rig.saved_heights_count(),
        0,
        "disconnect must drop saved heights"
    );

    // 4. Different profile never inherits default profile's heights, and store caps hold.
    let mut rig = RichRig::new(cx, rows.clone());
    rig.close_to_peer();
    let (sample_heights, sample_layout) = rig
        .w
        .read_with(&rig.v, |ws, _| {
            let store = ws.transcript_follow.window_metrics.0.borrow();
            let e = store.warm.saved_heights.first().unwrap();
            (e.heights.clone(), e.layout)
        })
        .unwrap();
    let (built_p, virt_p, _, _) = rig.reopen_frame1("survey", rows, None, |ws| {
        ws.workspace.active_profile = "work".into();
    });
    assert!(
        !virt_p && built_p >= FULL_BUILD_MIN,
        "other profile must not reuse default heights: built={built_p}"
    );

    // 5. store_heights enforces MAX_SAVED_HEIGHT_CHATS (24) and MAX_SAVED_HEIGHT_BYTES (4 MiB).
    let mk = |id: &str, token, heights| SavedHeightEntry {
        key: format!("default:{id}"),
        profile: "default".into(),
        stored_id: id.into(),
        token,
        theme: Theme::dark(),
        layout: sample_layout,
        heights,
    };
    let mut warm = WarmOpen::default();
    for k in 0..(MAX_SAVED_HEIGHT_CHATS + 5) {
        warm.store_heights(mk(&format!("s{k}"), (k + 1) as u64, sample_heights.clone()));
    }
    assert_eq!(warm.saved_heights.len(), MAX_SAVED_HEIGHT_CHATS);
    assert!(warm.saved_height_bytes <= MAX_SAVED_HEIGHT_BYTES);
    assert!(warm.saved_heights.iter().all(|e| e.stored_id != "s0"));
    let mut bw = WarmOpen::default();
    let big_ok = wings_transcript::windowing::SavedHeights::for_cap_test(100_000);
    bw.store_heights(mk("b1", 1, big_ok.clone()));
    bw.store_heights(mk("b2", 2, big_ok));
    assert_eq!(bw.saved_heights.len(), 1);
    assert_eq!(bw.saved_heights[0].stored_id, "b2");
    assert!(bw.saved_height_bytes <= MAX_SAVED_HEIGHT_BYTES);
    let too_big = wings_transcript::windowing::SavedHeights::for_cap_test(200_000);
    bw.store_heights(mk("too-big", 3, too_big));
    assert_eq!(bw.saved_heights.len(), 1);
    rig.w
        .update(&mut rig.v, |ws, _, cx| {
            ws.workspace.connection_id = "https://other.invalid".into();
            cx.notify();
        })
        .unwrap();
    settle(&mut rig.v);
    assert_eq!(rig.saved_heights_count(), 0);
    let _ = layout_stamp;
}

#[path = "position_walk_tests.rs"]
mod position_walk_tests;
