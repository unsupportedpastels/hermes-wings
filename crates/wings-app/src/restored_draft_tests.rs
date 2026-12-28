use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;

use gpui::{Modifiers, TestAppContext, VisualTestContext, WindowHandle, size};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::core::gone_chat::RestoredDraft;
use wings_protocol::core::unsent::{Owner, SavedMessage};
use wings_protocol::core::{Attachment, Client, Phase};
use wings_ui::scale::px;

use super::*;
use crate::unsent_disk::Journal;
use crate::unsent_glue;
use crate::workspace::ConnectionMode;
use crate::{RuntimeOptions, install_test_guards};

type Rx = UnboundedReceiver<Command>;
type Win = WindowHandle<WingsWorkspace>;

const PNG_1X1: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53,
    0xde, 0x00, 0x00, 0x00, 0x0c, 0x49, 0x44, 0x41, 0x54, 0x08, 0xd7, 0x63, 0xf8, 0xcf, 0xc0, 0x00,
    0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xdd, 0x8d, 0xb0, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e,
    0x44, 0xae, 0x42, 0x60, 0x82,
];

static NEXT_DIR: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let n = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("wings-restored-{tag}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
    fn drafts(&self) -> PathBuf {
        self.0.join(DRAFTS_FILE_NAME)
    }
    fn unsent(&self) -> PathBuf {
        self.0.join("wings-unsent")
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn serve_history(statuses: Vec<&'static str>) -> (String, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let handle = std::thread::spawn(move || {
        for status in statuses {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let mut buf = [0u8; 4096];
            let mut len = 0;
            while len < buf.len() {
                match stream.read(&mut buf[len..]) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        len += n;
                        if buf[..len].windows(4).any(|w| w == b"\r\n\r\n") {
                            break;
                        }
                    }
                }
            }
            let reply = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
            );
            let _ = stream.write_all(reply.as_bytes());
        }
    });
    (url, handle)
}

fn start_ws(dir: &TempDir, url: &str, cx: &mut TestAppContext) -> (Win, Rx) {
    install_test_guards();
    let (tx, mut rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.connect(Connection {
        url: url.into(),
        token: "tok".into(),
        profile: "default".into(),
        oauth: false,
    });
    cx.update(|cx| {
        crate::globals::register_globals(cx, RuntimeOptions::default(), None);
        unsent_glue::reset_for_test(cx);
        cx.set_global(Pcg(client));
        cx.set_global(DraftStoreGlobal::for_path(dir.drafts()));
        unsent_glue::start_at(dir.unsent(), cx);
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Connecting(String::new()));
            g.0.event(Event::Notification {
                method: "event".into(),
                params: json!({
                    "type": "gateway.ready",
                    "payload": { "session_authority": true, "resumed_handshake": true }
                }),
            });
            g.0.event(Event::Connected);
            while rx.try_recv().is_ok() {}
        });
    });
    let win = cx.add_window(|window, cx| {
        let mut ws = WingsWorkspace::new_for_options(RuntimeOptions::default(), window, cx);
        ws.connection_mode = ConnectionMode::Connected;
        ws.project_client_now(cx);
        ws
    });
    (win, rx)
}

fn restart_client(dir: &TempDir, url: &str, cx: &mut TestAppContext) -> Client {
    cx.update(|cx| {
        unsent_glue::finish_writes(cx);
        unsent_glue::reset_for_test(cx);
        if cx.has_global::<DraftStoreGlobal>() {
            drop(cx.remove_global::<DraftStoreGlobal>());
        }
        if cx.has_global::<Pcg>() {
            drop(cx.remove_global::<Pcg>());
        }
    });
    let (tx, mut rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.connect(Connection {
        url: url.into(),
        token: "tok".into(),
        profile: "default".into(),
        oauth: false,
    });
    cx.update(|cx| {
        cx.set_global(Pcg(client));
        cx.set_global(DraftStoreGlobal::for_path(dir.drafts()));
        unsent_glue::start_at(dir.unsent(), cx);
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Connecting(String::new()));
            g.0.event(Event::Connected);
            g.0.open_stowed_chats();
            while rx.try_recv().is_ok() {}
        });
        cx.remove_global::<Pcg>().0
    })
}

fn call(rx: &mut Rx, method: &str) -> (u64, Value) {
    let mut found = None;
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc {
            id,
            method: m,
            params,
        } = cmd
            && m == method
        {
            found = Some((id, params));
        }
    }
    found.unwrap_or_else(|| panic!("expected RPC {method}"))
}

fn call_session_resume(rx: &mut Rx) -> Vec<(u64, String)> {
    let mut out = Vec::new();
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { id, method, params } = cmd
            && method == "session.resume"
        {
            let sid = params["session_id"].as_str().unwrap_or_default().to_owned();
            out.push((id, sid));
        }
    }
    out
}

fn drain_history(expected: usize, cx: &mut TestAppContext) {
    let (wake_tx, wake_rx) = mpsc::channel::<()>();
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.poll_history(move || {
                let _ = wake_tx.send(());
            });
        });
    });
    for _ in 0..expected {
        wake_rx.recv().unwrap();
        cx.update(|cx| cx.update_global::<Pcg, _>(|g, _| g.0.poll_history(|| {})));
    }
}

fn journal_entries(dir: &Path) -> Vec<SavedMessage> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    let mut dirs = vec![dir.to_path_buf()];
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            dirs.push(path);
        }
    }
    for sub in dirs {
        let Ok(files) = std::fs::read_dir(sub) else {
            continue;
        };
        for file in files.flatten() {
            let path = file.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            if let Ok(bytes) = std::fs::read(&path)
                && let Ok(msg) = serde_json::from_slice::<SavedMessage>(&bytes)
            {
                out.push(msg);
            }
        }
    }
    out
}

fn stage_sync(c: &mut Client, view: u64, files: Vec<Attachment>) {
    c.stage_files(view, files, || {});
    while c.tabs.iter().any(|t| t.files.reading()) {
        c.poll_files();
        std::thread::yield_now();
    }
}

/// The message box's text and whether the notice is there after pressing `button`.
fn after(button: &str, typed: &str, cx: &mut TestAppContext) -> (String, bool) {
    install_test_guards();
    let (tx, _rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.phase = Phase::Online;
    client.tabs[0].draft = "unsent".into();
    client.tabs[0].restored_draft = Some(RestoredDraft {
        from: "dead".into(),
        text: "unsent".into(),
        files: Vec::new(),
        moved: false,
        dismissed: false,
    });
    cx.update(|cx| {
        crate::globals::register_globals(cx, RuntimeOptions::default(), None);
        unsent_glue::reset_for_test(cx);
        cx.set_global(Pcg(client));
    });
    let win = cx.add_window(|window, cx| {
        let mut ws = WingsWorkspace::new_for_options(RuntimeOptions::default(), window, cx);
        ws.connection_mode = ConnectionMode::Connected;
        ws.project_client_now(cx);
        ws
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    vcx.simulate_resize(size(px(1400.0), px(900.0)));
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("composer-restored-draft").is_some());
    if !typed.is_empty() {
        win.update(&mut vcx, |ws, _, cx| {
            ws.workspace.composer.text.push_str(typed);
            ws.sync_composer_input(cx);
        })
        .unwrap();
    }
    let at = vcx.debug_bounds(button.to_owned().leak()).unwrap();
    vcx.simulate_click(at.center(), Modifiers::none());
    vcx.run_until_parked();
    let text = win.read_with(&vcx, |ws, cx| ws.composer_input.read(cx).text().to_owned());
    let notice = vcx.debug_bounds("composer-restored-draft").is_some();
    (text.unwrap(), notice)
}

#[gpui::test]
fn undo_empties_the_box_unless_it_was_edited(cx: &mut TestAppContext) {
    let undo = "composer-restored-undo";
    assert_eq!(after(undo, "", cx), (String::new(), false));
    assert_eq!(after(undo, " more", cx), ("unsent more".into(), false));
    let close = "composer-restored-close";
    assert_eq!(after(close, "", cx), ("unsent".into(), false));
}

#[gpui::test]
fn restored_draft_sent_does_not_return_after_restart(cx: &mut TestAppContext) {
    let dir = TempDir::new("sent");
    let mut store = DraftStore::default();
    store.set("default:dead", "ship once");
    store.save_to(&dir.drafts()).unwrap();

    let (url, server) = serve_history(vec!["404 Not Found"]);
    let (win, mut rx) = start_ws(&dir, &url, cx);
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| g.0.open_session("dead"));
        win.update(cx, |ws, _, cx| ws.project_client_now(cx))
            .unwrap();
    });
    let (resume_id, _) = call(&mut rx, "session.resume");
    drain_history(1, cx);
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Result {
                id: resume_id,
                result: Err("Session not found".into()),
            });
        });
        win.update(cx, |ws, _, cx| ws.project_client_now(cx))
            .unwrap();
        unsent_glue::finish_writes(cx);
    });
    server.join().unwrap();

    // Only one copy on disk: in wings-unsent, not under default:dead.
    assert_eq!(
        DraftStore::load_from(&dir.drafts()).get("default:dead"),
        None
    );
    let saved = journal_entries(&dir.unsent());
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].text, "ship once");
    assert!(saved[0].draft.starts_with("default:__new__:"));

    // Send the restored draft and confirm session.create + prompt.submit.
    cx.update(|cx| {
        unsent_glue::before_clearing(cx);
        cx.update_global::<Pcg, _>(|g, _| assert!(g.0.send_checked()));
        win.update(cx, |ws, _, cx| ws.project_client_now(cx))
            .unwrap();
        unsent_glue::save(cx);
    });
    let (create_id, _) = call(&mut rx, "session.create");
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Result {
                id: create_id,
                result: Ok(json!({
                    "session_id": "new-1",
                    "stored_session_id": "new-1",
                    "subscription_id": "sub",
                    "execution_generation": 1,
                    "messages": []
                })),
            });
        });
    });
    let (submit_id, _) = call(&mut rx, "prompt.submit");
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Result {
                id: submit_id,
                result: Ok(json!({
                    "ref": { "session_id": "new-1" },
                    "admission_id": "adm-1",
                    "execution_generation": 1,
                    "status": "accepted"
                })),
            });
        });
        win.update(cx, |ws, _, cx| ws.project_client_now(cx))
            .unwrap();
        unsent_glue::save(cx);
    });

    let fresh = restart_client(&dir, &url, cx);
    assert!(fresh.tabs.iter().all(|t| t.draft.is_empty()));
    assert!(journal_entries(&dir.unsent()).is_empty());
    assert_eq!(
        DraftStore::load_from(&dir.drafts()).get("default:dead"),
        None
    );
    assert_eq!(
        DraftStore::load_from(&dir.drafts()).get("default:new-1"),
        None
    );
}

#[gpui::test]
fn restored_draft_undo_writes_back_before_clearing_journal(cx: &mut TestAppContext) {
    let dir = TempDir::new("undo");
    let mut store = DraftStore::default();
    store.set("default:dead", "keep on dead");
    store.save_to(&dir.drafts()).unwrap();

    let (url, server) = serve_history(vec!["404 Not Found"]);
    let (win, mut rx) = start_ws(&dir, &url, cx);
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| g.0.open_session("dead"));
        win.update(cx, |ws, _, cx| ws.project_client_now(cx))
            .unwrap();
    });
    let (resume_id, _) = call(&mut rx, "session.resume");
    drain_history(1, cx);
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Result {
                id: resume_id,
                result: Err("Session not found".into()),
            });
        });
        win.update(cx, |ws, _, cx| ws.project_client_now(cx))
            .unwrap();
        unsent_glue::finish_writes(cx);
    });
    server.join().unwrap();
    assert_eq!(
        DraftStore::load_from(&dir.drafts()).get("default:dead"),
        None
    );
    assert_eq!(journal_entries(&dir.unsent()).len(), 1);

    cx.update(|cx| {
        win.update(cx, |ws, _, cx| act(ws, true, cx)).unwrap();
        unsent_glue::finish_writes(cx);
        assert!(cx.global::<Pcg>().0.draft.is_empty());
    });
    assert_eq!(
        DraftStore::load_from(&dir.drafts()).get("default:dead"),
        Some("keep on dead")
    );
    assert!(journal_entries(&dir.unsent()).is_empty());
}

#[gpui::test]
fn restored_draft_closed_before_sending_returns_once_after_restart(cx: &mut TestAppContext) {
    let dir = TempDir::new("close");
    let mut store = DraftStore::default();
    store.set("default:dead", "still typing");
    store.save_to(&dir.drafts()).unwrap();

    let (url, server) = serve_history(vec!["404 Not Found"]);
    let (win, mut rx) = start_ws(&dir, &url, cx);
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| g.0.open_session("dead"));
        win.update(cx, |ws, _, cx| ws.project_client_now(cx))
            .unwrap();
    });
    let (resume_id, _) = call(&mut rx, "session.resume");
    drain_history(1, cx);
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Result {
                id: resume_id,
                result: Err("Session not found".into()),
            });
        });
        win.update(cx, |ws, _, cx| ws.project_client_now(cx))
            .unwrap();
        unsent_glue::save(cx);
    });
    server.join().unwrap();

    let fresh = restart_client(&dir, &url, cx);
    let matches: Vec<&str> = fresh
        .tabs
        .iter()
        .filter(|t| !t.draft.is_empty())
        .map(|t| t.draft.as_str())
        .collect();
    assert_eq!(matches, vec!["still typing"]);
    assert_eq!(
        DraftStore::load_from(&dir.drafts()).get("default:dead"),
        None
    );
}

#[gpui::test]
fn restored_draft_failed_send_stays_once(cx: &mut TestAppContext) {
    let dir = TempDir::new("fail");
    let mut store = DraftStore::default();
    store.set("default:dead", "retry me");
    store.save_to(&dir.drafts()).unwrap();

    let (url, server) = serve_history(vec!["404 Not Found"]);
    let (win, mut rx) = start_ws(&dir, &url, cx);
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| g.0.open_session("dead"));
        win.update(cx, |ws, _, cx| ws.project_client_now(cx))
            .unwrap();
    });
    let (resume_id, _) = call(&mut rx, "session.resume");
    drain_history(1, cx);
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Result {
                id: resume_id,
                result: Err("Session not found".into()),
            });
        });
        win.update(cx, |ws, _, cx| ws.project_client_now(cx))
            .unwrap();
        unsent_glue::before_clearing(cx);
        cx.update_global::<Pcg, _>(|g, _| assert!(g.0.send_checked()));
        win.update(cx, |ws, _, cx| ws.project_client_now(cx))
            .unwrap();
    });
    server.join().unwrap();

    let (create_id, _) = call(&mut rx, "session.create");
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Result {
                id: create_id,
                result: Err("gateway busy".into()),
            });
        });
        win.update(cx, |ws, _, cx| ws.project_client_now(cx))
            .unwrap();
        unsent_glue::save(cx);
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.draft, "retry me");
        assert!(c.queue.failed_submissions.is_empty());
    });
    let fresh = restart_client(&dir, &url, cx);
    let matches: Vec<&str> = fresh
        .tabs
        .iter()
        .filter(|t| !t.draft.is_empty())
        .map(|t| t.draft.as_str())
        .collect();
    assert_eq!(matches, vec!["retry me"]);
    assert_eq!(journal_entries(&dir.unsent()).len(), 1);
}

#[gpui::test]
fn two_gone_chats_at_once_both_survive_without_colliding(cx: &mut TestAppContext) {
    let dir = TempDir::new("two");
    let mut store = DraftStore::default();
    store.set("default:dead-1", "alpha");
    store.set("default:dead-2", "beta");
    store.save_to(&dir.drafts()).unwrap();

    let (url, server) = serve_history(vec!["404 Not Found", "404 Not Found"]);
    let (win, mut rx) = start_ws(&dir, &url, cx);
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.open_session("dead-1");
            g.0.new_tab();
            g.0.open_session("dead-2");
        });
        // Intentionally do not project dead-1 first so dead-1 tests `gone_from` rescue too.
        win.update(cx, |ws, _, cx| ws.project_client_now(cx))
            .unwrap();
    });
    let resumes = call_session_resume(&mut rx);
    assert_eq!(resumes.len(), 2);
    drain_history(2, cx);
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            for (id, _) in resumes {
                g.0.event(Event::Result {
                    id,
                    result: Err("Session not found".into()),
                });
            }
        });
        win.update(cx, |ws, _, cx| ws.project_client_now(cx))
            .unwrap();
        unsent_glue::finish_writes(cx);
    });
    server.join().unwrap();

    let fresh = restart_client(&dir, &url, cx);
    let mut texts: Vec<String> = fresh
        .tabs
        .iter()
        .filter(|t| !t.draft.is_empty())
        .map(|t| t.draft.clone())
        .collect();
    texts.sort();
    assert_eq!(texts, vec!["alpha", "beta"]);
    assert_eq!(
        DraftStore::load_from(&dir.drafts()).get("default:dead-1"),
        None
    );
    assert_eq!(
        DraftStore::load_from(&dir.drafts()).get("default:dead-2"),
        None
    );
}

#[gpui::test]
fn stowed_work_for_gone_chat_moves_into_new_chat(cx: &mut TestAppContext) {
    let dir = TempDir::new("stowed");
    let (url, server) = serve_history(vec!["404 Not Found"]);
    let (journal, _) = Journal::open(&dir.unsent()).unwrap();
    journal
        .write(&SavedMessage {
            id: "u1".into(),
            submission: "sub-1".into(),
            owner: Owner::of(&Connection {
                url: url.clone(),
                token: "tok".into(),
                profile: "default".into(),
                oauth: false,
            })
            .unwrap(),
            agent: "default".into(),
            chat: "dead".into(),
            draft: String::new(),
            place: 0,
            text: "stowed message".into(),
            files: Vec::new(),
            boxed: false,
            waiting: false,
            source: None,
            reply_to: None,
        })
        .unwrap();
    drop(journal);

    let (win, mut rx) = start_ws(&dir, &url, cx);
    cx.update(|cx| cx.update_global::<Pcg, _>(|g, _| g.0.open_session("dead")));
    let (resume_id, _) = call(&mut rx, "session.resume");
    drain_history(1, cx);
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Result {
                id: resume_id,
                result: Err("Session not found".into()),
            });
        });
        win.update(cx, |ws, _, cx| ws.project_client_now(cx))
            .unwrap();
        unsent_glue::finish_writes(cx);
        let c = &cx.global::<Pcg>().0;
        assert!(c.chat.stored.is_empty());
        assert_eq!(c.draft, "stowed message");
        assert!(c.restored_draft.is_some());
    });
    server.join().unwrap();

    let saved = journal_entries(&dir.unsent());
    assert!(saved.iter().all(|m| m.chat != "dead"));
    assert!(saved.iter().any(|m| m.text == "stowed message"));
}

#[gpui::test]
fn unreachable_chat_moves_nothing(cx: &mut TestAppContext) {
    let dir = TempDir::new("unreachable");
    let mut store = DraftStore::default();
    store.set("default:live", "stay put");
    store.save_to(&dir.drafts()).unwrap();

    let (url, server) = serve_history(vec!["500 Internal Server Error"]);
    let (win, mut rx) = start_ws(&dir, &url, cx);
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| g.0.open_session("live"));
        win.update(cx, |ws, _, cx| ws.project_client_now(cx))
            .unwrap();
    });
    let (resume_id, _) = call(&mut rx, "session.resume");
    drain_history(1, cx);
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Result {
                id: resume_id,
                result: Err("Gateway request timed out; outcome unknown".into()),
            });
        });
        win.update(cx, |ws, _, cx| ws.project_client_now(cx))
            .unwrap();
        unsent_glue::finish_writes(cx);
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.chat.stored, "live");
        assert_eq!(c.draft, "stay put");
        assert!(c.restored_draft.is_none());
    });
    server.join().unwrap();
    assert_eq!(
        DraftStore::load_from(&dir.drafts()).get("default:live"),
        Some("stay put")
    );
    assert!(journal_entries(&dir.unsent()).is_empty());
}

#[gpui::test]
fn restored_draft_preserves_file_and_picture(cx: &mut TestAppContext) {
    let dir = TempDir::new("files");
    let doc = dir.0.join("notes.txt");
    std::fs::write(&doc, "hello file").unwrap();

    let (url, server) = serve_history(vec!["404 Not Found"]);
    let (win, mut rx) = start_ws(&dir, &url, cx);
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.open_session("dead");
            let view = g.0.view_id;
            stage_sync(
                &mut g.0,
                view,
                vec![
                    Attachment::Path(doc.clone()),
                    Attachment::Bytes {
                        name: "shot.png".into(),
                        data: PNG_1X1.to_vec(),
                    },
                ],
            );
        });
        win.update(cx, |ws, _, cx| ws.project_client_now(cx))
            .unwrap();
    });
    let (resume_id, _) = call(&mut rx, "session.resume");
    drain_history(1, cx);
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Result {
                id: resume_id,
                result: Err("Session not found".into()),
            });
        });
        win.update(cx, |ws, _, cx| ws.project_client_now(cx))
            .unwrap();
        unsent_glue::save(cx);
        let c = &cx.global::<Pcg>().0;
        assert!(c.chat.stored.is_empty());
        assert_eq!(c.files.items().len(), 2);
        assert_eq!(c.restored_draft.as_ref().unwrap().files.len(), 2);
    });
    server.join().unwrap();

    // Restart before sending: disk file reloads; pasted bytes cannot be reloaded so issue is set.
    let fresh = restart_client(&dir, &url, cx);
    let tab = fresh
        .tabs
        .iter()
        .find(|t| !t.files.items().is_empty() || t.files.issue().is_some())
        .expect("restored tab with attachment");
    assert_eq!(tab.files.items().len(), 1);
    assert_eq!(tab.files.items()[0].name, "notes.txt");
    assert!(tab.files.issue().is_some_and(|s| s.contains("shot.png")));
}
