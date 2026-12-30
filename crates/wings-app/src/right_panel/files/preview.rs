//! Read-only preview of one file, shown in place of the tree.

use std::sync::Arc;
use wings_ui::scale::px;

use gpui::{
    AnyElement, Div, FocusHandle, Image, ImageFormat, InteractiveElement, IntoElement, ObjectFit,
    ParentElement, Styled, StyledImage, div, img, prelude::FluentBuilder,
};
use wings_i18n::generated::strings as s;
use wings_i18n::text;
use wings_icons::generated::Icon;
use wings_tokens::generated::font_size as fs;
use wings_ui::Theme;
use wings_ui::icon::icon;

use super::super::view::{action_button, render_notice};
use super::super::{Cx, Ws, is_local, run_job, state};
use super::api::{self, Entry, Loaded, Preview};
use super::doc::Doc;
use super::edit::{self, Edit, Leave};
use super::lines::Pick;
use super::markdown::{self, Mode};
use super::notice::{self, Action as NoticeAction, Tone};
use super::{attach, download, edit_view, lines, reveal};

/// What the preview currently holds.
pub(super) enum Content {
    Loading,
    Text {
        doc: Doc,
        truncated: bool,
    },
    Image(Arc<Image>),
    /// Not shown, and why. `anyway` when the user may ask for it all the same.
    Held {
        title: &'static str,
        body: Option<String>,
        anyway: bool,
        warning: bool,
    },
    Failed(String),
}

/// The previewed file.
pub(in super::super) struct Shown {
    pub(super) entry: Entry,
    pub(super) delivery: Option<super::card::Delivery>,
    pub(super) content: Content,
    /// Attached to the message being written, so the workspace does not have it.
    pub(super) draft: bool,
    /// The user asked for it although it is large or does not look like text.
    pub(super) anyway: bool,
    pub(super) anyway_focus: FocusHandle,
    pub(super) scroll: lines::Scroll,
    /// Lines picked for the message being written.
    pub(super) pick: Option<Pick>,
    /// Searching its text.
    pub(super) find: Option<super::find::Finding>,
    pub(super) edit: Option<Edit>,
    /// Per-open-file view choice (`None` = auto: `PREVIEW` for Markdown, `SOURCE` otherwise).
    pub(super) mode: Option<Mode>,
    pub(super) markdown: Option<markdown::Cached>,
    pub(super) pending_fragment: Option<String>,
    /// Tells whether the file changed since it was read; `None` when the gateway cannot say.
    pub(super) stamp: Option<String>,
    checking: bool,
}

fn image_format(mime: &str) -> Option<ImageFormat> {
    Some(match mime {
        "image/png" => ImageFormat::Png,
        "image/jpeg" | "image/jpg" => ImageFormat::Jpeg,
        "image/gif" => ImageFormat::Gif,
        "image/webp" => ImageFormat::Webp,
        "image/bmp" => ImageFormat::Bmp,
        _ => return None,
    })
}

/// A size in the units and rounding Desktop uses.
fn size_text(size: Option<u64>) -> String {
    let Some(size) = size.filter(|s| *s > 0) else {
        return s::PREVIEW_UNKNOWN_SIZE.to_owned();
    };
    let (mut value, mut unit) = (size as f64, 0);
    while value >= 1024.0 && unit < 3 {
        value /= 1024.0;
        unit += 1;
    }
    let digits = usize::from(value < 10.0 && unit > 0);
    format!("{value:.digits$} {}", ["B", "KB", "MB", "GB"][unit])
}

fn content(entry: &Entry, loaded: Result<Preview, String>) -> Content {
    let label = entry.label();
    let held = |title, key: &str, size: &str, anyway, warning| Content::Held {
        title,
        body: Some(text(key, &[("label", &label), ("size", size)])),
        anyway,
        warning,
    };
    match loaded {
        Ok(Preview::Text { doc, truncated }) => Content::Text { doc, truncated },
        Ok(Preview::Image { mime, bytes }) => match image_format(&mime) {
            Some(format) => Content::Image(Arc::new(Image::from_bytes(format, bytes))),
            None => Content::Held {
                title: s::PREVIEW_NO_INLINE_TITLE,
                body: None,
                anyway: false,
                warning: false,
            },
        },
        Ok(Preview::Binary) => held(
            s::PREVIEW_BINARY_TITLE,
            "preview.binaryBody",
            "",
            true,
            true,
        ),
        Ok(Preview::Large { size, readable }) => {
            let size = size_text(size);
            held(
                s::PREVIEW_LARGE_TITLE,
                "preview.largeBody",
                &size,
                readable,
                true,
            )
        }
        Ok(Preview::Missing) => held(
            s::PREVIEW_MISSING_TITLE,
            "preview.missingBody",
            "",
            false,
            true,
        ),
        Err(e) => Content::Failed(e),
    }
}

pub(super) fn show(ws: &mut Ws, entry: Entry, cx: &mut Cx<'_>) {
    let anyway_focus = cx.focus_handle().tab_index(0).tab_stop(true);
    state(ws).files.preview = Some(Shown {
        entry,
        delivery: None,
        content: Content::Loading,
        draft: false,
        anyway: false,
        anyway_focus,
        scroll: lines::Scroll::default(),
        pick: None,
        find: None,
        edit: None,
        mode: None,
        markdown: None,
        pending_fragment: None,
        stamp: None,
        checking: false,
    });
    fetch(ws, cx);
    cx.notify();
}

fn show_static(ws: &mut Ws, entry: Entry, content: Content, draft: bool, cx: &mut Cx<'_>) {
    let anyway_focus = cx.focus_handle().tab_index(0).tab_stop(true);
    state(ws).files.selected = Some(entry.path.clone());
    state(ws).files.preview = Some(Shown {
        entry,
        delivery: None,
        content,
        draft,
        anyway: false,
        anyway_focus,
        scroll: lines::Scroll::default(),
        pick: None,
        find: None,
        edit: None,
        mode: None,
        markdown: None,
        pending_fragment: None,
        stamp: None,
        checking: false,
    });
    cx.notify();
}

/// Shows a file of the message being written.
pub(super) fn show_draft(ws: &mut Ws, name: String, data: &[u8], cx: &mut Cx<'_>) {
    let entry = Entry {
        path: name.clone(),
        name,
        is_dir: false,
    };
    let loaded = content(&entry, Ok(api::preview_bytes(&entry.name, data)));
    show_static(ws, entry, loaded, true, cx);
}

/// Shows a held-notice preview (e.g. missing path or remote-machine item) without fetching.
pub(super) fn show_held(
    ws: &mut Ws,
    entry: Entry,
    title: &'static str,
    body: Option<String>,
    cx: &mut Cx<'_>,
) {
    let held = Content::Held {
        title,
        body,
        anyway: false,
        warning: true,
    };
    show_static(ws, entry, held, false, cx);
}

/// Shows an already-decoded raster image preview (e.g. inline `data:image/` or cached offline image).
pub(super) fn show_image_bytes(
    ws: &mut Ws,
    entry: Entry,
    mime: &str,
    bytes: Vec<u8>,
    cx: &mut Cx<'_>,
) {
    let loaded = content(
        &entry,
        Ok(Preview::Image {
            mime: mime.to_owned(),
            bytes,
        }),
    );
    show_static(ws, entry, loaded, false, cx);
}

#[cfg(test)]
pub(super) fn show_text_for_test(ws: &mut Ws, path: &str, text: &str, cx: &mut Cx<'_>) {
    let name = std::path::Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(path)
        .to_owned();
    let entry = Entry {
        name,
        path: path.to_owned(),
        is_dir: false,
    };
    let doc = super::doc::Doc::saved(text, path, false);
    show_static(
        ws,
        entry,
        Content::Text {
            doc,
            truncated: false,
        },
        false,
        cx,
    );
}

impl Shown {
    /// Whether closing it would lose edits, or a save is still under way.
    pub(super) fn holds_edits(&self) -> bool {
        self.edit.as_ref().is_some_and(|e| e.dirty || e.saving)
    }
    pub(super) fn can_render_markdown(&self) -> bool {
        markdown::can_render(self)
    }
    pub(super) fn active_mode(&self) -> Mode {
        if !self.can_render_markdown() {
            Mode::Source
        } else {
            self.mode.unwrap_or(Mode::Rendered)
        }
    }
    pub(super) fn shows_rendered(&self) -> bool {
        matches!(self.active_mode(), Mode::Rendered)
    }
    pub(super) fn shows_source(&self) -> bool {
        matches!(self.content, Content::Text { .. })
            && self.edit.is_none()
            && !self.shows_rendered()
    }
    /// Takes a newly read version of the file.
    fn take(&mut self, read: Loaded) {
        let next = content(&self.entry, read.preview);
        if let (Some(find), Content::Text { doc: old, .. }, Content::Text { doc, .. }) =
            (&mut self.find, &self.content, &next)
        {
            self.scroll.reread(old, doc);
            // recompute_lines restores the active hit by line and byte range.
            let found = std::rc::Rc::make_mut(&mut find.found);
            if let Some(hit) = found.matches.get_mut(found.active_index)
                && let Some(line) = old.moved_line(hit.message_index, doc)
            {
                hit.message_index = line;
            }
        }
        (self.stamp, self.content) = (read.stamp, next);
        let count = match &self.content {
            Content::Text { doc, .. } => doc.count(),
            _ => 0,
        };
        self.pick = self
            .pick
            .filter(|p| !self.shows_rendered() && p.whole_lines() && p.last() < count);
        super::find::refresh(self);
    }
}

/// Reads the shown file again if it changed.
pub(super) fn check(ws: &mut Ws, cx: &mut Cx<'_>) {
    let Some(shown) = state(ws).files.preview.as_mut() else {
        return;
    };
    if shown.draft || shown.checking || matches!(shown.content, Content::Loading) {
        return;
    }
    let (path, known, anyway) = (shown.entry.path.clone(), shown.stamp.clone(), shown.anyway);
    let wanted = path.clone();
    let sent = run_job(
        ws,
        cx,
        move |t| {
            let stamp = api::stamp(t, &wanted);
            let same = stamp.is_some() && stamp == known;
            (!same).then(|| api::preview(t, &wanted, anyway))
        },
        move |ws, read, cx| {
            let shown = state(ws).files.preview.as_mut();
            let Some(shown) = shown.filter(|p| p.entry.path == path) else {
                return;
            };
            shown.checking = false;
            if let Some(read) = read.and_then(|read| edit::notice(shown, read, cx)) {
                shown.take(read);
                markdown::sync(ws, None, cx);
            }
        },
    );
    if let Some(shown) = state(ws).files.preview.as_mut() {
        shown.checking = sent;
    }
}

fn fetch(ws: &mut Ws, cx: &mut Cx<'_>) {
    let Some(shown) = state(ws).files.preview.as_ref().filter(|p| !p.draft) else {
        return;
    };
    let request = shown.anyway_focus.clone();
    let (path, anyway) = (shown.entry.path.clone(), shown.anyway);
    let wanted = path.clone();
    let sent = run_job(
        ws,
        cx,
        move |t| api::preview(t, &wanted, anyway),
        move |ws, read, cx| {
            super::card::retire(ws, cx);
            if let Some(shown) = state(ws).files.preview.as_mut()
                && shown.anyway_focus == request
                && shown.entry.path == path
                && shown.anyway == anyway
            {
                shown.take(read);
                markdown::sync(ws, None, cx);
            }
        },
    );
    if !sent && let Some(shown) = state(ws).files.preview.as_mut() {
        shown.content = Content::Failed(super::super::view::OFFLINE.to_owned());
    }
}

/// Shows a file that is large or does not look like text.
pub(super) fn show_anyway(ws: &mut Ws, _: &mut gpui::Window, cx: &mut Cx<'_>) {
    if let Some(shown) = state(ws).files.preview.as_mut().filter(|p| !p.draft) {
        (shown.anyway, shown.content, shown.mode, shown.markdown) =
            (true, Content::Loading, None, None);
        fetch(ws, cx);
        cx.notify();
    }
}

pub(super) fn close(ws: &mut Ws, cx: &mut Cx<'_>) {
    state(ws).files.preview = None;
    cx.notify();
}

pub(super) fn render(ws: &Ws, shown: &Shown, theme: &Theme, cx: &Cx<'_>) -> Div {
    let act = |id, glyph, label, run: fn(&mut Ws, &Entry, &mut gpui::Window, &mut Cx<'_>)| {
        let entry = shown.entry.clone();
        action_button(id, glyph, label, false, theme, cx, move |ws, window, cx| {
            run(ws, &entry, window, cx);
        })
    };
    let attach_button = act(
        "file-preview-attach",
        Icon::Paperclip,
        s::RIGHT_SIDEBAR_ADD_TO_CHAT,
        attach,
    );
    let place = if is_local(ws) {
        act(
            "file-preview-reveal",
            Icon::ExternalLink,
            super::menu::reveal_label(),
            |ws, e, _, cx| reveal(ws, e, cx),
        )
    } else {
        act(
            "file-preview-download",
            Icon::Updates,
            s::FILE_MENU_DOWNLOAD,
            download,
        )
    };
    let back = action_button(
        "file-preview-back",
        Icon::ArrowLeft,
        s::COMMON_CLOSE,
        false,
        theme,
        cx,
        |ws, _, cx| edit::leave(ws, Leave::Preview, cx),
    );
    let bar = div()
        .flex_none()
        .w_full()
        .flex()
        .items_center()
        .gap(px(6.0))
        .px(px(10.0))
        .py(px(8.0))
        .border_b_1()
        .border_color(theme.border_hairline())
        .child(back)
        .child(icon(Icon::FileText, 14.0, theme.text_tertiary()))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(px(fs::PORTAL_TYPE_UI_SIZE))
                .child(shown.entry.label()),
        )
        .when(!shown.draft, |bar| bar.child(attach_button).child(place));
    div()
        .debug_selector(|| "file-preview".to_owned())
        .size_full()
        .min_h_0()
        .flex()
        .flex_col()
        .child(bar)
        .when(!shown.draft, |el| {
            el.children(edit_view::render_actions(ws, shown, theme, cx))
        })
        .child(render_content(ws, shown, theme, cx))
}

fn render_content(ws: &Ws, shown: &Shown, theme: &Theme, cx: &Cx<'_>) -> AnyElement {
    if let Some(edit) = &shown.edit {
        return edit_view::render_editor(edit, theme, cx);
    }
    match &shown.content {
        Content::Loading => render_notice(s::PREVIEW_LOADING, None, None, theme).into_any_element(),
        Content::Held {
            title,
            body,
            anyway,
            warning,
        } => {
            let tone = if *warning {
                Tone::Warning
            } else {
                Tone::Neutral
            };
            let action = (*anyway && !shown.draft).then_some(NoticeAction {
                id: "file-preview-anyway",
                label: s::PREVIEW_PREVIEW_ANYWAY,
                focus: Some(&shown.anyway_focus),
                run: show_anyway,
            });
            let action = action.or_else(|| {
                (shown.delivery.is_some() && *warning).then_some(NoticeAction {
                    id: "file-preview-retry",
                    label: s::RIGHT_SIDEBAR_TRY_AGAIN,
                    focus: None,
                    run: fetch_again,
                })
            });
            let body = body.clone().map(Into::into);
            notice::render(title, body, tone, action, theme, cx).into_any_element()
        }
        Content::Failed(e) => {
            let retry = NoticeAction {
                id: "file-preview-retry",
                label: s::RIGHT_SIDEBAR_TRY_AGAIN,
                focus: None,
                run: fetch_again,
            };
            let body = api::display_text(e, 300).into();
            notice::render(
                s::PREVIEW_UNAVAILABLE,
                Some(body),
                Tone::Neutral,
                Some(retry),
                theme,
                cx,
            )
            .into_any_element()
        }
        Content::Image(image) => div()
            .debug_selector(|| "file-preview-image".to_owned())
            .flex_1()
            .min_h_0()
            .w_full()
            .p(px(16.0))
            .child(
                img(Arc::clone(image))
                    .size_full()
                    .object_fit(ObjectFit::ScaleDown),
            )
            .into_any_element(),
        Content::Text { doc, truncated } => {
            let body = if shown.shows_rendered() {
                markdown::render(shown, theme, cx)
            } else {
                lines::render(ws, shown, doc.clone(), theme, cx)
            };
            let note = truncated.then(|| {
                div()
                    .flex_none()
                    .px(px(12.0))
                    .py(px(6.0))
                    .border_b_1()
                    .border_color(theme.border_hairline())
                    .text_size(px(fs::PORTAL_TYPE_META_SIZE))
                    .text_color(theme.text_tertiary())
                    .child(s::PREVIEW_TRUNCATED)
            });
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .flex()
                .flex_col()
                .children(note)
                .children(super::find::render(shown, theme, cx))
                .child(body)
                .into_any_element()
        }
    }
}

fn fetch_again(ws: &mut Ws, _: &mut gpui::Window, cx: &mut Cx<'_>) {
    if let Some(shown) = state(ws).files.preview.as_mut().filter(|p| !p.draft) {
        shown.content = Content::Loading;
    }
    fetch(ws, cx);
    cx.notify();
}

#[cfg(test)]
mod tests {
    use super::size_text;

    #[test]
    fn sizes_read_as_on_desktop() {
        for (size, want) in [
            (Some(900), "900 B"),
            (Some(1536), "1.5 KB"),
            (Some(10 * 1024 * 1024), "10 MB"),
            (Some(9_000_000_000), "8.4 GB"),
            (Some(0), "unknown size"),
            (None, "unknown size"),
        ] {
            assert_eq!(size_text(size), want);
        }
    }
}
#[cfg(test)]
#[path = "wrap_tests.rs"]
mod wrap_tests;
