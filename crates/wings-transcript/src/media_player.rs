//! Video and sound in a message (`media-attachment.tsx` `MediaPlaybackAttachment`).
//!
//! At rest a player is a few drawn boxes: nothing is loaded and no web view exists. Pressing Play
//! sends [`TranscriptAction::PlayMedia`]; the app then lends the running player's picture to the
//! message that asked, through [`set_media_view`].

use std::cell::RefCell;
use std::hash::{Hash, Hasher};
use std::rc::Rc;
use wings_ui::scale::px;

use gpui::{
    AnyElement, Div, ElementId, Hsla, InteractiveElement, IntoElement, ParentElement, SharedString,
    Stateful, StatefulInteractiveElement, Styled, div, linear_color_stop, linear_gradient,
    prelude::FluentBuilder,
};
use wings_i18n::generated::strings;
use wings_i18n::media as copy;
use wings_icons::generated::Icon;
use wings_tokens::generated::{colors, font_size, radius};
use wings_ui::Theme;
use wings_ui::controls::icon_button;
use wings_ui::icon::icon;
use wings_ui::tooltip::{TipKind, TooltipTimingExt as _, tooltip_view};

use crate::link_card_parts::is_http_url;
use crate::markdown::Inline;
use crate::model::{
    ActionHandler, MessageAttachment, TranscriptAction, TranscriptMessage, on_click_action,
};

/// `max-w-2xl`, `max-w-md` and `max-h-112`.
const VIDEO_MAX_W_PX: f32 = 672.0;
const AUDIO_MAX_W_PX: f32 = 448.0;
const VIDEO_MAX_H_PX: f32 = 448.0;
/// A video element with no picture yet is this tall.
const VIDEO_IDLE_H_PX: f32 = 150.0;
/// The system's sound controls.
const AUDIO_H_PX: f32 = 54.0;
const PAD_PX: f32 = 12.0;
/// Space the page's text style keeps above and below a video.
const VIDEO_GAP_PX: f32 = 24.0;
/// Most players drawn below one paragraph.
const MAX_PER_PARAGRAPH: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MediaKind {
    Audio,
    Video,
}

/// One playable file of a message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MediaItem {
    /// Tells this place in the chat from others that show the same file.
    pub key: String,
    /// A path on the chat's machine, a web address, or the id of a message attachment.
    pub source: String,
    pub name: String,
    pub kind: MediaKind,
}

/// The player that is running, as the message that owns it draws it.
#[derive(Clone)]
pub struct ActiveMedia {
    pub key: String,
    /// Width divided by height, once the file is open.
    pub ratio: Option<f32>,
    /// The picture. `None` while it is drawn elsewhere, such as over the whole window.
    pub surface: Rc<dyn Fn() -> Option<AnyElement>>,
}

/// What the app tells the messages before each draw.
#[derive(Clone, Default)]
pub struct MediaView {
    /// Whether this computer and this page can play at all.
    pub available: bool,
    /// Nothing may play for now, because a voice conversation is running.
    pub quiet: bool,
    pub active: Option<ActiveMedia>,
    /// Keys of files that would not play.
    pub failed: Vec<String>,
}

thread_local! {
    static VIEW: RefCell<MediaView> = RefCell::default();
}

/// Sets what the messages of the window about to be drawn show.
pub fn set_media_view(view: MediaView) {
    VIEW.with(|v| *v.borrow_mut() = view);
}

fn with_view<R>(f: impl FnOnce(&MediaView) -> R) -> R {
    VIEW.with(|v| f(&v.borrow()))
}

fn known(ext: &str) -> Option<MediaKind> {
    match ext.to_ascii_lowercase().as_str() {
        "flac" | "m4a" | "mp3" | "ogg" | "opus" | "wav" => Some(MediaKind::Audio),
        "avi" | "mkv" | "mov" | "mp4" | "webm" => Some(MediaKind::Video),
        _ => None,
    }
}

fn is_drive(path: &str) -> bool {
    let b = path.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'/' | b'\\')
}

fn has_scheme(path: &str) -> bool {
    !is_drive(path)
        && path.split_once(':').is_some_and(|(s, _)| {
            s.starts_with(|c: char| c.is_ascii_alphabetic())
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"+.-".contains(&b))
        })
}

/// What `path` plays as, by its extension (`media.ts` `mediaKind`). A file name may hold a literal
/// `#` or `?`; an address loses its query first.
pub fn media_kind(path: &str) -> Option<MediaKind> {
    let of = |value: &str| {
        let base = value.rsplit(['/', '\\']).next()?;
        let (stem, ext) = base.rsplit_once('.')?;
        (!stem.is_empty()).then(|| known(ext)).flatten()
    };
    let cut = path.split(['?', '#']).next().unwrap_or(path);
    if has_scheme(path) {
        return of(cut);
    }
    of(path).or_else(|| of(cut))
}

/// A file on a third machine (`\\server\share`, `file://host/`). Windows would sign in to it by
/// itself, so it is never played (`isBlockedRemoteFileMediaPath`).
fn is_elsewhere(path: &str) -> bool {
    let unc = |p: &str| p.starts_with(['/', '\\']) && p[1..].starts_with(['/', '\\']);
    let file = path
        .get(..5)
        .is_some_and(|s| s.eq_ignore_ascii_case("file:"));
    let Some(rest) = file.then(|| &path[5..]) else {
        return unc(path);
    };
    // `file:/path`, `file:///path` and `file://localhost/path` are this machine's own.
    let Some(rest) = rest.strip_prefix("//") else {
        return unc(rest) || rest.starts_with('\\');
    };
    let (host, path) = rest.split_at(rest.find(['/', '\\']).unwrap_or(rest.len()));
    !(host.is_empty() || host.eq_ignore_ascii_case("localhost")) || unc(path)
}

/// Whether `source` is a video or sound this app may fetch and play.
pub fn is_playable(source: &str) -> bool {
    playable(source).is_some()
}

fn playable(source: &str) -> Option<MediaKind> {
    let source = source.trim();
    let scheme_ok = !has_scheme(source)
        || is_http_url(source)
        || source
            .get(..5)
            .is_some_and(|s| s.eq_ignore_ascii_case("file:"));
    if is_elsewhere(source) || !scheme_ok || source.chars().any(char::is_control) {
        return None;
    }
    media_kind(source)
}

/// The player of an attachment, if it has one here.
pub(crate) fn attachment_item(att: &MessageAttachment) -> Option<MediaItem> {
    let badge = att.badge.as_deref().map(str::trim);
    if att.is_image || !matches!(badge, Some("audio" | "video")) || !with_view(|v| v.available) {
        return None;
    }
    Some(MediaItem {
        key: att.id.clone(),
        source: att.id.clone(),
        name: file_name(&att.label),
        kind: attachment_kind(&att.label, badge == Some("audio"))?,
    })
}

/// A label without an extension is a title; the message then says what the file is.
fn attachment_kind(label: &str, audio: bool) -> Option<MediaKind> {
    let titled = !label.contains(['.', '/', '\\', ':']);
    let kind = if audio {
        MediaKind::Audio
    } else {
        MediaKind::Video
    };
    playable(label).or_else(|| titled.then_some(kind))
}

fn file_name(path: &str) -> String {
    let path = if has_scheme(path) {
        path.split(['?', '#']).next().unwrap_or(path)
    } else {
        path
    };
    let name = path
        .trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .next();
    name.unwrap_or(path).to_owned()
}

/// The files a paragraph shows as `![](clip.mp4)`, or links to by their path.
fn paragraph_items(inlines: &[Inline], message_id: &str) -> Vec<MediaItem> {
    let mut out: Vec<MediaItem> = Vec::new();
    for inline in inlines {
        let url = match inline {
            Inline::Image { url, .. } => url,
            // A link to a page stays a link.
            Inline::Link { url, .. } if !is_http_url(url) && is_path(url) => url,
            _ => continue,
        };
        let Some(kind) = playable(url) else { continue };
        let key = format!("{message_id}|{url}");
        if out.len() < MAX_PER_PARAGRAPH && out.iter().all(|m| m.key != key) {
            out.push(MediaItem {
                key,
                source: url.clone(),
                name: file_name(url),
                kind,
            });
        }
    }
    out
}

fn is_path(url: &str) -> bool {
    let file = url
        .get(..5)
        .is_some_and(|s| s.eq_ignore_ascii_case("file:"));
    file || is_drive(url) || url.starts_with('/') || url.starts_with("~/")
}

fn is_only_media(inlines: &[Inline]) -> bool {
    inlines.iter().all(|n| match n {
        Inline::Text(t) => t.trim().is_empty(),
        Inline::Image { url, .. } | Inline::Link { url, .. } => playable(url).is_some(),
        _ => false,
    })
}

/// Draws a paragraph through `prose`, with a player for each file it names. A paragraph that holds
/// nothing else is only its players.
pub(crate) fn render_paragraph(
    inlines: &[Inline],
    message_id: &str,
    id_prefix: &str,
    theme: &Theme,
    handler: &ActionHandler,
    prose: impl FnOnce() -> Div,
) -> Div {
    let named = |n: &Inline| matches!(n, Inline::Image { .. } | Inline::Link { .. });
    if !inlines.iter().any(named) || !with_view(|v| v.available) {
        return prose();
    }
    let items = paragraph_items(inlines, message_id);
    if items.is_empty() {
        return prose();
    }
    let mut col = div().flex().flex_col().w_full().min_w_0();
    if is_only_media(inlines) {
        let _ = crate::selection::take_binding();
    } else {
        col = col.child(prose());
    }
    for (idx, item) in items.iter().enumerate() {
        let id = format!("{id_prefix}-media{idx}");
        let player = render_player(item, &id, theme, handler);
        col = col.child(player.my(px(PAD_PX)));
    }
    col
}

/// Adds what decides the height of any player to a chat's fingerprint.
pub(crate) fn hash_view(h: &mut impl Hasher) {
    with_view(|v| {
        let active = v.active.as_ref();
        let active = active.map(|a| (&a.key, a.ratio.map(f32::to_bits)));
        (v.available, active, &v.failed).hash(h);
    });
}

/// Adds what decides a player's height to the row's fingerprint.
pub(crate) fn hash_row(m: &TranscriptMessage, h: &mut impl Hasher) {
    with_view(|v| {
        v.available.hash(h);
        let mine = |key: &str| {
            m.attachments.iter().any(|a| a.id == key)
                || key
                    .strip_prefix(m.id.as_str())
                    .is_some_and(|k| k.starts_with('|'))
        };
        if let Some(active) = v.active.as_ref().filter(|a| mine(&a.key)) {
            (&active.key, active.ratio.map(f32::to_bits)).hash(h);
        }
        for key in v.failed.iter().filter(|k| mine(k)) {
            key.hash(h);
        }
    });
}

/// The controls of a player that has not started, drawn as the system will show them: all of them
/// start it.
fn resting_controls(ink: Hsla) -> Div {
    let glyph = |glyph| icon(glyph, 16.0, ink);
    div()
        .flex()
        .items_center()
        .gap(px(16.0))
        .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
        .text_color(ink)
        .child(glyph(Icon::Play))
        .child("0:00")
}

fn resting_track(ink: Hsla) -> Div {
    div().h(px(4.0)).rounded_full().bg(ink.opacity(0.6))
}

/// The box the picture or the sound controls sit in.
fn stage(item: &MediaItem, id: &str, theme: &Theme, handler: &ActionHandler) -> AnyElement {
    let active = with_view(|v| v.active.clone().filter(|a| a.key == item.key));
    let video = item.kind == MediaKind::Video;
    let black = theme.token_color("portal-raw-black", colors::PORTAL_RAW_BLACK);
    let mut el = div().w_full().overflow_hidden().relative();
    el = if video {
        // Lighter at the top until there is a picture, which is how the system draws the controls.
        let grey = gpui::Hsla { l: 0.2, ..black };
        let fade = linear_gradient(
            180.0,
            linear_color_stop(grey, 0.3),
            linear_color_stop(black, 1.0),
        );
        el.rounded(px(radius::RADIUS_LG)).when_else(
            active.is_none(),
            |el| el.bg(fade),
            |el| el.bg(black),
        )
    } else {
        el.h(px(AUDIO_H_PX))
    };
    if let Some(active) = active {
        let el = match active.ratio.filter(|r| video && r.is_finite() && *r > 0.0) {
            Some(ratio) => el.aspect_ratio(ratio).max_h(px(VIDEO_MAX_H_PX)),
            None if video => el.h(px(VIDEO_IDLE_H_PX)),
            None => el,
        };
        return el
            .debug_selector(|| "transcript-media-live".to_owned())
            .children((active.surface)())
            .into_any_element();
    }
    let click = on_click_action(handler, TranscriptAction::PlayMedia(Box::new(item.clone())));
    let hover = theme.control_hover();
    let el = el
        .id(ElementId::Name(SharedString::from(format!("{id}-play"))))
        .debug_selector(|| "transcript-media-play".to_owned())
        .flex()
        .items_center()
        .map(|el| match with_view(|v| v.quiet) {
            true => el.opacity(0.5),
            false => el.cursor_pointer().on_click(click),
        });
    if video {
        let white = theme.token_color("portal-raw-white", colors::PORTAL_RAW_WHITE);
        return el
            .h(px(VIDEO_IDLE_H_PX))
            .flex_col()
            .items_stretch()
            .justify_end()
            .gap(px(16.0))
            .px(px(16.0))
            .pb(px(20.0))
            .child(resting_controls(white).child(div().flex_1()).child(icon(
                Icon::Volume2,
                16.0,
                white,
            )))
            .child(resting_track(white))
            .into_any_element();
    }
    let ink = theme.text_primary();
    el.gap(px(16.0))
        .px(px(16.0))
        .rounded_full()
        .bg(theme.badge_neutral_fill())
        .hover(move |s| s.bg(hover))
        .child(resting_controls(ink))
        .child(resting_track(ink).flex_1())
        .child(icon(Icon::Volume2, 16.0, ink))
        .into_any_element()
}

/// The player of an attachment in a row of attachments `gap` apart. Players stand further apart
/// than chips do.
pub(crate) fn attachment_player(
    att: &MessageAttachment,
    (id_prefix, idx): (&str, usize),
    gap: f32,
    theme: &Theme,
    handler: &ActionHandler,
) -> Option<Stateful<Div>> {
    let item = attachment_item(att)?;
    let id = SharedString::from(format!("{id_prefix}-att{idx}"));
    let player = render_player(&item, &id, theme, handler).id(id);
    Some(player.when(idx > 0, |el| el.mt(px(PAD_PX - gap))))
}

/// The card with the file's name, its player and its Download button.
pub(crate) fn render_player(
    item: &MediaItem,
    id: &str,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let failed = with_view(|v| v.failed.contains(&item.key));
    let save = TranscriptAction::SaveMedia(Box::new(item.clone()));
    let button_id = |part: &str| ElementId::Name(SharedString::from(format!("{id}-{part}")));
    let tip = *theme;
    let download = icon_button(button_id("save"), Icon::Updates, 12.0, 20.0, theme)
        .debug_selector(|| "transcript-media-save".to_owned())
        .timed_tooltip(TipKind::Default, move |_, cx| {
            tooltip_view(strings::FILE_MENU_DOWNLOAD, tip, cx)
        })
        .on_click(on_click_action(handler, save));
    let header = div()
        .flex()
        .items_center()
        .gap(px(8.0))
        .h(px(20.0))
        .mb(px(4.0))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
                .line_height(px(16.0))
                .font_weight(Theme::weight_medium())
                .text_color(theme.text_secondary())
                .child(SharedString::from(item.name.clone())),
        )
        .child(download);
    let max_w = match item.kind {
        MediaKind::Audio => AUDIO_MAX_W_PX,
        MediaKind::Video => VIDEO_MAX_W_PX,
    };
    let ink = theme.text_primary();
    div()
        .w_full()
        .max_w(px(max_w))
        .min_w_0()
        .p(px(PAD_PX))
        .rounded(px(radius::RADIUS_XL))
        .border_1()
        .border_color(theme.border_hairline())
        .bg(theme.card_inline())
        .debug_selector(|| "transcript-media".to_owned())
        .on_mouse_down(gpui::MouseButton::Left, crate::model::stop_selection_press)
        .child(header)
        .child(match item.kind {
            // The gap above swallows the header's own.
            MediaKind::Video => div()
                .pt(px(VIDEO_GAP_PX - 4.0))
                .pb(px(VIDEO_GAP_PX))
                .child(stage(item, id, theme, handler))
                .into_any_element(),
            MediaKind::Audio => stage(item, id, theme, handler),
        })
        .when(failed, |el| {
            el.child(
                div()
                    .id(button_id("open"))
                    .debug_selector(|| "transcript-media-open".to_owned())
                    .mt(px(8.0))
                    .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
                    .font_weight(Theme::weight_medium())
                    .text_color(theme.text_secondary())
                    .underline()
                    .cursor_pointer()
                    .hover(move |s| s.text_color(ink))
                    .on_click(on_click_action(
                        handler,
                        TranscriptAction::OpenMedia(Box::new(item.clone())),
                    ))
                    .child(match item.kind {
                        MediaKind::Audio => copy::OPEN_AUDIO_FILE,
                        MediaKind::Video => copy::OPEN_VIDEO_FILE,
                    }),
            )
        })
}

#[cfg(test)]
#[path = "media_player_tests.rs"]
mod tests;
