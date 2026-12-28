//! Desktop copy by key, with its placeholders filled in.

use crate::generated::{function_signature, get, strings};

/// Templates the generator gets wrong: where Desktop nests a condition, or where it reads the
/// arguments as the text. Each `[...]` part is kept only when the placeholder in it is set.
///
/// Sources: `i18n/en_error_codes.ts`, `i18n/en.ts`, `i18n/en_billing.ts`,
/// `i18n/en_catalog_install.ts`. The launch lines are here because the generator drops them.
const CONDITIONAL: &[(&str, &str)] = &[
    (
        "assistant.thread.errorCodes.context_overflow.body",
        "The conversation no longer fits ${possessive || \"the model's\"} context window. Compress it to keep going.",
    ),
    (
        "assistant.thread.errorSwitchToModel",
        "Switch to {model}[ ({note})]",
    ),
    (
        "freePlanLimit.body",
        "[Your free usage resets at {time}. ]Plans start at $20/month with included usage on any model and Hermes in the cloud that keeps working when your computer is off.",
    ),
    (
        "freePlanLimit.status",
        "Free limit reached[ \u{b7} Resets at {time}]",
    ),
    (
        "rightSidebar.terminalDropTooLarge",
        "Each file can be up to {limit}. Not uploaded: {names}",
    ),
    (
        "rightSidebar.terminalDropControl",
        "These names hold control characters the shell would act on as keys: {paths}",
    ),
    (
        "rightSidebar.terminalDropUnquotable",
        "No safe way to type these names in {shell}: {paths}",
    ),
    ("preview.saveFailed", "Couldn't save: {message}"),
    ("preview.reportExport.skipped", "Not exported: {items}"),
    (
        "preview.reportExport.unverified",
        "Links or quotes did not survive in: {formats}",
    ),
    (
        "rightSidebar.remotePickerCreateFolderFailed",
        "Could not create the folder ({error}).",
    ),
    (
        "commandCenter.sharedGatewayRestartDescription",
        "All agents on this device reconnect: {bots}",
    ),
    ("assistant.mcpSetup.launchCommand", "Runs: {target}"),
    ("assistant.mcpSetup.launchRemote", "Connects to: {target}"),
    ("assistant.mcpSetup.launchPrevious", "Previously: {target}"),
    ("assistant.mcpSetup.launchEnv", "Env: {keys}"),
    ("assistant.mcpSetup.launchCwd", "Working dir: {dir}"),
    (
        "assistant.catalogInstall.serverNotConnected",
        "MCP server {server} not connected[: {reason}]",
    ),
];

/// Returns Desktop's text for `key` with `args` filled in. A placeholder with no value is empty, or
/// takes the wording Desktop falls back to. Values are inserted as they are, never read as templates.
pub fn text(key: &str, args: &[(&str, &str)]) -> String {
    let template = CONDITIONAL
        .iter()
        .find_map(|(k, t)| (*k == key).then_some(*t))
        .or_else(|| {
            let (_, body) = function_signature(key)?.split_once("=>")?;
            Some(body.strip_prefix(' ').unwrap_or(body))
        });
    match template {
        Some(template) => fill(template, args),
        None => get(key).unwrap_or_default().to_owned(),
    }
}

fn value<'a>(name: &str, args: &[(&str, &'a str)]) -> &'a str {
    args.iter()
        .find_map(|(k, v)| (*k == name).then_some(*v))
        .unwrap_or_default()
}

fn fill(template: &str, args: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(at) = rest.find(['{', '[', '$']) {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        if let Some(inner) = rest.strip_prefix('[')
            && let Some((part, after)) = inner.split_once(']')
        {
            let named = part
                .split_once('{')
                .and_then(|(_, r)| r.split_once('}'))
                .map(|(name, _)| value(name, args));
            if named.is_some_and(|v| !v.is_empty()) {
                out.push_str(&fill(part, args));
            }
            rest = after;
        } else if let Some(inner) = rest.strip_prefix("${")
            && let Some((expr, after)) = inner.split_once('}')
            && let Some((name, fallback)) = expr.split_once(" || ")
        {
            let v = value(name, args);
            out.push_str(if v.is_empty() {
                fallback.trim_matches('"')
            } else {
                v
            });
            rest = after;
        } else if let Some(inner) = rest.strip_prefix('{')
            && let Some((name, after)) = inner.split_once('}')
        {
            out.push_str(value(name, args));
            rest = after;
        } else {
            out.push_str(&rest[..1]);
            rest = &rest[1..];
        }
    }
    out.push_str(rest);
    out
}

/// Provider name shown in the OAuth re-auth title for `claude_code_refresh_blocked`, taken from
/// Desktop's `sessionImport.emptyHelp` so that hand-written code never names it (gate R10).
pub fn claude_code_provider_name() -> &'static str {
    strings::SESSION_IMPORT_EMPTY_HELP
        .split_once(" and ")
        .map_or("Claude", |(first, _)| first)
}

#[cfg(test)]
mod tests {
    use super::text;

    #[test]
    fn cache_miss_sentences_keep_their_text() {
        let args = [
            ("expected", "1"),
            ("surprises", "2"),
            ("read", "30"),
            ("written", "4"),
            ("tokens", "5"),
        ];
        for (key, want) in [
            (
                "missCounts",
                "Expected rebuilds: 1 \u{b7} unexpected misses: 2",
            ),
            ("missChildren", "Subagents: 1 expected \u{b7} 2 unexpected"),
            (
                "missLastTokens",
                "Read 30 \u{b7} wrote 4 tokens (provider-reported)",
            ),
            (
                "missWritten",
                "5 tokens written by unexpected misses (provider-reported)",
            ),
            (
                "missRecached",
                "~5 tokens not read from cache (Hermes estimate)",
            ),
        ] {
            let key = format!("shell.statusbar.promptCache.{key}");
            assert_eq!(text(&key, &args), want);
        }
    }

    #[test]
    fn templates_fill_like_desktop() {
        assert_eq!(
            text("preview.saveFailed", &[("message", "[a] {b}")]),
            "Couldn't save: [a] {b}"
        );
        let body = "assistant.thread.errorCodes.model_not_found.body";
        assert_eq!(
            text(body, &[("provider", "OpenRouter"), ("model", "m1")]),
            "OpenRouter doesn't offer m1 on your account. Choose another model."
        );
        assert_eq!(
            text(body, &[("provider", "{model}"), ("model", "")]),
            "{model} doesn't offer this model on your account. Choose another model."
        );
        assert_eq!(
            text("assistant.thread.errorSwitchToModel", &[("model", "A")]),
            "Switch to A"
        );
        assert_eq!(
            text(
                "assistant.thread.errorSwitchToModel",
                &[("model", "A"), ("note", "free")]
            ),
            "Switch to A (free)"
        );
        assert!(text("freePlanLimit.body", &[]).starts_with("Plans start at $20/month"));
        assert_eq!(
            text("freePlanLimit.status", &[("time", "3:42 PM")]),
            "Free limit reached \u{b7} Resets at 3:42 PM"
        );
        for key in ["Command", "Remote", "Previous", "Env", "Cwd"] {
            let key = format!("assistant.mcpSetup.launch{key}");
            let args = [
                ("target", "a-value"),
                ("keys", "a-value"),
                ("dir", "a-value"),
            ];
            assert!(text(&key, &args).ends_with(": a-value"), "{key}");
        }
        assert_eq!(text("assistant.thread.errorRetry", &[]), "Retry");
        assert_eq!(text("no.such.key", &[]), "");
    }
}
