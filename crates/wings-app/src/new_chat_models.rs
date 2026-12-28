//! Remembers the model picked for new chats, per machine and agent, in `wings-prefs.json`.
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use gpui::{BorrowAppContext, Context, Global};
use serde_json::{Map, Value, json};
use wings_protocol::api::Connection;
use wings_protocol::core::new_chat_model::{ModelChoice, NewChatModelChange};
use wings_protocol::core::{Client, Model, Phase};

use crate::globals::ProtocolClientGlobal;
use crate::prefs::{self, SAVE_DEBOUNCE, enqueue_update, read_prefs_object};
use crate::workspace::WingsWorkspace;

const KEY: &str = "new_chat_models";
/// Most agents remembered, and the longest name kept.
const MAX_AGENTS: usize = 256;
const MAX_NAME_BYTES: usize = 512;

/// `(machine, agent)`.
type Owner = (String, String);
type Picks = BTreeMap<Owner, Model>;

/// The saved picks, shared by all windows.
struct SavedPicks {
    /// `None` keeps them in memory only.
    path: Option<PathBuf>,
    picks: Picks,
}
impl Global for SavedPicks {}

impl SavedPicks {
    fn open(path: Option<PathBuf>) -> Self {
        let saved = path.as_deref().and_then(read_prefs_object);
        let picks = saved.map(|obj| parse(&obj)).unwrap_or_default();
        Self { path, picks }
    }
}

impl Default for SavedPicks {
    fn default() -> Self {
        let keep = !cfg!(test) && !wings_protocol::credentials::os_keychain_denied();
        Self::open(keep.then(prefs::default_path).flatten())
    }
}

fn parse(obj: &Map<String, Value>) -> Picks {
    let text = |v: &Value| {
        v.as_str()
            .filter(|s| s.len() <= MAX_NAME_BYTES)
            .map(str::to_owned)
    };
    let machines = obj.get(KEY).and_then(Value::as_object);
    machines
        .into_iter()
        .flatten()
        .flat_map(|(machine, agents)| {
            let agents = agents.as_object().into_iter().flatten();
            agents.map(move |(agent, pick)| (machine, agent, pick))
        })
        .filter_map(|(machine, agent, pick)| {
            let model = text(&pick["model"]).filter(|m| !m.trim().is_empty())?;
            let provider = text(&pick["provider"]).unwrap_or_default();
            Some(((machine.clone(), agent.clone()), Model { provider, model }))
        })
        .take(MAX_AGENTS)
        .collect()
}

fn write(obj: &mut Map<String, Value>, picks: &Picks) {
    let mut machines = Map::new();
    for ((machine, agent), pick) in picks {
        machines.entry(machine.clone()).or_insert_with(|| json!({}))[agent.as_str()] =
            json!({"provider": pick.provider, "model": pick.model});
    }
    if machines.is_empty() {
        obj.remove(KEY);
    } else {
        obj.insert(KEY.to_owned(), Value::Object(machines));
    }
}

/// Copies the picks from `prev` into `out` when the prefs file is rebuilt.
pub(crate) fn preserve(prev: &Map<String, Value>, out: &mut Map<String, Value>) {
    write(out, &parse(prev));
}

fn apply(picks: &mut Picks, owner: &Owner, change: &ModelChoice) {
    match change {
        ModelChoice::Picked(model) => {
            let fits = model.model.len().max(model.provider.len()) <= MAX_NAME_BYTES;
            if fits && (picks.contains_key(owner) || picks.len() < MAX_AGENTS) {
                picks.insert(owner.clone(), model.clone());
            }
        }
        ModelChoice::Refused(model) if picks.get(owner) != Some(model) => {}
        ModelChoice::Refused(_) | ModelChoice::Default => {
            picks.remove(owner);
        }
    }
}

/// Applies `changes` to the file on the single writer, so another writer's picks survive.
fn save(path: &Path, changes: &[(Owner, ModelChoice)]) {
    for (owner, change) in changes {
        let key = format!("new_chat_model\0{}\0{}", owner.0, owner.1);
        let (owner, change) = (owner.clone(), change.clone());
        let _ = enqueue_update(path, key, SAVE_DEBOUNCE, move |obj| {
            let mut picks = parse(obj);
            apply(&mut picks, &owner, &change);
            write(obj, &picks);
        });
    }
}

fn owner(ws: &WingsWorkspace, url: &str, profile: &str) -> Owner {
    let conn = Connection {
        url: url.to_owned(),
        profile: profile.to_owned(),
        ..Default::default()
    };
    let machine = crate::ssh_machine::connection_id(ws.secondary.upstream(), &conn);
    (machine, profile.trim().to_owned())
}

/// Whether `pick` can be used now: in the agent's list, or a name the user added.
fn usable(ws: &WingsWorkspace, client: &Client, pick: &Model) -> bool {
    client.offers_model(pick)
        || ws
            .live
            .project_cache
            .picker
            .prefs
            .custom_models
            .iter()
            .any(|c| c.provider.eq_ignore_ascii_case(&pick.provider) && c.model == pick.model)
}

/// Saves new picks and gives the active agent its own. A pick the agent does not offer stays
/// saved but unused, so new chats follow the default until it is offered again.
pub(crate) fn sync(ws: &mut WingsWorkspace, cx: &mut Context<WingsWorkspace>) {
    if !ws.is_live_mode() || !cx.has_global::<ProtocolClientGlobal>() {
        return;
    }
    // Touching the client wakes everything that watches it, so only do it for a change.
    if cx
        .global::<ProtocolClientGlobal>()
        .0
        .has_new_chat_model_changes()
    {
        let changes: Vec<(Owner, ModelChoice)> = cx
            .update_global::<ProtocolClientGlobal, _>(|g, _| g.0.take_new_chat_model_changes())
            .into_iter()
            .map(|c: NewChatModelChange| (owner(ws, &c.url, &c.profile), c.change))
            .collect();
        cx.update_default_global::<SavedPicks, _>(|saved, _| {
            if let Some(path) = saved.path.as_deref() {
                save(path, &changes);
            }
            for (owner, change) in &changes {
                apply(&mut saved.picks, owner, change);
            }
        });
    }
    let client = &cx.global::<ProtocolClientGlobal>().0;
    let url = client
        .gateway_url()
        .filter(|_| client.phase == Phase::Online);
    let Some(active) = url.map(|url| owner(ws, url, client.profile())) else {
        return;
    };
    if !cx.has_global::<SavedPicks>() {
        cx.set_global(SavedPicks::default());
    }
    let client = &cx.global::<ProtocolClientGlobal>().0;
    let pick = cx.global::<SavedPicks>().picks.get(&active);
    let pick = pick.filter(|p| usable(ws, client, p)).cloned();
    if client.active_new_chat_model() != pick.as_ref() {
        cx.update_global::<ProtocolClientGlobal, _>(|g, _| g.0.set_new_chat_model(pick));
    }
}

#[cfg(test)]
#[path = "new_chat_models_tests.rs"]
mod tests;
