//! Gateway pushes that move an open group room (Desktop
//! plugins/hermes-bots/canonical-group-workspace.tsx:478-511): `groups.changed`
//! names the rooms that changed; a `gateway.ready` after a reconnect means any
//! push sent while the socket was down was lost. The room view drains these.
use std::sync::atomic::{AtomicU64, Ordering};

use super::*;

const MAX_GROUP_ROOM_IDS: usize = 1_024;

/// Counts the pushes of every connection, so a place in the queue outlives a reconnect.
static PUSHES: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GroupChange {
    /// The rooms the push names; None reads every open room (an older backend
    /// that names none, or a reconnect).
    pub rooms: Option<Vec<String>>,
    /// The broadcast's id: copies of one broadcast queue no second read.
    pub broadcast: Option<String>,
}

fn extract_room_ids(val: &Value) -> Option<Vec<String>> {
    val.as_array().map(|ids| {
        ids.iter()
            .take(MAX_GROUP_ROOM_IDS)
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect()
    })
}

fn non_empty_id<'a>(values: &[&'a Value]) -> Option<&'a str> {
    values
        .iter()
        .filter_map(|v| v.as_str())
        .map(str::trim)
        .find(|s| !s.is_empty() && !s.chars().any(char::is_control))
}

impl Client {
    pub(super) fn group_event(&mut self, method: &str, params: &Value) {
        if method != "event" {
            return;
        }
        let payload = &params["payload"];
        let change = match field(params, "type") {
            "groups.changed" => GroupChange {
                rooms: extract_room_ids(&payload["room_ids"]),
                broadcast: payload["broadcast_id"]
                    .as_str()
                    .filter(|id| !id.is_empty())
                    .map(str::to_owned),
            },
            "room.members_changed" => GroupChange {
                rooms: extract_room_ids(&payload["room_ids"]).or_else(|| {
                    non_empty_id(&[
                        &payload["room_id"],
                        &params["room_id"],
                        &payload["room"]["room_id"],
                    ])
                    .map(|id| vec![id.to_owned()])
                }),
                broadcast: non_empty_id(&[&payload["broadcast_id"], &params["broadcast_id"]])
                    .map(str::to_owned)
                    .or_else(|| {
                        non_empty_id(&[&payload["event_id"], &params["event_id"]])
                            .map(|id| format!("event:{id}"))
                    }),
            },
            "gateway.ready" => GroupChange {
                rooms: None,
                broadcast: None,
            },
            _ => return,
        };
        if let Some(ref id) = change.broadcast
            && self
                .group_changes
                .iter()
                .any(|(_, c)| c.broadcast.as_deref() == Some(id.as_str()))
        {
            return;
        }
        self.room_waits.note(&change);
        // Bounded, and kept: every window reads it at its own pace.
        if self.group_changes.len() >= 64 {
            self.group_changes.remove(0);
        }
        let number = PUSHES.fetch_add(1, Ordering::Relaxed) + 1;
        self.group_changes.push((number, change));
    }
    /// The pushes after `read`, which moves on to the last of them. Each window keeps its own
    /// place, so one that draws first takes nothing from the others.
    pub fn group_changes_after(&self, read: &mut u64) -> Vec<GroupChange> {
        let after = *read;
        let new = self.group_changes.iter().filter(|(n, _)| *n > after);
        let new: Vec<_> = new.map(|(n, change)| (*n, change.clone())).collect();
        *read = new.last().map_or(after, |(n, _)| *n);
        new.into_iter().map(|(_, change)| change).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn client() -> Client {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        Client::new(tx)
    }

    #[test]
    fn groups_changed_dedupes_broadcast_id_and_handles_null_rooms() {
        let (mut c, mut at) = (client(), 0);
        c.group_event(
            "event",
            &json!({"type": "groups.changed", "payload": {"room_ids": ["r1", "r2"], "broadcast_id": "ep:1"}}),
        );
        // Duplicate delivery across a second open socket to the same process.
        c.group_event(
            "event",
            &json!({"type": "groups.changed", "payload": {"room_ids": ["r1", "r2"], "broadcast_id": "ep:1"}}),
        );
        c.group_event(
            "event",
            &json!({"type": "groups.changed", "payload": {"room_ids": null, "broadcast_id": ""}}),
        );
        c.group_event("event", &json!({"type": "gateway.ready", "payload": {}}));
        c.group_event("other", &json!({"type": "groups.changed", "payload": {}}));

        assert_eq!(
            c.group_changes_after(&mut at),
            vec![
                GroupChange {
                    rooms: Some(vec!["r1".into(), "r2".into()]),
                    broadcast: Some("ep:1".into()),
                },
                GroupChange {
                    rooms: None,
                    broadcast: None,
                },
                GroupChange {
                    rooms: None,
                    broadcast: None,
                },
            ]
        );
        assert!(c.group_changes_after(&mut at).is_empty());
    }

    #[test]
    fn groups_changed_queue_is_bounded_to_64() {
        let (mut c, mut at) = (client(), 0);
        for i in 0..70 {
            c.group_event(
                "event",
                &json!({"type": "groups.changed", "payload": {"room_ids": [format!("r{i}")], "broadcast_id": format!("ep:{i}")}}),
            );
        }
        let drained = c.group_changes_after(&mut at);
        assert_eq!(drained.len(), 64);
        assert_eq!(drained[0].broadcast.as_deref(), Some("ep:6"));
        assert_eq!(drained[63].broadcast.as_deref(), Some("ep:69"));
    }

    #[test]
    fn groups_changed_caps_room_ids_per_entry() {
        let (mut c, mut at) = (client(), 0);
        let ids: Vec<Value> = (0..MAX_GROUP_ROOM_IDS + 40)
            .map(|i| json!(format!("room-{i}")))
            .collect();
        c.group_event(
            "event",
            &json!({"type": "groups.changed", "payload": {"room_ids": ids, "broadcast_id": "b1"}}),
        );
        let drained = c.group_changes_after(&mut at);
        assert_eq!(drained.len(), 1);
        let rooms = drained[0].rooms.as_ref().expect("rooms vec");
        assert_eq!(rooms.len(), MAX_GROUP_ROOM_IDS);
        assert_eq!(rooms[0], "room-0");
        assert_eq!(
            rooms[MAX_GROUP_ROOM_IDS - 1],
            format!("room-{}", MAX_GROUP_ROOM_IDS - 1)
        );
    }

    #[test]
    fn room_members_changed_queues_dirty_room_refresh_and_dedupes() {
        let (mut c, _rx) = connected_client("default");
        let mut at = 0;
        c.event(Event::Notification {
            method: "event".into(),
            params: json!({
                "type": "room.members_changed",
                "payload": {
                    "room_id": "r-team",
                    "previous_members": [{"member_id": "m1"}],
                    "members": [{"member_id": "m1"}, {"member_id": "m2"}],
                    "expected_revision": 4,
                    "event_id": "ev-9"
                }
            }),
        });
        // Duplicate event_id is suppressed; prefixed so it cannot collide with broadcast_id "ev-9".
        c.group_event(
            "event",
            &json!({"type": "room.members_changed", "room_id": "r-team", "event_id": "ev-9", "payload": {}}),
        );
        c.group_event(
            "event",
            &json!({"type": "groups.changed", "payload": {"room_ids": ["r-other"], "broadcast_id": "ev-9"}}),
        );
        c.group_event(
            "event",
            &json!({"type": "room.members_changed", "room_id": "r-top", "payload": {"broadcast_id": "b-2"}}),
        );
        c.group_event(
            "event",
            &json!({"type": "room.members_changed", "payload": {"room_id": "  ", "members": []}}),
        );
        c.group_event(
            "event",
            &json!({"type": "room.members_changed", "payload": {"room_id": "bad\nid"}}),
        );
        assert_eq!(
            c.group_changes_after(&mut at),
            vec![
                GroupChange {
                    rooms: Some(vec!["r-team".into()]),
                    broadcast: Some("event:ev-9".into()),
                },
                GroupChange {
                    rooms: Some(vec!["r-other".into()]),
                    broadcast: Some("ev-9".into()),
                },
                GroupChange {
                    rooms: Some(vec!["r-top".into()]),
                    broadcast: Some("b-2".into()),
                },
                GroupChange {
                    rooms: None,
                    broadcast: None,
                },
                GroupChange {
                    rooms: None,
                    broadcast: None,
                },
            ]
        );
    }

    // Companion tests for `core::{events,agents,slash}` (kept here so those files remain <= 800 LOC).
    fn connected_client(profile: &str) -> (Client, tokio::sync::mpsc::UnboundedReceiver<Command>) {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut c = Client::new(tx);
        c.connect(Connection {
            url: "https://host.invalid".into(),
            token: "tok".into(),
            profile: profile.into(),
            oauth: false,
        });
        c.event(Event::Connecting(String::new()));
        c.event(Event::Connected);
        while rx.try_recv().is_ok() {}
        (c, rx)
    }

    #[test]
    fn agent_screens_cap_scope_and_clear_on_disconnect_and_reconnect() {
        let cap = events::MAX_AGENT_SCREENS;
        let (mut c, mut rx) = connected_client("default");

        // Cap at MAX_AGENT_SCREENS; updates to existing keys and removals still succeed at cap.
        for i in 0..cap {
            c.apply_display_status(&format!("p{i}"), &json!({"status": "running"}));
        }
        assert_eq!(c.agent_screens.len(), cap);
        c.apply_display_status("overflow", &json!({"status": "running"}));
        assert_eq!(c.agent_screens.len(), cap);
        assert!(!c.agent_screens.contains_key("overflow"));
        c.apply_display_status(
            "p0",
            &json!({"status": "running", "lease": {"holder": "human"}}),
        );
        assert_eq!(c.agent_screens.get("p0"), Some(&ScreenTone::Other));
        c.apply_display_status("p0", &json!({"status": "stopped"}));
        assert_eq!(c.agent_screens.len(), cap - 1);
        c.apply_display_status("overflow", &json!({"status": "running"}));
        assert_eq!(c.agent_screens.len(), cap);
        assert_eq!(c.agent_screens.get("overflow"), Some(&ScreenTone::Live));

        // Root disconnect clears all entries when no secondary is online; stale transport events (`pending_starts > 0`) do not.
        c.pending_starts = 1;
        c.event(Event::Disconnected("stale".into()));
        assert_eq!(c.agent_screens.len(), cap);
        c.pending_starts = 0;
        c.event(Event::Disconnected("drop".into()));
        assert!(c.agent_screens.is_empty());

        // Root reconnect (`Event::Connected`) clears entries populated prior to readiness.
        c.apply_display_status("default", &json!({"status": "running"}));
        c.phase = Phase::Connecting;
        c.event(Event::Connected);
        while rx.try_recv().is_ok() {}
        assert!(c.agent_screens.is_empty());

        // `display_event` rejects out-of-scope `params.profile`, `payload.profile`, `profile_key`.
        for bad in [
            json!({"type": "display.status", "profile": "other", "payload": {"status": "running"}}),
            json!({"type": "display.status", "payload": {"profile": "other", "status": "running"}}),
            json!({"type": "display.status", "payload": {"profile_key": "other", "status": "running"}}),
            json!({"type": "display.lease", "payload": {"profile_key": "default", "holder": "human"}}),
        ] {
            c.display_event("event", &bad);
            assert!(c.agent_screens.is_empty(), "should ignore {bad}");
        }
        c.display_event(
            "event",
            &json!({"type": "display.status", "payload": {"status": "running"}}),
        );
        assert_eq!(c.agent_screens.get("default"), Some(&ScreenTone::Live));
        c.display_event(
            "event",
            &json!({"type": "display.lease", "payload": {"profile_key": "other", "holder": "human"}}),
        );
        assert_eq!(c.agent_screens.get("default"), Some(&ScreenTone::Live));
        c.display_event(
            "event",
            &json!({"type": "display.lease", "payload": {"profile_key": "default", "holder": "human"}}),
        );
        assert_eq!(c.agent_screens.get("default"), Some(&ScreenTone::Other));

        // Secondary slot disconnect/reconnect removes only its own profile, preserving root.
        c.set_agents_for_test(vec!["default".into(), "beta".into()]);
        let beta = c.ensure_agent("beta").expect("fork beta");
        let _beta_rx = match rx.try_recv() {
            Ok(Command::Fork { commands, .. }) => commands,
            _ => panic!("expected Fork"),
        };
        c.event(Event::Agent {
            slot: beta,
            event: Box::new(Event::Connecting(String::new())),
        });
        c.event(Event::Agent {
            slot: beta,
            event: Box::new(Event::Connected),
        });
        c.event(Event::Agent {
            slot: beta,
            event: Box::new(Event::Notification {
                method: "event".into(),
                params: json!({"type": "display.status", "payload": {"profile": "beta", "status": "running"}}),
            }),
        });
        assert_eq!(c.agent_screens.get("beta"), Some(&ScreenTone::Live));
        c.event(Event::Agent {
            slot: beta,
            event: Box::new(Event::Disconnected("drop".into())),
        });
        assert!(!c.agent_screens.contains_key("beta"));
        assert_eq!(c.agent_screens.get("default"), Some(&ScreenTone::Other));

        c.apply_display_status("beta", &json!({"status": "running"}));
        c.activate(beta);
        c.phase = Phase::Connecting;
        c.activate(0);
        c.event(Event::Agent {
            slot: beta,
            event: Box::new(Event::Connected),
        });
        assert!(!c.agent_screens.contains_key("beta"));
        assert_eq!(c.agent_screens.get("default"), Some(&ScreenTone::Other));

        // Root disconnect/reconnect preserves online forked secondary slots while clearing root,
        // offline/connecting secondary slots, and untracked profiles (even when `beta` is active).
        let to = |slot, event| Event::Agent {
            slot,
            event: Box::new(event),
        };
        while rx.try_recv().is_ok() {}
        c.set_agents_for_test(vec![
            "default".into(),
            "beta".into(),
            "gamma".into(),
            "delta".into(),
        ]);
        let gamma = c.ensure_agent("gamma").expect("fork gamma");
        let _gamma_rx = match rx.try_recv() {
            Ok(Command::Fork { commands, .. }) => commands,
            _ => panic!("expected Fork for gamma"),
        };
        let delta = c.ensure_agent("delta").expect("fork delta");
        let _delta_rx = match rx.try_recv() {
            Ok(Command::Fork { commands, .. }) => commands,
            _ => panic!("expected Fork for delta"),
        };
        // `gamma` -> Lost, `delta` stays Connecting, `beta` is Online.
        c.event(to(gamma, Event::Connecting(String::new())));
        c.event(to(gamma, Event::Disconnected("gamma-drop".into())));
        c.event(to(delta, Event::Connecting(String::new())));
        let seed = |c: &mut Client| {
            c.apply_display_status("default", &json!({"status": "running"}));
            c.apply_display_status(
                "beta",
                &json!({"status": "running", "lease": {"holder": "human"}}),
            );
            c.apply_display_status("gamma", &json!({"status": "running"}));
            c.apply_display_status("delta", &json!({"status": "running"}));
            c.apply_display_status("stale", &json!({"status": "running"}));
        };
        seed(&mut c);
        c.event(Event::Disconnected("root-drop".into()));
        assert_eq!(c.agent_screens.len(), 1);
        assert_eq!(c.agent_screens.get("beta"), Some(&ScreenTone::Other));

        seed(&mut c);
        c.phase = Phase::Connecting;
        c.event(Event::Connected);
        while rx.try_recv().is_ok() {}
        assert_eq!(c.agent_screens.len(), 1);
        assert_eq!(c.agent_screens.get("beta"), Some(&ScreenTone::Other));

        // Same invariant when a secondary slot is active and root is parked.
        c.activate(beta);
        seed(&mut c);
        c.event(Event::Disconnected("root-drop-bg".into()));
        assert_eq!(c.agent_screens.len(), 1);
        assert_eq!(c.agent_screens.get("beta"), Some(&ScreenTone::Other));
        c.activate(0);
        c.phase = Phase::Connecting;
        c.activate(beta);
        seed(&mut c);
        c.event(Event::Connected);
        assert_eq!(c.agent_screens.len(), 1);
        assert_eq!(c.agent_screens.get("beta"), Some(&ScreenTone::Other));
        c.activate(0);
        while rx.try_recv().is_ok() {}

        // A secondary slot disconnect/reconnect leaves both root and other online secondaries intact.
        c.activate(gamma);
        c.phase = Phase::Connecting;
        c.activate(0);
        c.event(to(gamma, Event::Connected));
        c.apply_display_status("default", &json!({"status": "running"}));
        c.apply_display_status("gamma", &json!({"status": "running"}));
        c.event(to(gamma, Event::Disconnected("gamma-drop-2".into())));
        assert!(!c.agent_screens.contains_key("gamma"));
        assert_eq!(c.agent_screens.get("default"), Some(&ScreenTone::Live));
        assert_eq!(c.agent_screens.get("beta"), Some(&ScreenTone::Other));

        c.apply_display_status("gamma", &json!({"status": "running"}));
        c.activate(gamma);
        c.phase = Phase::Connecting;
        c.activate(0);
        c.event(to(gamma, Event::Connected));
        assert!(!c.agent_screens.contains_key("gamma"));
        assert_eq!(c.agent_screens.get("default"), Some(&ScreenTone::Live));
        assert_eq!(c.agent_screens.get("beta"), Some(&ScreenTone::Other));
    }

    #[test]
    fn agent_roster_is_capped_and_retry_timer_picks_shortest_delay() {
        use std::time::Duration;
        let cap = agents::MAX_AGENT_ROSTER;
        let (mut c, _rx) = connected_client("default");

        let rows: Vec<Value> = (0..cap + 50)
            .map(|i| {
                json!({
                    "name": format!("a{i}"),
                    "color": "blue",
                    "canonical_session": format!("cs{i}"),
                    "worker_session": null,
                    "last_session": null,
                })
            })
            .collect();
        let payload = json!({"profiles": rows});
        assert_eq!(agents::parse_profile_appearances(&payload).len(), cap);
        c.roster(&payload);
        assert_eq!(c.agent_profiles().len(), cap);
        assert_eq!(c.roster_rows.len(), cap);
        assert_eq!(c.bot_hints.len(), cap);
        assert_eq!(c.profile_appearances().len(), cap);
        assert!(!c.agent_available(&format!("a{cap}")));

        // Secondary slot merge respects MAX_AGENT_ROSTER while allowing in-place update.
        c.set_owner_state_for_test(Phase::Online, true, Phase::Online, None);
        c.roster(&json!({"profiles": [
            {"name": "extra-new", "color": "green"},
            {"name": "a0", "color": "red"},
        ]}));
        assert_eq!(c.profile_appearances().len(), cap);
        assert_eq!(
            c.profile_appearance("a0").and_then(|a| a.color.as_deref()),
            Some("red")
        );
        c.activate(0);

        // `retry_timer()` picks shortest delay even when a lower `id` has a longer delay,
        // and tie-breaks equal delays by lowest `id`.
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut r = Client::new(tx);
        assert_eq!(r.retry_timer(), None);
        r.recovery.timer = Some((1, Duration::from_secs(15)));
        let mk_parked = |slot, timer| {
            let (ptx, _prx) = tokio::sync::mpsc::unbounded_channel();
            let mut other = Client::new(ptx);
            other.slot = slot;
            other.recovery.timer = timer;
            agents::Parked::from(other)
        };
        r.parked
            .insert(2, mk_parked(2, Some((5, Duration::from_millis(300)))));
        r.parked
            .insert(3, mk_parked(3, Some((2, Duration::from_secs(5)))));
        assert_eq!(r.retry_timer(), Some((5, Duration::from_millis(300))));

        // Tie-break equal shortest delays by lowest id.
        r.parked
            .insert(4, mk_parked(4, Some((3, Duration::from_millis(300)))));
        assert_eq!(r.retry_timer(), Some((3, Duration::from_millis(300))));
        r.recovery.timer = Some((1, Duration::from_millis(300)));
        assert_eq!(r.retry_timer(), Some((1, Duration::from_millis(300))));
    }

    #[test]
    fn slash_catalog_rows_is_capped_at_max_slash_results() {
        let cap = slash::MAX_SLASH_RESULTS;
        let cats: Vec<Value> = (0..600).map(|i| json!([format!("cat{i}"), "d"])).collect();
        let mut cmds: Vec<Value> = (0..600)
            .map(|i| json!({"name": format!("cmd{i}"), "description": "d"}))
            .collect();
        // Duplicates do not consume cap slots.
        cmds.extend((0..100).map(|i| json!({"name": format!("cat{i}"), "description": "dup"})));
        let skills: Vec<Value> = (0..600)
            .map(|i| json!({"name": format!("sk{i}"), "description": "d"}))
            .collect();
        let pairs: Vec<Value> = (0..600).map(|i| json!([format!("pr{i}"), "d"])).collect();
        let payload = json!({
            "categories": [{"pairs": cats}],
            "commands": cmds,
            "skills": skills,
            "pairs": pairs,
        });
        let rows = slash::catalog_rows(&payload);
        assert_eq!(rows.len(), cap);
        assert_eq!(rows[0].insert, "/cat0");
        assert_eq!(rows[cap - 1].insert, "/pr199");

        // Also verified through `Client::slash_result` on bare `/`.
        let (mut c, _rx) = connected_client("default");
        c.draft = "/".into();
        c.dismiss_slash();
        c.slash_result(Some(&payload));
        assert_eq!(c.slash.rows.len(), cap);
    }

    #[test]
    fn each_window_gets_every_push_once() {
        let mut c = client();
        let push = json!({"type": "groups.changed", "payload": {"room_ids": ["r1"], "broadcast_id": "w:1"}});
        c.group_event("event", &push);
        let (mut one, mut two) = (0, 0);
        assert_eq!(c.group_changes_after(&mut one).len(), 1);
        assert_eq!(c.group_changes_after(&mut two).len(), 1);
        // The copy on another socket is the same push, also after it was read.
        c.group_event("event", &push);
        assert!(c.group_changes_after(&mut one).is_empty());
        assert!(c.group_changes_after(&mut two).is_empty());
    }
}
