//! What a chat row says about its running work (`portal-row-indicator.ts:28-45`,
//! `store/session-subagent-summary.ts`), for chats of any agent on any machine.
//!
//! Everything here is known already: open chats, the agents' rosters, and what agents and machines
//! said about their turns. Nothing is asked for a row.

use std::collections::HashMap;

use wings_i18n::generated::{format_plural, strings};
use wings_protocol::core::Client;
use wings_protocol::core::elsewhere::{Attention, Signal};
use wings_protocol::core::unread_owner::{normalize_connection_id, normalize_profile};
use wings_protocol::remote_owner;
use wings_protocol::sidebar_model::SessionDotState as Dot;
use wings_sidebar::fleet_state::RemoteChats;
use wings_sidebar::model::{ChatRowModel, SidebarState, decode_fleet_agent_target};

/// `wings-i18n` key of `statusDelegatingAdvanced` (`"1 subagent"`, `"3 subagents"`).
pub(crate) const STATUS_DELEGATING_ADVANCED_KEY: &str = "sidebar.row.statusDelegatingAdvanced";
const STATUS_DELEGATING_SIMPLE_KEY: &str = "sidebar.row.statusDelegatingSimple";

/// Formats the label for `count` active subagents, as Simple or Advanced mode words it.
pub(crate) fn format_delegating_label(count: usize, simple: bool) -> String {
    if simple {
        let count = count.to_string();
        return wings_i18n::text(STATUS_DELEGATING_SIMPLE_KEY, &[("count", count.as_str())]);
    }
    format_plural(STATUS_DELEGATING_ADVANCED_KEY, count).unwrap_or_else(|| {
        let singular = strings::PROMPT_NOTICES_DESKTOP_COMMANDS_SUBAGENT_FALLBACK;
        if count == 1 {
            format!("{count} {singular}")
        } else {
            format!("{count} {singular}s")
        }
    })
}

/// What a running row says of its `count` subagents, or `None` when it says what its state says.
/// Live subagents speak over a turn and a background job, but not over a question.
pub(crate) fn running_label(state: Dot, count: usize, simple: bool) -> Option<String> {
    let running = matches!(
        state,
        Dot::Working | Dot::Stalled | Dot::Delegating | Dot::Background
    );
    (running && count > 0).then(|| format_delegating_label(count, simple))
}

/// Reads the work of chats for one pass over the rows.
pub(crate) struct RowWork<'a> {
    client: &'a Client,
    connection: &'a str,
    /// The agent whose chats already have their state from the projection.
    active: &'a str,
    simple: bool,
    /// Chats with a turn, by agent, the most urgent first.
    turns: HashMap<String, Vec<(String, Dot)>>,
}

impl<'a> RowWork<'a> {
    pub(crate) fn new(
        client: &'a Client,
        connection: &'a str,
        active: &'a str,
        simple: bool,
    ) -> Self {
        let mut turns: HashMap<String, Vec<(String, Dot)>> = HashMap::new();
        let mut add = |owner: String, signal: &Signal| {
            let state = match signal.attention {
                Attention::Approval | Attention::Input => Dot::NeedsInput,
                Attention::Running => Dot::Working,
                Attention::Failed | Attention::Unread => return,
            };
            let chats = turns.entry(owner).or_default();
            chats.push((signal.chat.clone(), state));
        };
        for (profile, signal) in client.signals() {
            add(profile, &signal);
        }
        for (machine, said) in client.machines() {
            for (profile, signal) in said {
                add(remote_owner::encode(machine, profile), signal);
            }
        }
        Self {
            client,
            connection: normalize_connection_id(Some(connection)),
            active: normalize_profile(active),
            simple,
            turns,
        }
    }

    /// Names the agent that owns `row`, with its machine when that is another one.
    fn owner(&self, row: &ChatRowModel) -> String {
        let profile = row
            .profile
            .as_deref()
            .map_or(self.active, normalize_profile);
        match row.connection_id.as_deref() {
            Some(c)
                if !remote_owner::is_remote(profile)
                    && normalize_connection_id(Some(c)) != self.connection =>
            {
                remote_owner::encode(normalize_connection_id(Some(c)), profile)
            }
            _ => profile.to_owned(),
        }
    }

    fn count(&self, owner: &str, row: &ChatRowModel) -> usize {
        let root = row.lineage_root_id.as_deref().unwrap_or_default();
        let work = self
            .client
            .chat_subagents(owner, &row.id, root, &row.lineage_ids);
        work.count
    }

    /// Fills in the label of a row whose state the projection has set. Rows of other agents have
    /// no state yet and get it here.
    pub(crate) fn hydrate(&self, row: &mut ChatRowModel) {
        let owner = self.owner(row);
        if owner == self.active {
            self.label(row, &owner);
        } else {
            self.hydrate_away(row, &owner);
        }
    }

    fn label(&self, row: &mut ChatRowModel, owner: &str) {
        let state = row.effective_dot_state();
        let count = if state.shows_running_arc() || row.is_background_job {
            self.count(owner, row)
        } else {
            0
        };
        row.status_label = running_label(state, count, self.simple);
    }

    fn hydrate_away(&self, row: &mut ChatRowModel, owner: &str) {
        let turns = self.turns.get(owner).into_iter().flatten();
        let turn = turns
            .filter(|(chat, _)| row.matches_stored_id(chat))
            .map(|(_, state)| *state)
            .next();
        let count = self.count(owner, row);
        row.dot_state = match turn {
            Some(state) => state,
            None if count > 0 => Dot::Delegating,
            // The work it showed is over.
            None if row.dot_state.has_live_turn() => Dot::Idle,
            None => row.dot_state,
        };
        let archived = || strings::DESKTOP_ARCHIVED.to_owned();
        row.status_label = running_label(row.effective_dot_state(), count, self.simple)
            .or_else(|| row.archived_tag.then(archived));
    }

    /// Search hits and the chats of other machines, which outlive a projection.
    pub(crate) fn hydrate_kept(&self, sidebar: &mut SidebarState) {
        for row in &mut sidebar.chat_list.search.rows {
            let owner = self.owner(row);
            self.hydrate_away(row, &owner);
        }
        for (key, chats) in &mut sidebar.fleet.chats {
            let (RemoteChats::Loaded(rows), Some((machine, profile))) =
                (chats, decode_fleet_agent_target(key))
            else {
                continue;
            };
            let machine = normalize_connection_id(Some(machine));
            let owner = remote_owner::encode(machine, normalize_profile(profile));
            for row in rows {
                self.hydrate_away(row, &owner);
            }
        }
    }
}

/// Fills in rows that arrived after the last projection.
pub(crate) fn hydrate_arrived(ws: &mut crate::fixture_loader::LoadedWorkspace, cx: &gpui::App) {
    let Some(client) = cx.try_global::<crate::globals::ProtocolClientGlobal>() else {
        return;
    };
    let simple = ws.sidebar.fleet.simple;
    RowWork::new(&client.0, &ws.connection_id, &ws.active_profile, simple)
        .hydrate_kept(&mut ws.sidebar);
}

#[cfg(test)]
#[path = "row_work_tests.rs"]
mod tests;
