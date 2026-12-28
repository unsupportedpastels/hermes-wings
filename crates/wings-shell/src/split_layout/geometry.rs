//! Sizes on screen: smallest widths, where each pane goes, and moving a seam.

use std::rc::Rc;

use super::SplitLayout;
use super::tree::{Axis, Node, Pane, PaneId, Split, SplitId, Tab};

/// Smallest width of a pane with a chat in its strip (`20rem`).
pub const CHAT_MIN_WIDTH: f64 = 320.0;
/// Smallest width of the pane with the main tab, as a part of the window (`22vw`).
pub const MAIN_MIN_WIDTH_SHARE: f64 = 0.22;
/// No seam makes a pane smaller than this in either direction.
pub const PANE_FLOOR: f64 = 80.0;
/// How far an arrow key moves a seam.
pub const SEAM_STEP: f64 = 16.0;
/// How far an arrow key moves a seam with Shift.
pub const SEAM_STEP_LARGE: f64 = 64.0;

/// A size kept above zero so that a pane never disappears.
const MIN_WEIGHT: f64 = 0.01;

/// A rectangle in logical pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Area {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Area {
    pub const fn new(x: f64, y: f64, width: f64, height: f64) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    const fn along(&self, axis: Axis) -> f64 {
        match axis {
            Axis::Row => self.width,
            Axis::Column => self.height,
        }
    }

    fn slice(&self, axis: Axis, offset: f64, length: f64) -> Self {
        match axis {
            Axis::Row => Self::new(self.x + offset, self.y, length, self.height),
            Axis::Column => Self::new(self.x, self.y + offset, self.width, length),
        }
    }
}

/// The border between a split's child `index` and the next one.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Seam {
    pub split: SplitId,
    pub index: usize,
    /// Direction the seam moves in.
    pub axis: Axis,
    /// The border itself, without thickness.
    pub line: Area,
}

/// Where everything goes for one window size.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Arrangement {
    /// In reading order.
    pub panes: Vec<(PaneId, Area)>,
    pub seams: Vec<Seam>,
}

/// A key press on a focused seam.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeamKey {
    /// Toward the start; `large` with Shift.
    Back { large: bool },
    /// Toward the end; `large` with Shift.
    Forward { large: bool },
    /// The leading side as small as it gets.
    Home,
    /// The leading side as large as it gets.
    End,
}

impl SeamKey {
    pub(crate) fn shift(self) -> f64 {
        let step = |large| if large { SEAM_STEP_LARGE } else { SEAM_STEP };
        match self {
            Self::Back { large } => -step(large),
            Self::Forward { large } => step(large),
            Self::Home => f64::MIN,
            Self::End => f64::MAX,
        }
    }
}

fn pane_min(pane: &Pane, window_width: f64) -> f64 {
    // Tabs behind the front one count too, so switching tabs never changes sizes.
    let widths = pane.tabs.iter().map(|tab| match tab {
        Tab::Main => window_width * MAIN_MIN_WIDTH_SHARE,
        Tab::Chat(_) => CHAT_MIN_WIDTH,
    });
    widths.fold(0.0, f64::max)
}

fn min_width(node: &Node, window_width: f64) -> f64 {
    match node {
        Node::Pane(pane) => pane_min(pane, window_width),
        Node::Split(split) => {
            let widths = split.children.iter().map(|c| min_width(c, window_width));
            match split.axis {
                Axis::Row => widths.sum(),
                Axis::Column => widths.fold(0.0, f64::max),
            }
        }
    }
}

fn minimums(split: &Split, window_width: f64) -> Vec<f64> {
    let min = |child| match split.axis {
        Axis::Row => min_width(child, window_width),
        Axis::Column => 0.0,
    };
    split.children.iter().map(min).collect()
}

/// Divides `total` by weight, giving no child less than its minimum. When the minimums do not
/// fit together, every child shrinks by the same factor, so nothing is cut off.
fn divide(total: f64, weights: &[f64], mins: &[f64]) -> Vec<f64> {
    let needed: f64 = mins.iter().sum();
    if needed >= total && needed > 0.0 {
        return mins.iter().map(|min| min * total / needed).collect();
    }
    let mut held = vec![false; weights.len()];
    loop {
        let pairs = || held.iter().zip(weights.iter().zip(mins));
        let free: f64 = pairs().filter(|(h, _)| !**h).map(|(_, (w, _))| w).sum();
        let taken: f64 = pairs().filter(|(h, _)| **h).map(|(_, (_, m))| m).sum();
        let sizes: Vec<f64> = pairs()
            .map(|(h, (w, min))| if *h { *min } else { (total - taken) * w / free })
            .collect();
        let mut settled = true;
        for ((held, size), min) in held.iter_mut().zip(&sizes).zip(mins) {
            if !*held && size < min {
                (*held, settled) = (true, false);
            }
        }
        if settled {
            return sizes;
        }
    }
}

/// Geometry shared by all the handles in one row or column. A drag retains this
/// snapshot so every preview starts at the press, not the last painted frame.
pub(crate) struct Tracks {
    sizes: Vec<f64>,
    floors: Vec<f64>,
    total: f64,
    per_weight: f64,
}

impl Tracks {
    fn new(split: &Split, area: Area, window_width: f64, weights: &[f64]) -> Self {
        let total = area.along(split.axis);
        let mut floors = minimums(split, window_width);
        let sizes = divide(total, weights, &floors);
        for min in &mut floors {
            *min = min.max(PANE_FLOOR);
        }
        Self {
            sizes,
            floors,
            total,
            per_weight: total / weights.iter().sum::<f64>(),
        }
    }

    /// The two tracks sharing a seam, before device-pixel snapping.
    pub(crate) fn neighbors(&self, seam: Seam) -> [Area; 2] {
        let before = self.sizes[seam.index];
        [
            seam.line.slice(seam.axis, -before, before),
            seam.line.slice(seam.axis, 0., self.sizes[seam.index + 1]),
        ]
    }

    pub(crate) fn leading_percent(&self, index: usize) -> f64 {
        (100.0 * self.sizes[index] / self.total).round()
    }

    pub(crate) fn even(&self) -> Vec<f64> {
        vec![1.0; self.sizes.len()]
    }

    /// The new weights and whether a second donor had to give up space.
    pub(crate) fn resized(
        &self,
        index: usize,
        shift: f64,
        cascade: bool,
    ) -> Option<(Vec<f64>, bool)> {
        if self.total <= 0.0 || index >= self.sizes.len() - 1 || shift.is_nan() || shift == 0.0 {
            return None;
        }
        let next = shifted(&self.sizes, &self.floors, index, shift, cascade);
        if next == self.sizes {
            return None;
        }
        let cascaded =
            next[..index] != self.sizes[..index] || next[index + 2..] != self.sizes[index + 2..];
        let weights = next
            .iter()
            .map(|size| (size / self.per_weight).max(MIN_WEIGHT))
            .collect();
        Some((weights, cascaded))
    }
}

fn place(
    node: &Node,
    area: Area,
    window_width: f64,
    preview: Option<(SplitId, &[f64])>,
    panes: &mut Vec<(PaneId, Area)>,
    on_seam: &mut impl FnMut(Seam, u64, &Rc<Tracks>),
) {
    let split = match node {
        Node::Pane(pane) => return panes.push((pane.id, area)),
        Node::Split(split) => split,
    };
    let weights = match preview {
        Some((id, weights)) if id == split.id => weights,
        _ => &split.weights,
    };
    let tracks = Rc::new(Tracks::new(split, area, window_width, weights));
    let mut offset = 0.0;
    for (index, (child, &size)) in split.children.iter().zip(&tracks.sizes).enumerate() {
        if index > 0 {
            on_seam(
                Seam {
                    split: split.id,
                    index: index - 1,
                    axis: split.axis,
                    line: area.slice(split.axis, offset, 0.0),
                },
                child.number(),
                &tracks,
            );
        }
        place(
            child,
            area.slice(split.axis, offset, size),
            window_width,
            preview,
            panes,
            on_seam,
        );
        offset += size;
    }
}

fn split_area(node: &Node, id: SplitId, area: Area, window_width: f64) -> Option<Area> {
    let Node::Split(split) = node else {
        return None;
    };
    if split.id == id {
        return Some(area);
    }
    let mins = minimums(split, window_width);
    let sizes = divide(area.along(split.axis), &split.weights, &mins);
    let mut offset = 0.0;
    split.children.iter().zip(sizes).find_map(|(child, size)| {
        let part = area.slice(split.axis, offset, size);
        offset += size;
        split_area(child, id, part, window_width)
    })
}

/// Moves the seam after child `index` by `shift`. The side it moves toward gives up space
/// down to its minimum, the nearest child first and then the ones behind it.
fn shifted(sizes: &[f64], mins: &[f64], index: usize, shift: f64, cascade: bool) -> Vec<f64> {
    let mut next = sizes.to_vec();
    let mut left = shift.abs();
    let mut take = |donor: usize| {
        if !cascade && donor != index && donor != index + 1 {
            return 0.0;
        }
        let given = left.min((sizes[donor] - mins[donor]).max(0.0));
        next[donor] -= given;
        left -= given;
        given
    };
    let forward = shift > 0.0;
    let gained: f64 = if forward {
        (index + 1..sizes.len()).map(&mut take).sum()
    } else {
        (0..=index).rev().map(&mut take).sum()
    };
    next[if forward { index } else { index + 1 }] += gained;
    next
}

impl SplitLayout {
    /// Places every pane and seam in `area`. `window_width` is the width of the whole window.
    pub fn arrange(&self, area: Area, window_width: f64) -> Arrangement {
        let mut seams = Vec::new();
        let panes = self.place_panes(area, window_width, None, |seam, _, _| seams.push(seam));
        Arrangement { panes, seams }
    }

    pub(crate) fn place_panes(
        &self,
        area: Area,
        window_width: f64,
        preview: Option<(SplitId, &[f64])>,
        mut on_seam: impl FnMut(Seam, u64, &Rc<Tracks>),
    ) -> Vec<(PaneId, Area)> {
        let mut panes = Vec::new();
        place(
            &self.root,
            area,
            window_width,
            preview,
            &mut panes,
            &mut on_seam,
        );
        panes
    }

    pub(crate) fn resize_split(&mut self, id: SplitId, weights: &[f64]) {
        self.root.set_weights(id, weights);
        self.revision = super::fresh_id();
    }

    /// Width the splits need so that every chat stays readable.
    pub fn min_width(&self, window_width: f64) -> f64 {
        min_width(&self.root, window_width)
    }

    /// Moves a seam by `shift` logical pixels from where [`Self::arrange`] puts it now. For a
    /// drag, call it on a copy of the layout from the start of the drag, with the whole
    /// distance. Returns `false` when nothing can move.
    pub fn move_seam(&mut self, seam: &Seam, shift: f64, area: Area, window_width: f64) -> bool {
        let Some(split) = self.root.split(seam.split) else {
            return false;
        };
        let Some(space) = split_area(&self.root, split.id, area, window_width) else {
            return false;
        };
        let tracks = Tracks::new(split, space, window_width, &split.weights);
        let Some((weights, _)) = tracks.resized(seam.index, shift, true) else {
            return false;
        };
        self.resize_split(seam.split, &weights);
        true
    }

    /// Moves a seam with a key press.
    pub fn key_seam(&mut self, seam: &Seam, key: SeamKey, area: Area, window_width: f64) -> bool {
        self.move_seam(seam, key.shift(), area, window_width)
    }

    /// Gives every child of the seam's split the same size, as a double click does.
    pub fn reset_seam(&mut self, seam: &Seam) {
        if let Some(split) = self.root.split(seam.split) {
            let even = vec![1.0; split.weights.len()];
            self.resize_split(seam.split, &even);
        }
    }
}
