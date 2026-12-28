use super::*;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::{ProtocolClientGlobal, register_globals};
use crate::live_project::cache::{SidebarKeyInput, sidebar_key};
use crate::{RuntimeOptions, install_test_guards};
use gpui::{TestAppContext, VisualTestContext, WindowHandle};
use serde_json::json;
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::thread;
use tokio::sync::mpsc::unbounded_channel;
use wings_protocol::api::Connection;
use wings_protocol::core::{Client, Phase, Tab};
use wings_protocol::sidebar_model::SidebarSession;
use wings_sidebar::model::SidebarAction;

static SEQ: AtomicUsize = AtomicUsize::new(0);
const OFFLINE: &str = "proxy request failed";

struct TempDir(PathBuf);
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn temp_dir() -> TempDir {
    let id = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("wings-pins-{}-{id}", std::process::id()));
    TempDir(dir)
}

fn primary() -> PinOwner {
    PinOwner::new(None, "default")
}

/// Journals a locked edit of `id` and returns the write that would carry it.
fn journal(sync: &mut PinSync, id: &str, pinned: bool) -> Write {
    let owner = primary();
    let intent = sync
        .record_locked(&[id.to_owned()], pinned, &owner, now_ms())
        .unwrap();
    Write {
        key: route_key(&owner, id),
        id: id.to_owned(),
        rev: intent.rev,
        owner,
    }
}

fn read_request(stream: &mut impl Read) -> String {
    let (mut buf, mut tmp) = (Vec::new(), [0u8; 2048]);
    loop {
        let text = String::from_utf8_lossy(&buf).into_owned();
        if let Some((head, body)) = text.split_once("\r\n\r\n") {
            let want = head.lines().find_map(|l| {
                let (k, v) = l.split_once(':')?;
                let hit = k.eq_ignore_ascii_case("content-length");
                hit.then(|| v.trim().parse::<usize>().ok())?
            });
            if body.len() >= want.unwrap_or(0) {
                return text;
            }
        }
        match stream.read(&mut tmp) {
            Ok(n) if n > 0 => buf.extend_from_slice(&tmp[..n]),
            _ => return text,
        }
    }
}

fn reply_status(stream: &mut impl io::Write, status: &str, body: &str) {
    let len = body.len();
    let head = format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nConnection: close");
    let _ = stream.write_all(format!("{head}\r\nContent-Length: {len}\r\n\r\n{body}").as_bytes());
}

fn reply(stream: &mut impl io::Write, body: &str) {
    reply_status(stream, "200 OK", body);
}

fn connection(url: &str) -> Connection {
    Connection {
        url: url.to_owned(),
        token: "tok".into(),
        ..Connection::default()
    }
}

fn add_ws(
    cx: &mut TestAppContext,
    url: &str,
    conn_id: &str,
    profile: &str,
) -> WindowHandle<WingsWorkspace> {
    let opts = RuntimeOptions::default();
    let base = LoadedWorkspace::empty(None);
    let win = cx
        .add_window(|_, cx| WingsWorkspace::from_loaded(base, ConnectionMode::Connected, opts, cx));
    win.update(cx, |ws, _, _| {
        ws.workspace.active_profile = profile.into();
        ws.workspace.connection_id = conn_id.into();
        ws.secondary
            .upstream()
            .set_connection(Some(connection(url)));
        let pins = &mut ws.live.cached_pinned;
        pins.insert(profile.into(), HashSet::from(["keep".into()]));
    })
    .unwrap();
    win
}

fn open_ws(cx: &mut TestAppContext, url: &str) -> WindowHandle<WingsWorkspace> {
    install_test_guards();
    let opts = RuntimeOptions::default();
    let mut client = Client::new(unbounded_channel().0);
    client.phase = Phase::Online;
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        cx.set_global(ProtocolClientGlobal(client));
    });
    add_ws(cx, url, "local", "default")
}

fn wait_for(cx: &mut VisualTestContext, mut done: impl FnMut(&mut VisualTestContext) -> bool) {
    for _ in 0..3_000 {
        cx.run_until_parked();
        if done(cx) {
            return;
        }
        thread::sleep(Duration::from_millis(10));
    }
    panic!("condition was not reached");
}

#[test]
fn replies_settle_only_their_own_revision() {
    let mut sync = PinSync::load(None);
    let first = journal(&mut sync, "a", true);
    assert!(sync.begin(&first.key) && !sync.begin(&first.key));
    let second = journal(&mut sync, "a", false);
    // Neither a late success nor a late refusal of the first edit touches the second.
    assert_eq!(sync.finish(&first, &Ok(true)), Next::Settled);
    let refused = Err("Session no longer exists".to_owned());
    assert_eq!(sync.finish(&first, &refused), Next::Settled);
    let left = sync.journal.find("a", &primary()).map(|e| e.rev);
    assert_eq!(left, Some(second.rev));

    let offline = Err(OFFLINE.to_owned());
    for secs in [5, 10, 20, 40, 80, 160, 300, 300] {
        let got = sync.finish(&second, &offline);
        assert!(
            matches!(got, Next::RetryAfter { delay, .. } if delay == Duration::from_secs(secs)),
            "{got:?}"
        );
    }
    assert!(!sync.is_due(&second.key, Instant::now()));
    let left = sync.journal.find("a", &primary()).map(|e| e.rev);
    assert_eq!(left, Some(second.rev));
    assert!(matches!(sync.finish(&second, &refused), Next::Rejected(_)));
    assert!(sync.journal.is_empty() && sync.is_due(&second.key, Instant::now()));
}

#[test]
fn only_unanswered_or_busy_gateways_are_retried() {
    for err in [OFFLINE, "pin update returned HTTP 503"] {
        assert!(is_retryable(err), "{err}");
    }
    for err in [
        "pin update returned HTTP 500",
        "pin update returned HTTP 403",
        "mutation conflict (HTTP 409)",
        "Session no longer exists",
    ] {
        assert!(!is_retryable(err), "{err}");
    }
}

#[test]
fn journal_survives_restart_and_adopts_other_processes() {
    install_test_guards();
    let dir = temp_dir();
    let path = dir.0.join(JOURNAL_FILE_NAME);
    let mut one = PinSync::load(Some(path.clone()));
    let write = journal(&mut one, "a", true);
    let mut two = PinSync::load(Some(path.clone()));
    assert_eq!(two.journal.intents(), one.journal.intents());
    journal(&mut two, "b", true);
    assert_eq!(one.finish(&write, &Ok(true)), Next::Settled);
    let ids: Vec<_> = one.journal.intents().iter().map(|e| e.id.clone()).collect();
    assert_eq!(ids, ["b"]);
    assert_eq!(read_journal(&path), Some(one.journal.clone()));

    std::fs::write(&path, b"{broken").unwrap();
    assert!(PinSync::load(Some(path)).journal.is_empty());
}

#[gpui::test]
fn offline_pin_is_kept_and_retried_only_on_its_primary(cx: &mut TestAppContext) {
    let gone = TcpListener::bind("127.0.0.1:0").unwrap();
    let dead = format!("http://{}", gone.local_addr().unwrap());
    drop(gone);
    let win = open_ws(cx, &dead);
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    vcx.background_executor.allow_parking();
    let key = route_key(&primary(), "s-1");
    win.update(&mut vcx, |ws, w, cx| {
        ws.set_pin("default", "s-1", true, w, cx)
    })
    .unwrap();
    wait_for(&mut vcx, |cx| {
        cx.update(|_, cx| cx.default_global::<PinSync>().backoff.contains_key(&key))
    });

    let live = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", live.local_addr().unwrap());
    win.update(&mut vcx, |ws, _, cx| {
        assert!(ws.shell.toasts.is_empty());
        // A refreshed list that predates the write does not hide the pending pin.
        let pins = HashSet::from(["keep".to_owned()]);
        ws.live.cached_pinned.insert("default".into(), pins);
        ws.secondary
            .upstream()
            .set_connection(Some(connection(&url)));
        cx.update_default_global::<PinSync, _>(|sync, _| sync.backoff.clear());
        ws.workspace.connection_id = "box".into();
        on_sync(ws, cx);
        assert!(cx.default_global::<PinSync>().in_flight.is_empty());
        assert!(!ws.live.cached_pinned["default"].contains("s-1"));
        ws.workspace.connection_id = "local".into();
        on_sync(ws, cx);
        assert!(cx.default_global::<PinSync>().in_flight.contains(&key));
        assert!(ws.live.cached_pinned["default"].contains("s-1"));
        assert!(ws.live.cached_pinned["default"].contains("keep"));
    })
    .unwrap();
    let srv = thread::spawn(move || {
        [r#"{"revision":2}"#, "{}"].map(|body| {
            let (mut stream, _) = live.accept().unwrap();
            let req = read_request(&mut stream);
            reply(&mut stream, body);
            req
        })
    });
    wait_for(&mut vcx, |cx| {
        cx.update(|_, cx| cx.default_global::<PinSync>().journal.is_empty())
    });
    let [_, patch] = srv.join().unwrap();
    assert!(patch.starts_with("PATCH /api/sessions/s-1 ") && patch.contains(r#""pinned":true"#));
}

/// Archives a chat with a journaled pin, optionally re-pinning before the reply.
fn archive_race(cx: &mut TestAppContext, repin: bool) {
    let (url, sent_rx, ack_tx, srv) = spawn_gated_reply("200 OK", "{}");
    let win = open_ws(cx, &url);
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    vcx.background_executor.allow_parking();
    let old = win
        .update(&mut vcx, |ws, w, cx| {
            let old = cx.update_default_global::<PinSync, _>(|sync, _| {
                let old = journal(sync, "s-1", true);
                // Holds the pin's own write back so only the archive reaches the server.
                sync.in_flight.insert(old.key.clone());
                old
            });
            ws.handle_sidebar_action(SidebarAction::ArchiveSession("s-1".into()), w, cx);
            old
        })
        .unwrap();
    let req = sent_rx.recv_timeout(Duration::from_secs(15)).unwrap();
    assert!(req.contains(r#""archived":true"#), "{req}");
    let newer = vcx.update(|_, cx| {
        cx.update_default_global::<PinSync, _>(|sync, _| {
            repin.then(|| journal(sync, "s-1", true).rev)
        })
    });
    ack_tx.send(()).unwrap();
    srv.join().unwrap();
    wait_for(&mut vcx, |cx| {
        win.read_with(cx, |ws, _| !ws.shell.toasts.is_empty())
            .unwrap()
    });
    win.update(&mut vcx, |ws, _, cx| {
        let sync = cx.default_global::<PinSync>();
        let left = sync.journal.find("s-1", &primary()).map(|e| e.rev);
        assert_eq!(left, newer);
        assert!(newer.is_none_or(|rev| rev > old.rev));
        assert_eq!(ws.live.cached_pinned["default"].contains("s-1"), repin);
    })
    .unwrap();
}

#[gpui::test]
fn late_archive_ack_keeps_a_newer_pin(cx: &mut TestAppContext) {
    archive_race(cx, true);
}

#[gpui::test]
fn archive_ack_settles_the_pin_it_captured(cx: &mut TestAppContext) {
    archive_race(cx, false);
}

#[test]
fn snapshot_rows_rebuild_the_sidebar_and_never_replace_live_pins() {
    install_test_guards();
    let row = |from_snapshot| SidebarSession {
        id: "s-1".into(),
        pinned: true,
        profile: Some("ops".into()),
        from_snapshot,
        ..SidebarSession::default()
    };
    let mut client = Client::new(unbounded_channel().0);
    client.phase = Phase::Online;
    let (mut live, ws) = (LiveState::default(), LoadedWorkspace::empty(None));
    let mut key_for = |from_snapshot| {
        let rows = vec![row(from_snapshot)];
        live.dirty_refresh.session_meta.replace("default", rows);
        sidebar_key(&SidebarKeyInput {
            client: &client,
            live: &live,
            ws: &ws,
            roster: &[],
            active_profile: "default",
            active_sid: None,
            dots: &HashMap::new(),
            now_epoch_s: 0,
        })
    };
    assert_eq!(key_for(true), key_for(true));
    assert_ne!(key_for(true), key_for(false));

    let mut live = LiveState::default();
    let batch = |from_snapshot| vec![("ops".to_owned(), vec![row(from_snapshot)])];
    lp::apply_cross_profile_pinned(&mut live, "default", batch(true), None);
    assert!(live.cached_pinned["ops"].contains("s-1"));
    live.cached_pinned.insert("ops".into(), HashSet::new());
    lp::apply_cross_profile_pinned(&mut live, "default", batch(true), None);
    assert!(live.cached_pinned["ops"].is_empty());
    lp::apply_cross_profile_pinned(&mut live, "default", batch(false), None);
    assert!(live.cached_pinned["ops"].contains("s-1"));
    assert!(json!(row(true)).get("from_snapshot").is_none());
}

fn spawn_gated_reply(
    status: &'static str,
    body: &'static str,
) -> (
    String,
    mpsc::Receiver<String>,
    mpsc::Sender<()>,
    thread::JoinHandle<()>,
) {
    let ln = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", ln.local_addr().unwrap());
    let (sent_tx, sent_rx) = mpsc::channel();
    let (ack_tx, ack_rx) = mpsc::channel::<()>();
    let srv = thread::spawn(move || {
        let (mut stream, _) = ln.accept().unwrap();
        read_request(&mut stream);
        reply(&mut stream, r#"{"revision":2}"#);
        let (mut stream, _) = ln.accept().unwrap();
        let req = read_request(&mut stream);
        sent_tx.send(req).unwrap();
        let _ = ack_rx.recv_timeout(Duration::from_secs(5));
        reply_status(&mut stream, status, body);
    });
    (url, sent_rx, ack_tx, srv)
}

#[gpui::test]
fn stale_process_skips_overlay_dispatch_capture_and_retry(cx: &mut TestAppContext) {
    let dir = temp_dir();
    let path = dir.0.join(JOURNAL_FILE_NAME);
    let ln = TcpListener::bind("127.0.0.1:0").unwrap();
    ln.set_nonblocking(true).unwrap();
    let url = format!("http://{}", ln.local_addr().unwrap());
    let win = open_ws(cx, &url);
    let (unpin, stale_intent) = win
        .update(cx, |ws, _, cx| {
            cx.set_global(PinSync::load(Some(path.clone())));
            let unpin = cx.update_default_global::<PinSync, _>(|s, _| {
                let w = journal(s, "s-1", false);
                assert!(matches!(
                    s.finish(&w, &Err(OFFLINE.to_owned())),
                    Next::RetryAfter { .. }
                ));
                w
            });
            let stale_intent = cx
                .default_global::<PinSync>()
                .journal
                .find("s-1", &primary())
                .cloned()
                .unwrap();
            ws.live.cached_pinned.insert(
                "default".into(),
                HashSet::from(["s-1".into(), "keep".into()]),
            );
            (unpin, stale_intent)
        })
        .unwrap();

    // Snapshot a second stale instance before process B settles and re-pins s-1.
    let mut stale_finish = PinSync::load(Some(path.clone()));
    let mut other = PinSync::load(Some(path.clone()));
    assert_eq!(other.finish(&unpin, &Ok(false)), Next::Settled);
    let repin = journal(&mut other, "s-1", true);
    assert_eq!(other.finish(&repin, &Ok(true)), Next::Settled);
    assert!(read_journal(&path).unwrap().is_empty());

    // Stale `finish` must neither retry nor reject an edit another process settled.
    assert_eq!(
        stale_finish.finish(&unpin, &Err(OFFLINE.to_owned())),
        Next::Settled
    );
    assert_eq!(
        stale_finish.finish(&unpin, &Err("pin update returned HTTP 403".to_owned())),
        Next::Settled
    );

    win.update(cx, |ws, _, cx| {
        cx.update_default_global::<PinSync, _>(|s, _| s.backoff.clear());
        on_sync(ws, cx);
        assert!(ws.live.cached_pinned["default"].contains("s-1"));
        assert!(cx.default_global::<PinSync>().journal.is_empty());
        assert!(cx.default_global::<PinSync>().in_flight.is_empty());
        dispatch(ws, &stale_intent, cx);
        assert!(cx.default_global::<PinSync>().in_flight.is_empty());
    })
    .unwrap();
    assert_eq!(ln.accept().unwrap_err().kind(), ErrorKind::WouldBlock);

    // Archive capture also refreshes from disk before snapshot.
    journal(&mut other, "s-2", true);
    win.update(cx, |ws, _, cx| {
        let captured = capture_archive_pin_edits(ws, "default", "s-2", cx);
        assert!(!captured.superseded(&cx.default_global::<PinSync>().journal));
        cleanup_pin_intents_for_archive(&captured, cx);
    })
    .unwrap();
    assert!(read_journal(&path).unwrap().is_empty());
}

fn run_interleaved_u_and_v(settle_first: bool) {
    let dir = temp_dir();
    let path = dir.0.join(JOURNAL_FILE_NAME);
    let mut seed = PinSync::load(Some(path.clone()));
    let u = journal(&mut seed, "u", false);
    let u_rev = u.rev;
    let mut sync_a = PinSync::load(Some(path.clone()));
    let mut sync_b = PinSync::load(Some(path.clone()));
    let (entered_tx, entered_rx) = mpsc::channel();
    let second_done = Arc::new(AtomicBool::new(false));
    let done_ref = Arc::clone(&second_done);
    let hook: ReadHook = Box::new(move || {
        entered_tx.send(()).unwrap();
        thread::sleep(Duration::from_millis(40));
        assert!(!done_ref.load(Ordering::SeqCst));
    });
    if settle_first {
        sync_a.after_lock_read = Some(hook);
    } else {
        sync_b.after_lock_read = Some(hook);
    }
    let owner = primary();
    let (t1, t2) = if settle_first {
        let t1 = thread::spawn(move || sync_a.finish(&u, &Ok(false)));
        entered_rx.recv_timeout(Duration::from_secs(15)).unwrap();
        let t2 = thread::spawn(move || {
            let v = sync_b
                .record_locked(&["v".to_owned()], true, &owner, now_ms())
                .unwrap();
            second_done.store(true, Ordering::SeqCst);
            v.rev
        });
        assert_eq!(t1.join().unwrap(), Next::Settled);
        (t2.join().unwrap(), u_rev)
    } else {
        let t1 = thread::spawn(move || {
            sync_b
                .record_locked(&["v".to_owned()], true, &owner, now_ms())
                .unwrap()
                .rev
        });
        entered_rx.recv_timeout(Duration::from_secs(15)).unwrap();
        let t2 = thread::spawn(move || {
            let res = sync_a.finish(&u, &Ok(false));
            second_done.store(true, Ordering::SeqCst);
            res
        });
        let v_rev = t1.join().unwrap();
        assert_eq!(t2.join().unwrap(), Next::Settled);
        (v_rev, u_rev)
    };
    assert!(t1 > t2);
    let saved = read_journal(&path).unwrap();
    let ids: Vec<_> = saved.intents().iter().map(|e| e.id.as_str()).collect();
    assert_eq!(ids, ["v"]);
    assert!(dir.0.join(JOURNAL_LOCK_NAME).is_file());
}

#[test]
fn concurrent_writers_and_failed_write_recovery_preserve_unrelated_pin() {
    install_test_guards();
    run_interleaved_u_and_v(true);
    run_interleaved_u_and_v(false);

    // Failed settle write preserves concurrent pin V when later reconciled.
    let dir = temp_dir();
    let path = dir.0.join(JOURNAL_FILE_NAME);
    let mut a = PinSync::load(Some(path.clone()));
    let u = journal(&mut a, "u", false);
    let mut b = PinSync::load(Some(path.clone()));
    a.fail_next_write = true;
    assert_eq!(a.finish(&u, &Ok(false)), Next::Settled);
    assert!(a.journal.is_empty() && !read_journal(&path).unwrap().is_empty());
    let v = journal(&mut b, "v", true);
    a.refresh();
    let ids = |j: &PinJournal| j.intents().iter().map(|e| e.id.clone()).collect::<Vec<_>>();
    assert_eq!(ids(&a.journal), ["v"]);
    assert_eq!(ids(&read_journal(&path).unwrap()), ["v"]);

    // Failed record write also reconciles without dropping a concurrent edit.
    a.fail_next_write = true;
    let x = journal(&mut a, "x", true);
    let w = journal(&mut b, "w", true);
    a.refresh();
    let mut saved = ids(&read_journal(&path).unwrap());
    saved.sort();
    assert_eq!(saved, ["v", "w", "x"]);
    assert!(w.rev > v.rev && x.rev > v.rev);
}

#[gpui::test]
fn archive_ok_cleans_up_pin_after_window_close_and_gen_change(cx: &mut TestAppContext) {
    let (url, sent_rx, ack_tx, srv) = spawn_gated_reply("200 OK", "{}");
    let keeper = open_ws(cx, &url);
    let origin = add_ws(cx, &url, "local", "default");
    let mut vcx = VisualTestContext::from_window(keeper.into(), cx);
    vcx.background_executor.allow_parking();
    origin
        .update(&mut vcx, |ws, w, cx| {
            cx.update_default_global::<PinSync, _>(|s, _| {
                let old = journal(s, "s-1", true);
                s.in_flight.insert(old.key);
            });
            ws.handle_sidebar_action(SidebarAction::ArchiveSession("s-1".into()), w, cx);
        })
        .unwrap();
    assert!(
        sent_rx
            .recv_timeout(Duration::from_secs(15))
            .unwrap()
            .contains(r#""archived":true"#)
    );
    origin
        .update(&mut vcx, |_, w, _| w.remove_window())
        .unwrap();
    vcx.run_until_parked();
    ack_tx.send(()).unwrap();
    srv.join().unwrap();
    wait_for(&mut vcx, |cx| {
        cx.update(|_, cx| cx.default_global::<PinSync>().journal.is_empty())
    });

    // Connection generation change before ack still settles the captured pin.
    let (url, sent_rx, ack_tx, srv) = spawn_gated_reply("200 OK", "{}");
    keeper
        .update(&mut vcx, |ws, w, cx| {
            ws.secondary
                .upstream()
                .set_connection(Some(connection(&url)));
            cx.update_default_global::<PinSync, _>(|s, _| {
                s.in_flight.clear();
                let old = journal(s, "s-2", true);
                s.in_flight.insert(old.key);
            });
            ws.handle_sidebar_action(SidebarAction::ArchiveSession("s-2".into()), w, cx);
        })
        .unwrap();
    assert!(
        sent_rx
            .recv_timeout(Duration::from_secs(15))
            .unwrap()
            .contains(r#""archived":true"#)
    );
    keeper
        .update(&mut vcx, |ws, _, _| ws.live.connection_generation += 1)
        .unwrap();
    ack_tx.send(()).unwrap();
    srv.join().unwrap();
    wait_for(&mut vcx, |cx| {
        cx.update(|_, cx| cx.default_global::<PinSync>().journal.is_empty())
    });
    assert!(
        keeper
            .read_with(&vcx, |ws, _| ws.shell.toasts.is_empty())
            .unwrap()
    );
}

#[test]
fn older_retry_timer_does_not_shorten_newer_backoff() {
    let mut sync = PinSync::load(None);
    let offline = Err(OFFLINE.to_owned());
    let first = journal(&mut sync, "s-1", true);
    let Next::RetryAfter {
        due: due1,
        token: tok1,
        ..
    } = sync.finish(&first, &offline)
    else {
        panic!("missing first retry");
    };
    let second = journal(&mut sync, "s-1", false);
    let Next::RetryAfter {
        delay: delay2,
        due: due2,
        token: tok2,
    } = sync.finish(&second, &offline)
    else {
        panic!("missing second retry");
    };
    assert_eq!(delay2, RETRY_BASE);
    assert!(!sync.wake_backoff(&first.key, first.rev, due1, tok1, Instant::now()));
    assert_eq!(sync.backoff[&second.key].due, due2);
    assert!(!sync.is_due(&second.key, Instant::now()));

    let Next::RetryAfter {
        due: due3,
        token: tok3,
        ..
    } = sync.finish(&second, &offline)
    else {
        panic!("missing third retry");
    };
    assert!(!sync.wake_backoff(&second.key, second.rev, due2, tok2, Instant::now()));
    assert_eq!(sync.backoff[&second.key].due, due3);
    assert!(sync.wake_backoff(&second.key, second.rev, due3, tok3, Instant::now()));
    assert!(sync.is_due(&second.key, Instant::now()));
}

#[gpui::test]
fn permanent_rejection_reverts_cached_pin_in_sibling_windows(cx: &mut TestAppContext) {
    let (url, sent_rx, ack_tx, srv) =
        spawn_gated_reply("403 Forbidden", r#"{"error":"forbidden"}"#);
    let win_a = open_ws(cx, &url);
    let win_b = add_ws(cx, &url, "local", "default");
    let win_c = add_ws(cx, &url, "box", "default");
    let win_d = add_ws(cx, &url, "local", "ops");
    win_b
        .update(cx, |ws, _, _| ws.live.connection_generation = 7)
        .unwrap();
    win_c
        .update(cx, |ws, _, _| {
            ws.live
                .cached_pinned
                .get_mut("default")
                .unwrap()
                .insert("s-1".into());
        })
        .unwrap();
    let mut vcx = VisualTestContext::from_window(win_a.into(), cx);
    vcx.background_executor.allow_parking();
    win_a
        .update(&mut vcx, |ws, w, cx| {
            ws.set_pin("default", "s-1", true, w, cx)
        })
        .unwrap();
    assert!(
        sent_rx
            .recv_timeout(Duration::from_secs(15))
            .unwrap()
            .starts_with("PATCH ")
    );
    win_b
        .update(&mut vcx, |ws, _, cx| {
            on_sync(ws, cx);
            assert!(ws.live.cached_pinned["default"].contains("s-1"));
        })
        .unwrap();
    ack_tx.send(()).unwrap();
    srv.join().unwrap();
    wait_for(&mut vcx, |cx| {
        win_a
            .read_with(cx, |ws, _| !ws.shell.toasts.is_empty())
            .unwrap()
    });
    let has = |win: WindowHandle<WingsWorkspace>, prof: &str, vcx: &VisualTestContext| {
        win.read_with(vcx, |ws, _| {
            ws.live
                .cached_pinned
                .get(prof)
                .is_some_and(|set| set.contains("s-1"))
        })
        .unwrap()
    };
    assert!(!has(win_a, "default", &vcx));
    assert!(!has(win_b, "default", &vcx));
    assert!(
        win_b
            .read_with(&vcx, |ws, _| ws.shell.toasts.is_empty())
            .unwrap()
    );
    assert!(has(win_c, "default", &vcx));
    assert!(
        win_d
            .read_with(&vcx, |ws, _| !ws.live.cached_pinned.contains_key("default"))
            .unwrap()
    );
}

#[gpui::test]
fn rejected_retry_keeps_pinned_window_on_its_displayed_view(cx: &mut TestAppContext) {
    let (url, sent_rx, ack_tx, srv) =
        spawn_gated_reply("403 Forbidden", r#"{"error":"forbidden"}"#);
    let win_a = open_ws(cx, &url);
    cx.update(|cx| {
        cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
            let mut a = Tab::new(10);
            (a.chat.stored, a.chat.id, a.draft) =
                ("sess-a".into(), "sess-a".into(), "draft-a".into());
            let mut b = Tab::new(20);
            (b.chat.stored, b.chat.id, b.draft) =
                ("sess-b".into(), "sess-b".into(), "draft-b".into());
            g.0.tabs = vec![a, b];
            g.0.selected = 0;
        });
    });
    let mut vcx = VisualTestContext::from_window(win_a.into(), cx);
    vcx.background_executor.allow_parking();
    win_a
        .update(&mut vcx, |ws, w, cx| {
            ws.sync_live_after(w, cx);
            ws.live.multi_window_pinned = true;
            assert_eq!(ws.live.last_timeline_rev.map(|(v, _, _)| v), Some(10));
        })
        .unwrap();
    vcx.update(|_, cx| cx.update_global::<ProtocolClientGlobal, _>(|g, _| g.0.selected = 1));
    win_a
        .update(&mut vcx, |ws, _, cx| {
            ws.secondary
                .upstream()
                .set_connection(Some(connection(&url)));
            ws.live
                .cached_pinned
                .get_mut("default")
                .unwrap()
                .insert("s-1".into());
            cx.update_default_global::<PinSync, _>(|s, _| {
                journal(s, "s-1", true);
            });
            on_sync(ws, cx);
            assert!(!cx.default_global::<PinSync>().in_flight.is_empty());
        })
        .unwrap();
    assert!(
        sent_rx
            .recv_timeout(Duration::from_secs(15))
            .unwrap()
            .starts_with("PATCH ")
    );
    ack_tx.send(()).unwrap();
    srv.join().unwrap();
    wait_for(&mut vcx, |cx| {
        win_a
            .read_with(cx, |ws, _| !ws.shell.toasts.is_empty())
            .unwrap()
    });
    win_a
        .update(&mut vcx, |ws, _, cx| {
            assert!(!ws.live.cached_pinned["default"].contains("s-1"));
            assert_eq!(ws.live.last_timeline_rev.map(|(v, _, _)| v), Some(10));
            assert_eq!(displayed_view_id(ws), Some(10));
            assert_eq!(ws.workspace.active_session_id.as_deref(), Some("sess-a"));
            assert_eq!(ws.workspace.composer.text, "draft-a");
            assert_eq!(cx.global::<ProtocolClientGlobal>().0.selected, 1);
        })
        .unwrap();
}
