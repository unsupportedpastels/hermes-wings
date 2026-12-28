//! How much of the voice's sound was heard. Desktop `lib/realtime-socket-playback.ts`.

use std::collections::HashSet;

use super::Ms;

/// Samples of the voice's 24 kHz sound in a millisecond.
pub(super) const PER_MS: u64 = 24;

#[derive(Debug)]
struct Item {
    id: String,
    content: u64,
    /// Start and length of each piece, in samples on the call's clock.
    pieces: Vec<(u64, u64)>,
}

impl Item {
    fn end(&self) -> u64 {
        self.pieces.last().map_or(0, |(at, len)| at + len)
    }

    /// Gaps between pieces are not sound.
    fn heard(&self, now: u64) -> Ms {
        let played = |(at, len): &(u64, u64)| now.saturating_sub(*at).min(*len);
        self.pieces.iter().map(played).sum::<u64>() / PER_MS
    }
}

/// Where an interrupted item ends for the listener.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Cut {
    pub item: String,
    pub content: u64,
    pub heard: Ms,
}

#[derive(Debug, Default)]
pub(super) struct Playback {
    items: Vec<Item>,
    /// When everything queued so far has been played.
    head: u64,
    silenced: Option<u64>,
    /// Interrupted items: what still arrives of them is not played.
    dropped: HashSet<String>,
}

impl Playback {
    /// Queues sound. False when it belongs to an interrupted item and must not be played.
    pub fn play(&mut self, item: &str, content: u64, samples: usize, now: Ms) -> bool {
        if samples == 0 || self.dropped.contains(item) {
            return false;
        }
        let (now, len) = (now * PER_MS, samples as u64);
        let at = self.head.max(now);
        self.head = at + len;
        if item.is_empty() {
            return true;
        }
        // An item heard in full needs no cut, unless this piece continues it after a gap.
        let heard = self.silenced.unwrap_or(now);
        let continues = self.items.last().is_some_and(|last| last.id == item);
        let count = self.items.len();
        let mut index = 0;
        self.items.retain(|i| {
            index += 1;
            i.end() > heard || (continues && index == count)
        });
        match self.items.last_mut() {
            Some(last) if last.id == item => last.pieces.push((at, len)),
            _ => self.items.push(Item {
                id: item.to_owned(),
                content,
                pieces: vec![(at, len)],
            }),
        }
        true
    }

    pub fn active(&self, now: Ms) -> bool {
        now * PER_MS < self.head
    }

    /// The user talks over the voice. False when there is nothing to silence.
    pub fn silence(&mut self, now: Ms) -> bool {
        let silences = self.active(now) && self.silenced.is_none();
        if silences {
            self.silenced = Some(now * PER_MS);
        }
        silences
    }

    /// The voice may be heard again. False when it was not silenced.
    pub fn unsilence(&mut self) -> bool {
        self.silenced.take().is_some()
    }

    /// Stops everything, and says how much of each unfinished item was heard.
    pub fn interrupt(&mut self, now: Ms) -> Vec<Cut> {
        let now = self.silenced.take().unwrap_or(now * PER_MS);
        self.head = 0;
        let items = std::mem::take(&mut self.items);
        self.dropped.extend(items.iter().map(|i| i.id.clone()));
        let open = items.into_iter().filter(|i| now < i.end());
        open.map(|i| Cut {
            heard: i.heard(now),
            content: i.content,
            item: i.id,
        })
        .collect()
    }
}

/// The words heard before a cut: the share of the text is the share of the sound, back to the last
/// whole word. Text without spaces keeps its characters.
pub(super) fn heard_prefix(text: &str, heard: Ms, total: Ms) -> String {
    if total == 0 || heard >= total {
        return text.to_owned();
    }
    let keep = text.chars().count() as u64 * heard / total;
    let cut = super::clip(text, keep as usize);
    let at_word_end = text[cut.len()..].starts_with(char::is_whitespace);
    if at_word_end || !text.contains(char::is_whitespace) {
        return cut.trim().to_owned();
    }
    let end = cut.rfind(char::is_whitespace).unwrap_or(0);
    cut[..end].trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: usize = 24_000;

    #[test]
    fn a_cut_counts_only_what_was_heard() {
        let mut p = Playback::default();
        assert!(p.play("a", 0, SECOND, 0));
        // A gap of a second, then the item goes on, and another one waits behind it.
        assert!(p.play("a", 0, SECOND, 2_000));
        assert!(p.play("b", 1, SECOND, 2_000));
        let cut = |item: &str, content, heard| Cut {
            item: item.into(),
            content,
            heard,
        };
        assert_eq!(p.interrupt(2_500), [cut("a", 0, 1_500), cut("b", 1, 0)]);
        assert!(!p.active(2_500));
        // The rest of an interrupted item still arrives and stays silent.
        assert!(!p.play("a", 0, SECOND, 2_600));
        assert!(p.play("c", 0, SECOND, 2_600));
        assert_eq!(p.interrupt(9_000), []);
    }

    #[test]
    fn a_silenced_voice_was_heard_until_it_was_silenced() {
        let mut p = Playback::default();
        assert!(!p.silence(0));
        p.play("a", 0, SECOND, 0);
        assert!(p.silence(400) && !p.silence(500));
        assert_eq!(p.interrupt(1_800)[0].heard, 400);
        assert!(!p.unsilence());
    }

    #[test]
    fn heard_words_end_at_a_whole_word() {
        assert_eq!(heard_prefix("one two three four", 500, 1_000), "one two");
        assert_eq!(heard_prefix("one two", 1_000, 1_000), "one two");
        assert_eq!(
            heard_prefix("\u{4f60}\u{597d}\u{5417}\u{5440}", 500, 1_000),
            "\u{4f60}\u{597d}"
        );
        assert_eq!(heard_prefix("one two", 0, 1_000), "");
    }
}
