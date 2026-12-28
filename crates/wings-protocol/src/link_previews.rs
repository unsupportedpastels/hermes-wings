//! Pure-Rust GitHub PR and Linear issue link detection, bounded TTL caching,
//! and authenticated preview client matching Desktop (`519585b`) `github-pr-links.ts`
//! and `linear-issue-links.ts`.

use crate::api::Connection;
use crate::http_proxy::{ProxyError, auth_header};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;
use url::Url;

mod sanitize;

pub const MAX_CONCURRENT: usize = 4;
pub const DEFAULT_CACHE_MAX_ENTRIES: usize = 256;
pub const TTL_ACTIVE: Duration = Duration::from_secs(5 * 60);
pub const TTL_SETTLED: Duration = Duration::from_secs(30 * 60);
pub const TTL_ERROR: Duration = Duration::from_secs(2 * 60);
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
pub const MAX_PREVIEW_RESPONSE_BYTES: usize = 128 * 1024;
const MAX_PR_NUMBER: u64 = i32::MAX as u64;

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct GitHubPrRef {
    pub owner: String,
    pub repo: String,
    pub number: u32,
    pub subpath: String,
    pub fragment: String,
}

impl GitHubPrRef {
    pub fn key(&self) -> String {
        let (o, r) = (
            self.owner.to_ascii_lowercase(),
            self.repo.to_ascii_lowercase(),
        );
        format!("{o}/{r}#{}", self.number)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct LinearIssueRef {
    pub workspace: String,
    pub identifier: String,
    pub slug: String,
    pub fragment: String,
}

impl LinearIssueRef {
    pub fn key(&self) -> String {
        let w = self.workspace.to_ascii_lowercase();
        let id = self.identifier.to_ascii_uppercase();
        format!("{w}/{id}")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DetectedLink {
    GitHubPr(GitHubPrRef),
    LinearIssue(LinearIssueRef),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GitHubPrState {
    Open,
    Merged,
    Closed,
    Draft,
}

impl GitHubPrState {
    pub const fn is_settled(self) -> bool {
        matches!(self, Self::Merged | Self::Closed)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitHubPrPreview {
    pub owner: String,
    pub repo: String,
    pub number: u32,
    pub state: GitHubPrState,
    pub title: String,
    #[serde(default)]
    pub draft: bool,
    #[serde(default)]
    pub merged: bool,
    #[serde(default)]
    pub body_excerpt: String,
    #[serde(default)]
    pub head_ref: String,
    #[serde(default)]
    pub base_ref: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub updated_at: String,
    #[serde(default)]
    pub additions: Option<u64>,
    #[serde(default)]
    pub deletions: Option<u64>,
    #[serde(default)]
    pub changed_files: Option<u64>,
    #[serde(default)]
    pub is_private: bool,
    #[serde(default)]
    pub url: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LinearIssueStateType {
    Backlog,
    Canceled,
    Completed,
    Started,
    Triage,
    Unstarted,
}

impl LinearIssueStateType {
    pub const fn is_settled(self) -> bool {
        matches!(self, Self::Completed | Self::Canceled)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinearIssueLabel {
    pub name: String,
    #[serde(default)]
    pub color: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LinearIssuePreview {
    #[serde(default)]
    pub workspace: String,
    pub identifier: String,
    pub title: String,
    #[serde(default, alias = "bodyExcerpt")]
    pub description_excerpt: String,
    #[serde(default)]
    pub state_name: String,
    pub state_type: LinearIssueStateType,
    #[serde(default)]
    pub state_color: String,
    #[serde(default)]
    pub priority: u8,
    #[serde(default)]
    pub priority_label: String,
    #[serde(default)]
    pub assignee: String,
    #[serde(default)]
    pub team_key: String,
    #[serde(default)]
    pub team_name: String,
    #[serde(default)]
    pub project_name: String,
    #[serde(default)]
    pub labels: Vec<LinearIssueLabel>,
    #[serde(default)]
    pub updated_at: String,
    #[serde(default)]
    pub url: String,
}

/// Redacted error returned by `LinkPreviewClient` (never includes URLs or tokens).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkPreviewError {
    InvalidUrl(&'static str),
    Unauthorized,
    NotFound,
    Unsupported,
    BadRequest,
    RedirectBlocked(u16),
    RateLimited,
    HttpStatus(u16),
    InvalidResponse,
    Transport(&'static str),
    Cancelled,
}

impl LinkPreviewError {
    pub const fn is_retryable(&self) -> bool {
        matches!(
            self,
            Self::RateLimited | Self::HttpStatus(500..=599) | Self::Transport(_)
        )
    }

    pub const fn is_unsupported(&self) -> bool {
        matches!(self, Self::Unsupported)
    }
}

impl fmt::Display for LinkPreviewError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidUrl(m) | Self::Transport(m) => f.write_str(m),
            Self::Unauthorized => f.write_str("gateway rejected preview authorization"),
            Self::NotFound => f.write_str("preview resource not found"),
            Self::Unsupported => f.write_str("gateway does not support link previews"),
            Self::BadRequest => f.write_str("invalid preview request"),
            Self::RedirectBlocked(c) => write!(f, "unexpected redirect status {c}"),
            Self::RateLimited => f.write_str("preview request rate-limited"),
            Self::HttpStatus(c) => write!(f, "preview request failed with status {c}"),
            Self::InvalidResponse => f.write_str("invalid preview response payload"),
            Self::Cancelled => f.write_str("preview lookup cancelled"),
        }
    }
}

impl std::error::Error for LinkPreviewError {}

use sanitize::{
    classify_404, is_valid_github_owner, is_valid_github_repo, is_valid_linear_identifier,
    is_valid_linear_workspace, read_json_bounded,
};

fn parse_public_http_url(href: &str) -> Option<Url> {
    let url = Url::parse(href.trim()).ok()?;
    let ok = matches!(url.scheme(), "http" | "https")
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none();
    ok.then_some(url)
}

/// Parse `https://github.com/<owner>/<repo>/pull/<n>[/<subpath>][#fragment]`.
pub fn parse_github_pr_url(href: &str) -> Option<GitHubPrRef> {
    let url = parse_public_http_url(href)?;
    let host = url.host_str()?.to_ascii_lowercase();
    if !matches!(host.as_str(), "github.com" | "www.github.com") {
        return None;
    }
    let path = url.path().trim_end_matches('/').strip_prefix('/')?;
    let mut parts = path.splitn(5, '/');
    let (owner, repo, kind, digits) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
    let rest = parts.next().unwrap_or("");
    if kind != "pull"
        || !is_valid_github_owner(owner)
        || !is_valid_github_repo(repo)
        || !(1..=10).contains(&digits.len())
        || digits.starts_with('0')
        || !digits.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let num: u64 = digits.parse().ok()?;
    if !(1..=MAX_PR_NUMBER).contains(&num) {
        return None;
    }
    Some(GitHubPrRef {
        owner: owner.to_owned(),
        repo: repo.to_owned(),
        number: u32::try_from(num).ok()?,
        subpath: rest.trim_end_matches('/').to_owned(),
        fragment: url.fragment().unwrap_or("").to_owned(),
    })
}

/// Parse `https://linear.app/<workspace>/issue/<TEAM-123>[/<slug>][#fragment]`.
pub fn parse_linear_issue_url(href: &str) -> Option<LinearIssueRef> {
    let url = parse_public_http_url(href)?;
    let host = url.host_str()?.to_ascii_lowercase();
    if !matches!(host.as_str(), "linear.app" | "www.linear.app") {
        return None;
    }
    let path = url.path().trim_end_matches('/').strip_prefix('/')?;
    let mut parts = path.split('/');
    let (ws, kind, id) = (parts.next()?, parts.next()?, parts.next()?);
    let slug = parts.next().unwrap_or("");
    if parts.next().is_some()
        || kind != "issue"
        || !is_valid_linear_workspace(ws)
        || !is_valid_linear_identifier(id)
    {
        return None;
    }
    Some(LinearIssueRef {
        workspace: ws.to_ascii_lowercase(),
        identifier: id.to_ascii_uppercase(),
        slug: slug.to_owned(),
        fragment: url.fragment().unwrap_or("").to_owned(),
    })
}

fn scan_prose_urls(prose: &str, seen: &mut HashSet<String>, out: &mut Vec<DetectedLink>) {
    let bytes = prose.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let is_https = bytes[i..].starts_with(b"https://");
        if is_https || bytes[i..].starts_with(b"http://") {
            let mut end = i + if is_https { 8 } else { 7 };
            while end < bytes.len()
                && !bytes[end].is_ascii_whitespace()
                && !matches!(bytes[end], b'<' | b'>' | b'"' | b'\'' | b'`')
            {
                end += 1;
            }
            let cand = sanitize::trim_trailing_url_punct(&prose[i..end]);
            if let Some(pr) = parse_github_pr_url(cand) {
                if seen.insert(format!("pr:{}", pr.key())) {
                    out.push(DetectedLink::GitHubPr(pr));
                }
            } else if let Some(issue) = parse_linear_issue_url(cand)
                && seen.insert(format!("linear:{}", issue.key()))
            {
                out.push(DetectedLink::LinearIssue(issue));
            }
            i = end;
        } else {
            i += 1;
        }
    }
}

/// Detect deduplicated GitHub PR and Linear issue links, ignoring fenced/inline code.
pub fn detect_links_in_text(text: &str) -> Vec<DetectedLink> {
    detect_links_in_messages([text])
}

/// Detect deduplicated links across multiple messages, preserving first-seen order.
pub fn detect_links_in_messages<'a>(texts: impl IntoIterator<Item = &'a str>) -> Vec<DetectedLink> {
    let (mut seen, mut out) = (HashSet::new(), Vec::new());
    for text in texts {
        scan_prose_urls(&sanitize::strip_markdown_code(text), &mut seen, &mut out);
    }
    out
}

fn with_https(label: &str) -> String {
    let has_scheme = label
        .get(..7)
        .is_some_and(|s| s.eq_ignore_ascii_case("http://"))
        || label
            .get(..8)
            .is_some_and(|s| s.eq_ignore_ascii_case("https://"));
    if has_scheme {
        label.to_owned()
    } else {
        format!("https://{label}")
    }
}

pub fn is_restated_pr_label(text: &str, pr: &GitHubPrRef) -> bool {
    let label = text.trim();
    if label.is_empty()
        || parse_github_pr_url(&with_https(label)).is_some_and(|p| p.key() == pr.key())
    {
        return true;
    }
    let lower = label.to_ascii_lowercase();
    let rest = lower
        .strip_prefix("pull request")
        .or_else(|| lower.strip_prefix("pr"))
        .unwrap_or(&lower)
        .trim_start();
    rest.strip_prefix('#').and_then(|d| d.parse::<u32>().ok()) == Some(pr.number)
}

pub fn is_restated_linear_label(text: &str, issue: &LinearIssueRef) -> bool {
    let label = text.trim();
    label.is_empty()
        || label.eq_ignore_ascii_case(&issue.identifier)
        || parse_linear_issue_url(&with_https(label)).is_some_and(|p| p.key() == issue.key())
}

struct CacheEntry<V> {
    value: V,
    expires_at: Instant,
    seq: u64,
}

/// Bounded in-memory TTL cache with FIFO eviction once `max_entries` is reached.
pub struct LinkPreviewCache<V> {
    max_entries: usize,
    next_seq: u64,
    entries: HashMap<String, CacheEntry<V>>,
}

impl<V> LinkPreviewCache<V> {
    pub fn new(max_entries: usize) -> Self {
        Self {
            max_entries,
            next_seq: 0,
            entries: HashMap::new(),
        }
    }
    pub fn len(&self) -> usize {
        self.entries.len()
    }
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
    pub fn clear(&mut self) {
        self.entries.clear();
    }
    pub fn remove(&mut self, key: &str) -> Option<V> {
        self.entries.remove(key).map(|e| e.value)
    }
    pub fn get(&mut self, key: &str) -> Option<&V> {
        self.get_at(key, Instant::now())
    }
    pub fn get_at(&mut self, key: &str, now: Instant) -> Option<&V> {
        if self.entries.get(key).is_some_and(|e| now >= e.expires_at) {
            self.entries.remove(key);
            return None;
        }
        self.entries.get(key).map(|e| &e.value)
    }
    pub fn insert(&mut self, key: String, value: V, ttl: Duration) {
        self.insert_at(key, value, ttl, Instant::now());
    }
    pub fn insert_at(&mut self, key: String, value: V, ttl: Duration, now: Instant) {
        if self.max_entries == 0 || ttl.is_zero() {
            return;
        }
        let Some(expires_at) = now.checked_add(ttl) else {
            return;
        };
        self.entries.retain(|_, e| now < e.expires_at);
        if !self.entries.contains_key(&key) && self.entries.len() >= self.max_entries {
            let oldest = self.entries.iter().min_by_key(|(_, e)| e.seq);
            if let Some(evict) = oldest.map(|(k, _)| k.clone()) {
                self.entries.remove(&evict);
            }
        }
        let seq = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1);
        let entry = CacheEntry {
            value,
            expires_at,
            seq,
        };
        self.entries.insert(key, entry);
    }
}

#[derive(Clone, Debug)]
enum CachedPreview {
    GitHubPr(GitHubPrPreview),
    LinearIssue(LinearIssuePreview),
}

fn validate_gateway_base(conn: &Connection) -> Result<(Url, bool), LinkPreviewError> {
    crate::http_proxy::validate_gateway_base(conn)
        .map_err(|_| LinkPreviewError::InvalidUrl("invalid gateway URL"))
}

fn build_http_client(no_proxy: bool) -> Result<reqwest::Client, LinkPreviewError> {
    let mut b = crate::http_proxy::pin_localhost_loopback(reqwest::Client::builder())
        .user_agent(crate::http_proxy::WINGS_USER_AGENT)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(REQUEST_TIMEOUT);
    if no_proxy {
        b = b.no_proxy();
    }
    b.build()
        .map_err(|_| LinkPreviewError::Transport("failed to build HTTP client"))
}

/// Cache/endpoint metadata `(kind, ref_key, path, params)` for `fetch_cached`.
struct PreviewReq<'a>(&'a str, &'a str, &'a str, &'a [(&'a str, &'a str)]);

/// Authenticated, concurrency-bounded preview client with no-redirect policy and TTL cache.
pub struct LinkPreviewClient {
    https_client: reqwest::Client,
    loopback_client: reqwest::Client,
    semaphore: Arc<Semaphore>,
    max_concurrent: usize,
    cache: Mutex<LinkPreviewCache<CachedPreview>>,
    known_supported: Mutex<HashSet<String>>,
}

impl LinkPreviewClient {
    pub fn new() -> Result<Self, LinkPreviewError> {
        Self::with_limits(MAX_CONCURRENT, DEFAULT_CACHE_MAX_ENTRIES)
    }

    pub fn with_limits(max_c: usize, max_entries: usize) -> Result<Self, LinkPreviewError> {
        let bounded = max_c.clamp(1, MAX_CONCURRENT);
        Ok(Self {
            https_client: build_http_client(false)?,
            loopback_client: build_http_client(true)?,
            semaphore: Arc::new(Semaphore::new(bounded)),
            max_concurrent: bounded,
            cache: Mutex::new(LinkPreviewCache::new(max_entries)),
            known_supported: Mutex::new(HashSet::new()),
        })
    }

    pub fn max_concurrent(&self) -> usize {
        self.max_concurrent
    }

    pub fn clear_cache(&self) {
        if let Ok(mut cache) = self.cache.lock() {
            cache.clear();
        }
        if let Ok(mut known) = self.known_supported.lock() {
            known.clear();
        }
    }

    async fn get_json<T: serde::de::DeserializeOwned>(
        &self,
        conn: &Connection,
        path: &str,
        params: &[(&str, &str)],
    ) -> Result<T, LinkPreviewError> {
        let (mut url, is_http) = validate_gateway_base(conn)?;
        let prefix = url.path().trim_end_matches('/').to_owned();
        url.set_path(&format!("{prefix}{path}"));
        url.query_pairs_mut().extend_pairs(params.iter().copied());
        let profile = conn.profile.trim();
        if !profile.is_empty() {
            url.query_pairs_mut().append_pair("profile", profile);
        }
        use LinkPreviewError as E;
        use reqwest::header::{HeaderName, HeaderValue};
        let client = if is_http {
            &self.loopback_client
        } else {
            &self.https_client
        };
        let auth = auth_header(conn).await.map_err(|e| match e {
            ProxyError::HttpStatus(401 | 403) => E::Unauthorized,
            ProxyError::InvalidRequest(_) => E::InvalidUrl("invalid authorization token"),
            _ => E::Transport("invalid authorization"),
        })?;
        let signed = crate::gateway_auth::http_auth(conn, "GET", &url, None).await;
        let auth = match signed.transpose().map_err(E::Transport)? {
            Some((name, value)) => {
                let mut val = HeaderValue::from_str(&value)
                    .map_err(|_| E::Transport("invalid authorization"))?;
                val.set_sensitive(true);
                Some((name, val))
            }
            None => auth,
        };
        let bearer = if conn.oauth {
            auth.as_ref()
                .filter(|(n, _)| *n == "authorization")
                .and_then(|(_, v)| v.to_str().ok()?.strip_prefix("Bearer ").map(str::to_owned))
        } else {
            None
        };
        let extra = crate::credentials::runtime_headers(&conn.url);
        let build_req = |hdr: Option<(&'static str, HeaderValue)>| {
            let auth_name = hdr.as_ref().map(|(n, _)| *n);
            let mut req = client.get(url.clone());
            for (k, v) in &extra {
                if sanitize::is_blocked_runtime_header(k, auth_name) {
                    continue;
                }
                if let (Ok(n), Ok(mut v)) = (k.parse::<HeaderName>(), HeaderValue::from_str(v)) {
                    v.set_sensitive(true);
                    req = req.header(n, v);
                }
            }
            if let Some((hdr, val)) = hdr {
                req = req.header(hdr, val);
            }
            req
        };
        let send_err = |e: reqwest::Error| {
            E::Transport(if e.is_timeout() {
                "preview request timed out"
            } else {
                "preview request failed"
            })
        };
        let _permit = self.semaphore.acquire().await.map_err(|_| E::Cancelled)?;
        let mut resp = build_req(auth).send().await.map_err(send_err)?;
        if resp.status().as_u16() == 401
            && let Some(current) = bearer.as_deref()
            && let Ok(Some(rotated)) =
                crate::credentials::ensure_fresh_bearer(&conn.url, current, true).await
            && crate::http_proxy::is_graphic_token(&rotated)
            && rotated != current
            && let Ok(mut retry_val) = HeaderValue::from_str(&format!("Bearer {rotated}"))
        {
            retry_val.set_sensitive(true);
            resp = build_req(Some(("authorization", retry_val)))
                .send()
                .await
                .map_err(send_err)?;
        }
        match resp.status().as_u16() {
            200..=299 => read_json_bounded(&mut resp).await,
            c @ (300..=303 | 305..=399) => Err(E::RedirectBlocked(c)),
            400 => Err(E::BadRequest),
            401 | 403 => Err(E::Unauthorized),
            404 => classify_404(&mut resp).await,
            405 | 501 => Err(E::Unsupported),
            429 => Err(E::RateLimited),
            other => Err(E::HttpStatus(other)),
        }
    }

    fn note_supported(&self, ep: &str) {
        if let Ok(mut k) = self.known_supported.lock() {
            if k.len() >= 128 {
                k.clear();
            }
            k.insert(ep.to_owned());
        }
    }

    async fn fetch_cached<T: serde::de::DeserializeOwned + Clone>(
        &self,
        conn: &Connection,
        PreviewReq(kind, ref_key, path, params): PreviewReq<'_>,
        bypass_cache: bool,
        wrap: fn(T) -> CachedPreview,
        unwrap: fn(&CachedPreview) -> Option<&T>,
        is_settled: fn(&T) -> bool,
    ) -> Result<T, LinkPreviewError> {
        let (base, _) = validate_gateway_base(conn)?;
        let key = sanitize::preview_cache_key(kind, &base, conn, ref_key);
        let ep = sanitize::endpoint_key(kind, &base, conn);
        if !bypass_cache
            && let Ok(mut c) = self.cache.lock()
            && let Some(hit) = c.get(&key).and_then(unwrap)
        {
            return Ok(hit.clone());
        }
        let val: T = match self.get_json(conn, path, params).await {
            Ok(v) => {
                self.note_supported(&ep);
                v
            }
            Err(LinkPreviewError::Unsupported) => {
                let seen = self.known_supported.lock().is_ok_and(|k| k.contains(&ep));
                return Err(if seen {
                    LinkPreviewError::NotFound
                } else {
                    LinkPreviewError::Unsupported
                });
            }
            Err(e) => {
                if matches!(
                    e,
                    LinkPreviewError::BadRequest
                        | LinkPreviewError::NotFound
                        | LinkPreviewError::RateLimited
                ) {
                    self.note_supported(&ep);
                }
                return Err(e);
            }
        };
        let ttl = if is_settled(&val) {
            TTL_SETTLED
        } else {
            TTL_ACTIVE
        };
        let cached = wrap(val);
        let out = unwrap(&cached)
            .cloned()
            .ok_or(LinkPreviewError::InvalidResponse)?;
        if let Ok(mut c) = self.cache.lock() {
            c.insert(key, cached, ttl);
        }
        Ok(out)
    }

    pub async fn fetch_github_pr(
        &self,
        conn: &Connection,
        pr: &GitHubPrRef,
    ) -> Result<GitHubPrPreview, LinkPreviewError> {
        self.fetch_github_pr_inner(conn, pr, false).await
    }

    /// Fetches a GitHub PR preview bypassing the in-client TTL cache (for explicit refresh).
    pub async fn fetch_github_pr_fresh(
        &self,
        conn: &Connection,
        pr: &GitHubPrRef,
    ) -> Result<GitHubPrPreview, LinkPreviewError> {
        self.fetch_github_pr_inner(conn, pr, true).await
    }

    async fn fetch_github_pr_inner(
        &self,
        conn: &Connection,
        pr: &GitHubPrRef,
        bypass_cache: bool,
    ) -> Result<GitHubPrPreview, LinkPreviewError> {
        if !is_valid_github_owner(&pr.owner)
            || !is_valid_github_repo(&pr.repo)
            || pr.number == 0
            || u64::from(pr.number) > MAX_PR_NUMBER
        {
            return Err(LinkPreviewError::BadRequest);
        }
        let num = pr.number.to_string();
        let params = [
            ("owner", pr.owner.as_str()),
            ("repo", pr.repo.as_str()),
            ("number", &num),
        ];
        self.fetch_cached(
            conn,
            PreviewReq("pr", &pr.key(), "/api/git/github-pr", &params),
            bypass_cache,
            |p| CachedPreview::GitHubPr(sanitize::sanitize_pr(p)),
            |v| match v {
                CachedPreview::GitHubPr(p) => Some(p),
                CachedPreview::LinearIssue(_) => None,
            },
            |p| p.state.is_settled(),
        )
        .await
    }

    pub async fn fetch_linear_issue(
        &self,
        conn: &Connection,
        issue: &LinearIssueRef,
    ) -> Result<LinearIssuePreview, LinkPreviewError> {
        self.fetch_linear_issue_inner(conn, issue, false).await
    }

    /// Fetches a Linear issue preview bypassing the in-client TTL cache (for explicit refresh).
    pub async fn fetch_linear_issue_fresh(
        &self,
        conn: &Connection,
        issue: &LinearIssueRef,
    ) -> Result<LinearIssuePreview, LinkPreviewError> {
        self.fetch_linear_issue_inner(conn, issue, true).await
    }

    async fn fetch_linear_issue_inner(
        &self,
        conn: &Connection,
        issue: &LinearIssueRef,
        bypass_cache: bool,
    ) -> Result<LinearIssuePreview, LinkPreviewError> {
        if !is_valid_linear_workspace(&issue.workspace)
            || !is_valid_linear_identifier(&issue.identifier)
        {
            return Err(LinkPreviewError::BadRequest);
        }
        let params = [
            ("workspace", issue.workspace.as_str()),
            ("identifier", issue.identifier.as_str()),
        ];
        self.fetch_cached(
            conn,
            PreviewReq("linear", &issue.key(), "/api/linear/issue", &params),
            bypass_cache,
            |i| CachedPreview::LinearIssue(sanitize::sanitize_issue(i)),
            |v| match v {
                CachedPreview::LinearIssue(i) => Some(i),
                CachedPreview::GitHubPr(_) => None,
            },
            |i| i.state_type.is_settled(),
        )
        .await
    }
}

#[cfg(test)]
#[path = "link_previews_tests.rs"]
mod response_limit_tests;
#[cfg(test)]
mod tests;
