use super::super::test_gateway::{Dir, Gateway, open_window, settle};
use super::*;
use gpui::{Modifiers, TestAppContext, VisualTestContext, WindowHandle};
use wings_transcript::model::{MessageRole, ToolCallItem, ToolCallStatus, TranscriptMessage};

type Win = WindowHandle<Ws>;
type Vcx = VisualTestContext;

fn card(win: &Win, vcx: &mut Vcx, edits: &[(&str, &str)]) {
    win.update(vcx, |ws, _, cx| {
        let tools = edits
            .iter()
            .enumerate()
            .map(|(i, (path, diff))| ToolCallItem {
                id: format!("edit-{i}"),
                name: "write_file".into(),
                status: ToolCallStatus::Done,
                args_json: Some(serde_json::json!({"path":path}).to_string()),
                inline_diff: (!diff.is_empty()).then(|| (*diff).into()),
                result_json: diff.is_empty().then(|| {
                    serde_json::json!({"bytes_written":9,"resolved_path":path}).to_string()
                }),
                ..ToolCallItem::default()
            })
            .collect();
        let mut messages = vec![TranscriptMessage {
            id: "reply".into(),
            role: MessageRole::Assistant,
            content: "Wrote the files.".into(),
            tool_calls: tools,
            ..TranscriptMessage::default()
        }];
        crate::content_cards_glue::add_cards(&mut messages, false);
        ws.workspace.transcript.messages = messages.into();
        ws.workspace.transcript.can_review = true;
        cx.notify();
    })
    .unwrap();
    vcx.run_until_parked();
}

fn click(vcx: &mut Vcx, selector: &'static str) {
    let at = vcx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("missing {selector}"))
        .center();
    vcx.simulate_click(at, Modifiers::default());
    vcx.run_until_parked();
}

#[gpui::test]
fn changed_row_opens_the_external_file_not_a_local_namesake(cx: &mut TestAppContext) {
    let (gateway, chat, outside) = (Gateway::start(), Dir::new(), Dir::new());
    chat.commit_all();
    chat.write("threat_model.md", "wrong file");
    outside.write("threat_model.md", "# Report\n");
    outside.write("build_briefs.py", "print(1)\n");
    let path = outside.path("threat_model.md");
    let (win, mut vcx) = open_window(cx, &gateway, &chat.str());
    card(
        &win,
        &mut vcx,
        &[(&path, ""), (&outside.path("build_briefs.py"), "New file")],
    );
    click(&mut vcx, "changed-file-0");
    settle(&win, &mut vcx);
    assert_eq!(
        win.update(&mut vcx, |ws, _, _| state(ws).front()).unwrap(),
        Some(Tool::Files)
    );
    assert!(vcx.debug_bounds("file-preview").is_some());
    assert!(gateway.seen("/api/git/review/diff").is_empty());
    assert!(
        gateway
            .seen("/api/fs/read-text")
            .iter()
            .any(|r| r.query["path"] == path)
    );
}
const CAPTURE: &str =
    "┊ review diff\na/name → b/name\n\x1b[36m@@ -1 +1 @@\x1b[0m\n-old\n\x1b[32m+captured\x1b[0m";

fn selected(win: &Win, vcx: &mut Vcx) -> (Option<String>, DiffScope, String, Vec<String>) {
    win.update(vcx, |ws, _, _| {
        let panel = state(ws);
        let review = &panel.review;
        let selected = review.selected.as_ref().expect("selected");
        let lines = selected.lines.as_ref().expect("loaded");
        (
            review.repo.clone().flatten(),
            panel.review_scope(),
            selected.change.path.clone(),
            lines.iter().map(|l| l.text.clone()).collect(),
        )
    })
    .unwrap()
}

#[gpui::test]
fn review_button_keeps_the_turn_across_two_repositories_and_a_capture(cx: &mut TestAppContext) {
    let (gateway, chat, other, outside) = (Gateway::start(), Dir::new(), Dir::new(), Dir::new());
    for dir in [&chat, &other] {
        dir.commit_all();
    }
    chat.write("same.txt", "in chat\n");
    other.write("same.txt", "outside\n");
    let (win, mut vcx) = open_window(cx, &gateway, &chat.str());
    let a = outside.path("report.md");
    card(
        &win,
        &mut vcx,
        &[
            (&a, CAPTURE),
            (&other.path("same.txt"), CAPTURE),
            ("same.txt", CAPTURE),
            (&a, "--- a/x\n+++ b/x\n@@ -1 +1 @@\n-captured\n+second"),
        ],
    );
    click(&mut vcx, "changed-review");
    settle(&win, &mut vcx);
    assert_eq!(
        gateway.seen("/api/git/review/list")[0].query["path"],
        other.str()
    );
    for key in ["turn-file-0", "turn-file-1", "turn-file-2"] {
        assert!(vcx.debug_bounds(key).is_some());
    }
    click(&mut vcx, "turn-file-1");
    settle(&win, &mut vcx);
    let (repo, scope, path, lines) = selected(&win, &mut vcx);
    assert_eq!(
        (repo, scope, path),
        (Some(other.str()), DiffScope::Uncommitted, "same.txt".into())
    );
    assert!(lines.iter().any(|s| s == "outside"));
    assert!(vcx.debug_bounds("review-diff-lines").is_some());
    click(&mut vcx, "review-diff-stage");
    settle(&win, &mut vcx);
    let writes = gateway.seen("/api/git/review/stage");
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].body["path"], other.str());
    assert_eq!(writes[0].body["file"], "same.txt");
    for request in gateway
        .all()
        .into_iter()
        .filter(|r| r.path.starts_with("/api/fs/") || r.path.starts_with("/api/git/"))
    {
        assert_eq!(
            request.query.get("profile").map(String::as_str),
            Some("default"),
            "{}",
            request.path
        );
    }
    assert!(
        other
            .git(&["diff", "--cached", "--name-only"])
            .contains("same.txt")
    );
    assert!(chat.git(&["diff", "--cached", "--name-only"]).is_empty());
    click(&mut vcx, "turn-file-2");
    settle(&win, &mut vcx);
    assert_eq!(selected(&win, &mut vcx).0, Some(chat.str()));
    win.update(&mut vcx, |ws, w, cx| {
        ask_revert(ws, Some("same.txt".into()), w, cx)
    })
    .unwrap();
    // A new open supersedes an outstanding confirmation.
    win.update(&mut vcx, |ws, w, cx| open_at(ws, Some(a.clone()), w, cx))
        .unwrap();
    settle(&win, &mut vcx);
    let (repo, _, path, lines) = selected(&win, &mut vcx);
    assert_eq!(repo, None);
    assert_eq!(path, a);
    assert_eq!(
        lines,
        [
            "@@ -1 +1 @@",
            "old",
            "captured",
            "@@ -1 +1 @@",
            "captured",
            "second"
        ]
    );
    gateway.forget();
    win.update(&mut vcx, |ws, _, cx| {
        confirm::answer(ws, true, cx);
        mutate(ws, Mutation::Stage, None, cx);
        mutate(ws, Mutation::Revert, None, cx);
        ship::commit(ws, true, cx);
    })
    .unwrap();
    settle(&win, &mut vcx);
    assert!(gateway.all().iter().all(|r| r.method != "POST"));
    for key in [
        "review-stage-all",
        "review-revert-all",
        "review-diff-stage",
        "review-ship",
        "review-message",
    ] {
        assert!(vcx.debug_bounds(key).is_none(), "{key}");
    }
    assert!(vcx.debug_bounds("review-diff-lines").is_some());
    win.update(&mut vcx, |ws, w, cx| {
        toggle(ws, w, cx);
        toggle(ws, w, cx);
    })
    .unwrap();
    settle(&win, &mut vcx);
    assert_eq!(
        gateway.seen("/api/git/review/list")[0].query["path"],
        chat.str()
    );
}

#[gpui::test]
fn committed_files_try_turn_then_branch_before_capture(cx: &mut TestAppContext) {
    use super::super::test_gateway::git;
    use serde_json::json;
    let (gateway, dir) = (Gateway::start(), Dir::new());
    dir.write("sub/über uns.txt", "old\n");
    dir.commit_all();
    dir.git(&["checkout", "-qb", "topic"]);
    let (win, mut vcx) = open_window(cx, &gateway, &dir.path("sub"));
    win.update(&mut vcx, |ws, _, cx| {
        use gpui::BorrowAppContext;
        cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
            let chat = &mut g.0.tabs[0].chat;
            chat.stored = "s1".into();
            chat.cwd = Some(dir.path("sub"));
            chat.busy = true;
        });
        watch_turns(ws, cx);
    })
    .unwrap();
    super::super::test_gateway::wait(&win, &mut vcx, "turn start", |ws| {
        !state(ws).turns.bases.iter().all(|b| b.sha.is_none())
    });
    dir.write("sub/über uns.txt", "committed\n");
    dir.git(&["commit", "-qam", "turn"]);
    dir.write("über uns.txt", "wrong\n");
    // The general panel fixture lists only the working tree and last turn.
    let root = dir.0.clone();
    gateway.answer(move |r| {
        if r.path == "/api/fs/stat" {
            let path = std::fs::canonicalize(&r.query["path"]).ok()?;
            let path = path.to_str()?.trim_start_matches(r"\\?\");
            return Some((200, json!({"path":path,"stamp":"seen"})));
        }
        let scope = r.query.get("scope")?;
        let base = match scope.as_str() {
            "lastTurn" => r.query.get("base")?.as_str(),
            "branch" => "main...HEAD",
            _ => return None,
        };
        if r.path == "/api/git/review/list" {
            let raw = git(&root, &["diff", "--name-only", "-z", base]);
            let files: Vec<_> = raw
                .split_terminator('\0')
                .map(|p| json!({"path":p}))
                .collect();
            return Some((200, json!({"files":files})));
        }
        if r.path == "/api/git/review/diff" {
            let diff = git(&root, &["diff", base, "--", &r.query["file"]]);
            return Some((200, json!({"diff":diff})));
        }
        None
    });
    card(&win, &mut vcx, &[("../sub/über uns.txt", CAPTURE)]);
    for expected in [DiffScope::LastTurn, DiffScope::Branch] {
        gateway.forget();
        click(&mut vcx, "changed-file-0");
        settle(&win, &mut vcx);
        let (repo, scope, path, lines) = selected(&win, &mut vcx);
        assert_eq!(repo, Some(dir.str()));
        assert_eq!(scope, expected);
        assert_eq!(path, "sub/über uns.txt");
        assert!(lines.iter().any(|s| s == "committed"));
        let scopes: Vec<_> = gateway
            .seen("/api/git/review/list")
            .iter()
            .map(|r| r.query["scope"].clone())
            .collect();
        assert_eq!(scopes, ["uncommitted", expected.key()]);
        assert!(vcx.debug_bounds("review-ship").is_none());
        win.update(&mut vcx, |ws, _, _| state(ws).turns.bases.clear())
            .unwrap();
    }
}
#[gpui::test]
fn later_click_or_panel_change_wins_while_the_first_probe_is_held(cx: &mut TestAppContext) {
    use std::sync::{Mutex, mpsc};
    let (gateway, chat, outside) = (Gateway::start(), Dir::new(), Dir::new());
    chat.commit_all();
    chat.write("second.txt", "winner\n");
    outside.write("first.txt", "stale\n");
    let first = outside.path("first.txt");
    let (win, mut vcx) = open_window(cx, &gateway, &chat.str());
    card(
        &win,
        &mut vcx,
        &[(&first, "New file"), ("second.txt", CAPTURE)],
    );
    for change in ["second", "closed", "chat"] {
        let (send, recv) = mpsc::channel();
        let recv = Mutex::new(recv);
        let first = first.clone();
        gateway.forget();
        gateway.answer(move |r| {
            if r.path == "/api/fs/git-root" && r.query["path"] == first {
                let _ = recv.lock().unwrap().recv_timeout(Duration::from_secs(15));
            }
            None
        });
        click(&mut vcx, "changed-file-0");
        super::super::test_gateway::wait(&win, &mut vcx, "pending root", |_| {
            !gateway.seen("/api/fs/git-root").is_empty()
        });
        match change {
            "second" => click(&mut vcx, "changed-file-1"),
            "closed" => win.update(&mut vcx, toggle).unwrap(),
            _ => win
                .update(&mut vcx, |ws, w, cx| {
                    ws.workspace.active_session_id = Some("s2".into());
                    super::super::sync(ws, w, cx);
                })
                .unwrap(),
        }
        send.send(()).unwrap();
        settle(&win, &mut vcx);
        assert!(gateway.seen("/api/fs/read-text").is_empty());
        if change == "second" {
            assert_eq!(selected(&win, &mut vcx).2, "second.txt");
        } else {
            assert!(
                win.update(&mut vcx, |ws, _, _| state(ws).review.turn.is_none())
                    .unwrap()
            );
        }
    }
}

#[gpui::test]
fn missing_file_is_explained_and_device_edits_never_probe_the_chat_machine(
    cx: &mut TestAppContext,
) {
    let (gateway, chat) = (Gateway::start(), Dir::new());
    let (win, mut vcx) = open_window(cx, &gateway, &chat.str());
    card(&win, &mut vcx, &[("gone.md", "New file")]);
    click(&mut vcx, "changed-file-0");
    settle(&win, &mut vcx);
    assert_eq!(
        win.update(&mut vcx, |ws, _, _| state(ws)
            .files
            .preview_summary_for_test())
            .unwrap(),
        format!("held:{}:{}", s::PREVIEW_MISSING_TITLE, chat.path("gone.md"))
    );
    assert!(vcx.debug_bounds("file-preview").is_some());
    card(&win, &mut vcx, &[("another.txt", CAPTURE)]);
    win.update(&mut vcx, |ws, _, cx| {
        let mut rows = ws.workspace.transcript.messages.to_vec();
        rows[0].tool_calls[0].local_device = true;
        ws.workspace.transcript.messages = rows.into();
        cx.notify();
    })
    .unwrap();
    vcx.run_until_parked();
    gateway.forget();
    click(&mut vcx, "changed-file-0");
    settle(&win, &mut vcx);
    assert_eq!(selected(&win, &mut vcx).0, None);
    assert!(
        gateway
            .all()
            .iter()
            .all(|r| !r.path.starts_with("/api/fs/") && !r.path.starts_with("/api/git/"))
    );
}

#[cfg(unix)]
#[gpui::test]
fn linked_directory_is_resolved_before_parent_segments(cx: &mut TestAppContext) {
    use std::os::unix::fs::symlink;
    let (gateway, chat, other) = (Gateway::start(), Dir::new(), Dir::new());
    chat.commit_all();
    other.commit_all();
    chat.write("doc.md", "wrong\n");
    other.write("doc.md", "target\n");
    other.write("folder/placeholder", "");
    symlink(other.path("folder"), chat.path("link")).unwrap();
    gateway.answer(|r| {
        if r.path != "/api/fs/stat" {
            return None;
        }
        let path = std::fs::canonicalize(&r.query["path"]).ok()?;
        Some((
            200,
            serde_json::json!({"path":path,"size":7,"stamp":"seen"}),
        ))
    });
    let (win, mut vcx) = open_window(cx, &gateway, &chat.str());
    card(&win, &mut vcx, &[("link/../doc.md", CAPTURE)]);
    click(&mut vcx, "changed-file-0");
    settle(&win, &mut vcx);
    assert_eq!(selected(&win, &mut vcx).0, Some(other.str()));
    assert_eq!(
        gateway.seen("/api/git/review/diff")[0].query["file"],
        other.path("doc.md")
    );
}

/// Answers as the gateway does, which resolves every path it is given.
#[cfg(unix)]
fn resolve_links(gateway: &Gateway) {
    gateway.answer(|r| {
        let mut at = std::path::Path::new(r.query.get("path")?);
        let mut tail = Vec::new();
        let real = loop {
            if let Ok(real) = at.canonicalize() {
                break real;
            }
            tail.push(at.file_name()?);
            at = at.parent()?;
        };
        let real = tail.iter().rev().fold(real, |dir, name| dir.join(name));
        let mut same = r.clone();
        same.query.insert("path".into(), real.to_str()?.to_owned());
        r.path
            .starts_with("/api/fs/")
            .then(|| super::super::test_gateway::route(&same))
    });
}

/// A linked folder differs from its real name as a short Windows name differs from the long one.
#[cfg(unix)]
#[gpui::test]
fn files_of_a_folder_with_a_second_name_are_found_even_when_deleted(cx: &mut TestAppContext) {
    let (gateway, dir, place) = (Gateway::start(), Dir::new(), Dir::new());
    dir.write("sub/kept.txt", "old\n");
    dir.write("sub/deep/gone.txt", "old\n");
    // A namesake one folder up must not be taken for the file in the linked folder.
    dir.write("deep/gone.txt", "old\n");
    dir.commit_all();
    dir.write("sub/kept.txt", "new\n");
    for folder in ["sub/deep", "deep"] {
        std::fs::remove_dir_all(dir.path(folder)).unwrap();
    }
    let short = place.path("SHORT~1");
    std::os::unix::fs::symlink(dir.path("sub"), &short).unwrap();
    resolve_links(&gateway);
    let (win, mut vcx) = open_window(cx, &gateway, &short);
    let gone = format!("{short}/deep/gone.txt");
    card(&win, &mut vcx, &[("kept.txt", CAPTURE), (&gone, CAPTURE)]);
    for (row, file) in [
        ("changed-file-0", "sub/kept.txt"),
        ("changed-file-1", "sub/deep/gone.txt"),
    ] {
        click(&mut vcx, row);
        settle(&win, &mut vcx);
        let (repo, scope, path, lines) = selected(&win, &mut vcx);
        assert_eq!((repo, path.as_str()), (Some(dir.str()), file));
        assert_eq!(scope, DiffScope::Uncommitted);
        assert!(!lines.iter().any(|l| l == "captured"), "{lines:?}");
    }
}

#[test]
fn gateway_spelling_controls_drive_letters_and_case_not_the_viewer_os() {
    use serde_json::json;
    for (cwd, raw, root, file) in [
        (r"C:\Work\sub", r"..\ÜBER uns.md", r"C:\Work", "über uns.md"),
        (
            "/Volumes/work/sub",
            "../ÜBER uns.md",
            "/Volumes/work",
            "über uns.md",
        ),
    ] {
        let gateway = Gateway::start();
        let input = turn_paths::absolute(cwd, raw).unwrap();
        gateway.answer(move |r| match r.path.as_str() {
            "/api/fs/stat" => Some((200, json!({"path":r.query["path"],"stamp":"same file"}))),
            "/api/fs/git-root" => Some((200, json!({"root":root}))),
            "/api/fs/list" => Some((200, json!({"entries":[]}))),
            _ => None,
        });
        let t = gateway.target();
        let target = turn_paths::Target::resolve(&t, &input);
        let change = Change {
            path: file.into(),
            added: 1,
            removed: 0,
            status: 'M',
            staged: false,
        };
        assert_eq!(
            target.matches(&t, std::slice::from_ref(&change)),
            Some(&change)
        );
        assert!(gateway.all().iter().all(|r| r.query["profile"] == "work"));
        gateway.answer(|r| match r.path.as_str() {
            "/api/fs/stat" => Some((200, json!({"path":r.query["path"],"stamp":"distinct file"}))),
            "/api/fs/list" => Some((200, json!({"entries":[]}))),
            _ => None,
        });
        assert_eq!(target.matches(&t, &[change]), None);
    }
}
