//! Menu-open, render-time revalidation, pending-pin lookup, and offline unpin reducer.
//!
//! Split from `context_menu_collisions.rs` so both files stay under the 800-LOC cap.

#[cfg(test)]
use super::bump_counter;
use crate::state::render_flags::projects_rows;
use std::collections::HashMap;
use wings_protocol::sidebar_model::is_messaging_source;

use gpui::{Pixels, Point};
use wings_protocol::sidebar_model::{pin_intent_key, session_owner_connection};

use super::{
    CollisionBuilder, Lookup, MachineRef, ResolvedMenu, TrackedMenuMode, TrackedMenuTarget,
    active_home_profile, anchor_bits, home_connection, index, is_owner_unpin_eligible, machine_ref,
    nonempty, owners_same, row_matches_owner_exact,
};
use crate::context_menu::context_menu_extra::SessionMenuOwner;
use crate::context_menu::context_submenu as sub;
use crate::model::{BranchClusterModel, ChatRowModel, SidebarContextMenu, SidebarState};
use crate::query::stored_ids;

fn clusters_iter(clusters: &[BranchClusterModel]) -> impl Iterator<Item = &ChatRowModel> {
    clusters
        .iter()
        .flat_map(|c| std::iter::once(&c.parent).chain(&c.children))
}

// Outside paint we must read current candidates, including offscreen rows. Stop
// as soon as two different owners prove the requested ID cannot be used.
pub(super) fn visit_candidates(b: &mut CollisionBuilder<'_>) -> bool {
    let state = b.state;
    let active = b.active;
    let mut messaging = false;
    let pinned = state.pinned.iter().map(|row| (row, active, true));
    let primary = projects_rows(&state.projects)
        .chain(clusters_iter(&state.clusters))
        .map(|row| (row, active, false));
    let projects = state.agent_projects.iter().flat_map(|(k, ps)| {
        let fb = nonempty(k).unwrap_or(active);
        projects_rows(ps).map(move |r| (r, fb, false))
    });
    let clusters = state.agent_clusters.iter().flat_map(|(k, cs)| {
        let fb = nonempty(k).unwrap_or(active);
        clusters_iter(cs).map(move |r| (r, fb, false))
    });
    for (row, fb, pinned) in pinned.chain(primary).chain(projects).chain(clusters) {
        #[cfg(test)]
        bump_counter(|c| c.candidate_visits += 1);
        if state.filter.hide_messaging && !messaging {
            messaging = is_messaging_source(&row.source);
        }
        b.observe_loaded(row, fb, pinned, messaging);
        if b.conflicting_owners() {
            return true;
        }
    }
    if !b.query.is_empty() {
        for row in &state.chat_list.search.rows {
            #[cfg(test)]
            bump_counter(|c| c.candidate_visits += 1);
            if state.filter.matches_row(row, true, messaging) {
                b.note_row(row, "default", false);
                if b.conflicting_owners() {
                    return true;
                }
            }
        }
    }
    false
}

pub(super) fn live_lookup(state: &SidebarState, id: &str) -> Lookup {
    let Some(target) = nonempty(id) else {
        return Lookup::Missing;
    };
    let mut b = CollisionBuilder::new(state);
    b.target = Some(target);
    b.index.paint = None;
    if visit_candidates(&mut b) {
        return Lookup::Ambiguous;
    }
    b.complete().1
}

/// Checks whether a pin write is currently in flight for `(owner, session_id)` (or a folded alias).
pub(crate) fn is_owner_pin_pending(
    state: &SidebarState,
    owner: &SessionMenuOwner,
    session_id: &str,
) -> bool {
    pin_blocked(state, owner, session_id, None)
}

pub(crate) fn pin_blocked(
    state: &SidebarState,
    owner: &SessionMenuOwner,
    session_id: &str,
    held: Option<&std::collections::HashSet<String>>,
) -> bool {
    if state.row_actions.pending_pin_keys.is_empty() && held.is_none() {
        return false;
    }
    let Some(target) = nonempty(session_id) else {
        return false;
    };
    let home = home_connection(state);
    let install_ids = &state.row_actions.connection_install_ids;
    let active = active_home_profile(state);
    let aliases = state
        .pinned
        .iter()
        .find(|r| row_matches_owner_exact(r, active, owner, target, home, install_ids))
        .into_iter()
        .flat_map(stored_ids);
    ids_pending(state, owner, std::iter::once(target).chain(aliases), held)
}

pub(super) fn ids_pending<'a>(
    state: &SidebarState,
    owner: &SessionMenuOwner,
    mut ids: impl Iterator<Item = &'a str>,
    held: Option<&std::collections::HashSet<String>>,
) -> bool {
    let Some(profile) = owner.profile.as_deref().and_then(nonempty) else {
        return false;
    };
    let home = home_connection(state);
    let owner_conn = session_owner_connection(owner.connection_id.as_deref(), Some(home));
    let install_ids = &state.row_actions.connection_install_ids;
    let owner_machine = machine_ref(owner_conn, install_ids);
    let mut conns: Vec<&str> = vec![home, owner_conn];
    if let MachineRef::Install(inst) = owner_machine {
        for (cid, iid) in install_ids {
            if nonempty(iid) == Some(inst)
                && let Some(c) = nonempty(cid)
                && !conns.contains(&c)
            {
                conns.push(c);
            }
        }
    }
    ids.any(|id| {
        conns.iter().any(|conn| {
            let key = pin_intent_key(Some(conn), Some(profile), id);
            state.row_actions.pending_pin_keys.contains(&key)
                || held.is_some_and(|keys| keys.contains(&key))
        })
    })
}

fn matching_target<'a>(
    state: &'a SidebarState,
    menu: &SidebarContextMenu,
) -> Option<&'a TrackedMenuTarget> {
    let target = state.row_actions.menu_target.as_ref()?;
    (target.session_id == menu.session_id && target.anchor_bits == anchor_bits(menu.anchor))
        .then_some(target)
}

pub(crate) fn full_menu_pin_pending(state: &SidebarState, id: &str) -> bool {
    state.fleet.menu_chat.is_none()
        && state.context_menu.as_ref().is_some_and(|menu| {
            menu.session_id == id
                && matching_target(state, menu).is_some_and(|target| {
                    target.mode == TrackedMenuMode::Full
                        && is_owner_pin_pending(state, &target.owner, id)
                })
        })
}

/// Opens a full context menu only when `session_id` is not ambiguous; otherwise dismisses.
pub(crate) fn open_checked_context_menu(
    state: &mut SidebarState,
    session_id: String,
    pinned: bool,
    anchor: Point<Pixels>,
) -> bool {
    let owner = match live_lookup(state, &session_id) {
        Lookup::Ambiguous => return state.dismiss_menus(),
        Lookup::Missing => None,
        Lookup::Unique(owner, _) => Some(owner),
    };
    let generation = state.row_actions.generation;
    let changed = sub::open_context_menu(state, session_id, pinned, anchor);
    let next_target = match (owner, state.context_menu.as_ref()) {
        (Some(owner), Some(menu)) => {
            state.row_actions.next_menu_seq = state.row_actions.next_menu_seq.wrapping_add(1);
            Some(TrackedMenuTarget {
                session_id: menu.session_id.clone(),
                anchor_bits: anchor_bits(menu.anchor),
                owner,
                generation,
                seq: state.row_actions.next_menu_seq,
                mode: TrackedMenuMode::Full,
            })
        }
        _ => None,
    };
    let target_changed = state.row_actions.menu_target != next_target;
    state.row_actions.menu_target = next_target;
    changed | target_changed
}

/// Opens an owner-scoped Unpin-only context menu after revalidating pin state and generation.
pub(crate) fn open_unpin_context_menu(
    state: &mut SidebarState,
    session_id: String,
    owner: SessionMenuOwner,
    generation: u64,
    anchor: Point<Pixels>,
) -> bool {
    if generation != state.row_actions.generation
        || !is_owner_unpin_eligible(
            state,
            &owner,
            &session_id,
            &state.row_actions.connection_install_ids,
        )
    {
        return state.dismiss_menus();
    }
    let changed = sub::open_context_menu(state, session_id, true, anchor);
    if let Some(menu) = state.context_menu.as_ref() {
        state.row_actions.next_menu_seq = state.row_actions.next_menu_seq.wrapping_add(1);
        state.row_actions.menu_target = Some(TrackedMenuTarget {
            session_id: menu.session_id.clone(),
            anchor_bits: anchor_bits(menu.anchor),
            owner,
            generation,
            seq: state.row_actions.next_menu_seq,
            mode: TrackedMenuMode::UnpinOnly,
        });
        true
    } else {
        state.row_actions.menu_target = None;
        changed
    }
}

/// The row pass and menu paint run under the same immutable sidebar borrow.
/// Consume that pass's result once. Never use it to authorize an action.
pub(crate) fn resolve_open_menu(state: &SidebarState, menu: &SidebarContextMenu) -> ResolvedMenu {
    let paint = index(state).paint.take();
    resolve_menu(state, menu, || {
        paint
            .filter(|(id, _)| id == menu.session_id.trim())
            .map_or_else(
                || live_lookup(state, &menu.session_id),
                |(_, lookup)| lookup,
            )
    })
}

fn resolve_menu(
    state: &SidebarState,
    menu: &SidebarContextMenu,
    lookup: impl FnOnce() -> Lookup,
) -> ResolvedMenu {
    let Some(target) = matching_target(state, menu) else {
        return if matches!(lookup(), Lookup::Ambiguous) {
            ResolvedMenu::Stale
        } else {
            ResolvedMenu::Full
        };
    };
    if target.generation != state.row_actions.generation {
        return ResolvedMenu::Stale;
    }
    match target.mode {
        TrackedMenuMode::Full => {
            let Lookup::Unique(current, pending) = lookup() else {
                return ResolvedMenu::Stale;
            };
            let home = home_connection(state);
            if !owners_same(
                &current,
                &target.owner,
                home,
                &state.row_actions.connection_install_ids,
            ) {
                return ResolvedMenu::Stale;
            }
            if pending {
                ResolvedMenu::FullPinPending
            } else {
                ResolvedMenu::Full
            }
        }
        TrackedMenuMode::UnpinOnly => {
            if !is_owner_unpin_eligible(
                state,
                &target.owner,
                &menu.session_id,
                &state.row_actions.connection_install_ids,
            ) {
                return ResolvedMenu::Stale;
            }
            ResolvedMenu::UnpinOnly {
                owner: target.owner.clone(),
                generation: target.generation,
                seq: target.seq,
                pending: is_owner_pin_pending(state, &target.owner, &menu.session_id),
            }
        }
    }
}

/// Returns `true` when a bare-ID mutation in `SidebarState::apply` must be suppressed.
pub(crate) fn block_bare_mutation(state: &SidebarState, session_id: &str) -> bool {
    let found = live_lookup(state, session_id);
    if matches!(found, Lookup::Ambiguous) {
        return true;
    }
    if let Some(menu) = state.context_menu.as_ref()
        && menu.session_id == session_id
        && matching_target(state, menu).is_some()
        && resolve_menu(state, menu, || found) == ResolvedMenu::Stale
    {
        return true;
    }
    false
}

/// Fixture/offline reducer for [`crate::model::SidebarAction::UnpinOwnedSession`].
pub(crate) fn apply_unpin_owned(
    state: &mut SidebarState,
    session_id: &str,
    owner: &SessionMenuOwner,
    generation: u64,
) -> bool {
    let menu_ok = state.is_unpin_menu_open_for(session_id, owner, generation);
    let eligible = menu_ok
        && generation == state.row_actions.generation
        && is_owner_unpin_eligible(
            state,
            owner,
            session_id,
            &state.row_actions.connection_install_ids,
        )
        && !is_owner_pin_pending(state, owner, session_id);
    if !eligible {
        return if menu_ok {
            state.dismiss_menus()
        } else {
            false
        };
    }
    let Some(target) = nonempty(session_id).map(str::to_owned) else {
        return state.dismiss_menus();
    };
    let home = home_connection(state).to_owned();
    let active = active_home_profile(state).to_owned();
    let install_ids = state.row_actions.connection_install_ids.clone();
    state.dismiss_menus();
    let before = state.pinned.len();
    state
        .pinned
        .retain(|row| !row_matches_owner_exact(row, &active, owner, &target, &home, &install_ids));
    let mut changed = state.pinned.len() != before;
    let clear = |row: &mut ChatRowModel, fb: &str, changed: &mut bool| {
        if row.pinned && row_matches_owner_exact(row, fb, owner, &target, &home, &install_ids) {
            row.pinned = false;
            *changed = true;
        }
    };
    let clear_clusters = |list: &mut [BranchClusterModel], fb: &str, changed: &mut bool| {
        for c in list {
            clear(&mut c.parent, fb, changed);
            for ch in &mut c.children {
                clear(ch, fb, changed);
            }
        }
    };
    for p in &mut state.projects {
        if p.clusters.is_empty() {
            for r in &mut p.sessions {
                clear(r, &active, &mut changed);
            }
        } else {
            clear_clusters(&mut p.clusters, &active, &mut changed);
        }
    }
    clear_clusters(&mut state.clusters, &active, &mut changed);
    for (k, ps) in &mut state.agent_projects {
        let fb = nonempty(k).unwrap_or(&active).to_owned();
        for p in ps {
            if p.clusters.is_empty() {
                for r in &mut p.sessions {
                    clear(r, &fb, &mut changed);
                }
            } else {
                clear_clusters(&mut p.clusters, &fb, &mut changed);
            }
        }
    }
    for (k, cs) in &mut state.agent_clusters {
        let fb = nonempty(k).unwrap_or(&active).to_owned();
        clear_clusters(cs, &fb, &mut changed);
    }
    for r in &mut state.chat_list.search.rows {
        clear(r, "default", &mut changed);
    }
    changed
}

impl SidebarState {
    /// Returns `true` when the currently open context menu is the Unpin-only menu for
    /// `(owner, session_id, generation)`.
    pub fn is_unpin_menu_open_for(
        &self,
        session_id: &str,
        owner: &SessionMenuOwner,
        generation: u64,
    ) -> bool {
        let Some(menu) = self.context_menu.as_ref() else {
            return false;
        };
        if self.fleet.menu_chat.is_some() {
            return false;
        }
        let Some(target) = matching_target(self, menu) else {
            return false;
        };
        target.mode == TrackedMenuMode::UnpinOnly
            && target.session_id == session_id
            && target.owner == *owner
            && target.generation == generation
    }

    /// Returns `true` when `(owner, session_id)` names a currently eligible pinned row on the
    /// home machine using `install_ids` for alias folding.
    pub fn is_owner_unpin_eligible(
        &self,
        owner: &SessionMenuOwner,
        session_id: &str,
        install_ids: &HashMap<String, String>,
    ) -> bool {
        is_owner_unpin_eligible(self, owner, session_id, install_ids)
    }

    /// Returns `true` when `self` currently lists any ambiguous chat ID.
    #[cfg(test)]
    pub(crate) fn has_any_ambiguous(&self) -> bool {
        super::with_snapshot(self, 0, |snap| !snap.ambiguous.is_empty())
    }
}
#[cfg(test)]
#[path = "sidebar_work_tests.rs"]
mod sidebar_work_tests;
