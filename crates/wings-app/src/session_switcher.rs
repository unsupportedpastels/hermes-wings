//! `Ctrl+Tab` between chats (`store/session-switcher.ts`).
//!
//! A quick press goes to the next chat at once. Holding the key, or pressing it again while the
//! modifier is still down, shows the list; letting go of the modifier opens the highlighted chat.

use std::collections::HashSet;
use std::rc::Rc;
use std::time::Duration;
use wings_ui::scale::design;

use gpui::{
    Context, Div, InteractiveElement, KeyDownEvent, KeyUpEvent, ModifiersChangedEvent,
    ParentElement, ScrollHandle, Subscription, Task, Window,
};
use wings_sidebar::model::{ChatRowModel, SidebarAction};
use wings_sidebar::state::SidebarState;
use wings_sidebar::switcher::{SwitcherAction, SwitcherHandler, SwitcherRow, SwitcherView};

use crate::keymap_glue::with_keymap;
use crate::workspace::WingsWorkspace;
use crate::workspace_mutations::norm_profile;

type Cx<'a> = Context<'a, WingsWorkspace>;

/// How long the key is held before the list shows.
const REVEAL: Duration = Duration::from_millis(220);
/// Chats with a key of their own.
const SLOTS: usize = 9;

/// The gesture in progress, if any. Dropping it cancels its timer and focus watch.
#[derive(Default)]
pub(crate) struct Switcher {
    /// The list is on screen.
    open: bool,
    /// One quick press happened and the modifier is still down.
    pending: bool,
    /// The stepping key itself is still down.
    held: bool,
    rows: Vec<SwitcherRow>,
    index: usize,
    /// Key of the press being handled, and of the press that last stepped.
    key_down: String,
    step_key: String,
    scroll: ScrollHandle,
    reveal: Option<Task<()>>,
    blur: Option<Subscription>,
}

impl Switcher {
    pub(crate) fn is_active(&self) -> bool {
        self.open || self.pending
    }

    /// Returns `true` while the switcher popover list is visibly open.
    pub(crate) fn is_open(&self) -> bool {
        self.open
    }

    #[cfg(test)]
    pub(crate) fn set_open_for_test(&mut self, open: bool) {
        self.open = open;
    }

    #[cfg(test)]
    pub(crate) fn set_pending_for_test(&mut self, pending: bool) {
        self.pending = pending;
    }

    fn close(&mut self) {
        let key_down = std::mem::take(&mut self.key_down);
        *self = Self {
            key_down,
            ..Self::default()
        };
    }

    fn show(&mut self) {
        self.pending = false;
        self.open = true;
        self.reveal = None;
        self.scroll.scroll_to_item(self.index);
    }

    fn step(&mut self, step: isize) {
        self.index = wrap(self.index, step, self.rows.len());
        self.scroll.scroll_to_item(self.index);
    }

    /// Closes the switcher and returns the chat a slot key named in it.
    pub(crate) fn take_slot(&mut self, number: usize) -> Option<String> {
        let rows = self.is_active().then_some(&self.rows)?;
        let id = rows.get(number.checked_sub(1)?).map(|r| r.id.clone());
        self.close();
        id
    }
}

fn wrap(at: usize, step: isize, len: usize) -> usize {
    match (len, step > 0) {
        (0, _) => 0,
        (_, true) => (at + 1) % len,
        (_, false) => (at + len - 1) % len,
    }
}

/// The agent's loaded chats, newest first, whatever the sidebar has folded away.
fn recent_rows(sidebar: &SidebarState, active_profile: &str) -> Vec<SwitcherRow> {
    let active = norm_profile(active_profile);
    let own = |row: &&ChatRowModel| {
        !row.archived
            && row
                .profile
                .as_deref()
                .is_none_or(|p| norm_profile(p) == active)
    };
    let clustered = sidebar
        .clusters
        .iter()
        .flat_map(|c| std::iter::once(&c.parent).chain(&c.children));
    let filed = sidebar.projects.iter().flat_map(|p| &p.sessions);
    let mut seen = HashSet::new();
    let mut rows: Vec<&ChatRowModel> = sidebar
        .pinned
        .iter()
        .chain(clustered)
        .chain(filed)
        .filter(own)
        .filter(|row| seen.insert(row.id.as_str()))
        .collect();
    rows.sort_by(|a, b| b.updated_at().total_cmp(&a.updated_at()));
    rows.into_iter()
        .map(|row| SwitcherRow {
            id: row.id.clone(),
            title: row.title.clone(),
            dot: row.dot_state,
        })
        .collect()
}

fn go(ws: &mut WingsWorkspace, id: String, window: &mut Window, cx: &mut Cx<'_>) {
    if !ws.shell.active_nav.is_native()
        || ws.workspace.active_session_id.as_deref() != Some(id.as_str())
    {
        ws.handle_sidebar_or_hover(SidebarAction::SelectSession(id), window, cx);
    }
}

/// One press of the next-chat or previous-chat key.
pub(crate) fn step(ws: &mut WingsWorkspace, step: isize, window: &mut Window, cx: &mut Cx<'_>) {
    let sw = &mut ws.switcher;
    sw.held = true;
    sw.step_key.clone_from(&sw.key_down);
    if sw.open {
        sw.step(step);
        return cx.notify();
    }
    if sw.pending {
        sw.step(step);
        sw.show();
        return cx.notify();
    }
    let rows = recent_rows(&ws.workspace.sidebar, &ws.workspace.active_profile);
    if rows.len() < 2 {
        ws.switcher.close();
        return;
    }
    let open = ws.workspace.active_session_id.as_deref();
    let at = rows.iter().position(|r| Some(r.id.as_str()) == open);
    let index = match at {
        Some(at) => wrap(at, step, rows.len()),
        None if step > 0 => 0,
        None => rows.len() - 1,
    };
    let id = rows[index].id.clone();
    let reveal = cx.spawn(async move |weak, cx| {
        cx.background_executor().timer(REVEAL).await;
        let _ = weak.update(cx, |ws, cx| {
            if ws.switcher.pending && ws.switcher.held {
                ws.switcher.show();
                cx.notify();
            }
        });
    });
    // Without this a switch to another app mid-hold would strand the list: the key-up goes there.
    let blur = cx.observe_window_activation(window, |ws, window, cx| {
        if !window.is_window_active() && ws.switcher.is_active() {
            ws.switcher.close();
            cx.notify();
        }
    });
    let sw = &mut ws.switcher;
    (sw.rows, sw.index, sw.pending) = (rows, index, true);
    (sw.reveal, sw.blur) = (Some(reveal), Some(blur));
    go(ws, id, window, cx);
}

/// Sees every key press first. Returns `true` for the Escape that closes the switcher.
pub(crate) fn before_key(ws: &mut WingsWorkspace, event: &KeyDownEvent, cx: &mut Cx<'_>) -> bool {
    ws.switcher.key_down.clone_from(&event.keystroke.key);
    if event.keystroke.key != "escape" || !ws.switcher.is_active() {
        return false;
    }
    ws.switcher.close();
    cx.stop_propagation();
    cx.notify();
    true
}

fn on_key_up(ws: &mut WingsWorkspace, event: &KeyUpEvent, _: &mut Window, _: &mut Cx<'_>) {
    let sw = &mut ws.switcher;
    if sw.step_key == event.keystroke.key {
        sw.held = false;
        if !sw.open {
            sw.reveal = None;
        }
    }
}

fn on_modifiers(
    ws: &mut WingsWorkspace,
    event: &ModifiersChangedEvent,
    window: &mut Window,
    cx: &mut Cx<'_>,
) {
    let m = event.modifiers;
    crate::palette::follow_modifiers(ws, m.secondary(cx), cx);
    crate::tab_menu_glue::modifiers_changed(ws, m, window, cx);
    if m.control || m.alt || m.platform || !ws.switcher.is_active() {
        return;
    }
    let sw = &ws.switcher;
    let target = sw.rows.get(sw.index).filter(|_| sw.open);
    let target = target.map(|row| row.id.clone());
    ws.switcher.close();
    cx.notify();
    if let Some(id) = target {
        go(ws, id, window, cx);
    }
}

/// Keys printed beside the first chats.
fn slot_keys(cx: &Cx<'_>) -> Vec<Option<String>> {
    let is_macos = cfg!(target_os = "macos");
    let joiner = if is_macos { "" } else { "+" };
    with_keymap(cx, |map| {
        (1..=SLOTS)
            .map(|n| {
                let combo = map
                    .combos(&format!("session.slot.{n}"))
                    .into_iter()
                    .next()?;
                Some(crate::keymap::combo_tokens(&combo, is_macos).join(joiner))
            })
            .collect()
    })
}

/// Wires the key releases the switcher follows and draws it while it is open.
pub(crate) fn attach(ws: &WingsWorkspace, root: Div, window: &Window, cx: &mut Cx<'_>) -> Div {
    let root = root
        .capture_key_up(cx.listener(on_key_up))
        .on_modifiers_changed(cx.listener(on_modifiers));
    let sw = &ws.switcher;
    if !sw.open {
        return root;
    }
    let weak = cx.entity().downgrade();
    let handler: SwitcherHandler = Rc::new(move |action, window, cx| {
        let _ = weak.update(cx, |ws, cx| {
            ws.switcher.close();
            cx.notify();
            if let SwitcherAction::Pick(id) = action {
                go(ws, id, window, cx);
            }
        });
    });
    let view = SwitcherView {
        rows: &sw.rows,
        index: sw.index,
        slot_keys: &slot_keys(cx),
        scroll: &sw.scroll,
        viewport_height: design(window.viewport_size().height),
    };
    root.children(wings_sidebar::switcher::render_switcher(
        &view, &ws.theme, &handler,
    ))
}

#[cfg(test)]
#[path = "session_switcher_tests.rs"]
mod tests;
