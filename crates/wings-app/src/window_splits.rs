//! Split names belong to the flat tabs of one window. On disk they name
//! agent/chat or agent/draft; in memory they name the exact protocol view.
//! The strip ID is neither: another agent can take it on the next projection.

use super::*;
use crate::live_client::LiveState;
use crate::tabs_file::split_id;
use wings_shell::split_layout::{Place, SplitLayout, Tab};
#[path = "chat_entry.rs"]
pub(crate) mod entry;

pub(crate) struct Layout {
    gateway: String,
    pub(crate) tree: SplitLayout,
    // A saved layout is not itself permission to wake the other chats. The
    // center slot remains single until the window explicitly mounts a host.
    pub(crate) host: Option<crate::workspace::chat_host::Host>,
}

impl Layout {
    pub(crate) fn install(ws: &mut Ws, tree: SplitLayout, cx: &App) -> bool {
        if !tree.is_split() {
            return false;
        }
        let Some(gateway) = cx
            .try_global::<crate::globals::ProtocolClientGlobal>()
            .and_then(|g| g.0.gateway_url())
            .map(str::to_owned)
        else {
            return false;
        };
        if let Some(existing) = ws.live.splits.as_mut()
            && existing.gateway == gateway
            && existing.host.is_some()
        {
            existing.tree = tree;
            return true;
        }
        crate::workspace::chat_host::work::collapse(&mut ws.live);
        ws.live.splits = Some(Box::new(Self {
            gateway,
            tree,
            host: Some(Default::default()),
        }));
        true
    }
}

pub(super) struct Restored {
    pub(super) pins: Vec<u64>,
    layout: Option<Box<Layout>>,
}

impl Restored {
    pub(super) fn new(saved: &SavedWindow, views: &[Option<u64>], client: &Client) -> Self {
        let pins = saved
            .pinned
            .iter()
            .filter_map(|at| views.get(*at).copied().flatten())
            .collect();
        let layout = Layout::restore(saved, views, client).map(Box::new);
        Self { pins, layout }
    }

    pub(super) fn apply(self, ws: &mut Ws) {
        ws.live.pins_to_restore.extend(self.pins);
        ws.live.splits = self.layout;
    }
}

/// The last window closes. Its tabs are for the next start, or for the window
/// the Dock opens next, so they are written before the list of windows empties.
pub(super) fn last_closing(root: &gpui::Entity<Ws>, window: &mut Window, cx: &mut App) {
    let own = root.entity_id();
    if current(cx) {
        let left = root.update(cx, |ws, cx| {
            crate::tab_actions::flush_window_drafts(ws, cx);
            note(ws, own, window, cx);
            let views = &ws.live.tab_view_ids;
            let pins = ws.shell.pinned_tab_ids.iter();
            Restored {
                pins: pins.filter_map(|id| views.get(id).copied()).collect(),
                layout: ws.live.splits.as_ref().map(|s| {
                    Box::new(Layout {
                        gateway: s.gateway.clone(),
                        tree: s.tree.clone(),
                        host: None,
                    })
                }),
            }
        });
        if let Some((path, text)) = to_write(cx) {
            let _ = tabs_file::save(&path, &text);
        }
        global(cx).left = Some(left);
    }
    let state = global(cx);
    state.windows.clear();
    state.closed.insert(own);
    state.save_seq += 1;
}

/// Gives a window opened after the last one closed that one's arrangement.
pub(super) fn take_over(ws: &Ws, window: &mut Window, cx: &mut Context<Ws>) -> bool {
    let Some(left) = global(cx).left.take() else {
        return false;
    };
    if ws.live.splits.is_some() {
        return false;
    }
    cx.defer_in(window, |ws, window, cx| {
        left.apply(ws);
        ws.sync_live_after(window, cx);
    });
    true
}

impl Layout {
    fn restore(saved: &SavedWindow, views: &[Option<u64>], client: &Client) -> Option<Self> {
        let text = saved.splits.as_deref()?;
        let gateway = client.gateway_url()?.to_owned();
        let mut names = HashMap::new();
        for (tab, view) in saved.tabs.iter().zip(views) {
            // Only a binding granted by restore_tabs or the early-tab handoff
            // can enter this window. Never look up the chat on another owner.
            if let Some(view) = view
                && names.insert(split_id(tab), *view).is_some()
            {
                return None;
            }
        }
        let tree = SplitLayout::restore(text, |id| names.contains_key(id))?;
        let mut tree = tree.map_open(|id| names.get(id).map(u64::to_string))?;
        if let Some(view) = saved.front.and_then(|i| views.get(i).copied().flatten()) {
            tree.show(&view.to_string());
        }
        tree.is_split().then_some(Self {
            gateway,
            tree,
            host: None,
        })
    }

    /// Save only the views that made it into the flat, version-one list.
    /// Empty tabs and remote tabs are not durable under that contract.
    pub(super) fn save(
        &self,
        client: &Client,
        saved: &SavedWindow,
        views: &[u64],
    ) -> Option<String> {
        if client.gateway_url()? != self.gateway {
            return None;
        }
        let names: HashMap<_, _> = views
            .iter()
            .copied()
            .zip(saved.tabs.iter().map(split_id))
            .collect();
        let tree = self
            .tree
            .clone()
            .map_open(|id| names.get(&id.parse::<u64>().ok()?).cloned())?;
        tree.is_split().then(|| tree.save())
    }

    /// Adopt a sidebar replacement before projection removes the previous
    /// view: removing a lone tab first would collapse its whole pane.
    pub(crate) fn select_session(&mut self, c: &mut Client, profile: &str, sid: &str) {
        let tree = &mut self.tree;
        let Some(old) = tree
            .chat_of(tree.focused_tab())
            .and_then(|id| id.parse().ok())
        else {
            return;
        };
        let Some((_, prev)) = focus_view_guard(c, old) else {
            return;
        };
        if c.profile() == profile {
            c.open_session_in_place(sid);
        } else if !c.open_agent_session_in_place(profile, sid) {
            restore_view_guard(c, prev);
            return;
        }
        let Some(tab) = c
            .tabs
            .get(c.selected)
            .filter(|t| t.profile == profile && t.owns_session(sid))
        else {
            return;
        };
        let id = tab.view_id.to_string();
        let kept = c.index_of(old).is_some();
        if kept && tree.focused_tab() == &Tab::Main && tree.tab_of(&id).is_none() {
            tree.open(&id, None, Place::END);
        } else {
            tree.show_in_place(&id, kept);
        }
    }

    fn reconcile(&mut self, client: &Client, ids: &HashMap<String, u64>) -> bool {
        if client.gateway_url() != Some(self.gateway.as_str()) {
            return false;
        }
        let visible: HashSet<_> = ids.values().copied().collect();
        let tree = &mut self.tree;
        // Another chat was opened in place of the one in front. It takes that
        // pane before the old one leaves, or the pane would close with it.
        let gone = |id: &str| !id.parse().is_ok_and(|v| visible.contains(&v));
        if let Some(tab) = client.tabs.get(client.selected)
            && visible.contains(&tab.view_id)
            && tree.tab_of(&tab.view_id.to_string()).is_none()
            && tree.chat_of(tree.focused_tab()).is_some_and(gone)
        {
            tree.show_in_place(&tab.view_id.to_string(), false);
        }
        let retired: Vec<_> = tree
            .panes()
            .into_iter()
            .flat_map(|p| p.tabs())
            .filter_map(|t| tree.chat_of(t))
            .filter(|id| gone(id))
            .map(str::to_owned)
            .collect();
        for id in retired {
            tree.forget(&id);
        }
        if tree.main_chat().is_none() {
            tree.close(&Tab::Main);
        }
        if !tree.is_split() {
            return false;
        }
        for tab in &client.tabs {
            if visible.contains(&tab.view_id) {
                let id = tab.view_id.to_string();
                if tree.tab_of(&id).is_none() {
                    tree.open(&id, None, Place::END);
                }
            }
        }
        if let Some(tab) = client.tabs.get(client.selected) {
            let id = tab.view_id.to_string();
            if tree.chat_of(tree.focused_tab()) != Some(&id) {
                tree.show(&id);
            }
        }
        true
    }
}

/// The gesture is valid only for the lifetime and bindings painted at the
/// press. A retired strip ID can already belong to another agent on release.
pub(super) fn dock(
    ws: &mut Ws,
    ids: &[String],
    drop: wings_shell::tab_drag::GroupDrop,
    window: &mut Window,
    cx: &mut Context<Ws>,
) {
    if drop.initial.is_some() {
        return entry::start(ws, ids, drop, window, cx);
    }
    let Some(layout) = ws.live.splits.as_mut() else {
        return;
    };
    if layout.host.is_none()
        || layout.tree.epoch() != drop.epoch
        || ids.len() != drop.source.len()
        || !ws.shell.active_nav.is_native()
    {
        return;
    }
    let tree = &mut layout.tree;
    let Some(target) = tree.pane_of(&drop.front.to_string()) else {
        return;
    };
    if tree
        .pane(target)
        .and_then(|p| tree.chat_of(p.active()))
        .and_then(|s| s.parse().ok())
        != Some(drop.front)
    {
        return;
    }
    let tabs = ids
        .iter()
        .zip(drop.source)
        .map(|(id, (old, view))| {
            if id != &old || ws.live.tab_view_ids.get(id) != Some(&view) {
                return None;
            }
            tree.tab_of(&view.to_string())
        })
        .collect::<Option<Vec<_>>>();
    let Some(tabs) = tabs else {
        return;
    };
    let Some(front) = ids.first() else {
        return;
    };
    let place = if let Some(edge) = drop.edge {
        Place::Edge(edge)
    } else {
        let before = match drop.before {
            Some(id) => {
                let Some(v) = ws.live.tab_view_ids.get(&id) else {
                    return;
                };
                let Some(tab) = tree.tab_of(&v.to_string()) else {
                    return;
                };
                Some(tab)
            }
            None => None,
        };
        Place::Strip { before }
    };
    if !tree.place_block(&tabs, target, &place) {
        return;
    }
    let was_split = ws.showing_split();
    ws.handle_shell_action(
        wings_shell::model::ShellAction::SelectTab(front.clone()),
        window,
        cx,
    );
    crate::workspace::chat_host::sync(ws, cx);
    if was_split && ws.shell.active_nav.is_native() && !ws.showing_split() {
        ws.focus_composer(window, cx);
    }
    keep(ws, window, cx);
    cx.notify();
}

pub(crate) fn project(client: &Client, live: &mut LiveState) {
    if let Some(layout) = live.splits.as_mut()
        && !layout.reconcile(client, &live.tab_view_ids)
    {
        crate::workspace::chat_host::work::collapse(live);
    }
}

/// An Inbox result is an in-place open: reveal an existing tab, otherwise
/// spend Main (not the most recently focused tile). The bridge still owns
/// validation and the opened view's receipt.
pub(crate) fn page_chat(
    ws: &mut Ws,
    profile: &str,
    sid: &str,
    message: &wings_webview::bridge::PortalBridgeFromWeb,
    cx: &mut Context<Ws>,
) -> bool {
    use crate::secondary::bridge_push_glue::open_page_chat;
    let Some(layout) = ws.live.splits.as_ref().filter(|l| {
        l.host.is_some() && ws.shell.active_nav == wings_shell::model::NavDestination::Inbox
    }) else {
        return open_page_chat(ws, profile, sid, message, cx);
    };
    let Some(main) = layout.tree.main_chat().and_then(|s| s.parse::<u64>().ok()) else {
        return false;
    };
    let Some(prev) =
        cx.update_global::<Pcg, _>(|g, _| focus_view_guard(&mut g.0, main).map(|(_, prev)| prev))
    else {
        return false;
    };
    if !open_page_chat(ws, profile, sid, message, cx) {
        cx.update_global::<Pcg, _>(|g, _| restore_view_guard(&mut g.0, prev));
        return false;
    }
    let c = &cx.global::<Pcg>().0;
    let Some(tab) = c.tabs.get(c.selected) else {
        return false;
    };
    let id = tab.view_id.to_string();
    let Some(layout) = ws.live.splits.as_mut() else {
        return true;
    };
    let tree = &mut layout.tree;
    if tree.tab_of(&id).is_some() {
        tree.show(&id);
    } else if c.index_of(main).is_some() {
        // An unsent draft, busy chat or unanswered question protected Main.
        tree.open(&id, tree.pane_of(&main.to_string()), Place::END);
    } else {
        tree.set_main_chat(Some(&id));
    }
    true
}
