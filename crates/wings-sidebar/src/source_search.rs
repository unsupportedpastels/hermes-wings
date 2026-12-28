//! Source-id label and alias matching mirroring Desktop's `session-source.ts`
//! (`sessionSourceLabel` / `sessionSourceSearchTerms`).

use super::PreparedQuery;

const SOURCE_LABELS: &[(&str, &str)] = &[
    ("acp", "ACP"),
    ("api_server", "API"),
    ("bluebubbles", "iMessage"),
    ("buzz", "Buzz"),
    ("cli", "CLI"),
    ("codex", "Codex"),
    ("desktop", "Desktop"),
    ("dingtalk", "DingTalk"),
    ("discord", "Discord"),
    ("email", "Email"),
    ("feishu", "Feishu"),
    ("gateway", "Gateway"),
    ("google_chat", "Google Chat"),
    ("googlechat", "Google Chat"),
    ("homeassistant", "Home Assistant"),
    ("irc", "IRC"),
    ("kanban", "Kanban"),
    ("line", "LINE"),
    ("local", "Local"),
    ("matrix", "Matrix"),
    ("mattermost", "Mattermost"),
    ("ntfy", "ntfy"),
    ("oneshot", "One-shot"),
    ("photon", "Photon"),
    ("qqbot", "QQ"),
    ("raft", "Raft"),
    ("signal", "Signal"),
    ("simplex", "SimpleX Chat"),
    ("slack", "Slack"),
    ("sms", "SMS"),
    ("teams", "Microsoft Teams"),
    ("telegram", "Telegram"),
    ("tui", "TUI"),
    ("webhook", "Webhook"),
    ("wecom", "WeCom"),
    ("weixin", "WeChat"),
    ("whatsapp", "WhatsApp"),
    ("whatsapp_cloud", "WhatsApp"),
    ("yuanbao", "Yuanbao"),
];

const SOURCE_ALIASES: &[(&str, &[&str])] = &[
    ("bluebubbles", &["apple messages", "imessage"]),
    ("photon", &["imessage", "messages"]),
    ("cli", &["terminal"]),
    ("desktop", &["app", "gui"]),
    ("local", &["machine"]),
    ("qqbot", &["qq"]),
    ("telegram", &["tg"]),
    ("tui", &["terminal"]),
    ("weixin", &["wechat"]),
    ("whatsapp", &["wa"]),
];

/// Returns `true` when `query` matches `source`'s normalized id, display label
/// (falling back to `_`/`-` collapsed to spaces for unknown ids), or aliases.
pub(super) fn source_matches(source: &str, query: &PreparedQuery<'_>) -> bool {
    let trimmed = source.trim();
    if trimmed.is_empty() {
        return false;
    }
    let id = trimmed.to_lowercase();
    if query.matches(&id) {
        return true;
    }
    if let Some((_, label)) = SOURCE_LABELS.iter().find(|(k, _)| *k == id) {
        if query.matches(label) {
            return true;
        }
    } else {
        let mut fallback = String::with_capacity(id.len());
        let mut pending_space = false;
        for ch in id.chars() {
            if ch == '_' || ch == '-' {
                pending_space = true;
            } else {
                if pending_space {
                    fallback.push(' ');
                    pending_space = false;
                }
                fallback.push(ch);
            }
        }
        if pending_space {
            fallback.push(' ');
        }
        if query.matches(&fallback) {
            return true;
        }
    }
    SOURCE_ALIASES
        .iter()
        .find(|(k, _)| *k == id)
        .is_some_and(|(_, aliases)| aliases.iter().any(|alias| query.matches(alias)))
}
