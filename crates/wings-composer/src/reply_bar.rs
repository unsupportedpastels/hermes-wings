//! Quote-reply preview bar rendered above the Portal composer card.
//!
//! Matches Hermes Desktop `6ecdb1f5`:
//! - `apps/desktop/src/app/chat/composer/reply-bar.tsx`
//! - `apps/desktop/src/store/reply-target.ts`
//!
//! Desktop's `pixel-icons.ts` maps `Codicon name="reply"` to `pixelarticons`
//! `corner-up-left` ([`Icon::CornerUpLeft`]).

use gpui::{
    App, ClickEvent, Div, ElementId, HighlightStyle, Hsla, InteractiveElement, MouseButton,
    ParentElement, SharedString, Stateful, StatefulInteractiveElement, Styled, StyledText, Window,
    div,
};
use wings_i18n::generated::{function_signature, strings};
use wings_icons::generated::Icon;
use wings_tokens::generated::{colors, font_size, radius};
use wings_ui::Theme;
use wings_ui::icon::icon;
use wings_ui::scale::px;

use crate::menus::model_picker::stop_mouse_down;
use crate::model::{ActionHandler, ComposerAction, ComposerState, on_click_action};
use crate::names::Named;
use crate::view::COMPOSER_MAX_WIDTH_PX;

pub use wings_protocol::core::{ReplyTo, ReplyToAuthor};

/// Canonical pending quote-reply target for a single composer (`store/reply-target.ts:5-13`).
pub type ReplyTarget = ReplyTo;

/// Boxed GPUI click callback used for optional reply-bar target jump navigation.
pub type ReplyClickHandler = Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>;

/// Maximum Unicode scalar length of a single-line quote excerpt (`store/reply-target.ts:24`).
pub const REPLY_EXCERPT_LIMIT: usize = 240;

/// Generated `wings-icons` glyph used for reply affordances (`pixelarticons` `corner-up-left`).
pub const REPLY_ICON: Icon = Icon::CornerUpLeft;

/// Horizontal outer margin separating the reply bar from the composer slot edges (`mx-1` / `4px`).
pub const REPLY_BAR_MARGIN_X_PX: f32 = 4.0;

/// Bottom outer margin separating the reply bar from the composer surface (`mb-1` / `4px`).
pub const REPLY_BAR_MARGIN_BOTTOM_PX: f32 = 4.0;

/// Gap between the leading reply glyph, quote body, and dismiss button (`gap-2` / `8px`).
pub const REPLY_BAR_GAP_PX: f32 = 8.0;

/// Horizontal inner padding inside the reply bar (`px-2.5` / `10px`).
pub const REPLY_BAR_PAD_X_PX: f32 = 10.0;

/// Vertical inner padding inside the reply bar (`py-1.5` / `6px`).
pub const REPLY_BAR_PAD_Y_PX: f32 = 6.0;

/// Corner radius of the reply bar (`rounded-lg` / `--radius-lg`).
pub const REPLY_BAR_RADIUS_PX: f32 = radius::RADIUS_LG;

/// Corner radius of the dismiss icon button (`rounded-md` / `--radius-md`).
pub const REPLY_BAR_DISMISS_RADIUS_PX: f32 = radius::RADIUS_MD;

/// Font size of the reply bar caption line (`--conversation-caption-font-size` / `12px`).
pub const REPLY_BAR_FONT_SIZE_PX: f32 = font_size::CONVERSATION_CAPTION_FONT_SIZE;

/// Line height of the reply bar caption line (`leading-5` / `20px`).
pub const REPLY_BAR_LINE_HEIGHT_PX: f32 = 20.0;

/// Glyph size for the leading reply icon and dismiss close icon (`0.75rem` / `12px`).
pub const REPLY_BAR_ICON_PX: f32 = 12.0;

/// Square size of the dismiss button (`size-5` / `20px`).
pub const REPLY_BAR_DISMISS_SIZE_PX: f32 = 20.0;

const SYNTHETIC_ROW_ID_PREFIX: &str = "history-synthetic-reply-row-";

impl ComposerState {
    /// Returns a copy of `self` with [`Self::pending_reply`] set to `reply`.
    #[must_use]
    pub fn with_pending_reply(mut self, reply: Option<ReplyTo>) -> Self {
        self.pending_reply = reply;
        self
    }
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

/// Resolves the localized author display label for `author` from `wings-i18n`.
pub const fn reply_author_label(author: ReplyToAuthor) -> &'static str {
    match author {
        ReplyToAuthor::User => strings::ASSISTANT_THREAD_REPLY_TARGET_USER,
        ReplyToAuthor::Assistant => strings::ASSISTANT_THREAD_REPLY_TARGET_AGENT,
    }
}

/// Formats `assistant.thread.replyingTo` from `wings-i18n` for `author`.
pub fn format_replying_to(author: ReplyToAuthor) -> String {
    let label = reply_author_label(author);
    function_signature("assistant.thread.replyingTo")
        .and_then(|sig| sig.split_once("=>").map(|(_, body)| body.trim()))
        .map_or_else(
            || label.to_owned(),
            |template| template.replace("{author}", label),
        )
}

/// Returns the `(prefix, excerpt)` pair displayed inside the reply bar (`"Replying to {author}: "`,
/// normalized/truncated excerpt).
pub fn reply_bar_text(target: &ReplyTo) -> (String, String) {
    (
        format!("{}: ", format_replying_to(target.author)),
        reply_excerpt(&target.excerpt),
    )
}

/// Resolves the jump-target message identifier for `target`, preferring a non-empty
/// `message_id` and falling back to the synthetic durable row anchor
/// `history-synthetic-reply-row-{row_id}` (`store/reply-target.ts:56-58`).
pub fn reply_target_id(target: &ReplyTo) -> Option<String> {
    target
        .message_id
        .as_deref()
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            target
                .row_id
                .map(|id| format!("{SYNTHETIC_ROW_ID_PREFIX}{id}"))
        })
}

fn build_styled_quote(
    prefix: &str,
    excerpt: &str,
    prefix_color: Hsla,
    excerpt_color: Hsla,
) -> StyledText {
    let mut full = String::with_capacity(prefix.len() + excerpt.len());
    full.push_str(prefix);
    full.push_str(excerpt);
    let mut highlights = Vec::new();
    if !prefix.is_empty() && prefix_color != excerpt_color {
        // Match `Rgba::blend` alpha handling for translucent tertiary-over-secondary spans.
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
    StyledText::new(full).with_highlights(highlights)
}

fn build_target_row(
    target_id: ElementId,
    styled_line: StyledText,
    tertiary: Hsla,
    on_jump: Option<ReplyClickHandler>,
) -> Stateful<Div> {
    let base = div()
        .id(target_id)
        .flex()
        .min_w_0()
        .flex_1()
        .items_center()
        .gap(px(REPLY_BAR_GAP_PX))
        .text_left()
        .debug_selector(|| "composer-reply-bar-target".to_owned())
        .child(div().flex_none().flex().items_center().child(icon(
            REPLY_ICON,
            REPLY_BAR_ICON_PX,
            tertiary,
        )))
        .child(div().min_w_0().flex_1().truncate().child(styled_line));

    match on_jump {
        Some(jump) => base
            .cursor_pointer()
            .on_mouse_down(MouseButton::Left, stop_mouse_down)
            .on_click(move |event, window, cx| {
                cx.stop_propagation();
                jump(event, window, cx);
            }),
        None => base.cursor_default(),
    }
}

fn build_dismiss_button(
    dismiss_id: ElementId,
    group_name: SharedString,
    theme: &Theme,
    on_dismiss: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let rest_ink = theme.token_color("ui-text-tertiary", colors::UI_TEXT_TERTIARY);
    let hover_ink = theme.token_color("foreground", colors::FOREGROUND);
    let hover_bg = theme.token_color(
        "ui-control-hover-background",
        colors::UI_CONTROL_HOVER_BACKGROUND,
    );
    div()
        .id(dismiss_id)
        .group(group_name.clone())
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .size(px(REPLY_BAR_DISMISS_SIZE_PX))
        .rounded(px(REPLY_BAR_DISMISS_RADIUS_PX))
        .bg(theme.transparent())
        .text_color(rest_ink)
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg).text_color(hover_ink))
        .named(strings::ASSISTANT_THREAD_CANCEL_REPLY, true, theme)
        .on_mouse_down(MouseButton::Left, stop_mouse_down)
        .on_click(move |event, window, cx| {
            cx.stop_propagation();
            on_dismiss(event, window, cx);
        })
        .debug_selector(|| "composer-reply-bar-dismiss".to_owned())
        .child(
            icon(Icon::Close, REPLY_BAR_ICON_PX, rest_ink)
                .group_hover(group_name, move |s| s.text_color(hover_ink)),
        )
}

fn dismiss_button_ids(root_id: &ElementId) -> (ElementId, SharedString) {
    (
        ElementId::Name(SharedString::from(format!("{root_id:?}-dismiss"))),
        // Static group name so GPUI's `GroupHitboxes` map does not retain empty per-root keys.
        SharedString::new_static("composer-reply-bar-dismiss"),
    )
}

/// Renders the compact quote-reply preview bar above the composer
/// (`6ecdb1f5:apps/desktop/src/app/chat/composer/reply-bar.tsx:14-54`).
///
/// Clicking the leading icon or quote line invokes `on_jump` when supplied; clicking the
/// trailing dismiss button invokes `on_dismiss`.
pub fn render_reply_bar(
    target: &ReplyTo,
    theme: &Theme,
    id: impl Into<ElementId>,
    on_jump: Option<ReplyClickHandler>,
    on_dismiss: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let root_id = id.into();
    let target_id = ElementId::Name(SharedString::from(format!("{root_id:?}-target")));
    let (dismiss_id, dismiss_group) = dismiss_button_ids(&root_id);

    let bg = theme.token_color("ui-bg-elevated", colors::UI_BG_ELEVATED);
    let border = theme.token_color("ui-stroke-tertiary", colors::UI_STROKE_TERTIARY);
    let tertiary = theme.token_color("ui-text-tertiary", colors::UI_TEXT_TERTIARY);
    let secondary = theme.token_color("ui-text-secondary", colors::UI_TEXT_SECONDARY);

    let (prefix, excerpt) = reply_bar_text(target);
    let styled_line = build_styled_quote(&prefix, &excerpt, tertiary, secondary);
    let target_el = build_target_row(target_id, styled_line, tertiary, on_jump);
    let dismiss_el = build_dismiss_button(dismiss_id, dismiss_group, theme, on_dismiss);

    div()
        .id(root_id)
        .mx(px(REPLY_BAR_MARGIN_X_PX))
        .mb(px(REPLY_BAR_MARGIN_BOTTOM_PX))
        .flex()
        .min_w_0()
        .items_center()
        .gap(px(REPLY_BAR_GAP_PX))
        .rounded(px(REPLY_BAR_RADIUS_PX))
        .border_1()
        .border_color(border)
        .bg(bg)
        .px(px(REPLY_BAR_PAD_X_PX))
        .py(px(REPLY_BAR_PAD_Y_PX))
        .text_size(px(REPLY_BAR_FONT_SIZE_PX))
        .line_height(px(REPLY_BAR_LINE_HEIGHT_PX))
        .text_color(secondary)
        .debug_selector(|| "composer-reply-bar".to_owned())
        .child(target_el)
        .child(dismiss_el)
}

/// Renders the quote-reply preview bar when `target` is `Some`, returning `None` otherwise.
pub fn render_reply_bar_if_some(
    target: Option<&ReplyTo>,
    theme: &Theme,
    id: impl Into<ElementId>,
    on_jump: Option<ReplyClickHandler>,
    on_dismiss: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Option<Stateful<Div>> {
    target.map(|reply| render_reply_bar(reply, theme, id, on_jump, on_dismiss))
}

/// Prepends the quote-reply preview bar immediately above `surface` when `target` is `Some`,
/// leaving `surface` untouched otherwise. Keeps `surface` as the last child of the column so
/// footer height measurement matches `status_stack` docking.
pub(crate) fn wrap_with_reply_bar(
    surface: Div,
    target: Option<&ReplyTo>,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let Some(target) = target else {
        return surface;
    };
    let on_jump: Option<ReplyClickHandler> = reply_target_id(target)
        .map(|id| Box::new(on_click_action(handler, ComposerAction::JumpToReply(id))) as _);
    let on_dismiss = on_click_action(handler, ComposerAction::CancelReply);
    let bar = render_reply_bar(target, theme, "composer-reply-bar", on_jump, on_dismiss);
    div()
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .max_w(px(COMPOSER_MAX_WIDTH_PX))
        .child(bar)
        .child(surface)
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use gpui::{CursorStyle, ElementId, FlexDirection, IntoElement, Length, Styled, div, px};
    use wings_i18n::generated::strings;
    use wings_icons::generated::Icon;
    use wings_tokens::generated::{colors, font_size, radius};
    use wings_ui::{Theme, ThemeSkin};

    use super::*;
    use crate::model::record_click_actions;
    use crate::view::{COMPOSER_MIN_HEIGHT_PX, render_composer};

    fn sample_reply(author: ReplyToAuthor, excerpt: &str, message_id: Option<&str>) -> ReplyTo {
        ReplyTo {
            author,
            excerpt: excerpt.to_owned(),
            message_id: message_id.map(str::to_owned),
            row_id: Some(42),
        }
    }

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

            let over: String = std::iter::repeat_n(ch, REPLY_EXCERPT_LIMIT + 7).collect();
            let got = reply_excerpt(&over);
            assert_eq!(got.chars().count(), REPLY_EXCERPT_LIMIT);
            assert!(got.ends_with('…'));
            let prefix: String = std::iter::repeat_n(ch, REPLY_EXCERPT_LIMIT - 1).collect();
            assert_eq!(&got[..prefix.len()], prefix);
        }

        let mut mixed = "x".repeat(REPLY_EXCERPT_LIMIT - 2);
        mixed.push_str("😀🚀!");
        let got = reply_excerpt(&mixed);
        assert_eq!(got.chars().count(), REPLY_EXCERPT_LIMIT);
        assert_eq!(got, format!("{}😀…", "x".repeat(REPLY_EXCERPT_LIMIT - 2)));
    }

    #[test]
    fn labels_text_and_target_id_follow_desktop_contract() {
        assert_eq!(REPLY_ICON, Icon::CornerUpLeft);
        assert_eq!(
            reply_author_label(ReplyToAuthor::User),
            strings::ASSISTANT_THREAD_REPLY_TARGET_USER
        );
        assert_eq!(
            reply_author_label(ReplyToAuthor::Assistant),
            strings::ASSISTANT_THREAD_REPLY_TARGET_AGENT
        );
        assert_eq!(format_replying_to(ReplyToAuthor::User), "Replying to You");
        assert_eq!(
            format_replying_to(ReplyToAuthor::Assistant),
            "Replying to Hermes"
        );

        let over = format!("  {}  ", "é".repeat(REPLY_EXCERPT_LIMIT + 3));
        let user_reply = sample_reply(ReplyToAuthor::User, &over, Some("msg-1"));
        let (prefix, excerpt) = reply_bar_text(&user_reply);
        assert_eq!(prefix, "Replying to You: ");
        assert_eq!(excerpt.chars().count(), REPLY_EXCERPT_LIMIT);
        assert!(excerpt.ends_with('…'));
        assert_eq!(reply_target_id(&user_reply).as_deref(), Some("msg-1"));

        let synthetic = ReplyTo {
            author: ReplyToAuthor::Assistant,
            excerpt: "hi".into(),
            message_id: None,
            row_id: Some(7),
        };
        assert_eq!(
            reply_target_id(&synthetic).as_deref(),
            Some("history-synthetic-reply-row-7")
        );

        let empty_id = ReplyTo {
            message_id: Some(String::new()),
            row_id: Some(9),
            ..synthetic.clone()
        };
        assert_eq!(
            reply_target_id(&empty_id).as_deref(),
            Some("history-synthetic-reply-row-9")
        );

        let unanchored = ReplyTo {
            message_id: None,
            row_id: None,
            ..synthetic
        };
        assert_eq!(reply_target_id(&unanchored), None);
    }

    #[test]
    fn none_hides_reply_bar_and_drops_unused_callbacks() {
        let theme = Theme::dark();
        let jump_tok = Rc::new(());
        let jump_ref = Rc::clone(&jump_tok);
        let dismiss_tok = Rc::new(());
        let dismiss_ref = Rc::clone(&dismiss_tok);
        let bar = render_reply_bar_if_some(
            None,
            &theme,
            "composer-reply-bar",
            Some(Box::new(move |_, _, _| {
                let _ = &jump_ref;
            })),
            move |_, _, _| {
                let _ = &dismiss_ref;
            },
        );
        assert!(bar.is_none());
        assert_eq!(Rc::strong_count(&jump_tok), 1);
        assert_eq!(Rc::strong_count(&dismiss_tok), 1);

        let handler: ActionHandler = Rc::new(|_, _, _| {});
        let (mut passthrough, actions) = record_click_actions(|| {
            wrap_with_reply_bar(div().w(px(123.0)), None, &theme, &handler)
        });
        assert!(actions.is_empty());
        assert_eq!(
            passthrough.style().size.width,
            Some(Length::Definite(px(123.0).into()))
        );
    }

    #[test]
    fn reply_bar_matches_tokens_across_themes_and_retains_callbacks() {
        let target = sample_reply(ReplyToAuthor::Assistant, "Earlier answer", Some("m-9"));
        for skin in ThemeSkin::ALL {
            for base in [Theme::dark(), Theme::light()] {
                let theme = base.with_skin(skin);
                let jump_tok = Rc::new(());
                let jump_ref = Rc::clone(&jump_tok);
                let dismiss_tok = Rc::new(());
                let dismiss_ref = Rc::clone(&dismiss_tok);
                let mut bar = render_reply_bar(
                    &target,
                    &theme,
                    "reply-bar-1",
                    Some(Box::new(move |_, _, _| {
                        let _ = &jump_ref;
                    })),
                    move |_, _, _| {
                        let _ = &dismiss_ref;
                    },
                );
                assert_eq!(Rc::strong_count(&jump_tok), 2);
                assert_eq!(Rc::strong_count(&dismiss_tok), 2);
                assert_eq!(
                    bar.interactivity().element_id,
                    Some(ElementId::Name("reply-bar-1".into()))
                );
                let s = bar.style();
                assert_eq!(s.margin.left, Some(px(REPLY_BAR_MARGIN_X_PX).into()));
                assert_eq!(s.margin.right, Some(px(REPLY_BAR_MARGIN_X_PX).into()));
                assert_eq!(s.margin.bottom, Some(px(REPLY_BAR_MARGIN_BOTTOM_PX).into()));
                assert_eq!(s.gap.width, Some(px(REPLY_BAR_GAP_PX).into()));
                assert_eq!(s.padding.left, Some(px(REPLY_BAR_PAD_X_PX).into()));
                assert_eq!(s.padding.top, Some(px(REPLY_BAR_PAD_Y_PX).into()));
                assert_eq!(s.corner_radii.top_left, Some(px(radius::RADIUS_LG).into()));
                assert_eq!(s.border_widths.top, Some(px(1.0).into()));
                assert_eq!(
                    s.border_color,
                    Some(theme.token_color("ui-stroke-tertiary", colors::UI_STROKE_TERTIARY))
                );
                assert_eq!(
                    s.background,
                    Some(
                        theme
                            .token_color("ui-bg-elevated", colors::UI_BG_ELEVATED)
                            .into()
                    )
                );
                assert_eq!(
                    s.text.font_size,
                    Some(px(font_size::CONVERSATION_CAPTION_FONT_SIZE).into())
                );
                assert_eq!(
                    s.text.line_height,
                    Some(px(REPLY_BAR_LINE_HEIGHT_PX).into())
                );
                assert_eq!(
                    s.text.color,
                    Some(theme.token_color("ui-text-secondary", colors::UI_TEXT_SECONDARY))
                );
                // Child `AnyElement`s live in GPUI's per-frame element arena until frame clear.
                drop(bar);

                let tertiary = theme.token_color("ui-text-tertiary", colors::UI_TEXT_TERTIARY);
                let btn_tok = Rc::new(());
                let btn_ref = Rc::clone(&btn_tok);
                let mut btn = build_dismiss_button(
                    "dismiss-1".into(),
                    "dismiss-grp".into(),
                    &theme,
                    move |_, _, _| {
                        let _ = &btn_ref;
                    },
                );
                assert_eq!(Rc::strong_count(&btn_tok), 2);
                let bs = btn.style();
                let sz = Some(px(REPLY_BAR_DISMISS_SIZE_PX).into());
                assert_eq!((bs.size.width, bs.size.height), (sz, sz));
                assert_eq!(bs.flex_shrink, Some(0.0));
                assert_eq!(bs.corner_radii.top_left, Some(px(radius::RADIUS_MD).into()));
                assert_eq!(bs.background, Some(theme.transparent().into()));
                assert_eq!(bs.text.color, Some(tertiary));
                assert_eq!(bs.mouse_cursor, Some(CursorStyle::PointingHand));
                drop(btn);
                assert_eq!(Rc::strong_count(&btn_tok), 1);

                let mut static_row =
                    build_target_row("tgt-0".into(), StyledText::new("hi"), tertiary, None);
                assert_eq!(static_row.style().mouse_cursor, Some(CursorStyle::Arrow));
                let row_tok = Rc::new(());
                let row_ref = Rc::clone(&row_tok);
                let mut live_row = build_target_row(
                    "tgt-1".into(),
                    StyledText::new("hi"),
                    tertiary,
                    Some(Box::new(move |_, _, _| {
                        let _ = &row_ref;
                    })),
                );
                assert_eq!(Rc::strong_count(&row_tok), 2);
                assert_eq!(
                    live_row.style().mouse_cursor,
                    Some(CursorStyle::PointingHand)
                );
                drop(live_row);
                assert_eq!(Rc::strong_count(&row_tok), 1);
            }
        }
    }

    #[test]
    fn composer_state_and_wrap_wire_jump_and_cancel_actions() {
        let reply = sample_reply(ReplyToAuthor::User, "Quoted line", Some("msg-12"));
        let mut state = ComposerState::default();
        assert_eq!(state.pending_reply, None);
        assert!(!state.apply_action(ComposerAction::CancelReply));

        state = state.with_pending_reply(Some(reply.clone()));
        assert_eq!(state.pending_reply.as_ref(), Some(&reply));
        assert!(!state.apply_action(ComposerAction::JumpToReply("msg-12".into())));
        assert_eq!(state.pending_reply.as_ref(), Some(&reply));
        assert!(state.apply_action(ComposerAction::CancelReply));
        assert_eq!(state.pending_reply, None);
        assert!(!state.apply_action(ComposerAction::CancelReply));

        let theme = Theme::dark();
        let handler: ActionHandler = Rc::new(|_, _, _| {});
        let (mut wrapped, actions) =
            record_click_actions(|| wrap_with_reply_bar(div(), Some(&reply), &theme, &handler));
        assert_eq!(wrapped.style().flex_direction, Some(FlexDirection::Column));
        assert_eq!(
            wrapped.style().max_size.width,
            Some(Length::Definite(px(COMPOSER_MAX_WIDTH_PX).into()))
        );
        assert_eq!(
            actions,
            vec![
                ComposerAction::JumpToReply("msg-12".into()),
                ComposerAction::CancelReply,
            ]
        );

        let synthetic = ReplyTo {
            message_id: None,
            row_id: Some(77),
            ..reply.clone()
        };
        let (_, syn_actions) =
            record_click_actions(|| wrap_with_reply_bar(div(), Some(&synthetic), &theme, &handler));
        assert_eq!(
            syn_actions,
            vec![
                ComposerAction::JumpToReply("history-synthetic-reply-row-77".into()),
                ComposerAction::CancelReply,
            ]
        );

        let unanchored = ReplyTo {
            message_id: None,
            row_id: None,
            ..reply.clone()
        };
        let (_, dismiss_only) = record_click_actions(|| {
            wrap_with_reply_bar(div(), Some(&unanchored), &theme, &handler)
        });
        assert_eq!(dismiss_only, vec![ComposerAction::CancelReply]);

        let (mut plain, plain_actions) = record_click_actions(|| {
            render_composer(&ComposerState::default(), &theme, |_, _, _| {})
        });
        assert_eq!(
            plain.style().min_size.height,
            Some(px(COMPOSER_MIN_HEIGHT_PX).into())
        );
        assert!(!plain_actions.iter().any(|a| matches!(
            a,
            ComposerAction::CancelReply | ComposerAction::JumpToReply(_)
        )));

        let with_reply = ComposerState::default().with_pending_reply(Some(reply));
        let (el, reply_actions) =
            record_click_actions(|| render_composer(&with_reply, &theme, |_, _, _| {}));
        assert!(reply_actions.contains(&ComposerAction::JumpToReply("msg-12".into())));
        assert!(reply_actions.contains(&ComposerAction::CancelReply));
        let _ = el.into_any_element();

        let with_tray = ComposerState {
            show_status_grip: true,
            background_task_count: 1,
            status_drawer_open: true,
            ..with_reply
        };
        let (tray_el, tray_actions) =
            record_click_actions(|| render_composer(&with_tray, &theme, |_, _, _| {}));
        assert!(tray_actions.contains(&ComposerAction::JumpToReply("msg-12".into())));
        assert!(tray_actions.contains(&ComposerAction::CancelReply));
        assert!(tray_actions.contains(&ComposerAction::ToggleStatusDrawer));
        let _ = tray_el.into_any_element();
    }

    #[test]
    fn dismiss_button_uses_distinct_id_and_static_group_name() {
        let (id_a, group_a) = dismiss_button_ids(&ElementId::from("reply-bar-a"));
        let (id_b, group_b) = dismiss_button_ids(&ElementId::from("reply-bar-b"));
        let (id_num, group_num) = dismiss_button_ids(&ElementId::from(99_usize));
        assert_ne!(id_a, id_b);
        assert_ne!(id_a, id_num);
        assert_eq!(group_a.as_str(), "composer-reply-bar-dismiss");
        assert_eq!(group_b.as_str(), "composer-reply-bar-dismiss");
        assert_eq!(group_num.as_str(), "composer-reply-bar-dismiss");
        assert!(std::ptr::eq(group_a.as_ptr(), group_b.as_ptr()));
        assert!(std::ptr::eq(group_a.as_ptr(), group_num.as_ptr()));

        let theme = Theme::dark();
        let mut btn_a = build_dismiss_button(id_a.clone(), group_a, &theme, |_, _, _| {});
        let mut btn_b = build_dismiss_button(id_b.clone(), group_b, &theme, |_, _, _| {});
        assert_eq!(btn_a.interactivity().element_id, Some(id_a));
        assert_eq!(btn_b.interactivity().element_id, Some(id_b));
        assert_ne!(
            btn_a.interactivity().element_id,
            btn_b.interactivity().element_id
        );
    }
}
