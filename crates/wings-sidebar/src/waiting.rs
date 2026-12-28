//! The one way the sidebar says that an agent wants something: its mark, its words, how long it
//! has been waiting, and the chat a click opens. Cards, folded headings and the hidden list use it.

use gpui::{
    Div, Hsla, InteractiveElement, ParentElement, Role, SharedString, Stateful,
    StatefulInteractiveElement, Styled, div,
};
use wings_i18n::generated::strings;
use wings_protocol::core::elsewhere::{Attention, Since};
use wings_tokens::generated::colors;
use wings_ui::Theme;
use wings_ui::scale::px;

use crate::agents::agent_order::agent_display_label;
use crate::agents::fleet_group::{fleet_row_display_name, fleet_row_target_key};
use crate::context_menu::gateway_menu::{ProfileMenuAction, ProfileMenuKind};
use crate::fleet_state::FleetAction;
use crate::group_chat_section::{GroupChatLiveState, GroupChatRow};
use crate::model::{HostConnectionState, SidebarAction, SidebarState, decode_fleet_agent_target};

pub(crate) const fn wording(attention: Attention) -> &'static str {
    match attention {
        Attention::Approval => strings::REDESIGN_HIDDEN_AGENT_APPROVAL,
        Attention::Input => strings::REDESIGN_HIDDEN_AGENT_INPUT,
        Attention::Failed => strings::REDESIGN_HIDDEN_AGENT_FAILED,
        Attention::Running => strings::REDESIGN_HIDDEN_AGENT_RUNNING,
        Attention::Unread => strings::REDESIGN_HIDDEN_AGENT_UNREAD,
    }
}

pub(crate) fn ink(attention: Attention, theme: &Theme) -> Hsla {
    match attention {
        Attention::Approval | Attention::Input => theme.color(colors::PORTAL_SIDEBAR_AMBER),
        Attention::Failed => theme.color(colors::PORTAL_SIDEBAR_ORANGE),
        Attention::Running => theme.status_success(),
        Attention::Unread => theme.text_brand(),
    }
}

/// Main's 5px dot with its corners cut off, in rows that never overlap.
pub(crate) fn dot(attention: Attention, name: String, theme: &Theme) -> Stateful<Div> {
    pip(ink(attention, theme), wording(attention), name)
}

pub(crate) fn pip(ink: Hsla, label: &'static str, name: String) -> Stateful<Div> {
    let bar = |w: f32, h: f32| div().w(px(w)).h(px(h)).bg(ink);
    div()
        .id(SharedString::from(name.clone()))
        .debug_selector(move || name)
        .role(Role::Image)
        .aria_label(label)
        .flex_none()
        .flex()
        .flex_col()
        .items_center()
        .child(bar(3.0, 1.0))
        .child(bar(5.0, 3.0))
        .child(bar(3.0, 1.0))
}

/// An agent that waits, for the places outside the sidebar.
#[derive(Clone, Debug, PartialEq)]
pub struct Waiter {
    /// Agent key (including the machine for fleet chats); rooms have their own scoped key.
    pub profile: Option<String>,
    pub label: String,
    /// What it waits for and how long.
    pub words: String,
    pub chat: String,
    pub title: String,
    pub since: i64,
    pub open: Lead,
}

/// Leads to what waits.
#[derive(Clone, Debug, PartialEq)]
pub enum Lead {
    Chat(SidebarAction),
    /// The key of a group chat.
    Room(String),
}

/// A group chat that needs the user for something none of its agents' chats tells.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WaitingRoom {
    pub key: String,
    pub name: String,
    pub since: Since,
}

/// How long it has been waiting: `5m`, or `5m+` when it began before anyone was looking.
pub fn age(since: Since, now: i64) -> Option<String> {
    let minutes = now.saturating_sub(since.at).max(0) / 60;
    let text = match minutes {
        0 if since.exact => return Some(strings::SIDEBAR_ROW_AGE_NOW.to_owned()),
        0 => return None,
        1..60 => format!("{minutes}{}", strings::SIDEBAR_ROW_AGE_MIN),
        60..1_440 => format!("{}{}", minutes / 60, strings::SIDEBAR_ROW_AGE_HOUR),
        _ => format!("{}{}", minutes / 1_440, strings::SIDEBAR_ROW_AGE_DAY),
    };
    Some(if since.exact {
        text
    } else {
        format!("{text}+")
    })
}

/// What `key` waits for and since when, or `None` when it does not wait.
pub(crate) fn waits(state: &SidebarState, key: &str) -> Option<(Attention, String)> {
    let attention = state.agent_attention.get(key).copied();
    let attention = attention.filter(|a| a.waits())?;
    Some((attention, words(state, key, attention)))
}

/// The words for `attention` of `key`, with the time when it waits.
pub(crate) fn words(state: &SidebarState, key: &str, attention: Attention) -> String {
    let signal = state.attention_chats.get(key).filter(|_| attention.waits());
    phrase(attention, signal.and_then(|s| s.since), state.waiting_now)
}

fn phrase(attention: Attention, since: Option<Since>, now: i64) -> String {
    match since.and_then(|since| age(since, now)) {
        Some(age) => format!("{} \u{b7} {age}", wording(attention)),
        None => wording(attention).to_owned(),
    }
}

/// The most urgent wait among `keys`, for a heading that hides them.
pub(crate) fn among(
    state: &SidebarState,
    keys: impl IntoIterator<Item = impl AsRef<str>>,
) -> Option<Attention> {
    let all = keys.into_iter();
    all.filter_map(|key| state.agent_attention.get(key.as_ref()).copied())
        .filter(|a| a.waits())
        .min()
}

/// The mark on the heading of the group chats while it hides one that needs the user.
pub(crate) fn folded_rooms(
    rooms: &[&GroupChatRow],
    open: bool,
    theme: &Theme,
) -> Option<Stateful<Div>> {
    let needs = |r: &&GroupChatRow| r.live_state == GroupChatLiveState::NeedsYou;
    let mark = || {
        dot(
            Attention::Input,
            "sidebar-group-chats-needs".to_owned(),
            theme,
        )
    };
    (!open && rooms.iter().any(needs)).then(mark)
}

/// The chat `key` has something to tell in, or the agent itself. A bot has one chat, which the
/// agent opens.
pub(crate) fn open_action(state: &SidebarState, key: &str) -> SidebarAction {
    let chat = state.attention_chats.get(key).map(|s| s.chat.as_str());
    open_chat(state, key, chat.unwrap_or_default())
}

fn open_chat(state: &SidebarState, key: &str, chat: &str) -> SidebarAction {
    let is_bot = state.agents.iter().any(|a| a.profile == key && a.is_bot);
    if is_bot || chat.is_empty() {
        return SidebarAction::SelectAgent(key.to_owned());
    }
    if decode_fleet_agent_target(key).is_some() {
        return SidebarAction::Fleet(FleetAction::OpenChat {
            agent: key.to_owned(),
            session: chat.to_owned(),
        });
    }
    SidebarAction::ProfileMenu(ProfileMenuAction {
        connection_id: None,
        profile: Some(key.to_owned()),
        kind: ProfileMenuKind::OpenChat(chat.to_owned()),
    })
}

/// What a click on the agent's card does: it leads to the chat that waits, if one does.
pub(crate) fn card_action(state: &SidebarState, key: &str) -> SidebarAction {
    if waits(state, key).is_some() {
        open_action(state, key)
    } else {
        SidebarAction::SelectAgent(key.to_owned())
    }
}

/// What a card says and opens when its agent waits.
pub(crate) struct CardNeeds {
    pub(crate) waits: Option<(Attention, String)>,
    pub(crate) open: SidebarAction,
}

impl CardNeeds {
    pub(crate) fn of(state: &SidebarState, key: &str) -> Self {
        Self {
            waits: waits(state, key),
            open: card_action(state, key),
        }
    }

    pub(crate) fn none(key: &str) -> Self {
        Self {
            waits: None,
            open: SidebarAction::SelectAgent(key.to_owned()),
        }
    }
}

/// Whether nothing can be known about `key` now because its machine is not heard.
pub(crate) fn is_unknown(state: &SidebarState, key: &str) -> bool {
    decode_fleet_agent_target(key).is_some_and(|(machine, _)| {
        let group = state
            .fleet_groups
            .iter()
            .find(|g| g.connection_id == machine);
        !state.heard_machines.contains(machine)
            || group.is_none_or(|g| g.deferred || g.status != HostConnectionState::Connected)
    })
}

impl SidebarState {
    /// Every chat and group chat that waits, longest first, but not the one `on_screen`.
    pub fn waiters(&self, on_screen: Option<&str>) -> Vec<Waiter> {
        let now = self.waiting_now;
        let at = |since: Option<Since>| since.map_or(i64::MAX, |s| s.at);
        let chats = self.waiting_chats.iter().map(|(key, s)| Waiter {
            profile: Some(key.clone()),
            label: self.agent_label(key),
            words: phrase(s.attention, s.since, now),
            chat: if s.chat.is_empty() { key } else { &s.chat }.clone(),
            title: s.title.clone(),
            since: at(s.since),
            open: Lead::Chat(open_chat(self, key, &s.chat)),
        });
        let rooms = self.waiting_rooms.iter().map(|room| Waiter {
            profile: None,
            label: room.name.clone(),
            words: phrase(Attention::Input, Some(room.since), now),
            chat: room.key.clone(),
            title: String::new(),
            since: at(Some(room.since)),
            open: Lead::Room(room.key.clone()),
        });
        let mut all: Vec<Waiter> = chats
            .chain(rooms)
            .filter(|w| on_screen != Some(w.chat.as_str()))
            .collect();
        all.sort_by(|a, b| (a.since, &a.label, &a.chat).cmp(&(b.since, &b.label, &b.chat)));
        all
    }

    fn agent_label(&self, key: &str) -> String {
        if let Some(agent) = self.agents.iter().find(|a| a.profile == key) {
            return agent_display_label(agent).to_owned();
        }
        let groups = self.fleet_groups.iter();
        let mut rows = groups.flat_map(|g| g.agents.iter().map(move |r| (g, r)));
        rows.find(|(g, r)| fleet_row_target_key(g, r) == key)
            .map_or_else(
                || key.rsplit('\u{1f}').next().unwrap_or(key).to_owned(),
                |(_, r)| fleet_row_display_name(r),
            )
    }

    /// Moves the clock of the waiting times on. Returns `true` when one of them reads differently.
    pub fn advance_waiting(&mut self, now: i64) -> bool {
        let before = self.waiting_now;
        let shown = self.attention_chats.values();
        let shown = shown.chain(self.waiting_chats.iter().map(|(_, s)| s));
        let shown = shown.filter(|s| s.attention.waits());
        let rooms = self.waiting_rooms.iter().map(|room| room.since);
        let mut all = shown.filter_map(|s| s.since).chain(rooms);
        let moved = all.any(|s| age(s, before) != age(s, now));
        if moved {
            self.waiting_now = now;
        }
        moved
    }
}

#[cfg(test)]
#[path = "waiting_tests.rs"]
pub(crate) mod tests;
