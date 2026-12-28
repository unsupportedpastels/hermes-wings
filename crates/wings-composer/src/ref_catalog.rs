//! Versioned per-profile registry of known slash commands, skills, and themes for inline
//! composer chips (`slash-refs.ts`, `desktop-slash-commands.ts`).
//!
//! Mirrors [`crate::session_titles`]: reads lock briefly only when text contains `'/'`, and
//! [`version`] is a single atomic load that advances only when the active profile or its map
//! changes.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use wings_protocol::core::slash_catalog::{KnownSlashEntry, builtin_known_slash};

const MAX_ENTRIES_PER_PROFILE: usize = 2_000;

/// Semantic kind of a known slash token.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SlashKind {
    Command,
    Skill,
    Theme,
}

/// Cached metadata for one normalized slash token.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SlashMeta {
    pub kind: SlashKind,
    pub takes_arg: bool,
}

#[derive(Default)]
struct ProfileEntry {
    protocol_version: u64,
    map: HashMap<String, SlashMeta>,
}

struct Registry {
    active_profile: String,
    profiles: HashMap<String, ProfileEntry>,
    builtins: HashMap<String, SlashMeta>,
}

struct Catalog {
    version: AtomicU64,
    registry: Mutex<Registry>,
}

impl Catalog {
    fn new() -> Self {
        Self {
            version: AtomicU64::new(1),
            registry: Mutex::new(Registry {
                active_profile: "default".to_owned(),
                profiles: HashMap::new(),
                builtins: build_map(&builtin_known_slash()),
            }),
        }
    }
}

fn norm_profile(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        "default".to_owned()
    } else {
        trimmed.to_ascii_lowercase()
    }
}

fn normalize_token(raw: &str) -> String {
    let trimmed = raw.trim();
    let head = trimmed.split_whitespace().next().unwrap_or_default();
    if head.is_empty() {
        return String::new();
    }
    let body = head.strip_prefix('/').unwrap_or(head);
    let mut out = String::with_capacity(body.len() + 1);
    out.push('/');
    for ch in body.chars() {
        if ch == '_' {
            out.push('-');
        } else {
            out.extend(ch.to_lowercase());
        }
    }
    out
}

fn kind_from_str(raw: &str) -> SlashKind {
    match raw {
        "skill" => SlashKind::Skill,
        "theme" => SlashKind::Theme,
        _ => SlashKind::Command,
    }
}

fn build_map(entries: &[KnownSlashEntry]) -> HashMap<String, SlashMeta> {
    let mut map = HashMap::with_capacity(entries.len().min(MAX_ENTRIES_PER_PROFILE));
    for entry in entries.iter().take(MAX_ENTRIES_PER_PROFILE) {
        let key = normalize_token(&entry.name);
        if key.len() > 1 {
            map.insert(
                key,
                SlashMeta {
                    kind: kind_from_str(entry.kind),
                    takes_arg: entry.takes_arg,
                },
            );
        }
    }
    map
}

#[cfg(not(test))]
fn catalog() -> &'static Catalog {
    static CATALOG: OnceLock<Catalog> = OnceLock::new();
    CATALOG.get_or_init(Catalog::new)
}

/// Tests run side by side in one process, so each thread has a catalog of its own.
#[cfg(test)]
fn catalog() -> &'static Catalog {
    thread_local! {
        static CATALOG: OnceLock<&'static Catalog> = const { OnceLock::new() };
    }
    CATALOG.with(|c| *c.get_or_init(|| Box::leak(Box::new(Catalog::new()))))
}

fn registry() -> &'static Mutex<Registry> {
    &catalog().registry
}

fn bump_version() {
    catalog().version.fetch_add(1, Ordering::AcqRel);
}

/// Monotonic version of the active profile's slash catalog.
pub fn version() -> u64 {
    catalog().version.load(Ordering::Acquire)
}

/// Switches the active profile used by [`lookup_chippable`].
pub fn set_active_profile(profile: &str) {
    let key = norm_profile(profile);
    let mut reg = registry().lock().unwrap_or_else(|e| e.into_inner());
    if reg.active_profile != key {
        reg.active_profile = key;
        bump_version();
    }
}

/// Stores a gateway slash catalog snapshot for `profile` without clearing other profiles.
pub fn sync_profile(profile: &str, protocol_version: u64, entries: &[KnownSlashEntry]) {
    let key = norm_profile(profile);
    let mut reg = registry().lock().unwrap_or_else(|e| e.into_inner());
    if reg
        .profiles
        .get(&key)
        .is_some_and(|existing| existing.protocol_version == protocol_version)
    {
        return;
    }
    let next = build_map(entries);
    let is_active = reg.active_profile == key;
    let changed = reg
        .profiles
        .get(&key)
        .is_none_or(|existing| existing.map != next);
    reg.profiles.insert(
        key,
        ProfileEntry {
            protocol_version,
            map: next,
        },
    );
    if is_active && changed {
        bump_version();
    }
}

/// Returns the [`SlashKind`] when `token` should hydrate into an inline chip (`slash-refs.ts`).
///
/// Arg-taking commands and unknown commands return `None`. Mid-sentence tokens (`!invocation`)
/// chip only when they resolve to [`SlashKind::Skill`].
pub fn lookup_chippable(token: &str, invocation: bool) -> Option<SlashKind> {
    let key = normalize_token(token);
    if key.len() <= 1 {
        return None;
    }
    let reg = registry().lock().unwrap_or_else(|e| e.into_inner());
    let map = reg
        .profiles
        .get(&reg.active_profile)
        .map_or(&reg.builtins, |entry| &entry.map);
    let meta = map.get(&key)?;
    if meta.takes_arg {
        return None;
    }
    if invocation || meta.kind == SlashKind::Skill {
        Some(meta.kind)
    } else {
        None
    }
}

/// Clears synced profiles and resets active profile to `"default"` (for isolated tests).
#[cfg(test)]
pub fn reset_for_tests() {
    let mut reg = registry().lock().unwrap_or_else(|e| e.into_inner());
    reg.active_profile = "default".to_owned();
    reg.profiles.clear();
    bump_version();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, kind: &'static str, takes_arg: bool) -> KnownSlashEntry {
        KnownSlashEntry {
            name: name.to_owned(),
            kind,
            takes_arg,
        }
    }

    #[test]
    fn profile_isolation_and_chippable_rules() {
        reset_for_tests();
        // Built-in seed works offline: zero-arg /help chips as invocation, not mid-sentence.
        assert_eq!(lookup_chippable("/help", true), Some(SlashKind::Command));
        assert_eq!(lookup_chippable("/help", false), None);
        assert_eq!(lookup_chippable("/goal", true), None);
        assert_eq!(lookup_chippable("/title", true), None);
        assert_eq!(lookup_chippable("/nonexistent", true), None);

        // Syncing profile "work" with private skill /deploy does not leak to "default".
        let v0 = version();
        sync_profile(
            "work",
            1,
            &[
                entry("/deploy", "skill", false),
                entry("/custom-arg", "command", true),
            ],
        );
        assert_eq!(version(), v0, "inactive profile sync must not bump version");
        assert_eq!(lookup_chippable("/deploy", true), None);

        set_active_profile("work");
        let v1 = version();
        assert!(v1 > v0);
        assert_eq!(lookup_chippable("/deploy", true), Some(SlashKind::Skill));
        assert_eq!(lookup_chippable("/deploy", false), Some(SlashKind::Skill));
        assert_eq!(lookup_chippable("/custom-arg", true), None);

        // Duplicate protocol_version is a no-op.
        sync_profile("work", 1, &[entry("/deploy", "skill", false)]);
        assert_eq!(version(), v1);

        // Switching back hides /deploy again.
        set_active_profile("default");
        assert_eq!(lookup_chippable("/deploy", false), None);
        reset_for_tests();
    }
}
