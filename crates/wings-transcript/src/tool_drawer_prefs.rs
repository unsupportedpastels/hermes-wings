//! App-wide tool-row display preferences (`6ecdb1f` `store/tool-view.ts`, applied by
//! `tool/fallback.tsx:588-591,679-684`): hide code diffs and show technical payloads.

use std::borrow::Cow;
use std::cell::Cell;
use wings_ui::scale::{chat_px, px};

use gpui::{Div, InteractiveElement, ParentElement, SharedString, Styled, div};
use wings_tokens::code_colors;
use wings_tokens::generated::line_height_px;
use wings_ui::Theme;
use wings_ui::theme::FONT_MONO;

use crate::cards::{TOOL_COUNT_LABEL_FONT_SIZE_PX, tabular_nums};
use crate::model::{ToolCallItem, ToolCallStatus};
use crate::turn_layout::is_file_edit;

/// Display preferences shared by every tool row in the app.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct ToolDrawerPrefs {
    /// Shows file edits as a one-line `+N −M` summary instead of their code.
    pub hide_code_diffs: bool,
    /// Shows the raw tool arguments and result in expanded tool rows.
    pub technical: bool,
}

thread_local! {
    // GPUI renders and mutates views on one thread, so this is one value per app.
    static ACTIVE: Cell<ToolDrawerPrefs> = const {
        Cell::new(ToolDrawerPrefs { hide_code_diffs: false, technical: false })
    };
}

/// Returns the active tool-row preferences.
pub fn tool_drawer_prefs() -> ToolDrawerPrefs {
    ACTIVE.get()
}

/// Replaces the active tool-row preferences, returning `true` when they changed.
pub fn set_tool_drawer_prefs(next: ToolDrawerPrefs) -> bool {
    ACTIVE.replace(next) != next
}

impl ToolDrawerPrefs {
    /// True when `item` is a file edit whose code must stay hidden.
    pub(crate) fn hides_edit(self, item: &ToolCallItem) -> bool {
        self.hide_code_diffs && is_file_edit(&item.name)
    }

    /// True when `item` is a one-line summary without a drawer. Failed edits still open so
    /// their explanation stays reachable (`fallback.tsx:588`).
    pub(crate) fn summary_only(self, item: &ToolCallItem) -> bool {
        self.hides_edit(item) && item.status != ToolCallStatus::Error
    }

    /// True when `item` is a landed file edit that shows its diff, which stands alone: no path
    /// or note is drawn under it (`fallback.tsx:661-662`).
    pub(crate) fn diff_alone(self, item: &ToolCallItem) -> bool {
        !self.hide_code_diffs
            && item.status == ToolCallStatus::Done
            && is_file_edit(&item.name)
            && item
                .inline_diff
                .as_deref()
                .is_some_and(|d| !d.trim().is_empty())
    }

    /// True when the raw payload is shown even beside structured output (`fallback.tsx:591`).
    pub(crate) fn shows_payload(self, item: &ToolCallItem) -> bool {
        self.technical && !self.hides_edit(item)
    }

    /// Returns `item.result_json` safe to show in the raw fallback.
    ///
    /// When hiding code diffs on a file edit, diff fields are stripped from the JSON object in
    /// both normal and technical modes, and payloads with no remaining explanation (such as
    /// `{"ok":false,"diff":"..."}`) collapse to `None`.
    pub(crate) fn visible_result_json<'a>(self, item: &'a ToolCallItem) -> Option<Cow<'a, str>> {
        let raw = item
            .result_json
            .as_deref()
            .filter(|s| !s.trim().is_empty())?;
        if !self.hides_edit(item) {
            return Some(Cow::Borrowed(raw));
        }
        filter_hidden_edit_result(raw).map(Cow::Owned)
    }
}

const MAX_JSON_DEPTH: usize = 16;

/// File-edit diff keys omitted from raw-JSON fallbacks (`tool.rs:431-437` and edit payloads).
fn is_hidden_edit_key(key: &str) -> bool {
    matches!(
        key,
        "diff" | "inline_diff" | "patch" | "unified_diff" | "old_string" | "new_string"
    )
}

fn filter_hidden_edit_result(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.starts_with('{') {
        return filter_hidden_edit_object(trimmed);
    }
    if trimmed.starts_with('"') {
        let mut parser = JsonFilter::new(trimmed);
        let (_, inner) = parser.parse_string(true)?;
        parser.skip_ws();
        if parser.pos == parser.bytes.len() {
            return filter_hidden_edit_object(inner.trim());
        }
    }
    None
}

fn filter_hidden_edit_object(raw: &str) -> Option<String> {
    let mut parser = JsonFilter::new(raw);
    parser.skip_ws();
    let val = parser.parse_object(0, true)?;
    parser.skip_ws();
    (parser.pos == parser.bytes.len() && val.meaningful).then_some(val.json)
}

struct FilteredVal {
    json: String,
    meaningful: bool,
}

struct JsonFilter<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonFilter<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            src,
            bytes: src.as_bytes(),
            pos: 0,
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\r' | b'\n')) {
            self.pos += 1;
        }
    }

    fn consume_digits(&mut self) {
        while self.peek().is_some_and(|b| b.is_ascii_digit()) {
            self.pos += 1;
        }
    }

    fn parse_hex4(&mut self) -> Option<u16> {
        let end = self.pos.checked_add(4)?;
        let slice = self.bytes.get(self.pos..end)?;
        if !slice.iter().all(u8::is_ascii_hexdigit) {
            return None;
        }
        let hex = std::str::from_utf8(slice).ok()?;
        self.pos = end;
        u16::from_str_radix(hex, 16).ok()
    }

    fn parse_escape(&mut self) -> Option<char> {
        let esc = self.peek()?;
        self.pos += 1;
        match esc {
            b'"' => Some('"'),
            b'\\' => Some('\\'),
            b'/' => Some('/'),
            b'b' => Some('\x08'),
            b'f' => Some('\x0c'),
            b'n' => Some('\n'),
            b'r' => Some('\r'),
            b't' => Some('\t'),
            b'u' => {
                let code = self.parse_hex4()?;
                if (0xD800..=0xDBFF).contains(&code) {
                    if !self.src[self.pos..].starts_with("\\u") {
                        return None;
                    }
                    self.pos += 2;
                    let low = self.parse_hex4()?;
                    if !(0xDC00..=0xDFFF).contains(&low) {
                        return None;
                    }
                    let cp =
                        0x10000 + ((u32::from(code) - 0xD800) << 10) + (u32::from(low) - 0xDC00);
                    char::from_u32(cp)
                } else if (0xDC00..=0xDFFF).contains(&code) {
                    None
                } else {
                    char::from_u32(u32::from(code))
                }
            }
            _ => None,
        }
    }

    fn parse_string(&mut self, decode: bool) -> Option<(&'a str, String)> {
        let start = self.pos;
        if self.peek() != Some(b'"') {
            return None;
        }
        self.pos += 1;
        let mut out = String::new();
        while let Some(b) = self.peek() {
            match b {
                b'"' => {
                    self.pos += 1;
                    return Some((&self.src[start..self.pos], out));
                }
                0x00..=0x1f => return None,
                b'\\' => {
                    self.pos += 1;
                    let ch = self.parse_escape()?;
                    if decode {
                        out.push(ch);
                    }
                }
                0x20..=0x7f => {
                    self.pos += 1;
                    if decode {
                        out.push(char::from(b));
                    }
                }
                _ => {
                    let ch = self.src[self.pos..].chars().next()?;
                    self.pos += ch.len_utf8();
                    if decode {
                        out.push(ch);
                    }
                }
            }
        }
        None
    }

    fn parse_literal(
        &mut self,
        lit: &'static str,
        meaningful: bool,
        keep: bool,
    ) -> Option<FilteredVal> {
        if !self.src[self.pos..].starts_with(lit) {
            return None;
        }
        self.pos += lit.len();
        Some(FilteredVal {
            json: if keep { lit.to_owned() } else { String::new() },
            meaningful: keep && meaningful,
        })
    }

    fn parse_number(&mut self, keep: bool) -> Option<FilteredVal> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek()? {
            b'0' => self.pos += 1,
            b'1'..=b'9' => self.consume_digits(),
            _ => return None,
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            if !self.peek().is_some_and(|b| b.is_ascii_digit()) {
                return None;
            }
            self.consume_digits();
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !self.peek().is_some_and(|b| b.is_ascii_digit()) {
                return None;
            }
            self.consume_digits();
        }
        Some(FilteredVal {
            json: if keep {
                self.src[start..self.pos].to_owned()
            } else {
                String::new()
            },
            meaningful: keep,
        })
    }

    fn parse_value(&mut self, depth: usize, keep: bool) -> Option<FilteredVal> {
        match self.peek()? {
            b'{' => self.parse_object(depth, keep),
            b'[' => self.parse_array(depth, keep),
            b'"' => {
                let (raw, decoded) = self.parse_string(keep)?;
                Some(FilteredVal {
                    json: if keep { raw.to_owned() } else { String::new() },
                    meaningful: keep && !decoded.trim().is_empty(),
                })
            }
            b't' => self.parse_literal("true", true, keep),
            b'f' => self.parse_literal("false", true, keep),
            b'n' => self.parse_literal("null", false, keep),
            b'-' | b'0'..=b'9' => self.parse_number(keep),
            _ => None,
        }
    }

    fn parse_object(&mut self, depth: usize, keep: bool) -> Option<FilteredVal> {
        if depth >= MAX_JSON_DEPTH || self.peek() != Some(b'{') {
            return None;
        }
        self.pos += 1;
        self.skip_ws();
        let mut out = if keep {
            String::from("{")
        } else {
            String::new()
        };
        if self.peek() == Some(b'}') {
            self.pos += 1;
            if keep {
                out.push('}');
            }
            return Some(FilteredVal {
                json: out,
                meaningful: false,
            });
        }
        let mut count = 0usize;
        let mut meaningful = false;
        loop {
            let (raw_key, key) = self.parse_string(keep)?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return None;
            }
            self.pos += 1;
            self.skip_ws();
            let keep_field = keep && !is_hidden_edit_key(&key);
            let val = self.parse_value(depth + 1, keep_field)?;
            if keep_field {
                if !matches!(key.as_str(), "ok" | "success") && val.meaningful {
                    meaningful = true;
                }
                if count > 0 {
                    out.push(',');
                }
                out.push_str(raw_key);
                out.push(':');
                out.push_str(&val.json);
                count += 1;
            }
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                    self.skip_ws();
                }
                Some(b'}') => {
                    self.pos += 1;
                    break;
                }
                _ => return None,
            }
        }
        if keep {
            out.push('}');
        }
        Some(FilteredVal {
            json: out,
            meaningful,
        })
    }

    fn parse_array(&mut self, depth: usize, keep: bool) -> Option<FilteredVal> {
        if depth >= MAX_JSON_DEPTH || self.peek() != Some(b'[') {
            return None;
        }
        self.pos += 1;
        self.skip_ws();
        let mut out = if keep {
            String::from("[")
        } else {
            String::new()
        };
        if self.peek() == Some(b']') {
            self.pos += 1;
            if keep {
                out.push(']');
            }
            return Some(FilteredVal {
                json: out,
                meaningful: false,
            });
        }
        let mut count = 0usize;
        let mut meaningful = false;
        loop {
            let val = self.parse_value(depth + 1, keep)?;
            if keep {
                meaningful |= val.meaningful;
                if count > 0 {
                    out.push(',');
                }
                out.push_str(&val.json);
                count += 1;
            }
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                    self.skip_ws();
                }
                Some(b']') => {
                    self.pos += 1;
                    break;
                }
                _ => return None,
            }
        }
        if keep {
            out.push(']');
        }
        Some(FilteredVal {
            json: out,
            meaningful,
        })
    }
}

#[derive(Clone, Copy)]
enum HunkState {
    Outside,
    Counted { old: usize, new: usize },
    Unbounded,
}

impl HunkState {
    fn from_counts(old: usize, new: usize) -> Self {
        if old == 0 && new == 0 {
            Self::Outside
        } else {
            Self::Counted { old, new }
        }
    }

    fn step(self, d_old: usize, d_new: usize) -> Self {
        match self {
            Self::Counted { old, new } => {
                Self::from_counts(old.saturating_sub(d_old), new.saturating_sub(d_new))
            }
            other => other,
        }
    }
}

fn parse_ascii_usize(s: &str) -> Option<usize> {
    (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        .then(|| s.parse().ok())
        .flatten()
}

fn parse_span_count(span: &str) -> Option<usize> {
    let (start, count) = match span.split_once(',') {
        Some((start, count)) => (start, parse_ascii_usize(count)?),
        None => (span, 1),
    };
    parse_ascii_usize(start)?;
    Some(count)
}

fn parse_hunk_counts(line: &str) -> Option<(usize, usize)> {
    let rest = line.strip_prefix("@@ -")?;
    let (old_span, rest) = rest.split_once(" +")?;
    let (new_span, _) = rest.split_once(" @@")?;
    Some((parse_span_count(old_span)?, parse_span_count(new_span)?))
}

fn is_diff_file_header(line: &str) -> bool {
    line.strip_prefix("---")
        .or_else(|| line.strip_prefix("+++"))
        .is_some_and(|rest| rest.starts_with([' ', '\t']))
}

/// Counts `(added, removed)` diff lines, ignoring `+++`/`---` file headers outside hunks.
pub fn count_diff_lines(diff: &str) -> (usize, usize) {
    let mut added = 0;
    let mut removed = 0;
    let mut hunk = HunkState::Outside;
    for line in diff.lines() {
        if let Some((old, new)) = parse_hunk_counts(line) {
            hunk = HunkState::from_counts(old, new);
            continue;
        }
        if line == "@@" || line.strip_prefix("@@ ").is_some_and(|r| r.contains("@@")) {
            hunk = HunkState::Unbounded;
            continue;
        }
        if line.starts_with("diff --git ") || line.starts_with("index ") {
            hunk = HunkState::Outside;
            continue;
        }
        let (in_old, in_new) = match hunk {
            HunkState::Outside => (false, false),
            HunkState::Counted { old, new } => (old > 0, new > 0),
            HunkState::Unbounded => (true, true),
        };
        if line.starts_with('+') && (in_new || !is_diff_file_header(line)) {
            added += 1;
            hunk = hunk.step(0, 1);
        } else if line.starts_with('-') && (in_old || !is_diff_file_header(line)) {
            removed += 1;
            hunk = hunk.step(1, 0);
        } else if line.starts_with(' ') || line.is_empty() {
            hunk = hunk.step(1, 1);
        } else if !line.starts_with('\\') {
            hunk = HunkState::Outside;
        }
    }
    (added, removed)
}

/// Returns the non-zero line counts for a settled file edit, or `None` when there are none.
pub(crate) fn diff_stats(item: &ToolCallItem) -> Option<(usize, usize)> {
    if item.status == ToolCallStatus::Running || !is_file_edit(&item.name) {
        return None;
    }
    item.inline_diff
        .as_deref()
        .map(count_diff_lines)
        .filter(|counts| *counts != (0, 0))
}

/// Builds the `+N −M` header summary (`fallback.tsx:787-792`).
pub(crate) fn build_diff_stats((added, removed): (usize, usize), theme: &Theme) -> Div {
    let mut row = div()
        .flex_none()
        .flex()
        .items_center()
        .gap(px(4.0))
        .whitespace_nowrap()
        .font_family(FONT_MONO)
        .font_features(tabular_nums())
        .text_size(chat_px(TOOL_COUNT_LABEL_FONT_SIZE_PX))
        .line_height(chat_px(line_height_px::CONVERSATION_CAPTION_LINE_HEIGHT))
        .debug_selector(|| "transcript-tool-diff-stats".to_owned());
    for (sign, count, color) in [
        ('+', added, theme.color(code_colors::ADDED)),
        ('−', removed, theme.color(code_colors::REMOVED)),
    ] {
        if count > 0 {
            row = row.child(
                div()
                    .text_color(color)
                    .child(SharedString::from(format!("{sign}{count}"))),
            );
        }
    }
    row
}

#[cfg(test)]
#[path = "tool_drawer_prefs_tests.rs"]
mod tests;
