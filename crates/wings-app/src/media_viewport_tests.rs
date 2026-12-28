//! Request-counting tests for viewport-gated, scroll-settled, LRU-cached picture loading.

use std::io::Write;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui::{TestAppContext, VisualTestContext, WindowHandle, point, size};
use serde_json::{Value, json};
use tokio::sync::mpsc::unbounded_channel;
use wings_protocol::api::Connection;
use wings_protocol::core::{Client, Phase, RowMedia};
use wings_protocol::http_proxy::{HttpProxyClient, connection_identity_digest};
use wings_shell::model::NavDestination;
use wings_transcript::image_slots::{
    COLD_THUMB_HEIGHT_PX, COLD_THUMB_WIDTH_PX, reserved_slot_size,
};
use wings_transcript::model::{MessageRole, TranscriptMessage};
use wings_ui::scale::px;

use super::*;
use crate::RuntimeOptions;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::{ProtocolClientGlobal, register_globals};
use crate::install_test_guards;
use crate::live_client::media_fetch::{MAX_THUMBS, MediaThumbCache};
use crate::workspace::{ConnectionMode, WingsWorkspace};

const PNG_1X1_B64: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=";

const MEDIA_STUB_JS: &str = r#"
const http = require('http');
const rl = require('readline').createInterface({ input: process.stdin });
const say = (o) => process.stdout.write(JSON.stringify(o) + '\n');
let fail = new Set();
let b64 = '';
rl.on('line', (l) => {
  const m = JSON.parse(l);
  if (m.b64 !== undefined) b64 = m.b64;
  if (m.fail !== undefined) fail = new Set(m.fail);
  say({ ack: m.seq });
});
const srv = http.createServer((req, res) => {
  const u = new URL(req.url, 'http://127.0.0.1');
  const p = u.searchParams.get('path') || '';
  say({ path: p });
  if (fail.has(p)) {
    res.writeHead(404, { 'Content-Type': 'application/json' });
    res.end(JSON.stringify({ error: 'not found' }));
    return;
  }
  res.writeHead(200, { 'Content-Type': 'application/json' });
  res.end(JSON.stringify({ dataUrl: 'data:image/png;base64,' + b64 }));
});
srv.listen(0, '127.0.0.1', () => say({ port: srv.address().port }));
"#;

struct MediaStub {
    child: Child,
    input: ChildStdin,
    seen: Arc<Mutex<(Vec<String>, u64)>>,
    seq: u64,
    url: String,
}

impl Drop for MediaStub {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl MediaStub {
    fn start() -> Self {
        let mut child = Command::new("node")
            .args(["-e", MEDIA_STUB_JS])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn media stub");
        let mut lines =
            std::io::BufRead::lines(std::io::BufReader::new(child.stdout.take().unwrap()));
        let first: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
        let seen = Arc::new(Mutex::new((Vec::new(), 0)));
        let sink = Arc::clone(&seen);
        std::thread::spawn(move || {
            for v in lines
                .map_while(Result::ok)
                .filter_map(|l| serde_json::from_str::<Value>(&l).ok())
            {
                let mut g = sink.lock().unwrap();
                if let Some(ack) = v["ack"].as_u64() {
                    g.1 = ack;
                } else if let Some(p) = v["path"].as_str() {
                    g.0.push(p.to_owned());
                }
            }
        });
        let input = child.stdin.take().unwrap();
        let mut stub = Self {
            child,
            input,
            seen,
            seq: 0,
            url: format!("http://127.0.0.1:{}", first["port"]),
        };
        stub.cmd(json!({ "b64": PNG_1X1_B64, "fail": [] }));
        stub
    }

    fn cmd(&mut self, mut msg: Value) {
        self.seq += 1;
        msg["seq"] = json!(self.seq);
        writeln!(self.input, "{msg}").unwrap();
        while self.seen.lock().unwrap().1 < self.seq {
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn requests(&self) -> Vec<String> {
        self.seen.lock().unwrap().0.clone()
    }

    fn count(&self, path: &str) -> usize {
        self.seen
            .lock()
            .unwrap()
            .0
            .iter()
            .filter(|p| p.as_str() == path)
            .count()
    }
}

fn http_for(url: &str, token: &str) -> HttpProxyClient {
    let conn = Connection {
        url: url.to_owned(),
        token: token.to_owned(),
        ..Default::default()
    };
    HttpProxyClient::new(conn).expect("loopback proxy")
}

fn open_live(
    cx: &mut TestAppContext,
    paths: &[&str],
) -> (WindowHandle<WingsWorkspace>, VisualTestContext, Vec<String>) {
    install_test_guards();
    let mut client = Client::new(unbounded_channel().0);
    client.phase = Phase::Online;
    let mut ids = Vec::new();
    for &p in paths {
        let idx = client.tabs[0].chat.push("user", "pic".into());
        let key = client.tabs[0].chat.rows[idx].key;
        client.tabs[0].chat.rows[idx].media.push(RowMedia {
            kind: "image",
            src: p.into(),
            alt: String::new(),
        });
        ids.push(format!("row-{key}-media-0"));
    }
    let opts = RuntimeOptions::default();
    let mut loaded = LoadedWorkspace::empty(None);
    let filler = "line\n".repeat(4);
    for i in 0..160 {
        loaded.transcript.messages.push(TranscriptMessage {
            id: format!("m-{i}"),
            role: if i % 2 == 0 {
                MessageRole::User
            } else {
                MessageRole::Assistant
            },
            content: filler.clone(),
            ..TranscriptMessage::default()
        });
    }
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        cx.set_global(ProtocolClientGlobal(client));
    });
    let win = cx.open_window(size(px(1000.0), px(700.0)), |_, cx| {
        WingsWorkspace::from_loaded(loaded, ConnectionMode::Connected, opts, cx)
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    win.update(&mut vcx, |ws, _, cx| {
        ws.shell.active_nav = NavDestination::Chats;
        cx.notify();
    })
    .unwrap();
    for _ in 0..2 {
        vcx.update(|w, app| {
            w.refresh();
            w.draw(app).clear(app);
        });
        vcx.run_until_parked();
    }
    (win, vcx, ids)
}

/// Runs the app until `cond` holds; the limit matches `refetch_test_harness::wait_until`
/// so a busy host never times out a slow loopback round-trip.
fn wait_for(
    vcx: &mut VisualTestContext,
    label: &str,
    cond: impl Fn(&mut VisualTestContext) -> bool,
) {
    vcx.background_executor.allow_parking();
    for _ in 0..3_000 {
        vcx.run_until_parked();
        if cond(vcx) {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("condition timed out: {label}");
}

#[gpui::test]
fn fetches_only_near_viewport_skips_fast_scroll_and_retries_failed(cx: &mut TestAppContext) {
    let mut stub = MediaStub::start();
    stub.cmd(json!({ "fail": ["/srv/near.png"] }));
    let http = http_for(&stub.url, "tok-a");
    let (win, mut vcx, ids) = open_live(cx, &["/srv/far.png", "/srv/mid.png", "/srv/near.png"]);
    // Viewport height is ~560-650 px; with 1 screen margin, y=100 is near, y=2500/5000 are far.
    win.update(&mut vcx, |ws, _, cx| {
        let vp_h = wings_ui::scale::design(ws.transcript_scroll.bounds().size.height);
        assert!(vp_h > 100.0, "expected laid-out viewport, got {vp_h}");
        let max_y = wings_ui::scale::design(ws.transcript_scroll.max_offset().y);
        assert!(max_y > 5200.0, "expected tall transcript, got {max_y}");
        let t = &ws.live.media_viewport.tracker;
        t.record(&ids[0], 5000.0, 5192.0); // far
        t.record(&ids[1], 2500.0, 2692.0); // mid
        t.record(&ids[2], 100.0, 292.0); // near
        ws.transcript_scroll.set_offset(point(px(0.0), px(0.0)));
        let now = cx.background_executor().now();
        maybe_fetch_media_thumbs_with(ws, Some(http.clone()), now, cx);
    })
    .unwrap();
    wait_for(&mut vcx, "near request", |_| {
        stub.count("/srv/near.png") == 1
    });
    wait_for(&mut vcx, "near failed recorded", |vcx| {
        win.read_with(vcx, |ws, _| !ws.live.media_thumbs.failed.is_empty())
            .unwrap()
    });
    assert_eq!(stub.requests(), vec!["/srv/near.png"]);

    // Retry failed image once server recovers.
    stub.cmd(json!({ "fail": [] }));
    win.update(&mut vcx, |ws, _, cx| {
        assert!(retry_attachment_with(ws, &ids[2], Some(http.clone()), cx));
    })
    .unwrap();
    wait_for(&mut vcx, "near retry decoded", |vcx| {
        win.read_with(vcx, |ws, _| {
            ws.workspace
                .transcript
                .attachment_images
                .contains_key(&ids[2])
        })
        .unwrap()
    });
    assert_eq!(stub.count("/srv/near.png"), 2);
    assert_eq!(stub.count("/srv/far.png"), 0);
    assert_eq!(stub.count("/srv/mid.png"), 0);

    // Calling again while cached makes zero extra requests.
    win.update(&mut vcx, |ws, _, cx| {
        let now = cx.background_executor().now();
        maybe_fetch_media_thumbs_with(ws, Some(http.clone()), now, cx);
    })
    .unwrap();
    vcx.run_until_parked();
    assert_eq!(stub.count("/srv/near.png"), 2);

    // Fast scroll past mid (y=2500) to far (y=5000) without waiting for settle skips mid.
    win.update(&mut vcx, |ws, _, cx| {
        ws.live.media_viewport.last_scroll_y = Some(0.0);
        ws.transcript_scroll.set_offset(point(px(0.0), px(-2500.0)));
        on_post_layout(ws, -2500.0, 6000.0, cx);
        let now = cx.background_executor().now();
        maybe_fetch_media_thumbs_with(ws, Some(http.clone()), now, cx);
    })
    .unwrap();
    assert_eq!(stub.count("/srv/mid.png"), 0);

    vcx.executor().advance_clock(Duration::from_millis(50));
    win.update(&mut vcx, |ws, _, cx| {
        ws.transcript_scroll.set_offset(point(px(0.0), px(-5000.0)));
        on_post_layout(ws, -5000.0, 6000.0, cx);
        let now = cx.background_executor().now();
        maybe_fetch_media_thumbs_with(ws, Some(http.clone()), now, cx);
    })
    .unwrap();
    assert_eq!(stub.count("/srv/mid.png"), 0);
    assert_eq!(stub.count("/srv/far.png"), 0);

    // After settle delay, only far is fetched.
    vcx.executor()
        .advance_clock(SCROLL_SETTLE_DELAY + Duration::from_millis(10));
    win.update(&mut vcx, |ws, _, cx| {
        let now = cx.background_executor().now();
        maybe_fetch_media_thumbs_with(ws, Some(http.clone()), now, cx);
    })
    .unwrap();
    wait_for(&mut vcx, "far after settle", |_| {
        stub.count("/srv/far.png") == 1
    });
    assert_eq!(stub.count("/srv/mid.png"), 0);

    // Different connection identity clears cache and isolates keys.
    let http_b = http_for(&stub.url, "tok-b");
    let digest_b = connection_identity_digest(http_b.connection());
    win.update(&mut vcx, |ws, _, cx| {
        assert!(!ws.live.media_thumbs.entries.is_empty());
        ws.live
            .media_viewport
            .sync_scope(Some(digest_b), &mut ws.live.media_thumbs);
        assert!(ws.live.media_thumbs.entries.is_empty());
        ws.live
            .media_viewport
            .tracker
            .record(&ids[0], 5000.0, 5192.0);
        let now = cx.background_executor().now();
        maybe_fetch_media_thumbs_with(ws, Some(http_b.clone()), now, cx);
    })
    .unwrap();
    wait_for(&mut vcx, "far under tok-b", |_| {
        stub.count("/srv/far.png") == 2
    });

    // Sign-out clears cache and viewport state.
    win.update(&mut vcx, |ws, _, _| {
        ws.live.reset_for_offline();
        assert!(ws.live.media_thumbs.entries.is_empty());
        assert!(!ws.live.media_viewport.tracker.has_bounds());
    })
    .unwrap();
}

#[test]
fn lru_touch_identity_scope_and_reserved_frame_size() {
    let mut cache = MediaThumbCache::default();
    let th = |b: u8| CachedThumb {
        mime: "image/png".into(),
        bytes: std::sync::Arc::from(vec![b; 8]),
    };
    for i in 0..MAX_THUMBS {
        assert!(cache.insert(format!("k{i}"), th(i as u8)));
    }
    cache.touch("k0");
    assert!(cache.insert("k_new".into(), th(99)));
    assert!(cache.get("k0").is_some(), "touched entry kept by LRU");
    assert!(cache.get("k1").is_none(), "least-recently used evicted");

    let c1 = Connection {
        url: "http://127.0.0.1:9000".into(),
        token: "t1".into(),
        ..Default::default()
    };
    let mut c2 = c1.clone();
    c2.token = "t2".into();
    let d1 = connection_identity_digest(&c1);
    let d2 = connection_identity_digest(&c2);
    assert_ne!(
        scoped_thumb_cache_key("/srv/a.png", Some("p"), Some(d1)),
        scoped_thumb_cache_key("/srv/a.png", Some("p"), Some(d2)),
    );

    assert_eq!(
        reserved_slot_size(None, 576.0),
        (COLD_THUMB_WIDTH_PX, COLD_THUMB_HEIGHT_PX)
    );
    let (w, h) = reserved_slot_size(Some((800, 450)), 576.0);
    assert!((h - COLD_THUMB_HEIGHT_PX).abs() < 0.01);
    assert!(w > 300.0 && w <= 576.0);
}

#[gpui::test]
fn image_menu_after_layout_uses_clicked_window_even_for_equal_row_keys(cx: &mut TestAppContext) {
    use gpui::{ClipboardEntry, Modifiers, MouseButton};
    use wings_protocol::core::Tab;
    install_test_guards();
    let mut client = Client::new(unbounded_channel().0);
    client.phase = Phase::Online;
    let urls = [
        "https://example.com/first.png",
        "https://example.com/second.png",
    ];
    let thumbs = [PNG_1X1_B64, "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="]
        .map(|b| decode_data_image(&format!("data:image/png;base64,{b}")).unwrap());
    client.tabs = vec![Tab::new(41), Tab::new(42)];
    for (tab, url) in client.tabs.iter_mut().zip(urls) {
        tab.chat.id = format!("session-{}", tab.view_id);
        tab.chat.stored = tab.chat.id.clone();
        tab.chat.push("user", "photo".into());
        tab.chat.rows[0].key = 7;
        tab.chat.rows[0].media.push(RowMedia {
            kind: "image",
            src: url.into(),
            alt: "photo.png".into(),
        });
    }
    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        cx.set_global(ProtocolClientGlobal(client));
    });
    let windows = [0, 1].map(|i| {
        cx.update(|cx| cx.global_mut::<ProtocolClientGlobal>().0.selected = i);
        let win = cx.add_window(|_, cx| {
            WingsWorkspace::from_loaded(
                LoadedWorkspace::empty(None),
                ConnectionMode::Connected,
                RuntimeOptions::default(),
                cx,
            )
        });
        win.update(cx, |ws, _, cx| {
            ws.project_client_now(cx);
            ws.live.multi_window_pinned = true;
            for (url, thumb) in urls.into_iter().zip(&thumbs) {
                ws.live.media_thumbs.insert(url.to_owned(), thumb.clone());
            }
            super::super::maybe_fetch_media_thumbs(ws, cx);
            cx.notify();
        })
        .unwrap();
        win
    });
    // The peer stays selected while the first window's settled layout runs.
    for i in [1, 0] {
        let win = windows[i];
        let mut vcx = VisualTestContext::from_window(win.into(), cx);
        win.update(&mut vcx, |ws, _, cx| {
            assert_eq!(cx.global::<ProtocolClientGlobal>().0.selected, 1);
            assert_eq!(
                crate::workspace::draft_store::displayed_view_id(ws),
                Some(41 + i as u64)
            );
            super::super::maybe_fetch_media_thumbs(ws, cx);
            cx.notify();
        })
        .unwrap();
        vcx.run_until_parked();
        let mods = Modifiers::none();
        for id in ["image-menu-copy-address", "image-menu-copy"] {
            let at = vcx
                .debug_bounds("transcript-attachment-thumb")
                .expect("photo")
                .center();
            vcx.simulate_mouse_down(at, MouseButton::Right, mods);
            vcx.simulate_mouse_up(at, MouseButton::Right, mods);
            vcx.run_until_parked();
            assert!(vcx.debug_bounds("image-menu-save").is_some());
            let item = vcx.debug_bounds(id).expect(id).center();
            vcx.simulate_click(item, mods);
            vcx.run_until_parked();
            let result = vcx.read_from_clipboard().unwrap();
            if id == "image-menu-copy-address" {
                assert_eq!(result.text().as_deref(), Some(urls[i]));
            } else {
                let [ClipboardEntry::Image(copied)] = result.entries() else {
                    panic!("image expected")
                };
                assert_eq!(copied.bytes.as_slice(), &*thumbs[i].bytes, "window {i}");
            }
        }
    }
}

#[gpui::test]
fn image_lightbox_gallery_follows_the_owning_windows_failed_slot(cx: &mut TestAppContext) {
    use crate::workspace_actions::session_actions::image_lightbox;
    use crate::workspace_mutations::group_chat_glue::handle_group_action;
    use wings_sidebar::group_chat_section::{GroupChatAction, GroupChatRow};
    const PATH: &str = "/srv/missing.png";
    const FAILED: &str = "portal-image-lightbox-download-failed";
    const LOADING: &str = "portal-image-lightbox-loading";
    const PHOTO: &str = "portal-image-lightbox-image";
    let mut stub = MediaStub::start();
    let http = http_for(&stub.url, "media-test");
    let src = format!("data:image/png;base64,{PNG_1X1_B64}");
    let (win, mut vcx, ids) = open_live(cx, &[&src, PATH, &src]);
    let peer = cx.add_window(|_, cx| {
        WingsWorkspace::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Connected,
            RuntimeOptions::default(),
            cx,
        )
    });
    for handle in [win, peer] {
        handle
            .update(&mut vcx, |ws, w, cx| {
                ws.project_client_now(cx);
                ws.live.multi_window_pinned = true;
                if handle == win {
                    let scope = active_scope_digest(ws, Some(&http));
                    ws.live
                        .media_viewport
                        .sync_scope(scope, &mut ws.live.media_thumbs);
                    ws.live
                        .media_thumbs
                        .mark_failed(scoped_thumb_cache_key(PATH, None, scope).into_owned());
                }
                super::super::maybe_fetch_media_thumbs(ws, cx);
                assert!(image_lightbox::try_open(ws, &ids[0], Some(w), cx));
            })
            .unwrap();
    }
    vcx.run_until_parked();
    assert!(vcx.debug_bounds(PHOTO).is_some());
    assert!(vcx.debug_bounds("transcript-attachment-retry").is_some());
    vcx.simulate_keystrokes("right");
    vcx.run_until_parked();
    let failure = vcx
        .debug_bounds(FAILED)
        .expect("known download failure must not spin");
    assert!(vcx.debug_bounds(LOADING).is_none());
    vcx.simulate_mouse_down(
        failure.center(),
        gpui::MouseButton::Right,
        gpui::Modifiers::none(),
    );
    vcx.simulate_mouse_up(
        failure.center(),
        gpui::MouseButton::Right,
        gpui::Modifiers::none(),
    );
    vcx.run_until_parked();
    for hidden in [
        "image-menu-copy",
        "image-menu-save",
        "portal-image-lightbox-download",
    ] {
        assert!(vcx.debug_bounds(hidden).is_none());
    }
    for (key, index) in [("right", 2), ("left", 1), ("left", 0), ("right", 1)] {
        vcx.simulate_keystrokes(key);
        vcx.run_until_parked();
        win.read_with(&vcx, |ws, _| {
            assert_eq!(
                ws.image_lightbox.open.as_ref().unwrap().attachment_id,
                ids[index]
            );
        })
        .unwrap();
        assert!(
            vcx.debug_bounds(if index == 1 { FAILED } else { PHOTO })
                .is_some()
        );
    }
    let mut other = VisualTestContext::from_window(peer.into(), cx);
    other.simulate_keystrokes("right");
    other.run_until_parked();
    assert!(other.debug_bounds(LOADING).is_some());
    assert!(other.debug_bounds(FAILED).is_none());

    // The pin has no in-viewer retry. Exercise the chat retry path while the modal stays open.
    for succeeds in [false, true] {
        stub.cmd(if succeeds {
            json!({"fail":[]})
        } else {
            json!({"fail":[PATH]})
        });
        win.update(&mut vcx, |ws, _, cx| {
            assert!(retry_attachment_with(ws, &ids[1], Some(http.clone()), cx));
        })
        .unwrap();
        wait_for(&mut vcx, "viewer follows retry", |v| {
            v.debug_bounds(if succeeds { PHOTO } else { FAILED })
                .is_some()
                && win
                    .read_with(v, |ws, _| ws.live.media_thumbs.in_flight.is_empty())
                    .unwrap()
        });
        assert!(vcx.debug_bounds(LOADING).is_none());
        assert_eq!(
            vcx.debug_bounds("portal-image-lightbox-download").is_some(),
            succeeds
        );
    }
    assert_eq!(stub.count(PATH), 2);
    assert!(other.debug_bounds(LOADING).is_some());
    other.simulate_keystrokes("escape");
    other.run_until_parked();
    peer.update(&mut other, |ws, w, cx| {
        ws.live.media_thumbs.mark_failed(PATH.to_owned());
        sync_attachment_images(ws, &cx.global::<ProtocolClientGlobal>().0);
        let image = ws.workspace.transcript.attachment_images[&ids[0]].clone();
        let key = "canonical:local:default:r1".to_owned();
        ws.group_chats.sidebar.rooms.push(GroupChatRow {
            key: key.clone(),
            room_id: "r1".into(),
            name: "r1".into(),
            member_count: 2,
            is_canonical: true,
            ..Default::default()
        });
        handle_group_action(ws, GroupChatAction::OpenRoom(key), w, cx);
        assert!(ws.group_chats.active_room.is_some());
        image_lightbox::open_draft(ws, &ids[1], "room.png", image, w, cx);
    })
    .unwrap();
    other.run_until_parked();
    assert!(other.debug_bounds(PHOTO).is_some());
    assert!(other.debug_bounds(FAILED).is_none());
}
