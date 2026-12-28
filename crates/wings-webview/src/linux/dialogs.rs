//! `WebKitGTK` 4.1 download signal handlers and native `GtkFileChooserNative` save dialog.

use std::cell::Cell;
use std::ffi::{c_char, c_int, c_void};
use std::path::PathBuf;
use std::ptr;
use std::rc::{Rc, Weak};

use super::Shared;
use super::ffi::{
    G_PRIORITY_DEFAULT_IDLE, GError, GTK_FILE_CHOOSER_ACTION_SAVE, GTK_RESPONSE_ACCEPT, OpaquePtr,
    WebKitApi, connect_signal, cstr_to_string, drop_box, guarded, load_api, path_to_cstring,
    take_gpath, to_cstring,
};
use super::handlers::{upgrade_alive, upgrade_weak};
use crate::events::BrowserEvent;
use crate::policy;

/// Queued `WebKitDownload` awaiting a serialized native save dialog on the GLib idle loop.
pub(super) struct PendingDownload {
    download: OpaquePtr,
    suggested: String,
    mime: String,
}

struct DownloadGuard<'a> {
    api: &'a WebKitApi,
    download: OpaquePtr,
    decided: bool,
}

impl Drop for DownloadGuard<'_> {
    fn drop(&mut self) {
        if !self.decided {
            // SAFETY: `self.download` is strong-reffed and live; cancel so it never hangs.
            unsafe { (self.api.webkit_download_cancel)(self.download) };
        }
        // SAFETY: Releases the strong ref acquired when deferring this `WebKitDownload`.
        unsafe { (self.api.g_object_unref)(self.download) };
    }
}

struct OpenGuard<'a>(&'a Cell<bool>);

impl Drop for OpenGuard<'_> {
    fn drop(&mut self) {
        self.0.set(false);
    }
}

/// Cancels and releases all deferred downloads and any pending idle source.
pub(super) fn cancel_pending_downloads(shared: &Shared) {
    if let Some(id) = shared.download_idle_id.take() {
        // SAFETY: `id` is an active GLib idle source owned by `shared` and not yet fired.
        let _ = unsafe { (shared.api.g_source_remove)(id) };
    }
    let items: Vec<_> = shared.pending_downloads.borrow_mut().drain(..).collect();
    for item in items {
        drop(DownloadGuard {
            api: shared.api,
            download: item.download,
            decided: false,
        });
    }
}

/// `WebKitWebContext::download-started` callback attaching `Weak<Shared>` download listeners.
pub(super) extern "C" fn on_download_started(
    _context: OpaquePtr,
    download: OpaquePtr,
    user_data: OpaquePtr,
) {
    if download.is_null() {
        return;
    }
    let attached = guarded(false, || {
        // SAFETY: `user_data` is a `Box<Weak<Shared>>` registered via `connect_signal`.
        let Some(shared) = (unsafe { upgrade_alive(user_data) }) else {
            return false;
        };
        let api = shared.api;
        let weak = Rc::downgrade(&shared);
        // SAFETY: `download` is a live `WebKitDownload*`; callbacks hold only `Weak<Shared>`
        // and are automatically freed when WebKit finalizes `download`.
        unsafe {
            let decide = connect_signal(
                api,
                download,
                "decide-destination",
                on_decide_destination as *const () as OpaquePtr,
                Weak::clone(&weak),
            );
            if decide.is_none() {
                return false;
            }
            let _ = connect_signal(
                api,
                download,
                "finished",
                on_download_finished as *const () as OpaquePtr,
                Weak::clone(&weak),
            );
            let _ = connect_signal(
                api,
                download,
                "failed",
                on_download_failed as *const () as OpaquePtr,
                weak,
            );
        }
        true
    });
    if !attached && let Ok(api) = load_api() {
        // SAFETY: Fail closed so an unhandled download cannot save silently to default downloads.
        unsafe { (api.webkit_download_cancel)(download) };
    }
}

extern "C" fn on_decide_destination(
    download: OpaquePtr,
    suggested_ptr: *const c_char,
    user_data: OpaquePtr,
) -> c_int {
    if download.is_null() {
        return 1;
    }
    let handled = guarded(false, || {
        // SAFETY: `user_data` is a `Box<Weak<Shared>>` registered via `connect_signal`.
        let Some(shared) = (unsafe { upgrade_alive(user_data) }) else {
            return false;
        };
        let api = shared.api;
        shared
            .cancelled_downloads
            .borrow_mut()
            .retain(|&k| k != download as usize);
        // SAFETY: `suggested_ptr` and `download` are live during `decide-destination`.
        let (suggested, mime) = unsafe {
            let s = cstr_to_string(suggested_ptr);
            let resp = (api.webkit_download_get_response)(download);
            let m = if resp.is_null() {
                String::new()
            } else {
                cstr_to_string((api.webkit_uri_response_get_mime_type)(resp))
            };
            (api.g_object_ref)(download);
            (s, m)
        };
        // Defer save dialog via `g_idle_add_full` (supported by WebKitGTK >= 2.40) so recursive
        // modal main loops cannot stack inside `decide-destination`.
        shared
            .pending_downloads
            .borrow_mut()
            .push_back(PendingDownload {
                download,
                suggested,
                mime,
            });
        if !shared.download_dialog_open.get() && shared.download_idle_id.get().is_none() {
            let weak_ptr = Box::into_raw(Box::new(Rc::downgrade(&shared))).cast::<c_void>();
            // SAFETY: `run_pending_downloads` returns `0` and GLib calls `drop_box` once.
            let id = unsafe {
                (api.g_idle_add_full)(
                    G_PRIORITY_DEFAULT_IDLE,
                    run_pending_downloads,
                    weak_ptr,
                    Some(drop_box::<Weak<Shared>>),
                )
            };
            if id != 0 {
                shared.download_idle_id.set(Some(id));
            } else {
                drop_box::<Weak<Shared>>(weak_ptr);
                if let Some(item) = shared.pending_downloads.borrow_mut().pop_back() {
                    drop(DownloadGuard {
                        api,
                        download: item.download,
                        decided: false,
                    });
                }
            }
        }
        true
    });
    if !handled && let Ok(api) = load_api() {
        // SAFETY: Cancel on teardown or panic so WebKitGTK >= 2.40 does not suspend indefinitely.
        unsafe { (api.webkit_download_cancel)(download) };
    }
    1
}

extern "C" fn run_pending_downloads(user_data: OpaquePtr) -> c_int {
    guarded((), || {
        // SAFETY: `user_data` is a `Box<Weak<Shared>>` passed to `g_idle_add_full`.
        let Some(shared) = (unsafe { upgrade_weak(user_data) }) else {
            return;
        };
        shared.download_idle_id.set(None);
        if !shared.alive.get() {
            cancel_pending_downloads(&shared);
            return;
        }
        if shared.download_dialog_open.replace(true) {
            return;
        }
        let _open = OpenGuard(&shared.download_dialog_open);
        while let Some(item) = shared.pending_downloads.borrow_mut().pop_front() {
            run_one_pending_download(&shared, item);
        }
    });
    0
}

fn cancel_with_reason(shared: &Shared, guard: &mut DownloadGuard<'_>, reason: &str) {
    let key = guard.download as usize;
    {
        let mut cancelled = shared.cancelled_downloads.borrow_mut();
        if !cancelled.contains(&key) {
            cancelled.push(key);
        }
    }
    guard.decided = true;
    // SAFETY: `guard.download` is strong-reffed and live; suppressing duplicate `failed` above.
    unsafe { (guard.api.webkit_download_cancel)(guard.download) };
    shared.emit(BrowserEvent::DownloadFailed {
        reason: reason.into(),
    });
}

fn run_one_pending_download(shared: &Shared, item: PendingDownload) {
    let mut guard = DownloadGuard {
        api: shared.api,
        download: item.download,
        decided: false,
    };
    if !shared.alive.get() {
        return;
    }
    shared.emit(BrowserEvent::DownloadStarted {
        suggested: item.suggested.clone(),
    });
    if !shared.alive.get() {
        return;
    }
    let plan = policy::download_plan(&item.suggested, &item.mime, &shared.host.downloads_dir);
    let choose = &shared.host.choose_download_path;
    let chosen = guarded(None, || choose(&plan));
    if !shared.alive.get() {
        return;
    }
    let Some(path) = chosen else {
        cancel_with_reason(shared, &mut guard, "cancelled");
        return;
    };
    let Ok(c_path) = path_to_cstring(&path) else {
        cancel_with_reason(shared, &mut guard, "invalid download path");
        return;
    };
    let _ = std::fs::remove_file(&path);
    shared
        .downloads
        .borrow_mut()
        .push((guard.download as usize, path));
    guard.decided = true;
    // SAFETY: `WebKitGTK` 4.1 `webkit_download_set_destination` expects a local filesystem path.
    unsafe {
        (shared.api.webkit_download_set_allow_overwrite)(guard.download, 1);
        (shared.api.webkit_download_set_destination)(guard.download, c_path.as_ptr());
    }
}

extern "C" fn on_download_finished(download: OpaquePtr, user_data: OpaquePtr) {
    guarded((), || {
        // SAFETY: `user_data` is a `Box<Weak<Shared>>` registered via `connect_signal`.
        let Some(shared) = (unsafe { upgrade_alive(user_data) }) else {
            return;
        };
        let key = download as usize;
        shared
            .cancelled_downloads
            .borrow_mut()
            .retain(|&k| k != key);
        let path = {
            let mut list = shared.downloads.borrow_mut();
            list.iter()
                .position(|(k, _)| *k == key)
                .map(|i| list.remove(i).1)
        };
        if let Some(path) = path {
            shared.emit(BrowserEvent::DownloadFinished { path });
        }
    });
}

extern "C" fn on_download_failed(download: OpaquePtr, error: *const GError, user_data: OpaquePtr) {
    guarded((), || {
        // SAFETY: `user_data` is a `Box<Weak<Shared>>` registered via `connect_signal`.
        let Some(shared) = (unsafe { upgrade_alive(user_data) }) else {
            return;
        };
        let key = download as usize;
        shared.downloads.borrow_mut().retain(|(k, _)| *k != key);
        let already_emitted = {
            let mut cancelled = shared.cancelled_downloads.borrow_mut();
            let had = cancelled.contains(&key);
            cancelled.retain(|&k| k != key);
            had
        };
        if already_emitted {
            return;
        }
        let reason = if error.is_null() {
            String::new()
        } else {
            // SAFETY: `error` is a live `GError*` passed by `WebKitDownload::failed`.
            unsafe { cstr_to_string((*error).message) }
        };
        shared.emit(BrowserEvent::DownloadFailed { reason });
    });
}

/// Opens a native `GtkFileChooserNative` save dialog pre-populated from `plan`.
/// Returns `None` when GTK/X11 is unavailable or the user cancels.
pub fn run_save_panel(plan: &policy::DownloadPlan) -> Option<PathBuf> {
    crate::guards::guard_real_web_view("save panel");
    let api = load_api().ok()?;
    super::env::init_gtk_x11(api).ok()?;
    // SAFETY: GTK is initialized on the main thread; all labels are static NUL-terminated strings.
    let dialog = unsafe {
        (api.gtk_file_chooser_native_new)(
            c"Save File".as_ptr(),
            ptr::null_mut(),
            GTK_FILE_CHOOSER_ACTION_SAVE,
            c"Save".as_ptr(),
            c"Cancel".as_ptr(),
        )
    };
    if dialog.is_null() {
        return None;
    }
    // SAFETY: `dialog` is a live `GtkFileChooserNative*` on the GTK main thread.
    unsafe {
        (api.gtk_file_chooser_set_do_overwrite_confirmation)(dialog, 1);
        if let Some(dir) = plan.default_path.parent()
            && !dir.as_os_str().is_empty()
            && let Ok(c_dir) = path_to_cstring(dir)
        {
            let _ = (api.gtk_file_chooser_set_current_folder)(dialog, c_dir.as_ptr());
        }
        // `gtk_file_chooser_set_current_name` requires UTF-8 per GTK 3 docs.
        if let Some(name) = plan.default_path.file_name()
            && let Ok(c_name) = to_cstring(&name.to_string_lossy())
        {
            (api.gtk_file_chooser_set_current_name)(dialog, c_name.as_ptr());
        }
        let resp = (api.gtk_native_dialog_run)(dialog);
        let out = if resp == GTK_RESPONSE_ACCEPT {
            take_gpath(api, (api.gtk_file_chooser_get_filename)(dialog))
        } else {
            None
        };
        (api.gtk_native_dialog_destroy)(dialog);
        (api.g_object_unref)(dialog);
        out
    }
}
