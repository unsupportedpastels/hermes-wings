//! Keeps a reader at the same words when row heights change under them.
//!
//! A text or interface size change remeasures every row, so a pixel offset no longer points at
//! the same place. The anchor is the message at the top of the view and how far into it the view
//! starts. A chat following the newest message goes on following it.

use gpui::{Context, Window, point};
use wings_transcript::model::{MessageRole, TranscriptMessage};
use wings_ui::scale::{design, px};

use crate::workspace::WingsWorkspace;
use crate::workspace::workspace_scroll::scroll_to_bottom;

/// Frames given to a remeasured chat to settle: rows are measured, then drawn at the anchor, and
/// a chat whose width changed too needs one more pass.
const SETTLE_FRAMES: u8 = 3;

/// The message at the top of the view and the fraction of it scrolled past.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ReadingAnchor {
    message: String,
    fraction: f32,
}

#[cfg(test)]
impl ReadingAnchor {
    pub(crate) fn message(&self) -> &str {
        &self.message
    }

    pub(crate) fn fraction(&self) -> f32 {
        self.fraction
    }
}

/// Finds the anchor in `rows`, each `(id, top)` with tops relative to the view and in order.
fn anchor_in(rows: &[(String, f32)]) -> Option<ReadingAnchor> {
    let at = rows.iter().rposition(|(_, top)| *top <= 0.0)?;
    let (message, top) = rows[at].clone();
    let height = rows.get(at + 1).map_or(0.0, |(_, next)| next - top);
    let fraction = if height > 0.0 {
        (-top / height).clamp(0.0, 1.0)
    } else {
        0.0
    };
    Some(ReadingAnchor { message, fraction })
}

/// How far below the top of the view the anchored words are now.
fn drift(anchor: &ReadingAnchor, rows: &[(String, f32)]) -> Option<f32> {
    let at = rows.iter().position(|(id, _)| *id == anchor.message)?;
    let top = rows[at].1;
    let height = rows.get(at + 1).map_or(0.0, |(_, next)| next - top);
    Some(top + anchor.fraction * height.max(0.0))
}

/// Where each message starts. A long chat only draws the rows near the view, so there the
/// measured heights place every row, starting from a user message: those are always recorded.
fn rows(ws: &WingsWorkspace) -> Vec<(String, f32)> {
    let tr = &ws.workspace.transcript;
    let tops = tr.message_tops.borrow();
    let metrics = ws.transcript_follow.window_metrics.active();
    let measured = metrics.filter(|m| !m.is_empty()).and_then(|metrics| {
        let is_user = |m: &TranscriptMessage| m.role == MessageRole::User;
        let (at, top) = tr.messages.iter().enumerate().find_map(|(at, m)| {
            let top = tops.get(&m.id).filter(|_| is_user(m))?;
            Some((at, top))
        })?;
        let column = top - metrics.row_body_top(at);
        Some((metrics, column))
    });
    tr.messages
        .iter()
        .enumerate()
        .filter_map(|(at, m)| {
            let top = match &measured {
                Some((metrics, column)) => column + metrics.row_body_top(at),
                None => tops.get(&m.id)?,
            };
            Some((m.id.clone(), top))
        })
        .filter(|(id, top)| !id.is_empty() && top.is_finite())
        .collect()
}

/// Where a chat is being read.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Place {
    /// Following the newest message.
    End,
    /// Further up, at these words.
    At(ReadingAnchor),
}

/// Notes where `ws` is being read, or `None` when nothing has been drawn yet.
pub(crate) fn capture(ws: &WingsWorkspace) -> Option<Place> {
    if ws.transcript_follow.is_following_bottom() {
        return Some(Place::End);
    }
    anchor_in(&rows(ws)).map(Place::At)
}

/// Returns the view to `place` once the rows have been measured again.
pub(crate) fn restore(place: Place, window: &mut Window, cx: &mut Context<WingsWorkspace>) {
    restore_after(place, SETTLE_FRAMES, window, cx);
}

fn restore_after(place: Place, frames: u8, window: &mut Window, cx: &mut Context<WingsWorkspace>) {
    cx.on_next_frame(window, move |ws, window, cx| {
        match &place {
            // A chat that got shorter looks as if the reader had scrolled up; follow again.
            Place::End => scroll_to_bottom(ws),
            Place::At(anchor) => {
                // Rows without a position yet are looked at again on the next frame.
                let by = drift(anchor, &rows(ws)).unwrap_or(0.0);
                let cur = ws.transcript_scroll.offset();
                let max = design(ws.transcript_scroll.max_offset().y);
                let next = (design(cur.y) - by).clamp(-max.max(0.0), 0.0);
                // A chat that got shorter can leave the view at its end, which starts following.
                let historical = ws.transcript_follow.is_historical();
                ws.transcript_follow
                    .unpin_for_page_up(next, max, historical);
                if by.abs() >= 0.5 {
                    ws.transcript_scroll.set_offset(point(cur.x, px(next)));
                }
            }
        }
        cx.notify();
        if frames > 1 {
            restore_after(place, frames - 1, window, cx);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(tops: &[f32]) -> Vec<(String, f32)> {
        tops.iter()
            .enumerate()
            .map(|(i, top)| (format!("m{i}"), *top))
            .collect()
    }

    #[test]
    fn anchor_survives_every_row_growing() {
        // Reading halfway through m1; every row then doubles while the scroll offset stays.
        let anchor = anchor_in(&at(&[-150.0, -50.0, 50.0])).unwrap();
        assert_eq!((anchor.message.as_str(), anchor.fraction), ("m1", 0.5));
        let grown = at(&[-150.0, 50.0, 250.0]);
        assert_eq!(drift(&anchor, &grown), Some(150.0));
        let moved: Vec<f32> = grown.iter().map(|(_, top)| top - 150.0).collect();
        assert_eq!(anchor_in(&at(&moved)), Some(anchor));
    }

    #[test]
    fn nothing_above_the_view_means_no_anchor() {
        assert_eq!(anchor_in(&at(&[4.0, 90.0])), None);
        assert_eq!(anchor_in(&[]), None);
    }

    #[test]
    fn a_removed_message_leaves_the_view_alone() {
        let anchor = anchor_in(&at(&[-10.0, 30.0])).unwrap();
        assert_eq!(drift(&anchor, &[("other".to_owned(), 0.0)]), None);
    }
}
