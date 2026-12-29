//! Windows backend: Evergreen `WebView2` hosted in a child `HWND` via `webview2-com`.

mod dialogs;
mod env;
mod handlers;
#[cfg(target_os = "windows")]
#[path = "inline_preview.rs"]
mod inline_preview;
mod scheme;

#[cfg(target_os = "windows")]
pub use dialogs::run_save_dialog;
#[cfg(target_os = "windows")]
pub use env::backend_available;
#[cfg(all(test, target_os = "windows"))]
pub(crate) use env::show_host;

/// The window's own `HWND`.
#[cfg(target_os = "windows")]
pub(crate) fn parent_window(window: &gpui::Window) -> Option<::windows::Win32::Foundation::HWND> {
    env::parent_hwnd_from_window(window).ok()
}

#[cfg(target_os = "windows")]
mod imp {
    use std::cell::{Cell, RefCell};
    use std::collections::VecDeque;
    use std::path::{Path, PathBuf};
    use std::rc::{Rc, Weak};

    use ::windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
    use ::windows::Win32::UI::WindowsAndMessaging::{
        DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetWindowLongPtrW, MoveWindow, PostMessageW,
        SetWindowLongPtrW, WM_NCDESTROY,
    };
    use ::windows_core::{Interface, PCWSTR};
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        COREWEBVIEW2_COLOR, ICoreWebView2, ICoreWebView2Controller, ICoreWebView2Controller2,
        ICoreWebView2Environment,
    };
    use webview2_com::{
        AddScriptToExecuteOnDocumentCreatedCompletedHandler, ExecuteScriptCompletedHandler,
    };

    use super::{dialogs, env, handlers, inline_preview, scheme};
    use crate::backend::{BrowserHost, WebViewBackend, host_load_url};
    use crate::events::{BrowserEvent, LoadRefused, NavState, WebViewConfig, WebViewInitOptions};
    use crate::guards::guard_real_web_view;
    use crate::policy::{self, FileGate, FilePin};

    /// Runs `f`, swallowing any panic so unwinding never crosses a COM or Win32 callback boundary.
    pub(super) fn guarded(f: impl FnOnce()) {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
    }

    enum PendingCommand {
        LoadUrl(String),
        LoadPreview {
            path: PathBuf,
            suffix: String,
        },
        LoadHtml(String),
        EvaluateScript {
            script: String,
            done: Box<dyn FnOnce(Result<String, String>)>,
        },
        GoBack,
        GoForward,
        Reload,
        Stop,
        Edit(crate::EditCommand),
    }

    struct DeferredFileLoad {
        path: PathBuf,
        read_access: PathBuf,
        suffix: String,
        generation: u64,
    }

    struct ReadyState {
        _env: ICoreWebView2Environment,
        controller: ICoreWebView2Controller,
        webview: ICoreWebView2,
        tokens: Option<handlers::EventTokens>,
    }

    pub(super) struct Shared {
        pub(super) host: BrowserHost,
        pub(super) parent_hwnd: HWND,
        pub(super) child_hwnd: Cell<HWND>,
        pub(super) gate: RefCell<FileGate>,
        pub(super) nav: RefCell<NavState>,
        pub(super) host_nav: RefCell<policy::HostNavTracker>,
        pub(super) host_generation: Cell<u64>,
        pub(super) bridge_handlers: Vec<String>,
        user_scripts: Vec<String>,
        pub(super) is_portal: bool,
        pub(super) allow_local_file_scheme: bool,
        pub(super) is_inline_preview: bool,
        pub(super) pending_html: RefCell<Option<String>>,
        pub(super) portal_origin: RefCell<Option<String>>,
        inspectable: Cell<bool>,
        bounds: Cell<Option<(i32, i32, i32, i32)>>,
        visible: Cell<bool>,
        background: Cell<Option<(u8, u8, u8, u8)>>,
        scripts_pending: Cell<usize>,
        pub(super) closed: Cell<bool>,
        ready: RefCell<Option<ReadyState>>,
        pending: RefCell<VecDeque<PendingCommand>>,
        deferred_file: RefCell<Option<DeferredFileLoad>>,
        pub(super) pending_downloads: RefCell<VecDeque<dialogs::DeferredDownload>>,
        pub(super) download_dialog_open: Cell<bool>,
    }

    impl Shared {
        pub(super) fn bump_host_generation(&self) {
            self.host_generation
                .set(self.host_generation.get().wrapping_add(1));
        }

        pub(super) fn emit(&self, event: BrowserEvent) {
            let on_event = &self.host.on_event;
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| on_event(&event)));
        }

        pub(super) fn open_external(&self, url: &str) {
            let open = &self.host.open_external;
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| open(url)));
        }

        pub(super) fn refresh_nav(&self, webview: &ICoreWebView2) {
            *self.nav.borrow_mut() = handlers::read_nav_state(self, webview);
            self.emit(BrowserEvent::NavStateChanged);
        }

        fn is_ready_for_commands(&self) -> bool {
            !self.closed.get() && self.ready.borrow().is_some() && self.scripts_pending.get() == 0
        }

        fn dispatch_or_queue(&self, cmd: PendingCommand) {
            if self.is_ready_for_commands() {
                self.execute_command(cmd);
            } else {
                self.enqueue(cmd);
            }
        }

        fn enqueue(&self, cmd: PendingCommand) {
            if self.closed.get() {
                if let PendingCommand::EvaluateScript { done, .. } = cmd {
                    done(Err("webview closed".into()));
                }
                return;
            }
            let mut overflowed = Vec::new();
            {
                let mut q = self.pending.borrow_mut();
                while q.len() >= env::MAX_PENDING_COMMANDS {
                    if let Some(PendingCommand::EvaluateScript { done, .. }) = q.pop_front() {
                        overflowed.push(done);
                    }
                }
                q.push_back(cmd);
            }
            for done in overflowed {
                done(Err("webview command queue overflow".into()));
            }
        }

        pub(super) fn fail_pending_scripts(&self, reason: &str) {
            let drained: Vec<_> = self.pending.borrow_mut().drain(..).collect();
            for cmd in drained {
                if let PendingCommand::EvaluateScript { done, .. } = cmd {
                    done(Err(reason.to_owned()));
                }
            }
        }

        pub(super) fn cancel_pending_downloads(&self) {
            let drained: Vec<_> = self.pending_downloads.borrow_mut().drain(..).collect();
            for item in drained {
                item.cancel_and_complete();
            }
        }

        pub(super) fn on_controller_ready(
            self: &Rc<Self>,
            env: ICoreWebView2Environment,
            controller: ICoreWebView2Controller,
        ) {
            // SAFETY: `controller` is a newly created live `ICoreWebView2Controller` on the STA thread.
            let Ok(webview) = (unsafe { controller.CoreWebView2() }) else {
                // SAFETY: Close the unusable controller cleanly.
                let _ = unsafe { controller.Close() };
                self.fail_pending_scripts("CoreWebView2 unavailable");
                return;
            };
            apply_settings(&webview, self.inspectable.get());
            if self.allow_local_file_scheme {
                let _ = scheme::register_preview_filter(&webview);
            }
            let tokens = handlers::attach_handlers(self, &env, &controller, &webview);

            let portal = self.is_portal && !self.is_inline_preview;
            let mut scripts = Vec::with_capacity(3 + self.user_scripts.len());
            if portal {
                scripts.push(env::wrap_main_frame_script(
                    &policy::portal_permission_deny_script(),
                ));
            }
            scripts.push(policy::permission_deny_script());
            scripts.push(
                if portal {
                    policy::PORTAL_SUBFRAME_PRINT_GUARD_SCRIPT
                } else {
                    policy::PRINT_GUARD_SCRIPT
                }
                .to_owned(),
            );
            scripts.extend(
                self.user_scripts
                    .iter()
                    .map(|s| env::wrap_main_frame_script(s)),
            );
            self.scripts_pending.set(scripts.len());
            *self.ready.borrow_mut() = Some(ReadyState {
                _env: env,
                controller,
                webview: webview.clone(),
                tokens: Some(tokens),
            });
            self.apply_geometry_and_style();

            for script in scripts {
                let Ok(wide) = dialogs::encode_wide(&script) else {
                    self.finish_one_script();
                    continue;
                };
                let s = Rc::clone(self);
                let done_h = AddScriptToExecuteOnDocumentCreatedCompletedHandler::create(Box::new(
                    move |_, _| {
                        guarded(|| s.finish_one_script());
                        Ok(())
                    },
                ));
                let res = {
                    // SAFETY: `webview` is live, `wide` is NUL-terminated UTF-16, and `done_h` is valid.
                    unsafe {
                        webview.AddScriptToExecuteOnDocumentCreated(PCWSTR(wide.as_ptr()), &done_h)
                    }
                };
                if res.is_err() {
                    self.finish_one_script();
                }
            }
        }

        fn finish_one_script(&self) {
            let rem = self.scripts_pending.get().saturating_sub(1);
            self.scripts_pending.set(rem);
            if rem == 0 {
                self.flush_pending_commands();
            }
        }

        fn flush_pending_commands(&self) {
            while self.is_ready_for_commands() {
                let Some(cmd) = self.pending.borrow_mut().pop_front() else {
                    break;
                };
                self.execute_command(cmd);
            }
        }

        fn execute_command(&self, cmd: PendingCommand) {
            let Some(webview) = self.ready.borrow().as_ref().map(|r| r.webview.clone()) else {
                self.enqueue(cmd);
                return;
            };
            match cmd {
                PendingCommand::LoadUrl(url) => {
                    if let Ok(wide) = dialogs::encode_wide(&url) {
                        // SAFETY: `webview` is live and `wide` is NUL-terminated UTF-16.
                        let _ = unsafe { webview.Navigate(PCWSTR(wide.as_ptr())) };
                    }
                }
                PendingCommand::LoadPreview { path, suffix } => {
                    let _ = self.load_preview_now(&webview, &path, &suffix);
                }
                PendingCommand::LoadHtml(html) => {
                    if let Ok(wide) = dialogs::encode_wide(&html) {
                        if self.is_inline_preview {
                            self.pending_html
                                .replace(Some(crate::embed::encode_base64_std(html.as_bytes())));
                        }
                        // SAFETY: `webview` is live and `wide` is NUL-terminated UTF-16.
                        if unsafe { webview.NavigateToString(PCWSTR(wide.as_ptr())) }.is_err() {
                            self.pending_html.take();
                        }
                    }
                }
                PendingCommand::Edit(command) => env::run_edit_command(&webview, command),
                PendingCommand::EvaluateScript { script, done } => {
                    let Ok(wide) = dialogs::encode_wide(&script) else {
                        done(Err("script contains embedded NUL".into()));
                        return;
                    };
                    let cb = Rc::new(RefCell::new(Some(done)));
                    let cb_run = Rc::clone(&cb);
                    let handler =
                        ExecuteScriptCompletedHandler::create(Box::new(move |err, json| {
                            guarded(|| {
                                if let Some(done) = cb_run.borrow_mut().take() {
                                    let res = err
                                        .map(|()| handlers::decode_script_result(json))
                                        .map_err(|e| e.to_string());
                                    done(res);
                                }
                            });
                            Ok(())
                        }));
                    let res = {
                        // SAFETY: `webview` is live and `wide` is NUL-terminated UTF-16.
                        unsafe { webview.ExecuteScript(PCWSTR(wide.as_ptr()), &handler) }
                    };
                    if let Err(err) = res
                        && let Some(done) = cb.borrow_mut().take()
                    {
                        done(Err(err.to_string()));
                    }
                }
                PendingCommand::GoBack => {
                    // SAFETY: `webview` is live on the STA UI thread.
                    let _ = unsafe { webview.GoBack() };
                }
                PendingCommand::GoForward => {
                    // SAFETY: `webview` is live on the STA UI thread.
                    let _ = unsafe { webview.GoForward() };
                }
                PendingCommand::Reload => {
                    // SAFETY: `webview` is live on the STA UI thread.
                    let _ = unsafe { webview.Reload() };
                }
                PendingCommand::Stop => {
                    // SAFETY: `webview` is live on the STA UI thread.
                    let _ = unsafe { webview.Stop() };
                }
            }
        }

        fn load_preview_now(
            &self,
            webview: &ICoreWebView2,
            path: &Path,
            suffix: &str,
        ) -> Result<(), LoadRefused> {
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
                .begin_host_load_with_cap(&base_url, std::time::Instant::now());
            let wide = dialogs::encode_wide(&cap_url).map_err(|_| LoadRefused::FileNotAllowed)?;
            // SAFETY: `webview` is live and `wide` is NUL-terminated UTF-16.
            if unsafe { webview.Navigate(PCWSTR(wide.as_ptr())) }.is_err() {
                self.host_nav.borrow_mut().clear_host_nav_state();
                return Err(LoadRefused::FileNotAllowed);
            }
            Ok(())
        }

        pub(super) fn schedule_deferred_file_load(
            &self,
            path: PathBuf,
            read_access: PathBuf,
            suffix: String,
        ) {
            let hwnd = self.child_hwnd.get();
            if self.closed.get() || hwnd.is_invalid() {
                return;
            }
            self.bump_host_generation();
            let generation = self.host_generation.get();
            *self.deferred_file.borrow_mut() = Some(DeferredFileLoad {
                path,
                read_access,
                suffix,
                generation,
            });
            // SAFETY: `hwnd` is live; `WM_DEFERRED_FILE_LOAD` runs on the next message tick.
            let _ = unsafe {
                PostMessageW(Some(hwnd), env::WM_DEFERRED_FILE_LOAD, WPARAM(0), LPARAM(0))
            };
        }

        fn run_deferred_file_load(&self) {
            if self.closed.get() {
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
                self.dispatch_or_queue(PendingCommand::LoadPreview {
                    path: job.path,
                    suffix: job.suffix,
                });
            }
        }

        fn apply_geometry_and_style(&self) {
            let hwnd = self.child_hwnd.get();
            if self.closed.get() || hwnd.is_invalid() {
                return;
            }
            let controller = self.ready.borrow().as_ref().map(|r| r.controller.clone());
            if let (Some(ctrl), Some((r, g, b, a))) = (controller.as_ref(), self.background.get())
                && let Ok(ctrl2) = ctrl.cast::<ICoreWebView2Controller2>()
            {
                let color = COREWEBVIEW2_COLOR {
                    A: a,
                    R: r,
                    G: g,
                    B: b,
                };
                // SAFETY: `ctrl2` is a live `ICoreWebView2Controller2` on the STA UI thread.
                let _ = unsafe { ctrl2.SetDefaultBackgroundColor(color) };
            }
            if let Some((x, y, w, h)) = self.bounds.get() {
                // SAFETY: `hwnd` is owned by this backend on the STA UI thread.
                let _ = unsafe { MoveWindow(hwnd, x, y, w, h, false) };
                if let Some(ctrl) = controller.as_ref() {
                    let rect = RECT {
                        left: 0,
                        top: 0,
                        right: w,
                        bottom: h,
                    };
                    // SAFETY: `ctrl` is a live `ICoreWebView2Controller` on the STA UI thread.
                    let _ = unsafe { ctrl.SetBounds(rect) };
                }
            }
            let show = self.visible.get() && self.bounds.get().is_some();
            env::show_host(hwnd, self.parent_hwnd, show);
            if let Some(ctrl) = controller.as_ref() {
                // SAFETY: `ctrl` is a live `ICoreWebView2Controller` on the STA UI thread.
                let _ = unsafe { ctrl.SetIsVisible(show) };
            }
        }
    }

    fn apply_settings(webview: &ICoreWebView2, inspectable: bool) {
        // SAFETY: `webview` is a live `ICoreWebView2` on the STA UI thread.
        unsafe {
            if let Ok(settings) = webview.Settings() {
                let _ = settings.SetAreDevToolsEnabled(inspectable);
                let _ = settings.SetAreDefaultScriptDialogsEnabled(false);
                let _ = settings.SetIsStatusBarEnabled(false);
                let _ = settings.SetAreHostObjectsAllowed(false);
            }
        }
    }

    pub(super) extern "system" fn child_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if msg == env::WM_DEFERRED_FILE_LOAD || msg == env::WM_DEFERRED_DOWNLOAD {
            guarded(|| {
                // SAFETY: `GWLP_USERDATA` holds `0` or an owned `Box<Weak<Shared>>` on this STA thread.
                let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const Weak<Shared>;
                if !ptr.is_null() {
                    // SAFETY: `ptr` stays valid until `Drop` or `WM_NCDESTROY` on the same STA thread.
                    let shared = unsafe { &*ptr }.upgrade();
                    if let Some(shared) = shared {
                        if msg == env::WM_DEFERRED_FILE_LOAD {
                            shared.run_deferred_file_load();
                        } else {
                            dialogs::run_deferred_downloads(&shared);
                        }
                    }
                }
            });
            return LRESULT(0);
        }
        if msg == WM_NCDESTROY {
            // SAFETY: Reclaims any `Box<Weak<Shared>>` not already cleared by `WebView2::drop`.
            let ptr = unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) } as *mut Weak<Shared>;
            if !ptr.is_null() {
                // SAFETY: `ptr` was allocated with `Box::into_raw` and cleared above.
                let weak = unsafe { Box::from_raw(ptr) };
                guarded(|| {
                    if let Some(shared) = weak.upgrade() {
                        shared.child_hwnd.set(HWND::default());
                        shared.closed.set(true);
                        shared.cancel_pending_downloads();
                        shared.fail_pending_scripts("webview window destroyed");
                    }
                });
            }
        }
        // SAFETY: Standard Win32 default window procedure forwarding for unhandled messages.
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    /// Windows `WebView2` implementation of [`WebViewBackend`].
    pub struct WebView2 {
        shared: Rc<Shared>,
        partition: String,
        ephemeral_folder: Option<PathBuf>,
    }

    impl WebView2 {
        /// Creates a new `WebView2` parented to `window`'s Win32 `HWND`.
        pub fn with_options(
            config: &WebViewConfig,
            options: &WebViewInitOptions,
            host: BrowserHost,
            window: &gpui::Window,
        ) -> Result<Self, String> {
            guard_real_web_view("WebView2::new");
            let parent_hwnd = env::parent_hwnd_from_window(window)?;
            let child_hwnd = env::create_child_host_hwnd(parent_hwnd)?;
            let partition = options.resolve_partition(config);
            let is_portal = partition == crate::bridge::PORTAL_PARTITION;
            let allow_local_file_scheme = options.allow_local_file_scheme && !options.ephemeral;
            let is_inline_preview = options.is_inline_preview();
            let mut bridge_handlers = Vec::new();
            for raw in &options.bridge_handlers {
                let name = raw.trim();
                if !name.is_empty()
                    && !name.contains('\0')
                    && name != handlers::EXTERNAL_HANDLER
                    && !bridge_handlers.iter().any(|h| h == name)
                {
                    bridge_handlers.push(name.to_owned());
                }
            }
            let shared = Rc::new(Shared {
                host,
                parent_hwnd,
                child_hwnd: Cell::new(child_hwnd),
                gate: RefCell::new(FileGate::default()),
                nav: RefCell::new(NavState::default()),
                host_nav: RefCell::new(policy::HostNavTracker::default()),
                host_generation: Cell::new(0),
                bridge_handlers,
                user_scripts: options.user_scripts.clone(),
                is_portal,
                allow_local_file_scheme,
                is_inline_preview,
                pending_html: RefCell::default(),
                portal_origin: RefCell::new(None),
                inspectable: Cell::new(policy::INSPECTABLE_BY_DEFAULT),
                bounds: Cell::new(None),
                visible: Cell::new(false),
                background: Cell::new(None),
                scripts_pending: Cell::new(0),
                closed: Cell::new(false),
                ready: RefCell::new(None),
                pending: RefCell::new(VecDeque::new()),
                deferred_file: RefCell::new(None),
                pending_downloads: RefCell::new(VecDeque::new()),
                download_dialog_open: Cell::new(false),
            });
            let weak_box = Box::into_raw(Box::new(Rc::downgrade(&shared)));
            // SAFETY: Stores owned `Box<Weak<Shared>>` in `child_hwnd`; freed on `Drop` or `WM_NCDESTROY`.
            unsafe { SetWindowLongPtrW(child_hwnd, GWLP_USERDATA, weak_box as isize) };

            let (folder, ephemeral_folder) = if options.ephemeral {
                let dir = inline_preview::ephemeral_user_data_folder();
                (dir.clone(), Some(dir))
            } else {
                (env::resolve_user_data_folder(&partition), None)
            };
            let view = Self {
                shared: Rc::clone(&shared),
                partition: partition.clone(),
                ephemeral_folder,
            };
            let started = if options.ephemeral {
                inline_preview::start_ephemeral_environment(shared, folder, options.media_playback)
            } else {
                env::start_environment_creation(shared, folder)
            };
            if let Err(err) = started {
                drop(view);
                return Err(err);
            }
            Ok(view)
        }
    }

    impl Drop for WebView2 {
        fn drop(&mut self) {
            self.shared.closed.set(true);
            self.shared.fail_pending_scripts("webview closed");
            self.shared.cancel_pending_downloads();
            *self.shared.deferred_file.borrow_mut() = None;
            self.shared.host_nav.borrow_mut().reset();
            env::show_host(self.shared.child_hwnd.get(), self.shared.parent_hwnd, false);
            if let Some(mut ready) = self.shared.ready.borrow_mut().take() {
                if let Some(tokens) = ready.tokens.take() {
                    tokens.revoke_all(&ready.controller, &ready.webview);
                }
                // SAFETY: Event tokens are revoked and `controller` is live on the STA UI thread.
                let _ = unsafe { ready.controller.Close() };
            }
            let hwnd = self.shared.child_hwnd.replace(HWND::default());
            if !hwnd.is_invalid() {
                // SAFETY: Clears and reclaims the `Box<Weak<Shared>>` before destroying `child_hwnd`.
                let ptr = unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) } as *mut Weak<Shared>;
                if !ptr.is_null() {
                    // SAFETY: `ptr` was allocated with `Box::into_raw` and cleared above.
                    drop(unsafe { Box::from_raw(ptr) });
                }
                // SAFETY: `controller` is already closed and `hwnd` is uniquely owned by this view.
                let _ = unsafe { DestroyWindow(hwnd) };
            }
            if let Some(dir) = self.ephemeral_folder.take() {
                let _ = std::fs::remove_dir_all(dir);
            }
        }
    }

    impl WebViewBackend for WebView2 {
        fn load_url(&mut self, url: &str) -> Result<(), LoadRefused> {
            let url = host_load_url(url)?;
            if self.shared.is_inline_preview && !crate::events::is_inline_preview_blank_url(&url) {
                return Err(LoadRefused::UnsupportedScheme);
            }
            let pinned = self.shared.is_portal
                || self
                    .shared
                    .bridge_handlers
                    .iter()
                    .any(|h| h == crate::embed::PLUGIN_HOST_HANDLER);
            let next_origin = if pinned && url != "about:blank" {
                Some(
                    handlers::canonical_portal_origin(&url)
                        .ok_or(LoadRefused::UnsupportedScheme)?,
                )
            } else {
                None
            };
            dialogs::encode_wide(&url).map_err(|_| LoadRefused::UnsupportedScheme)?;
            *self.shared.portal_origin.borrow_mut() = next_origin;
            self.shared.bump_host_generation();
            self.shared.host_nav.borrow_mut().begin_non_local_load();
            self.shared.dispatch_or_queue(PendingCommand::LoadUrl(url));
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
            *self.shared.portal_origin.borrow_mut() = None;
            self.shared.bump_host_generation();
            self.shared.dispatch_or_queue(PendingCommand::LoadPreview {
                path: real,
                suffix: String::new(),
            });
            Ok(())
        }

        fn load_html(&mut self, html: &str) {
            *self.shared.portal_origin.borrow_mut() = None;
            self.shared.bump_host_generation();
            self.shared.host_nav.borrow_mut().begin_non_local_load();
            self.shared
                .dispatch_or_queue(PendingCommand::LoadHtml(html.to_owned()));
        }

        fn set_inspectable(&mut self, on: bool) {
            self.shared.inspectable.set(on);
            if let Some(ready) = self.shared.ready.borrow().as_ref() {
                apply_settings(&ready.webview, on);
            }
        }

        fn go_back(&mut self) {
            self.shared.bump_host_generation();
            self.shared.host_nav.borrow_mut().clear_host_nav_state();
            self.shared.dispatch_or_queue(PendingCommand::GoBack);
        }

        fn go_forward(&mut self) {
            self.shared.bump_host_generation();
            self.shared.host_nav.borrow_mut().clear_host_nav_state();
            self.shared.dispatch_or_queue(PendingCommand::GoForward);
        }

        fn reload(&mut self) {
            self.shared.bump_host_generation();
            self.shared.host_nav.borrow_mut().clear_host_nav_state();
            self.shared.dispatch_or_queue(PendingCommand::Reload);
        }

        fn stop(&mut self) {
            self.shared.bump_host_generation();
            self.shared.host_nav.borrow_mut().clear_host_nav_state();
            self.shared.dispatch_or_queue(PendingCommand::Stop);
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
            self.shared.dispatch_or_queue(PendingCommand::Edit(command));
            Ok(())
        }

        fn evaluate_script(&mut self, script: &str, done: Box<dyn FnOnce(Result<String, String>)>) {
            self.shared
                .dispatch_or_queue(PendingCommand::EvaluateScript {
                    script: script.to_owned(),
                    done,
                });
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
                self.shared.apply_geometry_and_style();
            }
        }

        fn set_visible(&mut self, visible: bool) {
            if self.shared.visible.replace(visible) != visible {
                self.shared.apply_geometry_and_style();
            }
        }

        fn set_background_rgba(&mut self, r: u8, g: u8, b: u8, a: u8) {
            let next = Some((r, g, b, a));
            if self.shared.background.replace(next) != next {
                self.shared.apply_geometry_and_style();
            }
        }
    }
}

#[cfg(test)]
pub(crate) use handlers::{WebMessageRoute, route_web_message};
#[cfg(target_os = "windows")]
pub use imp::WebView2;
#[cfg(target_os = "windows")]
use imp::{Shared, child_wnd_proc, guarded};
