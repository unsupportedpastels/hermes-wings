//! Which slash commands close their menu once the name is typed.

/// Commands followed by the user's own words (`slashMenuFinished`, composer-utils.ts).
const TAKES_PROSE: &str = "goal loop title compress compact btw bg background steer s queue q \
     rollback save export";

pub(super) fn takes_prose(command: &str) -> bool {
    let name = command.trim_start_matches('/').to_ascii_lowercase();
    TAKES_PROSE.split_whitespace().any(|known| known == name)
}

#[cfg(test)]
mod tests {
    use crate::core::slash::tests::online_client;
    use serde_json::json;

    #[test]
    fn typing_after_a_command_does_not_ask_on_every_letter() {
        let asked = |start: &str, words: &str| {
            let (mut c, mut rx) = online_client(true);
            c.draft = start.into();
            let mut count = 0;
            for letter in words.chars() {
                c.draft.push(letter);
                c.complete_slash();
                while rx.try_recv().is_ok() {
                    count += 1;
                    c.slash_result(Some(&json!({"items": []})));
                }
            }
            assert!(c.slash.rows.is_empty() && c.slash.message.is_empty());
            // A shorter text may match again.
            c.draft = "/personality ".into();
            c.complete_slash();
            assert!(rx.try_recv().is_ok());
            count
        };
        assert_eq!(asked("/Goal", " write the report"), 0);
        assert_eq!(asked("/personality", " something else"), 1);
    }
}
