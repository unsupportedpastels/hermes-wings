//! Startup warnings that ask for a plugin review, which open that agent's Plugins page.

const WARNING_PREFIX: &str = "startup-warning.";
const REVIEW_MARK: &str = ":plugins:";

pub(super) struct PluginReview {
    pub(super) title: String,
    pub(super) message: String,
}

/// Reads the one warning template the gateway writes. Any other text stays a plain notice, and
/// neither a route nor a command is ever taken from it.
pub(super) fn parse(key: &str, text: &str) -> Option<PluginReview> {
    if !key.starts_with(WARNING_PREFIX) {
        return None;
    }
    let (name, rest) = text
        .strip_prefix("Plugin update for ")?
        .split_once(" needs your review; nothing was changed. Run `")?;
    let command = format!("hermes plugins update {name}");
    let change = rest
        .strip_prefix(command.as_str())?
        .strip_prefix("` in a terminal. (")?
        .strip_suffix(')')?;
    if name.is_empty() || name.contains(char::is_whitespace) {
        return None;
    }
    Some(PluginReview {
        title: format!("Plugin update for {name} needs your review; nothing was changed."),
        message: format!("{change}\n\n{command}"),
    })
}

/// The notice id for `profile`: two agents can queue the same warning, each with its own page.
pub(super) fn notice_id(key: &str, profile: &str) -> String {
    format!("{key}{REVIEW_MARK}{profile}")
}

/// The agent whose Plugins page the notice `id` opens.
pub fn review_profile(id: &str) -> Option<&str> {
    id.strip_prefix(WARNING_PREFIX)?
        .rsplit_once(REVIEW_MARK)
        .map(|(_, profile)| profile)
}

#[cfg(test)]
#[path = "mail_review_tests.rs"]
mod tests;
