use std::sync::Arc;
use std::sync::atomic::AtomicUsize;

use gpui::Modifiers;

use super::super::edit::{self, Leave};
use super::picking::preview_window;
use super::*;

const FILE: &str = "src/a b.rs";

/// Whether the workspace is on this computer or on another machine.
#[derive(Clone, Copy, PartialEq)]
enum Place {
    Here,
    There,
}

fn editor_window(
    cx: &mut TestAppContext,
    gateway: &Gateway,
    dir: &Dir,
    text: &str,
    place: Place,
) -> (Win, Vcx) {
    let (win, mut vcx) = preview_window(cx, gateway, dir, text);
    if place == Place::There {
        act(&win, &mut vcx, |ws, _, _| {
            let id = ws.workspace.connection_id.clone();
            ws.workspace.sidebar.cloud_connections.insert(id);
            assert!(!is_local(ws));
        });
    }
    vcx.simulate_keystrokes("e");
    (win, vcx)
}

fn main_key(key: &str) -> String {
    let main = if cfg!(target_os = "macos") {
        "cmd"
    } else {
        "ctrl"
    };
    format!("{main}-{key}")
}

fn save(win: &Win, vcx: &mut Vcx) {
    vcx.simulate_keystrokes(&main_key("s"));
    saved(win, vcx);
}

fn saved(win: &Win, vcx: &mut Vcx) {
    wait(win, vcx, "the save", |ws| {
        let shown = state(ws).files.preview.as_ref().expect("preview");
        shown.edit.as_ref().is_none_or(|e| !e.saving)
    });
    settle(win, vcx);
    vcx.run_until_parked();
}

fn click(vcx: &mut Vcx, what: &'static str) {
    let at = vcx.debug_bounds(what).expect(what).center();
    vcx.simulate_click(at, Modifiers::default());
    vcx.run_until_parked();
}

fn on_disk(dir: &Dir) -> String {
    let raw = std::fs::read(dir.0.join(FILE)).expect("file");
    String::from_utf8(raw).expect("text")
}

fn typed(win: &Win, vcx: &mut Vcx) -> Option<String> {
    act(win, vcx, |ws, _, cx| {
        let shown = state(ws).files.preview.as_ref()?;
        Some(shown.edit.as_ref()?.editor.read(cx).text())
    })
}

fn has(vcx: &mut Vcx, what: &'static str) -> bool {
    vcx.run_until_parked();
    vcx.debug_bounds(what).is_some()
}

#[gpui::test]
fn second_editor_can_veto_restart_without_losing_either_edit(cx: &mut TestAppContext) {
    let gateway = Gateway::start();
    let dirs = [Dir::new(), Dir::new()];
    let mut windows = Vec::new();
    for (dir, text) in dirs.iter().zip(["first", "second"]) {
        let (win, mut vcx) = editor_window(cx, &gateway, dir, text, Place::Here);
        vcx.simulate_keystrokes("end");
        vcx.simulate_input(" unsaved");
        assert!(has(&mut vcx, "file-edit-dirty"));
        windows.push((win, vcx, format!("{text} unsaved")));
    }
    cx.update(crate::self_update::try_test_restart);
    for answer in ["Restart to update", "Cancel"] {
        cx.run_until_parked();
        let (_, detail) = cx.pending_prompt().expect("a warning in each window");
        assert!(detail.contains("a b.rs"));
        cx.simulate_prompt_answer(answer);
    }
    cx.run_until_parked();
    assert!(!cx.has_pending_prompt());
    assert_eq!(cx.update(|cx| cx.windows().len()), 2);
    for (win, mut vcx, expected) in windows {
        assert_eq!(typed(&win, &mut vcx), Some(expected));
        assert!(has(&mut vcx, "file-edit-dirty"));
        win.update(&mut vcx, |_, w, _| w.remove_window()).unwrap();
    }
}

#[gpui::test]
fn a_file_is_edited_and_saved_here_and_on_another_machine(cx: &mut TestAppContext) {
    for place in [Place::Here, Place::There] {
        let (gateway, dir) = (Gateway::start(), Dir::new());
        let text = "\u{feff}one\r\n\ttwo\nthree";
        let (win, mut vcx) = editor_window(cx, &gateway, &dir, text, place);
        assert!(!has(&mut vcx, "file-edit-dirty"));
        vcx.simulate_keystrokes("end");
        vcx.simulate_input(" e/é");
        assert!(has(&mut vcx, "file-edit-dirty") && has(&mut vcx, "tool-tab-unsaved"));
        save(&win, &mut vcx);
        // Every byte the user did not touch is as it was.
        assert_eq!(on_disk(&dir), "\u{feff}one e/é\r\n\ttwo\nthree");
        assert_eq!(typed(&win, &mut vcx), None, "back in the preview");
        assert!(!has(&mut vcx, "tool-tab-unsaved"));
        let through_gateway = gateway.seen("/api/fs/write-text").len();
        assert_eq!(through_gateway, usize::from(place == Place::There));
    }
}

#[gpui::test]
fn an_agents_work_is_never_written_over_unasked(cx: &mut TestAppContext) {
    for place in [Place::Here, Place::There] {
        let (gateway, dir) = (Gateway::start(), Dir::new());
        let (win, mut vcx) = editor_window(cx, &gateway, &dir, "seen\n", place);
        vcx.simulate_input("mine ");
        dir.write(FILE, "the agent's\n");
        save(&win, &mut vcx);
        assert_eq!(on_disk(&dir), "the agent's\n");
        assert_eq!(typed(&win, &mut vcx).as_deref(), Some("mine seen\n"));
        assert!(has(&mut vcx, "file-edit-conflict"));
        // Saving again does not wear the question down.
        save(&win, &mut vcx);
        assert_eq!(on_disk(&dir), "the agent's\n");

        // The agent writes once more before the user agrees: that text was never shown to them.
        dir.write(FILE, "the agent's second\n");
        click(&mut vcx, "file-edit-overwrite");
        saved(&win, &mut vcx);
        assert_eq!(on_disk(&dir), "the agent's second\n");
        assert!(has(&mut vcx, "file-edit-conflict"));
        click(&mut vcx, "file-edit-overwrite");
        saved(&win, &mut vcx);
        assert_eq!(on_disk(&dir), "mine seen\n");
        assert_eq!(typed(&win, &mut vcx), None);
    }
}

#[gpui::test]
fn a_change_on_disk_shows_while_editing_and_can_be_taken(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (win, mut vcx) = editor_window(cx, &gateway, &dir, "one\n", Place::Here);
    // Nothing typed: the editor follows the file.
    dir.write(FILE, "two two\n");
    act(&win, &mut vcx, |ws, _, cx| refresh(ws, cx));
    settle(&win, &mut vcx);
    assert_eq!(typed(&win, &mut vcx).as_deref(), Some("two two\n"));
    assert!(!has(&mut vcx, "file-edit-conflict"));
    vcx.simulate_input("x");
    dir.write(FILE, "three three three\n");
    act(&win, &mut vcx, |ws, _, cx| refresh(ws, cx));
    settle(&win, &mut vcx);
    assert_eq!(typed(&win, &mut vcx).as_deref(), Some("xtwo two\n"));
    assert!(has(&mut vcx, "file-edit-conflict"));
    click(&mut vcx, "file-edit-discard");
    settle(&win, &mut vcx);
    assert_eq!(typed(&win, &mut vcx), None);
    act(&win, &mut vcx, |ws, _, _| {
        let shown = state(ws).files.preview.as_ref().expect("preview");
        let preview::Content::Text { doc, .. } = &shown.content else {
            panic!("text");
        };
        assert_eq!(doc.text(), "three three three\n");
    });
}

#[gpui::test]
fn a_refused_or_unanswered_save_says_so_and_keeps_the_edits(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (win, mut vcx) = editor_window(cx, &gateway, &dir, "one\n", Place::There);
    vcx.simulate_input("x");
    let error = |win: &Win, vcx: &mut Vcx| {
        act(win, vcx, |ws, _, _| {
            let shown = state(ws).files.preview.as_ref().expect("preview");
            shown.edit.as_ref().expect("editor").error.clone()
        })
    };
    gateway.answer(|r| {
        let no = serde_json::json!({ "detail": "Access to sensitive files is not allowed" });
        (r.path == "/api/fs/write-text").then_some((403, no))
    });
    save(&win, &mut vcx);
    let said = error(&win, &mut vcx).expect("a reason");
    assert!(
        said.starts_with("Couldn't save: ") && said.contains("sensitive"),
        "{said}"
    );

    // The machine fails after the request, and then cannot be asked either.
    let reads = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&reads);
    gateway.answer(move |r| {
        let down = serde_json::json!({ "detail": "down" });
        match r.path.as_str() {
            "/api/fs/write-text" => Some((502, down)),
            "/api/fs/read-text" if count.fetch_add(1, Ordering::Relaxed) > 0 => Some((502, down)),
            _ => None,
        }
    });
    save(&win, &mut vcx);
    let said = error(&win, &mut vcx);
    assert_eq!(said.as_deref(), Some(wings_i18n::files::SAVE_UNCONFIRMED));
    assert_eq!(typed(&win, &mut vcx).as_deref(), Some("xone\n"));

    // It had been written after all, which the next save finds out.
    gateway.answer(|_| None);
    save(&win, &mut vcx);
    assert_eq!(on_disk(&dir), "xone\n");
    assert_eq!(typed(&win, &mut vcx), None);
}

#[gpui::test]
fn leaving_asks_first_and_other_chats_keep_the_edits(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (win, mut vcx) = editor_window(cx, &gateway, &dir, "one\n", Place::Here);
    vcx.simulate_input("x");
    vcx.simulate_keystrokes("escape");
    assert!(has(&mut vcx, "tool-confirm"));
    click(&mut vcx, "tool-confirm-cancel");
    assert_eq!(typed(&win, &mut vcx).as_deref(), Some("xone\n"));
    act(&win, &mut vcx, |ws, w, cx| {
        super::super::super::close(ws, Tool::Files, w, cx)
    });
    assert!(has(&mut vcx, "tool-confirm"));
    click(&mut vcx, "tool-confirm-cancel");

    // Another project comes and goes.
    let other = Dir::new();
    other.write("z.txt", "z");
    let (here, there) = (dir.str(), other.str());
    act(&win, &mut vcx, |ws, _, cx| {
        assert_eq!(edit::unsaved(ws), ["a b.rs"]);
        ws.shell.status_bar.cwd = Some(there);
        cx.notify();
    });
    settle(&win, &mut vcx);
    assert_eq!(typed(&win, &mut vcx), None);
    act(&win, &mut vcx, |ws, _, cx| {
        assert_eq!(edit::unsaved(ws), ["a b.rs"], "still counted when quitting");
        ws.shell.status_bar.cwd = Some(here);
        cx.notify();
    });
    settle(&win, &mut vcx);
    assert_eq!(typed(&win, &mut vcx).as_deref(), Some("xone\n"));

    act(&win, &mut vcx, |ws, _, cx| {
        edit::leave(ws, Leave::Preview, cx)
    });
    click(&mut vcx, "tool-confirm-accept");
    assert!(act(&win, &mut vcx, |ws, _, _| state(ws)
        .files
        .preview
        .is_none()));
    assert_eq!(on_disk(&dir), "one\n");
}

#[gpui::test]
fn files_that_saving_would_damage_are_not_editable(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (win, mut vcx) = preview_window(cx, &gateway, &dir, "one\n");
    assert!(has(&mut vcx, "file-preview-edit"));
    // Latin-1, which arrives with its accent already lost.
    std::fs::write(dir.0.join(FILE), b"caf\xe9 au lait\n").expect("write");
    act(&win, &mut vcx, |ws, _, cx| refresh(ws, cx));
    settle(&win, &mut vcx);
    assert!(!has(&mut vcx, "file-preview-edit"));
    vcx.simulate_keystrokes("e");
    assert_eq!(typed(&win, &mut vcx), None);
}
