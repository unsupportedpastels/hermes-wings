//! User script injection, bridge handler registration, and async JS evaluation.

use std::ffi::c_void;
use std::ptr;
use std::rc::{Rc, Weak};

use super::Shared;
use super::adapter::{
    EXTERNAL_HANDLER, HANDOFF_WORLD, MAX_BRIDGE_PAYLOAD_BYTES, decode_bridge_bytes,
    is_portal_bridge_handler,
};
use super::ffi::{
    GError, INJECT_ALL_FRAMES, INJECT_AT_DOCUMENT_START, INJECT_TOP_FRAME, OpaquePtr, WebKitApi,
    connect_signal, cstr_to_string, guarded, take_gstring, to_cstring,
};
use super::handlers::{BridgeSignalCtx, on_bridge_message};
use crate::policy;

/// Completion callback passed to `WebViewBackend::evaluate_script`.
pub(super) type EvalDone = Box<dyn FnOnce(Result<String, String>)>;

/// Script-message handlers actually registered on `WebKitUserContentManager`.
pub(super) struct RegisteredHandlers {
    pub(super) external: bool,
    pub(super) bridge: Vec<String>,
}

fn escape_js_json_str(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '<' => out.push_str("\\u003c"),
            '>' => out.push_str("\\u003e"),
            '&' => out.push_str("\\u0026"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            _ => out.push(ch),
        }
    }
    out
}

/// Builds a top-frame-only `AtDocumentStart` script that wraps each registered main-world bridge
/// handler's `postMessage` to prepend the per-view 256-bit hex capability `token`.
///
/// Because `WebKitGTK` 4.1's `script-message-received` signal omits the sender `WebKitFrame`,
/// subframes (including sandboxed `srcdoc`, `data:`, `blob:`, and same-URL `sandbox="allow-scripts"`
/// frames) never receive this `INJECT_TOP_FRAME` script and cannot read the closed-over token.
pub(super) fn build_bridge_frame_guard_script(
    bridge_handlers: &[String],
    token: &str,
    is_portal: bool,
) -> Option<String> {
    if bridge_handlers.is_empty()
        || token.is_empty()
        || !token.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return None;
    }
    let entries: Vec<(&str, bool)> = bridge_handlers
        .iter()
        .map(|h| (h.as_str(), is_portal || is_portal_bridge_handler(h)))
        .collect();
    let entries_json = escape_js_json_str(&serde_json::to_string(&entries).ok()?);
    let max_len = MAX_BRIDGE_PAYLOAD_BYTES;
    Some(format!(
        r#"(function(){{"use strict";try{{if(typeof window!=="object"||window===null||window!==window.top)return;var origin=typeof window.origin==="string"?window.origin:"";var isLoopback=/^http:\/\/(?:127\.0\.0\.1|localhost):\d+$/.test(origin);var prefix="{token}:";var wk=window.webkit;var mh=wk&&wk.messageHandlers;if(!mh)return;
// WebKit can reclaim these JS wrappers between document start and the
// first request, losing the guarded methods. Keep them for this document.
Object.defineProperty(window,Symbol(),{{value:Object.freeze([wk,mh])}});
var entries={entries_json};var bind=Function.prototype.bind;var defineProp=Object.defineProperty;var freeze=Object.freeze;var hasOwn=Object.prototype.hasOwnProperty;var fallback=null;for(var i=0;i<entries.length;i+=1){{var name=entries[i][0];if(entries[i][1]&&!isLoopback)continue;var h=mh[name];if(!h||typeof h.postMessage!=="function")continue;var orig=bind.call(h.postMessage,h);var post=(function(send){{return function(msg){{if(typeof msg!=="string"||msg.length>{max_len})return;return send(prefix+msg);}};}})(orig);var wrapped=freeze({{postMessage:post}});var ok=false;try{{defineProp(mh,name,{{value:wrapped,writable:false,configurable:false,enumerable:true}});ok=mh[name]===wrapped;}}catch(_){{}}if(!ok){{try{{defineProp(h,"postMessage",{{value:post,writable:false,configurable:false}});ok=h.postMessage===post;}}catch(_){{}}}}if(!ok){{if(!fallback)fallback={{}};fallback[name]=wrapped;}}}}if(fallback&&typeof Proxy==="function"){{var fb=freeze(fallback);var rget=Reflect.get;var proxyMh=new Proxy({{}},{{get:function(_,p){{if(hasOwn.call(fb,p))return fb[p];var v=rget(mh,p,mh);return typeof v==="function"?bind.call(v,mh):v;}},has:function(_,p){{return hasOwn.call(fb,p)||p in mh;}}}});var proxyWk=new Proxy({{}},{{get:function(_,p){{if(p==="messageHandlers")return proxyMh;var v=rget(wk,p,wk);return typeof v==="function"?bind.call(v,wk):v;}},has:function(_,p){{return p==="messageHandlers"||p in wk;}}}});defineProp(window,"webkit",{{value:proxyWk,writable:false,configurable:false,enumerable:true}});}}}}catch(_){{}}}})();"#,
    ))
}

/// Clears any pending exception on `val`'s `JSCContext`.
///
/// # Safety
/// `val` must be null or a live `JSCValue*` on the GTK main thread.
// SAFETY: Caller passes null or a live `JSCValue*` on the GTK main thread.
pub(super) unsafe fn clear_jsc_exception(api: &WebKitApi, val: OpaquePtr) {
    if val.is_null() {
        return;
    }
    // SAFETY: `val` is non-null; `jsc_value_get_context` returns a borrowed nullable `JSCContext*`.
    unsafe {
        let ctx = (api.jsc_value_get_context)(val);
        if !ctx.is_null() {
            (api.jsc_context_clear_exception)(ctx);
        }
    }
}

/// Reads a JS string bridge payload via `jsc_value_to_string_as_bytes` without truncating on
/// embedded NULs or copying strings larger than `max_bytes` into Rust memory.
///
/// # Safety
/// `val` must be null or a live `JSCValue*` on the GTK main thread.
// SAFETY: Caller passes null or a live `JSCValue*` on the GTK main thread.
pub(super) unsafe fn read_jsc_bridge_string(
    api: &WebKitApi,
    val: OpaquePtr,
    max_bytes: usize,
) -> Option<String> {
    if val.is_null() || max_bytes == 0 {
        return None;
    }
    // SAFETY: `val` is non-null and live on the GTK main thread.
    unsafe {
        if (api.jsc_value_is_string)(val) == 0 {
            return None;
        }
        // Every UTF-16 code unit encodes to at least 1 UTF-8 byte; reject oversized or empty
        // strings before calling `jsc_value_to_string_as_bytes`.
        let len_prop = (api.jsc_value_object_get_property)(val, c"length".as_ptr());
        let utf16_len = if !len_prop.is_null() && (api.jsc_value_is_number)(len_prop) != 0 {
            Some((api.jsc_value_to_double)(len_prop))
        } else {
            None
        };
        if !len_prop.is_null() {
            (api.g_object_unref)(len_prop);
        }
        clear_jsc_exception(api, val);
        let max_f64 = f64::from(u32::try_from(max_bytes).unwrap_or(u32::MAX));
        let utf16_len = utf16_len?;
        if !utf16_len.is_finite() || utf16_len <= 0.0 || utf16_len > max_f64 {
            return None;
        }
        let gbytes = (api.jsc_value_to_string_as_bytes)(val);
        if gbytes.is_null() {
            clear_jsc_exception(api, val);
            return None;
        }
        let mut byte_len: usize = 0;
        let data = (api.g_bytes_get_data)(gbytes, &mut byte_len);
        let out = if data.is_null() || byte_len == 0 || byte_len > max_bytes {
            None
        } else {
            let slice = std::slice::from_raw_parts(data.cast::<u8>(), byte_len);
            decode_bridge_bytes(slice, max_bytes)
        };
        (api.g_bytes_unref)(gbytes);
        clear_jsc_exception(api, val);
        out
    }
}

/// Reads a `JSCValue*` string via `jsc_value_to_string_as_bytes`, preserving embedded NULs.
///
/// # Safety
/// `val` must be null or a live `JSCValue*` on the GTK main thread.
// SAFETY: Caller passes null or a live `JSCValue*` on the GTK main thread.
pub(super) unsafe fn read_jsc_string_lossy(api: &WebKitApi, val: OpaquePtr) -> String {
    if val.is_null() {
        return String::new();
    }
    // SAFETY: `val` is non-null; `jsc_value_to_string_as_bytes` returns null or a caller-owned `GBytes*`.
    unsafe {
        let gbytes = (api.jsc_value_to_string_as_bytes)(val);
        if gbytes.is_null() {
            clear_jsc_exception(api, val);
            return String::new();
        }
        let mut byte_len: usize = 0;
        let data = (api.g_bytes_get_data)(gbytes, &mut byte_len);
        let out = if data.is_null() || byte_len == 0 {
            String::new()
        } else {
            let slice = std::slice::from_raw_parts(data.cast::<u8>(), byte_len);
            String::from_utf8_lossy(slice).into_owned()
        };
        (api.g_bytes_unref)(gbytes);
        clear_jsc_exception(api, val);
        out
    }
}

/// Registers the isolated-world `hermesExternal` handler, main-world bridge handlers,
/// and document-start user scripts on `ucm`.
///
/// # Safety
/// `ucm` must be a live `WebKitUserContentManager*` on the GTK main thread.
// SAFETY: Caller passes a live `WebKitUserContentManager*` on the GTK main thread.
pub(super) unsafe fn install_scripts_and_handlers(
    api: &WebKitApi,
    ucm: OpaquePtr,
    shared: &Rc<Shared>,
    external_signal_connected: bool,
    bridge_handlers: &[String],
    user_scripts: &[String],
) -> RegisteredHandlers {
    let mut external_registered = false;
    if external_signal_connected
        && let (Ok(ext_c), Ok(world_c)) = (to_cstring(EXTERNAL_HANDLER), to_cstring(HANDOFF_WORLD))
    {
        // SAFETY: Registers `hermesExternal` strictly in the isolated handoff world after
        // confirming its `script-message-received` signal is connected.
        let ok = unsafe {
            (api.webkit_user_content_manager_register_script_message_handler_in_world)(
                ucm,
                ext_c.as_ptr(),
                world_c.as_ptr(),
            ) != 0
        };
        if ok {
            external_registered = true;
            if let Ok(src_c) = to_cstring(policy::BLANK_LINK_HANDOFF_SCRIPT) {
                // SAFETY: Injects `_blank` handoff script in `HANDOFF_WORLD`, top frame only.
                unsafe {
                    let script = (api.webkit_user_script_new_for_world)(
                        src_c.as_ptr(),
                        INJECT_TOP_FRAME,
                        INJECT_AT_DOCUMENT_START,
                        world_c.as_ptr(),
                        ptr::null(),
                        ptr::null(),
                    );
                    if !script.is_null() {
                        (api.webkit_user_content_manager_add_script)(ucm, script);
                        (api.webkit_user_script_unref)(script);
                    }
                }
            }
        }
    }

    let mut registered_bridge = Vec::new();
    for handler in bridge_handlers {
        let Ok(name_c) = to_cstring(handler) else {
            continue;
        };
        let sig = format!("script-message-received::{handler}");
        let ctx = BridgeSignalCtx {
            weak: Rc::downgrade(shared),
            handler: handler.clone(),
        };
        // SAFETY: Connects `script-message-received::<name>` before registering the handler.
        let Some(id) = (unsafe {
            connect_signal(
                api,
                ucm,
                &sig,
                on_bridge_message as *const () as OpaquePtr,
                ctx,
            )
        }) else {
            continue;
        };
        shared.signals.borrow_mut().push((ucm, id));
        // SAFETY: Registers the main-world handler only after `connect_signal` succeeded.
        let ok = unsafe {
            (api.webkit_user_content_manager_register_script_message_handler)(ucm, name_c.as_ptr())
                != 0
        };
        if ok {
            registered_bridge.push(handler.clone());
        }
    }

    let add_default_world_script = |source: &str, frames: i32| {
        if let Ok(src_c) = to_cstring(source) {
            // SAFETY: `ucm` is live; `webkit_user_content_manager_add_script` refs `script`.
            unsafe {
                let script = (api.webkit_user_script_new)(
                    src_c.as_ptr(),
                    frames,
                    INJECT_AT_DOCUMENT_START,
                    ptr::null(),
                    ptr::null(),
                );
                if !script.is_null() {
                    (api.webkit_user_content_manager_add_script)(ucm, script);
                    (api.webkit_user_script_unref)(script);
                }
            }
        }
    };

    let portal = shared.is_portal && !shared.is_inline_preview;
    if portal {
        add_default_world_script(&policy::portal_permission_deny_script(), INJECT_TOP_FRAME);
    }
    add_default_world_script(&policy::permission_deny_script(), INJECT_ALL_FRAMES);
    add_default_world_script(
        if portal {
            policy::PORTAL_SUBFRAME_PRINT_GUARD_SCRIPT
        } else {
            policy::PRINT_GUARD_SCRIPT
        },
        INJECT_ALL_FRAMES,
    );
    if let Some(guard_script) =
        build_bridge_frame_guard_script(&registered_bridge, &shared.bridge_token, shared.is_portal)
    {
        add_default_world_script(&guard_script, INJECT_TOP_FRAME);
    }
    for script in user_scripts {
        add_default_world_script(script, INJECT_TOP_FRAME);
    }
    RegisteredHandlers {
        external: external_registered,
        bridge: registered_bridge,
    }
}

/// Starts `webkit_web_view_evaluate_javascript` with an explicit byte length and cancellable.
pub(super) fn evaluate_javascript(
    shared: &Rc<Shared>,
    cancellable: OpaquePtr,
    script: &str,
    done: EvalDone,
) {
    let webview = shared.live_webview();
    if webview.is_null() {
        done(Err("webview closed".to_owned()));
        return;
    }
    let Ok(len) = isize::try_from(script.len()) else {
        done(Err("script exceeds maximum length".to_owned()));
        return;
    };
    let ctx = Box::into_raw(Box::new(EvalCtx {
        api: shared.api,
        weak: Rc::downgrade(shared),
        done: Some(done),
    }))
    .cast::<c_void>();
    // SAFETY: `webview` is live, `script` is passed with explicit byte length (no NUL copy),
    // and `on_eval_finish` always runs once to reclaim `ctx`.
    unsafe {
        (shared.api.webkit_web_view_evaluate_javascript)(
            webview,
            script.as_ptr().cast(),
            len,
            ptr::null(),
            ptr::null(),
            cancellable,
            on_eval_finish,
            ctx,
        );
    }
}

struct EvalCtx {
    api: &'static WebKitApi,
    weak: Weak<Shared>,
    done: Option<EvalDone>,
}

extern "C" fn on_eval_finish(source: OpaquePtr, result: OpaquePtr, user_data: OpaquePtr) {
    if user_data.is_null() {
        return;
    }
    // SAFETY: `user_data` was created with `Box::into_raw` in `evaluate_javascript` and runs once.
    let mut ctx = unsafe { Box::from_raw(user_data.cast::<EvalCtx>()) };
    guarded((), || {
        let Some(done) = ctx.done.take() else {
            return;
        };
        let alive = ctx.weak.upgrade().is_some_and(|s| s.alive.get());
        if source.is_null() || result.is_null() {
            done(Err(if alive {
                "evaluate_javascript returned null source or result".to_owned()
            } else {
                "webview closed".to_owned()
            }));
            return;
        }
        let api = ctx.api;
        let finish = api.webkit_web_view_evaluate_javascript_finish;
        let mut err: *mut GError = ptr::null_mut();
        // SAFETY: `source` is the live `WebKitWebView*` and `result` is the `GAsyncResult*`.
        let val = unsafe { finish(source, result, &mut err) };
        if !err.is_null() {
            // SAFETY: `err` is non-null and owned by this callback; freed once below.
            let msg = unsafe {
                let text = cstr_to_string((*err).message);
                (api.g_error_free)(err);
                text
            };
            done(Err(if alive {
                msg
            } else {
                "webview closed".to_owned()
            }));
            return;
        }
        if val.is_null() {
            done(if alive {
                Ok(String::new())
            } else {
                Err("webview closed".to_owned())
            });
            return;
        }
        // SAFETY: `val` is a transfer-full `JSCValue*` freed via `g_object_unref` below.
        let outcome = unsafe {
            let jsc_ctx = (api.jsc_value_get_context)(val);
            let exc = if jsc_ctx.is_null() {
                ptr::null_mut()
            } else {
                (api.jsc_context_get_exception)(jsc_ctx)
            };
            let res = if !exc.is_null() {
                let msg = cstr_to_string((api.jsc_exception_get_message)(exc));
                (api.jsc_context_clear_exception)(jsc_ctx);
                Err(msg)
            } else if (api.jsc_value_is_undefined)(val) != 0 || (api.jsc_value_is_null)(val) != 0 {
                Ok(String::new())
            } else if (api.jsc_value_is_string)(val) != 0 {
                Ok(read_jsc_string_lossy(api, val))
            } else {
                let json = (api.jsc_value_to_json)(val, 0);
                if json.is_null() {
                    clear_jsc_exception(api, val);
                    Ok(read_jsc_string_lossy(api, val))
                } else {
                    Ok(take_gstring(api, json))
                }
            };
            (api.g_object_unref)(val);
            res
        };
        if alive {
            done(outcome);
        } else {
            done(Err("webview closed".to_owned()));
        }
    });
}
