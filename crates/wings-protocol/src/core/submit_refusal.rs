//! A refused `prompt.submit` explained by an error card instead of a raw error line.

use super::Client;
use super::attachments::Original;
use super::error_surface::ErrorSurface;

type Prompt = Option<Box<Original>>;

impl Client {
    /// Turns a refusal the gateway named into its card. Returns the prompt when there is no such
    /// refusal, so the caller goes on with the ordinary failure.
    pub(super) fn refused(
        &mut self,
        code: Option<&str>,
        submission: &str,
        original: Prompt,
        message: &str,
    ) -> Option<Prompt> {
        let Some(surface) = code.and_then(ErrorSurface::from_submit_reason) else {
            return Some(original);
        };
        if self.chat.submission != submission {
            return Some(original);
        }
        // An unconfirmed prompt may already be queued: it stays where it is, never sendable again.
        let restore = surface.code != "SESSION_OWNER_UNCONFIRMED";
        let error = self.redact(message);
        if restore
            && let Some(i) = self.chat.active_user.take()
            && let Some(text) = self.chat.rows.get(i).map(|r| r.text.clone())
        {
            self.chat.remove_row(i);
            self.restore_failed_submit(text, original);
        }
        self.chat.finish();
        let card = self.chat.push_error_card(&error, Some(surface));
        if let Some(card) = self.chat.rows[card].error_card.as_mut() {
            card.draft_restored = restore;
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{Action, Chat, Phase};

    fn refused(code: &str) -> Client {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut c = Client::new(tx);
        c.phase = Phase::Online;
        c.chat = Chat::snapshot(&serde_json::json!({
            "session_id": "s", "messages": [
                {"role": "user", "content": "older", "row_id": 1},
                {"role": "assistant", "content": "done", "row_id": 2},
            ]
        }));
        c.chat.begin("new words".into(), "sub".into());
        c.failed(
            Action::Submit("sub".into(), None),
            &format!("4090 raw{}", format_args!("\u{1}reason:{code}")),
        );
        c
    }

    #[test]
    fn named_refusals_become_cards_and_give_the_words_back() {
        for code in [
            "SESSION_OWNER_BUSY",
            "SESSION_NOT_OWNED",
            "session_read_only",
        ] {
            let c = refused(code);
            let row = c.chat.rows.last().unwrap();
            let card = row.error_card.as_ref().unwrap();
            assert_eq!(card.surface.as_ref().unwrap().code, code);
            assert_eq!(card.error, "4090 raw");
            assert!(card.draft_restored);
            assert_eq!(c.draft, "new words", "{code}");
            assert!(!c.chat.rows.iter().any(|r| r.text == "new words"));
            assert!(c.error.is_empty() && !c.chat.busy);
        }
    }

    #[test]
    fn an_unconfirmed_send_is_never_sendable_again() {
        let c = refused("SESSION_OWNER_UNCONFIRMED");
        let card = c.chat.rows.last().unwrap().error_card.as_ref().unwrap();
        assert!(!card.draft_restored && c.draft.is_empty());
        assert!(c.chat.rows.iter().any(|r| r.text == "new words"));
    }
}
