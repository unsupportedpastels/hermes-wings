//! How the user arranged the sidebar, and the actions that change it.

use std::borrow::Cow;
use std::collections::HashMap;

use crate::model::{BranchClusterModel, ChatRowModel, SidebarState};
use crate::project_model::ProjectTarget;
use crate::sidebar_order::{merge_visible, moved_onto, nudged, ordered_positions, owner_key};
use crate::sidebar_states::ListState;

/// Least and most the Pinned section can be dragged to.
pub const PINNED_HEIGHT: std::ops::RangeInclusive<f32> = 72.0..=1200.0;

/// A chat order and when it was made. Chats active since then go above it, as on main.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChatOrder {
    pub at_ms: u64,
    pub ids: Vec<String>,
}

/// Drag and keyboard orders of the sidebar's lists, and other per-window layout.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SidebarLayout {
    /// Project ids per [`owner_key`].
    pub projects: HashMap<String, Vec<String>>,
    /// Loose chat ids per [`owner_key`].
    pub chats: HashMap<String, ChatOrder>,
    /// Pinned chats per machine, as [`pin_key`]s.
    pub pins: HashMap<String, Vec<String>>,
    /// Hides the agent of pinned chats.
    pub pins_compact: bool,
    /// Height the Pinned section was dragged to.
    pub pins_height: Option<f32>,
    /// How the active agent's chat list is doing.
    pub list: ListState,
    /// Agents whose chat database the server cannot read whole.
    pub damaged: Option<String>,
    /// Set by a change until the app has saved it.
    pub dirty: bool,
    /// Set once the saved layout was read.
    pub hydrated: bool,
}

/// Sidebar requests that arrange it.
#[derive(Clone, Debug, PartialEq)]
pub enum LayoutAction {
    /// Puts `session` where `onto` is, among the pins or the agent's loose chats.
    MoveChat {
        profile: Option<String>,
        session: String,
        onto: (Option<String>, String),
        pins: bool,
    },
    NudgeChat {
        profile: Option<String>,
        session: String,
        pins: bool,
        up: bool,
    },
    /// Files a dragged chat into a project.
    FileChat {
        profile: Option<String>,
        session: String,
        /// Machine the chat was dragged from.
        machine: String,
        project: ProjectTarget,
    },
    /// Opens the page on repairing a damaged chat database.
    OpenRecoveryGuide,
    TogglePinDetails,
    /// Sets the Pinned section's height; `None` fits it to its rows.
    SetPinsHeight(Option<f32>),
    MarkAllRead,
    /// Reads the chat list again after a failure.
    RetryList,
}

fn profile_or_default(profile: Option<&str>) -> &str {
    let profile = profile.map(str::trim).filter(|p| !p.is_empty());
    profile.unwrap_or("default")
}

/// Key of a pinned chat, which can be pinned for more than one agent.
pub(crate) fn pin_key(profile: Option<&str>, id: &str) -> String {
    format!("{}::{id}", profile_or_default(profile))
}

fn activity_ms(row: &ChatRowModel) -> u64 {
    let at = f64::from_bits(row.updated_at_bits) * 1000.0;
    if at.is_finite() && at > 0.0 {
        std::time::Duration::try_from_secs_f64(at / 1000.0)
            .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
    } else {
        0
    }
}

/// Newest activity in a chat or its branches.
fn cluster_activity(cluster: &BranchClusterModel) -> u64 {
    let rows = [&cluster.parent].into_iter().chain(&cluster.children);
    rows.map(activity_ms).max().unwrap_or(0)
}

/// Applies `order`: chats active since it was made, then the arranged ones, then the rest.
pub(crate) fn arrange<'a>(
    clusters: &'a [BranchClusterModel],
    order: Option<&ChatOrder>,
) -> Cow<'a, [BranchClusterModel]> {
    let Some(order) = order.filter(|o| !o.ids.is_empty()) else {
        return Cow::Borrowed(clusters);
    };
    let (fresh, settled): (Vec<_>, Vec<_>) = clusters
        .iter()
        .partition(|c| cluster_activity(c) > order.at_ms);
    let places = ordered_positions(
        settled.iter().map(|c| c.parent.id.as_str()),
        Some(&order.ids),
    );
    let settled = places.into_iter().map(|i| settled[i]);
    Cow::Owned(fresh.into_iter().chain(settled).cloned().collect())
}

impl SidebarState {
    fn chat_owner_key(&self, profile: Option<&str>) -> String {
        owner_key(self.connection_id.as_deref(), profile_or_default(profile))
    }

    /// Order the user gave `profile`'s loose chats, unless a sort is chosen instead.
    pub(crate) fn chat_order(&self, profile: &str) -> Option<&ChatOrder> {
        self.layout.chats.get(&self.chat_owner_key(Some(profile)))
    }

    /// `rows` in the order the user gave the pins.
    pub(crate) fn arrange_pins<'a>(
        &self,
        rows: Cow<'a, [ChatRowModel]>,
    ) -> Cow<'a, [ChatRowModel]> {
        let order = self.layout.pins.get(&self.chat_owner_key(None));
        let Some(order) = order.filter(|o| !o.is_empty()) else {
            return rows;
        };
        let keys: Vec<String> = pin_keys(&rows);
        let places = ordered_positions(keys.iter().map(String::as_str), Some(order));
        Cow::Owned(places.into_iter().map(|i| rows[i].clone()).collect())
    }

    fn arrange_chats(
        &mut self,
        profile: Option<&str>,
        pins: bool,
        change: impl FnOnce(&[String]) -> Option<Vec<String>>,
    ) -> bool {
        if pins {
            let key = self.chat_owner_key(None);
            let shown = pin_keys(&self.arrange_pins(Cow::Borrowed(&self.pinned)));
            let Some(next) = change(&shown) else {
                return false;
            };
            let saved = self.layout.pins.entry(key).or_default();
            *saved = merge_visible(saved, &next);
        } else {
            let key = self.chat_owner_key(profile);
            let profile = profile_or_default(profile);
            let source = self.agent_clusters.get(profile).unwrap_or(&self.clusters);
            let shown = arrange(source, self.layout.chats.get(&key));
            let ids: Vec<String> = shown.iter().map(|c| c.parent.id.clone()).collect();
            let newest = shown.iter().map(cluster_activity).max().unwrap_or(0);
            let Some(ids) = change(&ids) else {
                return false;
            };
            let at_ms = newest.max(now_ms());
            self.layout.chats.insert(key, ChatOrder { at_ms, ids });
        }
        self.layout.dirty = true;
        true
    }
}

fn pin_keys(rows: &[ChatRowModel]) -> Vec<String> {
    let key = |r: &ChatRowModel| pin_key(r.profile.as_deref(), &r.id);
    rows.iter().map(key).collect()
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// Applies the part of `action` that only changes what the sidebar shows.
pub(crate) fn apply(state: &mut SidebarState, action: LayoutAction) -> bool {
    let id_of = |profile: Option<&str>, id: &str, pins: bool| {
        if pins {
            pin_key(profile, id)
        } else {
            id.to_owned()
        }
    };
    let dismissed = state.dismiss_menus();
    let changed = match action {
        LayoutAction::MoveChat {
            profile,
            session,
            onto,
            pins,
        } => {
            let from = id_of(profile.as_deref(), &session, pins);
            let to = id_of(onto.0.as_deref(), &onto.1, pins);
            state.arrange_chats(profile.as_deref(), pins, |list| {
                moved_onto(list, &from, &to)
            })
        }
        LayoutAction::NudgeChat {
            profile,
            session,
            pins,
            up,
        } => {
            let from = id_of(profile.as_deref(), &session, pins);
            state.arrange_chats(profile.as_deref(), pins, |list| nudged(list, &from, up))
        }
        LayoutAction::TogglePinDetails => {
            state.layout.pins_compact = !state.layout.pins_compact;
            state.layout.dirty = true;
            true
        }
        LayoutAction::SetPinsHeight(height) => {
            let clamp = |h: f32| h.clamp(*PINNED_HEIGHT.start(), *PINNED_HEIGHT.end());
            let next = height.filter(|h| h.is_finite()).map(clamp);
            let changed = state.layout.pins_height != next;
            state.layout.pins_height = next;
            state.layout.dirty |= changed;
            changed
        }
        LayoutAction::FileChat { .. }
        | LayoutAction::MarkAllRead
        | LayoutAction::OpenRecoveryGuide
        | LayoutAction::RetryList => false,
    };
    changed | dismissed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chat(profile: &str, id: &str, at: f64) -> ChatRowModel {
        ChatRowModel {
            id: id.into(),
            profile: Some(profile.into()),
            updated_at_bits: at.to_bits(),
            ..ChatRowModel::default()
        }
    }

    fn cluster(id: &str, at: f64) -> BranchClusterModel {
        BranchClusterModel {
            parent: chat("default", id, at),
            ..BranchClusterModel::default()
        }
    }

    fn shown(state: &SidebarState, profile: &str) -> String {
        let list = arrange(&state.clusters, state.chat_order(profile));
        let ids: Vec<&str> = list.iter().map(|c| c.parent.id.as_str()).collect();
        ids.join(" ")
    }

    #[test]
    fn an_arranged_chat_holds_until_a_chat_gets_new_activity() {
        let mut state = SidebarState {
            clusters: vec![cluster("a", 3.0), cluster("b", 2.0), cluster("c", 1.0)],
            ..SidebarState::default()
        };
        let nudge = |session: &str| LayoutAction::NudgeChat {
            profile: Some("default".into()),
            session: session.into(),
            pins: false,
            up: true,
        };
        assert!(apply(&mut state, nudge("c")));
        assert_eq!(shown(&state, "default"), "a c b");
        assert!(state.layout.dirty);
        assert!(!apply(&mut state, nudge("a")), "already first");

        // A new turn brings its chat to the top; the arrangement of the others holds.
        state.clusters[1].parent.updated_at_bits = 4e12_f64.to_bits();
        assert_eq!(shown(&state, "default"), "b a c");

        // The same chat ids under another agent or machine are not rearranged.
        assert!(state.chat_order("ops").is_none());
        state.connection_id = Some("lab".into());
        assert!(state.chat_order("default").is_none());
    }

    #[test]
    fn one_id_pinned_for_two_agents_moves_separately() {
        let mut state = SidebarState {
            pinned: vec![
                chat("default", "s", 1.0),
                chat("ops", "s", 1.0),
                chat("ops", "t", 1.0),
            ],
            ..SidebarState::default()
        };
        let moved = apply(
            &mut state,
            LayoutAction::MoveChat {
                profile: Some("ops".into()),
                session: "s".into(),
                onto: (Some("default".into()), "s".into()),
                pins: true,
            },
        );
        assert!(moved);
        let rows = state.arrange_pins(Cow::Borrowed(&state.pinned));
        assert_eq!(pin_keys(&rows), ["ops::s", "default::s", "ops::t"]);
    }

    #[test]
    fn show_more_is_per_agent_and_goes_back() {
        use crate::chat_list::ChatListAction as Act;
        let chats = (0..40).map(|i| cluster(&format!("c{i}"), 1.0)).collect();
        let mut state = SidebarState::default();
        state.agent_clusters.insert("ops".into(), chats);
        let folded = state.chat_limit("default");
        state.apply_chat_list(Act::ShowMore("ops".into()));
        assert!(state.chat_limit("ops") > folded && state.chat_limit("default") == folded);
        state.apply_chat_list(Act::ShowLess("ops".into()));
        assert_eq!(state.chat_limit("ops"), folded);
    }

    #[test]
    fn the_pinned_height_stays_in_range() {
        let mut state = SidebarState::default();
        for (asked, kept) in [
            (Some(5.0), Some(72.0)),
            (Some(f32::NAN), None),
            (None, None),
        ] {
            apply(&mut state, LayoutAction::SetPinsHeight(asked));
            assert_eq!(state.layout.pins_height, kept);
        }
    }
}
