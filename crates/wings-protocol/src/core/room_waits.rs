//! Group chats that need the user, also while they are closed. `groups.state` is read once per
//! room and connection, and again when `groups.changed` names the room.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::time::{Duration, Instant};

use serde_json::Value;

use super::Client;
use super::elsewhere::Since;
use super::group_push::GroupChange;
use crate::groups::members::is_peer_member;
use crate::groups_room::parse_room_state_result;

/// Rooms read at the same time at most.
const AT_ONCE: usize = 4;

/// A room that cannot go on without the user.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RoomWait {
    pub name: String,
    pub since: Since,
    /// Whether only the room can tell. A question of an agent on this gateway is a chat of its
    /// own, which `elsewhere` finds.
    pub only_here: bool,
}

#[derive(Default)]
pub struct RoomWaits {
    /// The connection this is about.
    link: (String, u64),
    asked: HashSet<String>,
    due: BTreeSet<String>,
    asking: HashSet<String>,
    answered: HashSet<String>,
    read_at: Option<Instant>,
    waits: HashMap<String, RoomWait>,
}

impl RoomWaits {
    pub(super) fn note(&mut self, change: &GroupChange) {
        match &change.rooms {
            Some(rooms) => self.due.extend(rooms.iter().cloned()),
            None => self.asked.clear(),
        }
    }

    fn take_due(&mut self, rooms: &[String], now: Instant, gap: Duration) -> Vec<String> {
        self.waits.retain(|id, _| rooms.contains(id));
        let rested = self
            .read_at
            .is_none_or(|at| now.saturating_duration_since(at) >= gap);
        let free = AT_ONCE.saturating_sub(self.asking.len());
        let due = |id: &&String| {
            !self.asking.contains(*id)
                && (!self.asked.contains(*id) || rested && self.due.contains(*id))
        };
        let out: Vec<String> = rooms.iter().filter(due).take(free).cloned().collect();
        for id in &out {
            self.due.remove(id);
            self.asked.insert(id.clone());
            self.asking.insert(id.clone());
        }
        if !out.is_empty() {
            self.read_at = Some(now);
        }
        out
    }

    fn apply(&mut self, id: &str, reply: &Value, now: i64) -> bool {
        let Ok(state) = parse_room_state_result(reply) else {
            return false;
        };
        let followed = !self.answered.insert(id.to_owned());
        let actions = state.driver_status.map(|d| d.pending_actions);
        let actions = actions.unwrap_or_default();
        let is_peer = |member: &str| {
            let mut all = state.room.members.iter();
            all.any(|m| m.member_id == member && is_peer_member(m))
        };
        let next = (!actions.is_empty()).then(|| RoomWait {
            name: state.room.name.clone(),
            since: self.waits.get(id).map_or(
                Since {
                    at: now,
                    exact: followed,
                },
                |w| w.since,
            ),
            only_here: actions
                .iter()
                .any(|a| a.kind != "approval" || is_peer(&a.member_id)),
        });
        let changed = self.waits.get(id) != next.as_ref();
        match next {
            Some(wait) => self.waits.insert(id.to_owned(), wait),
            None => self.waits.remove(id),
        };
        changed
    }
}

impl Client {
    /// The rooms among `rooms` to read with `groups.state` now, and the connection they belong to.
    pub fn take_rooms_due(
        &mut self,
        rooms: &[String],
        now: Instant,
        gap: Duration,
    ) -> (Vec<String>, u64) {
        let (url, link) = self.elsewhere.link();
        let known = &mut self.room_waits;
        if known.link.0 != url {
            *known = RoomWaits::default();
        } else if known.link.1 != link {
            known.asked.clear();
            known.asking.clear();
        }
        known.link = (url.to_owned(), link);
        (known.take_due(rooms, now, gap), link)
    }

    /// Takes the answer for `room`, or `None` when it gave none. Returns `true` on a change.
    pub fn answer_room(&mut self, room: &str, link: u64, reply: Option<&Value>, now: i64) -> bool {
        if self.room_waits.link.1 != link {
            return false;
        }
        self.room_waits.asking.remove(room);
        reply.is_some_and(|reply| self.room_waits.apply(room, reply, now))
    }

    /// Takes what the open room was told about itself.
    pub fn hear_room(&mut self, room: &str, reply: &Value, now: i64) -> bool {
        self.room_waits.asked.insert(room.to_owned());
        self.room_waits.due.remove(room);
        self.room_waits.apply(room, reply, now)
    }

    pub const fn waiting_rooms(&self) -> &HashMap<String, RoomWait> {
        &self.room_waits.waits
    }

    /// Rooms that have said at least once whether they wait.
    pub fn heard_rooms(&self) -> impl Iterator<Item = &str> {
        self.room_waits.answered.iter().map(String::as_str)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn state(actions: Value) -> Value {
        json!({"room": {"room_id": "r", "name": "Ops", "authority_epoch": 1, "latest_seq": 0,
            "members": []}, "driver_status": {"running": true, "pending_actions": actions}})
    }

    fn action(kind: &str) -> Value {
        json!([{"kind": kind, "member_id": "m", "task_id": "t", "execution_generation": 1}])
    }

    #[test]
    fn each_room_is_read_once_and_again_only_when_it_is_named() {
        let (mut all, t0, gap) = (RoomWaits::default(), Instant::now(), Duration::from_secs(5));
        let rooms: Vec<String> = (0..6).map(|n| format!("r{n}")).collect();
        let at = |s: u64| t0 + Duration::from_secs(s);
        assert_eq!(all.take_due(&rooms, t0, gap).len(), AT_ONCE);
        assert!(all.take_due(&rooms, t0, gap).is_empty(), "four at a time");
        all.asking.clear();
        assert_eq!(all.take_due(&rooms, t0, gap), ["r4", "r5"]);
        all.asking.clear();
        assert!(all.take_due(&rooms, at(900), gap).is_empty(), "idle");
        let named = GroupChange {
            rooms: Some(vec!["r1".into(), "not-listed".into()]),
            broadcast: None,
        };
        all.note(&named);
        assert_eq!(all.take_due(&rooms, at(901), gap), ["r1"]);
        all.asking.clear();
        all.note(&named);
        assert!(all.take_due(&rooms, at(903), gap).is_empty(), "a burst");
        assert_eq!(all.take_due(&rooms, at(907), gap), ["r1"]);
    }

    #[test]
    fn a_room_waits_until_its_actions_are_gone() {
        let mut all = RoomWaits::default();
        assert!(all.apply("r", &state(action("approval")), 100));
        let wait = all.waits["r"].clone();
        assert_eq!((wait.since.at, wait.since.exact), (100, false));
        assert!(!wait.only_here, "the agent's own chat tells it");
        assert!(!all.apply("r", &state(action("approval")), 160));
        assert!(all.apply("r", &state(json!([])), 170) && all.waits.is_empty());
        assert!(all.apply("r", &state(action("retry")), 200));
        let wait = &all.waits["r"];
        assert!(wait.only_here && wait.since.exact);
    }
}
