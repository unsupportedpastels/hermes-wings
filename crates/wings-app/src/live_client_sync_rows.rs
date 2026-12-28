//! Single-row reads behind a scoped `sessions.changed`, applied in place to every
//! cache the sidebar draws a chat from.

use std::collections::{HashMap, HashSet};

use gpui::{AnyWindowHandle, AsyncApp, BorrowAppContext, Context, Window};
use serde_json::Value;
use wings_protocol::core::Phase;
use wings_protocol::core::sessions::{RowReadMark, SessionPatchOutcome};
use wings_protocol::http_proxy::HttpProxyClient;
use wings_protocol::sidebar_model::SidebarSession;

use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_client::{LiveState, live_pump};
use crate::live_project_rows::sidebar_filter as sf;
use crate::live_rest::cond::{SessionDetailResult, fetch_recent_rows, fetch_session_detail};
use crate::workspace::WingsWorkspace;

use super::repair::{Lost, request_live_states};
use super::rest::{refresh_routines_with_http, trigger_full_sessions_refresh};
use super::{ConnKey, SyncKey, conn_key, fan_out_siblings, with_shared};

type ProjectRows = HashMap<(String, String), Vec<SidebarSession>>;

/// Mirrors one changed row into the loaded project folders, moving it between them.
fn patch_project_rows(map: &mut ProjectRows, prof: &str, sid: &str, row: Option<&SidebarSession>) {
    for ((_, project), rows) in map.iter_mut().filter(|((p, _), _)| p == prof) {
        let Some(new) = row else {
            rows.retain(|r| r.id != sid);
            continue;
        };
        let owner = new.project_id.as_deref().filter(|p| !p.is_empty());
        let at = rows.iter().position(|r| r.id == sid);
        match (at, owner) {
            (Some(i), Some(own)) if own != project => {
                rows.remove(i);
            }
            (Some(i), _) => {
                let mut next = new.clone();
                next.connection_id.clone_from(&rows[i].connection_id);
                next.profile.clone_from(&rows[i].profile);
                next.project_id.clone_from(&rows[i].project_id);
                rows[i] = next;
            }
            (None, Some(own)) if own == project => rows.push(new.clone()),
            (None, _) => {}
        }
    }
}

/// Drops a deleted, archived or hidden chat from every sidebar cache of one window.
pub(super) fn forget_row(live: &mut LiveState, prof: &str, sid: &str) {
    live.dirty_refresh.session_meta.remove_session(prof, sid);
    if let Some(set) = live.cached_pinned.get_mut(prof) {
        set.remove(sid);
    }
    patch_project_rows(&mut live.cached_project_sessions, prof, sid, None);
}

pub(super) fn remove_deleted_ids(
    ws: &mut WingsWorkspace,
    key: &ConnKey,
    prof: &str,
    deleted: &[String],
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    if deleted.is_empty() {
        return false;
    }
    let mut removed = false;
    cx.update_global::<Pcg, _>(|g, _| {
        for id in deleted {
            g.0.forget_saved_chat(prof, id);
            removed |= g.0.remove_session_row(prof, id);
        }
    });
    super::removed::note(key, prof, deleted, cx);
    crate::chat_search::forget_removed(ws, deleted);
    for id in deleted {
        forget_row(&mut ws.live, prof, id);
    }
    with_shared(cx, |g| {
        if g.matches(key) {
            g.repair.patched_meta.insert(prof.to_owned());
            for id in deleted {
                patch_project_rows(&mut g.project_sessions, prof, id, None);
            }
            if let Some(rows) = g.session_meta.get_mut(prof) {
                rows.retain(|r| !deleted.iter().any(|d| d == &r.id));
            }
            if let Some(set) = g.pinned.get_mut(prof) {
                for id in deleted {
                    set.remove(id);
                }
            }
        }
    });
    removed
}

struct DetailTarget<'a> {
    key: &'a ConnKey,
    prof: &'a str,
    sid: &'a str,
    http: &'a HttpProxyClient,
    origin: AnyWindowHandle,
    mark: RowReadMark,
}

/// From this many changed chats one short list is cheaper than a read for each.
const SHORT_LIST_FROM: usize = 4;
/// The short list always carries every pinned chat; with many of them it pays off later.
const SHORT_LIST_FROM_MANY_PINS: usize = 15;
const MANY_PINS: usize = 50;

/// Reads the changed chats `sids` and puts them in place, without reading the whole list.
pub(super) fn fetch_and_patch_session_rows(
    ws: &mut WingsWorkspace,
    http: &HttpProxyClient,
    prof: &str,
    sids: Vec<String>,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    let Some(key) = conn_key(ws, cx) else {
        return;
    };
    let delta_key = |sid: &str| SyncKey::SessionDelta(prof.to_owned(), sid.to_owned());
    // A chat that is being read already is read once more when that answer is here.
    let begun: Vec<(String, u64)> = with_shared(cx, |g| {
        let begin = |sid: String| g.begin(&key, delta_key(&sid), true).map(|tok| (sid, tok));
        sids.into_iter().filter_map(begin).collect()
    });
    if begun.is_empty() {
        return;
    }
    let lost: Vec<Lost> = begun
        .iter()
        .map(|(sid, tok)| Lost::new(&key, &delta_key(sid), *tok))
        .collect();
    let mark = cx.update_global::<Pcg, _>(|g, _| g.0.row_read_mark());
    let pins = ws.live.cached_pinned.get(prof).map_or(0, HashSet::len);
    let from = if pins > MANY_PINS {
        SHORT_LIST_FROM_MANY_PINS
    } else {
        SHORT_LIST_FROM
    };
    let ids: Vec<String> = begun.iter().map(|(sid, _)| sid.clone()).collect();
    let (generation, p_s, http_c) = (ws.live.connection_generation, prof.to_owned(), http.clone());
    let (tx, rx) = async_channel::bounded(1);
    let b = std::thread::Builder::new().name("wings-session-delta".into());
    let spawned = b.spawn(move || {
        let listed = if ids.len() >= from {
            fetch_recent_rows(&http_c, &p_s, ids.len())
        } else {
            HashMap::new()
        };
        for id in ids {
            // An old chat that was renamed or pinned is not among the recent ones, and an
            // archived, deleted or internal one is in no list: each gets its own read.
            let res = listed.get(&id).cloned().map_or_else(
                || fetch_session_detail(&http_c, &p_s, &id),
                SessionDetailResult::Found,
            );
            if tx.send_blocking((id, res)).is_err() {
                return;
            }
        }
    });
    if spawned.is_err() {
        with_shared(cx, |g| {
            for (sid, tok) in &begun {
                g.finish(&key, &delta_key(sid), *tok, false);
            }
        });
        return;
    }
    let (origin, prof_o, http_retry) = (window.window_handle(), prof.to_owned(), http.clone());
    cx.spawn_in(window, async move |weak, cx| {
        let mut to_rerun = Vec::new();
        for ((sid, tok), lost) in begun.into_iter().zip(lost) {
            let res = rx
                .recv()
                .await
                .map_or(SessionDetailResult::Error, |(_, res)| res);
            let applied = weak.update_in(cx, |this, win, cx| {
                let ok = !matches!(res, SessionDetailResult::Error);
                let sk = SyncKey::SessionDelta(prof_o.clone(), sid.clone());
                let (current, rerun) = with_shared(cx, |g| g.finish(&key, &sk, tok, ok));
                if current && !this.is_stale_conn(generation) {
                    let target = DetailTarget {
                        key: &key,
                        prof: &prof_o,
                        sid: &sid,
                        http: &http_retry,
                        origin,
                        mark,
                    };
                    apply_detail_outcome(this, &target, res, win, cx);
                }
                rerun.then_some(sid)
            });
            match applied {
                Ok(queued) => {
                    if let Some(sid) = queued {
                        to_rerun.push(sid);
                    }
                    lost.settle(Ok::<(), ()>(()), cx);
                }
                Err(err) => lost.settle(Err::<(), _>(err), cx),
            }
        }
        if !to_rerun.is_empty() {
            let retry = weak.update_in(cx, |this, win, cx| {
                if !this.is_stale_conn(generation) {
                    fetch_and_patch_session_rows(this, &http_retry, &prof_o, to_rerun, win, cx);
                }
            });
            if retry.is_err() {
                AsyncApp::update(cx, |cx| {
                    with_shared(cx, |g| {
                        if g.matches(&key) {
                            g.repair.missed_profiles.insert(prof_o);
                        }
                    });
                });
            }
        }
    })
    .detach();
}

fn apply_detail_outcome(
    ws: &mut WingsWorkspace,
    t: &DetailTarget<'_>,
    res: SessionDetailResult,
    win: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    match res {
        SessionDetailResult::NotFound => {
            let deleted = vec![t.sid.to_owned()];
            if remove_deleted_ids(ws, t.key, t.prof, &deleted, cx) {
                live_pump::sync_for_window(ws, win, cx, false);
                fan_out_siblings(t.origin, t.key, cx, |sib| {
                    forget_row(&mut sib.live, t.prof, t.sid);
                    true
                });
            }
        }
        SessionDetailResult::Error => {
            trigger_full_sessions_refresh(ws, t.prof, Some(t.http), win, cx);
        }
        SessionDetailResult::Found(val) => {
            let outcome =
                cx.update_global::<Pcg, _>(|g, _| g.0.apply_session_row_read(t.prof, &val, t.mark));
            match outcome {
                SessionPatchOutcome::Superseded => {
                    cx.update_global::<Pcg, _>(|g, _| g.0.requeue_session(t.sid));
                }
                SessionPatchOutcome::OutOfScope => {
                    // The profile was switched away meanwhile: re-read it on return.
                    with_shared(cx, |g| g.repair.missed_profiles.insert(t.prof.to_owned()));
                }
                SessionPatchOutcome::Ignored { is_internal_child } => {
                    if is_internal_child {
                        with_shared(cx, |g| g.mark_ignored(t.sid.to_owned()));
                    }
                }
                SessionPatchOutcome::FallbackFullRefresh => {
                    trigger_full_sessions_refresh(ws, t.prof, Some(t.http), win, cx);
                }
                SessionPatchOutcome::Removed { archived_changed } => {
                    let deleted = vec![t.sid.to_owned()];
                    remove_deleted_ids(ws, t.key, t.prof, &deleted, cx);
                    if archived_changed || ws.workspace.sidebar.filter.show_archived {
                        sf::invalidate_archived_cache_for(&ws.live);
                    }
                    live_pump::sync_for_window(ws, win, cx, false);
                    fan_out_siblings(t.origin, t.key, cx, |sib| {
                        forget_row(&mut sib.live, t.prof, t.sid);
                        true
                    });
                }
                SessionPatchOutcome::Updated {
                    archived_changed,
                    is_cron,
                } => {
                    if is_cron {
                        cx.update_global::<Pcg, _>(|g, _| {
                            if g.0.phase == Phase::Online && !g.0.mail.unsupported {
                                g.0.refresh_mail();
                            }
                        });
                        // `cron.changed` only watches the gateway's own profile.
                        refresh_routines_with_http(ws, t.http, t.prof, true, win, cx);
                    }
                    ask_if_working(ws, t, &val, win, cx);
                    let meta = serde_json::from_value::<SidebarSession>(val.clone()).ok();
                    // The single-row route sends the stored `0`/`1`, the list routes a boolean.
                    let is_pinned = json_flag(&val, "pinned") || json_flag(&val, "is_pinned");
                    let meta = meta.map(|row| keep_lineage(ws, t.prof, &val, row));
                    if let Some(ref row) = meta {
                        let skip_projects = row.source.trim().eq_ignore_ascii_case("subagent");
                        if !skip_projects {
                            patch_project_rows(
                                &mut ws.live.cached_project_sessions,
                                t.prof,
                                t.sid,
                                Some(row),
                            );
                        }
                        ws.live
                            .dirty_refresh
                            .session_meta
                            .upsert_session(t.prof, row.clone());
                        with_shared(cx, |g| {
                            if g.matches(t.key) {
                                g.repair.patched_meta.insert(t.prof.to_owned());
                                if !skip_projects {
                                    let shared = &mut g.project_sessions;
                                    patch_project_rows(shared, t.prof, t.sid, Some(row));
                                }
                                let list = g.session_meta.entry(t.prof.to_owned()).or_default();
                                if let Some(slot) = list.iter_mut().find(|r| r.id == row.id) {
                                    *slot = row.clone();
                                } else {
                                    list.push(row.clone());
                                }
                            }
                        });
                    }
                    update_pinned_flag(&mut ws.live.cached_pinned, t.prof, t.sid, is_pinned);
                    with_shared(cx, |g| {
                        if g.matches(t.key) {
                            update_pinned_flag(&mut g.pinned, t.prof, t.sid, is_pinned);
                        }
                    });
                    if archived_changed || ws.workspace.sidebar.filter.show_archived {
                        sf::invalidate_archived_cache_for(&ws.live);
                    }
                    live_pump::sync_for_window(ws, win, cx, false);
                    let (p_c, s_c, meta_c) = (t.prof.to_owned(), t.sid.to_owned(), meta);
                    fan_out_siblings(t.origin, t.key, cx, |sib| {
                        if let Some(ref row) = meta_c {
                            if !row.source.trim().eq_ignore_ascii_case("subagent") {
                                let rows = &mut sib.live.cached_project_sessions;
                                patch_project_rows(rows, &p_c, &s_c, Some(row));
                            }
                            sib.live
                                .dirty_refresh
                                .session_meta
                                .upsert_session(&p_c, row.clone());
                        }
                        update_pinned_flag(&mut sib.live.cached_pinned, &p_c, &s_c, is_pinned);
                        true
                    });
                }
            }
        }
    }
}

fn update_pinned_flag(
    map: &mut HashMap<String, HashSet<String>>,
    prof: &str,
    sid: &str,
    pinned: bool,
) {
    let set = map.entry(prof.to_owned()).or_default();
    if pinned {
        set.insert(sid.to_owned());
    } else {
        set.remove(sid);
    }
}

fn json_flag(row: &Value, key: &str) -> bool {
    row[key].as_bool() == Some(true) || row[key].as_i64().is_some_and(|n| n != 0)
}

/// The single-row route names a compacted chat's previous segment as its parent and leaves
/// its lineage out; the list routes do the opposite. Keep what the list said.
fn keep_lineage(
    ws: &WingsWorkspace,
    prof: &str,
    val: &Value,
    mut row: SidebarSession,
) -> SidebarSession {
    let meta = ws.live.dirty_refresh.session_meta.for_profile(prof);
    if val.get("_lineage_root_id").is_none()
        && let Some(prev) = meta.iter().find(|r| r.id == row.id)
    {
        row.lineage_root_id.clone_from(&prev.lineage_root_id);
        row.lineage_ids.clone_from(&prev.lineage_ids);
    }
    if row.branched_from.is_none() {
        row.parent_session_id = None;
    }
    row
}

/// Asks which chats are working when a recently active chat, not open here, has changed:
/// only the live list knows, and no event reports it.
fn ask_if_working(
    ws: &mut WingsWorkspace,
    t: &DetailTarget<'_>,
    val: &Value,
    win: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    let c = &cx.global::<Pcg>().0;
    if val["is_active"] == true && !c.tab_shows_session(t.sid) && !c.is_listed_busy(t.sid) {
        request_live_states(ws, t.prof, win, cx);
    }
}
