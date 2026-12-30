//! One cached GPUI view per displayed protocol view. The window remains the
//! only owner of chrome, navigation, tab persistence and the live pump.
use super::{WingsWorkspace as Ws, bind_cb, cached_panes, find_glue, workspace_scroll};
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_client::helpers::{focus_view_guard, restore_view_guard};
use gpui::prelude::FluentBuilder;
use gpui::{
    AnyElement, App, AppContext, BorrowAppContext, Context, Entity, FocusHandle,
    InteractiveElement, IntoElement, ParentElement, StyleRefinement, Styled, Window, div,
};
use std::collections::HashMap;
#[path = "chat_groups.rs"]
pub(crate) mod groups;
#[path = "chat_missing.rs"]
mod missing;
#[path = "chat_work.rs"]
pub(crate) mod work;
use std::rc::Rc;
use wings_protocol::core::{Client, PaneRevision};
use wings_shell::model::{ShellAction, action_handler};
use wings_shell::split_frame::{SeamHandler, SplitArea, SplitFocus, render_splits_with_focus};
use wings_shell::split_layout::SplitLayout;

#[derive(Clone)]
pub(crate) struct Owner {
    pub(crate) window: gpui::WeakEntity<Ws>,
    pub(crate) chrome: FocusHandle,
    retired: Rc<std::cell::Cell<bool>>,
    generation: u64,
    binding: u64,
    epoch: u128,
    gateway: String,
    agent: String,
    /// The stored chat, or the draft of one that was not sent yet.
    chat: String,
    pub(crate) view: u64,
}

/// Whether text typed for an owner still has its place.
#[derive(Clone, Copy, PartialEq)]
enum Fit {
    Same,
    /// The same chat, while its agent has no address.
    Away,
    Other,
}

impl Owner {
    fn of(
        generation: u64,
        client: &Client,
        view: u64,
        window: gpui::WeakEntity<Ws>,
        chrome: FocusHandle,
    ) -> Option<Self> {
        let tab = client.tabs.get(client.index_of(view)?)?;
        Some(Self {
            window,
            chrome,
            retired: Default::default(),
            generation,
            binding: tab.binding,
            epoch: client.pane_connection_epoch(tab),
            gateway: client.gateway_url_for(tab)?.into(),
            agent: tab.profile.clone(),
            chat: if tab.chat.stored.is_empty() {
                tab.draft_key.clone()
            } else {
                tab.chat.stored.clone()
            },
            view,
        })
    }
    /// A reconnect advances the binding and the epoch of a chat that is still
    /// the same one. Neither says whose text it is, so compare what does.
    fn fit(&self, generation: u64, cx: &App) -> Fit {
        let Some(c) = cx.try_global::<Pcg>().map(|g| &g.0) else {
            return Fit::Other;
        };
        let Some(tab) = c.index_of(self.view).and_then(|i| c.tabs.get(i)) else {
            return Fit::Other;
        };
        let chat = if self.chat.is_empty() {
            tab.chat.stored.is_empty() && tab.draft_key.is_empty()
        } else {
            tab.owns_session(&self.chat) || tab.draft_key == self.chat
        };
        if generation != self.generation || tab.profile != self.agent || !chat {
            return Fit::Other;
        }
        match c.gateway_url_for(tab) {
            Some(url) if url == self.gateway => Fit::Same,
            Some(_) => Fit::Other,
            None => Fit::Away,
        }
    }
    pub(crate) fn current(&self, generation: u64, cx: &App) -> bool {
        if self.retired.get() || generation != self.generation {
            return false;
        }
        let Some(c) = cx.try_global::<Pcg>().map(|g| &g.0) else {
            return false;
        };
        c.index_of(self.view)
            .and_then(|i| c.tabs.get(i))
            .is_some_and(|tab| {
                tab.binding == self.binding
                    && c.pane_connection_epoch(tab) == self.epoch
                    && tab.profile == self.agent
                    && c.gateway_url_for(tab) == Some(&self.gateway)
            })
    }
}

#[derive(Default)]
pub(crate) struct Host {
    area: SplitArea,
    zones: wings_shell::tab_drag::Zones,
    slots: HashMap<u64, Slot>,
    reading: HashMap<u64, workspace_scroll::Bookmark>,
    focus: std::cell::OnceCell<FocusHandle>,
    /// Chats that stayed away after "Retry".
    tried: std::collections::HashSet<u64>,
    /// Some pane has something to read, also while its connection is gone.
    filled: bool,
}
struct Slot {
    chat: Entity<Ws>,
    owner: Owner,
    drawn: Option<PaneRevision>,
    panel: std::cell::Cell<u64>,
    /// Tells the client that this chat is on screen, front or not.
    _shown: Option<std::sync::Arc<()>>,
    _toasts: gpui::Subscription,
}
impl Drop for Slot {
    fn drop(&mut self) {
        self.owner.retired.set(true);
    }
}

impl Ws {
    /// A remount after reconnect may have the same session and tab names.
    pub(crate) fn front_editor_id(&self) -> Option<gpui::EntityId> {
        let host = self.live.splits.as_ref()?.host.as_ref()?;
        Some(host.slots.get(&self.front_chat()?)?.chat.entity_id())
    }
    /// Panes own the editors, also while a page or a room covers them.
    pub(crate) fn split_mounted(&self) -> bool {
        self.live.splits.as_ref().is_some_and(|l| l.host.is_some())
    }
    /// During reconnect a split is still on screen but its editor may be
    /// retired. A missing editor is not permission to use the flat input.
    pub(crate) fn showing_split(&self) -> bool {
        self.split_mounted()
            && self.shell.active_nav.is_native()
            && !crate::workspace_mutations::group_chat_glue::has_active_room(self)
            && !self.show_connect()
    }
    pub(crate) fn split_rebinding(&self, cx: &App) -> bool {
        self.showing_split() && self.front_pane(cx).is_none()
    }
    /// The front pane has no editor at all, not even a retired one.
    pub(crate) fn front_missing(&self) -> bool {
        self.showing_split() && self.front_editor_id().is_none()
    }
    /// The connect card replaces every chat. Next to one that can be read,
    /// an empty chat shows its own connection state instead.
    pub(crate) fn split_has_text(&self) -> bool {
        let host = self.live.splits.as_ref().and_then(|l| l.host.as_ref());
        host.is_some_and(|h| h.filled)
    }
    pub(crate) fn front_pane(&self, cx: &App) -> Option<Entity<Ws>> {
        if !self.showing_split() {
            return None;
        }
        let host = self.live.splits.as_ref()?.host.as_ref()?;
        let slot = host.slots.get(&self.front_chat()?)?;
        slot.owner
            .current(self.live.connection_generation, cx)
            .then(|| slot.chat.clone())
    }
    pub(crate) fn on_front<R>(
        &self,
        cx: &mut Context<Self>,
        run: impl FnOnce(&mut Self, &mut Context<Self>) -> R,
    ) -> Option<R> {
        let pane = self.front_pane(cx)?;
        pane.update(cx, |chat, cx| {
            let mut out = None;
            chat.chat_action(cx, |chat, cx| out = Some(run(chat, cx)));
            out
        })
    }
    /// The view shown by this window, not necessarily the app's selected tab.
    /// The window's navigation, status and secondary surfaces share this source.
    pub(crate) fn front_chat(&self) -> Option<u64> {
        if let Some(layout) = self.live.splits.as_ref().filter(|l| l.host.is_some()) {
            return layout.tree.chat_of(layout.tree.focused_tab())?.parse().ok();
        }
        super::draft_store::displayed_view_id(self)
    }
    // No sidebar, tab list, bridge, preferences, secondary navigation or window
    // lifecycle. Pin this view only while reading its agent's selected state.
    pub(crate) fn project_bound_pane(&mut self, cx: &mut Context<Self>) -> bool {
        use crate::live_project::{current_epoch_s, project_active_tab};
        use crate::live_project_rows::{build_live_status_bar, project_models_and_effort};
        let Some(owner) = self
            .chat_owner
            .as_ref()
            .filter(|o| o.current(self.live.connection_generation, cx))
        else {
            return false;
        };
        let view = owner.view;
        let Some(prev) = cx
            .update_global::<Pcg, _>(|g, _| focus_view_guard(&mut g.0, view).map(|(_, prev)| prev))
        else {
            return false;
        };
        let c = &cx.global::<Pcg>().0;
        let tab = &c.tabs[c.selected];
        let now = current_epoch_s();
        let phase = c.phase_for(tab);
        self.connection_mode = crate::live_client::LiveState::mode_from_phase(phase);
        self.live.last_phase = Some(phase);
        let ws = &mut self.workspace;
        ws.active_profile.clone_from(&tab.profile);
        ws.is_online = phase == wings_protocol::core::Phase::Online;
        let page = crate::workspace::workspace_scroll::timeline_glue::display::take(
            &mut self.live,
            &mut ws.transcript,
        );
        project_active_tab(c, tab, &mut self.live, ws, now, false);
        crate::status_stack_glue::sync_client_status_stack(
            c,
            &mut self.live.subagent_polls,
            &mut ws.composer,
            now.saturating_mul(1000),
        );
        project_models_and_effort(c, &mut self.live, ws);
        crate::workspace::workspace_scroll::timeline_glue::display::restore(
            page,
            c,
            &mut self.live,
            &mut ws.transcript,
        );
        self.shell.status_bar = build_live_status_bar(c, &ws.host_label);
        // The warning belongs to this agent, not the front window's status bar.
        crate::interface_mode::follow_simple_mode(self, cx);
        self.sync_live_attachments(cx);
        self.sync_live_draft(cx);
        crate::prompt_suggestion_glue::sync_composer_input_suggestion(self, cx);
        cx.update_global::<Pcg, _>(|g, _| restore_view_guard(&mut g.0, prev));
        self.watch_wait(cx);
        true
    }
    /// The window does this for its own chat alone.
    fn watch_wait(&mut self, cx: &mut Context<Self>) {
        use crate::workspace_actions::session_actions::connection_notice_glue as notice;
        let Some(target) = notice::note_waiting(self, cx) else {
            return;
        };
        cx.spawn(async move |weak, cx| {
            let timer = cx.background_executor().timer(notice::PAUSED_NOTICE_DELAY);
            timer.await;
            let _ = weak.update(cx, |ws, cx| {
                if notice::still_waiting(ws, &target) && ws.project_bound_pane(cx) {
                    cached_panes::redraw_chat(ws, cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }
    /// A retired editor can still deliver a platform commit or mouse-up.
    pub(crate) fn chat_current(&self, cx: &App) -> bool {
        self.chat_owner.as_ref().is_none_or(|owner| {
            owner.current(self.live.connection_generation, cx)
                && super::draft_store::displayed_view_id(self) == Some(owner.view)
        })
    }
}

impl Slot {
    // Shared preference writes notify windows, not cached children. Copy
    // only the settings here: mode warnings and suggestions are view-local.
    fn sync_preferences(&self, root: &Ws, cx: &mut Context<Ws>) {
        let chat = self.chat.read(cx);
        let prefs = &root.workspace.transcript;
        let target = &chat.workspace.transcript;
        let predict = !root.live.composer_autopredict_disabled;
        if chat.workspace.composer.status_ui.simple == crate::interface_mode::is_simple(cx)
            && target.hide_welcome == prefs.hide_welcome
            && target.reasoning_collapsed_by_default == prefs.reasoning_collapsed_by_default
            && chat.live.composer_autopredict_disabled == root.live.composer_autopredict_disabled
        {
            return;
        }
        self.chat.update(cx, |chat, cx| {
            chat.chat_action(cx, |chat, cx| {
                let target = &mut chat.workspace.transcript;
                target.hide_welcome = prefs.hide_welcome;
                target.reasoning_collapsed_by_default = prefs.reasoning_collapsed_by_default;
                crate::interface_mode::follow_simple_mode(chat, cx);
                crate::prompt_suggestion_glue::apply_autopredict_pref(chat, Some(predict), cx);
                cx.notify();
            });
        });
    }

    // The window lists the agents. A pane only knows its own agent's key.
    fn sync_agent(&self, root: &Ws, cx: &mut Context<Ws>) {
        let chat = &self.chat.read(cx).workspace;
        let key = &chat.active_profile;
        let near = root.workspace.agents.iter();
        let near = near.map(|a| &a.card).find(|card| card.profile == *key);
        let far = || crate::remote_tabs::agent_name(&root.workspace, key);
        let Some(name) = near.map(|card| card.display_name.clone()).or_else(far) else {
            return;
        };
        if chat.transcript.agent_name != name {
            self.chat.update(cx, |chat, cx| {
                chat.chat_action(cx, |chat, cx| {
                    let ws = &mut chat.workspace;
                    ws.composer.placeholder = wings_composer::model::portal_placeholder(&name);
                    ws.transcript.agent_name = name;
                    crate::prompt_suggestion_glue::sync_composer_input_suggestion(chat, cx);
                    cx.notify();
                });
            });
        }
    }

    // File cards say whether the window's right panel shows their file.
    fn sync_panel(&self, root: &Ws, cx: &mut Context<Ws>) {
        let mark = crate::right_panel::files::card::panel_mark(root);
        if self.panel.replace(mark) != mark {
            self.chat.update(cx, |chat, cx| {
                cached_panes::redraw_chat(chat, cx);
                cx.notify();
            });
        }
    }

    // Audio capture and transcription belong to the window. Only the bound
    // editor displays its live strip; never start another capture on a leaf.
    fn sync_voice(&self, root: &Ws, cx: &mut Context<Ws>) {
        let source = &root.workspace.composer;
        let front = root.front_chat() == Some(self.owner.view)
            && self.owner.current(root.live.connection_generation, cx);
        let idle = wings_composer::voice_ui::VoiceUi {
            unavailable: source.voice.unavailable,
            ..Default::default()
        };
        let ui = if front { &source.voice } else { &idle };
        let active = front && source.voice_active;
        let transcribing = front && source.transcribing;
        let target = &self.chat.read(cx).workspace.composer;
        if target.voice_active != active
            || target.transcribing != transcribing
            || &target.voice != ui
        {
            self.chat.update(cx, |chat, cx| {
                let composer = &mut chat.workspace.composer;
                composer.voice_active = active;
                composer.transcribing = transcribing;
                composer.voice.clone_from(ui);
                chat.sync_live_draft(cx);
                cx.notify();
            });
        }
    }

    fn new(root: &Ws, owner: Owner, cx: &mut Context<Ws>) -> Self {
        let chat_view = owner.view;
        let chat = cx.new(|cx| Ws::new_pane(root, owner.clone(), cx));
        let _shown = cx.global_mut::<Pcg>().0.show_pane(chat_view);
        let mut overlays = 0;
        let _toasts = cx.observe(&chat, move |root, chat, cx| {
            let open = crate::focus_return::open_workspace_mask(chat.read(cx));
            if open != overlays {
                overlays = open;
                if root.front_editor_id() == Some(chat.entity_id()) {
                    cx.notify();
                }
            }
            if chat.read(cx).shell.toasts.is_empty() {
                return;
            }
            let items = chat.update(cx, |ws, _| std::mem::take(&mut ws.shell.toasts));
            if !chat.read(cx).chat_current(cx) {
                return;
            }
            for mut item in items {
                if item.id.is_empty() || item.id.starts_with("toast-") {
                    item.id = format!("toast-{}", root.next_toast_id);
                    root.next_toast_id += 1;
                } else {
                    item.id = format!("{}-{chat_view}", item.id);
                }
                root.shell.push_toast(item);
            }
            cached_panes::redraw_chrome(root, cx);
        });
        Self {
            chat,
            owner,
            drawn: None,
            panel: Default::default(),
            _shown,
            _toasts,
        }
    }
    /// Keep the editor of the same chat across a reconnect, as a flat window
    /// does. Handlers painted for the old binding stay retired.
    fn rebind(&mut self, root: &Ws, cx: &mut Context<Ws>) -> bool {
        let generation = root.live.connection_generation;
        if self.owner.fit(generation, cx) != Fit::Same {
            return false;
        }
        let c = &cx.global::<Pcg>().0;
        let old = &self.owner;
        let Some(owner) = Owner::of(
            generation,
            c,
            old.view,
            old.window.clone(),
            old.chrome.clone(),
        ) else {
            return false;
        };
        self.owner.retired.set(true);
        self.chat.update(cx, |ws, cx| {
            ws.chat_owner = Some(Box::new(owner.clone()));
            cx.notify();
        });
        self.owner = owner;
        self.drawn = None;
        true
    }
    fn sync(&mut self, root: &Ws, cx: &mut Context<Ws>) {
        let view = self.owner.view;
        let c = &cx.global::<Pcg>().0;
        let Some(tab) = c.index_of(view).and_then(|i| c.tabs.get(i)) else {
            return;
        };
        let stamp = c.pane_revision(tab);
        // Plugin progress is not a gateway receipt. A slow handler can reveal
        // the explicit send action without changing any message or draft.
        let chat = self.chat.read(cx);
        let ui = &chat.workspace.composer.queue_ui;
        let held = &tab.queue.held;
        let waiting_changed = (!ui.waiting.is_empty()
            || !held.sends.is_empty()
            || held.skippable().is_some())
            && (ui.plugin_delay.as_ref().map(|(_, name)| name) != c.waiting_for_plugin.as_ref()
                || ui.skip_plugins.as_deref() != held.skippable()
                || ui.waiting != held.waiting_ids());
        if !waiting_changed && self.drawn.as_ref() == Some(&stamp) && chat.theme == root.theme {
            return;
        }
        if self.chat.update(cx, |ws, cx| {
            ws.theme = root.theme;
            let ready = ws.project_bound_pane(cx);
            if ready {
                if waiting_changed {
                    cached_panes::redraw_chat(ws, cx);
                }
                cx.notify();
            }
            ready
        }) {
            self.drawn = Some(stamp);
        }
    }
}

impl Host {
    #[cfg(test)]
    pub(crate) fn chat(&self, view: u64) -> Entity<Ws> {
        self.slots[&view].chat.clone()
    }

    pub(crate) fn panes(&self) -> Vec<(u64, Entity<Ws>)> {
        self.slots
            .iter()
            .map(|(&v, s)| (v, s.chat.clone()))
            .collect()
    }

    fn sync(&mut self, root: &mut Ws, tree: &SplitLayout, cx: &mut Context<Ws>) {
        let ids: Vec<_> = tree
            .on_screen()
            .into_iter()
            .filter_map(|s| s.parse::<u64>().ok())
            .collect();
        let generation = root.live.connection_generation;
        let before: Vec<_> = self.slots.keys().copied().collect();
        self.slots.retain(|v, s| {
            if ids.contains(v) && (s.owner.current(generation, cx) || s.rebind(root, cx)) {
                return true;
            }
            if work::park(root, s, cx)
                && let Some(mark) = workspace_scroll::Bookmark::capture(s.chat.read(cx))
            {
                self.reading.insert(*v, mark);
            }
            false
        });
        for view in before.iter().filter(|v| !self.slots.contains_key(v)) {
            dismiss_jump_toast(root, *view, cx);
        }
        for view in before.iter().filter(|v| !ids.contains(v)) {
            cx.global_mut::<Pcg>().0.pane_closed(*view);
        }
        self.reading
            .retain(|v, _| root.live.tab_view_ids.values().any(|open| open == v));
        for view in ids {
            if !root.live.tab_view_ids.values().any(|id| *id == view) {
                continue;
            }
            // Resuming a saved chat advances its binding. Do this before
            // capturing the handle that the editor and retained callbacks use.
            let c = &cx.global::<Pcg>().0;
            if c.index_of(view).is_some_and(|at| c.tabs[at].is_asleep()) {
                let woke = cx.update_global::<Pcg, _>(|g, _| {
                    let c = &mut g.0;
                    let old = c.tabs.get(c.selected).map(|t| t.view_id);
                    let ok = c.index_of(view).is_some_and(|at| c.select_silent(at));
                    restore_view_guard(c, old);
                    ok
                });
                if !woke {
                    continue;
                }
            }
            if !self.slots.contains_key(&view) {
                let c = &mut cx.global_mut::<Pcg>().0;
                if let Some(i) = c.index_of(view) {
                    let tab = &mut c.tabs[i];
                    if tab.chat.stored.is_empty()
                        && tab.draft_key.is_empty()
                        && !wings_protocol::remote_owner::is_remote(&tab.profile)
                    {
                        tab.own_draft_key();
                    }
                }
            }
            let Some(owner) = Owner::of(
                root.live.connection_generation,
                &cx.global::<Pcg>().0,
                view,
                cx.weak_entity(),
                root.focus.clone(),
            ) else {
                continue;
            };
            let slot = self
                .slots
                .entry(view)
                .or_insert_with(|| Slot::new(root, owner, cx));
            slot.sync(root, cx);
            work::restore(root, slot, cx);
            if let Some(mark) = self.reading.remove(&view) {
                slot.chat.update(cx, |ws, _| mark.apply(ws));
            }
        }
        self.tried.retain(|view| !self.slots.contains_key(view));
        self.filled = self.slots.values().any(|slot| {
            let page = &slot.chat.read(cx).workspace.transcript;
            page.session_loading || !page.messages.is_empty()
        });
    }
}

fn jump_toast_id(view: u64) -> String {
    let base = workspace_scroll::timeline_glue::navigation::wanted::TOAST_ID;
    format!("{base}-{view}")
}

pub(crate) fn dismiss_jump_toast(root: &mut Ws, view: u64, cx: &mut Context<Ws>) {
    if root.shell.dismiss_toast(&jump_toast_id(view)) {
        cached_panes::redraw_chrome(root, cx);
    }
}

pub(crate) fn clear_splits(ws: &mut Ws) {
    if let Some(host) = ws.live.splits.take().and_then(|l| l.host) {
        for view in host.slots.keys().copied() {
            ws.shell.dismiss_toast(&jump_toast_id(view));
        }
    }
}

pub(crate) fn sync(ws: &mut Ws, cx: &mut Context<Ws>) {
    work::sync(ws, cx);
    let Some(mut layout) = ws.live.splits.take() else {
        return;
    };
    if cx.has_global::<crate::window_tabs::splits::entry::SplitChats>() {
        layout.host.get_or_insert_with(Default::default);
    }
    if let Some(host) = &mut layout.host {
        host.sync(ws, &layout.tree, cx);
    }
    ws.live.splits = Some(layout);
}

pub(super) fn render(ws: &mut Ws, window: &Window, cx: &mut Context<Ws>) -> Option<AnyElement> {
    let layout = ws.live.splits.as_ref()?;
    let host = layout.host.as_ref()?;
    let tree = &layout.tree;
    let scope = host.focus.get_or_init(|| cx.focus_handle()).clone();
    let weak = cx.weak_entity();
    let resize: SeamHandler = Rc::new(move |drag, w, cx| {
        let _ = weak.update(cx, |ws, cx| {
            if let Some(layout) = &mut ws.live.splits
                && drag.apply(&mut layout.tree)
            {
                crate::window_tabs::keep(ws, w, cx);
                cx.notify();
            }
        });
    });
    host.zones.begin(window.window_handle().window_id(), cx);
    let widths = groups::pane_widths(ws, tree, host.area.get(), window);
    let mut bodies = HashMap::new();
    for pane in tree.panes() {
        let view = tree.chat_of(pane.active())?.parse::<u64>().ok()?;
        // One chat that cannot open is no reason to take the others away.
        let slot = host.slots.get(&view);
        let owner = slot.map(|s| s.owner.clone());
        let width = widths.get(&pane.id()).copied();
        let (bar, bounds) = groups::header(ws, tree, pane, view, width, owner.as_ref(), cx)?;
        let child = if let Some(slot) = slot {
            slot.sync_preferences(ws, cx);
            slot.sync_agent(ws, cx);
            slot.sync_voice(ws, cx);
            slot.sync_panel(ws, cx);
            slot.chat
                .clone()
                .cached(StyleRefinement::default().size_full())
                .into_any_element()
        } else {
            missing::body(view, host.tried.contains(&view), &ws.theme, cx)
        };
        let body = div()
            .id(("chat-slot", view))
            .size_full()
            .debug_selector(move || format!("chat-slot-{view}"))
            .capture_any_mouse_down(cx.listener(move |ws, _, w, cx| {
                let generation = ws.live.connection_generation;
                if owner.as_ref().is_some_and(|o| !o.current(generation, cx)) {
                    return;
                }
                if let Some((id, _)) = ws.live.tab_view_ids.iter().find(|(_, v)| **v == view)
                    && !ws.shell.active_tab().is_some_and(|t| &t.id == id)
                {
                    ws.handle_shell_action(ShellAction::SelectTab(id.clone()), w, cx);
                }
            }))
            .child(child);
        let group = div()
            .size_full()
            .flex()
            .flex_col()
            .when(crate::layout_editor::is_open(ws), |el| {
                el.border_1()
                    .border_color(ws.theme.focus_ring().opacity(0.45))
            })
            .child(bar)
            .child(
                div()
                    .w_full()
                    .min_h_0()
                    .flex_1()
                    .overflow_hidden()
                    .child(body),
            );
        let frame = div()
            .size_full()
            .on_children_prepainted(move |parts, _, _| bounds.set(parts.first().copied()))
            .child(group);
        bodies.insert(pane.id(), frame.into_any_element());
    }
    let root = ws.focus.clone();
    let focus = SplitFocus::new(&scope, move |w, cx| w.focus(&root, cx));
    let frame = render_splits_with_focus(
        Rc::new(tree.clone()),
        bodies,
        &host.area,
        &ws.theme,
        &resize,
        Some(focus),
    );
    Some(
        div()
            .size_full()
            .track_focus(&scope)
            .child(frame)
            .into_any_element(),
    )
}

/// The window's housekeeping reads for its own dormant editor. Every pane has
/// rows of its own that count seconds or wait for a read.
pub(crate) fn tick(root: &Ws, w: &mut Window, cx: &mut Context<Ws>) {
    if !root.showing_split() {
        return;
    }
    for chat in panes(root) {
        chat.update(cx, |chat, cx| {
            chat.chat_action(cx, |chat, cx| {
                crate::subagent_glue::tick_polls(chat, w, cx);
                crate::status_stack_glue::bg_sync::tick(chat, w, cx);
                crate::live_project_rows::subagent_delegate_sync::tick(chat, w, cx);
            });
        });
    }
}

/// At a start the window's own editor has the keys before its panes are back.
/// It is hidden behind them, so what is typed next must go to the front one.
pub(crate) fn hand_over_focus(ws: &mut Ws, w: &mut Window, cx: &mut Context<Ws>) {
    let hidden = gpui::Focusable::focus_handle(&ws.composer_input, cx).is_focused(w);
    if hidden && ws.front_pane(cx).is_some() {
        ws.focus_composer(w, cx);
    }
}

/// As often as the busiest chat on screen needs.
pub(crate) fn tick_interval(root: &Ws, cx: &App) -> std::time::Duration {
    use crate::live_project_rows::subagent_delegate_sync::tick_interval as of;
    panes(root)
        .iter()
        .map(|chat| of(&root.shell, &chat.read(cx).workspace))
        .chain([of(&root.shell, &root.workspace)])
        .min()
        .unwrap_or_default()
}

fn panes(root: &Ws) -> Vec<Entity<Ws>> {
    let host = root.live.splits.as_ref().and_then(|l| l.host.as_ref());
    host.map(|h| h.slots.values().map(|s| s.chat.clone()).collect())
        .unwrap_or_default()
}

/// The front pane for the floating panel. The window itself is not drawn
/// then, so bring over what its frame would have.
pub(crate) fn for_panel(ws: &Ws, cx: &mut Context<Ws>) -> Option<Entity<Ws>> {
    let pane = ws.front_pane(cx)?;
    let host = ws.live.splits.as_ref()?.host.as_ref()?;
    let slot = host.slots.get(&ws.front_chat()?)?;
    slot.sync_preferences(ws, cx);
    slot.sync_agent(ws, cx);
    slot.sync_voice(ws, cx);
    Some(pane)
}

pub(crate) fn missing_front(ws: &Ws, cx: &Context<Ws>) -> AnyElement {
    let host = ws.live.splits.as_ref().and_then(|l| l.host.as_ref());
    match (host, ws.front_chat()) {
        (Some(host), Some(view)) if ws.front_missing() => {
            missing::body(view, host.tried.contains(&view), &ws.theme, cx)
        }
        _ => div().into_any_element(),
    }
}

pub(super) fn render_leaf(ws: &mut Ws, window: &mut Window, cx: &mut Context<Ws>) -> AnyElement {
    if !ws
        .chat_owner
        .as_ref()
        .is_some_and(|o| o.current(ws.live.connection_generation, cx))
    {
        return div().into_any_element();
    }
    let _ = ws.sync_live_attachment_chips(cx);
    ws.sync_live_draft(cx);
    crate::clarify_input_glue::sync(ws, window, cx);
    crate::prompt_glue::sync(ws, window, cx);
    find_glue::sync_for_render(ws, window, cx);
    workspace_scroll::sync(ws, window, cx);
    let sh = action_handler(bind_cb(cx, Ws::handle_shell_action));
    let stage = ws.chat_stage(false, &sh, window, cx);
    let root = div().size_full().track_focus(&ws.focus).child(stage.center);
    let root = find_glue::attach(ws, root, &ws.theme, window, cx);
    cached_panes::frame(ws, root, cx)
}
