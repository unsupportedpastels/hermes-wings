//! Linux backend: `WebKitGTK` 4.1 loaded at runtime via `dlopen` behind the Phase 0 seam.
//!
//! The native host embeds an X11 child window. On a Wayland desktop the parent
//! must also use XWayland; a native Wayland surface has no X11 window ID.

mod adapter;
mod dialogs;
mod display;
mod env;
mod ffi;
mod handlers;
#[path = "inline_preview.rs"]
mod inline_preview;
mod scheme;
mod scripts;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_security;

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::ffi::{c_ulong, c_void};
use std::path::{Path, PathBuf};
use std::ptr;
use std::rc::{Rc, Weak};
use std::time::Instant;

use adapter::{
    EXTERNAL_HANDLER, HANDOFF_WORLD, NavKeyTracker, canonical_portal_origin, filter_bridge_handlers,
};
use ffi::{
    G_PRIORITY_DEFAULT_IDLE, GdkRgba, OpaquePtr, WebKitApi, drop_box, guarded,
    new_gobject_with_objects, to_cstring,
};
use scripts::EvalDone;

pub use dialogs::run_save_panel;
pub use display::prefer_xwayland;
pub(crate) use display::unavailable_message;
pub use env::{backend_available, webkit_present};
pub use ffi::{Error, probe_library};

use crate::backend::{BrowserHost, WebViewBackend, host_load_url};
use crate::events::{BrowserEvent, LoadRefused, NavState, WebViewConfig, WebViewInitOptions};
use crate::guards::guard_real_web_view;
use crate::policy::{self, FileGate, FilePin};

const MAX_ITER_PER_TICK: usize = 64;

struct DeferredFileLoad {
    path: PathBuf,
    read_access: PathBuf,
    suffix: String,
    generation: u64,
}

struct Shared {
    pub(in crate::linux) api: &'static WebKitApi,
    pub(in crate::linux) host: BrowserHost,
    pub(in crate::linux) alive: Cell<bool>,
    pub(in crate::linux) host_destroyed: Cell<bool>,
    pub(in crate::linux) webview_destroyed: Cell<bool>,
    pub(in crate::linux) webview: Cell<OpaquePtr>,
    pub(in crate::linux) x11: RefCell<Option<env::X11Host>>,
    pub(in crate::linux) gate: RefCell<FileGate>,
    pub(in crate::linux) nav: RefCell<NavState>,
    pub(in crate::linux) host_nav: RefCell<policy::HostNavTracker>,
    pub(in crate::linux) host_generation: Cell<u64>,
    pub(in crate::linux) nav_keys: RefCell<NavKeyTracker>,
    pub(in crate::linux) bridge_handlers: Vec<String>,
    pub(in crate::linux) bridge_token: String,
    pub(in crate::linux) is_portal: bool,
    pub(in crate::linux) allow_local_file_scheme: bool,
    pub(in crate::linux) is_inline_preview: bool,
    pub(in crate::linux) portal_origin: RefCell<Option<String>>,
    bounds: Cell<Option<(i32, i32, i32, i32)>>,
    visible: Cell<bool>,
    background: Cell<Option<(u8, u8, u8, u8)>>,
    deferred_file: RefCell<Option<DeferredFileLoad>>,
    pub(in crate::linux) deferred_idle_id: Cell<Option<u32>>,
    pub(in crate::linux) pending_downloads: RefCell<VecDeque<dialogs::PendingDownload>>,
    pub(in crate::linux) download_idle_id: Cell<Option<u32>>,
    pub(in crate::linux) download_dialog_open: Cell<bool>,
    pub(in crate::linux) cancelled_downloads: RefCell<Vec<usize>>,
    pub(in crate::linux) downloads: RefCell<Vec<(usize, PathBuf)>>,
    pub(in crate::linux) signals: RefCell<Vec<(OpaquePtr, c_ulong)>>,
}

impl Shared {
    pub(in crate::linux) fn live_webview(&self) -> OpaquePtr {
        if self.alive.get() && !self.host_destroyed.get() && !self.webview_destroyed.get() {
            self.webview.get()
        } else {
            ptr::null_mut()
        }
    }

    pub(in crate::linux) fn bump_host_generation(&self) {
        self.host_generation
            .set(self.host_generation.get().wrapping_add(1));
    }

    pub(in crate::linux) fn current_nav_key(&self) -> usize {
        self.nav_keys.borrow_mut().current()
    }

    pub(in crate::linux) fn emit(&self, event: BrowserEvent) {
        let on_event = &self.host.on_event;
        guarded((), || on_event(&event));
    }

    pub(in crate::linux) fn open_external(&self, url: &str) {
        let open = &self.host.open_external;
        guarded((), || open(url));
    }

    pub(in crate::linux) fn refresh_nav(&self, webview: OpaquePtr) {
        if !self.alive.get() {
            return;
        }
        // SAFETY: `webview` is null or live on the GTK main thread while `alive` is true.
        let next = unsafe { handlers::read_nav_state(self, webview) };
        let changed = {
            let mut nav = self.nav.borrow_mut();
            let changed = *nav != next;
            *nav = next;
            changed
        };
        if changed {
            self.emit(BrowserEvent::NavStateChanged);
        }
    }

    pub(in crate::linux) fn cancel_deferred_file_load(&self) {
        *self.deferred_file.borrow_mut() = None;
        if let Some(id) = self.deferred_idle_id.take() {
            // SAFETY: `id` is an active GLib idle source owned by `self` and not yet fired.
            let _ = unsafe { (self.api.g_source_remove)(id) };
        }
    }

    pub(in crate::linux) fn schedule_deferred_file_load(
        self: &Rc<Self>,
        path: PathBuf,
        read_access: PathBuf,
        suffix: String,
    ) {
        if !self.alive.get() {
            return;
        }
        self.cancel_deferred_file_load();
        self.bump_host_generation();
        *self.deferred_file.borrow_mut() = Some(DeferredFileLoad {
            path,
            read_access,
            suffix,
            generation: self.host_generation.get(),
        });
        let weak_ptr = Box::into_raw(Box::new(Rc::downgrade(self))).cast::<c_void>();
        // SAFETY: `run_deferred_file_load` returns `0` (`G_SOURCE_REMOVE`) and GLib calls `drop_box`.
        let id = unsafe {
            (self.api.g_idle_add_full)(
                G_PRIORITY_DEFAULT_IDLE,
                handlers::run_deferred_file_load,
                weak_ptr,
                Some(drop_box::<Weak<Self>>),
            )
        };
        if id != 0 {
            self.deferred_idle_id.set(Some(id));
        } else {
            drop_box::<Weak<Self>>(weak_ptr);
        }
    }

    pub(in crate::linux) fn run_deferred_file_load(&self) {
        if !self.alive.get() {
            return;
        }
        let Some(job) = self.deferred_file.borrow_mut().take() else {
            return;
        };
        let allowed = policy::can_run_deferred_file_load(
            &self.host_nav.borrow(),
            job.generation,
            self.host_generation.get(),
            &self.gate.borrow(),
            &job.path,
            &job.read_access,
            &self.host.file_scope,
        );
        if allowed {
            *self.portal_origin.borrow_mut() = None;
            let _ = self.load_preview_now(&job.path, &job.suffix);
        }
    }

    fn load_preview_now(&self, path: &Path, suffix: &str) -> Result<(), LoadRefused> {
        let webview = self.live_webview();
        if webview.is_null() {
            return Err(LoadRefused::FileNotAllowed);
        }
        let file = url::Url::from_file_path(path).map_err(|()| LoadRefused::FileNotAllowed)?;
        let pin = policy::file_pin_for(file.as_str(), &self.host.file_scope)
            .ok_or(LoadRefused::FileNotAllowed)?;
        let base_url = self
            .gate
            .borrow_mut()
            .preview_url_with(path, &pin, suffix)
            .ok_or(LoadRefused::FileNotAllowed)?;
        let cap_url = self
            .host_nav
            .borrow_mut()
            .begin_host_load_with_cap(&base_url, Instant::now());
        let Ok(c_url) = to_cstring(&cap_url) else {
            self.host_nav.borrow_mut().clear_host_nav_state();
            return Err(LoadRefused::FileNotAllowed);
        };
        // SAFETY: `webview` is live on the GTK main thread and `c_url` is NUL-terminated.
        unsafe { (self.api.webkit_web_view_load_uri)(webview, c_url.as_ptr()) };
        Ok(())
    }

    fn apply_geometry_and_visibility(&self) {
        if self.live_webview().is_null() {
            return;
        }
        let x11_ref = self.x11.borrow();
        let Some(x11) = x11_ref.as_ref() else {
            return;
        };
        if let Some((x, y, w, h)) = self.bounds.get() {
            x11.apply_bounds(self.api, x, y, w, h);
        }
        let show = self.visible.get() && self.bounds.get().is_some();
        x11.apply_visible(self.api, show);
    }
}

/// Linux `WebKitGTK` 4.1 implementation of [`WebViewBackend`].
pub struct LinuxWebView {
    shared: Rc<Shared>,
    partition: String,
    ucm: OpaquePtr,
    context: OpaquePtr,
    data_manager: OpaquePtr,
    cancellable: OpaquePtr,
    registered_external: bool,
    registered_bridge: Vec<String>,
}

impl LinuxWebView {
    /// Creates a `WebKitGTK` 4.1 webview embedded in `window`'s X11 handle.
    ///
    /// Returns [`Error::Unavailable`] without panicking when `WebKitGTK` 4.1, its
    /// companion libraries/symbols, or an X11/XWayland display are missing.
    pub fn with_options(
        config: &WebViewConfig,
        options: &WebViewInitOptions,
        host: BrowserHost,
        window: &gpui::Window,
    ) -> Result<Self, Error> {
        guard_real_web_view("LinuxWebView::new");
        let api = ffi::load_api()?;
        let parent_xid = env::parent_xid_from_window(window)?;
        env::init_gtk_x11(api)?;

        let partition = options.resolve_partition(config);
        let is_portal = partition == crate::bridge::PORTAL_PARTITION;
        let allow_local_file_scheme = options.allow_local_file_scheme && !options.ephemeral;
        let is_inline_preview = options.is_inline_preview();
        let bridge_handlers = filter_bridge_handlers(&options.bridge_handlers);

        // SAFETY: GTK is initialized on the main thread; caller takes ownership of returned refs.
        let (data_manager, context) = unsafe {
            if options.ephemeral {
                inline_preview::create_ephemeral_web_context(api)
            } else {
                env::create_web_context(api, &partition)
            }
        }?;
        let unref_opt = |obj: OpaquePtr| {
            if !obj.is_null() {
                // SAFETY: Releases an owned `GObject` reference on construction failure.
                unsafe { (api.g_object_unref)(obj) };
            }
        };

        // SAFETY: Creates caller-owned `WebKitUserContentManager`, `WebKitSettings`, and `GCancellable`.
        let (ucm, settings, cancellable) = unsafe {
            (
                (api.webkit_user_content_manager_new)(),
                (api.webkit_settings_new)(),
                (api.g_cancellable_new)(),
            )
        };
        if ucm.is_null() || settings.is_null() || cancellable.is_null() {
            unref_opt(cancellable);
            unref_opt(settings);
            unref_opt(ucm);
            unref_opt(context);
            unref_opt(data_manager);
            return Err(Error::InitFailed(
                "failed to allocate WebKitGTK core objects".to_owned(),
            ));
        }

        // SAFETY: `settings` is live; constructs a floating `WebKitWebView` with explicit properties.
        let webview = unsafe {
            env::apply_settings(api, settings, policy::INSPECTABLE_BY_DEFAULT);
            let ty = (api.webkit_web_view_get_type)();
            new_gobject_with_objects(
                api,
                ty,
                &[
                    (c"web-context", context),
                    (c"user-content-manager", ucm),
                    (c"settings", settings),
                ],
            )
        };
        unref_opt(settings);
        if webview.is_null() {
            unref_opt(cancellable);
            unref_opt(ucm);
            unref_opt(context);
            unref_opt(data_manager);
            return Err(Error::InitFailed(
                "failed to construct WebKitWebView".to_owned(),
            ));
        }

        // SAFETY: Sink `webview`'s floating ref into a caller-owned strong ref so neither an init
        // failure nor external destruction of `parent_xid` can leak or prematurely free it.
        unsafe { (api.g_object_ref_sink)(webview) };

        // SAFETY: Transfers our strong ref on `webview` into `X11Host` on `Ok`; on `Err`, we still
        // hold the sole unparented strong ref and destroy + unref it below.
        let x11 = match unsafe { env::X11Host::create(api, parent_xid, webview) } {
            Ok(host_win) => host_win,
            Err(err) => {
                // SAFETY: `webview` was sunk above and not adopted; dispose and drop our ref.
                unsafe {
                    (api.gtk_widget_destroy)(webview);
                    (api.g_object_unref)(webview);
                }
                unref_opt(cancellable);
                unref_opt(ucm);
                unref_opt(context);
                unref_opt(data_manager);
                return Err(err);
            }
        };
        let host_window = x11.host_window();

        let shared = Rc::new(Shared {
            api,
            host,
            alive: Cell::new(true),
            host_destroyed: Cell::new(false),
            webview_destroyed: Cell::new(false),
            webview: Cell::new(webview),
            x11: RefCell::new(Some(x11)),
            gate: RefCell::new(FileGate::default()),
            nav: RefCell::new(NavState::default()),
            host_nav: RefCell::new(policy::HostNavTracker::default()),
            host_generation: Cell::new(0),
            nav_keys: RefCell::new(NavKeyTracker::default()),
            bridge_handlers: bridge_handlers.clone(),
            bridge_token: policy::mint_capability_token(),
            is_portal,
            allow_local_file_scheme,
            is_inline_preview,
            portal_origin: RefCell::new(None),
            bounds: Cell::new(None),
            visible: Cell::new(false),
            background: Cell::new(None),
            deferred_file: RefCell::new(None),
            deferred_idle_id: Cell::new(None),
            pending_downloads: RefCell::new(VecDeque::new()),
            download_idle_id: Cell::new(None),
            download_dialog_open: Cell::new(false),
            cancelled_downloads: RefCell::new(Vec::new()),
            downloads: RefCell::new(Vec::new()),
            signals: RefCell::new(Vec::new()),
        });

        // SAFETY: All `GObject`s are live on the GTK main thread; signals are connected before
        // registering script message handlers per `WebKitGTK` 4.1 requirements.
        let registered = unsafe {
            if allow_local_file_scheme {
                scheme::register_preview_scheme(api, context, Rc::downgrade(&shared));
            }
            let ext_ok =
                handlers::attach_core_handlers(&shared, host_window, webview, ucm, context);
            scripts::install_scripts_and_handlers(
                api,
                ucm,
                &shared,
                ext_ok,
                &bridge_handlers,
                &options.user_scripts,
            )
        };

        // GPUI doesn't run GTK's main loop. Waiting for layout changes to pump
        // GLib leaves an untouched page blank and stalls bridge replies.
        let weak = Rc::downgrade(&shared);
        window.on_next_frame(move |_, cx| {
            cx.spawn(async move |cx| {
                while let Some(shared) = weak.upgrade().filter(|s| s.alive.get()) {
                    drain_glib_events(shared.api);
                    let delay = if shared.visible.get() { 16 } else { 250 };
                    drop(shared);
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(delay))
                        .await;
                }
            })
            .detach();
        });
        Ok(Self {
            shared,
            partition,
            ucm,
            context,
            data_manager,
            cancellable,
            registered_external: registered.external,
            registered_bridge: registered.bridge,
        })
    }
}

fn drain_glib_events(api: &WebKitApi) {
    for _ in 0..MAX_ITER_PER_TICK {
        // SAFETY: Non-blocking iteration (`may_block = 0`) of the default GLib `GMainContext`.
        if unsafe { (api.g_main_context_iteration)(ptr::null_mut(), 0) } == 0 {
            break;
        }
    }
}

impl Drop for LinuxWebView {
    fn drop(&mut self) {
        let api = self.shared.api;
        self.shared.alive.set(false);
        self.shared.cancel_deferred_file_load();
        dialogs::cancel_pending_downloads(&self.shared);
        self.shared.cancelled_downloads.borrow_mut().clear();
        self.shared.host_nav.borrow_mut().reset();
        self.shared.nav_keys.borrow_mut().reset();
        if !self.cancellable.is_null() {
            // SAFETY: Cancels any in-flight `evaluate_javascript` calls.
            unsafe { (api.g_cancellable_cancel)(self.cancellable) };
        }
        let host_destroyed = self.shared.host_destroyed.get();
        let webview_destroyed = self.shared.webview_destroyed.get();
        let (host_win, webview_ptr) = self
            .shared
            .x11
            .borrow()
            .as_ref()
            .map_or((ptr::null_mut(), ptr::null_mut()), |x| {
                (x.host_window(), x.webview())
            });
        let signals: Vec<_> = self.shared.signals.borrow_mut().drain(..).collect();
        for (instance, id) in signals.into_iter().rev() {
            if (host_destroyed && instance == host_win)
                || (webview_destroyed && instance == webview_ptr)
            {
                continue;
            }
            // SAFETY: Every `instance` still has a strong ref owned by `self` or `X11Host` (even
            // if externally disposed); check `g_signal_handler_is_connected` before disconnecting.
            unsafe {
                if (api.g_signal_handler_is_connected)(instance, id) != 0 {
                    (api.g_signal_handler_disconnect)(instance, id);
                }
            }
        }
        if !self.ucm.is_null() {
            if self.registered_external
                && let (Ok(ext_c), Ok(world_c)) =
                    (to_cstring(EXTERNAL_HANDLER), to_cstring(HANDOFF_WORLD))
            {
                // SAFETY: `self.ucm` is still live prior to unref below.
                unsafe {
                    (api.webkit_user_content_manager_unregister_script_message_handler_in_world)(
                        self.ucm,
                        ext_c.as_ptr(),
                        world_c.as_ptr(),
                    );
                }
            }
            for handler in &self.registered_bridge {
                if let Ok(name_c) = to_cstring(handler) {
                    // SAFETY: `self.ucm` is still live prior to unref below.
                    unsafe {
                        (api.webkit_user_content_manager_unregister_script_message_handler)(
                            self.ucm,
                            name_c.as_ptr(),
                        );
                    }
                }
            }
        }
        self.shared.webview.set(ptr::null_mut());
        if let Some(x11) = self.shared.x11.borrow_mut().take() {
            x11.destroy(api, !host_destroyed);
        }
        // SAFETY: All owned `GObject` refs are released once after widget destruction.
        // Do not run `g_main_context_iteration` inside `Drop` to avoid re-entrant callbacks
        // firing while the caller holds borrows.
        unsafe {
            for obj in [self.ucm, self.context, self.data_manager, self.cancellable] {
                if !obj.is_null() {
                    (api.g_object_unref)(obj);
                }
            }
        }
    }
}

impl WebViewBackend for LinuxWebView {
    fn load_url(&mut self, url: &str) -> Result<(), LoadRefused> {
        let url = host_load_url(url)?;
        if self.shared.is_inline_preview && !crate::events::is_inline_preview_blank_url(&url) {
            return Err(LoadRefused::UnsupportedScheme);
        }
        let next_origin = if self.shared.is_portal && url != "about:blank" {
            Some(canonical_portal_origin(&url).ok_or(LoadRefused::UnsupportedScheme)?)
        } else {
            None
        };
        let c_url = to_cstring(&url).map_err(|()| LoadRefused::UnsupportedScheme)?;
        self.shared.cancel_deferred_file_load();
        *self.shared.portal_origin.borrow_mut() = next_origin;
        self.shared.bump_host_generation();
        self.shared.host_nav.borrow_mut().begin_non_local_load();
        let webview = self.shared.live_webview();
        if !webview.is_null() {
            // SAFETY: `webview` is live on the GTK main thread and `c_url` is NUL-terminated.
            unsafe { (self.shared.api.webkit_web_view_load_uri)(webview, c_url.as_ptr()) };
        }
        Ok(())
    }

    fn load_file(&mut self, path_or_url: &str) -> Result<(), LoadRefused> {
        if !self.shared.allow_local_file_scheme {
            return Err(LoadRefused::FileNotAllowed);
        }
        let real = policy::real_local_path(path_or_url, &self.shared.host.file_scope)
            .ok_or(LoadRefused::FileNotAllowed)?;
        let file = url::Url::from_file_path(&real).map_err(|()| LoadRefused::FileNotAllowed)?;
        let _ = policy::file_pin_for(file.as_str(), &self.shared.host.file_scope)
            .ok_or(LoadRefused::FileNotAllowed)?;
        self.shared.cancel_deferred_file_load();
        *self.shared.portal_origin.borrow_mut() = None;
        self.shared.bump_host_generation();
        self.shared.load_preview_now(&real, "")
    }

    fn load_html(&mut self, html: &str) {
        self.shared.cancel_deferred_file_load();
        *self.shared.portal_origin.borrow_mut() = None;
        self.shared.bump_host_generation();
        self.shared.host_nav.borrow_mut().begin_non_local_load();
        let webview = self.shared.live_webview();
        if !webview.is_null()
            && let Ok(c_html) = to_cstring(html)
        {
            // SAFETY: `webview` is live; null `base_uri` grants no site origin.
            unsafe {
                (self.shared.api.webkit_web_view_load_html)(webview, c_html.as_ptr(), ptr::null());
            }
        }
    }

    fn set_inspectable(&mut self, on: bool) {
        let webview = self.shared.live_webview();
        if webview.is_null() {
            return;
        }
        // SAFETY: `webview` is live; `webkit_web_view_get_settings` returns a borrowed pointer.
        let settings = unsafe { (self.shared.api.webkit_web_view_get_settings)(webview) };
        if !settings.is_null() {
            // SAFETY: `settings` is live on the GTK main thread.
            unsafe {
                (self.shared.api.webkit_settings_set_enable_developer_extras)(
                    settings,
                    i32::from(on),
                );
            }
        }
    }

    fn go_back(&mut self) {
        self.shared.cancel_deferred_file_load();
        self.shared.bump_host_generation();
        self.shared.host_nav.borrow_mut().clear_host_nav_state();
        let webview = self.shared.live_webview();
        if !webview.is_null() {
            // SAFETY: `webview` is live on the GTK main thread.
            unsafe { (self.shared.api.webkit_web_view_go_back)(webview) };
        }
    }

    fn go_forward(&mut self) {
        self.shared.cancel_deferred_file_load();
        self.shared.bump_host_generation();
        self.shared.host_nav.borrow_mut().clear_host_nav_state();
        let webview = self.shared.live_webview();
        if !webview.is_null() {
            // SAFETY: `webview` is live on the GTK main thread.
            unsafe { (self.shared.api.webkit_web_view_go_forward)(webview) };
        }
    }

    fn reload(&mut self) {
        self.shared.cancel_deferred_file_load();
        self.shared.bump_host_generation();
        self.shared.host_nav.borrow_mut().clear_host_nav_state();
        let webview = self.shared.live_webview();
        if !webview.is_null() {
            // SAFETY: `webview` is live on the GTK main thread.
            unsafe { (self.shared.api.webkit_web_view_reload)(webview) };
        }
    }

    fn stop(&mut self) {
        self.shared.cancel_deferred_file_load();
        self.shared.bump_host_generation();
        self.shared.host_nav.borrow_mut().clear_host_nav_state();
        let webview = self.shared.live_webview();
        if !webview.is_null() {
            // SAFETY: `webview` is live on the GTK main thread.
            unsafe { (self.shared.api.webkit_web_view_stop_loading)(webview) };
        }
    }

    fn nav_state(&self) -> NavState {
        self.shared.nav.borrow().clone()
    }

    fn file_pin(&self) -> Option<FilePin> {
        self.shared.gate.borrow().pin().cloned()
    }

    fn partition(&self) -> String {
        self.partition.clone()
    }

    fn edit_command(&mut self, command: crate::EditCommand) -> Result<(), String> {
        let webview = self.shared.live_webview();
        if webview.is_null() {
            return Err("webview closed".into());
        }
        let name = std::ffi::CString::new(command.webkit_name()).map_err(|e| e.to_string())?;
        // SAFETY: `webview` is live on the GTK main thread and `name` is NUL-terminated for the call.
        unsafe {
            (self.shared.api.webkit_web_view_execute_editing_command)(webview, name.as_ptr());
        }
        Ok(())
    }

    fn evaluate_script(&mut self, script: &str, done: EvalDone) {
        scripts::evaluate_javascript(&self.shared, self.cancellable, script, done);
    }

    fn sync_bounds(&mut self, bounds: Option<gpui::Bounds<gpui::Pixels>>, scale: f32) {
        let rect = bounds.and_then(|b| {
            env::physical_rect_for(
                f32::from(b.origin.x),
                f32::from(b.origin.y),
                f32::from(b.size.width),
                f32::from(b.size.height),
                scale,
            )
        });
        if self.shared.bounds.replace(rect) != rect {
            self.shared.apply_geometry_and_visibility();
        }
    }

    fn set_visible(&mut self, visible: bool) {
        if self.shared.visible.replace(visible) != visible {
            self.shared.apply_geometry_and_visibility();
        }
    }

    fn set_background_rgba(&mut self, r: u8, g: u8, b: u8, a: u8) {
        let next = Some((r, g, b, a));
        if self.shared.background.replace(next) == next {
            return;
        }
        let webview = self.shared.live_webview();
        if !webview.is_null() {
            let rgba = GdkRgba::from_rgba(r, g, b, a);
            // SAFETY: `webview` is live and `rgba` stays valid across the synchronous call.
            unsafe { (self.shared.api.webkit_web_view_set_background_color)(webview, &rgba) };
        }
    }

    fn pump_events(&mut self) {
        drain_glib_events(self.shared.api);
    }
}

#[cfg(test)]
pub(crate) fn test_validate_inline_bridge_message(
    handler: &str,
    payload: &str,
    current_uri: &str,
    committed_uri: &str,
    is_portal: bool,
    handlers: &[String],
) -> Option<String> {
    adapter::validate_bridge_message(&adapter::BridgeMessageInput {
        handler,
        payload,
        current_uri,
        committed_uri,
        is_portal,
        portal_origin: None,
        bridge_handlers: handlers,
    })
}

#[cfg(test)]
pub(crate) fn test_inline_preview_nav_allowed(url: &str, frame_name: Option<&str>) -> bool {
    matches!(
        adapter::enforce_inline_preview_outcome(
            adapter::NavActionOutcome::Allow {
                bump_generation: false,
            },
            url,
            frame_name,
            false,
        ),
        adapter::NavActionOutcome::Allow { .. }
    )
}
