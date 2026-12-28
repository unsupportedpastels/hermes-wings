//! Native cards for bare third-party links recognized by the embed matchers.
//!
//! A card never contacts the provider by itself. While live frames are unavailable it offers to
//! open the link; otherwise it reserves the embed's footprint and asks for consent first.

use std::rc::Rc;
use wings_ui::scale::px;

use gpui::{
    AnyElement, Div, ElementId, InteractiveElement, IntoElement, ParentElement, SharedString,
    Stateful, StatefulInteractiveElement, Styled, div, prelude::FluentBuilder,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_protocol::url_embeds::{EmbedDescriptor, EmbedSize, detect_embed, embed_host_label};
use wings_tokens::generated::{colors, font_size, radius};
use wings_ui::Theme;
use wings_ui::icon::icon;
use wings_ui::menu::{menu_row, menu_surface};
use wings_ui::z_order::{POPOVER, deferred_layer};

use crate::embed_state::{
    EmbedAction, EmbedMode, dispatch_embed_action, is_menu_open, live_frames_available, set_menu,
    with_embed_state,
};
use crate::markdown::Inline;
use crate::model::{ActionHandler, TranscriptAction, on_click_action};
use crate::selection_text::selectable_inert;

/// Height cap for reserved embed footprints.
const EMBED_MAX_H_PX: f32 = 264.0;
const EMBED_MIN_W_PX: f32 = 236.0;
/// Most cards rendered below one paragraph.
const MAX_CARDS_PER_PARAGRAPH: usize = 4;

/// Returns embeds for bare autolinks (label equal to target); labeled links stay plain.
pub(crate) fn bare_embeds(inlines: &[Inline]) -> Vec<EmbedDescriptor> {
    let mut out: Vec<EmbedDescriptor> = Vec::new();
    for inline in inlines {
        if let Inline::Link { label, url } = inline
            && label.trim() == url
            && let Some(found) = detect_embed(url)
            && out.iter().all(|known| known.id != found.id)
        {
            out.push(found);
            if out.len() == MAX_CARDS_PER_PARAGRAPH {
                break;
            }
        }
    }
    out
}

fn is_standalone_link(inlines: &[Inline]) -> bool {
    let mut solid = inlines
        .iter()
        .filter(|n| !matches!(n, Inline::Text(t) if t.trim().is_empty()));
    matches!(solid.next(), Some(Inline::Link { .. })) && solid.next().is_none()
}

/// Renders a paragraph through `prose`, adding a card for each embeddable bare link.
///
/// A paragraph holding nothing but the link is replaced by its card.
pub(crate) fn render_paragraph(
    inlines: &[Inline],
    id_prefix: &str,
    theme: &Theme,
    handler: &ActionHandler,
    prose: impl FnOnce() -> Div,
) -> Div {
    if with_embed_state(|s| s.mode) == EmbedMode::Off {
        return prose();
    }
    let embeds = bare_embeds(inlines);
    if embeds.is_empty() {
        return prose();
    }
    let mut col = div().flex().flex_col().gap(px(8.0)).w_full().min_w_0();
    if !is_standalone_link(inlines) {
        col = col.child(prose());
    }
    for (idx, embed) in embeds.iter().enumerate() {
        let key = format!("{id_prefix}-embed{idx}");
        col = col.child(render_embed_card(embed, &key, theme, handler));
    }
    col
}

/// Returns the reserved `(width, height)` for a loaded embed, capped to `EMBED_MAX_H_PX`.
pub fn embed_footprint(descriptor: &EmbedDescriptor) -> (f32, f32) {
    let max_w = f32::from(descriptor.max_width);
    match descriptor.size {
        EmbedSize::Aspect(w, h) => {
            let ratio = f32::from(w) / f32::from(h.max(1));
            let width = max_w.min(EMBED_MAX_H_PX * ratio);
            (width.max(EMBED_MIN_W_PX), width / ratio)
        }
        EmbedSize::Height(h) => (max_w, f32::from(h).min(EMBED_MAX_H_PX)),
    }
}

fn element_id(key: &str, part: &str) -> ElementId {
    ElementId::Name(SharedString::from(format!("{key}-{part}")))
}

/// Compact bordered button shared by embed and preview cards.
pub(crate) fn card_button(
    id: ElementId,
    glyph: Icon,
    label: Option<&'static str>,
    theme: &Theme,
) -> Stateful<Div> {
    let hover = theme.control_hover();
    div()
        .id(id)
        .flex_none()
        .flex()
        .items_center()
        .gap(px(6.0))
        .h(px(24.0))
        .px(px(8.0))
        .rounded(px(radius::RADIUS_MD))
        .border_1()
        .border_color(theme.border_hairline())
        .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
        .text_color(theme.text_primary())
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .on_mouse_down(gpui::MouseButton::Left, crate::model::stop_selection_press)
        .child(icon(glyph, 12.0, theme.text_secondary()))
        .when_some(label, |el, text| el.child(text))
}

fn consent_menu(embed: &EmbedDescriptor, key: &str, theme: &Theme) -> AnyElement {
    let provider = embed.provider;
    let allow = format!(
        "{} {}",
        strings::ASSISTANT_APPROVAL_ALWAYS_ALLOW,
        provider.label()
    );
    let surface = menu_surface(theme)
        .occlude()
        .on_mouse_down_out(|_, window, _| set_menu(None, window))
        .child(
            menu_row(
                element_id(key, "allow"),
                allow,
                Some(Icon::Play),
                false,
                theme,
            )
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                dispatch_embed_action(EmbedAction::AllowProvider(provider), window, cx);
            }),
        );
    deferred_layer(
        div().absolute().top(px(28.0)).left_0().child(surface),
        POPOVER,
    )
    .into_any_element()
}

fn load_controls(embed: &EmbedDescriptor, key: &str, ask: bool, theme: &Theme) -> Div {
    let (target, menu_key) = (embed.clone(), Rc::<str>::from(key));
    let open = is_menu_open(key);
    div()
        .relative()
        .flex()
        .items_center()
        .gap(px(4.0))
        .child(
            card_button(
                element_id(key, "load"),
                Icon::Play,
                Some(strings::PREVIEW_OPEN_PREVIEW),
                theme,
            )
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                dispatch_embed_action(EmbedAction::Load(target.clone()), window, cx);
            }),
        )
        .when(ask, |el| {
            el.child(
                card_button(element_id(key, "more"), Icon::ChevronDown, None, theme).on_click(
                    move |_, window, cx| {
                        cx.stop_propagation();
                        set_menu((!open).then_some(menu_key.as_ref()), window);
                    },
                ),
            )
            .when(open, |el| el.child(consent_menu(embed, key, theme)))
        })
}

/// Renders the native card for one recognized embed.
pub(crate) fn render_embed_card(
    embed: &EmbedDescriptor,
    key: &str,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let live = live_frames_available();
    let ask = live && !with_embed_state(|s| s.is_consented(embed));
    let (width, height) = embed_footprint(embed);
    let stroke = theme.token_color("ui-stroke-tertiary", colors::UI_STROKE_TERTIARY);
    let fill = theme
        .token_color("ui-bg-quinary", colors::UI_BG_QUINARY)
        .opacity(0.3);
    let caption = format!("{} · {}", embed.provider.label(), embed_host_label(embed));
    let open = card_button(
        element_id(key, "open"),
        Icon::ExternalLink,
        Some(strings::PREVIEW_OPEN_IN_BROWSER),
        theme,
    )
    .on_click(on_click_action(
        handler,
        TranscriptAction::OpenUrlExternal(embed.source_url.clone()),
    ));
    div()
        .flex()
        .flex_col()
        .items_start()
        .justify_center()
        .gap(px(8.0))
        .w_full()
        .max_w(px(width))
        .min_w_0()
        .p(px(12.0))
        .rounded(px(radius::RADIUS_LG))
        .border_1()
        .border_dashed()
        .border_color(stroke)
        .bg(fill)
        .when(ask, |el| el.min_h(px(height)).items_center())
        .debug_selector(|| "transcript-embed-card".to_owned())
        .child(
            div()
                .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
                .text_color(theme.text_tertiary())
                .child(SharedString::from(caption)),
        )
        .child(
            div()
                .w_full()
                .min_w_0()
                .text_color(theme.text_secondary())
                .child(selectable_inert(embed.source_url.clone())),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap(px(6.0))
                .when(live, |el| el.child(load_controls(embed, key, ask, theme)))
                .child(open),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::embed_state::{EmbedTranscriptState, set_embed_action_handler, update_embed_state};
    use crate::markdown::parse_inlines;
    use std::cell::Cell;

    const VIDEO: &str = "https://youtu.be/dQw4w9WgXcQ";

    #[test]
    fn only_bare_recognized_links_become_cards() {
        assert_eq!(bare_embeds(&parse_inlines(VIDEO)).len(), 1);
        assert_eq!(bare_embeds(&parse_inlines(&format!("<{VIDEO}>"))).len(), 1);
        assert!(bare_embeds(&parse_inlines(&format!("[watch]({VIDEO})"))).is_empty());
        assert!(bare_embeds(&parse_inlines(&format!("`{VIDEO}`"))).is_empty());
        assert!(bare_embeds(&parse_inlines("https://example.com/a")).is_empty());
        let repeated = format!("{VIDEO} and {VIDEO} and https://vimeo.com/7");
        assert_eq!(bare_embeds(&parse_inlines(&repeated)).len(), 2);
        let many: Vec<_> = (1..9).map(|i| format!("https://vimeo.com/{i}")).collect();
        assert_eq!(
            bare_embeds(&parse_inlines(&many.join(" "))).len(),
            MAX_CARDS_PER_PARAGRAPH
        );
        assert!(is_standalone_link(&parse_inlines(VIDEO)));
        assert!(!is_standalone_link(&parse_inlines(&repeated)));
    }

    #[test]
    fn prose_is_kept_except_for_a_lone_link_and_in_off_mode() {
        let handler: ActionHandler = Rc::new(|_, _, _| {});
        let used_prose = |text: &str| {
            let used = Cell::new(false);
            let _ = render_paragraph(&parse_inlines(text), "p", &Theme::dark(), &handler, || {
                used.set(true);
                div()
            });
            used.get()
        };
        assert!(!used_prose(VIDEO));
        assert!(used_prose(&format!("see {VIDEO}")));
        assert!(used_prose("plain"));
        update_embed_state(|s| s.mode = EmbedMode::Off);
        assert!(used_prose(VIDEO));
        update_embed_state(|s| *s = EmbedTranscriptState::default());
    }

    #[test]
    fn facade_reserves_the_footprint_only_while_asking() {
        let handler: ActionHandler = Rc::new(|_, _, _| {});
        let embed = detect_embed(VIDEO).expect("video");
        for theme in [Theme::dark(), Theme::light()] {
            let min_h = || {
                render_embed_card(&embed, "k", &theme, &handler)
                    .style()
                    .min_size
                    .height
            };
            assert_eq!(min_h(), None);
            set_embed_action_handler(Some(Rc::new(|_, _, _| {})));
            assert_eq!(min_h(), Some(px(EMBED_MAX_H_PX).into()));
            update_embed_state(|s| s.mark_loaded(&embed.id));
            assert_eq!(min_h(), None);
            update_embed_state(|s| *s = EmbedTranscriptState::default());
            set_embed_action_handler(None);
        }
    }

    #[test]
    fn footprints_respect_ratio_and_caps() {
        let size = |url: &str| embed_footprint(&detect_embed(url).expect("embed"));
        let (w, h) = size(VIDEO);
        assert!((w / h - 16.0 / 9.0).abs() < 0.01 && h <= EMBED_MAX_H_PX);
        assert_eq!(size("https://open.spotify.com/show/a1"), (480.0, 152.0));
        assert_eq!(size("https://x.com/a/status/1"), (480.0, EMBED_MAX_H_PX));
        let (w, h) = size("https://www.tiktok.com/@u/video/1");
        assert!(w >= EMBED_MIN_W_PX && h <= EMBED_MAX_H_PX);
    }
}
