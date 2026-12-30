//! The git strip's data and branch actions, always asked of the chat's gateway.
//!
//! Reads (`GET /api/git/status`, a few hundred bytes to about 40 KB for 200 changed files):
//! - once per folder and connection generation when a chat is shown, and again when a turn or tool
//!   ends, because the agent may have changed files;
//! - one after a branch or worktree action made here.
//!
//! `GET /api/git/worktrees` runs once per folder and again after such an action. Idle, streaming
//! and subagent updates cost nothing. All windows share one read per gateway and folder, with at
//! most one more queued behind it. Changes made outside Hermes show at the next of these moments.

use std::collections::HashMap;

use gpui::{App, BorrowAppContext, Global, Window};
use serde_json::{Value, json};
use wings_composer::model::{GitInfo, GitStrip, GitWorktree};
use wings_i18n::generated::strings as s;
use wings_protocol::core::types::ProjectDirectory;
use wings_shell::model::ToastTone;

use super::worktree::LowDisk;
use super::{Cx, Ws};
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_rest::percent_encode;
use crate::live_rest_ext::{MAX_STANDARD_JSON_BYTES, RestError, RestTarget, send_json};
use crate::workspace::draft_store::displayed_view_id;

const MAX_FOLDERS: usize = 64;

/// The displayed chat, as far as git is concerned.
pub(super) struct Look {
    pub(super) view: u64,
    pub(super) folder: Option<String>,
    pub(super) busy: bool,
    pub(super) online: bool,
}

/// What this window showed last, to notice arrivals and finished turns.
#[derive(Default)]
pub(super) struct Shown {
    at: Option<(u64, u64, Folder)>,
    busy: bool,
    tabs: HashMap<u64, (String, bool, bool)>,
}

/// A folder on one gateway.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct Folder {
    pub(super) gateway: String,
    pub(super) path: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Want {
    worktrees: bool,
}

#[derive(Default)]
struct Known {
    info: GitInfo,
    has_worktrees: bool,
    in_flight: bool,
    again: Option<Want>,
    generation: Option<u64>,
    reading_generation: Option<u64>,
}

/// What every window knows about git folders.
#[derive(Default)]
struct GitFolders(HashMap<Folder, Known>);

impl Global for GitFolders {}

/// One branch of the "Convert a branch" list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Branch {
    pub(crate) name: String,
    pub(crate) is_default: bool,
    pub(crate) is_remote: bool,
    /// The checkout it is open in.
    pub(crate) path: Option<String>,
}

type Fetched = Result<Value, String>;

fn target(ws: &Ws) -> Option<RestTarget> {
    RestTarget::capture(ws, None, None).ok().flatten()
}

// The gateway resolves the agent from the query, not the HTTP client's
// default. Use the same captured owner for branch lists and checkout writes.
fn agent(t: &RestTarget) -> String {
    let name = crate::workspace_mutations::norm_profile(t.profile.as_deref().unwrap_or_default());
    format!("profile={}", percent_encode(name))
}

fn get(t: &RestTarget, route: &str, folder: &str) -> Fetched {
    let query = Some(format!("path={}&{}", percent_encode(folder), agent(t)));
    let route = format!("/api/git/{route}");
    send_json(t, "GET", &route, query, None, MAX_STANDARD_JSON_BYTES).map_err(|e| e.to_string())
}

/// Creates a worktree. A gateway without the route says what to do about it.
fn add_worktree(t: &RestTarget, body: &Value) -> Fetched {
    let route = "/api/git/worktree/add";
    let made = send_json(
        t,
        "POST",
        route,
        Some(agent(t)),
        Some(body),
        MAX_STANDARD_JSON_BYTES,
    );
    made.map_err(|error| match &error {
        RestError::HttpStatus { detail, .. }
            if error.is_missing_route()
                && detail.as_deref().is_none_or(|text| text == "Not Found") =>
        {
            s::SIDEBAR_PROJECTS_WORKTREE_STALE_BACKEND.to_owned()
        }
        _ => error.to_string(),
    })
}

fn post(t: &RestTarget, route: &str, body: &Value) -> Fetched {
    let route = format!("/api/git/{route}");
    send_json(
        t,
        "POST",
        &route,
        Some(agent(t)),
        Some(body),
        MAX_STANDARD_JSON_BYTES,
    )
    .map_err(|e| e.to_string())
}

pub(super) fn sync(ws: &mut Ws, look: Look, cx: &mut Cx<'_>) {
    let was_busy = std::mem::replace(&mut ws.status_card.git.busy, look.busy);
    let target = look.online.then(|| target(ws)).flatten();
    let (Some(target), Some(path)) = (target, look.folder) else {
        if look.online {
            ws.status_card.git.at = None;
            show(ws, GitInfo::Unknown);
        }
        return;
    };
    if ws.status_card.git_updates.is_none() {
        let updates = cx.observe_global::<GitFolders>(|ws, cx| {
            show_known(ws, cx);
            cx.notify();
        });
        ws.status_card.git_updates = Some(updates);
    }
    let gateway = target.client.connection().url.clone();
    let conn_gen = target.connection_generation;
    invalidate_finished_tabs(ws, &gateway, cx);
    let folder = Folder { gateway, path };
    let at = Some((look.view, conn_gen, folder.clone()));
    let arrived = ws.status_card.git.at != at;
    let settled = !arrived && was_busy && !look.busy;
    ws.status_card.git.at = at;
    let fresh = cx
        .try_global::<GitFolders>()
        .and_then(|folders| folders.0.get(&folder))
        .is_some_and(|known| {
            known.generation == Some(conn_gen)
                || (known.in_flight && known.reading_generation == Some(conn_gen))
        });
    if (arrived && !fresh) || settled {
        read(target, folder, Want::default(), cx);
    }
    show_known(ws, cx);
}

fn invalidate_finished_tabs(ws: &mut Ws, gateway: &str, cx: &mut Cx<'_>) {
    let mut dirty = Vec::new();
    let mut next = HashMap::new();
    let client = &cx.global::<Pcg>().0;
    for tab in &client.tabs {
        if client
            .gateway_url_for(tab)
            .is_some_and(|url| url != gateway)
        {
            continue;
        }
        let path = tab
            .chat
            .cwd
            .as_deref()
            .or_else(|| tab.draft_directory.as_ref().map(|d| d.path.as_str()))
            .unwrap_or_default()
            .trim()
            .to_owned();
        let busy = tab.chat.busy;
        let running_tool = tab
            .chat
            .rows
            .iter()
            .any(|r| r.tool.is_some() && r.streaming);
        if let Some((prev_path, prev_busy, prev_tool)) = ws.status_card.git.tabs.get(&tab.view_id)
            && !prev_path.is_empty()
            && ((*prev_busy && !busy) || (*prev_tool && !running_tool))
        {
            dirty.push(prev_path.clone());
        }
        next.insert(tab.view_id, (path, busy, running_tool));
    }
    ws.status_card.git.tabs = next;
    if !dirty.is_empty() && cx.has_global::<GitFolders>() {
        cx.update_global::<GitFolders, _>(|folders, _| {
            for path in dirty {
                let key = Folder {
                    gateway: gateway.to_owned(),
                    path,
                };
                if let Some(known) = folders.0.get_mut(&key) {
                    known.generation = None;
                    known.reading_generation = None;
                }
            }
        });
    }
}

fn show(ws: &mut Ws, info: GitInfo) {
    let ui = &mut ws.workspace.composer.status_ui;
    if ui.git != info {
        ui.git = info;
    }
}

fn show_known(ws: &mut Ws, cx: &Cx<'_>) {
    let folder = ws.status_card.git.at.as_ref().map(|(_, _, folder)| folder);
    let known = folder.and_then(|folder| cx.try_global::<GitFolders>()?.0.get(folder));
    let info = known.map_or(GitInfo::Unknown, |known| known.info.clone());
    show(ws, info);
}

/// Reads `folder`, or queues one more read behind the one that is running.
fn read(target: RestTarget, folder: Folder, want: Want, cx: &mut App) {
    // Worker threads would make every other test of a live window nondeterministic.
    #[cfg(test)]
    if !cx.has_global::<tests::UsesWorkers>() {
        return;
    }
    let start = cx.update_default_global::<GitFolders, _>(|folders, _| {
        let folders = &mut folders.0;
        if folders.len() >= MAX_FOLDERS && !folders.contains_key(&folder) {
            folders.retain(|_, known| known.in_flight);
        }
        let known = folders.entry(folder.clone()).or_default();
        let worktrees = want.worktrees || !known.has_worktrees;
        if known.in_flight {
            let queued = known.again.get_or_insert_default();
            queued.worktrees |= want.worktrees;
            return None;
        }
        known.in_flight = true;
        known.reading_generation = Some(target.connection_generation);
        Some(worktrees)
    });
    let Some(worktrees) = start else {
        return;
    };
    let path = folder.path.clone();
    let replies = target.clone().spawn_blocking("wings-git-status", move |t| {
        let status = get(t, "status", &path);
        let is_repo = status.as_ref().is_ok_and(Value::is_object);
        let trees = (worktrees && is_repo).then(|| get(t, "worktrees", &path));
        (status, trees)
    });
    let Ok(replies) = replies else {
        return finish(target, folder, None, None, cx);
    };
    cx.spawn(async move |cx| {
        let (status, trees) = match replies.recv().await {
            Ok((status, trees)) => (status.ok(), trees.and_then(Result::ok)),
            Err(_) => (None, None),
        };
        cx.update(|cx| finish(target, folder, status, trees, cx));
    })
    .detach();
}

fn finish(
    target: RestTarget,
    folder: Folder,
    status: Option<Value>,
    trees: Option<Value>,
    cx: &mut App,
) {
    let again = cx.update_default_global::<GitFolders, _>(|folders, _| {
        let known = folders.0.entry(folder.clone()).or_default();
        known.in_flight = false;
        let mut worktrees = match &known.info {
            GitInfo::Repo(strip) => strip.worktrees.clone(),
            GitInfo::Unknown | GitInfo::NotRepo => Vec::new(),
        };
        if let Some(trees) = trees {
            known.has_worktrees = true;
            worktrees = parse_worktrees(&trees, &folder.path);
        }
        // A failed read says nothing about the folder, so what was shown stays.
        let still_current = known.reading_generation == Some(target.connection_generation);
        known.reading_generation = None;
        if let Some(status) = status {
            known.info = parse_status(&status, &folder.path, worktrees);
            if still_current && known.again.is_none() {
                known.generation = Some(target.connection_generation);
            }
        }
        known.again.take()
    });
    if let Some(want) = again {
        read(target, folder, want, cx);
    }
}

fn parse_status(v: &Value, path: &str, worktrees: Vec<GitWorktree>) -> GitInfo {
    if !v.is_object() {
        return GitInfo::NotRepo;
    }
    let count = |key: &str| v[key].as_u64().unwrap_or(0);
    let name = |key: &str| v[key].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
    GitInfo::Repo(GitStrip {
        path: path.to_owned(),
        branch: name("branch"),
        default_branch: name("defaultBranch"),
        detached: v["detached"] == true,
        ahead: count("ahead"),
        behind: count("behind"),
        added: count("added"),
        removed: count("removed"),
        untracked: count("untracked"),
        worktrees,
    })
}

fn parse_worktrees(v: &Value, here: &str) -> Vec<GitWorktree> {
    let here = here.trim_end_matches('/');
    let trees = v["worktrees"].as_array().into_iter().flatten();
    trees
        .filter_map(|tree| {
            let (path, branch) = (tree["path"].as_str()?, tree["branch"].as_str()?);
            let other = path.trim_end_matches('/') != here && !branch.is_empty();
            other.then(|| GitWorktree {
                path: path.to_owned(),
                branch: branch.to_owned(),
            })
        })
        .collect()
}

pub(super) fn parse_branches(v: &Value) -> Vec<Branch> {
    let rows = v["branches"].as_array().into_iter().flatten();
    rows.filter_map(|row| {
        Some(Branch {
            name: row["name"].as_str()?.to_owned(),
            is_default: row["isDefault"] == true,
            is_remote: row["isRemote"] == true,
            path: row["worktreePath"].as_str().map(str::to_owned),
        })
    })
    .collect()
}

/// The gateway and folder the strip currently names.
fn here(ws: &Ws) -> Option<(RestTarget, Folder)> {
    let (_, _, folder) = ws.status_card.git.at.clone()?;
    let target = target(ws)?;
    (target.client.connection().url == folder.gateway).then_some((target, folder))
}

/// The strip's repository, for a dialog opened from it.
pub(super) fn current(ws: &Ws) -> Option<Folder> {
    here(ws).map(|(_, folder)| folder)
}

/// A shortcut may use only a repository already confirmed on this connection.
/// Unlike the strip, it must not keep using an old result during reconnect.
pub(super) fn cached_repo(ws: &Ws, gateway: &str, path: &str, cx: &Cx<'_>) -> Option<Folder> {
    let target = target(ws)?;
    if target.client.connection().url != gateway || path.is_empty() {
        return None;
    }
    let folder = Folder {
        gateway: gateway.to_owned(),
        path: path.to_owned(),
    };
    let known = cx.try_global::<GitFolders>()?.0.get(&folder)?;
    (known.generation == Some(target.connection_generation) && known.info.repo().is_some())
        .then_some(folder)
}

/// Reads one of `folder`'s branch lists.
pub(super) fn list(
    ws: &Ws,
    folder: Folder,
    route: &'static str,
    cx: &mut Cx<'_>,
    done: impl FnOnce(&mut Ws, Fetched, &mut Cx<'_>) + 'static,
) {
    let target = target(ws).filter(|t| t.client.connection().url == folder.gateway);
    let Some(target) = target else {
        return;
    };
    let read = move |t: &RestTarget| get(t, route, &folder.path);
    let Ok(replies) = target.spawn_blocking("wings-git-branches", read) else {
        return;
    };
    cx.spawn(async move |ws, cx| {
        let reply = replies.recv().await.unwrap_or_else(|e| Err(e.to_string()));
        let _ = ws.update(cx, |ws, cx| done(ws, reply, cx));
    })
    .detach();
}

/// Checks out `branch` in the chat's folder.
pub(super) fn switch_branch(ws: &mut Ws, branch: String, cx: &mut Cx<'_>) {
    let Some((target, folder)) = here(ws) else {
        return;
    };
    let body = json!({ "path": folder.path, "branch": branch });
    let after = target.clone();
    let replies =
        target.spawn_blocking("wings-git-switch", move |t| post(t, "branch/switch", &body));
    let Ok(replies) = replies else {
        return;
    };
    cx.spawn(async move |ws, cx| {
        let reply = replies.recv().await;
        cx.update(|cx| read(after, folder, Want { worktrees: true }, cx));
        if let Ok(Err(error)) = reply {
            let _ = ws.update(cx, |ws, cx| {
                let title =
                    wings_i18n::generated::function_signature("statusStack.coding.switchFailed");
                let title = title.and_then(|s| s.split_once("=> ")).map_or("", |s| s.1);
                let title = title.replace("{branch}", &branch);
                let detail = ws.sanitize_toast_err(&error, cx).map(|m| {
                    use wings_protocol::core::plain_reason::{Asked, apply};
                    apply(Asked::Change, &m)
                });
                ws.push_toast(&title, detail, ToastTone::Warning);
                cx.notify();
            });
        }
    })
    .detach();
}

/// Creates the worktree described by `body`, or checks out `home` in place, then opens a chat
/// there. Progress and errors show in the dialog that asked for it.
pub(super) fn start_work(
    ws: &mut Ws,
    body: Value,
    home: Option<String>,
    window: Option<&mut Window>,
    cx: &mut Cx<'_>,
) {
    // Taken now: another window may be in front when the gateway answers.
    let window = window.map(|window| window.window_handle());
    let window = window.or_else(|| cx.active_window());
    let (Some(target), Some(view)) = (target(ws), displayed_view_id(ws)) else {
        return;
    };
    let Some(dialog) = ws.status_card.dialogs.get_mut(&view).filter(|d| !d.busy) else {
        return;
    };
    let Some(place) = &mut dialog.place else {
        return;
    };
    let folder = place.folder.clone();
    if target.client.connection().url != folder.gateway {
        return;
    }
    place.low_disk = None;
    let draft = dialog.draft;
    (dialog.busy, dialog.error) = (true, None);
    let editor = ws.front_editor_id();
    let origin = target.clone();
    cx.notify();
    let mut body = body;
    body["path"] = json!(folder.path);
    let after = target.clone();
    let path = folder.path.clone();
    let sent = body.clone();
    let replies = target.spawn_blocking("wings-git-worktree", move |t| {
        if let Some(branch) = home {
            let switch = json!({ "path": path, "branch": branch });
            return post(t, "branch/switch", &switch).map(|_| path);
        }
        let made = add_worktree(t, &body)?;
        let path = made["path"].as_str().map(str::to_owned);
        path.ok_or_else(|| "missing worktree path".to_owned())
    });
    cx.spawn(async move |ws, cx| {
        let reply = match replies {
            Ok(replies) => replies.recv().await.unwrap_or_else(|e| Err(e.to_string())),
            Err(error) => Err(error.to_string()),
        };
        cx.update(|cx| read(after, folder, Want { worktrees: true }, cx));
        let finish = |ws: &mut Ws, window: Option<&mut Window>, cx: &mut Cx<'_>| {
            // Completion belongs to the exact editor that confirmed. The
            // server may have made a checkout while the user was typing in
            // another chat. Never transfer that chat's draft or steal focus.
            let active = ws.front_chat() == Some(view)
                && displayed_view_id(ws) == Some(view)
                && ws.front_editor_id() == editor
                && !origin.is_stale(ws);
            let dialog = ws.status_card.dialogs.get_mut(&view);
            let Some(dialog) = dialog.filter(|d| d.draft == draft) else {
                return;
            };
            match reply {
                Err(error) => {
                    dialog.busy = false;
                    let low = LowDisk::of(&error, &sent);
                    if let (Some(low), Some(place)) = (low, &mut dialog.place) {
                        place.low_disk = Some(low);
                        let cancel = dialog.focus.clone();
                        if active && let Some(window) = window {
                            window.focus(&cancel, cx);
                        }
                        cx.notify();
                        return;
                    }
                    let error = ws.sanitize_toast_err(&error, cx).map(|m| {
                        use wings_protocol::core::plain_reason::{Asked, apply};
                        apply(Asked::Change, &m)
                    });
                    if let Some(dialog) = ws.status_card.dialogs.get_mut(&view) {
                        dialog.error = error;
                    }
                    cx.notify();
                }
                Ok(path) => {
                    ws.status_card.dialogs.remove(&view);
                    if active {
                        open_chat_in(ws, path, window, cx);
                    }
                }
            }
        };
        let done = window.and_then(|window| {
            let ws = ws.upgrade()?;
            Some((window, ws))
        });
        if let Some((window, entity)) = done {
            let _ = window.update(cx, |_, window, cx| {
                entity.update(cx, |ws, cx| finish(ws, Some(window), cx));
            });
        } else {
            let _ = ws.update(cx, |ws, cx| finish(ws, None, cx));
        }
    })
    .detach();
}

/// Replaces the unsent message of the displayed chat, on screen and in its stored draft.
fn put_draft(ws: &mut Ws, text: String, cx: &mut Cx<'_>) {
    ws.workspace.composer.text = text;
    ws.sync_composer_input(cx);
    ws.flush_live_draft_now(cx);
}

/// Opens a new chat in `path` and moves the unsent message there.
pub(super) fn open_chat_in(
    ws: &mut Ws,
    path: String,
    window: Option<&mut Window>,
    cx: &mut Cx<'_>,
) {
    let Some(window) = window else { return };
    if here(ws).is_none() || !ws.is_live_online(cx) {
        return;
    }
    let text = ws.composer_input.read(cx).text().to_owned();
    if !text.is_empty() {
        put_draft(ws, String::new(), cx);
    }
    open_checkout(ws, path, window, cx);
    if !text.is_empty() {
        put_draft(ws, text, cx);
    }
}

/// Starts a chat in the checkout at `path`. What was typed stays in its own chat.
pub(crate) fn open_checkout(ws: &mut Ws, path: String, window: &mut Window, cx: &mut Cx<'_>) {
    let Some((target, _)) = here(ws).filter(|_| ws.is_live_online(cx)) else {
        return;
    };
    // A worker can return after another window selected its own agent.
    // Activate this view before assigning a folder to the next draft; the
    // client's next_directory belongs to the active agent slot.
    let Some(view) = ws.front_chat() else { return };
    let Some(before) = cx.update_global::<Pcg, _>(|g, _| {
        let c = &mut g.0;
        let tab = &c.tabs[c.index_of(view)?];
        if c.phase_for(tab) != wings_protocol::core::Phase::Online
            || c.gateway_url_for(tab)
                .is_some_and(|url| url != target.client.connection().url)
            || crate::workspace_mutations::norm_profile(&tab.profile)
                != crate::workspace_mutations::norm_profile(&ws.workspace.active_profile)
        {
            return None;
        }
        crate::live_client::helpers::focus_view_guard(c, view)?;
        let directory = ProjectDirectory {
            gateway: target.client.connection().url.clone(),
            profile: c.profile().to_owned(),
            path,
        };
        Some(c.next_directory.replace(directory))
    }) else {
        return;
    };
    ws.start_checkout_chat(window, cx);
    cx.update_global::<Pcg, _>(|g, _| g.0.next_directory = before);
    cx.notify();
}

#[cfg(test)]
#[path = "git_tests.rs"]
pub(super) mod tests;
