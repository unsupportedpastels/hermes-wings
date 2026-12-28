use std::io::{ErrorKind, Read, Write};
use std::net::TcpListener;

use serde_json::json;
use tokio::sync::mpsc::unbounded_channel;
use wings_protocol::api::Connection;
use wings_protocol::core::subagents::LiveWorkEntry;
use wings_protocol::core::{Client, Phase, RowMedia, Session, SessionExtras, Tab};
use wings_protocol::http_proxy::{MAX_PROXY_BODY_BYTES, ProxyError};
use wings_protocol::sidebar_model::SessionDotState;
use wings_shell::model::{ShellState, StatusBarModel};
use wings_shell::tab_bar::{TabMarkKind, resolve_tab_mark};
use wings_transcript::model::{AttachmentImage, AttachmentImageFormat};

use super::*;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::register_globals;
use crate::live_client::LiveState;
use crate::live_project::live_project_glue::{apply_live_status_bar, reset_offline_workspace};
use crate::live_project::project_client;
use crate::upstream::GatewayPortalUpstream;
use crate::workspace::ConnectionMode;
use crate::{RuntimeOptions, install_test_guards};

const PNG_DATA_URL: &str = "data:image/png;base64,iVBORw0KGgo=";
const PNG_BYTES: &[u8] = &[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];

fn proxy_for(url: String) -> HttpProxyClient {
    HttpProxyClient::new(Connection {
        url,
        ..Default::default()
    })
    .expect("build proxy client")
}

fn make_thumb(size: usize, fill: u8) -> CachedThumb {
    CachedThumb {
        mime: "image/png".into(),
        bytes: Arc::from(vec![fill; size]),
    }
}

fn make_media(kind: &'static str, src: &str, alt: &str) -> RowMedia {
    RowMedia {
        kind,
        src: src.into(),
        alt: alt.into(),
    }
}
fn make_typed_thumb(mime: &str, bytes: &[u8]) -> CachedThumb {
    CachedThumb {
        mime: mime.into(),
        bytes: Arc::from(bytes.to_vec()),
    }
}

#[test]
fn build_read_data_url_path_encodes_and_rejects_ssrf() {
    install_test_guards();
    let p = |k, q| {
        let want = format!("{READ_DATA_URL_PATH}?path={q}");
        assert_eq!(build_read_data_url_path(k).as_deref(), Some(want.as_str()));
    };
    p("/srv/images/a b.png", "%2Fsrv%2Fimages%2Fa%20b.png");
    p("assets/shot (1).png", "assets%2Fshot%20%281%29.png");
    p("~/shot.png", "~%2Fshot.png");
    p(r"C:\Users\me\a b.png", "C%3A%5CUsers%5Cme%5Ca%20b.png");
    p("/tmp/a?b=1&c#d.png", "%2Ftmp%2Fa%3Fb%3D1%26c%23d.png");
    p("/tmp/12:30.png", "%2Ftmp%2F12%3A30.png");
    assert_eq!(
        build_read_data_url_query("/tmp/a.png", None, Some("sess 1/2")).as_deref(),
        Some("path=%2Ftmp%2Fa.png&session_id=sess%201%2F2")
    );
    assert_eq!(
        build_read_data_url_query("/tmp/a.png", Some("ops"), Some("bad\r\nid")).as_deref(),
        Some("path=%2Ftmp%2Fa.png&profile=ops")
    );
    for bad in [
        "",
        "   ",
        "/tmp/a\0b.png",
        "/tmp/a\nb.png",
        "/tmp/a\rb.png",
        "/tmp/a\tb.png",
        "\n/tmp/a.png",
        "/tmp/a\x7fb.png",
        "http://evil.test/a.png",
        "HTTPS://evil.test/a.png",
        "  http://evil.test/a.png  ",
        "http:evil.test/a.png",
        "https:evil.test/a.png",
        "javascript:alert(1)",
        "JaVaScRiPt:alert(1)",
        "vbscript:msgbox(1)",
        "file:///etc/passwd",
        "file:/etc/passwd",
        "data:image/png;base64,AA==",
        "blob:https://evil.test/1",
        "ftp://evil.test/a.png",
        "smb://host/share/a.png",
        "//evil.test/a.png",
        r"\\server\share\a.png",
    ] {
        assert_eq!(
            build_read_data_url_path(bad),
            None,
            "expected reject: {bad:?}"
        );
    }
}

#[test]
fn parse_read_data_url_response_accepts_raster_and_rejects_invalid() {
    install_test_guards();
    let ok = |u: &str, m, w: &[u8]| {
        let b = serde_json::to_vec(&json!({ "dataUrl": u })).unwrap();
        let g = parse_read_data_url_response(&b).expect(u);
        assert_eq!((g.mime.as_str(), g.bytes.as_ref()), (m, w));
    };
    ok(PNG_DATA_URL, "image/png", PNG_BYTES);
    ok(
        "data:image/jpeg;base64,/9j/4A==",
        "image/jpeg",
        b"\xff\xd8\xff\xe0",
    );
    ok(
        "DATA:IMAGE/JPG;BASE64,/9j/4A==",
        "image/jpeg",
        b"\xff\xd8\xff\xe0",
    );
    ok(
        "data:image/webp;base64,UklGRgAAAABXRUJQ",
        "image/webp",
        b"RIFF\0\0\0\0WEBP",
    );
    ok("data:image/gif;base64,R0lGODlh", "image/gif", b"GIF89a");
    for bad_json in [
        b"".as_slice(),
        b"not-json".as_slice(),
        br#"{"data_url":"data:image/png;base64,iVBORw0KGgo="}"#.as_slice(),
        br#"{"dataUrl":123}"#.as_slice(),
        br#"{}"#.as_slice(),
    ] {
        assert_eq!(parse_read_data_url_response(bad_json), None);
    }
    let bad_urls = concat!(
        "data:image/svg+xml;base64,PHN2Zz4=|data:image/svg+xml,<svg/>|",
        "data:text/html;base64,PGI+|data:image/png,raw|data:image/png;base64,|",
        "data:image/png;base64,AAA|data:image/png;base64,====|data:image/png;base64,!!!!|",
        "data:image/png;base64,AB==|data:image/png;base64,AA\nAA|https://evil.test/a.png|",
        "data:image/jpeg;base64,SGVsbG8=|data:image/jpeg;base64,/9gA|",
        "data:image/png;base64,/9j/4A==|data:image/jpeg;base64,iVBORw0KGgo=|",
        "data:image/webp;base64,UklGRgAAAABXQVZF|data:image/png;base64,f0VMRgIB|",
        "data:image/png;base64,TVqQAAMA|data:image/png;base64,IyEvYmluL3No|",
        "data:image/png;base64,z/rt/gcA|data:image/png;base64,77u/aGVsbG8=|",
        "data:image/png;base64,PHN2Zy8+|data:image/png;base64,PGh0bWw+|",
        "data:image/png;base64,Qk0AAAAA|data:image/gif;base64,R0lG",
    );
    for bad_url in bad_urls.split('|') {
        let body = serde_json::to_vec(&json!({ "dataUrl": bad_url })).unwrap();
        assert_eq!(parse_read_data_url_response(&body), None, "{bad_url}");
    }
    let exact_b64 = format!("iVBORw0KGgoA{}==", "A".repeat(MAX_BASE64_BYTES - 14));
    let exact_body = format!(r#"{{"dataUrl":"data:image/png;base64,{exact_b64}"}}"#);
    let exact = parse_read_data_url_response(exact_body.as_bytes()).expect("exact 4 MiB");
    assert_eq!(exact.bytes.len(), MAX_SINGLE_BYTES);
    let over_one_b64 = format!("iVBORw0KGgoA{}=", "A".repeat(MAX_BASE64_BYTES - 13));
    let over_one_body = format!(r#"{{"dataUrl":"data:image/png;base64,{over_one_b64}"}}"#);
    assert_eq!(parse_read_data_url_response(over_one_body.as_bytes()), None);

    let huge_b64 = "A".repeat(MAX_BASE64_BYTES + 4);
    assert_eq!(
        decode_data_image(&format!("data:image/png;base64,{huge_b64}")),
        None
    );
}

#[test]
fn media_thumb_cache_fifo_caps_dedup_and_offline_reset() {
    install_test_guards();
    let mut cache = MediaThumbCache::default();
    for i in 0..=MAX_THUMBS {
        assert!(cache.insert(format!("k{i}"), make_thumb(16, i as u8)));
    }
    assert_eq!(cache.entries.len(), MAX_THUMBS);
    assert_eq!(cache.total_bytes, MAX_THUMBS * 16);
    assert!(cache.get("k0").is_none());
    assert!(cache.get("k1").is_some() && cache.get("k32").is_some());

    cache.clear();
    let three_mib = 3 * 1024 * 1024;
    assert!(cache.insert("b0".into(), make_thumb(three_mib, 1)));
    assert!(cache.insert("b1".into(), make_thumb(three_mib, 2)));
    assert_eq!(cache.total_bytes, 2 * three_mib);
    assert!(cache.insert("b2".into(), make_thumb(three_mib, 3)));
    assert!(cache.get("b0").is_none());
    assert!(cache.get("b1").is_some() && cache.get("b2").is_some());
    assert_eq!(cache.total_bytes, 2 * three_mib);

    assert!(cache.insert("b1".into(), make_thumb(1024, 9)));
    assert_eq!(cache.total_bytes, three_mib + 1024);
    assert_eq!(cache.order.iter().filter(|k| k.as_str() == "b1").count(), 1);

    assert!(!cache.insert("huge".into(), make_thumb(MAX_SINGLE_BYTES + 1, 0)));
    assert!(!cache.insert("empty".into(), make_thumb(0, 0)));
    assert!(cache.failed.contains("huge") && cache.failed.contains("empty"));
    assert!(!cache.insert(String::new(), make_thumb(4, 1)));
    assert!(!cache.failed.contains(""));

    cache.in_flight.insert("pending.png".into());
    assert!(cache.is_pending_or_known("pending.png"));
    assert!(cache.is_pending_or_known("huge"));
    assert!(cache.is_pending_or_known("b2"));
    assert!(!cache.is_pending_or_known("fresh.png"));
    assert!(cache.insert("pending.png".into(), make_thumb(8, 7)));
    assert!(!cache.in_flight.contains("pending.png"));
    cache.in_flight.insert("err.png".into());
    cache.mark_failed("err.png".into());
    assert!(!cache.in_flight.contains("err.png") && cache.failed.contains("err.png"));

    let mut live = LiveState::new(GatewayPortalUpstream::offline().shared_client());
    live.media_thumbs.insert("x.png".into(), make_thumb(4, 1));
    live.media_thumbs.in_flight.insert("y.png".into());
    live.media_thumbs.mark_failed("z.png".into());
    live.reset_for_offline();
    assert!(live.media_thumbs.entries.is_empty());
    assert!(live.media_thumbs.in_flight.is_empty());
    assert!(live.media_thumbs.failed.is_empty());
    assert_eq!(live.media_thumbs.total_bytes, 0);
}

#[test]
fn collect_active_image_sources_dedupes_and_caps_last_16() {
    install_test_guards();
    let mut client = Client::new(unbounded_channel().0);
    let row = client.tabs[0].chat.push("user", "imgs".into());
    let m = make_media;
    for i in 0..20 {
        let s = format!("/img/{i}.png");
        client.tabs[0].chat.rows[row].media.push(m("image", &s, ""));
    }
    let extra = [
        m("audio", "/a.mp3", ""),
        m("image", "   ", ""),
        m("image", "/img/1.png", ""),
    ];
    client.tabs[0].chat.rows[row].media.extend(extra);
    let got = collect_active_image_sources(&client);
    let mut want: Vec<String> = (5..20).map(|i| format!("/img/{i}.png")).collect();
    want.push("/img/1.png".into());
    assert_eq!(got, want);

    client.tabs.clear();
    assert!(collect_active_image_sources(&client).is_empty());

    let unreachable = proxy_for("http://127.0.0.1:1".into());
    let inline =
        fetch_media_thumb(&unreachable, PNG_DATA_URL, None, Some("s-1")).expect("inline data url");
    assert_eq!(
        (inline.mime.as_str(), inline.bytes.as_ref()),
        ("image/png", PNG_BYTES)
    );
}

#[test]
fn fetch_media_thumb_loopback_200_404_session_id_and_guard() {
    install_test_guards();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy = proxy_for(format!("http://{}", listener.local_addr().unwrap()));

    listener.set_nonblocking(true).unwrap();
    assert_eq!(
        fetch_media_thumb(&proxy, "/srv/shot.png", Some("ops"), Some("sess-1")),
        None
    );
    assert_eq!(listener.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
    listener.set_nonblocking(false).unwrap();

    let rsp = |code: &str, body: &str| {
        format!(
            "HTTP/1.1 {code}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
    };
    let replies = [
        rsp("200 OK", &format!(r#"{{"dataUrl":"{PNG_DATA_URL}"}}"#)),
        rsp("404 Not Found", r#"{"detail":"missing"}"#),
        rsp(
            "200 OK",
            r#"{"dataUrl":"data:image/svg+xml;base64,PHN2Zz4="}"#,
        ),
        rsp("200 OK", &format!(r#"{{"dataUrl":"{PNG_DATA_URL}"}}"#)),
    ];
    let handle = std::thread::spawn(move || {
        replies.map(|reply| {
            let (mut stream, mut buf) = (listener.accept().unwrap().0, [0u8; 1024]);
            let n = stream.read(&mut buf).unwrap_or(0);
            stream.write_all(reply.as_bytes()).unwrap();
            String::from_utf8_lossy(&buf[..n])
                .lines()
                .next()
                .unwrap_or("")
                .to_owned()
        })
    });

    let ok =
        fetch_media_thumb_via_proxy(&proxy, "/srv/a b.png", Some("ops team"), Some("sess 42/a"))
            .expect("200 raster thumb");
    assert_eq!(
        (ok.mime.as_str(), ok.bytes.as_ref()),
        ("image/png", PNG_BYTES)
    );
    assert_eq!(
        fetch_media_thumb_via_proxy(&proxy, "/srv/missing.png", None, None),
        None
    );
    assert_eq!(
        fetch_media_thumb_via_proxy(&proxy, "/srv/icon.svg", Some("   "), Some("  ")),
        None
    );
    assert!(
        fetch_media_thumb_via_proxy(&proxy, "/srv/only.png", None, Some("sess-only")).is_some()
    );
    assert_eq!(
        fetch_media_thumb_via_proxy(&proxy, "https://evil.test/x.png", None, Some("sess-1")),
        None
    );

    let lines = handle.join().unwrap();
    assert_eq!(
        lines[0],
        "GET /api/fs/read-data-url?path=%2Fsrv%2Fa%20b.png&profile=ops%20team&session_id=sess%2042%2Fa HTTP/1.1"
    );
    assert_eq!(
        lines[1],
        "GET /api/fs/read-data-url?path=%2Fsrv%2Fmissing.png HTTP/1.1"
    );
    assert_eq!(
        lines[2],
        "GET /api/fs/read-data-url?path=%2Fsrv%2Ficon.svg HTTP/1.1"
    );
    assert_eq!(
        lines[3],
        "GET /api/fs/read-data-url?path=%2Fsrv%2Fonly.png&session_id=sess-only HTTP/1.1"
    );
}

#[test]
fn apply_live_status_bar_propagates_plan_usage() {
    install_test_guards();
    let mut client = Client::new(unbounded_channel().0);
    let mut bar = StatusBarModel {
        plan_usage: Some("stale".into()),
        ..Default::default()
    };
    apply_live_status_bar(&mut bar, &client, None, None, false);
    assert_eq!(bar.plan_usage, None);

    client.phase = Phase::Online;
    client.tabs[0].chat.id = "sess-plan".into();
    apply_live_status_bar(&mut bar, &client, None, None, true);
    assert_eq!(bar.plan_usage, None);

    client.tabs[0]
        .chat
        .info(&json!({"usage": {"plan_gauge": {"id": "day", "used_bp": 4200}}}));
    apply_live_status_bar(&mut bar, &client, None, None, true);
    assert_eq!(bar.plan_usage.as_deref(), Some("Today 42%"));

    client.tabs[0]
        .chat
        .info(&json!({"usage": {"plan_gauge": {"id": "day", "used_bp": 38}}}));
    apply_live_status_bar(&mut bar, &client, None, None, true);
    assert_eq!(bar.plan_usage.as_deref(), Some("Today <1%"));

    client.tabs[0]
        .chat
        .info(&json!({"usage": {"plan_gauge": null}}));
    apply_live_status_bar(&mut bar, &client, None, None, true);
    assert_eq!(bar.plan_usage, None);
}

#[test]
fn sync_attachment_images_keys_formats_noop_rev_independent_and_clear() {
    install_test_guards();
    let mut client = Client::new(unbounded_channel().0);
    client.phase = Phase::Online;
    let row_idx = client.tabs[0].chat.push("user", "screenshots".into());
    let row_key = client.tabs[0].chat.rows[row_idx].key;
    let m = make_media;
    client.tabs[0].chat.rows[row_idx].media.extend([
        m("audio", "/srv/clip.mp3", ""),
        m("image", "/srv/one.png", "first"),
        m("image", "/srv/two.jpg", "second"),
        m("image", "/srv/vec.svg", "svg"),
        m("image", "/srv/missing.png", ""),
    ]);

    let mut live = LiveState::new(GatewayPortalUpstream::offline().shared_client());
    let png = make_typed_thumb("image/png", PNG_BYTES);
    let jpg = make_typed_thumb("image/jpeg", b"jpeg-bytes");
    let svg = make_typed_thumb("image/svg+xml", b"<svg/>");
    let audio = make_typed_thumb("image/png", b"ignored");
    assert!(live.media_thumbs.insert("/srv/one.png".into(), png.clone()));
    assert!(live.media_thumbs.insert("/srv/two.jpg".into(), jpg.clone()));
    assert!(live.media_thumbs.insert("/srv/vec.svg".into(), svg));
    assert!(live.media_thumbs.insert("/srv/clip.mp3".into(), audio));

    let mut ws = LoadedWorkspace::empty(None);
    let mut shell = ShellState::default();
    let rev_before = client.tabs[0].chat.timeline_revision;
    project_client(&client, &mut live, &mut ws, &mut shell);

    let png_id = format!("row-{row_key}-media-1");
    let jpg_id = format!("row-{row_key}-media-2");
    assert_eq!(ws.transcript.attachment_images.len(), 2);
    let (gp, gj) = (
        &ws.transcript.attachment_images[&png_id],
        &ws.transcript.attachment_images[&jpg_id],
    );
    assert!(gp.format == AttachmentImageFormat::Png && Arc::ptr_eq(&gp.bytes, &png.bytes));
    assert!(gj.format == AttachmentImageFormat::Jpeg && Arc::ptr_eq(&gj.bytes, &jpg.bytes));
    // Repeated sync with matching keys, format, and Arc bytes is a no-op without rebuilding.
    let key_ptr = |w: &LoadedWorkspace| {
        w.transcript
            .attachment_images
            .get_key_value(&png_id)
            .unwrap()
            .0
            .as_ptr()
    };
    let key_ptr_before = key_ptr(&ws);
    assert!(!sync_loaded_attachment_images(
        &mut ws.transcript.attachment_images,
        &live.media_thumbs,
        client.tabs.first(),
        true,
    ));
    assert_eq!(key_ptr_before, key_ptr(&ws));

    // Updating the cache refreshes attachment_images even without bumping timeline_revision.
    let png_v2 = make_typed_thumb("image/webp", b"webp-v2");
    let third = make_typed_thumb("image/png", b"third-png");
    live.media_thumbs
        .insert("/srv/one.png".into(), png_v2.clone());
    live.media_thumbs
        .insert("/srv/missing.png".into(), third.clone());
    assert_eq!(client.tabs[0].chat.timeline_revision, rev_before);
    project_client(&client, &mut live, &mut ws, &mut shell);
    assert_eq!(ws.transcript.attachment_images.len(), 3);
    assert_eq!(
        ws.transcript.attachment_images[&png_id].format,
        AttachmentImageFormat::Webp
    );
    assert!(Arc::ptr_eq(
        &ws.transcript.attachment_images[&png_id].bytes,
        &png_v2.bytes
    ));
    assert!(Arc::ptr_eq(
        &ws.transcript.attachment_images[&format!("row-{row_key}-media-4")].bytes,
        &third.bytes
    ));

    // Offline reset clears attachment_images directly.
    reset_offline_workspace(&mut ws, false);
    assert!(ws.transcript.attachment_images.is_empty());

    // Re-populate while online, then switching to an empty tab clears it.
    project_client(&client, &mut live, &mut ws, &mut shell);
    assert_eq!(ws.transcript.attachment_images.len(), 3);
    client.tabs.push(Tab::new(1));
    client.selected = 1;
    project_client(&client, &mut live, &mut ws, &mut shell);
    assert!(ws.transcript.attachment_images.is_empty());

    // Switching back repopulates; disconnecting clears even with the same rev_key.
    client.selected = 0;
    project_client(&client, &mut live, &mut ws, &mut shell);
    assert_eq!(ws.transcript.attachment_images.len(), 3);
    client.phase = Phase::Lost;
    project_client(&client, &mut live, &mut ws, &mut shell);
    assert!(ws.transcript.attachment_images.is_empty());

    // No active tab also clears stale attachment_images.
    client.phase = Phase::Online;
    project_client(&client, &mut live, &mut ws, &mut shell);
    assert_eq!(ws.transcript.attachment_images.len(), 3);
    client.tabs.clear();
    project_client(&client, &mut live, &mut ws, &mut shell);
    assert!(ws.transcript.attachment_images.is_empty());
}

#[gpui::test]
fn sync_attachment_images_workspace_and_inline_data_url(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let mut client = Client::new(unbounded_channel().0);
    client.phase = Phase::Online;
    let row_idx = client.tabs[0].chat.push("user", "inline".into());
    let row_key = client.tabs[0].chat.rows[row_idx].key;
    client.tabs[0].chat.rows[row_idx]
        .media
        .push(make_media("image", PNG_DATA_URL, "inline"));
    let expected_id = format!("row-{row_key}-media-0");

    let opts = RuntimeOptions::default();
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        cx.set_global(ProtocolClientGlobal(client));
    });
    let win = cx.add_window(|w, cx| WingsWorkspace::new_for_options(opts, w, cx));
    win.update(cx, |ws, _w, cx| {
        ws.connection_mode = ConnectionMode::Connected;
        maybe_fetch_media_thumbs(ws, cx);
        let imgs = &ws.workspace.transcript.attachment_images;
        assert_eq!(imgs.len(), 1);
        assert_eq!(imgs[&expected_id].format, AttachmentImageFormat::Png);
        assert_eq!(imgs[&expected_id].bytes.as_ref(), PNG_BYTES);

        // Disconnected clears immediately.
        ws.connection_mode = ConnectionMode::Disconnected;
        sync_attachment_images(ws, &cx.global::<ProtocolClientGlobal>().0);
        assert!(ws.workspace.transcript.attachment_images.is_empty());

        // Fixture mode leaves fixture thumbnails untouched.
        ws.connection_mode = ConnectionMode::Fixture;
        ws.workspace.transcript.attachment_images.insert(
            "fixture-img".into(),
            AttachmentImage {
                format: AttachmentImageFormat::Png,
                bytes: Arc::from(PNG_BYTES.to_vec()),
            },
        );
        sync_attachment_images(ws, &cx.global::<ProtocolClientGlobal>().0);
        assert!(
            ws.workspace
                .transcript
                .attachment_images
                .contains_key("fixture-img")
        );
    })
    .unwrap();
}

#[test]
fn project_tabs_populates_tab_item_status_for_all_activity_states() {
    install_test_guards();
    let mut client = Client::new(unbounded_channel().0);
    client.phase = Phase::Online;

    let make_session = |id: &str, busy: bool| Session {
        id: id.into(),
        title: id.into(),
        detail: String::new(),
        active_at: 0.0,
        busy,
    };
    let make_tab = |slot: u64, stored: &str| {
        let mut t = Tab::new(slot);
        t.chat.stored = stored.into();
        t
    };

    // 0: active + unread flag -> stays Idle (active tab suppresses unread dot).
    let mut t_idle = make_tab(0, "s-idle");
    t_idle.unread = true;
    // 1: Working via tab.chat.busy.
    let mut t_working = make_tab(1, "s-work");
    t_working.chat.busy = true;
    // 2: Delegating via live_work_roster subagents.
    let t_delegating = make_tab(2, "s-deleg");
    client.live_work_roster.insert(
        "s-deleg".into(),
        LiveWorkEntry {
            subagents: 2,
            background: 0,
            tasks: Vec::new(),
        },
    );
    // 3: Background via session_extras.background.
    let t_background = make_tab(3, "s-bg");
    client.sessions.push(make_session("s-bg", false));
    client.session_extras.insert(
        "s-bg".into(),
        SessionExtras {
            background: true,
            ..Default::default()
        },
    );
    // 4: NeedsInput via pending approval (wins over busy).
    let mut t_needs = make_tab(4, "s-needs");
    t_needs.chat.busy = true;
    t_needs.chat.ask(
        json!(1),
        None,
        true,
        json!({"request_id": "apr-1", "command": "ls"}),
    );
    // 5: Unread inactive tab.
    let mut t_unread = make_tab(5, "s-unread");
    t_unread.unread = true;
    // 6: Unsaved draft tab (no session id) asking a question -> NeedsInput.
    let mut t_unsaved_ask = Tab::new(6);
    t_unsaved_ask
        .chat
        .ask(json!(2), None, false, json!({"question": "Continue?"}));
    // 7: Unsaved draft tab busy -> Working.
    let mut t_unsaved_busy = Tab::new(7);
    t_unsaved_busy.chat.busy = true;

    client.tabs = vec![
        t_idle,
        t_working,
        t_delegating,
        t_background,
        t_needs,
        t_unread,
        t_unsaved_ask,
        t_unsaved_busy,
    ];
    client.selected = 0;

    let mut live = LiveState::new(GatewayPortalUpstream::offline().shared_client());
    let mut ws = LoadedWorkspace::empty(None);
    let mut shell = ShellState::default();
    project_client(&client, &mut live, &mut ws, &mut shell);

    let expected = [
        (SessionDotState::Idle, None),
        (SessionDotState::Working, Some(TabMarkKind::Spinner)),
        (SessionDotState::Delegating, Some(TabMarkKind::Orbit)),
        (SessionDotState::Background, Some(TabMarkKind::Orbit)),
        (SessionDotState::NeedsInput, Some(TabMarkKind::NeedsInput)),
        (SessionDotState::Unread, Some(TabMarkKind::Unread)),
        (SessionDotState::NeedsInput, Some(TabMarkKind::NeedsInput)),
        (SessionDotState::Working, Some(TabMarkKind::Spinner)),
    ];
    assert_eq!(shell.tabs.len(), expected.len());
    for (idx, (want_status, want_mark)) in expected.into_iter().enumerate() {
        assert_eq!(shell.tabs[idx].status, want_status, "tab {idx} status");
        assert_eq!(resolve_tab_mark(&shell.tabs[idx]), want_mark, "tab {idx}");
    }
}

#[test]
fn fetch_media_thumb_read_data_url_six_mib_limit() {
    install_test_guards();
    assert_eq!(MAX_SINGLE_BYTES, 4 * 1024 * 1024);
    assert_eq!(MAX_READ_DATA_URL_BODY_BYTES, 6 * 1024 * 1024);
    const { assert!(MAX_READ_DATA_URL_BODY_BYTES > MAX_BASE64_BYTES + 1024) };

    // 3.5 MiB raw (3_670_016 bytes; % 3 == 2 -> single `=` pad) => ~4.67 MiB JSON > 4 MiB default.
    let raw_len: usize = 7 * 512 * 1024;
    let b64_len = raw_len.div_ceil(3) * 4;
    let large_body = format!(
        r#"{{"dataUrl":"data:image/png;base64,iVBORw0KGgoA{}="}}"#,
        "A".repeat(b64_len - 13)
    );
    assert!(large_body.len() > MAX_PROXY_BODY_BYTES);
    assert!(large_body.len() < MAX_READ_DATA_URL_BODY_BYTES);

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy = proxy_for(format!("http://{}", listener.local_addr().unwrap()));
    let handle = std::thread::spawn(move || {
        let serve = |total_len: usize, prefix: &[u8], fill: u8| {
            let (mut stream, mut req_buf) = (listener.accept().unwrap().0, [0u8; 1024]);
            let mut read = 0usize;
            while read < req_buf.len() {
                let n = stream.read(&mut req_buf[read..]).unwrap_or(0);
                if n == 0 {
                    break;
                }
                read += n;
                if req_buf[..read].windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            let hdr = format!(
                "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {total_len}\r\n\r\n"
            );
            if stream.write_all(hdr.as_bytes()).is_err() || stream.write_all(prefix).is_err() {
                return;
            }
            let mut remaining = total_len.saturating_sub(prefix.len());
            let chunk = [fill; 16 * 1024];
            while remaining > 0 {
                let n = remaining.min(chunk.len());
                if stream.write_all(&chunk[..n]).is_err() {
                    break;
                }
                remaining -= n;
            }
        };
        let base = format!(r#"{{"dataUrl":"{PNG_DATA_URL}"}}"#);
        serve(large_body.len(), large_body.as_bytes(), b' ');
        serve(MAX_READ_DATA_URL_BODY_BYTES, base.as_bytes(), b' ');
        serve(MAX_READ_DATA_URL_BODY_BYTES + 1, base.as_bytes(), b' ');
        serve(MAX_READ_DATA_URL_BODY_BYTES + 1, base.as_bytes(), b' ');
    });

    let ok = fetch_media_thumb_via_proxy(&proxy, "/srv/large.png", None, None)
        .expect("3.5 MiB raw PNG (> 4 MiB JSON) should succeed");
    assert_eq!(ok.mime, "image/png");
    assert_eq!(ok.bytes.len(), raw_len);
    assert!(ok.bytes.starts_with(PNG_BYTES) && ok.bytes[8..].iter().all(|&b| b == 0));

    let req = ProxyRequest {
        method: "GET".into(),
        path: READ_DATA_URL_PATH.into(),
        query: Some("path=%2Fsrv%2Fcap.png".into()),
        ..Default::default()
    };
    let exact = forward_read_data_url(&proxy, &req).expect("exact 6 MiB body fits limit");
    assert_eq!(exact.body.len(), MAX_READ_DATA_URL_BODY_BYTES);

    let err = forward_read_data_url(&proxy, &req).unwrap_err();
    assert_eq!(err, ProxyError::InvalidResponse("response body too large"));
    assert_eq!(
        fetch_media_thumb_via_proxy(&proxy, "/srv/over.png", None, None),
        None
    );

    handle.join().unwrap();
}

#[test]
fn media_thumb_cache_disconnect_epoch_and_failed_cap() {
    install_test_guards();
    let mut c = MediaThumbCache::default();
    c.in_flight.extend(["a.png".into(), "b.png".into()]);
    c.mark_failed("old.png".into());
    let ep = c.fetch_epoch;
    c.on_disconnect();
    assert!(c.failed.is_empty() && c.in_flight.len() == 2);
    assert_eq!(
        c.complete_fetch("a.png".into(), ep, None),
        FetchOutcome::Stale
    );
    let b = c.complete_fetch("b.png".into(), ep, Some(make_thumb(8, 1)));
    assert_eq!(b, FetchOutcome::Stale);
    assert!(c.in_flight.is_empty() && !c.failed.contains("a.png") && c.get("b.png").is_none());
    (0..=MAX_FAILED).for_each(|i| c.mark_failed(format!("f-{i}")));
    assert_eq!(c.failed.len(), MAX_FAILED);
    assert!(!c.failed.contains("f-0"));
    assert!(c.insert("f-1".into(), make_thumb(4, 2)) && !c.failed.contains("f-1"));
    c.mark_failed("x".repeat(MAX_RESPONSE_BODY_BYTES + 1));
    assert_eq!(c.failed.len(), MAX_FAILED - 1);
    let b64 = |raw: &[u8]| -> String {
        const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut s = String::new();
        for ch in raw.chunks(3) {
            let n = (u32::from(ch[0]) << 16)
                | (u32::from(*ch.get(1).unwrap_or(&0)) << 8)
                | u32::from(*ch.get(2).unwrap_or(&0));
            for i in 0..4 {
                let c = if i > ch.len() {
                    '='
                } else {
                    T[((n >> (18 - i * 6)) & 63) as usize] as char
                };
                s.push(c);
            }
        }
        s
    };
    let ok = |m: &str, b: &[u8]| decode_data_image(&format!("data:image/{m};base64,{}", b64(b)));
    let mut png = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR".to_vec();
    png.extend_from_slice(&[0, 0, 0, 100, 0, 0, 0, 50]);
    assert!(ok("png", &png).is_some());
    for (w, h) in [(0u32, 10u32), (MAX_IMAGE_DIM + 1, 1), (10_000, 10_000)] {
        png[16..20].copy_from_slice(&w.to_be_bytes());
        png[20..24].copy_from_slice(&h.to_be_bytes());
        assert_eq!(ok("png", &png), None);
    }
    assert!(ok("gif", b"GIF89a\x08\x00\x08\x00").is_some());
    assert!(ok("gif", b"GIF89a\x20\x4e\x0a\x00").is_none());
    let mut jpg = [
        0xffu8, 0xd8, 0xff, 0xc0, 0, 11, 8, 0, 16, 0, 16, 1, 1, 17, 0,
    ];
    assert!(ok("jpeg", &jpg).is_some());
    jpg[7..9].copy_from_slice(&20_000u16.to_be_bytes());
    assert!(ok("jpeg", &jpg).is_none());
    let mut v = [0u8; 30];
    v[..4].copy_from_slice(b"RIFF");
    v[8..16].copy_from_slice(b"WEBPVP8X");
    (v[24], v[27]) = (15, 15);
    assert!(ok("webp", &v).is_some());
    v[24..27].copy_from_slice(&(19_999u32.to_le_bytes()[..3]));
    assert!(ok("webp", &v).is_none());
    assert!(decode_data_image(&"x".repeat(MAX_RESPONSE_BODY_BYTES + 1)).is_none());
    v[12..16].copy_from_slice(b"VP8 ");
    v[23..30].copy_from_slice(&[0x9d, 1, 0x2a, 0x10, 0x27, 0x10, 0x27]);
    assert!(dimensions_exceed_cap("webp", &v));
    v[12..16].copy_from_slice(b"VP8L");
    v[20] = 0x2f;
    v[21..25].copy_from_slice(&(9_999u32 | (9_999u32 << 14)).to_le_bytes());
    assert!(dimensions_exceed_cap("webp", &v[..25]));
}
