//! Text of a previewed file, kept exactly as it was read.

use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use wings_transcript::file_colors::{CodeColors, HighlightSpan};
use wings_ui::Theme;

use super::api::display_text;

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// Longest part of a line that is drawn.
const MAX_LINE_CHARS: usize = 2_000;
/// Largest text that gets syntax colors.
const MAX_COLOR_BYTES: usize = 1024 * 1024;
/// Longest line the editor takes.
const MAX_EDIT_LINE: usize = 10_000;

/// A file's text and where its lines start. Lines are prepared only when they are drawn, so the
/// length of a file costs nothing on screen.
#[derive(Clone, Debug)]
pub(crate) struct Doc {
    id: u64,
    body: Arc<str>,
    starts: Arc<[u32]>,
    /// The longest line, which decides how far the text scrolls sideways.
    widest: usize,
    longest: usize,
    colors: Option<CodeColors>,
    /// None when neither the filename nor the read specified a grammar.
    wrap_hint: Option<bool>,
    editable: bool,
}

impl Doc {
    pub(crate) fn new(body: &str) -> Self {
        let mut starts = vec![0];
        starts.extend(body.match_indices('\n').map(|(i, _)| i as u32 + 1));
        let (mut widest, mut longest) = (0, 0);
        for (i, start) in starts.iter().enumerate() {
            let end = starts.get(i + 1).map_or(body.len(), |e| *e as usize);
            let len = end - *start as usize;
            if len > longest {
                (widest, longest) = (i, len);
            }
        }
        Self {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            body: body.into(),
            starts: starts.into(),
            widest,
            longest,
            colors: None,
            wrap_hint: None,
            editable: longest <= MAX_EDIT_LINE && !body.contains(char::REPLACEMENT_CHARACTER),
        }
    }
    pub(crate) const fn id(&self) -> u64 {
        self.id
    }
    pub(crate) const fn longest(&self) -> usize {
        self.longest
    }
    /// Finds the syntax colors for a file called `name`.
    pub(crate) fn colored(self, name: &str) -> Self {
        self.for_preview(name, "")
    }
    pub(super) fn for_preview(mut self, name: &str, language: &str) -> Self {
        self.wrap_hint = wraps_source(name, language);
        let ext = name
            .rsplit_once('.')
            .filter(|_| self.body.len() <= MAX_COLOR_BYTES);
        self.colors = ext.and_then(|(_, ext)| CodeColors::scan(&self.body, &ext.to_lowercase()));
        self
    }
    pub(crate) const fn is_colored(&self) -> bool {
        self.colors.is_some()
    }
    pub(crate) fn text(&self) -> &str {
        &self.body
    }
    pub(crate) fn count(&self) -> usize {
        self.starts.len()
    }
    pub(crate) const fn widest(&self) -> usize {
        self.widest
    }
    pub(super) fn wraps(&self) -> bool {
        self.wraps_or(true)
    }
    pub(super) fn wraps_or(&self, fallback: bool) -> bool {
        self.wrap_hint.unwrap_or(fallback)
    }
    /// A save without a readback keeps only the source layout. Recompute
    /// colors, line positions and edit eligibility from the new bytes.
    pub(super) fn saved(text: &str, path: &str, wraps: bool) -> Self {
        let mut doc = Self::new(text).colored(path);
        doc.wrap_hint.get_or_insert(wraps);
        doc
    }
    pub(super) fn range(&self, at: usize) -> Range<usize> {
        let Some(start) = self.starts.get(at) else {
            return 0..0;
        };
        let end = self.starts.get(at + 1);
        let end = end.map_or(self.body.len(), |e| *e as usize);
        let line = &self.body[*start as usize..end];
        let line = line.strip_suffix('\n').unwrap_or(line);
        let line = line.strip_suffix('\r').unwrap_or(line);
        *start as usize..*start as usize + line.len()
    }
    /// Map an unchanged line through a disk edit. Prefer an intact prefix or suffix
    /// (including repeated lines), then the closest exact line for multiple edits.
    pub(super) fn moved_line(&self, at: usize, next: &Self) -> Option<usize> {
        self.starts.get(at)?;
        let span = self.range(at);
        let line = &self.text()[span.clone()];
        let same = |&i: &usize| &next.text()[next.range(i)] == line;
        if at < next.count() && same(&at) && next.text().starts_with(&self.text()[..span.end]) {
            return Some(at);
        }
        if let Some(i) = next.count().checked_sub(self.count() - at)
            && same(&i)
            && next.text().ends_with(&self.text()[span.start..])
        {
            return Some(i);
        }
        next.text()
            .lines()
            .enumerate()
            .filter(|(_, text)| *text == line)
            .map(|(i, _)| i)
            .min_by_key(|i| i.abs_diff(at))
    }
    /// Line `at` as it is drawn.
    pub(crate) fn line(&self, at: usize) -> String {
        display_text(&self.body[self.range(at)], MAX_LINE_CHARS)
    }
    /// The text of `lines` as it is in the file.
    pub(crate) fn raw(&self, lines: std::ops::RangeInclusive<usize>) -> &str {
        if *lines.start() == 0 && lines.end() + 1 >= self.count() {
            return &self.body;
        }
        &self.body[self.range(*lines.start()).start..self.range(*lines.end()).end]
    }
    /// The styled parts of line `at` as it is drawn.
    pub(crate) fn styles(&self, at: usize, theme: &Theme) -> Vec<HighlightSpan> {
        let Some(colors) = &self.colors else {
            return Vec::new();
        };
        let range = self.range(at);
        let raw = &self.body[range.clone()];
        let drawn = |to: usize| display_text(&raw[..to], MAX_LINE_CHARS).len();
        let spans = colors.within(range, theme).into_iter();
        spans
            .map(|(r, style)| (drawn(r.start)..drawn(r.end), style))
            .filter(|(r, _)| !r.is_empty())
            .collect()
    }
    /// Whether the text can be edited and saved without changing anything the user did not. Bytes
    /// that are not UTF-8 arrive as a replacement mark, and saving would lose them.
    pub(crate) const fn is_editable(&self) -> bool {
        self.editable
    }
}

/// A recognized file name wins over the fallback language of the read. This
/// is independent of whether the syntax colorer knows the grammar or ran at all.
fn wraps_source(path: &str, language: &str) -> Option<bool> {
    let base = path.rsplit(['/', '\\']).next().unwrap_or_default().trim();
    let token = base
        .rsplit_once('.')
        .filter(|(stem, _)| !stem.is_empty())
        .map_or(base, |(_, ext)| ext);
    match token.to_ascii_lowercase().as_str() {
        "md" | "markdown" | "mdx" => Some(true),
        "astro" | "bash" | "c" | "cc" | "cfg" | "cjs" | "clj" | "cpp" | "cs" | "css" | "cxx"
        | "dart" | "dockerfile" | "ex" | "exs" | "fish" | "go" | "gql" | "graphql" | "h"
        | "hpp" | "hs" | "htm" | "html" | "ini" | "java" | "jl" | "js" | "json" | "json5"
        | "jsonc" | "jsx" | "kt" | "kts" | "less" | "lua" | "makefile" | "mjs" | "ml" | "mts"
        | "nix" | "php" | "pl" | "proto" | "ps1" | "py" | "pyi" | "r" | "rb" | "rs" | "sass"
        | "scala" | "scss" | "sh" | "sql" | "svelte" | "swift" | "tf" | "toml" | "ts" | "tsx"
        | "vue" | "xml" | "yaml" | "yml" | "zig" | "zsh" => Some(false),
        _ if language.is_empty() => None,
        _ => Some(matches!(language, "text" | "markdown" | "mdx")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_are_split_and_drawn_as_text() {
        let doc = Doc::new("one\r\n\n\tthree\u{7}\nlonger line\n");
        let lines: Vec<String> = (0..doc.count()).map(|i| doc.line(i)).collect();
        assert_eq!(lines, ["one", "", "    three\u{fffd}", "longer line", ""]);
        assert_eq!((doc.widest(), doc.line(9)), (3, String::new()));
        assert_eq!(Doc::new("").count(), 1);
        assert_eq!(Doc::new("a\nb").line(1), "b");
        assert_eq!((doc.raw(1..=2), doc.raw(0..=0)), ("\n\tthree\u{7}", "one"));
        assert_eq!(doc.raw(0..=4), doc.text());
        assert_eq!(Doc::new(&"x".repeat(9_000)).line(0).len(), MAX_LINE_CHARS);
    }

    #[test]
    fn colors_follow_the_text_as_it_is_drawn() {
        let doc = Doc::new("x\n\tlet a = \"é\";\n").colored("main.RS");
        let line = doc.line(1);
        let styled: Vec<String> = doc
            .styles(1, &Theme::light())
            .into_iter()
            .map(|(r, _)| line[r].to_owned())
            .collect();
        assert!(styled.contains(&"let".to_owned()) && styled.contains(&"\"é\"".to_owned()));
        assert!(
            Doc::new("let a;")
                .colored("notes.xyz")
                .styles(0, &Theme::light())
                .is_empty()
        );
    }

    #[test]
    fn text_that_would_be_damaged_is_not_editable() {
        assert!(Doc::new("\u{feff}é\r\n").is_editable());
        assert!(!Doc::new("caf\u{fffd}").is_editable());
        assert!(!Doc::new(&"x".repeat(MAX_EDIT_LINE + 1)).is_editable());
    }
}
