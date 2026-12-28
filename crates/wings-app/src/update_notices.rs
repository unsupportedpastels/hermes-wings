//! "Update ready", "Backend out of date", "Hermes app out of date" and "Unsupported install method"
//! (`store/updates.ts`). Everything comes from what the gateway says when a chat opens; nothing is
//! asked for. Closing one keeps it away for a day, also after a restart.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use gpui::{BorrowAppContext, Context, Global, Window};
use serde_json::{Value, json};
use wings_i18n::generated::strings as s;
use wings_i18n::host_bridge as copy;
use wings_platform::device_flags;
use wings_protocol::core::host_build::{Fit, HostBuild};
use wings_protocol::fleet_roster::is_hermes_cloud_url;
use wings_shell::model::{ToastItem, ToastTone};

use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_client::helpers::displayed_tab;
use crate::workspace::WingsWorkspace;
use crate::workspace::draft_store::displayed_view_id;
use crate::workspace_actions::session_actions::project_crud::open_terminal_glue;

type Cx<'a> = Context<'a, WingsWorkspace>;

pub(crate) const COMMAND_PREFIX: &str = "update:";
/// Desktop's About page. It updates a gateway on another machine.
const ABOUT_ROUTE: &str = "/settings?tab=about";
const SNOOZE_FILE: &str = "update-notices";
const SNOOZE_MS: u64 = 24 * 60 * 60 * 1_000;
/// What updates a gateway that does not name its own command.
const UPDATE_COMMAND: &str = "hermes update";

const READY: &str = "update:ready";
const GATEWAY_OLD: &str = "update:gateway-old";
const APP_OLD: &str = "update:app-old";
const INSTALL: &str = "update:install";
const ALL: [&str; 4] = [READY, GATEWAY_OLD, APP_OLD, INSTALL];

/// Until when each notice stays away.
#[derive(Default)]
struct Snoozed {
    until: HashMap<String, u64>,
    path: Option<PathBuf>,
}

impl Global for Snoozed {}

impl Snoozed {
    fn load(path: Option<PathBuf>) -> Self {
        let saved = path.as_deref().map(device_flags::read_json);
        let saved = saved.as_ref().and_then(Value::as_object);
        let until = saved.into_iter().flatten();
        let until = until.filter_map(|(id, at)| Some((id.clone(), at.as_u64()?)));
        Self {
            until: until.collect(),
            path,
        }
    }

    fn save(&self) {
        if let Some(path) = &self.path
            && device_flags::write_json(path, &json!(self.until)).is_err()
        {
            eprintln!("hermes-wings: could not save which update notices were closed");
        }
    }

    fn holds(&self, id: &str, now: u64) -> bool {
        // A date days away comes from a clock that was wrong.
        let until = self.until.get(id).copied().unwrap_or_default();
        now < until && until <= now + 2 * SNOOZE_MS
    }

    fn set(&mut self, id: &str, now: u64) {
        self.until.insert(id.to_owned(), now + SNOOZE_MS);
        self.save();
    }

    fn forget(&mut self, id: &str) {
        if self.until.remove(id).is_some() {
            self.save();
        }
    }
}

fn now_ms() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn with_snoozed<R>(cx: &mut Cx<'_>, f: impl FnOnce(&mut Snoozed) -> R) -> R {
    if !cx.has_global::<Snoozed>() {
        cx.set_global(Snoozed::load(device_flags::path(SNOOZE_FILE)));
    }
    cx.update_global::<Snoozed, _>(|snoozed, _| f(snoozed))
}

/// The machine that runs the gateway in front.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Host {
    /// Hermes Cloud updates its agents itself, so no update is offered.
    Cloud,
    Here,
    Other(String),
}

impl Host {
    fn say(&self, text: &str) -> String {
        match self {
            Self::Cloud => text.to_owned(),
            Self::Here => copy::on_this_computer(text),
            Self::Other(name) => copy::on_machine(name, text),
        }
    }

    /// The way to update: a page for another machine, a command to copy for this one.
    fn way(&self, toast: ToastItem, label: &str, command: Option<&str>) -> ToastItem {
        match self {
            Self::Cloud => toast,
            Self::Here => toast.with_detail(command.unwrap_or(UPDATE_COMMAND)),
            Self::Other(_) => {
                let command = format!("{COMMAND_PREFIX}about");
                toast.with_action(label.to_owned(), command)
            }
        }
    }
}

fn warning(id: &str, title: &str, message: String) -> ToastItem {
    let mut toast = ToastItem::new(id, title, ToastTone::Warning).staying();
    toast.message = Some(message);
    toast
}

/// The notices `build` calls for.
fn wanted(build: &HostBuild, host: &Host) -> Vec<ToastItem> {
    let command = build.update_command.as_deref();
    let mut out = Vec::new();
    if let Some(behind) = build.behind.filter(|n| *n != 0 && *host != Host::Cloud) {
        let text = match usize::try_from(behind) {
            Ok(count) => wings_i18n::format_update_ready(count),
            Err(_) => s::NOTIFICATIONS_UPDATE_READY_MESSAGE_UNKNOWN.to_owned(),
        };
        let title = s::NOTIFICATIONS_UPDATE_READY_TITLE;
        let mut toast = ToastItem::new(READY, title, ToastTone::Neutral).staying();
        toast.message = Some(host.say(&text));
        out.push(host.way(toast, s::NOTIFICATIONS_SEE_WHATS_NEW, command));
    }
    match build.fit {
        Some(Fit::GatewayOlder) => {
            let text = host.say(s::NOTIFICATIONS_BACKEND_OUT_OF_DATE_MESSAGE);
            let title = s::NOTIFICATIONS_BACKEND_OUT_OF_DATE_TITLE;
            let toast = warning(GATEWAY_OLD, title, text);
            out.push(host.way(toast, s::NOTIFICATIONS_UPDATE_HERMES, command));
        }
        Some(Fit::AppOlder) => {
            let title = s::NOTIFICATIONS_DESKTOP_OUT_OF_DATE_TITLE;
            out.push(warning(APP_OLD, title, copy::APP_OUT_OF_DATE.to_owned()));
        }
        Some(Fit::Same) | None => {}
    }
    if let Some(text) = &build.install_warning {
        let title = s::NOTIFICATIONS_INSTALL_METHOD_UNSUPPORTED_TITLE;
        out.push(warning(INSTALL, title, host.say(text)));
    }
    out
}

fn host_of(ws: &WingsWorkspace, url: &str, profile: &str) -> Host {
    let id = &ws.workspace.connection_id;
    if ws.workspace.sidebar.is_cloud_connection(id) || is_hermes_cloud_url(url) {
        Host::Cloud
    } else if open_terminal_glue::is_local_connection(ws) {
        Host::Here
    } else {
        Host::Other(ws.live.host_labels.resolve_for_url(url, profile))
    }
}

/// Shows, changes and takes down the notices about the gateway of the chat in front.
pub(crate) fn sync(ws: &mut WingsWorkspace, cx: &mut Cx<'_>) {
    let Some(client) = cx.try_global::<Pcg>().map(|g| &g.0) else {
        return;
    };
    let tab = displayed_tab(client, displayed_view_id(ws));
    let build = tab.map(|t| t.chat.host.clone()).unwrap_or_default();
    let host = host_of(
        ws,
        client.gateway_url().unwrap_or_default(),
        client.profile(),
    );
    if build.fit.is_none() && ws.update_host.as_ref() == Some(&host) {
        // No chat is open yet: what the last one said still counts.
        return;
    }
    let want = wanted(&build, &host);
    ws.update_host = Some(host);
    show(ws, &build, want, now_ms(), cx);
}

fn show(
    ws: &mut WingsWorkspace,
    build: &HostBuild,
    mut want: Vec<ToastItem>,
    now: u64,
    cx: &mut Cx<'_>,
) {
    with_snoozed(cx, |snoozed| {
        // Once a side has caught up, falling behind again is news.
        if build.fit.is_some() && build.fit != Some(Fit::GatewayOlder) {
            snoozed.forget(GATEWAY_OLD);
        }
        if build.fit.is_some() && build.fit != Some(Fit::AppOlder) {
            snoozed.forget(APP_OLD);
        }
        want.retain(|t| !snoozed.holds(&t.id, now));
    });
    for id in ALL {
        if !want.iter().any(|t| t.id == id) && ws.shell.dismiss_toast(id) {
            cx.notify();
        }
    }
    for toast in want {
        let shown = ws.shell.toasts.iter().find(|t| t.id == toast.id);
        if shown.is_none_or(|t| t.message != toast.message) {
            ws.shell.push_toast(toast);
            cx.notify();
        }
    }
}

/// A notice the user closed stays away for a day.
pub(crate) fn dismissed(id: &str, cx: &mut Cx<'_>) {
    if ALL.contains(&id) {
        with_snoozed(cx, |snoozed| snoozed.set(id, now_ms()));
    }
}

/// Opens the page that updates another machine.
pub(crate) fn run(ws: &mut WingsWorkspace, window: &mut Window, cx: &mut Cx<'_>) {
    for id in [READY, GATEWAY_OLD] {
        if ws.shell.toasts.iter().any(|t| t.id == id) {
            dismissed(id, cx);
            ws.shell.dismiss_toast(id);
        }
    }
    ws.open_settings_route(ABOUT_ROUTE, window, cx);
}

#[cfg(test)]
#[path = "update_notices_tests.rs"]
mod tests;
