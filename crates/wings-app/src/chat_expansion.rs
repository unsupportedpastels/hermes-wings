//! Keep the open depth independently of the (possibly partial) rows in the sidebar.
//! One store per app, one projected machine per window. Only user actions and roster edits save.

use std::collections::HashMap;
use std::path::PathBuf;

use gpui::{App, BorrowAppContext, Global, Window};
use serde_json::{Value, json};
use wings_protocol::core::unsent::Owner;
use wings_protocol::core::{Client, Phase};
use wings_protocol::credentials::account_key;
use wings_protocol::http_proxy::connection_identity_digest;
use wings_sidebar::agents::agent_order::{MAX_AGENT_ORDER_ENTRIES, MAX_AGENT_ORDER_MACHINES};
use wings_sidebar::chat_list::{ChatListAction, LoadOlder};
use wings_sidebar::model::{AGENT_CHAT_CAP, SidebarAction};

use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_client::sync::older;
use crate::prefs;
use crate::workspace::WingsWorkspace;

// Only the restore window is capped. A user can still page past it by hand.
const MAX_WINDOW: usize = 500;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Depth {
    extra: usize,
    window: usize,
}

fn valid(profile: &str) -> bool {
    !profile.trim().is_empty() && profile.len() <= 256 && !profile.contains(char::is_control)
}

impl Depth {
    fn parse(value: &Value) -> Option<Self> {
        let count = |key: &str| {
            usize::try_from(value[key].as_u64()?)
                .ok()
                .filter(|n| *n > 0)
        };
        let extra = count("extra")?;
        let window = count("window")?.min(MAX_WINDOW);
        // A stored list holds at most 20,000 chats, plus the step requested at its end.
        (extra <= 20_000 + wings_sidebar::chat_list::SHOW_MORE_STEP)
            .then_some(Self { extra, window })
    }
}

// Use a sibling to the whole-file UI preferences: other UI saves rebuild that file from
// known keys. Share the normal guarded reader, coalescing writer, file limits and quit flush.
pub(super) struct Store {
    path: Option<PathBuf>,
    saved: HashMap<String, HashMap<String, Depth>>,
    revision: u64,
    // Explicit sign-ins invalidate every window, even at the same gateway. Never saved.
    dial: u64,
}
impl Global for Store {}
impl Default for Store {
    fn default() -> Self {
        Self::open(prefs::default_path().map(|p| p.with_file_name("wings-chat-expansion.json")))
    }
}
impl Store {
    pub(super) fn open(path: Option<PathBuf>) -> Self {
        let raw = path
            .as_deref()
            .and_then(prefs::read_prefs_object)
            .unwrap_or_default();
        let mut saved = HashMap::new();
        for (key, value) in raw {
            if key.len() != 32 || !key.bytes().all(|b| b.is_ascii_hexdigit()) {
                continue;
            }
            let Some(entries) = value.as_object() else {
                continue;
            };
            let depths: HashMap<_, _> = entries
                .iter()
                .filter(|(p, _)| valid(p))
                .filter_map(|(p, v)| Some((p.clone(), Depth::parse(v)?)))
                .take(MAX_AGENT_ORDER_ENTRIES)
                .collect();
            if !depths.is_empty() {
                saved.insert(key, depths);
                if saved.len() == MAX_AGENT_ORDER_MACHINES {
                    break;
                }
            }
        }
        Self {
            path,
            saved,
            revision: 0,
            dial: 0,
        }
    }

    fn get(&self, key: &str, profile: &str) -> Option<Depth> {
        self.saved.get(key)?.get(profile).copied()
    }

    fn set(&mut self, key: &str, profile: &str, depth: Option<Depth>) {
        if !valid(profile) || self.get(key, profile) == depth {
            return;
        }
        if !self.saved.contains_key(key) && self.saved.len() >= MAX_AGENT_ORDER_MACHINES {
            return;
        }
        let profiles = self.saved.entry(key.to_owned()).or_default();
        if let Some(d) = depth {
            if profiles.len() >= MAX_AGENT_ORDER_ENTRIES && !profiles.contains_key(profile) {
                return;
            }
            profiles.insert(profile.to_owned(), d);
        } else {
            profiles.remove(profile);
            if profiles.is_empty() {
                self.saved.remove(key);
            }
        }
        self.revision += 1;
        let Some(path) = &self.path else { return };
        let (machine, profile) = (key.to_owned(), profile.to_owned());
        // A later click replaces only this profile's pending change, not another window's.
        let _ = prefs::enqueue_update(
            path,
            format!("{key}\0{profile}"),
            prefs::SAVE_DEBOUNCE,
            move |obj| {
                let mut map = match obj.remove(&machine) {
                    Some(Value::Object(m)) => m,
                    _ => Default::default(),
                };
                if let Some(d) = depth {
                    map.insert(profile.clone(), json!({"extra":d.extra,"window":d.window}));
                } else {
                    map.remove(&profile);
                }
                if !map.is_empty() {
                    obj.insert(machine.clone(), Value::Object(map));
                }
            },
        );
    }
}

/// Scope by the saved machine and gateway owner, not its display label or which chat has focus.
/// Use the stable signed-in identity when available, and a digest for token connections.
fn machine_key(machine: &str, client: &Client, cached: Option<[u8; 32]>) -> Option<String> {
    let who = client.owner()?;
    let fixed = who.gateway == "local" || who.gateway.starts_with("ssh:");
    let token = if fixed || !who.identity.is_empty() {
        None
    } else if cached.is_some() {
        cached
    } else {
        Some(connection_identity_digest(&client.home_rest_account()?))
    };
    Some(account_key(
        &json!([machine.trim(), who, token]).to_string(),
    ))
}

#[derive(Default)]
pub(super) struct Binding {
    machine: String,
    profile: String,
    generation: u64,
    dial: u64,
    epoch: u128,
    online: bool,
    roster: Roster,
    owner: Option<Owner>,
    key: Option<String>,
    revision: u64,
}

/// A new dial can replace the account without changing the machine or URL. A transport
/// retry, in contrast, still displays the same list under the same sidebar epoch.
pub(crate) fn on_dial(ws: &mut WingsWorkspace, cached: Option<[u8; 32]>, cx: &mut App) {
    if cx.has_global::<Store>() {
        cx.update_global::<Store, _>(|s, _| s.dial = s.dial.wrapping_add(1));
    }
    if cached.is_some() {
        sync_with(ws, cx, cached);
    }
}

/// The common paint path compares only the binding and an integer revision. No row walks,
/// preference I/O, account digests or page requests while the binding is stable.
pub(super) fn sync(ws: &mut WingsWorkspace, cx: &mut App) {
    sync_with(ws, cx, None);
}

fn sync_with(ws: &mut WingsWorkspace, cx: &mut App, cached: Option<[u8; 32]>) {
    if !ws.is_live_mode() || ws.options.state_preset.is_some() {
        return;
    }
    let Some(client) = cx.try_global::<Pcg>().map(|g| &g.0) else {
        return;
    };
    let binding = &mut ws.live.chat_searches.expansion;
    let list = &mut ws.workspace.sidebar.chat_list;
    if client.owner().is_none() && list.fold_epoch == 0 {
        return;
    }
    // The pump projects a pinned window on its own socket, then restores the front
    // socket before paint. Its epoch and phase say nothing about the parked list.
    // Keep checking shared depth edits and the machine/account on either path.
    let parked = ws.live.multi_window_pinned
        && binding.profile == ws.workspace.active_profile
        && binding.profile != client.profile();
    let store = cx.try_global::<Store>();
    let dial = store.map_or(0, |s| s.dial);
    let online = client.home_phase() == Phase::Online;
    let same = binding.dial == dial
        && binding.machine == ws.workspace.connection_id
        && binding.generation == ws.live.connection_generation
        && (parked || binding.epoch == client.sidebar_epoch.as_u128())
        && binding.owner.as_ref() == client.owner();
    let current = same && (parked || binding.online == online) && list.fold_epoch != 0;
    if current && store.is_some_and(|s| binding.revision == s.revision) {
        return;
    }
    if !current {
        // Only a network loss may retain the already bound depth. Online always
        // rebinds independently, and retires any press from the provisional frame.
        let keep = same
            && list.fold_epoch != 0
            && client.home_phase() == Phase::Lost
            && !client.sessions.is_empty();
        binding.dial = dial;
        binding.machine.clone_from(&ws.workspace.connection_id);
        client.profile().clone_into(&mut binding.profile);
        binding.generation = ws.live.connection_generation;
        binding.epoch = client.sidebar_epoch.as_u128();
        binding.online = online;
        binding.owner = client.owner().cloned();
        if !keep {
            binding.key = machine_key(&binding.machine, client, cached);
        }
        binding.roster = Roster::default();
    }
    let store = cx.default_global::<Store>();
    binding.revision = store.revision;
    list.fold_epoch = list.fold_epoch.wrapping_add(1);
    list.extra.clear();
    if let Some(profiles) = binding.key.as_ref().and_then(|key| store.saved.get(key)) {
        list.extra.extend(
            profiles
                .iter()
                .map(|(profile, d)| (profile.clone(), d.extra)),
        );
    }
}

/// A first page may have fewer than the usual number of rows. Remember that there was
/// more to reveal, but never start paging in the absence of a Load more click.
pub(crate) fn restore_window(ws: &WingsWorkspace, profile: &str, cx: &App) -> usize {
    let binding = &ws.live.chat_searches.expansion;
    let Some(key) = binding.key.as_deref() else {
        return 0;
    };
    let Some(depth) = cx
        .try_global::<Store>()
        .and_then(|store| store.get(key, profile))
    else {
        return 0;
    };
    if ws.workspace.sidebar.loaded_chats(profile) < AGENT_CHAT_CAP + depth.extra {
        depth.window
    } else {
        0
    }
}

pub(super) fn apply(
    ws: &mut WingsWorkspace,
    action: &ChatListAction,
    w: &Window,
    cx: &mut App,
) -> bool {
    use ChatListAction as Act;
    let profile = match action {
        Act::ShowMore(p) | Act::ShowLess(p) | Act::LoadOlder(p) => p,
        _ => return false,
    };
    sync(ws, cx);
    let live = ws.is_live_mode();
    let sb = &mut ws.workspace.sidebar;
    if !sb.fold_press_is_current(w, cx)
        || !sb.is_agent_visible(profile)
        || !sb.agents.iter().any(|a| a.profile == *profile)
    {
        return false;
    }
    let load = matches!(action, Act::LoadOlder(_));
    let client = cx.try_global::<Pcg>().map(|g| &g.0);
    if load
        && (sb.is_searching()
            || ws.workspace.active_profile != *profile
            || !matches!(
                sb.chat_list.older.get(profile),
                Some(LoadOlder::Ready | LoadOlder::Failed)
            )
            || client.is_none_or(|c| {
                c.phase != Phase::Online || super::norm_profile(c.profile()) != profile
            }))
    {
        return false;
    }
    let before = sb.chat_list.extra.get(profile).copied();
    let changed = sb.apply(SidebarAction::ChatList(action.clone()));
    let extra = sb.chat_list.extra.get(profile).copied();
    let binding = &mut ws.live.chat_searches.expansion;
    let Some(key) = binding.key.as_deref() else {
        return changed;
    };
    if sb.is_searching()
        || before == extra
        || ws.options.state_preset.is_some()
        || !binding.online
        || !live
    {
        return changed;
    }
    let depth = extra.map(|extra| {
        let previous = cx.global::<Store>().get(key, profile).map(|d| d.window);
        let window = if sb.filter.has_active_filter(true) {
            previous.unwrap_or(older::PAGE_ROWS)
        } else {
            let listed = client
                .filter(|c| super::norm_profile(c.profile()) == profile)
                .map_or(0, |c| c.listed_for_paging());
            let loaded = listed.max(sb.loaded_chats(profile));
            let target = if load {
                older::next_window(loaded)
            } else {
                loaded
            };
            target.max(previous.unwrap_or(0)).min(MAX_WINDOW)
        };
        Depth { extra, window }
    });
    cx.update_global::<Store, _>(|store, _| {
        store.set(key, profile, depth);
        binding.revision = store.revision;
    });
    changed
}

/// A live profiles.list includes parked profiles as metadata even when they can't supply
/// session rows. Compare complete replies in one primary connection, not rendered cards:
/// hiding a card, searching, or switching machines cannot delete its preferences.
#[derive(Default)]
struct Roster {
    revision: Option<u64>,
    names: std::collections::HashSet<String>,
}

pub(crate) fn on_projection(ws: &mut WingsWorkspace, cx: &mut App) {
    sync(ws, cx);
    if !ws.is_live_mode() || ws.options.state_preset.is_some() {
        return;
    }
    let binding = &mut ws.live.chat_searches.expansion;
    let Some(key) = binding.key.as_ref() else {
        return;
    };
    let client = &cx.global::<Pcg>().0;
    let revision = client.bots.revision();
    if !client.primary_agent()
        || client.list_unconfirmed()
        || !binding.online
        || revision == 0
        || binding.roster.revision == Some(revision)
    {
        return;
    }
    binding.roster.revision = Some(revision);
    // The protocol bounds the roster. Never infer removal from an empty, truncated,
    // or metadata-only listing. Remember all named agents, not only the visible ones.
    let names: std::collections::HashSet<_> = client.bots.iter().map(|(p, _)| p.clone()).collect();
    if client.roster_rows.is_empty() || names.len() >= 1024 {
        return;
    }
    let previous = std::mem::replace(&mut binding.roster.names, names);
    let Some(profiles) = cx.global::<Store>().saved.get(key) else {
        return;
    };
    let mut changes = Vec::new();
    for (old, &depth) in profiles {
        if binding.roster.names.contains(old) {
            continue;
        }
        let mut successors = client
            .roster_rows
            .iter()
            .filter(|a| a.previous_names.contains(old));
        let next = successors.next();
        if successors.next().is_some() {
            continue;
        }
        if next.is_some() || previous.contains(old) {
            changes.push((old.clone(), next.map(|r| r.name.clone()), depth));
        }
    }
    if changes.is_empty() {
        return;
    }
    cx.update_global::<Store, _>(|store, _| {
        for (old, next, depth) in changes {
            store.set(key, &old, None);
            if let Some(new) = next
                && store.get(key, &new).is_none()
            {
                store.set(key, &new, Some(depth));
            }
        }
    });
    sync(ws, cx);
}
