//! The app's own tips, and what was shown and closed so far (`lib/tips/catalog.ts`,
//! `lib/tips/rotation.ts`, `store/tutorial-lifetime.ts`).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use wings_i18n::generated::strings as s;

use crate::prefs::{
    default_path, load_shared_ui_prefs, load_shared_ui_prefs_from, schedule_shared_ui_prefs_update,
};

pub(super) const ENABLED_KEY: &str = "hermes.desktop.tips.rotation.v1";
pub(super) const NEXT_KEY: &str = "hermes.desktop.tips.next.v1";
const RETIRED_KEY: &str = "hermes.desktop.tips.retired.v1";
const LAST_KEY: &str = "hermes.desktop.tips.last.v1";
const SHOWN_KEY: &str = "hermes.desktop.tips.shownAt.v1";
const TOURS_KEY: &str = "hermes.desktop.tours.v1";
pub(super) const LIFETIME_KEY: &str = "hermes.desktop.tutorials.lifetime.v1";
/// Tips and tours are for someone new to the app: they turn themselves off after a month.
const INTRO_MS: u64 = 30 * 24 * 60 * 60_000;

/// One of the app's own tips.
pub(super) struct Tip {
    pub(super) id: &'static str,
    /// The part of the window it is about. A tip without one on screen is passed over.
    pub(super) target: &'static str,
    pub(super) side: &'static str,
    pub(super) keybind: &'static str,
    pub(super) title: &'static str,
    pub(super) text: &'static str,
}

/// In Desktop's order.
pub(super) const CATALOG: [Tip; 9] = [
    Tip {
        id: "new-session",
        target: "sidebar-nav-new-session",
        side: "right",
        keybind: "session.new",
        title: s::TIPS_ITEMS_NEW_SESSION_TITLE,
        text: s::TIPS_ITEMS_NEW_SESSION_TEXT,
    },
    Tip {
        id: "skills",
        target: "sidebar-nav-capabilities",
        side: "right",
        keybind: "nav.capabilities",
        title: s::TIPS_ITEMS_SKILLS_TITLE,
        text: s::TIPS_ITEMS_SKILLS_TEXT,
    },
    Tip {
        id: "messaging",
        target: "sidebar-nav-messaging",
        side: "right",
        keybind: "nav.messaging",
        title: s::TIPS_ITEMS_MESSAGING_TITLE,
        text: s::TIPS_ITEMS_MESSAGING_TEXT,
    },
    Tip {
        id: "artifacts",
        target: "sidebar-nav-artifacts",
        side: "right",
        keybind: "nav.artifacts",
        title: s::TIPS_ITEMS_ARTIFACTS_TITLE,
        text: s::TIPS_ITEMS_ARTIFACTS_TEXT,
    },
    Tip {
        id: "cron",
        target: "sidebar-nav-cron",
        side: "right",
        keybind: "nav.cron",
        title: s::TIPS_ITEMS_CRON_TITLE,
        text: s::TIPS_ITEMS_CRON_TEXT,
    },
    Tip {
        id: "command-palette",
        target: "sessions-sidebar",
        side: "right",
        keybind: "nav.commandPalette",
        title: s::TIPS_ITEMS_COMMAND_PALETTE_TITLE,
        text: s::TIPS_ITEMS_COMMAND_PALETTE_TEXT,
    },
    Tip {
        id: "profiles",
        target: "profile-rail",
        side: "right",
        keybind: "profile.next",
        title: s::TIPS_ITEMS_PROFILES_TITLE,
        text: s::TIPS_ITEMS_PROFILES_TEXT,
    },
    Tip {
        id: "composer-mentions",
        target: "composer",
        side: "top",
        keybind: "",
        title: s::TIPS_ITEMS_COMPOSER_MENTIONS_TITLE,
        text: s::TIPS_ITEMS_COMPOSER_MENTIONS_TEXT,
    },
    Tip {
        id: "right-pane",
        target: "right-pane-toggle",
        side: "bottom",
        keybind: "view.toggleRightSidebar",
        title: s::TIPS_ITEMS_RIGHT_PANE_TITLE,
        text: s::TIPS_ITEMS_RIGHT_PANE_TEXT,
    },
];

/// Read from disk when it is needed: Settings writes it too.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Ledger {
    pub(super) enabled: bool,
    pub(super) retired: Vec<String>,
    pub(super) last: Option<String>,
    pub(super) next_at: Option<u64>,
    pub(super) shown: BTreeMap<String, u64>,
    started_at: Option<u64>,
    /// The month is over; whoever turns tips on again keeps them.
    expired: bool,
}

impl Ledger {
    pub(super) fn read(path: Option<&PathBuf>) -> Self {
        let prefs = path.map_or_else(load_shared_ui_prefs, |p| load_shared_ui_prefs_from(p));
        let json = |key: &str| {
            let raw = prefs.get(key).map_or("", String::as_str);
            serde_json::from_str::<Value>(raw).unwrap_or(Value::Null)
        };
        let millis = |v: &Value| v.as_f64().filter(|ms| *ms > 0.0).map(|ms| ms as u64);
        let (retired, shown) = (json(RETIRED_KEY), json(SHOWN_KEY));
        let retired = retired.as_array().into_iter().flatten();
        let shown = shown.as_object().into_iter().flatten();
        let lifetime = json(LIFETIME_KEY);
        Self {
            enabled: prefs.get(ENABLED_KEY).is_none_or(|on| on != "false"),
            retired: retired
                .filter_map(|id| id.as_str().map(str::to_owned))
                .collect(),
            last: prefs.get(LAST_KEY).filter(|id| !id.is_empty()).cloned(),
            next_at: millis(&json(NEXT_KEY)),
            shown: shown
                .filter_map(|(id, at)| Some((id.clone(), millis(at)?)))
                .collect(),
            started_at: millis(&lifetime["startedAt"]),
            expired: lifetime["autoDisabled"] == true,
        }
    }

    /// The first tip after the last one that was never shown or closed and is on screen now.
    pub(super) fn next(&self, on_screen: impl Fn(&Tip) -> bool) -> Option<&'static Tip> {
        let last = CATALOG
            .iter()
            .position(|tip| Some(tip.id) == self.last.as_deref());
        let start = last.map_or(0, |at| at + 1);
        let mut walk = CATALOG.iter().cycle().skip(start).take(CATALOG.len());
        walk.find(|tip| {
            let closed = self.retired.iter().any(|id| id == tip.id);
            !closed && !self.shown.contains_key(tip.id) && on_screen(tip)
        })
    }

    pub(super) fn note_shown(&mut self, id: &str, now: u64, path: Option<&PathBuf>) {
        self.shown.insert(id.to_owned(), now);
        let changes = vec![
            (SHOWN_KEY, json!(self.shown).to_string()),
            (LAST_KEY, id.to_owned()),
        ];
        save(path, changes);
    }

    pub(super) fn retire(&mut self, id: &str, path: Option<&PathBuf>) {
        if !self.retired.iter().any(|known| known == id) {
            self.retired.push(id.to_owned());
            save(path, vec![(RETIRED_KEY, json!(self.retired).to_string())]);
        }
    }

    /// Turns tips and tours off once, a month after the app was first used.
    pub(super) fn check_lifetime(&mut self, now: u64, path: Option<&PathBuf>) {
        if self.expired {
            return;
        }
        // Someone with older tips has used the app since the first of them.
        let first = self.shown.values().copied().min();
        let started = self
            .started_at
            .unwrap_or_else(|| first.unwrap_or(now).min(now));
        let over = now.saturating_sub(started) >= INTRO_MS;
        if !over && self.started_at.is_some() {
            return;
        }
        let life = json!({ "autoDisabled": over, "startedAt": started });
        let mut changes = vec![(LIFETIME_KEY, life.to_string())];
        if over {
            changes.push((ENABLED_KEY, "false".to_owned()));
            changes.push((TOURS_KEY, "false".to_owned()));
            self.enabled = false;
        }
        save(path, changes);
    }
}

/// Saves `changes`, keeping whatever else Settings wrote meanwhile.
pub(super) fn save(path: Option<&PathBuf>, changes: Vec<(&str, String)>) {
    let changes = changes.into_iter();
    let changes = changes.map(|(key, value)| (key.to_owned(), Some(value)));
    let changes = changes.collect();
    let own = || (!cfg!(test)).then(default_path).flatten();
    if let Some(path) = path.cloned().or_else(own) {
        // An unsaved ledger only means that a tip may show once more.
        let _ = schedule_shared_ui_prefs_update(&path, &changes);
    }
}

/// An agent's tip has no name but its content (`agentTipId`: 64-bit FNV-1a).
pub(super) fn agent_id(selector: &str, text: &str) -> String {
    let identity = json!([selector, text]).to_string();
    let hash = identity
        .encode_utf16()
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, unit| {
            (hash ^ u64::from(unit)).wrapping_mul(0x0100_0000_01b3)
        });
    format!("agent:{hash:016x}")
}

pub(super) fn now_ms() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0, |since| {
        u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
    })
}
