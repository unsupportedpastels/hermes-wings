//! Which chats a window shows side by side: panes of tabs, their order, sizes and focus.
//!
//! This is only the model. It follows Hermes Desktop's rules (`components/pane-shell/tree`,
//! `store/session-states.ts`, `store/session-states/chat-splits.ts`), knows nothing about the
//! gateway, and sends nothing. Chats are named by whatever id the app gives them.
//!
//! One tab, [`Tab::Main`], always exists. Closing its chat brings another open chat into its
//! place, or leaves it blank, so a window never ends up without a pane.

mod geometry;
mod saved;
mod tree;

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

// Local-only identities. Clones start on the same revision, but edits on two
// branches of a snapshot must never mint the same revision.
fn fresh_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

pub(crate) use geometry::Tracks;
pub use geometry::{
    Area, Arrangement, CHAT_MIN_WIDTH, MAIN_MIN_WIDTH_SHARE, PANE_FLOOR, SEAM_STEP,
    SEAM_STEP_LARGE, Seam, SeamKey,
};
pub use tree::{Axis, Edge, Node, Pane, PaneId, Place, Split, SplitId, Tab};
use tree::{Ids, Insert};

/// Closed chats that can be reopened; the oldest is dropped first.
const MAX_CLOSED: usize = 64;
/// Closed chats whose size is remembered; the oldest is dropped first.
const MAX_SHARES: usize = 256;

/// An open chat besides the main one, and where it was docked.
#[derive(Clone, Debug, PartialEq)]
struct OpenChat {
    id: String,
    /// The tab it was placed next to.
    anchor: Tab,
    place: Place,
}

/// The size a pane had when its last tab closed.
#[derive(Clone, Debug, PartialEq)]
struct Share {
    part: f64,
    /// The only tab of the neighbor the size was measured against.
    partner: Option<Tab>,
}

/// A tab that was opened from another one.
#[derive(Clone, Debug, PartialEq)]
struct Opener {
    tab: Tab,
    from: Tab,
}

/// What [`SplitLayout::open`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Opened {
    /// The chat was not open and is now.
    Added,
    /// The chat was open already. It is where it was asked to be, in front and focused.
    Moved,
    /// The chat is the main chat, which stays where it is.
    InMain,
}

/// What [`SplitLayout::close`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Closed {
    /// There was nothing to close.
    Nothing,
    /// The chat's tab is gone.
    Removed,
    /// The main chat closed and this chat took its place.
    MainNow(String),
    /// The main chat closed and no other chat is open: the main tab is a new chat.
    MainBlank,
}

/// The splits of one window.
#[derive(Clone, Debug)]
pub struct SplitLayout {
    epoch: u64,
    pub(crate) revision: u64,
    root: Node,
    ids: Ids,
    main_chat: Option<String>,
    /// Open chats besides the main one. The order decides which one replaces the main chat.
    open: Vec<OpenChat>,
    focused: PaneId,
    /// The tab in front of the focused pane, to find it again if its pane goes away.
    last_tab: Tab,
    closed: Vec<OpenChat>,
    shares: Vec<(String, Share)>,
    openers: HashMap<PaneId, Opener>,
    /// Tabs added behind the front tab and not shown yet.
    pending: HashMap<PaneId, Opener>,
}

impl OpenChat {
    fn repoint(&mut self, old: &Tab, new: &Tab) {
        let place = match &mut self.place {
            Place::Strip { before } => before.as_mut(),
            Place::Edge(_) => None,
        };
        for tab in [Some(&mut self.anchor), place].into_iter().flatten() {
            if tab == old {
                *tab = new.clone();
            }
        }
    }
}

impl Default for SplitLayout {
    fn default() -> Self {
        Self::new(None)
    }
}

impl SplitLayout {
    /// One pane with the main tab, showing `main_chat` or a new chat.
    pub fn new(main_chat: Option<String>) -> Self {
        let mut ids = Ids::default();
        let pane = ids.pane(vec![Tab::Main], Tab::Main);
        Self::from_parts(pane.id, Node::Pane(pane), ids, main_chat)
    }

    fn from_parts(focused: PaneId, root: Node, ids: Ids, main_chat: Option<String>) -> Self {
        let epoch = fresh_id();
        Self {
            epoch,
            revision: epoch,
            root,
            ids,
            main_chat,
            open: Vec::new(),
            focused,
            last_tab: Tab::Main,
            closed: Vec::new(),
            shares: Vec::new(),
            openers: HashMap::new(),
            pending: HashMap::new(),
        }
    }

    // --- Reading -------------------------------------------------------------------------

    /// Namespace for pane and split IDs. New and restored layouts get fresh
    /// epochs; ordinary edits, including reorders, and snapshots keep theirs.
    /// Never persist this value or use it as chat identity.
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// Start a new owner lifetime when reusing a snapshot for another binding
    /// or replacing the current layout with a clone (including undo/rollback).
    pub fn rebind(&mut self) {
        self.epoch = fresh_id();
        self.revision = self.epoch;
    }

    /// The whole tree, for drawing.
    pub fn root(&self) -> &Node {
        &self.root
    }

    /// Every pane in reading order.
    pub fn panes(&self) -> Vec<&Pane> {
        self.root.panes()
    }

    pub fn pane(&self, id: PaneId) -> Option<&Pane> {
        self.root.pane(id)
    }

    /// Whether more than one pane is on screen.
    pub fn is_split(&self) -> bool {
        matches!(self.root, Node::Split(_))
    }

    /// The panes in the top left and top right corners. They carry the window's own controls.
    pub fn corners(&self) -> (PaneId, PaneId) {
        (self.root.corner(false).id, self.root.corner(true).id)
    }

    /// The chat in the main tab; `None` while it is a new chat.
    pub fn main_chat(&self) -> Option<&str> {
        self.main_chat.as_deref()
    }

    /// The chat a tab shows; `None` for a new chat in the main tab.
    pub fn chat_of<'a>(&'a self, tab: &'a Tab) -> Option<&'a str> {
        match tab {
            Tab::Main => self.main_chat(),
            Tab::Chat(id) => Some(id),
        }
    }

    /// The tab showing `chat`.
    pub fn tab_of(&self, chat: &str) -> Option<Tab> {
        if self.main_chat() == Some(chat) {
            return Some(Tab::Main);
        }
        self.at(chat).map(|_| Tab::chat(chat))
    }

    /// The pane holding `chat`, in front or behind another tab.
    pub fn pane_of(&self, chat: &str) -> Option<PaneId> {
        let tab = self.tab_of(chat)?;
        self.root.pane_of(&tab).map(Pane::id)
    }

    /// The chats on screen, in reading order. A new chat in the main tab has no id.
    pub fn on_screen(&self) -> Vec<&str> {
        let panes = self.panes().into_iter();
        panes.filter_map(|p| self.chat_of(&p.active)).collect()
    }

    pub fn focused_pane(&self) -> PaneId {
        self.focused
    }

    /// The tab the sidebar, status strip and side panel follow.
    pub fn focused_tab(&self) -> &Tab {
        &self.last_tab
    }

    fn at(&self, chat: &str) -> Option<usize> {
        self.open.iter().position(|open| open.id == chat)
    }

    fn main_pane(&self) -> &Pane {
        // The main tab is in every tree this type builds or restores.
        self.root
            .pane_of(&Tab::Main)
            .unwrap_or(self.root.corner(false))
    }

    /// The pane a tab shortcut acts on: the one under the pointer, else the focused one, else
    /// the main one, whichever first has at least `tabs` tabs.
    fn target(&self, hovered: Option<PaneId>, tabs: usize) -> Option<&Pane> {
        let first = [hovered, Some(self.focused)].into_iter().flatten();
        first
            .filter_map(|id| self.root.pane(id))
            .chain([self.main_pane()])
            .find(|pane| pane.tabs.len() >= tabs)
    }

    // --- Focus ---------------------------------------------------------------------------

    /// Makes `pane` the focused one. Returns `false` when it is gone.
    pub fn focus(&mut self, pane: PaneId) -> bool {
        let found = self.root.pane(pane).is_some();
        if found {
            self.focused = pane;
            self.remember_focus();
        }
        found
    }

    /// Brings `tab` to the front of its pane and focuses the pane.
    pub fn select(&mut self, tab: &Tab) -> bool {
        let Some(pane) = self.root.pane_of(tab).map(Pane::id) else {
            return false;
        };
        self.activate(pane, tab);
        self.focus(pane)
    }

    /// Shows `chat` if it is open anywhere. Returns `false` when it is not.
    pub fn show(&mut self, chat: &str) -> bool {
        self.tab_of(chat).is_some_and(|tab| self.select(&tab))
    }

    /// Brings the `n`th tab (from 1) to the front, in the first pane with two tabs or more out
    /// of the one under the pointer, the focused one and the main one. The focus stays.
    pub fn select_nth(&mut self, hovered: Option<PaneId>, n: usize) -> Option<Tab> {
        let pane = self.target(hovered, 2)?;
        let (id, tab) = (pane.id, pane.tabs.get(n.checked_sub(1)?)?.clone());
        self.activate(id, &tab);
        Some(tab)
    }

    /// Brings the next or previous tab to the front, going around at the ends. Picks the pane
    /// as [`Self::select_nth`] does.
    pub fn cycle(&mut self, hovered: Option<PaneId>, forward: bool) -> Option<Tab> {
        let pane = self.target(hovered, 2)?;
        let (id, len) = (pane.id, pane.tabs.len());
        let at = pane.tabs.iter().position(|t| *t == pane.active)?;
        let step = if forward { 1 } else { len - 1 };
        let tab = pane.tabs[(at + step) % len].clone();
        self.activate(id, &tab);
        Some(tab)
    }

    fn activate(&mut self, pane: PaneId, tab: &Tab) {
        let mut next = self.root.clone();
        next.set_active(pane, tab);
        self.commit(next);
    }

    fn remember_focus(&mut self) {
        if self.root.pane(self.focused).is_none() {
            let last = self.root.pane_of(&self.last_tab);
            self.focused = last.unwrap_or(self.main_pane()).id;
        }
        if let Some(pane) = self.root.pane(self.focused) {
            self.last_tab = pane.active.clone();
        }
    }

    // --- Opening and moving --------------------------------------------------------------

    /// Opens `chat` at `place` in `pane`, or moves it there when it is open, and focuses it.
    /// Without a pane it goes to the focused one. The main chat stays where it is.
    pub fn open(&mut self, chat: &str, pane: Option<PaneId>, place: Place) -> Opened {
        if self.main_chat() == Some(chat) {
            return Opened::InMain;
        }
        let target = pane.and_then(|id| self.root.pane(id));
        let anchor = match (target, &place) {
            (Some(pane), Place::Strip { .. }) => pane.tabs[0].clone(),
            (Some(pane), Place::Edge(_)) => pane.active.clone(),
            (None, _) => self.last_tab.clone(),
        };
        self.dock(chat, anchor, place)
    }

    fn dock(&mut self, chat: &str, anchor: Tab, place: Place) -> Opened {
        let tab = Tab::chat(chat);
        let opened = if let Some(at) = self.at(chat) {
            if let Some(target) = self.root.pane_of(&anchor).map(Pane::id) {
                self.move_tabs(std::slice::from_ref(&tab), target, &place, &tab);
                (self.open[at].anchor, self.open[at].place) = (anchor, place);
                self.sort_open();
            }
            Opened::Moved
        } else {
            self.add(&tab, &anchor, &place);
            self.open.push(OpenChat {
                id: chat.to_owned(),
                anchor,
                place,
            });
            Opened::Added
        };
        self.select(&tab);
        opened
    }

    /// Adds a new tab behind the front one. Without its anchor it joins the first pane.
    fn add(&mut self, tab: &Tab, anchor: &Tab, place: &Place) {
        let (pane, place) = match self.root.pane_of(anchor) {
            Some(pane) => (pane.id, place),
            None => (self.root.panes()[0].id, &Place::END),
        };
        let kept = self.chat_of(tab).and_then(|chat| self.share_of(chat));
        let share = kept
            .filter(|s| s.partner.as_ref().is_none_or(|p| p == anchor))
            .map_or(0.5, |s| s.part);
        let insert = Insert {
            tab,
            pane,
            place,
            front: false,
            share,
        };
        if let Some(next) = self.root.clone().with(&insert, &mut self.ids) {
            self.commit(next);
        }
    }

    fn move_tabs(&mut self, tabs: &[Tab], pane: PaneId, place: &Place, front: &Tab) -> bool {
        let next = self.root.moved(tabs, pane, place, front, &mut self.ids);
        next.map(|next| self.commit(next)).is_some()
    }

    /// Moves the main tab itself. Only for a new chat: a chat in the main tab stays, and a
    /// Bot's chat leaves with [`Self::move_main_chat`].
    pub fn move_blank_main(&mut self, pane: PaneId, place: Place) -> bool {
        let moved =
            self.main_chat.is_none() && self.move_tabs(&[Tab::Main], pane, &place, &Tab::Main);
        moved && self.select(&Tab::Main)
    }

    /// Gives the main chat a tab of its own at `place`. Another chat takes the main tab, or it
    /// becomes a new chat. Hermes Desktop does this for a Bot's chat only.
    pub fn move_main_chat(&mut self, pane: PaneId, place: Place) -> bool {
        if self.root.pane(pane).is_none() {
            return false;
        }
        let Some(chat) = self.main_chat.take() else {
            return false;
        };
        self.open(&chat, Some(pane), place);
        // The chat that just left must not come straight back.
        if let Some(next) = self.next_for_main().filter(|next| *next != chat) {
            self.close_chat(&next);
            self.main_chat = Some(next);
        }
        true
    }

    /// Shows `chat` where the user is working: in the pane that has it, else in place of the
    /// focused chat. With `keep` the focused chat stays open as a tab; pass it for a chat that
    /// runs, waits for the user, or has a draft. Returns the tab that shows the chat.
    ///
    /// The main chat is always replaced: the app must keep a running one open by itself.
    pub fn show_in_place(&mut self, chat: &str, keep: bool) -> Tab {
        if let Some(tab) = self.tab_of(chat) {
            self.select(&tab);
            return tab;
        }
        let old = self.last_tab.clone();
        // Without a split, or from the main tab, the chat opens in the main tab.
        let replaced = self.chat_of(&old).and_then(|id| self.at(id));
        let Some(at) = replaced.filter(|_| self.is_split()) else {
            return self.show_in_main(chat);
        };
        let new = Tab::chat(chat);
        let before = Place::Strip {
            before: Some(old.clone()),
        };
        // Added before the old tab leaves, or a lone tab's pane would close with its size.
        self.dock(chat, old.clone(), before);
        if keep {
            return new;
        }
        self.remove(&old);
        let last = self.open.len() - 1;
        (self.open[last].anchor, self.open[last].place) =
            (self.open[at].anchor.clone(), self.open[at].place.clone());
        self.open.swap_remove(at);
        self.point_hints_at(&old, &new);
        self.select(&new);
        new
    }

    fn show_in_main(&mut self, chat: &str) -> Tab {
        self.main_chat = Some(chat.to_owned());
        self.select(&Tab::Main);
        Tab::Main
    }

    /// Puts `chat`, or a new chat, in the main tab and shows it. A chat with its own tab
    /// is shown there instead, and the main tab keeps its chat.
    pub fn set_main_chat(&mut self, chat: Option<&str>) -> Tab {
        if let Some(chat) = chat {
            if let Some(tab) = self.tab_of(chat) {
                self.select(&tab);
                return tab;
            }
            return self.show_in_main(chat);
        }
        self.main_chat = None;
        self.select(&Tab::Main);
        Tab::Main
    }

    // --- Closing -------------------------------------------------------------------------

    /// Closes a tab. A pane closes with its last tab and its neighbors take the space.
    pub fn close(&mut self, tab: &Tab) -> Closed {
        if let Tab::Chat(chat) = tab {
            return match self.close_chat(chat) {
                true => Closed::Removed,
                false => Closed::Nothing,
            };
        }
        if let Some(next) = self.next_for_main() {
            self.close_chat(&next);
            self.main_chat = Some(next.clone());
            return Closed::MainNow(next);
        }
        match self.main_chat.take() {
            Some(_) => Closed::MainBlank,
            None => Closed::Nothing,
        }
    }

    /// Closes the front tab of the pane under the pointer, else of the focused one.
    pub fn close_front(&mut self, hovered: Option<PaneId>) -> Closed {
        let tab = self.target(hovered, 1).map(|pane| pane.active.clone());
        tab.map_or(Closed::Nothing, |tab| self.close(&tab))
    }

    fn close_chat(&mut self, chat: &str) -> bool {
        let (tab, Some(at)) = (Tab::chat(chat), self.at(chat)) else {
            return false;
        };
        let mut entry = self.open.remove(at);
        // Among other tabs, it goes back to its slot rather than to where it was first docked.
        if let Some(pane) = self.root.pane_of(&tab)
            && let Some(sibling) = pane.tabs.iter().find(|t| **t != tab)
        {
            let slot = pane.tabs.iter().position(|t| *t == tab);
            entry.anchor = sibling.clone();
            entry.place = Place::Strip {
                before: slot.and_then(|at| pane.tabs.get(at + 1)).cloned(),
            };
        }
        self.closed.push(entry);
        if self.closed.len() > MAX_CLOSED {
            self.closed.remove(0);
        }
        self.remove(&tab);
        true
    }

    fn remove(&mut self, tab: &Tab) {
        self.remember_share(tab);
        if let Some(next) = self.root.clone().without(tab) {
            self.commit(next);
        }
    }

    /// Reopens the tab closed last, where it was. Returns its chat.
    pub fn reopen(&mut self) -> Option<String> {
        while let Some(entry) = self.closed.pop() {
            if self.tab_of(&entry.id).is_none() {
                self.dock(&entry.id, entry.anchor, entry.place);
                return Some(entry.id);
            }
        }
        None
    }

    /// Closes a pane and keeps its tabs: they join the pane of the main tab, or the first
    /// other pane, behind the tab in front there. The last pane stays.
    pub fn close_pane(&mut self, pane: PaneId) -> bool {
        let Some(source) = self.root.pane(pane) else {
            return false;
        };
        let others = || self.panes().into_iter().filter(|p| p.id != pane);
        let main = others().find(|p| p.has(&Tab::Main));
        let Some(target) = main.or_else(|| others().next()) else {
            return false;
        };
        let (id, tabs, front) = (target.id, source.tabs.clone(), target.active.clone());
        let before = source.has(&Tab::Main).then(|| target.tabs[0].clone());
        if !self.move_tabs(&tabs, id, &Place::Strip { before }, &front) {
            return false;
        }
        self.focus(id);
        self.dock_as_stack(id);
        true
    }

    /// Records that the tabs of `pane` now belong together, so a chat reopened or restored
    /// later joins them instead of splitting again.
    fn dock_as_stack(&mut self, pane: PaneId) {
        let Some(pane) = self.root.pane(pane) else {
            return;
        };
        let tabs = pane.tabs.clone();
        let inside = |open: &OpenChat| {
            tabs.contains(&open.anchor)
                || matches!(&open.place, Place::Strip { before: Some(b) } if tabs.contains(b))
        };
        let member = |open: &OpenChat| tabs.contains(&Tab::chat(open.id.as_str()));
        let first = if tabs.contains(&Tab::Main) {
            Tab::Main
        } else {
            pane.active.clone()
        };
        let outside = self.open.iter().find(|o| member(o) && !inside(o));
        let outside = outside.map_or((Tab::Main, Place::Edge(Edge::Right)), |o| {
            (o.anchor.clone(), o.place.clone())
        });
        let mut open = self.open.clone();
        for entry in open.iter_mut().filter(|open| member(open)) {
            if Tab::chat(entry.id.as_str()) != first {
                (entry.anchor, entry.place) = (first.clone(), Place::END);
            } else if inside(entry) {
                (entry.anchor, entry.place) = outside.clone();
            }
        }
        self.open = open;
        self.sort_open();
    }

    // --- Changes made elsewhere ----------------------------------------------------------

    /// Forgets a chat that no longer exists. It cannot be reopened. When it was the main chat,
    /// the main tab becomes a new chat.
    pub fn forget(&mut self, chat: &str) -> bool {
        self.closed.retain(|closed| closed.id != chat);
        self.shares.retain(|(id, _)| id != chat);
        if self.main_chat() == Some(chat) {
            self.main_chat = None;
            return true;
        }
        let Some(at) = self.at(chat) else {
            return false;
        };
        self.open.remove(at);
        if let Some(next) = self.root.clone().without(&Tab::chat(chat)) {
            self.commit(next);
        }
        true
    }

    /// Follows a chat to its new id: a new chat that was saved, or a chat whose id changed. A
    /// chat then open twice keeps the tab that had the new id.
    pub fn rename(&mut self, old: &str, new: &str) -> bool {
        if old == new {
            return false;
        }
        let (from, to) = (Tab::chat(old), Tab::chat(new));
        for closed in &mut self.closed {
            if closed.id == old {
                closed.id = new.to_owned();
            }
            closed.repoint(&from, &to);
        }
        if self.main_chat() == Some(old) {
            self.forget(new);
            self.main_chat = Some(new.to_owned());
            return true;
        }
        let Some(at) = self.at(old) else {
            return false;
        };
        if self.tab_of(new).is_some() {
            return self.forget(old);
        }
        self.open[at].id = new.to_owned();
        self.root.rename(&from, &to);
        self.revision = fresh_id();
        self.point_hints_at(&from, &to);
        if self.last_tab == from {
            self.last_tab = to.clone();
        }
        for opener in self.openers.values_mut().chain(self.pending.values_mut()) {
            for tab in [&mut opener.tab, &mut opener.from] {
                if *tab == from {
                    *tab = to.clone();
                }
            }
        }
        self.shares.retain(|(id, _)| id != new);
        for (id, share) in &mut self.shares {
            if id == old {
                *id = new.to_owned();
            }
            if share.partner.as_ref() == Some(&from) {
                share.partner = Some(to.clone());
            }
        }
        true
    }

    /// Points chats that were docked against `old` at `new`.
    fn point_hints_at(&mut self, old: &Tab, new: &Tab) {
        self.open.iter_mut().for_each(|open| open.repoint(old, new));
    }

    // --- Bookkeeping ---------------------------------------------------------------------

    /// The chat that takes over the main tab: the next one in its strip, else the nearest one
    /// before it, else one from another pane.
    fn next_for_main(&self) -> Option<String> {
        let tabs = &self.main_pane().tabs;
        let at = tabs.iter().position(|t| *t == Tab::Main)?;
        let mut near = tabs[at + 1..].iter().chain(tabs[..at].iter().rev());
        let near = near.find_map(|tab| match tab {
            Tab::Chat(id) => Some(id.clone()),
            Tab::Main => None,
        });
        near.or_else(|| self.open.first().map(|open| open.id.clone()))
    }

    fn sort_open(&mut self) {
        let panes = self.root.panes();
        let tabs: Vec<&Tab> = panes.iter().flat_map(|pane| &pane.tabs).collect();
        let slot = |open: &OpenChat| tabs.iter().position(|t| **t == Tab::chat(open.id.as_str()));
        let mut open = self.open.clone();
        open.sort_by_key(|open| slot(open).unwrap_or(usize::MAX));
        self.open = open;
    }

    fn share_of(&self, chat: &str) -> Option<&Share> {
        let kept = self.shares.iter().find(|(id, _)| id == chat);
        kept.map(|(_, share)| share)
    }

    fn remember_share(&mut self, tab: &Tab) {
        let (Tab::Chat(chat), Some(pane)) = (tab, self.root.pane_of(tab)) else {
            return;
        };
        let Some((split, at)) = self
            .root
            .parent_of(pane.id)
            .filter(|_| pane.tabs.len() == 1)
        else {
            return;
        };
        let next_to = if at > 0 { at - 1 } else { at + 1 };
        let part = split.weights[at] / (split.weights[at] + split.weights[next_to]);
        let partner = match &split.children[next_to] {
            Node::Pane(pane) if pane.tabs.len() == 1 => Some(pane.tabs[0].clone()),
            _ => None,
        };
        // As on Hermes Desktop, a neighbor recorded earlier still counts when this one has
        // no single tab.
        let partner = partner.or_else(|| self.share_of(chat)?.partner.clone());
        let chat = chat.clone();
        self.shares.retain(|(id, _)| *id != chat);
        self.shares.push((chat, Share { part, partner }));
        if self.shares.len() > MAX_SHARES {
            self.shares.remove(0);
        }
    }

    /// Replaces the tree. Closing a tab right after it was opened goes back to the tab it was
    /// opened from; that is worked out here by comparing both trees.
    fn commit(&mut self, mut next: Node) {
        let panes: Vec<Pane> = next.panes().into_iter().cloned().collect();
        self.openers
            .retain(|id, _| panes.iter().any(|p| p.id == *id));
        self.pending
            .retain(|id, _| panes.iter().any(|p| p.id == *id));
        for after in panes {
            let id = after.id;
            let Some(before) = self.root.pane(id) else {
                self.openers.remove(&id);
                self.pending.remove(&id);
                continue;
            };
            if before.active == after.active {
                if let Some(tab) = after.tabs.iter().rfind(|t| !before.has(t)) {
                    let (tab, from) = (tab.clone(), after.active);
                    self.pending.insert(id, Opener { tab, from });
                } else if self.pending.get(&id).is_some_and(|p| !after.has(&p.tab)) {
                    self.pending.remove(&id);
                }
                continue;
            }
            let (opener, pending) = (self.openers.remove(&id), self.pending.remove(&id));
            if !after.has(&before.active) {
                if let Some(opener) = opener
                    && opener.tab == before.active
                    && after.has(&opener.from)
                {
                    next.set_active(id, &opener.from);
                }
                continue;
            }
            let fresh = Opener {
                tab: after.active.clone(),
                from: before.active.clone(),
            };
            if !before.has(&after.active) || pending.as_ref() == Some(&fresh) {
                self.openers.insert(id, fresh);
            }
        }
        if self.root != next {
            self.revision = fresh_id();
        }
        self.root = next;
        self.remember_focus();
    }
}

#[cfg(test)]
mod tests;
