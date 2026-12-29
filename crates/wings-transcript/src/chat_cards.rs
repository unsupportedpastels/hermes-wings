//! What closes a turn: the files it changed (`thread/changed-files-card.tsx`) and the
//! self-improvement reviews that follow it (`thread/review-note.tsx`, `review-note-group.tsx`).

use std::hash::{Hash, Hasher};
use wings_ui::scale::{chat_px, px};
use wings_ui::tooltip::{TipKind, TooltipTimingExt as _};

use gpui::{
    Div, ElementId, HighlightStyle, Hsla, InteractiveElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, StyledText, div, prelude::FluentBuilder,
};
use wings_i18n::generated::{format_plural, strings};
use wings_icons::generated::Icon;
use wings_tokens::generated::{colors, font_size, line_height_px, radius, spacing};
use wings_ui::Theme;
use wings_ui::icon::icon;

use crate::cards::PORTAL_TURN_BLOCK_GAP_PX;
use crate::connection_card::row_key;
use crate::message_actions::action_tooltip_view;
use crate::model::{
    ActionHandler, MessageRole, TranscriptAction, TranscriptMessage, TranscriptState,
    on_click_action,
};

/// About five rows: a turn that rewrites twenty files is still one card.
const FILES_MAX_HEIGHT_PX: f32 = 150.0;
const GLYPH_PX: f32 = 14.0;

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct ChangedFile {
    /// Path exactly as the tool reported it.
    pub path: String,
    pub added: usize,
    pub removed: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct ReviewNote {
    pub label: String,
    pub detail: String,
}

/// Fill shared by the cards of a chat (`--portal-conversation-fill`, `redesign.css:23,64`).
pub(crate) fn card_fill(theme: &Theme) -> Hsla {
    if theme.is_dark() {
        theme.token_color("portal-raw-ink-5", colors::PORTAL_RAW_INK_5)
    } else {
        theme.token_color("portal-raw-ink-2", colors::PORTAL_RAW_INK_2)
    }
}

/// `~/project/file` for a path in a home folder, as read by a person.
pub fn display_path(raw: &str) -> String {
    let mut path = raw.trim().replace('\\', "/");
    while path.len() > 1 && path.ends_with('/') {
        path.pop();
    }
    let parts: Vec<&str> = path.split('/').collect();
    let rest = match parts.as_slice() {
        ["", home, user, rest @ ..] if matches!(*home, "home" | "Users") && !user.is_empty() => {
            rest
        }
        [drive, "Users", user, rest @ ..] if drive.ends_with(':') && !user.is_empty() => rest,
        _ => return path,
    };
    std::iter::once("~")
        .chain(rest.iter().copied())
        .collect::<Vec<_>>()
        .join("/")
}

/// Everything on this row that only the cards of this module and artifacts draw.
pub(crate) fn hash_cards(m: &TranscriptMessage, state: &TranscriptState, h: &mut impl Hasher) {
    (&m.review_notes, &m.changed_files, &m.connections).hash(h);
    for (card, target) in m
        .connections
        .iter()
        .flat_map(|c| c.targets.iter().map(move |t| (c, t)))
    {
        let (ui, key) = (&state.connection_ui, row_key(&card.op_id, &target.name));
        let sets = [&ui.opened, &ui.reissuing, &ui.tools_open];
        sets.map(|set| set.contains(&key)).hash(h);
    }
    for app in m.connections.iter().flat_map(|c| c.vendor_logos()) {
        state.connection_ui.logos.contains_key(app).hash(h);
    }
    if !m.changed_files.is_empty() {
        state.can_review.hash(h);
    }
    if m.content.contains("```") {
        state.artifacts.key().hash(h);
    }
}

/// Adds the connection cards of `msg` to its column.
pub(crate) fn append(
    mut col: Div,
    msg: &TranscriptMessage,
    state: &TranscriptState,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let ui = &state.connection_ui;
    let mut below_text = !msg.content.trim().is_empty() && msg.tool_calls.is_empty();
    for card in &msg.connections {
        let card = crate::connection_card::render(card, ui, theme, handler)
            .on_mouse_down(gpui::MouseButton::Left, crate::model::stop_selection_press);
        // Closer to the words that introduce it than one block is to the next.
        let pull = std::mem::take(&mut below_text);
        col = col.child(card.when(pull, |c| c.mt(px(BELOW_TEXT_PX - PORTAL_TURN_BLOCK_GAP_PX))));
    }
    col
}

/// Puts the changed-files card of `msg` below the reply and the actions that belong to it.
pub(crate) fn append_files(
    row: Div,
    scope: &str,
    msg: &TranscriptMessage,
    actions: bool,
    state: &TranscriptState,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    if msg.changed_files.is_empty() {
        return row;
    }
    let (files, open) = (&msg.changed_files, state.can_review);
    let above = if actions {
        spacing::PORTAL_CONVERSATION_TURN_GAP
    } else {
        PORTAL_TURN_BLOCK_GAP_PX
    };
    let card = render_changed_files(scope, files, open, theme, handler)
        .mt(px(above + 6.0))
        .on_mouse_down(gpui::MouseButton::Left, crate::model::stop_selection_press);
    let col = div().flex().flex_col().w_full().min_w_0();
    col.child(row).child(card)
}

fn file_name(path: &str) -> &str {
    let name = path.trim().rsplit(['/', '\\']).find(|p| !p.is_empty());
    name.unwrap_or(path)
}

/// The icon of a file's type (`lib/markdown-code.ts`), as near as this icon set has it.
fn file_icon(path: &str) -> Icon {
    let name = file_name(path).to_ascii_lowercase();
    match name.rsplit('.').next().unwrap_or_default() {
        "md" | "markdown" | "mdx" => Icon::FileText,
        "sh" | "bash" | "zsh" | "fish" | "ps1" | "cmd" => Icon::Terminal,
        "toml" | "yaml" | "yml" | "ini" | "cfg" | "conf" | "env" => Icon::Settings,
        "sql" | "psql" | "sqlite" | "graphql" | "gql" => Icon::Database,
        _ => Icon::Code,
    }
}

/// Turns `review:` system rows into notes, a run of them into one row.
pub fn fold_review_notes(messages: &mut Vec<TranscriptMessage>) {
    let mut out: Vec<TranscriptMessage> = Vec::with_capacity(messages.len());
    for mut m in messages.drain(..) {
        let note = (m.role == MessageRole::System && m.notice_detail.is_none())
            .then(|| m.content.trim().strip_prefix("review:"))
            .flatten()
            .and_then(|rest| {
                let end = rest.find([':', '\n']).unwrap_or(rest.len());
                let (label, detail) = (rest[..end].trim(), &rest[end..]);
                let detail = detail.strip_prefix(':').unwrap_or(detail).trim();
                (!label.is_empty()).then(|| ReviewNote {
                    label: label.to_owned(),
                    detail: detail.to_owned(),
                })
            });
        let Some(note) = note else {
            out.push(m);
            continue;
        };
        let line = format!("{} {}", note.label, note.detail).trim().to_owned();
        match out.last_mut().filter(|last| !last.review_notes.is_empty()) {
            Some(run) => {
                run.review_notes.push(note);
                run.content.push('\n');
                run.content.push_str(&line);
            }
            None => {
                m.content = line;
                m.review_notes = vec![note];
                out.push(m);
            }
        }
    }
    *messages = out;
}

fn mix(a: Hsla, b: Hsla, t: f32) -> Hsla {
    let (a, b) = (gpui::Rgba::from(a), gpui::Rgba::from(b));
    let at = |x: f32, y: f32| x + (y - x) * t;
    gpui::Rgba {
        r: at(a.r, b.r),
        g: at(a.g, b.g),
        b: at(a.b, b.b),
        a: at(a.a, b.a),
    }
    .into()
}

/// The gold to purple title, one color per letter.
fn gradient(title: &str, theme: &Theme) -> StyledText {
    let from = theme.token_color(
        "tool-memory-legendary-from",
        colors::TOOL_MEMORY_LEGENDARY_FROM,
    );
    let mid = theme.token_color(
        "tool-memory-legendary-mid",
        colors::TOOL_MEMORY_LEGENDARY_MID,
    );
    let to = theme.token_color("tool-memory-legendary-to", colors::TOOL_MEMORY_LEGENDARY_TO);
    let count = title.chars().count().max(2) as f32 - 1.0;
    let runs: Vec<_> = title
        .char_indices()
        .enumerate()
        .map(|(n, (at, c))| {
            let t = n as f32 / count;
            let color = if t < 0.48 {
                mix(from, mid, t / 0.48)
            } else {
                mix(mid, to, (t - 0.48) / 0.52)
            };
            (at..at + c.len_utf8(), HighlightStyle::from(color))
        })
        .collect();
    StyledText::new(SharedString::from(title.to_owned())).with_highlights(runs)
}

fn note_line(title: &str, detail: &str, theme: &Theme) -> Div {
    let glyph = theme.token_color(
        "tool-memory-legendary-icon",
        colors::TOOL_MEMORY_LEGENDARY_ICON,
    );
    let meta = theme.token_color(
        "tool-memory-legendary-meta",
        colors::TOOL_MEMORY_LEGENDARY_META,
    );
    div()
        .flex()
        .items_start()
        .gap(px(6.0))
        .min_w_0()
        .max_w_full()
        .py(px(2.0))
        .text_size(chat_px(font_size::CONVERSATION_TOOL_FONT_SIZE))
        .line_height(chat_px(line_height_px::CONVERSATION_LINE_HEIGHT))
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .w(px(GLYPH_PX))
                .h(px(line_height_px::CONVERSATION_LINE_HEIGHT))
                .child(icon(Icon::Lightbulb, GLYPH_PX, glyph)),
        )
        .child(
            div()
                .flex_none()
                .font_weight(Theme::weight_semibold())
                .child(gradient(title, theme)),
        )
        .when(!detail.is_empty(), |row| {
            row.child(
                div()
                    .min_w_0()
                    .text_color(meta)
                    .child(SharedString::from(detail.to_owned())),
            )
        })
}

pub(crate) fn render_review_notes(
    prefix: &str,
    msg: &TranscriptMessage,
    state: &TranscriptState,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let col = div()
        .flex()
        .flex_col()
        .items_start()
        .w_full()
        .min_w_0()
        .debug_selector(|| "transcript-review-note".to_owned());
    if let [one] = msg.review_notes.as_slice() {
        return col.child(note_line(&one.label, &one.detail, theme));
    }
    let open = state.is_notice_expanded(&msg.id);
    let title = format_plural("assistant.thread.reviewGroup", msg.review_notes.len());
    let chevron = if open {
        Icon::ChevronDown
    } else {
        Icon::ChevronRight
    };
    let toggle = TranscriptAction::ToggleNotice(msg.id.clone());
    col.child(
        div()
            .id(ElementId::Name(format!("{prefix}-reviews").into()))
            .debug_selector(|| "transcript-review-toggle".to_owned())
            .flex()
            .items_center()
            .gap(px(4.0))
            .cursor_pointer()
            .on_click(on_click_action(handler, toggle))
            .child(note_line(&title.unwrap_or_default(), "", theme))
            .child(icon(chevron, 12.0, theme.text_tertiary())),
    )
    .when(open, |col| {
        let notes = msg
            .review_notes
            .iter()
            .map(|n| note_line(&n.label, &n.detail, theme));
        col.child(
            div()
                .flex()
                .flex_col()
                .min_w_0()
                .pl(px(20.0))
                .children(notes),
        )
    })
}

/// Between a text and the Connect card below it, as measured in Desktop.
const BELOW_TEXT_PX: f32 = 14.0;

fn render_changed_files(
    scope: &str,
    files: &[ChangedFile],
    can_review: bool,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let (ink, soft, faint) = (
        theme.text_primary(),
        theme.text_secondary(),
        theme.text_tertiary(),
    );
    let id = |part: &str| ElementId::Name(format!("{scope}-files-{part}").into());
    let review = |path: Option<&str>| {
        let action = TranscriptAction::OpenReview(path.map(str::to_owned));
        on_click_action(handler, action)
    };
    let count = |sign: char, n: usize, color: Hsla| {
        (n > 0).then(|| {
            div()
                .text_color(color)
                .child(SharedString::from(format!("{sign}{n}")))
        })
    };
    let green = theme.token_color("ui-green", colors::UI_GREEN);
    let red = theme.token_color("ui-red", colors::UI_RED);
    let hover = theme.row_hover();
    let rows = files.iter().enumerate().map(|(i, file)| {
        let tip = SharedString::from(display_path(&file.path));
        let tip_theme = *theme;
        div()
            .id(id(&i.to_string()))
            .debug_selector(|| format!("changed-file-{i}"))
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.0))
            .px(px(6.0))
            .py(px(4.0))
            .rounded(px(radius::RADIUS_MD))
            .timed_tooltip(TipKind::Default, move |_, cx| {
                action_tooltip_view(tip.clone(), tip_theme, cx)
            })
            .when(can_review, |row| {
                row.cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .on_click(review(Some(&file.path)))
            })
            .child(icon(file_icon(&file.path), GLYPH_PX, faint))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(soft)
                    .child(SharedString::from(file_name(&file.path).to_owned())),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .gap(px(4.0))
                    .children(count('+', file.added, green))
                    .children(count('\u{2212}', file.removed, red)),
            )
    });
    let title = format_plural("assistant.thread.filesChanged", files.len()).unwrap_or_default();
    div()
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .px(px(14.0))
        .py(px(12.0))
        .rounded(px(radius::PORTAL_RADIUS_SURFACE))
        .bg(card_fill(theme))
        .text_size(chat_px(font_size::CONVERSATION_TOOL_FONT_SIZE))
        .line_height(chat_px(line_height_px::CONVERSATION_LINE_HEIGHT))
        .debug_selector(|| "transcript-changed-files".to_owned())
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(ink)
                        .child(SharedString::from(title)),
                )
                .when(can_review, |head| {
                    head.child(
                        div()
                            .id(id("review"))
                            .debug_selector(|| "changed-review".to_owned())
                            .flex_none()
                            .cursor_pointer()
                            .text_color(faint)
                            .hover(move |s| s.text_color(ink))
                            .on_click(review(None))
                            .child(strings::ASSISTANT_THREAD_REVIEW_CHANGES),
                    )
                }),
        )
        .child(
            div()
                .id(id("rows"))
                .mx(px(-6.0))
                .mt(px(6.0))
                .max_h(px(FILES_MAX_HEIGHT_PX))
                .overflow_y_scroll()
                .children(rows),
        )
}

#[cfg(test)]
#[path = "chat_cards_tests.rs"]
mod tests;
