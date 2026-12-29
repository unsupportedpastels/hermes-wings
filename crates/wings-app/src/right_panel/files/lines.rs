//! The lines of a previewed text file, and picking some of them for the message being written.

use gpui::{
    InteractiveElement, IntoElement, ParentElement, ScrollStrategy, StatefulInteractiveElement,
    Styled, StyledText, UniformListScrollHandle, Window, combine_highlights, div,
    prelude::FluentBuilder, uniform_list,
};
use wings_composer::attach_menu::line_reference;
use wings_composer::code_editor::{INSET_PX, LINE_PX, TEXT_PX, gutter_px};
use wings_i18n::generated::strings as s;
use wings_tokens::generated::colors;
use wings_transcript::file_colors::CodeColors;
use wings_ui::Theme;
use wings_ui::scale::px;
use wings_ui::theme::FONT_MONO;
use wings_ui::tooltip::{TipKind, TooltipTimingExt as _};

use super::super::{Cx, Ws, state, warn};
use super::doc::Doc;
use super::drag::DraggedLines;
use super::preview::{Content, Shown};
use super::{api, drag, find};
use crate::workspace_actions::browser_pane::view as browser_view;

#[path = "wrapped.rs"]
mod wrapped;

#[derive(Default)]
pub(super) struct Scroll {
    code: UniformListScrollHandle,
    prose: wrapped::Viewport,
}

impl Scroll {
    /// Keep the first visible line and the fraction scrolled past its top.
    pub(super) fn reread(&self, old: &Doc, next: &Doc) {
        if old.wraps() && next.wraps() {
            self.prose.reread(old, next);
        } else if !old.wraps() && !next.wraps() {
            let list = self.code.0.borrow();
            let mut offset = list.base_handle.offset();
            let line = (-offset.y / px(LINE_PX)).floor() as usize;
            if let Some(to) = old.moved_line(line, next) {
                offset.y += px(LINE_PX) * (line as f32 - to as f32);
                list.base_handle.set_offset(offset);
            }
        }
    }

    /// `byte` is an offset in the original line, not the expanded text on screen.
    pub(super) fn reveal(&self, doc: &Doc, line: usize, byte: Option<usize>) {
        if doc.wraps() {
            self.prose.reveal(line, byte);
        } else {
            let strategy = if byte.is_some() {
                ScrollStrategy::Center
            } else {
                ScrollStrategy::Nearest
            };
            self.code.scroll_to_item(line, strategy);
        }
    }
}

/// Picked lines, counted from 0. The keyboard moves `head` and keeps `anchor`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Pick {
    anchor: usize,
    head: usize,
    /// Absolute byte bounds only for a drag in the text, never a gutter pick.
    bytes: Option<(usize, usize)>,
}

impl Pick {
    fn lines(anchor: usize, head: usize) -> Self {
        Self {
            anchor,
            head,
            bytes: None,
        }
    }
    pub(super) fn whole_lines(self) -> bool {
        self.bytes.is_none()
    }
    pub(super) fn text(self, doc: &Doc) -> &str {
        match self.bytes {
            Some((start, end)) => &doc.text()[start..end],
            None => doc.raw(self.first()..=self.last()),
        }
    }
    /// Every line of `doc`.
    pub(super) fn all(doc: &Doc) -> Self {
        let head = doc.count() - 1;
        Self::lines(0, head)
    }
    pub(super) fn first(self) -> usize {
        self.anchor.min(self.head)
    }
    pub(super) fn last(self) -> usize {
        self.anchor.max(self.head)
    }
    fn has(self, line: usize) -> bool {
        self.whole_lines() && (self.first()..=self.last()).contains(&line)
    }
}

/// Picks `line`, or adds it and all between with `extend`. Picking the only picked line again
/// lets it go.
pub(super) fn click(ws: &mut Ws, line: usize, extend: bool, cx: &mut Cx<'_>) {
    let Some(shown) = state(ws).files.preview.as_mut() else {
        return;
    };
    let single = Pick::lines(line, line);
    shown.pick = match shown.pick {
        Some(p) if extend && p.whole_lines() => {
            Some(Pick::lines(p.first().min(line), p.last().max(line)))
        }
        Some(p) if p == single => None,
        _ => Some(single),
    };
    cx.notify();
}

/// Moves the pick with the keyboard, starting at the first line on screen.
pub(super) fn step(shown: &mut Shown, key: &str, extend: bool) -> bool {
    let Content::Text { doc, .. } = &shown.content else {
        return false;
    };
    let last = doc.count() - 1;
    let from = shown.pick.map(|p| p.head);
    let head = match (key, from) {
        ("home", _) => 0,
        ("end", _) => last,
        ("up" | "down", None) => top_line(&shown.scroll).min(last),
        ("up", Some(at)) => at.saturating_sub(1),
        ("down", Some(at)) => (at + 1).min(last),
        _ => return false,
    };
    let anchor = shown.pick.filter(|_| extend).map_or(head, |p| p.anchor);
    shown.pick = Some(Pick::lines(anchor, head));
    shown.scroll.reveal(doc, head, None);
    true
}

/// Adds a reference to the picked lines to the message being written.
pub(super) fn attach_pick(ws: &mut Ws, window: &mut Window, cx: &mut Cx<'_>) -> bool {
    let shown = ws.browser_pane.tools.files.preview.as_ref();
    let Some((path, pick)) = shown.and_then(|p| Some((p.entry.path.clone(), p.pick?))) else {
        return false;
    };
    attach_lines(ws, &path, pick, window, cx);
    ws.focus_composer(window, cx);
    true
}

pub(super) fn lines_reference(root: &str, path: &str, pick: Pick) -> Option<String> {
    let inside = api::relative_to(root, path);
    let path = inside.unwrap_or_else(|| path.to_owned());
    line_reference(&path, pick.first() + 1, pick.last() + 1)
}

pub(super) fn attach_lines(
    ws: &mut Ws,
    path: &str,
    pick: Pick,
    window: &mut Window,
    cx: &mut Cx<'_>,
) {
    match lines_reference(&ws.browser_pane.tools.files.root, path, pick) {
        Some(text) => ws.insert_reference(&text, window, cx),
        None => warn(ws, s::DESKTOP_ATTACH_FAILED, None, cx),
    }
}

/// Draws the part of `doc` that is scrolled into view.
pub(super) fn render(
    ws: &Ws,
    shown: &Shown,
    doc: Doc,
    theme: &Theme,
    cx: &Cx<'_>,
) -> gpui::AnyElement {
    let gutter = px(gutter_px(doc.count()));
    let number_ink = theme.text_quaternary();
    let ink = if doc.is_colored() {
        CodeColors::ink(theme)
    } else {
        theme.text_primary()
    };
    let strong = theme.text_primary();
    let amber = colors::PORTAL_RAW_AMBER;
    let picked_back = theme
        .token_color("portal-raw-amber", amber)
        .opacity(if theme.is_dark() { 0.2 } else { 0.3 });
    let picked_ink = theme.token_color("portal-sidebar-amber", colors::PORTAL_SIDEBAR_AMBER);
    let (pick, theme, weak) = (shown.pick, *theme, cx.weak_entity());
    let dragged = DraggedLines {
        path: shown.entry.path.clone(),
        name: shown.entry.label(),
        root: ws.browser_pane.tools.files.root.clone(),
        pick: Pick::lines(0, 0),
    };
    let number = move |i: usize| {
        let picked = pick.is_some_and(|p| p.has(i));
        let weak = weak.clone();
        let number = div()
            .id(("file-line-number", i))
            .debug_selector(move || format!("file-line-number-{i}"))
            .flex_none()
            .w(gutter)
            .h(px(LINE_PX))
            .whitespace_nowrap()
            .pr(px(8.0))
            .text_right()
            .text_color(if picked { picked_ink } else { number_ink })
            .when(picked, |el| el.bg(picked_back))
            .when(!picked, |el| el.hover(move |st| st.text_color(strong)))
            .cursor_pointer()
            .timed_tooltip(TipKind::Default, move |_, cx| {
                browser_view::tooltip(s::PREVIEW_SOURCE_LINE_TITLE, theme, cx)
            })
            .on_click(move |e, _, cx| {
                cx.stop_propagation();
                let extend = e.modifiers().shift;
                let _ = weak.update(cx, |ws, cx| click(ws, i, extend, cx));
            })
            .child((i + 1).to_string());
        let mut dragged = dragged.clone();
        dragged.pick = pick.filter(|_| picked).unwrap_or(Pick::lines(i, i));
        drag::lines_source(number, dragged, &theme)
    };
    if doc.wraps() {
        return wrapped::render(shown, doc, theme, number, cx).into_any_element();
    }
    let (count, widest) = (doc.count(), doc.widest());
    let found = shown.find.as_ref().map(|f| f.found.clone());
    uniform_list("file-preview-lines", count, move |range, _, _| {
        let marks = found
            .as_ref()
            .map(|f| find::marks(f, (range.start, 0)..(range.end, 0), &theme));
        let marks = marks.unwrap_or_default();
        range
            .map(|i| {
                let number = number(i);
                let found = marks
                    .iter()
                    .filter(|m| m.0 == i)
                    .map(|m| (m.1.clone(), m.2));
                let styles = combine_highlights(doc.styles(i, &theme), found);
                let line = StyledText::new(doc.line(i)).with_highlights(styles);
                let text = div().text_color(ink).px(px(INSET_PX)).child(line);
                div()
                    .debug_selector(move || format!("file-line-{i}"))
                    .h(px(LINE_PX))
                    .flex()
                    .whitespace_nowrap()
                    .child(number)
                    .child(text)
            })
            .collect()
    })
    .track_scroll(&shown.scroll.code)
    .with_width_from_item(Some(widest))
    .with_horizontal_sizing_behavior(gpui::ListHorizontalSizingBehavior::Unconstrained)
    .debug_selector(|| "file-preview-text".to_owned())
    .flex_1()
    .min_h_0()
    .w_full()
    .font_family(FONT_MONO)
    .font_weight(Theme::weight_regular())
    .text_size(px(TEXT_PX))
    .line_height(px(LINE_PX))
    .into_any_element()
}

/// Logical start for keyboard navigation and entering Edit.
pub(super) fn top_line(scroll: &Scroll) -> usize {
    if let Some(line) = scroll.prose.top_line() {
        return line;
    }
    let offset = scroll.code.0.borrow().base_handle.offset().y;
    (-offset / px(LINE_PX)).ceil().max(0.0) as usize
}
