//! Per-profile pushed `display.status` and `display.lease` state for [`super::Client`].
//!
//! Preserves [`super::Client::agent_screens`] as a running-only map while also
//! recording non-running tones (`Off`, `Missing`, `Unsupported`) and a monotonic
//! per-profile event epoch so callers can fence in-flight `display.status` RPC
//! replies against newer pushed events.
use std::collections::HashMap;

use serde_json::Value;

use crate::chat_items::{DisplayLease, DisplayStatus, ScreenTone, portal_tone};

/// Maximum number of per-profile display entries tracked simultaneously.
pub const MAX_AGENT_SCREENS: usize = 1_024;

/// Whether chats draw thinking, from the config's `display` section. `/reasoning show|hide` saves
/// the `cli` platform's own value, which wins over the global one.
pub(super) fn shows_reasoning(display: &Value) -> bool {
    let own = &display["platforms"]["cli"]["show_reasoning"];
    let value = if own.is_null() {
        &display["show_reasoning"]
    } else {
        own
    };
    !(*value == false || *value == "false" || value.as_f64() == Some(0.0))
}

/// Parses a `display.status` RPC reply or push payload into [`DisplayStatus`].
///
/// An explicit `status` field (`"running"`, `"live"`, `"stopped"`, `"off"`,
/// `"not_installed"`, `"missing_packages"`, or `"unsupported"`) takes precedence
/// for legacy gateway push payloads. Otherwise the `supported`, `installed`, and
/// `running` booleans decide. Returns `None` when none of those fields are set.
pub fn parse_status(v: &Value) -> Option<DisplayStatus> {
    let lease = v
        .get("lease")
        .filter(|l| !l.is_null())
        .and_then(|l| serde_json::from_value::<DisplayLease>(l.clone()).ok());
    if let Some(raw) = v.get("status").and_then(Value::as_str) {
        let flags = match raw.trim().to_ascii_lowercase().as_str() {
            "running" | "live" => Some((true, true, true)),
            "stopped" | "off" => Some((true, true, false)),
            "not_installed" | "missing_packages" => Some((true, false, false)),
            "unsupported" => Some((false, false, false)),
            _ => None,
        };
        if let Some((supported, installed, running)) = flags {
            return Some(DisplayStatus {
                supported,
                installed,
                running,
                lease,
            });
        }
    }
    let has_flag = ["supported", "installed", "running"]
        .iter()
        .any(|k| v.get(*k).and_then(Value::as_bool).is_some());
    if !has_flag {
        return None;
    }
    let running = v["running"] == true;
    let supported = v
        .get("supported")
        .and_then(Value::as_bool)
        .unwrap_or(running);
    let installed = v
        .get("installed")
        .and_then(Value::as_bool)
        .unwrap_or(running);
    Some(DisplayStatus {
        supported,
        installed,
        running,
        lease,
    })
}

/// Parses a `display.status` payload directly into a portal [`ScreenTone`].
pub fn parse_tone(v: &Value, viewer_id: Option<&str>) -> Option<ScreenTone> {
    let status = parse_status(v)?;
    Some(portal_tone(Some(&status), None, viewer_id, false))
}

/// Bounded per-profile display tone and event-epoch tracker owned by [`super::Client`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DisplayState {
    tones: HashMap<String, ScreenTone>,
    epochs: HashMap<String, u64>,
    next_epoch: u64,
    floor_epoch: u64,
}

impl DisplayState {
    /// Returns the latest pushed [`ScreenTone`] recorded for `profile`, if any.
    pub fn tone(&self, profile: &str) -> Option<ScreenTone> {
        self.tones.get(profile).copied()
    }

    /// Returns all tracked per-profile pushed [`ScreenTone`] entries.
    pub fn tones(&self) -> &HashMap<String, ScreenTone> {
        &self.tones
    }

    /// Returns the current monotonic display-event epoch for `profile`.
    pub fn epoch(&self, profile: &str) -> u64 {
        self.epochs
            .get(profile)
            .copied()
            .unwrap_or(self.floor_epoch)
    }

    /// Returns the explicit per-profile epoch map for projection cache hashing.
    pub fn epochs(&self) -> &HashMap<String, u64> {
        &self.epochs
    }

    /// Returns the floor epoch used for profiles without an explicit epoch entry.
    pub const fn floor_epoch(&self) -> u64 {
        self.floor_epoch
    }

    fn alloc_epoch(&mut self) -> u64 {
        self.next_epoch = self.next_epoch.wrapping_add(1).max(1);
        self.next_epoch
    }

    fn bump_epoch(&mut self, profile: &str) {
        let next = self.alloc_epoch();
        if let Some(slot) = self.epochs.get_mut(profile) {
            *slot = next;
        } else if self.epochs.len() < MAX_AGENT_SCREENS {
            self.epochs.insert(profile.to_owned(), next);
        }
    }

    fn insert_tone(&mut self, profile: &str, tone: ScreenTone) {
        if let Some(slot) = self.tones.get_mut(profile) {
            *slot = tone;
        } else if self.tones.len() < MAX_AGENT_SCREENS {
            self.tones.insert(profile.to_owned(), tone);
        }
    }

    pub(super) fn apply_status(
        &mut self,
        agent_screens: &mut HashMap<String, super::ScreenTone>,
        profile: &str,
        v: &Value,
    ) {
        let tone = parse_tone(v, None);
        let running = tone.is_some_and(ScreenTone::is_running);
        if !running {
            agent_screens.remove(profile);
        } else if agent_screens.contains_key(profile) || agent_screens.len() < MAX_AGENT_SCREENS {
            let next = if v["lease"]["holder"] == "human" {
                super::ScreenTone::Other
            } else {
                super::ScreenTone::Live
            };
            agent_screens.insert(profile.to_owned(), next);
        }
        match tone {
            Some(next) => {
                self.bump_epoch(profile);
                self.insert_tone(profile, next);
            }
            None if self.tones.remove(profile).is_some() => self.bump_epoch(profile),
            None => {}
        }
    }

    pub(super) fn apply_lease(
        &mut self,
        agent_screens: &mut HashMap<String, super::ScreenTone>,
        profile: &str,
        v: &Value,
    ) {
        self.bump_epoch(profile);
        let holder = v["holder"].as_str().or(v["lease"]["holder"].as_str());
        let next_core = if holder == Some("human") {
            super::ScreenTone::Other
        } else {
            super::ScreenTone::Live
        };
        if let Some(slot) = agent_screens.get_mut(profile) {
            *slot = next_core;
            self.insert_tone(profile, ScreenTone::from(next_core));
        } else if let Some(slot) = self.tones.get_mut(profile)
            && slot.is_running()
        {
            *slot = ScreenTone::from(next_core);
        }
    }

    pub(super) fn retain(&mut self, mut keep: impl FnMut(&str) -> bool) {
        self.tones.retain(|k, _| keep(k));
        self.epochs.retain(|k, _| keep(k));
        self.floor_epoch = self.alloc_epoch();
    }
}

impl super::Client {
    /// Forgets the screens of agents no live connection serves.
    pub(super) fn clear_agent_screens(&mut self) {
        let own = self.connection.as_ref().map_or("default", |c| &c.profile);
        let live = |s: &super::agents::Parked, k: &str| {
            s.phase == super::Phase::Online && s.connection.as_ref().is_some_and(|c| c.profile == k)
        };
        let (slot, parked) = (self.slot, &self.parked);
        let keep = |k: &str| k != own && (slot != 0 || parked.values().any(|s| live(s, k)));
        self.agent_screens.retain(|k, _| keep(k));
        self.display_state.retain(keep);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_status_variants_and_boolean_contract() {
        assert_eq!(
            parse_tone(
                &json!({"supported": true, "installed": true, "running": false}),
                None
            ),
            Some(ScreenTone::Off)
        );
        assert_eq!(
            parse_tone(
                &json!({"supported": true, "installed": false, "running": false}),
                None
            ),
            Some(ScreenTone::Missing)
        );
        assert_eq!(
            parse_tone(
                &json!({"supported": false, "installed": false, "running": false}),
                None
            ),
            Some(ScreenTone::Unsupported)
        );
        assert_eq!(
            parse_tone(
                &json!({"running": true, "lease": {"holder": "agent"}}),
                None
            ),
            Some(ScreenTone::Live)
        );
        assert_eq!(
            parse_tone(
                &json!({"running": true, "lease": {"holder": "human", "viewer_id": "v1"}}),
                None
            ),
            Some(ScreenTone::Other)
        );
        assert_eq!(
            parse_tone(
                &json!({"running": true, "lease": {"holder": "human", "viewer_id": "v1"}}),
                Some("v1")
            ),
            Some(ScreenTone::Human)
        );
        for (raw, want) in [
            ("running", ScreenTone::Live),
            ("live", ScreenTone::Live),
            ("stopped", ScreenTone::Off),
            ("off", ScreenTone::Off),
            ("not_installed", ScreenTone::Missing),
            ("missing_packages", ScreenTone::Missing),
            ("unsupported", ScreenTone::Unsupported),
        ] {
            assert_eq!(parse_tone(&json!({"status": raw}), None), Some(want));
        }
        assert_eq!(
            parse_tone(&json!({"running": true, "supported": false}), None),
            Some(ScreenTone::Unsupported)
        );
        assert_eq!(
            parse_tone(&json!({"running": true, "installed": false}), None),
            Some(ScreenTone::Missing)
        );
        assert_eq!(parse_tone(&json!({}), None), None);
    }

    #[test]
    fn apply_status_lease_and_retain_track_epochs_and_off_tone() {
        let mut screens = HashMap::new();
        let mut state = DisplayState::default();
        assert_eq!(state.epoch("default"), 0);
        state.apply_status(&mut screens, "default", &json!({"status": "running"}));
        let e1 = state.epoch("default");
        assert!(e1 > 0 && state.tone("default") == Some(ScreenTone::Live));
        assert_eq!(screens.get("default"), Some(&crate::core::ScreenTone::Live));
        state.apply_lease(
            &mut screens,
            "default",
            &json!({"lease": {"holder": "human"}}),
        );
        let e2 = state.epoch("default");
        assert!(e2 > e1 && state.tone("default") == Some(ScreenTone::Other));
        assert_eq!(
            screens.get("default"),
            Some(&crate::core::ScreenTone::Other)
        );
        state.apply_status(&mut screens, "default", &json!({"status": "stopped"}));
        let e3 = state.epoch("default");
        assert!(e3 > e2 && state.tone("default") == Some(ScreenTone::Off));
        assert!(!screens.contains_key("default"));
        state.apply_status(&mut screens, "beta", &json!({"status": "off"}));
        state.retain(|k| k == "beta");
        assert!(state.tone("default").is_none());
        assert_eq!(state.tone("beta"), Some(ScreenTone::Off));
        assert!(state.epoch("default") > e3);
    }
}
