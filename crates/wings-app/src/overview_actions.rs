//! Overview panel actions and plugin-chrome dispatch helpers for
//! [`WingsWorkspace`], split out of `workspace_actions.rs`.
#[path = "browser_pane.rs"]
pub(crate) mod browser_pane;
use crate::bootstrap::resolve_webapp_dir;
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_rest::percent_encode;
use crate::secondary::{SecondaryRouteRequest, route_for_destination};
use crate::workspace::{ConnectionMode, WingsWorkspace, workspace_scroll};
use crate::workspace_mutations::group_chat_glue::overview as group_overview;
use crate::workspace_mutations::norm_profile;
use gpui::{Context, Window};
use std::time::Instant;
use wings_overview::model::OverviewAction;
use wings_protocol::core::Phase;
use wings_shell::model::{NavDestination, ShellAction};
use wings_shell::{MAX_PLUGIN_ID_CHARS, sanitize_plugin_route};
use wings_sidebar::model::SidebarAction;
use wings_webview::bridge::{PortalBridgeToWeb, WorkspaceOpenSpec};

pub(crate) mod screen_spec {
    use super::*;

    /// Maximum UTF-8 byte length for screen profile, connection, workspace, and pane IDs.
    pub(crate) const MAX_SCREEN_ID_BYTES: usize = 128;
    pub(crate) const SCREEN_WS_PREFIX: &str = "hermes-bots:screen:";
    pub(crate) const PANE_WS_PREFIX: &str = "plugin-workspace:";
    const MAX_TITLE_CHARS: usize = 96;

    /// Validated target identity and Portal route for an open `BotScreenPane`.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(crate) struct BotScreenTarget {
        pub(crate) workspace_id: String,
        pub(crate) pane_id: String,
        pub(crate) profile: String,
        pub(crate) connection_id: String,
        pub(crate) route: String,
        pub(crate) title: Option<String>,
        pub(crate) start: bool,
    }

    impl BotScreenTarget {
        pub(crate) fn same_slot(&self, other: &Self) -> bool {
            self.workspace_id == other.workspace_id
                && self.profile == other.profile
                && self.connection_id == other.connection_id
                && self.route == other.route
        }

        pub(crate) fn to_spec(&self) -> WorkspaceOpenSpec {
            WorkspaceOpenSpec {
                workspace_id: self.workspace_id.clone(),
                title: self.title.clone(),
                surface: Some("tool-panel".to_owned()),
                profile: Some(self.profile.clone()),
                connection_id: Some(self.connection_id.clone()),
                route: Some(self.route.clone()),
                start: Some(self.start),
            }
        }
    }

    fn has_valid_id_chars(raw: &str, allow_colon: bool) -> bool {
        !raw.is_empty()
            && raw.len() <= MAX_SCREEN_ID_BYTES
            && raw != "."
            && !raw.contains("..")
            && raw.chars().all(|c| {
                c.is_ascii_alphanumeric()
                    || matches!(c, '_' | '-' | '.')
                    || (allow_colon && c == ':')
            })
    }

    pub(crate) fn is_valid_scope_id(raw: &str) -> bool {
        has_valid_id_chars(raw, false)
    }

    pub(crate) fn is_valid_workspace_id(raw: &str) -> bool {
        has_valid_id_chars(raw, true)
    }

    pub(crate) fn is_valid_pane_id(raw: &str) -> bool {
        has_valid_id_chars(raw, true)
    }

    pub(crate) fn is_valid_plugin_invoke_id(raw: &str) -> bool {
        !raw.is_empty()
            && raw.len() <= MAX_PLUGIN_ID_CHARS
            && raw != "."
            && !raw.contains("..")
            && !raw
                .chars()
                .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '/' | '\\'))
    }

    pub(crate) fn is_allowed_screen_route(route: &str) -> bool {
        use wings_webview::embed::bot_screen_page::{BOT_SCREEN_PATH, parse_bot_screen_query};
        let Some(clean) = sanitize_plugin_route(route).filter(|c| c == route) else {
            return false;
        };
        let (path, query) = clean.split_once('?').unwrap_or((clean.as_str(), ""));
        if path == BOT_SCREEN_PATH {
            return parse_bot_screen_query(query).is_some();
        }
        path.strip_prefix("/plugins/")
            .is_some_and(|rest| !rest.is_empty() && !rest.ends_with('/'))
    }

    pub(crate) fn build_screen_route(
        profile: &str,
        connection_id: &str,
        start: bool,
    ) -> Option<String> {
        use wings_webview::embed::bot_screen_page::BOT_SCREEN_PATH;
        if !is_valid_scope_id(profile) || !is_valid_scope_id(connection_id) {
            return None;
        }
        let flag = if start { '1' } else { '0' };
        let route = format!(
            "{BOT_SCREEN_PATH}?profile={profile}&connectionId={connection_id}&start={flag}"
        );
        is_allowed_screen_route(&route).then_some(route)
    }

    fn sanitize_title(raw: &str) -> Option<String> {
        let clean: String = raw.chars().filter(|c| !c.is_control()).collect();
        let trimmed = clean.trim();
        (!trimmed.is_empty()).then(|| trimmed.chars().take(MAX_TITLE_CHARS).collect())
    }

    fn default_conn(ws: &WingsWorkspace) -> Option<&str> {
        let raw = ws.workspace.connection_id.as_str();
        if raw.is_empty() {
            Some("local")
        } else {
            is_valid_scope_id(raw).then_some(raw)
        }
    }

    fn parse_screen_key(key: &str) -> Option<(Option<&str>, &str)> {
        match key.split_once("::") {
            Some((c, p)) => (is_valid_scope_id(c) && is_valid_scope_id(p)).then_some((Some(c), p)),
            None => is_valid_scope_id(key).then_some((None, key)),
        }
    }

    pub(crate) fn resolve_overview_target(
        ws: &WingsWorkspace,
        start: bool,
    ) -> Option<BotScreenTarget> {
        let ov = &ws.workspace.overview.agent;
        if !ov.profile.is_empty() && !is_valid_scope_id(&ov.profile) {
            return None;
        }
        let active = ws.workspace.active_profile.as_str();
        let profile = if !ov.profile.is_empty() && active == "default" {
            ov.profile.as_str()
        } else {
            active
        };
        if !is_valid_scope_id(profile) {
            return None;
        }
        let conn = match ov.owner_connection_id.as_deref() {
            Some(owner) => is_valid_scope_id(owner).then_some(owner)?,
            None => default_conn(ws)?,
        };
        let key = if conn == "local" {
            profile.to_owned()
        } else {
            format!("{conn}::{profile}")
        };
        let wid = format!("{SCREEN_WS_PREFIX}{key}");
        let pid = format!("{PANE_WS_PREFIX}{wid}");
        if !is_valid_workspace_id(&wid) || !is_valid_pane_id(&pid) {
            return None;
        }
        let route = build_screen_route(profile, conn, start)?;
        let title = sanitize_title(&ov.display_name).or_else(|| sanitize_title(profile));
        Some(BotScreenTarget {
            workspace_id: wid,
            pane_id: pid,
            profile: profile.to_owned(),
            connection_id: conn.to_owned(),
            route,
            title,
            start,
        })
    }

    pub(crate) fn resolve_open_workspace_target(
        ws: &WingsWorkspace,
        spec: &WorkspaceOpenSpec,
    ) -> Result<BotScreenTarget, &'static str> {
        let wid = spec.workspace_id.as_str();
        let pid = format!("{PANE_WS_PREFIX}{wid}");
        if !is_valid_workspace_id(wid) || !is_valid_pane_id(&pid) {
            return Err("invalid_workspace_id");
        }
        if spec
            .profile
            .as_deref()
            .is_some_and(|p| !is_valid_scope_id(p))
        {
            return Err("invalid_profile");
        }
        if spec
            .connection_id
            .as_deref()
            .is_some_and(|c| !is_valid_scope_id(c))
        {
            return Err("invalid_connection_id");
        }
        let start = spec.start.unwrap_or(false);
        let title = spec.title.as_deref().and_then(sanitize_title);
        if let Some(key) = wid.strip_prefix(SCREEN_WS_PREFIX) {
            let (key_conn, prof) = parse_screen_key(key).ok_or("invalid_workspace_id")?;
            if spec.profile.as_deref().is_some_and(|p| p != prof) {
                return Err("invalid_profile");
            }
            let conn = match (key_conn, spec.connection_id.as_deref()) {
                (Some(kc), Some(sc)) if kc != sc => return Err("invalid_connection_id"),
                (Some(kc), _) => kc,
                (None, Some(sc)) => sc,
                (None, None) => default_conn(ws).ok_or("invalid_connection_id")?,
            };
            let open_route = build_screen_route(prof, conn, false).ok_or("invalid_route")?;
            let start_route = build_screen_route(prof, conn, true).ok_or("invalid_route")?;
            let (route, start) = match (spec.route.as_deref(), spec.start) {
                (None, _) => (if start { start_route } else { open_route }, start),
                (Some(r), Some(true) | None) if r == start_route => (start_route, true),
                (Some(r), Some(false) | None) if r == open_route => (open_route, false),
                (Some(_), _) => return Err("invalid_route"),
            };
            return Ok(BotScreenTarget {
                workspace_id: wid.to_owned(),
                pane_id: pid,
                profile: prof.to_owned(),
                connection_id: conn.to_owned(),
                route,
                title: title.or_else(|| sanitize_title(prof)),
                start,
            });
        }
        let raw_route = spec.route.as_deref().ok_or("unsupported_workspace")?;
        if !is_allowed_screen_route(raw_route) {
            return Err("invalid_route");
        }
        let active = ws.workspace.active_profile.as_str();
        let prof = spec
            .profile
            .as_deref()
            .or_else(|| is_valid_scope_id(active).then_some(active))
            .ok_or("invalid_profile")?;
        let conn = spec
            .connection_id
            .as_deref()
            .or_else(|| default_conn(ws))
            .ok_or("invalid_connection_id")?;
        Ok(BotScreenTarget {
            workspace_id: wid.to_owned(),
            pane_id: pid,
            profile: prof.to_owned(),
            connection_id: conn.to_owned(),
            route: raw_route.to_owned(),
            title,
            start,
        })
    }

    pub(crate) fn is_trusted_handler(handler: &str) -> bool {
        use wings_webview::bridge::PORTAL_BRIDGE_HANDLER;
        use wings_webview::embed::script::PORTAL_EMBED_BRIDGE_HANDLER;
        handler == PORTAL_BRIDGE_HANDLER || handler == PORTAL_EMBED_BRIDGE_HANDLER
    }

    pub(crate) enum WorkspaceOp {
        Open(String, Option<WorkspaceOpenSpec>),
        Reveal(String, Option<String>),
    }

    fn parse_workspace_call(args: &[serde_json::Value]) -> Option<WorkspaceOpenSpec> {
        use serde_json::Value;
        if let Some(id) = args.first().and_then(Value::as_str) {
            let mut spec = WorkspaceOpenSpec {
                workspace_id: id.to_owned(),
                ..Default::default()
            };
            if let Some(o) = args.get(1).and_then(Value::as_object) {
                let s = |k: &str| o.get(k).and_then(Value::as_str).map(str::to_owned);
                (spec.title, spec.surface, spec.profile) = (s("title"), s("surface"), s("profile"));
                (spec.connection_id, spec.route) = (s("connectionId"), s("route"));
                spec.start = o.get("start").and_then(Value::as_bool);
            }
            return Some(spec);
        }
        args.first()
            .cloned()
            .and_then(|v| serde_json::from_value(v).ok())
    }

    pub(crate) fn extract_workspace_op(
        msg: &wings_webview::bridge::PortalBridgeFromWeb,
    ) -> Option<WorkspaceOp> {
        use wings_webview::bridge::PortalBridgeFromWeb as F;
        match msg {
            F::OpenWorkspace { id, spec } => {
                Some(WorkspaceOp::Open(id.clone(), Some(spec.clone())))
            }
            F::RevealPane { id, pane_id } => {
                Some(WorkspaceOp::Reveal(id.clone(), Some(pane_id.clone())))
            }
            F::BridgeCall { id, method, args } if method == "host.openWorkspace" => {
                Some(WorkspaceOp::Open(id.clone(), parse_workspace_call(args)))
            }
            F::BridgeCall { id, method, args } if method == "host.revealPane" => {
                let pid = args
                    .first()
                    .and_then(|v| v.as_str().or_else(|| v.get("paneId")?.as_str()));
                Some(WorkspaceOp::Reveal(id.clone(), pid.map(str::to_owned)))
            }
            _ => None,
        }
    }

    fn execute_reveal_pane(
        ws: &mut WingsWorkspace,
        pane_id: &str,
        w: &mut Window,
        cx: &mut Context<WingsWorkspace>,
    ) -> Result<serde_json::Value, &'static str> {
        use serde_json::json;
        if !is_valid_pane_id(pane_id) {
            return Err("invalid_pane_id");
        }
        let is_bot = ws.browser_pane.mode == browser_pane::RightPaneMode::BotScreen;
        if is_bot && ws.browser_pane.bot_screen.matches_pane(pane_id) {
            if !ws.shell.active_nav.is_native() {
                ws.navigate_to(NavDestination::Chats, Instant::now(), w, cx);
            }
            ws.browser_pane.bot_screen.reveal_active(pane_id);
            cx.notify();
            return Ok(json!({ "ok": true, "revealed": true, "paneId": pane_id }));
        }
        if let Some(wid) = pane_id
            .strip_prefix(PANE_WS_PREFIX)
            .filter(|s| s.starts_with(SCREEN_WS_PREFIX))
        {
            let spec = WorkspaceOpenSpec {
                workspace_id: wid.to_owned(),
                surface: Some("tool-panel".into()),
                ..Default::default()
            };
            let target = resolve_open_workspace_target(ws, &spec).map_err(|_| "invalid_pane_id")?;
            let pid = target.pane_id.clone();
            let _ = browser_pane::bot_screen::open_target(ws, target, w, cx)?;
            return Ok(json!({ "ok": true, "revealed": true, "paneId": pid }));
        }
        if matches!(pane_id, "portal-overview" | "overview") {
            browser_pane::bot_screen::rpc::close_browser_pane(ws, cx);
            ws.shell.overview_open = true;
            cx.notify();
            return Ok(json!({ "ok": true, "revealed": true, "paneId": pane_id }));
        }
        Err("pane_not_found")
    }

    pub(crate) fn run_workspace_op(
        ws: &mut WingsWorkspace,
        op: WorkspaceOp,
        w: &mut Window,
        cx: &mut Context<WingsWorkspace>,
    ) -> (String, bool, serde_json::Value) {
        use serde_json::json;
        let (id, res) = match op {
            WorkspaceOp::Open(id, spec) => {
                let r = spec
                    .ok_or("invalid_workspace_id")
                    .and_then(|s| resolve_open_workspace_target(ws, &s))
                    .and_then(|t| {
                        let (wid, pid) = (t.workspace_id.clone(), t.pane_id.clone());
                        let reused = browser_pane::bot_screen::open_target(ws, t, w, cx)?;
                        Ok(json!({ "ok": true, "workspaceId": wid, "paneId": pid, "reused": reused }))
                    });
                (id, r)
            }
            WorkspaceOp::Reveal(id, pid) => (
                id,
                pid.ok_or("invalid_pane_id")
                    .and_then(|p| execute_reveal_pane(ws, &p, w, cx)),
            ),
        };
        match res {
            Ok(v) => (id, true, v),
            Err(e) => (id, false, json!({ "ok": false, "error": e })),
        }
    }

    /// Intercepts `host.openWorkspace` / `host.revealPane` and `guest.openWorkspace` /
    /// `guest.revealPane` via `serde_json` and enforces slot ownership.
    pub(crate) fn try_handle_bridge(
        ws: &mut WingsWorkspace,
        handler: &str,
        payload: &str,
        w: &mut Window,
        cx: &mut Context<WingsWorkspace>,
    ) -> Option<Option<wings_webview::bridge::PortalBridgeFromWeb>> {
        use crate::live_bridge_helpers::{
            MAX_BRIDGE_PAYLOAD_BYTES, deliver_host_op_reply, owned_host_op_target,
        };
        if !is_trusted_handler(handler) || payload.len() > MAX_BRIDGE_PAYLOAD_BYTES {
            return None;
        }
        let msg: wings_webview::bridge::PortalBridgeFromWeb = serde_json::from_str(payload).ok()?;
        let op = extract_workspace_op(&msg)?;
        let Some(target) = owned_host_op_target(&ws.secondary, cx) else {
            return Some(None);
        };
        let (req_id, ok, reply) = run_workspace_op(ws, op, w, cx);
        let _ = deliver_host_op_reply(&ws.secondary, Some(target), &req_id, reply, cx);
        Some(ok.then_some(msg))
    }
}

pub(crate) use crate::state_presets::tab_rows_for_items;

/// Builds the canonical `/cron?...` route for a clicked routine row with percent-encoded params.
pub(crate) fn build_routine_route(job_id: &str, profile: &str) -> Option<String> {
    let base = route_for_destination(NavDestination::Routines)?.1;
    let id = job_id.trim();
    let bad = id.is_empty()
        || id.len() > screen_spec::MAX_SCREEN_ID_BYTES
        || id == "."
        || id.contains("..")
        || id.chars().any(char::is_control);
    if bad {
        return None;
    }
    let (enc_id, prof) = (percent_encode(id), profile.trim());
    Some(if screen_spec::is_valid_scope_id(prof) {
        format!("{base}?job={enc_id}&profile={}", percent_encode(prof))
    } else {
        format!("{base}?job={enc_id}")
    })
}

/// Builds the canonical `/cron?profile=...&create=1` route when `profile` is a valid scope ID.
pub(crate) fn build_add_routine_route(profile: &str) -> Option<String> {
    let base = route_for_destination(NavDestination::Routines)?.1;
    let prof = profile.trim();
    screen_spec::is_valid_scope_id(prof)
        .then(|| format!("{base}?profile={}&create=1", percent_encode(prof)))
}

fn overview_routine_profile(ws: &WingsWorkspace) -> &str {
    let ov = ws.workspace.overview.agent.profile.trim();
    let active = ws.workspace.active_profile.trim();
    if !ov.is_empty() && (active.is_empty() || active == "default") {
        ov
    } else {
        active
    }
}

impl WingsWorkspace {
    /// Applies an [`OverviewAction`] emitted by the right-hand Overview panel.
    pub fn handle_overview_action(
        &mut self,
        action: OverviewAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if group_overview::act(self, &action, window, cx) {
            return;
        }
        match action {
            // Only a group has these.
            OverviewAction::ManageMembers | OverviewAction::OpenPurpose => {}
            OverviewAction::AddTool => crate::right_panel::open_add_menu(self, window, cx),
            OverviewAction::Close | OverviewAction::ToggleMore => {
                self.workspace.overview.apply_action(&action);
                if action == OverviewAction::Close {
                    self.shell.overview_open = false;
                }
                cx.notify();
            }
            OverviewAction::OpenAgent => {
                self.navigate_to(NavDestination::Agents, Instant::now(), window, cx);
            }
            OverviewAction::OpenNeedsYou(id) if !id.trim().is_empty() => {
                let act = SidebarAction::SelectSession(id.trim().to_owned());
                self.handle_sidebar_action(act, window, cx);
                if !self.shell.active_nav.is_native() {
                    self.navigate_to(NavDestination::Chats, Instant::now(), window, cx);
                }
                workspace_scroll::scroll_to_bottom(self);
                cx.notify();
            }
            OverviewAction::OpenNeedsYou(_) => {}
            OverviewAction::StartScreen => {
                browser_pane::bot_screen::open_from_overview(self, true, window, cx);
            }
            OverviewAction::OpenScreen => {
                browser_pane::bot_screen::open_from_overview(self, false, window, cx);
            }
            OverviewAction::OpenRoutines => {
                self.navigate_to(NavDestination::Routines, Instant::now(), window, cx);
            }
            OverviewAction::AddRoutine => {
                let route = build_add_routine_route(overview_routine_profile(self));
                self.open_routines_route(route, window, cx);
            }
            OverviewAction::RetryRoutines => self.retry_overview_routines(window, cx),
            OverviewAction::SelectRoutine(id) => {
                let route = build_routine_route(&id, overview_routine_profile(self));
                self.open_routines_route(route, window, cx);
            }
            OverviewAction::ToggleRoutine(id) => {
                if self.workspace.overview.routine_scope.is_none() {
                    self.toggle_overview_routine(id, window, cx);
                }
            }
            OverviewAction::ToggleOwnedRoutine { scope, id, enabled } => {
                if super::routine_toggle::current(self, &scope, &id, enabled, cx) {
                    self.toggle_overview_routine(id, window, cx);
                }
            }
            OverviewAction::SetItemFilter(f) if self.workspace.overview.item_filter != f => {
                self.workspace.overview.item_filter = f;
                cx.notify();
            }
            OverviewAction::SetItemFilter(_) => {}
            OverviewAction::OpenItem(id) => {
                crate::right_panel::open_overview_item(self, &id, window, cx);
            }
        }
    }

    fn open_routines_route(
        &mut self,
        route: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(route) = route {
            browser_pane::on_nav_change(self, false, cx);
            crate::clarify_input_glue::clear_if_stale(self, Some(window), cx);
            crate::workspace_mutations::group_chat_glue::close_active_room(self, cx);
            self.open_secondary_override(NavDestination::Routines, None, &route, window, cx);
        } else {
            self.navigate_to(NavDestination::Routines, Instant::now(), window, cx);
        }
    }

    fn retry_overview_routines(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let online = self.is_live_mode()
            && self.connection_mode == ConnectionMode::Connected
            && cx
                .try_global::<Pcg>()
                .is_some_and(|g| g.0.phase == Phase::Online);
        if !online {
            return;
        }
        let target = norm_profile(overview_routine_profile(self)).to_owned();
        if !screen_spec::is_valid_scope_id(&target) {
            return;
        }
        self.live.fetched_profiles.insert(target.clone());
        self.refresh_profile_sidecars(&target, window, cx);
    }

    fn open_secondary_override(
        &mut self,
        destination: NavDestination,
        plugin_route: Option<String>,
        route: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.shell.select_nav(destination);
        self.shell.show_tab_bar = false;
        if let Some(clean) = plugin_route {
            self.shell
                .apply_action(&ShellAction::OpenPluginRoute(clean));
        }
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
        let _ = self.secondary.open_route_path(req, Some(route), window, cx);
        cx.notify();
    }

    pub(super) fn open_plugin_route(
        &mut self,
        route: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(clean) = sanitize_plugin_route(&route) {
            if crate::plugin_host::open_page(self, &clean, window, cx) {
                return;
            }
            self.open_secondary_override(
                NavDestination::Plugins,
                Some(clean.clone()),
                &clean,
                window,
                cx,
            );
        }
    }

    pub(super) fn invoke_plugin_item(
        &self,
        plugin_id: String,
        item_id: String,
        cx: &mut Context<Self>,
    ) {
        if !browser_pane::bot_screen::is_valid_plugin_invoke_id(&plugin_id)
            || !browser_pane::bot_screen::is_valid_plugin_invoke_id(&item_id)
            || crate::plugin_host::contrib::click(&plugin_id, &item_id, cx)
            || !self.secondary.status(cx).mounted
        {
            return;
        }
        self.secondary
            .post_if_mounted(cx, || PortalBridgeToWeb::PluginInvoke {
                plugin_id,
                item_id,
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture_loader::LoadedWorkspace;
    use crate::globals::WebViewHostGlobal;
    use crate::globals::register_globals;
    use crate::workspace::ConnectionMode;
    use crate::{RuntimeOptions, install_test_guards};
    use gpui::BorrowAppContext;
    use wings_transcript::model::{MessageRole, TranscriptAction, TranscriptMessage};
    use wings_webview::{BrowserHost, RecordingWebView, SecondarySurface, WebViewConfig};

    fn make_msg(id: &str, role: MessageRole, text: &str) -> TranscriptMessage {
        TranscriptMessage {
            id: id.into(),
            role,
            content: text.into(),
            ..TranscriptMessage::default()
        }
    }

    #[gpui::test]
    fn plugin_route_invoke_and_jump_to_reply_actions(cx: &mut gpui::TestAppContext) {
        install_test_guards();
        let opts = RuntimeOptions::default();
        cx.update(|cx| register_globals(cx, opts.clone(), None));
        let mut loaded = LoadedWorkspace::empty(None);
        loaded.active_session_id = Some("s1".into());
        loaded.transcript.messages = vec![
            make_msg("row-1", MessageRole::Assistant, "First"),
            make_msg("row-2", MessageRole::User, "Second"),
        ]
        .into();
        let win = cx.add_window(|_, cx| {
            WingsWorkspace::from_loaded(loaded, ConnectionMode::Connected, opts, cx)
        });
        let bh = BrowserHost::recording(Default::default(), Default::default(), None);
        let rec = RecordingWebView::new(&WebViewConfig::default(), bh);
        let rec_clone = rec.clone();

        win.update(cx, |ws, window, cx| {
            // Unmounted: plugin invoke actions must not queue messages.
            ws.handle_shell_action(
                ShellAction::InvokePluginStatus {
                    plugin_id: "early".into(),
                    item_id: "ignored".into(),
                },
                window,
                cx,
            );
            assert!(
                !cx.has_global::<WebViewHostGlobal>()
                    || (cx.global::<WebViewHostGlobal>().view_count() == 0
                        && cx
                            .global::<WebViewHostGlobal>()
                            .test_host()
                            .map_or(0, |h| h.pending_outbound_len())
                            == 0)
            );

            // Invalid/traversal plugin routes are rejected without altering nav or route state.
            let bad_routes = [
                "",
                "javascript:alert(1)",
                "//evil.example",
                "/../etc",
                "/plugins/../settings",
                "/a\\b",
                "/a b",
                "/a\nb",
            ];
            for bad in bad_routes {
                ws.handle_shell_action(ShellAction::OpenPluginRoute(bad.into()), window, cx);
                assert_eq!(ws.shell.active_nav, NavDestination::Chats, "{bad}");
                assert_eq!(ws.shell.active_plugin_route, None, "{bad}");
                assert_eq!(ws.secondary.status(cx).route, None, "{bad}");
            }

            // Mount a recording webview before opening the route so the slot reuses it.
            cx.update_global::<WebViewHostGlobal, _>(|g, _| {
                g.test_host_mut()
                    .ensure_surface_with(SecondarySurface::Plugins, || {
                        Ok((Box::new(rec_clone), None))
                    })
                    .expect("mount");
                g.test_host_mut().mark_ready();
            });
            assert!(!rec.calls().iter().any(|c| c.contains("early")));

            // Valid plugin route switches to Plugins secondary slot with trimmed route override.
            ws.shell.tab_menu_open = true;
            ws.handle_shell_action(
                ShellAction::OpenPluginRoute("  /plugins/demo?tab=board  ".into()),
                window,
                cx,
            );
            assert_eq!(ws.shell.active_nav, NavDestination::Plugins);
            assert!(!ws.shell.show_tab_bar);
            assert!(!ws.shell.tab_menu_open);
            assert_eq!(
                ws.shell.active_plugin_route.as_deref(),
                Some("/plugins/demo?tab=board")
            );
            let st = ws.secondary.status(cx);
            assert_eq!(st.destination, Some(NavDestination::Plugins));
            assert_eq!(st.route.as_deref(), Some("/plugins/demo?tab=board"));
            cx.update_global::<WebViewHostGlobal, _>(|g, _| g.test_host_mut().mark_ready());

            for (plugin_id, item_id, toolbar) in [
                ("kanban", "count", false),
                ("kanban", "new-card", true),
                ("  ", "blank", false),
            ] {
                let (p, i) = (plugin_id.into(), item_id.into());
                let act = if toolbar {
                    ShellAction::InvokePluginTitlebarTool {
                        plugin_id: p,
                        item_id: i,
                    }
                } else {
                    ShellAction::InvokePluginStatus {
                        plugin_id: p,
                        item_id: i,
                    }
                };
                ws.handle_shell_action(act, window, cx);
            }
            let calls = rec.calls().join("\n");
            assert!(
                calls.contains("host.pluginInvoke") && calls.contains("\"kanban\""),
                "{calls}"
            );
            assert!(calls.contains("\"count\"") && calls.contains("\"new-card\""));
            assert!(!calls.contains("\"blank\""));

            // JumpToReply disarms bottom-follow only when the target exists.
            ws.shell.select_nav(NavDestination::Chats);
            ws.transcript_follow.pin_to_bottom(-100.0, 100.0);
            ws.handle_transcript_action(TranscriptAction::JumpToReply("missing".into()), cx);
            assert!(ws.transcript_follow.is_pinned() && ws.transcript_follow.is_pending_bottom());
            ws.handle_transcript_action(TranscriptAction::JumpToReply(String::new()), cx);
            assert!(ws.transcript_follow.is_pinned() && ws.transcript_follow.is_pending_bottom());
            ws.handle_transcript_action(TranscriptAction::JumpToReply("row-1".into()), cx);
            assert!(!ws.transcript_follow.is_pinned() && !ws.transcript_follow.is_pending_bottom());
        })
        .expect("update workspace");
    }
}
