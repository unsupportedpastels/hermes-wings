//! Turns that run or wait for an answer, whichever agent they belong to: the one source every
//! "someone waits for you" mark reads.
//!
//! `session.active_list` answers for one agent and names each of its live chats, so every agent
//! is asked once per connection. After that `sessions.changed` names the agent to ask again. No
//! event tells that a question was asked or answered in a chat that is not open here, so an agent
//! with a live turn is also asked again at the pace of the callers' recheck.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use serde_json::Value;

use super::{Client, field};
use crate::remote_owner::is_remote;

const MAX_OWNERS: usize = 1024;

/// What an agent wants the user to know, most urgent first (`ATTENTION_PRIORITY`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Attention {
    Approval,
    Input,
    Failed,
    Running,
    Unread,
}

impl Attention {
    /// Whether the turn stands still until the user answers.
    pub const fn waits(self) -> bool {
        matches!(self, Self::Approval | Self::Input)
    }
}

/// Since when a chat waits, in Unix seconds. No gateway says so, so it is the first time it was
/// seen waiting: `exact` when it was seen working before that, else it waits at least as long.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Since {
    pub at: i64,
    pub exact: bool,
}

/// A chat with something to tell.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Signal {
    pub attention: Attention,
    /// Empty for a chat that has no name on the gateway yet.
    pub chat: String,
    pub title: String,
    pub since: Option<Since>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Live {
    /// The agent whose list named it.
    asked: String,
    /// Whether that agent owns it. Older gateways list every agent's chats in each answer.
    owned: bool,
    waits: bool,
    title: String,
}

/// What one gateway says about its agents' turns.
#[derive(Default)]
pub struct Elsewhere {
    /// The gateway this is about.
    url: String,
    /// `(chat, agent)` as change events and lookups named them, newest last.
    owners: VecDeque<(String, String)>,
    live: HashMap<String, Live>,
    since: HashMap<String, Since>,
    /// The open tabs by view, with since when each waits.
    open: HashMap<u64, Option<Since>>,
    /// Agents asked on this connection.
    asked: HashSet<String>,
    /// Agents to ask because something of theirs changed.
    due: BTreeSet<String>,
    /// Agents that have answered on this connection, and on any.
    answered: HashSet<String>,
    heard: BTreeSet<String>,
    /// Agents whose answer is on its way.
    asking: HashSet<String>,
    read_at: Option<Instant>,
    /// When every agent was last asked.
    round_at: Option<Instant>,
    /// Counts the connections, so that an answer over a lost one is dropped.
    round: u64,
    /// Counts the connections without the rounds of a gateway that pushes nothing.
    links: u64,
    /// The main connection last seen.
    epoch: Option<uuid::Uuid>,
    /// Chats whose agent was looked up without success.
    unknown: HashSet<String>,
}

/// When to ask, in the callers' clock.
#[derive(Clone, Copy, Debug)]
pub struct Pace {
    pub now: Instant,
    /// Least time between questions that changes ask for.
    pub gap: Duration,
    /// How often an agent with a live turn is asked.
    pub recheck: Duration,
    /// How often every agent is asked on a gateway that pushes no changes.
    pub round: Duration,
}

impl Elsewhere {
    /// Starts over for a new connection to `url`: every agent is asked again. What was known
    /// stays until its agent has answered, unless this is another gateway.
    pub fn restart(&mut self, url: &str) {
        if self.url != url {
            *self = Self {
                url: url.to_owned(),
                round: self.round,
                links: self.links,
                ..Self::default()
            };
        }
        self.asked.clear();
        self.answered.clear();
        self.asking.clear();
        self.due.clear();
        self.unknown.clear();
        self.read_at = None;
        self.round_at = None;
        self.round += 1;
    }

    /// Learns the owners a `sessions.changed` names, which are asked again.
    pub fn note(&mut self, body: &Value) {
        for entry in body["changes"].as_array().into_iter().flatten() {
            let profile = norm_profile(entry["profile"].as_str().unwrap_or("default"));
            for id in entry["session_ids"].as_array().into_iter().flatten() {
                if let Some(id) = id.as_str().map(str::trim).filter(|id| !id.is_empty()) {
                    self.own(id, profile);
                }
            }
            for id in entry["deleted_ids"].as_array().into_iter().flatten() {
                self.live.remove(id.as_str().unwrap_or_default());
            }
            self.due.insert(profile.to_owned());
        }
    }

    fn own(&mut self, id: &str, profile: &str) {
        self.owners.retain(|(known, _)| known != id);
        if self.owners.len() >= MAX_OWNERS {
            self.owners.pop_front();
        }
        self.unknown.remove(id);
        self.owners.push_back((id.to_owned(), profile.to_owned()));
    }

    fn owner(&self, id: &str) -> Option<&str> {
        let live = self.live.get(id).filter(|l| l.owned);
        live.map(|l| l.asked.as_str()).or_else(|| {
            let known = self.owners.iter().rev().find(|(known, _)| known == id);
            known.map(|(_, profile)| profile.as_str())
        })
    }

    /// The agents to ask now, each once: those never asked, those that changed and, at the pace
    /// of the recheck, those with a live turn that `is_followed` by nothing else.
    pub fn take_due<'a>(
        &mut self,
        agents: impl Iterator<Item = &'a str>,
        pace: Pace,
        is_followed: impl Fn(&str) -> bool,
    ) -> Vec<String> {
        let at = self.read_at;
        let past = |gap| at.is_none_or(|at| pace.now.saturating_duration_since(at) >= gap);
        let mut out: BTreeSet<String> = agents
            .map(norm_profile)
            .filter(|a| !self.asked.contains(*a))
            .map(str::to_owned)
            .collect();
        if past(pace.gap) {
            out.append(&mut self.due);
        }
        if past(pace.recheck) {
            let busy = self.live.iter().filter(|(id, _)| !is_followed(id));
            out.extend(busy.map(|(_, l)| l.asked.clone()));
        }
        // One question to an agent at a time; a change that comes meanwhile waits for the next.
        let (early, out): (Vec<String>, Vec<String>) =
            out.into_iter().partition(|a| self.asking.contains(a));
        self.due.extend(early);
        if !out.is_empty() {
            self.read_at = Some(pace.now);
            self.round_at.get_or_insert(pace.now);
        }
        self.asked.extend(out.iter().cloned());
        self.asking.extend(out.iter().cloned());
        out
    }

    /// Applies what `profile`'s `session.active_list` said. Returns `true` when something changed.
    pub fn apply(&mut self, profile: &str, reply: &Value, now: i64) -> bool {
        let Some(rows) = reply["sessions"].as_array() else {
            return false;
        };
        let profile = norm_profile(profile);
        let mut next: HashMap<String, Live> = HashMap::new();
        for row in rows {
            let waits = match field(row, "status") {
                "waiting" => true,
                "working" | "starting" => false,
                _ => continue,
            };
            let (id, key) = (field(row, "id"), field(row, "session_key"));
            let chat = if key.is_empty() { id } else { key };
            if chat.is_empty() {
                continue;
            }
            let live = Live {
                asked: profile.to_owned(),
                owned: id == chat,
                waits,
                title: field(row, "title").to_owned(),
            };
            next.insert(chat.to_owned(), live);
        }
        // An agent that answers for the first time cannot say how long its question is there.
        let followed = !self.answered.insert(profile.to_owned());
        self.heard.insert(profile.to_owned());
        let mut changed = false;
        for (id, live) in next.iter().filter(|(_, l)| l.waits) {
            let before = self.live.get(id);
            if !before.is_some_and(|b| b.waits) || !self.since.contains_key(id) {
                let exact = followed || before.is_some_and(|b| !b.waits);
                self.since.insert(id.clone(), Since { at: now, exact });
            }
            changed |= before != Some(live);
        }
        let stays = |id: &String, l: &Live| l.asked != profile && !next.contains_key(id);
        let before = self.live.len();
        let kept: HashMap<String, Live> = self
            .live
            .iter()
            .filter(|(id, l)| stays(id, l))
            .map(|(id, l)| (id.clone(), l.clone()))
            .collect();
        changed |= kept.len() + next.len() != before
            || next
                .iter()
                .any(|(id, live)| self.live.get(id) != Some(live));
        self.live = kept;
        self.live.extend(next);
        let live = &self.live;
        self.since
            .retain(|id, _| live.get(id).is_some_and(|l| l.waits));
        self.unknown.retain(|id| live.contains_key(id));
        changed
    }

    /// Marks the question to `profile` as answered, or refused.
    pub fn settle(&mut self, profile: &str) {
        self.asking.remove(norm_profile(profile));
    }

    /// The gateway this is about, and which connection to it.
    pub(super) fn link(&self) -> (&str, u64) {
        (&self.url, self.links)
    }

    /// How long nothing has to be asked unless something happens.
    pub fn rest(&self, pace: Pace) -> Duration {
        let left = |gap: Duration| {
            let at = self.read_at.unwrap_or(pace.now);
            (at + gap).saturating_duration_since(Instant::now())
        };
        let least = Duration::from_millis(5);
        if !self.asking.is_empty() {
            // The answer comes by itself.
            pace.gap
        } else if !self.due.is_empty() {
            left(pace.gap).max(least)
        } else if !self.live.is_empty() {
            left(pace.recheck).max(least)
        } else {
            pace.round
        }
    }

    /// Everything the chats of each known agent have to tell, the most urgent first.
    pub fn by_agent(&self) -> Vec<(String, Signal)> {
        let owned = self.signals().filter_map(|(o, s)| Some((o?.to_owned(), s)));
        let mut all: Vec<_> = owned.collect();
        sort_signals(&mut all);
        all
    }

    pub fn waits(&self, id: &str) -> bool {
        self.live.get(id).is_some_and(|l| l.waits)
    }

    /// Every live chat with its agent, or `None` where that is not known.
    pub fn signals(&self) -> impl Iterator<Item = (Option<&str>, Signal)> {
        self.live.iter().map(|(id, live)| {
            let signal = Signal {
                attention: if live.waits {
                    Attention::Input
                } else {
                    Attention::Running
                },
                chat: id.clone(),
                title: live.title.clone(),
                since: self.since.get(id).copied(),
            };
            (self.owner(id), signal)
        })
    }
}

/// What each other machine said about its agents. A machine without an entry is not heard.
pub type Machines = HashMap<String, Vec<(String, Signal)>>;

impl Client {
    pub const fn machines(&self) -> &Machines {
        &self.machines
    }

    /// Sets what `machine` said, or that it is no longer heard. Returns `true` on a change.
    pub fn hear_machine(&mut self, machine: &str, said: Option<Vec<(String, Signal)>>) -> bool {
        if self.machines.get(machine) == said.as_ref() {
            return false;
        }
        match said {
            Some(said) => self.machines.insert(machine.to_owned(), said),
            None => self.machines.remove(machine),
        };
        true
    }

    /// The agents to ask with `session.active_list` now, and the round their answers belong to.
    /// While `listed`, the sidebar's own reads follow the chats it lists as working.
    pub fn take_elsewhere_due(&mut self, pace: Pace, listed: bool) -> (Vec<String>, u64) {
        let url = self.connection.as_ref().map(|c| c.url.clone());
        let url = url.unwrap_or_default();
        // Only the main connection tells about every agent. The others come and go with their use.
        let epoch = if self.slot == 0 {
            Some(self.sidebar_epoch)
        } else {
            self.parked.get(&0).map(|p| p.sidebar_epoch)
        };
        let known = &mut self.elsewhere;
        let again = epoch.is_some_and(|e| known.epoch.replace(e).is_some_and(|b| b != e));
        let silent = !self.mail.pushes
            && known
                .round_at
                .is_some_and(|at| pace.now.saturating_duration_since(at) >= pace.round);
        if again || silent || known.url != url {
            known.links += u64::from(again || known.url != url);
            known.restart(&url);
            if let Some(e) = epoch {
                known.epoch = Some(e);
            }
        }
        let own = norm_profile(self.profile()).to_owned();
        let agents: HashSet<&str> = std::iter::once(own.as_str())
            .chain(self.agents.iter().map(String::as_str))
            .collect();
        let live = self.elsewhere.live.keys();
        let followed: HashSet<String> = live
            .filter(|id| self.is_followed(id, listed))
            .cloned()
            .collect();
        let known = &mut self.elsewhere;
        let unlisted = |l: (&String, &Live)| l.1.asked == own && !followed.contains(l.0);
        if listed && known.asked.contains(&own) && !known.live.iter().any(unlisted) {
            known.due.remove(&own);
        }
        let names = agents.iter().copied();
        let mut due = known.take_due(names, pace, |id| followed.contains(id));
        // A change may name an agent outside the current home roster. Do
        // not route it, or leave a flight that blocks discovery if it joins.
        due.retain(|name| {
            let here = !is_remote(name) && agents.contains(name.as_str());
            if !here {
                known.asking.remove(name);
                known.asked.remove(name);
            }
            here
        });
        (due, known.round)
    }

    /// Notes since when the open tabs wait. Returns `true` when one started or stopped.
    pub fn note_open_waits(&mut self, now: i64) -> bool {
        let known = &mut self.elsewhere;
        let mut next = HashMap::with_capacity(self.tabs.len());
        let mut changed = false;
        for tab in &self.tabs {
            let before = known.open.get(&tab.view_id).copied();
            let since = tab.attention().then(|| {
                let told = || known.since.get(&tab.chat.stored).copied();
                // A tab that opens with a question cannot say how old that is.
                let exact = before.is_some();
                before
                    .flatten()
                    .or_else(told)
                    .unwrap_or(Since { at: now, exact })
            });
            changed |= before.flatten() != since;
            next.insert(tab.view_id, since);
        }
        known.open = next;
        changed
    }

    /// Takes the answer of `profile`, or `None` when it gave none. Returns `true` when something
    /// changed.
    pub fn answer_elsewhere(
        &mut self,
        profile: &str,
        round: u64,
        reply: Option<&Value>,
        now: i64,
    ) -> bool {
        let known = &mut self.elsewhere;
        if known.round != round {
            return false;
        }
        known.asking.remove(profile);
        reply.is_some_and(|reply| known.apply(profile, reply, now))
    }

    fn is_followed(&self, id: &str, listed: bool) -> bool {
        self.is_told_by_tab(id) || (listed && self.sessions.iter().any(|s| s.id == id && s.busy))
    }

    /// Returns whether a chat that is not open here waits for an answer to continue.
    pub fn waits_elsewhere(&self, session_id: &str) -> bool {
        self.elsewhere.waits(session_id) && !self.is_told_by_tab(session_id)
    }

    /// Whether a tab is attached to the chat and so knows more than the lists. One that was
    /// restored and not looked at yet, or lost its chat, knows nothing.
    fn is_told_by_tab(&self, id: &str) -> bool {
        // Another machine can have a chat with the same id.
        let mut own = self.tabs.iter().filter(|t| !is_remote(&t.profile));
        own.any(|t| !t.chat.id.is_empty() && t.owns_session(id))
    }

    /// The same for chat `id` of the agent `key` on another machine.
    pub fn is_told_by_tab_of(&self, key: &str, id: &str) -> bool {
        let mut own = self.tabs.iter().filter(|t| t.profile == key);
        own.any(|t| !t.chat.id.is_empty() && t.owns_session(id))
    }

    /// Live chats whose agent is not known and has not been asked for.
    pub fn unowned_live(&self) -> Vec<String> {
        let known = &self.elsewhere;
        let ids = known.live.keys().filter(|id| {
            known.owner(id).is_none() && !known.unknown.contains(*id) && !self.is_followed(id, true)
        });
        ids.cloned().collect()
    }

    /// Learns the agents of `asked` from a cross-agent list of chats. Returns `true` when one of
    /// them was named; the others are not asked for again.
    pub fn learn_owners(&mut self, asked: &[String], reply: &Value) -> bool {
        let known = &mut self.elsewhere;
        known.unknown.extend(asked.iter().cloned());
        let mut found = false;
        for row in reply["sessions"].as_array().into_iter().flatten() {
            let (id, profile) = (field(row, "id"), field(row, "profile"));
            if !profile.is_empty() && asked.iter().any(|a| a == id) {
                known.own(id, norm_profile(profile));
                found = true;
            }
        }
        found
    }

    /// Agents that have said at least once which of their chats wait.
    pub fn heard_agents(&self) -> impl Iterator<Item = &str> {
        self.elsewhere.heard.iter().map(String::as_str)
    }

    /// Chats that wait and are not open here, by agent.
    pub fn waiting_elsewhere(&self) -> Vec<(String, Signal)> {
        let mut all = self.elsewhere.by_agent();
        all.retain(|(_, s)| s.attention.waits() && !self.is_told_by_tab(&s.chat));
        all
    }

    /// Everything the chats of this gateway have to tell, by agent. A chat appears once.
    pub fn signals(&self) -> Vec<(String, Signal)> {
        let mut out: Vec<(String, Signal)> = Vec::new();
        let shown = self.tabs.get(self.selected).map(|t| t.view_id);
        for tab in &self.tabs {
            // A question set aside in its chat still waits.
            let attention = if tab.chat.questions.iter().any(|q| q.approval) {
                Attention::Approval
            } else if tab.attention() {
                Attention::Input
            } else if tab.chat.busy {
                Attention::Running
            } else if tab.chat.last_turn_failed() {
                Attention::Failed
            } else if tab.unread && Some(tab.view_id) != shown {
                Attention::Unread
            } else {
                continue;
            };
            let signal = Signal {
                attention,
                chat: tab.chat.stored.clone(),
                title: tab.session_title().to_owned(),
                since: self.elsewhere.open.get(&tab.view_id).copied().flatten(),
            };
            out.push((norm_profile(&tab.profile).to_owned(), signal));
        }
        let open: HashSet<String> = self
            .elsewhere
            .live
            .keys()
            .filter(|id| self.is_told_by_tab(id))
            .cloned()
            .collect();
        for (owner, signal) in self.elsewhere.signals() {
            if let Some(owner) = owner.filter(|_| !open.contains(&signal.chat)) {
                out.push((owner.to_owned(), signal));
            }
        }
        for session in self.sessions.iter().filter(|s| s.busy) {
            let known = self.elsewhere.live.contains_key(&session.id);
            if !known && !self.tab_shows_session(&session.id) {
                let signal = Signal {
                    attention: Attention::Running,
                    chat: session.id.clone(),
                    title: session.title.clone(),
                    since: None,
                };
                out.push((norm_profile(self.profile()).to_owned(), signal));
            }
        }
        sort_signals(&mut out);
        out
    }

    /// The most urgent signal of every agent on this gateway, by profile, with its chat.
    pub fn agent_attention(&self) -> HashMap<String, Signal> {
        first_by_agent(&self.signals())
    }
}

impl Signal {
    fn rank(&self) -> (Attention, i64, &str) {
        let since = self.since.map_or(i64::MAX, |s| s.at);
        (self.attention, since, &self.chat)
    }
}

fn sort_signals(all: &mut [(String, Signal)]) {
    all.sort_by(|(_, a), (_, b)| a.rank().cmp(&b.rank()));
}

/// The first signal of each agent, which in a sorted list is the most urgent one.
pub fn first_by_agent(all: &[(String, Signal)]) -> HashMap<String, Signal> {
    let mut out = HashMap::new();
    for (profile, signal) in all {
        out.entry(profile.clone()).or_insert_with(|| signal.clone());
    }
    out
}

/// Now, in Unix seconds.
pub fn unix_now() -> i64 {
    let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    since.map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

fn norm_profile(raw: &str) -> &str {
    match raw.trim() {
        "" => "default",
        name => name,
    }
}

#[cfg(test)]
#[path = "elsewhere_tests.rs"]
mod tests;
