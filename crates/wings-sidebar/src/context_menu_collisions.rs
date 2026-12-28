//! Pre-windowing chat-ID collision detection and owner-scoped Unpin menu tracking.
//!
//! Matches pinned Hermes Desktop (`584faaea58acf567bf1df268a33c3773f515804f`)
//! `use-agent-sidebar.ts:387-390`, `simplified-session-identity.ts:17-41`, and
//! `simplified-session-list.tsx:297-310, 689-785, 842-863, 1388-1394`:
//! - Collision inputs are checked once per render over all non-archived loaded rows plus
//!   current-view archived/search rows, before filtering, folding, or windowing.
//! - Untagged ambient rows fold into the home connection (and `"local"` when home is
//!   local); any two connections sharing a trimmed `install_id` fold into one machine.
//! - Lineage aliases (`stored_ids`) are tracked alongside exact `id` so rotation does
//!   not mask a cross-owner collision.
//! - Unpinned twins have no menu/mutation/drag; eligible pinned twins keep an explicit
//!   owner-scoped Unpin-only menu, disabled while a pin write for that owner is pending.

#[cfg(test)]
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::{Mutex, MutexGuard};

use gpui::{Pixels, Point};
use wings_protocol::remote_owner::{decode as decode_fleet_agent_target, is_remote};
use wings_protocol::sidebar_model::{normalize_pin_connection_id, session_owner_connection};
use wings_ui::scale::design;

use crate::context_menu::context_menu_extra::SessionMenuOwner;
use crate::model::{
    BranchClusterModel, ChatRowModel, PreparedQuery, ProjectRowModel, SidebarState,
};
use crate::query::{row_profile, stored_ids};
use unpin::{live_lookup, visit_candidates};

#[path = "context_menu_unpin.rs"]
mod unpin;
pub(crate) use unpin::{
    apply_unpin_owned, block_bare_mutation, full_menu_pin_pending, open_checked_context_menu,
    open_unpin_context_menu, pin_blocked, resolve_open_menu,
};

/// Policy stamped onto projected rows that share an ID (or lineage alias) across owners.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RowActionPolicy {
    /// Explicit resolved owner captured at projection time (never blank).
    pub owner: SessionMenuOwner,
    /// Home connection generation captured at projection time.
    pub generation: u64,
    /// Whether this row may open the explicit owner-scoped Unpin-only menu.
    pub unpin_eligible: bool,
}

impl RowActionPolicy {
    // Keep a full-menu press separate from Unpin-only even for the same owner at generation 0.
    pub(crate) fn element_key(
        policy: Option<&Self>,
        owner: &SessionMenuOwner,
    ) -> gpui::SharedString {
        match policy {
            Some(p) => owner_element_key(&p.owner, p.generation, 0),
            None => owner_element_key(owner, 0, 1),
        }
        .into()
    }

    /// Scopes `id` under `key` when present so swapped owners cannot inherit a press.
    pub(crate) fn scope_id(
        id: gpui::ElementId,
        key: Option<&gpui::SharedString>,
    ) -> gpui::ElementId {
        match key {
            Some(k) => gpui::ElementId::NamedChild(id.into(), k.clone()),
            None => id,
        }
    }

    /// Builds the menu-open action for a chat row given an optional eligible policy.
    pub(crate) fn menu_action(
        policy: Option<&Self>,
        owner: &SessionMenuOwner,
        id: &str,
        pinned: bool,
        anchor: Point<Pixels>,
    ) -> crate::model::SidebarAction {
        match policy {
            Some(p) => crate::model::SidebarAction::OpenUnpinContextMenu {
                session_id: id.to_owned(),
                owner: p.owner.clone(),
                generation: p.generation,
                anchor,
            },
            None => owner.open_menu(id, pinned, anchor),
        }
    }
}

pub(crate) fn owner_element_key(owner: &SessionMenuOwner, generation: u64, seq: u64) -> String {
    let conn = owner.connection_id.as_deref().unwrap_or("");
    let prof = owner.profile.as_deref().unwrap_or("");
    format!("own:{generation}:{seq}:{}:{conn}:{prof}", conn.len())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TrackedMenuMode {
    Full,
    UnpinOnly,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TrackedMenuTarget {
    pub(crate) session_id: String,
    pub(crate) anchor_bits: (u32, u32),
    pub(crate) owner: SessionMenuOwner,
    pub(crate) generation: u64,
    pub(crate) seq: u64,
    pub(crate) mode: TrackedMenuMode,
}

/// Sidecar collision, alias, pending-pin, and open-menu ownership state on [`SidebarState`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RowActionState {
    /// Map of trimmed `connection_id` -> trimmed gateway `install_id`.
    pub connection_install_ids: HashMap<String, String>,
    /// In-flight pin-write keys (`pin_intent_key(conn, profile, id)`).
    pub pending_pin_keys: HashSet<String>,
    /// Current home connection generation (bumped on reconnect/rebind).
    pub generation: u64,
    pub(crate) next_menu_seq: u64,
    pub(crate) menu_target: Option<TrackedMenuTarget>,
    memo: CollisionMemo,
}

/// Resolution of an open ordinary sidebar context menu at render time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ResolvedMenu {
    Full,
    FullPinPending,
    UnpinOnly {
        owner: SessionMenuOwner,
        generation: u64,
        seq: u64,
        pending: bool,
    },
    Stale,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum MachineRef<'a> {
    Install(&'a str),
    Connection(&'a str),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct OwnerRef<'a> {
    machine: MachineRef<'a>,
    profile: &'a str,
}

/// Derived from candidate identities, not titles, timestamps or screen positions.
#[derive(Clone, Debug, Default)]
pub(crate) struct CollisionSnapshot {
    pub(crate) ambiguous: HashSet<String>,
    /// `(profile, exact_id)` pairs currently pinned on the home machine (`!archived`, `!show_archived`).
    pinned_eligible: HashSet<(String, String)>,
    home: String,
    home_install: Option<String>,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ScanCounters {
    pub(crate) scans: usize,
    pub(crate) rows_visited: usize,
    pub(crate) stamp_checks: usize,
    pub(crate) map_builds: usize,
    pub(crate) candidate_visits: usize,
    pub(crate) flag_rows: usize,
}

thread_local! {
    #[cfg(test)]
    static COUNTERS: Cell<ScanCounters> = const { Cell::new(ScanCounters { scans: 0, rows_visited: 0, stamp_checks: 0, map_builds: 0, candidate_visits: 0, flag_rows: 0 }) };
}

#[cfg(test)]
pub(crate) fn reset_scan_counters() {
    COUNTERS.with(|c| c.set(ScanCounters::default()));
}

#[cfg(test)]
pub(crate) fn scan_counters() -> ScanCounters {
    COUNTERS.with(Cell::get)
}

#[cfg(test)]
pub(crate) fn bump_counter(f: impl FnOnce(&mut ScanCounters)) {
    COUNTERS.with(|c| {
        let mut v = c.get();
        f(&mut v);
        c.set(v);
    });
}

fn nonempty(s: &str) -> Option<&str> {
    let s = s.trim();
    (!s.is_empty()).then_some(s)
}

fn anchor_bits(anchor: Point<Pixels>) -> (u32, u32) {
    let norm = |v: Pixels| {
        let f = design(v);
        if f.is_finite() { f.to_bits() } else { 0 }
    };
    (norm(anchor.x), norm(anchor.y))
}

fn home_connection(state: &SidebarState) -> &str {
    normalize_pin_connection_id(state.connection_id.as_deref())
}

pub(crate) fn active_home_profile(state: &SidebarState) -> &str {
    state
        .agents
        .iter()
        .find(|a| a.selected)
        .and_then(|a| nonempty(&a.profile))
        .or_else(|| {
            state
                .selected_agent
                .as_deref()
                .and_then(nonempty)
                .filter(|s| decode_fleet_agent_target(s).is_none())
        })
        .unwrap_or("default")
}

fn machine_ref<'a>(
    resolved_conn: &'a str,
    install_ids: &'a HashMap<String, String>,
) -> MachineRef<'a> {
    install_ids
        .get(resolved_conn)
        .and_then(|id| nonempty(id))
        .map_or(MachineRef::Connection(resolved_conn), MachineRef::Install)
}

fn same_machine_as_home(
    conn: Option<&str>,
    home: &str,
    home_install: Option<&str>,
    install_ids: &HashMap<String, String>,
) -> bool {
    let resolved = session_owner_connection(conn, Some(home));
    let home_ref = home_install.map_or(MachineRef::Connection(home), MachineRef::Install);
    machine_ref(resolved, install_ids) == home_ref
}

// SidebarState exposes mutable vectors, including nested and folded rows. A revision,
// pointer or length alone cannot prove a cached result is still applicable. Compare
// just the participating identities in traversal order, ignoring presentation data.
struct Identity {
    id: String,
    root: Option<String>,
    aliases: Vec<String>,
    connection: String,
    profile: String,
    pin: bool,
}

impl Identity {
    fn ids(&self) -> impl Iterator<Item = &str> {
        std::iter::once(&self.id)
            .chain(&self.root)
            .chain(&self.aliases)
            .filter_map(|s| nonempty(s))
    }
}

#[derive(Default)]
struct Index {
    rows: Vec<Identity>,
    installs: HashMap<String, String>,
    snapshot: CollisionSnapshot,
    token: u64,
    dirty: bool,
    paint: Option<(String, Lookup)>,
    flat_lists: HashMap<String, usize>,
    collided_rows: Vec<usize>,
}

// Derived data belongs to one sidebar, never to a clone or to model equality.
#[derive(Default)]
struct CollisionMemo(Mutex<Index>);

impl Clone for CollisionMemo {
    fn clone(&self) -> Self {
        Self::default()
    }
}
impl PartialEq for CollisionMemo {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}
impl Eq for CollisionMemo {}
impl std::fmt::Debug for CollisionMemo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CollisionMemo")
    }
}

fn index(state: &SidebarState) -> MutexGuard<'_, Index> {
    state.row_actions.memo.0.lock().unwrap()
}

impl Index {
    fn rebuild(&mut self, state: &SidebarState) {
        let home = home_connection(state);
        let installs = &state.row_actions.connection_install_ids;
        if !self.dirty && self.snapshot.home == home && &self.installs == installs {
            return;
        }
        #[cfg(test)]
        bump_counter(|c| c.map_builds += 1);
        let mut seen = HashMap::with_capacity(self.rows.len());
        let mut snap = CollisionSnapshot {
            home: home.to_owned(),
            home_install: installs
                .get(home)
                .and_then(|s| nonempty(s))
                .map(str::to_owned),
            ..Default::default()
        };
        for key in &self.rows {
            let machine = machine_ref(&key.connection, installs);
            let owner = OwnerRef {
                machine,
                profile: &key.profile,
            };
            for id in key.ids() {
                if *seen.entry(id).or_insert(owner) != owner && !snap.ambiguous.contains(id) {
                    snap.ambiguous.insert(id.to_owned());
                }
            }
            if key.pin
                && machine == machine_ref(home, installs)
                && !is_remote(&key.profile)
                && let Some(id) = nonempty(&key.id)
            {
                snap.pinned_eligible
                    .insert((key.profile.clone(), id.to_owned()));
            }
        }
        self.collided_rows.clear();
        if !snap.ambiguous.is_empty() {
            for (at, key) in self.rows.iter().enumerate() {
                if key.ids().any(|id| snap.ambiguous.contains(id)) {
                    self.collided_rows.push(at);
                }
            }
        }
        self.installs.clone_from(installs);
        self.snapshot = snap;
        self.dirty = false;
        self.token = self.token.wrapping_add(1).max(1);
    }
}

enum Lookup {
    Missing,
    Unique(SessionMenuOwner, bool),
    Ambiguous,
}

/// Check the collision index in the existing render-flags walk. For an open
/// menu retain just its matching indices, so painting it needs no second walk.
pub(crate) struct CollisionBuilder<'a> {
    state: &'a SidebarState,
    query: PreparedQuery<'a>,
    home: &'a str,
    active: &'a str,
    index: MutexGuard<'a, Index>,
    pos: usize,
    target: Option<&'a str>,
    matches: Vec<usize>,
}

impl<'a> CollisionBuilder<'a> {
    pub(crate) fn new(state: &'a SidebarState) -> Self {
        #[cfg(test)]
        bump_counter(|c| c.scans += 1);
        let mut index = index(state);
        index.flat_lists.clear();
        Self {
            state,
            query: PreparedQuery::new(&state.search_query),
            home: home_connection(state),
            active: active_home_profile(state),
            index,
            pos: 0,
            target: state
                .context_menu
                .as_ref()
                .and_then(|m| nonempty(&m.session_id)),
            matches: Vec::new(),
        }
    }

    pub(crate) fn active_profile(&self) -> &'a str {
        self.active
    }

    pub(crate) fn position(&self) -> usize {
        self.pos
    }

    pub(crate) fn record_flat_list(&mut self, profile: &str, start: usize) {
        self.index.flat_lists.insert(profile.to_owned(), start);
    }

    fn note_row(&mut self, row: &ChatRowModel, fallback: &str, is_pinned_list: bool) {
        if row.source.trim().eq_ignore_ascii_case("subagent") {
            return;
        }
        #[cfg(test)]
        bump_counter(|c| c.rows_visited += 1);
        let conn = session_owner_connection(row.connection_id.as_deref(), Some(self.home));
        let profile = row_profile(row, fallback);
        let pin = is_pinned_list && !self.state.filter.show_archived && row.pinned && !row.archived;
        let i = self.pos;
        self.pos += 1;
        if let Some(target) = self.target
            && stored_ids(row).any(|id| id == target)
        {
            self.matches.push(i);
        }
        if self.index.rows.get(i).is_some_and(|key| {
            key.id == row.id
                && key.profile == profile
                && key.connection == conn
                && key.pin == pin
                && key.root == row.lineage_root_id
                && key.aliases == row.lineage_ids
        }) {
            return;
        }
        self.index.dirty = true;
        let key = Identity {
            id: row.id.clone(),
            root: row.lineage_root_id.clone(),
            aliases: row.lineage_ids.clone(),
            connection: conn.to_owned(),
            profile: profile.to_owned(),
            pin,
        };
        if let Some(prev) = self.index.rows.get_mut(i) {
            *prev = key;
        } else {
            self.index.rows.push(key);
        }
    }

    pub(crate) fn observe_loaded(
        &mut self,
        row: &'a ChatRowModel,
        fallback: &'a str,
        is_pinned_list: bool,
        messaging_eligible: bool,
    ) {
        if !row.archived
            || (self
                .state
                .filter
                .matches_row(row, !self.query.is_empty(), messaging_eligible)
                && (row.matches_prepared(&self.query)
                    || self.query.matches(row_profile(row, fallback))))
        {
            self.note_row(row, fallback, is_pinned_list);
        }
    }

    pub(crate) fn observe_search(&mut self, messaging_eligible: bool) {
        if self.query.is_empty() {
            return;
        }
        for row in &self.state.chat_list.search.rows {
            if self.state.filter.matches_row(row, true, messaging_eligible) {
                self.note_row(row, "default", false);
            }
        }
    }

    fn conflicting_owners(&self) -> bool {
        let [first, .., last] = self.matches.as_slice() else {
            return false;
        };
        if *last + 1 != self.pos {
            return false;
        }
        let rows = &self.index.rows;
        let ids = &self.state.row_actions.connection_install_ids;
        let a = &rows[*first];
        let b = &rows[*last];
        a.profile != b.profile || machine_ref(&a.connection, ids) != machine_ref(&b.connection, ids)
    }

    fn complete(mut self) -> (MutexGuard<'a, Index>, Lookup) {
        if self.index.rows.len() != self.pos {
            self.index.rows.truncate(self.pos);
            if self.index.rows.capacity() / 4 > self.pos {
                self.index.rows.shrink_to_fit();
            }
            self.index.dirty = true;
        }
        self.index.rebuild(self.state);
        let result = match self.matches.first() {
            None => Lookup::Missing,
            Some(_)
                if self.matches.iter().any(|&i| {
                    self.index.rows[i]
                        .ids()
                        .any(|id| self.index.snapshot.ambiguous.contains(id))
                }) =>
            {
                Lookup::Ambiguous
            }
            Some(&i) => {
                let key = &self.index.rows[i];
                let owner = SessionMenuOwner {
                    profile: Some(key.profile.clone()),
                    connection_id: Some(key.connection.clone()),
                };
                // Reuse the matching identity; painting a busy menu must not walk the shelf again.
                let pending = !self.state.row_actions.pending_pin_keys.is_empty()
                    && unpin::ids_pending(self.state, &owner, key.ids(), None);
                Lookup::Unique(owner, pending)
            }
        };
        (self.index, result)
    }

    pub(crate) fn finish(self) -> (bool, u64) {
        let target = self.target;
        let (mut cache, found) = self.complete();
        cache.paint = target.map(|id| (id.to_owned(), found));
        (!cache.snapshot.ambiguous.is_empty(), cache.token)
    }
}

fn with_snapshot<R>(
    state: &SidebarState,
    token: u64,
    f: impl FnOnce(&CollisionSnapshot) -> R,
) -> R {
    let cache = index(state);
    if token != 0 && cache.token == token && !cache.dirty {
        return f(&cache.snapshot);
    }
    drop(cache);
    let mut b = CollisionBuilder::new(state);
    b.target = None;
    visit_candidates(&mut b);
    f(&b.complete().0.snapshot)
}

fn stamp_row(
    row: &mut ChatRowModel,
    fallback: &str,
    state: &SidebarState,
    snap: &CollisionSnapshot,
) {
    #[cfg(test)]
    bump_counter(|c| c.stamp_checks += 1);
    if !stored_ids(row).any(|id| snap.ambiguous.contains(id)) {
        row.row_actions = None;
        return;
    }
    let resolved_conn = session_owner_connection(row.connection_id.as_deref(), Some(&snap.home));
    let profile = row_profile(row, fallback);
    let on_home = same_machine_as_home(
        Some(resolved_conn),
        &snap.home,
        snap.home_install.as_deref(),
        &state.row_actions.connection_install_ids,
    );
    let unpin_eligible = !state.filter.show_archived
        && row.pinned
        && !row.archived
        && !row.source.trim().eq_ignore_ascii_case("subagent")
        && on_home
        && !is_remote(profile)
        && nonempty(&row.id).is_some_and(|id| {
            snap.pinned_eligible
                .contains(&(profile.to_owned(), id.to_owned()))
        });
    row.row_actions = Some(Arc::new(RowActionPolicy {
        owner: SessionMenuOwner {
            profile: Some(profile.to_owned()),
            connection_id: Some(resolved_conn.to_owned()),
        },
        generation: state.row_actions.generation,
        unpin_eligible,
    }));
}

pub(crate) fn stamp_pinned(state: &SidebarState, rows: &mut [ChatRowModel], token: u64) {
    let active = active_home_profile(state);
    with_snapshot(state, token, |snap| {
        for row in rows {
            stamp_row(row, active, state, snap);
        }
    });
}

/// Only untransformed flat lists have a one-to-one mapping from candidates
/// to displayed clusters. Leave unrelated lists borrowed, and stamp just the
/// known collisions instead of testing thousands of IDs a second time.
pub(crate) fn stamp_flat(
    state: &SidebarState,
    clusters: &mut std::borrow::Cow<'_, [BranchClusterModel]>,
    profile: &str,
    token: u64,
) -> bool {
    let cache = index(state);
    let Some(&start) = cache.flat_lists.get(profile) else {
        return false;
    };
    if cache.token != token || cache.dirty {
        return false;
    }
    let positions = &cache.collided_rows;
    let first = positions.partition_point(|&i| i < start);
    let end = start + clusters.len();
    let fb = nonempty(profile).unwrap_or_else(|| active_home_profile(state));
    for &i in positions[first..].iter().take_while(|&&i| i < end) {
        stamp_row(
            &mut clusters.to_mut()[i - start].parent,
            fb,
            state,
            &cache.snapshot,
        );
    }
    true
}

pub(crate) fn stamp_clusters(
    state: &SidebarState,
    clusters: &mut [BranchClusterModel],
    profile: &str,
    token: u64,
) {
    let fb = nonempty(profile).unwrap_or_else(|| active_home_profile(state));
    with_snapshot(state, token, |snap| {
        for cluster in clusters {
            stamp_row(&mut cluster.parent, fb, state, snap);
            for child in &mut cluster.children {
                stamp_row(child, fb, state, snap);
            }
        }
    });
}

pub(crate) fn stamp_projects(
    state: &SidebarState,
    projects: &mut [ProjectRowModel],
    profile: &str,
    token: u64,
) {
    let fb = nonempty(profile).unwrap_or_else(|| active_home_profile(state));
    with_snapshot(state, token, |snap| {
        for project in projects.iter_mut().filter(|p| p.expanded) {
            if project.clusters.is_empty() {
                for row in &mut project.sessions {
                    stamp_row(row, fb, state, snap);
                }
            } else {
                for cluster in &mut project.clusters {
                    stamp_row(&mut cluster.parent, fb, state, snap);
                    for child in &mut cluster.children {
                        stamp_row(child, fb, state, snap);
                    }
                }
            }
        }
    });
}

/// Checks whether any candidate row matching `session_id` (or its lineage aliases) has a second owner.
pub(crate) fn is_id_ambiguous(state: &SidebarState, session_id: &str) -> bool {
    matches!(live_lookup(state, session_id), Lookup::Ambiguous)
}

fn owners_same(
    a: &SessionMenuOwner,
    b: &SessionMenuOwner,
    home: &str,
    install_ids: &HashMap<String, String>,
) -> bool {
    let ap = a.profile.as_deref().and_then(nonempty).unwrap_or("default");
    let bp = b.profile.as_deref().and_then(nonempty).unwrap_or("default");
    if ap != bp {
        return false;
    }
    let ac = session_owner_connection(a.connection_id.as_deref(), Some(home));
    let bc = session_owner_connection(b.connection_id.as_deref(), Some(home));
    machine_ref(ac, install_ids) == machine_ref(bc, install_ids)
}

fn row_matches_owner_exact(
    row: &ChatRowModel,
    fallback: &str,
    owner: &SessionMenuOwner,
    session_id: &str,
    home: &str,
    install_ids: &HashMap<String, String>,
) -> bool {
    if row.id.trim() != session_id || row.source.trim().eq_ignore_ascii_case("subagent") {
        return false;
    }
    let Some(want_prof) = owner.profile.as_deref().and_then(nonempty) else {
        return false;
    };
    let Some(want_conn) = owner.connection_id.as_deref().and_then(nonempty) else {
        return false;
    };
    if row_profile(row, fallback) != want_prof {
        return false;
    }
    let row_conn = session_owner_connection(row.connection_id.as_deref(), Some(home));
    let owner_conn = session_owner_connection(Some(want_conn), Some(home));
    machine_ref(row_conn, install_ids) == machine_ref(owner_conn, install_ids)
}

/// Returns `true` when `(owner, session_id)` names a currently eligible pinned row on the home machine.
pub(crate) fn is_owner_unpin_eligible(
    state: &SidebarState,
    owner: &SessionMenuOwner,
    session_id: &str,
    install_ids: &HashMap<String, String>,
) -> bool {
    if state.filter.show_archived {
        return false;
    }
    let Some(target) = nonempty(session_id) else {
        return false;
    };
    let Some(want_prof) = owner.profile.as_deref().and_then(nonempty) else {
        return false;
    };
    let Some(want_conn) = owner.connection_id.as_deref().and_then(nonempty) else {
        return false;
    };
    if is_remote(want_prof) {
        return false;
    }
    let home = home_connection(state);
    let home_install = install_ids.get(home).and_then(|s| nonempty(s));
    if !same_machine_as_home(Some(want_conn), home, home_install, install_ids) {
        return false;
    }
    let active = active_home_profile(state);
    state.pinned.iter().any(|row| {
        row.pinned
            && !row.archived
            && row_matches_owner_exact(row, active, owner, target, home, install_ids)
    })
}
