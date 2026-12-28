//! Rows made from the typed text itself: a folder path, and the new name of a place someone still
//! looks for by its old one (`old-name-rows.ts`).

use wings_icons::generated::Icon;

use super::rows::{ON_TYPED, row};
use super::*;
use crate::workspace_actions::session_actions::project_crud::open_terminal_glue;

/// Shorter starts of a word match too much.
const MIN_PREFIX: usize = 3;

struct OldName {
    classic: &'static str,
    words: &'static [&'static str],
    now: &'static str,
    icon: Icon,
    what: &'static str,
}

/// `OLD_NAME_ALIASES`. `what` is the id of the row that opens the place.
const OLD_NAMES: [OldName; 5] = [
    OldName {
        classic: "Sessions",
        words: &["sessions", "session"],
        now: s::SIMPLIFIED_AGENTS_CHATS,
        icon: Icon::Chats,
        what: "palette:chats",
    },
    OldName {
        classic: "Profiles",
        words: &["profiles", "profile"],
        now: s::PROFILES_TITLE,
        icon: Icon::Robot,
        what: "palette:action:nav.profiles",
    },
    OldName {
        classic: "Artifacts",
        words: &["artifacts", "artifact"],
        now: s::SIMPLIFIED_AGENTS_LIBRARY,
        icon: Icon::Files,
        what: "palette:action:nav.artifacts",
    },
    OldName {
        classic: "Cron jobs",
        words: &[
            "cron",
            "cron jobs",
            "cron job",
            "crons",
            "scheduled jobs",
            "scheduled job",
        ],
        now: s::CRON_TITLE,
        icon: Icon::Clock,
        what: "palette:action:nav.cron",
    },
    OldName {
        classic: "Gateways",
        words: &["gateways", "gateway"],
        now: s::REDESIGN_SETTINGS_NAVIGATION_GATEWAYS,
        icon: Icon::Server,
        what: "palette:go:/settings?tab=gateway",
    },
];

/// `matchOldName`: a whole word anywhere beats the start of an earlier one.
fn old_name(query: &str) -> Option<&'static OldName> {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    let needle = words.join(" ");
    if needle.chars().count() < MIN_PREFIX {
        return None;
    }
    let whole = OLD_NAMES
        .iter()
        .find(|o| o.words.contains(&needle.as_str()));
    whole.or_else(|| {
        let starts = |o: &&OldName| o.words.iter().any(|w| w.starts_with(&needle));
        OLD_NAMES.iter().find(starts)
    })
}

/// `FOLDER_PATH_RE`: an absolute path, or one on a Windows drive.
fn is_folder_path(text: &str) -> bool {
    let bytes = text.as_bytes();
    let unix = bytes.first() == Some(&b'/') && bytes.len() > 1;
    let drive = bytes.len() > 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'/' | b'\\');
    unix || drive
}

/// Replaces the rows of the last search with those of this one.
pub(super) fn sync(ws: &mut Ws) {
    let query = ws.shell.command_query.trim().to_owned();
    let local = open_terminal_glue::is_local_connection(ws);
    let commands = &mut ws.shell.commands;
    commands.retain(|c| !c.id.ends_with(ON_TYPED));
    if let Some(old) = old_name(&query)
        && let Some(what) = parse(old.what)
    {
        let mut item = row("", &what, old.now, old.icon, old.words);
        item.category = None;
        item.action = None;
        item.keywords.push(old.classic.to_owned());
        item.description = Some(text::formerly(old.classic));
        item.id.push_str(ON_TYPED);
        commands.insert(0, item);
    }
    if local && is_folder_path(&query) {
        let what = Row::Folder(query.clone());
        let label = text::open_folder_at(&query);
        let words = ["open", "folder", "project", query.as_str()];
        let mut item = row("", &what, label, Icon::Folder, &words);
        item.category = None;
        item.id.push_str(ON_TYPED);
        commands.push(item);
    }
}

#[cfg(test)]
#[path = "typed_tests.rs"]
mod tests;
