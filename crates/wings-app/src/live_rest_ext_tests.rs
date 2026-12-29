#[path = "live_rest_request_cases.rs"]
mod cases;
use super::*;
use crate::install_test_guards;
use cases::*;
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, RwLock};
use std::thread::JoinHandle;
use wings_protocol::api::Connection;
use wings_protocol::http_proxy::{
    HttpProxyClient, MAX_DOWNLOAD_BODY_BYTES, MAX_PROXY_BODY_BYTES, MAX_UPLOAD_FILE_BYTES,
};

struct Cap {
    line: String,
    headers: String,
    body: Vec<u8>,
}
struct Reply {
    status: &'static str,
    ct: &'static str,
    extra: Vec<(&'static str, &'static str)>,
    body: Vec<u8>,
}
fn jrep(status: &'static str, body: &Value) -> Reply {
    let body = serde_json::to_vec(body).unwrap();
    Reply {
        status,
        ct: "application/json",
        extra: Vec::new(),
        body,
    }
}
fn ok(body: Value) -> Reply {
    jrep("200 OK", &body)
}
fn raw(status: &'static str, ct: &'static str, body: Vec<u8>) -> Reply {
    Reply {
        status,
        ct,
        extra: Vec::new(),
        body,
    }
}
fn read_req(stream: &mut impl Read) -> Cap {
    let (mut buf, mut chunk, mut head_end, mut clen) = (Vec::new(), [0u8; 4096], None, 0usize);
    loop {
        if head_end.is_some_and(|e| buf.len() >= e + clen) {
            break;
        }
        let n = stream.read(&mut chunk).unwrap_or(0);
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if head_end.is_none()
            && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
        {
            for l in String::from_utf8_lossy(&buf[..pos]).lines().skip(1) {
                if let Some((k, v)) = l.split_once(':')
                    && k.trim().eq_ignore_ascii_case("content-length")
                {
                    clen = v.trim().parse().unwrap_or(0);
                }
            }
            head_end = Some(pos + 4);
        }
    }
    let end = head_end.unwrap_or(buf.len());
    let head = String::from_utf8_lossy(&buf[..end.saturating_sub(4)]).into_owned();
    let (line, rest) = head.split_once("\r\n").unwrap_or((&head, ""));
    let body = buf[end..end.saturating_add(clen).min(buf.len())].to_vec();
    Cap {
        line: line.to_owned(),
        headers: rest.to_ascii_lowercase(),
        body,
    }
}
fn serve(replies: Vec<Reply>) -> (String, JoinHandle<Vec<Cap>>) {
    let l = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let url = format!("http://{}", l.local_addr().expect("addr"));
    let h = std::thread::spawn(move || {
        replies.into_iter().map(|r| {
            let (mut s, _) = l.accept().expect("accept");
            let cap = read_req(&mut s);
            let mut hd = format!(
                "HTTP/1.1 {}\r\nConnection: close\r\nContent-Type: {}\r\nContent-Length: {}\r\n",
                r.status, r.ct, r.body.len()
            );
            for (k, v) in r.extra { hd.push_str(&format!("{k}: {v}\r\n")); }
            hd.push_str("\r\n");
            let _ = s.write_all(hd.as_bytes());
            let _ = s.write_all(&r.body);
            cap
        }).collect()
    });
    (url, h)
}
fn client(url: String, token: &str) -> HttpProxyClient {
    let mut c = Connection::default();
    (c.url, c.token) = (url, token.into());
    HttpProxyClient::new(c).expect("proxy client")
}
fn bj(c: &Cap) -> Value {
    serde_json::from_slice(&c.body).expect("json body")
}
fn is_bad<T>(r: &Res<T>) -> bool {
    matches!(r, Err(RestError::InvalidInput(_)))
}
fn is_bad_resp<T>(r: &Res<T>) -> bool {
    matches!(r, Err(RestError::InvalidResponse(_)))
}
fn ff<'a>(path: &'a str, max_bytes: usize) -> FileFetchParams<'a> {
    FileFetchParams {
        path,
        session_id: None,
        ticket: None,
        range: None,
        max_bytes,
    }
}

#[test]
fn target_snapshot_pins_gateway_across_swap_and_validates_scope() {
    install_test_guards();
    let (ua, ha) = serve(vec![ok(json!({"ok":true})), ok(json!({"ok":true}))]);
    let (ub, _hb) = serve(vec![]);
    let shared: SharedHttpProxy = Arc::new(RwLock::new(Some(client(ua.clone(), "tok-alpha-91"))));
    let snap = RestTarget::from_shared(&shared, 7, Some(" ops team "), Some("conn-a"))
        .unwrap()
        .unwrap();
    assert_eq!(
        (snap.profile.as_deref(), snap.connection_id.as_deref()),
        (Some("ops team"), Some("conn-a"))
    );
    assert!(!snap.is_stale_shared(&shared, 7));
    *shared.write().unwrap() = Some(client(ub, "tok-beta-92"));
    assert!(snap.is_stale_shared(&shared, 7) && snap.is_stale_shared(&shared, 8));
    assert!(snap.is_stale_shared(&Arc::new(RwLock::new(Some(client(ua, "tok-alpha-91")))), 8));
    let empty: SharedHttpProxy = Arc::new(RwLock::new(None));
    assert!(snap.is_stale_shared(&empty, 7));
    assert!(
        RestTarget::from_shared(&empty, 1, None, None)
            .unwrap()
            .is_none()
    );

    let rel = snap.clone();
    let r1 = snap
        .spawn_blocking("wings-test-stt", |t| set_stt_lease(t, "mic:1", true))
        .unwrap();
    assert!(r1.recv_blocking().unwrap().is_ok());
    let r2 = rel
        .spawn_blocking("bad\nname", |t| set_stt_lease(t, "mic:1", false))
        .unwrap();
    assert!(r2.recv_blocking().unwrap().is_ok());

    let reqs = ha.join().unwrap();
    assert_eq!(reqs.len(), 2);
    for r in &reqs {
        assert!(
            r.line
                .starts_with("POST /api/audio/stt-lease?profile=ops%20team ")
        );
        assert!(r.headers.contains("x-hermes-session-token: tok-alpha-91"));
        assert!(!r.headers.contains("x-hermes-profile:"));
    }
    assert_eq!(bj(&reqs[0]), json!({"lease":"mic:1","active":true}));
    assert_eq!(bj(&reqs[1]), json!({"lease":"mic:1","active":false}));

    let c = client("http://127.0.0.1:1".into(), "");
    assert_eq!(
        RestTarget::new(c.clone(), Some("  "), Some(""), 0)
            .unwrap()
            .profile,
        None
    );
    for s in ["a/b", "a\\b", "..", "a..b", "x\0y", "x\ny"] {
        assert!(is_bad(&RestTarget::new(c.clone(), Some(s), None, 0)));
        assert!(is_bad(&RestTarget::new(c.clone(), None, Some(s), 0)));
    }
    assert!(is_bad(&RestTarget::new(
        c.clone(),
        Some(&"a".repeat(257)),
        None,
        0
    )));
    assert!(is_bad(&RestTarget::new(
        c.clone(),
        None,
        Some(&"a".repeat(129)),
        0
    )));
    assert_eq!(
        RestTarget::for_client(c)
            .with_profile(Some("research"))
            .unwrap()
            .profile
            .as_deref(),
        Some("research")
    );
}

#[test]
fn audio_routes_encode_profile_and_preserve_sdp_crlf() {
    install_test_guards();
    let (u, h) = serve(vec![
        ok(json!({"available":true,"voices":[]})),
        ok(json!({"ok":true,"mode":"gpt-live"})),
        ok(json!({"ok":true,"release_id":"rel-1"})),
        ok(json!({"ok":true})),
        ok(json!({"models":[]})),
        ok(json!({"models":[]})),
    ]);
    let t = RestTarget::new(client(u, ""), Some("voice lab"), None, 1).unwrap();
    assert_eq!(fetch_elevenlabs_voices(&t).unwrap()["available"], true);
    assert_eq!(fetch_voice_live_status(&t).unwrap()["mode"], "gpt-live");
    let sdp = "v=0\r\no=- 1 1 IN IP4 127.0.0.1\r\ns=-\r\n";
    let hist = [json!({"role":"user","text":"hi"})];
    let p = VoiceLiveSessionParams {
        engine: None,
        sdp: Some(sdp),
        history: Some(&hist),
        model: Some("m-1"),
        voice: Some("alloy"),
        resume_handle: Some("rh-2"),
        no_search: true,
    };
    assert_eq!(
        create_voice_live_session(&t, &p).unwrap()["release_id"],
        "rel-1"
    );
    assert_eq!(
        release_voice_live_session(&t, Some("gemini-live"), "rel-1").unwrap()["ok"],
        true
    );
    assert!(fetch_gemini_live_models(&t, true).is_ok());
    assert!(fetch_gemini_live_models(&RestTarget::for_client(t.client.clone()), false).is_ok());
    let reqs = h.join().unwrap();
    assert!(
        reqs[0]
            .line
            .starts_with("GET /api/audio/elevenlabs/voices?profile=voice%20lab ")
    );
    assert!(
        reqs[1]
            .line
            .starts_with("GET /api/audio/voice-live/status?profile=voice%20lab ")
    );
    assert!(
        reqs[2]
            .line
            .starts_with("POST /api/audio/voice-live/session?profile=voice%20lab ")
    );
    let sb = bj(&reqs[2]);
    assert_eq!(
        sb,
        json!({"engine":"gpt-live","sdp":sdp,"history":hist,"model":"m-1","voice":"alloy","resume_handle":"rh-2","no_search":true})
    );
    assert_eq!(
        bj(&reqs[3]),
        json!({"engine":"gemini-live","release_id":"rel-1"})
    );
    assert!(reqs[4].line.starts_with(
        "GET /api/audio/voice-live/gemini/models?include_all=true&profile=voice%20lab "
    ));
    assert!(
        reqs[5]
            .line
            .starts_with("GET /api/audio/voice-live/gemini/models ")
    );
    assert!(is_bad(&set_stt_lease(&t, "  ", true)));
    assert!(is_bad(&release_voice_live_session(&t, None, "")));
}

#[test]
fn chat_uploads_and_workspaces_validate_and_frame_multipart() {
    install_test_guards();
    let (u, h) = serve(vec![
        ok(json!({"ok":true,"path":"/u/1","size":5})),
        ok(json!({"ok":true,"path":"/u/2"})),
        ok(json!({"ok":true,"path":"/u/3"})),
        ok(json!({"repos":[],"scan_enabled":true})),
        ok(json!({"repos":[]})),
    ]);
    let t = RestTarget::new(client(u, ""), Some("ops"), None, 1).unwrap();
    let bytes = b"a\0b\r\n";
    let up = upload_chat_file(
        &t,
        "../../dir/bad\";\nname.bin",
        Some("application/octet-stream"),
        bytes,
    )
    .unwrap();
    assert_eq!(up["path"], "/u/1");
    assert_eq!(
        upload_chat_image(&t, "data:image/png;base64,iVBORw==", Some("../shot\".png")).unwrap()["path"],
        "/u/2"
    );
    assert_eq!(
        upload_chat_media(&t, "data:video/mp4;base64,AAAA", None).unwrap()["path"],
        "/u/3"
    );
    assert!(fetch_chat_workspaces(&t, true).is_ok());
    assert!(fetch_chat_workspaces(&RestTarget::for_client(t.client.clone()), false).is_ok());
    let reqs = h.join().unwrap();
    assert!(
        reqs[0]
            .line
            .starts_with("POST /api/chat/file-upload?profile=ops ")
    );
    assert!(
        reqs[0]
            .headers
            .contains("content-type: multipart/form-data; boundary=----wings-upload-")
    );
    assert!(String::from_utf8_lossy(&reqs[0].body).contains("filename=\"badname.bin\""));
    assert!(reqs[0].body.windows(bytes.len()).any(|w| w == bytes));
    assert_eq!(
        bj(&reqs[1]),
        json!({"data_url":"data:image/png;base64,iVBORw==","filename":"shot.png"})
    );
    assert_eq!(
        bj(&reqs[2]),
        json!({"data_url":"data:video/mp4;base64,AAAA"})
    );
    assert!(
        reqs[3]
            .line
            .starts_with("GET /api/chat/workspaces?scan=1&profile=ops ")
    );
    assert!(reqs[4].line.starts_with("GET /api/chat/workspaces "));
    assert_eq!(safe_filename(".."), "attachment");
    assert!(is_bad(&upload_chat_file(
        &t,
        "a.txt",
        Some("text/plain\r\nX: 1"),
        b"hi"
    )));
    assert!(is_bad(&upload_chat_file(
        &t,
        "big.bin",
        None,
        &vec![b'x'; MAX_UPLOAD_FILE_BYTES + 1]
    )));
    for d in [
        "",
        "https://example.test/a.png",
        "data:image/png,raw",
        "data:image/png;base64,",
        "data:image/png;base64,AA\nBB",
    ] {
        assert!(is_bad(&upload_chat_image(&t, d, None)), "{d:?}");
    }
    let huge = format!("data:image/png;base64,{}", "A".repeat(MAX_PROXY_BODY_BYTES));
    assert!(is_bad(&upload_chat_image(&t, &huge, None)));
}

#[test]
fn fs_files_and_git_routes_validate_and_encode() {
    install_test_guards();
    let mut part = raw("206 Partial Content", "video/mp4", b"DATA".to_vec());
    part.extra = vec![
        ("Content-Range", "bytes 0-3/10"),
        ("Accept-Ranges", "bytes"),
        ("ETag", "\"e1\""),
    ];
    let (u, h) = serve(vec![
        ok(json!({"path":"/w/a.md","size":12,"mtimeMs":123.5})),
        ok(json!({"path":"/w/b.md"})),
        ok(json!({})),
        ok(json!({"ok":true})),
        ok(json!({"formats":{"pdf":{"available":true}}})),
        ok(json!({"ok":true,"out_dir":"/w/out"})),
        ok(json!({"cwd":"/w","branch":"main"})),
        ok(json!({"ticket":"tkt_123.abc-Z"})),
        raw("200 OK", "application/octet-stream", b"hello".to_vec()),
        part,
        ok(json!({"path":"/w/new"})),
        ok(json!({"diff":"+hi\n"})),
        ok(json!({"path":"/w/bad"})),
        ok(json!({"ticket":"bad ticket!"})),
        jrep("405 Method Not Allowed", &json!({"detail":"no rename"})),
        raw("200 OK", "application/octet-stream", vec![0u8; 65]),
    ]);
    let t = RestTarget::new(client(u, ""), Some("work"), None, 1).unwrap();
    assert_eq!(
        stat_fs_path(&t, "/w/a b.md", Some("sess/1")).unwrap()["size"],
        12
    );
    assert_eq!(rename_fs_path(&t, "/w/a.md", " b.md ").unwrap(), "/w/b.md");
    assert_eq!(rename_fs_path(&t, "/w/a.md", "c.md").unwrap(), "/w/a.md");
    assert_eq!(
        write_fs_text(&t, "/w/a.md", "line1\n\tline2", Some("s1")).unwrap(),
        "/w/a.md"
    );
    assert!(preflight_report_export(&t, "/w/r.md", Some("s1")).is_ok());
    let fmts = [ReportFormat::Pdf, ReportFormat::Md, ReportFormat::Pdf];
    assert!(export_report(&t, "/w/r.md", "# hi", &fmts, Some("s1")).is_ok());
    assert_eq!(fetch_default_cwd(&t).unwrap()["branch"], "main");
    let tk = mint_file_ticket(&t, FileTicketRoute::Stream, "/w/v.mp4", Some("s1")).unwrap();
    let dl = download_fs_file(
        &t,
        &FileFetchParams {
            ticket: Some(&tk),
            ..ff("/w/f.bin", 1024)
        },
    )
    .unwrap();
    assert_eq!((dl.status, dl.body.as_slice()), (200, b"hello".as_slice()));
    let sp = stream_file(
        &t,
        &FileFetchParams {
            session_id: Some("s1"),
            range: Some("bytes=0-3"),
            ..ff("/w/v.mp4", 1024)
        },
    )
    .unwrap();
    assert_eq!(
        (
            sp.status,
            sp.header("content-range"),
            sp.header("accept-ranges"),
            sp.header("etag")
        ),
        (206, Some("bytes 0-3/10"), Some("bytes"), Some("\"e1\""))
    );
    assert_eq!(mkdir_files(&t, "/w/new").unwrap(), "/w/new");
    assert_eq!(
        fetch_git_file_diff(&t, "/repo", "src/a b.rs").unwrap(),
        "+hi\n"
    );
    assert!(is_bad_resp(&stat_fs_path(&t, "/w/bad", None)));
    assert!(is_bad_resp(&mint_file_ticket(
        &t,
        FileTicketRoute::Download,
        "/w/f",
        None
    )));
    let e405 = rename_fs_path(&t, "/w/a", "b").unwrap_err();
    assert!(e405.is_missing_route() && e405.status() == Some(405));
    assert!(is_bad_resp(&download_fs_file(&t, &ff("/w/big", 64))));
    let reqs = h.join().unwrap();
    assert!(
        reqs[0]
            .line
            .starts_with("GET /api/fs/stat?path=%2Fw%2Fa%20b.md&profile=work&session_id=sess%2F1 ")
    );
    assert_eq!(bj(&reqs[1]), json!({"path":"/w/a.md","name":"b.md"}));
    assert_eq!(
        bj(&reqs[3]),
        json!({"path":"/w/a.md","content":"line1\n\tline2","session_id":"s1"})
    );
    assert!(reqs[4].line.starts_with(
        "GET /api/fs/export-report/preflight?path=%2Fw%2Fr.md&profile=work&session_id=s1 "
    ));
    assert_eq!(bj(&reqs[5])["formats"], json!(["pdf", "md"]));
    assert_eq!(
        bj(&reqs[7]),
        json!({"route":"stream","path":"/w/v.mp4","profile":"work","session_id":"s1"})
    );
    assert!(
        reqs[8].line.starts_with(
            "GET /api/fs/download?path=%2Fw%2Ff.bin&profile=work&ticket=tkt_123.abc-Z "
        )
    );
    assert!(
        reqs[9]
            .line
            .starts_with("GET /api/files/stream?path=%2Fw%2Fv.mp4&profile=work&session_id=s1 ")
    );
    assert!(reqs[9].headers.contains("range: bytes=0-3"));
    assert!(
        reqs[10]
            .line
            .starts_with("POST /api/files/mkdir?profile=work ")
    );
    assert!(
        reqs[11]
            .line
            .starts_with("GET /api/git/file-diff?path=%2Frepo&file=src%2Fa%20b.rs ")
    );
    for n in ["", " ", ".", "..", "a/b", "a\\b", "a\0b"] {
        assert!(is_bad(&rename_fs_path(&t, "/w/a", n)));
    }
    assert!(is_bad(&export_report(&t, "/w/r.md", "x", &[], None)));
    assert!(is_bad(&download_fs_file(&t, &ff("/w/f", 0))));
    assert!(is_bad(&download_fs_file(
        &t,
        &ff("/w/f", MAX_DOWNLOAD_BODY_BYTES + 1)
    )));
    for r in ["bytes=", "items=0-1", "bytes=0-1\r\nX: y", "bytes=é"] {
        assert!(is_bad(&stream_file(
            &t,
            &FileFetchParams {
                range: Some(r),
                ..ff("/w/f", 64)
            }
        )));
    }
    assert!(is_bad(&stream_file(
        &t,
        &FileFetchParams {
            ticket: Some("bad tk"),
            ..ff("/w/f", 64)
        }
    )));
}

#[test]
fn media_proxy_sessions_updates_logs_and_bounds() {
    install_test_guards();
    let png_du = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==";
    let long_err = format!("{} tok-secret-77 Bearer xyz", "é".repeat(200));
    let (u, h) = serve(vec![
        ok(json!({"data_url": png_du})),
        ok(json!({"dataUrl": png_du})),
        ok(json!(png_du)),
        ok(json!({"data_url": "data:image/png;base64,/9j/4A=="})),
        ok(json!({"results":[]})),
        ok(json!({"ok":true,"profile":"ops","stamped":3})),
        ok(json!({"ok":true,"profile":"default","stamped":0})),
        ok(json!({"pull_requests":{},"scanned":["s1","s2"]})),
        ok(json!({"ok":true})),
        ok(json!({"ok":true})),
        ok(json!({"active_work":[],"count":0})),
        ok(json!({"ok":true})),
        jrep("409 Conflict", &json!({"detail":{"message": long_err}})),
        ok(json!({"channel":"canary"})),
        ok(json!({"behind":0})),
        jrep("404 Not Found", &json!({"detail":"none"})),
        ok(json!({"ok":true})),
        ok(json!({"file":"agent","lines":[]})),
        raw(
            "200 OK",
            "application/json",
            vec![b' '; MAX_TICKET_JSON_BYTES + 1],
        ),
    ]);
    let c = client(u, "tok-secret-77");
    let t = RestTarget::new(c.clone(), Some("ops"), None, 1).unwrap();
    let plain = RestTarget::for_client(c.clone());
    assert_eq!(
        fetch_media_proxy_data_url(&t, "https://cdn.example.test/a%20b.png?k=1&v=2").unwrap(),
        png_du
    );
    assert_eq!(
        fetch_media_proxy_data_url(&t, "http://cdn.example.test/x.png").unwrap(),
        png_du
    );
    assert_eq!(
        fetch_media_proxy_thumb(&t, "https://cdn.example.test/x.png")
            .unwrap()
            .mime,
        "image/png"
    );
    assert!(fetch_media_proxy_thumb(&t, "https://cdn.example.test/spoof.png").is_none());
    assert!(mf::fetch_media_thumb(&c, "https://cdn.example.test/x.png", None, None).is_none());
    for bu in [
        "",
        "file:///etc/passwd",
        "javascript:alert(1)",
        "https://",
        "https://u@example.test/a.png",
        "https://example.test/a b.png",
        "https://example.test/a\nb",
    ] {
        assert!(is_bad(&fetch_media_proxy_data_url(&t, bu)));
    }
    let blank_q = SessionSearchQuery {
        query: "  ",
        ..Default::default()
    };
    assert_eq!(
        search_sessions(&t, &blank_q).unwrap(),
        json!({"results":[]})
    );
    let sq = SessionSearchQuery {
        query: "a&b=c",
        limit: Some(999),
        source: Some("cli"),
        sources: Some("cli,web"),
        exclude_sources: Some("cron"),
    };
    assert!(search_sessions(&t, &sq).is_ok());
    assert_eq!(
        (
            backfill_session_owners(&t).unwrap()["stamped"].as_u64(),
            backfill_session_owners(&plain).unwrap()["stamped"].as_u64()
        ),
        (Some(3), Some(0))
    );
    assert_eq!(
        scan_session_pull_requests(&t, &["", " "]).unwrap(),
        json!({"pull_requests":{},"scanned":[]})
    );
    assert!(scan_session_pull_requests(&t, &["s1", " s1 ", "s2", ""]).is_ok());
    assert!(start_hermes_update(&t, &UpdateParams::default()).is_ok());
    assert!(
        start_hermes_update(
            &t,
            &UpdateParams {
                force: true,
                escalate: true,
                action_id: Some("a1")
            }
        )
        .is_ok()
    );
    assert!(
        shared_runtime()
            .unwrap()
            .block_on(async { fetch_update_active_work(&t) })
            .is_ok()
    );
    assert!(cancel_hermes_update(&t, None).is_ok());
    let e409 = cancel_hermes_update(&t, Some("a1")).unwrap_err();
    let msg = e409.to_string();
    assert!(
        e409.status() == Some(409)
            && !msg.contains("tok-secret-77")
            && !msg.contains("xyz")
            && msg.len() <= 270
    );
    assert!(set_hermes_update_channel(&t, UpdateChannel::Canary).is_ok());
    assert!(check_hermes_update(&t, true).is_ok());
    assert!(fetch_update_receipt(&t).unwrap_err().is_missing_route());
    assert!(restart_gateway(&t).is_ok());
    let lq = LogsQuery {
        file: Some("agent"),
        lines: Some(0),
        level: Some("ALL"),
        component: Some("all"),
        search: Some("err 1"),
    };
    assert!(fetch_logs(&t, &lq).is_ok());
    assert!(is_bad_resp(&mint_file_ticket(
        &t,
        FileTicketRoute::Download,
        "/w/f",
        None
    )));
    let reqs = h.join().unwrap();
    assert!(reqs[0].line.starts_with(
        "GET /api/media/proxy?url=https%3A%2F%2Fcdn.example.test%2Fa%2520b.png%3Fk%3D1%26v%3D2 "
    ));
    assert!(reqs[4].line.starts_with("GET /api/sessions/search?q=a%26b%3Dc&limit=100&profile=ops&source=cli&sources=cli%2Cweb&exclude_sources=cron "));
    assert_eq!(
        (bj(&reqs[5]), bj(&reqs[6])),
        (json!({"profile":"ops"}), json!({}))
    );
    assert_eq!(bj(&reqs[7]), json!({"ids":["s1","s2"]}));
    assert!(
        reqs[8].body.is_empty()
            && bj(&reqs[9]) == json!({"force":true,"escalate":true,"action_id":"a1"})
    );
    assert!(
        reqs[10]
            .line
            .starts_with("GET /api/hermes/update/active-work ")
    );
    assert!(reqs[11].body.is_empty() && bj(&reqs[12]) == json!({"action_id":"a1"}));
    assert!(
        reqs[13]
            .line
            .starts_with("POST /api/hermes/update/channel?profile=ops ")
            && bj(&reqs[13]) == json!({"channel":"canary"})
    );
    assert!(
        reqs[14]
            .line
            .starts_with("GET /api/hermes/update/check?force=true&profile=ops ")
    );
    assert!(reqs[15].line.starts_with("GET /api/hermes/update/receipt "));
    assert!(
        reqs[16]
            .line
            .starts_with("POST /api/gateway/restart?profile=ops ")
            && reqs[16].body.is_empty()
    );
    assert!(
        reqs[17]
            .line
            .starts_with("GET /api/logs?file=agent&lines=1&search=err%201&profile=ops ")
    );
    assert_eq!(
        RestError::HttpStatus {
            status: 500,
            detail: None
        }
        .to_string(),
        "HTTP 500"
    );

    // Verify PR scan cap at MAX_PR_SCAN_IDS and search limit clamp at 1.
    let (u2, h2) = serve(vec![
        ok(json!({"pull_requests":{},"scanned":[]})),
        ok(json!({"results":[]})),
    ]);
    let t2 = RestTarget::for_client(client(u2, ""));
    let many: Vec<String> = (0..2_050).map(|i| format!("id-{i}")).collect();
    let refs: Vec<&str> = many.iter().map(String::as_str).collect();
    assert!(scan_session_pull_requests(&t2, &refs).is_ok());
    let q0 = SessionSearchQuery {
        query: "z",
        limit: Some(0),
        ..Default::default()
    };
    assert!(search_sessions(&t2, &q0).is_ok());
    let r2 = h2.join().unwrap();
    assert_eq!(bj(&r2[0])["ids"].as_array().unwrap().len(), MAX_PR_SCAN_IDS);
    assert!(
        r2[1]
            .line
            .starts_with("GET /api/sessions/search?q=z&limit=1 ")
    );
}

#[gpui::test]
fn same_gateway_profile_switch_stale_and_override_binding(cx: &mut gpui::TestAppContext) {
    use crate::{RuntimeOptions, fixture_loader::LoadedWorkspace as Lw};
    use gpui::AppContext;
    install_test_guards();
    let opts = RuntimeOptions::default();
    cx.update(|cx| crate::globals::register_globals(cx, opts.clone(), None));
    let view = cx.new(|cx| {
        WingsWorkspace::from_loaded(Lw::empty(None), ConnectionMode::Connected, opts, cx)
    });
    let conn = |url: &str, profile: &str| Connection {
        url: url.into(),
        token: "tok-gw".into(),
        profile: profile.into(),
        oauth: false,
    };
    let url = "http://127.0.0.1:4100";
    view.update(cx, |ws, _| {
        let up = ws.secondary.upstream();
        let shared = up.shared_client();
        ws.live.connection_generation = 7;
        (ws.workspace.active_profile, ws.workspace.connection_id) = ("alpha".into(), "gw-1".into());
        up.set_connection(Some(conn(url, "alpha")));
        let inherited = RestTarget::capture(ws, None, None).unwrap().unwrap();
        let explicit = RestTarget::capture(ws, Some("ops"), None).unwrap().unwrap();
        let overridden = inherited.with_profile(Some("beta")).unwrap();
        let from_sh = RestTarget::from_shared(&shared, 7, Some("ops"), None)
            .unwrap()
            .unwrap();
        assert_eq!(overridden.profile.as_deref(), Some("beta"));
        assert_eq!(overridden.captured_profile, "alpha");
        assert_eq!(overridden.captured_active.as_deref(), Some("alpha"));
        let all = [&inherited, &explicit, &overridden, &from_sh];
        // Same URL + same profile (and trimmed whitespace) stays fresh, even with overrides.
        assert!(
            all.iter()
                .all(|t| !t.is_stale(ws) && !t.is_stale_shared(&shared, 7))
        );
        up.set_connection(Some(conn(url, " alpha ")));
        ws.workspace.active_profile = " alpha ".into();
        assert!(
            all.iter()
                .all(|t| !t.is_stale(ws) && !t.is_stale_shared(&shared, 7))
        );
        // Same-URL switch A -> B without advancing generation marks all stale, including
        // with_profile("beta") whose request profile is "beta" but captured binding is "alpha".
        up.set_connection(Some(conn(url, "beta")));
        ws.workspace.active_profile = "beta".into();
        assert!(
            all.iter()
                .all(|t| t.is_stale(ws) && t.is_stale_shared(&shared, 7))
        );
        // Blank and "default" normalize identically; upstream or active_profile drift alone is stale.
        up.set_connection(Some(conn(url, "")));
        ws.workspace.active_profile = "default".into();
        let def = RestTarget::capture(ws, None, None).unwrap().unwrap();
        up.set_connection(Some(conn(url, " default ")));
        assert!(!def.is_stale(ws) && !def.is_stale_shared(&shared, 7));
        ws.workspace.connection_id = "other".into();
        assert!(def.is_stale(ws));
        ws.workspace.connection_id = "gw-1".into();
        ws.workspace.active_profile = "beta".into();
        assert!(def.is_stale(ws));
        ws.workspace.active_profile = "default".into();
        up.set_connection(Some(conn(url, "beta")));
        assert!(def.is_stale(ws) && def.is_stale_shared(&shared, 7));
    });
}
