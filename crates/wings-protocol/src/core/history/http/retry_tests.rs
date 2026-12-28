//! Exercise the actual body cap and requests, not a simulated retry loop.
use super::*;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

// Gzip with stored blocks so the decoded chunks don't depend on TCP packet sizes.
fn gzip(body: &[u8]) -> Vec<u8> {
    let mut out = vec![31, 139, 8, 0, 0, 0, 0, 0, 0, 255];
    let mut blocks = body.chunks(u16::MAX as usize).peekable();
    while let Some(block) = blocks.next() {
        let len = block.len() as u16;
        out.push(u8::from(blocks.peek().is_none()));
        out.extend(len.to_le_bytes());
        out.extend((!len).to_le_bytes());
        out.extend(block);
    }
    let mut crc = u32::MAX;
    for byte in body {
        crc ^= *byte as u32;
        for _ in 0..8 {
            crc = (crc >> 1) ^ if crc & 1 == 1 { 0xedb8_8320 } else { 0 };
        }
    }
    out.extend((!crc).to_le_bytes());
    out.extend((body.len() as u32).to_le_bytes());
    out
}

#[derive(Clone, Copy)]
enum Shape {
    Outlier,
    Dense,
    Missing,
    Boundary(usize),
}

fn response(before: usize, limit: usize, shape: Shape) -> String {
    if matches!(shape, Shape::Missing) && limit == 8 {
        return json!({"pagination":{"returned":8},"other":"x".repeat(1_100_000)}).to_string();
    }
    let rows: Vec<_> = (before - limit..before)
        .map(|id| {
            let bytes = match shape {
                Shape::Dense => 150_000,
                Shape::Outlier if id == 14 => 1_100_000,
                Shape::Missing if id == 14 && limit == 16 => 1_100_000,
                Shape::Boundary(n) if id == 119 => n,
                Shape::Boundary(_) => 512,
                _ => 0,
            };
            // Change the text on every shrink so retaining provisional rows is visible.
            json!({"id": id, "role": "user", "content": format!("{limit}:{id}"),
                   "opaque": "x".repeat(bytes)})
        })
        .collect();
    json!({
        "session_id": "s", "profile": "default", "messages": rows,
        "pagination": {"limit": limit, "returned": limit, "order": "latest",
                       "has_more": true, "next_cursor": format!("c{}", before - limit)}
    })
    .to_string()
}

async fn read(kind: Kind, shape: Shape, limit: usize) -> (Page, Vec<usize>) {
    let before = match &kind {
        Kind::Older(cursor) => cursor[1..].parse().unwrap(),
        _ => 17,
    };
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let conn = Connection {
        url: format!("http://{}", listener.local_addr().unwrap()),
        profile: "default".into(),
        token: "sample".into(),
        oauth: false,
    };
    let base = Base {
        limit,
        ..Default::default()
    };
    let fetch = fetch_async(&conn, "s", &[], &kind, base, |_| {});
    tokio::pin!(fetch);
    let mut limits = Vec::new();
    let page = loop {
        let mut stream = tokio::select! {
            result = &mut fetch => break result.unwrap(),
            result = listener.accept() => result.unwrap().0,
        };
        let mut lines = BufReader::new(&mut stream).lines();
        let head = lines.next_line().await.unwrap().unwrap();
        assert!(head.starts_with("GET /api/sessions/s/messages?"));
        assert_eq!(
            head.contains(&format!("before_cursor=c{before}")),
            matches!(kind, Kind::Older(_))
        );
        while !lines.next_line().await.unwrap().unwrap().is_empty() {}
        let limit = head
            .split_once("limit=")
            .unwrap()
            .1
            .split('&')
            .next()
            .unwrap()
            .parse()
            .unwrap();
        limits.push(limit);
        let body = gzip(response(before, limit, shape).as_bytes());
        let headers = format!(
            "HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        stream.write_all(headers.as_bytes()).await.unwrap();
        let _ = stream.write_all(&body).await;
    };
    let width = *limits.last().unwrap();
    assert_eq!(page.cursor, Some(format!("c{}", before - width)));
    assert_eq!(page.rows.len(), width);
    for (id, row) in (before - width..before).zip(&page.rows) {
        assert_eq!(row.durable, Some(id as u64));
        assert_eq!(row.text, format!("{width}:{id}"));
    }
    (page, limits)
}

async fn check(kind: Kind, shape: Shape, expected: &[usize]) {
    let (page, limits) = read(kind, shape, 16).await;
    assert_eq!(limits, expected);
    let width = *expected.last().unwrap();
    assert_eq!(page.fits, Some(width));
    assert!(matches!(page.load, fit::Load::Normal { rejected, .. } if rejected == 2 * width));
}

#[tokio::test]
async fn older_skips_a_repeated_oversize_and_uses_only_the_fresh_reply() {
    // The 8-row retry still contains row 14 after removing four tiny rows.
    check(Kind::Older("c17".into()), Shape::Outlier, &[16, 8, 2]).await;
}

#[tokio::test]
async fn ordinary_halving_for_dense_missing_or_non_older_rows() {
    for shape in [Shape::Dense, Shape::Missing] {
        check(Kind::Older("c17".into()), shape, &[16, 8, 4]).await;
    }
    check(Kind::Tail, Shape::Outlier, &[16, 8, 4, 2]).await;
}

#[tokio::test]
async fn near_edge_normal_cap_holds_only_the_last_halving_step() {
    let overhead = response(120, 1, Shape::Boundary(0)).len();
    for extra in [0, 1] {
        let size = LIMIT as usize + extra;
        let shape = Shape::Boundary(size - overhead);
        assert_eq!(response(120, 1, shape).len(), size);
        let (page, limits) = read(Kind::Older("c121".into()), shape, 120).await;
        assert_eq!(limits, [120, 60, 30, 15, 7, 1]);
        // Hold for the two rows left in the skipped width of three, not 119.
        assert!(matches!(page.load, fit::Load::Normal { rejected: 3, .. }));
        let mut fits = fit::Fit::next(None, &page, 0);
        let mut cursor = page.cursor.unwrap();
        let widths: &[usize] = if extra == 0 {
            &[1, 1, 1, 1]
        } else {
            &[1, 1, 4]
        };
        for (i, &expected) in widths.iter().enumerate() {
            let limit = fits.unwrap().limit;
            assert_eq!(limit, expected);
            let (page, attempts) = read(Kind::Older(cursor), shape, limit).await;
            let escalate = i == 0 && extra == 1;
            assert_eq!(attempts, vec![limit; if escalate { 2 } else { 1 }]);
            assert_eq!(matches!(page.load, fit::Load::Escalated), escalate);
            fits = fit::Fit::next(fits, &page, 0);
            cursor = page.cursor.unwrap();
        }
        assert_eq!(
            fits.map(|f| f.limit),
            if extra == 0 { Some(2) } else { None }
        );
    }
}
