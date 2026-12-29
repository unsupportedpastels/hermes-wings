//! The tab drag uses one measured rectangle for both its preview and its commit.
use super::*;
use crate::split_layout::Edge;
use std::cell::RefCell;

#[derive(Clone, Debug, PartialEq)]
pub struct GroupDrop {
    pub epoch: u64,
    pub front: u64,
    pub edge: Option<Edge>,
    pub before: Option<String>,
    pub source: Vec<(String, u64)>,
    /// A first split also guards the flat strip's connection and bindings.
    pub initial: Option<Vec<(u128, u64)>>,
}

#[derive(Default)]
pub struct Zones(Rc<RefCell<Vec<Zone>>>);

pub(super) type Origin = (u64, Vec<(String, u64)>);
pub(super) type WeakZones = std::rc::Weak<RefCell<Vec<Zone>>>;

pub(super) struct Zone {
    epoch: u64,
    front: u64,
    bounds: crate::split_frame::SplitArea,
    ids: Vec<(String, u64)>,
    strip: Places,
}

impl Zones {
    pub fn begin(&self, window: WindowId, cx: &mut App) {
        self.0.borrow_mut().clear();
        cx.default_global::<TabDrags>()
            .zones
            .insert(window, Rc::downgrade(&self.0));
    }

    pub fn add(
        &self,
        epoch: u64,
        front: u64,
        ids: Vec<(String, u64)>,
    ) -> crate::split_frame::SplitArea {
        let bounds = crate::split_frame::SplitArea::default();
        self.0.borrow_mut().push(Zone {
            epoch,
            front,
            bounds: bounds.clone(),
            ids,
            strip: Places::default(),
        });
        bounds
    }
}

pub(super) fn radial(rect: Bounds<Pixels>, at: Point<Pixels>) -> Option<Edge> {
    let dx = 2. * design(at.x - rect.left()) / design(rect.size.width).max(1.) - 1.;
    let dy = 2. * design(at.y - rect.top()) / design(rect.size.height).max(1.) - 1.;
    if dx.hypot(dy) < 0.62 {
        None
    } else if dx.abs() >= dy.abs() {
        Some(if dx < 0. { Edge::Left } else { Edge::Right })
    } else {
        Some(if dy < 0. { Edge::Top } else { Edge::Bottom })
    }
}

pub(super) fn strip(
    window: WindowId,
    tabs: &[(String, bool)],
    scroll: &ScrollHandle,
    cx: &App,
) -> bool {
    let Some(zones) = get(window, cx) else {
        return false;
    };
    let mut zones = zones.borrow_mut();
    let Some(zone) = zones.iter_mut().find(|z| {
        tabs.first()
            .is_some_and(|(id, _)| z.ids.iter().any(|(s, _)| s == id))
    }) else {
        return false;
    };
    zone.strip.scroll = scroll.clone();
    zone.strip.tabs = tabs.to_vec();
    true
}

pub(super) fn get(window: WindowId, cx: &App) -> Option<Rc<RefCell<Vec<Zone>>>> {
    cx.try_global::<TabDrags>()?.zones.get(&window)?.upgrade()
}

pub(super) fn identify(window: WindowId, ids: &[String], cx: &App) -> Option<Origin> {
    let zones = get(window, cx)?;
    let zones = zones.borrow();
    let zone = zones
        .iter()
        .find(|z| ids.iter().all(|id| z.ids.iter().any(|(s, _)| id == s)))?;
    let source = ids
        .iter()
        .filter_map(|id| zone.ids.iter().find(|(k, _)| id == k).cloned())
        .collect();
    Some((zone.epoch, source))
}

pub(super) fn target(zones: &[Zone], at: Point<Pixels>, held: &Held) -> Option<TabDrop> {
    let (epoch, source) = held.group.as_ref()?;
    let zone = zones
        .iter()
        .find(|z| z.epoch == *epoch && z.bounds.get().is_some_and(|b| b.contains(&at)))?;
    if zone.ids.iter().all(|t| source.contains(t)) {
        return None;
    }
    let strip = zone.strip.over_strip(at);
    let before = strip
        .then(|| slot_before(&zone.strip.slots(), design(at.x), &held.ids, held.pinned))
        .flatten();
    let edge = if strip {
        None
    } else {
        radial(zone.bounds.get()?, at)
    };
    Some(TabDrop::Group(GroupDrop {
        epoch: *epoch,
        front: zone.front,
        edge,
        before,
        source: source.clone(),
        initial: None,
    }))
}

pub fn preview(window: WindowId, front: u64, cx: &App) -> Option<Edge> {
    let h = held(cx)?;
    let TabDrop::Group(drop) = h.target.as_ref()? else {
        return None;
    };
    (h.source == window && drop.front == front)
        .then_some(drop.edge)
        .flatten()
}
