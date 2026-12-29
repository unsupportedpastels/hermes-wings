//! The tab strip's view of the open chats.

use super::*;

pub(super) fn project_tabs(
    client: &Client,
    dots: &HashMap<String, SessionDotState>,
    live: &mut LiveState,
    ws: &LoadedWorkspace,
    shell: &mut ShellState,
) {
    // A stored chat ID can be shared by agents. Carry pins by live view across a
    // restore, move or reorder; only this projection knows each final strip ID.
    let mut pinned = std::mem::take(&mut live.pins_to_restore);
    shell.pinned_tab_ids.retain(|id| {
        if let Some(view) = live.tab_view_ids.get(id) {
            pinned.push(*view);
            false
        } else {
            true
        }
    });
    live.tab_view_ids.clear();
    let mut used = HashSet::new();
    let mut tabs = Vec::with_capacity(client.tabs.len());
    let mut owned = None;
    for (idx, tab) in client.tabs.iter().enumerate() {
        if idx != client.selected && live.tabs_elsewhere.contains(&tab.view_id) {
            continue;
        }
        let base_id = tab_stable_key(tab);
        let tab_id = if used.insert(base_id.clone()) {
            base_id
        } else {
            let mut fallback = format!("view-{}", tab.view_id);
            while !used.insert(fallback.clone()) {
                fallback.push('-');
            }
            fallback
        };
        if pinned.contains(&tab.view_id) {
            shell.pinned_tab_ids.insert(tab_id.clone());
        }
        live.tab_view_ids.insert(tab_id.clone(), tab.view_id);
        let title = resolve_tab_title(client, tab);
        let agent_label = ws
            .agent(&tab.profile)
            .map(|a| a.card.display_name.clone())
            .or_else(|| crate::remote_tabs::agent_name(ws, &tab.profile))
            .or_else(|| Some(tab.profile.clone()));
        let mut item = TabItem::new(tab_id, title);
        item.agent_label = agent_label;
        item.active = idx == client.selected;
        item.has_session = tab_session_id(tab).is_some();
        item.working = tab.chat.busy;
        item.status = crate::live_client::fleet_roster_fetch::hydrate::tab_owner_unread_dot(
            client,
            &ws.connection_id,
            tab,
            dots,
            &mut owned,
            item.active,
        );
        item.unread = !item.active && (tab.unread || item.status == SessionDotState::Unread);
        tabs.push(item);
    }
    crate::window_tabs::splits::project(client, live);
    live_project_glue::ra::replace_shell_tabs(shell, tabs);
}

/// Closes an open agent menu when a confirmed online roster no longer contains its agent.
pub(super) fn prune_agent_menu(
    client: &Client,
    live: &LiveState,
    sidebar: &mut wings_sidebar::model::SidebarState,
) {
    if client.phase == Phase::Online && !client.roster_rows.is_empty() {
        sidebar.prune_missing_agent_menu(live.cached_fleet_roster.is_some());
    }
}
