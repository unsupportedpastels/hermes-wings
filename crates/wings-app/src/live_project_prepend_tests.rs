//! Older pages can arrive between edits, while streaming, or with a missing original.
use super::{Chat, NOW, work};
use wings_protocol::core::{ReplyTo, ReplyToAuthor, Row};
use wings_transcript::find::{FindCache, search_transcript};

fn page(ids: std::ops::Range<u64>) -> Vec<Row> {
    let mut page = wings_protocol::core::Chat::default();
    for id in ids {
        let role = if id % 2 == 1 { "user" } else { "assistant" };
        let i = page.push(role, format!("needle {id} — résumé"));
        let r = &mut page.rows[i];
        r.created_at = Some(NOW - 59);
        r.durable_id = Some(id);
        r.interrupted = id == 50;
    }
    page.rows
}

fn start() -> Chat {
    let mut chat = Chat::new();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    chat.client = wings_protocol::core::Client::new(tx);
    chat.client.connect(wings_protocol::api::Connection {
        url: "http://127.0.0.1".into(),
        ..Default::default()
    });
    chat.client.phase = wings_protocol::core::Phase::Online;
    let c = &mut chat.client.tabs[0].chat;
    c.stored = "stored".into();
    c.id = "runtime".into();
    c.rows = page(40..70);
    assert!(
        chat.client
            .timeline_scope(chat.client.tabs[0].view_id)
            .is_some()
    );
    chat.check(NOW, "open");
    chat
}

fn prepend(chat: &mut Chat, rows: Vec<Row>, now: i64) -> (u64, u64) {
    let c = &mut chat.client.tabs[0].chat;
    c.rows.splice(..0, rows);
    c.timeline_revision += 1;
    let rev = chat.ws.transcript.messages.revision();
    let before = work::so_far();
    chat.project(now);
    let after = work::so_far();
    assert_eq!(chat.ws.transcript.messages.changed_since(rev), Some(0));
    chat.assert_fresh(now, "after prepend");
    (
        after.rows_projected - before.rows_projected,
        after.reply_targets_copied - before.reply_targets_copied,
    )
}

fn quote(id: u64) -> ReplyTo {
    ReplyTo {
        author: ReplyToAuthor::Assistant,
        excerpt: "earlier answer".into(),
        row_id: Some(id),
        message_id: None,
    }
}

#[test]
fn repeated_pages_keep_finished_turns_and_invalidate_find_from_zero() {
    let mut chat = start();
    let tr = &mut chat.ws.transcript;
    tr.find.open();
    tr.find.set_query("needle");
    let mut find = FindCache::default();
    find.refresh(tr);
    let active = tr.find.next_match().unwrap().message_id.clone();
    for (ids, now) in [(32..40, NOW), (16..32, NOW + 2)] {
        let inserted = ids.end - ids.start;
        let (projected, copied) = prepend(&mut chat, page(ids), now);
        let tr = &mut chat.ws.transcript;
        find.refresh(tr);
        assert_eq!(tr.find.matches, search_transcript(tr, "needle"));
        assert_eq!(tr.find.active_match().unwrap().message_id, active);
        // The first answer can belong to a newly loaded prompt. Rebuild it and the tail.
        assert_eq!(projected, inserted + 2);
        assert_eq!(copied, 0);
    }
    let c = &mut chat.client.tabs[0].chat;
    c.rows.last_mut().unwrap().reply_to = Some(quote(20));
    c.timeline_revision += 1;
    chat.check(NOW + 2, "quote newly indexed earlier row");
    let shown = &chat.ws.transcript.messages;
    assert_eq!(
        shown.last().unwrap().reply_to.as_ref().unwrap().message_id,
        shown[4].id
    );
}

#[test]
fn an_unquoted_tail_never_copies_finished_targets() {
    let mut chat = start();
    let c = &mut chat.client.tabs[0].chat;
    c.push("assistant", "last answer".into());
    c.timeline_revision += 1;
    let before = work::so_far();
    chat.project(NOW);
    let after = work::so_far();
    chat.assert_fresh(NOW, "prompt and answer");
    assert_eq!(after.rows_projected - before.rows_projected, 2);
    assert_eq!(after.reply_targets_copied - before.reply_targets_copied, 0);
}

#[test]
fn a_quote_in_finished_history_can_gain_its_original_on_prepend() {
    let mut chat = start();
    let c = &mut chat.client.tabs[0].chat;
    c.rows[5].reply_to = Some(quote(36));
    c.timeline_revision += 1;
    chat.check(NOW, "unloaded original");
    assert!(
        chat.ws.transcript.messages[5]
            .reply_to
            .as_ref()
            .unwrap()
            .unavailable
    );
    assert_eq!(prepend(&mut chat, page(32..40), NOW).0, 38);
    let shown = &chat.ws.transcript.messages;
    let reply = shown[13].reply_to.as_ref().unwrap();
    assert!(!reply.unavailable);
    assert_eq!(reply.message_id, shown[4].id);
}

#[test]
fn a_quoted_tail_sees_the_new_head_and_the_original_index() {
    let mut chat = start();
    let c = &mut chat.client.tabs[0].chat;
    c.rows.last_mut().unwrap().reply_to = Some(quote(36));
    c.timeline_revision += 1;
    chat.check(NOW, "unloaded tail quote");
    let mut head = page(32..40);
    head[0].text = "Saved /srv/report.json".into();
    let (projected, copied) = prepend(&mut chat, head, NOW);
    assert_eq!((projected, copied), (10, 37));
    let shown = &chat.ws.transcript.messages;
    let reply = shown.last().unwrap().reply_to.as_ref().unwrap();
    assert!(!reply.unavailable);
    assert_eq!(reply.message_id, shown[4].id);
    assert_eq!(chat.ws.overview.items.file_count, 1);
    // The first occurrence now lives on the next page. Rebuild items in that order.
    let mut head = page(24..32);
    head[0].text = "Saved /srv/report.json".into();
    head[0].created_at = Some(NOW - 3600);
    assert_eq!(prepend(&mut chat, head, NOW).0, 46);
}

#[test]
fn uncertain_prepend_reprojects_the_changed_history() {
    for case in [
        "edit",
        "order",
        "overlap",
        "stream",
        "minute",
        "owner",
        "binding",
        "session",
        "display",
        "tool",
        "unconfirmed",
        "replaced",
        "duplicate key",
        "wrong display",
    ] {
        let mut chat = start();
        let tab = &mut chat.client.tabs[0];
        let mut older = page(32..40);
        let mut now = NOW;
        match case {
            "edit" => tab.chat.rows[21].text = "updated".into(),
            "order" => tab.chat.rows.swap(5, 7),
            "overlap" => older[7].durable_id = Some(40),
            "stream" => {
                tab.chat.busy = true;
                let i = tab.chat.push("assistant", "partial".into());
                tab.chat.rows[i].streaming = true;
            }
            "minute" => now += 60,
            "owner" => tab.profile = "other".into(),
            "binding" => tab.binding += 1,
            "session" => tab.chat.stored = "other".into(),
            "display" => chat.client.show_tool_activity = !chat.client.show_tool_activity,
            "tool" => older[7].role = "unknown_role",
            "unconfirmed" => tab.history.set_unconfirmed_for_test(true),
            "replaced" => tab.history = Default::default(),
            "duplicate key" => older[2].key = tab.chat.rows[6].key,
            "wrong display" => chat.ws.transcript.messages.swap(3, 5),
            _ => unreachable!(),
        }
        let total = (tab.chat.rows.len() + older.len()) as u64;
        assert_eq!(prepend(&mut chat, older, now).0, total, "{case}");
    }
}

/// A prior frame with measured heights, a real projection and the next row-plan pass.
/// Warm the separate timeline cache first so the count is just layout fingerprints.
fn plan(chat: &Chat, metrics: &wings_transcript::windowing::WindowMetrics, width: f32) -> u64 {
    use wings_transcript::{TimelineEntries, clarify_slot, windowing::Viewport};
    use wings_ui::{Theme, scale::px};
    let tr = &chat.ws.transcript;
    let _ = TimelineEntries::of(&tr.messages);
    let before = work::so_far();
    let viewport = Viewport {
        size: gpui::size(px(width), px(300.)),
        anchor: None,
    };
    let _ = clarify_slot::render_transcript_with_clarify_input_windowed(
        tr,
        Some((viewport, metrics)),
        None,
        None,
        None,
        &Theme::dark(),
        |_, _, _| {},
    );
    work::so_far().rows_planned - before.rows_planned
}

#[test]
fn older_layout_keeps_only_verified_turns() {
    use wings_transcript::windowing::WindowMetrics;
    use wings_ui::scale::{px, set_chat_text_percent};
    for change in [
        "history",
        "display",
        "shape",
        "width",
        "scale",
        "age",
        "reaction",
        "owner",
        "selection",
        "fractional resize",
        "tail",
        "none",
    ] {
        let mut chat = start();
        let previous = wings_ui::scale::chat_text_percent();
        prepend(&mut chat, page(30..40), NOW);
        if change == "reaction" {
            chat.ws.transcript.messages[8].reactions.enabled = true;
        }
        let metrics = WindowMetrics::new();
        metrics.record_slot_heights(px(800.), &[50.; 40]);
        assert_eq!(plan(&chat, &metrics, 800.), 40);
        let tab = &mut chat.client.tabs[0];
        match change {
            "history" => tab.chat.rows[8].text.replace_range(..6, "line\nx"),
            "tail" => tab.chat.rows[39].text = "new tail".into(),
            "owner" => tab.binding += 1,
            _ => (),
        }
        // Wall-clock hover timestamps (`formatMessageTimestamp`) change across midnight, not each minute.
        let now = if change == "age" { NOW + 86_400 } else { NOW };
        prepend(&mut chat, page(20..30), now);
        let tr = &mut chat.ws.transcript;
        assert!(metrics.absorb_older(&tr.messages) > 0.);
        match change {
            "display" => tr.messages[18].content.replace_range(..6, "line\nx"),
            "shape" => {
                tr.prompt_ui.editing = Some(tr.messages[19].id.clone());
                assert!(tr.refresh_facts());
            }
            "selection" => assert!(tr.selection.select_all(&tr.messages)),
            "scale" => {
                set_chat_text_percent(150);
            }
            _ => (),
        }
        let width = match change {
            "width" => 650.,
            "fractional resize" => 799.75,
            _ => 800.,
        };
        let hashed = plan(&chat, &metrics, width);
        set_chat_text_percent(previous);
        match change {
            "tail" | "none" => assert!(
                (12..=16).contains(&hashed),
                "{change}: hashed {hashed} rows for ten earlier messages"
            ),
            // resizehold (`495bf70d`) stashes the prior snapshot and seeds guess=true rows with
            // fresh fingerprints inside `seed_estimated_inner` (outside `rows_planned`), leaving 0 proven.
            "width" | "scale" => {
                assert_eq!(hashed, 0, "{change}");
                assert_eq!(
                    metrics.proven_len(),
                    0,
                    "{change} must clear proven heights"
                );
                assert_eq!(
                    metrics.width_cache_len(),
                    1,
                    "{change} must stash prior snapshot"
                );
            }
            _ => assert_eq!(hashed, 50, "{change}"),
        }
        let kept = match change {
            "history" | "display" => 18,
            "shape" => 19,
            _ => 50,
        };
        assert_eq!(metrics.measured_len(), kept, "{change}");
    }
}

#[test]
fn perffix_p3a_prepend_with_folded_tool_rows_is_linear_and_matches_cold() {
    use super::event;
    let plain_tool = |id: &str, done: bool| {
        event(
            if done { "tool.complete" } else { "tool.start" },
            serde_json::json!({
                "tool_id": id,
                "tool_call_id": id,
                "name": "terminal",
                "result": {"output": "ok", "exit_code": 0}
            }),
        )
    };
    let make_turn = |base_id: u64| -> Vec<Row> {
        let mut c = wings_protocol::core::Chat::default();
        let u = c.push("user", format!("run check {base_id}"));
        c.rows[u].durable_id = Some(base_id);
        c.rows[u].created_at = Some(NOW - 59);
        c.receive(&event(
            "message.start",
            serde_json::json!({"turn_id": format!("t{base_id}")}),
        ));
        for k in 0..2u64 {
            let tid = format!("tc-{base_id}-{k}");
            c.receive(&plain_tool(&tid, false));
            c.receive(&plain_tool(&tid, true));
            let last = c.rows.last_mut().unwrap();
            last.durable_id = Some(base_id + 1 + k);
            last.created_at = Some(NOW - 59);
        }
        c.receive(&event(
            "message.delta",
            serde_json::json!({"text": format!("checked {base_id}")}),
        ));
        c.receive(&event(
            "message.complete",
            serde_json::json!({"text": "", "status": "completed"}),
        ));
        for (idx, r) in c.rows.iter_mut().enumerate().skip(1) {
            r.durable_id.get_or_insert(base_id + idx as u64);
            r.created_at = Some(NOW - 59);
            r.streaming = false;
        }
        c.rows
    };
    let mut chat = start();
    // 20 newer turns (80 rows), starting mid-turn on the 2nd tool row + assistant (2 rows).
    let split = make_turn(110);
    let mut newer: Vec<Row> = split[2..].to_vec();
    for i in 1..20u64 {
        newer.extend(make_turn(110 + i * 10));
    }
    // Include one existing ChatItem in newer history to verify item-free heads still reuse.
    newer[5].text = "Saved /srv/existing.json".into();
    let c = &mut chat.client.tabs[0].chat;
    c.rows = newer;
    c.timeline_revision += 1;
    chat.check(NOW, "initial tool chat");
    assert!(chat.ws.transcript.messages.len() < chat.client.tabs[0].chat.rows.len());
    assert_eq!(chat.ws.overview.items.file_count, 1);

    // Simulate `graft.rs` mutating/pairing the leading tool row at the page seam (before first user).
    let mut seam_older = Vec::new();
    for i in 1..=10u64 {
        seam_older.extend(make_turn(i * 10));
    }
    seam_older.extend_from_slice(&split[..2]);
    // Replace split[2] (the leading row of `newer`) with a paired copy, changing its Arc snapshot.
    chat.client.tabs[0].chat.rows[0].text = "paired".into();
    let added = seam_older.len() as u64;
    let (projected, copied) = prepend(&mut chat, seam_older, NOW + 2);
    // Must only project added + split-turn head (2 rows) + final tail (4 rows), NOT all 120 rows.
    assert!(
        projected <= added + 10,
        "expected linear prepend projection, got {projected} for {added} added rows"
    );
    assert_eq!(copied, 0);
    assert_eq!(chat.ws.overview.items.file_count, 1);

    // Negative control: a prepended head with its own ChatItem falls back for reading-order dedupe.
    let mut with_item = make_turn(1);
    with_item[3].text = "Saved /srv/earlier.json".into();
    let total_after = (chat.client.tabs[0].chat.rows.len() + with_item.len()) as u64;
    assert_eq!(prepend(&mut chat, with_item, NOW + 2).0, total_after);
    assert_eq!(chat.ws.overview.items.file_count, 2);
}

#[test]
fn prepend_rebuilds_durable_ids_before_join_when_old_start_is_zero() {
    use super::event;
    // Build a split turn where row 0..=2 are [user, assistant_tool_1, assistant_tool_2],
    // start with the tail [assistant_tool_2] + a newer user turn (old_start == 0, old_join > 0),
    // then prepend [user, assistant_tool_1] without mutating assistant_tool_2's Arc.
    let mut c = wings_protocol::core::Chat::default();
    let u = c.push("user", "first prompt".into());
    c.rows[u].durable_id = Some(10);
    c.rows[u].created_at = Some(NOW - 50);
    c.receive(&event(
        "message.start",
        serde_json::json!({"turn_id": "t10"}),
    ));
    for k in 0..2u64 {
        let tid = format!("tc-10-{k}");
        for kind in ["tool.start", "tool.complete"] {
            c.receive(&event(
                kind,
                serde_json::json!({"tool_id": tid, "tool_call_id": tid, "name": "terminal", "result": {"output": "ok", "exit_code": 0}}),
            ));
        }
        let last = c.rows.last_mut().unwrap();
        last.durable_id = Some(11 + k);
        last.created_at = Some(NOW - 50);
        last.streaming = false;
    }
    let a = c.push("assistant", "done".into());
    c.rows[a].durable_id = Some(13);
    c.rows[a].created_at = Some(NOW - 50);
    let split = c.rows;

    let mut chat = start();
    let mut newer = split[2..].to_vec();
    let mut c2 = wings_protocol::core::Chat::default();
    let u2 = c2.push("user", "second prompt".into());
    c2.rows[u2].durable_id = Some(20);
    c2.rows[u2].created_at = Some(NOW - 10);
    newer.extend(c2.rows);
    let tc = &mut chat.client.tabs[0].chat;
    tc.rows = newer;
    tc.timeline_revision += 1;
    chat.check(NOW, "split tail");
    // Prepend without modifying split[2] (so old_start == 0 while old_join > 0).
    let _ = prepend(&mut chat, split[..2].to_vec(), NOW);
    // Durable map must match a fresh cold projection with no stale pre-join IDs left behind.
    let mut cold = start();
    let ct = &mut cold.client.tabs[0].chat;
    ct.rows = chat.client.tabs[0].chat.rows.clone();
    ct.timeline_revision += 1;
    cold.project(NOW);
    assert_eq!(
        chat.live.project_cache.finished.durable,
        cold.live.project_cache.finished.durable
    );
}
