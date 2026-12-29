//! A real socket, including the handshake, profile checks, and response reducer.
use gpui::{BorrowAppContext, TestAppContext, VisualTestContext, WindowHandle};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};
use wings_protocol::api::{Connection, Rx};
use wings_protocol::core::{Client, Phase};

use crate::fixture_loader::LoadedWorkspace;
use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{RuntimeOptions, install_test_guards};

pub(crate) struct Peer {
    child: Child,
    pub(crate) url: String,
    requests: Receiver<Value>,
    seen: Vec<Value>,
}
impl Drop for Peer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
impl Peer {
    pub(crate) fn start(replies: Value) -> Self {
        let mut child = Command::new("node")
            .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/src/sidebar_wire.cjs"))
            .arg(replies.to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let url = lines.next().unwrap().unwrap();
        let (tx, requests) = channel();
        std::thread::spawn(move || {
            for line in lines.map_while(Result::ok) {
                if tx.send(serde_json::from_str(&line).unwrap()).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            url,
            requests,
            seen: vec![],
        }
    }
    pub(crate) fn calls(&mut self, method: &str) -> Vec<Value> {
        self.seen.extend(self.requests.try_iter());
        self.seen
            .iter()
            .filter(|v| v["method"] == method)
            .map(|v| v["params"].clone())
            .collect()
    }
}

pub(crate) struct Wire {
    pub(crate) peer: Peer,
    pub(crate) win: WindowHandle<WingsWorkspace>,
    pub(crate) cx: VisualTestContext,
    events: Rx,
}
impl Wire {
    pub(crate) fn open(cx: &mut TestAppContext, replies: Value) -> Self {
        install_test_guards();
        let peer = Peer::start(replies);
        let (tx, events) = wings_protocol::transport::start(|| {});
        let mut client = Client::new(tx);
        let conn = Connection {
            url: peer.url.clone(),
            profile: "default".into(),
            token: "synthetic".into(),
            oauth: false,
        };
        client.connect(conn.clone());
        let opts = RuntimeOptions::default();
        cx.update(|cx| {
            register_globals(cx, opts.clone(), None);
            cx.set_global(Pcg(client));
        });
        let win = cx.add_window(|w, cx| {
            let mut ws = WingsWorkspace::from_loaded(
                LoadedWorkspace::empty(None),
                ConnectionMode::Connected,
                opts,
                cx,
            );
            w.activate_window();
            ws.shell.sidebar_open = true;
            ws.workspace.active_profile = "default".into();
            ws.secondary.upstream().set_connection(Some(conn));
            ws
        });
        let cx = VisualTestContext::from_window(win.into(), cx);
        cx.background_executor.allow_parking();
        let mut wire = Self {
            peer,
            win,
            cx,
            events,
        };
        wire.wait(|s| {
            s.cx.update(|_, cx| cx.global::<Pcg>().0.phase == Phase::Online)
        });
        wire
    }
    #[track_caller]
    pub(crate) fn wait(&mut self, mut check: impl FnMut(&mut Self) -> bool) {
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            self.cx.update(|_, cx| {
                cx.update_global::<Pcg, _>(|g, _| {
                    for e in self.events.try_iter() {
                        g.0.event(e);
                    }
                })
            });
            self.cx.run_until_parked();
            if check(self) {
                return;
            }
            assert!(
                Instant::now() < end,
                "requests: {:?}",
                self.peer
                    .seen
                    .iter()
                    .map(|v| &v["method"])
                    .collect::<Vec<_>>()
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

#[gpui::test]
fn missing_folder_reads_own_project_before_moving_and_keeps_a_bare_success(
    cx: &mut TestAppContext,
) {
    for fetched in [true, false] {
        let project = json!({"project":{"id":"p_1","name":"Alpha","folders":[" ","/srv/right"]}});
        let mut w = Wire::open(
            cx,
            json!({
                "GET /api/sessions/cold/mutation-snapshot?profile=default":{"revision":1},
                "PATCH /api/sessions/cold":{"ok":true},
                "projects.get":fetched.then_some(project),
                "session.resume":{"session_id":"cold","revision":2,"subscription_id":"tmp"},
                "session.mutate":{"session_id":"cold","operation":"workspace","cwd":"/srv/right","revision":3}
            }),
        );
        w.win
            .update(&mut w.cx, |ws, _, cx| {
                let row = wings_protocol::sidebar_model::PortalProject {
                    id: "p_1".into(),
                    name: "Alpha".into(),
                    ..Default::default()
                };
                let mut twin = row.clone();
                twin.primary_path = Some("/srv/wrong".into());
                ws.live.cached_projects.insert("ops".into(), vec![twin]);
                ws.live.cached_projects.insert("default".into(), vec![row]);
                ws.move_session_to_project_live("cold".into(), Some("p_1".into()), cx);
            })
            .unwrap();
        w.wait(|w| {
            !w.peer.calls("session.mutate").is_empty()
                || w.win
                    .read_with(&w.cx, |ws, _| !ws.shell.toasts.is_empty())
                    .unwrap()
        });
        assert_eq!(
            w.peer.calls("projects.get"),
            [json!({"profile":"default","id":"p_1"})]
        );
        let calls = w.peer.calls("session.mutate");
        if fetched {
            assert_eq!(calls.len(), 1);
            assert_eq!(calls[0]["payload"], json!({"cwd":"/srv/right"}));
            assert_eq!(calls[0]["profile"], "default");
        } else {
            assert!(calls.is_empty());
            w.win
                .read_with(&w.cx, |ws, _| {
                    assert_eq!(ws.live.cached_projects["default"][0].session_ids, ["cold"])
                })
                .unwrap();
        }
    }
}
