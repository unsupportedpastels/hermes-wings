//! A host supplies the preview controls only while building its chat transcript.
use crate::{markdown::Inline, model::MessageAttachment};
use gpui::{AnyElement, Div, ParentElement, Styled, div};
use std::{cell::RefCell, rc::Rc};
use wings_ui::Theme;

/// Attachments carry a row key, never a display label. A Markdown target is already a path.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Source {
    Attachment(String),
    Link(String),
}

type Draw = Rc<dyn Fn(String, Source, Theme) -> AnyElement>;
thread_local! { static DRAW: RefCell<Option<Draw>> = const { RefCell::new(None) }; }

pub fn with_cards<T>(
    draw: impl Fn(String, Source, Theme) -> AnyElement + 'static,
    build: impl FnOnce() -> T,
) -> T {
    struct Restore(Option<Draw>);
    impl Drop for Restore {
        fn drop(&mut self) {
            DRAW.set(self.0.take());
        }
    }
    let _restore = Restore(DRAW.replace(Some(Rc::new(draw))));
    build()
}

pub(crate) fn attachment(
    prefix: &str,
    idx: usize,
    att: &MessageAttachment,
    theme: &Theme,
) -> Option<AnyElement> {
    if att.is_image || matches!(att.badge.as_deref(), Some("audio" | "video")) {
        return None;
    }
    DRAW.with_borrow(|d| {
        Some(d.as_ref()?(
            format!("{prefix}-file{idx}"),
            Source::Attachment(att.id.clone()),
            *theme,
        ))
    })
}

pub fn file_link(url: &str) -> bool {
    let b = url.as_bytes();
    url.starts_with(['/', '\\'])
        || url.starts_with("~/")
        || url
            .get(..5)
            .is_some_and(|h| h.eq_ignore_ascii_case("file:"))
        || (b.len() >= 3
            && b[0].is_ascii_alphabetic()
            && b[1] == b':'
            && matches!(b[2], b'/' | b'\\'))
        || ["#preview:", "#preview/", "#media:"]
            .iter()
            .any(|s| url.starts_with(s))
}

/// Replace filesystem links in prose, leaving ordinary links, code and the file viewer alone.
pub(crate) fn paragraph(
    xs: &[Inline],
    prefix: &str,
    theme: &Theme,
    prose: impl Fn(&[Inline], &str) -> Div,
) -> Div {
    if crate::file_markdown::is_active()
        || !xs
            .iter()
            .any(|x| matches!(x,Inline::Link{url,..} if file_link(url)))
    {
        return prose(xs, prefix);
    }
    let Some(draw) = DRAW.with_borrow(Clone::clone) else {
        return prose(xs, prefix);
    };
    let mut start = 0;
    let mut col = div().flex().flex_col().w_full().min_w_0();
    for (i, x) in xs.iter().enumerate() {
        let Inline::Link { url, .. } = x else {
            continue;
        };
        if !file_link(url) || crate::media_player::media_kind(url).is_some() {
            continue;
        }
        let id = format!("{prefix}-part{i}");
        if i > start {
            col = col.child(prose(&xs[start..i], &id));
        }
        col = col.child(draw(id, Source::Link(url.clone()), *theme));
        start = i + 1;
    }
    if start == 0 {
        return prose(xs, prefix);
    }
    if start < xs.len() {
        col = col.child(prose(&xs[start..], prefix));
    }
    let _ = crate::selection::take_binding();
    col
}
