//! Generated exact Hermes Desktop English copy strings.

pub mod agent_menu;
pub mod damaged_file;
pub mod files;
pub mod first_run;
#[rustfmt::skip]
pub mod generated;
pub mod host_bridge;
pub mod media;
pub mod palette;
pub mod prompts;
pub mod rail;
mod settings_catalog;
pub mod stop;
pub mod tabs;
pub mod templates;
mod text;
pub use settings_catalog::{SettingsKind, SettingsRow, settings_catalog};
pub mod voice_live;
pub use text::{claude_code_provider_name, text};

/// Crate identifier.
pub const CRATE_NAME: &str = "wings-i18n";

/// Format `bots.group.created` using Desktop's generated singular/plural template.
///
/// Substitutes `{group}` and `{count}` in a single pass so literal `{count}`
/// inside `group` is preserved verbatim.
pub fn format_group_created(group: &str, count: usize) -> Option<String> {
    let (_, body) = generated::function_signature("bots.group.created")?.split_once("=>")?;
    let body = body.strip_prefix(' ').unwrap_or(body);
    let (one, other) = body.split_once(" | ")?;
    let template = if count == 1 { one } else { other };
    let rendered = count.to_string();
    let mut out = String::with_capacity(template.len() + group.len());
    for (idx, chunk) in template.split("{group}").enumerate() {
        if idx > 0 {
            out.push_str(group);
        }
        out.push_str(&chunk.replace("{count}", &rendered));
    }
    Some(out)
}

/// Return Desktop's generated suffix for `bots.group.disbandDescSuffix`.
pub fn group_disband_desc_suffix() -> Option<&'static str> {
    let (_, body) =
        generated::function_signature("bots.group.disbandDescSuffix")?.split_once("=>")?;
    Some(body.strip_prefix(' ').unwrap_or(body))
}

/// Desktop's `(count) => {count} one | {count} many` strings.
fn format_count(key: &str, count: usize) -> String {
    let body = generated::function_signature(key).and_then(|s| s.split_once("=>"));
    let body = body.map(|(_, body)| body.trim()).unwrap_or_default();
    let (one, many) = body.split_once(" | ").unwrap_or((body, body));
    let template = if count == 1 { one } else { many };
    template.replace("{count}", &count.to_string())
}

/// Format `notifications.more`.
pub fn format_more_notifications(count: usize) -> String {
    format_count("notifications.more", count)
}

/// Format `notifications.configIssues.message`.
pub fn format_config_issues(count: usize) -> String {
    format_count("notifications.configIssues.message", count)
}

/// Format `billingBlock.titleProvider`.
pub fn format_out_of_credits(provider: &str) -> String {
    let fallback = "Out of credits — {provider}";
    format_single_param(
        "billingBlock.titleProvider",
        "{provider}",
        provider,
        fallback,
    )
}

/// `settings.toolsets.terminalBackend.unavailableMessage`, whose text the generated catalog lacks.
pub fn format_terminal_unavailable(backend: &str) -> String {
    format!(
        "Hermes can't run shell commands right now: {backend} isn't ready. Switch to Local, or finish setting up {backend} and try again."
    )
}

/// Format `notifications.updateReadyMessage`.
pub fn format_update_ready(count: usize) -> String {
    format_count("notifications.updateReadyMessage", count)
}

fn format_single_param(key: &str, placeholder: &str, value: &str, fallback: &str) -> String {
    let Some((_, body)) = generated::function_signature(key).and_then(|s| s.split_once("=>"))
    else {
        return fallback.replace(placeholder, value);
    };
    let template = body.strip_prefix(' ').unwrap_or(body);
    template.replace(placeholder, value)
}

/// Format `install.signInWith` (`(provider) => ...`) from Desktop's generated catalog.
pub fn format_install_sign_in_with(provider: &str) -> String {
    format_single_param(
        "install.signInWith",
        "{provider}",
        provider,
        "Sign in with {provider}",
    )
}

/// Format `install.unsupportedDesc` (`(platform) => ...`) from Desktop's generated catalog.
pub fn format_install_unsupported_desc(platform: &str) -> String {
    format_single_param(
        "install.unsupportedDesc",
        "{platform}",
        platform,
        "Automated first-launch install isn\u{2019}t available on {platform} yet. Open Terminal and run the command below, then relaunch this app. Subsequent launches will skip this step.",
    )
}

#[cfg(test)]
mod tests {
    use super::{CRATE_NAME, generated};

    #[test]
    fn generated_stub_exists() {
        assert_eq!(CRATE_NAME, "wings-i18n");
        assert!(!generated::GENERATED_VERSION.is_empty());
    }

    #[test]
    fn plural_and_middle_dot_templates_match_desktop() {
        assert_eq!(
            generated::function_signature("statusStack.subagents"),
            Some("(count) => {count} Subagent | {count} Subagents")
        );
        assert_eq!(
            generated::format_plural("statusStack.subagents", 1).as_deref(),
            Some("1 Subagent")
        );
        assert_eq!(
            generated::format_plural("statusStack.subagents", 15).as_deref(),
            Some("15 Subagents")
        );
        assert_eq!(
            generated::format_plural("statusStack.tasksRunning", 1).as_deref(),
            Some("1 task running")
        );
        assert_eq!(
            generated::format_plural("statusStack.tasksRunning", 15).as_deref(),
            Some("15 tasks running")
        );
        assert_eq!(
            generated::format_plural("assistant.thread.resumeWhenBackgroundDone", 1).as_deref(),
            Some("Will resume when the background task finishes")
        );
        assert_eq!(
            generated::format_plural("assistant.thread.resumeWhenBackgroundDone", 15).as_deref(),
            Some("Will resume when 15 background tasks finish")
        );
        assert_eq!(
            generated::format_plural("shell.statusbar.subagents", 1).as_deref(),
            Some("1 subagent")
        );
        assert_eq!(
            generated::format_plural("shell.statusbar.subagents", 15).as_deref(),
            Some("15 subagents")
        );
        assert_eq!(
            generated::format_plural("shell.statusbar.failed", 1).as_deref(),
            Some("1 failed")
        );
        assert_eq!(
            generated::format_plural("shell.statusbar.failed", 15).as_deref(),
            Some("15 failed")
        );
        assert_eq!(
            generated::function_signature("assistant.thread.waitingFirstToken"),
            Some("(model) => Waiting for {model} \u{00b7} first token")
        );
        assert_eq!(
            generated::function_signature("assistant.thread.waitingSlowModel"),
            Some("(model) => Waiting for {model} \u{00b7} taking longer than usual")
        );
        assert_eq!(generated::format_plural("nonexistent.key", 1), None);
    }

    #[test]
    fn qa11_12_subagent_and_branch_templates_match_desktop() {
        for (key, one, many_n, many) in [
            (
                "sidebar.row.statusDelegatingSimple",
                "1 running",
                3,
                "3 running",
            ),
            (
                "sidebar.row.statusDelegatingAdvanced",
                "1 subagent",
                3,
                "3 subagents",
            ),
            (
                "sidebar.row.popoverDelegatingSimple",
                "Finishing up \u{00b7} 1 task left",
                3,
                "Finishing up \u{00b7} 3 tasks left",
            ),
            (
                "sidebar.row.popoverDelegatingAdvanced",
                "1 subagent running",
                3,
                "3 subagents running",
            ),
            (
                "sidebar.row.popoverWorkingSimple",
                "Writing reply \u{00b7} 1 task running",
                3,
                "Writing reply \u{00b7} 3 tasks running",
            ),
            (
                "sidebar.row.popoverWorkingAdvanced",
                "Writing reply \u{00b7} 1 subagent running",
                3,
                "Writing reply \u{00b7} 3 subagents running",
            ),
            ("sidebar.messageCount", "1 message", 9, "9 messages"),
            (
                "redesign.portalBranch.moreBranches",
                "1 more branch",
                3,
                "3 more branches",
            ),
        ] {
            assert_eq!(
                generated::format_plural(key, 1).as_deref(),
                Some(one),
                "{key}"
            );
            assert_eq!(
                generated::format_plural(key, many_n).as_deref(),
                Some(many),
                "{key}"
            );
        }
        assert_eq!(
            generated::strings::ASSISTANT_TOOL_RUN_SUMMARY_DELEGATE_PRESENT,
            "Delegating"
        );
        assert_eq!(
            generated::strings::ASSISTANT_TOOL_RUN_SUMMARY_DELEGATE_PAST,
            "Delegated"
        );
        assert_eq!(
            generated::get("assistant.tool.runSummary.delegate.present"),
            Some("Delegating")
        );
        assert_eq!(
            generated::get("assistant.tool.runSummary.delegate.past"),
            Some("Delegated")
        );
    }

    #[test]
    fn group_chat_created_and_disband_suffix_match_desktop() {
        assert_eq!(
            generated::function_signature("bots.group.created"),
            Some(
                "(group, count) => \u{201c}{group}\u{201d} created with {count} agent | \u{201c}{group}\u{201d} created with {count} agents"
            )
        );
        assert_eq!(
            generated::function_signature("bots.group.disbandDescSuffix"),
            Some(
                "() => \u{201d} and its shared chat history. Your agents and their individual chats are kept."
            )
        );
        assert_eq!(
            super::format_group_created("Ops", 1).as_deref(),
            Some("\u{201c}Ops\u{201d} created with 1 agent")
        );
        assert_eq!(
            super::format_group_created("Ops", 3).as_deref(),
            Some("\u{201c}Ops\u{201d} created with 3 agents")
        );
        assert_eq!(
            super::format_group_created("Team {count}", 2).as_deref(),
            Some("\u{201c}Team {count}\u{201d} created with 2 agents")
        );
        assert_eq!(
            super::group_disband_desc_suffix(),
            Some(
                "\u{201d} and its shared chat history. Your agents and their individual chats are kept."
            )
        );
        assert_eq!(generated::format_plural("bots.group.created", 2), None);
        assert_eq!(
            generated::format_plural("bots.group.disbandDescSuffix", 2),
            None
        );
    }

    #[test]
    fn install_formatters_match_desktop_catalog() {
        assert_eq!(
            super::format_install_sign_in_with("Nous"),
            "Sign in with Nous"
        );
        assert!(
            super::format_install_unsupported_desc("macOS")
                .starts_with("Automated first-launch install isn\u{2019}t available on macOS yet.")
        );
    }
}
