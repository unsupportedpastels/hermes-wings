//! How many subagents a chat has running, from whichever source heard of them last.
//!
//! An open chat hears each child start and end. `subagent.roster` answers for every chat of one
//! agent, open or not. The newer of the two speaks for a chat, so a child that ended after the
//! roster was asked is not counted, and an open chat that stopped hearing gives way
//! (`store/session-subagent-summary.ts`, `store/live-work-roster.ts`).

use std::collections::{HashMap, HashSet};
use std::time::Instant;

use super::{LiveWorkEntry, RosterTask};
use crate::core::unread_owner::normalize_profile;
use crate::core::{Client, SessionExtras, Tab};

/// When an open chat last heard about its subagents, and whether it knows all of them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::core) struct SubagentFeed {
    heard_at: Option<Instant>,
    /// `subagent.list` has answered on this connection.
    listed: bool,
}

impl SubagentFeed {
    pub(super) fn hear(&mut self, listed: bool) {
        self.heard_at = Some(Instant::now());
        self.listed |= listed;
    }

    /// The chat may miss children from now on.
    pub(super) const fn lose(&mut self) {
        self.listed = false;
    }
}

/// The running and queued subagents of one chat.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct ChatSubagents {
    pub count: usize,
    /// The open chat's own list is the newer source, not the roster.
    pub from_tab: bool,
}

fn live_in(entry: &LiveWorkEntry) -> usize {
    let tasks = entry.tasks.iter().filter(|t| t.status.is_live()).count();
    entry.subagents.max(tasks)
}

impl Client {
    /// The subagents of chat `id` of the agent `profile`, or of the agent on another machine that
    /// [`crate::remote_owner`] names so. The chat's work can be filed under any of its `lineage`.
    /// Never answers with the work of another agent's chat that has the same id.
    pub fn chat_subagents(
        &self,
        profile: &str,
        id: &str,
        root: &str,
        lineage: &[String],
    ) -> ChatSubagents {
        let ids = || {
            [id, root]
                .into_iter()
                .chain(lineage.iter().map(String::as_str))
        };
        let same = |t: &&Tab| normalize_profile(&t.profile) == normalize_profile(profile);
        let tabs = self.tabs.iter().filter(same);
        let tab = tabs
            .filter(|t| ids().any(|a| t.owns_session(a)))
            .max_by_key(|t| t.chat.subagent_controls.feed.heard_at);
        let asked = self.profile_rosters.get(profile).and_then(|r| r.asked_at);
        let roster = self.roster_for_aliases(profile, id, root, lineage);
        if let Some(chat) = tab.map(|t| &t.chat) {
            let feed = chat.subagent_controls.feed;
            let live = chat.subagents.iter().filter(|s| s.status.is_live()).count();
            let newer = feed
                .heard_at
                .is_some_and(|at| asked.is_none_or(|asked| at >= asked));
            if newer || (asked.is_none() && live > 0) {
                let count = match &roster {
                    Some(entry) if !feed.listed && entry.tasks.is_empty() => {
                        live.max(entry.subagents)
                    }
                    // Children from before the chat was opened, that it has not heard of.
                    Some(entry) if !feed.listed => {
                        let known = |id: &String| {
                            chat.retired_subagents.contains(id)
                                || chat.subagents.iter().any(|s| s.id == *id)
                        };
                        let tasks = entry.tasks.iter().filter(|t| t.status.is_live());
                        live + tasks.filter(|t| !known(&t.id)).count()
                    }
                    _ => live,
                };
                return ChatSubagents {
                    count,
                    from_tab: true,
                };
            }
        }
        let mut count = roster.as_ref().map_or(0, live_in);
        if asked.is_none() {
            count = count.max(self.unasked_subagents(profile, id, root, lineage));
        }
        ChatSubagents {
            count,
            from_tab: false,
        }
    }

    /// The subagents of the chat in `tab`.
    pub fn tab_subagents(&self, tab: &Tab) -> ChatSubagents {
        let lineage = lineage_of_tab(self, tab).unwrap_or_default();
        self.chat_subagents(&tab.profile, &tab.chat.stored, &tab.chat.id, lineage)
    }

    /// Roster seed for `tab`'s composer tray, using the same newer-source rule as
    /// [`Self::chat_subagents`]. Once `tab`'s own subagent feed has heard from the backend at or
    /// after the roster read was sent, the stale roster never keeps ended children in the tray;
    /// before `subagent.list` answers, only live roster tasks `tab` has not heard of stay seeded.
    pub fn tab_subagent_seed(&self, tab: &Tab) -> (usize, Vec<RosterTask>) {
        if tab.chat.stored.is_empty() && tab.chat.id.is_empty() {
            return (0, Vec::new());
        }
        let lineage = lineage_of_tab(self, tab).unwrap_or_default();
        let Some(entry) =
            self.roster_for_aliases(&tab.profile, &tab.chat.id, &tab.chat.stored, lineage)
        else {
            return maps_of_tab(self, tab)
                .and_then(|(_, work)| {
                    aggregate_roster_aliases(work, &tab.chat.id, &tab.chat.stored, lineage)
                })
                .map_or((0, Vec::new()), |e| (e.subagents, e.tasks));
        };
        let asked = self
            .profile_rosters
            .get(&tab.profile)
            .and_then(|r| r.asked_at);
        let chat = &tab.chat;
        let feed = chat.subagent_controls.feed;
        let newer = feed
            .heard_at
            .is_some_and(|at| asked.is_none_or(|asked| at >= asked));
        if !newer {
            return (entry.subagents, entry.tasks);
        }
        if feed.listed {
            return (0, Vec::new());
        }
        let live = chat.subagents.iter().filter(|s| s.status.is_live()).count();
        if entry.tasks.is_empty() {
            return (entry.subagents.saturating_sub(live), Vec::new());
        }
        let tasks: Vec<RosterTask> = entry
            .tasks
            .into_iter()
            .filter(|t| {
                t.status.is_live()
                    && !chat.retired_subagents.contains(&t.id)
                    && !chat.subagents.iter().any(|s| s.id == t.id)
            })
            .collect();
        (tasks.len(), tasks)
    }

    /// What the lists and other machines' summaries say while no roster has answered.
    fn unasked_subagents(&self, profile: &str, id: &str, root: &str, lineage: &[String]) -> usize {
        if let Some((machine, agent)) = crate::remote_owner::decode(profile) {
            let work = self.profile_roster_for_owner(Some(machine), agent);
            let entry = work.and_then(|w| aggregate_roster_aliases(&w, id, root, lineage));
            return entry.as_ref().map_or(0, live_in);
        }
        let Some((extras, work)) = maps_of(self, profile) else {
            return 0;
        };
        let entry = aggregate_roster_aliases(work, id, root, lineage);
        let told = |e: &SessionExtras| {
            let running = e.subagents.iter().filter(|s| s.running).count();
            e.delegating.max(running)
        };
        let all = [id, root]
            .into_iter()
            .chain(lineage.iter().map(String::as_str));
        let listed = all.filter_map(|a| extras.get(a)).map(told).max();
        listed.unwrap_or(0).max(entry.as_ref().map_or(0, live_in))
    }
}

type SlotMaps<'a> = (
    &'a HashMap<String, SessionExtras>,
    &'a HashMap<String, LiveWorkEntry>,
);

/// What the socket of agent `profile` listed.
fn maps_of<'a>(client: &'a Client, profile: &str) -> Option<SlotMaps<'a>> {
    let same = |p: &str| normalize_profile(p) == normalize_profile(profile);
    if same(client.profile()) {
        return Some((&client.session_extras, &client.live_work_roster));
    }
    let mut parked = client.parked.values();
    let slot = parked.find(|p| p.connection.as_ref().is_some_and(|c| same(&c.profile)))?;
    Some((&slot.session_extras, &slot.live_work_roster))
}

fn maps_of_tab<'a>(client: &'a Client, tab: &Tab) -> Option<SlotMaps<'a>> {
    if tab.slot == client.slot {
        return (client.profile() == tab.profile)
            .then_some((&client.session_extras, &client.live_work_roster));
    }
    let slot = client.parked.get(&tab.slot)?;
    let same = |c: &crate::api::Connection| c.profile == tab.profile;
    slot.connection
        .as_ref()
        .is_some_and(same)
        .then_some((&slot.session_extras, &slot.live_work_roster))
}

fn lineage_of_tab<'a>(client: &'a Client, tab: &Tab) -> Option<&'a [String]> {
    let (extras, _) = maps_of_tab(client, tab)?;
    [&tab.chat.stored, &tab.chat.id, &tab.lookup]
        .into_iter()
        .filter(|k| !k.is_empty())
        .find_map(|k| extras.get(k))
        .map(|e| e.lineage_ids.as_slice())
}

pub(in crate::core) fn roster_entry_for_tab(client: &Client, tab: &Tab) -> Option<LiveWorkEntry> {
    if tab.chat.stored.is_empty() && tab.chat.id.is_empty() {
        return None;
    }
    let lineage = lineage_of_tab(client, tab).unwrap_or_default();
    if let Some(entry) =
        client.roster_for_aliases(&tab.profile, &tab.chat.id, &tab.chat.stored, lineage)
    {
        return Some(entry);
    }
    let (_, fallback) = maps_of_tab(client, tab)?;
    aggregate_roster_aliases(fallback, &tab.chat.id, &tab.chat.stored, lineage)
}

fn aggregate_roster_aliases(
    roster: &HashMap<String, LiveWorkEntry>,
    id: &str,
    durable_id: &str,
    lineage_ids: &[String],
) -> Option<LiveWorkEntry> {
    if roster.is_empty()
        || ![id, durable_id]
            .into_iter()
            .chain(lineage_ids.iter().map(String::as_str))
            .any(|a| !a.is_empty() && roster.contains_key(a))
    {
        return None;
    }
    let (mut seen, mut aliases) = (HashSet::new(), Vec::new());
    for a in [id, durable_id]
        .into_iter()
        .chain(lineage_ids.iter().map(String::as_str))
    {
        if !a.is_empty() && seen.insert(a) {
            aliases.push(a);
        }
    }
    let (mut total_sub, mut total_bg, mut found) = (0usize, 0usize, false);
    let (mut tasks, mut task_ids) = (Vec::<RosterTask>::new(), HashSet::new());
    for alias in aliases {
        if let Some(entry) = roster.get(alias) {
            found = true;
            total_sub = total_sub.saturating_add(entry.subagents);
            total_bg = total_bg.saturating_add(entry.background);
            for t in &entry.tasks {
                if task_ids.insert(t.id.clone()) {
                    tasks.push(t.clone());
                }
            }
        }
    }
    if !found {
        return None;
    }
    tasks.sort_by(|a, b| a.order().cmp(&b.order()));
    Some(LiveWorkEntry {
        subagents: total_sub.max(tasks.iter().filter(|t| t.status.is_live()).count()),
        background: total_bg,
        tasks,
    })
}

#[cfg(test)]
#[path = "live_count_tests.rs"]
mod tests;
