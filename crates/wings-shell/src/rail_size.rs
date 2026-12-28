//! Width of the left rail: folding, dragging its edge, and the arrow keys on that edge
//! (`store/global-nav.ts`, `simplified-global-nav.tsx` of Hermes Desktop).

use crate::nav_rail::{RAIL_COLLAPSED_WIDTH, RAIL_EXPANDED_WIDTH};

/// Widest the unfolded rail stays after a drag.
pub const RAIL_MAX_WIDTH: f32 = 240.0;
/// An unfolded rail released below this folds.
const COLLAPSE_SNAP: f32 = 160.0;
/// A folded rail released above this unfolds.
const EXPAND_SNAP: f32 = 120.0;
/// How far a drag past the maximum can still move the edge.
const RUBBER_MAX: f32 = 16.0;
const RUBBER_SLACK: f32 = 40.0;
/// A press that travels no further than this is a click.
const CLICK_SLOP: f32 = 3.0;
const KEY_STEP: f32 = 8.0;

/// What the pointer or the keyboard does to the rail's edge.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RailAction {
    Press {
        x: f32,
        y: f32,
    },
    Drag {
        x: f32,
        y: f32,
    },
    Release,
    /// The pointer left the edge after a release.
    Leave,
    Narrower,
    Wider,
}

impl RailAction {
    /// Whether the rail's saved state may change.
    pub const fn settles(self) -> bool {
        matches!(self, Self::Release | Self::Narrower | Self::Wider)
    }
}

/// A drag in progress.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RailDrag {
    start_x: f32,
    start_width: f32,
    pub width: f32,
    pub y: f32,
    moved: bool,
    was_collapsed: bool,
    pub narrowing: bool,
}

/// The rail's width and what is happening to its edge.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RailSize {
    /// Width when unfolded, remembered while folded.
    pub width: f32,
    pub drag: Option<RailDrag>,
    /// Just released: the edge shows nothing until the pointer leaves it.
    pub muted: bool,
    /// How often the rail folded or unfolded, so its labels fade in once each time.
    pub folds: usize,
}

impl Default for RailSize {
    fn default() -> Self {
        Self {
            width: RAIL_EXPANDED_WIDTH,
            drag: None,
            muted: false,
            folds: 0,
        }
    }
}

/// Clamps an unfolded width, giving the default for anything that is not a number.
pub fn clamp_rail_width(width: f32) -> f32 {
    if width.is_finite() {
        width.clamp(RAIL_EXPANDED_WIDTH, RAIL_MAX_WIDTH).round()
    } else {
        RAIL_EXPANDED_WIDTH
    }
}

/// How far `width` is from folded (`0`) to unfolded (`1`).
pub fn rail_progress(width: f32) -> f32 {
    if !width.is_finite() {
        return 0.0;
    }
    ((width - RAIL_COLLAPSED_WIDTH) / (RAIL_EXPANDED_WIDTH - RAIL_COLLAPSED_WIDTH)).clamp(0.0, 1.0)
}

/// Follows the pointer, with growing resistance past the maximum.
fn drag_width(width: f32) -> f32 {
    if !width.is_finite() {
        return RAIL_COLLAPSED_WIDTH;
    }
    let over = width - RAIL_MAX_WIDTH;
    if over > 0.0 {
        RAIL_MAX_WIDTH + RUBBER_MAX * (1.0 - (-over / RUBBER_SLACK).exp())
    } else {
        width.max(RAIL_COLLAPSED_WIDTH)
    }
}

impl RailSize {
    /// Width to paint now.
    pub fn painted(&self, collapsed: bool) -> f32 {
        match self.drag {
            Some(drag) => drag.width.round(),
            None if collapsed => RAIL_COLLAPSED_WIDTH,
            None => clamp_rail_width(self.width),
        }
    }

    /// A drag that would fold the rail if it ended here.
    pub fn folds_on_release(&self) -> Option<RailDrag> {
        self.drag
            .filter(|d| !d.was_collapsed && d.width < COLLAPSE_SNAP)
    }

    fn settle(&mut self, collapsed: &mut bool, next: Option<f32>) {
        let folded = next.is_none();
        self.folds += usize::from(folded != *collapsed);
        *collapsed = folded;
        if let Some(width) = next {
            self.width = clamp_rail_width(width);
        }
        self.drag = None;
    }

    /// Folds or unfolds. A drag owns the rail while it lasts.
    pub(crate) fn toggle(&mut self, collapsed: &mut bool) {
        if self.drag.is_none() {
            let next = collapsed.then_some(self.width);
            self.settle(collapsed, next);
        }
    }

    pub(crate) fn apply(&mut self, collapsed: &mut bool, action: RailAction) {
        let current = self.painted(*collapsed);
        match action {
            RailAction::Press { x, y } => {
                self.muted = false;
                self.drag = Some(RailDrag {
                    start_x: x,
                    start_width: current,
                    width: current,
                    y,
                    moved: false,
                    was_collapsed: *collapsed,
                    narrowing: false,
                });
            }
            RailAction::Drag { x, y } => {
                let Some(drag) = self.drag.as_mut() else {
                    return;
                };
                let by = x - drag.start_x;
                drag.moved |= by.abs() > CLICK_SLOP;
                let next = drag_width(drag.start_width + by);
                if next != drag.width {
                    drag.narrowing = next < drag.width;
                }
                (drag.width, drag.y) = (next, y);
            }
            RailAction::Release => {
                let Some(drag) = self.drag else {
                    return;
                };
                self.muted = true;
                let next = match (drag.moved, drag.was_collapsed) {
                    (false, true) => Some(self.width),
                    (false, false) => None,
                    (true, true) => (drag.width > EXPAND_SNAP).then_some(drag.width),
                    (true, false) => (drag.width >= COLLAPSE_SNAP).then_some(drag.width),
                };
                self.settle(collapsed, next);
            }
            RailAction::Leave => self.muted = false,
            RailAction::Wider if self.drag.is_none() => {
                let next = if *collapsed {
                    self.width
                } else {
                    current + KEY_STEP
                };
                self.settle(collapsed, Some(next));
            }
            RailAction::Narrower if self.drag.is_none() && !*collapsed => {
                let next = (current > RAIL_EXPANDED_WIDTH).then_some(current - KEY_STEP);
                self.settle(collapsed, next);
            }
            RailAction::Wider | RailAction::Narrower => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(collapsed: bool, width: f32, to: &[f32]) -> (bool, f32) {
        let mut rail = RailSize {
            width,
            ..RailSize::default()
        };
        let mut folded = collapsed;
        let x = rail.painted(collapsed);
        rail.apply(&mut folded, RailAction::Press { x, y: 10.0 });
        for x in to {
            rail.apply(&mut folded, RailAction::Drag { x: *x, y: 10.0 });
        }
        rail.apply(&mut folded, RailAction::Release);
        assert!(rail.drag.is_none() && rail.muted);
        rail.apply(&mut folded, RailAction::Leave);
        assert!(!rail.muted);
        (folded, rail.width)
    }

    #[test]
    fn a_click_on_the_edge_folds_and_unfolds_to_the_remembered_width() {
        assert_eq!(run(false, 224.0, &[]), (true, 224.0));
        assert_eq!(run(true, 224.0, &[]), (false, 224.0));
        // A shaky hand is still a click.
        assert_eq!(run(false, 224.0, &[226.0, 222.0]), (true, 224.0));
    }

    #[test]
    fn a_drag_snaps_where_main_does() {
        assert_eq!(run(false, 200.0, &[231.0]), (false, 231.0));
        assert_eq!(run(false, 200.0, &[400.0]), (false, 240.0));
        assert_eq!(run(false, 220.0, &[170.0]), (false, 200.0));
        assert_eq!(run(false, 220.0, &[159.0]), (true, 220.0));
        assert_eq!(run(true, 220.0, &[120.0]), (true, 220.0));
        assert_eq!(run(true, 220.0, &[121.0]), (false, 200.0));
        assert_eq!(run(true, 220.0, &[235.0]), (false, 235.0));
    }

    #[test]
    fn a_drag_past_the_maximum_resists_and_never_passes_the_folded_width() {
        let mut rail = RailSize::default();
        let mut folded = false;
        rail.apply(&mut folded, RailAction::Press { x: 200.0, y: 0.0 });
        rail.apply(&mut folded, RailAction::Drag { x: 5000.0, y: 0.0 });
        assert_eq!(rail.painted(folded), 256.0);
        rail.apply(&mut folded, RailAction::Drag { x: 280.0, y: 0.0 });
        assert_eq!(rail.painted(folded), 250.0);
        rail.apply(&mut folded, RailAction::Drag { x: -50.0, y: 7.0 });
        assert_eq!(rail.painted(folded), 80.0);
        let hint = rail.folds_on_release();
        assert!(hint.is_some_and(|d| d.y == 7.0 && d.narrowing));
        // The fold key waits for the drag to end.
        rail.toggle(&mut folded);
        assert!(!folded && rail.drag.is_some());
    }

    #[test]
    fn arrow_keys_step_and_fold_at_the_narrow_end() {
        let mut rail = RailSize::default();
        let mut folded = false;
        for want in [208.0, 216.0, 224.0, 232.0, 240.0, 240.0] {
            rail.apply(&mut folded, RailAction::Wider);
            assert_eq!(rail.painted(folded), want);
        }
        for _ in 0..5 {
            rail.apply(&mut folded, RailAction::Narrower);
        }
        assert_eq!((rail.painted(folded), folded), (200.0, false));
        rail.width = 200.0;
        rail.apply(&mut folded, RailAction::Narrower);
        assert!(folded && rail.folds == 1);
        rail.apply(&mut folded, RailAction::Narrower);
        assert!(folded);
        rail.apply(&mut folded, RailAction::Wider);
        assert_eq!((rail.painted(folded), rail.folds), (200.0, 2));
    }

    #[test]
    fn odd_widths_fall_back() {
        assert_eq!(clamp_rail_width(f32::NAN), 200.0);
        assert_eq!(clamp_rail_width(10.0), 200.0);
        assert_eq!(clamp_rail_width(900.0), 240.0);
        assert_eq!(
            [80.0, 140.0, 200.0, 240.0, f32::NAN].map(rail_progress),
            [0.0, 0.5, 1.0, 1.0, 0.0]
        );
    }
}
