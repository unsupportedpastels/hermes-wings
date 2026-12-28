//! Pure projection from `core::Client` and REST caches into Portal view models.
use crate::connect_card::sanitize_error_message;
use crate::fixture_loader::{LoadedAgent, LoadedWorkspace};
use crate::fixture_parse::short_path_tail;
use crate::live_client::{LiveState, media_fetch, redact_display_url};
use crate::live_project_rows::{
    build_live_status_bar, format_workspace_branch, overview_status_label,
    project_models_and_effort, sync_sidebar_agent_maps,
};
use crate::state_presets::collect_client_needs_you;
use crate::workspace::ConnectionMode;
use crate::workspace_actions::session_actions::connection_notice_glue::sync_composer_connection;
use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use wings_composer::model::portal_placeholder;
use wings_overview::model::AgentOverviewModel;
use wings_protocol::chat_items::ScreenTone as OverviewScreenTone;
use wings_protocol::core::mentions::RosterAgent;
use wings_protocol::core::status_stack::BackgroundState;
use wings_protocol::core::{Client, Phase, Tab, is_placeholder_title};
use wings_protocol::sidebar_model::{
    PortalProject, SessionDotState, SidebarFilterOptions, SidebarSession, active_portal_projects,
    agent_chat_count, filter_sidebar_sessions, merge_explicit_project_sessions,
};
use wings_shell::model::{ShellState, TabItem};
use wings_sidebar::model::{AgentCardModel, ProjectRowModel};
use wings_transcript::model::{MessageRole, TranscriptMessage};
#[path = "live_project_cache.rs"]
pub(crate) mod cache;
#[path = "live_project_display.rs"]
pub(crate) mod display;
#[path = "live_project_glue.rs"]
pub(crate) mod live_project_glue;
#[path = "live_sidebar_hydrate.rs"]
pub(crate) mod live_sidebar_hydrate;
#[path = "live_project_pinned.rs"]
pub(crate) mod pinned;
#[path = "live_project_reuse.rs"]
pub(crate) mod reuse;
#[path = "session_switch.rs"]
pub(crate) mod session_switch;
#[path = "subagent_sidebar_sync.rs"]
pub(crate) mod subagent_sidebar_sync;
#[path = "live_project_tabs.rs"]
mod tabs;
/// Projects `client` and REST sidecars into `ws` and `shell`, returning [`ConnectionMode`].
pub(crate) fn project_client(
    client: &Client,
    live: &mut LiveState,
    ws: &mut LoadedWorkspace,
    shell: &mut ShellState,
) -> ConnectionMode {
    project_client_at(client, live, ws, shell, current_epoch_s())
}
/// Projects `client` and REST sidecars into `ws` and `shell` at explicit epoch `now_epoch_s`.
pub(crate) fn project_client_at(
    client: &Client,
    live: &mut LiveState,
    ws: &mut LoadedWorkspace,
    shell: &mut ShellState,
    now_epoch_s: i64,
) -> ConnectionMode {
    let tab_snap = cache::reconnect::capture_tab_snap(ws, live);
    let pass = project_sidebar(client, live, ws, shell, now_epoch_s);
    project_chat(client, live, ws, shell, now_epoch_s, tab_snap, pass)
}
/// What the sidebar pass found that the open chat needs.
struct SidebarPass {
    mode: ConnectionMode,
    host_label: String,
    is_custom_host: bool,
    dots: HashMap<String, SessionDotState>,
    rebuilt: bool,
}
/// Projects this window. A chat of another machine is shown beside this machine's own sidebar.
pub(crate) fn project_window(
    client: &mut Client,
    live: &mut LiveState,
    ws: &mut LoadedWorkspace,
    shell: &mut ShellState,
) -> ConnectionMode {
    crate::remote_tabs::leave(ws, live);
    let Some(name) = crate::remote_tabs::front(client, ws) else {
        return project_client(client, live, ws, shell);
    };
    let now = current_epoch_s();
    let tab_snap = cache::reconnect::capture_tab_snap(ws, live);
    let pass = client.with_home_slot(|home| project_sidebar(home, live, ws, shell, now));
    crate::remote_tabs::enter(ws, live, client.profile(), name);
    project_chat(client, live, ws, shell, now, tab_snap, pass)
}
fn project_sidebar(
    client: &Client,
    live: &mut LiveState,
    ws: &mut LoadedWorkspace,
    shell: &mut ShellState,
    now_epoch_s: i64,
) -> SidebarPass {
    let ws_guard = cache::sidebar_ws_guard(ws);
    let mode = LiveState::mode_from_phase(client.phase);
    let online = client.phase == Phase::Online;
    ws.is_online = online;
    cache::reconnect::clear_for_client(client, ws, live);
    let now_ms = now_epoch_s.saturating_mul(1000);
    let (host_label, is_custom_host) = client
        .gateway_url()
        .map(|u| live.host_labels.resolve_with_custom(u, client.profile()))
        .filter(|(h, _)| !h.is_empty())
        .unwrap_or_else(|| ("No gateway".to_owned(), false));
    ws.host_label.clone_from(&host_label);
    ws.sidebar.host_label = Some(host_label.clone());
    ws.sidebar.host_status = live_project_glue::host_status_for_mode(mode);
    let active_profile = trimmed_non_empty(Some(client.profile()))
        .unwrap_or("default")
        .to_owned();
    let dots = live_sidebar_hydrate::build_dot_map(client);
    let active_sid = client
        .tabs
        .get(client.selected)
        .filter(|t| crate::workspace_mutations::norm_profile(&t.profile) == active_profile)
        .and_then(tab_session_id);
    let roster = cache::normalized_roster(client, &active_profile);
    cache::reconnect::prune_settled_stale_tones(client, live);
    let mut sb_key = cache::sidebar_key(&cache::SidebarKeyInput {
        client,
        live,
        ws,
        roster: &roster,
        active_profile: &active_profile,
        active_sid,
        dots: &dots,
        now_epoch_s,
    });
    sb_key.1 = sb_key.1.wrapping_add(
        client
            .unread_owner_revision()
            .wrapping_mul(0x9e37_79b9_7f4a_7c15)
            // Simple mode leaves the branch tags out.
            .wrapping_add(u64::from(ws.sidebar.fleet.simple)),
    );
    let sidebar_rebuilt = !live.project_cache.check_sidebar(sb_key, ws_guard);
    if sidebar_rebuilt {
        live.stream.offscreen = None;
        let (empty_projects, empty_pinned) =
            (Vec::<PortalProject>::new(), HashSet::<String>::new());
        let unread_guards =
            live_sidebar_hydrate::build_unread_guards(client, &ws.connection_id, now_ms);
        let pinned_set = live
            .cached_pinned
            .get(&active_profile)
            .unwrap_or(&empty_pinned);
        let active_cached_projects = live
            .cached_projects
            .get(&active_profile)
            .unwrap_or(&empty_projects);
        let expanded_by_profile = collect_expanded_projects(ws);
        let expanded_clusters = subagent_sidebar_sync::collect_expanded_clusters(ws);
        let mut core_sessions: Vec<SidebarSession> = client
            .sessions
            .iter()
            .map(|s| {
                let extras = client.session_extras.get(&s.id);
                SidebarSession::from_core(
                    s,
                    extras,
                    Some(ws.connection_id.clone()),
                    Some(active_profile.clone()),
                    pinned_set.contains(&s.id),
                    false,
                )
            })
            .collect();
        merge_explicit_project_sessions(
            &mut core_sessions,
            active_cached_projects,
            &live.cached_project_sessions,
            &active_profile,
            |row| {
                row.pinned |= pinned_set.contains(&row.id);
                if let Some(tab) = client
                    .tabs
                    .iter()
                    .find(|t| t.profile == active_profile && t.owns_session(&row.id))
                {
                    let t = tab.chat.title.trim();
                    if !t.is_empty() && !is_placeholder_title(t) {
                        row.title = Some(t.to_owned());
                    }
                }
            },
        );
        pinned::merge_backfilled_pinned(
            &mut core_sessions,
            live.dirty_refresh.session_meta.for_profile(&active_profile),
            pinned::cached_pinned_for(&live.cached_pinned, &active_profile),
            client,
            &ws.connection_id,
            &active_profile,
        );
        subagent_sidebar_sync::enrich_core_sessions(
            &mut core_sessions,
            live.dirty_refresh.session_meta.for_profile(&active_profile),
        );
        let remote_source = !ws.connection_id.eq_ignore_ascii_case("local");
        let empty_dots = HashMap::new();
        let mut all_pinned_sessions: Vec<SidebarSession> = Vec::new();
        let mut agents = Vec::with_capacity(roster.len());
        let mut chat_count_more = HashSet::new();
        for entry in &roster {
            let profile = entry.name.as_str();
            let display_name = roster_display_name(entry, remote_source);
            let is_active = profile == active_profile;
            let visible = if is_active {
                filter_sidebar_sessions(
                    &core_sessions,
                    &SidebarFilterOptions {
                        profile: Some(profile.to_owned()),
                        ..SidebarFilterOptions::default()
                    },
                )
            } else {
                Vec::new()
            };
            let projects = live.cached_projects.get(profile).unwrap_or(&empty_projects);
            let active_projects = active_portal_projects(projects, &visible, Some(profile), None);
            let (by_project, ungrouped) =
                cache::bucket_and_sort_sessions(&visible, &active_projects, projects, &dots);
            let expanded_set = expanded_by_profile.get(profile);
            let row_selected = is_active.then_some(active_sid).flatten();
            let project_rows: Vec<ProjectRowModel> = active_projects
                .iter()
                .map(|summary| {
                    let rows = by_project
                        .get(summary.project.id.as_str())
                        .map_or(&[][..], Vec::as_slice);
                    let expanded =
                        expanded_set.is_some_and(|set| set.contains(&summary.project.id));
                    let exp_cls = expanded_clusters
                        .get(&(profile.to_owned(), Some(summary.project.id.clone())));
                    let mut row = subagent_sidebar_sync::build_project_row(
                        summary,
                        rows,
                        &dots,
                        row_selected,
                        expanded,
                        exp_cls,
                        now_epoch_s,
                    );
                    // Only the agent in front lists its chats here.
                    row.mark_read(is_active && live.has_read_project(profile, &row.id));
                    if !ws.sidebar.fleet.simple {
                        subagent_sidebar_sync::tag_worktrees(&mut row, &summary.project, rows);
                    }
                    row
                })
                .collect();
            let pinned = if is_active {
                all_pinned_sessions.extend(visible.iter().filter(|s| s.pinned).cloned());
                pinned::build_pinned_rows(&visible, &dots, &unread_guards, now_ms, now_epoch_s)
            } else {
                let rows =
                    pinned::non_active_pinned_sessions(live, client, &ws.connection_id, profile);
                all_pinned_sessions.extend(rows.iter().cloned());
                pinned::build_pinned_rows(&rows, &empty_dots, &unread_guards, now_ms, now_epoch_s)
            };
            let un_exp = expanded_clusters.get(&(profile.to_owned(), None));
            let clusters = subagent_sidebar_sync::build_cluster_models(
                &ungrouped,
                &dots,
                row_selected,
                un_exp,
                now_epoch_s,
            );
            let dot_state = visible
                .iter()
                .filter_map(|s| dots.get(&s.id).copied())
                .filter(|d| d.has_live_turn())
                .min_by_key(|d| d.live_state_rank().unwrap_or(u8::MAX))
                .unwrap_or(SessionDotState::Idle);
            let screen_tone = cache::reconnect::resolve_screen_tone_swr(client, live, profile);
            let is_bot = display::has_supported_screen(screen_tone);
            let stored_count = visible.iter().filter(|s| !s.provisional).count();
            let count = agent_chat_count(
                profile,
                stored_count,
                !client.cursor.is_empty(),
                &live.cached_profile_usage,
            );
            if count.more {
                chat_count_more.insert(profile.to_owned());
            }
            let status_label = overview_status_label(online, false, dot_state, false);
            let routines = live
                .cached_routines
                .get(profile)
                .cloned()
                .unwrap_or_default();
            agents.push(LoadedAgent {
                card: AgentCardModel {
                    profile: profile.to_owned(),
                    display_name: display_name.clone(),
                    project_count: project_rows.len(),
                    active_chat_count: count.value,
                    selected: is_active,
                    dot_state,
                    is_bot,
                },
                overview: AgentOverviewModel {
                    profile: profile.to_owned(),
                    display_name,
                    status_label: status_label.to_owned(),
                    is_busy: dot_state.shows_running_arc(),
                    bot_mode_loaded: is_bot,
                    screen_tone,
                    screen_status_label: screen_tone
                        .map(OverviewScreenTone::caption)
                        .unwrap_or_default()
                        .to_owned(),
                    screen_running: screen_tone.is_some_and(OverviewScreenTone::is_running),
                    owner_connection_id: Some(ws.connection_id.clone()),
                },
                default_model: None,
                projects: project_rows,
                pinned,
                clusters,
                routines,
            });
        }
        let profiles_changed = ws.agents.len() != agents.len()
            || ws
                .agents
                .iter()
                .zip(&agents)
                .any(|(a, b)| a.card.profile != b.card.profile);
        (ws.agents, ws.active_profile) = (agents, active_profile.clone());
        ws.sidebar.agent_chat_count_more = chat_count_more;
        if let Some(idx) = ws
            .agents
            .iter()
            .position(|a| a.card.profile == active_profile)
        {
            ws.sidebar.agents = ws.agents.iter().map(|a| a.card.clone()).collect();
            ws.sidebar.selected_agent = Some(active_profile.clone());
            {
                let active = &ws.agents[idx];
                ws.sidebar.projects.clone_from(&active.projects);
                ws.sidebar.pinned = pinned::build_combined_pinned_rows(
                    &all_pinned_sessions,
                    &active_profile,
                    &dots,
                    &unread_guards,
                    now_ms,
                    now_epoch_s,
                );
                ws.sidebar.clusters.clone_from(&active.clusters);
                ws.overview.agent.clone_from(&active.overview);
                ws.overview.routines.clone_from(&active.routines);
                ws.transcript
                    .agent_name
                    .clone_from(&active.card.display_name);
                ws.composer.placeholder = portal_placeholder(&active.card.display_name);
            }
            sync_sidebar_agent_maps(&mut ws.sidebar, &ws.agents, &active_profile);
            crate::live_client::fleet_roster_fetch::fleet_sidebar_glue::sync_live_sidebar(
                ws, live, client, &roster,
            );
            tabs::prune_agent_menu(client, live, &mut ws.sidebar);
            live_sidebar_hydrate::hydrate_live_sidebar(client, ws);
            subagent_sidebar_sync::hydrate_agent_project_clusters(client, ws);
            ws.overview.avatar_override =
                live_project_glue::overview_avatar_for_profile(ws, live, &active_profile);
            ws.overview.active_connection_id = Some(ws.connection_id.clone());
            ws.overview.needs_you = collect_client_needs_you(client, &active_profile);
        }
        if profiles_changed {
            shell.commands = ws.default_commands();
        }
        live.project_cache
            .store_sidebar(sb_key, cache::sidebar_ws_guard(ws));
    }
    SidebarPass {
        mode,
        host_label,
        is_custom_host,
        dots,
        rebuilt: sidebar_rebuilt,
    }
}
fn project_chat(
    client: &Client,
    live: &mut LiveState,
    ws: &mut LoadedWorkspace,
    shell: &mut ShellState,
    now_epoch_s: i64,
    tab_snap: cache::reconnect::OnlineTabSnap,
    pass: SidebarPass,
) -> ConnectionMode {
    use crate::workspace::workspace_scroll::timeline_glue::display;
    let page = display::take(live, &mut ws.transcript);
    let SidebarPass {
        mode,
        host_label,
        is_custom_host,
        dots,
        rebuilt: sidebar_rebuilt,
    } = pass;
    let now_ms = now_epoch_s.saturating_mul(1000);
    let active_profile = ws.active_profile.clone();
    crate::workspace_actions::routine_toggle::bind_scope(client, live, ws);
    ws.overview.screen_thumbnail = if ws.overview.agent.screen_running {
        live.display_status.thumbnail_for(&active_profile)
    } else {
        None
    };
    let lost_banner = live_project_glue::cached_recovery_banner(client, live);
    tabs::project_tabs(client, &dots, live, ws, shell);
    let active_branch = if let Some(tab) = client.tabs.get(client.selected) {
        project_active_tab(client, tab, live, ws, now_epoch_s, sidebar_rebuilt)
    } else {
        let (tr, cp) = (&mut ws.transcript, &mut ws.composer);
        if ws.active_session_id.is_some() || live.last_timeline_rev.is_some() {
            cache::clear_transcript_session_maps(tr);
            cp.editing_message = None;
        }
        (ws.active_session_id, tr.busy, cp.busy, tr.provider_wait) = (None, false, false, None);
        tr.wait = wings_transcript::WaitRowModel::default();
        (cp.background_task_count, cp.show_status_grip) = (0, false);
        (cp.prompt_suggestion, cp.send_disabled, cp.connection_notice) = (None, false, None);
        (tr.error_banner, cp.workspace_label, cp.branch_label) = (lost_banner, None, None);
        tr.session_title.clear();
        let (pc, it) = (&mut live.project_cache, &mut ws.overview.items);
        reuse::saved_projection::park(client, now_epoch_s, pc, tr, it);
        tr.attachment_images.clear();
        session_switch::clear_loading(tr);
        ws.overview.items = Default::default();
        live.approval_decisions.clear();
        live.clarify_decisions.clear();
        (live.last_timeline_rev, live.last_projection_key) = (None, None);
        None
    };
    crate::status_stack_glue::sync_client_status_stack(
        client,
        &mut live.subagent_polls,
        &mut ws.composer,
        now_ms,
    );
    shell.active_context_label = ws.composer.workspace_label.clone();
    ws.session_dots = dots;
    ws.sync_overview_status();
    live.project_cache.set_skip_metadata_scan(!sidebar_rebuilt);
    project_models_and_effort(client, live, ws);
    display::restore(page, client, live, &mut ws.transcript);
    live.project_cache.set_skip_metadata_scan(false);
    if ws.sidebar.is_searching() || ws.sidebar.filter.has_active_filter(true) {
        pinned::sync_filtered_agent_counts(ws, live);
        live.project_cache
            .refresh_sidebar_guard(cache::sidebar_ws_guard(ws));
    }
    let on = mode == ConnectionMode::Connected;
    let prev_branch = cache::reconnect::take_prev_branch(&tab_snap, on, client, ws, shell);
    let plugin_status_items = std::mem::take(&mut shell.status_bar.plugin_status_items);
    shell.status_bar = build_live_status_bar(client, &host_label);
    if is_custom_host {
        shell.status_bar.host = Some(host_label);
    }
    shell.status_bar.plugin_status_items = plugin_status_items;
    shell.status_bar.branch = shell.status_bar.branch.take().or(active_branch);
    live_project_glue::ra::sync_shell_route_allowance(shell, &client.status_metrics());
    live_project_glue::apply_live_status_bar(
        &mut shell.status_bar,
        client,
        prev_branch.as_deref(),
        live.server_version.as_deref(),
        mode == ConnectionMode::Connected,
    );
    mode
}
fn project_active_tab(
    client: &Client,
    tab: &Tab,
    live: &mut LiveState,
    ws: &mut LoadedWorkspace,
    now_epoch_s: i64,
    sidebar_rebuilt: bool,
) -> Option<String> {
    let session_id = tab_session_id(tab).map(str::to_owned);
    let had_prev_view = live.last_timeline_rev.is_some();
    let same_view = live
        .last_timeline_rev
        .is_some_and(|(v, _, _)| v == tab.view_id);
    if cache::should_clear_transcript_maps(
        ws.active_session_id.as_deref(),
        session_id.as_deref(),
        had_prev_view,
        same_view,
    ) {
        cache::clear_transcript_session_maps(&mut ws.transcript);
        ws.composer.editing_message = None;
    }
    let session_changed = ws.active_session_id.as_deref() != session_id.as_deref();
    ws.active_session_id = session_id.clone();
    if let Some(id) = session_id.as_deref()
        && !wings_protocol::remote_owner::is_remote(&tab.profile)
        && (sidebar_rebuilt || session_changed || ws.sidebar.selected_session_id() != Some(id))
    {
        ws.sidebar.sync_selected_session(id);
    }
    let (tr, cp, c) = (&mut ws.transcript, &mut ws.composer, &tab.chat);
    let tab_on = client.phase_for(tab) == Phase::Online;
    let w = trimmed_non_empty(tab_on.then_some(c.provider_wait.as_str()));
    (tr.busy, cp.busy, tr.provider_wait) = (c.busy, c.busy, w.map(str::to_owned));
    crate::subagent_glue::project_wait_row(client, tab, &mut live.subagent_polls, &mut tr.wait);
    crate::prompt_suggestion_glue::project_tab_suggestion(client, tab, live, cp);
    let bg = running_background_count(tab);
    (cp.background_task_count, tr.session_title) = (bg, resolve_session_title(client, tab));
    let raw_cwd = client.tab_folder(tab);
    let workspace_label = raw_cwd.as_deref().map(short_path_tail);
    let branch = live_project_glue::resolve_active_branch(tab, session_id.as_deref(), live);
    ws.composer.branch_label = workspace_label
        .as_ref()
        .and_then(|_| format_workspace_branch(branch.as_deref()));
    ws.composer.workspace_label = workspace_label;
    ws.composer.show_status_grip = ws.composer.branch_label.is_some() || bg > 0;
    let rev_key = (
        tab.view_id,
        tab.chat.timeline_revision,
        client.approval_revision,
    );
    let proj_key = tab_projection_key(tab, session_id.as_deref())
        .rotate_left(2)
        .wrapping_add(crate::approval_glue::display::key(client));
    let has_renderable = session_switch::tab_has_renderable(tab);
    sync_composer_connection(client, tab, live, ws, has_renderable);
    ws.transcript.has_older = tab.history.has_older();
    ws.transcript.can_review = tab.chat.cwd.as_ref().is_some_and(|c| !c.trim().is_empty());
    session_switch::sync_loading(client, tab, has_renderable, same_view, &mut ws.transcript);
    let (sp, t) = (&mut live.project_cache.saved_projections, now_epoch_s);
    sp.prune(client, t);
    if !(ws.transcript.messages.is_empty() && has_renderable)
        && live.project_cache.finished.initialized()
        && live.last_timeline_rev == Some(rev_key)
        && live.last_projection_key == Some(proj_key)
    {
        media_fetch::sync_tab_attachment_images(ws, live, tab);
        crate::prompt_glue::project(client, tab, false, &mut ws.transcript);
        ws.transcript
            .messages
            .update(|m| crate::live_client::tool_progress::sync_row_progress(tab, m));
        return branch;
    }
    let reuse = same_view && live.last_projection_key.is_some();
    if !same_view {
        let (tr, it) = (&mut ws.transcript, &mut ws.overview.items);
        reuse::saved_projection::park(client, now_epoch_s, &mut live.project_cache, tr, it);
    }
    live.approval_decisions.clear();
    live.clarify_decisions.clear();
    let sid = session_id.as_deref();
    let ap_ui = &mut ws.transcript.approval_ui;
    let approval = crate::approval_glue::project(client, tab, live, ap_ui);
    let mut has_card = approval.is_some();
    if !reuse
        && reuse::saved_projection::restore(
            client,
            tab,
            live,
            ws,
            (sid, now_epoch_s, has_card, rev_key, proj_key),
        )
    {
        return branch;
    }
    let (shown, finished) = (
        &mut ws.transcript.messages,
        &mut live.project_cache.finished,
    );
    let mut projected = finished.project(client, tab, sid, now_epoch_s, reuse, shown);
    crate::approval_sync_glue::ack_mounted(client, tab);
    if let Some(card) = approval {
        let card_id = card.id.clone();
        attach_card(
            projected.tail(),
            &card_id,
            |m| m.approval.is_none(),
            |m| m.approval = Some(card),
        );
    }
    if tab.show_question() && reuse::saved_projection::attach_clarify(tab, live, projected.tail()) {
        has_card = true;
    }
    let finished = &mut live.project_cache.finished;
    finished.show(
        client,
        tab,
        projected,
        &mut ws.transcript,
        &mut ws.overview.items,
    );
    media_fetch::sync_tab_attachment_images(ws, live, tab);
    crate::prompt_glue::project(client, tab, true, &mut ws.transcript);
    let rev = ws.transcript.messages.revision();
    let pc = &mut live.project_cache;
    pc.saved_projections
        .note_active(tab, &pc.finished, rev, has_card);
    (live.last_timeline_rev, live.last_projection_key) = (Some(rev_key), Some(proj_key));
    branch
}
fn roster_display_name(entry: &RosterAgent, remote_source: bool) -> String {
    for candidate in [
        entry.explicit_display_name(remote_source),
        entry.ui_title.as_str(),
        entry.title.as_str(),
        entry.name.as_str(),
    ] {
        let trimmed = candidate.trim();
        if !trimmed.is_empty() {
            return if trimmed == "default" {
                "Hermes".to_owned()
            } else {
                trimmed.to_owned()
            };
        }
    }
    "Hermes".to_owned()
}
fn tab_session_id(tab: &Tab) -> Option<&str> {
    [tab.chat.stored.as_str(), tab.chat.id.as_str()]
        .into_iter()
        .find(|s| !s.is_empty())
}
pub(crate) fn tab_stable_key(tab: &Tab) -> String {
    tab_session_id(tab).map_or_else(|| format!("view-{}", tab.view_id), str::to_owned)
}
fn expanded_ids(rows: &[ProjectRowModel]) -> HashSet<String> {
    rows.iter()
        .filter(|p| p.expanded)
        .map(|p| p.id.clone())
        .collect()
}
fn collect_expanded_projects(ws: &LoadedWorkspace) -> HashMap<String, HashSet<String>> {
    let mut expanded: HashMap<String, HashSet<String>> = HashMap::new();
    for agent in &ws.agents {
        let set = expanded_ids(&agent.projects);
        if !set.is_empty() {
            expanded.insert(agent.card.profile.clone(), set);
        }
    }
    for (profile, rows) in &ws.sidebar.agent_projects {
        if !rows.is_empty() {
            expanded.insert(profile.clone(), expanded_ids(rows));
        }
    }
    if let Some(selected) = ws.sidebar.selected_agent.as_deref() {
        expanded.insert(selected.to_owned(), expanded_ids(&ws.sidebar.projects));
    } else if !ws.sidebar.projects.is_empty() {
        expanded.insert(
            ws.active_profile.clone(),
            expanded_ids(&ws.sidebar.projects),
        );
    }
    expanded
}
pub(crate) fn trimmed_non_empty(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|s| !s.is_empty())
}
fn session_list_title<'a>(client: &'a Client, tab: &Tab) -> Option<&'a str> {
    let stored = tab.chat.stored.as_str();
    client.sessions.iter().find_map(|s| {
        if !tab.owns_session(&s.id) {
            return None;
        }
        let title = s.title.trim();
        (!title.is_empty() && title != s.id && title != stored && !is_placeholder_title(title))
            .then_some(title)
    })
}
fn resolve_title_with_fallback(client: &Client, tab: &Tab, raw: &str, fallback: &str) -> String {
    let raw = raw.trim();
    if !raw.is_empty() && !is_placeholder_title(raw) && !tab.chat.title.trim().is_empty() {
        raw.to_owned()
    } else if let Some(pushed) = session_list_title(client, tab) {
        pushed.to_owned()
    } else if !raw.is_empty() {
        raw.to_owned()
    } else if !fallback.trim().is_empty() {
        fallback.trim().to_owned()
    } else {
        "New chat".to_owned()
    }
}
fn resolve_tab_title(client: &Client, tab: &Tab) -> String {
    resolve_title_with_fallback(client, tab, tab.title(), "")
}
fn resolve_session_title(client: &Client, tab: &Tab) -> String {
    resolve_title_with_fallback(client, tab, tab.session_title(), tab.title())
}
fn tab_projection_key(tab: &Tab, session_id: Option<&str>) -> u64 {
    let mut hasher = DefaultHasher::new();
    crate::error_card_glue::hash_cards((tab.binding, session_id), tab, &mut hasher);
    if let Some(first) = tab.chat.rows.first() {
        (first.key, first.revision()).hash(&mut hasher);
    }
    if let Some(last) = tab.chat.rows.last() {
        (
            last.key,
            last.revision(),
            last.tool.is_some(),
            last.media.len(),
            last.error_card.is_some(),
        )
            .hash(&mut hasher);
    }
    (tab.history.has_older(), tab.history.is_unconfirmed()).hash(&mut hasher);
    (tab.show_question(), tab.chat.questions.len()).hash(&mut hasher);
    for q in &tab.chat.questions {
        (q.id.to_string(), q.approval, q.waiting, q.generation).hash(&mut hasher);
    }
    hasher.finish()
}
pub(crate) fn attach_card(
    messages: &mut Vec<TranscriptMessage>,
    fallback_id: &str,
    can_attach: impl FnOnce(&TranscriptMessage) -> bool,
    apply: impl FnOnce(&mut TranscriptMessage),
) {
    if let Some(last) = messages.last_mut()
        && last.role == MessageRole::Assistant
        && can_attach(last)
    {
        apply(last);
        return;
    }
    let mut msg = TranscriptMessage {
        id: format!("{fallback_id}-msg"),
        role: MessageRole::Assistant,
        ..TranscriptMessage::default()
    };
    apply(&mut msg);
    messages.push(msg);
}
pub(crate) fn short_host_label(raw: &str) -> String {
    let cleaned = redact_display_url(raw);
    let no_scheme = cleaned
        .split_once("://")
        .map_or(cleaned.as_str(), |(_, r)| r);
    no_scheme.trim_end_matches('/').to_owned()
}
fn running_background_count(tab: &Tab) -> usize {
    let bg = &tab.chat.status_stack.background;
    bg.iter()
        .filter(|p| p.state == BackgroundState::Running)
        .count()
}
pub(crate) fn redact_banner(raw: &str, client: &Client, live: &LiveState) -> String {
    let ct = client
        .profile_rest_account()
        .map_or_else(String::new, |c| c.token);
    let g = live.http_client.read().unwrap_or_else(|e| e.into_inner());
    let ht = g.as_ref().map_or("", |c| c.connection().token.as_str());
    sanitize_error_message(raw, &[ct.as_str(), ht])
}
fn current_epoch_s() -> i64 {
    reuse::current_epoch_s()
}
#[cfg(test)]
use serde_json::{Value, json};
#[cfg(test)]
#[path = "live_project_cache_tests.rs"]
mod cache_tests;
#[cfg(test)]
#[path = "live_project_display_tests.rs"]
mod display_tests;
#[cfg(test)]
#[path = "live_sidebar_hydrate_tests.rs"]
mod live_sidebar_hydrate_tests;
#[cfg(test)]
#[path = "live_project_overview_tests.rs"]
mod overview_tests;
#[cfg(test)]
#[path = "live_project_pinned_tests.rs"]
mod pinned_tests;
#[cfg(test)]
#[path = "live_project_tests.rs"]
mod tests;
#[cfg(test)]
#[test]
fn project_client_retains_applied_status_bar_fields() {
    crate::install_test_guards();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let mut client = Client::new(tx);
    client.phase = Phase::Online;
    let mut live =
        LiveState::new(crate::upstream::GatewayPortalUpstream::offline().shared_client());
    live.server_version = Some("2.9.1".into());
    let (mut ws, mut shell) = (LoadedWorkspace::empty(None), ShellState::default());
    shell.status_bar.backend_version = Some("2.9.1".into());
    project_client(&client, &mut live, &mut ws, &mut shell);
    assert_eq!(shell.status_bar.backend_version.as_deref(), Some("2.9.1"));
}
