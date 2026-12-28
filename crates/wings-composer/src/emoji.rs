//! Emoji by name in the message box: `:joy` offers 😂 (`hooks/use-emoji-completions.ts`).
//!
//! The names are Desktop's own emoji tables, which its web pages already bring along.

use crate::view::completion_popover::{CompletionItem, CompletionKind};

/// Suggestions shown for one name.
const LIMIT: usize = 8;

#[derive(Debug, PartialEq, Eq)]
struct Entry {
    emoji: String,
    names: Vec<String>,
}

/// All emoji and their names.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct EmojiIndex(Vec<Entry>);

impl EmojiIndex {
    /// Adds an emoji with every name, tag and label it can be found by. The first is shown.
    pub fn add(&mut self, emoji: &str, names: Vec<String>) {
        self.0.push(Entry {
            emoji: emoji.to_owned(),
            names,
        });
    }

    /// Names that start with `query` first, then those that contain it.
    pub(crate) fn search(&self, query: &str) -> Vec<CompletionItem> {
        let query = query.to_lowercase();
        let (mut first, mut rest) = (Vec::new(), Vec::new());
        for entry in &self.0 {
            if entry.names.iter().any(|name| name.starts_with(&query)) {
                first.push(entry);
                if first.len() == LIMIT {
                    break;
                }
            } else if entry.names.iter().any(|name| name.contains(&query)) {
                rest.push(entry);
            }
        }
        let found = first.into_iter().chain(rest).take(LIMIT);
        found
            .map(|entry| CompletionItem {
                trigger: ':',
                insert: entry.emoji.clone(),
                label: format!("{}  :{}:", entry.emoji, entry.names[0]),
                description: None,
                kind: CompletionKind::Emoji,
            })
            .collect()
    }
}

/// `jo` of a `:jo` token. Two characters at least, so `:` and `:D` stay what they are.
pub(crate) fn name(token: &str) -> Option<&str> {
    let name = token.strip_prefix(':')?;
    let fits = |c: char| c.is_ascii_alphanumeric() || "_+-".contains(c);
    (name.len() >= 2 && name.chars().all(fits)).then_some(name)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::EmojiNames;
    use crate::model::ComposerState;
    use crate::view::completion_popover::apply_completion;

    fn index() -> EmojiIndex {
        let mut index = EmojiIndex::default();
        for (emoji, names) in [
            ("😅", ["sweat_smile", "enjoy"]),
            ("😂", ["joy", "laugh"]),
            ("🕹️", ["joystick", "game"]),
        ] {
            index.add(emoji, names.map(str::to_owned).to_vec());
        }
        index
    }

    #[test]
    fn a_name_finds_its_emoji_and_a_pick_replaces_it() {
        let found = index().search("JO");
        let labels: Vec<_> = found.iter().map(|item| item.label.as_str()).collect();
        assert_eq!(labels, ["😂  :joy:", "🕹️  :joystick:", "😅  :sweat_smile:"]);
        let (text, _) = apply_completion("so :jo", 3..6, &found[0]);
        assert_eq!(text, "so 😂 ");
    }

    #[test]
    fn it_is_offered_only_when_switched_on_and_for_a_name() {
        let opens = |text: &str, names: EmojiNames| {
            let mut state = ComposerState {
                text: text.into(),
                ..ComposerState::default()
            };
            state.completion_answers.emoji = names;
            state.refresh_completions(text.len());
            state.completion_open
        };
        let on = || EmojiNames::Ready(Arc::new(index()));
        assert!(opens("hey :jo", on()));
        assert!(opens(":jo", EmojiNames::Loading));
        assert!(!opens(":jo", EmojiNames::Off));
        for text in [":", ":D", "localhost:8080", "note:", "10:30"] {
            assert!(!opens(text, on()), "{text}");
        }
    }
}
