use std::path::PathBuf;

use wings_protocol::http_proxy::MAX_UPLOAD_FILE_BYTES;

use super::super::drop::{drop_paths, quote};
use super::*;

fn drop_on(win: &Win, vcx: &mut Vcx, paths: &[PathBuf]) {
    act(win, vcx, |ws, w, cx| drop_paths(ws, paths, w, cx));
    vcx.run_until_parked();
}

/// Makes the terminal's machine another one.
fn move_away(win: &Win, vcx: &mut Vcx) {
    act(win, vcx, |ws, _, _| {
        let id = ws.workspace.connection_id.clone();
        ws.workspace.sidebar.cloud_connections.insert(id);
    });
}

fn toasts(win: &Win, vcx: &mut Vcx) -> Vec<(String, String)> {
    act(win, vcx, |ws, _, _| {
        let all = ws.shell.toasts.iter();
        all.map(|t| (t.title.to_string(), t.message.clone().unwrap_or_default()))
            .collect()
    })
}

#[test]
fn names_are_quoted_for_the_shell_that_reads_them() {
    let ok = |path: &str, shell: &str, want: &str| {
        assert_eq!(quote(path, shell).as_deref(), Some(want), "{shell}: {path}");
    };
    ok("/a b/$(x)", "/bin/bash", "'/a b/$(x)'");
    ok("/it's", "-zsh", r"'/it'\''s'");
    ok(r"/it's\", "fish", r"'/it\'s\\'");
    ok(r"/a!'\", "tcsh", r"'/a\!'\'''\\''");
    ok(r"C:\it's’", r"C:\x\PWSH.exe", r"'C:\it''s’’'");
    ok(r"C:\%PATH% a", "cmd.exe", r#""C:\"^%"PATH"^%" a""#);
    ok("/plain/a-b.txt", "nu", "/plain/a-b.txt");
    for (path, shell) in [
        ("C:\\a!b", "cmd.exe"),
        ("/a b", "nu"),
        ("-rf", "xonsh"),
        ("~x", "elvish"),
        ("/a\nrm", "bash"),
        ("/a\r", "pwsh"),
        ("/a\u{15}", "zsh"),
        ("/a\u{85}", "fish"),
        ("", "bash"),
    ] {
        assert_eq!(quote(path, shell), None, "{shell}: {path:?}");
    }
}

#[gpui::test]
fn a_file_for_another_machine_is_uploaded_and_its_path_there_is_typed(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    dir.write("my notes.txt", "hello");
    gateway.answer(|req| {
        let stored = json!({ "ok": true, "path": "/srv/up loads/it's.txt" });
        (req.path == "/api/chat/file-upload").then_some((200, stored))
    });
    let (win, mut vcx) = terminal_window(cx, &gateway, &dir);
    move_away(&win, &mut vcx);
    drop_on(&win, &mut vcx, &[dir.0.join("my notes.txt")]);
    let want = r"'/srv/up loads/it'\''s.txt' ";
    until(&win, &mut vcx, "the path", |_, _| {
        gateway.host().typed() == want.as_bytes()
    });
    let sent = gateway.seen("/api/chat/file-upload");
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].query["profile"], "default");
    let body = String::from_utf8_lossy(&sent[0].raw).into_owned();
    assert!(body.contains("filename=\"my notes.txt\"") && body.contains("\r\n\r\nhello\r\n"));
    // This computer's path stays here.
    assert!(!body.contains(&dir.str()));
}

#[gpui::test]
fn a_file_on_this_computer_is_typed_as_it_is(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (win, mut vcx) = terminal_window(cx, &gateway, &dir);
    drop_on(
        &win,
        &mut vcx,
        &[PathBuf::from("/x y"), PathBuf::from("/z")],
    );
    until(&win, &mut vcx, "the paths", |_, _| {
        gateway.host().typed() == b"'/x y' '/z' "
    });
    assert!(gateway.seen("/api/chat/file-upload").is_empty());
}

#[gpui::test]
fn the_tab_decides_where_a_file_goes_not_the_chat(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    dir.write("a.txt", "a");
    gateway.answer(|req| {
        (req.path == "/api/chat/file-upload").then_some((200, json!({ "path": "/srv/a.txt" })))
    });
    let (win, mut vcx) = terminal_window(cx, &gateway, &dir);
    move_away(&win, &mut vcx);
    // The chat moves to this computer; the terminal stays on the other machine.
    act(&win, &mut vcx, |ws, _, _| {
        ws.workspace.connection_id = "here".into()
    });
    drop_on(&win, &mut vcx, &[dir.0.join("a.txt")]);
    until(&win, &mut vcx, "the stored path", |_, _| {
        gateway.host().typed() == b"'/srv/a.txt' "
    });
}

#[gpui::test]
fn files_that_cannot_be_uploaded_are_named_and_the_rest_is_typed(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    dir.write("good.txt", "g");
    dir.write("bad.txt", "b");
    dir.write("evil.txt", "e");
    let huge = std::fs::File::create(dir.0.join("huge.bin")).expect("file");
    huge.set_len(MAX_UPLOAD_FILE_BYTES as u64 + 1)
        .expect("size");
    std::fs::create_dir(dir.0.join("folder")).expect("folder");
    gateway.answer(|req| {
        if req.path != "/api/chat/file-upload" {
            return None;
        }
        let body = String::from_utf8_lossy(&req.raw).into_owned();
        Some(if body.contains("bad.txt") {
            (507, json!({ "detail": "disk full" }))
        } else if body.contains("evil.txt") {
            (200, json!({ "path": "/srv/x\nrm -rf ~\r" }))
        } else {
            (200, json!({ "path": "/srv/good.txt" }))
        })
    });
    let (win, mut vcx) = terminal_window(cx, &gateway, &dir);
    move_away(&win, &mut vcx);
    let names = ["bad.txt", "huge.bin", "folder", "evil.txt", "good.txt"];
    drop_on(&win, &mut vcx, &names.map(|n| dir.0.join(n)));
    until(&win, &mut vcx, "the good path", |_, _| {
        gateway.host().typed() == b"'/srv/good.txt' "
    });
    assert_eq!(gateway.seen("/api/chat/file-upload").len(), 3);
    let said = toasts(&win, &mut vcx);
    let has = |title: &str, body: &str| {
        let found = said.iter().any(|(t, b)| t == title && b.contains(body));
        assert!(found, "{title} / {body} in {said:?}");
    };
    has("Could not upload bad.txt", "Disk full");
    has("Could not upload folder", "");
    has("Too large to upload", "16 MiB. Not uploaded: huge.bin");
    has("Not typed into the terminal", r"/srv/x\x0arm -rf ~\x0d");
}

#[gpui::test]
fn a_terminal_opens_on_the_machine_picked_from_the_list(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (win, mut vcx) = terminal_window(cx, &gateway, &dir);
    assert!(
        vcx.debug_bounds("terminal-new-on").is_none(),
        "only one machine"
    );
    act(&win, &mut vcx, |ws, _, cx| {
        ws.workspace.sidebar.fleet_groups = vec![wings_sidebar::state::FleetMachineGroup {
            connection_id: "far".into(),
            label: "Far away".into(),
            ..Default::default()
        }];
        cx.notify();
    });
    let click = |vcx: &mut Vcx, what: &'static str, button| {
        let at = vcx.debug_bounds(what).expect(what).center();
        vcx.simulate_mouse_down(at, button, Modifiers::default());
        vcx.simulate_mouse_up(at, button, Modifiers::default());
        vcx.run_until_parked();
    };
    click(&mut vcx, "terminal-new", MouseButton::Right);
    assert!(vcx.debug_bounds("terminal-machine-1").is_some());
    vcx.simulate_click(point(px(2.0), px(300.0)), Modifiers::default());
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("terminal-machine-1").is_none());
    click(&mut vcx, "terminal-new-on", MouseButton::Left);
    click(&mut vcx, "terminal-machine-0", MouseButton::Left);
    until(&win, &mut vcx, "a second shell", |ws, cx| {
        count(ws) == 2 && is_open(ws, cx)
    });
    // A machine that is gone says so and opens nothing.
    click(&mut vcx, "terminal-new-on", MouseButton::Left);
    click(&mut vcx, "terminal-machine-1", MouseButton::Left);
    assert_eq!(act(&win, &mut vcx, |ws, _, _| count(ws)), 2);
    assert_eq!(toasts(&win, &mut vcx).len(), 1);
}
