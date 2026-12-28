//! Long chat lists build only the rows near what shows, as main's `windowed-rows.tsx` does.
//!
//! The first and last row and the one holding focus, with its neighbors, are always built, so
//! focus is never lost and Tab walks every row.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::ops::Range;
use std::rc::Rc;
use wings_ui::scale::px;

use gpui::{
    AnyElement, App, AvailableSpace, Bounds, Element, ElementId, FocusHandle, GlobalElementId,
    InspectorElementId, InteractiveElement, IntoElement, LayoutId, ParentElement, Pixels, Style,
    Styled, Window, div, point, relative, size,
};
use wings_tokens::generated::{radius, spacing};
use wings_ui::Theme;

use crate::density::row_height;
use crate::model::{BranchClusterModel, ChatRowModel, IdCounter, SidebarActionHandler};
use crate::rows::{
    ChatRowLayout, ClusterScope, SessionColorMap, render_branch_cluster_in_scope,
    render_chat_row_inner, render_pinned_row,
};
use crate::scroll_focus::{mark_layout_shifted, observe_row_ring};
use crate::state::session_colors::{SessionColor, session_color_for_row};
use crate::style::SidebarStyle;
use crate::subagent_popover::scoped_row_id;

/// Lists up to this many rows build every row (`WINDOW_ROWS_AT`).
pub(crate) const WINDOW_ROWS_AT: usize = 60;
/// Rows built above and below what shows (`OVERSCAN_ROWS`).
const OVERSCAN_ROWS: usize = 12;

/// What a list remembers between frames, by row key.
#[derive(Default)]
struct Kept {
    heights: HashMap<Rc<str>, Pixels>,
    focus: HashMap<Rc<str>, FocusHandle>,
}

struct WindowedRows {
    id: ElementId,
    keys: Vec<Rc<str>>,
    /// Height of a row that was never built.
    guess: Pixels,
    gap: Pixels,
    build: Box<dyn Fn(usize) -> AnyElement>,
}

impl WindowedRows {
    fn kept(id: Option<&GlobalElementId>, window: &mut Window) -> Rc<RefCell<Kept>> {
        let Some(id) = id else {
            return Rc::default();
        };
        window.with_element_state(id, |kept: Option<Rc<RefCell<Kept>>>, _| {
            let kept = kept.unwrap_or_default();
            (Rc::clone(&kept), kept)
        })
    }

    fn height(&self, kept: &Kept, at: usize) -> Pixels {
        let known = kept.heights.get(&self.keys[at]).copied();
        known.unwrap_or(self.guess)
    }

    /// Where each row starts, and at the end where the list does.
    fn tops(&self, kept: &Kept) -> Vec<Pixels> {
        let mut top = Pixels::ZERO;
        let mut tops = Vec::with_capacity(self.keys.len() + 1);
        for at in 0..self.keys.len() {
            tops.push(top);
            top += self.height(kept, at) + self.gap;
        }
        tops.push((top - self.gap).max(Pixels::ZERO));
        tops
    }

    /// The row that holds focus, as drawn last.
    fn focused(&self, kept: &Kept, window: &Window, cx: &App) -> Option<usize> {
        window.focused(cx)?;
        let mut held = kept.focus.iter();
        let (key, _) = held.find(|(_, handle)| handle.contains_focused(window, cx))?;
        self.keys.iter().position(|k| k == key)
    }
}

/// Rows of a list with these `tops` that cross `shown`, and a few on either side.
fn near(tops: &[Pixels], shown: &Range<Pixels>) -> Range<usize> {
    let count = tops.len() - 1;
    if shown.end <= shown.start {
        return 0..0;
    }
    let first = tops[1..].partition_point(|end| *end <= shown.start);
    let last = tops[..count].partition_point(|top| *top < shown.end);
    first.saturating_sub(OVERSCAN_ROWS)..(last + OVERSCAN_ROWS).min(count)
}

impl Element for WindowedRows {
    type RequestLayoutState = ();
    type PrepaintState = Vec<AnyElement>;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        id: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let kept = Self::kept(id, window);
        let height = self.tops(&kept.borrow()).last().copied();
        let mut style = Style::default();
        style.size.width = relative(1.0).into();
        style.size.height = height.unwrap_or_default().into();
        style.flex_shrink = 0.0;
        (window.request_layout(style, None, cx), ())
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        (): &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Vec<AnyElement> {
        let kept = Self::kept(id, window);
        let tops = self.tops(&kept.borrow());
        let mask = window.content_mask().bounds;
        let shown = mask.top() - bounds.top()..mask.bottom() - bounds.top();
        let count = self.keys.len();
        let mut wanted: BTreeSet<usize> = near(&tops, &shown).collect();
        wanted.extend([0, count - 1]);
        if let Some(at) = self.focused(&kept.borrow(), window, cx) {
            wanted.extend(at.saturating_sub(1)..(at + 2).min(count));
        }

        let mut kept = kept.borrow_mut();
        let mut focus = HashMap::with_capacity(wanted.len());
        let mut moved = Pixels::ZERO;
        let mut rows = Vec::with_capacity(wanted.len());
        let room = size(
            AvailableSpace::Definite(bounds.size.width),
            AvailableSpace::MinContent,
        );
        for at in wanted {
            let key = &self.keys[at];
            let old = kept.focus.remove(key);
            let handle = old.unwrap_or_else(|| cx.focus_handle());
            let row = div()
                .w_full()
                .flex()
                .flex_col()
                .track_focus(&handle)
                .child((self.build)(at));
            focus.insert(Rc::clone(key), handle);
            let mut row = row.into_any_element();
            let height = row.layout_as_root(room, window, cx).height;
            let top = tops[at] + moved;
            row.prepaint_at(bounds.origin + point(Pixels::ZERO, top), window, cx);
            moved += height - self.height(&kept, at);
            kept.heights.insert(Rc::clone(key), height);
            rows.push(row);
        }
        kept.focus = focus;
        if kept.heights.len() > 2 * count {
            let live: HashSet<&Rc<str>> = self.keys.iter().collect();
            kept.heights.retain(|key, _| live.contains(key));
        }
        if moved != Pixels::ZERO {
            // The list is as long as it was thought to be; the next frame knows better.
            mark_layout_shifted();
            window.on_next_frame(|window, _| window.refresh());
        }
        rows
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        (): &mut (),
        rows: &mut Vec<AnyElement>,
        window: &mut Window,
        cx: &mut App,
    ) {
        for row in rows {
            row.paint(window, cx);
        }
    }
}

/// A row's own key: the same chat can be listed twice.
fn key(id: &str, occurrence: usize) -> Rc<str> {
    format!("{occurrence}:{id}").into()
}

/// How the chats of one list look.
#[derive(Clone, Copy)]
pub(crate) struct Look<'a> {
    pub(crate) scope: &'static str,
    pub(crate) style: SidebarStyle,
    pub(crate) colors: Option<&'a SessionColorMap>,
    pub(crate) theme: &'a Theme,
}

/// Adds `chats` to `list`.
pub(crate) fn chat_rows<'a, P: ParentElement>(
    list: P,
    id: ElementId,
    chats: impl ExactSizeIterator<Item = &'a ChatRowModel>,
    look: Look<'_>,
    handler: &SidebarActionHandler,
) -> P {
    let Look {
        scope,
        style,
        colors,
        theme,
    } = look;
    let windowed = chats.len() > WINDOW_ROWS_AT;
    let mut ids = IdCounter::default();
    let layout = move |row: &ChatRowModel, index, color| ChatRowLayout {
        scope,
        project_scope: None,
        index,
        extra_depth: 0,
        in_branch_list: false,
        is_branch_child: row.is_branch_child,
        style,
        color,
    };
    let rows = chats.map(|row| {
        let color = colors.and_then(|m| session_color_for_row(m, row));
        (row, ids.next(&row.id), color)
    });
    if !windowed {
        return list.children(rows.map(|(row, index, color)| {
            let el = render_chat_row_inner(row, layout(row, index, color), theme, handler);
            observe_row_ring(
                scoped_row_id("focus-row", scope, None, &row.id, index),
                el,
                theme.focus_ring(),
                radius::PORTAL_SIDEBAR_CHAT_RADIUS,
            )
        }));
    }
    let rows: Vec<_> = rows
        .map(|(row, at, color)| (row.clone(), at, color))
        .collect();
    let (theme, handler) = (*theme, Rc::clone(handler));
    list.child(WindowedRows {
        id,
        keys: rows.iter().map(|(row, at, _)| key(&row.id, *at)).collect(),
        guess: px(row_height(false, style.metrics().chat_row_h, &theme)),
        gap: px(spacing::PORTAL_SIDEBAR_ROW_GAP),
        build: Box::new(move |at| {
            let (row, index, color) = &rows[at];
            let el = render_chat_row_inner(row, layout(row, *index, *color), &theme, &handler);
            observe_row_ring(
                scoped_row_id("focus-row", scope, None, &row.id, *index),
                el,
                theme.focus_ring(),
                radius::PORTAL_SIDEBAR_CHAT_RADIUS,
            )
        }),
    })
}

/// Adds `clusters` to `list`. The index of `scope` is set for each.
pub(crate) fn branch_clusters<P: ParentElement>(
    list: P,
    id: ElementId,
    clusters: &[BranchClusterModel],
    scope: ClusterScope<'_>,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> P {
    let mut ids = IdCounter::default();
    let indexes: Vec<usize> = clusters.iter().map(|c| ids.next(&c.parent.id)).collect();
    if clusters.len() <= WINDOW_ROWS_AT {
        let rows = clusters.iter().zip(indexes);
        return list.children(rows.map(|(cluster, index)| {
            let scope = ClusterScope { index, ..scope };
            render_branch_cluster_in_scope(cluster, scope, theme, handler)
        }));
    }
    let keys = clusters.iter().zip(&indexes);
    let keys = keys.map(|(c, at)| key(&c.parent.id, *at)).collect();
    let colors: Option<SessionColorMap> = scope.colors.filter(|m| !m.is_empty()).cloned();
    let project = scope.project.map(|(id, at)| (id.to_owned(), at));
    let selected = scope.selected_id.map(str::to_owned);
    let style = scope.style;
    let (clusters, theme, handler) = (clusters.to_vec(), *theme, Rc::clone(handler));
    list.child(WindowedRows {
        id,
        keys,
        guess: px(row_height(false, style.metrics().chat_row_h, &theme)),
        gap: px(spacing::PORTAL_SIDEBAR_ROW_GAP),
        build: Box::new(move |at| {
            let scope = ClusterScope {
                project: project.as_ref().map(|(id, at)| (id.as_str(), *at)),
                index: indexes[at],
                selected_id: selected.as_deref(),
                style,
                colors: colors.as_ref(),
            };
            render_branch_cluster_in_scope(&clusters[at], scope, &theme, &handler)
                .into_any_element()
        }),
    })
}

/// A pinned root and its grouped pinned branch descendants.
pub(crate) type PinnedGroup<'a> = (&'a ChatRowModel, Vec<(&'a ChatRowModel, usize)>);

struct PinnedEntry<'a> {
    row: &'a ChatRowModel,
    index: usize,
    extra_depth: usize,
    color: Option<SessionColor>,
}

fn render_pinned_entry(
    entry: &PinnedEntry<'_>,
    in_branch_list: bool,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> AnyElement {
    let el = render_pinned_row(
        entry.row,
        entry.index,
        entry.extra_depth,
        in_branch_list,
        entry.color,
        theme,
        handler,
    );
    observe_row_ring(
        scoped_row_id("focus-row", "pinned", None, &entry.row.id, entry.index),
        el,
        theme.focus_ring(),
        radius::PORTAL_SIDEBAR_CHAT_RADIUS,
    )
}

fn render_pinned_group(
    root: &PinnedEntry<'_>,
    children: &[PinnedEntry<'_>],
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> AnyElement {
    let root_el = render_pinned_entry(root, false, theme, handler);
    if children.is_empty() {
        return root_el;
    }
    let mut branch_list = div()
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .pl(px(spacing::PORTAL_SIDEBAR_BRANCH_INDENT))
        .my(px(spacing::PORTAL_SIDEBAR_BRANCH_GAP))
        .gap(px(spacing::PORTAL_SIDEBAR_BRANCH_GAP));
    for child in children {
        branch_list = branch_list.child(render_pinned_entry(child, true, theme, handler));
    }
    div()
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .gap(px(spacing::PORTAL_SIDEBAR_ROW_GAP))
        .child(root_el)
        .child(branch_list)
        .into_any_element()
}

/// Adds grouped pinned rows to `list`, windowing when more than [`WINDOW_ROWS_AT`] roots exist.
pub(crate) fn pinned_rows<P: ParentElement>(
    list: P,
    id: ElementId,
    groups: Vec<PinnedGroup<'_>>,
    colors: &SessionColorMap,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> P {
    let mut ids = IdCounter::default();
    let entries: Vec<(PinnedEntry<'_>, Vec<PinnedEntry<'_>>)> = groups
        .into_iter()
        .map(|(row, children)| {
            let root = PinnedEntry {
                row,
                index: ids.next(&row.id),
                extra_depth: 0,
                color: session_color_for_row(colors, row),
            };
            let kids = children
                .into_iter()
                .map(|(child, extra_depth)| PinnedEntry {
                    row: child,
                    index: ids.next(&child.id),
                    extra_depth,
                    color: session_color_for_row(colors, child),
                })
                .collect();
            (root, kids)
        })
        .collect();
    if entries.len() <= WINDOW_ROWS_AT {
        return list.children(
            entries
                .iter()
                .map(|(root, kids)| render_pinned_group(root, kids, theme, handler)),
        );
    }
    let keys = entries
        .iter()
        .map(|(root, _)| key(&root.row.id, root.index))
        .collect();
    let owned: Vec<_> = entries
        .into_iter()
        .map(|(root, kids)| {
            let r = (root.row.clone(), root.index, root.color);
            let k: Vec<_> = kids
                .into_iter()
                .map(|c| (c.row.clone(), c.index, c.extra_depth, c.color))
                .collect();
            (r, k)
        })
        .collect();
    let (theme, handler) = (*theme, Rc::clone(handler));
    list.child(WindowedRows {
        id,
        keys,
        guess: px(row_height(true, spacing::PORTAL_SIDEBAR_PIN_ROW, &theme)),
        gap: px(spacing::PORTAL_SIDEBAR_ROW_GAP),
        build: Box::new(move |at| {
            let ((row, index, color), kids) = &owned[at];
            let root = PinnedEntry {
                row,
                index: *index,
                extra_depth: 0,
                color: *color,
            };
            let kid_entries: Vec<_> = kids
                .iter()
                .map(|(c, i, d, col)| PinnedEntry {
                    row: c,
                    index: *i,
                    extra_depth: *d,
                    color: *col,
                })
                .collect();
            render_pinned_group(&root, &kid_entries, &theme, &handler)
        }),
    })
}

#[cfg(test)]
#[path = "windowed_tests.rs"]
mod tests;
