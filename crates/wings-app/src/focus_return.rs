//! Shared stack-based focus return for all blocking menus, pickers, popovers,
//! and modal dialogs registered in [`crate::menu_gate`].
//!
//! Tracks the exact bitmask of open `BLOCKING` entries from `WORKSPACE_SURFACES`
//! and `WINDOW_SURFACES` on every frame (and synchronously on explicit close
//! hooks) so overlays that close via Escape, scrim/outside click, their own
//! button, or an async/windowless completion (such as `free_tier_check::finish`)
//! return focus to their opener without per-dialog boilerplate.
//!
//! Safety invariants:
//! - Never steals focus when the user clicked into another live, rendered field.
//! - Never moves focus or activates a window while `!window.is_window_active()`.
//! - Uses `WeakFocusHandle` plus a one-shot post-draw `is_rendered(window)` check
//!   so gone/unmounted openers (deleted rows, closed rooms, hidden search, nav
//!   away) fall back cleanly to `ws.focus` (or the next outer surface) instead
//!   of stranding focus on a dead handle.
//! - Handles nested overlays (menu inside dialog, menu over viewer, dialog
//!   opened from menu, under-close beneath a higher modal).

use gpui::{
    App, Context, Div, FocusHandle, Focusable, InteractiveElement, KeyDownEvent, KeyUpEvent,
    ParentElement, Styled, Subscription, WeakFocusHandle, Window,
};
use wings_shell::model::NavDestination;
use wings_shell::narrow::Side;

use crate::menu_gate::{
    BLOCKING, WINDOW_SURFACES, WORKSPACE_SURFACES, can_restore_to, is_popup_own_input,
    restore_handle,
};
use crate::workspace::WingsWorkspace as Ws;

type Cx<'a> = Context<'a, Ws>;

struct FocusFrame {
    /// Bitmask of `BLOCKING` entries opened in this layer.
    mask: u128,
    /// Focus handle active immediately before this layer opened (`None` = root).
    back_to: Option<WeakFocusHandle>,
    /// Last root [`wings_ui::menu_nav`] menu id seen while this layer was on top.
    menu_id: Option<&'static str>,
    /// Focus handles freshly created/owned by this layer (never previously rendered
    /// background fields), so closing while focused on one restores immediately.
    owned: Vec<WeakFocusHandle>,
}

impl FocusFrame {
    fn record_owned(&mut self, handle: &FocusHandle) {
        if !self
            .owned
            .iter()
            .any(|w| w.upgrade().as_ref() == Some(handle))
        {
            self.owned.push(handle.downgrade());
        }
    }
}

struct PendingVerify {
    /// Handle that held focus right when the overlay closed; if it stays rendered
    /// after draw (e.g. the user clicked into another field), we keep it.
    usurper: Option<WeakFocusHandle>,
    /// Handle that should receive focus if `usurper` vanished/unmounted.
    target: Option<WeakFocusHandle>,
    menu_id: Option<&'static str>,
    was_keyboard: bool,
    outer_open: bool,
    /// When `true`, we already moved focus to `target` and are verifying it stays
    /// rendered after draw; otherwise drop back to `ws.focus`.
    checking_restored: bool,
}

struct PressOrigin {
    editor: Option<gpui::EntityId>,
    mask: u128,
    focus: Option<WeakFocusHandle>,
    had_focus: bool,
    nav: NavDestination,
    transient: u8,
    /// Latched once a repeat sees a different surface/focus so it stays suppressed
    /// until `KeyUpEvent` or a fresh non-held `KeyDownEvent`.
    suppressed: bool,
}

impl PressOrigin {
    fn capture(ws: &Ws, window: &Window, cx: &App) -> Self {
        let focused = window.focused(cx);
        Self {
            editor: ws.front_editor_id(),
            mask: open_blocking_mask(ws, window, cx),
            had_focus: focused.is_some(),
            focus: focused.map(|h| h.downgrade()),
            nav: ws.shell.active_nav,
            transient: transient_layer_bits(ws),
            suppressed: false,
        }
    }

    fn matches_current(&self, ws: &Ws, window: &Window, cx: &App) -> bool {
        if self.suppressed
            || self.editor != ws.front_editor_id()
            || self.mask != open_blocking_mask(ws, window, cx)
            || self.nav != ws.shell.active_nav
            || self.transient != transient_layer_bits(ws)
        {
            return false;
        }
        match (
            self.had_focus,
            self.focus.as_ref().and_then(WeakFocusHandle::upgrade),
            window.focused(cx),
        ) {
            (false, _, None) => true,
            (true, Some(orig), Some(cur)) => orig == cur,
            // If the original focus owner was dropped (`upgrade() == None`) or focus moved,
            // treat the surface as changed and suppress repeats.
            _ => false,
        }
    }
}

fn transient_layer_bits(ws: &Ws) -> u8 {
    let mut bits = 0u8;
    bits |= u8::from(ws.voice.capturing());
    bits |= u8::from(ws.workspace.transcript.find.open) << 1;
    bits |= u8::from(ws.workspace.transcript.selection.has_selection()) << 2;
    bits |= u8::from(
        ws.group_chats
            .active_room
            .as_ref()
            .is_some_and(|r| r.selection.has_selection()),
    ) << 3;
    bits |= u8::from(ws.workspace.composer.editing_message.is_some() || ws.prompts.shown.is_some())
        << 4;
    bits |= u8::from(
        ws.workspace.sidebar.search_focused
            && (ws.shell.sidebar_open || ws.shell.shows(Side::Left)),
    ) << 5;
    bits |= u8::from(ws.shell.narrow.sheet.is_some()) << 6;
    bits |=
        u8::from(ws.workspace.composer.completion_open || crate::prompt_glue::completion_open(ws))
            << 7;
    bits
}

fn is_guarded_repeat_key(key: &str) -> bool {
    matches!(key, "enter" | "space" | "escape")
}

/// Wraps the outermost workspace root with capture-phase key-down/key-up guards so
/// auto-repeated `Enter`, `Space`, or `Escape` whose initial press (`is_held == false`)
/// began on another overlay/surface or focus owner cannot act after focus returns
/// (e.g. submitting an unfinished draft, cancelling dictation, closing a lower layer,
/// or inserting spaces). Repeats that began in the same surface/field are left alone.
pub(crate) fn attach_key_guard(root: Div, cx: &mut Cx<'_>) -> Div {
    gpui::div()
        .size_full()
        .capture_key_down(cx.listener(capture_key_down))
        .capture_key_up(cx.listener(capture_key_up))
        .child(root)
}

/// macOS hands Escape on through its text input, and GPUI then says of every repeat that it is a
/// new press. The system's own event still knows.
fn is_system_repeat(ws: &Ws) -> bool {
    #[cfg(test)]
    if ws.live.menu_focus.return_stack.system_repeat {
        return true;
    }
    let _ = ws;
    wings_webview::key_repeat::is_repeating()
}

fn capture_key_down(ws: &mut Ws, event: &KeyDownEvent, window: &mut Window, cx: &mut Cx<'_>) {
    let key = event.keystroke.key.as_str();
    if !is_guarded_repeat_key(key) {
        return;
    }
    if !(event.is_held || is_system_repeat(ws)) {
        let origin = PressOrigin::capture(ws, window, cx);
        let origins = &mut ws.live.menu_focus.return_stack.press_origins;
        if let Some((_, slot)) = origins.iter_mut().find(|(k, _)| *k == key) {
            *slot = origin;
        } else {
            origins.push((key.to_owned(), origin));
        }
        return;
    }
    let idx = ws
        .live
        .menu_focus
        .return_stack
        .press_origins
        .iter()
        .position(|(k, _)| k == key);
    let Some(idx) = idx else {
        // This press began outside the window (or before it lost activation).
        window.prevent_default();
        cx.stop_propagation();
        return;
    };
    let same = ws.live.menu_focus.return_stack.press_origins[idx]
        .1
        .matches_current(ws, window, cx);
    if !same {
        ws.live.menu_focus.return_stack.press_origins[idx]
            .1
            .suppressed = true;
        window.prevent_default();
        cx.stop_propagation();
    }
}

fn capture_key_up(ws: &mut Ws, event: &KeyUpEvent, _: &mut Window, _: &mut Cx<'_>) {
    let key = event.keystroke.key.as_str();
    if is_guarded_repeat_key(key) {
        ws.live
            .menu_focus
            .return_stack
            .press_origins
            .retain(|(k, _)| k != key);
    }
}

/// Drops the held presses whose release may go to a web page.
pub(crate) fn forget_presses(ws: &mut Ws) {
    ws.live.menu_focus.return_stack.press_origins.clear();
}

#[derive(Default)]
pub(crate) struct FocusReturnStack {
    prev_mask: u128,
    frames: Vec<FocusFrame>,
    /// Surface/focus snapshot at the initial non-held press of each currently held
    /// guarded key (`enter`, `space`, `escape`), typically 0–1 entries.
    press_origins: Vec<(String, PressOrigin)>,
    /// Stands for what the system says of the key event under way.
    #[cfg(test)]
    pub(crate) system_repeat: bool,
    /// Last non-root rendered focus owner observed while no new overlay opened.
    last_focused: Option<WeakFocusHandle>,
    /// Explicit opener recorded via `remember_opener` (e.g. before synchronous
    /// `pending_focus_root` or in-the-same-update focus transfer).
    explicit_opener: Option<Option<WeakFocusHandle>>,
    /// `true` when `restore_root_focus` intentionally cleared focus with no overlay open.
    root_cleared: bool,
    /// `true` once this window has ever reported `is_window_active() == true`.
    ever_active: bool,
    /// Set when a dialog opened and closed within the same frame before `sync` saw it.
    pending_same_frame_restore: bool,
    pending_verify: Option<PendingVerify>,
    focus_lost_sub: Option<Subscription>,
}

fn may_restore(window: &Window, cx: &App, ever_active: bool) -> bool {
    if window.is_window_active() {
        return true;
    }
    // Production builds strictly skip background windows. In headless GPUI tests,
    // `cx.add_window` starts unactivated with `cx.active_window() == None`; allow
    // a never-activated sole test window to restore while still blocking windows
    // that were deactivated or sit behind another active window.
    cfg!(test) && !ever_active && cx.active_window().is_none()
}

impl FocusReturnStack {
    /// Returns `true` when at least one `BLOCKING` entry is open that was not yet
    /// recorded in `prev_mask`.
    pub(crate) fn has_newly_opened(&self, ws: &Ws, window: &Window, cx: &App) -> bool {
        (open_blocking_mask(ws, window, cx) & !self.prev_mask) != 0
    }
}

pub(crate) fn open_workspace_mask(ws: &Ws) -> u128 {
    let mut mask = 0u128;
    for (idx, entry) in WORKSPACE_SURFACES.iter().enumerate() {
        if entry.roles & BLOCKING != 0 && (entry.is_open)(ws) {
            mask |= 1u128 << idx;
        }
    }
    mask
}

/// Computes the `u128` bitmask of all currently open `BLOCKING` entries across
/// [`WORKSPACE_SURFACES`] and [`WINDOW_SURFACES`].
pub(crate) fn open_blocking_mask(ws: &Ws, window: &Window, cx: &App) -> u128 {
    debug_assert!(WORKSPACE_SURFACES.len() + WINDOW_SURFACES.len() <= 128);
    let mut mask = open_workspace_mask(ws);
    // The window owns one opener stack, even for menus painted inside a
    // cached editor. Outside clicks and keyboard dismissals share this path.
    if let Some(chat) = ws.front_pane(cx) {
        mask |= open_workspace_mask(chat.read(cx));
    }
    let base = WORKSPACE_SURFACES.len();
    for (idx, entry) in WINDOW_SURFACES.iter().enumerate() {
        if entry.roles & BLOCKING != 0 && (entry.is_open)(ws, window, cx) {
            mask |= 1u128 << (base + idx);
        }
    }
    mask
}

/// Drops any saved opener on workspace frames whose surface just closed (used
/// when an action intentionally suppresses focus return, such as running a
/// command from `shell.command_palette` before the next `sync`).
pub(crate) fn suppress_closing_restore(ws: &mut Ws) {
    let cur_ws = open_workspace_mask(ws);
    let ws_all = (1u128 << WORKSPACE_SURFACES.len()) - 1;
    let st = &mut ws.live.menu_focus.return_stack;
    st.pending_verify = None;
    st.pending_same_frame_restore = false;
    for (_, origin) in &mut st.press_origins {
        origin.suppressed = true;
    }
    let closed_ws = (st.prev_mask & ws_all) & !cur_ws;
    if closed_ws == 0 {
        if st.prev_mask == 0 {
            st.explicit_opener = None;
        }
        return;
    }
    for frame in &mut st.frames {
        if frame.mask & closed_ws != 0 {
            frame.back_to = None;
            frame.menu_id = None;
        }
    }
}

/// Marks an unrendered same-frame open+close so the next `sync` restores the
/// recorded `explicit_opener` even when `prev_mask == 0 && cur == 0`.
pub(crate) fn arm_same_frame_restore(ws: &mut Ws) {
    let st = &mut ws.live.menu_focus.return_stack;
    if st.prev_mask == 0 && st.explicit_opener.is_some() {
        st.pending_same_frame_restore = true;
    }
}

/// Clears `last_focused` when `restore_root_focus` is called explicitly while no
/// blocking overlay is open or pending, so a subsequently opened menu knows the
/// user started on the workspace root (e.g. Escape returns to the menu trigger).
pub(crate) fn note_root_focus(ws: &mut Ws, window: &Window, cx: &App) {
    let cur = open_blocking_mask(ws, window, cx);
    let st = &mut ws.live.menu_focus.return_stack;
    if cur == 0 && st.prev_mask == 0 {
        st.last_focused = None;
        st.root_cleared = true;
    }
}

/// Explicitly records the current focused element as the opener for an overlay
/// that is about to open (or just opened before `pending_focus_root` runs).
pub(crate) fn remember_opener(
    ws: &mut Ws,
    window: Option<&Window>,
    cx: &App,
    prefer_existing: bool,
) {
    let focused = window.and_then(|w| w.focused(cx));
    let usable = focused.filter(|h| {
        *h != ws.focus
            && !is_popup_own_input(ws, h, cx)
            && window.is_some_and(|w| !is_fresh_overlay_handle(ws, h, w, cx))
    });
    let st = &mut ws.live.menu_focus.return_stack;
    if prefer_existing && st.explicit_opener.is_some() {
        return;
    }
    if let Some(h) = usable {
        st.explicit_opener = Some(Some(h.downgrade()));
        return;
    }
    let fallback = if st.frames.is_empty() && !st.root_cleared {
        st.last_focused.as_ref().and_then(WeakFocusHandle::upgrade)
    } else {
        None
    };
    if let Some(prev) = fallback
        && can_restore_to(ws, &prev, cx)
    {
        ws.live.menu_focus.return_stack.explicit_opener = Some(Some(prev.downgrade()));
    }
}

fn is_fresh_overlay_handle(ws: &Ws, handle: &FocusHandle, window: &Window, cx: &App) -> bool {
    if is_popup_own_input(ws, handle, cx) {
        return true;
    }
    if handle.is_rendered(window) {
        return false;
    }
    // Persistent workspace inputs may briefly report `!is_rendered` on a frame
    // right after switching views/rooms before draw; treat them as workspace-owned,
    // not freshly created overlay controls.
    !is_workspace_field(ws, handle, cx)
}

fn is_workspace_field(ws: &Ws, handle: &FocusHandle, cx: &App) -> bool {
    *handle == ws.composer_input.focus_handle(cx)
        || ws
            .front_pane(cx)
            .is_some_and(|p| p.read(cx).composer_input.focus_handle(cx) == *handle)
        || ws
            .group_chats
            .room_input()
            .is_some_and(|i| i.focus_handle(cx) == *handle)
        || ws
            .live
            .chat_searches
            .input()
            .is_some_and(|i| i.focus_handle(cx) == *handle)
        || *handle == ws.find.input.focus_handle(cx)
        || *handle == ws.browser_pane.url_input.focus_handle(cx)
        || *handle == ws.gateway_input.focus_handle(cx)
        || *handle == ws.token_input.focus_handle(cx)
        || *handle == ws.clarify_input.focus_handle(cx)
}

fn ensure_focus_lost_watch(ws: &mut Ws, window: &mut Window, cx: &mut Cx<'_>) {
    if ws.live.menu_focus.return_stack.focus_lost_sub.is_none() {
        let sub = cx.on_focus_lost(window, |ws, window, cx| {
            if ws.live.menu_focus.return_stack.pending_verify.is_some() {
                schedule_verify(ws, window, cx);
            }
        });
        ws.live.menu_focus.return_stack.focus_lost_sub = Some(sub);
        // A release can go to another window. Never match its next held press
        // against a stale origin if the same field is still focused on return.
        cx.observe_window_activation(window, |ws, window, _| {
            if !window.is_window_active() {
                ws.live.menu_focus.return_stack.press_origins.clear();
            }
        })
        .detach();
    }
}

fn schedule_verify(ws: &mut Ws, window: &mut Window, cx: &mut Cx<'_>) {
    let _ = ws;
    cx.defer_in(window, |ws, window, cx| {
        run_verify(ws, window, cx);
    });
}

fn run_verify(ws: &mut Ws, window: &mut Window, cx: &mut Cx<'_>) {
    let Some(pending) = ws.live.menu_focus.return_stack.pending_verify.take() else {
        return;
    };
    if !may_restore(window, cx, ws.live.menu_focus.return_stack.ever_active) {
        return;
    }
    let cur_open = open_blocking_mask(ws, window, cx) != 0;
    if cur_open != pending.outer_open {
        return;
    }
    if pending.checking_restored {
        if let Some(target) = pending.target.as_ref().and_then(WeakFocusHandle::upgrade)
            && target.is_focused(window)
            && !target.is_rendered(window)
        {
            ws.restore_root_focus(Some(window), cx);
        }
        return;
    }
    let focused = window.focused(cx);
    let lost = match (
        &focused,
        pending.usurper.as_ref().and_then(WeakFocusHandle::upgrade),
    ) {
        (None, _) => true,
        (Some(cur), _) if *cur == ws.focus => true,
        (Some(cur), Some(usurper)) if *cur == usurper => !cur.is_rendered(window),
        (Some(_), None) => {
            pending.usurper.is_some() && focused.as_ref().is_some_and(|c| !c.is_rendered(window))
        }
        (Some(_), Some(_)) => false,
    };
    if !lost {
        return;
    }
    apply_restore(
        ws,
        RestorePlan {
            target: pending.target,
            menu_id: pending.menu_id,
            was_keyboard: pending.was_keyboard,
            outer_open: pending.outer_open,
            focus_was_owned: true,
        },
        window,
        cx,
    );
}

struct RestorePlan {
    target: Option<WeakFocusHandle>,
    menu_id: Option<&'static str>,
    was_keyboard: bool,
    outer_open: bool,
    focus_was_owned: bool,
}

fn apply_restore(ws: &mut Ws, plan: RestorePlan, window: &mut Window, cx: &mut Cx<'_>) {
    let RestorePlan {
        target,
        menu_id,
        was_keyboard,
        outer_open,
        focus_was_owned,
    } = plan;
    if !may_restore(window, cx, ws.live.menu_focus.return_stack.ever_active) {
        return;
    }
    if let Some(handle) = target
        .and_then(|w| w.upgrade())
        .filter(|h| *h != ws.focus && can_restore_to(ws, h, cx))
    {
        // While an outer overlay remains open, never restore into the 1:1 or room
        // message box or sidebar search behind it.
        if outer_open && is_workspace_field(ws, &handle, cx) {
            return;
        }
        let was_rendered = handle.is_rendered(window);
        restore_handle(ws, &handle, window, cx);
        if !was_rendered && !is_workspace_field(ws, &handle, cx) {
            ws.live.menu_focus.return_stack.pending_verify = Some(PendingVerify {
                usurper: None,
                target: Some(handle.downgrade()),
                menu_id: None,
                was_keyboard: false,
                outer_open,
                checking_restored: true,
            });
            schedule_verify(ws, window, cx);
        }
        return;
    }
    if was_keyboard
        && let Some(id) = menu_id
        && wings_ui::menu_nav::focus_trigger(id, window, cx)
    {
        return;
    }
    // No valid saved opener: ensure focus is not stranded on `None`, a handle
    // owned by the just-closed overlay (whose old dispatch tree may still report
    // `is_rendered == true` until this draw finishes), or an unrendered handle.
    let stranded = focus_was_owned
        || window.focused(cx).as_ref().is_none_or(|h| {
            *h != ws.focus && (!can_restore_to(ws, h, cx) || !h.is_rendered(window))
        });
    if stranded {
        ws.restore_root_focus(Some(window), cx);
    }
}

/// Synchronizes the focus-return stack against the current `BLOCKING` bitmask.
/// Returns `true` when any blocking overlay is currently open (or a project menu
/// reset is still completing its frame).
pub(crate) fn sync(
    ws: &mut Ws,
    window: &mut Window,
    cx: &mut Cx<'_>,
    root_menu_id: Option<&'static str>,
) -> bool {
    ensure_focus_lost_watch(ws, window, cx);
    if window.is_window_active() {
        ws.live.menu_focus.return_stack.ever_active = true;
    }
    let cur = open_blocking_mask(ws, window, cx);
    let prev = ws.live.menu_focus.return_stack.prev_mask;

    // ProjectMenuReset hands focus back to `ws.focus` at the end of this frame;
    // keep the stack intact until that handoff finishes.
    if cur == 0
        && prev != 0
        && window.focused(cx).as_ref() != Some(&ws.focus)
        && wings_sidebar::is_project_menu_focused(window, cx)
    {
        return true;
    }

    let focused = window.focused(cx);
    let closed = prev & !cur;
    let opened = cur & !prev;

    // 1. Pop any layers whose surfaces closed, remembering the topmost closed
    //    layer's `back_to` so a same-frame handoff (e.g. menu -> rename modal)
    //    inherits the original opener instead of restoring in between.
    let mut popped_top: Option<(
        Option<WeakFocusHandle>,
        Option<&'static str>,
        Vec<WeakFocusHandle>,
    )> = None;
    let mut handoff_back: Option<WeakFocusHandle> = None;
    if closed != 0 {
        let old_frames = std::mem::take(&mut ws.live.menu_focus.return_stack.frames);
        let last_ix = old_frames.len().saturating_sub(1);
        let mut carried: Option<WeakFocusHandle> = None;
        let mut kept = Vec::with_capacity(old_frames.len());
        for (ix, mut frame) in old_frames.into_iter().enumerate() {
            if frame.back_to.is_none() && carried.is_some() {
                frame.back_to = carried.take();
            }
            frame.mask &= cur;
            if frame.mask != 0 {
                kept.push(frame);
            } else {
                let usable = frame
                    .back_to
                    .as_ref()
                    .and_then(WeakFocusHandle::upgrade)
                    .is_some_and(|h| h != ws.focus && can_restore_to(ws, &h, cx));
                if ix == last_ix {
                    let chosen = if usable {
                        frame.back_to
                    } else {
                        carried.take().or(frame.back_to)
                    };
                    handoff_back = chosen.clone();
                    popped_top = Some((chosen, frame.menu_id, frame.owned));
                } else if usable || carried.is_none() {
                    carried = frame.back_to;
                }
            }
        }
        if let Some(leftover) = carried
            && handoff_back.is_none()
        {
            handoff_back = Some(leftover);
        }
        ws.live.menu_focus.return_stack.frames = kept;
    }

    // 2. Push a new layer for any surfaces that just opened.
    if opened != 0 {
        let explicit = ws.live.menu_focus.return_stack.explicit_opener.take();
        let root_cleared = std::mem::take(&mut ws.live.menu_focus.return_stack.root_cleared);
        ws.live.menu_focus.return_stack.pending_same_frame_restore = false;
        let last_focused = ws.live.menu_focus.return_stack.last_focused.clone();
        let mut owned = Vec::new();
        // When nesting on top of an already-open layer (`prev != 0`), an already-rendered
        // `is_popup_own_input` (e.g. `model_search` under `field_menu`) belongs to the outer
        // layer and is the valid opener for the inner layer, not owned by the inner layer.
        let outer_rendered_input = prev != 0
            && focused.as_ref().is_some_and(|h| {
                *h != ws.focus && is_popup_own_input(ws, h, cx) && h.is_rendered(window)
            });
        let current_is_fresh = !outer_rendered_input
            && focused
                .as_ref()
                .is_some_and(|h| *h != ws.focus && is_fresh_overlay_handle(ws, h, window, cx));
        if current_is_fresh && let Some(h) = &focused {
            owned.push(h.downgrade());
        }
        let back_to = if let Some(exp) = explicit {
            exp
        } else if let Some(inherited) = handoff_back {
            Some(inherited)
        } else if outer_rendered_input && let Some(h) = focused.as_ref() {
            Some(h.downgrade())
        } else if let Some(h) = focused
            .as_ref()
            .filter(|h| **h != ws.focus && !current_is_fresh && !is_popup_own_input(ws, h, cx))
        {
            Some(h.downgrade())
        } else if current_is_fresh && !root_cleared {
            last_focused
        } else {
            None
        };
        ws.live.menu_focus.return_stack.frames.push(FocusFrame {
            mask: opened,
            back_to,
            menu_id: root_menu_id,
            owned,
        });
        ws.live.menu_focus.return_stack.pending_verify = None;
    } else if closed != 0
        && let Some((back_to, menu_id, owned)) = popped_top
    {
        // A top-level layer closed without immediately opening a replacement.
        ws.live.menu_focus.return_stack.explicit_opener = None;
        ws.live.menu_focus.return_stack.pending_same_frame_restore = false;
        ws.live.menu_focus.return_stack.pending_verify = None;
        let outer_open = cur != 0;
        let was_keyboard = window.last_input_was_keyboard();
        if may_restore(window, cx, ws.live.menu_focus.return_stack.ever_active) {
            let owned_or_dead = match &focused {
                None => true,
                Some(h) if *h == ws.focus => true,
                Some(h) if !can_restore_to(ws, h, cx) => true,
                Some(h) if is_popup_own_input(ws, h, cx) => true,
                Some(h) if owned.iter().any(|w| w.upgrade().as_ref() == Some(h)) => true,
                Some(_) => false,
            };
            if owned_or_dead {
                apply_restore(
                    ws,
                    RestorePlan {
                        target: back_to,
                        menu_id,
                        was_keyboard,
                        outer_open,
                        focus_was_owned: true,
                    },
                    window,
                    cx,
                );
            } else {
                // `focused` is a currently rendered handle outside `owned` — either
                // the user clicked into another field (keep it) or clicked a button
                // inside the just-closed dialog that unmounts on this draw (restore).
                ws.live.menu_focus.return_stack.pending_verify = Some(PendingVerify {
                    usurper: focused.as_ref().map(FocusHandle::downgrade),
                    target: back_to,
                    menu_id,
                    was_keyboard,
                    outer_open,
                    checking_restored: false,
                });
                schedule_verify(ws, window, cx);
            }
        }
    }

    // 3. Keep `menu_id` and freshly created `owned` handles updated on the top layer.
    if cur != 0 {
        let fresh_focus = focused
            .as_ref()
            .filter(|h| **h != ws.focus && is_fresh_overlay_handle(ws, h, window, cx));
        if let Some(top) = ws.live.menu_focus.return_stack.frames.last_mut() {
            if let Some(id) = root_menu_id {
                top.menu_id = Some(id);
            }
            if let Some(h) = fresh_focus
                && top
                    .back_to
                    .as_ref()
                    .and_then(WeakFocusHandle::upgrade)
                    .as_ref()
                    != Some(h)
            {
                top.record_owned(h);
            }
        }
    } else {
        let same_frame =
            std::mem::take(&mut ws.live.menu_focus.return_stack.pending_same_frame_restore);
        let explicit = ws.live.menu_focus.return_stack.explicit_opener.take();
        if same_frame
            && let Some(Some(target)) = explicit
            && focused.as_ref().is_none_or(|h| *h == ws.focus)
        {
            apply_restore(
                ws,
                RestorePlan {
                    target: Some(target),
                    menu_id: None,
                    was_keyboard: window.last_input_was_keyboard(),
                    outer_open: false,
                    focus_was_owned: false,
                },
                window,
                cx,
            );
        }
    }

    // 4. Record the steady-state focused handle for the next transition (only when
    //    no new overlay just opened on this frame and nothing is moving focus away).
    if opened == 0 {
        let now = window.focused(cx);
        let non_root = now.filter(|h| *h != ws.focus);
        let keep = non_root.filter(|h| !is_fresh_overlay_handle(ws, h, window, cx));
        let st = &mut ws.live.menu_focus.return_stack;
        if let Some(h) = keep {
            st.last_focused = Some(h.downgrade());
            st.root_cleared = false;
        } else if cur == 0 {
            st.last_focused = None;
        }
    }

    ws.live.menu_focus.return_stack.prev_mask = cur;
    cur != 0
}

#[cfg(test)]
#[path = "held_key_tests.rs"]
mod held_key_tests;
