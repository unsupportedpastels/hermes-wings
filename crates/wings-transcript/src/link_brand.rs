//! Ordinary external-link host brand-icon matching and inline link segment helpers.
//!
//! Matches Hermes Desktop `6ecdb1f` `lib/brand-icon.ts:187-189,408-429`,
//! `lib/external-link.tsx:339-345,406-418`, and `styles.css:936-939,982-1022`:
//! - Suffix-walk normalized hostnames (stripping `www.`, skipping bare TLDs) on valid HTTP(S) URLs.
//! - `.ref > svg`: `0.875em` (`12.25px` at `14px` body), `0.25em` (`3.5px`) trailing margin,
//!   `opacity: 0.8`, tinted with link ink (`currentColor`).
//! - Attach the icon only to the first non-empty link segment and charge its chrome width once in
//!   [`InlineFlow::push_subpixel_widget`] while keeping remaining segments wrappable.

use std::rc::Rc;
use wings_ui::scale::px;

use gpui::{
    App, ClickEvent, Div, ElementId, Hsla, InteractiveElement, IntoElement, ParentElement,
    SharedString, Stateful, StatefulInteractiveElement, Styled, Svg, Window, div,
    prelude::FluentBuilder,
};
use wings_icons::generated::Icon;
use wings_tokens::generated::font_size;
use wings_ui::Theme;
use wings_ui::icon::icon;
use wings_ui::tooltip::{TipKind, TooltipTimingExt as _, tooltip_view};

use crate::link_card_parts::is_http_url;
use crate::markdown_render::inline_flow::{FlowLink, InlineFlow};
use crate::markdown_render::{LinkClick, shared_link_click, split_inline_link_tokens};
use crate::model::{ActionHandler, TranscriptAction};
use crate::user_text::InlineStyle;

/// Brand mark box size (`0.875em` at `14px` body = `12.25px`, `styles.css:1019-1020`).
pub(crate) const BRAND_LINK_ICON_SIZE_PX: f32 = font_size::PORTAL_TYPE_BODY_SIZE * 0.875;
/// Trailing space between the brand mark and link label (`0.25em` = `3.5px`, `styles.css:1013`).
pub(crate) const BRAND_LINK_GAP_PX: f32 = font_size::PORTAL_TYPE_BODY_SIZE * 0.25;
/// Total horizontal advance added to the first non-empty branded link segment (`15.75px`).
pub(crate) const BRAND_LINK_CHROME_W_PX: f32 = BRAND_LINK_ICON_SIZE_PX + BRAND_LINK_GAP_PX;
/// Brand mark ink opacity (`styles.css:1014`).
pub(crate) const BRAND_LINK_OPACITY: f32 = 0.8;

/// Recognized external-link host brand for ordinary (non-tracked-preview) inline links.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LinkBrand {
    GitHub,
}

impl LinkBrand {
    /// Returns the generated `wings_icons` glyph for this brand (`SiGithub` from
    /// `@icons-pack/react-simple-icons`).
    pub(crate) const fn icon(self) -> Option<Icon> {
        let Self::GitHub = self;
        Some(Icon::Github)
    }
}

fn extract_http_host(url: &str) -> Option<&str> {
    if !is_http_url(url) {
        return None;
    }
    let (_, rest) = url.split_once("://")?;
    let authority = rest.split(['/', '?', '#', '\\']).next()?;
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, hp)| hp);
    let host = if let Some(after) = host_port.strip_prefix('[') {
        after
            .strip_suffix(']')
            .or_else(|| after.split_once("]:").map(|(h, _)| h))
            .unwrap_or("")
    } else {
        host_port.split_once(':').map_or(host_port, |(h, _)| h)
    };
    (!host.is_empty()).then_some(host)
}

/// Resolves an allowed HTTP(S) URL's hostname to its external-link brand, walking domain
/// suffixes from longest to shortest so subdomains inherit their parent's mark without matching
/// bare TLDs, malformed/empty labels, or non-HTTP(S) schemes.
pub(crate) fn resolve_link_brand(url: &str) -> Option<LinkBrand> {
    let raw_host = extract_http_host(url)?;
    let lower = raw_host.trim().to_ascii_lowercase();
    let host = lower.strip_prefix("www.").unwrap_or(&lower);
    let parts: Vec<&str> = host.split('.').collect();
    if parts.len() < 2 || parts.iter().any(|part| part.is_empty()) {
        return None;
    }
    let mut suffix = host;
    for _ in 0..(parts.len() - 1) {
        if matches!(suffix, "github.com" | "github.io" | "githubusercontent.com") {
            return Some(LinkBrand::GitHub);
        }
        let Some((_, rest)) = suffix.split_once('.') else {
            break;
        };
        suffix = rest;
    }
    None
}

/// Resolves the bundled inline brand [`Icon`] for `url`, returning `None` for unknown hosts,
/// rejected schemes, or brands whose glyph has not yet been generated into `wings_icons`.
pub(crate) fn brand_icon_for_url(url: &str) -> Option<Icon> {
    resolve_link_brand(url).and_then(LinkBrand::icon)
}

/// Builds the leading inline brand glyph tinted to `ink` at [`BRAND_LINK_OPACITY`].
pub(crate) fn build_brand_link_icon(kind: Icon, ink: Hsla) -> Svg {
    icon(
        kind,
        BRAND_LINK_ICON_SIZE_PX,
        ink.opacity(BRAND_LINK_OPACITY),
    )
    .mr(px(BRAND_LINK_GAP_PX))
}

/// The look of a link label, or of one word of it, optionally after a leading brand glyph that
/// stays glued to the text (`whitespace_nowrap`).
///
/// 6ecdb1f: `MarkdownLink` -> `PrettyLink` -> `ExternalLink` (`markdown-text.tsx:376`,
/// `external-link.tsx:364`) emits `<a class="ref">` without `data-ref`, styled by
/// `styles.css:936-939,982-1022` (`--ref-color: var(--dt-primary)`, no resting underline,
/// underline on hover; `redesign.css:845` targets `a:not(.ref)`).
fn link_face(lbl: &str, opens: bool, brand: Option<Icon>, t: &Theme) -> Div {
    let ink = link_ink(opens, t);
    let brand = brand.filter(|_| opens);
    let sel = (crate::file_markdown::is_active() && opens)
        .then(|| format!("file-md-link-{}", lbl.trim()));
    div()
        .when_some(sel, |el, s| el.debug_selector(move || s.clone()))
        .when(brand.is_some(), |el| {
            el.flex().items_center().whitespace_nowrap()
        })
        .text_color(ink)
        .when_some(brand, |el, kind| el.child(build_brand_link_icon(kind, ink)))
        .child(crate::find::marks::track_find_inline_link(lbl.to_owned()))
}

fn link_ink(opens: bool, t: &Theme) -> Hsla {
    if opens { t.primary() } else { t.text_primary() }
}

/// Builds a link drawn in one piece, with its own underline, hand and click.
pub(crate) fn link_el_with_brand(
    id: &str,
    lbl: &str,
    ck: Option<&LinkClick>,
    brand: Option<Icon>,
    t: &Theme,
) -> Stateful<Div> {
    link_face(lbl, ck.is_some(), brand, t)
        .id(ElementId::Name(SharedString::from(id.to_owned())))
        .when_some(ck, |el, ck| {
            let ck = Rc::clone(ck);
            el.cursor_pointer()
                .hover(Styled::underline)
                .on_click(move |ev, w, cx| ck(ev, w, cx))
        })
}

/// Attaches a hover tooltip showing `url` when `url` is a valid target (matching Desktop
/// `PrettyLink` `title={target}` in `external-link.tsx:413`).
pub(crate) fn attach_url_tooltip(el: Stateful<Div>, url: &str, theme: &Theme) -> Stateful<Div> {
    let (tip, tip_theme) = (SharedString::from(url.to_owned()), *theme);
    el.timed_tooltip(TipKind::Default, move |_, cx| {
        tooltip_view(tip.clone(), tip_theme, cx)
    })
}

/// Click handler for ordinary inline transcript links: delegates HTTP(S) (and file-preview links)
/// to [`shared_link_click`], and admits strictly validated `mailto:` links outside `file_markdown`
/// previews so they share HTTP(S) link styling, hover underline, tooltip, and external-open flow
/// (`shared_link_click` stays HTTP(S)-only for PR/Linear chips and file-preview handlers).
/// Matches Desktop `584faaea` `markdown-text.tsx:318-338` and `styles.css:936-1003` (no `:visited`
/// override on `.ref`; both unvisited and visited links use `var(--dt-primary)`).
pub(crate) fn inline_link_click(url: &str, handler: &ActionHandler) -> Option<LinkClick> {
    if let Some(click) = shared_link_click(url, handler) {
        return Some(click);
    }
    (!crate::file_markdown::is_active() && crate::selection_overlay::link_menu::is_mailto_url(url))
        .then(|| {
            let (h, u) = (Rc::clone(handler), Box::<str>::from(url));
            Rc::new(move |_: &ClickEvent, w: &mut Window, cx: &mut App| {
                cx.stop_propagation();
                h(
                    TranscriptAction::OpenUrlExternal(u.as_ref().to_owned()),
                    w,
                    cx,
                );
            }) as LinkClick
        })
}

/// Validates `url` once, resolves its bundled brand glyph, and pushes split link segments.
pub(crate) fn push_inline_link(
    flow: &mut InlineFlow,
    node_id: &str,
    label: &str,
    url: &str,
    style: InlineStyle,
    theme: &Theme,
    handler: &ActionHandler,
) {
    let click = inline_link_click(url, handler);
    let brand = click.as_ref().and_then(|_| brand_icon_for_url(url));
    let tip = (click.is_some() || crate::selection_overlay::link_menu::is_mailto_url(url))
        .then_some(*theme);
    #[cfg(test)]
    let mailto_sel = (click.is_some() && crate::selection_overlay::link_menu::is_mailto_url(url))
        .then(|| SharedString::from(format!("transcript-link-mailto-{}", label.trim())));
    push_segments(
        flow,
        label,
        LinkMeta {
            node_id,
            url,
            click,
            brand,
            tip,
            #[cfg(test)]
            debug_sel: mailto_sel.as_ref(),
        },
        style,
        theme,
    );
}

struct LinkMeta<'a> {
    node_id: &'a str,
    url: &'a str,
    click: Option<LinkClick>,
    brand: Option<Icon>,
    tip: Option<Theme>,
    #[cfg(test)]
    debug_sel: Option<&'a SharedString>,
}

/// Splits an ordinary inline link across breakable tokens, attaching `brand` (and charging
/// [`BRAND_LINK_CHROME_W_PX`]) only on the first non-whitespace segment when `click` is valid.
#[cfg(test)]
pub(crate) fn push_inline_link_with_brand(
    flow: &mut InlineFlow,
    node_id: &str,
    label: &str,
    click: Option<&LinkClick>,
    brand: Option<Icon>,
    style: InlineStyle,
    theme: &Theme,
) {
    push_segments(
        flow,
        label,
        LinkMeta {
            node_id,
            url: "",
            click: click.cloned(),
            brand,
            tip: None,
            debug_sel: None,
        },
        style,
        theme,
    );
}

/// Draws the label word by word, so the paragraph can break in it. The words are only text: the
/// link they belong to answers the pointer.
fn push_segments(
    flow: &mut InlineFlow,
    label: &str,
    meta: LinkMeta<'_>,
    style: InlineStyle,
    theme: &Theme,
) {
    let opens = meta.click.is_some();
    let mut pending_brand = meta.brand.filter(|_| opens);
    let link = FlowLink {
        id: ElementId::Name(SharedString::from(meta.node_id.to_owned())),
        url: SharedString::from(meta.url.to_owned()),
        ink: link_ink(opens, theme),
        click: meta.click,
        tip: meta.tip,
    };
    let parts = split_inline_link_tokens(label);
    let split = parts.len() > 1;
    let mut push_seg = |flow: &mut InlineFlow, seg: &str| {
        let seg_brand = (!seg.trim().is_empty())
            .then(|| pending_brand.take())
            .flatten();
        let chrome_w = if seg_brand.is_some() {
            BRAND_LINK_CHROME_W_PX
        } else {
            0.0
        };
        let el = link_face(seg, opens, seg_brand, theme)
            .when(split && seg_brand.is_none(), Styled::min_w_0);
        #[cfg(test)]
        let el = el.when_some(meta.debug_sel.cloned(), |el, s| {
            el.debug_selector(move || s.to_string())
        });
        let wrap = div()
            .min_w_0()
            .when(style.bold, |d| d.font_weight(Theme::weight_semibold()))
            .when(style.italic, Styled::italic)
            .child(el)
            .into_any_element();
        if seg.is_empty() {
            flow.push_widget(wrap);
        } else {
            flow.push_subpixel_widget(wrap, seg.to_owned(), style, chrome_w);
        }
    };
    flow.push_link(link, |flow| {
        if split {
            for seg in parts {
                push_seg(flow, seg);
            }
        } else {
            push_seg(flow, label);
        }
    });
}
