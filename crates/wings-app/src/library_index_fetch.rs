//! HTTP transport, adaptive page sizing, bounded backoff, and page parsing for
//! [`super::LibraryIndex`]. Every request runs through [`HttpProxyClient`].

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use serde_json::Value;
use wings_protocol::chat_items::extend_chat_items;
use wings_protocol::http_proxy::{
    HttpProxyClient, MAX_DOWNLOAD_BODY_BYTES, ProxyError, ProxyRequest,
    is_retryable_transport_message,
};

use super::LibraryIndex;
use super::store::{SessionRow, StoredItem, from_chat_items, percent_encode};
use crate::upstream::GatewayPortalUpstream;

pub(super) const PAGE_LIMIT_DEFAULT: u64 = 250;
const PAGE_LIMIT_LADDER: &[u64] = &[250, 100, 20, 1];
/// Cap for multi-message parallel pages so 2 in-flight pages hold at most `16 MiB` raw;
/// larger pages automatically step down `PAGE_LIMIT_LADDER` (`250 -> 100 -> 20 -> 1`).
const MAX_PARALLEL_PAGE_BYTES: usize = 8 * 1024 * 1024;
const MAX_RETRIES: u32 = 2;

pub(super) enum FetchErr {
    NotFound,
    Cancelled,
    Other(u16, String),
}

pub(super) struct ParsedPage {
    pub(super) items: Vec<StoredItem>,
    pub(super) count: u64,
    pub(super) limit: u64,
    pub(super) paginated: bool,
    pub(super) first_row_id: Option<i64>,
    pub(super) last_row_id: Option<i64>,
}

pub(super) struct Throttle {
    limit: AtomicUsize,
}

impl Throttle {
    pub(super) fn new(max: usize) -> Self {
        Self {
            limit: AtomicUsize::new(max.max(1)),
        }
    }

    pub(super) fn window(&self) -> usize {
        self.limit.load(Ordering::Relaxed).max(1)
    }

    fn on_overload(&self) {
        let cur = self.limit.load(Ordering::Relaxed);
        if cur > 1 {
            self.limit.store((cur / 2).max(1), Ordering::Relaxed);
        }
    }
}

pub(super) fn resolve_row_client(
    up: &GatewayPortalUpstream,
    primary: &HttpProxyClient,
    row: &SessionRow,
) -> HttpProxyClient {
    crate::upstream::bridge_ops::cloud::client_for(up, row.row_connection_id.as_deref())
        .unwrap_or_else(|| primary.clone())
}

fn is_retryable_status(code: u16) -> bool {
    code == 429 || (500..=599).contains(&code)
}

fn backoff_for(attempt: u32, salt: u64) -> Duration {
    let base = 200u64.saturating_mul(1u64 << attempt.min(3));
    let jitter = (salt % 13) * 15;
    Duration::from_millis(base + jitter)
}

pub(super) async fn send_json(
    client: &HttpProxyClient,
    req: &ProxyRequest,
    max_bytes: usize,
    index: &LibraryIndex,
    epoch: u64,
) -> Result<Value, (u16, String)> {
    let mut last_err = (502, "upstream request failed".to_owned());
    for attempt in 0..=MAX_RETRIES {
        if !index.is_live(epoch) {
            return Err((499, "cancelled".into()));
        }
        match client.forward_conditional_async(req, max_bytes).await {
            Ok(cond) if (200..=299).contains(&cond.response.status) => {
                return serde_json::from_slice(&cond.response.body)
                    .map_err(|_| (502, "invalid upstream JSON".into()));
            }
            Ok(cond) => {
                let code = cond.response.status;
                last_err = (code, format!("upstream returned HTTP {code}"));
                if !is_retryable_status(code) || attempt == MAX_RETRIES {
                    return Err(last_err);
                }
            }
            Err(ProxyError::InvalidResponse(_)) => {
                return Err((413, "response body too large".into()));
            }
            Err(ProxyError::Transport(msg)) => {
                last_err = (502, msg.to_owned());
                // Connection refused fails fast instead of stretching unreachable checks.
                if !is_retryable_transport_message(msg) || attempt == MAX_RETRIES {
                    return Err(last_err);
                }
            }
            Err(err) => return Err((502, err.to_string())),
        }
        tokio::time::sleep(backoff_for(attempt, req.path.len() as u64)).await;
    }
    Err(last_err)
}

pub(super) struct PageQuery<'a> {
    pub(super) offset: u64,
    pub(super) limit: u64,
    pub(super) order: &'a str,
}

pub(super) async fn fetch_messages_page(
    client: &HttpProxyClient,
    row: &SessionRow,
    query: PageQuery<'_>,
    throttle: &Throttle,
    index: &LibraryIndex,
    epoch: u64,
) -> Result<ParsedPage, FetchErr> {
    if !index.is_live(epoch) {
        return Err(FetchErr::Cancelled);
    }
    let res = fetch_messages_page_inner(client, row, query, throttle).await;
    if !index.is_live(epoch) {
        return Err(FetchErr::Cancelled);
    }
    res
}

pub(super) async fn fetch_messages_page_standalone(
    client: &HttpProxyClient,
    row: &SessionRow,
    offset: u64,
    initial_limit: u64,
    throttle: &Throttle,
) -> Result<ParsedPage, FetchErr> {
    let q = PageQuery {
        offset,
        limit: initial_limit,
        order: "oldest",
    };
    fetch_messages_page_inner(client, row, q, throttle).await
}

async fn fetch_messages_page_inner(
    client: &HttpProxyClient,
    row: &SessionRow,
    spec: PageQuery<'_>,
    throttle: &Throttle,
) -> Result<ParsedPage, FetchErr> {
    let (offset, initial_limit, order) = (spec.offset, spec.limit, spec.order);
    let mut ladder: Vec<u64> = PAGE_LIMIT_LADDER
        .iter()
        .copied()
        .filter(|&l| l <= initial_limit)
        .collect();
    if ladder.first() != Some(&initial_limit) {
        ladder.insert(0, initial_limit.max(1));
    }
    for (idx, &limit) in ladder.iter().enumerate() {
        let mut query =
            format!("limit={limit}&offset={offset}&order={order}&include_compacted=true");
        if !row.profile.is_empty() && row.profile != "default" {
            query = format!("profile={}&{query}", percent_encode(&row.profile));
        }
        let req = ProxyRequest {
            method: "GET".into(),
            path: format!("/api/sessions/{}/messages", percent_encode(&row.id)),
            query: Some(query),
            profile: Some(row.profile.clone()),
            connection_id: row.row_connection_id.clone(),
            ..Default::default()
        };
        let byte_cap = if limit == 1 {
            MAX_DOWNLOAD_BODY_BYTES
        } else {
            MAX_PARALLEL_PAGE_BYTES
        };
        let mut attempt = 0;
        loop {
            match client.forward_async_with_limit(&req, byte_cap).await {
                Ok(resp) if (200..=299).contains(&resp.status) => {
                    return parse_messages_page(&resp.body, row, limit);
                }
                Ok(resp) if resp.status == 404 => return Err(FetchErr::NotFound),
                Ok(resp) if resp.status == 413 && idx + 1 < ladder.len() => break,
                Ok(resp) if is_retryable_status(resp.status) && attempt < MAX_RETRIES => {
                    throttle.on_overload();
                    attempt += 1;
                    tokio::time::sleep(backoff_for(attempt, offset)).await;
                }
                Ok(resp) => {
                    return Err(FetchErr::Other(
                        resp.status,
                        format!("upstream returned HTTP {}", resp.status),
                    ));
                }
                Err(ProxyError::InvalidResponse(_)) if idx + 1 < ladder.len() => break,
                Err(ProxyError::Transport(msg))
                    if is_retryable_transport_message(msg) && attempt < MAX_RETRIES =>
                {
                    if msg.contains("timed out") {
                        throttle.on_overload();
                    }
                    attempt += 1;
                    tokio::time::sleep(backoff_for(attempt, offset)).await;
                }
                Err(err) => return Err(FetchErr::Other(502, err.to_string())),
            }
        }
    }
    Err(FetchErr::Other(413, "response body too large".into()))
}

fn parse_messages_page(
    body: &[u8],
    row: &SessionRow,
    requested_limit: u64,
) -> Result<ParsedPage, FetchErr> {
    let parsed: Value =
        serde_json::from_slice(body).map_err(|_| FetchErr::Other(502, "invalid JSON".into()))?;
    let msgs = parsed
        .get("messages")
        .and_then(Value::as_array)
        .ok_or_else(|| FetchErr::Other(502, "missing messages array".into()))?;
    let mut summary = Default::default();
    extend_chat_items(&mut summary, &row.id, msgs);
    let items = from_chat_items(summary.items, row.fallback_ts_ms);
    let pag = parsed.get("pagination").and_then(Value::as_object);
    let limit = pag
        .and_then(|p| p.get("limit"))
        .and_then(Value::as_u64)
        .filter(|&l| l > 0)
        .unwrap_or(requested_limit);
    let first_row_id = msgs
        .first()
        .and_then(|m| m.get("id"))
        .and_then(Value::as_i64);
    let last_row_id = msgs
        .last()
        .and_then(|m| m.get("id"))
        .and_then(Value::as_i64);
    Ok(ParsedPage {
        items,
        count: msgs.len() as u64,
        limit,
        paginated: pag.is_some(),
        first_row_id,
        last_row_id,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_limit_and_parallel_byte_cap_stay_bounded() {
        const { assert!(MAX_PARALLEL_PAGE_BYTES * 2 <= 16 * 1024 * 1024) };
        assert_eq!(PAGE_LIMIT_DEFAULT, 250);
        assert_eq!(PAGE_LIMIT_LADDER, &[250, 100, 20, 1]);
        assert_eq!(MAX_PARALLEL_PAGE_BYTES, 8 * 1024 * 1024);
    }

    #[test]
    fn page_fetch_retries_resets_without_throttling_and_fails_fast_on_refused() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        use wings_protocol::api::Connection;

        // 3 consecutive drops exhaust HttpProxyClient's 2 retries on attempt 0 of
        // fetch_messages_page_inner; attempt 1 succeeds (total 4 TCP accepts).
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_s = Arc::clone(&hits);
        let srv = std::thread::spawn(move || {
            for i in 0..4 {
                let (mut s, _) = listener.accept().unwrap();
                let _ = s.read(&mut [0u8; 512]);
                hits_s.fetch_add(1, Ordering::SeqCst);
                if i < 3 {
                    drop(s);
                } else {
                    let body = r#"{"messages":[],"pagination":{"limit":250}}"#;
                    let _ = write!(
                        s,
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                }
            }
        });
        let client = HttpProxyClient::new(Connection {
            url,
            ..Default::default()
        })
        .unwrap();
        let row = SessionRow {
            id: "s1".into(),
            title: "t".into(),
            profile: "default".into(),
            row_connection_id: None,
            last_active_ms: 0,
            message_count: 0,
            marker: String::new(),
            fallback_ts_ms: 0,
        };
        let throttle = Throttle::new(2);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let Ok(page) = rt.block_on(fetch_messages_page_standalone(
            &client, &row, 0, 250, &throttle,
        )) else {
            panic!("library page fetch should retry past 3 resets");
        };
        srv.join().unwrap();
        assert_eq!(hits.load(Ordering::SeqCst), 4);
        assert_eq!(page.count, 0);
        assert_eq!(throttle.window(), 2, "reset must not shrink concurrency");

        // Refused port returns immediately without retrying or shrinking throttle.
        let dead = TcpListener::bind("127.0.0.1:0").unwrap();
        let dead_url = format!("http://{}", dead.local_addr().unwrap());
        drop(dead);
        let dead_client = HttpProxyClient::new(Connection {
            url: dead_url,
            ..Default::default()
        })
        .unwrap();
        let err = rt.block_on(fetch_messages_page_standalone(
            &dead_client,
            &row,
            0,
            250,
            &throttle,
        ));
        assert!(matches!(err, Err(FetchErr::Other(502, ref m)) if m == "proxy connection refused"));
        assert_eq!(throttle.window(), 2);
    }
}
