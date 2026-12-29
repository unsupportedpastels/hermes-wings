//! History HTTP reads route through [`crate::http_proxy::HttpProxyClient`] so they share the
//! pooled client and runtime (plus future conditional-GET/ETag caching), while JSON decoding and
//! row normalization run on a bounded worker runtime, never the UI or socket reader.
pub(super) use super::http_fallback::{map_proxy_err, map_status};
use super::page::parse;
use super::painted::Base;
use super::*;
use crate::credentials::{RefreshError, ensure_fresh_bearer};
use crate::gateway_auth::has_auth;
#[cfg(test)]
use crate::http_proxy::is_loopback_url as is_loopback;
use crate::http_proxy::{
    HttpProxyClient, MAX_DOWNLOAD_BODY_BYTES, ProxyError, ProxyRequest, is_graphic_token,
    validate_gateway_base,
};
#[cfg(test)]
use std::future::Future;
use std::{
    collections::HashSet,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};
#[cfg(test)]
use tokio::runtime::Handle;
use tokio::runtime::{Builder, Runtime};
use tokio::task::AbortHandle;
use url::Url;

mod drop_hint;

pub(super) const LIMIT: u64 = 1024 * 1024;
/// Fallback cap for one new history row (plus its required overlap) or tool detail.
pub(super) const ESCALATED_LIMIT: u64 = MAX_DOWNLOAD_BODY_BYTES as u64;
const MAX_LINEAGE_IDS: usize = 1_024;
/// Total time for one history read, matching Desktop's REST timeout: a busy
/// gateway can take well over ten seconds and still answer.
pub(super) const READ_DEADLINE: Duration = Duration::from_secs(30);
pub(super) const LARGE: &str = "History exceeds the read limit";
pub(super) const TIMED_OUT: &str = "History read timed out";
pub(super) const INVALID: &str = "Invalid history response";
pub(super) const NOT_FOUND: &str = "History not found";
pub(super) const LEGACY: &str = "This gateway does not support paged history";

#[derive(Default)]
pub(super) struct AuthState {
    refreshed: bool,
    bearer: Option<String>,
}

pub(super) fn collect_allowed_sids(
    sid: &str,
    lookup: &str,
    extras: &HashMap<String, SessionExtras>,
) -> Vec<String> {
    let mut allowed = vec![sid.to_owned()];
    let mut seen = HashSet::from([sid]);
    let extra = extras.get(sid).into_iter().flat_map(|meta| {
        std::iter::once(meta.durable_id.as_str()).chain(meta.lineage_ids.iter().map(String::as_str))
    });
    for candidate in std::iter::once(lookup).chain(extra) {
        if allowed.len() >= MAX_LINEAGE_IDS {
            break;
        }
        if !candidate.is_empty() && seen.insert(candidate) {
            allowed.push(candidate.to_owned());
        }
    }
    allowed
}

/// Aborts the in-flight history worker task (and its underlying `http_proxy`
/// future via `AbortOnDrop`) when a job is retired or dropped, skipping a
/// spurious wake.
pub(super) struct FetchHandle {
    abort: AbortHandle,
    cancelled: Arc<AtomicBool>,
}

impl Drop for FetchHandle {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
        self.abort.abort();
    }
}

struct JobGuard {
    tx: Option<mpsc::SyncSender<Result<Page, &'static str>>>,
    wake: Arc<dyn Fn() + Send + Sync>,
    cancelled: Arc<AtomicBool>,
}

impl JobGuard {
    fn finish(mut self, result: Result<Page, &'static str>) {
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(result);
        }
    }
}

impl Drop for JobGuard {
    fn drop(&mut self) {
        drop(self.tx.take());
        if !self.cancelled.load(Ordering::Relaxed) {
            (self.wake)();
        }
    }
}

pub(super) fn spawn_fetch(
    account: Connection,
    sid: String,
    allowed_sids: Vec<String>,
    kind: Kind,
    base: Base,
    tx: mpsc::SyncSender<Result<Page, &'static str>>,
    wake: Arc<dyn Fn() + Send + Sync>,
) -> Result<FetchHandle, &'static str> {
    let rt = runtime()?;
    let cancelled = Arc::new(AtomicBool::new(false));
    let guard_cancelled = Arc::clone(&cancelled);
    let handle = rt.spawn(async move {
        let guard = JobGuard {
            tx: Some(tx),
            wake,
            cancelled: guard_cancelled,
        };
        let early = |page| {
            if let Some(tx) = &guard.tx {
                let _ = tx.send(Ok(page));
                (guard.wake)();
            }
        };
        let result = fetch_async(&account, &sid, &allowed_sids, &kind, base, early).await;
        guard.finish(result);
    });
    Ok(FetchHandle {
        abort: handle.abort_handle(),
        cancelled,
    })
}

pub(super) fn runtime() -> Result<&'static Runtime, &'static str> {
    static RT: OnceLock<Runtime> = OnceLock::new();
    static INIT: Mutex<()> = Mutex::new(());
    if RT.get().is_none() {
        let _guard = INIT.lock().unwrap_or_else(|e| e.into_inner());
        if RT.get().is_none() {
            let built = Builder::new_multi_thread()
                .worker_threads(1)
                .thread_name("wings-history")
                .enable_all()
                .build()
                .map_err(|_| "Cannot initialize history reader")?;
            let _ = RT.set(built);
        }
    }
    Ok(RT.get().expect("initialized above"))
}

#[cfg(test)]
fn run_async<T: Send + 'static>(
    fut: impl Future<Output = Result<T, &'static str>> + Send + 'static,
) -> Result<T, &'static str> {
    let rt = runtime()?;
    if Handle::try_current().is_ok() {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        rt.spawn(async move {
            let _ = tx.send(fut.await);
        });
        rx.recv().map_err(|_| "History worker stopped")?
    } else {
        rt.block_on(fut)
    }
}

/// Whether reads on `a` can sign in: a stored token, or the tickets the shared HTTP client asks
/// [`crate::gateway_auth`] for.
fn can_sign_in(a: &Connection) -> bool {
    is_graphic_token(&a.token) || (a.token.is_empty() && has_auth(a))
}

pub(super) fn endpoint(a: &Connection, sid: &str) -> Result<Url, &'static str> {
    if !can_sign_in(a) || sid.is_empty() || matches!(sid, "." | "..") {
        return Err(INVALID);
    }
    let (mut u, _) = validate_gateway_base(a).map_err(|_| INVALID)?;
    u.path_segments_mut()
        .map_err(|_| INVALID)?
        .pop_if_empty()
        .extend(["api", "sessions", sid, "messages"]);
    Ok(u)
}

/// One history reply, not parsed yet, and the stored reply it is.
#[derive(Debug, Default)]
pub(super) struct Body {
    pub(super) bytes: Vec<u8>,
    pub(super) reply: Option<u64>,
    pub(super) etag: Option<String>,
    /// The saved copy that was asked about still holds; `bytes` is empty.
    pub(super) confirmed: bool,
    pub(super) not_modified: bool,
}

pub(super) async fn get_async(
    a: &Connection,
    url: Url,
    budget: u64,
    etag: Option<&str>,
    deadline_at: Instant,
    auth_state: &mut AuthState,
) -> Result<Body, &'static str> {
    get_with_hint(a, url, budget, etag, deadline_at, auth_state, None).await
}

async fn get_with_hint(
    a: &Connection,
    url: Url,
    budget: u64,
    etag: Option<&str>,
    deadline_at: Instant,
    auth_state: &mut AuthState,
    leading_rows: Option<&mut usize>,
) -> Result<Body, &'static str> {
    let (base, is_http) = validate_gateway_base(a).map_err(|_| INVALID)?;
    let resolved_bearer = if a.oauth {
        let base_token = auth_state.bearer.as_deref().unwrap_or(&a.token);
        if !is_graphic_token(base_token) {
            return Err("History access denied");
        }
        let remaining = deadline_at.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(TIMED_OUT);
        }
        let token =
            match tokio::time::timeout(remaining, ensure_fresh_bearer(&a.url, base_token, false))
                .await
                .map_err(|_| TIMED_OUT)?
            {
                Ok(Some(fresh)) if !fresh.is_empty() => fresh,
                Ok(Some(_)) | Ok(None) | Err(RefreshError::Transport(_)) => base_token.to_owned(),
                Err(RefreshError::AuthRejected) => return Err("History access denied"),
            };
        if !is_graphic_token(&token) {
            return Err("History access denied");
        }
        Some(token)
    } else {
        if !can_sign_in(a) {
            return Err("History access denied");
        }
        None
    };

    // After a 401 rotation, use the existing single-shot path for the rest
    // of the shrink loop. No further forced refresh or size hint.
    if let Some(bearer) = resolved_bearer.as_deref()
        && auth_state.refreshed
    {
        return super::http_fallback::get_no_refresh_async(
            a,
            url,
            is_http,
            bearer,
            budget,
            deadline_at,
        )
        .await;
    }

    let remaining = deadline_at.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(TIMED_OUT);
    }
    let prefix = base.path().trim_end_matches('/');
    let rel_path = url.path().strip_prefix(prefix).unwrap_or(url.path());
    let req = ProxyRequest {
        method: "GET".to_owned(),
        path: rel_path.to_owned(),
        query: url.query().map(str::to_owned),
        extra_headers: etag
            .map(|e| ("If-None-Match".to_owned(), e.to_owned()))
            .into_iter()
            .collect(),
        ..Default::default()
    };
    let mut conn = a.clone();
    if let Some(bearer) = resolved_bearer.as_deref() {
        conn.token = bearer.to_owned();
    }
    let client = HttpProxyClient::new(conn).map_err(map_proxy_err)?;
    let cap = usize::try_from(budget).unwrap_or(usize::MAX);
    let send = async {
        if let Some(rows) = leading_rows {
            client
                .forward_measured(&req, cap, drop_hint::count, rows)
                .await
        } else {
            client.forward_conditional_async(&req, cap).await
        }
    };
    let outcome = tokio::time::timeout(remaining, send)
        .await
        .map_err(|_| TIMED_OUT)?;

    if let Some(before) = resolved_bearer.as_deref() {
        let saw_401 = matches!(
            &outcome,
            Ok(got) if got.response.status == 401
        ) || matches!(&outcome, Err(ProxyError::HttpStatus(401)));
        if let Ok(Some(after)) = ensure_fresh_bearer(&a.url, before, false).await
            && is_graphic_token(&after)
            && after != before
        {
            auth_state.refreshed = true;
            auth_state.bearer = Some(after);
        } else if saw_401 {
            auth_state.refreshed = true;
        }
    }

    let got = outcome.map_err(map_proxy_err)?;
    let confirmed = etag.is_some() && got.response.status == 304;
    if !confirmed {
        map_status(got.response.status)?;
    }
    let headers = got.response.extra_headers.into_iter();
    Ok(Body {
        etag: headers
            .filter(|(k, _)| k.eq_ignore_ascii_case("etag"))
            .map(|(_, v)| v)
            .next(),
        bytes: got.response.body,
        reply: got.reply,
        not_modified: got.not_modified,
        confirmed,
    })
}

#[cfg(test)]
pub(super) fn fetch(
    a: &Connection,
    sid: &str,
    allowed_sids: &[String],
    kind: &Kind,
    edge: Vec<Row>,
) -> Result<Page, &'static str> {
    let (conn, sid, allowed, kind) = (
        a.clone(),
        sid.to_owned(),
        allowed_sids.to_vec(),
        kind.clone(),
    );
    let base = Base {
        edge,
        ..Default::default()
    };
    run_async(async move { fetch_async(&conn, &sid, &allowed, &kind, base, |_| {}).await })
}

async fn fetch_async(
    a: &Connection,
    sid: &str,
    allowed_sids: &[String],
    kind: &Kind,
    from: Base,
    early: impl Fn(Page),
) -> Result<Page, &'static str> {
    let Base {
        edge,
        painted,
        limit,
        copy,
        ahead,
    } = from;
    if ahead
        && let Some(copy) = &copy
        && copy.exists().await
    {
        return Err("Already on disk");
    }
    // What is on disk is shown at once, and stays if the gateway says it still holds.
    let mut etag = copy.as_ref().and_then(|c| c.preview_etag.clone());
    if let Some(copy) = &copy
        && let Some(found) = copy.load().await
    {
        match parse(
            a,
            sid,
            allowed_sids,
            kind,
            older::PAGE,
            Vec::new(),
            &found.body,
        ) {
            Ok(page) => {
                early(Page {
                    saved: true,
                    ..page
                });
                etag = found.etag;
            }
            Err(_) => copy.forget().await,
        }
    }
    let mut base = endpoint(a, sid)?;
    if let Kind::Detail(id) = kind {
        base.path_segments_mut().unwrap().push(&id.to_string());
    } else if matches!(kind, Kind::Around(_)) {
        base.path_segments_mut().unwrap().push("around");
    }
    base.query_pairs_mut()
        .append_pair("profile", &a.profile)
        .append_pair("inline_images", "false");
    let mut limit = match kind {
        Kind::Probe => 1,
        _ if limit == 0 => older::PAGE,
        _ => limit,
    };
    // Forward paging must include both the overlap and one new row, even on retries.
    let minimum = if matches!(kind, Kind::Newer { .. }) {
        2
    } else {
        1
    };
    limit = limit.max(minimum);
    let mut rejected = 0;
    let deadline_at = Instant::now() + READ_DEADLINE;
    let mut auth_state = AuthState::default();
    let mut escalated = false;
    let (body, limit, budget) = loop {
        if Instant::now() >= deadline_at {
            return Err(TIMED_OUT);
        }
        let mut u = base.clone();
        match kind {
            Kind::Detail(_) => {}
            Kind::Around(row_id) => {
                u.query_pairs_mut()
                    .append_pair("row_id", &row_id.to_string())
                    .append_pair("limit", &limit.to_string())
                    .append_pair("tool_preview_chars", "2048");
            }
            Kind::Newer { offset, .. } => {
                u.query_pairs_mut()
                    .append_pair("order", "oldest")
                    .append_pair("offset", &offset.to_string())
                    .append_pair("limit", &limit.to_string())
                    .append_pair("include_compacted", "true")
                    .append_pair("tool_preview_chars", "2048");
            }
            Kind::Tail | Kind::Probe | Kind::Older(_) => {
                let mut q = u.query_pairs_mut();
                q.append_pair("limit", &limit.to_string())
                    .append_pair("order", "latest")
                    .append_pair("include_compacted", "true")
                    .append_pair("tool_preview_chars", "2048");
                if let Kind::Older(cursor) = kind {
                    q.append_pair("before_cursor", cursor);
                }
            }
        }
        let budget = if escalated {
            ESCALATED_LIMIT
        } else if matches!(kind, Kind::Detail(_)) || limit > older::PAGE {
            4 * LIMIT
        } else {
            LIMIT
        };
        let smallest = matches!(kind, Kind::Detail(_)) || limit == minimum;
        let mut rows = 0;
        // Only chronological, exclusive before-cursor slices lose their leading
        // rows this way. The final normal request and the escalation are real reads.
        let measure =
            (matches!(kind, Kind::Older(_)) && limit >= 4 && rejected > 0).then_some(&mut rows);
        let result = get_with_hint(
            a,
            u,
            budget,
            etag.as_deref(),
            deadline_at,
            &mut auth_state,
            measure,
        )
        .await;
        match result {
            Err(LARGE) if !smallest => {
                (rejected, limit) = drop_hint::shrink(limit, minimum, rows);
            }
            Err(LARGE) if !escalated && budget < ESCALATED_LIMIT => escalated = true,
            Err(e @ (NOT_FOUND | "History access denied")) if copy.is_some() => {
                if let Some(copy) = &copy {
                    copy.forget().await;
                }
                return Err(e);
            }
            other => break (other?, limit, budget),
        }
    };
    let reply = body.reply;
    if painted.is_some() && reply == painted {
        return Ok(Page {
            reply,
            unchanged: true,
            ..Default::default()
        });
    }
    let mut page = Page {
        unchanged: true,
        ..Default::default()
    };
    if !body.confirmed {
        page = parse(a, sid, allowed_sids, kind, limit, edge, &body.bytes)?;
        page.reply = reply;
        if !body.not_modified {
            page.fits = (rejected > 0 && !escalated).then_some(limit);
            page.load = if escalated {
                fit::Load::Escalated
            } else {
                fit::Load::Normal {
                    rejected,
                    light: body.bytes.len() as u64 <= budget / 4,
                }
            };
        }
    }
    if let Some(copy) = copy {
        copy.keep(body, a);
    }
    Ok(page)
}

#[cfg(test)]
#[path = "tests_http.rs"]
mod tests;

#[cfg(test)]
mod retry_tests;

#[cfg(test)]
#[path = "../history_tests.rs"]
mod cache_tests;

#[cfg(test)]
mod collect_allowed_sids_tests {
    use super::*;

    #[test]
    fn collect_allowed_sids_preserves_order_dedups_and_caps() {
        let mut extras = HashMap::new();
        extras.insert(
            "s0".into(),
            SessionExtras {
                durable_id: "d0".into(),
                lineage_ids: vec![
                    "".into(),
                    "s0".into(),
                    "l1".into(),
                    "d0".into(),
                    "look".into(),
                    "l2".into(),
                    "l1".into(),
                ],
                ..Default::default()
            },
        );
        let lookup = String::from("look");
        assert_eq!(
            collect_allowed_sids("s0", &lookup, &extras),
            vec!["s0", "look", "d0", "l1", "l2"]
        );
        assert_eq!(
            collect_allowed_sids("missing", "", &extras),
            vec!["missing"]
        );
        assert_eq!(collect_allowed_sids("", "", &extras), vec![""]);

        let mut many: Vec<String> = (0..MAX_LINEAGE_IDS + 500)
            .map(|i| format!("id-{i}"))
            .collect();
        extras.insert(
            "big".into(),
            SessionExtras {
                durable_id: "dur".into(),
                lineage_ids: many.clone(),
                ..Default::default()
            },
        );
        let got = collect_allowed_sids("big", "lk", &extras);
        assert_eq!(got.len(), MAX_LINEAGE_IDS);
        assert_eq!(&got[..5], ["big", "lk", "dur", "id-0", "id-1"]);
        assert_eq!(got.last().unwrap(), &format!("id-{}", MAX_LINEAGE_IDS - 4));

        many.clear();
        many.extend(std::iter::repeat_n("dup".to_owned(), 2_000));
        many.push("".into());
        many.push("tail".into());
        extras.insert(
            "dups".into(),
            SessionExtras {
                lineage_ids: many,
                ..Default::default()
            },
        );
        assert_eq!(
            collect_allowed_sids("dups", "dups", &extras),
            vec!["dups", "dup", "tail"]
        );
    }
}
