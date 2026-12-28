//! Handlers behind some [`crate::keymap`] actions: the tab strip preference, browser pane,
//! default agent, session slots, all-agents view, and open folder.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};

use gpui::{BorrowAppContext, Context, EntityId, Focusable, Global, KeyDownEvent, Window};
use serde_json::{Value, json};
use wings_i18n::generated::strings as s;
use wings_protocol::credentials::os_keychain_denied;
use wings_shell::model::ToastTone;
use wings_sidebar::model::{ChatRowModel, SidebarAction, SidebarSection};
use wings_sidebar::state::SidebarState;

use crate::globals::ProtocolClientGlobal;
use crate::prefs;
use crate::right_panel;
use crate::workspace::WingsWorkspace;
use crate::workspace_actions::browser_pane::{self, BrowserPaneError, RightPaneMode};
use crate::workspace_actions::session_actions::project_crud;
use crate::workspace_mutations::norm_profile;

type Cx<'a> = Context<'a, WingsWorkspace>;

/// Settings route listing every keyboard shortcut.
pub(crate) const KEYBINDS_ROUTE: &str = "/settings?tab=keybinds";
/// Shared UI pref mirrored with the hosted settings pages.
const SHOW_ALL_PROFILES_KEY: &str = "hermes.desktop.showAllProfiles";
/// Upper bound on windows remembered by [`LastBrowserUrls`].
const MAX_REMEMBERED_URLS: usize = 16;

/// Runs a shortcut from the keymap, returning `true` when `event` is consumed. Runs after
/// modal, palette, and `Escape` handling.
pub(crate) fn try_key(
    ws: &mut WingsWorkspace,
    event: &KeyDownEvent,
    window: &mut Window,
    cx: &mut Cx<'_>,
) -> bool {
    if crate::keymap_run::try_key(ws, event, window, cx) {
        return true;
    }
    // Built-in shortcuts win over a plugin's.
    let used = !crate::keymap_run::keyboard_taken(ws, window, cx)
        && crate::plugin_host::contrib::try_key(event, crate::keymap_run::IS_MACOS, cx);
    if used {
        crate::plugin_overlay::note_user_gesture(ws, cx);
    }
    used
}

/// Restores the saved tab-strip preference and keeps it applied and persisted.
///
/// Navigation resets `show_tab_bar`, and some paths replace the whole shell
/// state, so the preference is reapplied after every workspace notification.
pub(crate) fn attach_tab_bar_pref(ws: &mut WingsWorkspace, cx: &mut Cx<'_>) {
    let saved = ws.options.state_preset.is_none() && prefs::tab_bar::load_tab_bar_hidden();
    attach_tab_bar_pref_with(ws, saved, cx, |hidden| {
        prefs::tab_bar::save_tab_bar_hidden(hidden);
    });
}

fn attach_tab_bar_pref_with(
    ws: &mut WingsWorkspace,
    saved: bool,
    cx: &mut Cx<'_>,
    save: impl Fn(bool) + 'static,
) {
    ws.shell.tab_bar_hidden = Some(saved);
    ws.shell.enforce_tab_bar_preference();
    let mut last = saved;
    cx.observe_self(move |ws, _| {
        let hidden = *ws.shell.tab_bar_hidden.get_or_insert(last);
        if hidden != last {
            last = hidden;
            if ws.options.state_preset.is_none() {
                save(hidden);
            }
        }
        ws.shell.enforce_tab_bar_preference();
    })
    .detach();
}

/// Page shown when a window's browser pane was last hidden by the shortcut.
struct LastBrowserUrl {
    window: EntityId,
    profile: String,
    generation: u64,
    url: String,
}

#[derive(Default)]
struct LastBrowserUrls(Vec<LastBrowserUrl>);

impl Global for LastBrowserUrls {}

pub(crate) fn toggle_browser_pane(ws: &mut WingsWorkspace, window: &mut Window, cx: &mut Cx<'_>) {
    let id = cx.entity_id();
    let input = ws.browser_pane.url_input.focus_handle(cx);
    if ws.browser_pane.mode == RightPaneMode::Browser {
        if ws.browser_pane.tools.covers_browser() {
            return right_panel::show_browser(ws, cx);
        }
        let url = ws.browser_pane.active_url();
        let entry = LastBrowserUrl {
            window: id,
            profile: ws.workspace.active_profile.clone(),
            generation: ws.live.connection_generation,
            url,
        };
        let urls = &mut cx.default_global::<LastBrowserUrls>().0;
        urls.retain(|e| e.window != id);
        if !entry.url.is_empty() {
            if urls.len() >= MAX_REMEMBERED_URLS {
                urls.remove(0);
            }
            urls.push(entry);
        }
        let refocus = input.is_focused(window);
        browser_pane::close_pane(ws, cx);
        if refocus {
            ws.restore_root_focus(Some(window), cx);
        }
        return;
    }
    let last = cx.try_global::<LastBrowserUrls>().and_then(|urls| {
        let same = |e: &&LastBrowserUrl| {
            e.window == id
                && e.profile == ws.workspace.active_profile
                && e.generation == ws.live.connection_generation
        };
        urls.0.iter().find(same).map(|e| e.url.clone())
    });
    if let Some(url) = last {
        browser_pane::submit_address(ws, &url, Some(window), cx);
        return;
    }
    // Without a page to show, open the pane on its address prompt.
    browser_pane::close_pane(ws, cx);
    ws.browser_pane.tools.yield_front();
    ws.browser_pane.mode = RightPaneMode::Browser;
    ws.browser_pane.error = Some(BrowserPaneError::Blank);
    window.focus(&input, cx);
    cx.notify();
}

pub(crate) fn select_default_profile(
    ws: &mut WingsWorkspace,
    window: &mut Window,
    cx: &mut Cx<'_>,
) {
    let is_default = |p: &str| norm_profile(p).eq_ignore_ascii_case("default");
    if is_default(&ws.workspace.active_profile) {
        return;
    }
    let agents = &ws.workspace.sidebar.agents;
    if let Some(card) = agents.iter().find(|a| is_default(&a.profile)) {
        let profile = card.profile.clone();
        crate::teammate_waits_glue::agent_open::switch_profile(ws, profile, window, cx);
    }
}

type PinnedKey<'a> = (Option<&'a str>, Option<&'a str>, &'a str);

fn pinned_key<'a>(row: &'a ChatRowModel, id: &'a str) -> PinnedKey<'a> {
    (row.connection_id.as_deref(), row.profile.as_deref(), id)
}

/// Visits pinned rows in the parent-then-branch DFS order used when rendering
/// the pinned section (`wings-sidebar::view::group_pinned_rows`).
fn visit_grouped_pinned(rows: &[ChatRowModel], mut push: impl FnMut(&str)) {
    let present: HashSet<PinnedKey<'_>> = rows.iter().map(|r| pinned_key(r, &r.id)).collect();
    let mut by_parent: HashMap<PinnedKey<'_>, Vec<usize>> = HashMap::new();
    let mut roots = Vec::with_capacity(rows.len());
    for (idx, row) in rows.iter().enumerate() {
        if row.is_branch_child
            && let Some(pid) = row.parent_session_id.as_deref()
            && pid != row.id
            && present.contains(&pinned_key(row, pid))
        {
            by_parent.entry(pinned_key(row, pid)).or_default().push(idx);
        } else {
            roots.push(idx);
        }
    }
    let mut seen = vec![false; rows.len()];
    let mut stack = Vec::new();
    for root_idx in roots.into_iter().chain(0..rows.len()) {
        if std::mem::replace(&mut seen[root_idx], true) {
            continue;
        }
        push(&rows[root_idx].id);
        let root_key = pinned_key(&rows[root_idx], &rows[root_idx].id);
        if let Some(direct) = by_parent.remove(&root_key) {
            stack.extend(direct.into_iter().rev());
        }
        while let Some(idx) = stack.pop() {
            if std::mem::replace(&mut seen[idx], true) {
                continue;
            }
            push(&rows[idx].id);
            if let Some(nested) = by_parent.remove(&pinned_key(&rows[idx], &rows[idx].id)) {
                stack.extend(nested.into_iter().rev());
            }
        }
    }
}

/// Returns the 1-based `slot`th rendered chat of [`session_order`].
fn session_slot_id(sidebar: &SidebarState, slot: usize) -> Option<String> {
    session_order(sidebar).into_iter().nth(slot.checked_sub(1)?)
}

/// Rendered chats in order: expanded pinned rows in grouped branch order first, then
/// visible recent chats when their section is open.
pub(crate) fn session_order(sidebar: &SidebarState) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    let mut push = |id: &str| {
        if !ids.iter().any(|known| known == id) {
            ids.push(id.to_owned());
        }
    };
    if !sidebar.is_section_collapsed(SidebarSection::Pinned) {
        visit_grouped_pinned(&sidebar.visible_pinned(), &mut push);
    }
    let has_host = sidebar
        .host_label
        .as_deref()
        .is_some_and(|label| !label.trim().is_empty());
    let selected_agent = sidebar
        .agents
        .iter()
        .find(|a| a.selected)
        .map(|a| a.profile.as_str())
        .or(sidebar.selected_agent.as_deref());
    let clusters_open = !sidebar.is_section_collapsed(SidebarSection::Agents)
        && !(has_host && sidebar.is_gateway_collapsed())
        && selected_agent.is_none_or(|p| !sidebar.is_agent_collapsed(p));
    if clusters_open {
        for cluster in sidebar.visible_clusters().0 {
            push(&cluster.parent.id);
            let (children, _) = cluster.visible_children(sidebar.selected_session_id());
            children.iter().for_each(|(row, _)| push(&row.id));
        }
    }
    ids
}

pub(crate) fn select_session_slot(
    ws: &mut WingsWorkspace,
    slot: usize,
    window: &mut Window,
    cx: &mut Cx<'_>,
) {
    if let Some(id) = session_slot_id(&ws.workspace.sidebar, slot) {
        ws.handle_sidebar_or_hover(SidebarAction::SelectSession(id), window, cx);
    }
}

/// Expands every agent body, or folds all but the active agent (explicitly
/// expanding the active profile). Returns the new all-agents state, or `None`
/// when there is no other visible agent.
fn flip_all_profiles(sidebar: &mut SidebarState, active: &str) -> Option<bool> {
    let active = norm_profile(active);
    let others: Vec<String> = sidebar
        .visible_agents()
        .into_iter()
        .filter(|a| norm_profile(&a.profile) != active)
        .map(|a| a.profile.clone())
        .collect();
    if others.is_empty() {
        return None;
    }
    let show_all = others.iter().any(|p| sidebar.collapsed_agents.contains(p));
    if show_all {
        sidebar.collapsed_agents.clear();
    } else {
        sidebar
            .collapsed_agents
            .retain(|p| norm_profile(p) != active);
        sidebar.collapsed_agents.extend(others);
    }
    Some(show_all)
}

#[cfg(test)]
fn persist_all_profiles(path: &Path, show_all: bool) -> std::io::Result<bool> {
    let updates = BTreeMap::from([(SHOW_ALL_PROFILES_KEY.to_owned(), Some(show_all.to_string()))]);
    prefs::update_shared_ui_prefs_to(path, &updates)
}

pub(crate) fn toggle_all_profiles(ws: &mut WingsWorkspace, cx: &mut Cx<'_>) {
    toggle_all_profiles_with(ws, cx, |show_all| {
        if let Some(path) = prefs::default_path() {
            let updates =
                BTreeMap::from([(SHOW_ALL_PROFILES_KEY.to_owned(), Some(show_all.to_string()))]);
            let _ = prefs::schedule_shared_ui_prefs_update(&path, &updates);
        }
    });
}

fn toggle_all_profiles_with(ws: &mut WingsWorkspace, cx: &mut Cx<'_>, save: impl FnOnce(bool)) {
    let active = ws.workspace.active_profile.clone();
    if let Some(show_all) = flip_all_profiles(&mut ws.workspace.sidebar, &active) {
        if ws.options.state_preset.is_none() {
            save(show_all);
        }
        cx.notify();
    }
}

fn is_absolute(path: &str) -> bool {
    let drive = path.as_bytes().get(1..3);
    path.starts_with(['/', '\\']) || matches!(drive, Some([b':', b'/' | b'\\']))
}

fn folder_project_params(profile: &str, folder: &Path) -> Option<Value> {
    // Another machine may write its paths in another way than this computer.
    let path = folder.to_str().filter(|p| is_absolute(p))?;
    let base = folder.file_name().and_then(|n| n.to_str()).unwrap_or(path);
    let name = project_crud::validate_project_name(base)?;
    Some(json!({
        "profile": profile,
        "name": name,
        "folders": [path],
        "primary_path": path,
        "use": true,
    }))
}

fn warn_project(ws: &mut WingsWorkspace, detail: Option<String>, cx: &mut Cx<'_>) {
    ws.push_toast(
        s::SIDEBAR_PROJECTS_CREATE_FAILED,
        detail,
        ToastTone::Warning,
    );
    cx.notify();
}

pub(crate) fn open_folder_as_project(
    ws: &mut WingsWorkspace,
    window: &mut Window,
    cx: &mut Cx<'_>,
) {
    if !ws.is_live_mode() {
        return;
    }
    if !ws.is_live_online(cx) {
        let detail = s::NOTIFICATIONS_ERRORS_GATEWAY_NOT_CONNECTED.to_owned();
        return warn_project(ws, Some(detail), cx);
    }
    if os_keychain_denied() {
        return;
    }
    let profile = ws.workspace.active_profile.clone();
    let title = s::RIGHT_SIDEBAR_REMOTE_PICKER_TITLE;
    let picked = crate::folder_picker::pick(ws, title, &profile, None, Some(window), cx);
    let picked = async move { picked.await?.into_iter().next() };
    create_picked_project(ws, picked, window, cx);
}

/// Adds the folder at `path`, which only a gateway on this computer can read.
pub(crate) fn open_folder_at(
    ws: &mut WingsWorkspace,
    path: PathBuf,
    window: &Window,
    cx: &mut Cx<'_>,
) {
    if ws.is_live_online(cx) && right_panel::is_local(ws) {
        create_picked_project(ws, std::future::ready(Some(path)), window, cx);
    }
}

fn create_picked_project(
    ws: &WingsWorkspace,
    picked: impl Future<Output = Option<PathBuf>> + 'static,
    window: &Window,
    cx: &Cx<'_>,
) {
    let generation = ws.live.connection_generation;
    let profile = norm_profile(&ws.workspace.active_profile).to_owned();
    cx.spawn_in(window, async move |weak, cx| {
        let Some(folder) = picked.await else { return };
        let sent = weak.update(cx, |ws, cx| {
            if ws.is_stale_conn(generation) || !ws.is_live_online(cx) {
                return None;
            }
            let Some(params) = folder_project_params(&profile, &folder) else {
                warn_project(ws, None, cx);
                return None;
            };
            Some(cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
                g.0.agent_rpc(Some(&profile), project_crud::METHOD_CREATE, params)
            }))
        });
        let Ok(Some(reply)) = sent else { return };
        let result = reply
            .recv()
            .await
            .unwrap_or_else(|_| Err(s::ERRORS_GENERIC_FAILURE.into()));
        let _ = weak.update_in(cx, |ws, window, cx| {
            if ws.is_stale_conn(generation) {
                return;
            }
            match result {
                Ok(_) => ws.refresh_profile_sidecars(&profile, window, cx),
                Err(err) => {
                    let detail = ws.sanitize_toast_err(&err, cx);
                    warn_project(ws, detail, cx);
                }
            }
            cx.notify();
        });
    })
    .detach();
}

#[cfg(test)]
#[path = "workspace_keys_extra_tests.rs"]
mod tests;
