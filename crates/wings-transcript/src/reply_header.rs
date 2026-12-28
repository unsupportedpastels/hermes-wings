//! Persisted quote-reply header and reply action button for transcript user bubbles.
//!
//! Matches Hermes Desktop `6ecdb1f5`:
//! - `apps/desktop/src/components/assistant-ui/thread/user-reply-header.tsx`
//! - `apps/desktop/src/lib/reply-jump.ts`
//! - `apps/desktop/src/store/reply-target.ts`
//!
//! Desktop's `apps/desktop/src/lib/pixel-icons.ts` maps `Codicon name="reply"` to
//! `pixelarticons` `corner-up-left` ([`Icon::CornerUpLeft`], zero inline SVG).

use std::cell::RefCell;
use std::rc::Rc;
use wings_ui::scale::{design, px};
use wings_ui::tooltip::{TipKind, TooltipTimingExt as _};

use gpui::{
    App, Bounds, ClickEvent, Div, ElementId, HighlightStyle, InteractiveElement, MouseButton,
    ParentElement, Pixels, SharedString, Stateful, StatefulInteractiveElement, Styled, StyledText,
    Window, div,
};
use wings_i18n::generated::{function_signature, strings};
use wings_icons::generated::Icon;
use wings_tokens::generated::{colors, radius};
use wings_ui::Theme;
use wings_ui::icon::icon;

use crate::message_actions::action_tooltip_view;
use crate::messages::Messages;
use crate::model::{ActionHandler, TranscriptAction, TranscriptMessage, on_click_action};
use crate::row_facts::{self, Shared};
use crate::timeline_data::MessageTops;
use crate::view::sticky_prompt::{ColumnChildMeta, is_valid_viewport};
use crate::windowing::WindowTops;

/// Maximum scalar length of a single-line quote excerpt (`store/reply-target.ts:24`).
pub const REPLY_EXCERPT_LIMIT: usize = 240;

/// Duration of the jumped-to target highlight pulse in milliseconds (`reply-jump.ts:6`).
pub const REPLY_HIGHLIGHT_MS: u64 = 1_600;

/// Bottom margin separating the reply header from the user bubble (`mb-1` / `4px`).
pub const REPLY_HEADER_MARGIN_BOTTOM_PX: f32 = 4.0;

/// Gap between the reply glyph and the quote line (`gap-1.5` / `6px`).
pub const REPLY_HEADER_GAP_PX: f32 = 6.0;

/// Horizontal padding inside the reply header (`px-2` / `8px`).
pub const REPLY_HEADER_PAD_X_PX: f32 = 8.0;

/// Vertical padding inside the reply header (`py-0.5` / `2px`).
pub const REPLY_HEADER_PAD_Y_PX: f32 = 2.0;

/// Font size of the reply header line (`text-[0.6875rem]` / `11px`).
pub const REPLY_HEADER_FONT_SIZE_PX: f32 = 11.0;

/// Line height of the reply header line (`leading-5` / `20px`).
pub const REPLY_HEADER_LINE_HEIGHT_PX: f32 = 20.0;

/// Resting background alpha multiplier on `--ui-control-hover-background` (`/40`).
pub const REPLY_HEADER_BG_OPACITY: f32 = 0.4;

/// Glyph size inside [`render_reply_header`] (`0.75rem` / `12px`).
pub const REPLY_HEADER_ICON_PX: f32 = 12.0;

/// Square desktop size of [`render_reply_action_button`] (`size-5` / `20px`).
pub const REPLY_ACTION_BUTTON_SIZE_PX: f32 = 20.0;

/// Glyph size inside [`render_reply_action_button`] (`0.6875rem` / `11px`).
pub const REPLY_ACTION_ICON_PX: f32 = 11.0;

/// Generated `wings-icons` glyph used for reply affordances (`pixelarticons` `corner-up-left`).
pub const REPLY_ICON: Icon = Icon::CornerUpLeft;

/// Static GPUI hover-group name shared by [`render_reply_action_button`] instances so
/// per-message keys do not accumulate in `GroupHitboxes`.
pub const REPLY_ACTION_BUTTON_GROUP: &str = "transcript-reply-action-btn";

/// Compact preview of the message quoted above a user bubble.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReplyTargetPreview {
    /// Replied-to message identifier (or synthetic row anchor when no runtime id was persisted).
    pub message_id: String,
    /// Optional author tag or label (`"user"` maps to `"You"`, `"assistant"` or `None` maps to
    /// `"Hermes"`, and any other non-blank label is preserved as trimmed).
    pub author: Option<String>,
    /// Single-line quoted excerpt captured when Reply was chosen.
    pub excerpt: String,
    /// Set when the original message is no longer available in the loaded chat history.
    pub unavailable: bool,
}

/// Gate result returned by [`reply_gate`], mirroring `user-reply-header.tsx:44-55`.
///
/// The Reply action button and any quote-target marker share this single gate so
/// read-only watch windows, scope-less composers, and empty/attachment-only turns
/// are never offered as quotable lines.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReplyGate {
    /// `true` when the message may be quoted as a reply target.
    pub can_reply: bool,
    /// `true` when the message body should carry `data-reply-content` semantics.
    pub mark_content: bool,
}

/// Collapses runs of Unicode whitespace to single ASCII spaces, trims both ends, and
/// truncates UTF-8-safely to [`REPLY_EXCERPT_LIMIT`] Unicode scalar values (appending
/// `…` when truncated), matching `store/reply-target.ts:27-30`.
pub fn reply_excerpt(raw: &str) -> String {
    let mut line = String::new();
    for part in raw.split_whitespace() {
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(part);
    }
    let mut indices = line.char_indices().skip(REPLY_EXCERPT_LIMIT - 1);
    if let (Some((keep, _)), Some(_)) = (indices.next(), indices.next()) {
        line.truncate(keep);
        line.push('…');
    }
    line
}

/// Evaluates whether a message is eligible for quote-reply (`user-reply-header.tsx:44-55`).
pub fn reply_gate(read_only: bool, scope_key: Option<&str>, text: &str) -> ReplyGate {
    let has_scope = scope_key.is_some_and(|key| !key.is_empty());
    let has_excerpt = !reply_excerpt(text).is_empty();
    let can_reply = !read_only && has_scope && has_excerpt;
    ReplyGate {
        can_reply,
        mark_content: can_reply,
    }
}

/// Returns the index of the first message in `messages` matching `message_id`, or `None`
/// when `message_id` is empty or the original message is not loaded (for example compacted
/// away or outside the current page), matching `reply-jump.ts:10-31`.
pub fn find_reply_target_index(messages: &[TranscriptMessage], message_id: &str) -> Option<usize> {
    if message_id.is_empty() {
        return None;
    }
    messages.iter().position(|msg| msg.id == message_id)
}

/// Resolves the localized author display label for a [`ReplyTargetPreview`].
pub fn resolve_reply_author(author: Option<&str>) -> &str {
    match author.map(str::trim).filter(|s| !s.is_empty()) {
        Some("user") => strings::ASSISTANT_THREAD_REPLY_TARGET_USER,
        Some("assistant") | None => strings::ASSISTANT_THREAD_REPLY_TARGET_AGENT,
        Some(custom) => custom,
    }
}

/// Formats `assistant.thread.replyingTo` from `wings-i18n` for `author`.
pub fn format_replying_to(author: Option<&str>) -> String {
    let label = resolve_reply_author(author);
    function_signature("assistant.thread.replyingTo")
        .and_then(|sig| sig.split_once("=>").map(|(_, body)| body.trim()))
        .map_or_else(
            || label.to_owned(),
            |template| template.replace("{author}", label),
        )
}

/// Returns the normalized quote excerpt for `preview`, falling back to
/// `promptNotices.staleTurnUnavailable` when `preview.unavailable` is `true` and no
/// persisted excerpt text is present.
pub fn format_reply_excerpt(preview: &ReplyTargetPreview) -> String {
    let collapsed = reply_excerpt(&preview.excerpt);
    if preview.unavailable && collapsed.is_empty() {
        strings::PROMPT_NOTICES_STALE_TURN_UNAVAILABLE.to_owned()
    } else {
        collapsed
    }
}

/// Renders the persisted quote header shown above a user bubble
/// (`user-reply-header.tsx:98-123`).
///
/// When `preview.unavailable` is `true`, the header renders in a muted non-interactive
/// state and does not attach `on_jump` so clicking a missing/compacted target is a no-op.
pub fn render_reply_header(
    preview: &ReplyTargetPreview,
    theme: &Theme,
    id: impl Into<ElementId>,
    on_jump: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let hover_bg = theme.token_color(
        "ui-control-hover-background",
        colors::UI_CONTROL_HOVER_BACKGROUND,
    );
    let rest_bg = hover_bg.opacity(REPLY_HEADER_BG_OPACITY);
    let (border_color, icon_color, prefix_color, excerpt_color) = if preview.unavailable {
        (
            theme.border_strong(),
            theme.text_quaternary(),
            theme.text_tertiary(),
            theme.text_tertiary(),
        )
    } else {
        (
            theme.token_color("ui-accent", colors::UI_ACCENT),
            theme.text_tertiary(),
            theme.text_tertiary(),
            theme.text_secondary(),
        )
    };

    let prefix = format!("{}: ", format_replying_to(preview.author.as_deref()));
    let excerpt = format_reply_excerpt(preview);
    let mut full = String::with_capacity(prefix.len() + excerpt.len());
    full.push_str(&prefix);
    full.push_str(&excerpt);

    // Match `Rgba::blend` alpha handling for translucent tertiary-over-secondary spans.
    let mut highlights = Vec::new();
    if prefix_color != excerpt_color {
        let fade_out = (excerpt_color.a > prefix_color.a.max(0.0))
            .then(|| (1.0 - prefix_color.a / excerpt_color.a).clamp(0.0, 1.0));
        highlights.push((
            0..prefix.len(),
            HighlightStyle {
                color: Some(prefix_color),
                fade_out,
                ..HighlightStyle::default()
            },
        ));
    }
    let styled_line = StyledText::new(full).with_highlights(highlights);

    let base = div()
        .id(id.into())
        .flex()
        .items_center()
        .max_w_full()
        .min_w_0()
        .mb(px(REPLY_HEADER_MARGIN_BOTTOM_PX))
        .gap(px(REPLY_HEADER_GAP_PX))
        .px(px(REPLY_HEADER_PAD_X_PX))
        .py(px(REPLY_HEADER_PAD_Y_PX))
        .rounded(px(radius::RADIUS_MD))
        .border_l_2()
        .border_color(border_color)
        .bg(rest_bg)
        .text_left()
        .text_size(px(REPLY_HEADER_FONT_SIZE_PX))
        .line_height(px(REPLY_HEADER_LINE_HEIGHT_PX))
        .text_color(excerpt_color)
        .debug_selector(|| "aui_user-reply-header".to_owned())
        .child(icon(REPLY_ICON, REPLY_HEADER_ICON_PX, icon_color))
        .child(div().min_w_0().truncate().child(styled_line));

    if preview.unavailable {
        drop(on_jump);
        base.cursor_default()
    } else {
        base.cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(move |event, window, cx| {
                cx.stop_propagation();
                on_jump(event, window, cx);
            })
    }
}

/// Renders the compact desktop `Reply` icon action button with a Portal tooltip
/// (`user-reply-header.tsx:14-18, 126-148`).
pub fn render_reply_action_button(
    theme: &Theme,
    id: impl Into<ElementId>,
    on_reply: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let tooltip_theme = *theme;
    let label = strings::ASSISTANT_THREAD_REPLY;
    reply_plate(theme)
        .id(id)
        .timed_tooltip(TipKind::Default, move |_, cx| {
            action_tooltip_view(label, tooltip_theme, cx)
        })
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |event, window, cx| {
            cx.stop_propagation();
            on_reply(event, window, cx);
        })
}

/// Draws the Reply button without its click handler.
pub(crate) fn reply_plate(theme: &Theme) -> Div {
    let btn_group = SharedString::new_static(REPLY_ACTION_BUTTON_GROUP);
    let rest_ink = theme.text_tertiary();
    let hover_ink = theme.text_primary();
    let hover_bg = theme.token_color("portal-raw-ink-5", colors::PORTAL_RAW_INK_5);
    div()
        .group(btn_group.clone())
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .size(px(REPLY_ACTION_BUTTON_SIZE_PX))
        .rounded(px(radius::RADIUS_MD))
        .bg(theme.transparent())
        .text_color(rest_ink)
        .opacity(crate::message_actions::ACTION_BUTTON_REST_OPACITY)
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg).text_color(hover_ink).opacity(1.0))
        .debug_selector(|| "aui_user-reply-action".to_owned())
        .child(
            icon(REPLY_ICON, REPLY_ACTION_ICON_PX, rest_ink)
                .group_hover(btn_group, move |s| s.text_color(hover_ink)),
        )
}

/// Renders the quote header attached to a [`TranscriptMessage`] inside a user row,
/// dispatching [`TranscriptAction::JumpToReply`] when clicked.
pub(crate) fn render_message_reply_header(
    prefix: &str,
    preview: &ReplyTargetPreview,
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    let id = ElementId::Name(SharedString::from(format!("{prefix}-reply-header")));
    let click = on_click_action(
        handler,
        TranscriptAction::JumpToReply(preview.message_id.clone()),
    );
    render_reply_header(preview, theme, id, click)
}

/// Per-frame row-top capture target consumed once by `attach_transcript_trackers`.
pub(crate) struct RowTopsSink {
    sink: MessageTops,
    facts: Shared,
}

impl RowTopsSink {
    pub(crate) fn matches_metas(&self, metas: &[ColumnChildMeta]) -> bool {
        let n = self.facts.borrow().all_children;
        metas.len() == n || (metas.len() == n + 1 && metas[n].sticky_entry.is_none())
    }

    /// Records a long chat whose first row starts at `first_y` in the window.
    pub(crate) fn set_window(&self, tops: WindowTops, first_y: f32, viewport: Bounds<Pixels>) {
        let base = first_y - design(viewport.origin.y);
        self.sink.borrow_mut().set_window(tops, base);
    }
}

thread_local! {
    static PENDING_ROW_TOPS: RefCell<Option<RowTopsSink>> = const { RefCell::new(None) };
}

struct RowTopsGuard(Option<RowTopsSink>);

impl Drop for RowTopsGuard {
    fn drop(&mut self) {
        let prev = self.0.take();
        let old = PENDING_ROW_TOPS
            .try_with(|c| {
                c.try_borrow_mut()
                    .ok()
                    .map(|mut s| std::mem::replace(&mut *s, prev))
            })
            .ok()
            .flatten();
        drop(old);
    }
}

/// Captures viewport-relative top offsets for all rendered messages (user, assistant, and
/// system) into `sink` for a non-windowed `render_transcript*` call executed within `f`.
pub fn with_transcript_message_tops<R>(
    sink: &MessageTops,
    messages: &Messages,
    f: impl FnOnce() -> R,
) -> R {
    if messages.is_empty() {
        sink.borrow_mut().clear();
    }
    let next = RowTopsSink {
        sink: Rc::clone(sink),
        facts: row_facts::of(messages),
    };
    let _guard = PENDING_ROW_TOPS.with(|cell| RowTopsGuard(cell.borrow_mut().replace(next)));
    f()
}

pub(crate) fn take_active_row_tops() -> Option<RowTopsSink> {
    PENDING_ROW_TOPS.with(|cell| cell.borrow_mut().take())
}

pub(crate) fn record_row_tops(
    tops: &RowTopsSink,
    children: &[Bounds<Pixels>],
    aligned: bool,
    viewport: Bounds<Pixels>,
) {
    let mut out = tops.sink.borrow_mut();
    out.clear();
    if !aligned || !is_valid_viewport(viewport) {
        return;
    }
    let vp_top = design(viewport.origin.y);
    for (bounds, ids) in children.iter().zip(tops.facts.borrow().child_ids()) {
        let top = design(bounds.origin.y);
        let rel = top - vp_top;
        if !top.is_finite() || !rel.is_finite() {
            continue;
        }
        for id in ids {
            out.add(id, rel);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use gpui::{
        CursorStyle, ElementId, InteractiveElement, IntoElement, Overflow, ScrollHandle, Styled,
        div, px,
    };
    use wings_i18n::generated::strings;
    use wings_tokens::generated::{colors, radius};
    use wings_ui::{Theme, ThemeSkin};

    use super::{
        REPLY_ACTION_BUTTON_GROUP, REPLY_ACTION_BUTTON_SIZE_PX, REPLY_EXCERPT_LIMIT,
        REPLY_HEADER_BG_OPACITY, REPLY_HEADER_FONT_SIZE_PX, REPLY_HEADER_GAP_PX,
        REPLY_HEADER_LINE_HEIGHT_PX, REPLY_HEADER_MARGIN_BOTTOM_PX, REPLY_HEADER_PAD_X_PX,
        REPLY_HEADER_PAD_Y_PX, REPLY_ICON, ReplyGate, ReplyTargetPreview, find_reply_target_index,
        format_reply_excerpt, format_replying_to, record_row_tops, render_reply_action_button,
        render_reply_header, reply_excerpt, reply_gate, resolve_reply_author, take_active_row_tops,
        with_transcript_message_tops,
    };
    use crate::model::{ActionHandler, MessageRole, TranscriptMessage, TranscriptState};
    use crate::view::{render_transcript, sticky_prompt::render_user_row, wrap_transcript_scroll};
    use wings_icons::generated::Icon;

    #[test]
    fn excerpt_collapses_whitespace_and_truncates_utf8_safely() {
        assert_eq!(reply_excerpt(""), "");
        assert_eq!(reply_excerpt("   \t\r\n\u{00a0}  "), "");
        assert_eq!(
            reply_excerpt("  first\t\tline\r\n  second\u{00a0}word  "),
            "first line second word"
        );

        for ch in ['a', 'é', '中', '😀'] {
            let exact: String = std::iter::repeat_n(ch, REPLY_EXCERPT_LIMIT).collect();
            assert_eq!(reply_excerpt(&exact), exact);

            let over: String = std::iter::repeat_n(ch, REPLY_EXCERPT_LIMIT + 5).collect();
            let got = reply_excerpt(&over);
            assert_eq!(got.chars().count(), REPLY_EXCERPT_LIMIT);
            assert!(got.ends_with('…'));
            let expected_prefix: String =
                std::iter::repeat_n(ch, REPLY_EXCERPT_LIMIT - 1).collect();
            assert_eq!(&got[..expected_prefix.len()], expected_prefix);
        }

        // Mixed ASCII + 4-byte emoji right across the truncation boundary (241 -> 240 chars).
        let mut mixed = "x".repeat(REPLY_EXCERPT_LIMIT - 2);
        mixed.push_str("😀🚀!");
        let got = reply_excerpt(&mixed);
        assert_eq!(got.chars().count(), REPLY_EXCERPT_LIMIT);
        assert_eq!(got, format!("{}😀…", "x".repeat(REPLY_EXCERPT_LIMIT - 2)));
    }

    #[test]
    fn reply_gate_matches_desktop_rules() {
        let ok = ReplyGate {
            can_reply: true,
            mark_content: true,
        };
        let no = ReplyGate {
            can_reply: false,
            mark_content: false,
        };
        assert_eq!(reply_gate(false, Some("chat-1"), "hello"), ok);
        assert_eq!(reply_gate(false, Some(" "), "  hi  "), ok);
        assert_eq!(reply_gate(true, Some("chat-1"), "hello"), no);
        assert_eq!(reply_gate(false, None, "hello"), no);
        assert_eq!(reply_gate(false, Some(""), "hello"), no);
        assert_eq!(reply_gate(false, Some("chat-1"), ""), no);
        assert_eq!(reply_gate(false, Some("chat-1"), " \n\t "), no);
    }

    #[test]
    fn find_reply_target_index_resolves_first_non_empty_id() {
        assert_eq!(find_reply_target_index(&[], "m1"), None);
        let msgs = vec![
            TranscriptMessage {
                id: String::new(),
                ..TranscriptMessage::default()
            },
            TranscriptMessage {
                id: "m1".into(),
                ..TranscriptMessage::default()
            },
            TranscriptMessage {
                id: "m2".into(),
                ..TranscriptMessage::default()
            },
            TranscriptMessage {
                id: "m1".into(),
                ..TranscriptMessage::default()
            },
        ];
        assert_eq!(find_reply_target_index(&msgs, ""), None);
        assert_eq!(find_reply_target_index(&msgs, "m1"), Some(1));
        assert_eq!(find_reply_target_index(&msgs, "m2"), Some(2));
        assert_eq!(find_reply_target_index(&msgs, "compacted"), None);
    }

    #[test]
    fn author_prefix_and_unavailable_excerpt_use_i18n() {
        assert_eq!(
            resolve_reply_author(Some("user")),
            strings::ASSISTANT_THREAD_REPLY_TARGET_USER
        );
        assert_eq!(
            resolve_reply_author(Some("assistant")),
            strings::ASSISTANT_THREAD_REPLY_TARGET_AGENT
        );
        assert_eq!(
            resolve_reply_author(None),
            strings::ASSISTANT_THREAD_REPLY_TARGET_AGENT
        );
        assert_eq!(
            resolve_reply_author(Some("   ")),
            strings::ASSISTANT_THREAD_REPLY_TARGET_AGENT
        );
        assert_eq!(resolve_reply_author(Some("  Alex  ")), "Alex");

        assert_eq!(format_replying_to(Some("user")), "Replying to You");
        assert_eq!(format_replying_to(Some("assistant")), "Replying to Hermes");
        assert_eq!(format_replying_to(None), "Replying to Hermes");

        let persisted = ReplyTargetPreview {
            message_id: "m1".into(),
            author: Some("user".into()),
            excerpt: "  kept\nquote  ".into(),
            unavailable: true,
        };
        assert_eq!(format_reply_excerpt(&persisted), "kept quote");

        let missing = ReplyTargetPreview {
            message_id: "m2".into(),
            author: None,
            excerpt: "   ".into(),
            unavailable: true,
        };
        assert_eq!(
            format_reply_excerpt(&missing),
            strings::PROMPT_NOTICES_STALE_TURN_UNAVAILABLE
        );
    }

    #[test]
    fn reply_header_styles_available_and_unavailable_states_across_themes() {
        let live = ReplyTargetPreview {
            message_id: "m1".into(),
            author: Some("assistant".into()),
            excerpt: "Earlier answer".into(),
            unavailable: false,
        };
        let gone = ReplyTargetPreview {
            message_id: "m0".into(),
            author: Some("user".into()),
            excerpt: String::new(),
            unavailable: true,
        };

        for skin in ThemeSkin::ALL {
            for base in [Theme::dark(), Theme::light()] {
                let theme = base.with_skin(skin);
                let token = Rc::new(());
                let captured = Rc::clone(&token);
                let mut el = render_reply_header(&live, &theme, "hdr-1", move |_, _, _| {
                    let _ = &captured;
                });
                assert_eq!(Rc::strong_count(&token), 2);
                assert_eq!(
                    el.interactivity().element_id,
                    Some(ElementId::Name("hdr-1".into()))
                );
                let s = el.style();
                let want_bg = theme
                    .token_color(
                        "ui-control-hover-background",
                        colors::UI_CONTROL_HOVER_BACKGROUND,
                    )
                    .opacity(REPLY_HEADER_BG_OPACITY);
                assert_eq!(s.border_widths.left, Some(px(2.0).into()));
                assert_eq!(
                    s.border_color,
                    Some(theme.token_color("ui-accent", colors::UI_ACCENT))
                );
                assert_eq!(s.background, Some(want_bg.into()));
                assert_eq!(s.corner_radii.top_left, Some(px(radius::RADIUS_MD).into()));
                assert_eq!(
                    s.margin.bottom,
                    Some(px(REPLY_HEADER_MARGIN_BOTTOM_PX).into())
                );
                assert_eq!(s.gap.width, Some(px(REPLY_HEADER_GAP_PX).into()));
                assert_eq!(s.padding.left, Some(px(REPLY_HEADER_PAD_X_PX).into()));
                assert_eq!(s.padding.top, Some(px(REPLY_HEADER_PAD_Y_PX).into()));
                assert_eq!(s.text.font_size, Some(px(REPLY_HEADER_FONT_SIZE_PX).into()));
                assert_eq!(
                    s.text.line_height,
                    Some(px(REPLY_HEADER_LINE_HEIGHT_PX).into())
                );
                assert_eq!(s.text.color, Some(theme.text_secondary()));
                assert_eq!(s.mouse_cursor, Some(CursorStyle::PointingHand));
                drop(el);
                assert_eq!(Rc::strong_count(&token), 1);

                let dropped_token = Rc::new(());
                let dropped_ref = Rc::clone(&dropped_token);
                let mut muted = render_reply_header(&gone, &theme, "hdr-gone", move |_, _, _| {
                    let _ = &dropped_ref;
                });
                assert_eq!(Rc::strong_count(&dropped_token), 1);
                let ms = muted.style();
                assert_eq!(ms.border_color, Some(theme.border_strong()));
                assert_eq!(ms.text.color, Some(theme.text_tertiary()));
                assert_eq!(ms.mouse_cursor, Some(CursorStyle::Arrow));
                let _ = muted.into_any_element();
            }
        }
    }

    #[test]
    fn reply_icon_matches_corner_up_left() {
        assert_eq!(REPLY_ICON, Icon::CornerUpLeft);
    }

    #[test]
    fn reply_action_button_styles_match_desktop_and_retain_handler() {
        for skin in ThemeSkin::ALL {
            for base in [Theme::dark(), Theme::light()] {
                let theme = base.with_skin(skin);
                let token = Rc::new(());
                let captured = Rc::clone(&token);
                let mut btn = render_reply_action_button(&theme, "reply-btn-1", move |_, _, _| {
                    let _ = &captured;
                });
                assert_eq!(Rc::strong_count(&token), 2);
                let s = btn.style();
                let sz = Some(px(REPLY_ACTION_BUTTON_SIZE_PX).into());
                assert_eq!((s.size.width, s.size.height), (sz, sz));
                assert_eq!(s.flex_shrink, Some(0.0));
                assert_eq!(s.corner_radii.top_left, Some(px(radius::RADIUS_MD).into()));
                assert_eq!(s.background, Some(theme.transparent().into()));
                assert_eq!(s.text.color, Some(theme.text_tertiary()));
                assert_eq!(
                    s.opacity,
                    Some(crate::message_actions::ACTION_BUTTON_REST_OPACITY)
                );
                assert_eq!(s.mouse_cursor, Some(CursorStyle::PointingHand));
                drop(btn);
                assert_eq!(Rc::strong_count(&token), 1);
            }
        }
    }

    #[test]
    fn user_row_omits_reply_header_when_none_and_renders_when_some() {
        let theme = Theme::dark();
        let plain = TranscriptMessage {
            id: "u1".into(),
            role: MessageRole::User,
            content: "Hello".into(),
            streaming: true,
            ..TranscriptMessage::default()
        };
        let handler_plain: ActionHandler = Rc::new(|_, _, _| {});
        let row_plain = render_user_row("msg-u1", &plain, &theme, &handler_plain);
        assert_eq!(Rc::strong_count(&handler_plain), 1);
        let _ = row_plain.into_any_element();

        let with_reply = TranscriptMessage {
            reply_to: Some(ReplyTargetPreview {
                message_id: "a0".into(),
                author: Some("assistant".into()),
                excerpt: "Context line".into(),
                unavailable: false,
            }),
            ..plain
        };
        let handler_reply: ActionHandler = Rc::new(|_, _, _| {});
        let row_reply = render_user_row("msg-u2", &with_reply, &theme, &handler_reply);
        assert_eq!(Rc::strong_count(&handler_reply), 2);
        drop(row_reply);

        let unavailable_reply = TranscriptMessage {
            reply_to: Some(ReplyTargetPreview {
                message_id: "a0".into(),
                author: Some("assistant".into()),
                excerpt: "Context line".into(),
                unavailable: true,
            }),
            ..with_reply.clone()
        };
        let handler_gone: ActionHandler = Rc::new(|_, _, _| {});
        let row_gone = render_user_row("msg-u3", &unavailable_reply, &theme, &handler_gone);
        assert_eq!(Rc::strong_count(&handler_gone), 1);
        drop(row_gone);

        let state = TranscriptState {
            messages: vec![with_reply].into(),
            ..TranscriptState::default()
        };
        let _ = render_transcript(&state, &theme, |_, _, _| {}).into_any_element();

        let handle = ScrollHandle::new();
        let mut scroller = wrap_transcript_scroll(div(), &handle);
        assert_eq!(scroller.style().overflow.y, Some(Overflow::Scroll));
        assert_eq!(scroller.style().restrict_scroll_to_axis, Some(true));
        let _ = scroller.into_any_element();
    }

    #[test]
    fn reply_action_button_uses_static_group_and_row_tops_cover_assistant_rows() {
        let theme = Theme::dark();
        let mut a = render_reply_action_button(&theme, "msg-1-reply", |_, _, _| {});
        let mut b = render_reply_action_button(&theme, "msg-2-reply", |_, _, _| {});
        let src = include_str!("reply_header.rs");
        assert_eq!(REPLY_ACTION_BUTTON_GROUP, "transcript-reply-action-btn");
        assert!(src.contains("SharedString::new_static(REPLY_ACTION_BUTTON_GROUP)"));
        assert!(!src.contains("format!(\"{id:?}-btn\")"));
        assert_ne!(a.interactivity().element_id, b.interactivity().element_id);

        let mk = |id: &str, role| TranscriptMessage {
            id: id.into(),
            role,
            content: "hi".into(),
            ..TranscriptMessage::default()
        };
        let msgs = crate::messages::Messages::from(vec![
            mk("u1", MessageRole::User),
            mk("a1", MessageRole::Assistant),
        ]);
        let sink = crate::timeline_data::MessageTops::default();
        let r = |y, h| gpui::Bounds::new(gpui::point(px(0.0), px(y)), gpui::size(px(400.0), px(h)));
        with_transcript_message_tops(&sink, &msgs, || {
            let tops = take_active_row_tops().expect("active row tops");
            record_row_tops(&tops, &[r(30.0, 20.0), r(80.0, 20.0)], true, r(10.0, 200.0));
        });
        assert!(take_active_row_tops().is_none());
        assert_eq!(
            (sink.borrow().get("u1"), sink.borrow().get("a1")),
            (Some(20.0), Some(70.0))
        );
    }
}
