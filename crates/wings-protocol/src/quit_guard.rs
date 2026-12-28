//! Hermes Desktop's active-work quit guard (`quit-guard.ts:101-153`,
//! `store/active-work.ts:18-24`, `store/session-states.ts:1104-1111`).
//!
//! Prompts only when at least one chat has a turn actively running (`chat.busy`).
//! Idle drafts never prompt — they persist to disk through `DraftStore`.

const MAX_LISTED: usize = 4;
pub const QUIT_CONFIRM_LABEL: &str = "Quit anyway";
pub const QUIT_CANCEL_LABEL: &str = "Cancel";
pub const REMOTE_QUIT_BODY: &str = "The agent keeps running on the gateway. Quitting only closes Hermes on this computer; reconnect later to see the results.";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuitPrompt {
    pub message: String,
    pub detail: String,
}

/// Exact port of Hermes Desktop's remote-backend `quitPromptFor(work, false, false)`
/// (`quit-guard.ts:101-132`).
pub fn quit_prompt_for(count: usize, titles: &[String]) -> Option<QuitPrompt> {
    if count < 1 {
        return None;
    }
    let message = if count == 1 {
        "Hermes is still working on 1 chat.".to_owned()
    } else {
        format!("Hermes is still working on {count} chats.")
    };
    let listed: Vec<&str> = titles
        .iter()
        .map(|t| t.trim())
        .filter(|t| !t.is_empty())
        .take(MAX_LISTED)
        .collect();
    let detail = if listed.is_empty() {
        REMOTE_QUIT_BODY.to_owned()
    } else {
        let mut lines: Vec<String> = listed.iter().map(|t| format!("• {t}")).collect();
        let remaining = count.saturating_sub(listed.len());
        if remaining > 0 {
            lines.push(format!("• {remaining} more"));
        }
        format!("{}\n\n{REMOTE_QUIT_BODY}", lines.join("\n"))
    };
    Some(QuitPrompt { message, detail })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quit_prompt_copy_matches_desktop_singular_plural_and_overflow() {
        assert_eq!(QUIT_CONFIRM_LABEL, "Quit anyway");
        assert_eq!(QUIT_CANCEL_LABEL, "Cancel");
        assert_eq!(quit_prompt_for(0, &[]), None);

        let untitled = quit_prompt_for(1, &[]).unwrap();
        assert_eq!(untitled.message, "Hermes is still working on 1 chat.");
        assert_eq!(untitled.detail, REMOTE_QUIT_BODY);

        let one = quit_prompt_for(1, &["Deploy fix".into()]).unwrap();
        assert_eq!(one.message, "Hermes is still working on 1 chat.");
        assert_eq!(one.detail, format!("• Deploy fix\n\n{REMOTE_QUIT_BODY}"));

        let five = quit_prompt_for(
            5,
            &[
                "Alpha".into(),
                "Beta".into(),
                "Gamma".into(),
                "Delta".into(),
                "Epsilon".into(),
            ],
        )
        .unwrap();
        assert_eq!(five.message, "Hermes is still working on 5 chats.");
        assert_eq!(
            five.detail,
            format!("• Alpha\n• Beta\n• Gamma\n• Delta\n• 1 more\n\n{REMOTE_QUIT_BODY}")
        );

        let six = quit_prompt_for(6, &["Alpha".into(), "Beta".into()]).unwrap();
        assert_eq!(six.message, "Hermes is still working on 6 chats.");
        assert_eq!(
            six.detail,
            format!("• Alpha\n• Beta\n• 4 more\n\n{REMOTE_QUIT_BODY}")
        );
    }
}
