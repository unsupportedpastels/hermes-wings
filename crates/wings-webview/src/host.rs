//! Lazy lifecycle manager and idle-eviction wrapper for secondary Portal surfaces.
//!
//! Keeps zero webviews instantiated at startup (`HostLifecycleState::Cold`),
//! lazily spawns at most one reusable surface slot on [`WebViewHost::ensure_surface`],
//! routes subsequent [`WebViewHost::navigate_surface`] calls through that same
//! slot, and drops both the [`WebViewBackend`] and its [`gpui::NativeView`] handle
//! once the page is closed and holds no unsaved work ([`leave`]).

use std::collections::VecDeque;
use std::fmt;
use std::time::{Duration, Instant};

use crate::backend::{BrowserHost, WebViewBackend, new_web_view_with_options};
use crate::bridge::{
    PortalBridgeFromWeb, PortalBridgeToWeb, VisibilityReason, encode_host_message_script,
};
use crate::embed::{PortalEmbedServer, PortalUpstream};
use crate::events::{LoadRefused, NavState, WebViewConfig, WebViewInitOptions};
use crate::guards::{backend_available, real_web_view_denied};
use crate::host_bridge::{
    handle_bridge_call, handle_open_external, is_async_bridge_method, unsupported_host_op,
};
use crate::policy::FilePin;

pub use crate::host_bridge::{
    BridgeContext, DeferredBridgeOp, bridge_ok_response, execute_deferred_bridge_op,
};

/// Default idle eviction timeout once a secondary surface is hidden (180 seconds).
pub const DEFAULT_IDLE_TTL: Duration = Duration::from_secs(180);

const MAX_BRIDGE_PAYLOAD_BYTES: usize = 4 * 1024 * 1024;
/// Maximum outbound bridge messages queued while `Cold` or not yet ready.
pub const MAX_PENDING_BRIDGE_MESSAGES: usize = 128;

/// Secondary Portal routes hosted lazily in the OS webview rather than native GPUI.
/// Matches [`crate::SECONDARY_SURFACES`] one-for-one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SecondarySurface {
    Settings,
    Marketplace,
    AccountBilling,
    Onboarding,
    Inbox,
    Routines,
    Library,
    ConnectorsMcp,
    Plugins,
    /// Opt-in bundled Desktop plugin route (`defaultEnabled=false`).
    Kanban,
    LocalModels,
}

impl SecondarySurface {
    /// All secondary surfaces in canonical [`crate::SECONDARY_SURFACES`] order.
    pub const ALL: [Self; 11] = [
        Self::Settings,
        Self::Marketplace,
        Self::AccountBilling,
        Self::Onboarding,
        Self::Inbox,
        Self::Routines,
        Self::Library,
        Self::ConnectorsMcp,
        Self::Plugins,
        Self::Kanban,
        Self::LocalModels,
    ];

    /// Canonical slug matching [`crate::SECONDARY_SURFACES`].
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Settings => "settings",
            Self::Marketplace => "marketplace",
            Self::AccountBilling => "account-billing",
            Self::Onboarding => "onboarding",
            Self::Inbox => "inbox",
            Self::Routines => "routines",
            Self::Library => "library",
            Self::ConnectorsMcp => "connectors-mcp",
            Self::Plugins => "plugins",
            Self::Kanban => "kanban",
            Self::LocalModels => "local-models",
        }
    }

    /// Parses a canonical slug from [`crate::SECONDARY_SURFACES`].
    pub fn from_slug(slug: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.as_str() == slug)
    }

    /// Default initial route path for this surface.
    pub const fn default_route(self) -> &'static str {
        match self {
            Self::Settings => "/settings",
            Self::Marketplace => "/capabilities",
            Self::AccountBilling => "/settings?tab=billing",
            Self::Onboarding => "/settings?tab=gateway",
            Self::Inbox => "/inbox",
            Self::Routines => "/cron",
            Self::Library => "/artifacts",
            Self::ConnectorsMcp => "/connections",
            Self::Plugins => "/capabilities?tab=plugins",
            Self::Kanban => "/kanban",
            Self::LocalModels => "/settings?tab=providers&pview=local",
        }
    }
}

/// Errors produced by [`WebViewHost`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WebViewError {
    /// Current platform has no embedded native webview backend.
    UnsupportedPlatform,
    /// Required native webview runtime (Windows WebView2) is not installed.
    RuntimeMissing,
    /// Backend construction or window attachment failed.
    CreateFailed(String),
    /// Called an operation requiring an already-mounted surface while cold.
    NotMounted,
}

impl fmt::Display for WebViewError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedPlatform => f.write_str("this platform has no in-app webview yet"),
            Self::RuntimeMissing => f.write_str("Microsoft Edge WebView2 Runtime is missing."),
            Self::CreateFailed(msg) => write!(f, "failed to create webview: {msg}"),
            Self::NotMounted => f.write_str("no secondary webview surface is mounted"),
        }
    }
}
impl std::error::Error for WebViewError {}
pub(crate) const fn missing_backend_error(win: bool) -> WebViewError {
    if win {
        WebViewError::RuntimeMissing
    } else {
        WebViewError::UnsupportedPlatform
    }
}

/// Opaque handle identifying a mounted webview slot generation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WebViewHandle {
    generation: u64,
    surface: SecondarySurface,
}

impl WebViewHandle {
    /// Monotonic generation incremented each time a new backend is created.
    pub const fn generation(self) -> u64 {
        self.generation
    }

    /// Active secondary surface associated with this handle.
    pub const fn surface(self) -> SecondarySurface {
        self.surface
    }
}

/// Lifecycle state of the single managed secondary webview slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostLifecycleState {
    /// No webview instance exists.
    Cold,
    /// Webview is mounted and waiting for `guest.ready`.
    Warming,
    /// Webview is mounted, ready, and visible/active.
    Active,
    /// Webview is mounted but hidden; eligible for idle eviction once clean.
    Hidden,
}

struct TrackedBackend {
    inner: Box<dyn WebViewBackend>,
    generation: u64,
    load_seq: u64,
    ready: bool,
    loaded: bool,
}

impl TrackedBackend {
    fn on_load(&mut self) {
        self.load_seq = self.load_seq.wrapping_add(1);
        let was_loaded = std::mem::replace(&mut self.loaded, true);
        let was_ready = std::mem::replace(&mut self.ready, false);
        if was_loaded || was_ready {
            self.generation = self.generation.saturating_add(1);
        }
    }
}

macro_rules! fwd_backend {
    () => {};
    (fn $n:ident(&self $(, $a:ident: $t:ty)*) $(-> $r:ty)?; $($rest:tt)*) => {
        fn $n(&self $(, $a: $t)*) $(-> $r)? { self.inner.$n($($a),*) } fwd_backend!($($rest)*);
    };
    (fn $n:ident(&mut self $(, $a:ident: $t:ty)*) $(-> $r:ty)?; $($rest:tt)*) => {
        fn $n(&mut self $(, $a: $t)*) $(-> $r)? { self.inner.$n($($a),*) } fwd_backend!($($rest)*);
    };
}
impl WebViewBackend for TrackedBackend {
    fn load_url(&mut self, url: &str) -> Result<(), LoadRefused> {
        self.inner.load_url(url).inspect(|()| self.on_load())
    }
    fn load_file(&mut self, path_or_url: &str) -> Result<(), LoadRefused> {
        self.inner
            .load_file(path_or_url)
            .inspect(|()| self.on_load())
    }
    fn load_html(&mut self, html: &str) {
        self.inner.load_html(html);
        self.on_load();
    }
    fn reload(&mut self) {
        self.inner.reload();
        self.on_load();
    }
    fwd_backend! {
        fn set_inspectable(&mut self, on: bool);
        fn go_back(&mut self);
        fn go_forward(&mut self);
        fn stop(&mut self);
        fn evaluate_script(&mut self, script: &str, done: Box<dyn FnOnce(Result<String, String>)>);
        fn nav_state(&self) -> NavState;
        fn file_pin(&self) -> Option<FilePin>;
        fn partition(&self) -> String;
        fn sync_bounds(&mut self, bounds: Option<gpui::Bounds<gpui::Pixels>>, scale: f32);
        fn set_visible(&mut self, visible: bool);
        fn set_parked(&mut self, parked: bool);
        fn set_background_rgba(&mut self, r: u8, g: u8, b: u8, a: u8);
        fn set_corner_clip(&mut self, radius_pt: f32, mask: crate::events::CornerMask);
        fn pump_events(&mut self);
        fn edit_command(&mut self, command: crate::EditCommand) -> Result<(), String>;
    }
}

struct WebViewSlot {
    surface: SecondarySurface,
    route: String,
    // Drop `native_view` before `backend` so AppKit detaches before teardown.
    native_view: Option<gpui::NativeView>,
    backend: TrackedBackend,
}

impl WebViewSlot {
    fn handle(&self) -> WebViewHandle {
        WebViewHandle {
            generation: self.backend.generation,
            surface: self.surface,
        }
    }
}

/// Result of starting non-blocking inbound bridge dispatch on [`WebViewHost`].
#[derive(Clone, Debug, PartialEq)]
pub enum BridgeDispatchAction {
    /// Message completed synchronously on the UI thread (or required no reply).
    Immediate(PortalBridgeFromWeb),
    /// Blocking upstream operation (`guest.api`, `guest.mintWsTicket`, or an
    /// async `guest.bridge` call) to run on a background executor and deliver
    /// via [`WebViewHost::deliver_bridge_response`].
    Defer {
        message: PortalBridgeFromWeb,
        surface: SecondarySurface,
        surface_generation: u64,
        op: DeferredBridgeOp,
    },
}

/// Callback pair returned by a slot factory.
pub type BuiltWebView = (Box<dyn WebViewBackend>, Option<gpui::NativeView>);

/// Manages a single lazily instantiated, idle-evictable webview slot shared
/// across all secondary Portal routes.
pub struct WebViewHost {
    slot: Option<WebViewSlot>,
    embed_server: Option<PortalEmbedServer>,
    next_generation: u64,
    synced_load_seq: u64,
    active: bool,
    hidden_since: Option<Instant>,
    dirty: bool,
    dirty_reasons: Vec<String>,
    outbound_queue: VecDeque<PortalBridgeToWeb>,
    handles_host_ops: bool,
    provider_oauth_armed: bool,
}

impl Default for WebViewHost {
    fn default() -> Self {
        Self::new()
    }
}

impl WebViewHost {
    /// Creates a cold host holding zero webviews and no loopback server.
    pub fn new() -> Self {
        Self {
            slot: None,
            embed_server: None,
            next_generation: 1,
            synced_load_seq: 0,
            active: false,
            hidden_since: None,
            dirty: false,
            dirty_reasons: Vec::new(),
            outbound_queue: VecDeque::new(),
            handles_host_ops: false,
            provider_oauth_armed: false,
        }
    }
    /// Returns the number of currently mounted webviews (`0` or `1`).
    pub fn view_count(&self) -> usize {
        usize::from(self.slot.is_some())
    }
    /// Returns `true` if a webview slot is currently mounted.
    pub fn is_mounted(&self) -> bool {
        self.slot.is_some()
    }
    /// Current lifecycle state.
    pub fn state(&self) -> HostLifecycleState {
        let Some(slot) = &self.slot else {
            return HostLifecycleState::Cold;
        };
        if !self.active {
            HostLifecycleState::Hidden
        } else if slot.backend.ready {
            HostLifecycleState::Active
        } else {
            HostLifecycleState::Warming
        }
    }
    /// Currently targeted secondary surface, if mounted.
    pub fn current_surface(&self) -> Option<SecondarySurface> {
        self.slot.as_ref().map(|s| s.surface)
    }
    /// Currently targeted secondary surface and slot generation, if mounted.
    pub fn current_surface_generation(&self) -> Option<(SecondarySurface, u64)> {
        self.slot
            .as_ref()
            .map(|s| (s.surface, s.backend.generation))
    }
    /// Handle for the currently mounted webview slot, if any.
    pub fn current_handle(&self) -> Option<WebViewHandle> {
        self.slot.as_ref().map(WebViewSlot::handle)
    }
    /// Currently targeted route string, if mounted.
    pub fn current_route(&self) -> Option<&str> {
        self.slot.as_ref().map(|s| s.route.as_str())
    }
    /// Configures whether caller answers `Clipboard`/`Dialog`/`Notify` via [`Self::deliver_bridge_response`].
    pub fn set_handles_host_ops(&mut self, enabled: bool) {
        self.handles_host_ops = enabled;
    }
    fn backend_load_stale(&self) -> bool {
        self.slot
            .as_ref()
            .is_some_and(|s| s.backend.load_seq != self.synced_load_seq)
    }
    fn sync_backend_load(&mut self) {
        if let Some(seq) = self.slot.as_ref().map(|s| s.backend.load_seq)
            && seq != self.synced_load_seq
        {
            self.synced_load_seq = seq;
            self.dirty = false;
            self.dirty_reasons.clear();
            self.outbound_queue.clear();
            self.provider_oauth_armed = false;
        }
    }
    /// What the page reports as busy. Closing it asks for real unsaved work instead.
    pub fn is_dirty(&self) -> bool {
        self.dirty && !self.backend_load_stale()
    }
    /// Reasons supplied with the current dirty-state guard, if any.
    pub fn dirty_reasons(&self) -> &[String] {
        if self.backend_load_stale() {
            &[]
        } else {
            &self.dirty_reasons
        }
    }
    /// Updates the busy flag reported by the page.
    pub fn set_dirty(&mut self, dirty: bool) {
        self.sync_backend_load();
        self.dirty = dirty;
        if !dirty {
            self.dirty_reasons.clear();
        }
    }
    /// Loads `url` in the mounted backend, clearing stale dirty/queued state when accepted.
    pub fn load_url(&mut self, url: &str) -> Result<Result<(), LoadRefused>, WebViewError> {
        let Some(slot) = &mut self.slot else {
            return Err(WebViewError::NotMounted);
        };
        let res = slot.backend.load_url(url);
        self.sync_backend_load();
        Ok(res)
    }
    /// Borrows the mounted backend, if any.
    pub fn backend(&self) -> Option<&dyn WebViewBackend> {
        self.slot
            .as_ref()
            .map(|s| &s.backend as &dyn WebViewBackend)
    }
    /// Mutably borrows the mounted backend, if any.
    pub fn backend_mut(&mut self) -> Option<&mut (dyn WebViewBackend + 'static)> {
        self.slot
            .as_mut()
            .map(|s| &mut s.backend as &mut (dyn WebViewBackend + 'static))
    }
    /// Borrows the mounted `gpui::NativeView`, if any.
    pub fn native_view(&self) -> Option<&gpui::NativeView> {
        self.slot.as_ref().and_then(|s| s.native_view.as_ref())
    }
    /// Borrows the lazily attached [`PortalEmbedServer`], if any.
    pub fn embed_server(&self) -> Option<&PortalEmbedServer> {
        self.embed_server.as_ref()
    }
    /// Attaches a [`PortalEmbedServer`] whose lifetime tracks the mounted slot, returning any prior server.
    pub fn attach_embed_server(&mut self, server: PortalEmbedServer) -> Option<PortalEmbedServer> {
        self.embed_server.replace(server)
    }
    /// Replaces any attached [`PortalEmbedServer`], retiring the prior server off-thread.
    pub fn replace_embed_server(&mut self, server: PortalEmbedServer) {
        drop_embed_server(self.embed_server.replace(server));
    }
    /// Detaches and retires any attached [`PortalEmbedServer`] off-thread.
    pub fn clear_embed_server(&mut self) {
        drop_embed_server(self.embed_server.take());
    }
    /// Number of outbound bridge messages queued waiting for `guest.ready`.
    pub fn pending_outbound_len(&self) -> usize {
        if self.backend_load_stale() {
            0
        } else {
            self.outbound_queue.len()
        }
    }

    /// Lazily ensures a single webview slot exists for `surface`, reusing an existing slot.
    pub fn ensure_surface(
        &mut self,
        surface: SecondarySurface,
        config: &WebViewConfig,
        host: BrowserHost,
        window: &mut gpui::Window,
        cx: &mut gpui::App,
    ) -> Result<WebViewHandle, WebViewError> {
        let opts = WebViewInitOptions::default();
        self.ensure_surface_with_options(surface, config, &opts, host, window, cx)
    }
    /// Like [`Self::ensure_surface`] with explicit [`WebViewInitOptions`] on cold creation.
    pub fn ensure_surface_with_options(
        &mut self,
        surface: SecondarySurface,
        config: &WebViewConfig,
        options: &WebViewInitOptions,
        host: BrowserHost,
        window: &mut gpui::Window,
        cx: &mut gpui::App,
    ) -> Result<WebViewHandle, WebViewError> {
        self.ensure_surface_with(surface, || {
            if !real_web_view_denied() && !backend_available() {
                return Err(missing_backend_error(cfg!(target_os = "windows")));
            }
            new_web_view_with_options(config, options, host, window, cx)
                .map_err(WebViewError::CreateFailed)
        })
    }
    /// Like [`Self::ensure_surface`], using a custom factory (e.g. headless test stubs).
    pub fn ensure_surface_with<F: FnOnce() -> Result<BuiltWebView, WebViewError>>(
        &mut self,
        surface: SecondarySurface,
        create: F,
    ) -> Result<WebViewHandle, WebViewError> {
        if self.slot.is_some() {
            let route = surface.default_route().to_string();
            self.navigate_surface(surface, &route)?;
            self.set_active(true);
            return Ok(self.slot.as_ref().expect("checked is_some").handle());
        }

        let (inner, native_view) = create()?;
        let generation = self.next_generation;
        self.next_generation = generation.saturating_add(1);
        let backend = TrackedBackend {
            inner,
            generation,
            load_seq: 0,
            ready: false,
            loaded: false,
        };
        let route = surface.default_route().to_string();
        self.slot = Some(WebViewSlot {
            surface,
            route,
            backend,
            native_view,
        });
        self.synced_load_seq = 0;
        self.active = true;
        self.hidden_since = None;
        self.dirty = false;
        self.dirty_reasons.clear();
        Ok(WebViewHandle {
            generation,
            surface,
        })
    }

    /// Switches the mounted slot to `surface` and `route`; returns `NotMounted` when cold.
    pub fn navigate_surface(
        &mut self,
        surface: SecondarySurface,
        route: &str,
    ) -> Result<(), WebViewError> {
        let Some(slot) = &mut self.slot else {
            return Err(WebViewError::NotMounted);
        };
        let changed = slot.surface != surface || slot.route != route;
        slot.surface = surface;
        slot.route = route.to_string();
        if changed {
            if route != "/settings?tab=providers&pview=accounts" {
                self.cancel_provider_oauth();
            }
            self.post_bridge_message(PortalBridgeToWeb::Navigate {
                to: route.to_string(),
                replace: Some(false),
            });
        }
        Ok(())
    }

    /// Marks the mounted webview active or hidden, updating the idle eviction timer.
    pub fn set_active(&mut self, active: bool) {
        self.set_active_at(active, Instant::now());
    }
    /// Deterministic variant of [`Self::set_active`] for tests and schedulers.
    pub fn set_active_at(&mut self, active: bool, now: Instant) {
        self.set_active_with_visibility(active, now, true);
    }
    /// Updates active state, deferring `backend.set_visible(true)` when `show_backend` is `false`.
    pub fn set_active_with_visibility(&mut self, active: bool, now: Instant, show_backend: bool) {
        let Some(slot) = &mut self.slot else {
            (self.active, self.hidden_since) = (false, None);
            return;
        };
        if self.active == active {
            return;
        }
        (self.active, self.hidden_since) = (active, (!active).then_some(now));
        slot.backend.set_parked(!active);
        if !active || show_backend {
            slot.backend.set_visible(active);
        }
        if !active {
            self.cancel_provider_oauth();
        }
        let reason = [VisibilityReason::Hidden, VisibilityReason::Shown][usize::from(active)];
        self.post_bridge_message(PortalBridgeToWeb::VisibilityChanged {
            visible: active,
            reason,
        });
    }
    /// Forwards an RGBA backing color to the mounted backend, if any.
    pub fn sync_background(&mut self, r: u8, g: u8, b: u8, a: u8) {
        if let Some(slot) = &mut self.slot {
            slot.backend.set_background_rgba(r, g, b, a);
        }
    }

    /// Native event name dispatched to launch a clicked expired provider's sign-in flow.
    pub const START_PROVIDER_OAUTH_EVENT: &str = "wings.startProviderOAuth";
    /// Native event name dispatched to cancel any pending provider sign-in hand-off.
    pub const CANCEL_PROVIDER_OAUTH_EVENT: &str = "wings.cancelProviderOAuth";

    /// Drops any queued `wings.startProviderOAuth` event and notifies a ready guest when armed.
    pub fn cancel_provider_oauth(&mut self) {
        self.sync_backend_load();
        self.outbound_queue.retain(|m| {
            !matches!(m, PortalBridgeToWeb::NativeEvent { name, .. } if name == Self::START_PROVIDER_OAUTH_EVENT)
        });
        if !std::mem::take(&mut self.provider_oauth_armed) {
            return;
        }
        if let Some(slot) = &mut self.slot
            && slot.backend.ready
        {
            dispatch_to_backend(
                &mut slot.backend,
                &PortalBridgeToWeb::NativeEvent {
                    name: Self::CANCEL_PROVIDER_OAUTH_EVENT.to_owned(),
                    detail: serde_json::json!({}),
                },
            );
        }
    }

    /// Sends an outbound bridge message immediately if the guest is ready, or
    /// queues up to [`MAX_PENDING_BRIDGE_MESSAGES`] (dropping oldest) until
    /// `guest.ready` arrives.
    pub fn post_bridge_message(&mut self, msg: PortalBridgeToWeb) {
        self.sync_backend_load();
        if let PortalBridgeToWeb::NativeEvent { ref name, .. } = msg
            && name == Self::START_PROVIDER_OAUTH_EVENT
        {
            self.provider_oauth_armed = true;
        }
        if let Some(slot) = &mut self.slot
            && slot.backend.ready
        {
            dispatch_to_backend(&mut slot.backend, &msg);
            return;
        }
        while self.outbound_queue.len() >= MAX_PENDING_BRIDGE_MESSAGES {
            self.outbound_queue.pop_front();
        }
        self.outbound_queue.push_back(msg);
    }
    /// Marks the mounted guest ready and flushes any queued outbound messages.
    pub fn mark_ready(&mut self) {
        self.sync_backend_load();
        let Some(slot) = &mut self.slot else {
            return;
        };
        slot.backend.ready = true;
        while let Some(msg) = self.outbound_queue.pop_front() {
            dispatch_to_backend(&mut slot.backend, &msg);
        }
    }

    /// Applies an inbound bridge message to host lifecycle state.
    pub fn handle_bridge_message(&mut self, msg: &PortalBridgeFromWeb) {
        match msg {
            PortalBridgeFromWeb::Ready { .. } => self.mark_ready(),
            PortalBridgeFromWeb::Dirty { dirty, reasons } => {
                self.sync_backend_load();
                self.dirty = *dirty;
                self.dirty_reasons = if *dirty { reasons.clone() } else { Vec::new() };
            }
            _ => {}
        }
    }
    /// Parses a raw JSON bridge payload with a default [`BridgeContext`] and returns the parsed message.
    pub fn dispatch_bridge_message(
        &mut self,
        payload: &str,
        upstream: &dyn PortalUpstream,
    ) -> Option<PortalBridgeFromWeb> {
        let ctx = BridgeContext::default();
        self.dispatch_bridge_message_with_context(payload, &ctx, upstream)
    }
    /// Parses a raw JSON bridge payload, executes host-handled messages synchronously, and returns it.
    pub fn dispatch_bridge_message_with_context(
        &mut self,
        payload: &str,
        ctx: &BridgeContext,
        upstream: &dyn PortalUpstream,
    ) -> Option<PortalBridgeFromWeb> {
        match self.begin_bridge_dispatch_with_context(payload, ctx, upstream)? {
            BridgeDispatchAction::Immediate(msg) => Some(msg),
            BridgeDispatchAction::Defer {
                message,
                surface,
                surface_generation,
                op,
            } => {
                let response = execute_deferred_bridge_op(&op, ctx, upstream);
                self.deliver_bridge_response(surface, surface_generation, response);
                Some(message)
            }
        }
    }
    /// Parses a raw JSON bridge payload without blocking on upstream HTTP I/O (defers blocking ops).
    pub fn begin_bridge_dispatch_with_context(
        &mut self,
        payload: &str,
        ctx: &BridgeContext,
        upstream: &dyn PortalUpstream,
    ) -> Option<BridgeDispatchAction> {
        if payload.len() > MAX_BRIDGE_PAYLOAD_BYTES {
            return None;
        }
        let msg: PortalBridgeFromWeb = serde_json::from_str(payload).ok()?;
        let fallback_origin = self.embed_server.as_ref().and_then(|s| s.origin());
        let reply = match &msg {
            PortalBridgeFromWeb::Ready { .. } | PortalBridgeFromWeb::Dirty { .. } => {
                self.handle_bridge_message(&msg);
                None
            }
            PortalBridgeFromWeb::OpenExternal { id, url } => {
                Some(handle_open_external(id, url, upstream))
            }
            PortalBridgeFromWeb::ApiRequest { id, request, .. } => {
                let op = DeferredBridgeOp::Api {
                    id: id.clone(),
                    request: request.clone(),
                };
                return Some(self.defer_or_immediate(msg, op));
            }
            PortalBridgeFromWeb::BridgeCall { id, method, args } => {
                if is_async_bridge_method(method) {
                    let op = DeferredBridgeOp::BridgeCall {
                        id: id.clone(),
                        method: method.clone(),
                        args: args.clone(),
                        fallback_origin,
                    };
                    return Some(self.defer_or_immediate(msg, op));
                }
                Some(handle_bridge_call(
                    id,
                    method,
                    args,
                    ctx,
                    fallback_origin.as_deref(),
                ))
            }
            PortalBridgeFromWeb::MintWsTicket {
                id,
                socket,
                connection_id,
                profile,
                plugin_id,
                path,
            } => {
                let op = DeferredBridgeOp::MintWsTicket {
                    id: id.clone(),
                    socket: socket.clone(),
                    connection_id: connection_id.clone(),
                    profile: profile.clone(),
                    plugin_id: plugin_id.clone(),
                    path: path.clone(),
                };
                return Some(self.defer_or_immediate(msg, op));
            }
            PortalBridgeFromWeb::Clipboard { id, .. }
            | PortalBridgeFromWeb::Dialog { id, .. }
            | PortalBridgeFromWeb::Notify { id, .. } => {
                (!self.handles_host_ops).then(|| unsupported_host_op(id))
            }
            _ => None,
        };
        if let (Some(response), Some(slot)) = (reply.as_ref(), &mut self.slot) {
            dispatch_to_backend(&mut slot.backend, response);
        }
        Some(BridgeDispatchAction::Immediate(msg))
    }

    fn defer_or_immediate(
        &self,
        message: PortalBridgeFromWeb,
        op: DeferredBridgeOp,
    ) -> BridgeDispatchAction {
        match &self.slot {
            Some(slot) => BridgeDispatchAction::Defer {
                message,
                surface: slot.surface,
                surface_generation: slot.backend.generation,
                op,
            },
            None => BridgeDispatchAction::Immediate(message),
        }
    }
    /// Delivers a deferred bridge response when the mounted slot matches `surface` and `generation`.
    pub fn deliver_bridge_response(
        &mut self,
        surface: SecondarySurface,
        generation: u64,
        response: PortalBridgeToWeb,
    ) -> bool {
        if let Some(slot) = &mut self.slot
            && slot.surface == surface
            && slot.backend.generation == generation
        {
            dispatch_to_backend(&mut slot.backend, &response);
            return true;
        }
        false
    }
}

fn dispatch_to_backend(backend: &mut dyn WebViewBackend, msg: &PortalBridgeToWeb) {
    if let Ok(script) = encode_host_message_script(msg) {
        backend.evaluate_script(&script, Box::new(|_| {}));
    }
}
#[path = "host_leave.rs"]
mod leave;
use leave::drop_embed_server;
pub use leave::{HeldWork, ReleaseWitness};
#[cfg(test)]
#[path = "host_reload_tests.rs"]
mod reload_tests;
#[cfg(test)]
#[path = "host_tests.rs"]
mod tests;
