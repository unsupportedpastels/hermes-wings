//! Older chats: one page per "Load more", per agent and per project (`RELOAD-RULES.md`).
//!
//! A page is `GET /api/sessions?order=recent` at the offset where the loaded list ends, so rows
//! already loaded are not read again. A few rows overlap: when the first of them is unknown,
//! chats above were deleted since, and the read steps back to close the gap.

use std::collections::HashMap;
use std::time::Duration;

use gpui::{App, BorrowAppContext, Context, Global, Window};
use serde_json::{Value, json};
use wings_protocol::core::Client;
use wings_protocol::core::sessions::PageOutcome;
use wings_protocol::http_proxy::HttpProxyClient;
use wings_protocol::sidebar_model::SidebarSession;
use wings_sidebar::chat_list::LoadOlder;

use super::removed::{ReadMark, mark, retain_present};
use super::{ConnKey, SyncKey, conn_key, fan_out_siblings, rest_client, with_shared};
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_client::live_pump;
use crate::live_rest::cond::proxy_get_conditional;
use crate::live_rest::{parse_project_sessions_response, percent_encode};
use crate::workspace::WingsWorkspace;
use crate::workspace_mutations::norm_profile;

/// The most rows `GET /api/sessions` returns.
pub(crate) const PAGE_ROWS: usize = 100;
/// Main's `PROJECT_SESSIONS_PAGE_SIZE`.
const PROJECT_PAGE_ROWS: usize = 25;
const OVERLAP: usize = 5;
/// Reads one "Load more" may need when chats above it were deleted or everything was known.
const MAX_READS: usize = 4;
/// A first page this long may have more behind it when the server gave no total.
const FULL_FIRST_PAGE: usize = 64;
/// Loaded older pages checked again after a reconnect; the rest is loaded again on request.
const RECHECK_PAGES: usize = 5;
/// Rechecked pages share rows, or a chat deleted right between two of them would go unnoticed.
const RECHECK_STEP: usize = PAGE_ROWS - OVERLAP;
const RECHECK_DELAY: Duration = Duration::from_secs(2);
/// Routine runs have their own list, and the rest never shows in the sidebar.
const EXCLUDED: &str = "cron,acp,kanban,oneshot,subagent,tool";

/// Expected window after one explicit request; the overlap is already on screen.
pub(crate) fn next_window(listed: usize) -> usize {
    listed.saturating_sub(OVERLAP).saturating_add(PAGE_ROWS)
}

/// Where the next page of one agent starts.
#[derive(Clone, Copy, Debug, Default)]
struct Pager {
    /// Server position after the last page read; `None` before the first.
    next: Option<usize>,
    end: bool,
    loading: bool,
    failed: bool,
}

/// Where the next page of one project starts.
#[derive(Clone, Debug, Default)]
struct ProjectPager {
    cursor: Option<String>,
    loading: bool,
    failed: bool,
}

/// Paging positions, shared by every window on one connection.
#[derive(Default)]
struct OlderGlobal {
    key: Option<ConnKey>,
    agents: HashMap<String, Pager>,
    projects: HashMap<(String, String), ProjectPager>,
}
impl Global for OlderGlobal {}

fn with_older<R>(key: &ConnKey, cx: &mut App, f: impl FnOnce(&mut OlderGlobal) -> R) -> R {
    cx.update_default_global::<OlderGlobal, _>(|g, _| {
        if g.key.as_ref() != Some(key) {
            *g = OlderGlobal {
                key: Some(key.clone()),
                ..OlderGlobal::default()
            };
        }
        f(g)
    })
}

struct Page {
    /// Rows at their own place in the list, without the pins the server appends.
    rows: Vec<Value>,
    /// Position after the last row.
    next: usize,
    end: bool,
}

/// Reads one page. `Ok(None)` means nothing changed since it was last read.
fn fetch_page(
    http: &HttpProxyClient,
    profile: &str,
    offset: usize,
    skip_unchanged: bool,
) -> Result<Option<Page>, String> {
    let query = format!(
        "limit={PAGE_ROWS}&offset={offset}&order=recent&min_messages=1&exclude_sources={}&profile={}",
        percent_encode(EXCLUDED),
        percent_encode(profile)
    );
    let Some(value) = proxy_get_conditional(
        http,
        "/api/sessions",
        Some(query),
        "older chats",
        skip_unchanged,
    )?
    else {
        return Ok(None);
    };
    let rows = value["sessions"]
        .as_array()
        .ok_or("invalid older chats response")?;
    let total = value["total"]
        .as_u64()
        .and_then(|n| usize::try_from(n).ok());
    let here = total.map_or(PAGE_ROWS, |t| t.saturating_sub(offset).min(PAGE_ROWS));
    let rows: Vec<Value> = rows.iter().take(here).cloned().collect();
    let next = offset + rows.len();
    Ok(Some(Page {
        end: rows.is_empty() || total.map_or(rows.len() < PAGE_ROWS, |t| next >= t),
        rows,
        next,
    }))
}

/// Merges a page into the open list, without chats removed since it was requested. `None` when
/// the window has moved on to another gateway or agent.
fn apply_page(
    ws: &WingsWorkspace,
    (key, profile, generation): (&ConnKey, &str, u64),
    (mut page, sent): (Page, ReadMark),
    cx: &mut App,
) -> Option<PageOutcome> {
    if ws.is_stale_conn(generation)
        || norm_profile(cx.global::<Pcg>().0.profile()) != norm_profile(profile)
    {
        return None;
    }
    retain_present(&mut page.rows, key, sent, cx, |r| {
        let id = r["session_id"].as_str().or_else(|| r["id"].as_str());
        (profile.to_owned(), id.unwrap_or_default().to_owned())
    });
    Some(cx.update_global::<Pcg, _>(|g, _| g.0.apply_session_page(&page.rows)))
}

/// Runs `job` on its own thread and waits for its answer.
async fn off_thread<T: Send + 'static>(job: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    let (tx, rx) = async_channel::bounded(1);
    std::thread::Builder::new()
        .name("wings-older-chats".into())
        .spawn(move || {
            let _ = tx.send_blocking(job());
        })
        .ok()?;
    rx.recv().await.ok()
}

fn agent_state(client: &Client, usage: Option<usize>, pager: Pager, restore: usize) -> LoadOlder {
    if pager.loading {
        return LoadOlder::Loading;
    }
    if pager.failed {
        return LoadOlder::Failed;
    }
    let listed = client.listed_for_paging();
    let more = !pager.end
        && (pager.next.is_some()
            || !client.cursor.is_empty()
            || usage.map_or(
                listed >= FULL_FIRST_PAGE || (listed > 0 && listed < restore),
                |total| total > listed,
            ));
    if more {
        LoadOlder::Ready
    } else {
        LoadOlder::None
    }
}

/// Copies the paging state into the sidebar. Returns `true` when a row changed.
pub(crate) fn sync_sidebar(ws: &mut WingsWorkspace, cx: &mut App) -> bool {
    let Some(key) = conn_key(ws, cx) else {
        return false;
    };
    crate::chat_search::expansion::on_projection(ws, cx);
    let profile = ws.workspace.active_profile.clone();
    let (pager, projects) = with_older(&key, cx, |g| {
        let pager = g.agents.get(&profile).copied().unwrap_or_default();
        let projects: HashMap<_, _> = g
            .projects
            .iter()
            .map(|(k, p)| {
                let state = match p {
                    ProjectPager { loading: true, .. } => LoadOlder::Loading,
                    ProjectPager { failed: true, .. } => LoadOlder::Failed,
                    ProjectPager {
                        cursor: Some(_), ..
                    } => LoadOlder::Ready,
                    ProjectPager { .. } => LoadOlder::None,
                };
                (k.clone(), state)
            })
            .collect();
        (pager, projects)
    });
    let client = &cx.global::<Pcg>().0;
    let state = if client.phase == wings_protocol::core::Phase::Online
        && norm_profile(client.profile()) == norm_profile(&profile)
    {
        let usage = ws.live.cached_profile_usage.get(&profile).copied();
        let restore = crate::chat_search::expansion::restore_window(ws, &profile, cx);
        agent_state(client, usage, pager, restore)
    } else {
        LoadOlder::None
    };
    let older = HashMap::from([(profile, state)]);
    let list = &mut ws.workspace.sidebar.chat_list;
    let changed = list.older != older || list.project_older != projects;
    (list.older, list.project_older) = (older, projects);
    changed
}

/// Shows the new paging state here and in the other windows of this connection.
fn publish(
    ws: &mut WingsWorkspace,
    key: &ConnKey,
    w: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    live_pump::sync_for_window(ws, w, cx, false);
    fan_out_siblings(w.window_handle(), key, cx, |_| true);
}

/// Loads the next page of the active agent's older chats.
pub(crate) fn load_older(
    ws: &mut WingsWorkspace,
    w: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    if let Some(http) = rest_client(ws) {
        load_older_with_http(ws, http, w, cx);
    }
}

pub(crate) fn load_older_with_http(
    ws: &mut WingsWorkspace,
    http: HttpProxyClient,
    w: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    let profile = ws.workspace.active_profile.clone();
    let Some(key) = conn_key(ws, cx) else {
        return;
    };
    let listed = cx.global::<Pcg>().0.listed_for_paging();
    let start = with_older(&key, cx, |g| {
        let pager = g.agents.entry(profile.clone()).or_default();
        if pager.loading || pager.end {
            return None;
        }
        (pager.loading, pager.failed) = (true, false);
        Some(pager.next.unwrap_or(listed).saturating_sub(OVERLAP))
    });
    let Some(mut offset) = start else {
        return;
    };
    sync_sidebar(ws, cx);
    cx.notify();
    let generation = ws.live.connection_generation;
    cx.spawn_in(w, async move |weak, cx| {
        let mut last = None;
        for _ in 0..MAX_READS {
            let Ok(sent) = cx.update(|_, cx| mark(cx)) else {
                return;
            };
            let (c, p) = (http.clone(), profile.clone());
            let page = off_thread(move || fetch_page(&c, &p, offset, false)).await;
            let Some(Ok(Some(page))) = page else {
                last = None;
                break;
            };
            let (next, end) = (page.next, page.end);
            let applied = weak.update_in(cx, |ws, _, cx| {
                apply_page(ws, (&key, &profile, generation), (page, sent), cx)
            });
            let Ok(Some(out)) = applied else {
                last = None;
                break;
            };
            last = Some((next, end));
            if !out.joined && offset > 0 {
                offset = offset.saturating_sub(PAGE_ROWS / 2);
            } else if out.added == 0 && !end {
                offset = next;
            } else {
                break;
            }
        }
        let _ = weak.update_in(cx, |ws, w, cx| {
            with_older(&key, cx, |g| {
                let pager = g.agents.entry(profile).or_default();
                pager.loading = false;
                match last {
                    Some((next, end)) => {
                        pager.next = Some(next.max(pager.next.unwrap_or(0)));
                        pager.end = end;
                    }
                    None => pager.failed = true,
                }
            });
            publish(ws, &key, w, cx);
        });
    })
    .detach();
}

/// Checks loaded older pages once after a gap in the event stream (reconnect, full refresh).
///
/// Unchanged pages answer 304. Nothing is read unless the user had loaded older chats.
pub(crate) fn recheck_after_gap(
    ws: &mut WingsWorkspace,
    http: Option<HttpProxyClient>,
    w: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    if cx.global::<Pcg>().0.paged_sessions() == 0 {
        return;
    }
    let (Some(http), Some(key)) = (http.or_else(|| rest_client(ws)), conn_key(ws, cx)) else {
        return;
    };
    let profile = ws.workspace.active_profile.clone();
    let sk = SyncKey::Custom(format!("older-recheck:{profile}"));
    let Some(tok) = with_shared(cx, |g| g.begin(&key, sk.clone(), true)) else {
        return;
    };
    let generation = ws.live.connection_generation;
    cx.spawn_in(w, async move |weak, cx| {
        cx.background_executor().timer(RECHECK_DELAY).await;
        let listed = cx
            .update(|_, cx| cx.global::<Pcg>().0.listed_for_paging())
            .unwrap_or_default();
        let (mut offset, mut ok, mut changed, mut end) = (0, true, false, false);
        while offset < listed.min(RECHECK_PAGES * RECHECK_STEP) && ok && !end {
            let Ok(sent) = cx.update(|_, cx| mark(cx)) else {
                return;
            };
            let (c, p) = (http.clone(), profile.clone());
            match off_thread(move || fetch_page(&c, &p, offset, true)).await {
                Some(Ok(None)) => {}
                Some(Ok(Some(page))) => {
                    end = page.end;
                    let out = weak.update_in(cx, |ws, _, cx| {
                        apply_page(ws, (&key, &profile, generation), (page, sent), cx)
                    });
                    match out {
                        Ok(Some(o)) => changed |= o.added + o.removed + o.updated > 0,
                        _ => ok = false,
                    }
                }
                _ => ok = false,
            }
            offset += RECHECK_STEP;
        }
        let _ = weak.update_in(cx, |ws, w, cx| {
            with_shared(cx, |g| g.finish(&key, &sk, tok, ok));
            if !ok || ws.is_stale_conn(generation) {
                return;
            }
            let keep = RECHECK_PAGES * RECHECK_STEP;
            let dropped = cx.update_global::<Pcg, _>(|g, _| g.0.drop_paged_after(keep));
            with_older(&key, cx, |g| {
                let pager = g.agents.entry(profile).or_default();
                if dropped > 0 {
                    (pager.next, pager.end) = (Some(keep), false);
                }
            });
            if changed || dropped > 0 {
                publish(ws, &key, w, cx);
            }
        });
    })
    .detach();
}

/// Records whether a project's first page has more behind it.
pub(super) fn note_project_page(
    key: &ConnKey,
    project: &(String, String),
    reply: &Value,
    cx: &mut App,
) {
    let cursor = next_project_cursor(reply);
    with_older(key, cx, |g| {
        let pager = ProjectPager {
            cursor,
            ..ProjectPager::default()
        };
        g.projects.insert(project.clone(), pager);
    });
}

fn next_project_cursor(reply: &Value) -> Option<String> {
    let node = &reply["project"];
    node["nextCursor"]
        .as_str()
        .filter(|c| node["hasMore"] == true && !c.is_empty())
        .map(str::to_owned)
}

/// Loads the next page of a project's older chats.
pub(crate) fn load_older_in_project(
    ws: &mut WingsWorkspace,
    profile: &str,
    project_id: &str,
    w: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    let Some(key) = conn_key(ws, cx) else {
        return;
    };
    let id = (norm_profile(profile).to_owned(), project_id.to_owned());
    let (cursor, failed) = with_older(&key, cx, |g| {
        let pager = g.projects.entry(id.clone()).or_default();
        if pager.loading {
            return (None, false);
        }
        pager.loading = pager.cursor.is_some() && !pager.failed;
        (pager.cursor.clone(), pager.failed)
    });
    if failed {
        // The server forgets old cursors; a fresh first page brings a new one.
        with_older(&key, cx, |g| g.projects.remove(&id));
        with_shared(cx, |g| {
            g.project_sessions.remove(&id);
            g.flights
                .remove(&SyncKey::ProjectSessions(id.0.clone(), id.1.clone()));
        });
        ws.live.fetched_project_sessions.remove(&id);
        ws.fetch_project_sessions(&id.0, &id.1, w, cx);
        sync_sidebar(ws, cx);
        return cx.notify();
    }
    let Some(cursor) = cursor else {
        return;
    };
    sync_sidebar(ws, cx);
    cx.notify();
    let sent = mark(cx);
    let params = json!({
        "cursor": cursor, "limit": PROJECT_PAGE_ROWS, "profile": id.0, "project_id": id.1,
    });
    let rx = cx.update_global::<Pcg, _>(|g, _| {
        g.0.agent_rpc(Some(&id.0), "projects.project_sessions", params)
    });
    let (generation, conn) = (
        ws.live.connection_generation,
        ws.workspace.connection_id.clone(),
    );
    cx.spawn_in(w, async move |weak, cx| {
        let reply = rx.recv().await.ok().and_then(Result::ok);
        let _ = weak.update_in(cx, |ws, w, cx| {
            // A first page read meanwhile replaced the cursor; this answer is for the old one.
            let current = with_older(&key, cx, |g| {
                let pager = g.projects.get_mut(&id);
                let Some(p) = pager.filter(|p| p.cursor.as_ref() == Some(&cursor)) else {
                    return false;
                };
                (p.loading, p.failed) = (false, reply.is_none());
                if let Some(reply) = &reply {
                    p.cursor = next_project_cursor(reply);
                }
                true
            });
            if !current || ws.is_stale_conn(generation) {
                return;
            }
            if let Some(reply) = reply {
                let mut page = parse_project_sessions_response(&reply, &id.1, &id.0, &conn);
                retain_present(&mut page, &key, sent, cx, |r| (id.0.clone(), r.id.clone()));
                let append = |rows: &mut Vec<SidebarSession>| {
                    for row in &page {
                        if !rows.iter().any(|r| r.id == row.id) {
                            rows.push(row.clone());
                        }
                    }
                };
                let rows = with_shared(cx, |g| {
                    let rows = g.project_sessions.entry(id.clone()).or_default();
                    append(rows);
                    rows.clone()
                });
                let set = |ws: &mut WingsWorkspace| {
                    ws.live
                        .cached_project_sessions
                        .insert(id.clone(), rows.clone());
                };
                set(ws);
                live_pump::sync_for_window(ws, w, cx, false);
                fan_out_siblings(w.window_handle(), &key, cx, |sib| {
                    set(sib);
                    true
                });
            } else {
                publish(ws, &key, w, cx);
            }
        });
    })
    .detach();
}

#[cfg(test)]
#[path = "older_chats_tests.rs"]
mod tests;
