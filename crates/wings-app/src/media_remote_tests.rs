//! Tests for remote `http(s)` generated-picture loading (direct-first, proxy fallback),
//! transient backoff (2 s / 8 s / 30 s) with loading state, permanent failure finality,
//! click-to-retry, pinned LRU eviction without looping, and real gateway payload decoding.

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use std::time::{Duration, Instant};

use gpui::{TestAppContext, VisualTestContext, WindowHandle, point, size};
use serde_json::{Value, json};
use tokio::sync::mpsc::unbounded_channel;
use wings_protocol::api::Connection;
use wings_protocol::core::{Client, Phase, RowMedia, ToolData};
use wings_protocol::http_proxy::HttpProxyClient;
use wings_shell::model::NavDestination;
use wings_transcript::model::{MessageRole, TranscriptMessage};
use wings_ui::scale::px;

use super::remote::{
    DirectFetcher, FetchFailKind, FetchResult, MediaRetryState, RETRY_DELAYS,
    fetch_remote_classified, is_fetchable_remote_media,
};
use super::viewport::{maybe_fetch_media_thumbs_full, retry_source_with};
use super::{
    CachedThumb, MAX_SINGLE_BYTES, MAX_TOTAL_BYTES, MediaThumbCache, PinnedFetchOutcome,
    decode_data_image, fetch_media_proxy_thumb,
};
use crate::RuntimeOptions;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::{ProtocolClientGlobal, register_globals};
use crate::install_test_guards;
use crate::workspace::{ConnectionMode, WingsWorkspace};

const PNG_1X1_B64: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";
const PNG_1X1_DATA_URL: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";
const FAL_URL: &str = "https://cdn.example.test/files/sample-generated.png";

const PROXY_STUB_JS: &str = r#"
const http = require('http');
const fs = require('fs');
const rl = require('readline').createInterface({ input: process.stdin });
let status = 200;
let body = JSON.stringify({ data_url: 'data:image/png;base64,' + process.argv[1] });
let contentEncoding = null;
let rawFile = null;
const say = (o) => process.stdout.write(JSON.stringify(o) + '\n');
rl.on('line', (line) => {
  const m = JSON.parse(line);
  if (m.status !== undefined) status = m.status;
  if (m.body !== undefined) body = m.body;
  if (m.contentEncoding !== undefined) contentEncoding = m.contentEncoding;
  if (m.rawFile !== undefined) rawFile = m.rawFile;
  say({ ack: m.seq });
});
const srv = http.createServer((req, res) => {
  const u = new URL(req.url, 'http://127.0.0.1');
  say({
    pathname: u.pathname,
    url: u.searchParams.get('url') || u.searchParams.get('path') || '',
    auth: req.headers['x-hermes-session-token'] || req.headers['authorization'] || null,
    ae: req.headers['accept-encoding'] || null,
  });
  const hdrs = { 'Content-Type': 'application/json' };
  if (contentEncoding) hdrs['Content-Encoding'] = contentEncoding;
  res.writeHead(status, hdrs);
  if (rawFile) {
    res.end(fs.readFileSync(rawFile));
  } else {
    res.end(body);
  }
});
srv.listen(0, '127.0.0.1', () => say({ port: srv.address().port }));
"#;

#[derive(Clone, Debug)]
struct SeenReq {
    pathname: String,
    url: String,
    auth: Option<String>,
    ae: Option<String>,
}

struct ProxyStub {
    child: Child,
    input: ChildStdin,
    seen: Arc<Mutex<(Vec<SeenReq>, u64)>>,
    seq: u64,
    url: String,
}

impl Drop for ProxyStub {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl ProxyStub {
    fn start() -> Self {
        let mut child = Command::new("node")
            .args(["-e", PROXY_STUB_JS, PNG_1X1_B64])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn node proxy stub");
        let stdout = child.stdout.take().unwrap();
        let mut lines = BufReader::new(stdout).lines();
        let first: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
        let seen = Arc::new(Mutex::new((Vec::new(), 0u64)));
        let seen_bg = Arc::clone(&seen);
        std::thread::spawn(move || {
            for line in lines.map_while(Result::ok) {
                if let Ok(v) = serde_json::from_str::<Value>(&line) {
                    let mut g = seen_bg.lock().unwrap();
                    if let Some(a) = v["ack"].as_u64() {
                        g.1 = a;
                    } else if let Some(pathname) = v["pathname"].as_str() {
                        g.0.push(SeenReq {
                            pathname: pathname.to_owned(),
                            url: v["url"].as_str().unwrap_or("").to_owned(),
                            auth: v["auth"].as_str().map(str::to_owned),
                            ae: v["ae"].as_str().map(str::to_owned),
                        });
                    }
                }
            }
        });
        let input = child.stdin.take().unwrap();
        Self {
            child,
            input,
            seen,
            seq: 0,
            url: format!("http://127.0.0.1:{}", first["port"]),
        }
    }

    fn cmd(&mut self, mut msg: Value) {
        self.seq += 1;
        msg["seq"] = json!(self.seq);
        writeln!(self.input, "{msg}").unwrap();
        while self.seen.lock().unwrap().1 < self.seq {
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn hits(&self) -> Vec<SeenReq> {
        self.seen.lock().unwrap().0.clone()
    }
}

fn http_for(url: &str, token: &str) -> HttpProxyClient {
    HttpProxyClient::new(Connection {
        url: url.to_owned(),
        token: token.to_owned(),
        ..Default::default()
    })
    .expect("loopback proxy")
}

fn wait_until(
    vcx: &mut VisualTestContext,
    label: &str,
    cond: impl Fn(&mut VisualTestContext) -> bool,
) {
    vcx.background_executor.allow_parking();
    for _ in 0..3_000 {
        vcx.run_until_parked();
        if cond(vcx) {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("condition timed out: {label}");
}

fn open_generated_picture_window(
    cx: &mut TestAppContext,
    src: &str,
) -> (WindowHandle<WingsWorkspace>, VisualTestContext, String) {
    install_test_guards();
    let mut client = Client::new(unbounded_channel().0);
    client.phase = Phase::Online;
    let idx = client.tabs[0].chat.push("tool", String::new());
    let key = client.tabs[0].chat.rows[idx].key;
    client.tabs[0].chat.rows[idx].tool = Some(ToolData {
        name: "image_generate".into(),
        tool_call_id: "gen-1".into(),
        result_json: Some(
            json!({ "success": true, "image": src, "pixel_size": "1024x1024" }).to_string(),
        ),
        ..ToolData::default()
    });
    client.tabs[0].chat.rows[idx].media.push(RowMedia {
        kind: "image",
        src: src.into(),
        alt: "Generated image".into(),
    });
    let att_id = format!("row-{key}-media-0");
    let opts = RuntimeOptions::default();
    let mut loaded = LoadedWorkspace::empty(None);
    let filler = "line\n".repeat(4);
    for i in 0..120 {
        loaded.transcript.messages.push(TranscriptMessage {
            id: format!("m-{i}"),
            role: if i % 2 == 0 {
                MessageRole::User
            } else {
                MessageRole::Assistant
            },
            content: filler.clone(),
            ..TranscriptMessage::default()
        });
    }
    let projected = crate::live_project_rows::project_rows(client.tabs[0].rows(), 0);
    loaded
        .transcript
        .messages
        .push(projected.into_iter().next().unwrap());
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        cx.set_global(ProtocolClientGlobal(client));
    });
    let win = cx.open_window(size(px(1000.0), px(700.0)), |_, cx| {
        WingsWorkspace::from_loaded(loaded, ConnectionMode::Connected, opts, cx)
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    win.update(&mut vcx, |ws, _, cx| {
        ws.shell.active_nav = NavDestination::Chats;
        cx.notify();
    })
    .unwrap();
    for _ in 0..2 {
        vcx.update(|w, app| {
            w.refresh();
            w.draw(app).clear(app);
        });
        vcx.run_until_parked();
    }
    (win, vcx, att_id)
}

fn picture_is_failed(vcx: &VisualTestContext, win: WindowHandle<WingsWorkspace>) -> bool {
    win.read_with(vcx, |ws, _| {
        ws.workspace
            .transcript
            .messages
            .iter()
            .flat_map(|m| m.tool_calls.iter())
            .filter_map(|c| c.picture.as_ref())
            .next()
            .is_some_and(|p| p.failed)
    })
    .unwrap()
}

#[test]
fn remote_fetch_gate_direct_first_and_proxy_fallback() {
    install_test_guards();
    assert!(is_fetchable_remote_media(FAL_URL, false));
    assert!(!is_fetchable_remote_media(FAL_URL, true));
    assert!(!is_fetchable_remote_media("file:///tmp/a.png", false));
    assert!(!is_fetchable_remote_media(
        "https://user:pass@cdn.example.test/a.png",
        false
    ));

    let stub = ProxyStub::start();
    let http = http_for(&stub.url, "secret-gw-token");
    let direct_calls = Arc::new(AtomicUsize::new(0));
    let dc = Arc::clone(&direct_calls);
    let direct_ok: DirectFetcher = Arc::new(move |_| {
        dc.fetch_add(1, Ordering::SeqCst);
        FetchResult::Ok(decode_data_image(PNG_1X1_DATA_URL).unwrap())
    });
    let got = fetch_remote_classified(&http, FAL_URL, true, Some(&direct_ok));
    assert!(matches!(got, FetchResult::Ok(_)));
    assert_eq!(direct_calls.load(Ordering::SeqCst), 1);
    assert!(
        stub.hits().is_empty(),
        "direct success must skip gateway proxy"
    );

    // When direct fails, fall back once to authenticated /api/media/proxy.
    let dc2 = Arc::clone(&direct_calls);
    let direct_fail: DirectFetcher = Arc::new(move |_| {
        dc2.fetch_add(1, Ordering::SeqCst);
        FetchResult::Err(FetchFailKind::Transient)
    });
    let got = fetch_remote_classified(&http, FAL_URL, true, Some(&direct_fail));
    assert!(matches!(got, FetchResult::Ok(_)));
    assert_eq!(direct_calls.load(Ordering::SeqCst), 2);
    let hits = stub.hits();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].pathname, "/api/media/proxy");
    assert_eq!(hits[0].url, FAL_URL);
    assert_eq!(hits[0].auth.as_deref(), Some("secret-gw-token"));
    assert_eq!(
        hits[0].ae, None,
        "/api/media/proxy stays raw (no Accept-Encoding)"
    );
}

#[gpui::test]
fn transient_502_retries_at_2_8_30s_keeps_loading_and_retries_on_visibility_and_reconnect(
    cx: &mut TestAppContext,
) {
    let mut stub = ProxyStub::start();
    stub.cmd(json!({ "status": 502, "body": "{\"detail\":\"Image fetch returned HTTP 503\"}" }));
    let http = http_for(&stub.url, "tok-retry");
    let (win, mut vcx, att_id) = open_generated_picture_window(cx, FAL_URL);

    // Initial fetch at t=0.
    win.update(&mut vcx, |ws, _, cx| {
        ws.live.media_viewport.tracker.record(&att_id, 100.0, 420.0);
        ws.transcript_scroll.set_offset(point(px(0.0), px(0.0)));
        let now = cx.background_executor().now();
        maybe_fetch_media_thumbs_full(ws, Some(http.clone()), None, now, cx);
    })
    .unwrap();
    wait_until(&mut vcx, "attempt 1", |_| stub.hits().len() == 1);
    wait_until(&mut vcx, "attempt 1 settled", |vcx| {
        win.read_with(vcx, |ws, _| ws.live.media_thumbs.in_flight.is_empty())
            .unwrap()
    });
    assert!(
        !picture_is_failed(&vcx, win),
        "must keep loading drawing while waiting for 2 s retry"
    );

    for (idx, delay) in RETRY_DELAYS.iter().enumerate() {
        let expected_before = idx + 1;
        vcx.executor()
            .advance_clock(*delay - Duration::from_millis(100));
        vcx.run_until_parked();
        assert_eq!(stub.hits().len(), expected_before);
        assert!(!picture_is_failed(&vcx, win));

        vcx.executor().advance_clock(Duration::from_millis(100));
        wait_until(
            &mut vcx,
            &format!("attempt {}", expected_before + 1),
            |_| stub.hits().len() == expected_before + 1,
        );
        wait_until(&mut vcx, "retry settled", |vcx| {
            win.read_with(vcx, |ws, _| ws.live.media_thumbs.in_flight.is_empty())
                .unwrap()
        });
    }
    assert_eq!(stub.hits().len(), 4);
    assert!(
        picture_is_failed(&vcx, win),
        "after 4 total attempts (init + 2/8/30 s), picture transitions to failed link"
    );

    // No endless requests while continuously visible.
    vcx.executor().advance_clock(Duration::from_secs(600));
    vcx.run_until_parked();
    assert_eq!(stub.hits().len(), 4);

    // Scroll away, settle, then return to view -> retries once.
    win.update(&mut vcx, |ws, _, cx| {
        ws.live
            .media_viewport
            .tracker
            .record(&att_id, 5000.0, 5320.0);
        let now = cx.background_executor().now();
        maybe_fetch_media_thumbs_full(ws, Some(http.clone()), None, now, cx);
    })
    .unwrap();
    vcx.run_until_parked();
    assert_eq!(stub.hits().len(), 4);

    win.update(&mut vcx, |ws, _, cx| {
        ws.live.media_viewport.tracker.record(&att_id, 100.0, 420.0);
        let now = cx.background_executor().now();
        maybe_fetch_media_thumbs_full(ws, Some(http.clone()), None, now, cx);
    })
    .unwrap();
    wait_until(&mut vcx, "visibility re-entry retry", |_| {
        stub.hits().len() == 5
    });
    wait_until(&mut vcx, "re-entry settled", |vcx| {
        win.read_with(vcx, |ws, _| ws.live.media_thumbs.in_flight.is_empty())
            .unwrap()
    });
    assert!(picture_is_failed(&vcx, win));
    vcx.executor().advance_clock(Duration::from_secs(600));
    vcx.run_until_parked();
    assert_eq!(stub.hits().len(), 5);

    // Connection return retries once more; recover to 200 and confirm image loads.
    stub.cmd(json!({ "status": 200, "body": json!({ "data_url": PNG_1X1_DATA_URL }).to_string() }));
    win.update(&mut vcx, |ws, _, cx| {
        ws.live.media_thumbs.on_disconnect();
        ws.live.media_viewport.on_disconnect();
        ws.live.media_viewport.tracker.record(&att_id, 100.0, 420.0);
        let now = cx.background_executor().now();
        maybe_fetch_media_thumbs_full(ws, Some(http.clone()), None, now, cx);
    })
    .unwrap();
    wait_until(&mut vcx, "reconnect retry loaded", |vcx| {
        win.read_with(vcx, |ws, _| {
            ws.workspace
                .transcript
                .attachment_images
                .contains_key(&att_id)
        })
        .unwrap()
    });
    assert_eq!(stub.hits().len(), 6);
    assert!(!picture_is_failed(&vcx, win));
}

#[gpui::test]
fn permanent_failure_is_final_until_click_retry(cx: &mut TestAppContext) {
    for (status, body) in [
        (404, "{\"detail\":\"not found\"}"),
        (403, "{\"detail\":\"host not allowed\"}"),
        (415, "{\"detail\":\"unsupported\"}"),
        (
            200,
            "{\"data_url\":\"data:image/png;base64,not-valid-base64!\"}",
        ),
    ] {
        let mut stub = ProxyStub::start();
        stub.cmd(json!({ "status": status, "body": body }));
        let http = http_for(&stub.url, "tok-perm");
        let (win, mut vcx, att_id) = open_generated_picture_window(cx, FAL_URL);
        win.update(&mut vcx, |ws, _, cx| {
            ws.live.media_viewport.tracker.record(&att_id, 100.0, 420.0);
            ws.transcript_scroll.set_offset(point(px(0.0), px(0.0)));
            let now = cx.background_executor().now();
            maybe_fetch_media_thumbs_full(ws, Some(http.clone()), None, now, cx);
        })
        .unwrap();
        wait_until(&mut vcx, "perm attempt", |vcx| picture_is_failed(vcx, win));
        assert_eq!(stub.hits().len(), 1, "status={status}");

        // Wait 600 s + visibility cycle + disconnect: must stay final.
        vcx.executor().advance_clock(Duration::from_secs(600));
        vcx.run_until_parked();
        win.update(&mut vcx, |ws, _, cx| {
            ws.live
                .media_viewport
                .tracker
                .record(&att_id, 5000.0, 5320.0);
            let now = cx.background_executor().now();
            maybe_fetch_media_thumbs_full(ws, Some(http.clone()), None, now, cx);
            ws.live.media_viewport.tracker.record(&att_id, 100.0, 420.0);
            ws.live.media_thumbs.on_disconnect();
            ws.live.media_viewport.on_disconnect();
            maybe_fetch_media_thumbs_full(ws, Some(http.clone()), None, now, cx);
        })
        .unwrap();
        vcx.run_until_parked();
        assert_eq!(
            stub.hits().len(),
            1,
            "permanent status={status} must not auto-retry"
        );
        assert!(picture_is_failed(&vcx, win));

        // Clicking `Open image: ...` calls retry_source and succeeds once server recovers.
        stub.cmd(
            json!({ "status": 200, "body": json!({ "data_url": PNG_1X1_DATA_URL }).to_string() }),
        );
        win.update(&mut vcx, |ws, _, cx| {
            assert!(retry_source_with(ws, FAL_URL, Some(http.clone()), None, cx));
        })
        .unwrap();
        wait_until(&mut vcx, "manual click retry", |vcx| {
            win.read_with(vcx, |ws, _| {
                ws.workspace
                    .transcript
                    .attachment_images
                    .contains_key(&att_id)
            })
            .unwrap()
        });
        assert_eq!(stub.hits().len(), 2);
        assert!(!picture_is_failed(&vcx, win));
    }
}

#[test]
fn pinned_eviction_prefers_offscreen_and_overflow_does_not_loop() {
    install_test_guards();
    let sample_size = 1_707_910usize;
    let mk = |tag: u8| CachedThumb {
        mime: "image/png".into(),
        bytes: Arc::from(vec![tag; sample_size]),
    };
    assert!(sample_size * 4 < MAX_TOTAL_BYTES);
    assert!(sample_size * 5 > MAX_TOTAL_BYTES);
    assert!(sample_size < MAX_SINGLE_BYTES);

    let mut cache = MediaThumbCache::default();
    let mut retry = MediaRetryState::default();
    let now = Instant::now();
    // 4 x 1.7 MB fit with zero evictions.
    for i in 0..4u8 {
        let (ok, ev) = cache.insert_tracking_pinned(format!("p{i}"), mk(i), &Default::default());
        assert!(ok && ev.is_empty());
    }
    // 5th with p0, p1 pinned evicts oldest unpinned (p2), keeping p0 and p1.
    let pinned: std::collections::HashSet<String> =
        ["p0".into(), "p1".into()].into_iter().collect();
    let (ok, ev) = cache.insert_tracking_pinned("p4".into(), mk(4), &pinned);
    assert!(ok);
    assert_eq!(ev, vec!["p2"]);
    assert!(cache.get("p0").is_some() && cache.get("p1").is_some());

    // All 5 pinned: evicts oldest, and retry.mark_evicted_near blocks immediate re-fetch loop.
    let mut all_pinned = std::collections::HashSet::new();
    let mut cache2 = MediaThumbCache::default();
    for i in 0..5u8 {
        all_pinned.insert(format!("v{i}"));
    }
    let ep = cache2.fetch_epoch();
    for i in 0..5u8 {
        let k = format!("v{i}");
        if let PinnedFetchOutcome::Stored { evicted } =
            cache2.complete_fetch_pinned(k, ep, FetchResult::Ok(mk(i)), &all_pinned)
        {
            retry.mark_evicted_near(&evicted, &all_pinned);
        }
    }
    assert!(cache2.get("v0").is_none());
    assert!(
        retry.is_blocked_at("v0", now),
        "evicted near key must not loop"
    );
    retry.on_scroll();
    assert!(
        !retry.is_blocked_at("v0", now),
        "scroll clears overflow guard"
    );
}

#[test]
fn real_gateway_proxy_payload_and_gzip_probe() {
    install_test_guards();
    let Some(json_path) = std::env::var_os("WINGS_FAL_PROBE_JSON") else {
        return;
    };
    let png_path = std::env::var_os("WINGS_FAL_SAMPLE_PNG").expect("WINGS_FAL_SAMPLE_PNG");
    let expected_png = std::fs::read(&png_path).expect("read sample png");
    let mut stub = ProxyStub::start();
    stub.cmd(json!({
        "status": 200,
        "rawFile": json_path.to_string_lossy(),
        "contentEncoding": null
    }));
    let http = http_for(&stub.url, "tok-probe");
    // Uncompressed response through RestTarget::fetch_media_proxy_thumb (bypasses test guard).
    let target = crate::live_rest_ext::RestTarget::for_client(http.clone());
    let thumb = crate::live_rest_ext::fetch_media_proxy_thumb(&target, FAL_URL)
        .expect("real 1.7 MB gateway proxy JSON must decode cleanly");
    assert_eq!(thumb.mime, "image/png");
    assert_eq!(thumb.bytes.as_ref(), expected_png.as_slice());
    assert_eq!(
        wings_ui::raster_guard::parse_raster_dimensions_ext("png", &thumb.bytes),
        Some((1024, 1024))
    );
    let mut cache = MediaThumbCache::default();
    assert!(cache.insert(FAL_URL.into(), thumb.clone()));
    assert!(cache.get(FAL_URL).is_some());
    // Decode through image/gpui raster guard and GPUI's PNG decoder (1024x1024 RGBA).
    assert!(wings_ui::raster_guard::check_static_or_bounded_raster(
        &thumb.bytes,
        super::MAX_IMAGE_DIM,
        super::MAX_IMAGE_PIXELS * 4,
        false,
    ));
    struct NoAssets;
    impl gpui::AssetSource for NoAssets {
        fn load(&self, _: &str) -> gpui::Result<Option<std::borrow::Cow<'static, [u8]>>> {
            Ok(None)
        }
        fn list(&self, _: &str) -> gpui::Result<Vec<gpui::SharedString>> {
            Ok(Vec::new())
        }
    }
    let rendered = gpui::Image::from_bytes(gpui::ImageFormat::Png, thumb.bytes.to_vec())
        .to_image_data(gpui::SvgRenderer::new(Arc::new(NoAssets)))
        .expect("GPUI PNG decoder must decode real 1.7 MB sample");
    let sz = rendered.size(0);
    assert_eq!((i32::from(sz.width), i32::from(sz.height)), (1024, 1024));
    let hits = stub.hits();
    assert_eq!(hits[0].ae, None);
    // Isolated guard suppresses media_fetch::fetch_media_proxy_thumb when denied.
    assert!(fetch_media_proxy_thumb(&http, FAL_URL).is_none());

    // Forced gzip response (server ignoring missing Accept-Encoding) fails JSON decode cleanly.
    if let Some(gz_path) = std::env::var_os("WINGS_FAL_PROBE_GZ") {
        stub.cmd(json!({
            "status": 200,
            "rawFile": gz_path.to_string_lossy(),
            "contentEncoding": "gzip"
        }));
        assert!(
            crate::live_rest_ext::fetch_media_proxy_thumb(&target, FAL_URL).is_none(),
            "unsolicited gzip on raw /api/media/proxy is not auto-decompressed"
        );
    }
}

#[test]
fn dimensions_exceed_cap_rejects_animated_gif_and_webp_bombs() {
    let mut gif_bomb = b"GIF89a\x00\x10\x00\x10\x00\x00\x00".to_vec();
    for _ in 0..100 {
        gif_bomb.extend_from_slice(&[0x2c, 0, 0, 0, 0, 1, 0, 1, 0, 0, 2, 2, 0x44, 1, 0]);
    }
    gif_bomb.push(0x3b);
    assert!(super::dimensions_exceed_cap("gif", &gif_bomb));
    let gif_1x1 = b"GIF89a\x01\x00\x01\x00\x00\x00\x00\x2c\0\0\0\0\x01\0\x01\0\0\x02\x02D\x01\0;";
    assert!(!super::dimensions_exceed_cap("gif", gif_1x1));
    assert!(super::dimensions_exceed_cap(
        "gif",
        &gif_1x1[..gif_1x1.len() - 1]
    ));
    let mut webp = b"RIFF\x00\x00\x00\x00WEBPVP8X\x0a\0\0\0\x02\0\0\0\xff\x0f\0\xff\x0f\0".to_vec();
    for _ in 0..100 {
        webp.extend_from_slice(b"ANMF\x10\0\0\0");
        webp.extend_from_slice(&[0u8; 16]);
    }
    let riff_len = (webp.len() - 8) as u32;
    webp[4..8].copy_from_slice(&riff_len.to_le_bytes());
    assert!(super::dimensions_exceed_cap("webp", &webp));
}

#[test]
fn http_status_classification_matches_transient_vs_permanent() {
    for code in [408, 425, 429, 500, 502, 503, 504] {
        assert_eq!(
            super::remote::classify_http_status(code),
            FetchFailKind::Transient,
            "code={code}"
        );
    }
    for code in [400, 401, 403, 404, 405, 410, 413, 415, 422, 451] {
        assert_eq!(
            super::remote::classify_http_status(code),
            FetchFailKind::Permanent,
            "code={code}"
        );
    }
}
