//! The guided setup of a Hermes that has no model provider yet (`components/onboarding`).
//!
//! The page itself is Hermes Desktop's own, in the web view every other page uses. This module
//! decides when it opens. It asks once per connection and agent, and only a clear "no provider"
//! from both of the gateway's checks counts: a question that fails or hangs opens nothing. Someone
//! who chose "later" is left alone on this device until a provider was connected.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use gpui::{App, BorrowAppContext, Context, Global, Window, WindowHandle};
use serde_json::{Value, json};
use wings_platform::device_flags;
use wings_protocol::core::Phase;
use wings_shell::model::NavDestination;
use wings_webview::embed::SetupPage;
use wings_webview::guards::{backend_available, real_web_view_denied};

use crate::globals::{ProtocolClientGlobal as Pcg, WebViewHostGlobal};
use crate::workspace::WingsWorkspace;

type Ws = WingsWorkspace;
/// Gateway address and agent.
type Owner = (String, String);

const LEDGER_FILE: &str = "provider-setup";
/// A Hermes that had a provider may say "none" while it still reads its secrets after a start.
/// It is asked again after this long before that is believed (`shouldPreserveConfiguredOnBootRace`).
const SECOND_LOOK: Duration = Duration::from_secs(30);
/// The model of the managed local server is chosen, and that server is down.
const LOCAL_MODEL_DOWN: &str = "local_runtime_unavailable";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Verdict {
    /// Asked, no answer yet, or no usable one.
    Unknown,
    /// A provider is there.
    Ready,
    /// The free model is in use and its one-time welcome is due.
    Welcome,
    Missing,
}

struct Look {
    verdict: Verdict,
    /// Asked on the connection in use.
    asked: bool,
    /// The page opened by itself once; leaving it is an answer until the next connection.
    opened: bool,
    /// Just found a provider while the page was open: it may go.
    done: bool,
}

#[derive(Default)]
pub(crate) struct ProviderSetup {
    loaded: bool,
    path: Option<PathBuf>,
    /// "I'll choose a provider later", for this device, as on Desktop.
    skipped: bool,
    /// Owners that had a provider before, as `address agent`.
    had: HashSet<String>,
    looks: HashMap<Owner, Look>,
}

impl Global for ProviderSetup {}

fn known(owner: &Owner) -> String {
    format!("{} {}", owner.0, owner.1)
}

impl ProviderSetup {
    fn load(&mut self) {
        if std::mem::replace(&mut self.loaded, true) {
            return;
        }
        self.path = self.path.take().or_else(|| device_flags::path(LEDGER_FILE));
        let saved = self.path.as_deref().map(device_flags::read_json);
        let saved = saved.unwrap_or_default();
        self.skipped = saved["skipped"] == true;
        let had = saved["had"].as_array().into_iter().flatten();
        self.had = had.filter_map(Value::as_str).map(str::to_owned).collect();
    }

    fn save(&self) {
        if let Some(path) = &self.path {
            let mut had: Vec<&String> = self.had.iter().collect();
            had.sort();
            let ledger = json!({ "skipped": self.skipped, "had": had });
            // Not saved: the question may come once more after a restart.
            let _ = device_flags::write_json(path, &ledger);
        }
    }

    fn settle(&mut self, owner: &Owner, verdict: Verdict, page_open: bool) {
        if let Some(look) = self.looks.get_mut(owner) {
            look.verdict = verdict;
            look.done = page_open && verdict == Verdict::Ready;
        }
        if matches!(verdict, Verdict::Ready | Verdict::Welcome) {
            // A connected provider makes "later" moot.
            let changed = self.had.insert(known(owner)) | std::mem::take(&mut self.skipped);
            if changed {
                self.save();
            }
        }
    }

    fn wants_page(&self, owner: &Owner) -> bool {
        self.looks.get(owner).is_some_and(|look| {
            !look.opened
                && match look.verdict {
                    Verdict::Missing => !self.skipped,
                    Verdict::Welcome => true,
                    Verdict::Unknown | Verdict::Ready => false,
                }
        })
    }
}

fn owner_now(cx: &App) -> Option<Owner> {
    let client = &cx.try_global::<Pcg>()?.0;
    Some((
        client.gateway_url()?.to_owned(),
        client.profile().to_owned(),
    ))
}

/// What the page is told about setup when it loads.
pub(crate) fn page_mode(dest: NavDestination, cx: &App) -> SetupPage {
    let skipped = cx.try_global::<ProviderSetup>().is_some_and(|s| s.skipped);
    match dest {
        NavDestination::Onboarding => SetupPage::Open,
        _ if skipped => SetupPage::Later,
        _ => SetupPage::Settled,
    }
}

/// Opens the page when it is due and closes it when it is done. Runs before each render.
pub(crate) fn sync(ws: &mut Ws, window: &mut Window, cx: &mut Context<Ws>) {
    if !cx.has_global::<ProviderSetup>() || !ws.is_live_online(cx) {
        return;
    }
    let Some(owner) = owner_now(cx) else {
        return;
    };
    // Only the window showing the page may take the note that it is done.
    let showing = ws.shell.active_nav == NavDestination::Onboarding && ws.secondary.owns_slot(cx);
    let look = cx.global_mut::<ProviderSetup>().looks.get_mut(&owner);
    if showing && look.is_some_and(|look| std::mem::take(&mut look.done)) {
        leave_if_free(window, cx);
    } else if cx.global::<ProviderSetup>().wants_page(&owner) && may_open(ws) {
        cx.defer_in(window, move |ws, window, cx| open(ws, &owner, window, cx));
    }
}

/// Whether the setup page may take the window now. It waits for anything that needs an answer.
fn may_open(ws: &Ws) -> bool {
    let transcript = &ws.workspace.transcript;
    ws.shell.active_nav.is_native()
        && !ws.show_connect()
        && !ws.live.secret_prompts.is_open()
        && !transcript.messages.iter().any(|m| m.approval.is_some())
        && (backend_available() || real_web_view_denied())
}

fn open(ws: &mut Ws, owner: &Owner, window: &mut Window, cx: &mut Context<Ws>) {
    let due = owner_now(cx).as_ref() == Some(owner)
        && cx.global::<ProviderSetup>().wants_page(owner)
        && may_open(ws);
    if !due {
        return;
    }
    if let Some(look) = cx.global_mut::<ProviderSetup>().looks.get_mut(owner) {
        look.opened = true;
    }
    // A page kept from before was told that setup is settled.
    ws.secondary.evict(cx);
    ws.navigate_to(NavDestination::Onboarding, Instant::now(), window, cx);
}

async fn call(owner: &Owner, method: &'static str, cx: &mut gpui::AsyncApp) -> Option<Value> {
    let answer = cx.update(|cx| {
        // An answer about another connection would settle the wrong Hermes.
        (owner_now(cx).as_ref() == Some(owner)).then(|| {
            let params = json!({ "profile": owner.1 });
            cx.update_global::<Pcg, _>(|g, _| g.0.agent_rpc(Some(&owner.1), method, params))
        })
    });
    answer?.recv().await.ok()?.ok()
}

/// Reads the gateway's answers: one request with a provider and nothing to welcome, two without.
async fn look(owner: &Owner, cx: &mut gpui::AsyncApp) -> Verdict {
    let status = call(owner, "setup.status", cx).await;
    let has_one = status.and_then(|s| s["provider_configured"].as_bool());
    let Some(has_one) = has_one else {
        return Verdict::Unknown;
    };
    if has_one {
        let scope = cx.update(|cx| crate::notif_items::account::owner(&owner.1, cx));
        let free = call(owner, "free_tier.status", cx).await;
        if let Some(key) = scope {
            cx.update(|cx| crate::notif_items::account::publish(key, free.as_ref(), cx));
        }
        let due = free.is_some_and(|f| f["notice_pending"] == true && f["available"] == true);
        if !due {
            return Verdict::Ready;
        }
    }
    let Some(check) = call(owner, "setup.runtime_check", cx).await else {
        return if has_one {
            Verdict::Ready
        } else {
            Verdict::Unknown
        };
    };
    if let Some(free) = check["free_tier_route"].as_bool() {
        cx.update(|cx| crate::notif_items::account::setup_checked(&owner.1, free, cx));
    }
    match check["ok"].as_bool() {
        _ if has_one && check["free_tier_route"] == true => Verdict::Welcome,
        // A provider that does not work right now is no reason to start over.
        _ if has_one => Verdict::Ready,
        Some(true) => Verdict::Ready,
        Some(false) if check["error_code"] == LOCAL_MODEL_DOWN => Verdict::Ready,
        Some(false) => Verdict::Missing,
        None => Verdict::Unknown,
    }
}

fn ask(owner: Owner, cx: &mut App) {
    let setup = cx.global_mut::<ProviderSetup>();
    let had = setup.had.contains(&known(&owner));
    let opened = setup.looks.get(&owner).is_some_and(|look| look.opened);
    let asked = Look {
        verdict: Verdict::Unknown,
        asked: true,
        opened,
        done: false,
    };
    setup.looks.insert(owner.clone(), asked);
    let route = crate::notif_items::account::setup_started(&owner.1, cx);
    cx.spawn(async move |cx| {
        let mut verdict = look(&owner, cx).await;
        if had && verdict == Verdict::Missing {
            cx.background_executor().timer(SECOND_LOOK).await;
            verdict = look(&owner, cx).await;
        }
        cx.update(|cx| {
            if let Some(key) = route {
                crate::notif_items::account::setup_finished(key, cx);
            }
            settle_everywhere(&owner, verdict, cx);
        });
    })
    .detach();
}

/// Keeps the answer and lets every window act on it.
fn settle_everywhere(owner: &Owner, verdict: Verdict, cx: &mut App) {
    let mut page_open = false;
    for window in cx.windows() {
        if let Some(window) = window.downcast::<Ws>() {
            // A window that closed in the meantime has nothing to show.
            let _ = window.update(cx, |ws, _, cx| {
                page_open |= ws.shell.active_nav == NavDestination::Onboarding;
                cx.notify();
            });
        }
    }
    let setup = cx.global_mut::<ProviderSetup>();
    setup.settle(owner, verdict, page_open);
}

/// Closes the page, unless the person is in the middle of something in it.
fn leave_if_free(window: &mut Window, cx: &mut Context<Ws>) {
    let win_id = window.window_handle().window_id();
    let (tx, rx) = async_channel::bounded(1);
    if cx.has_global::<WebViewHostGlobal>() {
        cx.update_global::<WebViewHostGlobal, _>(|global, _| {
            if let Some(host) = global.host_mut(Some(win_id)) {
                host.ask_holds_work(move |held| _ = tx.try_send(held.is_none()));
            } else {
                let _ = tx.try_send(true);
            }
        });
    }
    cx.spawn_in(window, async move |ws, cx| {
        if rx.recv().await == Ok(true) {
            let _ = ws.update_in(cx, leave);
        }
    })
    .detach();
}

fn leave(ws: &mut Ws, window: &mut Window, cx: &mut Context<Ws>) {
    if ws.shell.active_nav == NavDestination::Onboarding {
        ws.navigate_to(NavDestination::Chats, Instant::now(), window, cx);
    }
}

/// The page took its setup view down: finished, or put off when `later`.
pub(crate) fn closed(ws: &mut Ws, later: bool, window: &mut Window, cx: &mut Context<Ws>) {
    let setup = cx.default_global::<ProviderSetup>();
    if later {
        setup.skipped = true;
        setup.save();
    } else {
        look_again(cx);
    }
    leave(ws, window, cx);
}

/// Setup was finished or changed somewhere: asks once more, and reads the models again.
fn look_again(cx: &mut App) {
    if let Some(owner) = owner_now(cx).filter(|_| online(cx)) {
        cx.default_global::<ProviderSetup>().load();
        ask(owner, cx);
        cx.update_global::<Pcg, _>(|g, _| g.0.load_models());
    }
}

fn online(cx: &App) -> bool {
    cx.try_global::<Pcg>()
        .is_some_and(|g| g.0.phase == Phase::Online)
}

/// Asks about a new connection or agent. Runs on every wake of the pump, so it only compares until
/// there is something new. `dropped`: the connection was lost and is back within this wake.
fn ask_if_new(dropped: bool, cx: &mut App) {
    let online = online(cx);
    let setup = cx.default_global::<ProviderSetup>();
    if dropped || !online {
        setup.looks.values_mut().for_each(|look| look.asked = false);
    }
    let Some(owner) = owner_now(cx).filter(|_| online) else {
        return;
    };
    let setup = cx.global_mut::<ProviderSetup>();
    setup.load();
    let settled = setup.looks.get(&owner).is_some_and(|look| {
        look.asked || matches!(look.verdict, Verdict::Ready | Verdict::Welcome)
    });
    if !settled {
        ask(owner, cx);
    }
}

/// Events about the installation. Exactly one window runs a check, also while the app is in the
/// background, as it is during a sign-in in the browser: the one showing the setup, else the one
/// in front, else the first.
fn on_events(events: &[Value], windows: &[WindowHandle<Ws>], cx: &mut App) {
    let is = |event: &Value, kind: &str| event["type"] == kind;
    let changed = events
        .iter()
        .any(|e| is(e, "setup.ready") || is(e, "onboarding.ended"));
    let checks: Vec<&Value> = events
        .iter()
        .filter(|e| is(e, "free_tier.challenge"))
        .collect();
    if changed {
        look_again(cx);
    }
    if checks.is_empty() {
        return;
    }
    let live = windows.iter().filter_map(|handle| {
        let rank = handle.update(cx, |ws, window, _| {
            let rank = match ws.shell.active_nav {
                NavDestination::Onboarding => 0,
                _ if window.is_window_active() => 1,
                _ => 2,
            };
            ws.is_live_mode().then_some(rank)
        });
        Some((rank.ok()??, *handle))
    });
    let Some((_, handle)) = live.min_by_key(|(rank, _)| *rank) else {
        return;
    };
    // The window was there a moment ago; one that just closed has nothing to do.
    let _ = handle.update(cx, |ws, window, cx| {
        for check in checks {
            crate::free_tier_check::from_event(ws, check, window, cx);
        }
    });
}

/// What a wake of the pump means for the setup.
pub(crate) fn on_wake(events: &[Value], dropped: bool, windows: &[WindowHandle<Ws>], cx: &mut App) {
    let live = |handle: &WindowHandle<Ws>| {
        let ws = handle.read(cx);
        ws.is_ok_and(|ws| ws.is_live_mode() && ws.options.state_preset.is_none())
    };
    if windows.iter().any(live) {
        ask_if_new(dropped, cx);
        on_events(events, windows, cx);
    }
}

#[cfg(test)]
#[path = "provider_setup_tests.rs"]
mod tests;
