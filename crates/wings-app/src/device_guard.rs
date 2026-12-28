//! Keeps a click that was meant for something else from saying yes. "Allow" counts only once the
//! same question has stood in the same place, in the window in front and with nothing over it, for
//! half a second. "Don't allow" never waits.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, Bounds, ClickEvent, Div, InteractiveElement, ParentElement, Pixels, Point,
    SharedString, Styled, Window, canvas, div,
};

const SETTLE: Duration = Duration::from_millis(500);

struct Seen {
    key: u64,
    /// What the button says yes to.
    label: SharedString,
    place: (Bounds<Pixels>, Point<Pixels>),
    /// In front, and nothing over it.
    clear: bool,
    since: Instant,
    /// The last press on it came too soon.
    early: bool,
    drawn: bool,
}

impl Seen {
    fn is_settled(&self, now: Instant) -> bool {
        self.clear && now.saturating_duration_since(self.since) >= SETTLE
    }
}

/// The "Allow" buttons one window shows.
#[derive(Clone, Default)]
pub(crate) struct Guard(Rc<RefCell<Vec<Seen>>>);

impl Guard {
    /// Forgets the buttons the last frame did not draw. Runs before each render.
    pub(crate) fn next_frame(&self) {
        let mut seen = self.0.borrow_mut();
        seen.retain_mut(|seen| std::mem::take(&mut seen.drawn));
    }

    fn note(
        &self,
        key: u64,
        label: SharedString,
        clear: bool,
        at: Bounds<Pixels>,
        now: Instant,
        window: &Window,
    ) {
        let next = Seen {
            key,
            label,
            place: (at, window.bounds().origin),
            clear: clear && window.is_window_active(),
            since: now,
            early: false,
            drawn: true,
        };
        let mut seen = self.0.borrow_mut();
        match seen.iter_mut().find(|seen| seen.key == key) {
            Some(old)
                if (&old.label, old.place, old.clear) == (&next.label, next.place, next.clear) =>
            {
                old.drawn = true;
            }
            Some(old) => *old = next,
            None => seen.push(next),
        }
    }

    /// Wraps the button `key`, which says yes to `label`. `clear` is `false` while something else
    /// is open over it.
    pub(crate) fn wrap(
        &self,
        key: u64,
        label: SharedString,
        clear: bool,
        button: AnyElement,
    ) -> Div {
        let (draws, presses) = (self.clone(), self.clone());
        let watch = canvas(
            move |at, window, cx| {
                let now = cx.background_executor().now();
                draws.note(key, label, clear, at, now, window);
            },
            |_, (), _, _| {},
        );
        div()
            .relative()
            .capture_any_mouse_down(move |_, _, cx| {
                let now = cx.background_executor().now();
                let mut seen = presses.0.borrow_mut();
                if let Some(seen) = seen.iter_mut().find(|seen| seen.key == key) {
                    seen.early = !seen.is_settled(now);
                }
            })
            .child(button)
            .child(watch.absolute().size_full())
    }

    /// Whether this click on the button `key` may say yes.
    pub(crate) fn admits(&self, key: u64, event: &ClickEvent, window: &Window, cx: &App) -> bool {
        let now = cx.background_executor().now();
        let seen = self.0.borrow();
        let seen = seen.iter().find(|seen| seen.key == key && seen.drawn);
        window.is_window_active()
            && !event.first_focus()
            && seen.is_some_and(|seen| !seen.early && seen.is_settled(now))
    }
}
