//! Active-work quit guard wiring for [`crate::bootstrap`], [`crate::window_bounds`],
//! and [`wings_protocol::quit_guard`].
//!
//! Prompts natively via GPUI `0.3.0`'s [`Window::prompt`] when quitting the app
//! (`Quit` action) or closing the last [`WingsWorkspace`] window while at least
//! one chat has an active turn, streaming message, or running subagent/background
//! task. Bypassed when idle, under test/isolation guards, under `--state`,
//! `--exit-after-ms`, `--check-startup`, or once already confirmed.
//!
//! Note: GPUI `0.3.0` documents that [`App::on_app_quit`] cannot cancel an
//! already-started OS termination event (there is no `on_should_quit` hook), so
//! interception operates at `Quit`, `CloseWindow`, and `on_window_should_close`.

use std::collections::{HashMap, HashSet};

use gpui::{AnyWindowHandle, App, BorrowAppContext, Global, PromptButton, PromptLevel, Window};
use wings_i18n::files::discard_edits;
use wings_i18n::generated::strings::PREVIEW_UNSAVED_CHANGES;
use wings_protocol::core::status_stack::BackgroundState;
use wings_protocol::core::subagents::LiveWorkEntry;
use wings_protocol::core::{Client, Phase, Tab};
use wings_protocol::quit_guard::{
    QUIT_CANCEL_LABEL, QUIT_CONFIRM_LABEL, QuitPrompt, quit_prompt_for,
};

use crate::RuntimeOptions;
use crate::globals::{ProtocolClientGlobal, WingsAppGlobals};
use crate::window_bounds;
use crate::workspace::WingsWorkspace;
use crate::workspace_mutations::norm_profile;

const CONFIRM_BUTTON_INDEX: usize = 1;

#[derive(Default)]
struct QuitGuardState {
    check_pending: bool,
    prompt_in_flight: bool,
    confirmed: bool,
}

impl Global for QuitGuardState {}

#[cfg(test)]
struct AllowTestPrompt(bool);

#[cfg(test)]
impl Global for AllowTestPrompt {}

#[derive(Clone, Copy)]
enum PendingAction {
    QuitApp,
    /// `last` when the app ends with it.
    CloseWindow {
        window: AnyWindowHandle,
        last: bool,
    },
}

#[derive(Default)]
struct ActiveWorkCollector {
    seen_ids: HashSet<String>,
    seen_titles: HashSet<String>,
    titles: Vec<String>,
    count: usize,
}

impl ActiveWorkCollector {
    fn record(&mut self, ids: &[&str], title: Option<&str>) {
        self.record_scoped("__fixture__", ids, title);
    }

    fn record_scoped(&mut self, owner: &str, ids: &[&str], title: Option<&str>) {
        let scoped: Vec<String> = ids
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(|s| format!("{owner}\0{s}"))
            .collect();
        if scoped.is_empty() {
            return;
        }
        if scoped.iter().any(|id| self.seen_ids.contains(id)) {
            self.seen_ids.extend(scoped);
            return;
        }
        self.seen_ids.extend(scoped);
        self.count += 1;
        if let Some(clean_title) = title.map(str::trim).filter(|s| !s.is_empty())
            && self.seen_titles.insert(clean_title.to_owned())
        {
            self.titles.push(clean_title.to_owned());
        }
    }
}

fn with_state(cx: &mut App, f: impl FnOnce(&mut QuitGuardState)) {
    if !cx.has_global::<QuitGuardState>() {
        cx.set_global(QuitGuardState::default());
    }
    cx.update_global::<QuitGuardState, _>(|state, _| f(state));
}

pub(crate) fn is_confirmed(cx: &App) -> bool {
    cx.try_global::<QuitGuardState>()
        .is_some_and(|state| state.confirmed)
}

fn is_busy_prompting(cx: &App) -> bool {
    cx.try_global::<QuitGuardState>()
        .is_some_and(|state| state.prompt_in_flight || state.check_pending)
}

fn set_check_pending(pending: bool, cx: &mut App) {
    with_state(cx, |state| state.check_pending = pending);
}

fn set_prompt_in_flight(in_flight: bool, cx: &mut App) {
    with_state(cx, |state| state.prompt_in_flight = in_flight);
}

/// Marks the current application session as confirmed to quit so teardown does
/// not re-prompt or spawn additional windows.
pub(crate) fn mark_confirmed(cx: &mut App) {
    with_state(cx, |state| {
        state.confirmed = true;
        state.check_pending = false;
        state.prompt_in_flight = false;
    });
}

fn effective_isolated(cx: &App) -> bool {
    #[cfg(test)]
    if cx
        .try_global::<AllowTestPrompt>()
        .is_some_and(|allow| allow.0)
    {
        return false;
    }
    window_bounds::is_isolated()
        || cx
            .try_global::<WingsAppGlobals>()
            .is_some_and(|globals| globals.isolated)
}

/// Pure bypass predicate evaluated before presenting a quit confirmation dialog.
pub(crate) fn should_bypass_with(
    isolated: bool,
    options: Option<&RuntimeOptions>,
    confirmed: bool,
) -> bool {
    isolated
        || confirmed
        || options.is_some_and(|o| {
            o.state_preset.is_some() || o.exit_after_ms.is_some() || o.headless_smoke
        })
}

fn should_bypass(cx: &App) -> bool {
    let options = cx.try_global::<WingsAppGlobals>().map(|g| &g.options);
    should_bypass_with(effective_isolated(cx), options, is_confirmed(cx))
}

type AliasMap<'a> = HashMap<(&'a str, &'a str), Vec<&'a str>>;
type TitleMap<'a> = HashMap<(&'a str, &'a str), &'a str>;

pub(crate) fn is_roster_entry_active(entry: &LiveWorkEntry) -> bool {
    entry.subagents > 0
        || entry.background > 0
        || entry.tasks.iter().any(|task| task.status.is_live())
}

fn push_unique<'a>(out: &mut Vec<&'a str>, raw: &'a str) {
    let trimmed = raw.trim();
    if !trimmed.is_empty() && !out.contains(&trimmed) {
        out.push(trimmed);
    }
}

fn tab_aliases<'a>(client: &'a Client, tab: &'a Tab, active_online: bool) -> Vec<&'a str> {
    let mut aliases = Vec::new();
    for raw in [&tab.chat.stored, &tab.chat.id] {
        push_unique(&mut aliases, raw);
    }
    if active_online && norm_profile(&tab.profile) == norm_profile(client.profile()) {
        let base_len = aliases.len();
        for idx in 0..base_len {
            let key = aliases[idx];
            if let Some(extras) = client.session_extras.get(key) {
                for ancestor in &extras.lineage_ids {
                    push_unique(&mut aliases, ancestor);
                }
            }
        }
    }
    aliases
}

fn merge_aliases<'a>(groups: &mut AliasMap<'a>, owner: &'a str, seeds: &[&'a str]) {
    let mut merged = Vec::new();
    for &seed in seeds {
        push_unique(&mut merged, seed);
        if let Some(existing) = groups.get(&(owner, seed.trim())) {
            for &member in existing {
                push_unique(&mut merged, member);
            }
        }
    }
    if merged.len() < 2 {
        return;
    }
    for &member in &merged {
        groups.insert((owner, member), merged.clone());
    }
}

fn expand_aliases<'a>(owner: &'a str, seeds: &[&'a str], groups: &AliasMap<'a>) -> Vec<&'a str> {
    let mut out = Vec::new();
    for &seed in seeds {
        let trimmed = seed.trim();
        if trimmed.is_empty() {
            continue;
        }
        push_unique(&mut out, trimmed);
        if let Some(group) = groups.get(&(owner, trimmed)) {
            for &member in group {
                push_unique(&mut out, member);
            }
        }
    }
    out
}

fn record_owner_sid<'a>(
    out: &mut ActiveWorkCollector,
    owner: &'a str,
    sid: &'a str,
    explicit_title: Option<&'a str>,
    groups: &AliasMap<'a>,
    titles: &TitleMap<'a>,
) {
    let aliases = expand_aliases(owner, &[sid], groups);
    if aliases.is_empty() {
        return;
    }
    let title = explicit_title
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .or_else(|| {
            aliases
                .iter()
                .find_map(|&alias| titles.get(&(owner, alias)).copied())
        });
    out.record_scoped(owner, &aliases, title);
}

fn merge_session_extras<'a>(
    owner: &'a str,
    extras_map: &'a HashMap<String, wings_protocol::core::SessionExtras>,
    groups: &mut AliasMap<'a>,
) {
    let mut extra_keys: Vec<&String> = extras_map.keys().collect();
    extra_keys.sort();
    for sid in extra_keys {
        if let Some(extras) = extras_map.get(sid)
            && !extras.lineage_ids.is_empty()
        {
            let mut seeds = vec![sid.as_str()];
            seeds.extend(extras.lineage_ids.iter().map(String::as_str));
            merge_aliases(groups, owner, &seeds);
        }
    }
}

fn record_session_titles<'a>(
    owner: &'a str,
    sessions: &'a [wings_protocol::core::Session],
    titles: &mut TitleMap<'a>,
) {
    for session in sessions {
        let (id, title) = (session.id.trim(), session.title.trim());
        if !id.is_empty() && !title.is_empty() {
            titles.entry((owner, id)).or_insert(title);
        }
    }
}

fn record_busy_sessions<'a>(
    out: &mut ActiveWorkCollector,
    owner: &'a str,
    sessions: &'a [wings_protocol::core::Session],
    groups: &AliasMap<'a>,
    titles: &TitleMap<'a>,
) {
    for session in sessions {
        if session.busy {
            record_owner_sid(
                out,
                owner,
                &session.id,
                Some(&session.title),
                groups,
                titles,
            );
        }
    }
}

fn collect_client_work(client: &Client, out: &mut ActiveWorkCollector) {
    let active_owner = norm_profile(client.profile());
    let active_online = client.phase == Phase::Online;
    let parked = client.parked_online_sessions();
    let mut owner_online: HashMap<&str, bool> = HashMap::new();
    owner_online.insert(active_owner, active_online);
    for &(profile, _, _) in &parked {
        owner_online.insert(norm_profile(profile), true);
    }
    for tab in &client.tabs {
        let on = client.phase_for(tab) == Phase::Online;
        owner_online
            .entry(norm_profile(&tab.profile))
            .and_modify(|seen| *seen |= on)
            .or_insert(on);
    }

    let mut groups: AliasMap<'_> = HashMap::new();
    let mut titles: TitleMap<'_> = HashMap::new();
    if active_online {
        merge_session_extras(active_owner, &client.session_extras, &mut groups);
    }
    for &(profile, _, extras) in &parked {
        merge_session_extras(norm_profile(profile), extras, &mut groups);
    }
    for tab in &client.tabs {
        if client.phase_for(tab) != Phase::Online {
            continue;
        }
        let owner = norm_profile(&tab.profile);
        let seeds = tab_aliases(client, tab, active_online);
        merge_aliases(&mut groups, owner, &seeds);
        let title = tab.chat.title.trim();
        if !title.is_empty() {
            for alias in expand_aliases(owner, &seeds, &groups) {
                titles.entry((owner, alias)).or_insert(title);
            }
        }
    }
    if active_online {
        record_session_titles(active_owner, &client.sessions, &mut titles);
    }
    for &(profile, sessions, _) in &parked {
        record_session_titles(norm_profile(profile), sessions, &mut titles);
    }

    for tab in &client.tabs {
        if client.phase_for(tab) != Phase::Online {
            continue;
        }
        let live_subagent = tab.chat.subagents.iter().any(|sub| sub.status.is_live());
        let running_bg = tab
            .chat
            .status_stack
            .background
            .iter()
            .any(|proc| proc.state == BackgroundState::Running);
        let roster_active = client
            .roster_entry_for_tab(tab)
            .as_ref()
            .is_some_and(is_roster_entry_active);
        if !(tab.chat.busy
            || live_subagent
            || running_bg
            || tab.creating.is_some()
            || roster_active)
        {
            continue;
        }
        let owner = norm_profile(&tab.profile);
        let seeds = tab_aliases(client, tab, active_online);
        let aliases = expand_aliases(owner, &seeds, &groups);
        let title = Some(tab.chat.title.trim())
            .filter(|t| !t.is_empty())
            .or_else(|| {
                aliases
                    .iter()
                    .find_map(|&alias| titles.get(&(owner, alias)).copied())
            });
        if aliases.is_empty() {
            let fallback_key = format!("__view__:{}", tab.view_id);
            out.record_scoped(owner, &[fallback_key.as_str()], title);
        } else {
            out.record_scoped(owner, &aliases, title);
        }
    }

    if active_online {
        record_busy_sessions(out, active_owner, &client.sessions, &groups, &titles);
        let mut roster_keys: Vec<&String> = client.live_work_roster.keys().collect();
        roster_keys.sort();
        for sid in roster_keys {
            if client
                .live_work_roster
                .get(sid)
                .is_some_and(is_roster_entry_active)
            {
                record_owner_sid(out, active_owner, sid, None, &groups, &titles);
            }
        }
    }
    for &(profile, sessions, _) in &parked {
        record_busy_sessions(out, norm_profile(profile), sessions, &groups, &titles);
    }

    let mut profiles: Vec<&String> = client.profile_rosters.keys().collect();
    profiles.sort();
    for profile in profiles {
        let owner = norm_profile(profile);
        let is_online = owner_online
            .get(owner)
            .copied()
            .unwrap_or_else(|| client.root_online());
        if !is_online {
            continue;
        }
        let Some(roster) = client.profile_rosters.get(profile) else {
            continue;
        };
        let mut sids: Vec<&String> = roster.entries.keys().collect();
        sids.sort();
        for sid in sids {
            if roster.entries.get(sid).is_some_and(is_roster_entry_active) {
                record_owner_sid(out, owner, sid, None, &groups, &titles);
            }
        }
    }
}

fn collect_fixture_workspace_work(
    ws: &WingsWorkspace,
    window_id: gpui::WindowId,
    out: &mut ActiveWorkCollector,
) {
    if ws.is_live_mode() {
        return;
    }
    let title_for = |sid: &str| {
        ws.workspace
            .sessions
            .get(sid)
            .map(|rec| rec.title.trim())
            .filter(|t| !t.is_empty())
    };
    for tab in &ws.shell.tabs {
        if tab.status.shows_running_arc() || tab.working {
            let title = Some(tab.title.trim())
                .filter(|t| !t.is_empty())
                .or_else(|| title_for(tab.id.trim()));
            out.record(&[&tab.id], title);
        }
    }
    let mut dot_keys: Vec<&String> = ws.workspace.session_dots.keys().collect();
    dot_keys.sort();
    for sid in dot_keys {
        if ws
            .workspace
            .session_dots
            .get(sid)
            .is_some_and(|dot| dot.shows_running_arc())
        {
            out.record(&[sid], title_for(sid.trim()));
        }
    }
    let streaming = ws
        .workspace
        .transcript
        .messages
        .iter()
        .any(|msg| msg.streaming);
    let active_busy = ws.workspace.composer.busy
        || ws.workspace.transcript.busy
        || streaming
        || ws.workspace.composer.background_task_count > 0;
    if active_busy {
        let fallback_key = format!("__window__:{window_id:?}");
        let key = ws
            .workspace
            .active_session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(fallback_key.as_str());
        let title = Some(ws.workspace.transcript.session_title.trim())
            .filter(|t| !t.is_empty())
            .or_else(|| title_for(key));
        out.record(&[key], title);
    }
}

/// Collects deduplicated active work across the live protocol client and any
/// fixture-mode [`WingsWorkspace`] windows.
pub(crate) fn collect_active_work(current: Option<&Window>, cx: &mut App) -> (usize, Vec<String>) {
    let mut out = ActiveWorkCollector::default();
    if let Some(client) = cx.try_global::<ProtocolClientGlobal>() {
        collect_client_work(&client.0, &mut out);
    }
    let current_id = current.map(|w| w.window_handle().window_id());
    if let Some(window) = current
        && let Some(root) = window.root::<WingsWorkspace>().flatten()
    {
        collect_fixture_workspace_work(root.read(cx), window.window_handle().window_id(), &mut out);
    }
    let handles = cx.windows();
    for handle in handles {
        if current_id == Some(handle.window_id()) {
            continue;
        }
        if let Some(ws_handle) = handle.downcast::<WingsWorkspace>() {
            let _ = ws_handle.update(cx, |ws, _, _| {
                collect_fixture_workspace_work(ws, handle.window_id(), &mut out);
            });
        }
    }
    (out.count, out.titles)
}

/// Files with edits that are not saved, in every window or only in `window`.
fn unsaved_files(window: Option<&Window>, cx: &mut App) -> Vec<String> {
    use crate::right_panel::files::edit::unsaved;
    if let Some(window) = window {
        let root = window.root::<WingsWorkspace>().flatten();
        return root.map_or_else(Vec::new, |ws| unsaved(ws.read(cx)));
    }
    let mut out = Vec::new();
    for handle in cx.windows() {
        if let Some(handle) = handle.downcast::<WingsWorkspace>() {
            let _ = handle.update(cx, |ws, _, _| out.extend(unsaved(ws)));
        }
    }
    out
}

/// Adds unsaved files to what is asked before leaving.
fn with_unsaved(prompt: Option<QuitPrompt>, files: &[String]) -> Option<QuitPrompt> {
    if files.is_empty() {
        return prompt;
    }
    let lost = discard_edits(&files.join(", "));
    Some(match prompt {
        Some(prompt) => QuitPrompt {
            detail: format!("{}\n\n{lost}", prompt.detail),
            ..prompt
        },
        None => QuitPrompt {
            message: PREVIEW_UNSAVED_CHANGES.to_owned(),
            detail: lost,
        },
    })
}

fn prompt_target_window(cx: &App) -> Option<AnyWindowHandle> {
    let active_ws = cx
        .active_window()
        .filter(|h| h.downcast::<WingsWorkspace>().is_some());
    let any_ws = || {
        cx.windows()
            .into_iter()
            .rev()
            .find(|h| h.downcast::<WingsWorkspace>().is_some())
    };
    active_ws
        .or_else(any_ws)
        .or_else(|| cx.active_window())
        .or_else(|| cx.windows().into_iter().next_back())
}

fn schedule_prompt(
    target: AnyWindowHandle,
    action: PendingAction,
    prompt: QuitPrompt,
    cx: &mut App,
) {
    set_prompt_in_flight(true, cx);
    crate::tray_glue::restore(cx);
    crate::hud::reveal_owner(target, cx);
    cx.defer(move |cx| {
        let rx = target
            .update(cx, |_, window, cx| {
                window.activate_window();
                let answers = [
                    PromptButton::cancel(QUIT_CANCEL_LABEL),
                    PromptButton::ok(QUIT_CONFIRM_LABEL),
                ];
                window.prompt(
                    PromptLevel::Warning,
                    &prompt.message,
                    Some(&prompt.detail),
                    &answers,
                    cx,
                )
            })
            .ok();
        let Some(rx) = rx else {
            set_prompt_in_flight(false, cx);
            return;
        };
        cx.spawn(async move |cx| {
            let answer = rx.await;
            cx.update(|cx| {
                set_prompt_in_flight(false, cx);
                if answer == Ok(CONFIRM_BUTTON_INDEX) {
                    match action {
                        PendingAction::QuitApp => {
                            mark_confirmed(cx);
                            super::quit_app(cx);
                        }
                        PendingAction::CloseWindow { window, last } => {
                            if last {
                                mark_confirmed(cx);
                            }
                            window_bounds::capture_and_flush_all(cx);
                            let _ = window.update(cx, |_, window, cx| {
                                window_bounds::flush_window(window, cx);
                                window.remove_window();
                            });
                        }
                    }
                }
            });
        })
        .detach();
    });
}

fn run_deferred_quit(cx: &mut App) {
    if should_bypass(cx) {
        super::quit_app(cx);
        return;
    }
    if is_busy_prompting(cx) {
        return;
    }
    let (count, titles) = collect_active_work(None, cx);
    let unsaved = unsaved_files(None, cx);
    let Some(prompt) = with_unsaved(quit_prompt_for(count, &titles), &unsaved) else {
        super::quit_app(cx);
        return;
    };
    let Some(target) = prompt_target_window(cx) else {
        super::quit_app(cx);
        return;
    };
    schedule_prompt(target, PendingAction::QuitApp, prompt, cx);
}

/// Handles a user-initiated `Quit` action. Invokes [`super::quit_app`]
/// synchronously when bypassed; otherwise defers inspection past any active
/// window dispatch frame so every workspace window can be inspected safely.
pub(crate) fn request_quit(cx: &mut App) {
    if should_bypass(cx) {
        super::quit_app(cx);
        return;
    }
    if is_busy_prompting(cx) {
        return;
    }
    set_check_pending(true, cx);
    cx.defer(|cx| {
        set_check_pending(false, cx);
        run_deferred_quit(cx);
    });
}

/// Evaluates whether `window` may close immediately. Returns `false` when it is
/// the last [`WingsWorkspace`] window and active work requires confirmation.
pub(crate) fn should_close_window(window: &mut Window, cx: &mut App) -> bool {
    if window.root::<WingsWorkspace>().flatten().is_none() || should_bypass(cx) {
        return true;
    }
    if crate::tray_glue::hide_on_close(window, cx) {
        return false;
    }
    let this_id = window.window_handle().window_id();
    let other_workspaces = cx
        .windows()
        .into_iter()
        .filter(|h| h.window_id() != this_id && h.downcast::<WingsWorkspace>().is_some())
        .count();
    let unsaved = unsaved_files(Some(window), cx);
    let last = other_workspaces == 0;
    if !last && unsaved.is_empty() {
        return true;
    }
    if is_busy_prompting(cx) {
        return false;
    }
    let work = last.then(|| collect_active_work(Some(window), cx));
    let work = work.and_then(|(count, titles)| quit_prompt_for(count, &titles));
    let Some(prompt) = with_unsaved(work, &unsaved) else {
        return true;
    };
    let window = window.window_handle();
    schedule_prompt(
        window,
        PendingAction::CloseWindow { window, last },
        prompt,
        cx,
    );
    false
}

#[cfg(test)]
pub(crate) fn set_allow_test_prompt(allow: bool, cx: &mut App) {
    cx.set_global(AllowTestPrompt(allow));
}

#[cfg(test)]
#[path = "quit_guard_tests.rs"]
mod tests;
