//! Helpers for `guest.clipboard` `saveImage`, `guest.dialog` `saveGatewayFile` /
//! `saveImageFromUrl`, and `themes.{search,fetch}Marketplace`.
//!
//! Gateway reads use `HttpProxyClient::forward_async_with_limit` capped at
//! [`MAX_SAVE_BYTES`] (`wings_protocol::http_proxy::MAX_DOWNLOAD_BODY_BYTES`, 25 MiB).
//! Marketplace endpoints and external `https://` image downloads delegate all outbound
//! HTTP, SSRF validation, and `.vsix` ZIP extraction to `wings_protocol::marketplace`.
#[path = "bridge_ops_clip_prune.rs"]
mod clip_prune;
#[cfg(unix)]
use super::bridge_ops_logs::open_nofollow_nonblock;
pub(crate) use super::bridge_ops_logs::{is_invalid_file_tail, is_real_dir, open_regular_readonly};
use super::bridge_ops_oauth::oauth_denied as os_denied;
use crate::live_bridge::{HostOpReplyTarget, deliver_host_op_reply, parse_save_prompt_target};
use crate::{live_bridge::run_off_thread, live_rest::shared_runtime};
use crate::{
    runtime::sanitize_error_message, upstream::SharedHttpProxy, workspace::WingsWorkspace,
};
use gpui::{ClipboardEntry, ClipboardItem, Context, ImageFormat, Window};
use serde_json::{Value, json};
use std::collections::hash_map::RandomState;
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{self, ErrorKind, Write};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::sync::atomic::{AtomicU64, Ordering};
use std::{hash::BuildHasher, path::Path, path::PathBuf, time::SystemTime};
use wings_protocol::http_proxy::{
    HttpProxyClient, MAX_DOWNLOAD_BODY_BYTES, ProxyRequest, validate_api_path,
};
use wings_protocol::marketplace::{
    FetchedImage, fetch_image_async, fetch_marketplace_themes_async, search_marketplace_async,
    validate_public_https_url,
};
pub use wings_protocol::marketplace::{
    MARKETPLACE_GALLERY_URL, MARKETPLACE_VSIX_ASSET_TYPE, build_marketplace_resolve_body,
    build_marketplace_search_body, parse_marketplace_extension_asset,
    parse_marketplace_search_response, parse_marketplace_theme_manifest, validate_marketplace_id,
};
/// Maximum decoded or written size for saved clipboard/downloaded files (25 MiB).
pub const MAX_SAVE_BYTES: usize = MAX_DOWNLOAD_BODY_BYTES;
pub(crate) const CLIPBOARD_DENIED_ERR: &str =
    "Clipboard image access is disabled while OS integration is denied.";
const DIALOG_DENIED_ERR: &str = "File save is disabled while OS integration is denied.";
const MKT_DENIED_ERR: &str = "Theme marketplace access is disabled while OS integration is denied.";
const NO_GW_CONN: &str = "No active gateway connection.";
const STALE_GW_CONN: &str = "Gateway connection changed before saving.";
const BAD_GW_PATH: &str = "Gateway path must start with /api/ and contain no traversal.";
const BAD_B64: &str = "Invalid base64 image payload.";
const NO_CLIP_IMG: &str = "No image in clipboard";
const TOO_BIG: &str = "File exceeds the 25 MiB size limit.";
const NOT_DIR: &str = "Target directory is not a regular directory.";
const BAD_FMT: &str = "Unsupported clipboard image format.";
static FILE_SEQ: AtomicU64 = AtomicU64::new(1);
enum SaveSource {
    Inline(Vec<u8>),
    Gateway(Box<ProxyRequest>),
    External(String),
}
struct SaveJob(bool, PathBuf, String, SaveSource);
fn ok_or(cond: bool, msg: &'static str) -> Result<(), &'static str> {
    cond.then_some(()).ok_or(msg)
}
fn err_val(m: &str) -> Value {
    json!({ "ok": false, "error": m })
}
pub(crate) fn has_ctrl(s: &str) -> bool {
    s.bytes().any(|b| b < 0x20 || b == 0x7f) || s.chars().any(char::is_control)
}
fn opt_str<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k)?.as_str().map(str::trim).filter(|s| !s.is_empty())
}
fn ci_strip<'a>(s: &'a str, p: &str) -> Option<&'a str> {
    s.get(..p.len())?
        .eq_ignore_ascii_case(p)
        .then(|| &s[p.len()..])
}
fn save_err(gw: bool, m: &str) -> Value {
    if gw {
        json!({"ok":false,"saved":false,"canceled":false,"error":m})
    } else {
        err_val(m)
    }
}
fn save_cancel(gw: bool, ok: bool) -> Value {
    if gw {
        json!({"ok":ok,"saved":false,"canceled":true})
    } else {
        json!({"ok":false,"canceled":true})
    }
}
fn active_proxy(p: &SharedHttpProxy) -> Option<HttpProxyClient> {
    p.read().unwrap_or_else(|e| e.into_inner()).clone()
}
pub(crate) fn network_denied() -> bool {
    os_denied() || cfg!(test)
}
pub(crate) fn run_proto<F, T>(fut: F) -> Result<T, String>
where
    F: std::future::Future<Output = Result<T, wings_protocol::marketplace::MarketplaceError>>
        + Send
        + 'static,
    T: Send + 'static,
{
    let rt = shared_runtime().ok_or_else(|| "Background runtime unavailable.".to_owned())?;
    let res = if tokio::runtime::Handle::try_current().is_ok() {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        rt.spawn(async move {
            let _ = tx.send(fut.await);
        });
        rx.recv()
            .map_err(|_| "Background runtime worker exited.".to_owned())?
    } else {
        rt.block_on(fut)
    };
    res.map_err(|e| e.to_string())
}
/// Dispatches `themes.searchMarketplace` and `themes.fetchMarketplace`.
pub(super) fn handle(method: &str, args: &[Value]) -> Value {
    if os_denied() {
        return err_val(MKT_DENIED_ERR);
    }
    let arg = args.first().and_then(Value::as_str).unwrap_or("");
    let res = match method {
        "themes.searchMarketplace" => {
            if network_denied() {
                Err(MKT_DENIED_ERR.into())
            } else {
                run_proto(search_marketplace_async(arg.to_owned(), 20)).map(Value::Array)
            }
        }
        "themes.fetchMarketplace" => match validate_marketplace_id(arg) {
            Some(id) if !network_denied() => run_proto(fetch_marketplace_themes_async(id.into())),
            Some(_) => Err(MKT_DENIED_ERR.into()),
            None => Err("Expected a Marketplace id like \"publisher.extension\".".into()),
        },
        _ => Err("unsupported_in_native_embed".into()),
    };
    res.unwrap_or_else(|e| err_val(&sanitize_error_message(&e, &[])))
}
type Ws = WingsWorkspace;
type WsCx<'a> = Context<'a, Ws>;
type Tgt = Option<HostOpReplyTarget>;
/// Handles `guest.clipboard` `saveImage`, replying synchronously on error/denial.
pub(crate) fn spawn_save_clipboard_image(
    ws: &Ws,
    id: &str,
    target: Tgt,
    w: &mut Window,
    cx: &mut WsCx<'_>,
) {
    let res = if os_denied() {
        Err(CLIPBOARD_DENIED_ERR)
    } else {
        clip_prune::take_rate_limited_image(|| cx.read_from_clipboard())
    };
    let (ext, bytes) = match res {
        Ok(p) => p,
        Err(m) => {
            deliver_host_op_reply(&ws.secondary, target, id, err_val(m), cx);
            return;
        }
    };
    let req_id = id.to_owned();
    cx.spawn_in(w, async move |weak, cx| {
        let r = run_off_thread("wings-save-clip", move || {
            clip_prune::write_clipboard_image(ext, &bytes)
        })
        .await;
        let r = r.unwrap_or_else(|| err_val("Could not save clipboard image."));
        let _ = weak.update_in(cx, |t, _, cx| {
            deliver_host_op_reply(&t.secondary, target, &req_id, r, cx)
        });
    })
    .detach();
}
type OptCli = Result<Option<HttpProxyClient>, Value>;
fn resolve_save_client(j: &SaveJob, exp: u64, cur: u64, on: bool, p: &SharedHttpProxy) -> OptCli {
    let SaveSource::Gateway(_) = j.3 else {
        return Ok(None);
    };
    let e = |m| save_err(j.0, m);
    ok_or(exp == cur, STALE_GW_CONN).map_err(e)?;
    ok_or(on, NO_GW_CONN).map_err(e)?;
    active_proxy(p).map(Some).ok_or_else(|| e(NO_GW_CONN))
}
fn fetch_external_image(url: &str) -> Result<FetchedImage, String> {
    if network_denied() {
        return Err(DIALOG_DENIED_ERR.to_owned());
    }
    run_proto(fetch_image_async(url.to_owned()))
}
fn resolve_external_image_job(
    mut job: SaveJob,
    fetch: impl FnOnce(&str) -> Result<FetchedImage, String>,
) -> Result<SaveJob, Value> {
    if !job.2.contains('.')
        && let SaveSource::External(ref url) = job.3
    {
        let img = fetch(url).map_err(|e| save_err(job.0, &sanitize_error_message(&e, &[])))?;
        job.2 = format!("{}.{}", job.2, img.kind.ext());
        job.3 = SaveSource::Inline(img.bytes);
    }
    Ok(job)
}
/// Handles `guest.dialog` `saveGatewayFile` and `saveImageFromUrl`.
pub(crate) fn spawn_save_remote(
    ws: &Ws,
    id: &str,
    is_gw: bool,
    opts: &Value,
    target: Tgt,
    w: &mut Window,
    cx: &mut WsCx<'_>,
) {
    let conn_gen = ws.live.connection_generation;
    let proxy = ws.secondary.upstream().shared_client();
    let job = match prepare_save_job(is_gw, opts, &proxy) {
        Ok(j) if !matches!(j.3, SaveSource::Gateway(_)) || ws.is_live_online(cx) => j,
        res => {
            let r = res.err().unwrap_or_else(|| save_err(is_gw, NO_GW_CONN));
            deliver_host_op_reply(&ws.secondary, target, id, r, cx);
            return;
        }
    };
    let probe = !job.2.contains('.') && matches!(job.3, SaveSource::External(_));
    let (req_id, immediate) = (
        id.to_owned(),
        (!probe).then(|| cx.prompt_for_new_path(&job.1, Some(&job.2))),
    );
    cx.spawn_in(w, async move |weak, cx| {
        let (job, rx) = match immediate {
            Some(rx) => (job, rx),
            None => {
                let res = run_off_thread("wings-fetch-image", move || {
                    resolve_external_image_job(job, fetch_external_image)
                })
                .await
                .unwrap_or_else(|| Err(save_err(is_gw, "Could not fetch image.")));
                let job = match res {
                    Ok(j) => j,
                    Err(e) => {
                        let _ = weak.update_in(cx, |t, _, cx| {
                            deliver_host_op_reply(&t.secondary, target, &req_id, e, cx)
                        });
                        return;
                    }
                };
                match weak.update_in(cx, |_, _, cx| cx.prompt_for_new_path(&job.1, Some(&job.2))) {
                    Ok(rx) => (job, rx),
                    Err(_) => return,
                }
            }
        };
        let r = match rx.await {
            Ok(Ok(Some(d))) => {
                let res = weak.update_in(cx, |t, _, cx| {
                    let p = t.secondary.upstream().shared_client();
                    let (g, on) = (t.live.connection_generation, t.is_live_online(cx));
                    resolve_save_client(&job, conn_gen, g, on, &p)
                });
                match res {
                    Ok(Ok(c)) => {
                        run_off_thread("wings-save-remote", move || job.execute(&d, c.as_ref()))
                            .await
                            .unwrap_or_else(|| save_err(is_gw, "Could not save file."))
                    }
                    Ok(Err(e)) => e,
                    Err(_) => return,
                }
            }
            Ok(Err(_)) => save_cancel(job.0, false),
            _ => save_cancel(job.0, true),
        };
        let _ = weak.update_in(cx, |t, _, cx| {
            deliver_host_op_reply(&t.secondary, target, &req_id, r, cx)
        });
    })
    .detach();
}
fn extract_clipboard_image(
    item: Option<ClipboardItem>,
) -> Result<(&'static str, Vec<u8>), &'static str> {
    let mut bad = false;
    for entry in item.ok_or(NO_CLIP_IMG)?.into_entries() {
        let ClipboardEntry::Image(img) = entry else {
            continue;
        };
        if img.bytes.is_empty() {
            continue;
        }
        let ext = match img.format {
            ImageFormat::Png => "png",
            ImageFormat::Jpeg => "jpg",
            ImageFormat::Webp => "webp",
            ImageFormat::Gif => "gif",
            ImageFormat::Bmp => "bmp",
            ImageFormat::Svg | ImageFormat::Tiff | ImageFormat::Ico | ImageFormat::Pnm => {
                bad = true;
                continue;
            }
        };
        ok_or(img.bytes.len() <= MAX_SAVE_BYTES, TOO_BIG)?;
        return Ok((ext, img.bytes));
    }
    Err(if bad { BAD_FMT } else { NO_CLIP_IMG })
}
pub(crate) fn ensure_private_dir(dir: &Path) -> Result<(), String> {
    let dir = dir.components().as_path();
    ok_or(dir.is_absolute(), "Target directory must be absolute.")?;
    if matches!(fs::symlink_metadata(dir), Err(e) if e.kind() == ErrorKind::NotFound) {
        let mut b = DirBuilder::new();
        b.recursive(true);
        #[cfg(unix)]
        b.mode(0o700);
        b.create(dir).map_err(|e| e.to_string())?;
    }
    ok_or(is_real_dir(dir), NOT_DIR).map_err(str::to_owned)
}
type OptS = Option<String>;
fn mk_get(p: String, q: OptS, prof: OptS, cid: OptS) -> Box<ProxyRequest> {
    let mut r = ProxyRequest::default();
    (r.method, r.path, r.query, r.profile, r.connection_id) = ("GET".into(), p, q, prof, cid);
    Box::new(r)
}
fn prepare_save_job(is_gw: bool, opts: &Value, proxy: &SharedHttpProxy) -> Result<SaveJob, Value> {
    if os_denied() {
        let mut v = save_cancel(is_gw, false);
        v["error"] = json!(DIALOG_DENIED_ERR);
        return Err(v);
    }
    let (mut dir, hinted) = parse_save_prompt_target(opts);
    if !dir.is_absolute() {
        dir = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    }
    let mk =
        |api: &str, ext: Option<&str>, fb: &str| pick_name(hinted.as_deref(), opts, api, ext, fb);
    let (source, name) = if !is_gw {
        prepare_image_source(opt_str(opts, "url").unwrap_or(""), proxy, mk)
            .map_err(|e| save_err(false, e))?
    } else {
        let raw = ["downloadPath", "path", "url"]
            .into_iter()
            .find_map(|k| opt_str(opts, k));
        let (path, q) =
            parse_gateway_api_target(raw.unwrap_or("")).map_err(|e| save_err(true, e))?;
        let prof = parse_scope(opts, "profile").map_err(|e| save_err(true, e))?;
        let cid = parse_scope(opts, "connectionId").map_err(|e| save_err(true, e))?;
        ok_or(active_proxy(proxy).is_some(), NO_GW_CONN).map_err(|e| save_err(true, e))?;
        let name = mk(&path, None, "download");
        (SaveSource::Gateway(mk_get(path, q, prof, cid)), name)
    };
    Ok(SaveJob(is_gw, dir, name, source))
}
fn prepare_image_source(
    raw: &str,
    proxy: &SharedHttpProxy,
    mk: impl Fn(&str, Option<&str>, &str) -> String,
) -> Result<(SaveSource, String), &'static str> {
    let t = raw.trim();
    ok_or(!t.is_empty(), "Missing image URL.")?;
    if ci_strip(t, "data:").is_some() {
        let (ext, b) = parse_data_image_url(t)?;
        let n = mk("", Some(ext), &format!("image.{ext}"));
        return Ok((SaveSource::Inline(b), n));
    }
    if t.starts_with("/api/") {
        let (p, q) = parse_gateway_api_target(t)?;
        ok_or(active_proxy(proxy).is_some(), NO_GW_CONN)?;
        let name = mk(&p, Some("png"), "image.png");
        return Ok((SaveSource::Gateway(mk_get(p, q, None, None)), name));
    }
    if ci_strip(t, "https://").is_some() {
        let url = validate_public_https_url(t).map_err(|e| e.static_message())?;
        let name = mk(url.path(), None, "image");
        return Ok((SaveSource::External(url.into()), name));
    }
    Err("Unsupported or disallowed image URL.")
}
impl SaveJob {
    fn execute(self, dest: &Path, client: Option<&HttpProxyClient>) -> Value {
        let write = |b: &[u8]| {
            ok_or(b.len() <= MAX_SAVE_BYTES, TOO_BIG)
                .map_err(str::to_owned)
                .and_then(|()| atomic_write_0600(dest, b).map_err(|e| e.to_string()))
        };
        let (secret, res) = match (&self.3, client) {
            (SaveSource::Inline(b), _) => ("", write(b)),
            (SaveSource::Gateway(q), Some(c)) => {
                let r = fetch_gw(self.0, c, q).and_then(|b| write(&b));
                (c.connection().token.as_str(), r)
            }
            (SaveSource::Gateway(_), None) => ("", Err(NO_GW_CONN.to_owned())),
            (SaveSource::External(u), _) => (
                "",
                fetch_external_image(u).and_then(|img| write(&img.bytes)),
            ),
        };
        save_result(self.0, dest, secret, res)
    }
}
fn fetch_gw(is_gw: bool, c: &HttpProxyClient, req: &ProxyRequest) -> Result<Vec<u8>, String> {
    let b = fetch_gateway_bytes(c, req)?;
    ok_or(is_gw || !b.is_empty(), "Gateway returned an empty image.")?;
    Ok(b)
}
fn save_result(is_gw: bool, dest: &Path, secret: &str, res: Result<(), String>) -> Value {
    let p = dest.to_string_lossy();
    match res {
        Ok(()) if is_gw => json!({"ok":true,"saved":true,"canceled":false,"path":p}),
        Ok(()) => json!({ "ok": true, "path": p }),
        Err(e) => save_err(is_gw, &sanitize_error_message(&e, &[secret])),
    }
}
fn fetch_gateway_bytes(client: &HttpProxyClient, req: &ProxyRequest) -> Result<Vec<u8>, String> {
    let rt = shared_runtime().ok_or_else(|| "Background runtime unavailable.".to_owned())?;
    let fut = client.forward_async_with_limit(req, MAX_SAVE_BYTES);
    let resp = rt.block_on(fut).map_err(|e| e.to_string())?;
    if !(200..=299).contains(&resp.status) {
        return Err(format!("Gateway returned HTTP {}.", resp.status));
    }
    ok_or(resp.body.len() <= MAX_SAVE_BYTES, TOO_BIG)?;
    Ok(resp.body)
}
/// Validates a relative `/api/` gateway target into `(path, optional_query)`.
pub fn parse_gateway_api_target(raw: &str) -> Result<(String, Option<String>), &'static str> {
    ok_or(!has_ctrl(raw), BAD_GW_PATH)?;
    let t = raw.trim();
    let len_ok = !t.is_empty() && t.len() <= 4096;
    ok_or(len_ok, "Gateway path is missing or too long.")?;
    ok_or(!t.contains([' ', '#']), BAD_GW_PATH)?;
    let (p, q) = match t.split_once('?') {
        Some((p, q)) => (p, (!q.is_empty()).then_some(q)),
        None => (t, None),
    };
    validate_api_path(p).map_err(|_| BAD_GW_PATH)?;
    let x_bad = |s: &str| matches!(s, "." | "..");
    let clean = p.len() > 5 && !p.contains("//") && !p.split('/').any(x_bad);
    ok_or(clean, BAD_GW_PATH)?;
    let lo = p.to_ascii_lowercase();
    let mut enc = "%2e|%2f|%5c|%00|%40|%0d|%0a|%25".split('|');
    let msg = "Gateway path contains forbidden percent-encoding.";
    ok_or(!enc.any(|k| lo.contains(k)), msg)?;
    ok_or(!q.is_some_and(|s| s.contains('\\')), BAD_GW_PATH)?;
    Ok((p.to_owned(), q.map(str::to_owned)))
}
/// Strictly parses a raster `data:image/{png,jpeg,jpg,webp,gif};base64,` URL.
pub fn parse_data_image_url(raw: &str) -> Result<(&'static str, Vec<u8>), &'static str> {
    parse_data_image_capped(raw, MAX_SAVE_BYTES)
}
fn parse_data_image_capped(raw: &str, cap: usize) -> Result<(&'static str, Vec<u8>), &'static str> {
    let stripped = ci_strip(raw.trim(), "data:").ok_or("Expected a data: URL.")?;
    let (hdr, payload) = stripped.split_once(',').ok_or("Malformed data: URL.")?;
    let ext = match hdr.to_ascii_lowercase().as_str() {
        "image/png;base64" => "png",
        "image/jpeg;base64" | "image/jpg;base64" => "jpg",
        "image/webp;base64" => "webp",
        "image/gif;base64" => "gif",
        _ => return Err("Unsupported data: image MIME type."),
    };
    let bs = payload.as_bytes();
    ok_or(!bs.is_empty(), "Image data is empty.")?;
    ok_or(bs.len().is_multiple_of(4), BAD_B64)?;
    let pad = usize::from(bs.ends_with(b"=")) + usize::from(bs.ends_with(b"=="));
    let len = (bs.len() / 4) * 3 - pad;
    ok_or(len > 0 && len <= cap, TOO_BIG)?;
    let val = |b| match b {
        b'A'..=b'Z' => Ok(b - b'A'),
        b'a'..=b'z' => Ok(b - b'a' + 26),
        b'0'..=b'9' => Ok(b - b'0' + 52),
        b'+' => Ok(62),
        b'/' => Ok(63),
        _ => Err(BAD_B64),
    };
    let (mut out, chunks) = (Vec::with_capacity(len), bs.as_chunks::<4>().0);
    for (i, c) in chunks.iter().enumerate() {
        let (a, b, cp, dp) = (val(c[0])?, val(c[1])?, c[2] == b'=', c[3] == b'=');
        let pad_ok = !(cp && !dp) && !((cp || dp) && i + 1 != chunks.len());
        ok_or(pad_ok, BAD_B64)?;
        let x = if cp { 0 } else { val(c[2])? };
        let y = if dp { 0 } else { val(c[3])? };
        let bits_ok = !(cp && (b & 0x0f) != 0) && !(dp && (x & 0x03) != 0);
        ok_or(bits_ok, "Invalid base64 padding bits.")?;
        out.push((a << 2) | (b >> 4));
        if !cp {
            out.push((b << 4) | (x >> 2));
        }
        if !dp {
            out.push((x << 6) | y);
        }
    }
    Ok((ext, out))
}
fn parse_scope(opts: &Value, key: &str) -> Result<Option<String>, &'static str> {
    let Some(raw) = opts.get(key).and_then(Value::as_str) else {
        return Ok(None);
    };
    let ok = raw.len() <= 256 && !has_ctrl(raw);
    ok_or(ok, "Invalid request scope header.")?;
    Ok((!raw.trim().is_empty()).then(|| raw.trim().to_owned()))
}
fn pick_name(hinted: Option<&str>, opts: &Value, api: &str, ext: Option<&str>, fb: &str) -> String {
    let clean = |r: &str| {
        let t = r.trim().rsplit(['/', '\\']).next()?.trim();
        let ok = !t.is_empty() && !matches!(t, "." | "..") && t.len() <= 200 && !has_ctrl(t);
        ok.then(|| t.to_owned())
    };
    let name = hinted
        .and_then(clean)
        .or_else(|| opt_str(opts, "path").and_then(clean))
        .or_else(|| api.rsplit('/').find(|s| !s.is_empty()).and_then(clean))
        .unwrap_or_else(|| fb.into());
    match ext {
        Some(e) if !name.contains('.') => format!("{name}.{e}"),
        _ => name,
    }
}
#[cfg(any(windows, test))]
pub(crate) fn replace_on_err(d: &Path, t: &Path, dst: &Path, e: io::Error) -> io::Result<()> {
    let ok = matches!(
        e.kind(),
        ErrorKind::AlreadyExists | ErrorKind::PermissionDenied
    );
    match ok.then(|| fs::symlink_metadata(dst)) {
        Some(Ok(m)) if is_real_dir(d) && m.file_type().is_file() => {
            fs::remove_file(dst).and_then(|()| fs::rename(t, dst))
        }
        Some(Ok(_)) => Err(io::Error::new(ErrorKind::InvalidInput, "not regular")),
        _ => Err(e),
    }
}
pub(crate) fn atomic_write_0600(dest: &Path, body: &[u8]) -> io::Result<()> {
    let inv = |m| io::Error::new(ErrorKind::InvalidInput, m);
    let bad = |p: &Path| fs::symlink_metadata(p).is_ok_and(|m| !m.file_type().is_file());
    let ok_p = dest.is_absolute() && !is_invalid_file_tail(dest);
    ok_or(ok_p, "destination path invalid").map_err(inv)?;
    ok_or(!bad(dest), "destination is not a regular file").map_err(inv)?;
    let Some(parent) = dest.parent().filter(|p| is_real_dir(p)) else {
        return Err(inv(NOT_DIR));
    };
    let tmp = write_unique_0600(parent, |t| format!(".hermes-download-{t}.part"), body)?;
    let ok = |p| is_real_dir(parent) && !bad(p);
    let res = ok_or(ok(dest), "destination is not a regular file")
        .map_err(inv)
        .and_then(|()| {
            #[cfg(windows)]
            return fs::rename(&tmp, dest).or_else(|e| replace_on_err(parent, &tmp, dest, e));
            #[cfg(not(windows))]
            fs::rename(&tmp, dest)
        });
    if res.is_ok() {
        crate::prefs::record_atomic_write(dest);
    }
    let _ = res.as_ref().inspect_err(|_| drop(fs::remove_file(&tmp)));
    res
}
fn write_unique_0600(
    dir: &Path,
    make: impl Fn(&str) -> String,
    body: &[u8],
) -> io::Result<PathBuf> {
    let pid = std::process::id();
    for _ in 0..8 {
        let seq = FILE_SEQ.fetch_add(1, Ordering::Relaxed);
        let hv = RandomState::new().hash_one((pid, seq, SystemTime::now())) as u32;
        let path = dir.join(make(&format!("{pid}-{seq}-{hv:08x}")));
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        opts.mode(0o600).custom_flags(open_nofollow_nonblock());
        let mut f = match opts.open(&path) {
            Ok(f) => f,
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        };
        #[cfg(unix)]
        let private = f.set_permissions(fs::Permissions::from_mode(0o600));
        #[cfg(not(unix))]
        let private: io::Result<()> = Ok(());
        let wrote = private.and_then(|()| f.write_all(body));
        let wrote = wrote.and_then(|()| f.sync_all());
        drop(f);
        let rm = |_: &io::Error| drop(fs::remove_file(&path));
        return wrote.map(|()| path.clone()).inspect_err(rm);
    }
    let msg = "could not allocate unique file name";
    Err(io::Error::new(ErrorKind::AlreadyExists, msg))
}
#[cfg(test)]
#[path = "bridge_ops_themes_tests.rs"]
mod bridge_ops_themes_tests;
#[cfg(test)]
mod tests {
    use super::clip_prune::write_clipboard_image_in;
    use super::*;
    use std::io::Read;
    use std::net::TcpListener;
    use std::sync::{Arc, RwLock};
    use {
        crate::install_test_guards, gpui::Image, wings_protocol::api::Connection,
        wings_protocol::http_proxy::MAX_PROXY_BODY_BYTES,
    };
    fn j(s: &str) -> Value {
        serde_json::from_str(s).unwrap()
    }
    #[test]
    fn gateway_path_and_data_image_validation() {
        assert_eq!(MAX_SAVE_BYTES, MAX_DOWNLOAD_BODY_BYTES);
        const { assert!(MAX_SAVE_BYTES > MAX_PROXY_BODY_BYTES) };
        let p = parse_gateway_api_target;
        assert_eq!(p("/api/files/r.pdf"), Ok(("/api/files/r.pdf".into(), None)));
        assert_eq!(p("/api/b?a=1"), Ok(("/api/b".into(), Some("a=1".into()))));
        assert_eq!(p("/api/a%20b.txt"), Ok(("/api/a%20b.txt".into(), None)));
        let bp = "|/api|/api/|/etc/passwd|api/a|/api/../x|/api/a/..|/api/./a|/api//a|/api/%2e%2e/x|/api/%2E%2E/x|/api/a%2fb|/api/%252e%252e/x|/api/a\\b|/api/a#f|/api/a?x=1#f|/api/a?x=1\\2|https://e/api/a|http://127.0.0.1:8/api/a|file:///etc/passwd|//e/api/a|javascript:alert(1)";
        let mut bad_p =
            bp.split('|')
                .chain(["/api/a\0b", "/api/a\nb", "/api/a b", "/api/a\n", "\0/api/a"]);
        assert!(bad_p.all(|b| p(b).is_err()));
        let d = parse_data_image_url;
        let png = d("data:image/png;base64,iVBORw0KGgo=");
        let jpg = d("data:image/jpg;base64,SGVsbG8=");
        assert_eq!(png, Ok(("png", b"\x89PNG\r\n\x1a\n".to_vec())));
        assert_eq!(d("DATA:IMAGE/JPEG;BASE64,AA=="), Ok(("jpg", vec![0])));
        assert_eq!(jpg, Ok(("jpg", b"Hello".to_vec())));
        assert_eq!(d("data:image/webp;base64,UklG").unwrap().0, "webp");
        assert_eq!(d("data:image/gif;base64,R0lG").unwrap().0, "gif");
        assert!(parse_data_image_capped("data:image/png;base64,SGVsbG8=", 5).is_ok());
        assert!(parse_data_image_capped("data:image/png;base64,SGVsbG8=", 4).is_err());
        let bd = "file:///a.png|https://e/a.png|data:image/svg+xml;base64,PHN2Zz4=|data:image/svg+xml,<svg/>|data:text/html;base64,PGI+|data:image/png,raw|data:image/png;base64,|data:image/png;base64,AAA|data:image/png;base64,A===|data:image/png;base64,====|data:image/png;base64,AB==|data:image/png;base64,AA=A|data:image/png;base64,AAB=|data:image/png;base64,AA==AAAA|data:image/png;base64,!!!!|data:image/png;base64";
        for b in bd.split('|').chain(["data:image/png;base64,AA\nAA"]) {
            assert!(d(b).is_err(), "{b:?}");
        }
        let emp: SharedHttpProxy = Arc::new(RwLock::new(None));
        let mk = |_: &str, _: Option<&str>, f: &str| f.to_owned();
        let cases = "file:///e=disallowed|http://127.0.0.1:9/a=disallowed|javascript:x=disallowed|/etc/passwd=disallowed|data:text/html;base64,PGI+=Unsupported|https://127.0.0.1/a.png=disallowed|https://localhost/a.png=disallowed|https://u:p@cdn.example/a.png=disallowed|https://cdn.example:8443/a.png=443";
        for (u, w) in cases.split('|').filter_map(|c| c.split_once('=')) {
            assert!(
                prepare_image_source(u, &emp, mk).err().unwrap().contains(w),
                "case {u:?}"
            );
        }
        let (ext_src, ext_name) =
            prepare_image_source("https://cdn.example/dir/pic.webp#v=1", &emp, |p, e, f| {
                pick_name(None, &json!({}), p, e, f)
            })
            .unwrap();
        assert!(
            matches!(ext_src, SaveSource::External(ref u) if u == "https://cdn.example/dir/pic.webp")
        );
        assert_eq!(ext_name, "pic.webp");
    }
    #[test]
    fn clipboard_image_atomic_write_and_proxy_fetch() {
        let (ex, aw) = (extract_clipboard_image, atomic_write_0600);
        let wc = write_clipboard_image_in;
        let ci = |f, b: &[u8]| Some(ClipboardItem::new_image(&Image::from_bytes(f, b.to_vec())));
        assert_eq!(ex(None).unwrap_err(), NO_CLIP_IMG);
        let txt = Some(ClipboardItem::new_string("hi".into()));
        assert_eq!(ex(txt).unwrap_err(), NO_CLIP_IMG);
        assert!(ex(ci(ImageFormat::Svg, b"<svg/>")).is_err());
        let (ext, bytes) = ex(ci(ImageFormat::Png, b"\x89PNG")).unwrap();
        let seq = FILE_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("wings-th-{}-{seq}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let saved = wc(&dir, ext, &bytes).unwrap();
        let dest = dir.join("out.bin");
        assert!(fs::read(&saved).unwrap() == b"\x89PNG");
        assert!(wc(&dir, "svg", b"x").is_err() && wc(&dir, "png", b"").is_err());
        aw(&dest, b"v1").and_then(|()| aw(&dest, b"v2")).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"v2");
        let s = format!("{}/sub/", dir.display());
        let (dd, dn) = (dest.join("."), dir.join("n").join("."));
        let inv = |p: &Path| aw(p, b"x").unwrap_err().kind() == ErrorKind::InvalidInput;
        assert!(inv("rel.bin".as_ref()) && inv(&dir) && inv(s.as_ref()) && inv(&dd) && inv(&dn));
        assert!(fs::read(&dest).unwrap() == b"v2" && !dir.join("n").exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink as sl;
            let md = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert!(md(&saved) == 0o600 && md(&dest) == 0o600);
            let p = |n| dir.join(n);
            let (tgt, lk, dlk, ld, ldt, dl) = (p("s"), p("lk"), p("dlk"), p("ld"), p("m"), p("d"));
            let (lds, dls) = (format!("{}/", ld.display()), format!("{}/", dl.display()));
            fs::write(&tgt, b"keep").unwrap();
            for (a, b) in [(&tgt, &lk), (&p("missing"), &dlk), (&dir, &ld), (&ldt, &dl)] {
                sl(a, b).unwrap();
            }
            let dot = ld.join(".").join("e.bin");
            assert!(aw(&lk, b"p").is_err() && fs::read(&tgt).unwrap() == b"keep");
            assert!(aw(&dlk, b"p").is_err() && aw(&ld.join("e.bin"), b"p").is_err());
            assert!(aw(&dot, b"p").is_err() && wc(&ld, "png", b"x").is_err());
            assert!(wc(Path::new(&lds), "png", b"x").is_err());
            assert!(ensure_private_dir(Path::new(&dls)).is_err() && !ldt.exists());
        }
        let rd = |d: &Path| {
            fs::read_dir(d)
                .unwrap()
                .any(|e| e.unwrap().file_name().to_string_lossy().ends_with(".part"))
        };
        let tok = ["opaque", "gw", "tok", "9876"].join("-");
        let r = save_result(true, &dest, &tok, Err(format!("boom {tok}")));
        let em = r["error"].as_str().unwrap();
        assert!(em.contains("[redacted]") && !em.contains(&tok) && !rd(&dir));
        let ln = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut conn = Connection::default();
        (conn.url, conn.token) = (format!("http://{}", ln.local_addr().unwrap()), "t".into());
        let big_len = MAX_PROXY_BODY_BYTES + 1;
        let srv = std::thread::spawn(move || {
            let mut big = vec![b'B'; big_len];
            (big[0], big[big_len - 1]) = (b'A', b'Z');
            let cs = [
                ("200 OK", 7, b"PNGDATA".as_slice()),
                ("200 OK", big_len, &big),
                ("200 OK", MAX_SAVE_BYTES + 1, b""),
                ("404 Not Found", 2, b"no"),
            ];
            for (st, cl, body) in cs {
                let (mut s, mut b) = (ln.accept().unwrap().0, [0u8; 512]);
                let n = s.read(&mut b).unwrap();
                assert!(String::from_utf8_lossy(&b[..n]).starts_with("GET /api/f.png "));
                let h =
                    format!("HTTP/1.1 {st}\r\nContent-Length: {cl}\r\nConnection: close\r\n\r\n");
                let _ = s.write_all(h.as_bytes()).and_then(|()| s.write_all(body));
            }
        });
        let c = HttpProxyClient::new(conn).unwrap();
        let req = mk_get("/api/f.png".into(), None, None, None);
        let jdest = dir.join("gw.png");
        let src = SaveSource::Gateway(req.clone());
        let job = SaveJob(true, dir.clone(), "g".into(), src);
        assert_eq!(job.execute(&jdest, Some(&c))["saved"], true);
        assert_eq!(fs::read(&jdest).unwrap(), b"PNGDATA");
        let got = fetch_gateway_bytes(&c, &req).unwrap();
        assert_eq!((got.len(), got[0], got[big_len - 1]), (big_len, b'A', b'Z'));
        assert!(fetch_gateway_bytes(&c, &req).is_err());
        assert!(fetch_gateway_bytes(&c, &req).unwrap_err().contains("404") && !rd(&dir));
        srv.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }
    #[test]
    fn themes_marketplace_parsers_and_guards() {
        let vid = validate_marketplace_id;
        assert_eq!(vid(" drac.theme_1 "), Some("drac.theme_1"));
        let bad_ids = "|nodot|.e|p.|a.b.c|../e.x|p.x y";
        assert!(bad_ids.split('|').all(|b| vid(b).is_none()));
        let q = build_marketplace_search_body("drac", 20);
        let (fl, ps) = (q["flags"].as_u64(), q["filters"][0]["pageSize"].as_u64());
        assert_eq!((fl, ps), (Some(772), Some(40)));
        assert_eq!(q["filters"][0]["criteria"][3]["value"], "drac");
        assert_eq!(build_marketplace_resolve_body("a.b")["flags"], 914);
        let raw_s = r#"{"results":[{"extensions":[{"extensionName":"i","displayName":"Material Icon Theme","tags":["icon-theme"],"publisher":{"publisherName":"p"}},{"extensionName":"k","displayName":"Cute","shortDescription":"file icons collection","publisher":{"publisherName":"a"}},{"extensionName":"drac","displayName":"Dracula","shortDescription":"Dark","publisher":{"publisherName":"dt","displayName":"DT"},"statistics":[{"statisticName":"install","value":99.6}]}]}]}"#;
        let want_s = r#"{"extensionId":"dt.drac","displayName":"Dracula","publisher":"DT","description":"Dark","installs":100}"#;
        let got_s = parse_marketplace_search_response(&j(raw_s), 20);
        assert_eq!(got_s, [j(want_s)]);
        let ok_s = r#"{"results":[{"extensions":[{"displayName":"D","versions":[{"files":[{"assetType":"Microsoft.VisualStudio.Services.VSIXPackage","source":"https://cdn.example/d.vsix"}]}]}]}]}"#;
        let bad_s = r#"{"results":[{"extensions":[{"versions":[{"files":[{"assetType":"Microsoft.VisualStudio.Services.VSIXPackage","source":"http://cdn.example/d.vsix"}]}]}]}]}"#;
        let vu = "https://cdn.example/d.vsix";
        let pea = parse_marketplace_extension_asset;
        assert!(pea(&j(ok_s), "d.d").unwrap() == ("D".into(), vu.into()));
        assert!(pea(&j(bad_s), "d.d").is_err());
        let pkg_s = r#"{"contributes":{"themes":[{"label":"D","uiTheme":"vs-dark","path":"./t/d.json"},{"label":"E","path":"../x.json"},{"label":"B","path":"t\\b.json"}]}}"#;
        let wt_s = r#"{"label":"D","uiTheme":"vs-dark","entryName":"extension/t/d.json"}"#;
        assert_eq!(parse_marketplace_theme_manifest(&j(pkg_s), "F"), [j(wt_s)]);
        let (f, s) = ("themes.fetchMarketplace", "themes.searchMarketplace");
        assert!(handle(f, &[json!("bad")])["ok"] == false);
        assert!(handle(s, &[json!("dracula")])["ok"] == false);
        install_test_guards();
        let emp: SharedHttpProxy = Arc::new(RwLock::new(None));
        let dr = prepare_save_job(true, &json!({"path":"/api/a"}), &emp);
        assert!(handle(s, &[])["ok"] == false && handle(f, &[json!("a.b")])["ok"] == false);
        assert_eq!(dr.err().unwrap()["canceled"], true);
        let ext_job = SaveJob(
            false,
            PathBuf::from("/"),
            "a.png".into(),
            SaveSource::External("https://cdn.example/a.png".into()),
        );
        assert_eq!(
            ext_job.execute(Path::new("rel-unused.png"), None)["ok"],
            false
        );
    }
}
