//! Shared keyboard navigation for floating menus and submenus.
//!
//! Mirrors Radix `DropdownMenu` / `ContextMenu` (`apps/desktop/src/components/ui/menu.ts`,
//! `dropdown-menu.tsx`, `context-menu.tsx`): `ArrowDown`, `ArrowUp` (wrapping), `Home`,
//! `End`, `Enter`, `Space`, `ArrowRight` (open submenu), `ArrowLeft` (close submenu), and
//! single-character / timed prefix typeahead. Disabled items are skipped; headings and
//! separators are omitted. When the active row moves inside a registered scroll container,
//! prepaint scrolls it into view.

use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, BorrowAppContext, Bounds, Empty, FocusHandle, Global, InteractiveElement,
    IntoElement, KeyDownEvent, Modifiers, ParentElement, Pixels, RenderOnce, ScrollHandle,
    SharedString, StatefulInteractiveElement, Styled, Window, WindowId, div, point,
    prelude::FluentBuilder,
};
use wings_tokens::generated::radius;

use crate::scale::{design, px};

/// Radix `Menu` resets its typeahead search buffer after 1 second of inactivity.
const TYPEAHEAD_RESET: Duration = Duration::from_millis(1000);

/// Callback invoked when a menu entry is activated or a submenu opens/closes.
pub type NavCallback = Rc<dyn Fn(&mut Window, &mut App)>;

/// Wraps an `Rc`-backed action handler using [`std::rc::Weak`] so attaching keyboard
/// navigation does not bump `Rc::strong_count` (the sibling `on_click` handler retains the
/// strong `Rc` while the menu is mounted).
pub fn weak_action<A, F>(handler: &Rc<F>, action: A) -> impl Fn(&mut Window, &mut App) + 'static
where
    A: Clone + 'static,
    F: ?Sized + Fn(A, &mut Window, &mut App) + 'static,
{
    let weak = Rc::downgrade(handler);
    move |window, cx| {
        if let Some(h) = weak.upgrade() {
            h(action.clone(), window, cx);
        }
    }
}

/// Timed typeahead buffer shared across keyboard-navigable menus.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Typeahead {
    buffer: String,
    last_at: Option<Instant>,
}

impl Typeahead {
    /// Clears the accumulated prefix.
    pub fn clear(&mut self) {
        self.buffer.clear();
        self.last_at = None;
    }

    /// Appends `ch` (resetting if expired) and returns the next matching enabled row.
    pub fn push<F>(
        &mut self,
        ch: char,
        len: usize,
        cursor: Option<usize>,
        now: Instant,
        mut item: F,
    ) -> Option<usize>
    where
        F: FnMut(usize) -> (bool, String),
    {
        if len == 0 {
            return None;
        }
        let expired = self
            .last_at
            .is_none_or(|prev| now.saturating_duration_since(prev) >= TYPEAHEAD_RESET);
        if expired {
            self.buffer.clear();
        }
        self.last_at = Some(now);
        for lower in ch.to_lowercase() {
            self.buffer.push(lower);
        }
        let repeated = self.buffer.chars().count() > 1 && {
            let mut chars = self.buffer.chars();
            let first = chars.next();
            first.is_some_and(|f| chars.all(|c| c == f))
        };
        let (needle, start) = if repeated {
            let single: String = self.buffer.chars().take(1).collect();
            let next = cursor.map_or(0, |i| (i + 1) % len);
            (single, next)
        } else {
            let next = if self.buffer.chars().count() == 1 {
                cursor.map_or(0, |i| (i + 1) % len)
            } else {
                cursor.unwrap_or(0) % len
            };
            (self.buffer.clone(), next)
        };
        for offset in 0..len {
            let idx = (start + offset) % len;
            let (disabled, label) = item(idx);
            if !disabled && label.trim_start().to_lowercase().starts_with(&needle) {
                return Some(idx);
            }
        }
        None
    }
}

/// Steps `cursor` forward (`down = true`) or backward with wrap-around, skipping disabled rows.
pub fn step_in(
    len: usize,
    cursor: Option<usize>,
    down: bool,
    mut disabled: impl FnMut(usize) -> bool,
) -> Option<usize> {
    if len == 0 {
        return None;
    }
    let from = cursor.filter(|&i| i < len);
    (1..=len)
        .map(|n| match (from, down) {
            (None, true) => n - 1,
            (None, false) => len - n,
            (Some(i), true) => (i + n) % len,
            (Some(i), false) => (i + len - n % len) % len,
        })
        .find(|&i| !disabled(i))
}

/// Returns the first (`last = false`) or last enabled row index.
pub fn jump_in(len: usize, last: bool, mut disabled: impl FnMut(usize) -> bool) -> Option<usize> {
    if last {
        (0..len).rev().find(|&i| !disabled(i))
    } else {
        (0..len).find(|&i| !disabled(i))
    }
}

/// Extracts a printable typeahead character from a keystroke when no command modifier is held.
pub fn typeahead_char(key: &str, key_char: Option<&str>, modifiers: Modifiers) -> Option<char> {
    if modifiers.control || modifiers.alt || modifiers.platform || modifiers.function {
        return None;
    }
    let text = key_char.unwrap_or(key);
    let mut chars = text.chars();
    let ch = chars.next()?;
    if chars.next().is_some() || ch.is_control() || ch == ' ' {
        return None;
    }
    Some(ch)
}

/// Result of dispatching one key event to a single menu level.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NavOutcome {
    Moved(usize),
    Activate(usize),
    OpenSubmenu(usize),
    CloseSubmenu,
    Consumed,
    Ignored,
}

struct NavEntry {
    label: String,
    disabled: bool,
    on_activate: Option<NavCallback>,
    on_open_sub: Option<NavCallback>,
}

struct MenuLevel {
    id: &'static str,
    frame: u64,
    is_submenu: bool,
    cursor: Option<usize>,
    scroll_pending: bool,
    typeahead: Typeahead,
    scroll: Option<ScrollHandle>,
    on_close_sub: Option<NavCallback>,
    items: Vec<NavEntry>,
}

#[derive(Default)]
struct WindowNav {
    frame: u64,
    levels: Vec<MenuLevel>,
    saved_cursors: HashMap<&'static str, (Option<usize>, bool, Typeahead)>,
    triggers: HashMap<&'static str, FocusHandle>,
}

#[derive(Default)]
struct Registry(HashMap<WindowId, WindowNav>);

impl Global for Registry {}

fn win_id(window: &Window) -> WindowId {
    window.window_handle().window_id()
}

fn registry_mut(cx: &mut App) -> &mut Registry {
    if !cx.has_global::<Registry>() {
        cx.on_window_closed(|cx, id| {
            if cx.has_global::<Registry>() {
                cx.update_global::<Registry, _>(|reg, _| {
                    reg.0.remove(&id);
                });
            }
        })
        .detach();
    }
    cx.default_global::<Registry>()
}

/// Advances the per-window frame counter and retires cursor state for menus no longer mounted.
/// Call once at the start of root workspace rendering (e.g. `menu_gate::sync_focus`).
pub fn begin_frame(window: &Window, cx: &mut App) {
    let id = win_id(window);
    let reg = registry_mut(cx);
    let nav = reg.0.entry(id).or_default();
    let prev = nav.frame;
    nav.saved_cursors.clear();
    for lvl in nav.levels.drain(..) {
        if lvl.frame == prev {
            nav.saved_cursors
                .insert(lvl.id, (lvl.cursor, lvl.scroll_pending, lvl.typeahead));
        }
    }
    nav.frame = prev.wrapping_add(1);
}

/// Returns the identifier of the deepest active menu level rendered this frame (if any).
pub fn top_menu_id(window: &Window, cx: &App) -> Option<&'static str> {
    let nav = cx.try_global::<Registry>()?.0.get(&win_id(window))?;
    nav.levels
        .iter()
        .rev()
        .find(|l| l.frame == nav.frame)
        .map(|l| l.id)
}

/// Returns the root (outermost) active menu identifier rendered this frame (if any).
pub fn root_menu_id(window: &Window, cx: &App) -> Option<&'static str> {
    let nav = cx.try_global::<Registry>()?.0.get(&win_id(window))?;
    nav.levels
        .iter()
        .find(|l| l.frame == nav.frame)
        .map(|l| l.id)
}

/// Returns the active highlighted row index for `menu_id` in `window`.
pub fn active_cursor(menu_id: &'static str, window: &Window, cx: &App) -> Option<usize> {
    let nav = cx.try_global::<Registry>()?.0.get(&win_id(window))?;
    nav.levels
        .iter()
        .find(|l| l.id == menu_id && l.frame == nav.frame)
        .and_then(|l| l.cursor)
}

/// Returns the label of the currently highlighted row for `menu_id` in `window`.
pub fn active_label(menu_id: &'static str, window: &Window, cx: &App) -> Option<String> {
    let nav = cx.try_global::<Registry>()?.0.get(&win_id(window))?;
    let lvl = nav
        .levels
        .iter()
        .find(|l| l.id == menu_id && l.frame == nav.frame)?;
    lvl.items.get(lvl.cursor?).map(|e| e.label.clone())
}

/// Returns the current vertical scroll offset registered for `menu_id` (for verification).
pub fn scroll_offset_y(menu_id: &'static str, window: &Window, cx: &App) -> Option<f32> {
    let nav = cx.try_global::<Registry>()?.0.get(&win_id(window))?;
    let lvl = nav
        .levels
        .iter()
        .find(|l| l.id == menu_id && l.frame == nav.frame)?;
    lvl.scroll.as_ref().map(|h| design(h.offset().y))
}

fn ensure_level(nav: &mut WindowNav, menu_id: &'static str, is_submenu: bool) -> usize {
    if let Some(pos) = nav.levels.iter().position(|l| l.id == menu_id) {
        if is_submenu && !nav.levels[pos].is_submenu {
            let mut lvl = nav.levels.remove(pos);
            lvl.is_submenu = true;
            nav.levels.push(lvl);
            return nav.levels.len() - 1;
        }
        return pos;
    }
    let (cursor, scroll_pending, typeahead) = nav.saved_cursors.remove(menu_id).unwrap_or_default();
    let level = MenuLevel {
        id: menu_id,
        frame: nav.frame,
        is_submenu,
        cursor,
        scroll_pending,
        typeahead,
        scroll: None,
        on_close_sub: None,
        items: Vec::new(),
    };
    if is_submenu {
        nav.levels.push(level);
        nav.levels.len() - 1
    } else {
        let pos = nav
            .levels
            .iter()
            .position(|l| l.is_submenu)
            .unwrap_or(nav.levels.len());
        nav.levels.insert(pos, level);
        pos
    }
}

/// Registers a [`ScrollHandle`] on `menu_id` for the active frame so keyboard navigation
/// keeps the highlighted row inside the visible viewport.
pub fn register_scroll(menu_id: &'static str, handle: ScrollHandle, window: &Window, cx: &mut App) {
    let reg = registry_mut(cx);
    let nav = reg.0.entry(win_id(window)).or_default();
    let pos = ensure_level(nav, menu_id, false);
    nav.levels[pos].scroll = Some(handle);
}

/// Moves focus to the trigger tracked for `menu_id`, if mounted.
pub fn focus_trigger(menu_id: &'static str, window: &mut Window, cx: &mut App) -> bool {
    let handle = cx
        .try_global::<Registry>()
        .and_then(|r| r.0.get(&win_id(window)))
        .and_then(|n| n.triggers.get(menu_id).cloned());
    let Some(handle) = handle else {
        return false;
    };
    window.focus(&handle, cx);
    true
}

/// Returns `true` when the trigger tracked for `menu_id` currently owns focus.
pub fn is_trigger_focused(menu_id: &'static str, window: &Window, cx: &App) -> bool {
    cx.try_global::<Registry>()
        .and_then(|r| r.0.get(&win_id(window)))
        .and_then(|n| n.triggers.get(menu_id))
        .is_some_and(|h| h.is_focused(window))
}

/// Dispatches `event` to the deepest active menu level rendered in `window`.
/// Returns `true` when the menu consumed `event`.
pub fn handle_key(event: &KeyDownEvent, window: &mut Window, cx: &mut App) -> bool {
    let ks = &event.keystroke;
    let m = ks.modifiers;
    if m.control || m.alt || m.platform || m.function {
        return false;
    }
    let key = ks.key.as_str();
    if key == "escape" || key == "tab" {
        return false;
    }
    let now = Instant::now();
    enum Effect {
        Run(NavCallback),
        Refresh,
        Consumed,
        Ignored,
    }
    let id = win_id(window);
    let effect = cx.update_default_global::<Registry, _>(|reg, _| {
        let Some(nav) = reg.0.get_mut(&id) else {
            return Effect::Ignored;
        };
        let frame = nav.frame;
        let Some(lvl) = nav.levels.iter_mut().rev().find(|l| l.frame == frame) else {
            return Effect::Ignored;
        };
        let outcome = interpret_key(key, ks.key_char.as_deref(), m, event.is_held, lvl, now);
        match outcome {
            NavOutcome::Moved(idx) => {
                lvl.cursor = Some(idx);
                lvl.scroll_pending = true;
                Effect::Refresh
            }
            NavOutcome::Activate(idx) => lvl
                .items
                .get(idx)
                .filter(|e| !e.disabled)
                .and_then(|e| e.on_activate.clone())
                .map_or(Effect::Consumed, Effect::Run),
            NavOutcome::OpenSubmenu(idx) => lvl
                .items
                .get(idx)
                .filter(|e| !e.disabled)
                .and_then(|e| e.on_open_sub.clone())
                .map_or(Effect::Consumed, Effect::Run),
            NavOutcome::CloseSubmenu => lvl
                .on_close_sub
                .clone()
                .map_or(Effect::Consumed, Effect::Run),
            NavOutcome::Consumed => Effect::Consumed,
            NavOutcome::Ignored => Effect::Ignored,
        }
    });
    match effect {
        Effect::Run(cb) => {
            window.defer(cx, move |window, cx| {
                cb(window, cx);
                window.refresh();
            });
            true
        }
        Effect::Refresh => {
            window.refresh();
            true
        }
        Effect::Consumed => true,
        Effect::Ignored => false,
    }
}

fn interpret_key(
    key: &str,
    key_char: Option<&str>,
    m: Modifiers,
    is_held: bool,
    lvl: &mut MenuLevel,
    now: Instant,
) -> NavOutcome {
    let len = lvl.items.len();
    let cur = lvl.cursor.filter(|&i| i < len && !lvl.items[i].disabled);
    match key {
        "down" if !m.shift => step_in(len, cur, true, |i| lvl.items[i].disabled)
            .map_or(NavOutcome::Consumed, NavOutcome::Moved),
        "up" if !m.shift => step_in(len, cur, false, |i| lvl.items[i].disabled)
            .map_or(NavOutcome::Consumed, NavOutcome::Moved),
        "home" if !m.shift => jump_in(len, false, |i| lvl.items[i].disabled)
            .map_or(NavOutcome::Consumed, NavOutcome::Moved),
        "end" if !m.shift => jump_in(len, true, |i| lvl.items[i].disabled)
            .map_or(NavOutcome::Consumed, NavOutcome::Moved),
        "right" if !m.shift => match cur {
            Some(i) if lvl.items[i].on_open_sub.is_some() => NavOutcome::OpenSubmenu(i),
            _ => NavOutcome::Consumed,
        },
        "left" if !m.shift => {
            if lvl.is_submenu && lvl.on_close_sub.is_some() {
                NavOutcome::CloseSubmenu
            } else {
                NavOutcome::Consumed
            }
        }
        "enter" | "space" if !m.shift => {
            if is_held {
                return NavOutcome::Consumed;
            }
            match cur {
                Some(i) if lvl.items[i].on_open_sub.is_some() => NavOutcome::OpenSubmenu(i),
                Some(i) => NavOutcome::Activate(i),
                None => NavOutcome::Consumed,
            }
        }
        _ => match typeahead_char(key, key_char, m) {
            Some(ch) => lvl
                .typeahead
                .push(ch, len, cur, now, |i| {
                    (lvl.items[i].disabled, lvl.items[i].label.clone())
                })
                .map_or(NavOutcome::Consumed, NavOutcome::Moved),
            None => NavOutcome::Ignored,
        },
    }
}

/// Element wrapper registering a floating menu container with [`handle_key`].
#[derive(IntoElement)]
pub struct NavMenuShell {
    id: &'static str,
    is_submenu: bool,
    on_close_sub: Option<NavCallback>,
    content: AnyElement,
}

impl NavMenuShell {
    /// Marks this shell as a submenu whose `ArrowLeft` invokes `on_close`.
    pub fn submenu(mut self, on_close: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.is_submenu = true;
        self.on_close_sub = Some(Rc::new(on_close));
        self
    }
}

/// Wraps a menu surface so its [`NavRow`] children register under `menu_id`.
pub fn shell(menu_id: &'static str, content: impl IntoElement) -> NavMenuShell {
    NavMenuShell {
        id: menu_id,
        is_submenu: false,
        on_close_sub: None,
        content: content.into_any_element(),
    }
}

/// Zero-layout child element that marks an enclosing menu surface for [`handle_key`]
/// without wrapping or altering the surface `Div`'s outer style.
#[derive(IntoElement)]
pub struct NavMenuMarker {
    id: &'static str,
    is_submenu: bool,
    on_close_sub: Option<NavCallback>,
}

/// Returns a zero-layout marker registering a root menu surface under `menu_id`.
pub fn marker(menu_id: &'static str) -> NavMenuMarker {
    NavMenuMarker {
        id: menu_id,
        is_submenu: false,
        on_close_sub: None,
    }
}

/// Returns a zero-layout marker registering a submenu surface under `menu_id`.
pub fn submenu_marker(
    menu_id: &'static str,
    on_close: impl Fn(&mut Window, &mut App) + 'static,
) -> NavMenuMarker {
    NavMenuMarker {
        id: menu_id,
        is_submenu: true,
        on_close_sub: Some(Rc::new(on_close)),
    }
}

impl RenderOnce for NavMenuMarker {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let reg = registry_mut(cx);
        let nav = reg.0.entry(win_id(window)).or_default();
        let pos = ensure_level(nav, self.id, self.is_submenu);
        if self.on_close_sub.is_some() {
            nav.levels[pos].on_close_sub = self.on_close_sub;
        }
        Empty
    }
}

impl RenderOnce for NavMenuShell {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let reg = registry_mut(cx);
        let nav = reg.0.entry(win_id(window)).or_default();
        let pos = ensure_level(nav, self.id, self.is_submenu);
        nav.levels[pos].items.clear();
        if self.on_close_sub.is_some() {
            nav.levels[pos].on_close_sub = self.on_close_sub;
        }
        self.content
    }
}

/// Scrollable vertical wrapper that binds a persistent [`ScrollHandle`] to `menu_id`.
#[derive(IntoElement)]
pub struct NavScroll {
    menu_id: &'static str,
    scroll_id: &'static str,
    max_h_px: f32,
    content: AnyElement,
}

/// Wraps `content` in a vertical scroll container tracked by `menu_id`.
pub fn scroll_box(
    menu_id: &'static str,
    scroll_id: &'static str,
    max_h_px: f32,
    content: impl IntoElement,
) -> NavScroll {
    NavScroll {
        menu_id,
        scroll_id,
        max_h_px,
        content: content.into_any_element(),
    }
}

impl RenderOnce for NavScroll {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let handle = window
            .use_keyed_state(self.scroll_id, cx, |_, _| ScrollHandle::new())
            .read(cx)
            .clone();
        register_scroll(self.menu_id, handle.clone(), window, cx);
        div()
            .id(self.scroll_id)
            .w_full()
            .min_w_0()
            .max_h(px(self.max_h_px))
            .overflow_y_scroll()
            .track_scroll(&handle)
            .child(self.content)
    }
}

/// Element wrapper registering one interactive row inside a [`NavMenuShell`].
#[derive(IntoElement)]
pub struct NavRow {
    menu_id: &'static str,
    label: String,
    disabled: bool,
    full_width: bool,
    hover_bg: gpui::Hsla,
    on_activate: Option<NavCallback>,
    on_open_sub: Option<NavCallback>,
    content: AnyElement,
}

impl NavRow {
    /// Marks this row disabled (skipped by arrows, `Home`/`End`, and typeahead).
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Keeps natural (non-`w_full`) width for compact grid items such as color swatches.
    pub fn compact(mut self) -> Self {
        self.full_width = false;
        self
    }

    /// Attaches a submenu opener fired on `ArrowRight`, `Enter`, and `Space`.
    pub fn submenu(mut self, on_open: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_open_sub = Some(Rc::new(on_open));
        self
    }
}

/// Wraps a menu item element so it participates in keyboard navigation for `menu_id`.
pub fn item(
    menu_id: &'static str,
    label: impl Into<String>,
    hover_bg: gpui::Hsla,
    on_activate: impl Fn(&mut Window, &mut App) + 'static,
    content: impl IntoElement,
) -> NavRow {
    NavRow {
        menu_id,
        label: label.into(),
        disabled: false,
        full_width: true,
        hover_bg,
        on_activate: Some(Rc::new(on_activate)),
        on_open_sub: None,
        content: content.into_any_element(),
    }
}

/// Wraps a disabled menu item (registered so indices stay stable, always skipped by keys).
pub fn disabled_item(
    menu_id: &'static str,
    label: impl Into<String>,
    content: impl IntoElement,
) -> NavRow {
    NavRow {
        menu_id,
        label: label.into(),
        disabled: true,
        full_width: true,
        hover_bg: gpui::transparent_black(),
        on_activate: None,
        on_open_sub: None,
        content: content.into_any_element(),
    }
}

fn ensure_row_visible(handle: &ScrollHandle, row: Bounds<Pixels>) -> bool {
    let vp = handle.bounds();
    if design(vp.size.height) <= 0.0 || design(row.size.height) <= 0.0 {
        return false;
    }
    let cur = handle.offset();
    let max_y = design(handle.max_offset().y).max(0.0);
    let next_y = if row.top() < vp.top() {
        design(cur.y) + design(vp.top() - row.top())
    } else if row.bottom() > vp.bottom() {
        design(cur.y) - design(row.bottom() - vp.bottom())
    } else {
        return false;
    };
    let clamped = next_y.clamp(-max_y, 0.0);
    if (clamped - design(cur.y)).abs() <= 0.5 {
        return false;
    }
    handle.set_offset(point(cur.x, px(clamped)));
    true
}

impl RenderOnce for NavRow {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let id = win_id(window);
        let reg = registry_mut(cx);
        let nav = reg.0.entry(id).or_default();
        let pos = ensure_level(nav, self.menu_id, false);
        let lvl = &mut nav.levels[pos];
        let idx = lvl.items.len();
        lvl.items.push(NavEntry {
            label: self.label,
            disabled: self.disabled,
            on_activate: self.on_activate,
            on_open_sub: self.on_open_sub,
        });
        let active = !self.disabled && lvl.cursor == Some(idx);
        let scroll_handle = if active && lvl.scroll_pending {
            lvl.scroll.clone()
        } else {
            None
        };
        let menu_id = self.menu_id;
        let full_width = self.full_width;
        div()
            .when(full_width, |d| d.w_full().min_w_0())
            .rounded(px(radius::PORTAL_RADIUS_CONTROL))
            .when(active, |d| d.bg(self.hover_bg))
            .when_some(scroll_handle, |d, handle| {
                d.on_children_prepainted(move |children, window, cx| {
                    if let Some(&bounds) = children.first()
                        && ensure_row_visible(&handle, bounds)
                    {
                        window.refresh();
                    }
                    if let Some(lvl) = cx
                        .try_global::<Registry>()
                        .and_then(|r| r.0.get(&win_id(window)))
                        .and_then(|n| n.levels.iter().find(|l| l.id == menu_id))
                        && lvl.scroll_pending
                    {
                        let wid = win_id(window);
                        cx.update_default_global::<Registry, _>(|r, _| {
                            if let Some(l) =
                                r.0.get_mut(&wid)
                                    .and_then(|n| n.levels.iter_mut().find(|l| l.id == menu_id))
                            {
                                l.scroll_pending = false;
                            }
                        });
                    }
                })
            })
            .child(self.content)
    }
}

/// Element wrapper attaching a persistent [`FocusHandle`] to a menu trigger button
/// so `Escape` can return focus to the trigger when opened without an input focused.
#[derive(IntoElement)]
pub struct TrackedTrigger {
    menu_id: &'static str,
    content: AnyElement,
}

/// Wraps a menu trigger element so [`focus_trigger`] can return focus to it on close.
pub fn track_trigger(menu_id: &'static str, content: impl IntoElement) -> TrackedTrigger {
    TrackedTrigger {
        menu_id,
        content: content.into_any_element(),
    }
}

impl RenderOnce for TrackedTrigger {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let key: SharedString = format!("menu-nav-trigger-{}", self.menu_id).into();
        let handle = window
            .use_keyed_state(key, cx, |_, cx| cx.focus_handle())
            .read(cx)
            .clone();
        let reg = registry_mut(cx);
        reg.0
            .entry(win_id(window))
            .or_default()
            .triggers
            .insert(self.menu_id, handle.clone());
        div().flex_none().track_focus(&handle).child(self.content)
    }
}

#[cfg(test)]
#[path = "menu_nav_tests.rs"]
mod tests;
