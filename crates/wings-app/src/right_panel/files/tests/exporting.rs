use gpui::Modifiers;
use serde_json::{Value, json};

use super::*;

fn click(vcx: &mut Vcx, what: &'static str) {
    let at = vcx.debug_bounds(what).expect(what).center();
    vcx.simulate_click(at, Modifiers::default());
    vcx.run_until_parked();
}

fn show(win: &Win, vcx: &mut Vcx, dir: &Dir, name: &str) {
    let path = dir.path(name);
    let name = name.to_owned();
    act(win, vcx, |ws, _, cx| {
        let is_dir = false;
        open_preview(ws, Entry { name, path, is_dir }, cx);
    });
    settle(win, vcx);
    vcx.run_until_parked();
}

fn offers() -> Value {
    json!({ "formats": {
        "md": { "available": true },
        "docx": { "available": true },
        "pdf": { "available": false, "reason": "libreoffice_missing" },
    }})
}

#[gpui::test]
fn the_text_on_screen_is_exported_and_the_result_is_told(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    dir.write("report.md", "# Shown\n");
    dir.write("code.rs", "fn main() {}\n");
    let (out, copy) = (
        dir.path("report-export"),
        dir.path("report-export/report.md"),
    );
    let docx = dir.path("report-export/report.docx");
    dir.write("report-export/report.md", "# Shown\n");
    let answer = json!({
        "ok": true, "out_dir": out,
        "outputs": {
            "md": { "path": copy, "verified": true },
            "docx": { "path": docx, "verified": false },
        },
        "formats": { "md": { "available": true }, "docx": { "available": true } },
    });
    gateway.answer(move |r| match r.path.as_str() {
        "/api/fs/export-report/preflight" => Some((200, offers())),
        "/api/fs/export-report" => Some((200, answer.clone())),
        _ => None,
    });
    let (win, mut vcx) = files_window(cx, &gateway, &dir);
    show(&win, &mut vcx, &dir, "code.rs");
    assert!(vcx.debug_bounds("report-export").is_none(), "only reports");
    show(&win, &mut vcx, &dir, "report.md");
    click(&mut vcx, "report-export");
    wait(&win, &mut vcx, "the formats", |ws| {
        state(ws)
            .files
            .export
            .as_ref()
            .is_some_and(|m| !m.is_asking())
    });
    vcx.run_until_parked();
    // The file changes while the menu is open; the text the user approved is what goes out.
    dir.write("report.md", "# Later\n");
    click(&mut vcx, "report-export-pdf");
    click(&mut vcx, "report-export-run");
    wait(&win, &mut vcx, "the export", |ws| !state(ws).exporting);
    let sent = gateway.seen("/api/fs/export-report");
    let [sent] = sent.as_slice() else {
        panic!("{} exports", sent.len());
    };
    assert_eq!(sent.body["content"], "# Shown\n");
    assert_eq!(sent.body["formats"], json!(["md", "docx"]), "no PDF here");
    let (message, commands) = act(&win, &mut vcx, |ws, _, _| {
        let toast = ws.shell.toasts.last().expect("a toast");
        let second = toast.second_action.as_ref().map(|(_, c)| c.clone());
        let commands = (toast.action_command.clone().expect("open"), second);
        (toast.message.clone().expect("a message"), commands)
    });
    assert_eq!(
        message,
        "report.md, report.docx in report-export Not exported: PDF (.pdf) (LibreOffice is not \
         installed) Links or quotes did not survive in: Word (.docx)"
    );
    assert!(commands.1.expect("reveal").ends_with(&out));
    act(&win, &mut vcx, |ws, w, cx| {
        ws.run_command(&commands.0, w, cx)
    });
    settle(&win, &mut vcx);
    let open = act(&win, &mut vcx, |ws, _, _| {
        state(ws)
            .files
            .preview
            .as_ref()
            .map(|p| p.entry.path.clone())
    });
    assert_eq!(open, Some(copy));
}

#[gpui::test]
fn an_older_gateway_or_a_failure_says_so(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    dir.write("report.md", "# Shown\n");
    let (win, mut vcx) = files_window(cx, &gateway, &dir);
    show(&win, &mut vcx, &dir, "report.md");
    gateway.answer(|r| {
        let none = json!({ "detail": "Not Found" });
        r.path
            .starts_with("/api/fs/export-report")
            .then_some((404, none))
    });
    let why = |win: &Win, vcx: &mut Vcx| {
        click(vcx, "report-export");
        wait(win, vcx, "the answer", |ws| {
            state(ws)
                .files
                .export
                .as_ref()
                .is_some_and(|m| !m.is_asking())
        });
        act(win, vcx, |ws, _, cx| {
            cx.notify();
            state(ws).files.export.take().and_then(|m| m.why_not())
        })
    };
    let words = why(&win, &mut vcx);
    assert_eq!(words, Some(s::PREVIEW_REPORT_EXPORT_UNSUPPORTED));
    vcx.run_until_parked();

    gateway.answer(|r| match r.path.as_str() {
        "/api/fs/export-report/preflight" => Some((200, offers())),
        "/api/fs/export-report" => Some((422, json!({ "detail": "dangling citation [3]" }))),
        _ => None,
    });
    assert_eq!(why(&win, &mut vcx), None);
    vcx.run_until_parked();
    click(&mut vcx, "report-export");
    wait(&win, &mut vcx, "the formats", |ws| {
        state(ws)
            .files
            .export
            .as_ref()
            .is_some_and(|m| !m.is_asking())
    });
    vcx.run_until_parked();
    click(&mut vcx, "report-export-run");
    wait(&win, &mut vcx, "the export", |ws| !state(ws).exporting);
    let toast = act(&win, &mut vcx, |ws, _, _| ws.shell.toasts.last().cloned());
    let toast = toast.expect("a toast");
    assert_eq!(toast.title, s::PREVIEW_REPORT_EXPORT_FAILED_TITLE);
    assert!(toast.message.expect("why").contains("dangling citation"));
}
