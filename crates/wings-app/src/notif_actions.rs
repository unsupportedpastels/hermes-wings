//! `Notifications` bell popover toggle and `notif:*` commands, right-click status bar command
//! wiring, Machine Settings navigation helper, shared-surface secondary reload guard, and
//! clarify-skip toast helper for [`WingsWorkspace`]. Tray rows come from [`crate::notif_items`].

use std::path::Path;
use std::time::Instant;

use gpui::{Context, Window};
use wings_shell::model::{NavDestination, ToastTone};
use wings_shell::overlays::{HERMES_MOBILE_URL, NOTIF_CMD_PREFIX};
use wings_shell::status_bar::{STATUS_BAR_CMD_PREFIX, apply_status_bar_command};

use crate::bootstrap::resolve_webapp_dir;
use crate::notif_items::{APP_UPDATE_ID, MOBILE_APP_ID, ROUTINE_RESULT_ID};
use crate::runtime::sanitize_error_message;
use crate::secondary::{GATEWAY_SETTINGS_ROUTE, SecondaryRouteRequest, route_for_destination};
use crate::secondary_fallback::{NAV_RETRY_PREFIX, normalize_route_override};
use crate::workspace::WingsWorkspace;

/// The mobile card's second action: move this agent to Hermes Cloud.
const MOBILE_APP_CLOUD: &str = "mobile-app:cloud";
/// `backup-palette.ts` `TRANSFER_SETTINGS_HREF`.
const TRANSFER_SETTINGS_ROUTE: &str = "/settings?tab=backup&section=transfer";

impl WingsWorkspace {
    /// Applies a `statusbar:*` command emitted by the status bar context menu,
    /// persisting changed `hidden_items` / `status_bar_open` preferences and
    /// closing the notification tray when the status bar menu opens.
    pub(crate) fn handle_status_bar_command(
        &mut self,
        cmd_id: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        if !cmd_id.starts_with(STATUS_BAR_CMD_PREFIX) {
            return false;
        }
        let prev_hidden = self.shell.hidden_items.clone();
        let prev_open = self.shell.status_bar_open;
        let prev_order = self.shell.status_order.clone();
        if !apply_status_bar_command(&mut self.shell, cmd_id) {
            return false;
        }
        if self.shell.status_bar_menu.is_some() {
            self.shell.notifications_open = false;
        }
        if self.shell.hidden_items != prev_hidden && self.options.state_preset.is_none() {
            let items: Vec<String> = self.shell.hidden_items.iter().cloned().collect();
            crate::prefs::save_hidden_status_items(&items);
        }
        crate::status_order_glue::keep(self, &prev_order);
        if self.shell.status_bar_open != prev_open || self.shell.hidden_items != prev_hidden {
            self.sync_status_bar(cx);
        }
        if self.shell.status_bar_open != prev_open {
            self.persist_ui_prefs();
        }
        cx.notify();
        true
    }

    /// Opens `"/settings?tab=gateway"` on `Settings` without bouncing via `Connections`.
    pub(crate) fn open_gateway_settings_page(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.open_settings_route(GATEWAY_SETTINGS_ROUTE, w, cx);
    }

    fn launch_secondary_route(
        &mut self,
        destination: NavDestination,
        route: Option<&str>,
        now: Instant,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<bool, String> {
        self.ensure_bridge_pump(window, cx);
        self.sync_secondary_context();
        let webapp_dir = resolve_webapp_dir(self.options.webapp_dir.as_deref());
        let home = crate::remote_tabs::home_profile(self).to_owned();
        let req = SecondaryRouteRequest {
            destination,
            theme: self.theme,
            profile: &home,
            session_id: self.workspace.active_session_id.as_deref(),
            webapp_dir: webapp_dir.as_deref(),
            gateway_display_url: self.gateway_url.as_deref(),
        };
        let had_page = self.secondary.has_page(cx);
        let opened = self
            .secondary
            .open_route_path_with_now(req, route, now, window, cx);
        crate::workspace_actions::closed_page::opened(self, had_page, cx);
        opened
    }

    /// Starts the web process for `page` while the user still points at its button.
    pub(crate) fn make_page_ahead(
        &mut self,
        destination: NavDestination,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.ensure_bridge_pump(window, cx);
        self.sync_secondary_context();
        let webapp_dir = resolve_webapp_dir(self.options.webapp_dir.as_deref());
        let home = crate::remote_tabs::home_profile(self).to_owned();
        let request = SecondaryRouteRequest {
            destination,
            theme: self.theme,
            profile: &home,
            session_id: self.workspace.active_session_id.as_deref(),
            webapp_dir: webapp_dir.as_deref(),
            gateway_display_url: self.gateway_url.as_deref(),
        };
        self.secondary
            .make_ahead(request, Instant::now(), window, cx)
    }

    /// Opens an explicit `Settings` route override on the shared secondary slot.
    pub(crate) fn open_settings_route(&mut self, r: &str, w: &mut Window, cx: &mut Context<Self>) {
        let _ = self.open_dest_route(NavDestination::Settings, r, w, cx);
    }

    pub(crate) fn open_dest_route(
        &mut self,
        d: NavDestination,
        r: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<bool, String> {
        if r == crate::self_update::ROUTE && crate::self_update::open() {
            return Ok(true);
        }
        self.shell.select_nav(d);
        self.shell.show_tab_bar = false;
        let res = self.launch_secondary_route(d, Some(r), Instant::now(), w, cx);
        cx.notify();
        res
    }

    /// Handles `nav:retry:<route>` from the fallback card, preserving deep links.
    pub(crate) fn handle_nav_retry_command(
        &mut self,
        cmd: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(raw) = cmd.strip_prefix(NAV_RETRY_PREFIX) else {
            return false;
        };
        let route = normalize_route_override(Some(raw), "");
        if route.is_empty() || route == "/" || route.starts_with("//") {
            return true;
        }
        let dest = retry_dest(self.shell.active_nav, &route);
        let st = self.secondary.status(cx);
        let same = st.mounted && st.note.is_none() && st.route.as_deref() == Some(route.as_str());
        let res = self.open_dest_route(dest, &route, w, cx);
        if res.is_ok() && same && self.secondary.last_note.is_none() {
            let _ = self.secondary.retry_active_route(self.theme, w, cx);
        }
        true
    }

    /// Toggles the anchored `Notifications` bell popover without leaving the current route.
    pub(crate) fn open_notifications(
        &mut self,
        _: Instant,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_notifications_with_prefs(None, cx);
    }
    pub(crate) fn open_notifications_with_prefs(
        &mut self,
        p: Option<&Path>,
        cx: &mut Context<Self>,
    ) {
        let sh = &mut self.shell;
        (sh.status_bar_menu, sh.context_usage_panel, sh.tab_menu_open) = (None, None, false);
        if self.shell.notifications_open {
            self.shell.notifications_open = false;
            return cx.notify();
        }
        self.live.tray.closed();
        self.shell.notifications_open = true;
        self.sync_notifications(p);
        cx.notify();
    }

    /// Handles `notif:*` commands emitted by the notification tray popover
    /// (`notif:close`, `notif:dismiss:{id}`, `notif:mark-all-read`,
    /// `notif:activate:{id}`).
    pub(crate) fn handle_notification_command(
        &mut self,
        cmd_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(rest) = cmd_id.strip_prefix(NOTIF_CMD_PREFIX) else {
            return false;
        };
        if rest == "activate:free-tier-notice" {
            self.open_tray_notice(window, cx);
            cx.notify();
            return true;
        }
        if rest == "close" {
            self.live.tray.closed();
            self.shell.notifications_open = false;
            cx.notify();
            return true;
        }
        if rest == "mark-all-read" {
            self.mark_notifications_read(None, None);
            cx.notify();
            return true;
        }
        if self.handle_guidance_command(rest, window, cx) {
            return true;
        }
        if let Some(id) = rest.strip_prefix("dismiss:") {
            self.dismiss_notification(id, None);
            if id.trim() == crate::notif_items::USAGE_STATS_ID {
                self.put_usage_question_away(cx);
            }
            cx.notify();
            return true;
        }
        if let Some(target) = rest.strip_prefix("activate:") {
            let id = target.split(':').next().unwrap_or(target);
            if self.open_guidance(target, window, cx) {
                return true;
            }
            self.mark_notifications_read(Some(id), None);
            self.shell.notifications_open = false;
            if self.open_waiting(target, window, cx) {
                cx.notify();
                return true;
            }
            if matches!(target, ROUTINE_RESULT_ID | APP_UPDATE_ID | MOBILE_APP_CLOUD) {
                crate::focus_return::suppress_closing_restore(self);
            }
            match target {
                ROUTINE_RESULT_ID => {
                    self.navigate_to(NavDestination::Routines, Instant::now(), window, cx);
                }
                APP_UPDATE_ID => {
                    self.navigate_to(NavDestination::Updates, Instant::now(), window, cx);
                }
                MOBILE_APP_ID => crate::workspace_actions::browser_pane::open_external(
                    self,
                    HERMES_MOBILE_URL,
                    cx,
                ),
                MOBILE_APP_CLOUD => self.open_settings_route(TRANSFER_SETTINGS_ROUTE, window, cx),
                _ => {}
            }
            cx.notify();
            return true;
        }
        false
    }

    /// Opens `dest` in the shared secondary surface slot and forces a reload
    /// when staying on an unchanged, clean secondary route (such as re-clicking
    /// the active secondary rail destination).
    pub(crate) fn open_secondary_route(
        &mut self,
        prev_nav: NavDestination,
        dest: NavDestination,
        now: Instant,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let prev_route = self.secondary.status(cx).route;
        self.workspace.transcript.approval_ui.menu = None;
        let prev_had_note = self.secondary.last_note.is_some();
        let was_mounted = self.secondary.active_count(cx) > 0;
        let is_dirty = self
            .secondary
            .with_host(cx, |host| host.is_dirty())
            .unwrap_or(false);

        let res = self.launch_secondary_route(dest, None, now, window, cx);
        let next_route = self.secondary.status(cx).route;
        let route_unchanged = prev_route.is_some() && prev_route == next_route;
        if res.is_ok()
            && was_mounted
            && !prev_nav.is_native()
            && !prev_had_note
            && !is_dirty
            && self.secondary.last_note.is_none()
            && (prev_nav == dest || route_unchanged)
        {
            let _ = self.secondary.retry_active_route(self.theme, window, cx);
        }
    }

    /// Pushes the confirmation toast for `TranscriptAction::AnswerClarify`,
    /// showing `"Skipped"` instead of `"Answer sent"` when the answer is blank.
    pub(crate) fn push_clarify_toast(&mut self, answer: String) {
        if answer.trim().is_empty() {
            self.push_toast("Skipped", None, ToastTone::Neutral);
        } else {
            let secret = self.secondary.active_secret();
            let msg =
                Some(sanitize_error_message(&answer, &[secret.as_str()])).filter(|s| !s.is_empty());
            self.push_toast("Answer sent", msg, ToastTone::Success);
        }
    }
}

fn retry_dest(cur: NavDestination, route: &str) -> NavDestination {
    let fits = |(_, r): (_, &str)| {
        let s = route.strip_prefix(r);
        r == route || s.is_some_and(|t| t.starts_with(['&', '?', '/']))
    };
    if !cur.is_native() && route_for_destination(cur).is_some_and(fits) {
        return cur;
    }
    let seg = route.trim_start_matches('/').split(['/', '?']).next();
    let by_seg =
        |d| route_for_destination(d).is_some_and(|(_, r)| Some(r.trim_start_matches('/')) == seg);
    NavDestination::ALL
        .iter()
        .copied()
        .find(|&d| by_seg(d))
        .unwrap_or(NavDestination::Settings)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::Instant;

    use gpui::{BorrowAppContext, KeyDownEvent, Keystroke};
    use wings_overview::model::{OverviewAction, RoutineResult, RoutineRowModel};
    use wings_shell::model::{NavDestination as ND, ShellAction as ShA, ToastTone, UpdatePhase};
    use wings_sidebar::model::SidebarAction;
    use wings_transcript::model::{
        ClarifyCardModel, MessageRole, TranscriptAction, TranscriptMessage,
    };

    use super::{APP_UPDATE_ID, MOBILE_APP_ID, ROUTINE_RESULT_ID, TRANSFER_SETTINGS_ROUTE};
    use crate::delete_modal::DeleteSessionState;
    use crate::fixture_loader::LoadedWorkspace;
    use crate::globals::{WebViewHostGlobal, register_globals, webview_count};
    use crate::prefs::load_notification_ledger_from;
    use crate::secondary::{GATEWAY_SETTINGS_ROUTE, route_for_destination};
    use crate::workspace::{ConnectionMode, WingsWorkspace};
    use crate::{RuntimeOptions, install_test_guards};

    fn make_temp_webapp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("wings-notif-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir webapp");
        std::fs::write(dir.join("index.html"), b"<!doctype html><html></html>")
            .expect("write index.html");
        dir
    }

    fn open_ws(
        cx: &mut gpui::TestAppContext,
        webapp: Option<PathBuf>,
    ) -> gpui::WindowHandle<WingsWorkspace> {
        let opts = RuntimeOptions {
            fixture_mode: true,
            webapp_dir: webapp,
            ..RuntimeOptions::default()
        };
        cx.update(|cx| register_globals(cx, opts.clone(), None));
        cx.add_window(|_, cx| {
            let ws = LoadedWorkspace::empty(None);
            WingsWorkspace::from_loaded(ws, ConnectionMode::Fixture, opts, cx)
        })
    }

    fn run(id: &str) -> Option<RoutineResult> {
        Some(RoutineResult {
            execution_id: id.into(),
            finished_at: "2026-12-17T09:00:00Z".into(),
        })
    }

    fn esc_event() -> KeyDownEvent {
        KeyDownEvent {
            keystroke: Keystroke::parse("escape").expect("escape keystroke"),
            is_held: false,
            prefer_character_input: false,
        }
    }

    #[gpui::test]
    fn notifications_popover_toggles_in_place_and_commands_work(cx: &mut gpui::TestAppContext) {
        install_test_guards();
        let webapp = make_temp_webapp("popover");
        let win = open_ws(cx, Some(webapp.clone()));

        win.update(cx, |ws, w, cx| {
            ws.shell.status_bar_menu = Some((120.0, 880.0));
            ws.shell.update_phase = Some(UpdatePhase::Available);
            let mut r = RoutineRowModel::default();
            (r.id, r.name, r.result) = ("r-1".into(), "Morning brief".into(), run("e-1"));
            ws.workspace.overview.routines.push(r);

            let cmd = |s: &str| ShA::RunCommand(s.into());
            let nav = ShA::SelectNav;
            ws.handle_shell_action(nav(ND::Notifications), w, cx);
            assert!(ws.shell.notifications_open && ws.shell.active_nav == ND::Chats);
            assert!(ws.shell.show_tab_bar && webview_count(cx) == 0);
            // Opening the tray reads nothing.
            assert!(ws.shell.unread_notifications == 4 && ws.shell.status_bar_menu.is_none());
            let items = &ws.shell.notification_items;
            assert!(items.len() == 4 && items.iter().all(|row| row.unseen));
            ws.handle_shell_action(cmd("notif:mark-all-read"), w, cx);
            assert!(ws.shell.notifications_open);
            assert!(ws.shell.notification_items.iter().all(|row| !row.unseen));
            assert_eq!(ws.shell.unread_notifications, 0);
            ws.handle_shell_action(cmd("notif:dismiss:routine-result"), w, cx);
            let items = &ws.shell.notification_items;
            assert!(items.len() == 3 && items[0].id == APP_UPDATE_ID);
            assert_eq!(items[2].id, MOBILE_APP_ID);
            // The next run is news again, even though the last one was dismissed.
            ws.workspace.overview.routines[0].result = run("e-2");
            ws.sync_notifications(None);
            let items = &ws.shell.notification_items;
            assert!(items[0].id == ROUTINE_RESULT_ID && items[0].unseen);
            assert_eq!(ws.shell.unread_notifications, 1);
            ws.handle_shell_action(nav(ND::Notifications), w, cx);
            assert!(!ws.shell.notifications_open && ws.shell.active_nav == ND::Chats);
            ws.handle_shell_action(nav(ND::Notifications), w, cx);
            assert!(ws.shell.notifications_open);
            ws.handle_key_down(&esc_event(), w, cx);
            assert!(!ws.shell.notifications_open && ws.shell.active_nav == ND::Chats);
            ws.handle_shell_action(nav(ND::Notifications), w, cx);
            ws.handle_shell_action(cmd("notif:close"), w, cx);
            assert!(!ws.shell.notifications_open);
            ws.handle_shell_action(nav(ND::Notifications), w, cx);
            ws.handle_shell_action(cmd("notif:activate:routine-result"), w, cx);
            assert!(!ws.shell.notifications_open && ws.shell.active_nav == ND::Routines);
            ws.handle_shell_action(nav(ND::Notifications), w, cx);
            assert!(ws.shell.notifications_open && ws.shell.active_nav == ND::Routines);
            ws.handle_shell_action(cmd("notif:activate:app-update"), w, cx);
            assert!(!ws.shell.notifications_open && ws.shell.active_nav == ND::Updates);
            ws.handle_shell_action(cmd("notif:activate:mobile-app:cloud"), w, cx);
            let route = ws.secondary.status(cx).route;
            assert_eq!(route.as_deref(), Some(TRANSFER_SETTINGS_ROUTE));
        })
        .expect("verify notification popover commands");

        let _ = std::fs::remove_dir_all(&webapp);
    }

    #[gpui::test]
    fn status_bar_commands_escape_and_gateway_settings_route(cx: &mut gpui::TestAppContext) {
        install_test_guards();
        let webapp = make_temp_webapp("sb-gw");
        let win = open_ws(cx, Some(webapp.clone()));

        win.update(cx, |ws, w, cx| {
            ws.shell.notifications_open = true;
            let cmd = |s: &str| ShA::RunCommand(s.into());
            ws.handle_shell_action(cmd("statusbar:open:1200:880"), w, cx);
            assert!(
                ws.shell.status_bar_menu == Some((1200.0, 880.0)) && !ws.shell.notifications_open
            );
            assert!(ws.shell.hidden_items.contains("context-usage"));
            ws.handle_shell_action(cmd("statusbar:toggle:context-usage"), w, cx);
            assert!(!ws.shell.hidden_items.contains("context-usage"));
            assert_eq!(ws.shell.status_bar_menu, Some((1200.0, 880.0)));
            ws.handle_key_down(&esc_event(), w, cx);
            assert_eq!(ws.shell.status_bar_menu, None);
            ws.handle_shell_action(cmd("statusbar:hide-bar"), w, cx);
            assert!(!ws.shell.status_bar_open && ws.shell.status_bar_menu.is_none());
            ws.handle_shell_action(cmd("cmd:connections"), w, cx);
            assert!(ws.shell.active_nav == ND::Settings && !ws.shell.show_tab_bar);
            let r = ws.secondary.status(cx).route;
            assert_eq!(r.as_deref(), Some(GATEWAY_SETTINGS_ROUTE));
            let m = "/settings?tab=config:model";
            let rc = "nav:retry:/settings?tab=config:model";
            ws.open_settings_route(m, w, cx);
            ws.secondary.last_note = Some("load failed".into());
            ws.handle_shell_action(cmd(rc), w, cx);
            let st = ws.secondary.status(cx);
            assert!(ws.shell.active_nav == ND::Settings && st.note.is_none());
            assert_eq!(st.route.as_deref(), Some(m));
            let g0 = ws.secondary.idle_generation();
            ws.handle_shell_action(cmd(rc), w, cx);
            assert_eq!(ws.secondary.idle_generation(), g0 + 2);
            assert_eq!(ws.secondary.status(cx).route.as_deref(), Some(m));
            ws.handle_shell_action(cmd("nav:retry:/capabilities?tab=skills"), w, cx);
            assert_eq!(ws.shell.active_nav, ND::Market);
            let r = ws.secondary.status(cx).route;
            assert_eq!(r.as_deref(), Some("/capabilities?tab=skills"));
            let n = ws.shell.toasts.len();
            for bad in ["nav:retry:", "nav:retry: ", "nav:retry:/", "nav:retry://x"] {
                ws.handle_shell_action(cmd(bad), w, cx);
            }
            assert!(ws.shell.active_nav == ND::Market && ws.shell.toasts.len() == n);
        })
        .expect("verify status bar commands and gateway settings route");

        let _ = std::fs::remove_dir_all(&webapp);
    }

    #[gpui::test]
    fn shared_surface_switches_route_cleanly(cx: &mut gpui::TestAppContext) {
        install_test_guards();
        let (webapp, t0) = (make_temp_webapp("routes"), Instant::now());
        let win = open_ws(cx, Some(webapp.clone()));
        win.update(cx, |ws, w, cx| {
            let ar = route_for_destination(ND::Agents).unwrap().1;
            let ur = route_for_destination(ND::Updates).unwrap().1;
            assert_eq!(ar, "/profiles");
            let (a, s, u) = (ND::Agents, ND::Settings, ND::Updates);
            let pairs = [(a, ar), (s, "/settings"), (u, ur)];
            for (d, want) in pairs.into_iter().chain([(ND::Agents, ar)]) {
                ws.navigate_to(d, t0, w, cx);
                let st = ws.secondary.status(cx);
                let (sfx, url) = (format!("#{want}"), st.loopback_url.as_deref());
                assert!(ws.shell.active_nav == d && st.route.as_deref() == Some(want));
                assert!(url.is_some_and(|u| u.ends_with(&sfx)) && webview_count(cx) == 1);
            }
            ws.navigate_to(ND::Settings, t0, w, cx);
            let g = ws.secondary.idle_generation();
            ws.navigate_to(ND::Settings, t0, w, cx);
            assert_eq!(ws.secondary.idle_generation(), g + 2);
            cx.update_global::<WebViewHostGlobal, _>(|g, _| g.test_host_mut().set_dirty(true));
            let g = ws.secondary.idle_generation();
            ws.navigate_to(ND::Settings, t0, w, cx);
            assert_eq!(ws.secondary.idle_generation(), g + 1);
            cx.update_global::<WebViewHostGlobal, _>(|g, _| g.test_host_mut().set_dirty(false));
            ws.navigate_to(ND::Chats, t0, w, cx);
            let g = ws.secondary.idle_generation();
            ws.navigate_to(ND::Settings, t0, w, cx);
            assert_eq!(ws.secondary.idle_generation(), g + 1);
            ws.navigate_to(ND::Chats, t0, w, cx);
            ws.handle_sidebar_action(SidebarAction::NewAgent, w, cx);
            assert_eq!(ws.shell.active_nav, ND::Agents);
            use crate::workspace_actions::browser_pane::RightPaneMode as RM;
            use OverviewAction as OA;
            for (act, nav, mode) in [
                (OA::OpenAgent, ND::Agents, RM::Closed),
                (OA::StartScreen, ND::Chats, RM::BotScreen),
                (OA::OpenScreen, ND::Chats, RM::BotScreen),
            ] {
                ws.navigate_to(ND::Chats, t0, w, cx);
                ws.handle_overview_action(act, w, cx);
                assert_eq!((ws.shell.active_nav, ws.browser_pane.mode), (nav, mode));
            }
        })
        .expect("verify shared-surface routing");

        let _ = std::fs::remove_dir_all(&webapp);
    }

    #[gpui::test]
    fn clarify_skip_toast_unknown_command_and_escape_behave_cleanly(cx: &mut gpui::TestAppContext) {
        install_test_guards();
        let win = open_ws(cx, None);

        win.update(cx, |ws, w, cx| {
            let mut tm = TranscriptMessage::default();
            (tm.id, tm.role) = ("m1".into(), MessageRole::Assistant);
            tm.clarify = Some(ClarifyCardModel {
                id: "c1".into(),
                ..Default::default()
            });
            ws.workspace.transcript.messages.push(tm);

            let ok = ("Answer sent", Some("Use REST"), ToastTone::Success);
            let sk = ("Skipped", None, ToastTone::Neutral);
            for (id, ans, want) in [("c1", "", sk), ("c2", " \n ", sk), ("c3", "Use REST", ok)] {
                let act = TranscriptAction::AnswerClarify(id.into(), ans.into());
                ws.handle_transcript_action(act, cx);
                let t = ws.shell.toasts.last().expect("clarify toast");
                assert_eq!((t.title.as_str(), t.message.as_deref(), t.tone), want);
            }
            let sec = ["live", "sec", "tok", "77"].join("-");
            let mut cn = wings_protocol::api::Connection::default();
            (cn.url, cn.token) = ("http://127.0.0.1:9".into(), sec.clone());
            ws.secondary.upstream().set_connection(Some(cn));
            ws.push_clarify_toast(format!("Use {sec} https://u:pw@h/x?token=q \x1b[31mok"));
            let m = ws.shell.toasts.last().unwrap().message.as_deref().unwrap();
            assert!(!m.contains(&sec) && !m.contains("pw") && !m.contains('\x1b'));
            assert!(m.contains("https://h/x") && m.ends_with("ok"));
            ws.push_clarify_toast("\x1b[31m".into());
            let t = ws.shell.toasts.last().unwrap();
            assert!(t.title == "Answer sent" && t.message.is_none());
            assert!(ws.workspace.transcript.messages[0].clarify.is_none());
            ws.handle_shell_action(ShA::RunCommand("no-such-cmd".into()), w, cx);
            let msg = ws.shell.toasts.last().and_then(|t| t.message.as_deref());
            assert_eq!(msg, Some("Unknown command 'no-such-cmd'."));
            ws.navigate_to(ND::Settings, Instant::now(), w, cx);
            ws.delete = Some(DeleteSessionState::new("s1".into(), "Demo".into()));
            ws.handle_key_down(&esc_event(), w, cx);
            assert!(ws.delete.is_none() && ws.shell.active_nav == ND::Settings);
            ws.shell.command_palette_open = true;
            ws.handle_key_down(&esc_event(), w, cx);
            assert!(!ws.shell.command_palette_open && ws.shell.active_nav == ND::Settings);
            ws.shell.status_bar_menu = Some((40.0, 40.0));
            ws.handle_key_down(&esc_event(), w, cx);
            assert!(ws.shell.status_bar_menu.is_none() && ws.shell.active_nav == ND::Settings);
            ws.shell.notifications_open = true;
            ws.handle_key_down(&esc_event(), w, cx);
            assert!(!ws.shell.notifications_open && ws.shell.active_nav == ND::Settings);
            ws.handle_key_down(&esc_event(), w, cx);
            assert_eq!(ws.shell.active_nav, ND::Chats);
        })
        .expect("verify clarify skip, unknown command, and escape");
    }

    #[gpui::test]
    fn dismiss_persists_across_reopen_and_model_menu_keys_work(cx: &mut gpui::TestAppContext) {
        use wings_composer::model::{ComposerAction as CA, ComposerMenu as CM, ModelOption};
        install_test_guards();
        let dir = std::env::temp_dir().join(format!("wings-notif-pers-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let p = dir.join(crate::prefs::PREFS_FILE_NAME);
        let seed = |ws: &mut WingsWorkspace| {
            ws.shell.update_phase = Some(UpdatePhase::Available);
            let mut r = RoutineRowModel::default();
            (r.id, r.name, r.result) = ("r-1".into(), "Brief".into(), run("e-1"));
            ws.workspace.overview.routines.push(r);
        };
        let win = open_ws(cx, None);
        win.update(cx, |ws, w, cx| {
            seed(ws);
            ws.open_notifications_with_prefs(Some(&p), cx);
            assert_eq!(ws.shell.notification_items.len(), 4);
            ws.dismiss_notification(&format!(" {ROUTINE_RESULT_ID} "), Some(&p));
            assert_eq!(ws.shell.notification_items.len(), 3);
            for bad in ["  ", "bad\x1bid", &"a".repeat(129)] {
                ws.dismiss_notification(bad, Some(&p));
            }
            ws.mark_notifications_read(Some(APP_UPDATE_ID), Some(&p));
            ws.open_notifications_with_prefs(Some(&p), cx);
            ws.open_notifications_with_prefs(Some(&p), cx);
            assert_eq!(ws.shell.notification_items.len(), 3);
            assert_eq!(ws.shell.notification_items[0].id, APP_UPDATE_ID);
            // Reference captures start clean and save nothing.
            ws.options.state_preset = Some("demo".into());
            ws.shell.tray_ledger = Default::default();
            ws.dismiss_notification(APP_UPDATE_ID, Some(&p));
            assert_eq!(ws.shell.notification_items.len(), 3);
            let saved = (
                vec!["app-update@available".to_owned()],
                vec!["routine-result@r-1/e-1".to_owned()],
            );
            assert_eq!(load_notification_ledger_from(&p), saved);
            ws.shell.tray_ledger = Default::default();
            (ws.options.state_preset, ws.shell.notifications_open) = (None, false);

            let mk = |spec: &'static str, ch: &str| {
                let mut ev = esc_event();
                ev.keystroke = Keystroke::parse(spec).unwrap();
                ev.keystroke.key_char = (!ch.is_empty()).then(|| ch.to_owned());
                ev
            };
            let opt = |id: &str| ModelOption {
                id: id.into(),
                display_name: id.into(),
                provider: "p".into(),
                context_label: String::new(),
                is_selected: false,
                badge: None,
            };
            ws.workspace.composer.available_models = vec![opt("m1"), opt("m2")];
            ws.handle_composer_action_in(CA::ToggleMenu(CM::Model), w, cx);
            assert!(ws.focus.is_focused(w));
            for (k, ch) in [("j", "j"), ("/", "/"), ("space", ""), ("k", "k")] {
                ws.handle_key_down(&mk(k, ch), w, cx);
            }
            assert_eq!(ws.workspace.composer.model_filter, "j/ k");
            for (k, ch) in [("backspace", ""), ("tab", "\t"), ("cmd-f", "")] {
                ws.handle_key_down(&mk(k, ch), w, cx);
            }
            assert_eq!(ws.workspace.composer.model_filter, "j/ ");
            assert!(!ws.workspace.sidebar.search_focused);
            ws.shell.notifications_open = true;
            ws.workspace.sidebar.search_focused = true;
            ws.workspace.composer.model_filter_open = true;
            ws.handle_key_down(&mk("x", "x"), w, cx);
            assert_eq!(ws.workspace.composer.model_filter, "j/ ");
            ws.handle_key_down(&esc_event(), w, cx);
            let cp = &ws.workspace.composer;
            assert!(!ws.shell.notifications_open && cp.model_filter_open);
            ws.handle_key_down(&esc_event(), w, cx);
            let cp = &ws.workspace.composer;
            assert!(!cp.model_filter_open && cp.model_filter == "j/ ");
            assert_eq!(cp.open_menu, CM::Model);
            for _ in 0..3 {
                ws.handle_key_down(&mk("backspace", ""), w, cx);
            }
            for (k, want) in [("down", 0), ("down", 1), ("up", 0)] {
                ws.handle_key_down(&mk(k, ""), w, cx);
                assert_eq!(ws.workspace.composer.model_cursor, Some(want));
            }
            ws.workspace.composer.model_filter = "j/ ".into();
            ws.workspace.composer.model_filter_selected = true;
            ws.handle_key_down(&esc_event(), w, cx);
            let cp = &ws.workspace.composer;
            assert!(cp.open_menu == CM::None && !cp.model_filter_open);
            assert!(!cp.model_filter_selected && cp.model_cursor.is_none());
            assert!(ws.workspace.sidebar.search_focused);
            ws.workspace.composer.open_menu = CM::More;
            ws.handle_key_down(&esc_event(), w, cx);
            let cp = &ws.workspace.composer;
            assert!(cp.open_menu == CM::None && ws.workspace.sidebar.search_focused);
            ws.handle_key_down(&esc_event(), w, cx);
            assert!(!ws.workspace.sidebar.search_focused);
            ws.handle_composer_action_in(CA::ToggleMenu(CM::Model), w, cx);
            ws.workspace.composer.model_filter_open = true;
            ws.handle_key_down(&esc_event(), w, cx);
            let cp = &ws.workspace.composer;
            assert!(!cp.model_filter_open && cp.open_menu == CM::Model);
            for k in ["down", "down", "enter"] {
                ws.handle_key_down(&mk(k, ""), w, cx);
            }
            let cp = &ws.workspace.composer;
            assert!(cp.model_id == "m2" && cp.open_menu == CM::None);
        })
        .expect("verify persistence and model menu keys");
        open_ws(cx, None)
            .update(cx, |ws, _, cx| {
                seed(ws);
                // The first draw already read the (isolated, empty) default file.
                ws.shell.tray_ledger = Default::default();
                ws.open_notifications_with_prefs(Some(&p), cx);
                let rows = &ws.shell.notification_items;
                assert!(rows.len() == 3 && rows[0].id == APP_UPDATE_ID && !rows[0].unseen);
                assert!(rows[2].id == MOBILE_APP_ID && rows[2].unseen);
            })
            .expect("verify restart persistence");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
#[cfg(test)]
#[path = "tray_account_tests.rs"]
mod tray_account_tests;
