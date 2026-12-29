//! Thin GPUI `Global` wrappers for platform services, the lazy webview host,
//! protocol state, and runtime ownership.

#[path = "deep_link.rs"]
pub mod deep_link;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};

use gpui::{App, BorrowAppContext, Global, WindowAppearance, WindowHandle, WindowId};
use wings_platform::completion_sound::Sounds;
use wings_platform::keep_awake::{self, KeepAwake};
#[cfg(any(unix, windows))]
use wings_platform::single_instance::{self, Handoff, Primary};
use wings_protocol::core::Client;
use wings_protocol::credentials::os_keychain_denied;
use wings_ui::{PortalAccent, Theme};
use wings_webview::WebViewHost;

use crate::RuntimeOptions;
use crate::first_run::LocalBackendManager;
use crate::runtime::RuntimeHandle;
use crate::upstream::GatewayPortalUpstream;

/// GPUI global owning spawned local Hermes backend child processes.
pub struct LocalBackendGlobal(pub Arc<LocalBackendManager>);

impl Global for LocalBackendGlobal {}

/// GPUI global wrapper around [`Sounds`].
pub struct SoundsGlobal(pub Sounds);

impl Global for SoundsGlobal {}

/// GPUI global wrapper around [`KeepAwake`].
pub struct KeepAwakeGlobal(pub KeepAwake);

impl Global for KeepAwakeGlobal {}

/// GPUI global guard holding the single-instance lock for the app lifetime.
#[cfg(any(unix, windows))]
pub struct InstanceGuard {
    primary: Primary,
}

#[cfg(any(unix, windows))]
impl InstanceGuard {
    /// Wraps a claimed [`Primary`] single-instance lock.
    pub fn new(primary: Primary) -> Self {
        Self { primary }
    }

    /// Returns `true` when the handoff listener endpoint is currently active.
    pub fn listening(&self) -> bool {
        self.primary.listening()
    }
}

#[cfg(any(unix, windows))]
impl Global for InstanceGuard {}

/// Per-window lazy [`WebViewHost`] and ownership metadata.
#[derive(Default)]
pub(crate) struct PageHostSlot {
    pub(crate) host: WebViewHost,
    pub(crate) meta: SecondaryHostMeta,
}

/// GPUI global owning at most one lazily created [`WebViewHost`] per open OS window.
/// Starts empty (`0` views allocated at startup).
#[derive(Default)]
pub struct WebViewHostGlobal {
    slots: HashMap<WindowId, PageHostSlot>,
    #[cfg(test)]
    detached: Option<PageHostSlot>,
}

impl WebViewHostGlobal {
    /// Creates an empty per-window webview host table.
    pub fn new() -> Self {
        Self::default()
    }

    pub(crate) fn slot(&self, window: Option<WindowId>) -> Option<&PageHostSlot> {
        match window {
            Some(id) => {
                let found = self.slots.get(&id);
                #[cfg(test)]
                let found = found.or_else(|| {
                    self.slots
                        .is_empty()
                        .then_some(self.detached.as_ref())
                        .flatten()
                        .filter(|s| s.meta.owner_window.is_none_or(|w| w == id))
                });
                found
            }
            None => {
                #[cfg(test)]
                {
                    self.detached.as_ref()
                }
                #[cfg(not(test))]
                {
                    None
                }
            }
        }
    }

    pub(crate) fn slot_mut(&mut self, window: Option<WindowId>) -> Option<&mut PageHostSlot> {
        match window {
            Some(id) => {
                let empty = self.slots.is_empty();
                let found = self.slots.get_mut(&id);
                #[cfg(test)]
                let found = found.or_else(|| {
                    empty
                        .then_some(self.detached.as_mut())
                        .flatten()
                        .filter(|s| s.meta.owner_window.is_none_or(|w| w == id))
                });
                let _ = empty;
                found
            }
            None => {
                #[cfg(test)]
                {
                    self.detached.as_mut()
                }
                #[cfg(not(test))]
                {
                    None
                }
            }
        }
    }

    pub(crate) fn slot_for_window_mut(&mut self, window: WindowId) -> &mut PageHostSlot {
        #[cfg(test)]
        if !self.slots.contains_key(&window)
            && self.slots.is_empty()
            && self
                .detached
                .as_ref()
                .is_some_and(|s| s.meta.owner_window.is_none_or(|w| w == window))
            && let Some(slot) = self.detached.take()
        {
            self.slots.insert(window, slot);
        }
        self.slots.entry(window).or_default()
    }

    #[cfg(test)]
    pub(crate) fn from_single_for(host: WebViewHost, owner_host: u64) -> Self {
        Self {
            slots: HashMap::new(),
            detached: Some(PageHostSlot {
                host,
                meta: SecondaryHostMeta {
                    owner_host: Some(owner_host),
                    ..Default::default()
                },
            }),
        }
    }

    #[cfg(test)]
    pub(crate) fn test_host(&self) -> Option<&WebViewHost> {
        assert!(
            self.slots.len() <= 1,
            "test_host() is only valid with at most one window slot; use host(Some(window_id))"
        );
        self.slots
            .values()
            .next()
            .or(self.detached.as_ref())
            .map(|s| &s.host)
    }

    #[cfg(test)]
    pub(crate) fn test_host_mut(&mut self) -> &mut WebViewHost {
        assert!(
            self.slots.len() <= 1,
            "test_host_mut() is only valid with at most one window slot; use host_mut(Some(window_id))"
        );
        if self.slots.len() == 1 && self.detached.is_none() {
            &mut self.slots.values_mut().next().expect("checked len").host
        } else {
            &mut self.detached.get_or_insert_with(PageHostSlot::default).host
        }
    }

    #[cfg(test)]
    pub(crate) fn slot_or_init_mut(&mut self, window: Option<WindowId>) -> &mut PageHostSlot {
        match window {
            Some(id) => self.slots.entry(id).or_default(),
            None => self.detached.get_or_insert_with(PageHostSlot::default),
        }
    }

    pub(crate) fn host(&self, window: Option<WindowId>) -> Option<&WebViewHost> {
        self.slot(window).map(|s| &s.host)
    }

    pub(crate) fn host_mut(&mut self, window: Option<WindowId>) -> Option<&mut WebViewHost> {
        self.slot_mut(window).map(|s| &mut s.host)
    }

    pub(crate) fn slot_by_host_mut(&mut self, host_id: u64) -> Option<&mut PageHostSlot> {
        let matches = |s: &&mut PageHostSlot| s.meta.owner_host == Some(host_id);
        let found = self.slots.values_mut().find(matches);
        #[cfg(test)]
        let found = found.or_else(|| self.detached.as_mut().filter(matches));
        found
    }

    pub(crate) fn meta(&self, window: Option<WindowId>) -> SecondaryHostMeta {
        self.slot(window)
            .map(|s| s.meta.clone())
            .unwrap_or_default()
    }

    pub(crate) fn for_each_mounted(&mut self, mut f: impl FnMut(&mut WebViewHost)) {
        for slot in self.slots.values_mut() {
            if slot.host.is_mounted() {
                f(&mut slot.host);
            }
        }
        #[cfg(test)]
        if let Some(slot) = self.detached.as_mut()
            && slot.host.is_mounted()
        {
            f(&mut slot.host);
        }
    }

    /// Returns a transient handle to any running shared loopback server matching `(root, markers)`.
    pub(crate) fn shared_embed_for(
        &self,
        canonical_root: &std::path::Path,
        require_build_markers: bool,
    ) -> Option<wings_webview::embed::SharedLoopbackServer> {
        self.slots
            .values()
            .filter_map(|s| s.host.embed_server())
            .find_map(|s| s.shared_handle_if_matches(canonical_root, require_build_markers))
    }

    pub(crate) fn embed_origins(&self) -> Vec<String> {
        let mut out = Vec::new();
        for origin in self
            .slots
            .values()
            .filter_map(|s| s.host.embed_server().and_then(|e| e.origin()))
        {
            if !out.contains(&origin) {
                out.push(origin);
            }
        }
        #[cfg(test)]
        if let Some(origin) = self
            .detached
            .as_ref()
            .and_then(|s| s.host.embed_server().and_then(|e| e.origin()))
            && !out.contains(&origin)
        {
            out.push(origin);
        }
        out
    }

    /// Returns the total number of mounted secondary webviews across all windows.
    pub fn view_count(&self) -> usize {
        let count: usize = self.slots.values().map(|s| s.host.view_count()).sum();
        #[cfg(test)]
        let count = count + self.detached.as_ref().map_or(0, |s| s.host.view_count());
        count
    }

    /// Returns the number of live per-window slot entries currently tracked.
    #[cfg(test)]
    pub(crate) fn slot_count(&self) -> usize {
        self.slots.len() + usize::from(self.detached.is_some())
    }

    pub(crate) fn evict_window(&mut self, window: WindowId) -> bool {
        self.slots
            .remove(&window)
            .is_some_and(|mut s| s.host.force_evict())
    }

    pub(crate) fn evict_all(&mut self) -> bool {
        let mut any = false;
        for (_, mut slot) in self.slots.drain() {
            any |= slot.host.force_evict();
        }
        #[cfg(test)]
        if let Some(mut slot) = self.detached.take() {
            any |= slot.host.force_evict();
        }
        any
    }

    pub(crate) fn evict_hidden_clean(&mut self) -> bool {
        let mut any = false;
        let evict_one = |slot: &mut PageHostSlot| {
            if slot.host.is_hidden() && !slot.host.is_dirty() && slot.host.force_evict() {
                slot.meta = SecondaryHostMeta::default();
                true
            } else {
                false
            }
        };
        for slot in self.slots.values_mut() {
            any |= evict_one(slot);
        }
        #[cfg(test)]
        if let Some(slot) = self.detached.as_mut() {
            any |= evict_one(slot);
        }
        any
    }
}

impl Global for WebViewHostGlobal {}

#[derive(Clone)]
pub(crate) struct LoopbackBinding {
    root: PathBuf,
    require_build_markers: bool,
    upstream: Weak<GatewayPortalUpstream>,
}

impl LoopbackBinding {
    pub(crate) fn new(
        root: PathBuf,
        require_build_markers: bool,
        upstream: &Arc<GatewayPortalUpstream>,
    ) -> Self {
        Self {
            root,
            require_build_markers,
            upstream: Arc::downgrade(upstream),
        }
    }

    pub(crate) fn matches(
        &self,
        root: &Path,
        require_build_markers: bool,
        upstream: &Arc<GatewayPortalUpstream>,
    ) -> bool {
        self.root == root
            && self.require_build_markers == require_build_markers
            && self.upstream.ptr_eq(&Arc::downgrade(upstream))
    }
}

#[derive(Clone, Default)]
pub(crate) struct SecondaryHostMeta {
    pub(crate) owner_window: Option<WindowId>,
    pub(crate) owner_host: Option<u64>,
    pub(crate) loopback: Option<LoopbackBinding>,
}

pub(crate) fn secondary_host_meta_for(window: Option<WindowId>, cx: &App) -> SecondaryHostMeta {
    cx.try_global::<WebViewHostGlobal>()
        .map(|g| g.meta(window))
        .unwrap_or_default()
}

#[cfg(test)]
pub(crate) fn set_secondary_host_meta(meta: SecondaryHostMeta, cx: &mut App) {
    if cx.has_global::<WebViewHostGlobal>() {
        cx.update_global::<WebViewHostGlobal, _>(|g, _| {
            if let Some(w) = meta.owner_window {
                g.slot_for_window_mut(w).meta = meta;
            } else if g.slots.len() == 1 && g.detached.is_none() {
                g.slots.values_mut().next().expect("checked len").meta = meta;
            } else {
                g.slot_or_init_mut(None).meta = meta;
            }
        });
    }
}

pub(crate) fn clear_secondary_host_meta_for(window: Option<WindowId>, cx: &mut App) {
    if cx.has_global::<WebViewHostGlobal>() {
        cx.update_global::<WebViewHostGlobal, _>(|g, _| {
            if let Some(slot) = g.slot_mut(window) {
                slot.meta = SecondaryHostMeta::default();
            }
        });
    }
}

/// GPUI global wrapper around the deterministic protocol reducer [`Client`].
pub struct ProtocolClientGlobal(pub Client);

impl Global for ProtocolClientGlobal {}

/// GPUI global wrapper owning the optional background [`RuntimeHandle`].
pub struct RuntimeGlobal {
    handle: Option<RuntimeHandle>,
}

impl RuntimeGlobal {
    /// Wraps an active [`RuntimeHandle`].
    pub fn new(handle: RuntimeHandle) -> Self {
        Self {
            handle: Some(handle),
        }
    }

    /// Borrows the running [`RuntimeHandle`], if still active.
    pub fn handle(&self) -> Option<&RuntimeHandle> {
        self.handle.as_ref()
    }

    /// Takes ownership of the [`RuntimeHandle`] and shuts it down cleanly.
    pub fn shutdown(&mut self) {
        if let Some(handle) = self.handle.take() {
            handle.shutdown();
        }
    }
}

impl Global for RuntimeGlobal {}

/// Ends the connection and every command agents run on this computer.
pub fn shut_down_runtime(cx: &mut App) {
    if cx.has_global::<RuntimeGlobal>() {
        cx.update_global::<RuntimeGlobal, _>(|rt, _| rt.shutdown());
    }
}

/// App-level startup metadata shared across root views.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WingsAppGlobals {
    pub options: RuntimeOptions,
    pub protocol_baseline: &'static str,
    pub isolated: bool,
}

impl Global for WingsAppGlobals {}

/// Synchronizes the platform window appearance (macOS `NSApplication.appearance`)
/// with the active [`Theme`] polarity. No-op on platforms without an override hook.
pub(crate) fn sync_window_appearance(theme: Theme, cx: &App) {
    let appearance = if theme.is_dark() {
        WindowAppearance::Dark
    } else {
        WindowAppearance::Light
    };
    // Forcing an appearance stops macOS from reporting light and dark changes.
    cx.set_window_appearance((!theme.follows_system()).then_some(appearance));
}

fn resolve_startup_accent(
    state_preset: Option<&str>,
    load: impl FnOnce() -> Option<PortalAccent>,
) -> PortalAccent {
    state_preset
        .is_none()
        .then(load)
        .flatten()
        .unwrap_or_default()
}

/// Registers core `wings-app` globals on `cx`.
///
/// Always initializes [`WebViewHost`] cold (zero live webviews). Never touches
/// the real OS keychain, audio output, or power-save blocker when
/// [`os_keychain_denied`] is `true`.
pub fn register_globals(cx: &mut App, options: RuntimeOptions, runtime: Option<RuntimeHandle>) {
    let isolated = os_keychain_denied();
    let accent = resolve_startup_accent(
        options.state_preset.as_deref(),
        crate::prefs::load_portal_accent,
    );
    let theme = Theme::new(options.theme_mode, accent);
    let theme = theme.with_builtin(&options.skin).unwrap_or(theme);
    let theme = crate::backdrop::init(theme, options.state_preset.is_none());
    theme.set_global(cx);
    sync_window_appearance(theme, cx);
    crate::workspace::stage_pill::menu::load(cx);
    crate::fixture_parse::register_time_formatters();
    wings_composer::voice_ui::set_agent_orb_renderer(wings_overview::render_agent_orb_sized);

    let sounds = if isolated {
        Sounds::with_sink(None)
    } else {
        let shared = crate::prefs::load_shared_ui_prefs();
        let webapp = crate::bootstrap::resolve_webapp_dir(options.webapp_dir.as_deref());
        crate::stage_texture::init(&shared, webapp, cx);
        Sounds::new(&crate::sound_prefs::from_shared(&shared))
    };
    let keep_awake = if isolated {
        KeepAwake::with_blocker(keep_awake::DEFAULT_MODE, false, None, None)
    } else {
        crate::native_glue::restore();
        KeepAwake::restore()
    };

    cx.set_global(wings_sidebar::row_gestures::RowDateFormat(
        wings_platform::local_time::exact_date,
    ));
    cx.set_global(crate::window_tabs::splits::entry::SplitChats);
    cx.set_global(SoundsGlobal(sounds));
    cx.set_global(KeepAwakeGlobal(keep_awake));
    cx.set_global(LocalBackendGlobal(Arc::new(LocalBackendManager::default())));
    ensure_webview_host_global(cx, true);

    if let Some(handle) = runtime {
        let mut client = Client::new(handle.commands().clone());
        client.set_upload_wake(handle.inbox().wake.weak_signal());
        client.share_default_directory(crate::default_folder::shared());
        cx.set_global(ProtocolClientGlobal(client));
        cx.set_global(RuntimeGlobal::new(handle));
    }

    crate::unsent_glue::start(options.state_preset.as_deref(), cx);

    cx.set_global(WingsAppGlobals {
        options,
        protocol_baseline: wings_protocol::BASELINE_REV,
        isolated,
    });
}

/// Returns the number of currently mounted webviews across all windows in [`WebViewHostGlobal`].
pub fn webview_count(cx: &App) -> usize {
    cx.try_global::<WebViewHostGlobal>()
        .map_or(0, WebViewHostGlobal::view_count)
}

/// Force-evicts all mounted secondary webviews and loopback servers in [`WebViewHostGlobal`].
pub fn evict_webview_host(cx: &mut App) -> bool {
    cx.has_global::<WebViewHostGlobal>()
        && cx.update_global::<WebViewHostGlobal, _>(|global, _| global.evict_all())
}

/// Evicts only hidden, clean secondary webviews across windows (never visible or dirty pages).
pub(crate) fn evict_hidden_webview_hosts(cx: &mut App) -> bool {
    cx.has_global::<WebViewHostGlobal>()
        && cx.update_global::<WebViewHostGlobal, _>(|global, _| global.evict_hidden_clean())
}

struct WebViewHostCloseHook;
impl Global for WebViewHostCloseHook {}

/// Installs [`WebViewHostGlobal`] when absent and registers one shared window-close eviction hook.
pub(crate) fn ensure_webview_host_global(cx: &mut App, reset: bool) {
    if reset || !cx.has_global::<WebViewHostGlobal>() {
        cx.set_global(WebViewHostGlobal::new());
    }
    if !cx.has_global::<WebViewHostCloseHook>() {
        cx.set_global(WebViewHostCloseHook);
        cx.on_window_closed(|cx, id| {
            if cx.has_global::<deep_link::ConfirmedDeepLinks>() {
                cx.global_mut::<deep_link::ConfirmedDeepLinks>().forget(id);
            }
            evict_webview_host_for_window(id, cx);
        })
        .detach();
    }
}

/// Force-evicts and removes [`WebViewHostGlobal`]'s slot for `window_id` without touching peers.
pub fn evict_webview_host_for_window(window_id: WindowId, cx: &mut App) -> bool {
    let dropped = cx.has_global::<WebViewHostGlobal>()
        && cx.update_global::<WebViewHostGlobal, _>(|global, _| global.evict_window(window_id));
    if dropped {
        crate::workspace_actions::closed_page::note(&format!(
            "dropped: window {window_id:?} closed"
        ));
    }
    dropped
}

#[derive(Default)]
struct WorkspaceOpenPending(bool);

impl Global for WorkspaceOpenPending {}

/// Focuses the front-most live window of type `V` (checking window stack,
/// active window, then newest window) and returns its handle, or invokes
/// `create_window` and returns `None` when none exist.
pub fn focus_or_open_window<V: 'static>(
    cx: &mut App,
    create_window: impl FnOnce(&mut App),
) -> Option<WindowHandle<V>> {
    crate::tray_glue::restore(cx);
    let front = cx
        .window_stack()
        .and_then(|stack| stack.into_iter().find_map(|h| h.downcast::<V>()));
    let active = || cx.active_window().and_then(|h| h.downcast::<V>());
    let newest = || {
        cx.windows()
            .into_iter()
            .filter_map(|h| h.downcast::<V>())
            .next_back()
    };
    let focused = front.or_else(active).or_else(newest).filter(|handle| {
        handle
            .update(cx, |_, window, _| window.activate_window())
            .is_ok()
    });
    if focused.is_some() {
        cx.activate(true);
    } else {
        create_window(cx);
    }
    focused
}

/// Focuses the front-most live [`crate::WingsWorkspace`] window, or queues at
/// most one in-flight [`crate::bootstrap::open_main_window`] call and activates
/// the app when none exist.
pub fn focus_or_open_workspace(cx: &mut App) -> Option<WindowHandle<crate::WingsWorkspace>> {
    focus_or_open_window::<crate::WingsWorkspace>(cx, |cx| {
        if cx
            .try_global::<WorkspaceOpenPending>()
            .is_some_and(|pending| pending.0)
        {
            cx.activate(true);
            return;
        }
        cx.set_global(WorkspaceOpenPending(true));
        crate::bootstrap::open_main_window(cx);
        cx.activate(true);
        cx.spawn(async move |cx| {
            cx.update(|cx| cx.set_global(WorkspaceOpenPending(false)));
        })
        .detach();
    })
}

/// Handles a second-instance relaunch handoff by focusing the front-most live
/// window of type `V`, or creating one via `create_window` when none exist.
#[cfg(any(unix, windows))]
pub fn handle_second_instance<V: 'static>(
    handoff: &Handoff,
    cx: &mut App,
    create_window: impl FnOnce(&mut App),
) -> String {
    let line = single_instance::relaunch_log_line(handoff);
    let _ = focus_or_open_window::<V>(cx, create_window);
    line
}

/// Stores `primary` in [`InstanceGuard`] for the lifetime of the app and spawns
/// the GPUI task forwarding incoming second-instance handoffs to `on_handoff`.
#[cfg(any(unix, windows))]
pub fn listen_for_second_instances(
    primary: Primary,
    cx: &mut App,
    on_handoff: impl Fn(&Handoff, &mut App) + 'static,
) {
    let (primary, rx) = single_instance::listen(primary);
    cx.set_global(InstanceGuard::new(primary));
    cx.spawn(async move |cx| {
        while let Ok(handoff) = rx.recv().await {
            cx.update(|cx| on_handoff(&handoff, cx));
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;
    use wings_ui::ThemeMode;

    #[test]
    fn resolve_startup_accent_loads_only_without_state_preset() {
        assert_eq!(
            resolve_startup_accent(None, || Some(PortalAccent::Cyan)),
            PortalAccent::Cyan
        );
        assert_eq!(
            resolve_startup_accent(None, || None),
            PortalAccent::default()
        );
        assert_eq!(
            resolve_startup_accent(Some("shell-idle-dark-1440"), || {
                panic!("state preset must skip persisted portal accent load")
            }),
            PortalAccent::default()
        );
    }

    #[gpui::test]
    fn register_globals_starts_isolated_with_zero_webviews(cx: &mut gpui::TestAppContext) {
        crate::install_test_guards();
        let options = RuntimeOptions {
            theme_mode: ThemeMode::Light,
            skin: "noir".to_owned(),
            ..RuntimeOptions::default()
        };
        cx.update(|cx| {
            register_globals(cx, options, None);
            assert!(cx.has_global::<SoundsGlobal>());
            assert!(cx.has_global::<KeepAwakeGlobal>());
            assert!(cx.has_global::<WebViewHostGlobal>());
            assert!(cx.has_global::<WingsAppGlobals>());
            assert!(!cx.has_global::<RuntimeGlobal>());
            assert!(!cx.has_global::<ProtocolClientGlobal>());
            assert_eq!(webview_count(cx), 0);
            assert_eq!(Theme::current(cx).mode, ThemeMode::Light);
            assert_eq!(Theme::current(cx).accent, PortalAccent::default());
            assert_eq!(Theme::current(cx).skin(), wings_ui::ThemeSkin::Noir);
            assert!(cx.global::<WingsAppGlobals>().isolated);
        });
    }

    #[gpui::test]
    fn register_globals_wires_runtime_and_shuts_down(cx: &mut gpui::TestAppContext) {
        crate::install_test_guards();
        let handle = RuntimeHandle::start();
        cx.update(|cx| {
            register_globals(cx, RuntimeOptions::default(), Some(handle));
            assert!(cx.has_global::<ProtocolClientGlobal>());
            assert!(cx.has_global::<RuntimeGlobal>());
            assert_eq!(webview_count(cx), 0);
            cx.update_global::<RuntimeGlobal, _>(|rt, _| {
                assert!(rt.handle().is_some());
                rt.shutdown();
                assert!(rt.handle().is_none());
            });
        });
    }

    #[gpui::test]
    fn evict_webview_host_scopes_to_owner_window_and_runs_on_quit(cx: &mut gpui::TestAppContext) {
        use wings_webview::{
            BrowserHost, RecordingWebView, SecondarySurface, WebViewConfig,
            embed::PortalEmbedServer,
        };

        crate::install_test_guards();
        cx.update(|cx| register_globals(cx, RuntimeOptions::default(), None));
        let w1 =
            cx.add_window(|_, cx| crate::bootstrap::BootstrapRoot::new(Default::default(), cx));
        let w2 =
            cx.add_window(|_, cx| crate::bootstrap::BootstrapRoot::new(Default::default(), cx));
        let mount = |owner, cx: &mut App| {
            cx.update_global::<WebViewHostGlobal, _>(|g, _| {
                let bh = BrowserHost::recording(Default::default(), Default::default(), None);
                let rec = RecordingWebView::new(&WebViewConfig::default(), bh);
                let slot = g.slot_for_window_mut(owner);
                slot.host
                    .ensure_surface_with(SecondarySurface::Settings, || Ok((Box::new(rec), None)))
                    .unwrap();
                slot.host
                    .attach_embed_server(PortalEmbedServer::new(PathBuf::new()));
                slot.meta = SecondaryHostMeta {
                    owner_window: Some(owner),
                    owner_host: None,
                    loopback: None,
                };
            });
        };
        cx.update(|cx| {
            mount(w1.window_id(), cx);
            assert!(!evict_webview_host_for_window(w2.window_id(), cx));
            assert_eq!(webview_count(cx), 1);
            assert!(evict_webview_host_for_window(w1.window_id(), cx));
            assert_eq!(webview_count(cx), 0);
            assert!(cx.global::<WebViewHostGlobal>().slot_count() == 0);

            mount(w1.window_id(), cx);
            mount(w2.window_id(), cx);
            assert_eq!(webview_count(cx), 2);
            crate::bootstrap::quit_app(cx);
            assert_eq!(webview_count(cx), 0);
            assert_eq!(cx.global::<WebViewHostGlobal>().slot_count(), 0);
            assert!(
                secondary_host_meta_for(Some(w1.window_id()), cx)
                    .owner_window
                    .is_none()
            );
        });
    }
}
