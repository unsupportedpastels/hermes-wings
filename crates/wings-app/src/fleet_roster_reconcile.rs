//! Reconciles hydrated remote peer session summaries into [`Client`]'s
//! owner-qualified Bot Chat unread markers, watermarks, and `owner_rosters`.
use super::{InstallMap, RemoteSessionSummaries, SummaryMap, first_str};
use serde_json::{Map, Value};
use wings_protocol::core::Client;
use wings_protocol::core::subagents::LiveWorkEntry;
use wings_protocol::core::unread_owner::{
    CanonicalSample, LiveReadSample, OwnerScope, PendingWatermark, RemoteTurnState, WorkMap,
    bot_unread_key, normalize_connection_id, normalize_profile,
};

fn parse_canonical_sample(obj: &Map<String, Value>) -> Option<CanonicalSample> {
    let id = first_str(&[obj.get("id")])?;
    let resolved_id = first_str(&[
        obj.get("resolved_id"),
        obj.get("resolvedId"),
        obj.get("session_id"),
    ]);
    let last_active = obj
        .get("last_active")
        .or_else(|| obj.get("lastActive"))
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v >= 0.0)
        .unwrap_or(0.0);
    let message_count = obj
        .get("message_count")
        .or_else(|| obj.get("messageCount"))
        .and_then(Value::as_u64);
    let live_message_count = obj
        .get("live_message_count")
        .or_else(|| obj.get("liveMessageCount"))
        .and_then(Value::as_u64);
    Some(CanonicalSample {
        id,
        resolved_id,
        last_active,
        message_count,
        live_message_count,
    })
}

fn parse_turn_state(obj: &Map<String, Value>) -> Option<RemoteTurnState> {
    let bool_field = |a, b| obj.get(a).or_else(|| obj.get(b)).and_then(Value::as_bool);
    if bool_field("needs_input", "needsInput") == Some(true) {
        return Some(RemoteTurnState::NeedsInput);
    }
    if bool_field("running", "busy") == Some(true) {
        return Some(RemoteTurnState::Working);
    }
    let state = obj
        .get("status")
        .or_else(|| obj.get("state"))
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if state.eq_ignore_ascii_case("needs_input")
        || state.eq_ignore_ascii_case("waiting_input")
        || state.eq_ignore_ascii_case("awaiting_approval")
    {
        Some(RemoteTurnState::NeedsInput)
    } else if state.eq_ignore_ascii_case("running")
        || state.eq_ignore_ascii_case("working")
        || state.eq_ignore_ascii_case("busy")
    {
        Some(RemoteTurnState::Working)
    } else if state.eq_ignore_ascii_case("unknown") {
        Some(RemoteTurnState::Unknown)
    } else {
        None
    }
}

fn parse_work_entry(obj: &Map<String, Value>, is_worker: bool) -> Option<(String, LiveWorkEntry)> {
    let sid = first_str(&[
        obj.get("resolved_id"),
        obj.get("resolvedId"),
        obj.get("session_id"),
        obj.get("id"),
    ])?;
    let subagents = obj.get("subagents").and_then(Value::as_u64).unwrap_or(0) as usize;
    let bg_val = obj.get("background");
    let bg_count = bg_val.and_then(Value::as_u64).unwrap_or(0) as usize;
    let bg_flag = usize::from(bg_val.and_then(Value::as_bool) == Some(true));
    let worker_active = is_worker
        && obj
            .get("running")
            .or_else(|| obj.get("busy"))
            .and_then(Value::as_bool)
            == Some(true);
    let background = bg_count.max(bg_flag).max(usize::from(worker_active));
    (subagents > 0 || background > 0).then_some((
        sid,
        LiveWorkEntry {
            subagents,
            background,
            tasks: Vec::new(),
        },
    ))
}

fn collect_work_entries(summary: &RemoteSessionSummaries) -> WorkMap {
    let mut entries = WorkMap::new();
    for (val, is_worker) in [
        (summary.canonical_session.as_ref(), false),
        (summary.last_session.as_ref(), false),
        (summary.worker_session.as_ref(), true),
    ] {
        if let Some(Value::Object(obj)) = val
            && let Some((sid, entry)) = parse_work_entry(obj, is_worker)
        {
            let slot = entries.entry(sid).or_default();
            slot.subagents = slot.subagents.max(entry.subagents);
            slot.background = slot.background.max(entry.background);
        }
    }
    entries
}

/// Invalidates prior installation-owned unread state for searchable non-active peers
/// whose known `install_id` changed, even when follow-up hydration fails or is empty.
pub(crate) fn sync_roster_installs(
    client: &mut Client,
    active: &str,
    installs: &InstallMap,
) -> bool {
    let active_roster = normalize_connection_id(Some(active)).to_owned();
    let active_client = normalize_connection_id(Some(&client.unread_connection_id())).to_owned();
    let mut changed = false;
    client.with_unread_owner_mut(|s| {
        for (cid, iid) in installs {
            let conn = normalize_connection_id(Some(cid));
            if conn == active_roster || conn == active_client {
                continue;
            }
            changed |= s.sync_connection_install(conn, iid.as_deref());
        }
    });
    changed
}

/// Applies freshly hydrated remote peer summaries into `client`'s unread-owner store
/// and owner-scoped live work rosters, skipping snapshots that predate a read/switch.
pub(crate) fn reconcile_remote_summaries(
    client: &mut Client,
    summaries: &SummaryMap,
    snapshot_rev: u64,
) -> bool {
    let active_conn = normalize_connection_id(Some(&client.unread_connection_id())).to_owned();
    let mut changed = false;
    for ((cid, iid, prof), summary) in summaries {
        let conn = normalize_connection_id(Some(cid));
        let profile = normalize_profile(prof);
        if conn == active_conn {
            continue;
        }
        changed |=
            client.with_unread_owner_mut(|s| s.sync_connection_install(conn, iid.as_deref()));
        if let Some(val) = summary.canonical_session.as_ref() {
            let scope = OwnerScope::new(conn, profile);
            let key = bot_unread_key(Some(conn), profile);
            client.with_unread_owner_mut(|s| {
                if s.predates_read(conn, profile, Some(snapshot_rev)) {
                    return;
                }
                match val {
                    Value::Null => {
                        let _ = s.observe_canonical(&key, None, 0.0, true);
                    }
                    Value::Object(obj) => {
                        let Some(cs) = parse_canonical_sample(obj) else {
                            return;
                        };
                        let prev_at = s
                            .watermarks
                            .get(&key)
                            .and_then(|w| w.canonical.as_ref())
                            .map_or(0.0, |b| b.at);
                        if cs.last_active >= prev_at {
                            s.record_polled_canonical_owner(conn, profile, &cs.id, cs.tip());
                        }
                        let turn = parse_turn_state(obj);
                        if matches!(
                            turn,
                            Some(RemoteTurnState::Working | RemoteTurnState::NeedsInput)
                        ) {
                            let pending = PendingWatermark {
                                tip: cs.tip().to_owned(),
                                count: cs.message_count,
                                read: false,
                            };
                            s.observe_pending(&key, Some(pending), cs.last_active);
                            return;
                        }
                        let focused = s
                            .bot_chat_unread_owner(cs.tip(), &scope)
                            .or_else(|| s.bot_chat_unread_owner(&cs.id, &scope))
                            .is_some_and(|o| o.focused);
                        if focused {
                            let tip = cs.tip().to_owned();
                            let rev = s.advance_roster_revision();
                            let _ = s.observe_live_read(
                                &key,
                                &tip,
                                rev,
                                LiveReadSample::Observed { chat: cs, turn },
                            );
                        } else if s.observe_canonical(&key, Some(&cs), cs.last_active, false) {
                            let _ =
                                s.record_polled_finish(conn, profile, &cs.id, Some(snapshot_rev));
                            let _ = s.mark_session_unread_finished(&cs.id, profile, Some(conn));
                            changed = true;
                        }
                    }
                    _ => {}
                }
            });
        }
        let entries = collect_work_entries(summary);
        let roster_changed = client.with_unread_owner(|s| {
            let cur = s.owner_rosters.get(&(conn.to_owned(), profile.to_owned()));
            if entries.is_empty() {
                cur.is_some()
            } else {
                cur != Some(&entries)
            }
        });
        if roster_changed {
            client.set_owner_roster_entries(conn, profile, entries);
            changed = true;
        }
    }
    changed
}
