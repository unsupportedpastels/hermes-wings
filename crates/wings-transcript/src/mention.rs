//! Semantic `@mention` styling for group-chat markdown transcripts.
//!
//! Mirrors `plugins/hermes-bots/group-mention-text.tsx`, `group-rounds.ts`, and
//! `styles.css:974-984`: only recognized `@token` references outside code, math,
//! links, and images are colored (plain text, never pills). Stored text and
//! clipboard selection stay unchanged.

use std::collections::HashSet;

use gpui::{
    Div, ElementId, Hsla, InteractiveElement, ParentElement, Rgba, SharedString, Styled, div,
};
use wings_i18n::generated::strings;
use wings_tokens::generated::colors;
use wings_ui::Theme;
use wings_ui::tooltip::{TipKind, TooltipTimingExt as _, tooltip_view};

use crate::markdown::{Block, Inline, ListItem};

/// Classification of a recognized group-chat `@mention` (`styles.css:974-984`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MentionKind {
    /// Routed agent/member handle (`[data-ref='agent']`).
    Agent,
    /// Human handoff mention `@user` (`[data-ref='human']`).
    Human,
    /// Room-wide broadcast `@everyone` / `@all` (`[data-ref='broadcast']`).
    Broadcast,
}

/// Lightweight member identity snapshot used to match `@mention` handles.
#[derive(Clone, Copy, Debug)]
pub struct MentionMember<'a> {
    pub handle: &'a str,
    pub profile: &'a str,
    pub display_name: &'a str,
    pub is_local: bool,
}

fn mix_hsla_srgb(base: Hsla, weight: f32, target: Hsla) -> Hsla {
    let a = Rgba::from(base);
    let b = Rgba::from(target);
    let inv = 1.0 - weight;
    Rgba {
        r: (a.r * weight + b.r * inv).clamp(0.0, 1.0),
        g: (a.g * weight + b.g * inv).clamp(0.0, 1.0),
        b: (a.b * weight + b.b * inv).clamp(0.0, 1.0),
        a: (a.a * weight + b.a * inv).clamp(0.0, 1.0),
    }
    .into()
}

/// Returns the sRGB-mixed text color for `kind` (`styles.css:974-984`).
pub fn mention_color(kind: MentionKind, theme: &Theme) -> Hsla {
    let accent = theme.token_color("ui-accent", colors::UI_ACCENT);
    let warm = theme.token_color("ui-warm", colors::UI_WARM);
    let fg = theme.text_primary();
    match kind {
        MentionKind::Agent => mix_hsla_srgb(accent, 0.82, fg),
        MentionKind::Human => mix_hsla_srgb(warm, 0.82, fg),
        MentionKind::Broadcast => mix_hsla_srgb(fg, 0.70, accent),
    }
}

/// Returns Desktop's hover `title` tooltip copy for `kind` (`group-mention-text.tsx:43-47, 68`).
pub fn mention_title(kind: MentionKind) -> &'static str {
    match kind {
        MentionKind::Agent => strings::BOTS_GROUP_MENTION_BOT,
        MentionKind::Broadcast => strings::BOTS_GROUP_MENTION_EVERYONE,
        MentionKind::Human => strings::BOTS_GROUP_MENTION_USER,
    }
}

pub(crate) fn render_div(id: &str, text: &str, kind: MentionKind, theme: &Theme) -> Div {
    let tip = SharedString::new_static(mention_title(kind));
    let tip_theme = *theme;
    let elem_id = ElementId::Name(SharedString::from(format!("{id}-mention-{text}")));
    div()
        .min_w_0()
        .font_weight(Theme::weight_regular())
        .text_color(mention_color(kind, theme))
        .child(
            div()
                .id(elem_id)
                .debug_selector(|| "transcript-mention".to_owned())
                .min_w_0()
                .timed_tooltip(TipKind::Default, move |_, cx| {
                    tooltip_view(tip.clone(), tip_theme, cx)
                })
                .child(SharedString::from(text.to_owned())),
        )
}

fn collapse_form(raw: &str) -> String {
    raw.chars()
        .filter(|c| !c.is_whitespace() && *c != '_' && *c != '-')
        .flat_map(char::to_lowercase)
        .collect()
}

fn slug_form(raw: &str) -> String {
    let mut out = String::new();
    let mut dash = false;
    for ch in raw.trim().chars() {
        if ch.is_alphanumeric() {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
            dash = false;
        } else if !out.is_empty() && !dash {
            out.push('-');
            dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    out
}

fn add_forms(forms: &mut HashSet<String>, raw: &str) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return;
    }
    forms.insert(trimmed.to_lowercase());
    let collapsed = collapse_form(trimmed);
    if !collapsed.is_empty() {
        forms.insert(collapsed);
    }
    let slug = slug_form(trimmed);
    if !slug.is_empty() {
        forms.insert(slug);
    }
}

fn build_member_forms(members: &[MentionMember<'_>]) -> HashSet<String> {
    let mut forms = HashSet::new();
    for m in members {
        add_forms(&mut forms, m.handle);
        add_forms(&mut forms, m.profile);
        add_forms(&mut forms, m.display_name);
        if let Some(first) = m.display_name.split_whitespace().next() {
            add_forms(&mut forms, first);
        }
        if m.is_local {
            let base = if !m.profile.trim().is_empty() {
                m.profile.trim()
            } else {
                m.handle.trim()
            };
            if !base.is_empty() {
                forms.insert(format!("{}-local", base.to_lowercase()));
            }
        }
    }
    forms
}

fn classify_with_forms(token: &str, forms: &HashSet<String>) -> Option<MentionKind> {
    let lower = token.to_ascii_lowercase();
    if lower == "user" {
        return Some(MentionKind::Human);
    }
    if matches!(lower.as_str(), "everyone" | "all") {
        return Some(MentionKind::Broadcast);
    }
    forms.contains(&lower).then_some(MentionKind::Agent)
}

/// Classifies a lone `@token` (without the leading `@`) against `members`.
pub fn classify_mention(token: &str, members: &[MentionMember<'_>]) -> Option<MentionKind> {
    classify_with_forms(token, &build_member_forms(members))
}

fn is_mention_start(b: u8) -> bool {
    b.is_ascii_alphanumeric()
}

fn is_mention_cont(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')
}

fn is_preceding_email_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'%' | b'+' | b'-')
}

fn split_text_mentions(text: &str, forms: &HashSet<String>, out: &mut Vec<Inline>) {
    let bytes = text.as_bytes();
    let mut last = 0;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'@' && (i == 0 || !is_preceding_email_char(bytes[i - 1])) {
            let tok_start = i + 1;
            if tok_start < bytes.len() && is_mention_start(bytes[tok_start]) {
                let mut end = tok_start + 1;
                while end < bytes.len() && is_mention_cont(bytes[end]) {
                    end += 1;
                }
                while end > tok_start && matches!(bytes[end - 1], b'.' | b'-' | b'_') {
                    let candidate = &text[tok_start..end];
                    if classify_with_forms(candidate, forms).is_some() {
                        break;
                    }
                    end -= 1;
                }
                let token = &text[tok_start..end];
                if !token.is_empty()
                    && let Some(kind) = classify_with_forms(token, forms)
                {
                    if i > last {
                        out.push(Inline::Text(text[last..i].to_owned()));
                    }
                    out.push(Inline::Mention {
                        text: text[i..end].to_owned(),
                        kind,
                    });
                    last = end;
                    i = end;
                    continue;
                }
            }
        }
        i += 1;
    }
    if last == 0 {
        out.push(Inline::Text(text.to_owned()));
    } else if last < text.len() {
        out.push(Inline::Text(text[last..].to_owned()));
    }
}

fn decorate_inlines(inlines: &mut Vec<Inline>, forms: &HashSet<String>) {
    let mut next = Vec::with_capacity(inlines.len());
    for node in std::mem::take(inlines) {
        match node {
            Inline::Text(text) if text.contains('@') => {
                split_text_mentions(&text, forms, &mut next)
            }
            Inline::Bold(mut inner) => {
                decorate_inlines(&mut inner, forms);
                next.push(Inline::Bold(inner));
            }
            Inline::Italic(mut inner) => {
                decorate_inlines(&mut inner, forms);
                next.push(Inline::Italic(inner));
            }
            Inline::Strikethrough(mut inner) => {
                decorate_inlines(&mut inner, forms);
                next.push(Inline::Strikethrough(inner));
            }
            other => next.push(other),
        }
    }
    *inlines = next;
}

fn decorate_items(items: &mut [ListItem], forms: &HashSet<String>) {
    for item in items {
        decorate_inlines(&mut item.inlines, forms);
        decorate_blocks_inner(&mut item.children, forms);
    }
}

fn decorate_blocks_inner(blocks: &mut [Block], forms: &HashSet<String>) {
    for block in blocks {
        match block {
            Block::Heading { inlines, .. }
            | Block::Paragraph(inlines)
            | Block::Footnote { inlines, .. } => decorate_inlines(inlines, forms),
            Block::BulletList(items) | Block::OrderedList { items, .. } => {
                decorate_items(items, forms);
            }
            Block::Blockquote(inner) | Block::Callout { blocks: inner, .. } => {
                decorate_blocks_inner(inner, forms);
            }
            Block::Table { headers, rows } => {
                for cell in headers {
                    decorate_inlines(cell, forms);
                }
                for row in rows {
                    for cell in row {
                        decorate_inlines(cell, forms);
                    }
                }
            }
            Block::CodeBlock { .. } | Block::MathBlock(_) | Block::Rule => {}
        }
    }
}

/// Rewrites recognized `@mention` substrings inside prose blocks into [`Inline::Mention`].
pub fn decorate_blocks(blocks: &mut [Block], members: &[MentionMember<'_>]) {
    let forms = build_member_forms(members);
    decorate_blocks_inner(blocks, &forms);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::markdown::parse_markdown;

    fn sample_members() -> Vec<MentionMember<'static>> {
        vec![
            MentionMember {
                handle: "ada",
                profile: "ada",
                display_name: "Ada Lovelace",
                is_local: true,
            },
            MentionMember {
                handle: "ops-bot",
                profile: "ops",
                display_name: "Ops Bot",
                is_local: false,
            },
        ]
    }

    #[test]
    fn classifies_agent_human_broadcast_and_skips_unknown() {
        let members = sample_members();
        assert_eq!(classify_mention("ada", &members), Some(MentionKind::Agent));
        assert_eq!(classify_mention("Ada", &members), Some(MentionKind::Agent));
        assert_eq!(
            classify_mention("ada-local", &members),
            Some(MentionKind::Agent)
        );
        assert_eq!(
            classify_mention("opsbot", &members),
            Some(MentionKind::Agent)
        );
        assert_eq!(classify_mention("user", &members), Some(MentionKind::Human));
        assert_eq!(
            classify_mention("everyone", &members),
            Some(MentionKind::Broadcast)
        );
        assert_eq!(
            classify_mention("all", &members),
            Some(MentionKind::Broadcast)
        );
        assert_eq!(classify_mention("nobody", &members), None);
        assert_eq!(classify_mention("ops-local", &members), None);
    }

    #[test]
    fn decorates_prose_and_skips_code_and_emails() {
        let members = sample_members();
        let mut blocks =
            parse_markdown("Hi @ada, cc @user and @everyone! Mail a@ada.com or `@ada` or @ghost.");
        decorate_blocks(&mut blocks, &members);
        let Block::Paragraph(inlines) = &blocks[0] else {
            panic!("expected paragraph");
        };
        assert!(inlines.contains(&Inline::Mention {
            text: "@ada".into(),
            kind: MentionKind::Agent,
        }));
        assert!(inlines.contains(&Inline::Mention {
            text: "@user".into(),
            kind: MentionKind::Human,
        }));
        assert!(inlines.contains(&Inline::Mention {
            text: "@everyone".into(),
            kind: MentionKind::Broadcast,
        }));
        assert!(inlines.contains(&Inline::Code("@ada".into())));
        assert!(!inlines.iter().any(|n| matches!(
            n,
            Inline::Mention { text, .. } if text == "@ghost" || text.contains("ada.com")
        )));
    }

    #[test]
    fn broadcast_uses_the_regular_prose_advance() {
        let mut node = render_div("t", "@everyone", MentionKind::Broadcast, &Theme::dark());
        assert_eq!(node.style().text.font_weight, Some(Theme::weight_regular()));
    }

    #[test]
    fn mention_colors_differ_from_plain_text_in_both_modes() {
        for theme in [Theme::light(), Theme::dark()] {
            let fg = theme.text_primary();
            assert_ne!(mention_color(MentionKind::Agent, &theme), fg);
            assert_ne!(mention_color(MentionKind::Human, &theme), fg);
            assert_ne!(mention_color(MentionKind::Broadcast, &theme), fg);
            assert_ne!(
                mention_color(MentionKind::Agent, &theme),
                mention_color(MentionKind::Broadcast, &theme)
            );
        }
    }

    #[test]
    fn mention_titles_match_desktop_group_mention_text() {
        assert_eq!(
            mention_title(MentionKind::Agent),
            "Agent in this group chat"
        );
        assert_eq!(
            mention_title(MentionKind::Broadcast),
            "Everyone in the group chat"
        );
        assert_eq!(
            mention_title(MentionKind::Human),
            "You — the group chat is waiting on a human"
        );
        for theme in [Theme::light(), Theme::dark()] {
            let mut el = render_div("m-0", "@ada", MentionKind::Agent, &theme);
            assert_eq!(
                el.style().text.color,
                Some(mention_color(MentionKind::Agent, &theme))
            );
        }
    }
}
