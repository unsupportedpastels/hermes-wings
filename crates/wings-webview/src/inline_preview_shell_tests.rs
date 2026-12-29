// wings:loopback-only
use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
// wings:loopback-only
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

use super::super::{InlinePreviewEvent, InlinePreviewHost};
use crate::embed::PortalLoopbackServer;
use crate::embed::server::youtube_embed_page::{
    YOUTUBE_EMBED_CSP, YouTubeEmbedQuery, build_youtube_iframe_url, is_valid_youtube_id,
    parse_youtube_embed_id, parse_youtube_embed_query, render_youtube_embed_html,
};
use crate::events::BrowserEvent;
use crate::inline_preview_shell::{
    EmbedResizeOrigin, IntentAck, build_intent_ack_script, embed_outer_shell_script, intent_script,
    measurement_script, widget_outer_shell_script,
};

#[test]
fn shell_scripts_pass_node_syntax_and_origin_checks() {
    if Command::new("node").arg("--version").output().is_err() {
        return;
    }
    let hostile_tok = "abc\"'</script><script>alert(1)</script>\\\u{2028}\u{2029}";
    let scripts = [
        measurement_script(hostile_tok),
        intent_script(hostile_tok),
        widget_outer_shell_script(hostile_tok),
        embed_outer_shell_script(hostile_tok, EmbedResizeOrigin::Twitter),
        embed_outer_shell_script(hostile_tok, EmbedResizeOrigin::Instagram),
        build_intent_ack_script(
            hostile_tok,
            7,
            &IntentAck::Throttled {
                retry_after_ms: 250,
            },
        ),
    ];
    for (idx, js) in scripts.iter().enumerate() {
        assert!(!js.contains("</script>"), "raw </script> in script {idx}");
        let mut child = Command::new("node")
            .arg("--check")
            .stdin(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(js.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "node --check failed for script {idx}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    let outer = widget_outer_shell_script("tok-ok");
    let tw = embed_outer_shell_script("tok-tw", EmbedResizeOrigin::Twitter);
    let ig = embed_outer_shell_script("tok-ig", EmbedResizeOrigin::Instagram);
    let harness = r#"
const vm = require("node:vm");
const assert = require("node:assert/strict");
function run(code, mode) {
  const listeners = [];
  const sent = [];
  const frameWin = { id: "frame", postMessage() {} };
  const sandbox = {
    document: { getElementById: (id) => (id === "w" ? { contentWindow: frameWin } : null) },
    addEventListener: (ev, fn) => { if (ev === "message") listeners.push(fn); },
  };
  if (mode === "wk") sandbox.webkit = { messageHandlers: { wingsInlinePreview: { postMessage: (m) => sent.push(m) } } };
  else sandbox.chrome = { webview: { postMessage: (m) => sent.push(m) } };
  sandbox.window = sandbox;
  vm.runInNewContext(code, sandbox);
  return { fire: (e) => listeners.forEach((fn) => fn(e)), sent, frameWin };
}
const [outerCode, twCode, igCode] = process.argv.slice(1);
for (const mode of ["wk", "cw"]) {
  const h = run(outerCode, mode);
  h.fire({ source: {}, origin: "null", data: { type: "hermes-inline-preview-size", token: "tok-ok", height: 300 } });
  h.fire({ source: h.frameWin, origin: "https://evil.example", data: { type: "hermes-inline-preview-size", token: "tok-ok", height: 300 } });
  h.fire({ source: h.frameWin, origin: "null", data: { type: "hermes-inline-preview-size", token: "wrong", height: 300 } });
  assert.equal(h.sent.length, 0);
  h.fire({ source: h.frameWin, origin: "null", data: { type: "hermes-inline-preview-size", token: "tok-ok", height: 320 } });
  assert.equal(h.sent.length, 1);
  if (mode === "cw") assert.equal(h.sent[0].handler, "wingsInlinePreview");
}
const t = run(twCode, "wk");
t.fire({ source: t.frameWin, origin: "https://evil.example", data: { "twttr.embed": { method: "twttr.private.resize", params: [{ height: 410 }] } } });
assert.equal(t.sent.length, 0);
t.fire({ source: t.frameWin, origin: "https://platform.twitter.com", data: { "twttr.embed": { method: "twttr.private.resize", params: [{ height: 410 }] } } });
assert.equal(t.sent.length, 1);
const g = run(igCode, "wk");
g.fire({ source: g.frameWin, origin: "https://evil.example", data: JSON.stringify({ type: "MEASURE", details: { height: 520 } }) });
assert.equal(g.sent.length, 0);
g.fire({ source: g.frameWin, origin: "https://www.instagram.com", data: JSON.stringify({ type: "MEASURE", details: { height: 520 } }) });
assert.equal(g.sent.length, 1);
"#;
    let out = Command::new("node")
        .args(["-e", harness, &outer, &tw, &ig])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "node vm harness failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn send_raw_http(
    addr: SocketAddr,
    method: &str,
    target: &str,
    extra_headers: &str,
) -> (u16, HashMap<String, String>, String) {
    let timeout = Duration::from_secs(2);
    // wings:loopback-only
    let mut stream = TcpStream::connect_timeout(&addr, timeout).unwrap();
    stream.set_read_timeout(Some(timeout)).unwrap();
    stream.set_write_timeout(Some(timeout)).unwrap();
    let req = format!(
        "{method} {target} HTTP/1.1\r\nHost: {addr}\r\n{extra_headers}Connection: close\r\n\r\n"
    );
    stream.write_all(req.as_bytes()).unwrap();
    stream.flush().unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).unwrap();
    let sep = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let head = std::str::from_utf8(&raw[..sep]).unwrap();
    let mut lines = head.split("\r\n");
    let status = lines
        .next()
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse::<u16>()
        .unwrap();
    let mut headers = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
        }
    }
    let body = String::from_utf8_lossy(&raw[sep + 4..]).into_owned();
    (status, headers, body)
}

#[test]
fn youtube_loopback_wrapper_validation_and_headers() {
    assert!(is_valid_youtube_id("dQw4w9WgXcQ"));
    assert!(is_valid_youtube_id("aB0_cD1-eF2"));
    for bad in [
        "",
        "short",
        "twelvechars1",
        "bad/char123",
        "bad%2012345",
        "bad?1234567",
    ] {
        assert!(!is_valid_youtube_id(bad), "accepted {bad}");
    }
    assert_eq!(
        parse_youtube_embed_id("/__wings/youtube/dQw4w9WgXcQ"),
        Some("dQw4w9WgXcQ")
    );
    assert_eq!(parse_youtube_embed_id("/__wings/youtube/"), None);
    assert_eq!(
        parse_youtube_embed_id("/__wings/youtube/dQw4w9WgXcQ/extra"),
        None
    );

    assert_eq!(
        parse_youtube_embed_query(None),
        Some(YouTubeEmbedQuery::default())
    );
    assert_eq!(
        parse_youtube_embed_query(Some("start=42&modestbranding=0&rel=1")),
        Some(YouTubeEmbedQuery {
            modestbranding: 0,
            rel: 1,
            start: Some(42)
        })
    );
    for bad_q in [
        "evil=1",
        "start=1&start=2",
        "modestbranding=2",
        "rel=yes",
        "start=-1",
        "start=abc",
        "start=99999999999",
        "start=1%30",
    ] {
        assert_eq!(
            parse_youtube_embed_query(Some(bad_q)),
            None,
            "accepted {bad_q}"
        );
    }
    assert_eq!(
        build_youtube_iframe_url("dQw4w9WgXcQ", YouTubeEmbedQuery::default()).as_deref(),
        Some("https://www.youtube-nocookie.com/embed/dQw4w9WgXcQ?modestbranding=1&rel=0")
    );
    assert!(render_youtube_embed_html("bad", YouTubeEmbedQuery::default()).is_none());

    let dir: PathBuf = std::env::temp_dir().join(format!(
        "wings-yt-wrapper-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("index.html"), b"<!doctype html><html></html>").unwrap();
    let _port_lock = crate::embed::server::lock_preferred_port_range();
    let srv = PortalLoopbackServer::start(dir.clone()).unwrap();
    let addr = srv.addr().unwrap();

    let (status, headers, body) =
        send_raw_http(addr, "GET", "/__wings/youtube/dQw4w9WgXcQ?start=42", "");
    assert_eq!(status, 200);
    assert_eq!(
        headers.get("content-type").map(String::as_str),
        Some("text/html; charset=utf-8")
    );
    assert_eq!(
        headers.get("cache-control").map(String::as_str),
        Some("no-store")
    );
    assert_eq!(
        headers.get("x-content-type-options").map(String::as_str),
        Some("nosniff")
    );
    assert_eq!(
        headers.get("referrer-policy").map(String::as_str),
        Some("strict-origin-when-cross-origin")
    );
    assert_eq!(
        headers.get("content-security-policy").map(String::as_str),
        Some(YOUTUBE_EMBED_CSP)
    );
    assert!(!headers.contains_key("x-frame-options"));
    assert!(body.contains(
        "https://www.youtube-nocookie.com/embed/dQw4w9WgXcQ?modestbranding=1&amp;rel=0&amp;start=42"
    ));

    let (st_iframe, _, _) = send_raw_http(
        addr,
        "GET",
        "/__wings/youtube/dQw4w9WgXcQ",
        "Sec-Fetch-Site: cross-site\r\nSec-Fetch-Dest: iframe\r\n",
    );
    assert_eq!(st_iframe, 200);
    let (st_doc, _, _) = send_raw_http(
        addr,
        "GET",
        "/__wings/youtube/dQw4w9WgXcQ",
        "Sec-Fetch-Site: cross-site\r\nSec-Fetch-Dest: document\r\n",
    );
    assert_eq!(st_doc, 403);
    let (st_origin, _, _) = send_raw_http(
        addr,
        "GET",
        "/__wings/youtube/dQw4w9WgXcQ",
        "Origin: https://evil.example\r\n",
    );
    assert_eq!(st_origin, 403);
    let (st_post, _, _) = send_raw_http(
        addr,
        "POST",
        "/__wings/youtube/dQw4w9WgXcQ",
        "Content-Length: 0\r\n",
    );
    assert_eq!(st_post, 405);
    let (st_head, _, head_body) = send_raw_http(addr, "HEAD", "/__wings/youtube/dQw4w9WgXcQ", "");
    assert_eq!(st_head, 200);
    assert!(head_body.is_empty());
    let (st_bad_id, _, body_bad_id) = send_raw_http(addr, "GET", "/__wings/youtube/short", "");
    assert_eq!(st_bad_id, 400);
    assert!(body_bad_id.contains("invalid_video_id"));
    let (st_bad_q, _, body_bad_q) =
        send_raw_http(addr, "GET", "/__wings/youtube/dQw4w9WgXcQ?foo=bar", "");
    assert_eq!(st_bad_q, 400);
    assert!(body_bad_q.contains("invalid_query"));

    // BrowserEvent::PopupDenied forwards through drain_events.
    let mut host = InlinePreviewHost::new();
    let bh = host.build_browser_host();
    (bh.on_event)(&BrowserEvent::PopupDenied {
        origin: "https://x.test".into(),
    });
    assert_eq!(
        host.drain_events(),
        vec![InlinePreviewEvent::PopupDenied {
            origin: "https://x.test".into()
        }]
    );

    drop(srv);
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn failed_init_evicts_slot_before_same_key_retry() {
    use std::cell::RefCell;
    use std::rc::Rc;

    use super::super::InlineWidgetMount;
    use super::{TrackedBackend, make_theme, scope};
    use crate::preview_host::DropProbe;
    use crate::{BrowserHost, RecordingWebView};

    let mut host = InlinePreviewHost::new();
    let sc = scope(1, "default", Some("s1"));
    let log = Rc::new(RefCell::new(Vec::new()));
    let hosts: Rc<RefCell<Vec<BrowserHost>>> = Rc::new(RefCell::new(Vec::new()));
    let theme = make_theme();
    let mount_one = |host: &mut InlinePreviewHost, label| {
        let req = InlineWidgetMount {
            key: "w1",
            doc_html: "<p>x</p>",
            theme: &theme,
            initial_height: None,
            scope: sc.clone(),
        };
        let (h_ref, l_ref) = (Rc::clone(&hosts), Rc::clone(&log));
        host.mount_widget_with(req, move |cfg, opts, bh| {
            h_ref.borrow_mut().push(bh.clone());
            let inner = RecordingWebView::with_options(cfg, opts, bh);
            let scripts = Rc::new(RefCell::new(Vec::new()));
            Ok((
                Box::new(TrackedBackend {
                    inner,
                    drop_log: l_ref,
                    label,
                    scripts,
                }),
                None,
            ))
        })
        .unwrap();
    };
    let fail = |idx: usize, reason: &str, runtime_missing| {
        (hosts.borrow()[idx].on_event)(&BrowserEvent::InitFailed {
            reason: reason.into(),
            runtime_missing,
        });
    };
    mount_one(&mut host, "b1");
    host.set_native_view_probe(DropProbe::new("n1", Rc::clone(&log)));
    fail(0, "boom", false);
    assert_eq!(
        host.drain_events(),
        vec![InlinePreviewEvent::InitFailed {
            reason: "boom".into()
        }]
    );
    assert_eq!(host.view_count(), 0);
    assert_eq!(*log.borrow(), vec!["n1", "b1"]);
    mount_one(&mut host, "b2");
    assert_eq!(hosts.borrow().len(), 2);
    // Direct same-key retry without draining first evicts the failed slot.
    fail(1, "retry", false);
    mount_one(&mut host, "b3");
    assert_eq!(hosts.borrow().len(), 3);
    assert_eq!(*log.borrow(), vec!["n1", "b1", "b2"]);
    assert!(host.drain_events().is_empty());
    // Healthy same-key mount still reuses the slot; RuntimeMissing also evicts.
    mount_one(&mut host, "unused");
    assert_eq!(hosts.borrow().len(), 3);
    fail(2, "missing", true);
    assert_eq!(
        host.drain_events(),
        vec![InlinePreviewEvent::RuntimeMissing]
    );
    assert_eq!(host.view_count(), 0);
    assert_eq!(*log.borrow(), vec!["n1", "b1", "b2", "b3"]);
}
