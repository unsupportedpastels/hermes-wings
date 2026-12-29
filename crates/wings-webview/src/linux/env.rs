//! Display availability, GTK/X11 initialization, child-window embedding, and partition paths.

use std::ffi::{OsStr, OsString, c_int, c_uint, c_ulong};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::ptr;
use std::sync::OnceLock;

use raw_window_handle::{HasWindowHandle, RawWindowHandle};

use super::ffi::{
    Error, GTK_WINDOW_TOPLEVEL, OpaquePtr, WebKitApi, load_api, new_gobject_with_strings,
    path_to_cstring,
};
use crate::policy;

/// Checks whether X11 embedding is eligible given `DISPLAY` and `WAYLAND_DISPLAY`.
///
/// Phase 2A embeds `WebKitGTK` inside an X11/XWayland child window and therefore
/// requires a non-empty `DISPLAY` with no active `WAYLAND_DISPLAY`.
pub(super) fn display_available_with(
    display: Option<&OsStr>,
    wayland_display: Option<&OsStr>,
) -> bool {
    let has_x11 = display.is_some_and(|v| !v.is_empty());
    let has_wayland = wayland_display.is_some_and(|v| !v.is_empty());
    has_x11 && !has_wayland
}

/// Returns `true` when `WebKitGTK` 4.1 and its companion libraries resolve via `dlopen`.
/// Never calls `gtk_init` or connects to a display server.
pub fn webkit_present() -> bool {
    load_api().is_ok()
}

/// Returns `true` when `WebKitGTK` 4.1 resolves and the X11/XWayland display is active.
pub fn backend_available() -> bool {
    display_available_with(
        std::env::var_os("DISPLAY").as_deref(),
        std::env::var_os("WAYLAND_DISPLAY").as_deref(),
    ) && webkit_present_or_warn()
}

fn webkit_present_or_warn() -> bool {
    if let Err(err) = load_api() {
        static WARN: std::sync::Once = std::sync::Once::new();
        WARN.call_once(|| {
            eprintln!(
                "Install WebKitGTK 4.1 (libwebkit2gtk-4.1.so.0) to open embedded pages: {err}"
            );
        });
        return false;
    }
    true
}

/// Produces a deterministic, filesystem-safe directory name for `partition`.
pub(super) fn sanitize_partition_dir(partition: &str) -> String {
    let prefix: String = partition
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .take(32)
        .collect::<String>()
        .trim_matches('-')
        .to_owned();
    let id = policy::data_store_identifier(partition).to_ascii_lowercase();
    if prefix.is_empty() {
        format!("p-{id}")
    } else {
        format!("{prefix}-{id}")
    }
}

fn valid_abs_dir(raw: Option<&OsStr>) -> Option<PathBuf> {
    let raw = raw.filter(|v| !v.is_empty())?;
    let path = PathBuf::from(raw);
    if !path.is_absolute() || path.components().any(|c| matches!(c, Component::ParentDir)) {
        return None;
    }
    Some(path)
}

/// Computes `(data_dir, cache_dir)` for `partition` from XDG / `HOME` bases.
/// Returns `None` when no valid absolute XDG or `HOME` directory is configured
/// (never falls back to a shared world-writable `/tmp` path).
pub(super) fn partition_dirs_with(
    partition: &str,
    get_var: impl Fn(&str) -> Option<OsString>,
) -> Option<(PathBuf, PathBuf)> {
    let home = valid_abs_dir(get_var("HOME").as_deref());
    let data_base = valid_abs_dir(get_var("XDG_DATA_HOME").as_deref())
        .or_else(|| home.as_ref().map(|h| h.join(".local").join("share")))?;
    let cache_base = valid_abs_dir(get_var("XDG_CACHE_HOME").as_deref())
        .or_else(|| home.as_ref().map(|h| h.join(".cache")))?;
    let slug = sanitize_partition_dir(partition);
    Some((
        data_base.join("hermes-wings").join("webkit").join(&slug),
        cache_base.join("hermes-wings").join("webkit").join(slug),
    ))
}

/// Resolves `(data_dir, cache_dir)` for `partition` from the current process environment.
pub(super) fn resolve_partition_dirs(partition: &str) -> Result<(PathBuf, PathBuf), Error> {
    partition_dirs_with(partition, |k| std::env::var_os(k)).ok_or_else(|| {
        Error::InitFailed(
            "cannot resolve isolated WebKit partition directories: set XDG_DATA_HOME/XDG_CACHE_HOME or HOME"
                .to_owned(),
        )
    })
}

/// Creates a partition directory (rejecting symlinks at the leaf) with mode `0o700`.
pub(super) fn create_private_dir(path: &Path) -> Result<(), Error> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    builder.mode(0o700);
    builder.create(path).map_err(|err| {
        Error::InitFailed(format!(
            "failed to create WebKit partition directory {}: {err}",
            path.display()
        ))
    })?;
    let meta = std::fs::symlink_metadata(path).map_err(|err| {
        Error::InitFailed(format!(
            "failed to inspect WebKit partition directory {}: {err}",
            path.display()
        ))
    })?;
    if !meta.file_type().is_dir() {
        return Err(Error::InitFailed(format!(
            "WebKit partition path is not a directory: {}",
            path.display()
        )));
    }
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).map_err(|err| {
        Error::InitFailed(format!(
            "failed to restrict WebKit partition directory {}: {err}",
            path.display()
        ))
    })
}

/// Parses an environment boolean flag, treating empty/whitespace/`0`/`false`/`no`/`off` as `false`.
pub(super) fn env_flag_enabled(val: Option<&OsStr>) -> bool {
    let Some(raw) = val else {
        return false;
    };
    let s = raw.to_string_lossy();
    let trimmed = s.trim();
    !trimmed.is_empty()
        && !trimmed.eq_ignore_ascii_case("0")
        && !trimmed.eq_ignore_ascii_case("false")
        && !trimmed.eq_ignore_ascii_case("no")
        && !trimmed.eq_ignore_ascii_case("off")
}

/// Converts logical GPUI bounds and `scale` into physical `(x, y, width, height)` pixels.
/// Uses endpoint rounding so adjacent panes avoid 1 px drift at fractional DPI scales.
/// Returns `None` for non-finite or non-positive sizes or scales.
pub(super) fn physical_rect_for(
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    scale: f32,
) -> Option<(i32, i32, i32, i32)> {
    if ![x, y, w, h, scale].into_iter().all(f32::is_finite) || scale <= 0.0 || w <= 0.0 || h <= 0.0
    {
        return None;
    }
    let scale = f64::from(scale);
    let left = (f64::from(x) * scale).round();
    let top = (f64::from(y) * scale).round();
    let right = ((f64::from(x) + f64::from(w)) * scale).round();
    let bottom = ((f64::from(y) + f64::from(h)) * scale).round();
    let clamp = |v: f64| v.clamp(f64::from(i32::MIN / 2), f64::from(i32::MAX / 2)) as i32;
    let (lx, ty, rx, by) = (clamp(left), clamp(top), clamp(right), clamp(bottom));
    let width = rx.saturating_sub(lx).max(1);
    let height = by.saturating_sub(ty).max(1);
    Some((lx, ty, width, height))
}

/// Extracts the parent X11 window ID from `window`, returning [`Error::Unavailable`]
/// on Wayland or headless windows.
pub(super) fn parent_xid_from_window(window: &gpui::Window) -> Result<c_ulong, Error> {
    let handle = HasWindowHandle::window_handle(window)
        .map_err(|err| Error::Unavailable(format!("window handle unavailable: {err}")))?;
    match handle.as_raw() {
        RawWindowHandle::Xcb(h) => Ok(c_ulong::from(h.window.get())),
        RawWindowHandle::Xlib(h) if h.window != 0 => Ok(h.window as c_ulong),
        RawWindowHandle::Wayland(_) => Err(Error::Unavailable(
            "Embedded Linux webview requires X11/XWayland; unset WAYLAND_DISPLAY when DISPLAY is available.".to_owned(),
        )),
        _ => Err(Error::Unavailable(
            "expected X11 window handle for Linux WebKitGTK".to_owned(),
        )),
    }
}

/// Initializes GTK 3 once on the X11 backend when `DISPLAY` is available and `WAYLAND_DISPLAY` is unset.
pub(super) fn init_gtk_x11(api: &'static WebKitApi) -> Result<(), Error> {
    let display = std::env::var_os("DISPLAY");
    let wayland = std::env::var_os("WAYLAND_DISPLAY");
    if !display_available_with(display.as_deref(), wayland.as_deref()) {
        let msg = if wayland.is_some_and(|v| !v.is_empty()) {
            "Embedded Linux webview requires X11/XWayland; unset WAYLAND_DISPLAY when DISPLAY is available."
        } else {
            "DISPLAY is not set"
        };
        return Err(Error::Unavailable(msg.to_owned()));
    }
    static GTK_INIT: OnceLock<Result<(), Error>> = OnceLock::new();
    match GTK_INIT.get_or_init(|| {
        check_sandbox()?;
        // SAFETY: Called once on the UI thread before `gtk_init_check` with a static C string.
        unsafe { (api.gdk_set_allowed_backends)(c"x11".as_ptr()) };
        // SAFETY: Passing null `argc`/`argv` runs `gtk_init_check` without consuming CLI flags.
        if unsafe { (api.gtk_init_check)(ptr::null_mut(), ptr::null_mut()) } == 0 {
            return Err(Error::Unavailable(
                "gtk_init_check failed for X11 backend".to_owned(),
            ));
        }
        // SAFETY: `gtk_init_check` succeeded; verify the default display is X11.
        let gdk_dpy = unsafe { (api.gdk_display_get_default)() };
        if gdk_dpy.is_null() {
            return Err(Error::Unavailable(
                "gdk_display_get_default returned null".to_owned(),
            ));
        }
        // SAFETY: Both `gdk_dpy` and `gdk_x11_display_get_type()` are valid after GTK init.
        let is_x11 = unsafe {
            let x11_ty = (api.gdk_x11_display_get_type)();
            (api.g_type_check_instance_is_a)(gdk_dpy, x11_ty) != 0
        };
        if !is_x11 {
            return Err(Error::Unavailable(
                "GTK default display is not X11".to_owned(),
            ));
        }
        Ok(())
    }) {
        Ok(()) => Ok(()),
        Err(err) => Err(err.clone()),
    }
}

// WebKit aborts the entire process if bubblewrap cannot start its D-Bus
// proxy. Check before constructing a view, never by disabling the sandbox.
fn check_sandbox() -> Result<(), Error> {
    let bwrap = Path::new("/usr/bin/bwrap");
    if bwrap.exists()
        && !std::process::Command::new(bwrap)
            .args(["--ro-bind", "/", "/", "--", "/usr/bin/true"])
            .status()
            .is_ok_and(|status| status.success())
    {
        return Err(Error::Unavailable(
            "WebKitGTK cannot start its sandbox. Check bubblewrap and user namespace permissions."
                .to_owned(),
        ));
    }
    Ok(())
}

/// Low-level GTK/GDK/X11 operations backing [`X11Host`], injectable for headless unit tests.
pub(super) trait HostOps {
    fn default_display(&self) -> OpaquePtr;
    fn x_display(&self, gdk_dpy: OpaquePtr) -> OpaquePtr;
    fn trap_push(&self, gdk_dpy: OpaquePtr);
    fn trap_pop(&self, gdk_dpy: OpaquePtr) -> c_int;
    fn trap_pop_ignored(&self, gdk_dpy: OpaquePtr);
    fn new_toplevel_window(&self) -> OpaquePtr;
    fn set_decorated(&self, window: OpaquePtr, decorated: bool);
    fn set_skip_taskbar_hint(&self, window: OpaquePtr, skip: bool);
    fn set_skip_pager_hint(&self, window: OpaquePtr, skip: bool);
    fn set_default_size(&self, window: OpaquePtr, w: c_int, h: c_int);
    fn realize_widget(&self, widget: OpaquePtr);
    fn widget_window(&self, widget: OpaquePtr) -> OpaquePtr;
    fn gdk_window_xid(&self, gdk_win: OpaquePtr) -> c_ulong;
    fn reparent_window(&self, x_dpy: OpaquePtr, child: c_ulong, parent: c_ulong);
    fn container_add(&self, container: OpaquePtr, child: OpaquePtr);
    fn window_is_destroyed(&self, gdk_win: OpaquePtr) -> bool;
    fn x_move_resize(
        &self,
        x_dpy: OpaquePtr,
        xid: c_ulong,
        x: c_int,
        y: c_int,
        w: c_uint,
        h: c_uint,
    );
    fn gdk_move_resize(&self, gdk_win: OpaquePtr, x: c_int, y: c_int, w: c_int, h: c_int);
    fn window_resize(&self, window: OpaquePtr, w: c_int, h: c_int);
    fn set_size_request(&self, widget: OpaquePtr, w: c_int, h: c_int);
    fn show_all(&self, widget: OpaquePtr);
    fn hide(&self, widget: OpaquePtr);
    fn destroy_widget(&self, widget: OpaquePtr);
    fn flush(&self, x_dpy: OpaquePtr);
    fn ref_object(&self, obj: OpaquePtr);
    fn unref_object(&self, obj: OpaquePtr);
}

struct LiveHostOps<'a> {
    api: &'a WebKitApi,
}

impl HostOps for LiveHostOps<'_> {
    fn default_display(&self) -> OpaquePtr {
        // SAFETY: `init_gtk_x11` verified GTK initialized with a live default `GdkX11Display`.
        unsafe { (self.api.gdk_display_get_default)() }
    }

    fn x_display(&self, gdk_dpy: OpaquePtr) -> OpaquePtr {
        // SAFETY: `gdk_dpy` is GTK's live `GdkX11Display`.
        unsafe { (self.api.gdk_x11_display_get_xdisplay)(gdk_dpy) }
    }

    fn trap_push(&self, gdk_dpy: OpaquePtr) {
        // SAFETY: `gdk_dpy` is GTK's live `GdkX11Display`; `gdk_x11_display_error_trap_push`
        // tracks Xlib request serials per display so async `BadWindow` replies remain trapped.
        unsafe { (self.api.gdk_x11_display_error_trap_push)(gdk_dpy) };
    }

    fn trap_pop(&self, gdk_dpy: OpaquePtr) -> c_int {
        // SAFETY: Matches `gdk_x11_display_error_trap_push` on `gdk_dpy`; syncs and returns error.
        unsafe { (self.api.gdk_x11_display_error_trap_pop)(gdk_dpy) }
    }

    fn trap_pop_ignored(&self, gdk_dpy: OpaquePtr) {
        // SAFETY: Matches `gdk_x11_display_error_trap_push` on the same live `GdkX11Display`.
        unsafe { (self.api.gdk_x11_display_error_trap_pop_ignored)(gdk_dpy) };
    }

    fn new_toplevel_window(&self) -> OpaquePtr {
        // SAFETY: Creates a toplevel `GtkWindow` owned by GTK's toplevel list on the main thread.
        unsafe { (self.api.gtk_window_new)(GTK_WINDOW_TOPLEVEL) }
    }

    fn set_decorated(&self, window: OpaquePtr, decorated: bool) {
        // SAFETY: `window` is a live `GtkWindow` on the GTK main thread.
        unsafe { (self.api.gtk_window_set_decorated)(window, c_int::from(decorated)) };
    }

    fn set_skip_taskbar_hint(&self, window: OpaquePtr, skip: bool) {
        // SAFETY: `window` is a live `GtkWindow` on the GTK main thread.
        unsafe { (self.api.gtk_window_set_skip_taskbar_hint)(window, c_int::from(skip)) };
    }

    fn set_skip_pager_hint(&self, window: OpaquePtr, skip: bool) {
        // SAFETY: `window` is a live `GtkWindow` on the GTK main thread.
        unsafe { (self.api.gtk_window_set_skip_pager_hint)(window, c_int::from(skip)) };
    }

    fn set_default_size(&self, window: OpaquePtr, w: c_int, h: c_int) {
        // SAFETY: `window` is a live `GtkWindow` on the GTK main thread.
        unsafe { (self.api.gtk_window_set_default_size)(window, w, h) };
    }

    fn realize_widget(&self, widget: OpaquePtr) {
        // SAFETY: `widget` is a live, unmapped `GtkWindow` on the GTK main thread; realizing
        // allocates a real `GDK_WINDOW_TOPLEVEL` and `GdkFrameClock` without mapping it.
        unsafe { (self.api.gtk_widget_realize)(widget) };
    }

    fn widget_window(&self, widget: OpaquePtr) -> OpaquePtr {
        // SAFETY: `widget` is a live `GtkWidget`; returns a borrowed `GdkWindow*` (or null).
        unsafe { (self.api.gtk_widget_get_window)(widget) }
    }

    fn gdk_window_xid(&self, gdk_win: OpaquePtr) -> c_ulong {
        // SAFETY: `gdk_win` is a live `GdkX11Window` strong-reffed by the caller.
        unsafe { (self.api.gdk_x11_window_get_xid)(gdk_win) }
    }

    fn reparent_window(&self, x_dpy: OpaquePtr, child: c_ulong, parent: c_ulong) {
        // SAFETY: `x_dpy` is live; caller holds a `GdkErrorTrap` to catch stale `parent` errors.
        unsafe { (self.api.x_reparent_window)(x_dpy, child, parent, 0, 0) };
    }

    fn container_add(&self, container: OpaquePtr, child: OpaquePtr) {
        // SAFETY: `container` is a live `GtkWindow` and `child` is an unparented sunk `GtkWidget`.
        unsafe { (self.api.gtk_container_add)(container, child) };
    }

    fn window_is_destroyed(&self, gdk_win: OpaquePtr) -> bool {
        // SAFETY: `gdk_win` stays allocated via our strong ref until `destroy`.
        unsafe { (self.api.gdk_window_is_destroyed)(gdk_win) != 0 }
    }

    fn x_move_resize(
        &self,
        x_dpy: OpaquePtr,
        xid: c_ulong,
        x: c_int,
        y: c_int,
        w: c_uint,
        h: c_uint,
    ) {
        // SAFETY: `x_dpy` is live and caller holds a `GdkErrorTrap` on the GTK main thread.
        unsafe { (self.api.x_move_resize_window)(x_dpy, xid, x, y, w, h) };
    }

    fn gdk_move_resize(&self, gdk_win: OpaquePtr, x: c_int, y: c_int, w: c_int, h: c_int) {
        // SAFETY: `gdk_win` is strong-reffed and not destroyed on the GTK main thread.
        unsafe { (self.api.gdk_window_move_resize)(gdk_win, x, y, w, h) };
    }

    fn window_resize(&self, window: OpaquePtr, w: c_int, h: c_int) {
        // SAFETY: `window` is a strong-reffed live `GtkWindow` on the GTK main thread.
        unsafe { (self.api.gtk_window_resize)(window, w, h) };
    }

    fn set_size_request(&self, widget: OpaquePtr, w: c_int, h: c_int) {
        // SAFETY: `widget` is a strong-reffed live `GtkWidget` on the GTK main thread.
        unsafe { (self.api.gtk_widget_set_size_request)(widget, w, h) };
    }

    fn show_all(&self, widget: OpaquePtr) {
        // SAFETY: `widget` is a strong-reffed live `GtkWindow` on the GTK main thread.
        unsafe { (self.api.gtk_widget_show_all)(widget) };
    }

    fn hide(&self, widget: OpaquePtr) {
        // SAFETY: `widget` is a strong-reffed live `GtkWindow` on the GTK main thread.
        unsafe { (self.api.gtk_widget_hide)(widget) };
    }

    fn destroy_widget(&self, widget: OpaquePtr) {
        // SAFETY: `widget` is a strong-reffed live `GtkWidget` on the GTK main thread.
        unsafe { (self.api.gtk_widget_destroy)(widget) };
    }

    fn flush(&self, x_dpy: OpaquePtr) {
        // SAFETY: `x_dpy` is GTK's live X11 `Display*`.
        unsafe { (self.api.x_flush)(x_dpy) };
    }

    fn ref_object(&self, obj: OpaquePtr) {
        // SAFETY: `obj` is a live `GObject*`; adds one caller-owned strong reference.
        unsafe { (self.api.g_object_ref)(obj) };
    }

    fn unref_object(&self, obj: OpaquePtr) {
        // SAFETY: Releases one caller-owned strong reference acquired in `create` / caller.
        unsafe { (self.api.g_object_unref)(obj) };
    }
}

struct GdkErrorTrap<'a, O: HostOps> {
    ops: &'a O,
    gdk_dpy: OpaquePtr,
    popped: bool,
}

impl<'a, O: HostOps> GdkErrorTrap<'a, O> {
    fn enter(ops: &'a O, gdk_dpy: OpaquePtr) -> Self {
        ops.trap_push(gdk_dpy);
        Self {
            ops,
            gdk_dpy,
            popped: false,
        }
    }

    fn pop(mut self) -> c_int {
        self.popped = true;
        self.ops.trap_pop(self.gdk_dpy)
    }
}

impl<O: HostOps> Drop for GdkErrorTrap<'_, O> {
    fn drop(&mut self) {
        if !self.popped {
            self.ops.trap_pop_ignored(self.gdk_dpy);
        }
    }
}

/// Realized, undecorated `GtkWindow` (`GTK_WINDOW_TOPLEVEL`) reparented into a foreign X11 parent
/// so GTK owns a genuine `GdkWindow` and `GdkFrameClock` (avoiding `Gdk-CRITICAL` frame-clock
/// assertions on show/hide and non-toplevel warnings on destroy).
///
/// Holds owned strong `GObject` refs on `gdk_win`, `host_window`, and `webview` so external
/// destruction of `parent_xid` cannot free those objects before [`Self::destroy`] runs.
pub(super) struct X11Host {
    gdk_dpy: OpaquePtr,
    x_dpy: OpaquePtr,
    host_xid: c_ulong,
    gdk_win: OpaquePtr,
    host_window: OpaquePtr,
    webview: OpaquePtr,
}

impl X11Host {
    /// Creates an initially hidden 1x1 `GtkWindow`, reparents it under `parent_xid`, and embeds `webview`.
    ///
    /// On `Ok`, takes ownership of the caller's sunk strong ref on `webview`.
    /// On `Err`, leaves the caller's strong ref on `webview` untouched for caller cleanup.
    ///
    /// # Safety
    /// Must run on the GTK main thread after [`init_gtk_x11`] with a newly constructed,
    /// already-sunk `webview` whose sole unparented strong ref is owned by the caller.
    // SAFETY: Caller invokes on the GTK main thread with a live sunk `WebKitWebView`.
    pub(super) unsafe fn create(
        api: &WebKitApi,
        parent_xid: c_ulong,
        webview: OpaquePtr,
    ) -> Result<Self, Error> {
        let ops = LiveHostOps { api };
        Self::create_with(&ops, parent_xid, webview)
    }

    /// Testable [`Self::create`] variant taking injected [`HostOps`].
    pub(super) fn create_with(
        ops: &impl HostOps,
        parent_xid: c_ulong,
        webview: OpaquePtr,
    ) -> Result<Self, Error> {
        if parent_xid == 0 {
            return Err(Error::InitFailed("parent X11 window ID is 0".to_owned()));
        }
        let gdk_dpy = ops.default_display();
        if gdk_dpy.is_null() {
            return Err(Error::Unavailable("GDK default display is null".to_owned()));
        }
        let x_dpy = ops.x_display(gdk_dpy);
        if x_dpy.is_null() {
            return Err(Error::Unavailable("X11 Display pointer is null".to_owned()));
        }
        let host_window = ops.new_toplevel_window();
        if host_window.is_null() {
            return Err(Error::InitFailed("gtk_window_new returned null".to_owned()));
        }
        // Acquire an owned strong ref so `host_window` cannot be freed before `destroy`.
        ops.ref_object(host_window);
        // Realize while unmapped so GTK attaches a real `GdkFrameClock` without sending `MapRequest`.
        ops.set_decorated(host_window, false);
        ops.set_skip_taskbar_hint(host_window, true);
        ops.set_skip_pager_hint(host_window, true);
        ops.set_default_size(host_window, 1, 1);
        ops.realize_widget(host_window);

        let gdk_win = ops.widget_window(host_window);
        if gdk_win.is_null() {
            {
                let _trap = GdkErrorTrap::enter(ops, gdk_dpy);
                ops.destroy_widget(host_window);
            }
            ops.unref_object(host_window);
            return Err(Error::InitFailed(
                "gtk_widget_get_window returned null after realize".to_owned(),
            ));
        }
        // `gtk_widget_get_window` returns a borrowed ref; take our own strong ref.
        ops.ref_object(gdk_win);

        let host_xid = ops.gdk_window_xid(gdk_win);
        if host_xid == 0 {
            {
                let _trap = GdkErrorTrap::enter(ops, gdk_dpy);
                ops.destroy_widget(host_window);
            }
            ops.unref_object(host_window);
            ops.unref_object(gdk_win);
            return Err(Error::InitFailed(
                "gdk_x11_window_get_xid returned 0".to_owned(),
            ));
        }

        // Reparent before adopting `webview` so any `BadWindow` leaves `webview` untouched.
        let reparent_err = {
            let trap = GdkErrorTrap::enter(ops, gdk_dpy);
            ops.reparent_window(x_dpy, host_xid, parent_xid);
            trap.pop()
        };
        if reparent_err != 0 {
            {
                let _trap = GdkErrorTrap::enter(ops, gdk_dpy);
                ops.destroy_widget(host_window);
            }
            ops.unref_object(host_window);
            ops.unref_object(gdk_win);
            return Err(Error::InitFailed(format!(
                "XReparentWindow failed with X11 error {reparent_err}"
            )));
        }

        // `gtk_container_add` adds a ref to our already-sunk `webview`; we retain the caller's ref.
        ops.container_add(host_window, webview);
        Ok(Self {
            gdk_dpy,
            x_dpy,
            host_xid,
            gdk_win,
            host_window,
            webview,
        })
    }

    /// Returns the strong-reffed `GtkWindow*` hosting the embedded webview.
    pub(super) fn host_window(&self) -> OpaquePtr {
        self.host_window
    }

    /// Returns the strong-reffed `WebKitWebView*` embedded in this host.
    pub(super) fn webview(&self) -> OpaquePtr {
        self.webview
    }

    /// Moves and resizes the embedded host window and `WebKitWebView`.
    pub(super) fn apply_bounds(&self, api: &WebKitApi, x: i32, y: i32, w: i32, h: i32) {
        let ops = LiveHostOps { api };
        self.apply_bounds_with(&ops, x, y, w, h);
    }

    /// Testable [`Self::apply_bounds`] variant taking injected [`HostOps`].
    pub(super) fn apply_bounds_with(&self, ops: &impl HostOps, x: i32, y: i32, w: i32, h: i32) {
        if ops.window_is_destroyed(self.gdk_win) {
            return;
        }
        let w = w.max(1);
        let h = h.max(1);
        let w_u = c_uint::try_from(w).unwrap_or(1);
        let h_u = c_uint::try_from(h).unwrap_or(1);
        let _trap = GdkErrorTrap::enter(ops, self.gdk_dpy);
        // Issue `XMoveResizeWindow` explicitly so parent-relative `(x, y)` is never skipped when
        // GDK's cached root-relative toplevel position happens to match.
        ops.x_move_resize(self.x_dpy, self.host_xid, x, y, w_u, h_u);
        ops.gdk_move_resize(self.gdk_win, x, y, w, h);
        ops.window_resize(self.host_window, w, h);
        ops.set_size_request(self.webview, w, h);
        ops.flush(self.x_dpy);
    }

    /// Reparented toplevels do not get focus from the window manager. Use
    /// the actual click time so a delayed event can't steal focus, and let
    /// X11 restore the parent automatically when the page is hidden.
    pub(super) fn focus_on_click(&self, api: &WebKitApi, time: u32) {
        const REVERT_TO_PARENT: c_int = 2;
        let ops = LiveHostOps { api };
        let _trap = GdkErrorTrap::enter(&ops, self.gdk_dpy);
        // SAFETY: The host owns a live X11 display. The error trap handles
        // a child that was already unmapped or destroyed by its parent.
        unsafe {
            (api.x_set_input_focus)(self.x_dpy, self.host_xid, REVERT_TO_PARENT, time.into());
        }
        ops.flush(self.x_dpy);
    }

    /// Shows or hides the GTK host window hierarchy and embedded `WebKitWebView`.
    pub(super) fn apply_visible(&self, api: &WebKitApi, visible: bool) {
        let ops = LiveHostOps { api };
        self.apply_visible_with(&ops, visible);
    }

    /// Testable [`Self::apply_visible`] variant taking injected [`HostOps`].
    pub(super) fn apply_visible_with(&self, ops: &impl HostOps, visible: bool) {
        if ops.window_is_destroyed(self.gdk_win) {
            return;
        }
        let _trap = GdkErrorTrap::enter(ops, self.gdk_dpy);
        if visible {
            ops.show_all(self.host_window);
        } else {
            ops.hide(self.host_window);
        }
        ops.flush(self.x_dpy);
    }

    /// Destroys the GTK host window (if not already destroyed) and releases all owned strong
    /// `GObject` references.
    pub(super) fn destroy(self, api: &WebKitApi, host_alive: bool) {
        let ops = LiveHostOps { api };
        self.destroy_with(&ops, host_alive);
    }

    /// Testable [`Self::destroy`] variant taking injected [`HostOps`].
    pub(super) fn destroy_with(self, ops: &impl HostOps, host_alive: bool) {
        if host_alive {
            let _trap = GdkErrorTrap::enter(ops, self.gdk_dpy);
            ops.destroy_widget(self.host_window);
            ops.flush(self.x_dpy);
        }
        ops.unref_object(self.webview);
        ops.unref_object(self.host_window);
        ops.unref_object(self.gdk_win);
    }
}

/// Applies hardened default `WebKitSettings` (only `developer_extras` toggles dynamically).
///
/// # Safety
/// `settings` must be a live `WebKitSettings*` on the GTK main thread.
// SAFETY: Caller passes a live `WebKitSettings*` on the GTK main thread.
pub(super) unsafe fn apply_settings(api: &WebKitApi, settings: OpaquePtr, inspectable: bool) {
    if settings.is_null() {
        return;
    }
    let dev = c_int::from(inspectable);
    // SAFETY: `settings` is verified non-null and live per caller contract.
    unsafe {
        (api.webkit_settings_set_enable_javascript)(settings, 1);
        (api.webkit_settings_set_enable_developer_extras)(settings, dev);
        (api.webkit_settings_set_javascript_can_open_windows_automatically)(settings, 0);
        (api.webkit_settings_set_javascript_can_access_clipboard)(settings, 0);
        (api.webkit_settings_set_enable_media_stream)(settings, 0);
        (api.webkit_settings_set_allow_file_access_from_file_urls)(settings, 0);
        (api.webkit_settings_set_allow_universal_access_from_file_urls)(settings, 0);
        (api.webkit_settings_set_enable_hyperlink_auditing)(settings, 0);
        (api.webkit_settings_set_enable_write_console_messages_to_stdout)(settings, 0);
        (api.webkit_settings_set_enable_back_forward_navigation_gestures)(settings, 0);
    }
}

/// Creates a dedicated `(WebKitWebsiteDataManager*, WebKitWebContext*)` pair for `partition`.
///
/// # Safety
/// Must run on the GTK main thread after [`init_gtk_x11`]. Caller owns both returned refs.
// SAFETY: Caller invokes on the GTK main thread and unrefs both returned `GObject`s.
pub(super) unsafe fn create_web_context(
    api: &WebKitApi,
    partition: &str,
) -> Result<(OpaquePtr, OpaquePtr), Error> {
    let (data_dir, cache_dir) = resolve_partition_dirs(partition)?;
    create_private_dir(&data_dir)?;
    create_private_dir(&cache_dir)?;
    let data_c = path_to_cstring(&data_dir).map_err(|()| {
        Error::InitFailed(format!(
            "WebKit data directory contains NUL: {}",
            data_dir.display()
        ))
    })?;
    let cache_c = path_to_cstring(&cache_dir).map_err(|()| {
        Error::InitFailed(format!(
            "WebKit cache directory contains NUL: {}",
            cache_dir.display()
        ))
    })?;

    // SAFETY: `WebKitWebsiteDataManager` accepts `base-data-directory` and `base-cache-directory`.
    let data_manager = unsafe {
        let ty = (api.webkit_website_data_manager_get_type)();
        new_gobject_with_strings(
            api,
            ty,
            &[
                (c"base-data-directory", data_c.as_c_str()),
                (c"base-cache-directory", cache_c.as_c_str()),
            ],
        )
    };
    if data_manager.is_null() {
        return Err(Error::InitFailed(
            "failed to construct WebKitWebsiteDataManager".to_owned(),
        ));
    }
    // SAFETY: `data_manager` is a newly created live `WebKitWebsiteDataManager`.
    let context = unsafe { (api.webkit_web_context_new_with_website_data_manager)(data_manager) };
    if context.is_null() {
        // SAFETY: Release `data_manager` on failure.
        unsafe { (api.g_object_unref)(data_manager) };
        return Err(Error::InitFailed(
            "failed to construct WebKitWebContext".to_owned(),
        ));
    }

    let disable_sandbox =
        env_flag_enabled(std::env::var_os("WEBKIT_DISABLE_SANDBOX_THIS_IS_DANGEROUS").as_deref());
    // SAFETY: `context` is live and uniquely owned here.
    unsafe {
        if !disable_sandbox {
            (api.webkit_web_context_set_sandbox_enabled)(context, 1);
        }
        (api.webkit_web_context_set_automation_allowed)(context, 0);
    }
    Ok((data_manager, context))
}
