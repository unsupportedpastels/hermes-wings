//! The native content of one chat slot. No window chrome or global key handlers.

use super::{WingsWorkspace, cached_panes, gc, po, stage_pill, workspace_panes, workspace_scroll};
use gpui::{AnyElement, Context, IntoElement, ParentElement, Window};
use wings_composer::view::render_composer_with_bounds;
use wings_shell::frame::{can_center_landing, center_slot_background, render_landing_stage};
use wings_shell::model::ShellActionHandler;
use wings_shell::narrow::Side;
use wings_ui::scale::design;

pub(super) struct ChatStage {
    pub(super) center: AnyElement,
    pub(super) panes: workspace_panes::VisiblePanes,
    pub(super) is_landing: bool,
}

impl WingsWorkspace {
    pub(super) fn chat_stage(
        &mut self,
        covered: bool,
        sh: &ShellActionHandler,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> ChatStage {
        crate::window_tabs::splits::entry::watch(self, window, cx);
        let theme = self.theme;
        let show_connect = self.show_connect();
        let in_group = !show_connect && gc::has_active_room(self);
        let is_l = crate::live_project::session_switch::is_landing_stage;
        let is_landing = !in_group
            && is_l(&self.workspace.transcript, show_connect)
            && !crate::device_consent::asked(self, cx);
        let vh = design(window.viewport_size().height);
        let can_center = can_center_landing(vh, &self.shell);
        let (sb, ov) = (self.shell.shows(Side::Left), self.shell.overview_open);
        let fp = workspace_panes::VisiblePanes::for_native;
        let panes = fp(sb, ov, is_landing, can_center, show_connect);
        if !show_connect
            && !in_group
            && let Some(center) = super::chat_host::render(self, window, cx)
        {
            return ChatStage {
                center,
                panes,
                is_landing: false,
            };
        }
        let inp = Some(self.composer_input.clone().into_any_element());
        let cp_cb = workspace_panes::composer_callback(self, cx);
        let cp_view =
            crate::prompt_suggestion_glue::tab_glue::composer_for_render_checked(self, cx);
        let cp_view = crate::device_consent::make_room(self, cp_view, vh, cx);
        let composer =
            render_composer_with_bounds(&cp_view, inp, &self.trigger_bounds, &theme, cp_cb);
        let composer = crate::right_panel::files::drag::accept(composer, &theme, cx);
        let stage_bg = center_slot_background(is_landing, &theme);
        let center = if let Some(room) = gc::room_stage(self, in_group, &theme, window, cx) {
            room
        } else if panes.centered_landing {
            let greeting = po::landing_greeting(self, &theme);
            let composer = po::measure_composer(composer, po::geometry(self));
            render_landing_stage(greeting, composer, stage_bg).into_any_element()
        } else {
            let scroll = if show_connect {
                workspace_panes::connect_stage(self, stage_bg, cx)
            } else {
                let pad = po::bottom_pad(self, !is_landing);
                cached_panes::chat(self, stage_bg, pad, cx)
            };
            let has_grip = crate::status_stack_glue::has_dock(&self.workspace.composer);
            let (foot, surf_h) =
                workspace_scroll::dock_foot(composer, stage_bg, has_grip, po::geometry(self));
            let foot = self.wrap_dock_foot_with_teammate_waits(foot, stage_bg, &theme, cx);
            let (p, s) = (self.transcript_pill.clone(), self.transcript_scroll.clone());
            let dh = self.transcript_follow.dock_height_cell();
            let pane = self.chat_owner.as_ref().map(|_| cx.weak_entity());
            let foot = workspace_scroll::track_dock_foot(foot, p, s, dh, surf_h, pane);
            let stage = workspace_panes::chat_stage(stage_bg, covered);
            let stage = stage
                .with_dynamic_prepaint_order(|_, _| [1, 0, 2, 3].into_iter().collect())
                .child(scroll)
                .child(foot);
            stage_pill::attach_stage_pill(self, stage, stage_bg, &theme, window, cx)
                .into_any_element()
        };
        let center = crate::stage_texture::over(center, window, cx);
        let center = workspace_panes::wrap_stage(self, center, stage_bg, &theme, sh, window, cx);
        ChatStage {
            center,
            panes,
            is_landing,
        }
    }
}
