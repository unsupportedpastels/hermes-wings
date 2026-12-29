//! Loopback stand-in for the gateway, serving real temporary folders and repositories.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

use gpui::{TestAppContext, VisualTestContext as Vcx, WindowHandle};
use serde_json::{Value, json};
use tokio::sync::mpsc::unbounded_channel;
use wings_protocol::api::Connection;
use wings_protocol::core::{Client, Phase};

use super::test_host::{self, Host};
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::{ProtocolClientGlobal, register_globals};
use crate::live_rest_ext::RestTarget;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{RuntimeOptions, install_test_guards};

static SEQ: AtomicUsize = AtomicUsize::new(0);

/// Temporary folder removed when dropped.
pub(crate) struct Dir(pub(crate) PathBuf);

impl Dir {
    pub(crate) fn new() -> Self {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("wings-panel-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("temp dir");
        // Git and the gateway answer with the real name, while the temporary folder can be a link
        // or a short Windows name (`RUNNER~1`). Neither uses the `\\?\` form Windows gives here.
        let real = path.canonicalize().expect("canonical");
        let real = real.to_str().expect("utf-8");
        Self(real.strip_prefix(r"\\?\").unwrap_or(real).into())
    }
    pub(crate) fn str(&self) -> String {
        self.0.to_str().expect("utf-8").to_owned()
    }
    pub(crate) fn path(&self, rel: &str) -> String {
        let path = self.0.join(rel);
        let path: PathBuf = path.components().collect();
        path.to_str().expect("utf-8").to_owned()
    }
    pub(crate) fn write(&self, rel: &str, body: impl AsRef<[u8]>) {
        let path = self.0.join(rel);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
        std::fs::write(path, body).expect("write");
    }
    pub(crate) fn git(&self, args: &[&str]) -> String {
        git(&self.0, args)
    }
    /// Turns the folder into a repository with everything committed.
    pub(crate) fn commit_all(&self) {
        self.git(&["init", "-q", "-b", "main"]);
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "--allow-empty", "-m", "base"]);
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub(crate) fn git(cwd: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(cwd)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(args)
        .output()
        .expect("git runs");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// One request the gateway received.
#[derive(Clone, Debug)]
pub(crate) struct Seen {
    pub(crate) method: String,
    pub(crate) path: String,
    pub(crate) query: HashMap<String, String>,
    pub(crate) body: Value,
    /// The body as sent.
    pub(crate) raw: Vec<u8>,
    /// The request line and headers as sent.
    pub(crate) head: String,
}

type Answer = (u16, Value);
type Override = Box<dyn Fn(&Seen) -> Option<Answer> + Send + Sync>;

struct Shared {
    seen: Mutex<Vec<Seen>>,
    over: Mutex<Option<Override>>,
    stop: AtomicBool,
    host: Host,
    sent: AtomicUsize,
}

pub(crate) struct Gateway {
    pub(crate) url: String,
    shared: Arc<Shared>,
}

impl Gateway {
    pub(crate) fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        listener.set_nonblocking(true).expect("polling");
        let url = format!("http://{}", listener.local_addr().expect("addr"));
        let shared = Arc::new(Shared {
            seen: Mutex::default(),
            over: Mutex::default(),
            stop: AtomicBool::new(false),
            host: Host::default(),
            sent: AtomicUsize::new(0),
        });
        let state = Arc::clone(&shared);
        std::thread::spawn(move || {
            // Polls, so dropping the gateway ends the thread without another connection.
            while !state.stop.load(Ordering::Relaxed) {
                let Ok((stream, _)) = listener.accept() else {
                    std::thread::sleep(Duration::from_millis(2));
                    continue;
                };
                stream.set_nonblocking(false).expect("blocking");
                let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                let state = Arc::clone(&state);
                std::thread::spawn(move || serve(stream, &state));
            }
        });
        Self { url, shared }
    }
    /// Answers matching requests with `f` instead of the real folder.
    pub(crate) fn answer(&self, f: impl Fn(&Seen) -> Option<Answer> + Send + Sync + 'static) {
        *self.shared.over.lock().expect("lock") = Some(Box::new(f));
    }
    pub(crate) fn seen(&self, path: &str) -> Vec<Seen> {
        let all = self.shared.seen.lock().expect("lock");
        all.iter().filter(|r| r.path == path).cloned().collect()
    }
    /// The shells it runs.
    pub(crate) fn host(&self) -> &Host {
        &self.shared.host
    }
    pub(crate) fn forget(&self) {
        self.shared.seen.lock().expect("lock").clear();
        self.shared.sent.store(0, Ordering::Relaxed);
    }
    /// Bytes of response bodies sent since the last `forget`.
    pub(crate) fn sent(&self) -> usize {
        self.shared.sent.load(Ordering::Relaxed)
    }
    pub(crate) fn all(&self) -> Vec<Seen> {
        self.shared.seen.lock().expect("lock").clone()
    }
    pub(crate) fn connection(&self) -> Connection {
        Connection {
            url: self.url.clone(),
            token: "test-secret-token".into(),
            ..Connection::default()
        }
    }
    pub(crate) fn target(&self) -> RestTarget {
        let client = wings_protocol::http_proxy::HttpProxyClient::new(self.connection());
        RestTarget::new(client.expect("client"), Some("work"), None, 0).expect("target")
    }
}

impl Drop for Gateway {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
    }
}

fn decode(raw: &str) -> String {
    let (bytes, mut out, mut i) = (raw.as_bytes(), Vec::new(), 0);
    while i < bytes.len() {
        let hex = raw.get(i + 1..i + 3);
        match hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
            Some(b) if bytes[i] == b'%' => {
                out.push(b);
                i += 3;
            }
            _ => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn read_request(stream: &mut impl Read) -> Option<Seen> {
    let (mut raw, mut buf) = (Vec::new(), [0u8; 4096]);
    let head = loop {
        let n = stream.read(&mut buf).ok().filter(|n| *n > 0)?;
        raw.extend_from_slice(&buf[..n]);
        if let Some(at) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            break at + 4;
        }
    };
    let text = String::from_utf8_lossy(&raw[..head]).into_owned();
    let length = text
        .to_ascii_lowercase()
        .lines()
        .find_map(|l| l.strip_prefix("content-length:")?.trim().parse().ok())
        .unwrap_or(0);
    while raw.len() < head + length {
        let n = stream.read(&mut buf).ok().filter(|n| *n > 0)?;
        raw.extend_from_slice(&buf[..n]);
    }
    let mut first = text.lines().next()?.split_whitespace();
    let (method, target) = (first.next()?.to_owned(), first.next()?.to_owned());
    let (path, query) = target.split_once('?').unwrap_or((&target, ""));
    let query = query
        .split('&')
        .filter_map(|p| p.split_once('='))
        .map(|(k, v)| (k.to_owned(), decode(v)))
        .collect();
    Some(Seen {
        head: text.clone(),
        method,
        path: path.to_owned(),
        query,
        body: serde_json::from_slice(&raw[head..]).unwrap_or(Value::Null),
        raw: raw[head..].to_vec(),
    })
}

fn serve(mut stream: impl Read + Write, shared: &Shared) {
    let Some(req) = read_request(&mut stream) else {
        return;
    };
    shared.seen.lock().expect("lock").push(req.clone());
    let over = shared
        .over
        .lock()
        .expect("lock")
        .as_ref()
        .and_then(|f| f(&req));
    if over.is_none() && req.path == "/api/host-terminal" {
        return test_host::serve(&mut stream, &req, &shared.host);
    }
    let over = over.or_else(|| {
        let ticket = req.path == "/api/webapp/socket-ticket";
        ticket.then(|| (200, json!({ "ticket": shared.host.ticket() })))
    });
    let (status, value) = over.unwrap_or_else(|| route(&req));
    let body = match &value {
        Value::Object(m) if m.contains_key("__raw") => {
            std::fs::read(m["__raw"].as_str().expect("path")).unwrap_or_default()
        }
        v => v.to_string().into_bytes(),
    };
    shared.sent.fetch_add(body.len(), Ordering::Relaxed);
    let head = format!(
        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(&body);
    let _ = stream.flush();
}

fn repo_root(dir: &str) -> Option<String> {
    let mut at = Path::new(dir);
    loop {
        if at.join(".git").exists() {
            return at.to_str().map(str::to_owned);
        }
        at = at.parent()?;
    }
}

pub(crate) fn route(req: &Seen) -> Answer {
    let arg = |k: &str| req.query.get(k).cloned().unwrap_or_default();
    let path = arg("path");
    match req.path.as_str() {
        "/api/status" => (200, json!({ "fs_rename": true, "version": "1.0.0" })),
        "/api/fs/list" => list(&path),
        "/api/fs/git-root" => (200, json!({ "root": repo_root(&path) })),
        "/api/fs/read-text" => read_text(&path, arg("full") == "true"),
        "/api/fs/write-text" => write_text(&req.body),
        "/api/files/mkdir" => make_dir(&req.body),
        "/api/fs/read-data-url" => (200, json!({ "dataUrl": PIXEL })),
        "/api/fs/download" => (200, json!({ "__raw": path })),
        "/api/fs/stat" => match std::fs::metadata(&path) {
            Ok(m) => {
                let modified = m.modified().expect("mtime").duration_since(UNIX_EPOCH);
                let ms = modified.expect("after epoch").as_secs_f64() * 1_000.0;
                let stamp = format!("{ms}-{}", m.len());
                (
                    200,
                    json!({ "path": path, "size": m.len(), "mtimeMs": ms, "stamp": stamp }),
                )
            }
            Err(_) => (404, json!({ "detail": "File not found" })),
        },
        "/api/fs/rename" => {
            let from = PathBuf::from(req.body["path"].as_str().unwrap_or_default());
            let to = from.with_file_name(req.body["name"].as_str().unwrap_or_default());
            if to.exists() {
                return (409, json!({ "detail": "Already exists" }));
            }
            std::fs::rename(&from, &to).expect("rename");
            (200, json!({ "ok": true, "path": to }))
        }
        "/api/git/status" => status(&path),
        p if p.starts_with("/api/git/review/") => review(p, req),
        _ => (404, json!({ "detail": "Not found" })),
    }
}

const PIXEL: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==";

fn list(path: &str) -> Answer {
    let Ok(read) = std::fs::read_dir(path) else {
        return (200, json!({ "entries": [], "error": "ENOENT" }));
    };
    let mut rows: Vec<(bool, String, String)> = read
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_str()?.to_owned();
            let file = !e.file_type().ok()?.is_dir();
            Some((file, name, e.path().to_str()?.to_owned()))
        })
        .filter(|(_, name, _)| name != ".git" && name != "node_modules")
        .collect();
    rows.sort();
    let rows: Vec<Value> = rows
        .into_iter()
        .map(|(file, name, path)| json!({ "name": name, "path": path, "isDirectory": !file }))
        .collect();
    (200, json!({ "entries": rows }))
}

/// Reads and writes text with the gateway's own limits (`web_routers/files.py`).
fn read_text(path: &str, full: bool) -> Answer {
    const SOURCE: u64 = 64 * 1024 * 1024;
    const PREVIEW: u64 = 8 * 1024 * 1024;
    let Ok(size) = std::fs::metadata(path).map(|m| m.len()) else {
        return (404, json!({ "detail": "File not found" }));
    };
    if size > SOURCE {
        return (413, json!({ "detail": "File too large" }));
    }
    let limit = if full { SOURCE } else { PREVIEW };
    let mut raw = std::fs::read(path).unwrap_or_default();
    raw.truncate(limit as usize);
    let binary = raw.iter().take(4096).any(|b| *b == 0);
    let text = String::from_utf8_lossy(&raw).into_owned();
    (
        200,
        json!({ "binary": binary, "byteSize": size, "text": text, "truncated": size > limit }),
    )
}

fn write_text(body: &Value) -> Answer {
    let path = PathBuf::from(body["path"].as_str().unwrap_or_default());
    let text = body["content"].as_str().unwrap_or_default();
    if path.file_name().is_some_and(|n| n == ".bashrc") {
        let detail = "Access to sensitive files is not allowed";
        return (403, json!({ "detail": detail }));
    }
    let staged = path.with_extension("staged");
    std::fs::write(&staged, text).expect("staged");
    std::fs::rename(&staged, &path).expect("replaced");
    (
        200,
        json!({ "ok": true, "path": path, "byteSize": text.len() }),
    )
}

fn make_dir(body: &Value) -> Answer {
    let path = body["path"].as_str().unwrap_or_default();
    match std::fs::create_dir_all(path) {
        Ok(()) => (200, json!({ "ok": true, "path": path })),
        Err(_) => (403, json!({ "detail": "Directory is not writable" })),
    }
}

/// Answers the review routes with the same git commands the gateway runs.
fn review(route: &str, req: &Seen) -> Answer {
    let arg = |k: &str| {
        let query = req.query.get(k).cloned();
        query.or_else(|| req.body[k].as_str().map(str::to_owned))
    };
    let (repo, file) = (arg("path").unwrap_or_default(), arg("file"));
    let run = |args: &[&str]| git(Path::new(&repo), args);
    let all = file.as_deref().unwrap_or(".");
    match route.trim_start_matches("/api/git/review/") {
        "list" if arg("scope").as_deref() == Some("lastTurn") => {
            let base = arg("base").unwrap_or_default();
            let raw = run(&["diff", "--name-only", "-z", &base]);
            let rows = raw.split('\0').filter(|p| !p.is_empty());
            let rows: Vec<Value> = rows.map(|p| json!({ "path": p, "status": "M" })).collect();
            (200, json!({ "files": rows }))
        }
        "list" => {
            let raw = run(&["status", "--porcelain=v1", "-z", "-uall"]);
            let rows = raw.split('\0').filter(|r| r.len() > 3);
            let rows: Vec<Value> = rows
                .map(|r| {
                    let (staged, kind) = (!r.starts_with([' ', '?']), r.trim_start());
                    json!({
                        "path": &r[3..], "added": 1, "removed": 0,
                        "status": &kind[..1], "staged": staged,
                    })
                })
                .collect();
            (200, json!({ "files": rows }))
        }
        "diff" => {
            let cached = arg("staged").as_deref() == Some("true");
            let mut args = vec!["diff"];
            if cached {
                args.push("--cached");
            }
            args.extend(["--", all]);
            let mut text = run(&args);
            if text.is_empty() {
                text = run(&["diff", "--no-index", "--", "/dev/null", all]);
            }
            (200, json!({ "diff": text }))
        }
        "rev-parse" => (200, json!({ "sha": run(&["rev-parse", "HEAD"]).trim() })),
        "ship-info" => (200, json!({ "ghReady": false, "pr": null })),
        "commit-context" => (
            200,
            json!({ "diff": run(&["diff", "HEAD"]), "recent": "base" }),
        ),
        "stage" => {
            run(&["add", "-A", "--", all]);
            (200, json!({ "ok": true }))
        }
        "unstage" => {
            run(&["reset", "-q", "HEAD", "--", all]);
            (200, json!({ "ok": true }))
        }
        "revert" => {
            run(&["checkout", "HEAD", "--", all]);
            run(&["clean", "-fd", "--", all]);
            (200, json!({ "ok": true }))
        }
        "commit" => {
            run(&["add", "-A"]);
            run(&["commit", "-q", "-m", &arg("message").unwrap_or_default()]);
            (200, json!({ "ok": true }))
        }
        _ => (404, json!({ "detail": "Not found" })),
    }
}

fn status(path: &str) -> Answer {
    if repo_root(path).is_none() {
        return (200, Value::Null);
    }
    let raw = git(
        Path::new(path),
        &["status", "--porcelain=v1", "-z", "-uall"],
    );
    let files: Vec<Value> = raw
        .split('\0')
        .filter(|r| r.len() > 3)
        .map(|r| json!({ "path": &r[3..], "untracked": r.starts_with("??") }))
        .collect();
    (200, json!({ "branch": "main", "files": files }))
}

/// Opens a window connected to `gateway`, showing chat `s1` whose folder is `cwd`.
pub(crate) fn open_window(
    cx: &mut TestAppContext,
    gateway: &Gateway,
    cwd: &str,
) -> (WindowHandle<WingsWorkspace>, Vcx) {
    install_test_guards();
    wings_platform::deny_real_web_view();
    let (tx, rx) = unbounded_channel();
    std::mem::forget(rx);
    let mut client = Client::new(tx);
    client.phase = Phase::Online;
    let opts = RuntimeOptions::default();
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        cx.set_global(ProtocolClientGlobal(client));
    });
    let raw = json!({
        "agents": [{ "name": "default", "is_default": true }],
        "sessions": [
            { "id": "s1", "title": "One", "profile": "default", "source": "desktop" },
            { "id": "s2", "title": "Two", "profile": "default", "source": "desktop" },
        ],
    });
    let window = cx.add_window(|_, cx| {
        let loaded = LoadedWorkspace::from_value(&raw).expect("fixture");
        WingsWorkspace::from_loaded(loaded, ConnectionMode::Connected, opts, cx)
    });
    let mut vcx = Vcx::from_window(window.into(), cx);
    // Requests run on real threads.
    vcx.background_executor.allow_parking();
    let (connection, cwd) = (gateway.connection(), cwd.to_owned());
    window
        .update(&mut vcx, |ws, w, cx| {
            w.activate_window();
            ws.secondary.upstream().set_connection(Some(connection));
            ws.workspace.active_session_id = Some("s1".into());
            ws.shell.status_bar.cwd = Some(cwd);
            ws.shell.overview_open = false;
            cx.notify();
        })
        .expect("window");
    vcx.run_until_parked();
    (window, vcx)
}

/// Waits until every request the panel started has been answered and its result applied, so that
/// requests counted afterwards belong to what the test does next.
pub(crate) fn settle(win: &WindowHandle<WingsWorkspace>, vcx: &mut Vcx) {
    vcx.background_executor.allow_parking();
    for _ in 0..6_000 {
        vcx.run_until_parked();
        let jobs = win.update(vcx, |ws, _, _| {
            std::rc::Rc::strong_count(&super::state(ws).jobs)
        });
        if jobs.expect("window") == 1 {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("requests are still running");
}

/// Runs the app until `done` holds.
pub(crate) fn wait(
    window: &WindowHandle<WingsWorkspace>,
    vcx: &mut Vcx,
    what: &str,
    mut done: impl FnMut(&mut WingsWorkspace) -> bool,
) {
    vcx.background_executor.allow_parking();
    for _ in 0..6_000 {
        vcx.run_until_parked();
        if window.update(vcx, |ws, _, _| done(ws)).expect("window") {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("timed out waiting for {what}");
}
