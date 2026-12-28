//! A link in running text: one thing to point at and press, however many pieces draw it.
//!
//! The words of a label are separate widgets so a paragraph can break between them. What a reader
//! does with the link belongs to the whole of it and lives here: the underline, the hand, the
//! tooltip and the press. Desktop has a real anchor for this (`external-link.tsx`, `styles.css`
//! `.ref`: no line at rest, one unbroken line under the pointer).
//!
//! The state is kept under the element id of the link, so it belongs to one link of one message
//! in one window, and is dropped with it.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gpui::{
    AnyTooltip, App, Bounds, ClickEvent, CursorStyle, ElementId, EntityId, Hitbox, HitboxBehavior,
    Hsla, MouseButton, MouseClickEvent, MouseDownEvent, MouseExitEvent, MouseMoveEvent,
    MouseUpEvent, Pixels, Point, ScrollEvent, SharedString, Task, TextRun, UnderlineStyle, Window,
    point, size, underline_y_offset,
};
use wings_ui::Theme;
use wings_ui::direction::first_strong;
use wings_ui::scale::px;
use wings_ui::tooltip::{TipKind, effective_delay, tooltip_view, track_tooltip_for};
use wings_ui::tracked_text::shape_single;

use super::{InlineStyle, run_with_style};
use crate::markdown_render::LinkClick;
use crate::view::display_text::is_break_ws;

const UNDERLINE_PX: f32 = 1.0;
/// Neighbouring words overlap or miss each other by less than this.
const JOIN_PX: f32 = 1.0;

/// What one link does.
pub(crate) struct FlowLink {
    pub(crate) id: ElementId,
    pub(crate) url: SharedString,
    pub(crate) ink: Hsla,
    pub(crate) click: Option<LinkClick>,
    /// Shows the address in a tooltip of this theme.
    pub(crate) tip: Option<Theme>,
}

/// One word of a link, as it was measured.
pub(super) struct LinkPiece {
    pub(super) link: usize,
    pub(super) text: String,
    pub(super) style: InlineStyle,
    pub(super) width: f32,
}

#[derive(Default)]
enum Tip {
    #[default]
    Hidden,
    Due {
        _wait: Task<()>,
    },
    Shown(AnyTooltip),
}

/// The part of a link on one row.
struct LinkLine {
    hitbox: Hitbox,
    /// Its words from left to right.
    pieces: Vec<Placed>,
}

struct Placed {
    piece: usize,
    row: usize,
    /// Nothing follows it on its row.
    ends_row: bool,
    bounds: Bounds<Pixels>,
}

/// State of one link, kept from frame to frame.
#[derive(Default)]
struct Live {
    lines: RefCell<Vec<Hitbox>>,
    /// Whether the line was painted.
    lit: Cell<bool>,
    /// The pointer left the window, which keeps its last position.
    away: Cell<bool>,
    pressed: RefCell<Option<(MouseDownEvent, SharedString)>>,
    tip: RefCell<Tip>,
}

impl Live {
    /// The pointer is on some part of the link.
    fn hit(&self, window: &Window) -> bool {
        self.lines.borrow().iter().any(|at| at.is_hovered(window))
    }

    fn is_lit(&self, window: &Window, cx: &App) -> bool {
        !self.away.get()
            && !cx.has_active_drag()
            && !window.last_input_was_touch()
            && self.hit(window)
    }

    /// Like [`Self::hit`] while a frame is being laid out, before its hit test is known.
    fn holds_tip(&self, window: &Window) -> bool {
        let at = window.mouse_position();
        let within = |line: &Hitbox| {
            line.bounds
                .intersect(&line.content_mask.bounds)
                .contains(&at)
        };
        !self.away.get()
            && !window.last_input_was_keyboard()
            && self.pressed.borrow().is_none()
            && self.lines.borrow().iter().any(within)
    }

    fn may_tip(&self, window: &Window) -> bool {
        let idle = matches!(*self.tip.borrow(), Tip::Hidden) && self.pressed.borrow().is_none();
        idle && self.hit(window)
    }

    fn hide_tip(&self, view: EntityId, cx: &mut App) {
        let was = self.tip.take();
        if matches!(was, Tip::Shown(_)) {
            cx.notify(view);
        }
    }
}

/// Collects where the words of the links of a paragraph went.
#[derive(Default)]
pub(super) struct LinkPlacer(Vec<Placed>);

impl LinkPlacer {
    pub(super) fn place(
        &mut self,
        pieces: &[Option<LinkPiece>],
        piece: usize,
        (row, ends_row): (usize, bool),
        origin: Point<Pixels>,
        height: f32,
    ) {
        if let Some(Some(measured)) = pieces.get(piece)
            && measured.width > 0.0
        {
            self.0.push(Placed {
                piece,
                row,
                ends_row,
                bounds: Bounds::new(origin, size(px(measured.width), px(height))),
            });
        }
    }

    /// Joins the words of each link on each row, and takes up the state of the link.
    pub(super) fn finish(
        self,
        links: Vec<FlowLink>,
        pieces: &[Option<LinkPiece>],
        window: &mut Window,
    ) -> Vec<PlacedLink> {
        if links.is_empty() {
            return Vec::new();
        }
        let mut rows: Vec<Vec<Vec<Placed>>> = links.iter().map(|_| Vec::new()).collect();
        for placed in self.0 {
            let Some(Some(piece)) = pieces.get(placed.piece) else {
                continue;
            };
            let rows = &mut rows[piece.link];
            match rows.last_mut() {
                Some(row) if row[0].row == placed.row => row.push(placed),
                _ => rows.push(vec![placed]),
            }
        }
        let joined = links.into_iter().zip(rows);
        joined
            .map(|(link, rows)| PlacedLink::new(link, rows, window))
            .collect()
    }
}

/// Splits a row where other content stands between two words, which only mixed directions do.
fn runs(mut row: Vec<Placed>) -> Vec<Vec<Placed>> {
    row.sort_by(|a, b| f32::from(a.bounds.left()).total_cmp(&f32::from(b.bounds.left())));
    let mut out: Vec<Vec<Placed>> = Vec::new();
    for placed in row {
        match out.last_mut() {
            Some(run)
                if run.last().is_some_and(|last| {
                    placed.bounds.left() - last.bounds.right() < px(JOIN_PX)
                }) =>
            {
                run.push(placed);
            }
            _ => out.push(vec![placed]),
        }
    }
    out
}

/// A link of the current frame.
pub(super) struct PlacedLink {
    link: FlowLink,
    live: Rc<Live>,
    lines: Vec<LinkLine>,
}

/// The text a line is drawn under.
pub(super) struct LinkText<'a> {
    pub(super) pieces: &'a [Option<LinkPiece>],
    pub(super) font_size: Pixels,
    pub(super) line_height: Pixels,
    pub(super) base_run: &'a TextRun,
}

impl PlacedLink {
    fn new(link: FlowLink, rows: Vec<Vec<Placed>>, window: &mut Window) -> Self {
        let live = window.with_global_id(link.id.clone(), |id, window| {
            window.with_element_state(id, |live: Option<Rc<Live>>, _| {
                let live = live.unwrap_or_default();
                (Rc::clone(&live), live)
            })
        });
        let mut lines = Vec::new();
        for pieces in rows.into_iter().flat_map(runs) {
            let first = pieces[0].bounds;
            let whole = pieces.iter().fold(first, |all, at| all.union(&at.bounds));
            let hitbox = window.insert_hitbox(whole, HitboxBehavior::Normal);
            lines.push(LinkLine { hitbox, pieces });
        }
        *live.lines.borrow_mut() = lines.iter().map(|line| line.hitbox.clone()).collect();
        if let Tip::Shown(tip) = &*live.tip.borrow() {
            window.set_tooltip(tip.clone());
        }
        Self { link, live, lines }
    }

    /// Paints the line and listens to the pointer. Runs before the words are painted.
    pub(super) fn paint(self, text: &LinkText<'_>, window: &mut Window, cx: &mut App) {
        let lit = self.link.click.is_some() && self.live.is_lit(window, cx);
        self.live.lit.set(lit);
        if self.link.click.is_some() {
            for line in &self.lines {
                window.set_cursor_style(CursorStyle::PointingHand, &line.hitbox);
                if lit {
                    paint_line(line, self.link.ink, text, window);
                }
            }
        }
        self.listen(window);
    }

    fn listen(self, window: &mut Window) {
        let Self { link, live, .. } = self;
        let view = window.current_view();
        let presses = link.click.is_some();

        let (on, tip) = (Rc::clone(&live), link.tip.map(|t| (link.url.clone(), t)));
        let id = link.id;
        window.on_mouse_event(move |_: &MouseMoveEvent, phase, window, cx| {
            if phase.capture() {
                on.away.set(false);
                let lit = presses && on.is_lit(window, cx);
                if on.lit.replace(lit) != lit {
                    cx.notify(view);
                }
                if !on.hit(window) {
                    on.hide_tip(view, cx);
                }
            } else if let Some((url, theme)) = &tip
                && on.may_tip(window)
            {
                show_later(&on, (id.clone(), url.clone(), *theme), view, window, cx);
            }
        });

        let (on, url) = (Rc::clone(&live), link.url.clone());
        window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
            if phase.capture() {
                on.away.set(false);
                on.hide_tip(view, cx);
            } else if presses && event.button == MouseButton::Left && on.hit(window) {
                on.pressed.replace(Some((event.clone(), url.clone())));
            }
        });

        let on = Rc::clone(&live);
        window.on_mouse_event(move |_: &ScrollEvent, phase, _, cx| {
            if phase.capture() {
                on.hide_tip(view, cx);
            }
        });

        let on = Rc::clone(&live);
        window.on_mouse_event(move |_: &MouseExitEvent, phase, _, cx| {
            if phase.capture() {
                on.away.set(true);
                if on.lit.replace(false) {
                    cx.notify(view);
                }
                on.hide_tip(view, cx);
            }
        });

        let Some(click) = link.click else { return };
        let mut released = None;
        window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
            if event.button != MouseButton::Left {
                return;
            }
            if phase.capture() {
                // Spent wherever it ends. Another address may have taken the place of this one.
                let pressed = live.pressed.take().filter(|(_, was)| *was == link.url);
                released = pressed.filter(|_| !cx.has_active_drag() && live.hit(window));
            } else if let Some((down, _)) = released.take() {
                let up = event.clone();
                click(&ClickEvent::Mouse(MouseClickEvent { down, up }), window, cx);
            }
        });
    }
}

type TipText = (ElementId, SharedString, Theme);

/// Shows the tooltip when the pointer is still on the link after the usual wait.
fn show_later(live: &Rc<Live>, text: TipText, view: EntityId, window: &Window, cx: &App) {
    let weak = Rc::downgrade(live);
    let wait = effective_delay(TipKind::Default);
    let task = window.spawn(cx, async move |cx| {
        cx.background_executor().timer(wait).await;
        let show = |window: &mut Window, cx: &mut App| {
            let Some(live) = weak.upgrade() else { return };
            if !live.hit(window) || !live.holds_tip(window) {
                live.tip.take();
                return;
            }
            let (id, url, theme) = text;
            let shown = AnyTooltip {
                view: track_tooltip_for(tooltip_view(url, theme, cx), id, cx),
                mouse_position: window.mouse_position(),
                check_visible_and_update: Rc::new(move |_, window, _| {
                    let Some(live) = weak.upgrade() else {
                        return false;
                    };
                    let holds = live.holds_tip(window);
                    if !holds {
                        live.tip.take();
                    }
                    holds
                }),
            };
            live.tip.replace(Tip::Shown(shown));
            cx.notify(view);
        };
        cx.update(show).ok();
    });
    live.tip.replace(Tip::Due { _wait: task });
}

fn paint_line(line: &LinkLine, ink: Hsla, text: &LinkText<'_>, window: &mut Window) {
    let measured = |placed: &Placed| text.pieces.get(placed.piece).and_then(Option::as_ref);
    let shape = |piece: &LinkPiece, words: &str| {
        let run = run_with_style(text.base_run, words.len(), piece.style);
        shape_single(words.to_owned(), text.font_size, &run, window)
    };
    let whole = line.hitbox.bounds;
    let (mut left, mut right) = (whole.left(), whole.right());
    // The space a row ends in hangs over its edge and is not underlined.
    if let Some(at) = line.pieces.iter().position(|placed| placed.ends_row)
        && let Some(piece) = measured(&line.pieces[at])
    {
        let words = piece.text.trim_end_matches(is_break_ws);
        let rtl = first_strong(&piece.text) == Some(true);
        let outside = if rtl { 0 } else { line.pieces.len() - 1 };
        if at == outside && words.len() < piece.text.len() {
            let space = shape(piece, &piece.text).width() - shape(piece, words).width();
            if rtl {
                left += space;
            } else {
                right -= space;
            }
        }
    }
    let Some(piece) = line.pieces.iter().find_map(measured) else {
        return;
    };
    let words = shape(piece, &piece.text);
    let high = if piece.text.contains('\n') {
        text.line_height
    } else {
        whole.size.height
    };
    let y = whole.top() + underline_y_offset(high, words.ascent, words.descent);
    if right > left {
        let style = UnderlineStyle {
            thickness: px(UNDERLINE_PX),
            color: Some(ink),
            wavy: false,
        };
        window.paint_underline(point(left, y), right - left, &style);
    }
}
