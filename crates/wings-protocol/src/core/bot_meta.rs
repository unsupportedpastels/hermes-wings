//! What Bot Mode stores on an agent: its pin, its section and whether its Screen opens by itself.
//!
//! These live in `ui_meta["hermes-bots"]` of the agent's own profile, so every computer that
//! connects to the gateway shows the same thing (`plugins/hermes-bots/data.ts`).

use serde_json::Map;

use super::agents::MAX_AGENT_ROSTER;
use super::*;

/// The `ui_meta` key Bot Mode owns.
pub const BOT_META_KEY: &str = "hermes-bots";
/// Tools that put an agent at its screen (`screen-autoraise.ts`).
const SCREEN_TOOLS: [&str; 2] = ["computer_use", "browser_"];
const MAX_SCREEN_STARTS: usize = 64;

/// A section an agent is filed in. The name travels with it so other computers can show it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SectionRef {
    pub id: String,
    pub name: String,
}

/// One agent's Bot Mode settings, plus the newest chat its list would show.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BotMeta {
    pub pinned: bool,
    pub screen_auto_open: bool,
    pub section: Option<SectionRef>,
    /// The group chats it is in, in the order it joined them.
    pub groups: Vec<String>,
    pub recent_chat: Option<String>,
}

/// A change to some of those settings.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BotMetaPatch {
    pub pinned: Option<bool>,
    pub screen_auto_open: Option<bool>,
    pub section: Option<Option<SectionRef>>,
    /// Groups to join (`true`) or leave, in order.
    pub groups: Vec<(String, bool)>,
}

impl BotMetaPatch {
    /// Adds a later change; where both set a field the later one counts.
    pub fn merge(&mut self, later: Self) {
        self.pinned = later.pinned.or(self.pinned);
        self.screen_auto_open = later.screen_auto_open.or(self.screen_auto_open);
        if later.section.is_some() {
            self.section = later.section;
        }
        self.groups.extend(later.groups);
    }

    pub fn apply(&self, meta: &mut BotMeta) {
        if let Some(pinned) = self.pinned {
            meta.pinned = pinned;
        }
        if let Some(on) = self.screen_auto_open {
            meta.screen_auto_open = on;
        }
        if let Some(section) = &self.section {
            meta.section.clone_from(section);
        }
        self.apply_groups(&mut meta.groups);
    }

    fn apply_groups(&self, groups: &mut Vec<String>) {
        for (group, joins) in &self.groups {
            let member = groups.contains(group);
            if *joins && !member {
                groups.push(group.clone());
            } else if !*joins {
                groups.retain(|g| g != group);
            }
        }
    }

    fn write(&self, stored: &mut Map<String, Value>) {
        if let Some(pinned) = self.pinned {
            stored.insert("pinned".into(), pinned.into());
        }
        if let Some(on) = self.screen_auto_open {
            stored.insert("screenAutoOpen".into(), on.into());
        }
        if let Some(section) = &self.section {
            let (id, name) = section.as_ref().map(|s| (&s.id, &s.name)).unzip();
            stored.insert("sectionId".into(), json!(id));
            stored.insert("sectionName".into(), json!(name));
        }
        if !self.groups.is_empty() {
            let mut groups = parse_groups(
                stored.get("groups").unwrap_or(&Value::Null),
                stored.get("group"),
            );
            self.apply_groups(&mut groups);
            // Older apps read the first one only.
            stored.insert("group".into(), json!(groups.first()));
            stored.insert("groups".into(), json!(groups));
        }
    }
}

fn text(v: &Value) -> Option<String> {
    let text = v.as_str().map(str::trim).filter(|s| !s.is_empty())?;
    Some(text.to_owned())
}

/// The list counts once it exists; before it there was a single name (`botGroups`).
fn parse_groups(groups: &Value, single: Option<&Value>) -> Vec<String> {
    let listed = groups.as_array().map(|g| g.iter().collect::<Vec<_>>());
    let mut out = Vec::new();
    for name in listed.unwrap_or_else(|| single.into_iter().collect()) {
        if let Some(name) = text(name).filter(|n| !out.contains(n)) {
            out.push(name);
        }
    }
    out
}

/// Reads one `profiles.list` row.
pub fn parse_bot_meta(row: &Value) -> BotMeta {
    let bot = &row["ui_meta"][BOT_META_KEY];
    BotMeta {
        pinned: bot["pinned"] == true,
        screen_auto_open: bot["screenAutoOpen"] == true,
        section: text(&bot["sectionId"]).map(|id| SectionRef {
            id,
            name: text(&bot["sectionName"]).unwrap_or_default(),
        }),
        groups: parse_groups(&bot["groups"], bot.get("group")),
        recent_chat: text(&row["last_session"]["id"]),
    }
}

fn row_of<'a>(list: &'a Value, profile: &str) -> Option<&'a Value> {
    let rows = list["profiles"].as_array()?;
    rows.iter().find(|row| row["name"] == profile)
}

/// Builds the `profiles.configure` call that puts `patch` on what the gateway holds now. The
/// gateway replaces the whole entry, so everything else in it has to be sent back.
pub fn configure_params(list: &Value, profile: &str, patch: &BotMetaPatch) -> Option<Value> {
    let row = row_of(list, profile)?;
    let mut stored = row["ui_meta"][BOT_META_KEY]
        .as_object()
        .cloned()
        .unwrap_or_default();
    stored.remove("chat");
    patch.write(&mut stored);
    let mut params = json!({"name": profile, "ui_meta": {BOT_META_KEY: stored}});
    if let Some(revisions) = row["ui_meta_revisions"].as_object() {
        let revision = revisions.get(BOT_META_KEY).and_then(Value::as_u64);
        params["ui_meta_expected_revisions"] = json!({BOT_META_KEY: revision.unwrap_or(0)});
    }
    Some(params)
}

/// Every agent of a `profiles.list` reply.
pub fn parse_bot_metas(list: &Value) -> HashMap<String, BotMeta> {
    let rows = list["profiles"].as_array().into_iter().flatten();
    rows.take(MAX_AGENT_ROSTER)
        .filter(|row| !field(row, "name").is_empty())
        .map(|row| (field(row, "name").to_owned(), parse_bot_meta(row)))
        .collect()
}

/// What the gateway made of a `profiles.configure` call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SaveReply {
    Saved,
    /// Another writer got there first; read again and retry.
    Conflict,
    Refused,
    /// A gateway from before `ui_meta`; the change stays on this computer.
    Unsupported,
}

impl SaveReply {
    pub fn read(reply: &Value) -> Self {
        let applied = &reply["applied"];
        if !applied.is_object() {
            Self::Unsupported
        } else if !applied["ui_meta_conflicts"].is_null() {
            Self::Conflict
        } else if applied["ui_meta"] == true {
            Self::Saved
        } else {
            Self::Refused
        }
    }
}

/// Every agent's settings on the connected gateway.
#[derive(Clone, Debug, Default)]
pub struct BotMetas {
    rows: HashMap<String, BotMeta>,
    /// Lists asked for up to this request may predate a change made here.
    fences: HashMap<String, u64>,
    screen_starts: Vec<String>,
    revision: u64,
}

impl BotMetas {
    pub fn get(&self, profile: &str) -> Option<&BotMeta> {
        self.rows.get(profile)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&String, &BotMeta)> {
        self.rows.iter()
    }

    /// Changes whenever any agent's settings do.
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    fn set(&mut self, profile: &str, meta: BotMeta) {
        if self.rows.get(profile) != Some(&meta) {
            self.rows.insert(profile.to_owned(), meta);
            self.revision += 1;
        }
    }
}

impl Client {
    /// Takes in a `profiles.list` reply to request `request`.
    pub(super) fn adopt_bot_metas(&mut self, list: &Value, request: u64) {
        let rows = list["profiles"].as_array().into_iter().flatten();
        let mut listed = std::collections::HashSet::new();
        for row in rows.take(MAX_AGENT_ROSTER) {
            let name = field(row, "name");
            if name.is_empty() {
                continue;
            }
            listed.insert(name);
            let mut meta = parse_bot_meta(row);
            let fenced = self.bots.fences.get(name).is_some_and(|f| request <= *f);
            if fenced && let Some(ours) = self.bots.rows.get(name) {
                meta = BotMeta {
                    recent_chat: meta.recent_chat,
                    ..ours.clone()
                };
            }
            self.bots.set(name, meta);
        }
        let before = self.bots.rows.len();
        self.bots
            .rows
            .retain(|name, _| listed.contains(name.as_str()));
        self.bots.revision += u64::from(self.bots.rows.len() != before);
    }

    /// Shows `meta` for `profile` now and holds off lists until [`Self::settle_bot_meta`].
    pub fn hold_bot_meta(&mut self, profile: &str, meta: BotMeta) {
        self.bots.fences.insert(profile.to_owned(), u64::MAX);
        self.bots.set(profile, meta);
    }

    /// Ends a hold: lists asked for from now on count again.
    pub fn settle_bot_meta(&mut self, profile: &str) {
        let now = self.next_id;
        self.bots.fences.insert(profile.to_owned(), now);
    }

    /// Ends every hold, for a new connection whose first list settles what was saved.
    pub fn release_bot_metas(&mut self) {
        self.bots.fences.clear();
    }

    /// Notes an agent that has just reached for its screen.
    pub(super) fn note_screen_start(&mut self, event: &Event) {
        let Event::Notification { method, params } = event else {
            return;
        };
        if method != "event" || field(params, "type") != "tool.start" {
            return;
        }
        let name = field(&params["payload"], "name");
        if !SCREEN_TOOLS.iter().any(|tool| name.starts_with(tool)) {
            return;
        }
        let profile = match field(params, "profile") {
            "" => self.profile(),
            named => named,
        };
        let profile = profile.to_owned();
        let starts = &mut self.bots.screen_starts;
        if starts.len() < MAX_SCREEN_STARTS && !starts.contains(&profile) {
            starts.push(profile);
        }
    }

    /// Agents that reached for their screen since the last call.
    pub fn take_screen_starts(&mut self) -> Vec<String> {
        std::mem::take(&mut self.bots.screen_starts)
    }
}

#[cfg(test)]
#[path = "bot_meta_tests.rs"]
mod tests;
