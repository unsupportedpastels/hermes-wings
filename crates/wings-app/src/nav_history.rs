//! Back and Forward through the chats and pages a window has shown.

use std::collections::HashMap;
use std::time::Instant;

use gpui::{Context, EntityId, Global, Window};
use wings_shell::model::NavDestination;
use wings_sidebar::model::SidebarAction;

use crate::workspace::WingsWorkspace;

const MAX_ENTRIES: usize = 100;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Place {
    /// `None` is a new, unsaved chat.
    Chat(Option<String>),
    Page(NavDestination, String),
}

/// Visited places, oldest first, and which one is showing.
#[derive(Debug, Default)]
struct History {
    entries: Vec<Place>,
    at: usize,
    /// Where Back or Forward is heading, until the window gets there.
    heading: Option<Place>,
}

impl History {
    fn visit(&mut self, place: Place) {
        if let Some(target) = &self.heading {
            if *target == place {
                self.heading = None;
                return;
            }
            // Still showing the page being left.
            if self.entries.contains(&place) {
                return;
            }
            self.heading = None;
        }
        if self.entries.get(self.at) == Some(&place) {
            return;
        }
        // The window opens on an empty chat before it restores the last one.
        if self.entries == [Place::Chat(None)] {
            self.entries.clear();
        }
        self.entries.truncate(self.at + 1);
        self.entries.push(place);
        if self.entries.len() > MAX_ENTRIES {
            self.entries.remove(0);
        }
        self.at = self.entries.len() - 1;
    }

    fn step(&mut self, by: isize) -> Option<Place> {
        let at = self.at.checked_add_signed(by)?;
        let place = self.entries.get(at)?.clone();
        self.at = at;
        self.heading = Some(place.clone());
        Some(place)
    }
}

#[derive(Default)]
struct Histories(HashMap<EntityId, History>);

impl Global for Histories {}

fn place(ws: &WingsWorkspace) -> Place {
    let nav = ws.shell.active_nav;
    if nav.is_native() {
        return Place::Chat(ws.workspace.active_session_id.clone());
    }
    Place::Page(nav, ws.secondary.active_route.clone().unwrap_or_default())
}

/// Starts recording where `ws` goes.
pub(crate) fn attach(ws: &WingsWorkspace, cx: &mut Context<WingsWorkspace>) {
    let id = cx.entity_id();
    let first = place(ws);
    cx.default_global::<Histories>()
        .0
        .entry(id)
        .or_default()
        .visit(first);
    cx.observe_self(move |ws, cx| {
        let now = place(ws);
        cx.default_global::<Histories>()
            .0
            .entry(id)
            .or_default()
            .visit(now);
    })
    .detach();
    cx.on_release(move |_, cx| {
        cx.default_global::<Histories>().0.remove(&id);
        // A window closed while its page records must not leave shortcuts off elsewhere.
        crate::keymap_glue::set_recording(id, false, cx);
        crate::live_client::fleet_roster_fetch::fleet_sidebar_glue::forget_owner((
            std::thread::current().id(),
            id,
        ));
    })
    .detach();
}

/// Moves `by` places through the window's history. Does nothing at either end.
pub(crate) fn go(
    ws: &mut WingsWorkspace,
    by: isize,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    let id = cx.entity_id();
    let history = cx.default_global::<Histories>().0.entry(id).or_default();
    let Some(target) = history.step(by) else {
        return;
    };
    match target {
        Place::Page(dest, route) => {
            let _ = ws.open_dest_route(dest, &route, window, cx);
        }
        Place::Chat(session) => {
            if !ws.shell.active_nav.is_native() {
                ws.navigate_to(NavDestination::Chats, Instant::now(), window, cx);
            }
            match session {
                Some(id) if ws.workspace.active_session_id.as_ref() != Some(&id) => {
                    ws.handle_sidebar_action(SidebarAction::SelectSession(id), window, cx);
                }
                None if ws.workspace.active_session_id.is_some() => ws.start_new_chat(window, cx),
                _ => {}
            }
        }
    }
    cx.notify();
}

#[cfg(test)]
#[path = "nav_history_tests.rs"]
mod tests;
