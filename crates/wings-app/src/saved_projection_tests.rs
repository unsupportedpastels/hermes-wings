use super::*;
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::core::{Client, Phase};
use wings_shell::model::ShellState;
use wings_ui::work;

use crate::fixture_loader::LoadedWorkspace;
use crate::live_client::LiveState;
use crate::live_project::project_client_at;
use crate::upstream::GatewayPortalUpstream;

const NOW: i64 = 1_797_600_000;

fn new_live() -> LiveState {
    LiveState::new(GatewayPortalUpstream::offline().shared_client())
}

fn new_client(url: &str, profile: &str) -> (Client, UnboundedReceiver<Command>) {
    crate::install_test_guards();
    let (tx, mut rx) = unbounded_channel();
    let mut c = Client::new(tx);
    c.connect(Connection {
        url: url.into(),
        profile: profile.into(),
        token: "synthetic".into(),
        oauth: false,
    });
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({
            "type": "gateway.ready",
            "payload": {"session_authority": true, "resumed_handshake": true}
        }),
    });
    c.phase = Phase::Online;
    c.tabs[0].chat.stored = "pier".into();
    c.tabs[0].chat.id = "pier".into();
    c.tabs[0].chat.epoch = "ep-1".into();
    c.tabs[0].chat.push("user", "pier".into());
    while rx.try_recv().is_ok() {}
    (c, rx)
}

fn answer_resume(
    c: &mut Client,
    rx: &mut UnboundedReceiver<Command>,
    sid: &str,
    msgs: Option<Vec<Value>>,
    count: usize,
) {
    let mut answered = 0usize;
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { id, method, .. } = cmd
            && method == "session.resume"
        {
            answered += 1;
            let body = match &msgs {
                Some(list) => json!({
                    "session_id": sid,
                    "stored_session_id": sid,
                    "messages": list,
                    "message_count": count,
                    "running": false,
                    "replay_epoch": "ep-1",
                    "execution_generation": 1,
                    "subscription_id": format!("sub-{sid}"),
                    "last_sequence": 1,
                    "revision": 1,
                }),
                None => json!({
                    "session_id": sid,
                    "stored_session_id": sid,
                    "messages": [],
                    "messages_omitted": true,
                    "message_count": count,
                    "running": false,
                    "replay_epoch": "ep-1",
                    "execution_generation": 1,
                    "subscription_id": format!("sub-{sid}"),
                    "last_sequence": 1,
                    "revision": 1,
                }),
            };
            c.event(Event::Result {
                id,
                result: Ok(body),
            });
        }
    }
    assert!(answered >= 1, "expected session.resume RPC for {sid}");
}

fn seed_rich_tab(
    c: &mut Client,
    rx: &mut UnboundedReceiver<Command>,
    sid: &str,
    turns: usize,
) -> usize {
    assert!(c.open_session_in_new_tab("default", sid));
    let mut list = Vec::with_capacity(turns * 3);
    let mut id = 1usize;
    for t in 0..turns {
        list.push(json!({
            "id": id,
            "role": "user",
            "content": format!("User turn {t} for {sid}"),
            "timestamp": (NOW - 300 + (t as i64) * 10) as f64,
        }));
        id += 1;
        list.push(json!({
            "id": id,
            "role": "tool",
            "name": "terminal",
            "tool_call_id": format!("call-{sid}-{t}"),
            "content": format!("line 1\nsaved /srv/{sid}-{t}.json"),
            "timestamp": (NOW - 299 + (t as i64) * 10) as f64,
        }));
        id += 1;
        list.push(json!({
            "id": id,
            "role": "assistant",
            "content": format!("Assistant reply {t} with **bold** and `code`"),
            "timestamp": (NOW - 298 + (t as i64) * 10) as f64,
        }));
        id += 1;
    }
    let count = list.len();
    answer_resume(c, rx, sid, Some(list), count);
    count
}

fn project(c: &Client, live: &mut LiveState, ws: &mut LoadedWorkspace, now: i64) -> u64 {
    let before = work::so_far().rows_projected;
    let mut shell = ShellState::default();
    let _ = project_client_at(c, live, ws, &mut shell, now);
    work::so_far().rows_projected - before
}

fn assert_matches_cold(c: &Client, ws: &LoadedWorkspace, now: i64, label: &str) {
    let mut fresh = LoadedWorkspace::empty(None);
    let _ = project(c, &mut new_live(), &mut fresh, now);
    assert_eq!(
        ws.transcript.messages, fresh.transcript.messages,
        "{label} messages"
    );
    assert_eq!(ws.overview.items, fresh.overview.items, "{label} items");
    assert_eq!(
        ws.transcript.artifacts, fresh.transcript.artifacts,
        "{label} artifacts"
    );
}

#[test]
fn parks_and_restores_exact_projection_and_refreshes_ages() {
    let (mut c, mut rx) = new_client("https://gw-a.invalid", "default");
    let mut live = new_live();
    let mut ws = LoadedWorkspace::empty(None);
    let _ = project(&c, &mut live, &mut ws, NOW);

    let count = seed_rich_tab(&mut c, &mut rx, "survey", 6);
    assert!(project(&c, &mut live, &mut ws, NOW) > 0);
    assert_matches_cold(&c, &ws, NOW, "initial");
    assert!(c.cached_transcript_token("default", "survey").is_none());

    // Closing saves raw rows to TranscriptCache; projecting the fallback tab parks the projection.
    let close_idx = c.selected;
    c.close_confirmed(close_idx);
    assert!(c.cached_transcript_token("default", "survey").is_some());
    let _ = project(&c, &mut live, &mut ws, NOW);
    assert_eq!(live.project_cache.saved_projections.len(), 1);
    assert!(live.project_cache.saved_projections.total_bytes() > 0);

    // Reopening in a fresh tab restores in 0 projected rows and matches a cold projection.
    assert!(c.open_session_in_new_tab("default", "survey"));
    let projected = project(&c, &mut live, &mut ws, NOW);
    assert_eq!(
        projected, 0,
        "warm reopen must restore parked projection without re-projecting"
    );
    assert_eq!(live.project_cache.saved_projections.len(), 0);
    assert_eq!(live.project_cache.saved_projections.total_bytes(), 0);
    assert_matches_cold(&c, &ws, NOW, "warm reopen");

    // Confirm resume, re-close, and reopen 3 minutes later: 0 projected rows, updated ages match cold.
    answer_resume(&mut c, &mut rx, "survey", None, count);
    let _ = project(&c, &mut live, &mut ws, NOW);
    let close_idx = c.selected;
    c.close_confirmed(close_idx);
    let _ = project(&c, &mut live, &mut ws, NOW);
    assert_eq!(live.project_cache.saved_projections.len(), 1);
    assert!(c.open_session_in_new_tab("default", "survey"));
    assert_eq!(project(&c, &mut live, &mut ws, NOW + 180), 0);
    assert_matches_cold(&c, &ws, NOW + 180, "minute rollover");
}

#[test]
fn rejects_mutated_messages_eviction_row_change_and_enforces_caps() {
    let (mut c, mut rx) = new_client("https://gw-a.invalid", "default");
    let mut live = new_live();
    let mut ws = LoadedWorkspace::empty(None);
    let _ = project(&c, &mut live, &mut ws, NOW);

    // Mutating projected messages after projection prevents parking.
    seed_rich_tab(&mut c, &mut rx, "dirty", 4);
    let _ = project(&c, &mut live, &mut ws, NOW);
    ws.transcript.messages[0].content.push_str(" edited");
    let close_idx = c.selected;
    c.close_confirmed(close_idx);
    let _ = project(&c, &mut live, &mut ws, NOW);
    assert_eq!(live.project_cache.saved_projections.len(), 0);

    // Evicting/retiring the cached chat prunes the parked projection on the next projection.
    seed_rich_tab(&mut c, &mut rx, "evict", 4);
    let _ = project(&c, &mut live, &mut ws, NOW);
    let close_idx = c.selected;
    c.close_confirmed(close_idx);
    let _ = project(&c, &mut live, &mut ws, NOW);
    assert_eq!(live.project_cache.saved_projections.len(), 1);
    c.retire_closed("default", &["evict".into()]);
    let _ = project(&c, &mut live, &mut ws, NOW);
    assert_eq!(live.project_cache.saved_projections.len(), 0);
    assert_eq!(live.project_cache.saved_projections.total_bytes(), 0);

    // Replacing a single row's Arc<RowContent> rejects the parked projection.
    seed_rich_tab(&mut c, &mut rx, "changed", 4);
    let _ = project(&c, &mut live, &mut ws, NOW);
    let close_idx = c.selected;
    c.close_confirmed(close_idx);
    let _ = project(&c, &mut live, &mut ws, NOW);
    assert_eq!(live.project_cache.saved_projections.len(), 1);
    assert!(c.open_session_in_new_tab("default", "changed"));
    c.tabs[c.selected].chat.rows[0].text = "same-ish mutated text".into();
    assert!(project(&c, &mut live, &mut ws, NOW) > 0);
    assert_matches_cold(&c, &ws, NOW, "changed row");

    // Count cap (MAX_SAVED_PROJECTIONS) and ProjectCache::clear() drop parked entries.
    for k in 0..(MAX_SAVED_PROJECTIONS + 3) {
        let sid = format!("cap-{k}");
        seed_rich_tab(&mut c, &mut rx, &sid, 2);
        let _ = project(&c, &mut live, &mut ws, NOW);
        let idx = c.selected;
        c.close_confirmed(idx);
        let _ = project(&c, &mut live, &mut ws, NOW);
    }
    assert_eq!(
        live.project_cache.saved_projections.len(),
        MAX_SAVED_PROJECTIONS
    );
    assert!(live.project_cache.saved_projections.total_bytes() <= MAX_SAVED_PROJECTION_BYTES);
    live.project_cache.clear();
    assert_eq!(live.project_cache.saved_projections.len(), 0);
    assert_eq!(live.project_cache.saved_projections.total_bytes(), 0);

    // Byte cap: two 20 MiB entries evict the first; a 40 MiB entry is ignored.
    let mut sp = SavedProjections::default();
    let owner = sp.owner_id;
    let url = "https://gw-a.invalid";
    let mk = |id: &str, token: u64, bytes: usize| SavedProjection {
        owner_id: owner,
        parked_at_s: NOW,
        url: url.into(),
        profile: "default".into(),
        stored_id: id.into(),
        token,
        finished: Finished::default(),
        messages: Messages::default(),
        tail_rows: Vec::new(),
        items: ChatItemsSummary::default(),
        artifacts: ArtifactIndex::default(),
        row_ts: Box::new([]),
        bytes,
    };
    sp.insert(mk("a", 1, 20 * 1024 * 1024), 0, url.into());
    sp.insert(mk("b", 2, 20 * 1024 * 1024), 0, url.into());
    assert_eq!(sp.len(), 1);
    assert_eq!(sp.total_bytes(), 20 * 1024 * 1024);
    assert_eq!(sp.stored_ids(), vec!["b"]);
    sp.insert(mk("too-big", 3, 40 * 1024 * 1024), 0, url.into());
    assert_eq!(sp.len(), 1);
    assert_eq!(sp.stored_ids(), vec!["b"]);

    // Cross-gateway & cross-profile isolation: connecting to another server/profile never restores.
    let (mut ga, mut rxa) = new_client("https://gw-a.invalid", "default");
    let mut la = new_live();
    let mut wa = LoadedWorkspace::empty(None);
    let _ = project(&ga, &mut la, &mut wa, NOW);
    seed_rich_tab(&mut ga, &mut rxa, "shared", 3);
    let _ = project(&ga, &mut la, &mut wa, NOW);
    let idx = ga.selected;
    ga.close_confirmed(idx);
    let _ = project(&ga, &mut la, &mut wa, NOW);
    assert_eq!(la.project_cache.saved_projections.len(), 1);
    // Switch the same client to another profile or another gateway URL without clearing `la`:
    // `cached_transcript_token` returns None / different gateway, so `try_restore` rejects it.
    let (mut gb, mut rxb) = new_client("https://gw-b.invalid", "default");
    seed_rich_tab(&mut gb, &mut rxb, "shared", 3);
    let idx_b = gb.selected;
    gb.close_confirmed(idx_b);
    assert!(gb.open_session_in_new_tab("default", "shared"));
    assert!(
        project(&gb, &mut la, &mut wa, NOW) > 0,
        "distinct gateway rows have distinct Arc<RowContent> and must not hit"
    );
    la.project_cache.clear();
    assert_eq!(la.project_cache.saved_projections.len(), 0);
}

#[test]
fn skips_error_cards_busy_expanded_and_settings_or_history_changes() {
    let (mut c, mut rx) = new_client("https://gw-a.invalid", "default");
    let mut live = new_live();
    let mut ws = LoadedWorkspace::empty(None);
    let _ = project(&c, &mut live, &mut ws, NOW);

    // 1. Error card in the last turn refuses parking so billing/model/remote cannot go stale.
    seed_rich_tab(&mut c, &mut rx, "err-chat", 2);
    c.tabs[c.selected].chat.rows.last_mut().unwrap().error_card =
        Some(wings_protocol::core::ErrorCardData::default());
    let _ = project(&c, &mut live, &mut ws, NOW);
    let idx = c.selected;
    c.close_confirmed(idx);
    let _ = project(&c, &mut live, &mut ws, NOW);
    assert_eq!(
        live.project_cache.saved_projections.len(),
        0,
        "tabs with error_card must not park"
    );

    // 2. Busy (running reply) when leaving is neither parked nor restored.
    seed_rich_tab(&mut c, &mut rx, "busy-chat", 2);
    c.tabs[c.selected].chat.busy = true;
    let _ = project(&c, &mut live, &mut ws, NOW);
    c.tabs[c.selected].chat.busy = false;
    let idx = c.selected;
    c.close_confirmed(idx);
    let _ = project(&c, &mut live, &mut ws, NOW);
    assert_eq!(
        live.project_cache.saved_projections.len(),
        0,
        "busy chat must not park"
    );

    // 3. Expanded tool/reasoning row bumps Messages revision and refuses parking.
    seed_rich_tab(&mut c, &mut rx, "exp-chat", 2);
    let _ = project(&c, &mut live, &mut ws, NOW);
    if let Some(m) = ws
        .transcript
        .messages
        .iter_mut()
        .find(|m| !m.tool_calls.is_empty())
    {
        m.tool_calls[0].expanded = true;
    } else {
        ws.transcript.messages[0].reasoning_expanded = true;
    }
    let idx = c.selected;
    c.close_confirmed(idx);
    let _ = project(&c, &mut live, &mut ws, NOW);
    assert_eq!(
        live.project_cache.saved_projections.len(),
        0,
        "expanded row mutation must prevent parking"
    );

    // 4. Display settings flip while parked misses and matches cold projection.
    seed_rich_tab(&mut c, &mut rx, "cfg-chat", 3);
    let _ = project(&c, &mut live, &mut ws, NOW);
    let idx = c.selected;
    c.close_confirmed(idx);
    let _ = project(&c, &mut live, &mut ws, NOW);
    assert_eq!(live.project_cache.saved_projections.len(), 1);
    c.show_tool_activity = !c.show_tool_activity;
    while rx.try_recv().is_ok() {}
    assert!(c.open_session_in_new_tab("default", "cfg-chat"));
    assert!(project(&c, &mut live, &mut ws, NOW) > 0);
    assert_matches_cold(&c, &ws, NOW, "show_tool_activity flip");
    answer_resume(&mut c, &mut rx, "cfg-chat", None, 9);

    // 5. Rewind / has_older / compaction / deferred resume refresh after warm restore.
    let count = seed_rich_tab(&mut c, &mut rx, "hist-chat", 3);
    let _ = project(&c, &mut live, &mut ws, NOW);
    let idx = c.selected;
    c.close_confirmed(idx);
    let _ = project(&c, &mut live, &mut ws, NOW);
    while rx.try_recv().is_ok() {}
    assert!(c.open_session_in_new_tab("default", "hist-chat"));
    c.tabs[c.selected].chat.rows.truncate(3); // rewind/compaction shortens rows
    assert!(project(&c, &mut live, &mut ws, NOW) > 0);
    assert_matches_cold(&c, &ws, NOW, "shortened after rewind/compaction");

    // Re-seed full, park, restore warmly, then apply deferred refresh with an extra message.
    answer_resume(
        &mut c,
        &mut rx,
        "hist-chat",
        Some(
            (1..=count)
                .map(|i| {
                    json!({
                        "id": i,
                        "role": if i % 2 == 1 { "user" } else { "assistant" },
                        "content": format!("msg {i}"),
                        "timestamp": (NOW - 100 + i as i64) as f64,
                    })
                })
                .collect(),
        ),
        count,
    );
    let _ = project(&c, &mut live, &mut ws, NOW);
    let idx = c.selected;
    c.close_confirmed(idx);
    let _ = project(&c, &mut live, &mut ws, NOW);
    while rx.try_recv().is_ok() {}
    assert!(c.open_session_in_new_tab("default", "hist-chat"));
    assert_eq!(project(&c, &mut live, &mut ws, NOW), 0);
    let mut updated: Vec<Value> = (1..=count)
        .map(|i| {
            json!({
                "id": i,
                "role": if i % 2 == 1 { "user" } else { "assistant" },
                "content": format!("msg {i}"),
                "timestamp": (NOW - 100 + i as i64) as f64,
            })
        })
        .collect();
    updated.push(json!({
        "id": count + 1,
        "role": "assistant",
        "content": "deferred arrival",
        "timestamp": (NOW - 50) as f64,
    }));
    answer_resume(&mut c, &mut rx, "hist-chat", Some(updated), count + 1);
    assert!(project(&c, &mut live, &mut ws, NOW) > 0);
    assert_matches_cold(&c, &ws, NOW, "deferred refresh after warm restore");
}

#[test]
fn isolates_windows_url_switch_reconnect_reauth_lru_and_artifact_bytes() {
    let (mut c, mut rx) = new_client("https://gw-a.invalid", "default");
    let (mut live_a, mut live_b) = (new_live(), new_live());
    let (mut ws_a, mut ws_b) = (LoadedWorkspace::empty(None), LoadedWorkspace::empty(None));
    let _ = project(&c, &mut live_a, &mut ws_a, NOW);
    let _ = project(&c, &mut live_b, &mut ws_b, NOW);

    // 1. Two windows on one chat: Window A parks it; Window B resumes updated content and closes ->
    // Window A's stale parked entry is pruned and never shown.
    seed_rich_tab(&mut c, &mut rx, "shared-win", 2);
    let _ = project(&c, &mut live_a, &mut ws_a, NOW);
    let idx = c.selected;
    c.close_confirmed(idx);
    let _ = project(&c, &mut live_a, &mut ws_a, NOW);
    assert_eq!(live_a.project_cache.saved_projections.len(), 1);
    while rx.try_recv().is_ok() {}
    assert!(c.open_session_in_new_tab("default", "shared-win"));
    answer_resume(
        &mut c,
        &mut rx,
        "shared-win",
        Some(vec![
            json!({"id": 1, "role": "user", "content": "from window B", "timestamp": (NOW - 10) as f64}),
        ]),
        1,
    );
    let _ = project(&c, &mut live_b, &mut ws_b, NOW);
    let idx2 = c.selected;
    c.close_confirmed(idx2);
    let _ = project(&c, &mut live_a, &mut ws_a, NOW);
    // Prune drops Window A's old token once Window B replaces the TranscriptCache entry.
    assert_eq!(live_a.project_cache.saved_projections.len(), 0);
    assert!(c.open_session_in_new_tab("default", "shared-win"));
    assert!(project(&c, &mut live_a, &mut ws_a, NOW) > 0);
    assert_matches_cold(&c, &ws_a, NOW, "window A after window B update");

    // 2. Active gateway URL change immediately prunes parked entries even without ProjectCache::clear().
    let idx3 = c.selected;
    c.close_confirmed(idx3);
    let _ = project(&c, &mut live_a, &mut ws_a, NOW);
    let (mut c_other, _) = new_client("https://gw-b.invalid", "default");
    live_a.project_cache.saved_projections.prune(&c_other, NOW);
    assert_eq!(live_a.project_cache.saved_projections.len(), 0);
    assert_eq!(live_a.project_cache.saved_projections.total_bytes(), 0);

    // 3. Reauthenticate & disconnect forget cached transcripts and prune parked entries.
    c.reauthenticate("new-token".into());
    live_a.project_cache.saved_projections.prune(&c, NOW);
    assert_eq!(live_a.project_cache.saved_projections.len(), 0);
    c_other.disconnect();
    live_b.project_cache.clear();
    assert_eq!(live_b.project_cache.saved_projections.len(), 0);

    // 4. ArtifactIndex heap bytes are counted in estimate_bytes (not dropped as 0).
    let (mut ca, mut rxa) = new_client("https://gw-a.invalid", "default");
    let mut la = new_live();
    let mut wa = LoadedWorkspace::empty(None);
    let _ = project(&ca, &mut la, &mut wa, NOW);
    assert!(ca.open_session_in_new_tab("default", "art"));
    let body = format!(
        "```html\n<!doctype html><html><body>{}</body></html>\n```",
        "x".repeat(4096)
    );
    answer_resume(
        &mut ca,
        &mut rxa,
        "art",
        Some(vec![
            json!({"id": 1, "role": "user", "content": "make page", "timestamp": (NOW - 10) as f64}),
            json!({"id": 2, "role": "assistant", "content": body, "timestamp": (NOW - 5) as f64}),
        ]),
        2,
    );
    let _ = project(&ca, &mut la, &mut wa, NOW);
    let art_bytes = wa.transcript.artifacts.estimated_bytes();
    assert!(
        art_bytes >= 4096,
        "expected artifact bytes >= 4096, got {art_bytes}"
    );
    let idx = ca.selected;
    ca.close_confirmed(idx);
    let _ = project(&ca, &mut la, &mut wa, NOW);
    assert!(la.project_cache.saved_projections.total_bytes() >= 4096 * 2);

    // 5. LRU eviction order: reopening & re-parking the oldest entry moves it to the back.
    let (mut cl, mut rxl) = new_client("https://gw-a.invalid", "default");
    let mut ll = new_live();
    let mut wl = LoadedWorkspace::empty(None);
    let _ = project(&cl, &mut ll, &mut wl, NOW);
    for k in 0..MAX_SAVED_PROJECTIONS {
        let sid = format!("lru-{k}");
        seed_rich_tab(&mut cl, &mut rxl, &sid, 2);
        let _ = project(&cl, &mut ll, &mut wl, NOW);
        let idx = cl.selected;
        cl.close_confirmed(idx);
        let _ = project(&cl, &mut ll, &mut wl, NOW);
    }
    // Touch lru-0 so lru-1 becomes the oldest-left entry.
    assert!(cl.open_session_in_new_tab("default", "lru-0"));
    assert_eq!(project(&cl, &mut ll, &mut wl, NOW), 0);
    answer_resume(&mut cl, &mut rxl, "lru-0", None, 6);
    let _ = project(&cl, &mut ll, &mut wl, NOW);
    let idx = cl.selected;
    cl.close_confirmed(idx);
    let _ = project(&cl, &mut ll, &mut wl, NOW);
    // Park lru-extra: lru-1 must be evicted, lru-0 must remain.
    seed_rich_tab(&mut cl, &mut rxl, "lru-extra", 2);
    let _ = project(&cl, &mut ll, &mut wl, NOW);
    let idx = cl.selected;
    cl.close_confirmed(idx);
    let _ = project(&cl, &mut ll, &mut wl, NOW);
    let ids = ll.project_cache.saved_projections.stored_ids();
    assert!(
        ids.iter().any(|id| id == "lru-0"),
        "recently used lru-0 must stay: {ids:?}"
    );
    assert!(
        !ids.iter().any(|id| id == "lru-1"),
        "oldest-left lru-1 must be evicted: {ids:?}"
    );

    // 6. Queued/held message (sendparity) does not break warm restore & prompt_ui stays synced;
    //    has_older flag change & cross-profile lookup & in-place stored-id swap never show stale rows.
    let (mut cq, mut rxq) = new_client("https://gw-a.invalid", "default");
    let mut lq = new_live();
    let mut wq = LoadedWorkspace::empty(None);
    let _ = project(&cq, &mut lq, &mut wq, NOW);
    seed_rich_tab(&mut cq, &mut rxq, "q-chat", 2);
    let _ = project(&cq, &mut lq, &mut wq, NOW);
    let idx = cq.selected;
    cq.close_confirmed(idx);
    let _ = project(&cq, &mut lq, &mut wq, NOW);
    assert_eq!(lq.project_cache.saved_projections.len(), 1);
    // Cross-profile tab with same stored_id must not restore default's entry.
    assert!(cq.open_session_in_new_tab("default", "q-chat-other-slot"));
    cq.tabs[cq.selected].profile = "other-profile".into();
    cq.tabs[cq.selected].chat.stored = "q-chat".into();
    cq.tabs[cq.selected].chat.id = "q-chat".into();
    let _ = project(&cq, &mut lq, &mut wq, NOW);
    assert_eq!(lq.project_cache.saved_projections.len(), 1);
    assert_matches_cold(&cq, &wq, NOW, "cross-profile same stored_id");
    // In-place stored-id swap (same view_id) must update/clear active witness.
    cq.tabs[cq.selected].chat.stored = "replaced-in-place".into();
    cq.tabs[cq.selected].chat.rows.clear();
    let _ = project(&cq, &mut lq, &mut wq, NOW);
    assert!(lq.project_cache.saved_projections.active.is_none());
    // Reopen q-chat with queued entry & held flag: warm restore matches cold projection.
    assert!(cq.open_session_in_new_tab("default", "q-chat"));
    cq.tabs[cq.selected]
        .queue
        .entries
        .push(wings_protocol::core::queue::QueuedPrompt {
            id: "q1".into(),
            text: "held after stop".into(),
            ..Default::default()
        });
    assert_eq!(project(&cq, &mut lq, &mut wq, NOW), 0);
    assert_matches_cold(&cq, &wq, NOW, "queued/held message warm restore");
}

#[test]
fn perffix_p2_expires_parked_projection_after_idle_limit() {
    let (mut c, mut rx) = new_client("https://gw-a.invalid", "default");
    let mut live = new_live();
    let mut ws = LoadedWorkspace::empty(None);
    let _ = project(&c, &mut live, &mut ws, NOW);
    seed_rich_tab(&mut c, &mut rx, "idle-chat", 4);
    let _ = project(&c, &mut live, &mut ws, NOW);
    let idx = c.selected;
    c.close_confirmed(idx);
    let _ = project(&c, &mut live, &mut ws, NOW);
    assert_eq!(live.project_cache.saved_projections.len(), 1);

    // Still retained just before 5 minutes (300 s).
    let _ = project(&c, &mut live, &mut ws, NOW + 299);
    assert_eq!(live.project_cache.saved_projections.len(), 1);

    // Dropped on the next projection once 5 minutes have elapsed (no idle timer needed).
    let _ = project(&c, &mut live, &mut ws, NOW + MAX_SAVED_PROJECTION_IDLE_SECS);
    assert_eq!(live.project_cache.saved_projections.len(), 0);
    assert_eq!(live.project_cache.saved_projections.total_bytes(), 0);
    // Reopening after expiry falls back to a clean full projection.
    assert!(c.open_session_in_new_tab("default", "idle-chat"));
    assert!(project(&c, &mut live, &mut ws, NOW + MAX_SAVED_PROJECTION_IDLE_SECS) > 0);
}

#[test]
fn perffix_p2_shared_pool_caps_all_windows_and_reclaims_on_drop_or_clock_backstep() {
    let url = "https://gw-a.invalid";
    let mut wa = SavedProjections::default();
    let mut wb = SavedProjections::default();
    let mut wc = SavedProjections::default();
    wb.attach_pool(wa.pool());
    wc.attach_pool(wa.pool());
    let mk = |owner: u64, id: &str, bytes: usize, at: i64| SavedProjection {
        owner_id: owner,
        parked_at_s: at,
        url: url.into(),
        profile: "default".into(),
        stored_id: id.into(),
        token: 1,
        finished: Finished::default(),
        messages: Messages::default(),
        tail_rows: Vec::new(),
        items: ChatItemsSummary::default(),
        artifacts: ArtifactIndex::default(),
        row_ts: Box::new([]),
        bytes,
    };

    // Three windows each parking 14 MiB must fit inside one 32 MiB cap combined (not 96 MiB).
    wa.insert(mk(wa.owner_id, "a1", 14 * 1024 * 1024, NOW), 0, url.into());
    wb.insert(mk(wb.owner_id, "b1", 14 * 1024 * 1024, NOW), 0, url.into());
    assert_eq!(wa.pool_len(), 2);
    assert_eq!(wa.pool_total_bytes(), 28 * 1024 * 1024);
    wc.insert(mk(wc.owner_id, "c1", 14 * 1024 * 1024, NOW), 0, url.into());
    assert_eq!(wa.len(), 0, "oldest entry across all windows evicted");
    assert_eq!((wb.len(), wc.len(), wc.pool_len()), (1, 1, 2));
    assert_eq!(wc.pool_total_bytes(), 28 * 1024 * 1024);
    assert!(wc.pool_total_bytes() <= MAX_SAVED_PROJECTION_BYTES);

    // Clearing wb drops only wb's entry; dropping wc drops only wc's entry.
    wb.clear();
    assert_eq!((wb.len(), wc.len(), wc.pool_len()), (0, 1, 1));
    wa.insert(mk(wa.owner_id, "a2", 4 * 1024 * 1024, NOW), 0, url.into());
    drop(wc);
    assert_eq!((wa.len(), wa.pool_len()), (1, 1));
    assert_eq!(wa.pool_total_bytes(), 4 * 1024 * 1024);

    // Count cap (MAX_SAVED_PROJECTIONS = 8) spans wa + wb combined.
    wa.clear();
    for k in 0..6 {
        wa.insert(
            mk(wa.owner_id, &format!("wa-{k}"), 1024, NOW),
            0,
            url.into(),
        );
    }
    for k in 0..6 {
        wb.insert(
            mk(wb.owner_id, &format!("wb-{k}"), 1024, NOW),
            0,
            url.into(),
        );
    }
    assert_eq!(wa.pool_len(), MAX_SAVED_PROJECTIONS);
    assert_eq!((wa.len(), wb.len()), (2, 6));

    // Activity in wb expires wa's old entries; backward clock step clamps rather than pinning.
    wa.clear();
    wb.clear();
    wa.insert(mk(wa.owner_id, "a-back", 1024, NOW + 1000), 0, url.into());
    wb.prune_expired(NOW);
    assert_eq!(wa.len(), 1);
    wb.prune_expired(NOW + MAX_SAVED_PROJECTION_IDLE_SECS);
    assert_eq!((wa.len(), wb.pool_len(), wb.pool_total_bytes()), (0, 0, 0));
}

#[gpui::test]
fn perffix_p2_mounted_windows_share_one_pool_and_drop_on_close(cx: &mut gpui::TestAppContext) {
    crate::install_test_guards();
    let open = |cx: &mut gpui::TestAppContext| {
        cx.open_window(gpui::size(gpui::px(640.0), gpui::px(480.0)), |_, a| {
            crate::WingsWorkspace::from_loaded(
                LoadedWorkspace::empty(None),
                crate::ConnectionMode::Connected,
                crate::RuntimeOptions::default(),
                a,
            )
        })
    };
    let w1 = open(cx);
    let w2 = open(cx);
    let p1 = w1
        .read_with(cx, |ws, _| ws.live.project_cache.saved_projections.pool())
        .unwrap();
    let shared = w2
        .read_with(cx, |ws, _| {
            std::rc::Rc::ptr_eq(&ws.live.project_cache.saved_projections.pool().0, &p1.0)
        })
        .unwrap();
    assert!(shared, "two mounted windows must share one app-wide pool");
    let url = "https://gw-a.invalid";
    w2.update(cx, |ws, _, _| {
        let sp = &mut ws.live.project_cache.saved_projections;
        let owner_id = sp.owner_id;
        sp.insert(
            SavedProjection {
                owner_id,
                parked_at_s: NOW,
                url: url.into(),
                profile: "default".into(),
                stored_id: "w2-chat".into(),
                token: 1,
                finished: Finished::default(),
                messages: Messages::default(),
                tail_rows: Vec::new(),
                items: ChatItemsSummary::default(),
                artifacts: ArtifactIndex::default(),
                row_ts: Box::new([]),
                bytes: 2 * 1024 * 1024,
            },
            0,
            url.into(),
        );
    })
    .unwrap();
    assert_eq!(
        w1.read_with(cx, |ws, _| ws
            .live
            .project_cache
            .saved_projections
            .pool_len())
            .unwrap(),
        1
    );
    w2.update(cx, |_, w, _| w.remove_window()).unwrap();
    cx.run_until_parked();
    assert_eq!(
        w1.read_with(cx, |ws, _| ws
            .live
            .project_cache
            .saved_projections
            .pool_len())
            .unwrap(),
        0,
        "closing window 2 must release its parked projections from the shared pool"
    );
}
