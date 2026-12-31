//! Text the gateway wrote for a terminal, made readable outside one (`apps/shared/src/ansi.ts`).

use std::borrow::Cow;

const ESC: u8 = 0x1b;
const BEL: u8 = 0x07;
const REVIEW_HEADER: &str = "review diff";

/// True when `text` holds a terminal escape sequence.
pub fn has_ansi(text: &str) -> bool {
    text.as_bytes().contains(&ESC)
}

/// Removes every escape sequence (colors, cursor moves, OSC links, cut-off codes) and control
/// byte other than tab and line feed (`stripAnsi`).
pub fn strip_ansi(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut strings = Strings::default();
    let (mut from, mut i) = (0, 0);
    while i < bytes.len() {
        let b = bytes[i];
        let end = if b == ESC {
            strings.sequence_end(text, i)
        } else if (b < 0x20 && b != b'\t' && b != b'\n') || b == 0x7f {
            i + 1
        } else {
            i += 1;
            continue;
        };
        out.push_str(&text[from..i]);
        (from, i) = (end, end);
    }
    out.push_str(&text[from..]);
    out
}

/// `text` without terminal codes; text that has none is returned untouched.
pub fn plain_text(text: &str) -> Cow<'_, str> {
    if has_ansi(text) {
        Cow::Owned(strip_ansi(text))
    } else {
        Cow::Borrowed(text)
    }
}

/// A diff without the colors and the `┊ review diff` line the gateway adds for a terminal
/// (`stripInlineDiffChrome`, `tool/fallback-model/index.ts:853`). A diff that has neither is
/// returned untouched.
pub fn clean_diff(diff: &str) -> Cow<'_, str> {
    if has_ansi(diff) {
        let plain = strip_ansi(diff);
        let body = after_header(&plain).unwrap_or(&plain);
        Cow::Owned(body.trim().to_owned())
    } else {
        Cow::Borrowed(after_header(diff).map_or(diff, str::trim))
    }
}

/// [`clean_diff`] as an owned value, or `None` when nothing is left.
pub fn owned_diff(diff: &str) -> Option<String> {
    let clean = clean_diff(diff);
    (!clean.is_empty()).then(|| clean.into_owned())
}

/// The first diff of a tool result under `inline_diff`, then `diff` (`inlineDiffFromResult`).
pub fn result_diff(result: &serde_json::Value) -> Option<String> {
    ["inline_diff", "diff"]
        .into_iter()
        .find_map(|key| owned_diff(result[key].as_str()?))
}

/// What follows a leading `┊ review diff` line.
fn after_header(text: &str) -> Option<&str> {
    let rest = text.trim_start().strip_prefix('\u{250a}')?.trim_start();
    let word = rest.get(..REVIEW_HEADER.len())?;
    if !word.eq_ignore_ascii_case(REVIEW_HEADER) {
        return None;
    }
    let rest = &rest[REVIEW_HEADER.len()..];
    let gap = rest.len() - rest.trim_start().len();
    rest[..gap].contains('\n').then(|| &rest[gap..])
}

#[derive(Default)]
struct Strings {
    /// No terminator lies ahead, so later introducers need not look again.
    open_ended: bool,
}

impl Strings {
    /// End of the escape sequence that starts at `at`.
    fn sequence_end(&mut self, text: &str, at: usize) -> usize {
        let bytes = text.as_bytes();
        let next = at + 1;
        match bytes.get(next) {
            None => next,
            Some(b'[') => {
                let i = skip(bytes, next + 1, 0x30..=0x3f);
                let i = skip(bytes, i, 0x20..=0x2f);
                i + usize::from(bytes.get(i).is_some_and(|b| (0x40..=0x7e).contains(b)))
            }
            Some(b']' | b'P' | b'X' | b'^' | b'_') => self.string_end(bytes, next + 1),
            Some(_) => {
                let i = skip(bytes, next, 0x20..=0x2f);
                if bytes.get(i).is_some_and(|b| (0x30..=0x7e).contains(b)) {
                    i + 1
                } else {
                    next + text[next..].chars().next().map_or(0, char::len_utf8)
                }
            }
        }
    }

    /// End of an OSC, DCS, SOS, PM or APC string. Without a terminator only its introducer goes.
    fn string_end(&mut self, bytes: &[u8], from: usize) -> usize {
        if self.open_ended {
            return from;
        }
        for i in from..bytes.len() {
            match bytes[i] {
                BEL => return i + 1,
                ESC if bytes.get(i + 1) == Some(&b'\\') => return i + 2,
                _ => {}
            }
        }
        self.open_ended = true;
        from
    }
}

fn skip(bytes: &[u8], mut i: usize, set: std::ops::RangeInclusive<u8>) -> usize {
    while bytes.get(i).is_some_and(|b| set.contains(b)) {
        i += 1;
    }
    i
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_what_desktop_strips() {
        for (raw, want) in [
            (
                "A\x1b[31mB\x1b[39m\x1b[2JC\x1b]0;title\x07C\x1b[?25lD",
                "ABCCD",
            ),
            ("A\x1b[31mB\x1b[12;\x1b[CD\rE", "ABDE"),
            ("A\x1b(0B\x1b%GC\x1b)0D", "ABCD"),
            (
                "\x1b]8;;https://example.test\x07link\x1b]8;;\x07 \x1bPq#0\x1b\\\x1b[1;32mok\x1b[0m\x1b[12;",
                "link ok",
            ),
            ("a\x1b]8;;open\x1b]again", "a8;;openagain"),
            ("a\x1b\u{e9}b\x1b", "ab"),
        ] {
            assert_eq!(strip_ansi(raw), want, "{raw:?}");
        }
    }

    #[test]
    fn plain_text_is_borrowed() {
        assert!(matches!(plain_text("[31m\r\n"), Cow::Borrowed("[31m\r\n")));
        assert!(matches!(clean_diff(" +x\n"), Cow::Borrowed(" +x\n")));
        assert_eq!(
            clean_diff("\u{250a} review diffs\n+x"),
            "\u{250a} review diffs\n+x"
        );
        assert_eq!(owned_diff("\x1b[0m"), None);
    }
}
