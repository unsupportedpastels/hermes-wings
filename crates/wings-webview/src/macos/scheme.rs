//! `WKURLSchemeHandler` streaming for the opaque-origin `hermes-preview:` scheme.

use std::cell::RefCell;
use std::ffi::c_void;
use std::ptr;

use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyObject, Sel};
use objc2::{class, msg_send};

use super::ffi::*;
use crate::policy::{self, FileGate};

// ---------------------------------------------------------------------------
// hermes-preview: scheme handler
// ---------------------------------------------------------------------------

thread_local! {
    /// Scheme tasks started and not yet stopped or answered, by pointer. Only
    /// the main thread touches it (start, stop and delivery all run there), so
    /// "still listed" means WebKit has not stopped the task.
    static LIVE_TASKS: RefCell<std::collections::HashSet<usize>> = RefCell::new(Default::default());
}

/// A retained `WKURLSchemeTask`, carried through the background queue and
/// released on the main thread.
struct TaskRef(Retained<AnyObject>);
// SAFETY: `TaskRef` is private to this module, `Retained::retain` only runs on
// the main thread, and `serve_on_background` (`ServeJob`) / `read_on_background`
// (`ReadJob`) keep `task` outside `catch_unwind` and unconditionally dispatch it
// back to `_dispatch_main_q` (`HeadDelivery` / `ChunkDelivery`) without sending
// any message or dropping it off-main, so every ObjC call and final `dealloc`
// executes on the main thread (ObjC refcount ops alone would not make off-main
// `WKURLSchemeTask` deallocation sound).
unsafe impl Send for TaskRef {}

struct ServeJob {
    task: TaskRef,
    url: String,
    main_frame: bool,
    range: Option<String>,
    gate: FileGate,
    ctx: policy::FileScopeContext,
}

/// The response head (or a refusal), carried to the main thread.
struct HeadDelivery {
    task: TaskRef,
    response: Option<policy::PreviewResponse>,
}

/// One body chunk read on the background queue, carried to the main thread
/// with the stream it came from. `chunk` is `Ok(None)` at the end of the range.
struct ChunkDelivery {
    task: TaskRef,
    stream: policy::FileStream,
    chunk: std::io::Result<Option<Vec<u8>>>,
}

/// The next chunk to read on the background queue.
struct ReadJob {
    task: TaskRef,
    stream: policy::FileStream,
}

pub(super) extern "C" fn start_scheme_task(
    this: &AnyObject,
    _: Sel,
    _web_view: *mut AnyObject,
    task: *mut AnyObject,
) {
    let mut started = false;
    guarded(|| {
        // SAFETY: `this` is a `WingsBrowserDelegate` instance invoked by WebKit/KVO on the main thread.
        let Some(s) = (unsafe { shared(this) }) else {
            return;
        };
        // SAFETY: `task` is a `WKURLSchemeTask` pointer passed by WebKit to `startURLSchemeTask:` on the main thread.
        let Some(retained) = (unsafe { Retained::retain(task) }) else {
            return;
        };
        // SAFETY: Objective-C argument pointer is provided live by WebKit for the duration of this main-thread delegate callback.
        let (url, main_doc_url, range) = unsafe {
            let request: *mut AnyObject = msg_send![task, request];
            let u: *mut AnyObject = msg_send![request, URL];
            let md: *mut AnyObject = msg_send![request, mainDocumentURL];
            let r: *mut AnyObject =
                msg_send![request, valueForHTTPHeaderField: &*ns_string(RANGE_HEADER)];
            (
                url_string(u),
                url_string(md),
                if r.is_null() {
                    None
                } else {
                    Some(rust_string(r))
                },
            )
        };
        // WKURLSchemeTask exposes no WKNavigation* (WKURLSchemeTask.h:33-37),
        // and NSURLRequest.mainDocumentURL is nullable (NSURLRequest.h:231,316)
        // so it is only a hint: fail closed when empty/nil or mismatched (B2 /
        // A11b), and require the host-minted single-use capability token (B3 / A11c).
        let pend_before = if trace_enabled() {
            trace_opt_url(s.host_nav.borrow().approval.pending())
        } else {
            String::new()
        };
        let (main_doc_ok, main_frame) = policy::handle_scheme_task_approval(
            &mut s.host_nav.borrow_mut(),
            &main_doc_url,
            &url,
            std::time::Instant::now(),
        );
        s.sync_retained_navs();
        if trace_enabled() {
            trace_msg(format!(
                "scheme_task main={main_frame} main_doc_ok={main_doc_ok} pend_before={pend_before} url={}",
                trace_url(&url)
            ));
        }
        let job = Box::new(ServeJob {
            task: TaskRef(retained),
            url,
            main_frame,
            range,
            gate: s.gate.borrow().clone(),
            ctx: (*s.host.file_scope).clone(),
        });
        LIVE_TASKS.with(|t| t.borrow_mut().insert(task as usize));
        started = true;
        // SAFETY: Transfers an owned `Box::into_raw` context to a libdispatch callback that frees it with `Box::from_raw` once.
        unsafe {
            dispatch_async_f(
                dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0),
                Box::into_raw(job).cast(),
                serve_on_background,
            );
        }
    });
    if !started && !task.is_null() {
        // No state (torn down) or a panic: refuse now, on the main thread.
        // SAFETY: `task` is checked non-null, is live and unstopped for this WebKit callback, and executes on the main thread.
        guarded(|| unsafe { fail_task(task) });
    }
}

pub(super) extern "C" fn stop_scheme_task(
    _this: &AnyObject,
    _: Sel,
    _web_view: *mut AnyObject,
    task: *mut AnyObject,
) {
    // From here on the task must never be messaged again; the next delivery
    // sees it unlisted, drops its stream and reads nothing more.
    guarded(|| {
        LIVE_TASKS.with(|t| t.borrow_mut().remove(&(task as usize)));
    });
}

extern "C" fn serve_on_background(ctx: *mut c_void) {
    // SAFETY: the `Box<ServeJob>` leaked in `start_scheme_task`, run once.
    let job = unsafe { Box::from_raw(ctx.cast::<ServeJob>()) };
    let ServeJob {
        task,
        url,
        main_frame,
        range,
        gate,
        ctx,
    } = *job;
    let response = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        policy::open_preview_response(&url, main_frame, range.as_deref(), &gate, &ctx)
    }))
    .ok()
    .flatten();
    let delivery = Box::new(HeadDelivery { task, response });
    // SAFETY: Transfers an owned `Box::into_raw` context to a libdispatch callback that frees it with `Box::from_raw` once.
    unsafe {
        dispatch_async_f(
            &raw const _dispatch_main_q,
            Box::into_raw(delivery).cast(),
            deliver_head_on_main,
        )
    };
}

fn task_ptr(task: &TaskRef) -> *mut AnyObject {
    Retained::as_ptr(&task.0) as *mut AnyObject
}

fn task_is_live(task: *mut AnyObject) -> bool {
    LIVE_TASKS.with(|t| t.borrow().contains(&(task as usize)))
}

/// Ends a task: unlisted first, so nothing messages it again.
fn finish_task(task: *mut AnyObject, outcome: impl FnOnce()) {
    LIVE_TASKS.with(|t| t.borrow_mut().remove(&(task as usize)));
    guarded(outcome);
}

extern "C" fn deliver_head_on_main(ctx: *mut c_void) {
    // SAFETY: the `Box<HeadDelivery>` leaked in `serve_on_background`, run once on the main thread.
    let delivery = unsafe { Box::from_raw(ctx.cast::<HeadDelivery>()) };
    let HeadDelivery { task, response } = *delivery;
    let ptr = task_ptr(&task);
    if !task_is_live(ptr) {
        return; // stopped: WebKit no longer wants it
    }
    let Some(response) = response else {
        // SAFETY: `task`/`ptr` is verified live and unstopped, and executes on the main thread.
        finish_task(ptr, || unsafe { fail_task(ptr) });
        return;
    };
    let mut sent = false;
    // SAFETY: `task`/`ptr` is verified live and unstopped, and executes on the main thread.
    guarded(|| sent = unsafe { send_response_head(ptr, response.status, &response.headers) });
    if !sent {
        // SAFETY: `task`/`ptr` is verified live and unstopped, and executes on the main thread.
        finish_task(ptr, || unsafe { fail_task(ptr) });
        return;
    }
    match response.body {
        // SAFETY: `task`/`ptr` is verified live and unstopped, and executes on the main thread.
        policy::PreviewBody::Bytes(bytes) => finish_task(ptr, || unsafe {
            send_data(ptr, &bytes);
            let _: () = msg_send![ptr, didFinish];
        }),
        policy::PreviewBody::File(stream) => schedule_read(task, stream),
    }
}

/// Reads the next chunk on the background queue.
fn schedule_read(task: TaskRef, stream: policy::FileStream) {
    let job = Box::new(ReadJob { task, stream });
    // SAFETY: Transfers an owned `Box::into_raw` context to a libdispatch callback that frees it with `Box::from_raw` once.
    unsafe {
        dispatch_async_f(
            dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0),
            Box::into_raw(job).cast(),
            read_on_background,
        );
    }
}

extern "C" fn read_on_background(ctx: *mut c_void) {
    // SAFETY: the `Box<ReadJob>` leaked in `schedule_read`, run once.
    let job = unsafe { Box::from_raw(ctx.cast::<ReadJob>()) };
    let ReadJob { task, mut stream } = *job;
    let chunk = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| stream.next_chunk()))
        .unwrap_or_else(|_| Err(std::io::Error::other("read panicked")));
    let delivery = Box::new(ChunkDelivery {
        task,
        stream,
        chunk,
    });
    // SAFETY: Transfers an owned `Box::into_raw` context to a libdispatch callback that frees it with `Box::from_raw` once.
    unsafe {
        dispatch_async_f(
            &raw const _dispatch_main_q,
            Box::into_raw(delivery).cast(),
            deliver_chunk_on_main,
        )
    };
}

extern "C" fn deliver_chunk_on_main(ctx: *mut c_void) {
    // SAFETY: the `Box<ChunkDelivery>` leaked in `read_on_background`, run once on the main thread.
    let delivery = unsafe { Box::from_raw(ctx.cast::<ChunkDelivery>()) };
    let ChunkDelivery {
        task,
        stream,
        chunk,
    } = *delivery;
    let ptr = task_ptr(&task);
    if !task_is_live(ptr) {
        return; // stopped: drop the stream, read nothing more
    }
    match chunk {
        Ok(Some(bytes)) => {
            let mut ok = false;
            guarded(|| {
                // SAFETY: `task`/`ptr` is verified live and unstopped, and executes on the main thread.
                unsafe { send_data(ptr, &bytes) };
                ok = true;
            });
            drop(bytes);
            if ok {
                schedule_read(task, stream);
            } else {
                // SAFETY: `task`/`ptr` is verified live and unstopped, and executes on the main thread.
                finish_task(ptr, || unsafe { fail_task(ptr) });
            }
        }
        // SAFETY: `task`/`ptr` is verified live and unstopped, and executes on the main thread.
        Ok(None) => finish_task(ptr, || unsafe {
            let _: () = msg_send![ptr, didFinish];
        }),
        // SAFETY: `task`/`ptr` is verified live and unstopped, and executes on the main thread.
        Err(_) => finish_task(ptr, || unsafe { fail_task(ptr) }),
    }
}

/// Sends the response head; false when WebKit's response could not be made.
///
/// # Safety
/// `task` is a live, unstopped `WKURLSchemeTask`; main thread.
// SAFETY: Caller must invoke on the main thread with a live, unstopped `WKURLSchemeTask` pointer.
unsafe fn send_response_head(
    task: *mut AnyObject,
    status: u16,
    header_fields: &[(String, String)],
) -> bool {
    // SAFETY: Objective-C argument pointer is provided live by WebKit for the duration of this main-thread delegate callback.
    unsafe {
        let request: *mut AnyObject = msg_send![task, request];
        if request.is_null() {
            return false;
        }
        let url: *mut AnyObject = msg_send![request, URL];
        if url.is_null() {
            return false;
        }
        let headers: Retained<AnyObject> = msg_send![class!(NSMutableDictionary), new];
        for (k, v) in header_fields {
            let _: () = msg_send![&*headers, setObject: &*ns_string(v), forKey: &*ns_string(k)];
        }
        let response: Allocated<AnyObject> = msg_send![class!(NSHTTPURLResponse), alloc];
        let response: Option<Retained<AnyObject>> = msg_send![
            response,
            initWithURL: url,
            statusCode: status as isize,
            HTTPVersion: &*ns_string("HTTP/1.1"),
            headerFields: &*headers
        ];
        let Some(response) = response else {
            return false;
        };
        let _: () = msg_send![task, didReceiveResponse: &*response];
        true
    }
}

/// Hands one chunk (at most [`policy::OPEN_RANGE_CHUNK`]) to WebKit.
///
/// # Safety
/// `task` is a live, unstopped `WKURLSchemeTask` whose head was sent; main thread.
// SAFETY: Caller must invoke on the main thread with a live, unstopped `WKURLSchemeTask` whose head was already sent.
unsafe fn send_data(task: *mut AnyObject, bytes: &[u8]) {
    if bytes.is_empty() {
        return;
    }
    // SAFETY: `task` is a live, unstopped `WKURLSchemeTask` on the main thread; Foundation arguments are valid.
    unsafe {
        let data: *mut AnyObject = msg_send![class!(NSData), dataWithBytes: bytes.as_ptr().cast::<c_void>(), length: bytes.len()];
        let _: () = msg_send![task, didReceiveData: data];
    }
}

/// Refuses a request: the page sees a network error.
///
/// # Safety
/// `task` is a live, unstopped `WKURLSchemeTask`; main thread.
// SAFETY: Caller must invoke on the main thread with a live, unstopped `WKURLSchemeTask` pointer.
unsafe fn fail_task(task: *mut AnyObject) {
    // SAFETY: `task` is a live, unstopped `WKURLSchemeTask` on the main thread; Foundation arguments are valid.
    unsafe {
        let error: *mut AnyObject = msg_send![
            class!(NSError),
            errorWithDomain: &*ns_string("NSURLErrorDomain"),
            code: URL_ERROR_FILE_DOES_NOT_EXIST,
            userInfo: ptr::null::<AnyObject>()
        ];
        let _: () = msg_send![task, didFailWithError: error];
    }
}
