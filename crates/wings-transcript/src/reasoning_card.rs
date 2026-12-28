//! Frameless transparent reasoning disclosure (`6ecdb1f5`
//! `thread/message-parts.tsx:357-395, 571-595`, `styles.css:2534-2542, 2687-2693`,
//! `lib/reasoning-blocks.ts:34-37`).

use std::collections::HashSet;
use wings_ui::scale::{chat_px, px};

use gpui::{
    Div, ElementId, InteractiveElement, ParentElement, SharedString, StatefulInteractiveElement,
    Styled, div, prelude::FluentBuilder,
};
use wings_i18n::generated::{function_signature, strings};
use wings_protocol::tool_title::reasoning_snippet;
use wings_tokens::generated::colors::CONVERSATION_SCAFFOLD_TEXT;
use wings_tokens::generated::{font_size, line_height_px, radius};
use wings_ui::Theme;

use super::{SCAFFOLD_REST_OPACITY, WAIT_LABEL_LINE_HEIGHT_PX};
use crate::growing::Blocks;
use crate::markdown::{render_blocks_for_message, with_syntax_cache};
use crate::model::{
    ActionHandler, MAX_EXPANDED_ERRORS, ReplyToAuthor, TranscriptAction, TranscriptMessage,
    TranscriptState, on_click_action,
};
use crate::selection::{with_message_scope, with_reply_content};
use crate::view::wait_anim::{
    animate_reasoning_label, is_reasoning_streaming, scaffold_caret, scaffold_meta_truncate,
};
use crate::wait_status::format_elapsed;

/// Static hover-group identifier for reasoning disclosure headers (`GroupHitboxes` safe).
const REASONING_ROW_GROUP: SharedString = SharedString::new_static("reasoning-row");
/// Resting caret opacity for collapsed reasoning headers (`styles.css:2692`).
const REASONING_CARET_REST_OPACITY: f32 = 0.4;
/// Top margin above the flush-left expanded reasoning body (`mt-0.5` / `2px`).
pub(crate) const REASONING_BODY_MARGIN_TOP_PX: f32 = 2.0;
/// Bottom padding below the flush-left expanded reasoning body (`pb-1` / `4px`).
pub(crate) const REASONING_BODY_PADDING_BOTTOM_PX: f32 = 4.0;

/// Evaluates effective reasoning expansion, honoring per-message manual overrides.
pub(crate) fn is_reasoning_expanded(
    state: &TranscriptState,
    msg: &TranscriptMessage,
    reasoning_live: bool,
) -> bool {
    state.reasoning_overrides.get(&msg.id).copied().unwrap_or(
        msg.reasoning_expanded || (!state.reasoning_collapsed_by_default && reasoning_live),
    )
}

/// Toggles effective reasoning expansion for `message_id` and records a bounded manual override.
pub(crate) fn toggle_reasoning(state: &mut TranscriptState, message_id: &str) -> bool {
    let Some(idx) = state.messages.iter().position(|m| m.id == message_id) else {
        return false;
    };
    let msg = &state.messages[idx];
    let prose = msg.error_card.is_none() && !msg.content.trim().is_empty();
    let live = is_reasoning_streaming(idx, msg, state, prose);
    let next = !is_reasoning_expanded(state, msg, live);
    state.messages[idx].reasoning_expanded = next;
    if !state.reasoning_overrides.contains_key(message_id)
        && state.reasoning_overrides.len() >= MAX_EXPANDED_ERRORS
    {
        let active: HashSet<&str> = state.messages.iter().map(|m| m.id.as_str()).collect();
        state
            .reasoning_overrides
            .retain(|k, _| active.contains(k.as_str()));
        if state.reasoning_overrides.len() >= MAX_EXPANDED_ERRORS
            && let Some(drop_key) = state.reasoning_overrides.keys().min().cloned()
        {
            state.reasoning_overrides.remove(&drop_key);
        }
    }
    state
        .reasoning_overrides
        .insert(message_id.to_owned(), next);
    true
}

/// Inputs describing a collapsible reasoning disclosure block.
pub(crate) struct ReasoningCardSpec<'a> {
    pub(crate) message_id: &'a str,
    pub(crate) label: Option<&'a str>,
    pub(crate) summary: &'a str,
    pub(crate) expanded: bool,
    pub(crate) streaming: bool,
    /// Length of the settled thought, when it was measured.
    pub(crate) duration_ms: Option<u64>,
}

/// "Thought", "Thought briefly" or "Thought for 4s" (`message-parts.tsx:300-317`): a reopened
/// chat has no measured length, and one under a second says it was quick.
pub(crate) fn thought_label(duration_ms: Option<u64>) -> String {
    match duration_ms.map(|ms| ms / 1_000) {
        None => strings::ASSISTANT_THREAD_THOUGHT.to_owned(),
        Some(0) => strings::ASSISTANT_THREAD_THOUGHT_BRIEFLY.to_owned(),
        Some(secs) => function_signature("assistant.thread.thoughtFor")
            .and_then(|sig| sig.split_once("=>"))
            .map_or_else(
                || strings::ASSISTANT_THREAD_THOUGHT.to_owned(),
                |(_, body)| body.trim().replace("{duration}", &format_elapsed(secs)),
            ),
    }
}

impl<'a> ReasoningCardSpec<'a> {
    /// Builds a spec using the default `Thought` / `Thinking` header label.
    pub(crate) const fn new(
        message_id: &'a str,
        summary: &'a str,
        expanded: bool,
        streaming: bool,
    ) -> Self {
        Self {
            message_id,
            label: None,
            summary,
            expanded,
            streaming,
            duration_ms: None,
        }
    }
}

/// Inserts blank-line breaks between glued reasoning summary blocks without regex:
/// 1. Exact four-asterisk runs (`**One****Two**` -> `**One**\n\n**Two**`), leaving `***`
///    and runs of five or more asterisks untouched.
/// 2. Line-final `**Heading**` (optional trailing whitespace) immediately following a
///    non-whitespace, non-`*` character (`foo.**Bar**` -> `foo.\n\n**Bar**`), matching
///    `6ecdb1f5` `lib/reasoning-blocks.ts:34-37`.
pub(crate) fn separate_glued_reasoning_blocks(text: &str) -> String {
    let mut split_runs = String::with_capacity(text.len());
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'*' {
            let start = i;
            while i < bytes.len() && bytes[i] == b'*' {
                i += 1;
            }
            if i - start == 4 {
                split_runs.push_str("**\n\n**");
            } else {
                split_runs.push_str(&text[start..i]);
            }
        } else {
            let ch = text[i..].chars().next().unwrap_or(' ');
            split_runs.push(ch);
            i += ch.len_utf8();
        }
    }

    let mut out = String::with_capacity(split_runs.len());
    for (idx, line) in split_runs.split('\n').enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        if let Some(insert_at) = glued_line_final_heading_offset(line) {
            out.push_str(&line[..insert_at]);
            out.push_str("\n\n");
            out.push_str(&line[insert_at..]);
        } else {
            out.push_str(line);
        }
    }
    out
}

fn glued_line_final_heading_offset(line: &str) -> Option<usize> {
    let core = line.trim_end_matches(char::is_whitespace);
    let before_close = core.strip_suffix("**")?;
    let last_star = before_close.rfind('*')?;
    let open_idx = last_star.checked_sub(1)?;
    if before_close.as_bytes()[open_idx] != b'*' {
        return None;
    }
    let inner = &before_close[last_star + 1..];
    if !inner
        .chars()
        .next()
        .is_some_and(|c| !c.is_whitespace() && c != '*')
    {
        return None;
    }
    let prev = before_close[..open_idx].chars().next_back()?;
    (!prev.is_whitespace() && prev != '*').then_some(open_idx)
}

/// Normalizes and parses reasoning markdown blocks for `summary`.
pub(crate) fn parse_reasoning_blocks(summary: &str, streaming: bool) -> Blocks {
    let prepared = separate_glued_reasoning_blocks(summary.trim_start());
    crate::growing::parse(&prepared, streaming)
}

fn resolve_reasoning_message<'a>(
    spec_id: &str,
    messages: &'a [TranscriptMessage],
) -> Option<(usize, &'a str)> {
    if let Some(rest) = spec_id.strip_prefix("msg-")
        && let Some((idx_str, suffix)) = rest.split_once('-')
        && let Ok(idx) = idx_str.parse::<usize>()
        && let Some(msg) = messages.get(idx)
        && msg.id == suffix
    {
        return Some((idx, msg.id.as_str()));
    }
    messages
        .iter()
        .position(|m| !m.id.is_empty() && m.id == spec_id)
        .map(|idx| (idx, messages[idx].id.as_str()))
}

/// Builds the flush-left expanded reasoning markdown container (`aui_thinking-body`).
pub(crate) fn build_reasoning_body(
    spec: &ReasoningCardSpec<'_>,
    state: &TranscriptState,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let blocks = parse_reasoning_blocks(spec.summary, spec.streaming);
    let body_id = format!("reasoning-{}", spec.message_id);
    let render =
        || build_reasoning_markdown_div(&blocks, &body_id, spec.streaming, state, theme, handler);
    let rendered = if let Some((msg_idx, msg_id)) =
        resolve_reasoning_message(spec.message_id, &state.messages)
    {
        with_message_scope(
            msg_idx,
            msg_id,
            ReplyToAuthor::Assistant,
            false,
            false,
            render,
        )
    } else {
        with_reply_content(false, render)
    };
    div()
        .w_full()
        .min_w_0()
        .max_w_full()
        .mt(px(REASONING_BODY_MARGIN_TOP_PX))
        .pb(px(REASONING_BODY_PADDING_BOTTOM_PX))
        .debug_selector(|| "transcript-reasoning-body".to_owned())
        .child(rendered)
}

pub(crate) fn build_reasoning_markdown_div(
    blocks: &Blocks,
    body_id: &str,
    streaming: bool,
    state: &TranscriptState,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    with_syntax_cache(!streaming, || {
        render_blocks_for_message(blocks, body_id, body_id, state, theme, handler, None)
    })
    .text_size(chat_px(font_size::PORTAL_TYPE_META_SIZE))
    .line_height(chat_px(line_height_px::CONVERSATION_CAPTION_LINE_HEIGHT))
    .text_color(theme.text_secondary())
    .debug_selector(|| "transcript-reasoning-text".to_owned())
}

/// Renders a frameless transparent reasoning disclosure matching Hermes Desktop `6ecdb1f5`.
pub(crate) fn render_reasoning_card_with_state(
    spec: &ReasoningCardSpec<'_>,
    state: &TranscriptState,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let header_text = spec
        .label
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| {
            if spec.streaming {
                strings::ASSISTANT_THREAD_THINKING.to_owned()
            } else {
                thought_label(spec.duration_ms)
            }
        });
    let toggle_id = ElementId::Name(SharedString::from(format!(
        "reasoning-toggle-{}",
        spec.message_id
    )));
    let snippet = (!spec.expanded)
        .then(|| reasoning_snippet(spec.summary, spec.streaming))
        .filter(|s| !s.is_empty());
    let label_ink = theme.token_color("conversation-scaffold-text", CONVERSATION_SCAFFOLD_TEXT);
    let label_el = animate_reasoning_label(
        spec.message_id,
        div()
            .flex_none()
            .text_size(chat_px(font_size::PORTAL_TYPE_META_SIZE))
            .line_height(chat_px(line_height_px::CONVERSATION_LINE_HEIGHT))
            .font_weight(Theme::weight_regular())
            .text_color(label_ink)
            .child(SharedString::from(header_text)),
        spec.streaming,
    );
    // `disclosure-row.tsx:55` & `message-parts.tsx:364-376`: content-hugging toggle with
    // no resting card fill and no leading `Sparkle` glyph when settled.
    let header = div()
        .id(toggle_id)
        .group(REASONING_ROW_GROUP)
        .flex()
        .items_center()
        .gap(px(6.0))
        .min_w_0()
        .max_w_full()
        .min_h(px(WAIT_LABEL_LINE_HEIGHT_PX))
        .rounded(px(radius::PORTAL_RADIUS_SURFACE))
        .cursor_pointer()
        .on_mouse_down(gpui::MouseButton::Left, crate::model::stop_selection_press)
        .on_click(on_click_action(
            handler,
            TranscriptAction::ToggleReasoning(spec.message_id.to_owned()),
        ))
        .child(label_el)
        .when_some(snippet, |row, text| {
            row.child(scaffold_meta_truncate(text, theme).text_color(label_ink))
        })
        .child(scaffold_caret(
            REASONING_ROW_GROUP,
            spec.expanded,
            REASONING_CARET_REST_OPACITY,
            theme,
        ))
        // message-parts.tsx:365-369: a thought still running counts up after the caret.
        .when(spec.streaming, |row| {
            let secs = state.wait.thinking_elapsed_s;
            row.child(super::build_tool_count_label(&format_elapsed(secs), theme))
        });
    let mut card = div()
        .flex()
        .flex_col()
        .items_start()
        .w_full()
        .min_w_0()
        .opacity(SCAFFOLD_REST_OPACITY)
        .hover(|s| s.opacity(1.0))
        .debug_selector(|| "transcript-reasoning-card".to_owned())
        .child(header)
        .when(spec.expanded, |el| {
            el.child(build_reasoning_body(spec, state, theme, handler))
        });
    // Preserve `-> Div` for callers while giving `.hover()` persistent GPUI element state.
    card.interactivity().element_id = Some(ElementId::Name(SharedString::from(format!(
        "reasoning-card-{}",
        spec.message_id
    ))));
    card
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use gpui::IntoElement;

    use super::*;
    use crate::cards::{PORTAL_TURN_BLOCK_GAP_PX, assistant_column_gap, render_reasoning_card};
    use crate::markdown::Block;
    use crate::markdown::Inline;
    use crate::model::{MessageRole, ToolCallItem, TranscriptMessage};
    use crate::turn_work::TURN_WORK_BLOCK_GAP_PX;
    use crate::view::message_top_margin;
    use crate::work_runs::work_runs;

    #[test]
    fn separates_glued_reasoning_blocks_matching_desktop_rules() {
        for (input, want) in [
            ("**One****Two**", "**One**\n\n**Two**"),
            ("foo.**Bar**", "foo.\n\n**Bar**"),
            ("foo.**Bar**   ", "foo.\n\n**Bar**   "),
            ("foo. **Bar**", "foo. **Bar**"),
            ("**A**（text）", "**A**（text）"),
            ("**A**。**B**", "**A**。\n\n**B**"),
            ("foo.a***Bar**", "foo.a***Bar**"),
            ("foo.** bar**", "foo.** bar**"),
            ("***triple***", "***triple***"),
            ("*****five*****", "*****five*****"),
            (
                "alpha\nbeta.**Gamma**\n**One****Two**",
                "alpha\nbeta.\n\n**Gamma**\n**One**\n\n**Two**",
            ),
        ] {
            let got = separate_glued_reasoning_blocks(input);
            assert_eq!(got, want, "input={input:?}");
            assert_eq!(
                separate_glued_reasoning_blocks(&got),
                want,
                "idempotent={input:?}"
            );
        }
    }

    #[test]
    fn parses_reasoning_markdown_without_raw_bold_markers() {
        let blocks = parse_reasoning_blocks(
            "   **Check** `cards.rs`.**Next**\n\n- item *one*\n- [doc](javascript:alert(1))",
            false,
        );
        assert_eq!(blocks.len(), 3);
        match &blocks[0] {
            Block::Paragraph(inlines) => {
                assert!(
                    matches!(&inlines[0], Inline::Bold(b) if b == &[Inline::Text("Check".into())])
                );
                assert!(
                    inlines
                        .iter()
                        .any(|n| matches!(n, Inline::Code(c) if c == "cards.rs"))
                );
                assert!(
                    !inlines
                        .iter()
                        .any(|n| matches!(n, Inline::Text(t) if t.contains("**")))
                );
            }
            other => panic!("expected first paragraph, got {other:?}"),
        }
        assert!(matches!(
            &blocks[1],
            Block::Paragraph(inlines) if inlines == &[Inline::Bold(vec![Inline::Text("Next".into())])]
        ));
        assert!(matches!(&blocks[2], Block::BulletList(items) if items.len() == 2));
    }

    #[test]
    fn reasoning_card_is_frameless_transparent_and_flush_left() {
        let handler: ActionHandler = Rc::new(|_, _, _| {});
        let state = TranscriptState::default();
        for theme in [Theme::dark(), Theme::light()] {
            for (expanded, streaming) in [(false, false), (true, false), (true, true)] {
                let mut card = render_reasoning_card(
                    "m-1",
                    None,
                    "**Plan** with `code`",
                    expanded,
                    streaming,
                    &theme,
                    |_, _, _| {},
                );
                let cs = card.style();
                assert_eq!(cs.background, None);
                assert_eq!(cs.border_widths.top, None);
                assert_eq!(cs.border_widths.left, None);
                assert_eq!(cs.opacity, Some(SCAFFOLD_REST_OPACITY));
                assert!(card.interactivity().element_id.is_some());
                let _ = card.into_any_element();
            }
            let spec = ReasoningCardSpec::new("m-1", "**Plan** with `code`", true, false);
            let mut body = build_reasoning_body(&spec, &state, &theme, &handler);
            let bs = body.style();
            assert_eq!(bs.background, None);
            assert_eq!(bs.border_widths.top, None);
            assert_eq!(bs.margin.top, Some(px(2.0).into()));
            assert_eq!(bs.padding.bottom, Some(px(4.0).into()));
            assert_eq!(bs.padding.left, None);
            assert_eq!(bs.padding.right, None);
            let _ = body.into_any_element();

            let blocks = parse_reasoning_blocks(spec.summary, false);
            let mut md = build_reasoning_markdown_div(
                &blocks,
                "reasoning-m-1",
                false,
                &state,
                &theme,
                &handler,
            );
            assert_eq!(
                md.style().text.font_size,
                Some(px(font_size::PORTAL_TYPE_META_SIZE).into())
            );
            assert_eq!(
                md.style().text.line_height,
                Some(px(line_height_px::CONVERSATION_CAPTION_LINE_HEIGHT).into())
            );
            assert_eq!(md.style().text.color, Some(theme.text_secondary()));
            let _ = md.into_any_element();
        }
    }

    #[test]
    fn interleaved_work_span_folds_and_uses_scaffold_gap() {
        let mk_work = |id: &str, thought: &str, tid: &str| TranscriptMessage {
            id: id.into(),
            role: MessageRole::Assistant,
            reasoning_summary: Some(thought.into()),
            tool_calls: vec![ToolCallItem {
                id: tid.into(),
                name: "terminal".into(),
                ..ToolCallItem::default()
            }],
            ..TranscriptMessage::default()
        };
        let mut msgs = vec![
            TranscriptMessage {
                id: "u1".into(),
                role: MessageRole::User,
                content: "go".into(),
                ..TranscriptMessage::default()
            },
            mk_work("a1", "Thought 1", "t1"),
            mk_work("a2", "Thought 2", "t2"),
            TranscriptMessage {
                id: "a3".into(),
                role: MessageRole::Assistant,
                content: "Done".into(),
                ..TranscriptMessage::default()
            },
        ];
        let runs = work_runs(&msgs);
        assert_eq!(runs.len(), 1);
        assert_eq!((runs[0].start, runs[0].end), (1, 3));
        assert!(!runs[0].expanded);
        assert_eq!(
            assistant_column_gap(&msgs[1], false),
            TURN_WORK_BLOCK_GAP_PX
        );
        assert_eq!(message_top_margin(2, &msgs), TURN_WORK_BLOCK_GAP_PX);
        assert_eq!(message_top_margin(3, &msgs), PORTAL_TURN_BLOCK_GAP_PX);
        msgs[1].work_open = true;
        assert!(work_runs(&msgs)[0].expanded);
        assert!(msgs[1].branch_label.is_none() && msgs[2].branch_label.is_none());
    }

    #[test]
    fn a_thought_says_how_long_it_took_when_that_was_seen() {
        for (ms, want) in [
            (None, "Thought"),
            (Some(400), "Thought briefly"),
            (Some(4_200), "Thought for 4s"),
            (Some(65_000), "Thought for 1:05"),
        ] {
            assert_eq!(thought_label(ms), want);
        }
    }
}
