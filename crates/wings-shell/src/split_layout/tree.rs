//! The tree of splits and panes, with the edits Hermes Desktop makes to it
//! (`components/pane-shell/tree/model.ts`). Every edit leaves the tree in canonical form.

/// Identity of a pane. It survives moves, resizes and closing other panes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PaneId(pub(super) u64);

impl PaneId {
    /// For element ids.
    pub fn number(self) -> u64 {
        self.0
    }
}

/// Identity of a split, for resizing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SplitId(pub(super) u64);

/// What a tab shows.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Tab {
    /// The window's main chat. This tab always exists; which chat it shows can change.
    Main,
    /// Another open chat, by its id.
    Chat(String),
}

impl Tab {
    /// A tab for the chat `id`.
    pub fn chat(id: impl Into<String>) -> Self {
        Self::Chat(id.into())
    }
}

/// Direction in which a split lays out its children.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Axis {
    /// Side by side.
    Row,
    /// Stacked.
    Column,
}

/// Side of a pane where a new pane opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edge {
    Left,
    Right,
    Top,
    Bottom,
}

impl Edge {
    pub(super) const fn axis(self) -> Axis {
        match self {
            Self::Left | Self::Right => Axis::Row,
            Self::Top | Self::Bottom => Axis::Column,
        }
    }

    const fn leads(self) -> bool {
        matches!(self, Self::Left | Self::Top)
    }
}

/// Where a tab goes, relative to a pane.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Place {
    /// Into the pane's tab strip, before the given tab or at the end.
    Strip { before: Option<Tab> },
    /// Into a new pane on that side.
    Edge(Edge),
}

impl Place {
    /// The end of the tab strip.
    pub const END: Self = Self::Strip { before: None };
}

/// A stack of tabs, one of them in front.
#[derive(Clone, Debug, PartialEq)]
pub struct Pane {
    pub(super) id: PaneId,
    pub(super) tabs: Vec<Tab>,
    pub(super) active: Tab,
}

impl Pane {
    pub fn id(&self) -> PaneId {
        self.id
    }

    pub fn tabs(&self) -> &[Tab] {
        &self.tabs
    }

    /// The tab in front.
    pub fn active(&self) -> &Tab {
        &self.active
    }

    pub(super) fn has(&self, tab: &Tab) -> bool {
        self.tabs.contains(tab)
    }
}

/// Children side by side or stacked, with their relative sizes.
#[derive(Clone, Debug, PartialEq)]
pub struct Split {
    pub(super) id: SplitId,
    pub(super) axis: Axis,
    pub(super) children: Vec<Node>,
    pub(super) weights: Vec<f64>,
}

impl Split {
    pub fn id(&self) -> SplitId {
        self.id
    }

    pub fn axis(&self) -> Axis {
        self.axis
    }

    pub fn children(&self) -> &[Node] {
        &self.children
    }

    pub fn weights(&self) -> &[f64] {
        &self.weights
    }
}

/// A split or a pane.
#[derive(Clone, Debug, PartialEq)]
pub enum Node {
    Split(Split),
    Pane(Pane),
}

/// Hands out ids for new panes and splits.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Ids(u64);

impl Ids {
    fn next(&mut self) -> u64 {
        self.0 += 1;
        self.0
    }

    pub(super) fn pane(&mut self, tabs: Vec<Tab>, active: Tab) -> Pane {
        let id = PaneId(self.next());
        Pane { id, tabs, active }
    }

    pub(super) fn split(&mut self, axis: Axis, children: Vec<Node>, weights: Vec<f64>) -> Split {
        Split {
            id: SplitId(self.next()),
            axis,
            children,
            weights,
        }
    }
}

impl Node {
    /// Both kinds of node draw from the same id sequence. A divider follows
    /// its trailing child, even when another child is inserted before it.
    pub(super) fn number(&self) -> u64 {
        match self {
            Self::Pane(pane) => pane.id.number(),
            Self::Split(split) => split.id.0,
        }
    }

    fn collect<'a>(&'a self, out: &mut Vec<&'a Pane>) {
        match self {
            Self::Pane(pane) => out.push(pane),
            Self::Split(split) => split.children.iter().for_each(|c| c.collect(out)),
        }
    }

    /// Every pane, a row from left to right and a column from top to bottom.
    pub fn panes(&self) -> Vec<&Pane> {
        let mut out = Vec::new();
        self.collect(&mut out);
        out
    }

    pub(super) fn pane(&self, id: PaneId) -> Option<&Pane> {
        self.panes().into_iter().find(|pane| pane.id == id)
    }

    pub(super) fn pane_of(&self, tab: &Tab) -> Option<&Pane> {
        self.panes().into_iter().find(|pane| pane.has(tab))
    }

    pub(super) fn split(&self, id: SplitId) -> Option<&Split> {
        let Self::Split(split) = self else {
            return None;
        };
        if split.id == id {
            return Some(split);
        }
        split.children.iter().find_map(|child| child.split(id))
    }

    /// The split that directly holds `pane`, and the pane's index in it.
    pub(super) fn parent_of(&self, pane: PaneId) -> Option<(&Split, usize)> {
        let Self::Split(split) = self else {
            return None;
        };
        let here = split
            .children
            .iter()
            .position(|child| matches!(child, Self::Pane(p) if p.id == pane));
        match here {
            Some(at) => Some((split, at)),
            None => split.children.iter().find_map(|c| c.parent_of(pane)),
        }
    }

    /// The pane in the top left corner, or in the top right one. The top child of a column
    /// reaches both corners.
    pub(super) fn corner(&self, right: bool) -> &Pane {
        match self {
            Self::Pane(pane) => pane,
            Self::Split(split) if right && split.axis == Axis::Row => {
                split.children[split.children.len() - 1].corner(right)
            }
            Self::Split(split) => split.children[0].corner(right),
        }
    }

    fn each_pane(&mut self, f: &mut impl FnMut(&mut Pane)) {
        match self {
            Self::Pane(pane) => f(pane),
            Self::Split(split) => split.children.iter_mut().for_each(|c| c.each_pane(f)),
        }
    }

    pub(super) fn set_active(&mut self, id: PaneId, tab: &Tab) {
        self.each_pane(&mut |pane| {
            if pane.id == id && pane.has(tab) {
                pane.active = tab.clone();
            }
        });
    }

    pub(super) fn rename(&mut self, old: &Tab, new: &Tab) {
        self.each_pane(&mut |pane| {
            for tab in pane.tabs.iter_mut().chain([&mut pane.active]) {
                if tab == old {
                    *tab = new.clone();
                }
            }
        });
    }

    pub(super) fn set_weights(&mut self, id: SplitId, weights: &[f64]) {
        if let Self::Split(split) = self {
            if split.id == id && split.weights.len() == weights.len() {
                split.weights = weights.to_vec();
            } else {
                for child in &mut split.children {
                    child.set_weights(id, weights);
                }
            }
        }
    }

    /// Canonical form: no empty panes, no split with one child, no row directly in a row or
    /// column directly in a column. `None` when nothing is left.
    pub(super) fn normalize(self) -> Option<Self> {
        let mut split = match self {
            Self::Pane(mut pane) => {
                let first = pane.tabs.first()?.clone();
                if !pane.has(&pane.active) {
                    pane.active = first;
                }
                return Some(Self::Pane(pane));
            }
            Self::Split(split) => split,
        };
        let (mut children, mut weights) = (Vec::new(), Vec::new());
        for (child, weight) in split.children.into_iter().zip(split.weights) {
            match child.normalize() {
                Some(Self::Split(inner)) if inner.axis == split.axis => {
                    let total: f64 = inner.weights.iter().sum();
                    weights.extend(inner.weights.iter().map(|w| weight * (w / total)));
                    children.extend(inner.children);
                }
                Some(kept) => {
                    children.push(kept);
                    weights.push(weight);
                }
                None => {}
            }
        }
        if children.len() < 2 {
            return children.pop();
        }
        (split.children, split.weights) = (children, weights);
        Some(Self::Split(split))
    }

    /// Takes `tab` out. When it was in front, the tab that fills its slot comes to the front.
    pub(super) fn without(mut self, tab: &Tab) -> Option<Self> {
        self.each_pane(&mut |pane| {
            let Some(at) = pane.tabs.iter().position(|t| t == tab) else {
                return;
            };
            pane.tabs.remove(at);
            if pane.active == *tab
                && let Some(next) = pane.tabs.get(at).or(pane.tabs.last())
            {
                pane.active = next.clone();
            }
        });
        self.normalize()
    }

    fn put(self, at: &Insert<'_>, ids: &mut Ids) -> Self {
        match self {
            Self::Split(mut split) => {
                let children = split.children.into_iter();
                split.children = children.map(|child| child.put(at, ids)).collect();
                Self::Split(split)
            }
            Self::Pane(pane) if pane.id != at.pane => Self::Pane(pane),
            Self::Pane(mut pane) => match at.place {
                Place::Strip { before } => {
                    let slot = before
                        .as_ref()
                        .and_then(|b| pane.tabs.iter().position(|t| t == b))
                        .unwrap_or(pane.tabs.len());
                    pane.tabs.insert(slot, at.tab.clone());
                    if at.front {
                        pane.active = at.tab.clone();
                    }
                    Self::Pane(pane)
                }
                Place::Edge(edge) => {
                    let added = Self::Pane(ids.pane(vec![at.tab.clone()], at.tab.clone()));
                    let mut children = vec![Self::Pane(pane), added];
                    let mut weights = vec![1.0 - at.share, at.share];
                    if edge.leads() {
                        children.reverse();
                        weights.reverse();
                    }
                    Self::Split(ids.split(edge.axis(), children, weights))
                }
            },
        }
    }

    pub(super) fn with(self, at: &Insert<'_>, ids: &mut Ids) -> Option<Self> {
        self.put(at, ids).normalize()
    }

    /// Whether both trees look the same on screen, whatever their ids and sizes.
    fn looks_like(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Pane(a), Self::Pane(b)) => a.tabs == b.tabs,
            (Self::Split(a), Self::Split(b)) => {
                a.axis == b.axis
                    && a.children.len() == b.children.len()
                    && a.children
                        .iter()
                        .zip(&b.children)
                        .all(|(a, b)| a.looks_like(b))
            }
            _ => false,
        }
    }

    /// Moves `tabs` together, in order: the first lands at `place`, the others follow it, and
    /// `front` comes to the front. `None` when the move would change nothing on screen.
    pub(super) fn moved(
        &self,
        tabs: &[Tab],
        pane: PaneId,
        place: &Place,
        front: &Tab,
        ids: &mut Ids,
    ) -> Option<Self> {
        let lead = tabs.first()?;
        let mut next = self.clone();
        for tab in tabs {
            next = next.without(tab)?;
        }
        next.pane(pane)?;
        let first = Insert {
            tab: lead,
            pane,
            place,
            front: true,
            share: 0.5,
        };
        next = next.with(&first, ids)?;
        let slot = match place {
            Place::Strip { .. } => place.clone(),
            Place::Edge(_) => Place::END,
        };
        for tab in &tabs[1..] {
            let follow = Insert {
                tab,
                pane: next.pane_of(lead)?.id,
                place: &slot,
                front: false,
                share: 0.5,
            };
            next = next.with(&follow, ids)?;
        }
        let landed = next.pane_of(lead)?.id;
        next.set_active(landed, front);
        (!next.looks_like(self)).then_some(next)
    }
}

impl super::SplitLayout {
    /// Moves an existing strip selection as one block. The first member is
    /// the tab that should be visible at the destination.
    pub fn place_block(&mut self, tabs: &[Tab], to: PaneId, place: &Place) -> bool {
        let Some(front) = tabs.first() else {
            return false;
        };
        let Some(source) = self.root.pane_of(front) else {
            return false;
        };
        if tabs
            .iter()
            .enumerate()
            .any(|(i, t)| !source.has(t) || tabs[..i].contains(t))
        {
            return false;
        }
        if let Place::Strip { before: Some(b) } = place
            && (tabs.contains(b) || !self.pane(to).is_some_and(|p| p.has(b)))
        {
            return false;
        }
        if !self.move_tabs(tabs, to, place, front) {
            return false;
        }
        let Some(landed) = self.root.pane_of(front).map(Pane::id) else {
            return false;
        };
        self.focus(landed);
        self.dock_as_stack(landed);
        true
    }
}

/// One tab to add.
pub(super) struct Insert<'a> {
    pub(super) tab: &'a Tab,
    pub(super) pane: PaneId,
    pub(super) place: &'a Place,
    /// Bring the tab to the front of an existing strip.
    pub(super) front: bool,
    /// Part of the divided pane a new pane takes.
    pub(super) share: f64,
}
