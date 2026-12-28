//! Choices the embedded page hands to the computer: keep-awake and its one-time offer, restart,
//! and "Disable F12 DevTools". Native state is the authority; the page is seeded from it.

use std::time::{Duration, SystemTime};

use gpui::{App, BorrowAppContext, Context, Global, WindowHandle};
use serde_json::{Value, json};
use wings_i18n::generated::strings as S;
use wings_platform::keep_awake::Mode;
use wings_platform::{device_flags, idle};
use wings_protocol::core::{Client, Phase};
use wings_protocol::credentials::normalize_base_url;
use wings_shell::model::{ToastItem, ToastTone};
use wings_webview::bridge::PortalBridgeToWeb;

use crate::bootstrap::quit_guard_glue::is_roster_entry_active;
use crate::globals::{KeepAwakeGlobal, ProtocolClientGlobal, WingsAppGlobals};
use crate::workspace::WingsWorkspace;

const KEEP_AWAKE_CMD: &str = "keep-awake:while-working";
const KEEP_AWAKE_TOAST: &str = "keep-awake-offer";
/// The one gateway client; fixture windows report nothing.
const CLIENT_SOURCE: u64 = 0;
/// No event tells that an agent was added or renamed elsewhere, so an open page re-reads the list
/// this often. Main asks every 5 seconds.
const ROSTER_MAX_AGE: Duration = Duration::from_secs(60);
const SLEEP_CHECK: Duration = Duration::from_secs(5);
/// A check this late means the computer slept, not that it was busy.
const SLEPT: Duration = Duration::from_secs(30);

#[derive(Default)]
struct SleepWatch(bool);

impl Global for SleepWatch {}

fn is_isolated(cx: &App) -> bool {
    cx.try_global::<WingsAppGlobals>()
        .is_none_or(|g| g.isolated)
}

/// Answers a page call that only needs the app, or `None` when it is not one of these.
pub(crate) fn handle(method: &str, args: &[Value], cx: &mut App) -> Option<Value> {
    match method {
        "relaunchApp" if is_isolated(cx) => Some(json!({ "ok": false, "error": "isolated" })),
        "relaunchApp" => {
            cx.defer(|cx| {
                // The installed app opens again with the same arguments, so a replaced build is
                // the one that starts.
                crate::bootstrap::prepare_exit(cx);
                cx.set_restart_arguments(std::env::args_os().skip(1).collect());
                cx.restart();
            });
            Some(json!({ "ok": true }))
        }
        "setDisableF12" => {
            let on = args.first() == Some(&Value::Bool(true));
            wings_webview::policy::set_f12_blocked(on);
            let saved = device_flags::save(device_flags::DISABLE_F12, on);
            Some(json!({ "ok": saved.is_ok() }))
        }
        "quickEntry.getSettings" => Some(crate::quick_entry::settings(None, cx)),
        "quickEntry.setSettings" => Some(crate::quick_entry::settings(args.first(), cx)),
        "minimizeToTray.get" => Some(crate::tray_glue::handle(None, cx)),
        "minimizeToTray.set" => {
            let on = args.first() == Some(&Value::Bool(true));
            Some(crate::tray_glue::handle(Some(on), cx))
        }
        _ => None,
    }
}

/// Applies the saved choices when the app starts.
pub(crate) fn restore() {
    wings_webview::policy::set_f12_blocked(device_flags::load(device_flags::DISABLE_F12));
}

/// Gives a starting page the native choices, so its own defaults never replace them.
pub(crate) fn seed_page(snapshot: &mut Value, cx: &App) {
    let Some(values) = snapshot.get_mut("values").and_then(Value::as_object_mut) else {
        return;
    };
    if let Some(keep) = cx.try_global::<KeepAwakeGlobal>() {
        let mode = keep.0.mode().id();
        values.insert("hermes.desktop.keepAwakeMode.v1".into(), json!(mode));
    }
    let f12 = wings_webview::policy::f12_blocked().to_string();
    values.insert("hermes.desktop.disableF12.v1".into(), json!(f12));
}

fn is_working(client: &Client) -> bool {
    let tab_busy =
        |tab: &wings_protocol::core::Tab| tab.chat.busy && client.phase_for(tab) == Phase::Online;
    let entries = client.live_work_roster.values();
    let others = client
        .profile_rosters
        .values()
        .flat_map(|r| r.entries.values());
    client.tabs.iter().any(tab_busy)
        || (client.root_online() && entries.chain(others).any(is_roster_entry_active))
}

/// Tells the keep-awake controller whether a turn runs, from state the app already holds.
pub(crate) fn sync_keep_awake(cx: &mut App) {
    if !cx.has_global::<KeepAwakeGlobal>() {
        return;
    }
    let working = cx
        .try_global::<ProtocolClientGlobal>()
        .is_some_and(|client| is_working(&client.0));
    let watch = cx.update_global::<KeepAwakeGlobal, _>(|keep, _| {
        keep.0.report(CLIENT_SOURCE, working);
        keep.0.watches_sleep()
    });
    if watch && idle::seconds().is_some() {
        watch_for_sleep(cx);
    }
}

/// A local clock check, only while a turn runs unprotected; it asks the gateway nothing.
fn watch_for_sleep(cx: &mut App) {
    if std::mem::replace(&mut cx.default_global::<SleepWatch>().0, true) {
        return;
    }
    cx.spawn(async move |cx| {
        loop {
            let (before, idle_before) = (SystemTime::now(), idle::seconds());
            cx.background_executor().timer(SLEEP_CHECK).await;
            let slept = before.elapsed().is_ok_and(|gap| gap >= SLEPT);
            let go_on = cx.update(|cx| {
                if slept {
                    let idle = idle_before.map(|s| s + SLEEP_CHECK.as_secs_f64());
                    offer_after_sleep(idle, cx);
                }
                let go_on = cx.global::<KeepAwakeGlobal>().0.watches_sleep();
                cx.default_global::<SleepWatch>().0 = go_on;
                go_on
            });
            if !go_on {
                break;
            }
        }
    })
    .detach();
}

/// Shows the offer once, in the front chat window. Without a window it waits for the next sleep.
fn offer_after_sleep(idle: Option<f64>, cx: &mut App) {
    let due = cx
        .try_global::<KeepAwakeGlobal>()
        .is_some_and(|keep| keep.0.should_offer_after_sleep(idle));
    let front = cx.active_window().into_iter().chain(cx.windows());
    let target: Option<WindowHandle<WingsWorkspace>> =
        front.filter_map(|w| w.downcast::<WingsWorkspace>()).next();
    let Some(target) = target.filter(|_| due) else {
        return;
    };
    let shown = target.update(cx, |ws, _, cx| {
        // On a page, main's own notice shows, and accepting it updates that page too.
        if !ws.shell.active_nav.is_native()
            && ws
                .secondary
                .post_if_mounted(cx, || event("keepAwakeOffer", Value::Null))
        {
            return;
        }
        let mut toast = ToastItem::new(
            KEEP_AWAKE_TOAST,
            S::KEEP_AWAKE_OFFER_TITLE,
            ToastTone::Neutral,
        )
        .with_action(S::KEEP_AWAKE_OFFER_ACTION, KEEP_AWAKE_CMD);
        toast.message = Some(S::KEEP_AWAKE_OFFER_MESSAGE.to_owned());
        ws.shell.push_toast(toast);
        cx.notify();
    });
    if shown.is_ok() {
        cx.update_global::<KeepAwakeGlobal, _>(|keep, _| keep.0.mark_offered());
    }
}

/// A native change for the page's `on…` listeners (`embed/script_native.rs`).
pub(crate) fn event(name: &str, detail: Value) -> PortalBridgeToWeb {
    let name = name.to_owned();
    PortalBridgeToWeb::NativeEvent { name, detail }
}

impl WingsWorkspace {
    /// The agent list the app already holds, when the page and the app use the same gateway.
    pub(crate) fn roster_snapshot(&self, cx: &mut Context<Self>) -> Value {
        let page = self.secondary.upstream().http_client();
        let page_url = page.map(|c| normalize_base_url(&c.connection().url));
        let held = cx.has_global::<ProtocolClientGlobal>().then(|| {
            cx.update_global::<ProtocolClientGlobal, _>(|client, _| {
                let ours = client.0.gateway_url().map(normalize_base_url);
                if ours.is_none() || ours != page_url {
                    return None;
                }
                client.0.held_agent_list(ROSTER_MAX_AGE)
            })
        });
        match held.flatten() {
            Some((at, list)) => json!({ "result": list, "ageMs": at.elapsed().as_millis() as u64 }),
            None => json!({ "result": null }),
        }
    }

    pub(crate) fn handle_native_command(&mut self, cmd: &str, cx: &mut Context<Self>) -> bool {
        if cmd != KEEP_AWAKE_CMD {
            return false;
        }
        cx.update_global::<KeepAwakeGlobal, _>(|keep, _| keep.0.set_mode(Mode::WhileWorking));
        self.shell
            .apply_action(&wings_shell::model::ShellAction::DismissToast(
                KEEP_AWAKE_TOAST.into(),
            ));
        // Hidden clean pages still hold the old choice; never evict a visible or dirty page.
        if self.shell.active_nav.is_native() {
            crate::globals::evict_hidden_webview_hosts(cx);
        }
        cx.notify();
        true
    }
}

#[cfg(test)]
#[path = "native_glue_tests.rs"]
mod tests;
