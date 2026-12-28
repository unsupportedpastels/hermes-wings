//! Opt-in, zero-overhead-when-unset JSONL perf telemetry (`WINGS_PERF_LOG`).
//! Unset/empty: one `OnceLock` load (`None`). Enabled: monotonic `t_ms` JSONL
//! (no prompts, tokens, queries, or raw session IDs), bounded off-UI writer.
use crate::fixture_loader::LoadedWorkspace;
use gpui::{Div, InteractiveElement, Window};
use std::collections::hash_map::RandomState;
use std::fmt::{Arguments, Display, Formatter, Result as FmtResult};
use std::fs::{self, File, OpenOptions};
use std::hash::BuildHasher;
use std::io::{self, BufWriter, ErrorKind, Write};
use std::path::{Component, Path};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use wings_protocol::core::{Client, Phase};
/// Environment variable selecting the opt-in JSONL telemetry path.
pub const ENV_VAR: &str = "WINGS_PERF_LOG";
/// Maximum events emitted per log file.
pub const MAX_EVENTS: u64 = 10_000;
static LOGGER: OnceLock<Option<PerfLogger>> = OnceLock::new();
enum Msg {
    Line(String),
    Flush(SyncSender<()>),
}
#[derive(Default)]
struct State {
    emitted: u64,
    started: bool,
    last_frame: Option<u64>,
    input: [Option<u64>; 2],
    seq: u64,
    switch: Option<(u64, u64, u64)>,
    routes: Vec<(u64, &'static str, u64, u64, bool, u64)>,
}
struct PerfLogger {
    start: Instant,
    hasher: RandomState,
    max: u64,
    state: Mutex<State>,
    tx: Option<SyncSender<Msg>>,
    writer: Option<std::thread::JoinHandle<()>>,
}
impl Drop for PerfLogger {
    fn drop(&mut self) {
        self.tx = None;
        let _ = self.writer.take().map(std::thread::JoinHandle::join);
    }
}
impl PerfLogger {
    fn from_env(raw: Option<std::ffi::OsString>, max: u64) -> Option<Self> {
        let p = raw.filter(|v| !v.is_empty())?;
        Self::open(Path::new(&p), max)
            .inspect_err(|e| eprintln!("hermes-wings: disabled {ENV_VAR}: {e}"))
            .ok()
    }
    fn open(path: &Path, max: u64) -> io::Result<Self> {
        let (file, (tx, rx)) = (open_perf_file(path)?, mpsc::sync_channel(512));
        let b = std::thread::Builder::new().name("wings-perf-log".into());
        let h = b.spawn(move || writer_loop(file, rx))?;
        let (start, hasher, state) = (Instant::now(), RandomState::new(), Mutex::default());
        Ok(Self {
            start,
            hasher,
            max,
            state,
            tx: Some(tx),
            writer: Some(h),
        })
    }
    fn h(&self, s: &str) -> u64 {
        self.hasher.hash_one(s)
    }
    fn lock<R>(&self, f: impl FnOnce(&mut State, u64) -> R) -> R {
        let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let now = u64::try_from(self.start.elapsed().as_nanos()).unwrap_or(u64::MAX);
        f(&mut g, now)
    }
    fn emit(&self, st: &mut State, ev: &str, now: u64, tail: Arguments<'_>) {
        if st.emitted < self.max {
            st.emitted += 1;
            let line = format!("{{\"ev\":\"{ev}\",\"t_ms\":{}{tail}}}\n", Ms(now));
            let _ = self.tx.as_ref().map(|tx| tx.try_send(Msg::Line(line)));
        }
    }
    fn startup(&self) {
        self.lock(|st, n| {
            if !std::mem::replace(&mut st.started, true) {
                self.emit(st, "startup", n, format_args!(""));
            }
        });
    }
    fn frame(&self) {
        self.lock(|st, n| {
            if let Some(p) = st.last_frame.replace(n) {
                let dt = Ms(n.saturating_sub(p));
                self.emit(st, "frame", n, format_args!(",\"dt_ms\":{dt}"));
            }
        });
    }
    fn input(&self, k: usize, done: bool) -> bool {
        self.lock(|st, n| {
            if !done {
                return st.input[k].is_none() && st.input[k].replace(n).is_none();
            }
            if let Some(t0) = st.input[k].take() {
                let (kind, d) = (["key", "mouse"][k], Ms(n.saturating_sub(t0)));
                let a = format_args!(",\"kind\":\"{kind}\",\"delay_ms\":{d}");
                self.emit(st, "input_paint", n, a);
            }
            false
        })
    }
    fn begin_switch(&self, id: &str) {
        if !id.is_empty() {
            let h = self.h(id);
            self.lock(|st, n| {
                st.seq = st.seq.wrapping_add(1);
                let seq = st.seq;
                st.switch = Some((seq, h, n));
                let a = format_args!(",\"seq\":{seq}");
                self.emit(st, "session_switch_start", n, a);
            });
        }
    }
    fn finish_switch(&self, id: &str, rows: usize) {
        if !id.is_empty() {
            let h = self.h(id);
            self.lock(|st, n| {
                if let Some((seq, _, t0)) = st.switch.take_if(|p| p.1 == h) {
                    let dt = Ms(n.saturating_sub(t0));
                    let a = format_args!(",\"seq\":{seq},\"load_ms\":{dt},\"rows\":{rows}");
                    self.emit(st, "session_switch_ready", n, a);
                }
            });
        }
    }
    fn check_live_switch(&self, c: &Client, ws: &LoadedWorkspace) {
        let t = self.lock(|st, _| {
            st.switch = st.switch.filter(|_| c.phase == Phase::Online);
            st.switch.map(|p| p.1)
        });
        let Some((t, tab)) = t.zip(c.tabs.get(c.selected)) else {
            return;
        };
        let a = ws.active_session_id.as_deref().unwrap_or("");
        let ids: [&str; 3] = [a, &tab.chat.stored, &tab.chat.id];
        let id = ids.into_iter().find(|s| !s.is_empty() && self.h(s) == t);
        if let Some(id) = id.filter(|_| !c.opening_tab(tab.view_id) && !tab.history.is_loading()) {
            if tab.history.error.is_some() || !tab.error.trim().is_empty() {
                self.lock(|st, _| _ = st.switch.take_if(|p| p.1 == t));
            } else {
                self.finish_switch(id, ws.transcript.messages.len());
            }
        }
    }
    fn begin_route_for(&self, host_id: u64, id: &'static str, raw: &str) {
        let (path, q) = split_route(raw);
        let (fh, ph) = (self.h(raw), self.h(path));
        self.lock(|st, n| {
            st.routes.retain(|r| r.0 != host_id);
            if st.routes.len() >= 64 {
                st.routes.remove(0);
            }
            st.routes.push((host_id, id, fh, ph, q, n));
        });
    }
    fn finish_route_for(&self, host_id: u64, guest: &str) {
        let (path, q) = split_route(guest);
        let (fh, ph) = (self.h(guest), self.h(path));
        self.lock(|st, n| {
            let pos = st
                .routes
                .iter()
                .position(|r| r.0 == host_id && (r.2 == fh || (!(r.4 && q) && r.3 == ph)));
            if let Some(i) = pos {
                let (_, id, _, _, _, t0) = st.routes.remove(i);
                let dt = Ms(n.saturating_sub(t0));
                let a = format_args!(",\"route\":\"{id}\",\"load_ms\":{dt}");
                self.emit(st, "route_ready", n, a);
            }
        });
    }
    fn cancel_route_for(&self, host_id: u64) {
        self.lock(|st, _| st.routes.retain(|r| r.0 != host_id));
    }
    fn flush(&self) {
        let (atx, arx) = mpsc::sync_channel(0);
        let ok = |t: &SyncSender<Msg>| t.try_send(Msg::Flush(atx)).is_ok();
        if self.tx.as_ref().is_some_and(ok) {
            let _ = arx.recv_timeout(Duration::from_millis(500));
        }
    }
}
struct Ms(u64);
impl Display for Ms {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        write!(f, "{}.{:02}", self.0 / 1_000_000, (self.0 / 10_000) % 100)
    }
}
fn split_route(raw: &str) -> (&str, bool) {
    let q = |i: usize| raw.as_bytes()[i] == b'?' && i + 1 < raw.len();
    raw.find(['?', '#'])
        .map_or((raw, false), |i| (&raw[..i], q(i)))
}
fn writer_loop(file: File, rx: Receiver<Msg>) {
    let mut w = BufWriter::with_capacity(16_384, file);
    while let Ok(first) = rx.recv() {
        let mut cur = Some(first);
        while let Some(msg) = cur {
            match msg {
                Msg::Line(s) => _ = w.write_all(s.as_bytes()),
                Msg::Flush(a) => _ = (w.flush(), a.send(())),
            }
            cur = rx.try_recv().ok();
        }
        let _ = w.flush();
    }
}
fn open_perf_file(path: &Path) -> io::Result<File> {
    let inv = |m| io::Error::new(ErrorKind::InvalidInput, m);
    let raw = path.as_os_str().as_encoded_bytes();
    let sep = raw.is_empty() || raw.ends_with(b"/") || (cfg!(windows) && raw.ends_with(b"\\"));
    if sep || !matches!(path.components().next_back(), Some(Component::Normal(_))) {
        return Err(inv("perf log path must name a file"));
    }
    let before = match fs::symlink_metadata(path) {
        Ok(m) if !m.file_type().is_file() => return Err(inv("perf log path must be regular")),
        Ok(m) => Some(m),
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(before.is_none());
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(
        std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600),
        wings_webview::policy::OPEN_NOFOLLOW_NONBLOCK,
    );
    let file = opts.open(path)?;
    let opened = file.metadata()?;
    if !opened.file_type().is_file() {
        return Err(inv("perf log target is not a regular file"));
    }
    #[cfg(unix)]
    if let Some(ref p) = before {
        use std::os::unix::fs::MetadataExt;
        if (p.dev(), p.ino()) != (opened.dev(), opened.ino()) {
            return Err(inv("perf log path changed during open"));
        }
    }
    let _ = before;
    file.set_len(0)?;
    Ok(file)
}
fn sink() -> Option<&'static PerfLogger> {
    let init = || PerfLogger::from_env(std::env::var_os(ENV_VAR), MAX_EVENTS);
    LOGGER.get_or_init(init).as_ref()
}
fn mark_input(k: usize, win: &Window) {
    if sink().is_some_and(|s| s.input(k, false)) {
        win.on_next_frame(move |_, _| _ = sink().map(|s| s.input(k, true)));
    }
}
macro_rules! hook {
    ($($f:ident($($a:ident: $t:ty),*) => $m:ident;)*) => {
        $(pub(crate) fn $f($($a: $t),*) { if let Some(s) = sink() { s.$m($($a),*); } })*
    };
}
/// Initializes the global logger from `WINGS_PERF_LOG` (no-op when unset/empty).
pub fn init() {
    if sink().is_some() {
        for (step, wall_ms) in super::start_marks::so_far() {
            start_step(step, wall_ms);
        }
    }
}
/// Writes a step of the start with its wall-clock time, so a script can add its own.
pub(super) fn start_step(step: &str, wall_ms: u128) {
    if let Some(sink) = LOGGER.get().and_then(Option::as_ref) {
        let tail = format_args!(",\"step\":\"{step}\",\"wall_ms\":{wall_ms}");
        sink.lock(|st, now| sink.emit(st, "start_step", now, tail));
    }
}
/// Flushes buffered telemetry lines when active (bounded wait).
pub fn flush() {
    let _ = LOGGER.get().and_then(Option::as_ref).map(PerfLogger::flush);
}
pub(crate) fn on_render(root: Div) -> Div {
    let Some(s) = sink() else { return root };
    s.frame();
    root.capture_key_down(|_, w, _| mark_input(0, w))
        .capture_any_mouse_down(|_, w, _| mark_input(1, w))
}
hook! {
    record_startup() => startup;
    begin_session_switch(id: &str) => begin_switch;
    finish_session_switch(id: &str, rows: usize) => finish_switch;
    check_live_session_ready(c: &Client, ws: &LoadedWorkspace) => check_live_switch;
    begin_route_for(host_id: u64, id: &'static str, raw: &str) => begin_route_for;
    finish_route_for(host_id: u64, guest: &str) => finish_route_for;
    cancel_route_for(host_id: u64) => cancel_route_for;
}
#[cfg(test)]
mod tests {
    use super::*;
    macro_rules! run { ($($t:tt)*) => { $($t)* }; }
    run! {
        fn tmp(tag: &str) -> std::path::PathBuf { let d = std::env::temp_dir().join(format!("wings-perf-{tag}-{}", std::process::id())); _ = fs::remove_dir_all(&d); fs::create_dir_all(&d).unwrap(); d }
        fn parse(p: &Path) -> Vec<serde_json::Value> { fs::read_to_string(p).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect() }
    }
    #[test]
    fn disabled_when_unset_or_empty() {
        run! {
            assert!(PerfLogger::from_env(None, 8).is_none() && PerfLogger::from_env(Some(Default::default()), 8).is_none());
            if std::env::var_os(ENV_VAR).is_none_or(|v| v.is_empty()) {
                init(); record_startup(); begin_session_switch("s"); finish_session_switch("s", 1);
                begin_route_for(0, "agents", "/profiles"); finish_route_for(0, "/profiles"); cancel_route_for(0); flush();
                assert!(LOGGER.get().is_some_and(Option::is_none));
            }
        }
    }
    #[test]
    fn formats_jsonl_and_omits_ids_and_queries() {
        run! {
            let d = tmp("fmt"); let p = d.join("a.jsonl"); let log = PerfLogger::open(&p, 64).unwrap();
            log.startup(); log.startup(); log.frame(); log.frame();
            assert!(log.input(0, false) && !log.input(0, false) && log.input(1, false));
            log.input(0, true); log.input(1, true);
            log.begin_switch("opaque-sess-99"); log.finish_switch("other", 9); log.finish_switch("opaque-sess-99", 42);
            log.begin_route_for(0, "agents", "/profiles?k=redacted-q"); log.finish_route_for(0, "/profiles");
            log.begin_route_for(0, "settings", "/settings"); log.cancel_route_for(0); log.finish_route_for(0, "/settings");
            log.begin_route_for(1, "settings", "/settings"); log.begin_route_for(2, "library", "/library");
            log.finish_route_for(1, "/settings"); log.finish_route_for(2, "/library");
            log.flush(); drop(log);
            let raw = fs::read_to_string(&p).unwrap();
            assert!(!raw.contains("opaque-sess-99") && !raw.contains("redacted-q"));
            let e = parse(&p); let evs: Vec<_> = e.iter().map(|v| v["ev"].as_str().unwrap()).collect();
            assert_eq!(evs, ["startup", "frame", "input_paint", "input_paint", "session_switch_start", "session_switch_ready", "route_ready", "route_ready", "route_ready"]);
            assert!(e[0]["t_ms"].is_f64() && e[1]["dt_ms"].is_f64() && e[2]["kind"] == "key" && e[3]["kind"] == "mouse" && e[2]["delay_ms"].is_f64());
            assert!(e[4]["seq"] == 1 && e[5]["seq"] == 1 && e[5]["rows"] == 42 && e[5]["load_ms"].is_f64() && e[6]["route"] == "agents" && e[7]["route"] == "settings" && e[8]["route"] == "library");
            _ = fs::remove_dir_all(&d);
        }
    }
    #[test]
    fn enforces_cap_and_truncates_on_reopen() {
        run! {
            let d = tmp("cap"); let p = d.join("c.jsonl"); let log = PerfLogger::open(&p, 5).unwrap();
            (0..20).for_each(|_| log.frame()); drop(log); assert_eq!(parse(&p).len(), 5);
            let log = PerfLogger::open(&p, 3).unwrap(); (0..10).for_each(|_| log.frame());
            drop(log); assert_eq!(parse(&p).len(), 3); _ = fs::remove_dir_all(&d);
        }
    }
    #[test]
    fn rejects_symlink_dir_and_trailing_slash() {
        run! {
            let d = tmp("sym"); let real = d.join("real.jsonl"); fs::write(&real, "keep").unwrap();
            assert!(PerfLogger::open(&d, 8).is_err() && PerfLogger::open(Path::new(&format!("{}/", real.display())), 8).is_err());
            #[cfg(unix)] {
                let (link, miss, dang) = (d.join("l"), d.join("m"), d.join("d"));
                std::os::unix::fs::symlink(&real, &link).unwrap(); std::os::unix::fs::symlink(&miss, &dang).unwrap();
                assert!(PerfLogger::open(&link, 8).is_err() && PerfLogger::open(&dang, 8).is_err());
                assert!(fs::read_to_string(&real).unwrap() == "keep" && !miss.exists());
            }
            _ = fs::remove_dir_all(&d);
        }
    }
}
