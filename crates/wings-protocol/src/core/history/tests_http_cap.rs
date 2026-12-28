//! Single-row read-cap escalation, dropped opaque fields, OAuth refresh bounds, and cache-skip
//! checks for history HTTP reads.
use super::*;
use crate::http_proxy::MAX_DOWNLOAD_BODY_BYTES;

fn head_only(len: usize) -> Vec<u8> {
    format!("HTTP/1.1 200 OK\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n").into_bytes()
}

fn json_ok(body: &str, extra: &str) -> Vec<u8> {
    format!(
        "HTTP/1.1 200 OK\r\n{extra}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .into_bytes()
}

fn limit_param(head: &str) -> usize {
    let query = head
        .split_whitespace()
        .nth(1)
        .unwrap()
        .split_once('?')
        .unwrap()
        .1;
    query
        .split('&')
        .find_map(|p| p.strip_prefix("limit="))
        .unwrap()
        .parse()
        .unwrap()
}

fn has_gzip_accept(head: &str) -> bool {
    head.lines().any(|line| {
        line.split_once(':').is_some_and(|(k, v)| {
            k.eq_ignore_ascii_case("accept-encoding") && v.to_ascii_lowercase().contains("gzip")
        })
    })
}

fn session_conn(base: String) -> Connection {
    Connection {
        url: base,
        token: "tok".into(),
        oauth: false,
        profile: "default".into(),
    }
}

fn oversized_row_page(sid: &str, id: u64, next_cursor: Option<&str>) -> String {
    let opaque = format!("[{{\"data\":\"{}\"}}]", "x".repeat(1_500_000));
    json!({
        "session_id": sid,
        "profile": "default",
        "messages": [{
            "id": id,
            "role": "assistant",
            "content": "short",
            "codex_reasoning_items": opaque,
        }],
        "pagination": {
            "limit": 1,
            "order": "latest",
            "returned": 1,
            "has_more": next_cursor.is_some(),
            "next_cursor": next_cursor,
        }
    })
    .to_string()
}

#[test]
fn single_row_older_escalates_drops_unknown_field_and_skips_fits_pin() {
    let body = oversized_row_page("s-big-older", 10, Some("c9"));
    assert!(body.len() > LIMIT as usize && body.len() < MAX_DOWNLOAD_BODY_BYTES);
    let body_len = body.len();
    let (base, seen, server) = spawn_raw(8, move |idx, _, stream| {
        let raw = if idx == 7 {
            json_ok(&body, "ETag: \"big-older-1\"\r\n")
        } else {
            head_only(body_len)
        };
        let _ = stream.write_all(&raw);
    });
    let res = fetch(
        &session_conn(base),
        "s-big-older",
        &[],
        &Kind::Older("c10".into()),
        Vec::new(),
    );
    let mut page = res.expect("escalated single-row older page should succeed");
    server.join().unwrap();

    assert_eq!(
        page.fits, None,
        "escalated single-row read must not pin fits"
    );
    assert_eq!(
        page.reply, None,
        "escalated read must skip conditional-GET cache"
    );
    assert_eq!(page.cursor.as_deref(), Some("c9"));
    assert_eq!(page.rows.len(), 1);
    assert_eq!(page.rows[0].text, "short");

    let heads = seen.lock().unwrap();
    let limits: Vec<_> = heads.iter().map(|h| limit_param(h)).collect();
    assert_eq!(limits, [120, 60, 30, 15, 7, 3, 1, 1]);
    assert!(
        has_gzip_accept(&heads[7]),
        "escalated read lost gzip: {}",
        heads[7]
    );

    // Confirm the dropped opaque field does not count against graft::MAX_BYTES.
    let mut anchor = Row::test("assistant", "short");
    anchor.durable = Some(10);
    let pad = "p".repeat(graft::MAX_BYTES - 100);
    let filler = Row::test("user", &pad);
    let mut history = History::default();
    assert!(graft::graft_tail(&[filler, anchor], &mut page, &mut history).is_ok());

    // Normal multi-row shrink (without escalation) still records page.fits.
    let shrunk = json!({
        "session_id": "s-fit",
        "profile": "default",
        "messages": [{"id": 1, "role": "user", "content": "ok"}],
        "pagination": {"limit": 60, "order": "latest", "returned": 1, "has_more": false, "next_cursor": null}
    })
    .to_string();
    let (base2, seen2, server2) = spawn_raw(2, move |idx, _, stream| {
        let raw = if idx == 0 {
            head_only(LIMIT as usize + 1)
        } else {
            json_ok(&shrunk, "")
        };
        let _ = stream.write_all(&raw);
    });
    let shrunk_page = fetch(
        &session_conn(base2),
        "s-fit",
        &[],
        &Kind::Older("c2".into()),
        Vec::new(),
    )
    .unwrap();
    server2.join().unwrap();
    assert_eq!(shrunk_page.fits, Some(60));
    assert_eq!(
        seen2
            .lock()
            .unwrap()
            .iter()
            .map(|h| limit_param(h))
            .collect::<Vec<_>>(),
        [120, 60]
    );
}

#[test]
fn single_row_tail_escalates_and_rejects_above_max_download() {
    let body = oversized_row_page("s-big-tail", 20, None);
    let body_len = body.len();
    let (base, seen, server) = spawn_raw(8, move |idx, _, stream| {
        let raw = if idx == 7 {
            json_ok(&body, "")
        } else {
            head_only(body_len)
        };
        let _ = stream.write_all(&raw);
    });
    let res = fetch(
        &session_conn(base),
        "s-big-tail",
        &[],
        &Kind::Tail,
        Vec::new(),
    );
    let page = res.expect("escalated single-row tail should succeed");
    server.join().unwrap();
    assert_eq!(page.fits, None);
    assert_eq!(page.rows.len(), 1);
    assert_eq!(page.rows[0].text, "short");
    assert_eq!(
        seen.lock()
            .unwrap()
            .iter()
            .map(|h| limit_param(h))
            .collect::<Vec<_>>(),
        [120, 60, 30, 15, 7, 3, 1, 1]
    );

    let (base2, seen2, server2) = spawn_raw(8, |_, _, stream| {
        let _ = stream.write_all(&head_only(MAX_DOWNLOAD_BODY_BYTES + 1));
    });
    let err = fetch(&session_conn(base2), "s-huge", &[], &Kind::Tail, Vec::new())
        .err()
        .expect("payload above MAX_DOWNLOAD_BODY_BYTES must fail");
    assert_eq!(err, LARGE);
    server2.join().unwrap();
    assert_eq!(
        seen2
            .lock()
            .unwrap()
            .iter()
            .map(|h| limit_param(h))
            .collect::<Vec<_>>(),
        [120, 60, 30, 15, 7, 3, 1, 1]
    );
}

#[test]
fn detail_escalates_past_four_mib_and_caps_at_max_download() {
    let content = "d".repeat(4 * LIMIT as usize + 65_536);
    let want_len = content.len();
    let body = json!({
        "session_id": "s-det",
        "profile": "default",
        "message": {"id": 7, "role": "tool", "content": content}
    })
    .to_string();
    let body_len = body.len();
    let (base, seen, server) = spawn_raw(2, move |idx, _, stream| {
        let raw = if idx == 0 {
            head_only(body_len)
        } else {
            json_ok(&body, "ETag: \"det-7\"\r\n")
        };
        let _ = stream.write_all(&raw);
    });
    let res = fetch(
        &session_conn(base),
        "s-det",
        &[],
        &Kind::Detail(7),
        Vec::new(),
    );
    let page = res.expect("detail above 4 MiB should escalate and succeed");
    server.join().unwrap();
    assert_eq!(page.fits, None);
    assert_eq!(page.detail.as_deref().map(str::len), Some(want_len));
    let heads = seen.lock().unwrap();
    assert_eq!(heads.len(), 2);
    assert!(
        has_gzip_accept(&heads[1]),
        "escalated detail lost gzip: {}",
        heads[1]
    );

    let (base2, seen2, server2) = spawn_raw(2, |_, _, stream| {
        let _ = stream.write_all(&head_only(MAX_DOWNLOAD_BODY_BYTES + 1));
    });
    let err = fetch(
        &session_conn(base2),
        "s-det",
        &[],
        &Kind::Detail(7),
        Vec::new(),
    )
    .err()
    .expect("detail above MAX_DOWNLOAD_BODY_BYTES must fail");
    assert_eq!(err, LARGE);
    server2.join().unwrap();
    assert_eq!(seen2.lock().unwrap().len(), 2);
}

#[test]
fn oauth_401_refreshes_once_across_shrink_and_escalation() {
    let rot = json!({
        "access_token": "rot-esc-sample",
        "refresh_token": "ref-esc-2",
        "expires_at": 2_500_000_000_i64
    })
    .to_string();
    let rot1 = rot.clone();
    // 0: GET limit=120 -> 401
    // 1: POST /auth/native/refresh -> 200 rot
    // 2..=8: GET limit=120,60,30,15,7,3,1 -> Content-Length > 1 MiB
    // 9: GET limit=1 (escalated, via get_no_refresh_async) -> 401 (no second refresh)
    let (base, seen, server) = spawn_raw(10, move |idx, _, stream| {
        let raw = match idx {
            0 | 9 => {
                b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}"
                    .to_vec()
            }
            1 => json_ok(&rot1, ""),
            _ => head_only(1_500_000),
        };
        let _ = stream.write_all(&raw);
    });
    seed_oauth(&base, "old-esc-sample", "ref-esc-1", Vec::new());
    let conn = Connection {
        url: base.clone(),
        token: "old-esc-sample".into(),
        oauth: true,
        profile: "default".into(),
    };
    let err = fetch(&conn, "s-oauth-1", &[], &Kind::Tail, Vec::new()).err();
    clear_runtime_record(&base);
    assert_eq!(err, Some("History access denied"));
    server.join().unwrap();
    let heads = seen.lock().unwrap();
    assert_eq!(heads.len(), 10);
    assert_eq!(
        heads
            .iter()
            .filter(|h| h.starts_with("POST /auth/native/refresh "))
            .count(),
        1
    );
    assert_eq!(limit_param(&heads[9]), 1);
    assert!(heads[9].to_ascii_lowercase().contains("rot-esc-sample"));

    // After a 401 rotation on limit=1, the escalated no-refresh fallback reads a >1 MiB reply.
    let body = oversized_row_page("s-oauth-2", 31, None);
    let body_len = body.len();
    let (base2, seen2, server2) = spawn_raw(4, move |idx, _, stream| {
        let raw = match idx {
            0 => b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}"
                .to_vec(),
            1 => json_ok(&rot, ""),
            2 => head_only(body_len),
            _ => json_ok(&body, ""),
        };
        let _ = stream.write_all(&raw);
    });
    seed_oauth(&base2, "old-esc-2", "ref-esc-3", Vec::new());
    let conn2 = Connection {
        url: base2.clone(),
        token: "old-esc-2".into(),
        oauth: true,
        profile: "default".into(),
    };
    let res = run_async(async move {
        let from = Base {
            limit: 1,
            ..Default::default()
        };
        fetch_async(&conn2, "s-oauth-2", &[], &Kind::Tail, from, |_| {}).await
    });
    clear_runtime_record(&base2);
    let page = res.expect("escalated no-refresh read should succeed after 401 rotation");
    server2.join().unwrap();
    assert_eq!(page.rows.len(), 1);
    assert_eq!(page.rows[0].text, "short");
    assert_eq!(page.fits, None);
    let heads2 = seen2.lock().unwrap();
    assert_eq!(
        heads2
            .iter()
            .filter(|h| h.starts_with("POST /auth/native/refresh "))
            .count(),
        1
    );
    assert!(heads2[3].to_ascii_lowercase().contains("rot-esc-sample"));
}

#[test]
fn saved_chats_skips_oversized_reply_and_drops_stale_copy() {
    struct TempDir(std::path::PathBuf);
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir =
        TempDir(std::env::temp_dir().join(format!("wings-cap-{}-{nanos}", std::process::id())));
    let saved = super::super::saved::SavedChats::new(dir.0.clone());
    let conn = session_conn("http://127.0.0.1:9".into());
    let place = saved.place(&conn, "s-save").unwrap();
    saved.save(&place, Some("\"v1\""), br#"{"messages":[]}"#, &conn);
    assert!(saved.load(&place).is_some());

    let big = oversized_row_page("s-save", 1, None);
    assert!(big.len() > LIMIT as usize);
    saved.save(&place, Some("\"v2\""), big.as_bytes(), &conn);
    assert!(saved.load(&place).is_none());
}
