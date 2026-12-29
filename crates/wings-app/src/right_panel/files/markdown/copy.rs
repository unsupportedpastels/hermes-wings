//! Select All spans the whole rendered document, not just the mounted list items.
use wings_transcript::markdown::{Block, Inline};
use wings_transcript::math::render_latex_math;

use super::{Cached, Parsed};

impl Cached {
    pub(in super::super) fn copy_text(&self) -> Option<String> {
        let Parsed::Ready { blocks, .. } = &self.parsed else {
            return None;
        };
        let mut out = String::new();
        append_blocks(blocks, &mut out);
        out.pop(); // separator after the last block
        Some(out)
    }
}

fn append_blocks(blocks: &[Block], out: &mut String) {
    for block in blocks {
        match block {
            Block::Heading { inlines, .. }
            | Block::Paragraph(inlines)
            | Block::Footnote { inlines, .. } => {
                append_inline(inlines, out);
                out.push('\n');
            }
            Block::BulletList(items) | Block::OrderedList { items, .. } => {
                for item in items {
                    if !item.inlines.is_empty() {
                        append_inline(&item.inlines, out);
                        out.push('\n');
                    }
                    append_blocks(&item.children, out);
                }
            }
            Block::Blockquote(inner) | Block::Callout { blocks: inner, .. } => {
                append_blocks(inner, out)
            }
            Block::Table { headers, rows } => {
                for row in std::iter::once(headers).chain(rows) {
                    for (i, cell) in row.iter().enumerate() {
                        if i > 0 {
                            out.push('\t');
                        }
                        append_inline(cell, out);
                    }
                    out.push('\n');
                }
            }
            Block::CodeBlock { code, .. } => {
                out.push_str(code);
                out.push('\n');
            }
            Block::MathBlock(expr) => {
                out.push_str(&render_latex_math(expr));
                out.push('\n');
            }
            Block::Rule => {}
        }
    }
}

fn append_inline(nodes: &[Inline], out: &mut String) {
    for node in nodes {
        match node {
            Inline::Bold(children) | Inline::Italic(children) | Inline::Strikethrough(children) => {
                append_inline(children, out)
            }
            Inline::Text(s)
            | Inline::Mention { text: s, .. }
            | Inline::Code(s)
            | Inline::Link { label: s, .. }
            | Inline::Image { alt: s, .. }
            | Inline::LinearIssue { identifier: s, .. }
            | Inline::FootnoteRef(s) => out.push_str(s),
            Inline::Math(expr) => out.push_str(&render_latex_math(expr)),
            Inline::GitHubPr { number, .. } => out.push_str(&format!("#{number}")),
        }
    }
}
