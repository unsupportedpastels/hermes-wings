//! Keeps an open group chat at its newest entry unless the reader scrolled up
//! (`useStickToBottom`, Desktop plugins/hermes-bots/canonical-group-details.tsx:59).

use std::cell::Cell;
use wings_ui::scale::{design, px};

use gpui::{ListOffset, Pixels, ScrollHandle, point, size};
use wings_transcript::windowing::Viewport;

const NEAR_BOTTOM_PX: f32 = 48.0;
const EPS_PX: f32 = 0.5;

#[derive(Clone, Copy)]
enum Restore {
    /// Saved unpinned offset waiting for room events before `restore_offset` runs.
    Armed(Pixels),
    /// `restore_offset(y, false)` ran; waiting for layout to catch up so `max_y <= 0` or a
    /// smaller stale `max_y` cannot flip `pinned` back to `true`.
    Applied(Pixels),
}

pub(crate) struct StickyScroll {
    handle: ScrollHandle,
    /// What the last frame showed: only new content moves the view.
    shown: Cell<Option<(usize, u64, usize)>>,
    /// Stays `true` when `max_offset` grows from initial layout / guess-to-measured refinement or
    /// resize while the reader was already pinned to the bottom (clears on any upward scroll).
    pinned: Cell<bool>,
    user_scroll: Cell<bool>,
    restoring: Cell<Option<Restore>>,
    last_max: Cell<f32>,
    last_off: Cell<f32>,
    /// Height prepended above by older messages before the scroll container's `max_offset` grows.
    grown: Cell<f32>,
}

impl Default for StickyScroll {
    fn default() -> Self {
        Self {
            handle: ScrollHandle::default(),
            shown: Cell::default(),
            pinned: Cell::new(true),
            user_scroll: Cell::new(false),
            restoring: Cell::new(None),
            last_max: Cell::new(0.0),
            last_off: Cell::new(0.0),
            grown: Cell::new(0.0),
        }
    }
}

impl StickyScroll {
    fn effective_max_y(&self) -> f32 {
        (design(self.handle.max_offset().y) + self.grown.get()).max(0.0)
    }

    fn sync_pinned(&self) -> bool {
        if self.restoring.get().is_some() {
            self.pinned.set(false);
            return false;
        }
        let max_y = self.effective_max_y();
        let off_y = design(self.handle.offset().y);
        let prev_max = self.last_max.get();
        let prev_off = self.last_off.get();
        let overshoot = max_y > 0.0 && max_y + off_y < -EPS_PX;
        let near = max_y <= 0.0 || (!overshoot && max_y + off_y < NEAR_BOTTOM_PX);
        if near {
            // Reflow can move both the offset and the end. A real scroll
            // still counts when streaming changed the end in the same frame.
            let down = off_y < prev_off - EPS_PX
                && (self.user_scroll.get() || (max_y - prev_max).abs() <= EPS_PX);
            if down || max_y + off_y <= EPS_PX {
                self.pinned.set(true);
            }
        } else if !overshoot
            && (((off_y - prev_off).abs() > EPS_PX && off_y > prev_off)
                || max_y <= prev_max + EPS_PX)
        {
            self.pinned.set(false);
        }
        self.pinned.get()
    }

    /// Marks an upcoming unpinned restore so `follow()` and `saved_offset()` stay unpinned on
    /// empty/loading frames before `restore_offset` runs.
    pub(crate) fn arm_restore(&self, y: Pixels) {
        self.grown.set(0.0);
        self.pinned.set(false);
        self.restoring.set(Some(Restore::Armed(y)));
    }

    /// Clears a pending applied restore once a user scrolls manually on a laid-out container.
    pub(crate) fn note_user_scroll(&self) {
        self.user_scroll.set(true);
        if matches!(self.restoring.get(), Some(Restore::Applied(_))) && self.effective_max_y() > 0.0
        {
            self.restoring.set(None);
        }
    }

    /// Returns `true` when the reader is at (or within `NEAR_BOTTOM_PX` of) the newest entry,
    /// including while previously-pinned `max_offset` grows during initial height refinement.
    pub(crate) fn is_following(&self) -> bool {
        self.sync_pinned()
    }

    /// Shifts the scroll offset downward to compensate for `added` design pixels prepended above
    /// the current reading position (matching one-to-one `older_messages::before_layout`).
    pub(crate) fn shift_for_prepend(&self, added: f32) {
        if !added.is_finite()
            || added <= 0.0
            || matches!(self.restoring.get(), Some(Restore::Armed(_)))
        {
            return;
        }
        let following = self.sync_pinned();
        self.grown.set(self.grown.get() + added);
        if following {
            return;
        }
        let at = self.handle.offset();
        let next_y = at.y - px(added);
        self.handle.set_offset(point(at.x, next_y));
        if let Some(Restore::Applied(y)) = self.restoring.get() {
            self.restoring.set(Some(Restore::Applied(y - px(added))));
        }
        self.last_off.set(design(next_y));
        self.last_max.set(self.last_max.get() + added);
    }

    /// Builds a [`Viewport`] for `wings_transcript::windowing` matching the one-to-one chat's
    /// `viewport_for_render` anchor semantics (unanchored when following tail, anchored to the
    /// clamped scroll top when reading older messages).
    pub(crate) fn viewport(&self, fallback_w: Pixels, fallback_h: Pixels) -> Viewport {
        let bounds = self.handle.bounds();
        let w = if design(bounds.size.width) > 0.0 {
            bounds.size.width
        } else {
            fallback_w
        };
        let h = if design(bounds.size.height) > 0.0 {
            bounds.size.height
        } else {
            fallback_h
        };
        let raw_off = design(self.handle.offset().y);
        let raw_max = self.effective_max_y();
        let scroll_top = if raw_max > 0.0 && raw_off.is_finite() {
            (-raw_off).clamp(0.0, raw_max)
        } else if raw_off.is_finite() && raw_off < 0.0 {
            -raw_off
        } else {
            0.0
        };
        let anchor = (!self.is_following()).then_some(ListOffset {
            item_ix: 0,
            offset_in_item: px(scroll_top),
        });
        Viewport {
            size: size(w, h),
            anchor,
        }
    }

    /// Captures the current vertical scroll offset and tail-follow state when leaving a room.
    pub(crate) fn saved_offset(&self) -> (Pixels, bool) {
        match self.restoring.get() {
            Some(Restore::Armed(y)) => (y, false),
            Some(Restore::Applied(y)) => {
                let cur = self.handle.offset().y;
                let out = if design(cur).abs() <= EPS_PX && design(y).abs() > EPS_PX {
                    y
                } else {
                    cur
                };
                (out, false)
            }
            None => (self.handle.offset().y, self.is_following()),
        }
    }

    /// Restores a previously captured reading position upon re-entering a room.
    pub(crate) fn restore_offset(&self, y: Pixels, following: bool) {
        self.grown.set(0.0);
        self.pinned.set(following);
        if following {
            self.restoring.set(None);
            self.handle.scroll_to_bottom();
        } else {
            self.restoring.set(Some(Restore::Applied(y)));
            self.handle.set_offset(point(px(0.0), y));
        }
        self.last_off.set(design(self.handle.offset().y));
        self.last_max
            .set(design(self.handle.max_offset().y).max(0.0));
    }

    /// `content`: how much there is, its newest entry, and the rows after the log.
    pub(crate) fn follow(&self, content: (usize, u64, usize)) -> &ScrollHandle {
        self.grown.set(0.0);
        let changed = self.shown.replace(Some(content)) != Some(content);
        let max_y = design(self.handle.max_offset().y).max(0.0);
        if let Some(Restore::Applied(target_y)) = self.restoring.get() {
            let need = (-design(target_y)).max(0.0);
            if max_y > 0.0 && (max_y + EPS_PX >= need || !changed) {
                self.restoring.set(None);
                self.last_max.set(max_y);
                self.last_off.set(design(self.handle.offset().y));
            }
        }
        let grew = max_y > self.last_max.get() + EPS_PX;
        let following = self.sync_pinned();
        self.user_scroll.set(false);
        if (changed || (grew && max_y + design(self.handle.offset().y) >= EPS_PX)) && following {
            self.handle.scroll_to_bottom();
        }
        self.last_max.set(max_y);
        self.last_off.set(design(self.handle.offset().y));
        &self.handle
    }

    /// Shows the newest entry, where a card waits for an answer.
    pub(crate) fn to_end(&self) {
        self.grown.set(0.0);
        self.restoring.set(None);
        self.pinned.set(true);
        // GPUI consumes scroll_to_bottom during prepaint. Plan this frame's
        // virtual rows at the tail too, not at the old reading offset.
        self.handle
            .set_offset(point(self.handle.offset().x, -self.handle.max_offset().y));
        self.handle.scroll_to_bottom();
        self.last_off.set(design(self.handle.offset().y));
    }

    pub(crate) fn handle(&self) -> &ScrollHandle {
        &self.handle
    }
}

#[cfg(test)]
mod overshoot_tests {
    use super::*;

    #[test]
    fn transient_overshoot_preserves_pinned_and_unpinned_state() {
        let s = StickyScroll::default();
        // Simulate shrinking max_y below -offset.y via last_max/grown (off_y = -200, max_y = 100).
        s.handle.set_offset(point(px(0.0), px(-200.0)));
        s.last_max.set(200.0);
        s.last_off.set(-200.0);
        s.grown.set(100.0);
        s.pinned.set(true);
        assert!(
            s.sync_pinned(),
            "shrink overshoot must not unpin bottom-follow"
        );
        s.pinned.set(false);
        assert!(!s.sync_pinned(), "shrink overshoot must not falsely re-pin");
    }

    #[gpui::test]
    fn scroll_down_during_growth_rejoins_the_tail(cx: &mut gpui::TestAppContext) {
        use gpui::{
            Context, InteractiveElement, IntoElement, ParentElement, Render,
            StatefulInteractiveElement, Styled, VisualTestContext, Window, div,
        };
        use std::rc::Rc;
        struct Log(Rc<StickyScroll>, Rc<Cell<f32>>);
        impl Render for Log {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let scroll = self.0.clone();
                div()
                    .id("room")
                    .size_full()
                    .overflow_y_scroll()
                    .track_scroll(self.0.handle())
                    .on_scroll(move |_, _, _| scroll.note_user_scroll())
                    .child(div().w_full().h(px(self.1.get())))
            }
        }
        let s = Rc::new(StickyScroll::default());
        let height = Rc::new(Cell::new(700.));
        let win = cx.add_window(|_, _| Log(s.clone(), height.clone()));
        let mut v = VisualTestContext::from_window(win.into(), cx);
        v.simulate_resize(size(px(600.), px(400.)));
        let paint = |v: &mut VisualTestContext| {
            v.update(|w, cx| {
                w.refresh();
                w.draw(cx).clear(cx);
            })
        };
        paint(&mut v);
        s.to_end();
        paint(&mut v);
        let gap = || design(s.handle.max_offset().y + s.handle.offset().y);
        s.handle
            .set_offset(point(px(0.), -s.handle.max_offset().y + px(90.)));
        s.follow((1, 1, 0));
        assert_eq!(gap(), 90.);
        assert!(!s.is_following());
        // Layout grows and the user scrolls down before the next follow sample.
        height.set(712.);
        paint(&mut v);
        assert_eq!(gap(), 102.);
        v.simulate_event(gpui::ScrollEvent {
            position: s.handle.bounds().center(),
            delta: gpui::ScrollDelta::Pixels(point(px(0.), -px(75.))),
            modifiers: gpui::Modifiers::none(),
            touch_phase: gpui::TouchPhase::Moved,
            source: gpui::ScrollSource::Pointer,
        });
        assert_eq!(gap(), 27.);
        s.follow((2, 2, 0));
        s.follow((2, 2, 0)); // Text pauses, no further scroll.
        assert!(s.is_following(), "still unpinned at gap {}", gap());
        height.set(750.);
        s.follow((3, 3, 0));
        paint(&mut v);
        assert!(gap().abs() <= EPS_PX, "new content left gap {}", gap());
    }
}
