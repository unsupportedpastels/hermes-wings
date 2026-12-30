//! Read public Wings history without account credentials, gateway state or a checkout.
use reqwest::{StatusCode, blocking::Client, header};
use serde_json::{Value, json};
use std::{
    io::Read,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

const HISTORY: &str = "https://api.github.com/repos/unsupportedpastels/hermes-wings/commits";
const INVALID: &str = "Cannot read the public Wings history. Try again later.";
const LIMITED: &str = "GitHub is limiting requests. Try again later.";
const OFFLINE: &str = "Could not reach GitHub. Check your connection and try again.";
const MAX_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Default)]
pub struct History {
    etag: Option<header::HeaderValue>,
    last: Option<Value>,
    retry_at: u64,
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
    pub fn check(&mut self, commit: &str, tree: &str) -> Result<Value, &'static str> {
        self.fetch(HISTORY, commit, tree)
    }

    fn fetch(&mut self, url: &str, commit: &str, tree: &str) -> Result<Value, &'static str> {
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
                    return self.last.clone().ok_or(INVALID);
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
        self.etag = etag;
        self.last = Some(value.clone());
        Ok(value)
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
}
