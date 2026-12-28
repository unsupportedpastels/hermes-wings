//! Built-in slash-command fallback rows for gateways that omit or reject `commands.catalog`
//! / `complete.slash` (feel audit row 19).
//!
//! Only used when the gateway returned an error or an empty list for a command-name token
//! (no whitespace). Primary names match by case-insensitive prefix; aliases surface only on
//! exact match, matching Desktop's `desktop-slash-commands.ts` `isDesktopSlashSuggestion`.

use super::slash::{MAX_SLASH_PREFIX_BYTES, Suggestion};

struct BuiltinSpec {
    name: &'static str,
    aliases: &'static [&'static str],
    detail: &'static str,
    opens_palette: bool,
}

const BUILTINS: &[BuiltinSpec] = &[
    BuiltinSpec {
        name: "/new",
        aliases: &["/reset", "/clear"],
        detail: "Start a new chat",
        opens_palette: false,
    },
    BuiltinSpec {
        name: "/model",
        aliases: &[],
        detail: "Switch the active model",
        opens_palette: true,
    },
    BuiltinSpec {
        name: "/resume",
        aliases: &["/sessions", "/switch"],
        detail: "Resume an earlier chat",
        opens_palette: true,
    },
    BuiltinSpec {
        name: "/palette",
        aliases: &[],
        detail: "Open the command palette",
        opens_palette: true,
    },
    BuiltinSpec {
        name: "/journey",
        aliases: &["/learning", "/memory-graph"],
        detail: "Open the memory graph — skills + memories over time",
        opens_palette: false,
    },
    BuiltinSpec {
        name: "/help",
        aliases: &[],
        detail: "List available commands",
        opens_palette: false,
    },
    BuiltinSpec {
        name: "/status",
        aliases: &[],
        detail: "Show session status",
        opens_palette: false,
    },
    BuiltinSpec {
        name: "/stop",
        aliases: &[],
        detail: "Stop the active turn",
        opens_palette: false,
    },
    BuiltinSpec {
        name: "/steer",
        aliases: &["/s"],
        detail: "Steer the active turn after the next tool call",
        opens_palette: false,
    },
    BuiltinSpec {
        name: "/queue",
        aliases: &["/q"],
        detail: "Queue a follow-up message",
        opens_palette: false,
    },
    BuiltinSpec {
        name: "/btw",
        aliases: &[],
        detail: "Ask a side question without interrupting the chat",
        opens_palette: false,
    },
    BuiltinSpec {
        name: "/background",
        aliases: &["/bg"],
        detail: "Run a prompt in a separate background session",
        opens_palette: false,
    },
    BuiltinSpec {
        name: "/compress",
        aliases: &["/compact"],
        detail: "Compress the conversation context",
        opens_palette: false,
    },
    BuiltinSpec {
        name: "/title",
        aliases: &[],
        detail: "Rename the current chat",
        opens_palette: false,
    },
    BuiltinSpec {
        name: "/skin",
        aliases: &[],
        detail: "Change the desktop theme",
        opens_palette: false,
    },
    BuiltinSpec {
        name: "/undo",
        aliases: &["/rollback"],
        detail: "Undo the last turn",
        opens_palette: false,
    },
    BuiltinSpec {
        name: "/retry",
        aliases: &[],
        detail: "Retry the last assistant reply",
        opens_palette: false,
    },
    BuiltinSpec {
        name: "/profile",
        aliases: &[],
        detail: "Show or switch the active agent profile",
        opens_palette: false,
    },
    BuiltinSpec {
        name: "/wake",
        aliases: &[],
        detail: "Control wake-word listening",
        opens_palette: false,
    },
    BuiltinSpec {
        name: "/yolo",
        aliases: &[],
        detail: "Toggle automatic tool approvals",
        opens_palette: false,
    },
    BuiltinSpec {
        name: "/timestamps",
        aliases: &[],
        detail: "Toggle message timestamps",
        opens_palette: false,
    },
    BuiltinSpec {
        name: "/handoff",
        aliases: &[],
        detail: "Hand off the conversation to another platform",
        opens_palette: false,
    },
    BuiltinSpec {
        name: "/copy",
        aliases: &[],
        detail: "Copy the last assistant response",
        opens_palette: false,
    },
    BuiltinSpec {
        name: "/history",
        aliases: &[],
        detail: "Show conversation history summary",
        opens_palette: false,
    },
    BuiltinSpec {
        name: "/reasoning",
        aliases: &[],
        detail: "Set reasoning effort",
        opens_palette: false,
    },
    BuiltinSpec {
        name: "/usage",
        aliases: &[],
        detail: "Show token and cost usage",
        opens_palette: false,
    },
    BuiltinSpec {
        name: "/skills",
        aliases: &[],
        detail: "List or manage skills",
        opens_palette: false,
    },
    BuiltinSpec {
        name: "/insights",
        aliases: &[],
        detail: "Show session insights",
        opens_palette: false,
    },
    BuiltinSpec {
        name: "/personality",
        aliases: &[],
        detail: "Switch assistant personality",
        opens_palette: false,
    },
    BuiltinSpec {
        name: "/search",
        aliases: &[],
        detail: "Search past conversations",
        opens_palette: false,
    },
    BuiltinSpec {
        name: "/cron",
        aliases: &[],
        detail: "Manage scheduled tasks",
        opens_palette: false,
    },
];

/// Iterates built-in command names and their aliases.
pub(super) fn builtin_names() -> impl Iterator<Item = (&'static str, &'static [&'static str])> {
    BUILTINS.iter().map(|spec| (spec.name, spec.aliases))
}

/// Populates `rows` with matching built-in commands when `rows` is empty and `draft` is a
/// single command-name token (starts with `/`, no whitespace, within `MAX_SLASH_PREFIX_BYTES`).
pub(super) fn apply(draft: &str, rows: &mut Vec<Suggestion>) {
    if !rows.is_empty()
        || !draft.starts_with('/')
        || draft.len() > MAX_SLASH_PREFIX_BYTES
        || draft.chars().any(char::is_whitespace)
    {
        return;
    }
    let query = draft.to_ascii_lowercase();
    for spec in BUILTINS {
        let matched = if spec.name.starts_with(&query) {
            Some(spec.name)
        } else {
            spec.aliases
                .iter()
                .copied()
                .find(|alias| *alias == query.as_str())
        };
        if let Some(cmd) = matched {
            rows.push(Suggestion {
                insert: cmd.to_owned(),
                label: cmd.to_owned(),
                detail: spec.detail.to_owned(),
                group: "Commands",
                kind: "command",
                opens_palette: spec.opens_palette,
                takes_arg: super::slash_catalog::builtin_takes_arg(cmd),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::slash::tests::online_client;
    use serde_json::json;

    #[test]
    fn fallback_populates_builtins_when_gateway_omits_or_fails_catalog() {
        let (mut c, _rx) = online_client(true);
        c.draft = "/".into();
        c.complete_slash();
        c.slash_result(None);
        assert!(c.slash.rows.len() == BUILTINS.len());
        assert!(c.slash.rows.iter().any(|r| r.insert == "/model"));
        assert!(c.slash.rows.iter().any(|r| r.insert == "/journey"));
        assert!(!c.slash.rows.iter().any(|r| r.insert == "/reset"));
        assert!(c.slash.message.is_empty());

        c.draft = "/mod".into();
        c.complete_slash();
        c.slash_result(Some(&json!({"items": []})));
        assert_eq!(
            c.slash
                .rows
                .iter()
                .map(|r| r.insert.as_str())
                .collect::<Vec<_>>(),
            vec!["/model"]
        );

        // Exact alias unlocks on full match, not partial prefix.
        c.draft = "/mem".into();
        c.complete_slash();
        c.slash_result(None);
        assert!(c.slash.rows.is_empty());
        c.draft = "/memory-graph".into();
        c.complete_slash();
        c.slash_result(None);
        assert_eq!(c.slash.rows.len(), 1);
        assert_eq!(c.slash.rows[0].insert, "/memory-graph");

        // Argument completion stays untouched.
        c.draft = "/model ".into();
        c.complete_slash();
        c.slash_result(None);
        assert!(c.slash.rows.is_empty());

        // Non-empty gateway response is preserved verbatim.
        c.draft = "/".into();
        c.complete_slash();
        c.slash_result(Some(&json!({"pairs": [["/custom", "From server"]]})));
        assert_eq!(c.slash.rows.len(), 1);
        assert_eq!(c.slash.rows[0].insert, "/custom");
    }
}
