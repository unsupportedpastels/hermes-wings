use super::*;
use wings_transcript::model::{MessageAttachment, MessageRole, TranscriptMessage};

fn card(cx: &mut TestAppContext, gateway: &Gateway, dir: &Dir) -> (Win, Vcx) {
    let (win, mut vcx) = open_window(cx, gateway, &dir.str());
    act(&win, &mut vcx, |ws, _, cx| {
        ws.workspace
            .sidebar
            .cloud_connections
            .insert(ws.workspace.connection_id.clone());
        ws.workspace.transcript.messages.push(TranscriptMessage {
            id: "delivered".into(),
            role: MessageRole::Assistant,
            content: "Here is the document.".into(),
            attachments: vec![MessageAttachment {
                id: dir.path("notes.md"),
                label: "notes.md".into(),
                badge: Some("file".into()),
                is_image: false,
            }],
            ..Default::default()
        });
        cx.notify();
    });
    (win, vcx)
}

fn click(vcx: &mut Vcx, selector: &'static str) {
    let at = vcx.debug_bounds(selector).expect(selector).center();
    vcx.simulate_click(at, gpui::Modifiers::default());
    vcx.run_until_parked();
}

#[gpui::test]
fn filecard_preview(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    dir.write("notes.md", "# Notes\n");
    let (win, mut vcx) = card(cx, &gateway, &dir);
    click(&mut vcx, "filecard-open");
    act(&win, &mut vcx, |ws, _, _| {
        assert_eq!(
            ws.shell.active_nav,
            wings_shell::model::NavDestination::Chats
        )
    });
    settle(&win, &mut vcx);
    assert!(vcx.debug_bounds("file-preview-markdown").is_some());
    click(&mut vcx, "file-preview-mode-source");
    assert!(vcx.debug_bounds("file-line-0").is_some());
    click(&mut vcx, "filecard-hide");
    assert!(vcx.debug_bounds("file-line-0").is_none());
}

#[gpui::test]
fn filecard_download(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    dir.write("notes.md", "# Notes\n");
    let (win, mut vcx) = card(cx, &gateway, &dir);
    click(&mut vcx, "filecard-download");
    settle(&win, &mut vcx);
    assert!(vcx.did_prompt_for_new_path());
    vcx.simulate_new_path_selection(|_| Some(dir.0.join("copy.md")));
    wait(&win, &mut vcx, "saved", |_| {
        std::fs::read(dir.0.join("copy.md")).is_ok_and(|b| b == b"# Notes\n")
    });
}
#[gpui::test]
fn filecard_projected_media_uses_displayed_view_not_the_other_gateway(cx: &mut TestAppContext) {
    use crate::globals::ProtocolClientGlobal;
    use gpui::BorrowAppContext;
    use wings_protocol::core::{Phase, Tab};
    let (gateway, other, dir) = (Gateway::start(), Gateway::start(), Dir::new());
    let path = dir.path("März #50%.md");
    dir.write("März #50%.md", "# Right machine\n");
    let (win, mut vcx) = open_window(cx, &other, &dir.str());
    act(&win, &mut vcx, |ws, _, cx| {
        let mut conn = gateway.connection();
        conn.profile = wings_protocol::remote_owner::encode("away-files", "work");
        let snapshot = serde_json::json!({
            "session_id":"run", "stored_session_id":"stored",
            "messages":[{"role":"assistant","content":format!("Here:\nMEDIA:{path}")}]
        });
        cx.update_global::<ProtocolClientGlobal, _>(|global, _| {
            let c = &mut global.0;
            c.phase = Phase::Setup;
            c.connect(conn);
            c.phase = Phase::Online;
            let mut tab = Tab::new(77);
            tab.profile = wings_protocol::remote_owner::encode("away-files", "work");
            tab.chat = wings_protocol::core::chat::Chat::snapshot(&snapshot);
            tab.chat.cwd = Some(dir.str());
            c.tabs = vec![tab, Tab::new(78)];
            c.selected = 0;
        });
        ws.project_client_now(cx);
        cx.update_global::<ProtocolClientGlobal, _>(|global, _| global.0.selected = 1);
        ws.secondary
            .upstream()
            .set_connection(Some(other.connection()));
        cx.notify();
    });
    click(&mut vcx, "filecard-open");
    settle(&win, &mut vcx);
    let reads = gateway.seen("/api/fs/read-text");
    assert_eq!(reads.len(), 1);
    let query = &reads[0].query;
    assert_eq!(query["path"], path);
    assert_eq!(query["profile"], "work");
    assert_eq!(query["session_id"], "stored");
    click(&mut vcx, "filecard-download");
    settle(&win, &mut vcx);
    assert!(vcx.did_prompt_for_new_path());
    vcx.simulate_new_path_selection(|_| None::<std::path::PathBuf>);
    assert_eq!(gateway.seen("/api/fs/download")[0].query, *query);
    assert!(other.all().is_empty());
    assert!(vcx.debug_bounds("file-preview-markdown").is_some());
}

fn until(v: &mut Vcx, what: &str, mut ready: impl FnMut(&mut Vcx) -> bool) {
    for _ in 0..1000 {
        v.run_until_parked();
        if ready(v) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    panic!("waiting for {what}");
}

#[gpui::test]
fn filecard_plain_links_local_file_folder_and_missing(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    dir.write("doc/notes.md", "# Local");
    let (win, mut v) = open_window(cx, &gateway, &dir.str());
    for (rel, button, open) in [
        ("doc/notes.md", "filecard-reveal", true),
        ("doc", "filecard-reveal", false),
        ("missing.md", "filecard-unavailable", false),
    ] {
        act(&win, &mut v, |ws, _, cx| {
            let link = dir.path(rel).replace('\\', "/");
            ws.workspace.transcript.messages.clear();
            ws.workspace.transcript.messages.push(TranscriptMessage {
                id: rel.into(),
                role: MessageRole::Assistant,
                content: format!("Here is [the file]({link})."),
                ..Default::default()
            });
            cx.notify();
        });
        until(&mut v, button, |v| v.debug_bounds(button).is_some());
        assert_eq!(v.debug_bounds("filecard-open").is_some(), open);
    }
    click(&mut v, "filecard-unavailable");
    assert!(v.debug_bounds("file-preview").is_none());
    assert!(gateway.all().is_empty());
}

#[gpui::test]
fn filecard_remote_errors_retry_through_panel(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (win, mut v) = card(cx, &gateway, &dir);
    click(&mut v, "filecard-open");
    settle(&win, &mut v);
    for status in [403, 413, 503, 200] {
        gateway.answer(move |req| {
            (req.path == "/api/fs/read-text")
                .then(|| (status, serde_json::json!({"text":"# Recovered"})))
        });
        click(&mut v, "file-preview-retry");
        settle(&win, &mut v);
    }
    assert!(v.debug_bounds("file-preview-markdown").is_some());
    assert_eq!(gateway.seen("/api/fs/read-text").len(), 5);
}

#[gpui::test]
fn filecard_download_requires_confirmation(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    dir.write("notes.md", "# New");
    dir.write("previous.md", "# Old");
    let (win, mut v) = card(cx, &gateway, &dir);
    for answer in [s::COMMON_CANCEL, s::COMMON_REPLACE] {
        click(&mut v, "filecard-download");
        settle(&win, &mut v);
        assert!(v.did_prompt_for_new_path());
        v.simulate_new_path_selection(|_| Some(dir.0.join("previous.md")));
        until(&mut v, "replace", |v| v.has_pending_prompt());
        assert_eq!(std::fs::read(dir.0.join("previous.md")).unwrap(), b"# Old");
        v.simulate_prompt_answer(answer);
        v.run_until_parked();
    }
    until(&mut v, "Saved", |v| {
        v.debug_bounds("filecard-saved").is_some()
    });
    assert_eq!(std::fs::read(dir.0.join("previous.md")).unwrap(), b"# New");
    v.background_executor
        .advance_clock(std::time::Duration::from_secs(2));
    v.run_until_parked();
    assert!(v.debug_bounds("filecard-download").is_some());
}
#[gpui::test]
fn filecard_open_in_a_narrow_window_is_a_sheet(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    dir.write("notes.md", "# Sheet");
    let (win, mut v) = card(cx, &gateway, &dir);
    v.simulate_resize(gpui::size(gpui::px(560.), gpui::px(820.)));
    v.run_until_parked();
    click(&mut v, "filecard-open");
    settle(&win, &mut v);
    assert!(v.debug_bounds("side-sheet").is_some());
    assert!(v.debug_bounds("file-preview-markdown").is_some());
}

#[gpui::test]
fn filecard_keyboard_and_inert_row(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    dir.write("notes.md", "# Keys");
    let (win, mut v) = card(cx, &gateway, &dir);
    click(&mut v, "transcript-file-attachment-card");
    settle(&win, &mut v);
    assert!(gateway.all().is_empty());
    assert!(v.debug_bounds("tool-panel").is_none());
    let focus = |v: &mut Vcx, id: &'static str| {
        let bounds = v.debug_bounds(id).unwrap();
        for _ in 0..96 {
            v.simulate_keystrokes("tab");
            v.run_until_parked();
            if win
                .update(v, |ws, w, _| {
                    w.painted_quads().iter().any(|q| {
                        q.bounds.contains(&bounds.center().scale(w.scale_factor()))
                            && q.border_color == ws.theme.border_strong()
                            && q.border_widths.top.as_f32() > 0.
                    })
                })
                .unwrap()
            {
                return;
            }
        }
        panic!("no keyboard focus on {id}")
    };
    focus(&mut v, "filecard-download");
    v.simulate_keystrokes("space");
    settle(&win, &mut v);
    assert!(v.did_prompt_for_new_path());
    v.simulate_new_path_selection(|_| None::<std::path::PathBuf>);
    v.run_until_parked();
    focus(&mut v, "filecard-open");
    v.simulate_keystrokes("enter");
    settle(&win, &mut v);
    assert!(v.debug_bounds("file-preview-markdown").is_some());
}
#[gpui::test]
fn filecard_gateway_paths_are_not_host_paths(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (win, mut v) = open_window(cx, &gateway, &dir.str());
    gateway.answer(|r| match r.path.as_str() {
        "/api/fs/stat" => Some((200, serde_json::json!({"size":6,"stamp":"1"}))),
        "/api/fs/read-text" => Some((200, serde_json::json!({"text":"# Test"}))),
        _ => None,
    });
    for (url, want) in [
        (r"C:\docs\note.md:22:1", r"C:\docs\note.md".to_owned()),
        (
            "file:///C:/docs/Notiz%20%C3%A4%23%25.md",
            "C:/docs/Notiz ä#%.md".to_owned(),
        ),
        ("file:///srv/report.md#L9", "/srv/report.md".to_owned()),
        ("~/doc.md", "~/doc.md".to_owned()),
        ("#preview/summary.md", dir.path("summary.md")),
        ("#media:%2Fsrv%2Ftest%23%25.md", "/srv/test#%.md".to_owned()),
    ] {
        act(&win, &mut v, |ws, _, cx| {
            ws.workspace
                .sidebar
                .cloud_connections
                .insert(ws.workspace.connection_id.clone());
            ws.workspace.transcript.messages.clear();
            ws.workspace.transcript.messages.push(TranscriptMessage {
                id: url.to_owned(),
                role: MessageRole::Assistant,
                content: format!("[doc]({url})"),
                ..Default::default()
            });
            cx.notify();
        });
        gateway.forget();
        click(&mut v, "filecard-open");
        settle(&win, &mut v);
        let reads = gateway.seen("/api/fs/read-text");
        assert_eq!(reads.len(), 1, "{url}");
        assert_eq!(reads[0].query["path"], want);
        assert_eq!(reads[0].query["session_id"], "s1");
        click(&mut v, "filecard-hide");
    }
}

#[gpui::test]
fn filecard_pending_read_does_not_follow_a_chat_switch(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (win, mut v) = card(cx, &gateway, &dir);
    let (tx, rx) = std::sync::mpsc::channel();
    let gate = std::sync::Mutex::new(rx);
    gateway.answer(move |r| {
        if r.path != "/api/fs/read-text" {
            return None;
        }
        let _ = gate
            .lock()
            .unwrap()
            .recv_timeout(std::time::Duration::from_secs(5));
        Some((200, serde_json::json!({"text":"# Old"})))
    });
    click(&mut v, "filecard-open");
    until(&mut v, "request", |_| {
        !gateway.seen("/api/fs/read-text").is_empty()
    });
    assert!(v.debug_bounds("filecard-opening").is_some());
    act(&win, &mut v, |ws, _, cx| {
        ws.workspace.active_session_id = Some("s2".into());
        cx.notify();
    });
    tx.send(()).unwrap();
    settle(&win, &mut v);
    assert!(v.debug_bounds("file-preview-markdown").is_none());
    assert!(v.debug_bounds("filecard-open").is_some());
}

#[test]
fn filecard_save_replaces_only_when_told_and_makes_a_missing_file() {
    let dir = Dir::new();
    let bytes = |text: &str| std::sync::Arc::new(text.as_bytes().to_vec());
    let (path, write) = (dir.0.join("a.md"), super::super::card::save::write);
    write(path.clone(), bytes("longer first"), true).expect("made");
    let refused = write(path.clone(), bytes("other"), false).unwrap_err();
    assert_eq!(refused.kind(), std::io::ErrorKind::AlreadyExists);
    assert_eq!(std::fs::read(&path).unwrap(), b"longer first");
    write(path.clone(), bytes("second"), true).expect("replaced");
    assert_eq!(std::fs::read(&path).unwrap(), b"second");
}

#[test]
fn filecard_reveal_uses_the_separators_of_the_system() {
    let (path, want) = if cfg!(windows) {
        ("C:/work/out\\a.md", "C:\\work\\out\\a.md")
    } else {
        ("/work/out/a.md", "/work/out/a.md")
    };
    assert_eq!(super::super::shell_path(path).to_str(), Some(want));
}
