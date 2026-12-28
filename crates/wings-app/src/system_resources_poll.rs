//! Gated slow poller for `GET /api/local-models/hardware`, strictly reusing the
//! active gateway [`HttpProxyClient`] and returning silently on unsupported endpoints.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock, Weak};
use std::time::{Duration, Instant};

use gpui::{Context, Window};
use tokio::task::JoinHandle;
use wings_i18n::generated::strings as i18n;
use wings_protocol::core::status::local_hardware::{
    LocalHardware, LocalHardwareOutcome, fetch_local_hardware_outcome, format_system_resources,
};
use wings_protocol::core::unsent::Owner;
use wings_protocol::core::{Client, Phase};
use wings_protocol::credentials::{normalize_base_url, os_keychain_denied};
use wings_protocol::http_proxy::{HttpProxyClient, connection_identity_digest};
use wings_webview::guards::real_web_view_denied;

use crate::globals::ProtocolClientGlobal;
use crate::live_rest::shared_runtime;
use crate::upstream::SharedHttpProxy;
use crate::workspace::{ConnectionMode, WingsWorkspace};

/// Polling cadence for `GET /api/local-models/hardware`. No event reports the load, and each
/// answer costs the gateway 25 ms or more, so it is read less often than on Desktop (5 s).
pub(crate) const SYSTEM_RESOURCES_POLL_INTERVAL: Duration = Duration::from_secs(30);
const SYSTEM_RESOURCES_ITEM_ID: &str = "system-resources";
/// Consecutive `Unavailable` polls kept before switching the chip to the loading label (~90 s).
const MAX_STALE_FAILURES: u8 = 3;

type ProxyWeak = Weak<RwLock<Option<HttpProxyClient>>>;

/// Pure gating inputs deciding whether a hardware poll may launch at `now`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PollGate {
    pub(crate) connected: bool,
    pub(crate) status_bar_open: bool,
    pub(crate) item_hidden: bool,
    pub(crate) window_visible: bool,
    pub(crate) in_flight: bool,
    pub(crate) unsupported: bool,
    pub(crate) last_poll: Option<Instant>,
    pub(crate) now: Instant,
}

/// Returns `true` only when connected, bar open, item visible, window visible/active,
/// idle, endpoint not marked unsupported, and at least [`SYSTEM_RESOURCES_POLL_INTERVAL`]
/// has elapsed since `last_poll`.
pub(crate) fn should_poll(gate: &PollGate) -> bool {
    gate.connected
        && gate.status_bar_open
        && !gate.item_hidden
        && gate.window_visible
        && !gate.in_flight
        && !gate.unsupported
        && gate.last_poll.is_none_or(|prev| {
            gate.now.saturating_duration_since(prev) >= SYSTEM_RESOURCES_POLL_INTERVAL
        })
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PollTarget {
    owner: Owner,
    /// Non-reversible digest for remote connections without an OAuth user identity, so switching
    /// session tokens on the same URL never reuses the previous account's numbers.
    digest: Option<[u8; 32]>,
}

impl PollTarget {
    fn matches(&self, other: &Self) -> bool {
        self.owner == other.owner
            && match (self.digest, other.digest) {
                (Some(a), Some(b)) => a == b,
                _ => true,
            }
    }

    fn merge(&mut self, other: Self) {
        self.owner = other.owner;
        if other.digest.is_some() {
            self.digest = other.digest;
        }
    }
}

fn is_fixed_host(gateway: &str) -> bool {
    gateway == "local" || gateway.starts_with("ssh:")
}

fn target_of(client: &Client) -> Option<PollTarget> {
    if let Some(conn) = client.profile_rest_account() {
        let owner = Owner::of(&conn)?;
        let digest = (!is_fixed_host(&owner.gateway) && owner.identity.is_empty())
            .then(|| connection_identity_digest(&conn));
        return Some(PollTarget { owner, digest });
    }
    if !matches!(client.phase, Phase::Lost | Phase::Connecting) {
        return None;
    }
    let mut owner = client.owner().cloned()?;
    if !is_fixed_host(&owner.gateway)
        && let Some(url) = client.gateway_url()
    {
        let norm = normalize_base_url(url);
        if !norm.is_empty() && norm != owner.gateway {
            owner = Owner {
                gateway: norm,
                identity: String::new(),
            };
        }
    }
    Some(PollTarget {
        owner,
        digest: None,
    })
}

#[derive(Clone, Debug, Default, PartialEq)]
struct PollSlotState {
    generation: u64,
    request_id: u64,
    target: Option<PollTarget>,
    failures: u8,
    in_flight: bool,
    unsupported: bool,
    last_poll: Option<Instant>,
    label: Option<String>,
    hardware: Option<LocalHardware>,
}

impl PollSlotState {
    fn matches_target(&self, target: Option<&PollTarget>) -> bool {
        matches!((self.target.as_ref(), target), (Some(a), Some(b)) if a.matches(b))
    }

    fn matches_client(&self, client: &Client, target: Option<&PollTarget>) -> bool {
        self.matches_target(target)
            || (client.phase == Phase::Online && self.target.is_none() && target.is_none())
    }

    /// Updates generation and target; returns `true` when any in-flight request must be aborted.
    /// Keeps the last reading across generation bumps for the same connection and account.
    fn reset_for(&mut self, generation: u64, target: Option<PollTarget>) -> bool {
        let same = match (&self.target, &target) {
            (Some(a), Some(b)) => a.matches(b),
            (None, None) => self.generation == generation,
            _ => false,
        };
        if !same {
            *self = Self {
                generation,
                target,
                ..Self::default()
            };
            return true;
        }
        if let (Some(cur), Some(next)) = (&mut self.target, target) {
            cur.merge(next);
        }
        if self.generation != generation {
            self.generation = generation;
            self.request_id = 0;
            self.in_flight = false;
            self.unsupported = false;
            self.last_poll = None;
            return true;
        }
        false
    }

    fn apply_outcome(
        &mut self,
        generation: u64,
        request_id: u64,
        outcome: LocalHardwareOutcome,
    ) -> bool {
        if self.generation != generation || !self.in_flight || self.request_id != request_id {
            return false;
        }
        self.in_flight = false;
        match outcome {
            LocalHardwareOutcome::Ready(hw) => {
                self.unsupported = false;
                self.failures = 0;
                self.label = Some(format_system_resources(&hw));
                self.hardware = Some(hw);
            }
            LocalHardwareOutcome::Unsupported => {
                self.unsupported = true;
                self.failures = 0;
                self.hardware = None;
                self.label = None;
            }
            LocalHardwareOutcome::Unavailable if self.label.is_some() => {
                self.failures = self.failures.saturating_add(1);
                if self.failures >= MAX_STALE_FAILURES {
                    self.hardware = None;
                    self.label = Some(i18n::SHELL_STATUSBAR_SYSTEM_RESOURCES_LOADING.to_owned());
                }
            }
            LocalHardwareOutcome::Unavailable => {}
        }
        true
    }
}

struct PollSlot {
    proxy: ProxyWeak,
    state: PollSlotState,
    handle: Option<JoinHandle<()>>,
}

impl PollSlot {
    fn abort_in_flight(&mut self) {
        if let Some(handle) = self.handle.take() {
            handle.abort();
        }
    }
}

impl Drop for PollSlot {
    fn drop(&mut self) {
        self.abort_in_flight();
    }
}

// Monotonic across the process and never reset when a slot is cleared so a
// recreated slot cannot collide with an earlier in-flight request's ID.
static NEXT_REQUEST_ID: AtomicU64 = AtomicU64::new(1);

fn next_request_id() -> u64 {
    NEXT_REQUEST_ID.fetch_add(1, Ordering::Relaxed)
}

thread_local! {
    static POLL_SLOTS: RefCell<HashMap<usize, PollSlot>> = RefCell::new(HashMap::new());
}

fn client_key(client: &Client) -> usize {
    std::ptr::from_ref(client) as usize
}

fn with_slots<R>(f: impl FnOnce(&mut HashMap<usize, PollSlot>) -> R) -> R {
    POLL_SLOTS.with(|cell| {
        let mut map = cell.borrow_mut();
        map.retain(|_, slot| {
            let alive = slot.proxy.upgrade().is_some();
            if !alive {
                slot.abort_in_flight();
            }
            alive
        });
        f(&mut map)
    })
}

/// Returns the latest cached `system-resources` chip text for `client`, if live.
#[cfg(test)]
pub(crate) fn cached_label(client: &Client) -> Option<String> {
    let (key, target) = (client_key(client), target_of(client));
    with_slots(|map| {
        map.get(&key)
            .filter(|slot| slot.state.matches_client(client, target.as_ref()))
            .and_then(|slot| slot.state.label.clone())
    })
}

/// Seeds a cached `system-resources` chip label for `client` in cross-module tests.
#[cfg(test)]
pub(crate) fn seed_label_for_test(
    client: &Client,
    proxy: &SharedHttpProxy,
    generation: u64,
    label: &str,
) {
    let (key, target) = (client_key(client), target_of(client));
    with_slots(|map| {
        map.insert(
            key,
            PollSlot {
                proxy: Arc::downgrade(proxy),
                state: PollSlotState {
                    generation,
                    target,
                    label: Some(label.to_owned()),
                    ..PollSlotState::default()
                },
                handle: None,
            },
        );
    });
}

/// What the machine reported last.
pub(crate) fn cached_hardware(client: &Client) -> Option<LocalHardware> {
    let (key, target) = (client_key(client), target_of(client));
    with_slots(|map| {
        map.get(&key)
            .filter(|slot| slot.state.matches_client(client, target.as_ref()))
            .and_then(|slot| slot.state.hardware.clone())
    })
}

fn suspend_slot(slot: &mut PollSlot) {
    slot.abort_in_flight();
    slot.state.in_flight = false;
    slot.state.request_id = 0;
    slot.state.last_poll = None;
}

/// Returns the chip label to show for `client` during status-bar projection.
/// Keeps the last reading through `Lost`/`Connecting` on the same target; clears on disconnect
/// or target change so another machine's or account's numbers are never shown.
pub(crate) fn label_for_client(
    client: &Client,
    connected: bool,
    current: Option<String>,
) -> Option<String> {
    let (key, target) = (client_key(client), target_of(client));
    with_slots(|map| {
        if connected {
            if let Some(slot) = map.get(&key) {
                if slot.state.matches_client(client, target.as_ref()) {
                    return slot.state.label.clone();
                }
                if let Some(mut old) = map.remove(&key) {
                    old.abort_in_flight();
                }
                return None;
            }
            return current;
        }
        if matches!(client.phase, Phase::Lost | Phase::Connecting)
            && target.is_some()
            && let Some(slot) = map.get_mut(&key)
            && slot.state.matches_target(target.as_ref())
        {
            suspend_slot(slot);
            return slot.state.label.clone();
        }
        if let Some(mut old) = map.remove(&key) {
            old.abort_in_flight();
        }
        None
    })
}

/// Aborts any in-flight hardware poll and removes the cached slot belonging to `client`.
pub(crate) fn clear_client(client: &Client) {
    let key = client_key(client);
    with_slots(|map| {
        if let Some(mut slot) = map.remove(&key) {
            slot.abort_in_flight();
        }
    });
}

/// Aborts any in-flight hardware poll bound to `proxy` without discarding its cached reading,
/// so a same-target reconnect keeps the chip steady until the next poll or target change.
pub(crate) fn abort_for_proxy(proxy: &SharedHttpProxy) {
    with_slots(|map| {
        for slot in map.values_mut() {
            if slot
                .proxy
                .upgrade()
                .is_some_and(|arc| Arc::ptr_eq(&arc, proxy))
            {
                suspend_slot(slot);
                slot.state.unsupported = false;
            }
        }
    });
}

/// Aborts any in-flight hardware poll and removes cached slots bound to `proxy`
/// (called when the chip/status bar is hidden or the client leaves the connection).
pub(crate) fn clear_for_proxy(proxy: &SharedHttpProxy) {
    with_slots(|map| {
        map.retain(|_, slot| {
            let keep = slot
                .proxy
                .upgrade()
                .is_some_and(|arc| !Arc::ptr_eq(&arc, proxy));
            if !keep {
                slot.abort_in_flight();
            }
            keep
        });
    });
}

fn clear_in_flight(key: usize, generation: u64, request_id: u64) {
    with_slots(|map| {
        if let Some(slot) = map.get_mut(&key)
            && slot.state.generation == generation
            && slot.state.request_id == request_id
        {
            slot.state.in_flight = false;
            slot.abort_in_flight();
        }
    });
}

fn record_outcome(
    key: usize,
    generation: u64,
    request_id: u64,
    outcome: LocalHardwareOutcome,
) -> Option<Option<String>> {
    with_slots(|map| {
        let slot = map.get_mut(&key)?;
        if !slot.state.apply_outcome(generation, request_id, outcome) {
            return None;
        }
        slot.handle = None;
        Some(slot.state.label.clone())
    })
}

fn suspend_or_clear(client: &Client, proxy: &SharedHttpProxy) -> Option<String> {
    if matches!(client.phase, Phase::Lost | Phase::Connecting)
        && let Some(target) = target_of(client)
    {
        let key = client_key(client);
        let kept = with_slots(|map| {
            let slot = map.get_mut(&key)?;
            if !slot.state.matches_target(Some(&target)) {
                return None;
            }
            suspend_slot(slot);
            Some(slot.state.label.clone())
        });
        if let Some(label) = kept {
            return label;
        }
    }
    clear_for_proxy(proxy);
    clear_client(client);
    None
}

fn prepare_slot(
    key: usize,
    proxy: &SharedHttpProxy,
    generation: u64,
    target: Option<PollTarget>,
    now: Instant,
    window_visible: bool,
) -> (Option<String>, bool) {
    let proxy_weak = Arc::downgrade(proxy);
    with_slots(|map| {
        let slot = map.entry(key).or_insert_with(|| PollSlot {
            proxy: proxy_weak.clone(),
            state: PollSlotState {
                generation,
                target: target.clone(),
                ..PollSlotState::default()
            },
            handle: None,
        });
        slot.proxy = proxy_weak;
        if slot.state.reset_for(generation, target) {
            slot.abort_in_flight();
        }
        let gate = PollGate {
            connected: true,
            status_bar_open: true,
            item_hidden: false,
            window_visible,
            in_flight: slot.state.in_flight,
            unsupported: slot.state.unsupported,
            last_poll: slot.state.last_poll,
            now,
        };
        (slot.state.label.clone(), should_poll(&gate))
    })
}

fn launch_poll(
    key: usize,
    generation: u64,
    now: Instant,
    spawn: impl FnOnce() -> JoinHandle<()>,
) -> Option<u64> {
    with_slots(|map| {
        let slot = map.get_mut(&key)?;
        if slot.state.generation != generation {
            return None;
        }
        slot.abort_in_flight();
        let request_id = next_request_id();
        slot.state.request_id = request_id;
        slot.state.in_flight = true;
        slot.state.last_poll = Some(now);
        slot.handle = Some(spawn());
        Some(request_id)
    })
}

fn apply_outcome_to_workspace(
    ws: &mut WingsWorkspace,
    key: usize,
    generation: u64,
    request_id: u64,
    outcome: LocalHardwareOutcome,
    cx: &mut Context<WingsWorkspace>,
) {
    let active = ws.live.connection_generation == generation
        && ws.connection_mode == ConnectionMode::Connected
        && ws.live.last_phase == Some(Phase::Online)
        && ws.shell.status_bar_shown()
        && !ws.shell.hidden_items.contains(SYSTEM_RESOURCES_ITEM_ID);
    if !active {
        clear_in_flight(key, generation, request_id);
        return;
    }
    let Some(next_label) = record_outcome(key, generation, request_id, outcome) else {
        return;
    };
    // The open panel shows finer numbers than the chip.
    let panel = ws.shell.open_chip_menu().is_some();
    if panel || ws.shell.status_bar.system_resources != next_label {
        ws.shell.status_bar.system_resources = next_label;
        if panel {
            cx.notify();
        } else {
            crate::workspace::cached_panes::redraw_status_bar(ws, cx);
        }
    }
}

/// Synchronizes cached `system-resources` state onto `ws.shell.status_bar` and
/// schedules an async poll on the shared Tokio runtime when all gate conditions hold.
pub(crate) fn sync_at(
    ws: &mut WingsWorkspace,
    now: Instant,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    let connected = ws.is_live_mode()
        && ws.connection_mode == ConnectionMode::Connected
        && ws.live.last_phase == Some(Phase::Online)
        && cx.has_global::<ProtocolClientGlobal>();
    let item_hidden = ws.shell.hidden_items.contains(SYSTEM_RESOURCES_ITEM_ID);
    let status_bar_open = ws.shell.status_bar_shown();
    if !ws.is_live_mode()
        || !status_bar_open
        || item_hidden
        || !cx.has_global::<ProtocolClientGlobal>()
    {
        clear_for_proxy(&ws.live.http_client);
        if ws.shell.status_bar.system_resources.take().is_some() {
            crate::workspace::cached_panes::notify_status_bar_change(ws, cx);
        }
        return;
    }
    if !connected {
        let client = &cx.global::<ProtocolClientGlobal>().0;
        let kept = suspend_or_clear(client, &ws.live.http_client);
        if ws.shell.status_bar.system_resources != kept {
            ws.shell.status_bar.system_resources = kept;
            crate::workspace::cached_panes::notify_status_bar_change(ws, cx);
        }
        return;
    }

    let client = &cx.global::<ProtocolClientGlobal>().0;
    let (key, target) = (client_key(client), target_of(client));
    let generation = ws.live.connection_generation;
    let window_visible = window.is_window_active();
    let (cached, can_poll) = prepare_slot(
        key,
        &ws.live.http_client,
        generation,
        target,
        now,
        window_visible,
    );
    if ws.shell.status_bar.system_resources != cached {
        ws.shell.status_bar.system_resources = cached;
        crate::workspace::cached_panes::notify_status_bar_change(ws, cx);
    }
    if !can_poll || real_web_view_denied() || os_keychain_denied() {
        return;
    }
    let Some(http) = ws.secondary.upstream().http_client() else {
        return;
    };
    let Some(rt) = shared_runtime() else {
        return;
    };
    let (tx, rx) = async_channel::bounded(1);
    let Some(request_id) = launch_poll(key, generation, now, || {
        rt.spawn(async move {
            let outcome = fetch_local_hardware_outcome(&http).await;
            let _ = tx.send(outcome).await;
        })
    }) else {
        return;
    };
    cx.spawn_in(window, async move |weak, cx| {
        let Ok(outcome) = rx.recv().await else {
            clear_in_flight(key, generation, request_id);
            return;
        };
        if weak
            .update_in(cx, |this, _, cx| {
                apply_outcome_to_workspace(this, key, generation, request_id, outcome, cx);
            })
            .is_err()
        {
            clear_in_flight(key, generation, request_id);
        }
    })
    .detach();
}

#[cfg(test)]
#[path = "system_resources_poll_tests.rs"]
mod tests;
