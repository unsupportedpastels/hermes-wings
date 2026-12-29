//! Shared helper functions extracted from `workspace.rs` to keep it `<= 800` LOC.

use gpui::{App, Context, Window};
use wings_sidebar::model::{BranchClusterModel as Bc, ChatRowModel as Cr, ProjectRowModel as Pr};
use wings_ui::ThemeMode;

use crate::RuntimeOptions;
use crate::prefs::UiPrefs;
use crate::workspace::{WingsWorkspace, draft_store};

type C<'a> = Context<'a, WingsWorkspace>;
type EditScope = (Option<String>, Option<String>);
type PrefsOut = (String, ThemeMode, Option<bool>);

pub(super) fn bind_cb<A: 'static>(
    cx: &C<'_>,
    f: fn(&mut WingsWorkspace, A, &mut Window, &mut C<'_>),
) -> impl Fn(A, &mut Window, &mut App) + 'static {
    let weak = cx.entity().downgrade();
    move |a, w, cx| {
        let _ = weak.update(cx, |this, cx| {
            if this.chat_current(cx) {
                f(this, a, w, cx)
            }
        });
    }
}

pub(super) fn prune_rows_in(pin: &mut Vec<Cr>, cls: &mut Vec<Bc>, prj: &mut [Pr], sid: &str) {
    pin.retain(|r| r.id != sid);
    for p in prj {
        let n = p.sessions.len();
        p.sessions.retain(|r| r.id != sid);
        p.count = p.count.saturating_sub(n - p.sessions.len());
    }
    cls.retain(|c| c.parent.id != sid);
    cls.iter_mut()
        .for_each(|c| c.children.retain(|ch| ch.id != sid));
}

pub(crate) fn resolve_startup_prefs(options: &RuntimeOptions, saved: &UiPrefs) -> PrefsOut {
    let use_saved = options.state_preset.is_none();
    let req = if use_saved && !options.skin_explicit && !saved.skin.is_empty() {
        saved.skin.as_str()
    } else {
        options.skin.as_str()
    };
    // A saved name was checked when it was read, together with its palette.
    let skin = match crate::theme_glue::builtin_name(req) {
        Some(name) => name.to_owned(),
        None if req == saved.skin => req.to_owned(),
        None => crate::DEFAULT_SKIN.to_owned(),
    };
    let theme_mode = match saved
        .theme_dark
        .filter(|_| use_saved && !options.theme_explicit)
    {
        Some(true) => ThemeMode::Dark,
        Some(false) => ThemeMode::Light,
        None => options.theme_mode,
    };
    (
        skin,
        theme_mode,
        use_saved.then_some(saved.rail_collapsed).flatten(),
    )
}

impl WingsWorkspace {
    pub(crate) fn active_edit_scope(&self) -> EditScope {
        (
            self.shell.active_tab().map(|t| t.id.clone()),
            self.workspace.active_session_id.clone(),
        )
    }

    pub(crate) fn clear_edit_if_scope_changed(&mut self, prev: &EditScope) {
        if self.workspace.composer.editing_message.is_none() {
            return;
        }
        let tab = self.shell.active_tab().map(|t| t.id.as_str());
        let sid = self.workspace.active_session_id.as_deref();
        let tab_changed = prev.0.is_some() && tab != prev.0.as_deref();
        let sid_changed = matches!((prev.1.as_deref(), sid), (Some(a), Some(b)) if a != b)
            || (prev.1.is_some() && sid.is_none());
        if tab_changed || sid_changed {
            self.workspace.composer.editing_message = None;
        }
    }

    pub(crate) fn flush_live_draft_now(&mut self, cx: &mut C<'_>) {
        self.flush_pending_input(cx);
        draft_store::flush_live_draft(self, true, cx);
    }

    pub(crate) fn flush_pending_input(&mut self, cx: &mut C<'_>) {
        if let Some(text) = self.pending_composer_change(cx) {
            super::workspace_panes::note_pending_composer_change(
                self.composer_input.entity_id(),
                cx,
            );
            super::workspace_panes::on_composer_changed(self, &text, cx);
        }
    }

    // GPUI delivers Changed at the end of the outer update. Take only a
    // committed edit of the still-bound owner, never the visible candidate.
    pub(super) fn pending_composer_change(&self, cx: &App) -> Option<String> {
        let view = draft_store::displayed_view_id(self)?;
        if self.composer_owner != Some((self.live.connection_generation, view)) {
            return None;
        }
        self.composer_input
            .read(cx)
            .take_pending_change()
            .map(str::to_owned)
    }

    pub(crate) fn sync_live_draft(&mut self, cx: &mut C<'_>) {
        draft_store::sync_live_draft(self, cx);
        let next = self.live_draft.as_ref().map(|(g, v, _)| (*g, *v));
        // A queued row and the draft it interrupted are different input owners,
        // even when the tab and text match. Retire the old platform adapter too.
        let edit = &self.workspace.composer.queue_ui.editing_id;
        if self.composer_owner == next && self.composer_queue_edit == *edit {
            return;
        }
        self.composer_queue_edit.clone_from(edit);
        let prev = std::mem::replace(&mut self.composer_owner, next);
        let Some((generation, _)) = prev else {
            self.composer_input
                .update(cx, |input, _| input.reset_undo_history());
            return;
        };
        self.workspace.composer.editing_message = None;
        crate::completion_lookup::handoff(self, generation, cx);
        let text = self.workspace.composer.text.clone();
        self.composer_input = self
            .composer_input
            .update(cx, |input, cx| input.next_chat_input(text, cx));
        self.composer_subscription = Self::subscribe_composer(&self.composer_input, cx);
        // Retiring an editor also retires its Up/Down recall cursor. Restore
        // submitted prompts only from the destination's projected transcript.
        if let Some((generation, view)) = next
            && generation == self.live.connection_generation
            && self
                .live
                .last_timeline_rev
                .is_some_and(|(id, _, _)| id == view)
        {
            use crate::prompt_suggestion_glue::trimmed_user_messages;
            use wings_composer::model::prompt_history::MAX_PROMPT_HISTORY;
            let recent = trimmed_user_messages(&self.workspace.transcript.messages)
                .take(MAX_PROMPT_HISTORY)
                .collect::<Vec<_>>();
            self.composer_input.update(cx, |input, _| {
                for text in recent.into_iter().rev() {
                    input.prompt_history_mut().push(text);
                }
            });
        }
        crate::prompt_suggestion_glue::sync_composer_input_suggestion(self, cx);
    }
}

impl super::WingsWorkspace {
    pub(super) fn remove_local_session(&mut self, sid: &str, profile: Option<&str>) {
        let hit = |p: &str| profile.is_none_or(|t| super::norm_profile(p) == t);
        let ws = &mut self.workspace;
        if ws.sessions.get(sid).is_some_and(|r| hit(&r.profile)) {
            ws.sessions.remove(sid);
        }
        let active_hit = hit(&ws.active_profile);
        let (sb, mut no_pin) = (&mut ws.sidebar, Vec::new());
        if active_hit {
            if sb
                .context_menu
                .as_ref()
                .is_some_and(|m| m.session_id == sid)
            {
                sb.dismiss_context_menu();
            }
            prune_rows_in(&mut sb.pinned, &mut sb.clusters, &mut sb.projects, sid);
        }
        for (_, c) in sb.agent_clusters.iter_mut().filter(|(k, _)| hit(k)) {
            prune_rows_in(&mut no_pin, c, &mut [], sid);
        }
        for (_, p) in sb.agent_projects.iter_mut().filter(|(k, _)| hit(k)) {
            prune_rows_in(&mut no_pin, &mut Vec::new(), p, sid);
        }
        for a in ws.agents.iter_mut().filter(|a| hit(&a.card.profile)) {
            prune_rows_in(&mut a.pinned, &mut a.clusters, &mut a.projects, sid);
        }
        super::sss::prune_workspace_project_clusters(ws, sid, profile);
        if !active_hit {
            return;
        }
        let pos = self.shell.tabs.iter().position(|t| t.id == sid);
        let active = self.shell.tabs.iter().any(|t| t.id == sid && t.active);
        self.shell.tabs.retain(|t| t.id != sid);
        self.shell.prune_tab_context_menu();
        if active && !self.shell.tabs.is_empty() && self.shell.active_tab().is_none() {
            let i = pos.unwrap_or(0).min(self.shell.tabs.len() - 1);
            self.shell.tabs[i].active = true;
        }
        if active || self.workspace.active_session_id.as_deref() == Some(sid) {
            self.workspace.composer.editing_message = None;
            self.cancel_voice();
            self.image_lightbox.clear();
            let next = self.shell.active_tab().map(|t| t.id.clone());
            self.workspace
                .select_session(next.as_deref(), Some(&mut self.shell));
        }
    }

    /// Opens the deferred delete confirmation modal for `session_id`.
    pub fn begin_delete_session(&mut self, sid: &str, win: &mut Window, cx: &mut Context<Self>) {
        if self.delete.as_ref().is_some_and(|s| s.busy) {
            return;
        }
        crate::menu_gate::remember_dialog_opener(self, Some(win), cx);
        self.dismiss_sidebar_menus();
        (self.rename, self.image_lightbox.open) = (None, None);
        let (t, ws) = (self.session_title_for(sid), &self.workspace);
        let rec = (!self.is_live_mode()).then(|| ws.sessions.get(sid));
        let p = rec.flatten().map_or(&ws.active_profile, |r| &r.profile);
        self.delete = Some(super::DeleteSessionState::with_profile(
            sid.into(),
            t,
            p.clone(),
        ));
        self.workspace.composer.focused = false;
        self.workspace.sidebar.search_focused = false;
        self.restore_root_focus(Some(win), cx);
        cx.notify();
    }

    /// Closes the delete confirmation modal unless a live delete is in flight.
    pub fn cancel_delete_session(&mut self, window: Option<&mut Window>, cx: &mut Context<Self>) {
        if self.delete.as_ref().is_none_or(|s| s.busy) {
            return;
        }
        self.delete = None;
        crate::menu_gate::restore_dialog_opener(self, window, cx);
        cx.notify();
    }
}
