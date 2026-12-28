//! Agent menu copy that names an agent, and labels Desktop writes in place.

use crate::generated::function_signature;

/// `portal-bot-agent-items.tsx`: these three are plain text there, not catalog entries.
pub const OPEN_IN_NEW_TAB: &str = "Open in new tab";
pub const OPEN_RECENT_SESSION: &str = "Open recent session";
pub const ACTIVITY_NOTIFICATIONS: &str = "Activity notifications";
/// `recent-session.ts`.
pub const OPEN_RECENT_FAILED: &str = "Could not open the recent session";
/// `roster-actions.ts`, `notifyActivity`.
pub const ACTIVITY_BODY: &str = "Open the chat to see it.";
const ACTIVITY_TITLE: &str = "{name} has new activity";

fn named(key: &str, name: &str) -> String {
    let template = function_signature(key)
        .and_then(|s| s.split_once("=> "))
        .map_or("{name}", |(_, body)| body);
    template.replace("{name}", name)
}

pub fn pinned(name: &str) -> String {
    named("bots.bot.pinnedToast", name)
}

pub fn unpinned(name: &str) -> String {
    named("bots.bot.unpinnedToast", name)
}

pub fn open_chat_failed(name: &str) -> String {
    let template = function_signature("bots.bot.openChatFailedTitle")
        .and_then(|s| s.split_once("=> "))
        .map_or("{botName}", |(_, body)| body);
    template.replace("{botName}", name)
}

pub fn screen_auto_open(name: &str, on: bool) -> String {
    let key = if on {
        "bots.screen.autoOpenOnToast"
    } else {
        "bots.screen.autoOpenOffToast"
    };
    named(key, name)
}

pub fn new_activity(name: &str) -> String {
    ACTIVITY_TITLE.replace("{name}", name)
}

fn filled(key: &str, fallback: &str, names: &[(&str, &str)]) -> String {
    let template = function_signature(key).and_then(|s| s.split_once("=> "));
    let mut text = template.map_or(fallback, |(_, body)| body).to_owned();
    for (name, value) in names {
        text = text.replace(&format!("{{{name}}}"), value);
    }
    text
}

/// `bots.bot.groupsMenu`.
pub fn groups_menu(groups: &[String]) -> String {
    format!("Groups: {}…", groups.join(", "))
}

pub fn group_changed(bot: &str, group: &str, joined: bool) -> String {
    let (key, fallback) = if joined {
        ("bots.group.memberAdded", "{bot} added to “{group}”")
    } else {
        ("bots.group.memberRemoved", "{bot} removed from “{group}”")
    };
    filled(key, fallback, &[("bot", bot), ("group", group)])
}

pub fn groups_offline(connection: &str, bot: &str) -> String {
    let fallback = "{connection} is offline — reconnect to change {bot}’s groups.";
    let names = [("connection", connection), ("bot", bot)];
    filled("bots.crossGateway.groupsOffline", fallback, &names)
}

pub const ROLLUP_NEEDS_YOU: (&str, &str) = ("sidebar.row.rollupNeedsYou", "{count} needs you");
pub const ROLLUP_WORKING: (&str, &str) = ("sidebar.row.rollupWorking", "{count} working");
pub const ROLLUP_RUNNING: (&str, &str) = ("sidebar.row.rollupRunning", "{count} running");

/// How many chats of a folded project do what `kind` (`ROLLUP_*`) says.
pub fn rollup(kind: (&str, &str), count: usize) -> String {
    filled(kind.0, kind.1, &[("count", &count.to_string())])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_fill_desktop_templates() {
        assert_eq!(pinned("Ada"), "Ada pinned to top");
        assert_eq!(unpinned("Ada"), "Ada unpinned");
        assert_eq!(
            screen_auto_open("Ada", true),
            "Ada’s Screen opens when it starts using its desktop"
        );
        assert_eq!(
            screen_auto_open("Ada", false),
            "Ada’s Screen stays closed until you open it"
        );
        assert_eq!(open_chat_failed("Ada"), "Could not open Ada’s chat");
        assert_eq!(new_activity("Ada"), "Ada has new activity");
        assert_eq!(group_changed("Ada", "Ops", true), "Ada added to “Ops”");
        assert_eq!(group_changed("Ada", "Ops", false), "Ada removed from “Ops”");
        assert_eq!(groups_menu(&["A".into(), "B".into()]), "Groups: A, B…");
        let offline = "Mini is offline — reconnect to change Ada’s groups.";
        assert_eq!(groups_offline("Mini", "Ada"), offline);
    }
}
