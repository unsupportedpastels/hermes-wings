//! Exercise the actual multi-agent WebSocket client through mounted editor controls.
use super::*;
use crate::{
    RuntimeOptions,
    bootstrap::install_app_menus,
    fixture_loader::LoadedWorkspace,
    globals::{ProtocolClientGlobal as Client, register_globals},
    live_client::live_pump,
    right_panel::test_host::{accept_key, header, receive, send},
    runtime::RuntimeHandle,
    workspace::ConnectionMode,
};
use gpui::{Modifiers, TestAppContext, VisualTestContext as V};
use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    net::TcpListener,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Instant,
};
use wings_protocol::{
    api::Connection,
    core::{Attachment, Phase},
};

pub(super) type Calls = Arc<Mutex<Vec<(usize, Value)>>>;
pub(super) struct Gateway {
    pub(super) url: String,
    seen: Calls,
    stop: Arc<AtomicBool>,
    open: Arc<Mutex<Vec<crate::tests::TestPeer>>>,
}
impl Drop for Gateway {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}
impl Gateway {
    pub(super) fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        listener.set_nonblocking(true).unwrap();
        let seen = Calls::default();
        let stop = Arc::new(AtomicBool::new(false));
        let (calls, done) = (seen.clone(), stop.clone());
        let open = Arc::new(Mutex::new(Vec::new()));
        let streams = open.clone();
        thread::spawn(move || {
            let mut slot = 0;
            while !done.load(Ordering::Acquire) {
                let Ok((mut stream, _)) = listener.accept() else {
                    thread::sleep(Duration::from_millis(2));
                    continue;
                };
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                streams.lock().unwrap().push(stream.try_clone().unwrap());
                let calls = calls.clone();
                thread::spawn(move || serve(&mut stream, slot, calls));
                slot += 1;
            }
        });
        Self {
            url,
            seen,
            stop,
            open,
        }
    }
    /// A short connection loss: every open socket ends, the server stays.
    pub(super) fn cut(&self) {
        for stream in self.open.lock().unwrap().drain(..) {
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
    }
    pub(super) fn calls(&self, method: &str) -> Vec<(usize, Value)> {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, req)| req["method"] == method)
            .map(|(n, req)| (*n, req["params"].clone()))
            .collect()
    }
}
fn serve(s: &mut (impl Read + Write), slot: usize, seen: Calls) {
    let mut bytes = vec![];
    while !bytes.ends_with(b"\r\n\r\n") && bytes.len() < 16384 {
        let mut byte = [0];
        if s.read_exact(&mut byte).is_err() {
            return;
        }
        bytes.push(byte[0]);
    }
    let head = String::from_utf8_lossy(&bytes);
    let key = header(&head, "sec-websocket-key");
    if key.is_empty() {
        let _ = s.write_all(b"HTTP/1.1 404 X\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        return;
    }
    let accept = accept_key(key);
    write!(s,"HTTP/1.1 101 X\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n").unwrap();
    let post = |s: &mut _, v: Value| send(s, 1, v.to_string().as_bytes());
    post(
        s,
        json!({"jsonrpc":"2.0","method":"event","params":{"type":"gateway.ready","payload":{"session_authority":true}}}),
    );
    while let Some((kind, data)) = receive(s) {
        if kind == 8 {
            return;
        }
        if kind == 9 {
            send(s, 10, &data);
            continue;
        }
        let req: Value = serde_json::from_slice(&data).unwrap();
        let method = req["method"].as_str().unwrap_or_default();
        let result = match method {
            "profiles.list" => {
                let row = |name: &str| json!({"name":name,"is_default":name=="default","canonical_session":null,"worker_session":null,"last_session":null});
                json!({"profiles":[row("default"),row("scout")]})
            }
            "session.resume" => {
                json!({"session_id":"twin","stored_session_id":"twin","subscription_id":"sub","replay_epoch":"ep","last_sequence":1,"execution_generation":3,"running":false,"messages":[{"role":"assistant","content":"Welcome"}]})
            }
            "image.attach_bytes" => {
                json!({"attached":true,"session_id":"twin","mime":"image/gif","path":"/cache/dot.gif"})
            }
            "prompt.submit" => {
                json!({"status":"started","ref":{"profile_id":"scout","session_id":"twin"},"submission_id":req["params"]["submission_id"],"admission_id":"turn","session_id":"twin","authority_epoch":1,"execution_generation":4})
            }
            _ => json!({}),
        };
        seen.lock().unwrap().push((slot, req.clone()));
        post(s, json!({"jsonrpc":"2.0","id":req["id"],"result":result}));
        if method == "prompt.submit" {
            for (seq, text) in [(2, "one "), (3, "two "), (4, "three")] {
                post(
                    s,
                    json!({"jsonrpc":"2.0","method":"event","params":{"type":"message.delta","session_id":"twin","subscription_id":"sub","replay_epoch":"ep","seq":seq,"payload":{"text":text}}}),
                );
            }
        }
    }
}
pub(super) fn until(
    cx: &mut TestAppContext,
    label: &str,
    ok: impl Fn(&wings_protocol::core::Client) -> bool,
) {
    let start = Instant::now();
    loop {
        cx.run_until_parked();
        if cx.update(|cx| {
            live_pump::pump_once(cx);
            let c = &cx.global::<Client>().0;
            assert!(
                start.elapsed() < Duration::from_secs(12),
                "{label}: {:?} {} {} {}",
                c.phase,
                c.profile(),
                c.chat.id,
                c.error
            );
            ok(c)
        }) {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    cx.run_until_parked();
}
pub(super) fn press(v: &mut V, spec: &str) {
    let (id, os) = v.update(|w, cx| {
        w.activate_window();
        (w.window_handle(), cx.platform_info().os)
    });
    let key = gpui::Keystroke::parse_with_os(spec, os).unwrap();
    v.dispatch_keystroke(id, key);
    v.run_until_parked();
}
pub(super) fn click(v: &mut V, id: &'static str) {
    let p = v.debug_bounds(id).expect(id).center();
    v.simulate_click(p, Modifiers::none());
    v.run_until_parked();
}
pub(super) fn panel(cx: &mut TestAppContext) -> V {
    let h = cx.update(|cx| cx.global::<Active>().hud);
    let mut v = V::from_window(h.into(), cx);
    v.update(|w, _| w.activate_window());
    v.run_until_parked();
    v
}
#[gpui::test]
fn hud_socket_keeps_the_displayed_twin_and_never_replays_a_turn(cx: &mut TestAppContext) {
    run(cx, false);
}
#[gpui::test]
fn hud_socket_escape_interrupts_the_displayed_agent(cx: &mut TestAppContext) {
    run(cx, true);
}
fn run(cx: &mut TestAppContext, escape: bool) {
    crate::install_test_guards();
    let gateway = Gateway::start();
    let opts = RuntimeOptions {
        fixture_mode: false,
        ..Default::default()
    };
    cx.update(|cx| {
        register_globals(cx, opts.clone(), Some(RuntimeHandle::start()));
        install_app_menus(cx);
        crate::keymap_glue::register_test_hook("view.toggleHud", toggle, cx);
        let c = &mut cx.global_mut::<Client>().0;
        c.connect(Connection {
            url: gateway.url.clone(),
            profile: "default".into(),
            token: "synthetic".into(),
            ..Default::default()
        });
    });
    until(cx, "roster", |c| {
        c.phase == Phase::Online && c.agent_profiles().iter().any(|p| p == "scout")
    });
    cx.update(|cx| cx.global_mut::<Client>().0.open_session("twin"));
    until(cx, "first", |c| c.chat.id == "twin");
    cx.update(|cx| {
        assert!(
            cx.global_mut::<Client>()
                .0
                .open_session_in_new_tab("scout", "twin")
        )
    });
    until(cx, "second", |c| {
        c.profile() == "scout" && c.phase == Phase::Online && c.chat.id == "twin"
    });
    let view = cx.update(|cx| {
        let c = &mut cx.global_mut::<Client>().0;
        let file = Attachment::Bytes {
            name: "dot.gif".into(),
            data: b"GIF89a\x01\0\x01\0\x80\0\0\0\0\0\0\0\0,\0\0\0\0\x01\0\x01\0\0\x02\x02D\x01\0;"
                .to_vec(),
        };
        let (tx, rx) = std::sync::mpsc::channel();
        c.stage_files(c.view_id, vec![file], move || {
            let _ = tx.send(());
        });
        rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(c.poll_files());
        c.view_id
    });
    until(cx, "upload", |c| !c.files.items()[0].pre_uploading);
    let dir = std::env::temp_dir().join(format!("hud-tabs-{}-{escape}", std::process::id()));
    let path = dir.join("wings-tabs.json");
    cx.update(|cx| {
        crate::window_tabs::use_file(&path, cx);
        cx.global_mut::<Client>().0.resume_last_session = Some(false);
    });
    let win = cx.open_window(size(px(1100.), px(760.)), |w, cx| {
        let mut ws = Ws::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Connected,
            opts,
            cx,
        );
        live_pump::sync_for_window(&mut ws, w, cx, false);
        ws.focus_composer(w, cx);
        ws
    });
    let mut main = V::from_window(win.into(), cx);
    main.update(|w, _| w.activate_window());
    main.run_until_parked();
    main.simulate_input("first");
    main.run_until_parked();
    press(&mut main, "secondary-shift-h");
    let mut hud = panel(cx);
    cx.update(crate::window_tabs::flush);
    let saved = crate::tabs_file::load(&path);
    let windows = saved.values().next().expect("saved workspace");
    assert_eq!(windows.len(), 1);
    assert_eq!(
        windows[0].tabs.iter().filter(|t| t.chat == "twin").count(),
        2
    );
    assert!(windows[0].bounds.is_some_and(|b| b.width > 620.));
    hud.simulate_input(" draft");
    hud.run_until_parked();
    click(&mut hud, "hud-exit");
    win.update(cx, |ws, _, cx| {
        assert_eq!(ws.workspace.composer.attachments.len(), 1);
        assert_eq!(ws.composer_input.read(cx).text(), "first draft");
        assert_eq!(
            crate::workspace::draft_store::displayed_view_id(ws),
            Some(view)
        );
        assert_eq!(ws.workspace.active_profile, "scout");
    })
    .unwrap();
    press(&mut main, "secondary-shift-h");
    let mut hud = panel(cx);
    cx.update(|cx| {
        let c = &mut cx.global_mut::<Client>().0;
        c.select_silent(0);
        assert_eq!(c.profile(), "default");
    });
    press(&mut hud, "enter");
    until(cx, "turn", |c| {
        c.tabs
            .iter()
            .any(|t| t.view_id == view && t.chat.busy && t.chat.seq == 4)
            && !gateway.calls("prompt.submit").is_empty()
    });
    cx.executor().advance_clock(Duration::from_millis(200));
    cx.run_until_parked();
    let check = |cx: &TestAppContext| {
        win.read_with(cx, |ws, cx| {
            assert_eq!(
                crate::workspace::draft_store::displayed_view_id(ws),
                Some(view)
            );
            assert_eq!(ws.workspace.active_profile, "scout");
            assert!(ws.workspace.composer.busy);
            assert!(ws.composer_input.read(cx).text().is_empty());
            assert_eq!(
                ws.workspace
                    .transcript
                    .messages
                    .last()
                    .unwrap()
                    .content
                    .to_string(),
                "one two three"
            );
        })
        .unwrap()
    };
    check(cx);
    press(&mut hud, "secondary-w");
    check(cx);
    assert_eq!(cx.update(|cx| cx.windows().len()), 1);
    assert!(gateway.calls("session.interrupt").is_empty());
    press(&mut main, "secondary-shift-h");
    let mut hud = panel(cx);
    check(cx);
    if escape {
        press(&mut hud, "escape");
    } else {
        click(&mut hud, "portal-composer-stop");
    }
    until(cx, "stop", |_| {
        !gateway.calls("session.interrupt").is_empty()
    });
    assert_eq!(cx.update(|cx| cx.windows().len()), 2);
    press(&mut hud, "secondary-shift-h");
    assert_eq!(cx.update(|cx| cx.windows().len()), 1);
    let resumes = gateway.calls("session.resume");
    assert_eq!(resumes.len(), 2);
    assert_ne!(resumes[0].0, resumes[1].0);
    for method in ["image.attach_bytes", "prompt.submit", "session.interrupt"] {
        let calls = gateway.calls(method);
        assert_eq!(calls.len(), 1, "{method}");
        let (socket, params) = &calls[0];
        assert_eq!(*socket, resumes[1].0, "{method}");
        assert_eq!(params["profile"], "scout");
        assert_eq!(params["session_id"], "twin");
        if method == "prompt.submit" {
            assert_eq!(params["text"], "first draft");
            assert_eq!(params["attachments"][0]["path"], "/cache/dot.gif");
        }
    }
    assert!(gateway.calls("session.detach").is_empty());
    cx.update(crate::window_tabs::flush);
    let reopened = crate::tabs_file::load(&path);
    let after = reopened.values().next().unwrap();
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].bounds, windows[0].bounds);
    let ids = |w: &crate::tabs_file::SavedWindow| {
        w.tabs
            .iter()
            .map(crate::tabs_file::split_id)
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(&after[0]), ids(&windows[0]));
    std::fs::remove_file(path).unwrap();
    std::fs::remove_dir(dir).unwrap();
}
