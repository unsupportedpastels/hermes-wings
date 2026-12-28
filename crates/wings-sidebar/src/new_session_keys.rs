//! Keycaps shown on the New chat button, per-window open state for its agent picker,
//! and per-window focus handle for the sidebar header search toggle button.

use std::collections::{HashMap, HashSet};

use gpui::{
    App, Div, FocusHandle, Global, InteractiveElement, IntoElement, RenderOnce, Stateful, Window,
    WindowId,
};

#[derive(Default)]
struct OpenPickers(HashSet<WindowId>);

impl Global for OpenPickers {}

struct CleanupRegistered;
impl Global for CleanupRegistered {}

fn ensure_cleanup(cx: &mut App) {
    if cx.has_global::<CleanupRegistered>() {
        return;
    }
    cx.set_global(CleanupRegistered);
    cx.on_window_closed(|cx, id| {
        if cx.has_global::<OpenPickers>() {
            cx.global_mut::<OpenPickers>().0.remove(&id);
        }
        if cx.has_global::<SearchToggleHandles>() {
            cx.global_mut::<SearchToggleHandles>().0.remove(&id);
        }
    })
    .detach();
}

/// Updates `slot` and tracks whether the New chat agent picker is open in `window`.
pub(crate) fn set_open(slot: &mut bool, open: bool, window: &Window, cx: &mut App) {
    *slot = open;
    let id = window.window_handle().window_id();
    ensure_cleanup(cx);
    let open_set = &mut cx.default_global::<OpenPickers>().0;
    if open {
        open_set.insert(id);
    } else {
        open_set.remove(&id);
    }
}

/// Returns `true` while the New chat agent picker is open in `window`.
pub fn is_picker_open(window: &Window, cx: &App) -> bool {
    let id = window.window_handle().window_id();
    cx.try_global::<OpenPickers>()
        .is_some_and(|open| open.0.contains(&id))
}

/// Closes the New chat agent picker in `window`, returning `true` if it was open.
pub fn dismiss_picker(window: &mut Window, cx: &mut App) -> bool {
    if !is_picker_open(window, cx) {
        return false;
    }
    let id = window.window_handle().window_id();
    cx.default_global::<OpenPickers>().0.remove(&id);
    window.refresh();
    true
}

#[derive(Default)]
struct SearchToggleHandles(HashMap<WindowId, FocusHandle>);

impl Global for SearchToggleHandles {}

/// Element wrapper that attaches a persistent `FocusHandle` to the sidebar search toggle
/// so closing sidebar search with `Escape` can return focus to it (`portal-sidebar-head.tsx:177`).
#[derive(IntoElement)]
pub(crate) struct TrackedSearchToggle(Stateful<Div>);

impl RenderOnce for TrackedSearchToggle {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let handle = window
            .use_keyed_state("sidebar-search-toggle-focus", cx, |_, cx| cx.focus_handle())
            .read(cx)
            .clone();
        let win = window.window_handle().window_id();
        ensure_cleanup(cx);
        cx.default_global::<SearchToggleHandles>()
            .0
            .insert(win, handle.clone());
        self.0.track_focus(&handle)
    }
}

/// Wraps the sidebar search toggle button so [`focus_search_toggle`] can focus it.
pub(crate) fn track_search_toggle(button: Stateful<Div>) -> TrackedSearchToggle {
    TrackedSearchToggle(button)
}

/// Moves keyboard focus to the sidebar search toggle button in `window`, if mounted.
pub fn focus_search_toggle(window: &mut Window, cx: &mut App) -> bool {
    let win = window.window_handle().window_id();
    let handle = cx
        .try_global::<SearchToggleHandles>()
        .and_then(|map| map.0.get(&win).cloned());
    let Some(handle) = handle else {
        return false;
    };
    window.focus(&handle, cx);
    true
}

/// Returns `true` when the sidebar search toggle button currently holds keyboard focus.
pub fn is_search_toggle_focused(window: &Window, cx: &App) -> bool {
    let win = window.window_handle().window_id();
    cx.try_global::<SearchToggleHandles>()
        .and_then(|map| map.0.get(&win))
        .is_some_and(|handle| handle.is_focused(window))
}

/// Returns uppercase keycap tokens for native `session.new` (`mod+n`), matching
/// `28e866ada7` `combo.ts:216-248` and `portal-sidebar.css:246` (`text-transform: uppercase`).
pub(crate) const fn new_chat_shortcut_keys(is_macos: bool) -> [&'static str; 2] {
    if is_macos {
        ["⌘", "N"]
    } else {
        ["CTRL", "N"]
    }
}

/// The keys that start a new chat now, or none when the user removed the shortcut.
pub(crate) fn current_new_chat_keys() -> Vec<String> {
    let upper = |k: String| k.to_uppercase();
    let default = || {
        new_chat_shortcut_keys(cfg!(target_os = "macos"))
            .map(str::to_owned)
            .to_vec()
    };
    let keys = wings_ui::shortcuts::tokens("session.new").unwrap_or_else(default);
    keys.into_iter().map(upper).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Context, Render, TestAppContext, VisualTestContext, div};

    struct Host;
    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            track_search_toggle(div().id("search-btn"))
        }
    }

    #[gpui::test]
    fn closed_windows_are_removed_from_pickers_and_search_handles(cx: &mut TestAppContext) {
        let main = cx.add_window(|_, _| Host);
        let mut vmain = VisualTestContext::from_window(main.into(), cx);
        let _ = vmain.refresh();
        let mut slot = false;
        let _ = main.update(cx, |_, w, cx| set_open(&mut slot, true, w, cx));
        for _ in 0..15 {
            let win = cx.add_window(|_, _| Host);
            let mut vcx = VisualTestContext::from_window(win.into(), cx);
            let _ = vcx.refresh();
            let mut s = false;
            let _ = win.update(cx, |_, w, cx| {
                set_open(&mut s, true, w, cx);
                w.remove_window();
            });
            drop(vcx);
            cx.run_until_parked();
        }
        let (pickers, handles) = cx.read(|cx| {
            let p = cx.try_global::<OpenPickers>().map_or(0, |s| s.0.len());
            let h = cx
                .try_global::<SearchToggleHandles>()
                .map_or(0, |s| s.0.len());
            (p, h)
        });
        assert_eq!((pickers, handles), (1, 1), "closed windows must be evicted");
    }
}
