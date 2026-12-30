//! Read public Wings history without account credentials, gateway state or a checkout.
#[path = "source_news.rs"]
mod news;
pub use news::{NewsSection, latest_number, newer_sections, parse_heading};
use reqwest::{StatusCode, blocking::Client, header};
use serde_json::{Value, json};
use std::{
    io::Read,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

const HISTORY: &str = "https://api.github.com/repos/unsupportedpastels/hermes-wings/commits";
const NEWS: &str = "https://raw.githubusercontent.com/unsupportedpastels/hermes-wings";
const INVALID: &str = "Cannot read the public Wings history. Try again later.";
const LIMITED: &str = "GitHub is limiting requests. Try again later.";
const OFFLINE: &str = "Could not reach GitHub. Check your connection and try again.";
const MAX_BYTES: u64 = 4 * 1024 * 1024;
const MAX_NEWS_BYTES: u64 = 128 * 1024;

#[derive(Default)]
pub struct History {
    etag: Option<header::HeaderValue>,
    last: Option<Value>,
    retry_at: u64,
    news_retry_sha: Option<String>,
}

pub fn object_id(s: &str) -> bool {
    s.len() == 40
        && s.bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}
fn text(v: &Value) -> String {
    v.as_str()
        .unwrap_or_default()
        .lines()
        .next()
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_control())
        .take(240)
        .collect()
}
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

impl History {
    /// Unix timestamp (seconds) until which rate-limited checks should wait, or `0`.
    pub fn retry_at(&self) -> u64 {
        self.retry_at
    }

    /// Run on a worker. The endpoint is not a bridge argument or a preference.
    pub fn check(
        &mut self,
        commit: &str,
        tree: &str,
        installed_news: Option<u64>,
    ) -> Result<Value, &'static str> {
        self.fetch_with_news(HISTORY, Some(NEWS), commit, tree, installed_news)
    }

    #[cfg(test)]
    fn fetch(&mut self, url: &str, commit: &str, tree: &str) -> Result<Value, &'static str> {
        self.fetch_with_news(url, None, commit, tree, None)
    }

    fn fetch_with_news(
        &mut self,
        url: &str,
        news_base: Option<&str>,
        commit: &str,
        tree: &str,
        installed_news: Option<u64>,
    ) -> Result<Value, &'static str> {
        if now() < self.retry_at {
            return Err(LIMITED);
        }
        let client = Client::builder()
            .https_only(!cfg!(test))
            .no_proxy()
            .timeout(Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
            .user_agent("Hermes-Wings")
            .build()
            .map_err(|_| OFFLINE)?;
        let mut changes = vec![];
        let mut target = String::new();
        let mut etag = None;
        let mut base = None;
        // Pin subsequent pages to the first response, not a moving main. The
        // full ancestry check still runs against Git before any source executes.
        for page in 1..=5 {
            if now() < self.retry_at {
                return Err(LIMITED);
            }
            let branch = if page == 1 { "main" } else { &target };
            let mut req = client.get(format!("{url}?sha={branch}&per_page=100&page={page}"));
            if page == 1
                && let Some(value) = &self.etag
            {
                req = req.header(header::IF_NONE_MATCH, value.clone());
            }
            let resp = req.send().map_err(|_| OFFLINE)?;
            let status = resp.status();
            let headers = resp.headers();
            let number = |key: &str| headers.get(key)?.to_str().ok()?.parse::<u64>().ok();
            if matches!(
                status,
                StatusCode::FORBIDDEN | StatusCode::TOO_MANY_REQUESTS
            ) || number("x-ratelimit-remaining") == Some(0)
            {
                self.retry_at = number("x-ratelimit-reset")
                    .unwrap_or(0)
                    .max(now().saturating_add(number("retry-after").unwrap_or(60)));
                if !status.is_success() && status != StatusCode::NOT_MODIFIED {
                    return Err(LIMITED);
                }
            }
            if page == 1 {
                if status == StatusCode::NOT_MODIFIED {
                    let mut cached = self.last.clone().ok_or(INVALID)?;
                    let sha = cached["targetSha"]
                        .as_str()
                        .filter(|s| object_id(s))
                        .map(str::to_owned);
                    if let (Some(base_url), Some(installed), Some(sha)) =
                        (news_base, installed_news, sha)
                        && self.news_retry_sha.as_deref() == Some(sha.as_str())
                    {
                        self.attach_news(&client, base_url, &sha, installed, &mut cached);
                        self.last = Some(cached.clone());
                    }
                    return Ok(cached);
                }
                etag = headers.get(header::ETAG).cloned();
            }
            if status != StatusCode::OK {
                return Err(INVALID);
            }
            let mut bytes = vec![];
            resp.take(MAX_BYTES + 1)
                .read_to_end(&mut bytes)
                .map_err(|_| OFFLINE)?;
            if bytes.len() as u64 > MAX_BYTES {
                return Err(INVALID);
            }
            let rows: Vec<Value> = serde_json::from_slice(&bytes).map_err(|_| INVALID)?;
            for row in &rows {
                let sha = row["sha"]
                    .as_str()
                    .filter(|s| object_id(s))
                    .ok_or(INVALID)?;
                let c = &row["commit"];
                let hash = c["tree"]["sha"]
                    .as_str()
                    .filter(|s| object_id(s))
                    .ok_or(INVALID)?;
                if target.is_empty() {
                    target = sha.to_owned();
                }
                if sha == commit || hash == tree {
                    base = Some(sha.to_owned());
                    break;
                }
                let at = OffsetDateTime::parse(
                    c["author"]["date"].as_str().unwrap_or_default(),
                    &Rfc3339,
                )
                .map_or(0, |d| d.unix_timestamp());
                changes.push(json!({"sha":sha,"summary":text(&c["message"]),"author":text(&c["author"]["name"]),"at":at}));
            }
            if base.is_some() || rows.len() < 100 {
                break;
            }
        }
        if target.is_empty() {
            return Err(INVALID);
        }
        let mut value = json!({"currentSha":base.as_deref().unwrap_or(commit),"targetSha":target,
            "behind":base.as_ref().map(|_|changes.len()),"updateAvailable":!changes.is_empty(),
            "commits":changes,"fetchedAt":now()*1000,"dirty":false});
        if base.is_none() {
            value["message"] = json!(
                "This build is not from the public repository. The latest public version may be older or different."
            );
        }
        self.news_retry_sha = None;
        if !changes.is_empty()
            && object_id(&target)
            && let (Some(base_url), Some(installed)) = (news_base, installed_news)
        {
            self.attach_news(&client, base_url, &target, installed, &mut value);
        }
        self.etag = etag;
        self.last = Some(value.clone());
        Ok(value)
    }

    fn attach_news(
        &mut self,
        client: &Client,
        base_url: &str,
        target: &str,
        installed: u64,
        value: &mut Value,
    ) {
        if !object_id(target) {
            self.news_retry_sha = None;
            return;
        }
        let url = format!("{base_url}/{target}/NEWS.md");
        let resp = match client.get(url).send() {
            Ok(r) => r,
            Err(_) => {
                self.news_retry_sha = Some(target.to_owned());
                return;
            }
        };
        let status = resp.status();
        if status.is_server_error() {
            self.news_retry_sha = Some(target.to_owned());
            return;
        }
        self.news_retry_sha = None;
        if status != StatusCode::OK {
            return;
        }
        let mut bytes = Vec::new();
        if resp
            .take(MAX_NEWS_BYTES + 1)
            .read_to_end(&mut bytes)
            .is_err()
            || bytes.len() as u64 > MAX_NEWS_BYTES
        {
            return;
        }
        let Ok(body) = std::str::from_utf8(&bytes) else {
            return;
        };
        let sections = newer_sections(body, installed);
        if !sections.is_empty() {
            value["news"] = Value::Array(sections.iter().map(NewsSection::to_json).collect());
        }
    }
}

/// Seal the complete installed layout, including executable modes. Reject links
/// rather than following a staged path out of the bundle.
pub fn bundle_digest(root: &std::path::Path) -> std::io::Result<String> {
    use sha2::{Digest, Sha256};
    use std::{fs, io, path::Path};
    fn walk(path: &Path, hash: &mut Sha256) -> io::Result<()> {
        let meta = path.symlink_metadata()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            hash.update(meta.permissions().mode().to_le_bytes());
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if meta.file_attributes() & 0x400 != 0 {
                return Err(io::Error::other("Unexpected reparse point"));
            }
        }
        if meta.is_file() {
            hash.update(b"F");
            hash.update(meta.len().to_le_bytes());
            if io::copy(&mut fs::File::open(path)?, hash)? != meta.len() {
                return Err(io::Error::other("File changed during verification"));
            }
        } else if meta.is_dir() {
            let mut paths = fs::read_dir(path)?.collect::<io::Result<Vec<_>>>()?;
            paths.sort_by_key(|item| item.file_name());
            hash.update(b"D");
            hash.update((paths.len() as u64).to_le_bytes());
            for item in paths {
                let name = item.file_name();
                let bytes = name.as_encoded_bytes();
                hash.update((bytes.len() as u64).to_le_bytes());
                hash.update(bytes);
                walk(&item.path(), hash)?;
            }
        } else {
            return Err(io::Error::other("Unexpected link or special file"));
        }
        Ok(())
    }
    let mut hash = Sha256::new();
    walk(root, &mut hash)?;
    Ok(format!("{:x}", hash.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
        thread,
    };

    #[test]
    fn interrupted_response_never_becomes_a_current_version() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/commits", listener.local_addr().unwrap());
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0; 2048];
            assert!(stream.read(&mut request).unwrap() > 0);
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4096\r\nConnection: close\r\n\r\n[{\"sha\":").unwrap();
        });
        let mut history = History::default();
        assert!(history.fetch(&url, "", "").is_err());
        assert!(history.last.is_none());
        server.join().unwrap();
    }

    #[test]
    fn real_http_check_conditional_history_and_rate_limit() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/commits", listener.local_addr().unwrap());
        let row = |id: &str, tree: &str| json!({"sha":id.repeat(40),"commit":{"tree":{"sha":tree.repeat(40)},"message":"Change\nbody","author":{"name":"Dev","date":"2026-01-01T00:00:00Z"}}});
        let body = json!([row("a", "1"), row("b", "2")]).to_string();
        let server = thread::spawn(move || {
            for (status, b) in [
                ("200 OK", body.as_str()),
                ("304 Not Modified", ""),
                ("200 OK", &body),
                ("200 OK", &body),
                ("429 Too Many Requests", ""),
            ] {
                let (mut stream, _) = listener.accept().unwrap();
                let req = BufReader::new(&stream)
                    .lines()
                    .map(Result::unwrap)
                    .take_while(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join("\n");
                assert!(req.starts_with("GET /commits?sha=main&per_page=100&page=1 "));
                assert!(!req.to_lowercase().contains("authorization"));
                if status.starts_with("304") {
                    assert!(req.contains("if-none-match: \"v1\""));
                }
                write!(stream,"HTTP/1.1 {status}\r\nETag: \"v1\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{b}",b.len()).unwrap();
            }
        });
        let mut history = History::default();
        let old = history.fetch(&url, "private", &"2".repeat(40)).unwrap();
        assert_eq!(old["currentSha"], "b".repeat(40));
        assert_eq!(old["behind"], 1);
        assert_eq!(old["commits"][0]["summary"], "Change");
        assert_eq!(
            history.fetch(&url, "private", &"2".repeat(40)).unwrap(),
            old
        );
        let latest = History::default().fetch(&url, &"a".repeat(40), "").unwrap();
        assert_eq!(latest["updateAvailable"], false);
        let unknown = History::default().fetch(&url, "private", "").unwrap();
        assert!(unknown["behind"].is_null());
        assert_eq!(unknown["updateAvailable"], true);
        assert!(
            unknown["message"]
                .as_str()
                .unwrap()
                .contains("not from the public repository")
        );
        for _ in 0..2 {
            assert_eq!(history.fetch(&url, "private", ""), Err(LIMITED));
        }
        assert!(history.retry_at() >= now());
        server.join().unwrap();
    }

    #[test]
    fn news_fetched_at_exact_target_commit_filtered_and_sanitized() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let commits_url = format!("http://{addr}/commits");
        let news_base = format!("http://{addr}/raw");
        let target = "a".repeat(40);
        let installed = "b".repeat(40);
        let commits = json!([
            {"sha": target, "commit": {"tree": {"sha": "1".repeat(40)}, "message": "tech commit", "author": {"name": "Dev", "date": "2026-12-30T00:00:00Z"}}},
            {"sha": installed, "commit": {"tree": {"sha": "2".repeat(40)}, "message": "old", "author": {"name": "Dev", "date": "2026-12-29T00:00:00Z"}}}
        ])
        .to_string();
        let news_body = concat!(
            "# What's new\n\n",
            "## Update 3 — 2026-12-30\n\n",
            "- Added [split panes](https://example.invalid/x) and `HUD`.\n",
            "- Fixed **bold** and *italic*\x07\u{202e} text.\n",
            "\n## Update 2 — 2026-12-29\n\n",
            "- Already installed.\n",
            "\n## Update 1 — 2026-12-28\n\n",
            "- Older still.\n",
        )
        .to_owned();
        let expected_news_path = format!("GET /raw/{target}/NEWS.md ");
        let server = thread::spawn(move || {
            for idx in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let req = BufReader::new(&stream)
                    .lines()
                    .map(Result::unwrap)
                    .take_while(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join("\n");
                assert!(!req.to_lowercase().contains("authorization"));
                let (status, body) = if idx == 0 {
                    ("200 OK", commits.as_str())
                } else {
                    assert!(
                        req.starts_with(&expected_news_path),
                        "unexpected req: {req}"
                    );
                    ("200 OK", news_body.as_str())
                };
                write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
        });
        let mut history = History::default();
        let out = history
            .fetch_with_news(&commits_url, Some(&news_base), &installed, "", Some(2))
            .unwrap();
        let news = out["news"]
            .as_array()
            .expect("expected newer news sections");
        assert_eq!(news.len(), 1);
        assert_eq!(news[0]["number"], 3);
        assert_eq!(news[0]["date"], "2026-12-30");
        assert_eq!(
            news[0]["items"],
            json!(["Added split panes and HUD.", "Fixed bold and italic text."])
        );
        server.join().unwrap();
    }

    #[test]
    fn news_failure_redirect_or_oversize_falls_back_to_commits_without_failing_check() {
        let target = "c".repeat(40);
        let installed = "d".repeat(40);
        let commits = json!([
            {"sha": target, "commit": {"tree": {"sha": "1".repeat(40)}, "message": "fallback commit", "author": {"name": "Dev", "date": "2026-12-30T00:00:00Z"}}},
            {"sha": installed, "commit": {"tree": {"sha": "2".repeat(40)}, "message": "old", "author": {"name": "Dev", "date": "2026-12-29T00:00:00Z"}}}
        ])
        .to_string();
        let huge = "x".repeat(200 * 1024);
        let bad_utf8: &[u8] = b"\xff\xfe\xfd";
        let same_version = "## Update 2 — 2026-12-30\n\n- Same.\n".as_bytes().to_vec();
        let cases: Vec<(&str, &str, Vec<u8>)> = vec![
            ("404 Not Found", "", b"missing".to_vec()),
            (
                "302 Found",
                "Location: http://127.0.0.1/elsewhere\r\n",
                vec![],
            ),
            ("200 OK", "", huge.into_bytes()),
            ("200 OK", "", bad_utf8.to_vec()),
            ("500 Internal Server Error", "", b"boom".to_vec()),
            ("200 OK", "", same_version),
        ];
        for (status, extra, payload) in cases {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let commits_url = format!("http://{addr}/commits");
            let news_base = format!("http://{addr}/raw");
            let commits_clone = commits.clone();
            let status_s = status.to_owned();
            let extra_s = extra.to_owned();
            let server = thread::spawn(move || {
                let (mut s1, _) = listener.accept().unwrap();
                let mut buf = [0u8; 2048];
                let _ = s1.read(&mut buf);
                write!(
                    s1,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{commits_clone}",
                    commits_clone.len()
                )
                .unwrap();
                let (mut s2, _) = listener.accept().unwrap();
                let _ = s2.read(&mut buf);
                write!(
                    s2,
                    "HTTP/1.1 {status_s}\r\n{extra_s}Content-Length: {}\r\nConnection: close\r\n\r\n",
                    payload.len()
                )
                .unwrap();
                let _ = s2.write_all(&payload);
            });
            let mut history = History::default();
            let out = history
                .fetch_with_news(&commits_url, Some(&news_base), &installed, "", Some(2))
                .unwrap();
            assert_eq!(out["updateAvailable"], true);
            assert_eq!(out["commits"][0]["summary"], "fallback commit");
            assert!(out.get("news").is_none(), "case {status} should omit news");
            assert_eq!(
                history.retry_at(),
                0,
                "news failure must not rate-limit check"
            );
            server.join().unwrap();
        }
    }

    #[test]
    fn news_skipped_when_up_to_date_or_unnumbered_and_retries_after_500_on_304() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let commits_url = format!("http://{addr}/commits");
        let news_base = format!("http://{addr}/raw");
        let target = "e".repeat(40);
        let installed = "f".repeat(40);
        let commits = json!([
            {"sha": target, "commit": {"tree": {"sha": "1".repeat(40)}, "message": "chg", "author": {"name": "Dev", "date": "2026-12-30T00:00:00Z"}}},
            {"sha": installed, "commit": {"tree": {"sha": "2".repeat(40)}, "message": "old", "author": {"name": "Dev", "date": "2026-12-29T00:00:00Z"}}}
        ])
        .to_string();
        let news_ok = "## Update 3 — 2026-12-30\n\n- Recovered note.\n";
        let server = thread::spawn(move || {
            let responses = [
                ("GET /commits?", "200 OK", commits.as_str()),
                ("GET /commits?", "200 OK", commits.as_str()),
                ("GET /commits?", "200 OK", commits.as_str()),
                ("GET /raw/", "500 Internal Server Error", "err"),
                ("GET /commits?", "304 Not Modified", ""),
                ("GET /raw/", "200 OK", news_ok),
            ];
            for (prefix, status, body) in responses {
                let (mut s, _) = listener.accept().unwrap();
                let req = BufReader::new(&s)
                    .lines()
                    .map(Result::unwrap)
                    .take_while(|l| !l.is_empty())
                    .collect::<Vec<_>>()
                    .join("\n");
                assert!(req.starts_with(prefix), "expected {prefix}, got {req}");
                write!(
                    s,
                    "HTTP/1.1 {status}\r\nETag: \"v2\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
        });
        let up_to_date = History::default()
            .fetch_with_news(&commits_url, Some(&news_base), &target, "", Some(2))
            .unwrap();
        assert_eq!(up_to_date["updateAvailable"], false);
        assert!(up_to_date.get("news").is_none());

        let unnumbered = History::default()
            .fetch_with_news(&commits_url, Some(&news_base), &installed, "", None)
            .unwrap();
        assert!(unnumbered.get("news").is_none());

        let mut h = History::default();
        let first = h
            .fetch_with_news(&commits_url, Some(&news_base), &installed, "", Some(2))
            .unwrap();
        assert!(first.get("news").is_none());
        let second = h
            .fetch_with_news(&commits_url, Some(&news_base), &installed, "", Some(2))
            .unwrap();
        assert_eq!(second["news"][0]["items"], json!(["Recovered note."]));
        server.join().unwrap();
    }
}
