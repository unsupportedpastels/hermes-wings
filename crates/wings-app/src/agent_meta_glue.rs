//! Bot Mode settings of the connected gateway's agents: showing them, changing them, and what
//! they switch on.
//!
//! A change shows at once and is then written to the agent's own profile: one read of the current
//! entry, one write on top of it (`plugins/hermes-bots/data.ts`, `persistBotMetaPatch`). Nothing
//! reloads the agent list. The gateway announces no such changes, so one made on another computer
//! arrives with the list read on the next connection, or with this agent's next change here.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gpui::{AsyncApp, BorrowAppContext, Context, WeakEntity, Window};
use serde_json::{Value, json};
use wings_i18n::agent_menu as copy;
use wings_i18n::generated::strings as s;
use wings_protocol::core::bot_meta::{
    BotMeta, BotMetaPatch, SaveReply, SectionRef, configure_params, parse_bot_meta,
};
use wings_shell::model::{NavDestination, ToastTone as Tone};
use wings_sidebar::agents::agent_sections::{AgentFacts, AgentSection};
use wings_sidebar::fleet_state::FleetAction;
use wings_sidebar::model::{ProfileMenuKind, decode_fleet_agent_target};

use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_client::fleet_roster_fetch::fleet_sidebar_glue::fleet_machines;
use crate::prefs;
use crate::workspace::WingsWorkspace;
use crate::workspace_actions::browser_pane::RightPaneMode;
use crate::workspace_actions::session_actions::agent_menu_glue;

#[path = "manage_groups.rs"]
pub(crate) mod manage_groups;
#[path = "remote_meta_glue.rs"]
pub(crate) mod remote;

type C<'a> = Context<'a, WingsWorkspace>;

const LIST: &str = "profiles.list";
const CONFIGURE: &str = "profiles.configure";
/// Reads again this often after losing to another writer.
const ATTEMPTS: usize = 3;
/// `AUTO_RAISE_COOLDOWN_MS`.
const SCREEN_COOLDOWN: Duration = Duration::from_secs(30);

/// Per-window bookkeeping, dropped with the connection it belongs to.
#[derive(Default)]
pub(crate) struct AgentMetaState {
    connection: u64,
    shown: Option<u64>,
    loaded: bool,
    /// Changes waiting for the write in flight, one entry per agent.
    queued: HashMap<String, BotMetaPatch>,
    /// What the gateway last said, for each agent with a write in flight.
    confirmed: HashMap<String, BotMeta>,
    unread_revision: Option<u64>,
    unread: HashSet<(String, String)>,
    /// When an agent's Screen last opened by itself or was closed.
    screens: HashMap<String, Instant>,
    open_screen: Option<String>,
    /// The same for agents on other machines.
    pub(crate) remote: remote::RemoteMetas,
    pub(crate) groups: Option<manage_groups::ManageGroups>,
    #[cfg(test)]
    pub(crate) prefs_path: Option<PathBuf>,
}

impl AgentMetaState {
    #[cfg(test)]
    fn path(&self) -> Option<PathBuf> {
        self.prefs_path.clone()
    }
    #[cfg(not(test))]
    fn path(&self) -> Option<PathBuf> {
        prefs::default_path()
    }

    fn reset(&mut self, connection: u64) {
        let fresh = Self {
            connection,
            loaded: self.loaded,
            remote: std::mem::take(&mut self.remote),
            ..Self::default()
        };
        #[cfg(test)]
        let fresh = Self {
            prefs_path: self.prefs_path.take(),
            ..fresh
        };
        *self = fresh;
    }
}

fn save_prefs(ws: &WingsWorkspace) {
    if ws.options.state_preset.is_none()
        && let Some(path) = ws.live.agent_meta.path()
    {
        let _ = prefs::agent_sections::save_to(&path, &ws.workspace.sidebar.bots);
    }
}

fn load_prefs(ws: &mut WingsWorkspace) {
    if std::mem::replace(&mut ws.live.agent_meta.loaded, true) || ws.options.state_preset.is_some()
    {
        return;
    }
    if let Some(path) = ws.live.agent_meta.path() {
        let facts = std::mem::take(&mut ws.workspace.sidebar.bots.facts);
        let descriptions = std::mem::take(&mut ws.workspace.sidebar.bots.descriptions);
        ws.workspace.sidebar.bots = prefs::agent_sections::load_from(&path);
        ws.workspace.sidebar.bots.facts = facts;
        ws.workspace.sidebar.bots.descriptions = descriptions;
    }
}

/// Adds the sections agents name that this computer has not seen, and takes over a new name once
/// every member carries it (`adoptBotSectionsFromMeta`).
fn adopt_sections<'a>(
    sections: &mut Vec<AgentSection>,
    named: impl Iterator<Item = &'a SectionRef>,
) -> bool {
    let mut names: Vec<(&str, Option<&str>)> = Vec::new();
    for section in named.filter(|s| !s.name.is_empty()) {
        match names.iter_mut().find(|(id, _)| *id == section.id) {
            Some((_, name)) if *name != Some(section.name.as_str()) => *name = None,
            Some(_) => {}
            None => names.push((&section.id, Some(&section.name))),
        }
    }
    // The same order on every computer, whatever order the agents came in.
    names.sort_unstable();
    let mut changed = false;
    for (id, name) in names {
        let known = sections.iter_mut().find(|s| s.id == id);
        match (known, name) {
            (Some(known), Some(name)) if known.name != name => name.clone_into(&mut known.name),
            (None, Some(name)) => sections.push(AgentSection {
                id: id.to_owned(),
                name: name.to_owned(),
            }),
            _ => continue,
        }
        changed = true;
    }
    changed
}

/// Copies what the client knows into the sidebar.
fn project(ws: &mut WingsWorkspace, cx: &mut C<'_>) {
    load_prefs(ws);
    let Some(client) = cx.try_global::<Pcg>().map(|g| &g.0) else {
        return;
    };
    ws.live.agent_meta.shown = Some(client.bots.revision());
    let bots = &mut ws.workspace.sidebar.bots;
    let others = || ws.live.agent_meta.remote.iter();
    let named = client.bots.iter().chain(others());
    let adopted = adopt_sections(
        &mut bots.sections,
        named.filter_map(|(_, m)| m.section.as_ref()),
    );
    bots.facts = client
        .bots
        .iter()
        .chain(others())
        .map(|(profile, meta)| {
            let facts = AgentFacts {
                pinned: meta.pinned,
                section: meta.section.as_ref().map(|s| s.id.clone()),
                screen_auto_open: meta.screen_auto_open,
                has_recent_chat: meta.recent_chat.is_some(),
                groups: meta.groups.clone(),
            };
            (profile.clone(), facts)
        })
        .collect();
    if adopted {
        save_prefs(ws);
    }
    cx.notify();
}

/// Catches up with the client. Costs a few comparisons when nothing happened, and no request.
pub(crate) fn tick(ws: &mut WingsWorkspace, window: &mut Window, cx: &mut C<'_>) {
    tick_at(ws, Instant::now(), window, cx);
}

fn tick_at(ws: &mut WingsWorkspace, now: Instant, window: &mut Window, cx: &mut C<'_>) {
    if ws.live.agent_meta.connection != ws.live.connection_generation {
        ws.live.agent_meta.reset(ws.live.connection_generation);
        if cx.has_global::<Pcg>() {
            cx.update_global::<Pcg, _>(|g, _| g.0.release_bot_metas());
        }
    }
    let Some(revision) = cx.try_global::<Pcg>().map(|g| g.0.bots.revision()) else {
        return;
    };
    if ws.live.agent_meta.shown != Some(revision) {
        project(ws, cx);
    }
    note_activity(ws, cx);
    open_screens(ws, now, window, cx);
    remote::tick(ws, now, cx);
}

/// The name shown for the card keyed by `profile`.
pub(crate) fn label_of(ws: &WingsWorkspace, profile: &str) -> String {
    if let Some((machine, own)) = decode_fleet_agent_target(profile) {
        let mut groups = ws.workspace.sidebar.fleet_groups.iter();
        let rows = groups
            .find(|g| g.connection_id == machine)
            .map(|g| &g.agents);
        let row = rows.and_then(|rows| rows.iter().find(|a| a.target_profile == own));
        let name = row.map(|a| a.display_name.trim()).filter(|n| !n.is_empty());
        return name.unwrap_or(own).to_owned();
    }
    let agents = &ws.workspace.sidebar.agents;
    let card = agents.iter().find(|a| a.profile == profile);
    card.map(|a| a.display_name.trim())
        .filter(|name| !name.is_empty())
        .unwrap_or(profile)
        .to_owned()
}

/// Says so when an agent finished something the user has not seen, if they asked for that.
fn note_activity(ws: &mut WingsWorkspace, cx: &mut C<'_>) {
    let state = &ws.live.agent_meta;
    let Some(client) = cx.try_global::<Pcg>().map(|g| &g.0) else {
        return;
    };
    let last = state.unread_revision;
    let Some((revision, unread)) = client.with_unread_owner(|store| {
        (last != Some(store.revision)).then(|| {
            let ids = store
                .markers
                .iter()
                .flat_map(|(profile, ids)| ids.iter().map(move |id| (profile.clone(), id.clone())));
            (store.revision, ids.collect::<HashSet<_>>())
        })
    }) else {
        return;
    };
    // What was already unread when the window opened is not news.
    let mut fresh: Vec<String> = match last {
        Some(_) => unread
            .difference(&state.unread)
            .map(|(p, _)| p.clone())
            .collect(),
        None => Vec::new(),
    };
    fresh.sort();
    fresh.dedup();
    let state = &mut ws.live.agent_meta;
    (state.unread_revision, state.unread) = (Some(revision), unread);
    if !ws.workspace.sidebar.bots.activity_notes || ws.live.multi_window_pinned {
        return;
    }
    for profile in fresh {
        if ws.workspace.sidebar.is_agent_visible(&profile) {
            let title = copy::new_activity(&label_of(ws, &profile));
            ws.toast(
                &title,
                Some(copy::ACTIVITY_BODY.to_owned()),
                Tone::Neutral,
                cx,
            );
        }
    }
}

/// Opens the Screen of an agent that has just started using it, if the user asked for that
/// (`screen-autoraise.ts`). It never takes the side panel from a page the user has open there.
fn open_screens(ws: &mut WingsWorkspace, now: Instant, window: &mut Window, cx: &mut C<'_>) {
    // The main window answers for every agent; a second window must not use up the signal.
    if ws.live.multi_window_pinned {
        return;
    }
    let pane = &ws.browser_pane;
    let showing = (pane.mode == RightPaneMode::BotScreen)
        .then(|| pane.bot_screen.target.as_ref().map(|t| t.profile.clone()))
        .flatten();
    let state = &mut ws.live.agent_meta;
    if state.open_screen != showing {
        // Closing it says "not now" for a while.
        if let Some(closed) = std::mem::replace(&mut state.open_screen, showing.clone()) {
            state.screens.insert(closed, now);
        }
    }
    let starts = cx.update_global::<Pcg, _>(|g, _| g.0.take_screen_starts());
    for profile in starts {
        let facts = ws.workspace.sidebar.bots.facts.get(&profile);
        let wanted = facts.is_some_and(|f| f.screen_auto_open)
            && showing.as_ref() != Some(&profile)
            && ws.browser_pane.mode != RightPaneMode::Browser
            && ws.shell.active_nav.is_native();
        let last = ws.live.agent_meta.screens.get(&profile);
        let quiet = last.is_none_or(|at| now.saturating_duration_since(*at) >= SCREEN_COOLDOWN);
        if wanted && quiet {
            ws.live.agent_meta.screens.insert(profile.clone(), now);
            agent_menu_glue::open_screen(ws, &profile, window, cx);
        }
    }
}

/// Runs a Bot Mode menu entry for `profile`, a card key: a name here, or one on another machine.
pub(crate) fn handle(
    ws: &mut WingsWorkspace,
    profile: &str,
    kind: ProfileMenuKind,
    window: &mut Window,
    cx: &mut C<'_>,
) {
    use ProfileMenuKind as K;
    ws.dismiss_sidebar_menus();
    let label = label_of(ws, profile);
    let mut patch = BotMetaPatch::default();
    match kind {
        K::OpenChatTab => return open_chat_tab(ws, profile, &label, window, cx),
        K::OpenRecentChat => return open_recent(ws, profile, window, cx),
        K::OpenChat(chat) => return open_chat(ws, profile, Some(chat), window, cx),
        K::ManageGroups => return manage_groups::open(ws, profile, window, cx),
        K::SetActivityNotes(on) => {
            ws.workspace.sidebar.bots.activity_notes = on;
            save_prefs(ws);
            return cx.notify();
        }
        K::FoldSection(key) => {
            let folded = &mut ws.workspace.sidebar.bots.folded;
            if !folded.remove(&key) {
                folded.insert(key);
            }
            save_prefs(ws);
            return cx.notify();
        }
        K::SetPinned(on) => {
            patch.pinned = Some(on);
            let said = if on {
                copy::pinned(&label)
            } else {
                copy::unpinned(&label)
            };
            ws.toast(&said, None, Tone::Neutral, cx);
        }
        K::SetScreenAutoOpen(on) => {
            patch.screen_auto_open = Some(on);
            ws.toast(&copy::screen_auto_open(&label, on), None, Tone::Neutral, cx);
        }
        K::FileInSection(id) => {
            let sections = &ws.workspace.sidebar.bots.sections;
            let found = id.map(|id| sections.iter().find(|s| s.id == id).cloned());
            patch.section = match found {
                None => Some(None),
                Some(Some(AgentSection { id, name })) => Some(Some(SectionRef { id, name })),
                Some(None) => return,
            };
        }
        K::NewSection(name) => {
            let id = new_section_id();
            let section = AgentSection {
                id: id.clone(),
                name: name.clone(),
            };
            ws.workspace.sidebar.bots.sections.push(section);
            save_prefs(ws);
            patch.section = Some(Some(SectionRef { id, name }));
        }
        _ => return,
    }
    save(ws, profile, patch, cx);
}

/// Shows and saves `patch` on the agent keyed by `key`, on the machine it lives on.
fn save(ws: &mut WingsWorkspace, key: &str, patch: BotMetaPatch, cx: &mut C<'_>) {
    if decode_fleet_agent_target(key).is_some() {
        remote::save(ws, key, patch, cx);
    } else {
        save_here(ws, key, patch, cx);
    }
}

/// `sec-<time>-<noise>`, the shape Desktop makes.
fn new_section_id() -> String {
    use std::hash::{BuildHasher, RandomState};
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    let ms = since.unwrap_or_default().as_millis();
    let noise = RandomState::new().hash_one(ms) & 0xf_ffff;
    format!("sec-{ms:x}-{noise:05x}")
}

fn save_here(ws: &mut WingsWorkspace, profile: &str, patch: BotMetaPatch, cx: &mut C<'_>) {
    let client = cx.try_global::<Pcg>().map(|g| &g.0);
    let Some(current) = client.and_then(|c| c.bots.get(profile)).cloned() else {
        return;
    };
    let state = &mut ws.live.agent_meta;
    let idle = !state.confirmed.contains_key(profile);
    if idle {
        state.confirmed.insert(profile.to_owned(), current.clone());
    }
    let mut shown = current;
    patch.apply(&mut shown);
    let queued = state.queued.entry(profile.to_owned()).or_default();
    queued.merge(patch);
    show(ws, profile, shown, cx);
    if !idle {
        return;
    }
    let (generation, profile) = (ws.live.connection_generation, profile.to_owned());
    cx.spawn(async move |weak, cx| {
        while let Ok(Some(patch)) = weak.update(cx, |ws, cx| next(ws, generation, &profile, cx)) {
            let wrote = write(&weak, generation, &profile, &patch, cx).await;
            let _ = weak.update(cx, |ws, cx| {
                finish(ws, generation, &profile, &patch, wrote, cx);
            });
        }
    })
    .detach();
}

fn show(ws: &mut WingsWorkspace, profile: &str, meta: BotMeta, cx: &mut C<'_>) {
    cx.update_global::<Pcg, _>(|g, _| g.0.hold_bot_meta(profile, meta));
    project(ws, cx);
}

/// The next change to write, or `None` once the agent is settled or its connection is gone.
fn next(
    ws: &mut WingsWorkspace,
    generation: u64,
    profile: &str,
    cx: &mut C<'_>,
) -> Option<BotMetaPatch> {
    if ws.live.connection_generation != generation {
        return None;
    }
    let patch = ws.live.agent_meta.queued.remove(profile);
    if patch.is_none() {
        ws.live.agent_meta.confirmed.remove(profile);
        cx.update_global::<Pcg, _>(|g, _| g.0.settle_bot_meta(profile));
    }
    patch
}

struct Wrote {
    /// The gateway's own copy, as read just before the write.
    read: Option<BotMeta>,
    result: Result<(), String>,
}

async fn call(
    weak: &WeakEntity<WingsWorkspace>,
    generation: u64,
    method: &'static str,
    params: Value,
    cx: &mut AsyncApp,
) -> Result<Value, String> {
    let gone = || s::NOTIFICATIONS_ERRORS_GATEWAY_NOT_CONNECTED.to_owned();
    let reply = weak
        .update(cx, |ws, cx| {
            (!ws.is_stale_conn(generation))
                .then(|| cx.update_global::<Pcg, _>(|g, _| g.0.agent_rpc(None, method, params)))
        })
        .ok()
        .flatten()
        .ok_or_else(gone)?;
    reply.recv().await.map_err(|_| gone())?
}

fn is_old_gateway(error: &str) -> bool {
    let error = error.to_lowercase();
    ["-32601", "method not found", "unknown method"]
        .iter()
        .any(|sign| error.contains(sign))
}

async fn write(
    weak: &WeakEntity<WingsWorkspace>,
    generation: u64,
    profile: &str,
    patch: &BotMetaPatch,
    cx: &mut AsyncApp,
) -> Wrote {
    let mut read = None;
    for _ in 0..ATTEMPTS {
        let params = json!({"include_sessions": false});
        let list = match call(weak, generation, LIST, params, cx).await {
            Ok(list) => list,
            Err(error) => {
                let result = Err(error);
                return Wrote { read, result };
            }
        };
        let Some(params) = configure_params(&list, profile, patch) else {
            break;
        };
        let rows = list["profiles"].as_array().into_iter().flatten();
        read = rows
            .filter(|row| row["name"] == profile)
            .map(parse_bot_meta)
            .next();
        let result = match call(weak, generation, CONFIGURE, params, cx).await {
            Ok(reply) => match SaveReply::read(&reply) {
                SaveReply::Conflict => continue,
                SaveReply::Refused => break,
                // An old gateway cannot keep it: this computer does, as Desktop's own copy would.
                SaveReply::Saved | SaveReply::Unsupported => Ok(()),
            },
            Err(error) if is_old_gateway(&error) => Ok(()),
            Err(error) => Err(error),
        };
        return Wrote { read, result };
    }
    let result = Err(s::ERRORS_GENERIC_FAILURE.to_owned());
    Wrote { read, result }
}

fn finish(
    ws: &mut WingsWorkspace,
    generation: u64,
    profile: &str,
    patch: &BotMetaPatch,
    wrote: Wrote,
    cx: &mut C<'_>,
) {
    if ws.live.connection_generation != generation {
        return;
    }
    let state = &mut ws.live.agent_meta;
    let Some(confirmed) = state.confirmed.get_mut(profile) else {
        return;
    };
    if let Some(read) = wrote.read {
        *confirmed = BotMeta {
            recent_chat: confirmed.recent_chat.take(),
            ..read
        };
    }
    if wrote.result.is_ok() {
        patch.apply(confirmed);
    }
    let mut shown = confirmed.clone();
    if let Some(queued) = state.queued.get(profile) {
        queued.apply(&mut shown);
    }
    show(ws, profile, shown, cx);
    if let Err(error) = wrote.result {
        let why = ws.sanitize_toast_err(&error, cx);
        ws.toast(s::BOTS_BOT_METADATA_LOAD_FAILED, why, Tone::Warning, cx);
    }
}

fn to_chats(ws: &mut WingsWorkspace, window: &mut Window, cx: &mut C<'_>) {
    if !ws.shell.active_nav.is_native() {
        ws.navigate_to(NavDestination::Chats, Instant::now(), window, cx);
    }
}

fn open_chat_tab(
    ws: &mut WingsWorkspace,
    profile: &str,
    _label: &str,
    window: &mut Window,
    cx: &mut C<'_>,
) {
    to_chats(ws, window, cx);
    crate::teammate_waits_glue::agent_open::open(ws, profile.to_owned(), false, window, cx);
}

fn open_recent(ws: &mut WingsWorkspace, profile: &str, window: &mut Window, cx: &mut C<'_>) {
    if decode_fleet_agent_target(profile).is_some() {
        let Some(session) = ws.live.agent_meta.remote.recent_chat(profile) else {
            return ws.toast(copy::OPEN_RECENT_FAILED, None, Tone::Warning, cx);
        };
        let open = FleetAction::OpenChat {
            agent: profile.to_owned(),
            session,
        };
        return fleet_machines::dispatch(ws, open, window, cx);
    }
    let client = cx.try_global::<Pcg>().map(|g| &g.0);
    let chat = client.and_then(|c| c.bots.get(profile)?.recent_chat.clone());
    open_chat(ws, profile, chat, window, cx);
}

/// Opens `chat` of an agent on the connected machine, in its tab if it has one.
fn open_chat(
    ws: &mut WingsWorkspace,
    profile: &str,
    chat: Option<String>,
    window: &mut Window,
    cx: &mut C<'_>,
) {
    let Some(chat) = chat.filter(|_| ws.is_live_online(cx)) else {
        return ws.toast(copy::OPEN_RECENT_FAILED, None, Tone::Warning, cx);
    };
    to_chats(ws, window, cx);
    ws.cancel_voice();
    crate::workspace_mutations::group_chat_glue::close_active_room(ws, cx);
    ws.flush_live_draft_now(cx);
    let opened = cx.update_global::<Pcg, _>(|g, _| g.0.open_session_in_new_tab(profile, &chat));
    if !opened {
        return ws.toast(copy::OPEN_RECENT_FAILED, None, Tone::Warning, cx);
    }
    ws.begin_profile_switch_indicator(profile, window, cx);
    ws.sync_live_after(window, cx);
    ws.focus_composer(window, cx);
}

#[cfg(test)]
#[path = "agent_meta_glue_tests.rs"]
mod tests;
