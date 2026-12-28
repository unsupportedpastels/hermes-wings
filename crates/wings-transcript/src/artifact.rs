//! Artifacts: generated pages, graphics and long code that a reply holds, shown as a card instead of
//! a wall of code (`lib/artifact-detect.ts`, `store/artifacts.ts`, `artifact-card.tsx`).
//!
//! The transcript is the only copy. The index is rebuilt from it, so a card means the same after a
//! reload as it did while the reply streamed.

use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::sync::Arc;
use wings_ui::scale::{chat_px, px};

use gpui::{
    Div, ElementId, FontWeight, HighlightStyle, InteractiveElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, div, prelude::FluentBuilder,
};
use wings_i18n::generated::strings;
use wings_i18n::text;
use wings_icons::generated::Icon;
use wings_tokens::generated::{colors, font_size, radius};
use wings_ui::Theme;
use wings_ui::icon::icon;

use crate::markdown::{Block, ListItem};
use crate::markdown_render::BlockRenderCtx;
use crate::model::{MessageRole, TranscriptAction, TranscriptMessage, on_click_action};

const HTML_DOC_MIN_CHARS: usize = 160;
const HTML_FRAGMENT_MIN_CHARS: usize = 1200;
const SVG_MIN_CHARS: usize = 2000;
const CODE_MIN_LINES: usize = 48;
const CODE_MIN_CHARS: usize = 3000;
const TITLE_HEAD_CHARS: usize = 2000;
const TITLE_MAX_CHARS: usize = 80;
const MAX_ARTIFACTS: usize = 24;
const MAX_VERSIONS: usize = 20;
const CARD_LINE_PX: f32 = 20.5;
const CARD_MAX_WIDTH_PX: f32 = 448.0;

/// Fences that are prose or terminal output, or that have their own renderer.
const NOT_ARTIFACTS: &[&str] = &[
    "",
    "console",
    "diff",
    "listing",
    "log",
    "logs",
    "markdown",
    "md",
    "mermaid",
    "output",
    "patch",
    "plain",
    "plaintext",
    "shell-session",
    "stdout",
    "text",
    "txt",
];
const COMMON_CODE: &[&str] = &[
    "bash",
    "c",
    "cpp",
    "css",
    "go",
    "html",
    "java",
    "javascript",
    "js",
    "json",
    "jsx",
    "php",
    "python",
    "py",
    "ruby",
    "rust",
    "rs",
    "sh",
    "sql",
    "swift",
    "tsx",
    "ts",
    "typescript",
    "xml",
    "yaml",
    "yml",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ArtifactKind {
    Code,
    Html,
    Svg,
}

impl ArtifactKind {
    fn label(self) -> &'static str {
        match self {
            Self::Code => strings::ARTIFACT_CARD_KIND_CODE,
            Self::Html => strings::ARTIFACT_CARD_KIND_HTML,
            Self::Svg => strings::ARTIFACT_CARD_KIND_SVG,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Detection {
    pub kind: ArtifactKind,
    pub language: String,
    pub title: String,
}

/// One thing the agent keeps refining, oldest version first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Artifact {
    pub slug: String,
    pub kind: ArtifactKind,
    pub language: String,
    pub title: String,
    pub versions: Vec<Arc<str>>,
}

/// The artifacts of the open chat.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ArtifactIndex(Arc<Vec<Artifact>>);

fn language_tag(raw: &str) -> String {
    let first = raw.split_whitespace().next().unwrap_or_default();
    let valid = first.len() <= 16
        && first
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '#' | '+' | '.' | '_' | '-'));
    if valid {
        first.to_ascii_lowercase()
    } else {
        String::new()
    }
}

/// True when lowercase markup opens the tag `name` anywhere.
fn has_tag(lower: &str, name: &str) -> bool {
    lower.split('<').skip(1).any(|tag| {
        let after = tag.strip_prefix(name).and_then(|rest| rest.chars().next());
        after.is_some_and(|c| c == '>' || c.is_whitespace())
    })
}

/// Text of the first `<tag>`, without markup.
fn tag_text(source: &str, tag: &str) -> String {
    // ASCII lowercasing keeps byte offsets.
    let lower = source.to_ascii_lowercase();
    let Some(open) = lower.find(&format!("<{tag}")) else {
        return String::new();
    };
    let Some(start) = lower[open..].find('>').map(|i| open + i + 1) else {
        return String::new();
    };
    let Some(end) = lower[start..].find(&format!("</{tag}>")) else {
        return String::new();
    };
    let mut plain = String::new();
    let mut inside = false;
    for c in source[start..start + end].chars() {
        match c {
            '<' => inside = true,
            '>' if inside => {
                inside = false;
                plain.push(' ');
            }
            c if !inside => plain.push(c),
            _ => {}
        }
    }
    let words: Vec<_> = plain.split_whitespace().collect();
    words.join(" ").chars().take(TITLE_MAX_CHARS).collect()
}

/// `app.py` from a first line such as `# app.py`.
fn file_name_comment(head: &str) -> Option<&str> {
    let line = head.trim_start();
    let rest = ["//", "#", "--", "<!--", "/*"]
        .iter()
        .find_map(|p| line.strip_prefix(p))?;
    let word = rest
        .trim_start_matches([' ', '\t'])
        .split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '/' | '-')))
        .next()?;
    let (stem, ext) = word.rsplit_once('.')?;
    let ok = !stem.is_empty()
        && (1..=8).contains(&ext.len())
        && ext.bytes().all(|b| b.is_ascii_alphanumeric());
    ok.then_some(word)
}

/// Name of the first function, type or class that a line declares.
fn declaration(head: &str) -> Option<&str> {
    head.lines().find_map(|line| {
        let mut words = line.split_whitespace().peekable();
        for skip in ["export", "default", "async"] {
            words.next_if(|w| *w == skip);
        }
        let keyword = words.next()?;
        let known = matches!(
            keyword,
            "function"
                | "class"
                | "struct"
                | "interface"
                | "enum"
                | "trait"
                | "impl"
                | "def"
                | "fn"
        );
        let word = words.next().filter(|_| known)?;
        let is_name = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '$');
        let end = word.find(|c| !is_name(c)).unwrap_or(word.len());
        let name = &word[..end];
        name.starts_with(|c: char| is_name(c) && !c.is_ascii_digit())
            .then_some(name)
    })
}

/// Tokens that only code has, counted up to 3.
fn code_signals(source: &str) -> usize {
    const WORDS: &[&str] = &[
        "const", "let", "var", "function", "class", "import", "export", "return", "if", "for",
        "while", "switch",
    ];
    let symbols = source
        .bytes()
        .filter(|b| matches!(b, b'{' | b'}' | b';'))
        .take(3)
        .count();
    let pairs = ["=>", "==", "!=", "</"]
        .iter()
        .map(|p| source.matches(p).take(3).count())
        .sum::<usize>();
    let words = source
        .split_whitespace()
        .map(|w| w.split(|c: char| !c.is_alphanumeric()).next().unwrap_or(""))
        .filter(|w| WORDS.iter().any(|k| w.eq_ignore_ascii_case(k)))
        .take(3)
        .count();
    (symbols + pairs + words).min(3)
}

/// A fence in an unfamiliar language that reads as plain sentences.
fn reads_as_prose(language: &str, source: &str) -> bool {
    if COMMON_CODE.contains(&language) {
        return false;
    }
    let signals = code_signals(source);
    let lines = || source.lines().filter(|l| !l.trim().is_empty());
    let indented = lines().any(|l| l.starts_with([' ', '\t']));
    let settings = lines()
        .filter(|l| l.split_whitespace().count() <= 3 || l.contains([':', '=']))
        .count();
    signals <= 1 && !indented && settings * 5 < lines().count() * 3
}

/// Whether a fence is a document, a large graphic or long code that deserves a card.
pub fn detect(language: &str, code: &str) -> Option<Detection> {
    let source = code.trim();
    let language = language_tag(language);
    let chars = |min: usize| source.len() >= min && source.chars().nth(min - 1).is_some();
    let found = |kind, title: String, fallback: &str| Detection {
        kind,
        language: language.clone(),
        title: if title.is_empty() {
            fallback.to_owned()
        } else {
            title
        },
    };
    match language.as_str() {
        "html" | "htm" | "xhtml" => {
            if !chars(HTML_DOC_MIN_CHARS) {
                return None;
            }
            let lower = source.to_ascii_lowercase();
            let document = lower.contains("<!doctype html")
                || ["html", "head", "body"].iter().any(|t| has_tag(&lower, t));
            let fragment = chars(HTML_FRAGMENT_MIN_CHARS) && lower.contains('<');
            (document || fragment).then(|| {
                let title = Some(tag_text(source, "title")).filter(|t| !t.is_empty());
                let title = title.unwrap_or_else(|| tag_text(source, "h1"));
                found(ArtifactKind::Html, title, "HTML")
            })
        }
        "svg" => (chars(SVG_MIN_CHARS) && has_tag(&source.to_ascii_lowercase(), "svg"))
            .then(|| found(ArtifactKind::Svg, tag_text(source, "title"), "SVG")),
        tag if NOT_ARTIFACTS.contains(&tag) => None,
        _ => {
            let long = chars(CODE_MIN_CHARS) || source.lines().count() >= CODE_MIN_LINES;
            if !long || reads_as_prose(&language, source) {
                return None;
            }
            let end = source
                .char_indices()
                .nth(TITLE_HEAD_CHARS)
                .map_or(source.len(), |(i, _)| i);
            let head = &source[..end];
            let title = file_name_comment(head).or_else(|| declaration(head));
            let title = title.unwrap_or_default().to_owned();
            Some(found(ArtifactKind::Code, title, &language))
        }
    }
}

fn slug(d: &Detection) -> String {
    let mut title = String::new();
    for c in d.title.to_lowercase().chars() {
        if c.is_alphanumeric() {
            title.push(c);
        } else if !title.is_empty() && !title.ends_with('-') {
            title.push('-');
        }
    }
    let title: String = title.trim_end_matches('-').chars().take(48).collect();
    format!("{:?}:{}:{title}", d.kind, d.language)
}

fn visit_code(blocks: &[Block], f: &mut impl FnMut(&str, &str)) {
    let items = |items: &[ListItem], f: &mut _| {
        for item in items {
            visit_code(&item.children, f);
        }
    };
    for block in blocks {
        match block {
            Block::CodeBlock { lang, code } => f(lang.as_deref().unwrap_or_default(), code),
            Block::Blockquote(inner) | Block::Callout { blocks: inner, .. } => visit_code(inner, f),
            Block::BulletList(list) | Block::OrderedList { items: list, .. } => items(list, f),
            _ => {}
        }
    }
}

impl ArtifactIndex {
    /// Collects the finished artifacts of `messages`, oldest first.
    pub fn build(messages: &[TranscriptMessage]) -> Self {
        let mut all: Vec<Artifact> = Vec::new();
        for m in messages {
            let holds_code = m.content.len() >= HTML_DOC_MIN_CHARS && m.content.contains("```");
            if m.role != MessageRole::Assistant || m.streaming || !holds_code {
                continue;
            }
            let blocks =
                crate::markdown::parse_cache::parse_markdown_for_message(&m.content, false);
            visit_code(&blocks, &mut |lang, code| {
                let Some(found) = detect(lang, code) else {
                    return;
                };
                let (slug, content) = (slug(&found), code.trim());
                let at = all.iter().position(|a| a.slug == slug);
                let mut artifact = match at {
                    Some(at) => all.remove(at),
                    None => Artifact {
                        slug,
                        kind: found.kind,
                        language: found.language,
                        title: found.title,
                        versions: Vec::new(),
                    },
                };
                if !artifact.versions.iter().any(|v| &**v == content) {
                    artifact.versions.push(content.into());
                    if artifact.versions.len() > MAX_VERSIONS {
                        artifact.versions.remove(0);
                    }
                }
                all.push(artifact);
                if all.len() > MAX_ARTIFACTS {
                    all.remove(0);
                }
            });
        }
        Self(Arc::new(all))
    }

    pub fn get(&self, slug: &str) -> Option<&Artifact> {
        self.0.iter().find(|a| a.slug == slug)
    }

    /// Estimates retained heap bytes for the indexed artifacts and their copied source versions.
    pub fn estimated_bytes(&self) -> usize {
        self.0.iter().fold(0usize, |acc, a| {
            let versions: usize = a.versions.iter().fold(0usize, |v, s| {
                v.saturating_add(size_of::<Arc<str>>() + s.len())
            });
            acc.saturating_add(size_of::<Artifact>())
                .saturating_add(a.slug.len())
                .saturating_add(a.language.len())
                .saturating_add(a.title.len())
                .saturating_add(versions)
        })
    }

    /// Changes when a card's title or version count can.
    pub(crate) fn key(&self) -> u64 {
        let mut h = DefaultHasher::new();
        for a in self.0.iter() {
            (&a.slug, a.versions.len()).hash(&mut h);
        }
        h.finish()
    }
}

thread_local! {
    static LAST: std::cell::RefCell<HashMap<u64, ArtifactIndex>> = std::cell::RefCell::default();
}

/// [`ArtifactIndex::build`], reused while no finished reply with code has changed.
pub fn index(messages: &[TranscriptMessage]) -> ArtifactIndex {
    let mut h = DefaultHasher::new();
    for m in messages {
        if m.role == MessageRole::Assistant && !m.streaming && m.content.contains("```") {
            m.content.hash(&mut h);
        }
    }
    let key = h.finish();
    LAST.with(|last| {
        if let Some(found) = last.borrow().get(&key) {
            return found.clone();
        }
        let built = ArtifactIndex::build(messages);
        let mut last = last.borrow_mut();
        if last.len() >= 8 {
            last.clear();
        }
        last.insert(key, built.clone());
        built
    })
}

fn language_icon(kind: ArtifactKind, language: &str) -> Icon {
    match (kind, language) {
        (ArtifactKind::Html, _) => Icon::AppWindows,
        (ArtifactKind::Svg, _) => Icon::Image,
        (_, "bash" | "cmd" | "fish" | "powershell" | "ps1" | "sh" | "shell" | "zsh") => {
            Icon::Terminal
        }
        (_, "sql" | "psql") => Icon::Database,
        (_, "toml" | "yaml" | "yml" | "ini" | "env" | "dotenv") => Icon::Settings,
        (_, "http" | "curl") => Icon::Globe,
        (_, "docker" | "dockerfile") => Icon::Package,
        _ => Icon::Code,
    }
}

/// Inner `32x32` icon-tile corner radius (`rounded-md` = `6px`, `artifact-card.tsx:111`).
pub(super) const ICON_TILE_RADIUS_PX: f32 = radius::RADIUS_MD;
/// Vertical margin around a promoted artifact card (`my-1.5` = `6px`, `artifact-card.tsx:103`).
const CARD_MARGIN_Y_PX: f32 = 6.0;

/// Returns `(margin_top, margin_bottom)` for a fenced code block, shrinking to `(6, 6)` when it
/// promotes to an artifact card outside `file_markdown` mode.
pub(crate) fn margins(lang: Option<&str>, code: &str) -> (f32, f32) {
    if !crate::file_markdown::is_active() && detect(lang.unwrap_or_default(), code).is_some() {
        (CARD_MARGIN_Y_PX, CARD_MARGIN_Y_PX)
    } else {
        (crate::markdown_render::PARAGRAPH_GAP_PX, 0.0)
    }
}

/// The card for a fence that is an artifact, or `None` to draw it as code.
pub(crate) fn render_fence(
    id_prefix: &str,
    lang: Option<&str>,
    code: &str,
    ctx: &BlockRenderCtx<'_>,
) -> Option<Div> {
    let found = detect(lang.unwrap_or_default(), code)?;
    let source = code.trim();
    let theme = ctx.theme;
    // The last fence of a running reply is still being written until its closing marks arrive.
    let message = ctx.state.messages.iter().rev().take(4);
    let streaming = message
        .filter(|m| m.streaming && m.id == ctx.message_id)
        .any(|m| m.content.trim_end().ends_with(source));
    let slug = slug(&found);
    let versions = ctx
        .state
        .artifacts
        .get(&slug)
        .map_or(0, |a| a.versions.len());
    let kind = found.kind.label();
    let detail = if streaming {
        let lines = source.lines().count().to_string();
        text("artifactCard.generating", &[("lines", &lines)])
    } else if versions > 1 {
        let badge = text(
            "artifactCard.versionBadge",
            &[("count", &versions.to_string())],
        );
        format!("{kind} \u{b7} {badge}")
    } else {
        kind.to_owned()
    };
    let ink = theme.text_primary();
    let muted = theme.text_muted();
    let card_id: SharedString = format!("{id_prefix}-artifact").into();
    let group = SharedString::new_static("transcript-artifact-card");
    let tile = div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(32.0))
        .rounded(px(ICON_TILE_RADIUS_PX))
        .bg(theme
            .token_color("dt-muted", colors::DT_MUTED)
            .opacity(0.55))
        .child(icon(
            language_icon(found.kind, &found.language),
            16.0,
            muted,
        ));
    let small = |label: String| {
        div()
            .truncate()
            .text_size(chat_px(font_size::CONVERSATION_TOOL_FONT_SIZE))
            .text_color(muted)
            .child(SharedString::from(label))
    };
    let open = TranscriptAction::OpenArtifact {
        slug,
        content: source.into(),
    };
    let card = div()
        .id(ElementId::Name(card_id))
        .group(group.clone())
        .flex()
        .items_center()
        .gap(px(10.0))
        .w_full()
        .max_w(px(CARD_MAX_WIDTH_PX))
        .overflow_hidden()
        .px(px(14.0))
        .py(px(12.0))
        .rounded(px(radius::PORTAL_RADIUS_SURFACE))
        .bg(crate::chat_cards::card_fill(theme))
        .line_height(chat_px(CARD_LINE_PX))
        .debug_selector(|| "transcript-artifact-card".to_owned())
        .child(tile)
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .truncate()
                        .text_size(chat_px(font_size::CONVERSATION_TEXT_FONT_SIZE))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if streaming { ink.opacity(0.55) } else { ink })
                        .child(SharedString::from(found.title)),
                )
                .child(small(detail)),
        )
        .when(!streaming, |card| {
            card.cursor_pointer()
                .on_mouse_down(gpui::MouseButton::Left, crate::model::stop_selection_press)
                .on_click(on_click_action(ctx.handler, open))
                .child(
                    small(strings::ARTIFACT_CARD_OPEN.to_owned())
                        .flex_none()
                        .font_weight(FontWeight::MEDIUM)
                        .opacity(0.0)
                        .group_hover(group, |s| s.opacity(1.0)),
                )
        });
    Some(div().w_full().min_w_0().child(card))
}

/// Name to save an artifact under (`artifactDownloadName`): never a path.
pub fn download_name(artifact: &Artifact) -> String {
    let mut base = String::new();
    for c in artifact.title.trim().chars() {
        if c.is_alphanumeric() || matches!(c, '.' | '_' | '-') {
            base.push(c);
        } else if c.is_whitespace() && !base.ends_with('-') {
            base.push('-');
        }
    }
    let base: String = base.trim_start_matches('.').chars().take(60).collect();
    let base = if base.is_empty() { "artifact" } else { &base };
    let has_ext = base.rsplit_once('.').is_some_and(|(_, ext)| {
        (1..=8).contains(&ext.len()) && ext.bytes().all(|b| b.is_ascii_alphanumeric())
    });
    if has_ext {
        return base.to_owned();
    }
    let ext = match (artifact.kind, artifact.language.as_str()) {
        (ArtifactKind::Html, _) => "html",
        (ArtifactKind::Svg, _) => "svg",
        (_, "bash" | "sh") => "sh",
        (_, "javascript" | "js") => "js",
        (_, "typescript" | "ts") => "ts",
        (_, "python" | "py") => "py",
        (_, "ruby" | "rb") => "rb",
        (_, "rust" | "rs") => "rs",
        (_, "csharp") => "cs",
        (_, "kotlin") => "kt",
        (_, "yaml" | "yml") => "yaml",
        (
            _,
            same @ ("c" | "cpp" | "css" | "go" | "java" | "json" | "jsx" | "php" | "sql" | "swift"
            | "toml" | "tsx" | "xml"),
        ) => same,
        _ => "txt",
    };
    format!("{base}.{ext}")
}

/// One line of code and its colors.
pub type SourceLine = (SharedString, Vec<(Range<usize>, HighlightStyle)>);

/// The colored lines of one version, for the viewer.
pub fn source_lines(artifact: &Artifact, version: usize, theme: &Theme) -> Vec<SourceLine> {
    let code = artifact.versions.get(version).map_or("", |v| &**v);
    // `SOURCE_LANGUAGE_BY_KIND` in `preview-artifact.tsx`.
    let lang = match artifact.kind {
        ArtifactKind::Html => "html",
        ArtifactKind::Svg => "xml",
        ArtifactKind::Code => &artifact.language,
    };
    crate::syntax::highlight_lines_data(code, Some(lang), theme)
}

#[cfg(test)]
#[path = "artifact_tests.rs"]
mod tests;
