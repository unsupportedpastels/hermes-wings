//! Reads of the project list and of the chats inside a project folder.
//!
//! The list comes over HTTP, which is compressed and answers `304` when nothing changed;
//! gateways without that route are asked over RPC. One folder's chats cost the gateway a pass
//! over every chat it stores, so only a folder that is open on screen is read, one at a time.

use std::collections::HashMap;

use gpui::{BorrowAppContext, Context, Window};
use serde_json::{Value, json};
use wings_protocol::http_proxy::HttpProxyClient;
use wings_protocol::sidebar_model::PortalProject;
use wings_sidebar::model::SidebarSection;

use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_client::{PROJECT_SESSIONS_LIMIT, live_pump};
use crate::live_rest::cond::{ProjectsTree, fetch_projects_tree};
use crate::live_rest::{parse_project_sessions_response, parse_projects_response};
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::workspace_mutations::norm_profile;

use super::{
    SyncKey, conn_key, fan_out_siblings, older, removed, repair, rest_client, with_shared,
};

/// Only `projects.list` reports membership. A tree refresh about chats alone must keep it,
/// including when only the list changed and the HTTP tree answered 304.
pub(crate) fn join_agents(
    rows: &mut [PortalProject],
    listed: Option<&Value>,
    previous: &[PortalProject],
) {
    let mut membership: HashMap<&str, Vec<String>> = HashMap::new();
    if let Some(list) = listed.and_then(|v| v["projects"].as_array()) {
        for project in list {
            if let Some(id) = project["id"].as_str()
                && let Some(agents) = project["agents"].as_array()
            {
                let names = agents
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect();
                membership.insert(id, names);
            }
        }
    } else {
        for project in previous {
            if let Some(agents) = &project.agents {
                membership.insert(&project.id, agents.clone());
            }
        }
    }
    for project in rows.iter_mut().filter(|p| p.is_explicit()) {
        if let Some(names) = membership.remove(project.id.as_str()) {
            project.agents = Some(names);
        }
    }
}

/// What a read of the project list has to find out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TreeRead {
    /// Projects, their order and which one is active.
    Full,
    /// Chats moved between projects; the projects themselves did not change.
    Membership,
}

#[cfg(test)]
#[path = "project_join_tests.rs"]
mod project_join_tests;

type RpcReply = async_channel::Receiver<Result<Value, String>>;

/// Reads the project list, or joins a read that is already on its way.
pub(crate) fn refresh_projects_tree(
    ws: &mut WingsWorkspace,
    profile: &str,
    force: bool,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    let http = rest_client(ws);
    refresh_projects_tree_with(ws, http, profile, (TreeRead::Full, force), window, cx);
}

fn tree_rpc(prof: &str, cx: &mut Context<WingsWorkspace>) -> RpcReply {
    let params = json!({ "profile": prof });
    cx.update_global::<Pcg, _>(|g, _| g.0.agent_rpc(Some(prof), "projects.tree", params))
}

/// Puts `rows` in the order of the ids in `order`; unknown ones keep their order at the end.
fn in_order<T>(rows: &mut [T], order: &[String], id: impl Fn(&T) -> &str) {
    let rank: HashMap<&str, usize> = order
        .iter()
        .enumerate()
        .map(|(at, id)| (id.as_str(), at))
        .collect();
    rows.sort_by_key(|row| rank.get(id(row)).copied().unwrap_or(usize::MAX));
}

/// The answers of one read, whichever way it went.
#[derive(Default)]
struct TreeAnswer {
    /// `None` when the server says the list shown is still right.
    projects: Option<Vec<PortalProject>>,
    order: Option<Vec<String>>,
    active: Option<Value>,
}

impl TreeAnswer {
    fn from_rpc(value: &Value, prof: &str) -> Self {
        let projects = parse_projects_response(value, prof);
        Self {
            order: Some(projects.iter().map(|p| p.id.clone()).collect()),
            projects: Some(projects),
            active: value.get("active_id").map(|id| json!({ "active_id": id })),
        }
    }

    /// The HTTP list is sorted by activity and names no active project; `projects.list` has
    /// both, for a few hundred bytes.
    fn from_http(projects: Option<Vec<PortalProject>>, listed: Option<&Value>) -> Self {
        let ids = listed.and_then(|v| v["projects"].as_array()).map(|rows| {
            let id = |r: &Value| r["id"].as_str().map(str::to_owned);
            rows.iter().filter_map(id).collect()
        });
        let active = listed.and_then(|v| v.get("active_id"));
        Self {
            projects,
            order: ids,
            active: active.map(|id| json!({ "active_id": id })),
        }
    }
}

// A saved remote name can be reused while the Home connection stays up.
fn remote_slot(cx: &gpui::App, profile: &str) -> Option<u64> {
    if wings_protocol::remote_owner::is_remote(profile) {
        cx.global::<Pcg>().0.project_target_slot(Some(profile))
    } else {
        None
    }
}

pub(crate) fn refresh_projects_tree_with(
    ws: &mut WingsWorkspace,
    http: Option<HttpProxyClient>,
    profile: &str,
    (what, force): (TreeRead, bool),
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    if !cx.has_global::<Pcg>() {
        return;
    }
    let Some(key) = conn_key(ws, cx) else {
        return;
    };
    let prof = norm_profile(profile).to_owned();
    let sk = SyncKey::ProjectsTree(prof.clone());
    let Some(tok) = with_shared(cx, |g| g.begin(&key, sk.clone(), force)) else {
        if !force
            && !with_shared(cx, |g| {
                g.slot_fetched(&key, &sk) || g.slot_in_flight(&key, &sk)
            })
        {
            ws.live.fetched_profiles.remove(&prof);
        }
        return;
    };
    let lost = repair::Lost::new(&key, &sk, tok);
    let generation = ws.live.connection_generation;
    let owner = remote_slot(cx, &prof);
    let (req_seq, tree_rev) = crate::project_rpcs_ext::begin_tree(ws, &prof);
    // The order and active project come from the same reply, but each
    // window fences local project edits with its own revision.
    let mut peers = HashMap::new();
    if what == TreeRead::Full {
        // A sibling may still be processing the reconnect and have no HTTP
        // handle yet. Snapshot only its local counter, never its project data.
        // The actual delivery below requires the matching live connection.
        for handle in cx.windows() {
            if handle != window.window_handle()
                && let Some(peer) = handle.downcast::<WingsWorkspace>()
                && let Ok(entity) = peer.entity(cx)
                && let Ok(sib) = peer.read(cx)
            {
                let rev = sib.live.projects_rpc.profile_edit_rev(&prof);
                peers.insert(entity.entity_id(), (sib.live.connection_generation, rev));
            }
        }
    }
    let retry_http = http.clone();
    let http = http.filter(|_| !with_shared(cx, |g| g.tree_over_rpc));
    // A list edited here since it was read is not the one the server would call unchanged.
    let has_local = with_shared(cx, |g| {
        let shared = g.projects.get(&prof);
        shared.is_some() && shared == ws.live.cached_projects.get(&prof)
    });
    let listed = (what == TreeRead::Full && retry_http.is_some()).then(|| {
        cx.update_global::<Pcg, _>(|g, _| {
            let params = json!({"profile":prof});
            if wings_protocol::remote_owner::is_remote(&prof) {
                g.0.agent_rpc(Some(&prof), PortalProject::METHOD_LIST, params)
            } else {
                g.0.project_rpc(Some(&prof), PortalProject::METHOD_LIST, params)
            }
        })
    });
    let first = match http {
        None => Err(tree_rpc(&prof, cx)),
        Some(http) => {
            let (tx, rx) = async_channel::bounded(1);
            let p = prof.clone();
            let thread = std::thread::Builder::new().name("wings-projects".into());
            let spawned = thread.spawn(move || {
                _ = tx.send_blocking(fetch_projects_tree(&http, &p, has_local));
            });
            match spawned {
                Ok(_) => Ok(rx),
                Err(_) => Err(tree_rpc(&prof, cx)),
            }
        }
    };
    cx.spawn_in(window, async move |weak, cx| {
        let mut over_rpc = None;
        let mut answer = None;
        let listed = match listed {
            Some(rx) => rx.recv().await.ok().and_then(Result::ok),
            None => None,
        };
        match first {
            Err(rpc) => over_rpc = Some(rpc),
            Ok(rx) => {
                let tree = rx.recv().await.unwrap_or(ProjectsTree::Failed);
                let no_route = matches!(tree, ProjectsTree::NoRoute);
                let read = match tree {
                    ProjectsTree::Read(value) => Some(Some(parse_projects_response(&value, &prof))),
                    ProjectsTree::Unchanged => Some(None),
                    ProjectsTree::NoRoute | ProjectsTree::Failed => None,
                };
                if let Some(projects) =
                    read.filter(|_| what == TreeRead::Membership || listed.is_some())
                {
                    answer = Some(TreeAnswer::from_http(projects, listed.as_ref()));
                } else {
                    over_rpc = weak
                        .update_in(cx, |this, _, cx| {
                            if this.is_stale_conn(generation) || owner != remote_slot(cx, &prof) {
                                return None;
                            }
                            with_shared(cx, |g| g.tree_over_rpc |= no_route && g.matches(&key));
                            Some(tree_rpc(&prof, cx))
                        })
                        .ok()
                        .flatten();
                }
            }
        }
        if let Some(rpc) = over_rpc {
            let value = rpc.recv().await.ok().and_then(Result::ok);
            answer = value.map(|v| TreeAnswer::from_rpc(&v, &prof));
        }
        let applied = weak.update_in(cx, |this, w, cx| {
            let same_owner = owner == remote_slot(cx, &prof);
            let (current, rerun) = with_shared(cx, |g| {
                // Retire the old flight without caching success or imposing backoff on
                // the replacement. Keep a refresh requested while it was in flight.
                let end = g.finish(&key, &sk, tok, !same_owner || answer.is_some());
                if end.0 && !same_owner {
                    g.flights.remove(&sk);
                }
                end
            });
            let cur_seq = this.live.projects_fetch_seq.get(&prof) == Some(&req_seq);
            if let Some(answer) = answer.filter(|_| same_owner) {
                let before = with_shared(cx, |g| g.projects.get(&prof).cloned());
                let old_order = || Some(before.as_ref()?.iter().map(|p| p.id.clone()).collect());
                let order: Option<Vec<String>> = answer.order.or_else(old_order);
                let mut ps = answer.projects.or(before.clone()).unwrap_or_default();
                join_agents(
                    &mut ps,
                    listed.as_ref(),
                    before.as_deref().unwrap_or_default(),
                );
                if let Some(order) = order {
                    in_order(&mut ps, &order, |p| &p.id);
                }
                let live_ids: std::collections::HashSet<String> = ps
                    .iter()
                    .filter(|p| p.is_explicit() && !p.archived)
                    .map(|p| p.id.clone())
                    .collect();
                let changed = !current
                    || with_shared(cx, |g| {
                        g.project_sessions
                            .retain(|(p, id), _| p != &prof || live_ids.contains(id));
                        g.flights.retain(|k, _| match k {
                            SyncKey::ProjectSessions(p, id) if p == &prof => live_ids.contains(id),
                            _ => true,
                        });
                        let same = before.as_ref() == Some(&ps);
                        if !same {
                            g.projects.insert(prof.clone(), ps.clone());
                        }
                        !same
                    });
                if !this.is_stale_conn(generation) && cur_seq {
                    if let Some(active) = &answer.active {
                        crate::project_rpcs_ext::on_tree(this, &prof, tree_rev, active);
                    }
                    if this.live.cached_projects.get(&prof) != Some(&ps) {
                        this.live.set_cached_projects(prof.clone(), ps.clone());
                    }
                    live_pump::sync_for_window(this, w, cx, false);
                    if current && (changed || answer.active.is_some()) {
                        super::visit_siblings(w.window_handle(), &key, cx, |sib, id| {
                            let mut active_changed = false;
                            if let Some(active) = &answer.active
                                && let Some(&(generation, rev)) = peers.get(&id)
                                && !sib.is_stale_conn(generation)
                                && sib.live.projects_rpc.profile_edit_rev(&prof) == rev
                            {
                                sib.live
                                    .projects_rpc
                                    .sync_target(generation, sib.gateway_url.as_deref());
                                sib.live.projects_rpc.record_active_from(&prof, active);
                                let shown = sib.workspace.sidebar.active_projects.get(&prof);
                                active_changed =
                                    shown.map(String::as_str) != sib.active_project_id(&prof);
                            }
                            sib.live.fetched_profiles.insert(prof.clone());
                            let differs = sib.live.cached_projects.get(&prof) != Some(&ps);
                            if differs {
                                sib.live.set_cached_projects(prof.clone(), ps.clone());
                            }
                            differs || active_changed
                        });
                    }
                }
            } else if this.live.connection_generation == generation && cur_seq {
                this.live.fetched_profiles.remove(&prof);
            }
            if rerun && !this.is_stale_conn(generation) {
                let what = (TreeRead::Full, true);
                refresh_projects_tree_with(this, retry_http, &prof, what, w, cx);
            }
        });
        lost.settle(applied, cx);
    })
    .detach();
}

/// The active agent's open project folders whose chats were not read yet.
fn unread_open_folders(ws: &WingsWorkspace) -> Vec<(String, String)> {
    let sb = &ws.workspace.sidebar;
    let prof = norm_profile(&ws.workspace.active_profile);
    let shown = ws.shell.sidebar_open
        && !sb.is_gateway_collapsed()
        && !sb.is_section_collapsed(SidebarSection::Projects)
        && !sb.is_agent_collapsed(prof);
    let open = sb.projects.iter().filter(|p| shown && p.expanded);
    open.map(|p| (prof.to_owned(), p.id.clone()))
        .filter(|key| !ws.live.fetched_project_sessions.contains(key))
        .collect()
}

/// Reads the next open folder, once the chat on screen is here and no other folder is read.
/// Runs with every sidebar sync, so the folder after it follows when its answer arrives.
pub(crate) fn load_open_folders(
    ws: &mut WingsWorkspace,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    if ws.connection_mode != ConnectionMode::Connected || !cx.has_global::<Pcg>() {
        return;
    }
    let folders = unread_open_folders(ws);
    if folders.is_empty() || !chat_is_here(cx) {
        return;
    }
    for (prof, id) in folders {
        let reading = with_shared(cx, |g| {
            let mut slots = g.flights.iter();
            slots.any(|(k, s)| matches!(k, SyncKey::ProjectSessions(..)) && s.is_in_flight())
        });
        if reading {
            return;
        }
        fetch_project_sessions_shared(ws, &prof, &id, window, cx);
        let key = (prof, id);
        if with_shared(cx, |g| g.project_sessions.contains_key(&key)) {
            // Another window had read it.
            ws.project_client_now(cx);
        }
    }
}

fn chat_is_here(cx: &Context<WingsWorkspace>) -> bool {
    let c = &cx.global::<Pcg>().0;
    let tab = c.tabs.get(c.selected);
    tab.is_none_or(|t| !c.opening_tab(t.view_id) && !t.history.is_loading())
}

/// Forgets the chats read for one folder, so the next look at it reads them again.
pub(crate) fn forget_folder(prof: &str, id: &str, cx: &mut Context<WingsWorkspace>) {
    let key = (norm_profile(prof).to_owned(), id.to_owned());
    with_shared(cx, |g| {
        g.project_sessions.remove(&key);
        g.flights.remove(&SyncKey::ProjectSessions(key.0, key.1));
    });
}

/// Reads one folder's chats once per connection and shares them with every window.
pub(crate) fn fetch_project_sessions_shared(
    ws: &mut WingsWorkspace,
    profile: &str,
    project_id: &str,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    let ok = ws.connection_mode == ConnectionMode::Connected
        && !project_id.trim().is_empty()
        && cx.has_global::<Pcg>();
    let Some(ckey) = ok.then(|| conn_key(ws, cx)).flatten() else {
        return;
    };
    let key = (norm_profile(profile).to_owned(), project_id.to_owned());
    let cached = with_shared(cx, |g| {
        g.reset_for(ckey.clone());
        g.project_sessions.get(&key).cloned()
    });
    if let Some(rows) = cached {
        if ws.live.fetched_project_sessions.insert(key.clone()) {
            ws.live.cached_project_sessions.insert(key, rows);
        }
        return;
    }
    if ws.live.fetched_project_sessions.contains(&key) {
        return;
    }
    let sk = SyncKey::ProjectSessions(key.0.clone(), key.1.clone());
    let Some(tok) = with_shared(cx, |g| g.begin(&ckey, sk.clone(), false)) else {
        // Unless another window reads it, this folder failed a moment ago and is tried later.
        if with_shared(cx, |g| {
            g.slot_in_flight(&ckey, &sk) || g.slot_fetched(&ckey, &sk)
        }) {
            ws.live.fetched_project_sessions.insert(key);
        }
        return;
    };
    ws.live.fetched_project_sessions.insert(key.clone());
    let lost = repair::Lost::new(&ckey, &sk, tok);
    let req_id = ws.live.next_project_session_req.wrapping_add(1);
    ws.live.next_project_session_req = req_id;
    ws.live.project_session_req.insert(key.clone(), req_id);
    let gen_id = ws.live.connection_generation;
    let cid = ws.workspace.connection_id.clone();
    let mark = removed::mark(cx);
    let p = json!({"project_id": key.1, "profile": key.0, "limit": PROJECT_SESSIONS_LIMIT});
    let rx = cx.update_global::<Pcg, _>(|g, _| {
        g.0.agent_rpc(Some(&key.0), "projects.project_sessions", p)
    });
    let origin = window.window_handle();
    cx.spawn_in(window, async move |weak, cx| {
        let res = rx.recv().await.ok().and_then(Result::ok);
        let applied = weak.update_in(cx, |this, win, cx| {
            let (current, _) = with_shared(cx, |g| g.finish(&ckey, &sk, tok, res.is_some()));
            if let Some(val) = res {
                let mut rows = parse_project_sessions_response(&val, &key.1, &key.0, &cid);
                removed::retain_present(&mut rows, &ckey, mark, cx, |r| {
                    (key.0.clone(), r.id.clone())
                });
                if current {
                    older::note_project_page(&ckey, &key, &val, cx);
                    with_shared(cx, |g| {
                        g.project_sessions.insert(key.clone(), rows.clone());
                    });
                }
                if !this.is_stale_conn(gen_id) && this.live.can_cache_project(&key, req_id) {
                    if this.live.cached_project_sessions.get(&key) != Some(&rows) {
                        this.live
                            .cached_project_sessions
                            .insert(key.clone(), rows.clone());
                    }
                    // Also reads the next open folder.
                    live_pump::sync_for_window(this, win, cx, false);
                    fan_out_siblings(origin, &ckey, cx, |sib| {
                        sib.live.fetched_project_sessions.insert(key.clone());
                        if sib.live.cached_project_sessions.get(&key) != Some(&rows) {
                            sib.live
                                .cached_project_sessions
                                .insert(key.clone(), rows.clone());
                            true
                        } else {
                            false
                        }
                    });
                }
            } else if this.live.connection_generation == gen_id
                && this.live.project_session_req.get(&key) == Some(&req_id)
            {
                this.live.fetched_project_sessions.remove(&key);
            }
        });
        lost.settle(applied, cx);
    })
    .detach();
}
/// Apply the acknowledged membership to every view of this connection, including the snapshot
/// a newly opened window will hydrate from. Retire earlier reads that still carry the old list.
pub(crate) fn publish_sharing(
    ws: &mut WingsWorkspace,
    change: &crate::workspace_actions::session_actions::project_crud::local::Sharing,
    cx: &mut Context<WingsWorkspace>,
) {
    let Some(key) = conn_key(ws, cx) else {
        return;
    };
    with_shared(cx, |g| {
        if g.matches(&key) {
            change.apply(&mut g.projects);
            g.project_sessions
                .retain(|(p, id), _| !change.removed(p, id));
            g.flights.retain(|k, _| match k {
                SyncKey::ProjectsTree(p) => !change.affected(p),
                SyncKey::ProjectSessions(p, id) => !change.removed(p, id),
                _ => true,
            });
        }
    });
    change.confirm(ws);
    crate::project_rpcs_ext::reproject(ws, cx);
    for handle in cx.windows() {
        let Some(win) = handle.downcast::<WingsWorkspace>() else {
            continue;
        };
        if win
            .entity(cx)
            .ok()
            .is_none_or(|e| e.entity_id() == cx.entity_id())
        {
            continue;
        }
        let _ = win.update(cx, |other, _, cx| {
            if other.is_live_mode() && conn_key(other, cx).as_ref() == Some(&key) {
                change.confirm(other);
                crate::project_rpcs_ext::reproject(other, cx);
                cx.notify();
            }
        });
    }
}
