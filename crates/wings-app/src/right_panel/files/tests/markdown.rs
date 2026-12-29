use gpui::{Modifiers, px};

use super::super::markdown;
use super::*;

fn click(vcx: &mut Vcx, selector: &'static str) {
    let at = vcx.debug_bounds(selector).expect(selector).center();
    vcx.simulate_click(at, Modifiers::default());
    vcx.run_until_parked();
}

fn has(vcx: &mut Vcx, selector: &'static str) -> bool {
    vcx.debug_bounds(selector).is_some()
}

fn open_md(win: &Win, vcx: &mut Vcx, dir: &Dir, rel: &str) {
    let path = dir.path(rel);
    let name = rel.rsplit('/').next().unwrap_or(rel).to_owned();
    act(win, vcx, |ws, w, cx| {
        open_preview(
            ws,
            Entry {
                name,
                path,
                is_dir: false,
            },
            cx,
        );
        let focus = super::super::super::focus_handle(ws, cx);
        w.focus(&focus, cx);
    });
    settle(win, vcx);
    vcx.run_until_parked();
}

fn shown_path(win: &Win, vcx: &mut Vcx) -> String {
    act(win, vcx, |ws, _, _| {
        state(ws)
            .files
            .preview
            .as_ref()
            .expect("preview")
            .entry
            .path
            .replace('\\', "/")
    })
}

fn set_remote(win: &Win, vcx: &mut Vcx) {
    act(win, vcx, |ws, _, _| {
        let id = ws.workspace.connection_id.clone();
        ws.workspace.sidebar.cloud_connections.insert(id);
        assert!(!is_local(ws));
    });
}

#[gpui::test]
fn markdown_opens_rendered_with_preview_left_of_source_and_does_not_persist_across_files(
    cx: &mut TestAppContext,
) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    dir.write("a.md", "# Alpha\n\nBody text.\n");
    dir.write("b.md", "# Beta\n\nSecond file.\n");
    dir.write("plain.rs", "fn main() {}\n");
    let (win, mut vcx) = files_window(cx, &gateway, &dir);

    open_md(&win, &mut vcx, &dir, "a.md");
    assert!(has(&mut vcx, "file-preview-markdown"));
    assert!(!has(&mut vcx, "file-line-0"));
    assert!(has(&mut vcx, "report-export"));
    assert!(has(&mut vcx, "file-preview-edit"));
    let preview_btn = vcx
        .debug_bounds("file-preview-mode-rendered")
        .expect("PREVIEW");
    let source_btn = vcx
        .debug_bounds("file-preview-mode-source")
        .expect("SOURCE");
    assert!(preview_btn.left() < source_btn.left());

    // Line picking is disabled in PREVIEW mode.
    act(&win, &mut vcx, |ws, w, cx| {
        key(ws, "down", w, cx);
        key(ws, "shift-down", w, cx);
        assert!(state(ws).files.preview.as_ref().expect("p").pick.is_none());
    });

    // Switching to SOURCE hides Export, shows raw lines, and enables line picking.
    click(&mut vcx, "file-preview-mode-source");
    assert!(!has(&mut vcx, "file-preview-markdown"));
    assert!(has(&mut vcx, "file-line-0"));
    assert!(!has(&mut vcx, "report-export"));
    act(&win, &mut vcx, |ws, w, cx| {
        key(ws, "down", w, cx);
        assert!(state(ws).files.preview.as_ref().expect("p").pick.is_some());
    });

    // Switching back to PREVIEW clears the pick and restores Export.
    click(&mut vcx, "file-preview-mode-rendered");
    assert!(has(&mut vcx, "file-preview-markdown"));
    assert!(has(&mut vcx, "report-export"));
    act(&win, &mut vcx, |ws, _, _| {
        assert!(state(ws).files.preview.as_ref().expect("p").pick.is_none());
    });

    // Mode choice does not persist across opening another Markdown file.
    click(&mut vcx, "file-preview-mode-source");
    assert!(has(&mut vcx, "file-line-0"));
    open_md(&win, &mut vcx, &dir, "b.md");
    assert!(has(&mut vcx, "file-preview-markdown"));
    assert!(!has(&mut vcx, "file-line-0"));

    // Non-Markdown files never show PREVIEW/SOURCE tabs.
    open_md(&win, &mut vcx, &dir, "plain.rs");
    assert!(!has(&mut vcx, "file-preview-mode-rendered"));
    assert!(!has(&mut vcx, "file-preview-mode-source"));
    assert!(has(&mut vcx, "file-line-0"));
}

#[gpui::test]
fn markdown_preserves_mode_across_refresh_edit_conflict_and_find(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    dir.write("note.md", "# One\n\nOriginal.\n");
    let (win, mut vcx) = files_window(cx, &gateway, &dir);
    open_md(&win, &mut vcx, &dir, "note.md");

    // Typing `e` in the find bar must not start editing the preview.
    act(&win, &mut vcx, |ws, w, cx| {
        crate::workspace::find_glue::open_or_refocus(ws, w, cx);
    });
    vcx.simulate_keystrokes("e");
    act(&win, &mut vcx, |ws, _, _| {
        assert!(state(ws).files.preview.as_ref().expect("p").edit.is_none());
    });
    act(&win, &mut vcx, |ws, w, cx| {
        crate::workspace::find_glue::dismiss(ws, cx);
        let focus = super::super::super::focus_handle(ws, cx);
        w.focus(&focus, cx);
    });

    // Switch to SOURCE and refresh on disk change: stays in SOURCE.
    click(&mut vcx, "file-preview-mode-source");
    dir.write("note.md", "# Two\n\nUpdated on disk.\n");
    act(&win, &mut vcx, |ws, _, cx| {
        state(ws).files.preview.as_mut().expect("p").stamp = None;
        preview::check(ws, cx);
    });
    settle(&win, &mut vcx);
    vcx.run_until_parked();
    assert!(has(&mut vcx, "file-line-0"));
    assert!(!has(&mut vcx, "file-preview-markdown"));

    // Back to PREVIEW: rendered blocks match disk text.
    click(&mut vcx, "file-preview-mode-rendered");
    let dbg = act(&win, &mut vcx, |ws, _, _| {
        state(ws)
            .files
            .preview
            .as_ref()
            .and_then(|p| p.markdown.as_ref())
            .expect("md")
            .block_debug()
    });
    assert!(dbg.contains("Updated on disk."));

    // Pressing `e` in PREVIEW enters edit mode; saving returns to PREVIEW with updated content.
    act(&win, &mut vcx, |ws, w, cx| {
        let focus = super::super::super::focus_handle(ws, cx);
        w.focus(&focus, cx);
        key(ws, "e", w, cx);
    });
    assert!(!has(&mut vcx, "file-preview-mode-rendered"));
    assert!(has(&mut vcx, "file-edit-save"));
    act(&win, &mut vcx, |ws, _, cx| {
        let ed = &state(ws)
            .files
            .preview
            .as_ref()
            .expect("p")
            .edit
            .as_ref()
            .expect("e")
            .editor;
        ed.update(cx, |e, cx| e.replace_all("# Saved\n\nSaved body.\n", cx));
        state(ws)
            .files
            .preview
            .as_mut()
            .expect("p")
            .edit
            .as_mut()
            .expect("e")
            .dirty = true;
    });
    click(&mut vcx, "file-edit-save");
    wait(&win, &mut vcx, "the save", |ws| {
        let shown = state(ws).files.preview.as_ref().expect("preview");
        shown.edit.as_ref().is_none_or(|e| !e.saving)
    });
    settle(&win, &mut vcx);
    vcx.run_until_parked();
    assert!(has(&mut vcx, "file-preview-markdown"));
    let saved_dbg = act(&win, &mut vcx, |ws, _, _| {
        state(ws)
            .files
            .preview
            .as_ref()
            .and_then(|p| p.markdown.as_ref())
            .expect("md")
            .block_debug()
    });
    assert!(saved_dbg.contains("Saved body."));

    // Re-enter edit mode, dirty it, and simulate file changed on disk -> conflict -> discard.
    act(&win, &mut vcx, |ws, w, cx| {
        let focus = super::super::super::focus_handle(ws, cx);
        w.focus(&focus, cx);
        key(ws, "e", w, cx);
    });
    act(&win, &mut vcx, |ws, _, cx| {
        let ed = &state(ws)
            .files
            .preview
            .as_ref()
            .expect("p")
            .edit
            .as_ref()
            .expect("e")
            .editor;
        ed.update(cx, |e, cx| e.replace_all("# Three\n\nDraft.\n", cx));
        state(ws)
            .files
            .preview
            .as_mut()
            .expect("p")
            .edit
            .as_mut()
            .expect("e")
            .dirty = true;
    });
    assert!(has(&mut vcx, "file-edit-dirty"));

    // Simulate file changed on disk while dirty -> conflict banner -> discard and reload.
    dir.write("note.md", "# Four\n\nFrom disk conflict.\n");
    act(&win, &mut vcx, |ws, _, cx| {
        state(ws).files.preview.as_mut().expect("p").stamp = None;
        preview::check(ws, cx);
    });
    settle(&win, &mut vcx);
    vcx.run_until_parked();
    assert!(has(&mut vcx, "file-edit-conflict"));
    click(&mut vcx, "file-edit-discard");
    settle(&win, &mut vcx);
    vcx.run_until_parked();
    assert!(has(&mut vcx, "file-preview-markdown"));
    let after = act(&win, &mut vcx, |ws, _, _| {
        state(ws)
            .files
            .preview
            .as_ref()
            .and_then(|p| p.markdown.as_ref())
            .expect("md")
            .block_debug()
    });
    assert!(after.contains("From disk conflict."));
}

#[gpui::test]
fn markdown_links_images_and_security_local_and_remote(cx: &mut TestAppContext) {
    let outside = Dir::new();
    outside.write("secret.md", "# Secret\n");
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let mut filler = String::new();
    for i in 0..60 {
        filler.push_str(&format!("Paragraph {i}.\n\n"));
    }
    let mut after = String::new();
    for i in 0..60 {
        after.push_str(&format!("Trailing {i}.\n\n"));
    }
    let body = format!(
        "# Doc\n\n\
         [jump](#target-section) [next](../other.md) [esc](../../etc/passwd) \
         [enc](..%2f..%2fetc%2fpasswd) [env](../.env) [bad](javascript:alert(1)) \
         [mail](mailto:a@example.test) [fhost](file://evil.example/a.md)\n\n\
         ![ok](./pic.png) ![up](../top.png) ![dup](./pic.png) \
         ![badimg](../../escape.png) ![web](https://tracker.example.test/p.png)\n\n\
         <script>alert('xss')</script><iframe src=\"https://evil.example.test\"></iframe>\n\n\
         {filler}## Target Section\n\nReached.\n\n{after}"
    );
    dir.write("notes/a.md", &body);
    dir.write("notes/pic.png", b"png");
    dir.write("top.png", b"png");
    dir.write("other.md", "# Other\n");
    let (secret, link) = (
        outside.0.join("secret.md"),
        dir.0.join("notes/escape_link.md"),
    );
    #[cfg(unix)]
    let linked = std::os::unix::fs::symlink(secret, link).is_ok();
    // Windows lets only administrators and developers make links.
    #[cfg(windows)]
    let linked = std::os::windows::fs::symlink_file(secret, link).is_ok();

    let (win, mut vcx) = files_window(cx, &gateway, &dir);
    gateway.forget();
    open_md(&win, &mut vcx, &dir, "notes/a.md");

    // Raw HTML script/iframe stripped; javascript:/mailto:/file://host/ links are inert.
    let dbg = act(&win, &mut vcx, |ws, _, _| {
        state(ws)
            .files
            .preview
            .as_ref()
            .and_then(|p| p.markdown.as_ref())
            .expect("md")
            .block_debug()
    });
    assert!(!dbg.contains("alert('xss')"));
    assert!(!dbg.contains("evil.example.test"));
    assert!(!has(&mut vcx, "file-md-link-bad"));
    assert!(!has(&mut vcx, "file-md-link-mail"));
    assert!(!has(&mut vcx, "file-md-link-fhost"));

    // Only the two deduplicated contained relative images were fetched (not escape or https).
    let img_reqs: Vec<String> = gateway
        .seen("/api/fs/read-data-url")
        .into_iter()
        .map(|r| r.query["path"].clone())
        .collect();
    assert_eq!(img_reqs.len(), 2, "got {img_reqs:?}");
    assert!(img_reqs.iter().any(|p| p.ends_with("/notes/pic.png")));
    assert!(img_reqs.iter().any(|p| p.ends_with("/top.png")));
    let loaded = act(&win, &mut vcx, |ws, _, _| {
        state(ws)
            .files
            .preview
            .as_ref()
            .and_then(|p| p.markdown.as_ref())
            .expect("md")
            .loaded_images()
    });
    assert_eq!(loaded, 2);

    // Switching SOURCE -> PREVIEW does not re-fetch images.
    gateway.forget();
    click(&mut vcx, "file-preview-mode-source");
    click(&mut vcx, "file-preview-mode-rendered");
    settle(&win, &mut vcx);
    assert_eq!(gateway.seen("/api/fs/read-data-url").len(), 0);

    // Clicking the rendered #fragment link scrolls to heading without opening another file.
    let before_top = act(&win, &mut vcx, |ws, _, _| {
        state(ws)
            .files
            .preview
            .as_ref()
            .and_then(|p| p.markdown.as_ref())
            .expect("md")
            .scroll_top()
    });
    assert_eq!(before_top, 0);
    click(&mut vcx, "file-md-link-jump");
    let top = act(&win, &mut vcx, |ws, _, _| {
        state(ws)
            .files
            .preview
            .as_ref()
            .and_then(|p| p.markdown.as_ref())
            .expect("md")
            .scroll_top()
    });
    assert!(top >= 50, "expected scroll to heading, got {top}");
    assert!(shown_path(&win, &mut vcx).ends_with("/notes/a.md"));

    // Escaping, sensitive, symlink-escaping, and dangerous links trigger zero requests.
    gateway.forget();
    for bad in [
        "../../etc/passwd",
        "..%2f..%2fetc%2fpasswd",
        "../.env",
        "escape_link.md",
        "javascript:alert(1)",
        "mailto:a@example.test",
        "file://evil.example/a.md",
        "file:///etc/passwd",
        "~/secret.md",
    ] {
        if bad == "escape_link.md" && !linked {
            continue;
        }
        act(&win, &mut vcx, |ws, w, cx| {
            markdown::handle_link(ws, bad, w, cx);
        });
    }
    settle(&win, &mut vcx);
    assert_eq!(gateway.sent(), 0, "disallowed link sent a request");
    assert!(shown_path(&win, &mut vcx).ends_with("/notes/a.md"));

    // Clicking a valid relative link opens ../other.md.
    act(&win, &mut vcx, |ws, w, cx| {
        markdown::handle_link(ws, "../other.md", w, cx);
    });
    settle(&win, &mut vcx);
    vcx.run_until_parked();
    assert!(shown_path(&win, &mut vcx).ends_with("/other.md"));

    // Remote machine: relative images and links still go through that machine's gateway.
    set_remote(&win, &mut vcx);
    gateway.forget();
    open_md(&win, &mut vcx, &dir, "notes/a.md");
    assert_eq!(gateway.seen("/api/fs/read-data-url").len(), 2);
    click(&mut vcx, "file-md-link-next");
    settle(&win, &mut vcx);
    assert!(shown_path(&win, &mut vcx).ends_with("/other.md"));
}

#[gpui::test]
fn huge_markdown_and_large_file_notice_stay_fast_and_keyboard_accessible(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    // Multi-block Markdown (> 256 KiB) parses off-thread and virtualizes via gpui::list.
    let big_body: String = (0..6_000)
        .map(|i| format!("Paragraph line {i} with enough words to exceed sync parse.\n\n"))
        .collect();
    assert!(big_body.len() > 256 * 1024);
    dir.write("many.md", &big_body);
    dir.write(
        "giant.md",
        "# Big\n\n".to_owned() + &"word ".repeat(1_800_000),
    );
    let (win, mut vcx) = files_window(cx, &gateway, &dir);

    open_md(&win, &mut vcx, &dir, "many.md");
    wait(&win, &mut vcx, "off-thread markdown parse", |ws| {
        state(ws)
            .files
            .preview
            .as_ref()
            .and_then(|p| p.markdown.as_ref())
            .is_some_and(markdown::Cached::is_ready)
    });
    vcx.run_until_parked();
    assert!(has(&mut vcx, "file-preview-markdown"));
    assert!(has(&mut vcx, "file-md-block-0"));
    assert!(!has(&mut vcx, "file-md-block-500"));

    // 9 MB Markdown is held behind the warning cube notice with zero read-text requests.
    gateway.forget();
    open_md(&win, &mut vcx, &dir, "giant.md");
    assert_eq!(gateway.seen("/api/fs/read-text").len(), 0);
    let cube = vcx.debug_bounds("file-preview-cube").expect("cube");
    assert_eq!(cube.size.width, px(64.0));
    assert_eq!(cube.size.height, px(64.0));
    assert!(has(&mut vcx, "file-preview-anyway"));

    // Focusing the amber pill button and pressing Enter opens the giant file in virtualized SOURCE.
    act(&win, &mut vcx, |ws, w, cx| {
        let handle = state(ws)
            .files
            .preview
            .as_ref()
            .expect("p")
            .anyway_focus
            .clone();
        w.focus(&handle, cx);
    });
    vcx.simulate_keystrokes("enter");
    settle(&win, &mut vcx);
    vcx.run_until_parked();
    assert!(!has(&mut vcx, "file-preview-markdown"));
    assert!(!has(&mut vcx, "file-preview-mode-rendered"));
    assert!(has(&mut vcx, "file-line-0"));
}

#[gpui::test]
fn panels_markdown_keys_stay_with_the_file(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let text = "# Edge\n\n[edge](hidden.md)\n\n| Name | Value |\n|---|---|\n| Edge | 7 |\n\n```rust\nedge();\n```\n";
    dir.write("find.md", text);
    let (win, mut vcx) = files_window(cx, &gateway, &dir);
    open_md(&win, &mut vcx, &dir, "find.md");
    let modifier = if cfg!(target_os = "macos") {
        "cmd"
    } else {
        "ctrl"
    };
    vcx.simulate_keystrokes(&format!("{modifier}-f"));
    assert!(has(&mut vcx, "file-find"));
    vcx.simulate_input("edge");
    let check = |v: &mut Vcx, label: &str| {
        act(&win, v, |ws, _, _| {
            assert!(!ws.workspace.transcript.find.open);
            let shown = state(ws).files.preview.as_ref().unwrap();
            assert_eq!(shown.find.as_ref().unwrap().found.counter_label(), label);
        });
    };
    check(&mut vcx, "1 / 4");
    vcx.simulate_keystrokes("shift-enter");
    check(&mut vcx, "4 / 4");
    vcx.simulate_keystrokes(&format!("{modifier}-g"));
    check(&mut vcx, "1 / 4");
}

#[gpui::test]
fn panels_rendered_select_all_copies_unmounted_blocks_not_markup(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let body = "# Heading\n\n[Label](hidden.md) **bold**\n\n| Name | Value |\n|---|---|\n| One | 7 |\n\n```rust\nrun();\n```\n\n";
    dir.write(
        "copy.md",
        format!("{body}{}Last paragraph", "Word\n\n".repeat(200)),
    );
    let (win, mut v) = files_window(cx, &gateway, &dir);
    open_md(&win, &mut v, &dir, "copy.md");
    assert!(!has(&mut v, "file-md-block-200"));
    let modifier = if cfg!(target_os = "macos") {
        "cmd"
    } else {
        "ctrl"
    };
    v.simulate_keystrokes(&format!("{modifier}-a {modifier}-c"));
    let text = v
        .read_from_clipboard()
        .and_then(|i| i.text())
        .expect("file selection");
    assert!(
        text.starts_with("Heading\nLabel bold\nName\tValue\nOne\t7\nrun();"),
        "{text}"
    );
    assert_eq!(text.matches("Word").count(), 200);
    assert!(text.ends_with("Last paragraph"));
    assert!(has(&mut v, "file-preview-markdown"));
    v.simulate_keystrokes("escape");
    assert!(has(&mut v, "file-preview-markdown"));
}

#[gpui::test]
fn panels_markdown_reveals_a_distant_match_and_refreshes_it(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let text = format!(
        "# Prism\n{}## Prism",
        "\nA paragraph with **bold** and [a link](notes.md) in this file.\n".repeat(4999)
    );
    assert_eq!(text.lines().count(), 10_000);
    dir.write("long.md", &text);
    let (win, mut v) = files_window(cx, &gateway, &dir);
    open_md(&win, &mut v, &dir, "long.md");
    wait(&win, &mut v, "rendered", |ws| {
        state(ws)
            .files
            .preview
            .as_ref()
            .and_then(|p| p.markdown.as_ref())
            .is_some_and(markdown::Cached::is_ready)
    });
    assert!(has(&mut v, "file-preview-markdown"));
    let modifier = if cfg!(target_os = "macos") {
        "cmd"
    } else {
        "ctrl"
    };
    let start = std::time::Instant::now();
    v.simulate_keystrokes(&format!("{modifier}-f"));
    v.run_until_parked();
    let open = start.elapsed();
    let mut typing = vec![];
    for key in ["p", "r", "i", "s", "m"] {
        let start = std::time::Instant::now();
        v.simulate_input(key);
        v.run_until_parked();
        typing.push(start.elapsed());
    }
    let start = std::time::Instant::now();
    v.simulate_keystrokes("enter");
    v.run_until_parked();
    eprintln!(
        "10k lines: open={open:?}, letters={typing:?}, next={:?}",
        start.elapsed()
    );
    let check = |v: &mut Vcx, label: &str, at: usize, selector: &'static str| {
        act(&win, v, |ws, _, _| {
            assert!(!ws.workspace.transcript.find.open);
            let shown = state(ws).files.preview.as_ref().unwrap();
            let found = &shown.find.as_ref().unwrap().found;
            assert_eq!(found.counter_label(), label);
            let marks =
                super::super::find::marks(found, (at, 0)..(at + 1, 0), &wings_ui::Theme::dark());
            assert_eq!(marks.len(), 1);
            assert!(marks[0].2.background_color.is_some());
        });
        let view = v.debug_bounds("file-preview-text").unwrap();
        let line = v.debug_bounds(selector).expect("active line");
        assert!(line.top() >= view.top() && line.bottom() <= view.bottom());
    };
    check(&mut v, "2 / 2", 9999, "file-line-9999");
    v.simulate_keystrokes("shift-enter");
    check(&mut v, "1 / 2", 0, "file-line-0");
    dir.write("long.md", format!("{}Prism", "new line\n".repeat(700)));
    act(&win, &mut v, |ws, _, cx| {
        state(ws).files.preview.as_mut().unwrap().stamp = None;
        preview::check(ws, cx);
    });
    settle(&win, &mut v);
    v.run_until_parked();
    // A rewrite updates the results but only the reader can request a jump.
    assert!(has(&mut v, "file-line-0"));
    assert!(!has(&mut v, "file-line-700"));
    v.simulate_keystrokes("enter");
    check(&mut v, "1 / 1", 700, "file-line-700");
    v.simulate_keystrokes("escape");
    assert!(!has(&mut v, "file-find"));
    assert!(has(&mut v, "file-line-700"));
}

#[gpui::test]
fn panels_markdown_disk_updates_keep_the_reader_and_active_match(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let mut body: String = (0..10_000)
        .map(|n| format!("# Section {n:05} with notes for review\n"))
        .collect();
    body = body.replace("Section 05000", "Prism 05000");
    dir.write("log.md", &body);
    let (win, mut v) = files_window(cx, &gateway, &dir);
    open_md(&win, &mut v, &dir, "log.md");
    v.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-f"
    } else {
        "ctrl-f"
    });
    v.simulate_input("prism");
    v.run_until_parked();
    assert!(has(&mut v, "file-line-5000"));
    let viewport = v.debug_bounds("file-preview-text").unwrap();
    v.simulate_event(gpui::ScrollEvent {
        position: viewport.center(),
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), -viewport.size.height - px(13.))),
        modifiers: Modifiers::none(),
        touch_phase: gpui::TouchPhase::Moved,
        source: gpui::ScrollSource::Pointer,
    });
    v.run_until_parked();
    assert!(!has(&mut v, "file-line-5000"));
    let first = |v: &mut Vcx| {
        act(&win, v, |ws, _, _| {
            let shown = state(ws).files.preview.as_ref().unwrap();
            let mounted = shown.scroll.mounted();
            let layout = &mounted[0].1;
            (layout.wrapped_text().to_string(), layout.bounds().top())
        })
    };
    let reading = first(&mut v);
    assert!(reading.0.contains("Section"));
    for (addition, label, active) in [(false, "1 / 2", 5000), (true, "2 / 3", 5002)] {
        if addition {
            body.insert_str(0, "# Prism before\n# An insertion\n");
        } else {
            body.push_str("# Prism after\n");
        }
        dir.write("log.md", &body);
        act(&win, &mut v, |ws, _, cx| {
            state(ws).files.preview.as_mut().unwrap().stamp = None;
            preview::check(ws, cx);
        });
        settle(&win, &mut v);
        v.run_until_parked();
        assert_eq!(first(&mut v), reading, "disk insert={addition}");
        act(&win, &mut v, |ws, _, _| {
            let shown = state(ws).files.preview.as_ref().unwrap();
            let found = &shown.find.as_ref().unwrap().found;
            assert_eq!(found.counter_label(), label);
            assert_eq!(found.active_message_index(), Some(active));
        });
    }
    v.simulate_keystrokes("enter");
    assert!(has(&mut v, "file-line-10002"));
    v.simulate_keystrokes("shift-enter");
    assert!(has(&mut v, "file-line-5002"));
}

#[gpui::test]
fn file_find_keeps_its_match_across_the_panel_shortcut(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    dir.write("where.md", "# One\n\nOne more\n");
    let (win, mut v) = files_window(cx, &gateway, &dir);
    open_md(&win, &mut v, &dir, "where.md");
    v.simulate_keystrokes("secondary-f");
    assert!(has(&mut v, "file-find"));
    v.simulate_input("one");
    v.simulate_keystrokes("secondary-g");
    let front = |v: &mut Vcx| act(&win, v, |ws, _, _| ws.browser_pane.tools.front());
    assert_eq!(front(&mut v), Some(Tool::Files));
    v.simulate_keystrokes("secondary-j");
    assert_eq!(front(&mut v), None);
    v.simulate_keystrokes("secondary-j");
    assert_eq!(front(&mut v), Some(Tool::Files));
    assert!(has(&mut v, "file-find"));
    act(&win, &mut v, |ws, _, _| {
        let shown = state(ws).files.preview.as_ref().unwrap();
        assert_eq!(shown.find.as_ref().unwrap().found.counter_label(), "2 / 2");
        assert!(!ws.workspace.transcript.find.open);
    });
}
