//! References in a sent message, such as `@session:default/id` or `/work`, drawn as Desktop draws
//! them: colored text with an icon, and a click opens a chat or a link (`directive-text.tsx`).

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use wings_ui::scale::{chat_px, px};

use gpui::{
    AnyElement, ClickEvent, Div, ElementId, Hsla, InteractiveElement, IntoElement, ParentElement,
    Rgba, SharedString, StatefulInteractiveElement, Styled, div, prelude::FluentBuilder,
};
use wings_icons::generated::Icon;
use wings_tokens::generated::{ColorPair, colors};
use wings_ui::Theme;
use wings_ui::icon::icon;

use crate::markdown_render::BODY_LINE_HEIGHT_PX;
use crate::markdown_render::inline_flow::{InlineFlow, InlineTextRun, render_mixed_row};
use crate::model::{ActionHandler, TranscriptAction};
use crate::user_text::{InlineCodeSpec, InlineStyle, UserInlineSpan, split_user_inline_code};

const ICON_PX: f32 = 12.25;
const ICON_GAP_PX: f32 = 3.5;
/// Longest title or path drawn; the row cuts it sooner when it has less room.
const MAX_LABEL_CHARS: usize = 160;
const MAX_TITLES: usize = 512;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    File,
    Folder,
    Url,
    Image,
    Tool,
    Line,
    Terminal,
    Session,
    Skill,
}

const KINDS: [(&str, Kind); 8] = [
    ("file:", Kind::File),
    ("folder:", Kind::Folder),
    ("url:", Kind::Url),
    ("image:", Kind::Image),
    ("tool:", Kind::Tool),
    ("line:", Kind::Line),
    ("terminal:", Kind::Terminal),
    ("session:", Kind::Session),
];

#[derive(Clone, Debug, PartialEq, Eq)]
struct Reference<'a> {
    range: Range<usize>,
    kind: Kind,
    value: &'a str,
}

#[derive(Default)]
struct Titles {
    known: HashMap<String, String>,
    /// Chats drawn since the app last looked.
    drawn: HashSet<String>,
}

thread_local! {
    static TITLES: RefCell<Titles> = RefCell::default();
}

/// The chats named by the messages drawn since the last call: `agent/id`, or just `id`.
pub fn take_drawn_chats() -> Vec<String> {
    TITLES.with_borrow_mut(|t| t.drawn.drain().collect())
}

/// Remembers the title of a chat. Returns `true` when a drawn message changes with it.
pub fn set_chat_title(chat: &str, title: &str) -> bool {
    let title = title.split(|c: char| c.is_whitespace() || c.is_control());
    let title: Vec<&str> = title.filter(|w| !w.is_empty()).collect();
    if title.is_empty() {
        return false;
    }
    let title = title.join(" ");
    TITLES.with_borrow_mut(|t| {
        if t.known.get(chat) == Some(&title) {
            return false;
        }
        if t.known.len() >= MAX_TITLES {
            t.known.clear();
        }
        t.known.insert(chat.to_owned(), title);
        true
    })
}

/// `true` when the title of `chat` is known.
pub fn has_chat_title(chat: &str) -> bool {
    TITLES.with_borrow(|t| t.known.contains_key(chat))
}

/// The id in `agent/id`.
pub fn chat_id(chat: &str) -> &str {
    let id = chat.split_once('/').map_or(chat, |(_, id)| id).trim();
    if id.is_empty() { chat } else { id }
}

/// Reads the value after `@kind:`: quoted, or up to the next space without closing punctuation.
fn value_at(rest: &str) -> Option<(&str, usize)> {
    let quote = rest.chars().next().filter(|c| "`\"'".contains(*c));
    if let Some(quote) = quote {
        let body = &rest[1..];
        let end = body.find([quote, '\n']).filter(|e| *e > 0);
        if let Some(end) = end.filter(|e| body[*e..].starts_with(quote)) {
            return Some((&body[..end], end + 2));
        }
    }
    let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
    let value = rest[..end].trim_end_matches([',', '.', ';', '!', '?']);
    let named = value.contains(|c| !"`\"'".contains(c));
    named.then_some((value, value.len()))
}

/// A skill named by `/name`, after a space or at the start, and not a path.
fn skill_at(text: &str, at: usize) -> Option<usize> {
    let before = text[..at].chars().next_back();
    let rest = &text[at + 1..];
    let word = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    let end = rest.find(|c| !word(c)).unwrap_or(rest.len());
    let named = rest.starts_with(|c: char| c.is_ascii_alphabetic());
    let path = rest[end..].starts_with('/');
    (before.is_none_or(char::is_whitespace) && named && !path).then_some(end)
}

/// Every reference in `text`, in order.
fn find(text: &str) -> Vec<Reference<'_>> {
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(at) = text[from..].find(['@', '/']).map(|i| from + i) {
        from = at + 1;
        let rest = &text[from..];
        let found = if text[at..].starts_with('/') {
            skill_at(text, at).map(|len| (Kind::Skill, &rest[..len], len))
        } else {
            KINDS.iter().find_map(|(prefix, kind)| {
                let (value, len) = value_at(rest.strip_prefix(prefix)?)?;
                Some((*kind, value, prefix.len() + len))
            })
        };
        if let Some((kind, value, len)) = found {
            let range = at..from + len;
            from = range.end;
            out.push(Reference { range, kind, value });
        }
    }
    out
}

/// `true` when `text` names something that is drawn as a reference.
pub(crate) fn has_reference(text: &str) -> bool {
    !find(text).is_empty()
}

fn cap(label: &str) -> String {
    match label.char_indices().nth(MAX_LABEL_CHARS) {
        Some((cut, _)) => format!("{}\u{2026}", label[..cut].trim_end()),
        None => label.to_owned(),
    }
}

fn label(reference: &Reference<'_>) -> String {
    let value = reference.value;
    cap(&match reference.kind {
        Kind::Session => {
            let title = TITLES.with_borrow_mut(|t| {
                t.drawn.insert(value.to_owned());
                t.known.get(value).cloned()
            });
            title.unwrap_or_else(|| {
                let id = chat_id(value);
                match id.char_indices().nth(8).filter(|_| id.chars().count() > 10) {
                    Some((cut, _)) => format!("{}\u{2026}", &id[..cut]),
                    None => id.to_owned(),
                }
            })
        }
        Kind::Url => {
            let bare = value.split_once("://").map_or(value, |(_, rest)| rest);
            let bare = bare.split('#').next().unwrap_or(bare);
            let bare = bare.strip_prefix("www.").unwrap_or(bare);
            bare.strip_suffix('/').unwrap_or(bare).to_owned()
        }
        _ => value.strip_prefix("./").unwrap_or(value).to_owned(),
    })
}

/// `styles.css` `[data-ref]`: what a reference does decides its color.
fn ink(kind: Kind, theme: &Theme) -> Hsla {
    let mixed = |name: &str, pair: ColorPair| {
        let (a, b) = (
            theme.token_rgba(name, pair),
            theme.token_rgba("foreground", colors::FOREGROUND),
        );
        let mix = |a: f32, b: f32| a * 0.82 + b * 0.18;
        Rgba {
            r: mix(a.r, b.r),
            g: mix(a.g, b.g),
            b: mix(a.b, b.b),
            a: mix(a.a, b.a),
        }
        .into()
    };
    match kind {
        Kind::File | Kind::Folder | Kind::Line | Kind::Terminal => {
            theme.token_color("ui-text-secondary", colors::UI_TEXT_SECONDARY)
        }
        Kind::Url | Kind::Image | Kind::Session => {
            mixed("ui-accent-secondary", colors::UI_ACCENT_SECONDARY)
        }
        Kind::Tool => mixed("ui-accent", colors::UI_ACCENT),
        Kind::Skill => mixed("ui-warm", colors::UI_WARM),
    }
}

const fn glyph(kind: Kind) -> Icon {
    match kind {
        Kind::File => Icon::FileText,
        Kind::Folder => Icon::FolderOpen,
        Kind::Url => Icon::LinkChain,
        Kind::Image => Icon::Image,
        Kind::Tool => Icon::Tools,
        Kind::Line => Icon::Hash,
        Kind::Terminal => Icon::Terminal,
        Kind::Session => Icon::Filter,
        Kind::Skill => Icon::Bolt,
    }
}

fn chip(id: String, r: &Reference<'_>, label: &str, t: &Theme, h: &ActionHandler) -> AnyElement {
    let ink = ink(r.kind, t);
    let value = r.value.to_owned();
    let opens = match r.kind {
        Kind::Session => Some(TranscriptAction::OpenSession(chat_id(&value).to_owned())),
        Kind::Url => Some(TranscriptAction::OpenUrl(value.clone())),
        _ => None,
    };
    let handler = ActionHandler::clone(h);
    div()
        .id(ElementId::Name(id.into()))
        .debug_selector(|| "transcript-user-reference".to_owned())
        .flex()
        .items_center()
        .min_w_0()
        .max_w_full()
        .h(chat_px(BODY_LINE_HEIGHT_PX))
        .gap(px(ICON_GAP_PX))
        .text_color(ink)
        .child(icon(glyph(r.kind), ICON_PX, ink.opacity(0.8)))
        .child(
            div()
                .min_w_0()
                .truncate()
                .child(SharedString::from(label.to_owned())),
        )
        .when_some(opens, |el, action| {
            el.cursor_pointer()
                .hover(Styled::underline)
                .on_mouse_down(gpui::MouseButton::Left, crate::model::stop_selection_press)
                .on_click(move |event: &ClickEvent, window, cx| {
                    // The click must not reach the bubble.
                    cx.stop_propagation();
                    let action = match &action {
                        TranscriptAction::OpenUrl(url) if event.modifiers().secondary(cx) => {
                            TranscriptAction::OpenUrlExternal(url.clone())
                        }
                        action => action.clone(),
                    };
                    handler(action, window, cx);
                })
        })
        .into_any_element()
}

fn push_text(flow: &mut InlineFlow, text: &str, theme: &Theme) {
    for span in split_user_inline_code(text) {
        match span {
            UserInlineSpan::Text(plain) => {
                let mut run = InlineTextRun::default();
                run.push(plain, InlineStyle::default());
                flow.push_text(run);
            }
            UserInlineSpan::Code(code) => flow.push_code(code, InlineCodeSpec::user_bubble(theme)),
        }
    }
}

/// Draws `text`, which has references, line by line.
pub(crate) fn render(text: &str, theme: &Theme, handler: &ActionHandler) -> Div {
    let mut col = div().flex().flex_col().w_full().min_w_0();
    for (row, line) in text.split('\n').enumerate() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.is_empty() {
            col = col.child(
                div()
                    .flex_none()
                    .w_full()
                    .min_h(chat_px(BODY_LINE_HEIGHT_PX)),
            );
            continue;
        }
        let mut flow = InlineFlow::new().with_active_selection();
        let mut from = 0;
        for (at, reference) in find(line).iter().enumerate() {
            push_text(&mut flow, &line[from..reference.range.start], theme);
            let label = label(reference);
            let id = format!("user-reference-{row}-{at}");
            flow.push_widget(chip(id, reference, &label, theme, handler));
            flow.set_last_copy_text(Some((label, None)));
            from = reference.range.end;
        }
        push_text(&mut flow, &line[from..], theme);
        col = col.child(render_mixed_row(flow));
    }
    col
}

#[cfg(test)]
#[path = "user_refs_tests.rs"]
mod tests;
