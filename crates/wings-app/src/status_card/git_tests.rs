use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui::{TestAppContext, VisualTestContext, WindowHandle};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_composer::model::{ComposerAction, StatusAction};
use wings_protocol::api::{Command, Connection};
use wings_protocol::core::{Client, Phase};

use super::super::dialogs;
use super::*;
use crate::globals::register_globals;
use crate::workspace::ConnectionMode;
use crate::{RuntimeOptions, install_test_guards};

/// Every request line the gateway saw, with its body.
type Seen = Arc<Mutex<Vec<String>>>;

/// Set by the tests here that wait for real worker threads.
pub(super) struct UsesWorkers;

impl Global for UsesWorkers {}

/// A gateway serving one repository with two worktrees.
fn gateway() -> (String, Seen) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let seen = Seen::default();
    let log = Arc::clone(&seen);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let (mut line, mut length) = (String::new(), 0);
            reader.read_line(&mut line).unwrap();
            loop {
                let mut header = String::new();
                reader.read_line(&mut header).unwrap();
                let header = header.trim().to_ascii_lowercase();
                if let Some(n) = header.strip_prefix("content-length:") {
                    length = n.trim().parse().unwrap();
                }
                if header.is_empty() {
                    break;
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let line = line.trim().trim_end_matches(" HTTP/1.1").to_owned();
            let mut code = "200 OK";
            let body = String::from_utf8(body).unwrap();
            let reply = if line.contains("/git/status") {
                json!({ "branch": "feat", "defaultBranch": "main", "detached": false,
                    "ahead": 2, "behind": 1, "added": 12, "removed": 3, "untracked": 1 })
            } else if line.contains("/git/worktrees") {
                json!({ "worktrees": [
                    { "path": "/srv/wings", "branch": "feat" },
                    { "path": "/srv/wings-fix", "branch": "fix" },
                ] })
            } else if line.contains("/git/base-branches") {
                json!({ "branches": [
                    { "name": "feat", "isDefault": false, "isRemote": false },
                    { "name": "main", "isDefault": true, "isRemote": false },
                    { "name": "origin/next", "isDefault": false, "isRemote": true },
                ] })
            } else if line.contains("/git/branches") {
                json!({ "branches": [
                    { "name": "main", "isDefault": true },
                    { "name": "old-idea" },
                ] })
            } else if body.contains("\"full\"") && !body.contains("ignoreDiskSpace") {
                code = "507 Insufficient Storage";
                json!({ "detail": { "code": "worktree_low_disk", "path": "/srv/wings",
                    "free_bytes": 524_288_000u64, "need_bytes": 2_147_483_648u64 } })
            } else if line.contains("/git/worktree/add") {
                json!({ "path": "/srv/wings/.worktrees/new", "branch": "new" })
            } else {
                json!({})
            };
            log.lock()
                .unwrap()
                .push(format!("{line} {body}").trim().to_owned());
            let reply = reply.to_string();
            let head = "content-type: application/json\r\nconnection: close";
            let _ = write!(
                stream,
                "HTTP/1.1 {code}\r\n{head}\r\ncontent-length: {}\r\n\r\n{reply}",
                reply.len()
            );
        }
    });
    (url, seen)
}

pub(crate) struct Rig {
    pub(crate) win: WindowHandle<Ws>,
    pub(crate) vcx: VisualTestContext,
    seen: Seen,
    _rx: UnboundedReceiver<Command>,
}

impl Rig {
    pub(crate) fn new(cx: &mut TestAppContext) -> Self {
        install_test_guards();
        cx.executor().allow_parking();
        let (url, seen) = gateway();
        let (tx, rx) = unbounded_channel();
        let mut client = Client::new(tx);
        client.phase = Phase::Online;
        client.tabs[0].chat.id = "sess-a".into();
        client.tabs[0].chat.cwd = Some("/srv/wings".into());
        cx.update(|cx| {
            register_globals(cx, RuntimeOptions::default(), None);
            cx.set_global(UsesWorkers);
            cx.set_global(Pcg(client));
        });
        let win = cx.add_window(|w, cx| {
            let mut ws = Ws::new_for_options(RuntimeOptions::default(), w, cx);
            ws.connection_mode = ConnectionMode::Connected;
            let connection = Connection {
                url,
                ..Default::default()
            };
            ws.secondary.upstream().set_connection(Some(connection));
            ws.project_client_now(cx);
            ws
        });
        let vcx = VisualTestContext::from_window(win.into(), cx);
        let mut rig = Self {
            win,
            vcx,
            seen,
            _rx: rx,
        };
        rig.wait();
        rig
    }

    /// Lets the worker threads answer.
    pub(crate) fn wait(&mut self) {
        for _ in 0..15 {
            self.vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        self.vcx.run_until_parked();
    }

    pub(crate) fn seen(&mut self) -> Vec<String> {
        self.wait();
        let mut seen = std::mem::take(&mut *self.seen.lock().unwrap());
        // The changed-files card notes where a turn started; that is not the strip's read.
        seen.retain(|line| !line.contains("/api/git/review/"));
        seen
    }

    fn project(&mut self, change: impl FnOnce(&mut Client)) {
        let project = |ws: &mut Ws, _: &mut Window, cx: &mut Cx<'_>| {
            cx.update_global::<Pcg, _>(|g, _| change(&mut g.0));
            ws.project_client_now(cx);
        };
        self.win.update(&mut self.vcx, project).unwrap();
    }

    pub(crate) fn act(&mut self, action: StatusAction) {
        let act = |ws: &mut Ws, w: &mut Window, cx: &mut Cx<'_>| {
            ws.handle_composer_action_in(ComposerAction::Status(action), w, cx);
        };
        self.win.update(&mut self.vcx, act).unwrap();
    }

    fn strip(&mut self) -> GitInfo {
        let read = |ws: &mut Ws, _: &mut Window, _: &mut Cx<'_>| {
            ws.workspace.composer.status_ui.git.clone()
        };
        self.win.update(&mut self.vcx, read).unwrap()
    }
}

const STATUS: &str = "GET /api/git/status?path=%2Fsrv%2Fwings&profile=default";
const WORKTREES: &str = "GET /api/git/worktrees?path=%2Fsrv%2Fwings&profile=default";

#[gpui::test]
fn one_read_per_arrival_and_finished_turn_and_none_in_between(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    assert_eq!(rig.seen(), [STATUS, WORKTREES]);
    let strip = rig.strip().repo().cloned().unwrap();
    assert_eq!(strip.branch.as_deref(), Some("feat"));
    assert_eq!((strip.ahead, strip.behind), (2, 1));
    assert_eq!((strip.added, strip.removed), (12, 3));
    assert_eq!(strip.worktrees.len(), 1);
    assert_eq!(strip.worktrees[0].branch, "fix");

    // A streaming turn repaints and re-projects all the time.
    for _ in 0..50 {
        rig.project(|c| c.tabs[0].chat.busy = true);
    }
    rig.act(StatusAction::OpenMenu(wings_composer::model::StatusMenu {
        kind: wings_composer::model::StatusMenuKind::Git,
        at: None,
    }));
    assert!(rig.seen().is_empty());
    for _ in 0..50 {
        rig.project(|c| c.tabs[0].chat.busy = false);
    }
    assert_eq!(rig.seen(), [STATUS]);
}

#[gpui::test]
fn reads_that_pile_up_become_one_trailing_read(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    rig.seen();
    for _ in 0..10 {
        rig.project(|c| c.tabs[0].chat.busy = true);
        rig.project(|c| c.tabs[0].chat.busy = false);
    }
    assert_eq!(rig.seen(), [STATUS, STATUS]);
}

#[gpui::test]
fn switching_branch_asks_the_gateway_then_reads_again(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    rig.seen();
    rig.act(StatusAction::SwitchBranch("main".into()));
    let body = json!({ "path": "/srv/wings", "branch": "main" });
    let switch = format!("POST /api/git/branch/switch?profile=default {body}");
    assert_eq!(rig.seen(), [switch.as_str(), STATUS, WORKTREES]);
}

#[gpui::test]
fn a_new_worktree_opens_a_chat_there_with_the_draft(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    rig.seen();
    let write = |ws: &mut Ws, _: &mut Window, cx: &mut Cx<'_>| {
        put_draft(ws, "fix the bug".into(), cx);
    };
    rig.win.update(&mut rig.vcx, write).unwrap();
    rig.act(StatusAction::NewWorktree {
        base: Some("main".into()),
    });
    let submit = |ws: &mut Ws, w: &mut Window, cx: &mut Cx<'_>| {
        let view = displayed_view_id(ws).unwrap();
        let input = ws.status_card.dialogs[&view].input.clone().unwrap();
        input.update(cx, |input, cx| input.set_text("new", cx));
        dialogs::accept(ws, view, Some(w), cx);
    };
    rig.win.update(&mut rig.vcx, submit).unwrap();
    let body = json!({ "path": "/srv/wings", "branch": "new", "name": "new", "base": "main" });
    let seen = rig.seen();
    let add = seen
        .iter()
        .find_map(|line| line.rsplit_once("add?profile=default "));
    let (route, sent) = add.unwrap();
    assert_eq!(route, "POST /api/git/worktree/");
    assert_eq!(serde_json::from_str::<Value>(sent).unwrap(), body);

    let state = |ws: &mut Ws, _: &mut Window, cx: &mut Cx<'_>| {
        let client = &cx.global::<Pcg>().0;
        let tab = &client.tabs[client.selected];
        let folder = tab.draft_directory.as_ref().map(|d| d.path.clone());
        let text = ws.composer_input.read(cx).text().to_owned();
        let left = client.tabs[0].draft.clone();
        (folder, text, left, client.next_directory.is_none())
    };
    let (folder, text, left, reset) = rig.win.update(&mut rig.vcx, state).unwrap();
    assert!(reset, "the next ordinary chat uses its own folder again");
    assert_eq!(folder.as_deref(), Some("/srv/wings/.worktrees/new"));
    assert_eq!((text.as_str(), left.as_str()), ("fix the bug", ""));
}

#[gpui::test]
fn the_palette_lists_the_checkouts_and_starts_a_chat_in_one(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    rig.seen();
    let run = |ws: &mut Ws, w: &mut Window, cx: &mut Cx<'_>| {
        put_draft(ws, "half a thought".into(), cx);
        crate::palette::rebuild(ws, cx);
        let group = Some(wings_i18n::generated::strings::COMMAND_CENTER_BRANCHES);
        let rows = ws.shell.commands.iter();
        let rows: Vec<_> = rows.filter(|c| c.category.as_deref() == group).collect();
        let strip = ws.workspace.composer.status_ui.git.repo().unwrap();
        assert_eq!(rows.len(), strip.worktrees.len() + 1);
        let path = strip.worktrees[0].path.clone();
        let (id, label) = (rows[1].id.clone(), rows[1].label.clone());
        assert!(label.ends_with(&strip.worktrees[0].branch), "{label}");
        assert!(crate::palette::run(ws, &id, w, cx));
        let client = &cx.global::<Pcg>().0;
        let folder = client.tabs[client.selected].draft_directory.as_ref();
        assert_eq!(folder.map(|d| d.path.as_str()), Some(path.as_str()));
        assert_eq!(client.tabs[0].draft, "half a thought");
        assert_eq!(ws.composer_input.read(cx).text(), "");
    };
    rig.win.update(&mut rig.vcx, run).unwrap();
}

#[test]
fn a_folder_without_a_repository_says_so() {
    assert_eq!(
        parse_status(&Value::Null, "/tmp", Vec::new()),
        GitInfo::NotRepo
    );
}

#[gpui::test]
fn the_branch_opens_the_review_panel(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    let branch = rig.vcx.debug_bounds("coding-review-branch");
    let at = branch.expect("the branch is a link").center();
    rig.vcx.simulate_click(at, gpui::Modifiers::none());
    let front = rig
        .win
        .update(&mut rig.vcx, |ws, _, _| ws.browser_pane.tools.front());
    assert_eq!(front.unwrap(), Some(crate::right_panel::Tool::Review));
}

#[gpui::test]
fn switching_back_to_opened_chat_reuses_git_status_until_reconnect_or_tool_finish(
    cx: &mut TestAppContext,
) {
    let mut rig = Rig::new(cx);
    assert_eq!(rig.seen(), [STATUS, WORKTREES]);

    // Switching away to a chat without a cwd (as happens during in-place open) and back costs 0.
    rig.project(|c| c.tabs[0].chat.cwd = None);
    rig.project(|c| c.tabs[0].chat.cwd = Some("/srv/wings".into()));
    assert!(rig.seen().is_empty());

    // Switching between two already-opened folders does not reread the first one.
    rig.project(|c| c.tabs[0].chat.cwd = Some("/srv/other".into()));
    assert_eq!(
        rig.seen(),
        [
            "GET /api/git/status?path=%2Fsrv%2Fother&profile=default",
            "GET /api/git/worktrees?path=%2Fsrv%2Fother&profile=default",
        ]
    );
    rig.project(|c| c.tabs[0].chat.cwd = Some("/srv/wings".into()));
    assert!(rig.seen().is_empty());
    assert_eq!(
        rig.strip().repo().and_then(|r| r.branch.as_deref()),
        Some("feat")
    );

    // A second tab whose turn finishes in `/srv/wings` while viewing `/srv/other` invalidates it.
    rig.project(|c| {
        c.tabs[0].chat.cwd = Some("/srv/other".into());
        c.new_tab();
        let bg = c.tabs.len() - 1;
        c.tabs[bg].chat.cwd = Some("/srv/wings".into());
        c.tabs[bg].chat.busy = true;
        c.select_silent(0);
    });
    assert!(rig.seen().is_empty());
    rig.project(|c| {
        let bg = c.tabs.len() - 1;
        c.tabs[bg].chat.busy = false;
    });
    assert!(rig.seen().is_empty());
    rig.project(|c| c.tabs[0].chat.cwd = Some("/srv/wings".into()));
    assert_eq!(rig.seen(), [STATUS]);

    // Reconnect bumps `connection_generation` and reads status once again.
    rig.win
        .update(&mut rig.vcx, |ws, _, cx| {
            ws.live.connection_generation += 1;
            ws.project_client_now(cx);
        })
        .unwrap();
    assert_eq!(rig.seen(), [STATUS]);
}

/// A mouse-up (or an old input's Submit) may arrive after switching chats.
/// Neither a second dialog nor the new chat's draft belongs to that event.
#[gpui::test]
fn an_old_worktree_submit_cannot_use_the_front_dialog(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    let open = |rig: &mut Rig, name: &str| {
        rig.act(StatusAction::NewWorktree { base: None });
        rig.wait();
        rig.win
            .update(&mut rig.vcx, |ws, _, cx| {
                let view = displayed_view_id(ws).unwrap();
                let input = ws.status_card.dialogs[&view].input.clone().unwrap();
                input.update(cx, |i, cx| i.set_text(name, cx));
                view
            })
            .unwrap()
    };
    let first = open(&mut rig, "alpha");
    rig.project(|c| {
        c.new_tab();
        c.chat.cwd = Some("/srv/other".into());
        c.chat.id = "another".into();
    });
    rig.project(|_| {});
    let second = open(&mut rig, "beta");
    assert_ne!(first, second);
    rig.seen();
    rig.win
        .update(&mut rig.vcx, |ws, w, cx| {
            dialogs::accept(ws, first, Some(w), cx);
        })
        .unwrap();
    let seen = rig.seen();
    assert!(!seen.iter().any(|s| s.contains("worktree/add")), "{seen:?}");
    rig.win
        .read_with(&rig.vcx, |ws, _| {
            assert_eq!(displayed_view_id(ws), Some(second))
        })
        .unwrap();
}

#[gpui::test]
fn a_worktree_reply_cannot_take_the_next_chats_draft(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    rig.act(StatusAction::NewWorktree { base: None });
    rig.wait();
    let second = rig
        .win
        .update(&mut rig.vcx, |ws, w, cx| {
            let view = displayed_view_id(ws).unwrap();
            let input = ws.status_card.dialogs[&view].input.clone().unwrap();
            input.update(cx, |i, cx| i.set_text("alpha", cx));
            dialogs::accept(ws, view, Some(w), cx);
            // Deliver the switch before the worker can apply its reply.
            cx.update_global::<Pcg, _>(|g, _| {
                g.0.new_tab();
                g.0.chat.id = "second".into();
                g.0.chat.cwd = Some("/srv/other".into());
            });
            ws.project_client_now(cx);
            put_draft(ws, "second draft".into(), cx);
            displayed_view_id(ws).unwrap()
        })
        .unwrap();
    let seen = rig.seen();
    assert_eq!(
        seen.iter().filter(|s| s.contains("worktree/add")).count(),
        1
    );
    rig.win
        .read_with(&rig.vcx, |ws, cx| {
            assert_eq!(displayed_view_id(ws), Some(second));
            assert_eq!(ws.composer_input.read(cx).text(), "second draft");
        })
        .unwrap();
}
