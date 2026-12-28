use std::any::Any;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use gpui::{BorrowAppContext, TestAppContext, VisualTestContext, WindowHandle};
use tokio::sync::mpsc::unbounded_channel;
use wings_protocol::api::{Connection, Event};
use wings_protocol::core::{Client, Phase};
use wings_protocol::link_previews::{GitHubPrState, LinkPreviewClient};
use wings_transcript::{
    HoverController,
    link_visibility::incomplete_streaming_tail_url,
    model::{LinkHoverState, MessageRole, TranscriptAction, TranscriptMessage},
};
use wings_ui::work;

use super::{SharedLinkPreviews, clear_shared, set_test_client, set_test_now, sync_owner};
use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{LoadedWorkspace, RuntimeOptions, install_test_guards};

fn mk_conn(url: &str, token: &str, profile: &str) -> Connection {
    Connection {
        url: url.into(),
        token: token.into(),
        oauth: false,
        profile: profile.into(),
    }
}

struct MockServer {
    url: String,
    hits: Arc<AtomicUsize>,
    bytes_in: Arc<AtomicUsize>,
    bytes_out: Arc<AtomicUsize>,
    paths: Arc<Mutex<Vec<String>>>,
    replies: Arc<Mutex<()>>,
    stop: Arc<AtomicBool>,
    worker: Option<std::thread::JoinHandle<()>>,
}

#[cfg(test)]
impl Drop for MockServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Wake the blocking accept so the loopback worker can exit.
        // wings:loopback-only
        let _ = ::std::net::TcpStream::connect(self.url.strip_prefix("http://").unwrap());
        self.worker.take().unwrap().join().unwrap();
    }
}

fn spawn_mock_server(unsupported_pr: bool) -> MockServer {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock");
    let replies = Arc::new(Mutex::new(()));
    let addr = listener.local_addr().expect("addr");
    let hits = Arc::new(AtomicUsize::new(0));
    let bytes_in = Arc::new(AtomicUsize::new(0));
    let bytes_out = Arc::new(AtomicUsize::new(0));
    let paths = Arc::new(Mutex::new(Vec::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let (h, bi, bo, p, st) = (
        Arc::clone(&hits),
        Arc::clone(&bytes_in),
        Arc::clone(&bytes_out),
        Arc::clone(&paths),
        Arc::clone(&stop),
    );
    let gate = replies.clone();
    let worker = std::thread::spawn(move || {
        while let Ok((mut stream, _)) = listener.accept() {
            if st.load(Ordering::SeqCst) {
                break;
            }
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap_or(0);
            if n == 0 {
                continue;
            }
            bi.fetch_add(n, Ordering::SeqCst);
            let req = String::from_utf8_lossy(&buf[..n]).into_owned();
            let first = req.lines().next().unwrap_or("").to_owned();
            let target = first.split_whitespace().nth(1).unwrap_or("").to_owned();
            h.fetch_add(1, Ordering::SeqCst);
            p.lock().unwrap().push(target.clone());
            let (status, body) = if target.starts_with("/api/git/github-pr") {
                if unsupported_pr {
                    ("404 Not Found", r#"{"detail":"Not Found"}"#.to_owned())
                } else {
                    let num = target
                        .split("number=")
                        .nth(1)
                        .and_then(|s| s.split('&').next())
                        .unwrap_or("1");
                    (
                        "200 OK",
                        format!(
                            r#"{{"owner":"acme","repo":"repo","number":{num},"state":"open","title":"PR {num}","updatedAt":"2026-12-23T12:00:00Z","url":"https://github.com/acme/repo/pull/{num}"}}"#
                        ),
                    )
                }
            } else if target.starts_with("/api/linear/issue") {
                (
                    "200 OK",
                    r#"{"workspace":"acme","identifier":"ENG-7","title":"Fix sync","stateName":"In Progress","stateType":"started","updatedAt":"2026-12-23T12:00:00Z","url":"https://linear.app/acme/issue/ENG-7"}"#.to_owned(),
                )
            } else {
                ("404 Not Found", r#"{"detail":"Not Found"}"#.to_owned())
            };
            let resp = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let Ok(_permit) = gate.lock() else { break };
            bo.fetch_add(resp.len(), Ordering::SeqCst);
            let _ = stream.write_all(resp.as_bytes());
        }
    });
    MockServer {
        url: format!("http://{addr}"),
        hits,
        bytes_in,
        bytes_out,
        paths,
        replies,
        stop,
        worker: Some(worker),
    }
}

fn open_connected(
    cx: &mut TestAppContext,
    url: &str,
    assistant_md: &str,
) -> (
    WindowHandle<WingsWorkspace>,
    VisualTestContext,
    Box<dyn Any>,
) {
    install_test_guards();
    let (tx, rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.connect(mk_conn(url, "tok-test", "default"));
    client.event(Event::Connecting(String::new()));
    client.event(Event::Connected);
    client.tabs[0].chat.id = "s-1".into();
    client.tabs[0].chat.stored = "s-1".into();
    client.tabs[0].chat.push("user", "Check these".into());
    client.tabs[0].chat.push("assistant", assistant_md.into());
    let opts = RuntimeOptions::default();
    let lp_client = Arc::new(LinkPreviewClient::new().expect("lp client"));
    cx.update(|cx| {
        clear_shared(cx);
        register_globals(cx, opts.clone(), None);
        cx.set_global(Pcg(client));
        set_test_client(Some(lp_client), cx);
        set_test_now(None, cx);
    });
    let win = cx.add_window(|_, cx| {
        WingsWorkspace::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Connected,
            opts,
            cx,
        )
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    win.update(&mut vcx, |ws, w, cx| {
        ws.shell.sidebar_open = true;
        ws.sync_live_after(w, cx);
        w.activate_window();
        cx.notify();
    })
    .unwrap();
    (win, vcx, Box::new(rx))
}

// Hold the loopback responses through the first poll of the real receivers.
// Count completion on the foreground, not when the server sees a request:
// completing the first PR probe can dispatch another batch, and a 404 can
// finish without invalidating the chat.
fn wait_for_previews(
    vcx: &mut VisualTestContext,
    win: WindowHandle<WingsWorkspace>,
    srv: &MockServer,
    replies: MutexGuard<'_, ()>,
    pred: impl FnOnce(&mut VisualTestContext) -> bool,
) {
    vcx.run_until_parked();
    let (tx, done) = async_channel::bounded(1);
    let watch = vcx.cx.update(|cx| {
        let g = cx.global::<SharedLinkPreviews>();
        assert!(g.store.in_flight_len() > 0, "expected preview dispatch");
        let mut notify = Some(tx);
        cx.observe_global::<SharedLinkPreviews>(move |cx| {
            let g = cx.global::<SharedLinkPreviews>();
            if g.tasks.is_empty()
                && g.store.in_flight_len() == 0
                && g.store.waiting_len() == 0
                && let Some(tx) = notify.take()
            {
                tx.try_send(()).unwrap();
            }
        })
    });
    // Tokio wakes GPUI from an OS thread. GPUI 0.3.0 remembers parking_allowed_once
    // for this test: forbid_parking restores the no-park rule, not thread checks.
    vcx.background_executor.allow_parking();
    drop(replies);
    vcx.foreground_executor.block_test(done.recv()).unwrap();
    vcx.background_executor.forbid_parking();
    drop(watch);
    if pred(vcx) {
        vcx.run_until_parked();
        return;
    }
    let diag = win
        .read_with(vcx, |ws, cx| {
            let vp = ws.transcript_scroll.bounds();
            let off = ws.transcript_scroll.offset();
            let max = ws.transcript_scroll.max_offset();
            let vis = ws.chip_bounds.visibility();
            let near = vis.near_links(
                wings_ui::scale::design(off.y),
                Some(vp),
                wings_transcript::NEAR_VIEWPORT_MARGIN_PX,
            );
            let owner = super::project::resolve_surface_owner(ws, false, cx).is_some();
            let view_id = ws.live.last_timeline_rev.map(|(v, _, _)| v);
            let denied = crate::live_bridge::os_denied();
            let has_tc = super::has_test_client(cx);
            let (phase, rest_p, rest_v, tabs) = cx
                .try_global::<Pcg>()
                .map_or((Phase::Setup, None, None, Vec::new()), |g| {
                    let c = &g.0;
                    let ts = c
                        .tabs
                        .iter()
                        .map(|t| (t.view_id, t.profile.clone()))
                        .collect();
                    (
                        c.phase,
                        c.profile_rest_account().map(|a| a.url),
                        c.rest_account_for_view(view_id).map(|a| a.url),
                        ts,
                    )
                });
            let (inflight, waiting, settle) = cx
                .try_global::<SharedLinkPreviews>()
                .map_or((0, 0, false), |g| {
                    (
                        g.store.in_flight_len(),
                        g.store.waiting_len(),
                        g.settle_task.is_some(),
                    )
                });
            format!(
                "msgs={} pr={} lin={} mode={:?} denied={} has_tc={} phase={:?} vid={:?} tabs={:?} rest_p={:?} rest_v={:?} pending_bot={} vp=({:?}x{:?}) off_y={:?} max_y={:?} vis_gen={} near={} owner={} inflight={} waiting={} settle={} hits={} paths={:?}",
                ws.workspace.transcript.messages.len(),
                ws.workspace.transcript.pr_previews.len(),
                ws.workspace.transcript.linear_previews.len(),
                ws.connection_mode,
                denied,
                has_tc,
                phase,
                view_id,
                tabs,
                rest_p,
                rest_v,
                ws.transcript_follow.is_pending_bottom(),
                vp.size.width,
                vp.size.height,
                off.y,
                max.y,
                vis.generation(),
                near.len(),
                owner,
                inflight,
                waiting,
                settle,
                srv.hits.load(Ordering::SeqCst),
                srv.paths.lock().unwrap().clone(),
            )
        })
        .unwrap_or_else(|_| "window closed".into());
    panic!("unexpected preview state after foreground completion: {diag}");
}

#[gpui::test]
fn live_table_autofetch_streaming_subagents_and_disconnect(cx: &mut TestAppContext) {
    let srv = spawn_mock_server(false);
    let table_md = concat!(
        "| PR | Link |\n| --- | --- |\n",
        "| 1 | https://github.com/acme/repo/pull/1 |\n",
        "| 2 | https://github.com/acme/repo/pull/2 |\n",
        "| 3 | https://github.com/acme/repo/pull/3 |\n",
        "| 4 | https://github.com/acme/repo/pull/4 |\n",
        "| 5 | https://github.com/acme/repo/pull/5 |\n\n",
        "- List item: https://github.com/acme/repo/pull/2\n\n",
        "Also see https://linear.app/acme/issue/ENG-7 and dup https://github.com/acme/repo/pull/1.",
    );
    let replies = srv.replies.lock().unwrap();
    let (win, mut vcx, _rx) = open_connected(cx, &srv.url, table_md);
    wait_for_previews(&mut vcx, win, &srv, replies, |vcx| {
        win.read_with(vcx, |ws, _| {
            ws.workspace.transcript.pr_previews.len() >= 5
                && ws
                    .workspace
                    .transcript
                    .lookup_linear_preview("acme/ENG-7")
                    .is_some()
        })
        .unwrap_or(false)
    });
    assert_eq!(
        srv.hits.load(Ordering::SeqCst),
        6,
        "5 unique PRs + 1 Linear, no hover"
    );
    for n in 1..=5 {
        let key = format!("acme/repo#{n}");
        let st = win
            .read_with(&vcx, |ws, _| {
                ws.workspace
                    .transcript
                    .lookup_pr_preview(&key)
                    .map(|p| p.state)
            })
            .unwrap();
        assert_eq!(st, Some(GitHubPrState::Open), "missing {key}");
    }
    // Hovering a fresh PR triggers 0 requests even after the 240ms dwell.
    let before_hover = srv.hits.load(Ordering::SeqCst);
    win.update(&mut vcx, |ws, w, cx| {
        ws.handle_transcript_action_in(
            TranscriptAction::HoverPr("https://github.com/acme/repo/pull/1".into()),
            w,
            cx,
        );
    })
    .unwrap();
    vcx.background_executor
        .advance_clock(HoverController::open_delay() + Duration::from_millis(20));
    vcx.run_until_parked();
    assert_eq!(srv.hits.load(Ordering::SeqCst), before_hover);

    // Streaming reply: partial URL sends 0 requests; terminating space sends exactly 1.
    let before_stream = srv.hits.load(Ordering::SeqCst);
    win.update(&mut vcx, |ws, _, cx| {
        ws.workspace.transcript.messages.push(TranscriptMessage {
            id: "m-stream".into(),
            role: MessageRole::Assistant,
            content: "Watching https://github.com/acme/repo/pull/98".into(),
            streaming: true,
            ..TranscriptMessage::default()
        });
        crate::workspace::cached_panes::redraw_chat(ws, cx);
    })
    .unwrap();
    for tail in ["7", "6"] {
        win.update(&mut vcx, |ws, _, cx| {
            if let Some(m) = ws.workspace.transcript.messages.last_mut() {
                m.content.push_str(tail);
            }
            crate::workspace::cached_panes::redraw_chat(ws, cx);
        })
        .unwrap();
        vcx.run_until_parked();
    }
    assert_eq!(
        incomplete_streaming_tail_url("Watching https://github.com/acme/repo/pull/9876"),
        Some("https://github.com/acme/repo/pull/9876")
    );
    assert_eq!(
        srv.hits.load(Ordering::SeqCst),
        before_stream,
        "no request for incomplete URL"
    );

    // Settled sidebar must not rebuild when a preview reply arrives.
    let sb_before = work::so_far().sidebar_builds;
    let replies = srv.replies.lock().unwrap();
    win.update(&mut vcx, |ws, _, cx| {
        if let Some(m) = ws.workspace.transcript.messages.last_mut() {
            m.content.push(' ');
        }
        crate::workspace::cached_panes::redraw_chat(ws, cx);
    })
    .unwrap();
    wait_for_previews(&mut vcx, win, &srv, replies, |vcx| {
        win.read_with(vcx, |ws, _| {
            ws.workspace
                .transcript
                .lookup_pr_preview("acme/repo#9876")
                .is_some()
        })
        .unwrap_or(false)
    });
    assert_eq!(srv.hits.load(Ordering::SeqCst), before_stream + 1);
    let sb_after = work::so_far().sidebar_builds;
    assert_eq!(
        sb_after, sb_before,
        "sidebar rebuilt when preview reply arrived: {sb_before} -> {sb_after}"
    );

    // 10 more trailing streaming tokens + 20 subagent ticks send 0 extra requests.
    // Drawing work per token (`chat_builds`) stays flat across the growing reply.
    let before_noise = srv.hits.load(Ordering::SeqCst);
    let mut per_token_builds = Vec::new();
    for i in 0..10 {
        let w0 = work::so_far();
        win.update(&mut vcx, |ws, _, cx| {
            let last = ws.workspace.transcript.messages.len() - 1;
            if let Some(m) = ws.workspace.transcript.messages.edit_from(last).last_mut() {
                m.content.push_str(&format!(" word{i}"));
            }
            crate::workspace::cached_panes::redraw_chat(ws, cx);
        })
        .unwrap();
        vcx.run_until_parked();
        per_token_builds.push(work::so_far().chat_builds - w0.chat_builds);
    }
    assert!(
        per_token_builds.iter().all(|&b| b <= 2)
            && per_token_builds.last() == per_token_builds.first(),
        "streaming chat_builds must stay flat: {per_token_builds:?}"
    );
    for _ in 0..20 {
        win.update(&mut vcx, |ws, _, cx| {
            sync_owner(ws, cx);
            cx.notify();
        })
        .unwrap();
        vcx.run_until_parked();
    }
    assert_eq!(srv.hits.load(Ordering::SeqCst), before_noise);

    // Switch away to an empty session and back: 0 new requests and cached previews remain.
    win.update(&mut vcx, |ws, _, cx| {
        ws.workspace.active_session_id = Some("s-2".into());
        ws.workspace.transcript.messages.clear();
        crate::workspace::cached_panes::redraw_chat(ws, cx);
        cx.notify();
    })
    .unwrap();
    vcx.run_until_parked();
    win.update(&mut vcx, |ws, w, cx| {
        ws.live.last_timeline_rev = None;
        ws.sync_live_after(w, cx);
        cx.notify();
    })
    .unwrap();
    vcx.run_until_parked();
    assert_eq!(srv.hits.load(Ordering::SeqCst), before_noise);
    let (bi, bo) = (
        srv.bytes_in.load(Ordering::SeqCst),
        srv.bytes_out.load(Ordering::SeqCst),
    );
    eprintln!(
        "LINK_PREVIEW_METRICS hits={} bytes_in={} bytes_out={} sidebar_delta={} per_token_builds={:?}",
        srv.hits.load(Ordering::SeqCst),
        bi,
        bo,
        sb_after - sb_before,
        per_token_builds,
    );
    assert!(bi > 0 && bo > 0);
    assert!(
        srv.paths
            .lock()
            .unwrap()
            .iter()
            .all(|p| p.contains("/api/"))
    );

    // Rotating the account token on the same gateway URL clears all old cached previews.
    win.update(&mut vcx, |ws, _, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.phase = Phase::Setup;
            g.0.connect(mk_conn(&srv.url, "tok-rotated", "default"));
            g.0.event(Event::Connecting(String::new()));
            g.0.event(Event::Connected);
        });
        sync_owner(ws, cx);
    })
    .unwrap();
    let cleared_on_rotate = win
        .read_with(&vcx, |ws, _| {
            ws.workspace.transcript.pr_previews.is_empty()
                && ws.workspace.transcript.linear_previews.is_empty()
        })
        .unwrap();
    assert!(cleared_on_rotate);

    // Disconnect clears transcript previews and shared cache.
    win.update(&mut vcx, |ws, _, cx| {
        ws.workspace.transcript.active_hover = LinkHoverState::GitHubPr("acme/repo#1".into(), None);
        ws.disconnect(cx);
    })
    .unwrap();
    vcx.run_until_parked();
    let empty = win
        .read_with(&vcx, |ws, _| {
            ws.workspace.transcript.pr_previews.is_empty()
                && ws.workspace.transcript.linear_previews.is_empty()
                && ws.workspace.transcript.active_hover == LinkHoverState::None
        })
        .unwrap();
    assert!(empty);
    vcx.update(|_, cx| {
        set_test_client(None, cx);
        clear_shared(cx);
    });
}

#[gpui::test]
fn live_old_gateway_stops_after_single_probe(cx: &mut TestAppContext) {
    let srv = spawn_mock_server(true);
    let md = concat!(
        "1 https://github.com/acme/repo/pull/1 ",
        "2 https://github.com/acme/repo/pull/2 ",
        "3 https://github.com/acme/repo/pull/3 ",
        "4 https://github.com/acme/repo/pull/4 ",
        "5 https://github.com/acme/repo/pull/5 ",
        "and https://linear.app/acme/issue/ENG-7",
    );
    let replies = srv.replies.lock().unwrap();
    let (win, mut vcx, _rx) = open_connected(cx, &srv.url, md);
    wait_for_previews(&mut vcx, win, &srv, replies, |vcx| {
        win.read_with(vcx, |ws, _| {
            ws.workspace
                .transcript
                .lookup_linear_preview("acme/ENG-7")
                .is_some()
        })
        .unwrap_or(false)
    });
    vcx.cx.read_global::<SharedLinkPreviews, _>(|g, _| {
        let gateway = g.primary_gateway.as_ref().unwrap();
        assert_eq!(
            g.store.support_for(gateway, super::LinkKind::GitHubPr),
            crate::link_preview_store::EndpointSupport::Unsupported
        );
    });
    assert_eq!(srv.hits.load(Ordering::SeqCst), 2);
    let paths = srv.paths.lock().unwrap().clone();
    let pr_hits = paths
        .iter()
        .filter(|p| p.starts_with("/api/git/github-pr"))
        .count();
    let lin_hits = paths
        .iter()
        .filter(|p| p.starts_with("/api/linear/issue"))
        .count();
    assert_eq!((pr_hits, lin_hits), (1, 1), "paths={paths:?}");
    let pr_empty = win
        .read_with(&vcx, |ws, _| ws.workspace.transcript.pr_previews.is_empty())
        .unwrap();
    assert!(pr_empty);
    vcx.update(|_, cx| {
        set_test_client(None, cx);
        clear_shared(cx);
    });
}
