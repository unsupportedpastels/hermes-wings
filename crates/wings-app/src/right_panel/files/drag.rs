//! Dragging a file or folder from the tree into the message box.

use gpui::{
    AppContext, BoxShadow, Context, Div, Hsla, InteractiveElement, IntoElement, ParentElement,
    Pixels, Point, Render, Stateful, StatefulInteractiveElement, StyleRefinement, Styled, Window,
    div,
};
use wings_icons::generated::Icon;
use wings_tokens::generated::{font_size as fs, line_height_px as lh, radius, spacing};
use wings_ui::Theme;
use wings_ui::icon::icon;
use wings_ui::scale::px;

use super::super::{Cx, Ws};
use super::api::Entry;
use super::lines::{Pick, lines_reference};
use super::{entry_reference, warn};

const LABEL_MAX_PX: f32 = 240.0;
/// Room between the pointer and the label.
const GAP_PX: f32 = 10.0;

/// The entry being dragged, and the workspace it was picked up in.
#[derive(Clone)]
pub(super) struct DraggedEntry {
    entry: Entry,
    root: String,
}

/// Picked lines of the previewed file being dragged.
#[derive(Clone)]
pub(super) struct DraggedLines {
    pub(super) path: String,
    pub(super) name: String,
    pub(super) root: String,
    pub(super) pick: Pick,
}

/// What follows the pointer.
struct Ghost {
    glyph: Icon,
    label: String,
    /// Where in the row it was picked up; the label is drawn from the row's corner.
    at: Point<Pixels>,
    theme: Theme,
}

impl Render for Ghost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let theme = &self.theme;
        let label = div()
            .debug_selector(|| "file-drag".to_owned())
            .max_w(px(LABEL_MAX_PX))
            .px(px(spacing::PORTAL_SPACE_COMPACT))
            .py(px(4.0))
            .flex()
            .items_center()
            .gap(px(spacing::PORTAL_SPACE_TIGHT))
            .rounded(px(radius::PORTAL_RADIUS_CONTROL))
            .bg(theme.floating())
            .border_1()
            .border_color(theme.border_floating())
            .shadow(theme.shadow_floating())
            .text_size(px(fs::PORTAL_TYPE_UI_SIZE))
            .line_height(px(lh::PORTAL_SIDEBAR_ROW_LINE))
            .text_color(theme.text_primary())
            .child(icon(self.glyph, 14.0, theme.text_tertiary()))
            .child(div().min_w_0().truncate().child(self.label.clone()));
        div()
            .pl(self.at.x + px(GAP_PX))
            .pt(self.at.y + px(GAP_PX))
            .child(label)
    }
}

/// Lets a row of the tree be dragged.
pub(super) fn source(
    row: Stateful<Div>,
    entry: &Entry,
    root: &str,
    theme: &Theme,
) -> Stateful<Div> {
    let dragged = DraggedEntry {
        entry: entry.clone(),
        root: root.to_owned(),
    };
    let theme = *theme;
    row.on_drag(dragged, move |dragged, at, _, cx| {
        let glyph = if dragged.entry.is_dir {
            Icon::Folder
        } else {
            Icon::FileText
        };
        let label = dragged.entry.label();
        cx.new(|_| Ghost {
            glyph,
            label,
            at,
            theme,
        })
    })
}

/// Lets a line number be dragged, with the other picked lines.
pub(super) fn lines_source(
    number: Stateful<Div>,
    dragged: DraggedLines,
    theme: &Theme,
) -> Stateful<Div> {
    let theme = *theme;
    number.on_drag(dragged, move |dragged, at, _, cx| {
        let (first, last) = (dragged.pick.first() + 1, dragged.pick.last() + 1);
        let label = if last > first {
            format!("{}:{first}-{last}", dragged.name)
        } else {
            format!("{}:{first}", dragged.name)
        };
        cx.new(|_| Ghost {
            glyph: Icon::FileText,
            label,
            at,
            theme,
        })
    })
}

/// Lets the message box take what is dragged from the tree, as a reference at the caret.
pub(crate) fn accept(composer: Div, theme: &Theme, cx: &Cx<'_>) -> Div {
    accept_with(composer, theme, cx.weak_entity(), |ws, text, window, cx| {
        ws.insert_reference(text, window, cx);
    })
}

/// Lets `target` accept dragged tree entries and preview line ranges, passing the formatted ref
/// to `on_ref` when dropped.
pub(crate) fn accept_with<F>(
    target: Div,
    theme: &Theme,
    weak: gpui::WeakEntity<Ws>,
    on_ref: F,
) -> Div
where
    F: Fn(&mut Ws, &str, &mut Window, &mut Cx<'_>) + Clone + 'static,
{
    let ring = theme.focus_ring();
    let (weak_lines, on_lines) = (weak.clone(), on_ref.clone());
    target
        .drag_over::<DraggedEntry>(move |style, _, _, _| outlined(style, ring))
        .drag_over::<DraggedLines>(move |style, _, _, _| outlined(style, ring))
        .on_drop::<DraggedEntry>(move |dragged, window, cx| {
            cx.stop_propagation();
            let _ = weak.update(cx, |ws, cx| {
                // The chat may have moved to another folder while the pointer was down.
                if ws.browser_pane.tools.files.root != dragged.root {
                    return;
                }
                match entry_reference(&ws.browser_pane.tools.files.root, &dragged.entry) {
                    Some(text) => on_ref(ws, &text, window, cx),
                    None => warn(
                        ws,
                        wings_i18n::generated::strings::DESKTOP_ATTACH_FAILED,
                        None,
                        cx,
                    ),
                }
            });
        })
        .on_drop::<DraggedLines>(move |dragged, window, cx| {
            cx.stop_propagation();
            let _ = weak_lines.update(cx, |ws, cx| {
                if ws.browser_pane.tools.files.root != dragged.root {
                    return;
                }
                match lines_reference(
                    &ws.browser_pane.tools.files.root,
                    &dragged.path,
                    dragged.pick,
                ) {
                    Some(text) => on_lines(ws, &text, window, cx),
                    None => warn(
                        ws,
                        wings_i18n::generated::strings::DESKTOP_ATTACH_FAILED,
                        None,
                        cx,
                    ),
                }
            });
        })
}

pub(crate) fn outlined(style: StyleRefinement, ring: Hsla) -> StyleRefinement {
    style
        .rounded(px(radius::PORTAL_RADIUS_COMPOSER))
        .border_color(ring)
        .shadow(vec![BoxShadow {
            color: ring,
            offset: gpui::point(px(0.0), px(0.0)),
            blur_radius: px(0.0),
            spread_radius: px(1.0),
            inset: false,
        }])
}
