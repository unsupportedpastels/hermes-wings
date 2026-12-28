use super::*;
use crate::live_rest::{SessionMutationError, set_session_archived};
use crate::{RuntimeOptions, globals::register_globals, install_test_guards};
use crate::{delete_modal::DeleteSessionState, fixture_loader::LoadedWorkspace as Lw};
use crate::{rename_modal::RenameSessionState, workspace::ConnectionMode as CM};
use gpui::{AppContext, KeyDownEvent, Keystroke, VisualTestContext};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};
use std::time::Duration;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_composer::model::ComposerMenu as Menu;
use wings_protocol::api::{Command, Connection};
use wings_protocol::core::{Client, Session};
use wings_protocol::http_proxy::HttpProxyClient;
use wings_shell::model::{NavDestination as ND, ShellAction as ShA};
use wings_sidebar::model::SidebarAction as SA;
use {ClientGlobal as Pcg, Tone as TT, WingsWorkspace as Ws};

type Entry = ArchiveUndoEntry;
type Rx = UnboundedReceiver<Command>;

pub(crate) const SNAP_JSON: &str = r#"{"exists":true,"runtime_revision":2,"runtime_generation":5}"#;
pub(crate) const SNAP_NULL_GEN: &str =
    r#"{"exists":true,"runtime_revision":0,"runtime_generation":null}"#;

pub(crate) struct Req {
    pub(crate) method: String,
    pub(crate) target: String,
    pub(crate) body: Option<Value>,
}

pub(crate) struct Reply {
    status: &'static str,
    body: String,
    gate: Option<Receiver<()>>,
}

impl Reply {
    pub(crate) fn new(status: &'static str, body: impl Into<String>) -> Self {
        Self {
            status,
            body: body.into(),
            gate: None,
        }
    }
    pub(crate) fn gated(status: &'static str, body: impl Into<String>) -> (Self, Sender<()>) {
        let (tx, rx) = mpsc::channel();
        let r = Self {
            status,
            body: body.into(),
            gate: Some(rx),
        };
        (r, tx)
    }
}

pub(crate) struct MockServer {
    pub(crate) url: String,
    seen: Receiver<Req>,
    handle: Option<JoinHandle<()>>,
}

impl MockServer {
    pub(crate) fn start(replies: Vec<Reply>) -> Self {
        let ln = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let url = format!("http://{}", ln.local_addr().expect("addr"));
        let (tx, seen) = mpsc::channel();
        let handle = thread::spawn(move || {
            for rep in replies {
                let (mut s, _) = ln.accept().expect("accept");
                let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
                let req = read_http_request(&mut s);
                let _ = tx.send(req);
                if let Some(gate) = rep.gate {
                    let _ = gate.recv_timeout(Duration::from_secs(5));
                }
                let n = rep.body.len();
                let wire = format!(
                    "HTTP/1.1 {}\r\nContent-Type: application/json\r\nContent-Length: {n}\r\nConnection: close\r\n\r\n{}",
                    rep.status, rep.body
                );
                let _ = s.write_all(wire.as_bytes());
                let _ = s.flush();
            }
        });
        Self {
            url,
            seen,
            handle: Some(handle),
        }
    }
    pub(crate) fn next_req(&self) -> Req {
        self.seen
            .recv_timeout(Duration::from_secs(15))
            .expect("expected HTTP request")
    }
    pub(crate) fn finish(mut self) {
        if let Some(h) = self.handle.take() {
            h.join().expect("mock server thread");
        }
    }
    pub(crate) fn expect_default_patch(&self, sid: &str, archived: bool) {
        let want = format!("/api/sessions/{sid}/mutation-snapshot?profile=default");
        assert_eq!(self.next_req().target, want);
        let flags = (archived, archived.then_some(false));
        assert_patch_body(&self.next_req(), sid, flags, Some("default"), (2, Some(5)));
    }
    pub(crate) fn skip_pair(&self) {
        let (_, _) = (self.next_req(), self.next_req());
    }
    pub(crate) fn start_action_script() -> (Self, Sender<()>) {
        let (ok, s) = (
            || Reply::new("200 OK", r#"{"ok":true}"#),
            || Reply::new("200 OK", SNAP_JSON),
        );
        let (gated, rel) = Reply::gated("200 OK", r#"{"ok":true}"#);
        let replies = vec![
            s(),
            ok(),
            s(),
            ok(),
            s(),
            Reply::new("500 Internal Server Error", ""),
            s(),
            Reply::new("409 Conflict", ""),
            s(),
            gated,
        ];
        (Self::start(replies), rel)
    }
}

fn read_http_request(s: &mut impl Read) -> Req {
    let (mut raw, mut buf, mut need, mut hdr_end) = (Vec::new(), [0u8; 2048], None, None);
    while let Ok(n) = s.read(&mut buf)
        && n > 0
    {
        raw.extend_from_slice(&buf[..n]);
        if hdr_end.is_none()
            && let Some(h) = raw.windows(4).position(|w| w == b"\r\n\r\n")
        {
            let hdr = String::from_utf8_lossy(&raw[..h]).to_ascii_lowercase();
            let cl = hdr
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(0);
            hdr_end = Some(h + 4);
            need = Some(h + 4 + cl);
        }
        if need.is_some_and(|w| raw.len() >= w) {
            break;
        }
    }
    let split = hdr_end.expect("http headers");
    let head = String::from_utf8_lossy(&raw[..split]);
    let mut line = head.lines().next().unwrap_or("").split_whitespace();
    let method = line.next().unwrap_or("").to_owned();
    let target = line.next().unwrap_or("").to_owned();
    let body_bytes = &raw[split..];
    let body = (!body_bytes.is_empty()).then(|| serde_json::from_slice(body_bytes).expect("json"));
    Req {
        method,
        target,
        body,
    }
}

pub(crate) fn wait_until(
    vcx: &mut VisualTestContext,
    mut pred: impl FnMut(&mut VisualTestContext) -> bool,
) {
    vcx.background_executor.allow_parking();
    for _ in 0..6_000 {
        vcx.run_until_parked();
        if pred(vcx) {
            return;
        }
        thread::sleep(Duration::from_millis(5));
    }
    panic!("timed out waiting for async condition");
}

pub(crate) fn settle(vcx: &mut VisualTestContext) {
    for _ in 0..20 {
        vcx.run_until_parked();
        thread::sleep(Duration::from_millis(5));
    }
    vcx.run_until_parked();
}

pub(crate) fn bind_http(ws: &Ws, url: &str, token: &str) {
    let mut c = Connection::default();
    (c.url, c.token) = (url.into(), token.into());
    ws.secondary.upstream().set_connection(Some(c));
}

fn closed_loopback_url() -> String {
    let ln = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral");
    format!("http://{}", ln.local_addr().expect("addr"))
}

struct ClearGuard(EntityId);
impl Drop for ClearGuard {
    fn drop(&mut self) {
        clear_window(self.0);
    }
}

pub(crate) fn drain_no_archive_rpc(rx: &mut Rx, want: &str) -> bool {
    let mut saw = false;
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { method, .. } = cmd {
            assert_ne!(method, "session.archive", "unexpected legacy archive RPC");
            saw |= method == want;
        }
    }
    saw
}

fn kev(ks: &Keystroke, is_held: bool) -> KeyDownEvent {
    KeyDownEvent {
        keystroke: ks.clone(),
        is_held,
        prefer_character_input: false,
    }
}

pub(crate) fn assert_patch_body(
    req: &Req,
    sid: &str,
    (archived, pinned): (bool, Option<bool>),
    profile: Option<&str>,
    (rev, gen_id): (u64, Option<u64>),
) {
    assert_eq!(req.method, "PATCH");
    assert_eq!(req.target, format!("/api/sessions/{sid}"));
    let b = req.body.as_ref().expect("patch json body");
    assert_eq!(b["archived"], json!(archived));
    assert_eq!(b.get("pinned").and_then(Value::as_bool), pinned);
    assert_eq!(b.get("profile").and_then(Value::as_str), profile);
    assert_eq!(b["expected_revision"], json!(rev));
    assert_eq!(b.get("expected_generation").and_then(Value::as_u64), gen_id);
    assert!(b["request_id"].as_str().is_some_and(|s| s.len() == 36));
}

#[test]
fn live_rest_set_session_archived_contract_and_status_mapping() {
    install_test_guards();
    let ok = |b: &str| Reply::new("200 OK", b);
    let srv = MockServer::start(vec![
        ok(SNAP_JSON),
        ok(r#"{"ok":true}"#),
        ok(SNAP_NULL_GEN),
        ok(r#"{"ok":true}"#),
        ok(SNAP_NULL_GEN),
        ok(r#"{"ok":true}"#),
        Reply::new("404 Not Found", ""),
        ok(r#"{"exists":false}"#),
        ok(SNAP_JSON),
        Reply::new("404 Not Found", ""),
        ok(SNAP_JSON),
        Reply::new("409 Conflict", ""),
        ok(SNAP_JSON),
        Reply::new("500 Internal Server Error", ""),
    ]);
    let client = HttpProxyClient::new(Connection {
        url: srv.url.clone(),
        ..Default::default()
    })
    .expect("proxy client");
    set_session_archived(&client, "default", "s1", true).unwrap();
    set_session_archived(&client, "ops team", "s2", false).unwrap();
    set_session_archived(&client, "   ", "s3", false).unwrap();
    for _ in 0..3 {
        let err = set_session_archived(&client, "default", "s-gone", false).unwrap_err();
        assert!(err.is_not_found(), "{err:?}");
    }
    assert_eq!(
        set_session_archived(&client, "default", "s-c", false),
        Err(SessionMutationError::Conflict)
    );
    let e500 = set_session_archived(&client, "default", "s-e", true).unwrap_err();
    assert!(!e500.is_not_found() && matches!(e500, SessionMutationError::Failed(_)));

    let g1 = srv.next_req();
    assert_eq!(
        g1.target,
        "/api/sessions/s1/mutation-snapshot?profile=default"
    );
    assert_patch_body(
        &srv.next_req(),
        "s1",
        (true, Some(false)),
        Some("default"),
        (2, Some(5)),
    );
    let g2 = srv.next_req();
    assert_eq!(
        g2.target,
        "/api/sessions/s2/mutation-snapshot?profile=ops%20team"
    );
    assert_patch_body(
        &srv.next_req(),
        "s2",
        (false, None),
        Some("ops team"),
        (0, None),
    );
    let g3 = srv.next_req();
    assert_eq!(g3.target, "/api/sessions/s3/mutation-snapshot");
    assert_patch_body(&srv.next_req(), "s3", (false, None), None, (0, None));
    srv.finish();
}

#[gpui::test]
fn stack_cap_dedup_mismatch_window_cap_and_toast(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let t = attach_undo_action(ToastItem::new("t1", "Archived", TT::Success));
    let lbl = strings::NOTIFICATIONS_ACTIONS_UNDO_ARCHIVE;
    assert_eq!(t.action_label.as_deref(), Some(lbl));
    assert!(lbl == "Undo" && t.action_command == Some(undo_archive_command("t1")));
    let ids: Vec<EntityId> = (0..=MAX_WINDOWS + 1)
        .map(|_| cx.update(|cx| cx.new(|_| ()).entity_id()))
        .collect();
    let (w0, w1, w2, mut map) = (ids[0], ids[1], ids[2], WindowMap::from(HashMap::new()));
    let mk = |s: &str, g: u64| Entry::live(s.into(), "default".into(), g);
    for i in 0..MAX_UNDO_ENTRIES + 2 {
        push_into(&mut map, w0, mk(&format!("s-{i}"), 1));
    }
    let got = std::iter::from_fn(|| pop_from(&mut map, w0, 1, true)).map(|e| e.session_id);
    let want = (2..MAX_UNDO_ENTRIES + 2).rev().map(|i| format!("s-{i}"));
    assert!(got.eq(want) && !map.contains_key(&w0));
    for sid in ["s-a", "s-b", "s-a"] {
        push_into(&mut map, w0, mk(sid, 2));
    }
    let pop = |m: &mut WindowMap| pop_from(m, w0, 2, true).map(|e| e.session_id);
    let dedup = [pop(&mut map), pop(&mut map), pop(&mut map)];
    assert_eq!(dedup, [Some("s-a".into()), Some("s-b".into()), None]);
    push_into(&mut map, w0, mk("s-g", 5));
    assert!(!has_in(&mut map, w0, 6, true) && !has_in(&mut map, w0, 5, true));
    push_into(&mut map, w0, mk("s-m", 5));
    assert!(pop_from(&mut map, w0, 5, false).is_none() && !map.contains_key(&w0));
    for &w in &ids[..=MAX_WINDOWS] {
        push_into(&mut map, w, mk("s", 1));
    }
    assert!(map.len() == MAX_WINDOWS && !map.contains_key(&w0) && map.contains_key(&w1));
    push_into(&mut map, w1, mk("s2", 1));
    push_into(&mut map, ids[MAX_WINDOWS + 1], mk("s3", 1));
    assert!(map.len() == MAX_WINDOWS && map.contains_key(&w1) && !map.contains_key(&w2));
    [w1, w2].into_iter().for_each(clear_window);
    let (_g1, _g2) = (ClearGuard(w1), ClearGuard(w2));
    let _ = [(w1, "g1"), (w2, "g2")].map(|(w, s)| push_entry(w, mk(s, 1)));
    clear_window(w1);
    assert!(!has_matching(w1, 1, true) && has_matching(w2, 1, true));
}

#[gpui::test]
fn remove_session_matches_profile_and_prunes_empty_window(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let (w0, w1) = cx.update(|cx| (cx.new(|_| ()).entity_id(), cx.new(|_| ()).entity_id()));
    let mk = |s: &str, p: &str| Entry::live(s.into(), p.into(), 1);
    let mut map = WindowMap::new();
    for (s, p) in [("s1", "a"), ("s2", "a"), ("s1", "b")] {
        push_into(&mut map, w0, mk(s, p));
    }
    push_into(&mut map, w1, mk("s1", "a"));
    remove_from(&mut map, w0, "a", "s1");
    let left: Vec<_> = std::iter::from_fn(|| pop_from(&mut map, w0, 1, true))
        .map(|e| (e.profile, e.session_id))
        .collect();
    assert_eq!(left, [("b".into(), "s1".into()), ("a".into(), "s2".into())]);
    remove_from(&mut map, w1, "a", "s1");
    assert!(!map.contains_key(&w1));
    remove_from(&mut map, w1, "a", "missing");
    clear_window(w0);
    let _g = ClearGuard(w0);
    let _ = ["a", "b"].map(|p| push_entry(w0, mk("s1", p)));
    remove_session(w0, "a", "s1");
    let got = pop_matching(w0, 1, true).map(|e| (e.profile, e.session_id));
    assert!(got == Some(("b".into(), "s1".into())) && !has_matching(w0, 1, true));
}

#[gpui::test]
fn live_archive_undo_rest_retry_and_epoch_guard(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let ok = |b: &str| Reply::new("200 OK", b);
    let (gated_patch, release) = Reply::gated("200 OK", r#"{"ok":true}"#);
    let srv = MockServer::start(vec![
        ok(SNAP_JSON),
        ok(r#"{"ok":true}"#),
        ok(SNAP_JSON),
        Reply::new("500 Internal Server Error", ""),
        ok(SNAP_JSON),
        Reply::new("409 Conflict", ""),
        ok(SNAP_JSON),
        ok(r#"{"ok":true}"#),
        ok(SNAP_NULL_GEN),
        ok(r#"{"ok":true}"#),
        Reply::new("404 Not Found", ""),
        ok(r#"{"exists":false}"#),
        ok(SNAP_JSON),
        Reply::new("404 Not Found", ""),
        ok(SNAP_JSON),
        gated_patch,
    ]);
    let ((tx, mut rx), opts) = (unbounded_channel(), RuntimeOptions::default());
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        let mut c = Client::new(tx);
        c.phase = Phase::Online;
        c.sessions.push(Session {
            id: "s-live".into(),
            title: "Live".into(),
            detail: String::new(),
            busy: false,
            active_at: 0.0,
        });
        cx.set_global(Pcg(c));
    });
    let win = cx.add_window(|_, cx| Ws::from_loaded(Lw::empty(None), CM::Connected, opts, cx));
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    let undo = || ShA::RunCommand(CMD_UNDO_ARCHIVE.into());
    let toast_count =
        |vcx: &mut VisualTestContext| win.read_with(vcx, |ws, _| ws.shell.toasts.len()).unwrap();
    let eid = win
        .update(&mut vcx, |ws, w, cx| {
            let eid = cx.entity_id();
            clear_window(eid);
            ws.live.connection_generation = 3;
            ws.token_input
                .update(cx, |i, cx| i.set_text("tok-undo-99", cx));
            // Missing HTTP client preserves pending undo entry.
            push_entry(eid, Entry::live("s-wait".into(), "default".into(), 3));
            ws.handle_shell_action(undo(), w, cx);
            assert!(has_matching(eid, 3, true));
            let t = ws.shell.toasts.last().expect("no-http");
            assert_eq!(
                t.message.as_deref(),
                Some("Gateway HTTP client is not ready.")
            );
            clear_window(eid);
            ws.shell.toasts.clear();
            bind_http(ws, &srv.url, "tok-conn-88");
            ws.handle_sidebar_action(SA::ArchiveSession("s-live".into()), w, cx);
            eid
        })
        .unwrap();
    let _guard = ClearGuard(eid);
    assert_eq!(
        srv.next_req().target,
        "/api/sessions/s-live/mutation-snapshot?profile=default"
    );
    assert_patch_body(
        &srv.next_req(),
        "s-live",
        (true, Some(false)),
        Some("default"),
        (2, Some(5)),
    );
    wait_until(&mut vcx, |c| toast_count(c) == 1);
    let tid = win
        .update(&mut vcx, |ws, w, cx| {
            assert!(cx.global::<Pcg>().0.sessions.is_empty() && has_matching(eid, 3, true));
            let t = ws.shell.toasts.last().expect("toast").clone();
            assert!(t.title == "Archived" && t.action_label.as_deref() == Some("Undo"));
            assert_eq!(t.action_command, Some(undo_archive_command(&t.id)));
            ws.handle_shell_action(undo(), w, cx);
            t.id
        })
        .unwrap();
    // 500 retains entry for retry.
    let _ = srv.next_req();
    assert_patch_body(
        &srv.next_req(),
        "s-live",
        (false, None),
        Some("default"),
        (2, Some(5)),
    );
    wait_until(&mut vcx, |c| toast_count(c) == 2);
    win.update(&mut vcx, |ws, w, cx| {
        let t = ws.shell.toasts.last().expect("500");
        assert!(t.title == "Unarchive failed" && t.tone == TT::Warning);
        assert!(has_matching(eid, 3, true));
        ws.handle_shell_action(undo(), w, cx);
    })
    .unwrap();
    // 409 conflict retains entry for retry with friendly message.
    let (_, _) = (srv.next_req(), srv.next_req());
    wait_until(&mut vcx, |c| toast_count(c) == 3);
    win.update(&mut vcx, |ws, w, cx| {
        let t = ws.shell.toasts.last().expect("409");
        assert_eq!(
            t.message.as_deref(),
            Some("This chat changed on the server. Try again.")
        );
        assert!(has_matching(eid, 3, true));
        ws.handle_shell_action(undo(), w, cx);
    })
    .unwrap();
    // 200 restores, dismisses archive toast, refreshes session list.
    let (_, _) = (srv.next_req(), srv.next_req());
    wait_until(&mut vcx, |c| {
        win.read_with(c, |ws, _| {
            ws.shell
                .toasts
                .last()
                .is_some_and(|t| t.title == "Restored")
        })
        .unwrap()
    });
    assert!(drain_no_archive_rpc(&mut rx, "session.list"));
    let n_before_ops = win
        .update(&mut vcx, |ws, w, cx| {
            assert!(!has_matching(eid, 3, true) && !ws.shell.toasts.iter().any(|x| x.id == tid));
            push_entry(eid, Entry::live("s-ops".into(), "ops".into(), 3));
            ws.handle_shell_action(undo(), w, cx);
            ws.shell.toasts.len()
        })
        .unwrap();
    assert_eq!(
        srv.next_req().target,
        "/api/sessions/s-ops/mutation-snapshot?profile=ops"
    );
    assert_patch_body(
        &srv.next_req(),
        "s-ops",
        (false, None),
        Some("ops"),
        (0, None),
    );
    wait_until(&mut vcx, |c| toast_count(c) == n_before_ops + 1);
    assert!(!drain_no_archive_rpc(&mut rx, "session.list"));
    // 404 snapshot, exists:false snapshot, and 404 PATCH all drop the undo entry.
    for (sid, reqs) in [("s-g1", 1), ("s-g2", 1), ("s-g3", 2)] {
        let n = win
            .update(&mut vcx, |ws, w, cx| {
                push_entry(eid, Entry::live(sid.into(), "default".into(), 3));
                ws.handle_shell_action(undo(), w, cx);
                ws.shell.toasts.len()
            })
            .unwrap();
        for _ in 0..reqs {
            let _ = srv.next_req();
        }
        wait_until(&mut vcx, |c| toast_count(c) == n + 1);
        win.read_with(&vcx, |ws, _| {
            assert!(!has_matching(eid, 3, true), "{sid}");
            assert_eq!(
                ws.shell.toasts.last().unwrap().message.as_deref(),
                Some("Session no longer exists")
            );
        })
        .unwrap();
    }
    // Stale generation drops late completion.
    win.update(&mut vcx, |ws, w, cx| {
        push_entry(eid, Entry::live("s-stale".into(), "default".into(), 3));
        ws.handle_shell_action(undo(), w, cx);
    })
    .unwrap();
    let (_, _) = (srv.next_req(), srv.next_req());
    let n0 = win
        .update(&mut vcx, |ws, _, _| {
            ws.live.connection_generation = 4;
            ws.shell.toasts.len()
        })
        .unwrap();
    release.send(()).unwrap();
    srv.finish();
    settle(&mut vcx);
    // Network error retains entry and redacts both active_card_token and active_secret.
    let dead = closed_loopback_url();
    win.update(&mut vcx, |ws, w, cx| {
        assert!(ws.shell.toasts.len() == n0 && pop_matching(eid, 4, true).is_none());
        let raw = "fail Bearer tok-h1 tok-undo-99 tok-conn-88";
        let red = "fail Bearer [redacted] [redacted] [redacted]";
        assert_eq!(sanitize_live_error(ws, raw, cx).as_deref(), Some(red));
        assert_eq!(
            archive_error_text(ws, &SessionMutationError::Failed(raw.into()), cx).as_deref(),
            Some(red)
        );
        bind_http(ws, &dead, "tok-conn-88");
        push_entry(eid, Entry::live("s-net".into(), "default".into(), 4));
        ws.handle_shell_action(undo(), w, cx);
    })
    .unwrap();
    wait_until(&mut vcx, |c| toast_count(c) == n0 + 1);
    win.update(&mut vcx, |ws, w, cx| {
        assert!(has_matching(eid, 4, true));
        let m = ws
            .shell
            .toasts
            .last()
            .unwrap()
            .message
            .as_deref()
            .unwrap_or("");
        assert!(!m.contains("tok-conn-88") && !m.contains("tok-undo-99"));
        ws.token_input.update(cx, |i, cx| i.set_text("", cx));
        let s = |e| sanitize_live_error(ws, e, cx);
        assert!(s("err tok-conn-88").as_deref() == Some("err [redacted]") && s("  ").is_none());
        for (p, tag) in [(Phase::Lost, "drop"), (Phase::Setup, "bad")] {
            let msg = format!("{tag} tok-conn-88");
            bind_http(ws, "https://gw.test", "tok-conn-88");
            ws.live.connect_error = None;
            cx.update_global::<Pcg, _>(|g, _| {
                (g.0.phase, g.0.recovery.reason, g.0.tabs[0].error) = (p, msg.clone(), msg);
            });
            ws.sync_from_client(w, cx);
            assert_eq!(ws.live.connect_error, Some(format!("{tag} [redacted]")));
        }
    })
    .unwrap();
    assert!(!drain_no_archive_rpc(&mut rx, "session.list"));
}

#[gpui::test]
fn root_secondary_z_guards_inputs_modals_and_restores_fixture(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let os = cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        crate::bootstrap::install_app_menus(cx);
        cx.platform_info().os
    });
    let win = cx.add_window(|_, cx| {
        let mut base = Lw::empty(None);
        let _ = (base.create_new_chat(None), base.create_new_chat(None));
        WingsWorkspace::from_loaded(base, CM::Fixture, RuntimeOptions::default(), cx)
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    let undo_ks = Keystroke::parse_with_os("secondary-z", os).unwrap();
    let redo_ks = Keystroke::parse_with_os("secondary-shift-z", os).unwrap();
    let (eid, sid_a, tid_a) = win
        .update(&mut vcx, |ws, w, cx| {
            clear_window(cx.entity_id());
            w.activate_window();
            let a = ws.workspace.sessions.keys().min().unwrap().clone();
            ws.handle_sidebar_action(SA::OpenSessionInNewTab(a.clone()), w, cx);
            ws.handle_sidebar_action(SA::ArchiveSession(a.clone()), w, cx);
            assert!(!ws.workspace.sessions.contains_key(&a));
            assert!(!ws.shell.tabs.iter().any(|t| t.id == a));
            let t = ws.shell.toasts.last().expect("toast").clone();
            assert_eq!(t.action_command, Some(undo_archive_command(&t.id)));
            (cx.entity_id(), a, t.id)
        })
        .unwrap();
    let _guard = ClearGuard(eid);
    let blocked = |ws: &mut Ws, w: &mut Window, cx: &mut Context<Ws>, ks: &Keystroke| {
        ws.handle_key_down(&kev(ks, false), w, cx);
        assert!(!ws.workspace.sessions.contains_key(&sid_a));
    };
    win.update(&mut vcx, |ws, w, cx| {
        let ins = [
            &ws.composer_input,
            &ws.rename_input,
            &ws.gateway_input,
            &ws.token_input,
        ];
        for i in ins.map(|e| e.focus_handle(cx)) {
            w.focus(&i, cx);
            blocked(ws, w, cx, &undo_ks);
        }
        w.focus(&ws.focus.clone(), cx);
        ws.handle_key_down(&kev(&undo_ks, true), w, cx);
        assert!(!ws.workspace.sessions.contains_key(&sid_a));
        let guards: &[fn(&mut Ws, bool)] = &[
            |ws, on| ws.rename = on.then(|| RenameSessionState::new("x".into(), "X".into())),
            |ws, on| ws.delete = on.then(|| DeleteSessionState::new("x".into(), "X".into())),
            |ws, on| ws.shell.command_palette_open = on,
            |ws, on| ws.shell.notifications_open = on,
            |ws, on| ws.shell.status_bar_menu = on.then_some((1.0, 1.0)),
            |ws, on| ws.shell.tab_menu_open = on,
            |ws, on| ws.workspace.composer.open_menu = if on { Menu::More } else { Menu::None },
            |ws, on| ws.workspace.sidebar.search_focused = on,
            |ws, on| ws.shell.active_nav = if on { ND::Settings } else { ND::Chats },
        ];
        for &g in guards {
            g(ws, true);
            blocked(ws, w, cx, &undo_ks);
            g(ws, false);
        }
        let (session_id, pinned, anchor) = ("o".into(), false, Default::default());
        ws.workspace.sidebar.apply(SA::OpenContextMenu {
            session_id,
            pinned,
            anchor,
        });
        blocked(ws, w, cx, &undo_ks);
        ws.workspace.sidebar.context_menu = None;
        blocked(ws, w, cx, &redo_ks);
        w.focus(&ws.composer_input.focus_handle(cx), cx);
    })
    .unwrap();
    vcx.dispatch_keystroke(win.into(), undo_ks.clone());
    vcx.run_until_parked();
    let has_a = win.read_with(&vcx, |ws, _| ws.workspace.sessions.contains_key(&sid_a));
    assert!(!has_a.unwrap());
    win.update(&mut vcx, |ws, w, cx| w.focus(&ws.focus.clone(), cx))
        .unwrap();
    vcx.run_until_parked();
    vcx.dispatch_keystroke(win.into(), undo_ks.clone());
    vcx.run_until_parked();
    win.update(&mut vcx, |ws, w, cx| {
        assert!(ws.workspace.sessions.contains_key(&sid_a));
        assert!(ws.shell.tabs.iter().any(|t| t.id == sid_a));
        let title = ws.shell.toasts.last().map(|t| t.title.as_str());
        assert!(!ws.shell.toasts.iter().any(|t| t.id == tid_a) && title == Some("Restored"));
        (ws.connection_mode, ws.workspace.transcript.messages) =
            (CM::Disconnected, Default::default());
        push_entry(eid, Entry::live("s-c".into(), "p".into(), 0));
        ws.handle_key_down(&kev(&undo_ks, false), w, cx);
        assert!(has_matching(eid, 0, true));
        let j =
            json!({"agents":[{"name":"default","is_default":true},{"name":"other"}],"sessions":[]});
        let mut m = Lw::from_value(&j).unwrap();
        let (sd, _) = (m.create_new_chat(None), m.create_new_chat(None));
        (ws.connection_mode, ws.workspace, ws.shell.tabs) = (CM::Fixture, m, Vec::new());
        ws.handle_sidebar_action(SA::ArchiveSession(sd.clone()), w, cx);
        assert!(ws.workspace.select_agent("other", Some(&mut ws.shell)));
        undo_latest_archive(ws, cx);
        let has = |l: &[BranchClusterModel]| l.iter().any(|c| c.parent.id == sd);
        let sb = &ws.workspace.sidebar;
        assert!(ws.workspace.active_profile == "other" && !has(&sb.clusters));
        assert!(has(&sb.agent_clusters["default"]));
        assert!(has(&ws.workspace.agent("default").unwrap().clusters));
    })
    .unwrap();
}

#[gpui::test]
fn finish_live_delete_clears_matching_archive_undo_entry(cx: &mut gpui::TestAppContext) {
    use crate::delete_modal::finish_live_delete;
    type E = SessionMutationError;
    install_test_guards();
    let (mut base, opts) = (Lw::empty(None), RuntimeOptions::default());
    cx.update(|cx| register_globals(cx, opts.clone(), None));
    let sid = base.create_new_chat(None);
    let other_win = cx.new(|_| ()).entity_id();
    let v = cx.new(|cx| Ws::from_loaded(base, CM::Connected, opts, cx));
    let eid = v.entity_id();
    [eid, other_win].into_iter().for_each(clear_window);
    let (_g1, _g2) = (ClearGuard(eid), ClearGuard(other_win));
    let mk = |s: &str, p: &str| Entry::live(s.into(), p.into(), 7);
    let count = |id| with_stacks(|m| m.get(&id).map_or(0, VecDeque::len));
    let drain = |id| {
        std::iter::from_fn(|| pop_matching(id, 7, true))
            .map(|e| (e.profile, e.session_id))
            .collect::<Vec<_>>()
    };
    for (s, p) in [
        (sid.as_str(), "default"),
        ("s-keep", "default"),
        (&sid, "other"),
    ] {
        push_entry(eid, mk(s, p));
    }
    push_entry(other_win, mk(&sid, "default"));
    v.update(cx, |ws, cx| {
        ws.live.connection_generation = 7;
        finish_live_delete(ws, 6, "default", &sid, Some(Ok(())), cx);
        ws.connection_mode = CM::Fixture;
        finish_live_delete(ws, 7, "default", &sid, Some(Ok(())), cx);
        ws.connection_mode = CM::Connected;
        for out in [
            Some(Err(E::Conflict)),
            Some(Err(E::Failed("err".into()))),
            None,
        ] {
            finish_live_delete(ws, 7, "default", &sid, out, cx);
        }
        assert!(count(eid) == 3 && ws.workspace.sessions.contains_key(&sid));
        finish_live_delete(ws, 7, "default", &sid, Some(Ok(())), cx);
        assert!(!ws.workspace.sessions.contains_key(&sid));
    });
    assert_eq!(
        drain(eid),
        [
            ("other".into(), sid.clone()),
            ("default".into(), "s-keep".into())
        ]
    );
    assert_eq!(drain(other_win), [("default".into(), sid)]);
    assert!(!has_matching(eid, 7, true) && !has_matching(other_win, 7, true));
    push_entry(eid, mk("s-only", "default"));
    v.update(cx, |ws, cx| {
        finish_live_delete(ws, 7, "default", "s-only", Some(Ok(())), cx)
    });
    assert!(!with_stacks(|m| m.contains_key(&eid)));
}
