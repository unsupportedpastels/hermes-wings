//! Cached per-profile slash command and skill catalog metadata for inline composer chips
//! (`desktop-slash-commands.ts`, `slash-refs.ts`, `use-slash-completions.ts`).
//!
//! Kept separate from [`super::slash::Menu`] so dismissing or resetting the completion popup
//! never wipes known commands, skills, or `argument_mode` flags needed for pasted or restored
//! drafts.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Map, Value, json};

use super::slash::{MAX_SLASH_RESULTS, normalize_key};
use super::{Action, Client, Phase};

/// One known slash command or skill entry returned by the gateway catalog or local built-in specs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KnownSlashEntry {
    pub name: String,
    /// `"command"`, `"skill"`, or `"theme"`.
    pub kind: &'static str,
    /// `true` when the command takes arguments (`argument_mode` is `options`, `text`, or `mixed`).
    pub takes_arg: bool,
}

/// Versioned snapshot of known slash entries for one profile.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KnownSlashCatalog {
    pub version: u64,
    pub entries: Vec<KnownSlashEntry>,
}

/// Monotonic version across reconnects and `Client` rebuilds so `ref_catalog::sync_profile`
/// never mistakes a new connection's first catalog (`version == 1`) for the previous one.
fn next_catalog_version() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

#[derive(Clone, Debug, Default)]
pub(in crate::core) struct SlashCatalogStore {
    catalogs: HashMap<(u64, String), KnownSlashCatalog>,
    /// `(slot, profile)` pairs whose warm fetch succeeded or failed on the current auth session.
    attempted: HashSet<(u64, String)>,
}

fn norm_profile(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        "default".to_owned()
    } else {
        trimmed.to_ascii_lowercase()
    }
}

/// Local Desktop commands that declare `argumentMode` (`options`, `text`, or `mixed`) in
/// `desktop-slash-commands.ts` or accept prose (`slash_prose.rs`).
const ARG_TAKING_BUILTINS: &[&str] = &[
    "/background",
    "/backup",
    "/bg",
    "/browser",
    "/btw",
    "/compact",
    "/compress",
    "/cron",
    "/export",
    "/goal",
    "/handoff",
    "/loop",
    "/personality",
    "/pet",
    "/q",
    "/queue",
    "/reasoning",
    "/resume",
    "/rollback",
    "/s",
    "/save",
    "/search",
    "/sessions",
    "/skills",
    "/skin",
    "/steer",
    "/switch",
    "/theme",
    "/timestamps",
    "/title",
    "/ts",
    "/wake",
];

/// Zero-arg Desktop local commands missing from `slash_fallback::BUILTINS`.
const EXTRA_ZERO_ARG_BUILTINS: &[&str] = &[
    "/agents",
    "/branch",
    "/config",
    "/context",
    "/fork",
    "/generate-pet",
    "/hatch",
    "/import",
    "/tasks",
];

/// Returns `true` when `name` is a known Desktop built-in command that takes arguments.
pub fn builtin_takes_arg(name: &str) -> bool {
    let key = normalize_key(name);
    ARG_TAKING_BUILTINS.binary_search(&key.as_str()).is_ok()
        || super::slash_prose::takes_prose(&key)
}

fn catalog_meta_for<'a>(
    commands: &'a Map<String, Value>,
    raw: &str,
    key: &str,
) -> Option<&'a Value> {
    commands
        .get(key)
        .or_else(|| commands.get(raw.trim()))
        .or_else(|| {
            commands
                .iter()
                .find(|(k, _)| normalize_key(k) == key)
                .map(|(_, v)| v)
        })
}

/// Returns `true` when `name` takes arguments according to local specs or `commands.catalog`.
pub(super) fn entry_takes_arg(name: &str, commands: Option<&Map<String, Value>>) -> bool {
    if builtin_takes_arg(name) {
        return true;
    }
    let key = normalize_key(name);
    commands
        .and_then(|map| catalog_meta_for(map, name, &key))
        .and_then(|meta| meta.get("argument_mode"))
        .and_then(Value::as_str)
        .is_some_and(|mode| matches!(mode, "options" | "text" | "mixed"))
}

fn is_unavailable(meta: &Value) -> bool {
    meta.get("desktop")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
}

/// Offline seed of Desktop built-in commands and aliases with their `takes_arg` flags.
pub fn builtin_known_slash() -> Vec<KnownSlashEntry> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut push = |raw: &str| {
        let key = normalize_key(raw);
        if key.len() > 1 && seen.insert(key.clone()) {
            out.push(KnownSlashEntry {
                takes_arg: builtin_takes_arg(&key),
                name: key,
                kind: "command",
            });
        }
    };
    for (name, aliases) in super::slash_fallback::builtin_names() {
        push(name);
        for alias in aliases {
            push(alias);
        }
    }
    for name in EXTRA_ZERO_ARG_BUILTINS {
        push(name);
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// Parses a `commands.catalog` JSON payload into normalized, deduplicated entries.
pub fn parse_known_catalog(value: &Value) -> Vec<KnownSlashEntry> {
    let retired = super::slash::retired_keys(value);
    let commands_map = value.get("commands").and_then(Value::as_object);
    let skills_map = value.get("skills").and_then(Value::as_object);
    let mut unavailable = HashSet::new();
    if let Some(map) = commands_map {
        for (raw, meta) in map {
            if is_unavailable(meta) {
                let key = normalize_key(raw);
                if key.len() > 1 {
                    unavailable.insert(key);
                }
            }
        }
    }
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    let mut push = |raw: &str, kind: &'static str, takes_arg: bool| -> bool {
        if out.len() >= MAX_SLASH_RESULTS {
            return false;
        }
        let key = normalize_key(raw);
        if key.len() <= 1 || retired.contains(&key) || unavailable.contains(&key) {
            return true;
        }
        if seen.insert(key.clone()) {
            out.push(KnownSlashEntry {
                name: key,
                kind,
                takes_arg,
            });
        }
        out.len() < MAX_SLASH_RESULTS
    };

    if let Some(map) = commands_map {
        for (raw, meta) in map {
            if is_unavailable(meta) {
                continue;
            }
            let takes = entry_takes_arg(raw, Some(map));
            if !push(raw, "command", takes) {
                break;
            }
        }
    }

    if let Some(map) = skills_map {
        for raw in map.keys() {
            if !push(raw, "skill", false) {
                break;
            }
        }
    }
    if let Some(arr) = value.get("skills").and_then(Value::as_array) {
        for item in arr {
            if let Some(name) = item.get("name").and_then(Value::as_str)
                && !push(name, "skill", false)
            {
                break;
            }
        }
    }
    if let Some(cats) = value.get("categories").and_then(Value::as_array) {
        for cat in cats {
            if let Some(pairs) = cat.get("pairs").and_then(Value::as_array) {
                for pair in pairs {
                    if let Some(cmd) = pair.get(0).and_then(Value::as_str)
                        && !push(cmd, "command", entry_takes_arg(cmd, commands_map))
                    {
                        break;
                    }
                }
            }
        }
    }
    if let Some(pairs) = value.get("pairs").and_then(Value::as_array) {
        for pair in pairs {
            if let Some(cmd) = pair.get(0).and_then(Value::as_str) {
                let key = normalize_key(cmd);
                let is_skill = skills_map.is_some_and(|m| {
                    m.contains_key(cmd.trim()) || m.contains_key(key.trim_start_matches('/'))
                });
                let kind = if is_skill { "skill" } else { "command" };
                let takes = !is_skill && entry_takes_arg(cmd, commands_map);
                if !push(cmd, kind, takes) {
                    break;
                }
            }
        }
    }
    if let Some(plugins) = value.get("plugin_commands").and_then(Value::as_object) {
        for raw in plugins.keys() {
            if !push(raw, "command", entry_takes_arg(raw, commands_map)) {
                break;
            }
        }
    }
    for entry in builtin_known_slash() {
        if !push(&entry.name, entry.kind, entry.takes_arg) {
            break;
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

impl SlashCatalogStore {
    pub(in crate::core) fn clear(&mut self) {
        self.catalogs.clear();
        self.attempted.clear();
    }

    fn is_settled(&self, key: &(u64, String)) -> bool {
        self.attempted.contains(key)
            || self
                .catalogs
                .get(key)
                .is_some_and(|cat| !cat.entries.is_empty())
    }

    fn mark_attempted(&mut self, slot: u64, profile: String) {
        self.attempted.insert((slot, profile));
    }

    fn record(&mut self, slot: u64, profile: String, entries: Vec<KnownSlashEntry>) {
        let key = (slot, profile);
        self.attempted.insert(key.clone());
        if let Some(existing) = self.catalogs.get_mut(&key) {
            if existing.entries == entries {
                return;
            }
            existing.version = next_catalog_version();
            existing.entries = entries;
        } else {
            self.catalogs.insert(
                key,
                KnownSlashCatalog {
                    version: next_catalog_version(),
                    entries,
                },
            );
        }
    }
}

impl Client {
    /// Returns the cached slash-command and skill catalog for `profile` on the active slot.
    pub fn known_slash(&self, profile: &str) -> Option<&KnownSlashCatalog> {
        self.slash_catalogs
            .catalogs
            .get(&(self.slot, norm_profile(profile)))
    }

    /// Requests `commands.catalog` once per `(slot, profile)` when online so pasted or
    /// restored drafts know valid commands, skills, and `argument_mode` before `/` is typed.
    /// Keyed by connection `slot` (not per-tab `binding`) so tab switches, `session.create`,
    /// `session.resume`, and two-window polls never send duplicate requests.
    pub fn warm_slash_catalog(&mut self) {
        if self.phase != Phase::Online || self.retry {
            return;
        }
        let key = (self.slot, norm_profile(self.profile()));
        if self.slash_catalogs.is_settled(&key) {
            return;
        }
        let in_flight = self.pending.values().any(|p| {
            matches!(
                &p.action,
                Action::SlashCatalog(slot, target) if *slot == key.0 && target == &key.1
            )
        });
        if in_flight {
            return;
        }
        self.rpc(
            Action::SlashCatalog(key.0, key.1),
            "commands.catalog",
            json!({}),
        );
    }

    pub(super) fn fail_slash_catalog(&mut self, slot: u64, profile: &str) {
        if self.slot == slot {
            self.slash_catalogs
                .mark_attempted(slot, norm_profile(profile));
        }
    }

    pub(super) fn record_slash_catalog(&mut self, profile: &str, value: &Value) {
        let entries = parse_known_catalog(value);
        self.slash_catalogs
            .record(self.slot, norm_profile(profile), entries);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::slash::tests::online_client;
    use crate::core::{Command, Event};

    #[test]
    fn builtin_takes_arg_matches_desktop_specs() {
        assert!(ARG_TAKING_BUILTINS.windows(2).all(|w| w[0] < w[1]));
        for arg in [
            "/goal",
            "/skin",
            "/title",
            "/btw",
            "/compress",
            "/steer",
            "/queue",
            "/resume",
            "/reasoning",
            "/TS",
            "/background",
        ] {
            assert!(builtin_takes_arg(arg), "expected takes_arg=true for {arg}");
        }
        for zero in [
            "/help", "/new", "/reset", "/clear", "/status", "/stop", "/undo", "/retry", "/journey",
            "/yolo", "/branch", "/agents", "/config",
        ] {
            assert!(
                !builtin_takes_arg(zero),
                "expected takes_arg=false for {zero}"
            );
        }
    }

    #[test]
    fn parse_known_catalog_reads_argument_mode_skills_unavailable_and_retired() {
        let payload = json!({
            "commands": {
                "/goal": { "argument_mode": "mixed", "desktop": null },
                "/custom-opt": { "argument_mode": "options", "desktop": null },
                "/custom-zero": { "argument_mode": null, "desktop": null },
                "/logs": { "argument_mode": null, "desktop": "terminal" },
                "/old-cmd": { "argument_mode": null, "desktop": null }
            },
            "skills": {
                "deploy": { "usage": 3, "origin": "local" }
            },
            "retired": {
                "/old-cmd": "Use /new instead"
            }
        });
        let entries = parse_known_catalog(&payload);
        let find = |n: &str| entries.iter().find(|e| e.name == n);
        assert_eq!(
            find("/goal").map(|e| (e.kind, e.takes_arg)),
            Some(("command", true))
        );
        assert_eq!(
            find("/custom-opt").map(|e| (e.kind, e.takes_arg)),
            Some(("command", true))
        );
        assert_eq!(
            find("/custom-zero").map(|e| (e.kind, e.takes_arg)),
            Some(("command", false))
        );
        assert_eq!(
            find("/deploy").map(|e| (e.kind, e.takes_arg)),
            Some(("skill", false))
        );
        assert!(
            find("/logs").is_none(),
            "unavailable command must be excluded"
        );
        assert!(
            find("/old-cmd").is_none(),
            "retired command must be excluded"
        );
        assert!(find("/help").is_some(), "builtins remain available");
    }

    #[test]
    fn warm_slash_catalog_fetches_once_and_survives_reset_slash() {
        let (mut c, mut rx) = online_client(true);
        c.warm_slash_catalog();
        c.warm_slash_catalog(); // deduped while in flight
        let (id, method) = match rx.try_recv().unwrap() {
            Command::Rpc { id, method, .. } => (id, method),
            _ => panic!("unexpected command"),
        };
        assert_eq!(method, "commands.catalog");
        assert!(
            rx.try_recv().is_err(),
            "second warm must not send duplicate RPC"
        );

        c.event(Event::Result {
            id,
            result: Ok(json!({
                "commands": { "/review": { "argument_mode": "text", "desktop": null } },
                "skills": { "ship": { "usage": 1 } }
            })),
        });
        let v1 = c.known_slash(c.profile()).expect("cached").version;
        assert!(
            c.known_slash(c.profile())
                .unwrap()
                .entries
                .iter()
                .any(|e| e.name == "/ship" && e.kind == "skill")
        );

        // Dismissing/resetting the slash popup must keep the cached catalog intact.
        c.draft = "/".into();
        c.reset_slash();
        c.dismiss_slash();
        assert_eq!(c.known_slash(c.profile()).unwrap().version, v1);

        // Calling warm again on the same binding is a no-op.
        c.warm_slash_catalog();
        assert!(rx.try_recv().is_err());

        // Slash `/` completion also updates the cached catalog and propagates takes_arg on Suggestion.
        c.reset_slash();
        c.draft = "/".into();
        c.complete_slash();
        let id2 = match rx.try_recv().unwrap() {
            Command::Rpc { id, .. } => id,
            _ => panic!("unexpected command"),
        };
        c.event(Event::Result {
            id: id2,
            result: Ok(json!({
                "commands": { "/goal": { "argument_mode": "mixed" }, "/help": { "argument_mode": null } },
                "pairs": [["/goal", "Set goal"], ["/help", "Show help"]],
                "skills": {}
            })),
        });
        let goal = c.slash.rows.iter().find(|r| r.insert == "/goal").unwrap();
        let help = c.slash.rows.iter().find(|r| r.insert == "/help").unwrap();
        assert!(goal.takes_arg && !help.takes_arg);
    }

    #[test]
    fn warm_slash_catalog_survives_binding_changes_stops_on_error_and_advances_across_reconnect() {
        let (mut c, mut rx) = online_client(true);
        c.binding = 10;
        c.warm_slash_catalog();
        let id = match rx.try_recv().unwrap() {
            Command::Rpc { id, method, .. } => {
                assert_eq!(method, "commands.catalog");
                id
            }
            _ => panic!("unexpected command"),
        };
        c.event(Event::Result {
            id,
            result: Ok(json!({ "skills": { "ship": {} } })),
        });
        let v1 = c.known_slash(c.profile()).unwrap().version;

        // Switching tabs / binding (or two windows polling with different pinned tabs) must send 0 RPCs.
        for b in [20, 30, 10, 40, 20] {
            c.binding = b;
            c.warm_slash_catalog();
        }
        assert!(
            rx.try_recv().is_err(),
            "tab/window binding swaps must not re-fetch commands.catalog"
        );

        // Reauthenticate clears settled state; an RPC error marks the slot attempted and does not spam.
        c.reauthenticate("tok2".into());
        while rx.try_recv().is_ok() {}
        c.phase = Phase::Online;
        c.retry = false;
        c.warm_slash_catalog();
        let id_err = match rx.try_recv().unwrap() {
            Command::Rpc { id, method, .. } => {
                assert_eq!(method, "commands.catalog");
                id
            }
            _ => panic!("unexpected command"),
        };
        c.event(Event::Result {
            id: id_err,
            result: Err("method not found".into()),
        });
        c.warm_slash_catalog();
        c.warm_slash_catalog();
        assert!(
            rx.try_recv().is_err(),
            "failed commands.catalog must not retry on every poll tick"
        );

        // Reconnect / fresh Client receives a strictly newer version so ref_catalog updates.
        let (mut c2, mut rx2) = online_client(true);
        c2.warm_slash_catalog();
        let id2 = match rx2.try_recv().unwrap() {
            Command::Rpc { id, .. } => id,
            _ => panic!("unexpected command"),
        };
        c2.event(Event::Result {
            id: id2,
            result: Ok(json!({ "skills": { "deploy": {} } })),
        });
        let v2 = c2.known_slash(c2.profile()).unwrap().version;
        assert!(
            v2 > v1,
            "expected monotonic version across clients: {v2} > {v1}"
        );
    }
}
