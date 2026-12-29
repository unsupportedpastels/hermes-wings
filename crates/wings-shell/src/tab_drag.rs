//! One tab drag at a time: what is held, where it would land, and the places that take it.
//!
//! Nothing moves before the release. Each window tells where its strip and its chat are; the
//! window the press began in follows the pointer, also outside its own edges.

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;
use wings_ui::scale::{design, px};

use gpui::{
    App, Bounds, Global, IntoElement, ParentElement, Pixels, Point, ScrollHandle, SharedString,
    Styled, Subscription, Window, WindowId, canvas, div, point,
};
use wings_tokens::generated::font_size;
use wings_ui::Theme;

use crate::model::{ShellAction, ShellActionHandler, TabDrop};

/// Travel before a press becomes a drag (`drag-session.ts`, `DRAG_THRESHOLD_PX`).
pub(crate) const THRESHOLD: f32 = 8.0;
/// How far the pointer may leave a strip and still aim at it (`TEAR_OFF_SLACK_PX`).
const SLACK: f32 = 18.0;
const GHOST_OFFSET: (f32, f32) = (14.0, 12.0);
const GHOST_MAX_WIDTH: f32 = 256.0;
const GHOST_OPACITY: f32 = 0.6;
/// Dragged tabs dim to this where they are.
pub(crate) const HELD_OPACITY: f32 = 0.45;

/// One tab as a drop sees it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Slot {
    pub(crate) id: String,
    pub(crate) pinned: bool,
    pub(crate) left: f32,
    pub(crate) right: f32,
}

/// The tab that dropped tabs land in front of. Pinned tabs stay in front of the others.
pub(crate) fn slot_before(
    slots: &[Slot],
    x: f32,
    moving: &[String],
    pinned: bool,
) -> Option<String> {
    let free = |s: &&Slot| !moving.contains(&s.id);
    let mut same = slots.iter().filter(free).filter(|s| s.pinned == pinned);
    let hit = same.find(|s| x < (s.left + s.right) / 2.0);
    let next = || slots.iter().filter(free).find(|s| pinned && !s.pinned);
    hit.or_else(next).map(|s| s.id.clone())
}

#[derive(Clone, Default)]
struct Places {
    /// Tab ids with their pinned state, in the order of the strip's children.
    tabs: Vec<(String, bool)>,
    scroll: ScrollHandle,
    chat: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// The `+N` button.
    chip: Option<Bounds<Pixels>>,
}

impl Places {
    fn slots(&self) -> Vec<Slot> {
        let dx = self.scroll.offset().x;
        let tabs = self.tabs.iter().enumerate();
        tabs.filter_map(|(at, (id, pinned))| {
            let bounds = self.scroll.bounds_for_item(at)?;
            Some(Slot {
                id: id.clone(),
                pinned: *pinned,
                left: design(bounds.left() + dx),
                right: design(bounds.right() + dx),
            })
        })
        .collect()
    }

    fn over_strip(&self, at: Point<Pixels>) -> bool {
        let strip = self.scroll.bounds();
        !strip.is_empty() && strip.dilate(px(SLACK)).contains(&at)
    }
}

mod zone;
pub use zone::{GroupDrop, Zones, preview, radial};
use zone::{Origin, WeakZones};

type FlatSource = Rc<dyn Fn(&[String], &App) -> Option<GroupDrop>>;

/// Take the source identity only when the press becomes a drag. Idle chat
/// frames never copy the strip or build a tree.
pub fn watch_flat(
    window: WindowId,
    cx: &mut App,
    source: impl Fn(&[String], &App) -> Option<GroupDrop> + 'static,
) {
    let entry = cx.default_global::<TabDrags>().flat.entry(window);
    entry.or_insert_with(|| Rc::new(source));
}

struct Held {
    initial: Option<GroupDrop>,
    group: Option<Origin>,
    source: WindowId,
    ids: Vec<String>,
    pinned: bool,
    /// The dragged tab holds a chat that can be linked to.
    link: bool,
    label: SharedString,
    at: Point<Pixels>,
    target: Option<TabDrop>,
    _escape: Subscription,
}

#[derive(Default)]
struct TabDrags {
    places: HashMap<WindowId, Places>,
    flat: HashMap<WindowId, FlatSource>,
    zones: HashMap<WindowId, WeakZones>,
    held: Option<Held>,
}

impl Global for TabDrags {}

/// What a tab press would drag.
#[derive(Clone, Debug)]
pub(crate) struct Load {
    pub(crate) ids: Vec<String>,
    pub(crate) pinned: bool,
    pub(crate) link: bool,
    pub(crate) label: SharedString,
}

pub(crate) fn note_strip(
    window: WindowId,
    tabs: Vec<(String, bool)>,
    scroll: &ScrollHandle,
    cx: &mut App,
) {
    if zone::strip(window, &tabs, scroll, cx) {
        return;
    }
    let places = cx.default_global::<TabDrags>().places.entry(window);
    let places = places.or_default();
    (places.tabs, places.scroll) = (tabs, scroll.clone());
}

/// Notes where the `+N` button is, for the list that opens under it.
pub(crate) fn note_chip(window: WindowId, bounds: Option<Bounds<Pixels>>, cx: &mut App) {
    let places = cx.default_global::<TabDrags>().places.entry(window);
    places.or_default().chip = bounds;
}

pub(crate) fn chip(window: WindowId, cx: &App) -> Option<Bounds<Pixels>> {
    cx.try_global::<TabDrags>()?.places.get(&window)?.chip
}

/// Marks the chat area of a window as a place to drop a tab on.
pub fn chat_target() -> impl IntoElement {
    canvas(
        |bounds, window, cx| {
            let drags = cx.default_global::<TabDrags>();
            let places = drags.places.entry(window.window_handle().window_id());
            places.or_default().chat.set(Some(bounds));
        },
        |_, (), _, _| {},
    )
    .size_full()
}

/// Whether letting go now would link the dragged chat here.
pub fn over_chat(window: WindowId, cx: &App) -> bool {
    let held = cx.try_global::<TabDrags>().and_then(|d| d.held.as_ref());
    held.is_some_and(|h| h.source == window && h.target == Some(TabDrop::Chat))
}

/// Drops what is known of a closed window.
pub fn forget(window: WindowId, cx: &mut App) {
    if cx.has_global::<TabDrags>() {
        let drags = cx.global_mut::<TabDrags>();
        drags.places.remove(&window);
        drags.zones.remove(&window);
        drags.flat.remove(&window);
        if drags.held.as_ref().is_some_and(|h| h.source == window) {
            drags.held = None;
        }
    }
}

fn held(cx: &App) -> Option<&Held> {
    cx.try_global::<TabDrags>()?.held.as_ref()
}

/// The dragged tabs of this window.
pub(crate) fn dragged(window: WindowId, cx: &App) -> &[String] {
    held(cx)
        .filter(|h| h.source == window)
        .map_or(&[], |h| &h.ids)
}

pub(crate) fn is_dragging(window: WindowId, cx: &App) -> bool {
    held(cx).is_some_and(|h| h.source == window)
}

pub(crate) fn has_target(cx: &App) -> bool {
    held(cx).is_some_and(|h| h.target.is_some())
}

/// Where this window's strip shows the insertion mark: the tab it stands in front of, or
/// `Some(None)` behind the last one.
pub(crate) fn mark(window: WindowId, cx: &App) -> Option<Option<String>> {
    let held = held(cx)?;
    match held.target.as_ref()? {
        TabDrop::Here { before } if held.source == window => Some(before.clone()),
        TabDrop::Window { window: to, before } if *to == window => Some(before.clone()),
        _ => None,
    }
}

pub(crate) fn start(load: Load, at: Point<Pixels>, window: &mut Window, cx: &mut App) {
    // While tabs are held, Escape belongs to the drag alone.
    let escape = cx.intercept_keystrokes(|event, _, cx| {
        if event.keystroke.key == "escape" && end(cx) {
            cx.stop_propagation();
        }
    });
    let group = zone::identify(window.window_handle().window_id(), &load.ids, cx);
    let initial = if group.is_none() {
        cx.try_global::<TabDrags>()
            .and_then(|d| d.flat.get(&window.window_handle().window_id()))
            .and_then(|get| get(&load.ids, cx))
    } else {
        None
    };
    cx.default_global::<TabDrags>().held = Some(Held {
        initial,
        group,
        source: window.window_handle().window_id(),
        ids: load.ids,
        pinned: load.pinned,
        link: load.link,
        label: load.label,
        at,
        target: None,
        _escape: escape,
    });
    follow(at, window, cx);
}

/// Ends the drag without moving anything. `false` when none was going on.
pub(crate) fn end(cx: &mut App) -> bool {
    let Some(held) = take(cx) else {
        return false;
    };
    // The subscription is running right now when Escape ends the drag.
    cx.defer(move |_| drop(held));
    true
}

fn take(cx: &mut App) -> Option<Held> {
    if !cx.has_global::<TabDrags>() {
        return None;
    }
    let held = cx.global_mut::<TabDrags>().held.take()?;
    cx.refresh_windows();
    Some(held)
}

/// The places of windows on a Wayland desktop are unknown to their app.
fn screen_known() -> bool {
    #[cfg(target_os = "linux")]
    return gpui::guess_compositor() != "Wayland";
    #[cfg(not(target_os = "linux"))]
    true
}

/// Moves the held tabs with the pointer and finds where they would land.
pub(crate) fn follow(at: Point<Pixels>, window: &mut Window, cx: &mut App) {
    let id = window.window_handle().window_id();
    let Some(drags) = cx.try_global::<TabDrags>() else {
        return;
    };
    let Some(held) = drags.held.as_ref().filter(|h| h.source == id) else {
        return;
    };
    let places = drags.places.get(&id).cloned().unwrap_or_default();
    let all = places.tabs.iter().all(|(id, _)| held.ids.contains(id));
    let (ids, pinned, link) = (
        held.ids.clone(),
        held.pinned,
        held.link && held.ids.len() == 1,
    );
    let own = Bounds::new(Point::default(), window.viewport_size());
    let target = if held.group.is_some() && own.contains(&at) {
        zone::get(id, cx).and_then(|zones| zone::target(&zones.borrow(), at, held))
    } else if places.over_strip(at) {
        // Moving every tab of a strip inside it changes nothing.
        (!all).then(|| TabDrop::Here {
            before: slot_before(&places.slots(), design(at.x), &ids, pinned),
        })
    } else if own.contains(&at) {
        let chat = places.chat.get().filter(|b| b.contains(&at));
        if let (Some(rect), Some(initial)) = (chat, &held.initial)
            && let Some(edge) = zone::radial(rect, at)
        {
            Some(TabDrop::Group(GroupDrop {
                edge: Some(edge),
                ..initial.clone()
            }))
        } else {
            (chat.is_some() && link).then_some(TabDrop::Chat)
        }
    } else if screen_known() {
        let screen = window.bounds().origin + at;
        match other_window(id, screen, cx) {
            Some((other, local)) => {
                let drags = cx.global::<TabDrags>();
                let places = drags.places.get(&other).filter(|p| p.over_strip(local));
                places.map(|p| TabDrop::Window {
                    window: other,
                    before: slot_before(&p.slots(), design(local.x), &ids, pinned),
                })
            }
            None if all => None,
            None => Some(TabDrop::Outside(Some((screen.x.into(), screen.y.into())))),
        }
    } else {
        (!all).then_some(TabDrop::Outside(None))
    };
    let before = {
        let held = cx.global_mut::<TabDrags>().held.as_mut();
        held.map(|held| {
            held.at = at;
            std::mem::replace(&mut held.target, target.clone())
        })
    };
    window.refresh();
    let shown_in = |drop: &Option<TabDrop>| match drop {
        Some(TabDrop::Window { window, .. }) => Some(*window),
        _ => None,
    };
    let before = before.flatten();
    if before != target {
        for other in [shown_in(&before), shown_in(&target)].into_iter().flatten() {
            refresh(other, cx);
        }
    }
}

fn refresh(window: WindowId, cx: &mut App) {
    let handle = cx.windows().into_iter().find(|w| w.window_id() == window);
    if let Some(handle) = handle {
        let _ = handle.update(cx, |_, window, _| window.refresh());
    }
}

/// The frontmost other window with a strip at `screen`, and the same point inside it.
fn other_window(
    own: WindowId,
    screen: Point<Pixels>,
    cx: &mut App,
) -> Option<(WindowId, Point<Pixels>)> {
    let windows = cx.window_stack().unwrap_or_else(|| cx.windows());
    windows.into_iter().find_map(|handle| {
        let id = handle.window_id();
        if id == own || !cx.global::<TabDrags>().places.contains_key(&id) {
            return None;
        }
        let bounds = handle.update(cx, |_, window, _| window.bounds()).ok()?;
        bounds
            .contains(&screen)
            .then(|| (id, screen - bounds.origin))
    })
}

/// Lets go of the tabs.
pub(crate) fn release(
    at: Point<Pixels>,
    on_action: &ShellActionHandler,
    window: &mut Window,
    cx: &mut App,
) {
    follow(at, window, cx);
    if let Some(held) = take(cx)
        && let Some(to) = held.target
    {
        on_action(ShellAction::DropTabs { ids: held.ids, to }, window, cx);
    }
}

/// The chip that trails the pointer, with its place in the window.
pub(crate) fn ghost(window: WindowId, theme: &Theme, cx: &App) -> Option<(Point<Pixels>, Ghost)> {
    let held = held(cx).filter(|h| h.source == window)?;
    let at = held.at + point(px(GHOST_OFFSET.0), px(GHOST_OFFSET.1));
    let (label, theme) = (held.label.clone(), *theme);
    Some((at, Ghost { label, theme }))
}

/// `lib/drag-ghost.ts`: flat and dimmed, like the tab it stands for.
pub(crate) struct Ghost {
    label: SharedString,
    theme: Theme,
}

impl Ghost {
    pub(crate) fn surface(self) -> gpui::Div {
        div()
            .max_w(px(GHOST_MAX_WIDTH))
            .px(px(10.0))
            .py(px(4.0))
            .opacity(GHOST_OPACITY)
            .bg(self.theme.canvas())
            .font_family(wings_ui::faces::body())
            .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
            .font_weight(Theme::weight_regular())
            .text_color(self.theme.text_primary())
            .child(div().truncate().child(wings_ui::one_line(self.label)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_drop_lands_beside_tabs_of_its_own_kind() {
        let slot = |id: &str, pinned, left: f32| Slot {
            id: id.into(),
            pinned,
            left,
            right: left + 100.0,
        };
        let slots = [
            slot("p", true, 0.0),
            slot("a", false, 100.0),
            slot("b", false, 200.0),
            slot("c", false, 300.0),
        ];
        let at = |x, moving: &[&str], pinned| {
            let moving: Vec<String> = moving.iter().map(|s| (*s).to_owned()).collect();
            slot_before(&slots, x, &moving, pinned)
        };
        assert_eq!(at(140.0, &["c"], false).as_deref(), Some("a"));
        assert_eq!(at(160.0, &["c"], false).as_deref(), Some("b"));
        // The dragged tab is no landmark for itself.
        assert_eq!(at(140.0, &["a"], false).as_deref(), Some("b"));
        assert_eq!(at(900.0, &["a"], false), None);
        // Before a pinned tab means before the first free one, and the other way round.
        assert_eq!(at(5.0, &["c"], false).as_deref(), Some("a"));
        assert_eq!(at(350.0, &["p"], true).as_deref(), Some("a"));
        assert_eq!(at(120.0, &["b", "c"], false).as_deref(), Some("a"));
    }
}
