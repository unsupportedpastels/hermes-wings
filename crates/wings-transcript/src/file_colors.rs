//! Syntax colors for a file shown outside a chat.

use std::ops::Range;
use std::sync::Arc;

use gpui::Hsla;
use wings_ui::Theme;

pub use crate::syntax::HighlightSpan;
use crate::syntax::{Lang, TokenSpan, code_ink, scan_tokens, style_for};

/// Colors of a whole file, found once and used line by line.
#[derive(Clone, Debug)]
pub struct CodeColors(Arc<[TokenSpan]>);

impl CodeColors {
    /// Whether `tag` (a language name or file extension) has syntax colors.
    pub fn supports(tag: &str) -> bool {
        crate::syntax::is_known_language(tag)
    }
    /// Reads `code`, whose language is named by a tag or file extension. `None` for a language
    /// without colors.
    pub fn scan(code: &str, tag: &str) -> Option<Self> {
        let lang = Lang::from_tag(tag)?;
        Some(Self(scan_tokens(code, lang).into()))
    }
    /// The styled parts of `range`, counted from its start.
    pub fn within(&self, range: Range<usize>, theme: &Theme) -> Vec<HighlightSpan> {
        let from = self.0.partition_point(|(r, _)| r.end <= range.start);
        self.0[from..]
            .iter()
            .take_while(|(r, _)| r.start < range.end)
            .map(|(r, kind)| {
                let (start, end) = (r.start.max(range.start), r.end.min(range.end));
                let part = start - range.start..end - range.start;
                (part, style_for(*kind, theme))
            })
            .collect()
    }
    /// The color of everything else.
    pub fn ink(theme: &Theme) -> Hsla {
        code_ink(theme)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colors_are_cut_to_the_line_asked_for() {
        let code = "fn a() {}\n/* one\ntwo */ let b;\n";
        let theme = Theme::light();
        let colors = CodeColors::scan(code, "rs").expect("Rust");
        let line = |text: &str| {
            let at = code.find(text).expect(text);
            colors.within(at..at + text.len(), &theme)
        };
        // A comment over two lines colors its part of each.
        assert_eq!(line("/* one")[0].0, 0..6);
        let second = line("two */ let b;");
        assert_eq!((second[0].0.clone(), second[1].0.clone()), (0..6, 7..10));
        assert_ne!(second[0].1.color, second[1].1.color);
        assert!(CodeColors::scan(code, "unknown").is_none());
    }
}
