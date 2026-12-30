use gpui::{KeyDownEvent, Keystroke, TestAppContext};

use super::super::test_gateway::{Dir, Gateway, Seen, open_window, settle, wait};
use super::super::{Tool, open};
use super::*;

mod alias;
mod choosing_folders;
mod editing;
mod exporting;
mod filecard;
mod finding;
mod markdown;
mod menukeys;
mod picking;

type Win = gpui::WindowHandle<Ws>;
type Vcx = gpui::VisualTestContext;

impl FilesState {
    pub(crate) fn changed_count(&self) -> usize {
        self.changes.len()
    }
    pub(crate) fn names(&self) -> Vec<String> {
        self.rows().into_iter().map(|r| r.entry.name).collect()
    }
}

fn act<R>(win: &Win, vcx: &mut Vcx, f: impl FnOnce(&mut Ws, &mut Window, &mut Cx<'_>) -> R) -> R {
    let out = win.update(vcx, f).expect("window");
    vcx.run_until_parked();
    out
}

fn files_window(cx: &mut TestAppContext, gateway: &Gateway, dir: &Dir) -> (Win, Vcx) {
    let (win, mut vcx) = open_window(cx, gateway, &dir.str());
    act(&win, &mut vcx, |ws, w, cx| open(ws, Tool::Files, w, cx));
    wait(&win, &mut vcx, "the tree", |ws| {
        let files = &state(ws).files;
        files.listings.contains_key(&files.root) && files.can_rename
    });
    (win, vcx)
}

fn entry(ws: &mut Ws, name: &str) -> Entry {
    let rows = state(ws).files.visible_rows();
    let row = rows.into_iter().find(|r| r.entry.name == name);
    row.unwrap_or_else(|| panic!("no row {name}")).entry
}

fn key(ws: &mut Ws, name: &'static str, w: &mut Window, cx: &mut Cx<'_>) {
    let event = KeyDownEvent {
        keystroke: Keystroke::parse(name).expect("key"),
        is_held: false,
        prefer_character_input: false,
    };
    keys::handle(ws, &event, w, cx);
}

#[test]
fn listings_hide_noise_and_ignored_files() {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    dir.write(".gitignore", "*.log\nsecret/\nnested/\n");
    dir.write("app.log", "");
    dir.write("secret/key", "");
    dir.write("vendor/lib", "");
    dir.write("src/.gitignore", "gen*\n");
    dir.write("src/gen.rs", "");
    dir.write("src/main.rs", "");
    dir.commit_all();
    dir.write("nested/x", "");
    git_init(&dir, "nested");
    let (target, root) = (gateway.target(), dir.str());
    let names = |at: &str, all: bool| -> Vec<String> {
        api::list_dir(&target, &root, at, all, &mut IgnoreCache::default())
            .expect("listing")
            .into_iter()
            .map(|e| e.name)
            .collect()
    };
    assert_eq!(names(&root, false), ["nested", "src", ".gitignore"]);
    let all = ["nested", "secret", "src", "vendor", ".gitignore", "app.log"];
    assert_eq!(names(&root, true), all);
    let src = dir.path("src");
    assert_eq!(names(&src, false), [".gitignore", "main.rs"]);
    // Every request names the owning profile.
    assert!(gateway.all().iter().all(|r| r.query["profile"] == "work"));
}

fn git_init(dir: &Dir, sub: &str) {
    super::super::test_gateway::git(&dir.0.join(sub), &["init", "-q"]);
}

#[test]
fn paths_outside_the_workspace_are_refused() {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (target, root) = (gateway.target(), dir.str());
    for bad in [
        "/etc",
        &format!("{root}/../x"),
        &format!("{root}-other"),
        "",
    ] {
        let got = api::list_dir(&target, &root, bad, true, &mut IgnoreCache::default());
        assert!(got.is_err(), "{bad}");
    }
    assert!(gateway.all().is_empty(), "nothing was sent");
    // A listing cannot smuggle in entries that are not direct children.
    let base = root.clone();
    gateway.answer(move |r| {
        (r.path == "/api/fs/list").then(|| {
            let row = |n: &str, p: String| serde_json::json!({"name": n, "path": p});
            let rows = vec![
                row("ok", format!("{base}/ok")),
                row("passwd", "/etc/passwd".into()),
                row("up", format!("{base}/../up")),
                row("deep", format!("{base}/a/deep")),
                row("liar", format!("{base}/other")),
            ];
            (200, serde_json::json!({ "entries": rows }))
        })
    });
    let got = api::list_dir(&target, &root, &root, true, &mut IgnoreCache::default());
    let names: Vec<String> = got.expect("listing").into_iter().map(|e| e.name).collect();
    assert_eq!(names, ["ok"]);
    for bad in ["", ".", "..", "a/b", "a\\b", "a\nb"] {
        assert!(
            api::rename(&target, &format!("{root}/ok"), bad).is_err(),
            "{bad:?}"
        );
    }
    assert!(gateway.seen("/api/fs/rename").is_empty());
}

#[test]
fn previews_cover_text_images_binary_huge_and_missing_files() {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let target = gateway.target();
    dir.write("a.txt", "one\n\ttwo\u{7}\n");
    dir.write("b.bin", [0u8, 1, 2]);
    dir.write("long.txt", "x\n".repeat(400_000));
    dir.write("huge.txt", vec![b'z'; 9 * 1024 * 1024]);
    dir.write("p.PNG", "");
    let file = std::fs::File::create(dir.0.join("giant.txt")).expect("file");
    file.set_len(64 * 1024 * 1024 + 1).expect("size");
    let read = |name: &str, anyway| api::preview(&target, &dir.path(name), anyway).preview;
    let show = |name: &str| read(name, false);
    let Ok(api::Preview::Text { doc, truncated }) = show("a.txt") else {
        panic!("text");
    };
    assert_eq!((doc.text(), truncated), ("one\n\ttwo\u{7}\n", false));
    let Ok(api::Preview::Text { doc, truncated }) = show("long.txt") else {
        panic!("long");
    };
    assert_eq!((doc.count(), truncated), (400_001, false));
    assert!(matches!(show("b.bin"), Ok(api::Preview::Binary)));
    assert!(matches!(show("p.PNG"), Ok(api::Preview::Image { .. })));
    assert!(matches!(show("gone.txt"), Ok(api::Preview::Missing)));
    let large = |got: Result<api::Preview, String>| match got {
        Ok(api::Preview::Large { size, readable }) => (size, readable),
        other => panic!("{other:?}"),
    };
    // A large file is not read before the user asks, and one beyond the limit never.
    gateway.forget();
    assert_eq!(large(show("huge.txt")), (Some(9 * 1024 * 1024), true));
    assert_eq!(
        large(read("giant.txt", true)),
        (Some(64 * 1024 * 1024 + 1), false)
    );
    assert!(gateway.seen("/api/fs/read-text").is_empty());
    let Ok(api::Preview::Text { doc, truncated }) = read("huge.txt", true) else {
        panic!("huge");
    };
    assert_eq!((doc.text().len(), truncated), (9 * 1024 * 1024, false));
    assert_eq!(gateway.seen("/api/fs/read-text")[0].query["full"], "true");
    let Ok(api::Preview::Text { doc, .. }) = read("b.bin", true) else {
        panic!("binary as text");
    };
    assert_eq!(doc.text(), "\u{0}\u{1}\u{2}");
}

#[gpui::test]
fn a_large_file_is_shown_when_asked_and_stays_quick(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    dir.write("big.log", "a line of the log\n".repeat(600_000));
    let (win, mut vcx) = files_window(cx, &gateway, &dir);
    act(&win, &mut vcx, |ws, _, cx| {
        let file = entry(ws, "big.log");
        activate(ws, &file, cx);
    });
    settle(&win, &mut vcx);
    let held = act(&win, &mut vcx, |ws, _, _| {
        match &state(ws).files.preview.as_ref().expect("preview").content {
            preview::Content::Held { body, anyway, .. } => (body.clone(), *anyway),
            _ => panic!("shown without asking"),
        }
    });
    let body = "big.log is 10 MB. Large files may take a moment to load.";
    assert_eq!(held, (Some(body.to_owned()), true));
    let button = vcx.debug_bounds("file-preview-anyway").expect("button");
    vcx.simulate_click(button.center(), gpui::Modifiers::default());
    settle(&win, &mut vcx);
    vcx.run_until_parked();
    let count = act(&win, &mut vcx, |ws, _, _| {
        match &state(ws).files.preview.as_ref().expect("preview").content {
            preview::Content::Text { doc, .. } => doc.count(),
            _ => panic!("no text"),
        }
    });
    assert_eq!(count, 600_001);
    // Only the lines on screen exist as elements.
    assert!(vcx.debug_bounds("file-line-0").is_some());
    assert!(vcx.debug_bounds("file-line-500").is_none());
}

#[test]
fn search_matches_paths_and_stops_when_cancelled() {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    dir.write("src/deep/Main View.rs", "");
    dir.write("src/other.rs", "");
    dir.write("node_modules/view.rs", "");
    let (target, root, go) = (gateway.target(), dir.str(), AtomicBool::new(false));
    let hits = api::search(&target, &root, "deep view", false, &go);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].name, "Main View.rs");
    gateway.forget();
    let cancelled = AtomicBool::new(true);
    assert!(api::search(&target, &root, "rs", false, &cancelled).is_empty());
    assert!(gateway.all().is_empty());
}

#[gpui::test]
fn odd_names_open_rename_and_attach(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    // Windows does not allow a double quote in a name.
    let quote = if cfg!(windows) { "" } else { "\"" };
    let odd = &format!("a b&c=%20#'{quote}$(touch x).txt");
    dir.write(&format!("sub dir/{odd}"), "hello");
    let (win, mut vcx) = files_window(cx, &gateway, &dir);
    act(&win, &mut vcx, |ws, _, cx| {
        let folder = entry(ws, "sub dir");
        activate(ws, &folder, cx);
    });
    wait(&win, &mut vcx, "children", |ws| {
        state(ws).files.names().len() == 2
    });
    act(&win, &mut vcx, |ws, w, cx| {
        let file = entry(ws, odd);
        attach(ws, &file, w, cx);
        let draft = ws.composer_input.read(cx).text().to_owned();
        assert_eq!(draft.trim(), format!("@file:`sub dir/{odd}`"));
        activate(ws, &file, cx);
    });
    wait(&win, &mut vcx, "the preview", |ws| {
        matches!(
            state(ws).files.preview.as_ref().map(|p| &p.content),
            Some(preview::Content::Text { doc, .. }) if doc.text() == "hello"
        )
    });
    act(&win, &mut vcx, |ws, w, cx| {
        key(ws, "escape", w, cx);
        assert!(state(ws).files.preview.is_none());
        key(ws, "f2", w, cx);
        assert!(state(ws).files.renaming.is_some());
        finish_rename(ws, Some("new name.txt".into()), w, cx);
    });
    wait(&win, &mut vcx, "the new name", |ws| {
        state(ws).files.names() == ["sub dir", "new name.txt"]
    });
    assert!(dir.0.join("sub dir/new name.txt").exists());
    assert_eq!(gateway.seen("/api/fs/rename")[0].method, "POST");
    assert!(
        gateway
            .all()
            .iter()
            .all(|r| r.path == "/api/status" || r.query["profile"] == "default")
    );
}

#[gpui::test]
fn keyboard_walks_the_tree(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    dir.write("a/inner.txt", "");
    dir.write("b.txt", "");
    let (win, mut vcx) = files_window(cx, &gateway, &dir);
    act(&win, &mut vcx, |ws, w, cx| {
        key(ws, "down", w, cx);
        key(ws, "right", w, cx);
    });
    wait(&win, &mut vcx, "the folder", |ws| {
        state(ws).files.names() == ["a", "inner.txt", "b.txt"]
    });
    act(&win, &mut vcx, |ws, w, cx| {
        key(ws, "down", w, cx);
        assert_eq!(state(ws).files.selected, Some(dir.path("a/inner.txt")));
        key(ws, "left", w, cx);
        assert_eq!(state(ws).files.selected, Some(dir.path("a")));
        key(ws, "left", w, cx);
        assert_eq!(state(ws).files.names(), ["a", "b.txt"]);
        key(ws, "end", w, cx);
        assert_eq!(state(ws).files.selected, Some(dir.path("b.txt")));
    });
}

#[gpui::test]
fn outside_changes_and_missing_folders_show_up(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    dir.write("a.txt", "1");
    dir.commit_all();
    let (win, mut vcx) = files_window(cx, &gateway, &dir);
    wait(&win, &mut vcx, "idle", |ws| {
        state(ws).files.loading.is_empty()
    });
    dir.write("a.txt", "2");
    dir.write("new.txt", "");
    act(&win, &mut vcx, |ws, _, cx| refresh(ws, cx));
    wait(&win, &mut vcx, "the new file", |ws| {
        let files = &state(ws).files;
        files.names() == ["a.txt", "new.txt"] && files.changes.len() == 2
    });
    act(&win, &mut vcx, |ws, _, _| {
        let changes = &state(ws).files.changes;
        assert_eq!(changes[&dir.path("a.txt")], ChangeKind::Modified);
        assert_eq!(changes[&dir.path("new.txt")], ChangeKind::Added);
    });
    std::fs::remove_dir_all(&dir.0).expect("remove");
    act(&win, &mut vcx, |ws, _, cx| refresh(ws, cx));
    wait(&win, &mut vcx, "the error", |ws| {
        let files = &state(ws).files;
        files.listings.get(&files.root) == Some(&Err("ENOENT".into()))
    });
    assert!(vcx.debug_bounds("files-retry").is_some());
}

#[test]
fn menu_offers_disk_actions_only_on_this_computer() {
    use menu::Item::*;
    let file = Entry {
        name: "f".into(),
        path: "/w/f".into(),
        is_dir: false,
    };
    let flat = |e: &Entry, local, rename| menu::items(e, local, rename).concat();
    let common = [Attach, CopyPath, CopyRelativePath];
    assert_eq!(
        flat(&file, true, true),
        [&[Reveal][..], &common, &[Rename, Delete]].concat()
    );
    assert_eq!(
        flat(&file, false, false),
        [&common[..], &[Download]].concat()
    );
    let folder = Entry {
        is_dir: true,
        ..file
    };
    assert_eq!(
        flat(&folder, false, true),
        [&common[..], &[Rename]].concat()
    );
}

#[gpui::test]
fn trash_requires_the_same_file_on_both_sides(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    dir.write("mine.txt", "local");
    dir.write("theirs.txt", "local");
    let (win, mut vcx) = files_window(cx, &gateway, &dir);
    // A forwarded gateway on another machine reports a different file at the same path.
    let other = dir.path("theirs.txt");
    gateway.answer(move |r| {
        (r.path == "/api/fs/stat" && r.query["path"] == other)
            .then(|| (200, serde_json::json!({ "size": 5, "mtimeMs": 1.0 })))
    });
    let trashed = Arc::new(std::sync::Mutex::new(Vec::new()));
    for name in ["theirs.txt", "mine.txt"] {
        let log = Arc::clone(&trashed);
        act(&win, &mut vcx, |ws, _, cx| {
            let file = entry(ws, name);
            let remove = move |p: &std::path::Path| {
                log.lock().expect("lock").push(p.to_path_buf());
                std::fs::remove_file(p)
            };
            trash_with(ws, file, remove, cx);
        });
        let toasted = name == "theirs.txt";
        wait(&win, &mut vcx, "the answer", |ws| {
            if toasted {
                !ws.shell.toasts.is_empty()
            } else {
                !dir.0.join("mine.txt").exists()
            }
        });
    }
    assert_eq!(*trashed.lock().expect("lock"), [dir.0.join("mine.txt")]);
    // The deletion reads its folder again; those requests must not count below.
    settle(&win, &mut vcx);
    gateway.forget();
    act(&win, &mut vcx, |ws, _, cx| {
        let outside = Entry {
            name: "passwd".into(),
            path: "/etc/passwd".into(),
            is_dir: false,
        };
        trash_with(ws, outside, |_| Err("must not run"), cx);
    });
    settle(&win, &mut vcx);
    let about = |r: &Seen| {
        let named = r.query.values().any(|v| v.contains("passwd"));
        named || r.body.to_string().contains("passwd") || r.path == "/api/fs/stat"
    };
    assert!(!gateway.all().iter().any(about), "{:?}", gateway.all());
}

#[gpui::test]
fn answers_for_a_previous_gateway_are_dropped(cx: &mut TestAppContext) {
    let (first, second) = (Gateway::start(), Gateway::start());
    let dir = Dir::new();
    dir.write("a.txt", "");
    let (win, mut vcx) = files_window(cx, &first, &dir);
    wait(&win, &mut vcx, "idle", |ws| {
        state(ws).files.loading.is_empty()
    });
    first.answer(|r| {
        std::thread::sleep(Duration::from_millis(100));
        (r.path == "/api/fs/list").then(|| (500, serde_json::json!({ "detail": "late" })))
    });
    act(&win, &mut vcx, |ws, _, cx| {
        refresh(ws, cx);
        ws.secondary
            .upstream()
            .set_connection(Some(second.connection()));
        ws.live.connection_generation += 1;
        cx.notify();
    });
    act(&win, &mut vcx, |ws, w, cx| open(ws, Tool::Files, w, cx));
    settle(&win, &mut vcx);
    act(&win, &mut vcx, |ws, _, _| {
        let files = &state(ws).files;
        assert!(!matches!(files.listings.get(&files.root), Some(Err(_))));
    });
    first.forget();
    act(&win, &mut vcx, |ws, _, cx| refresh(ws, cx));
    wait(&win, &mut vcx, "the second gateway", |_| {
        !second.seen("/api/fs/list").is_empty()
    });
    assert!(first.all().is_empty());
}

#[gpui::test]
fn the_whole_row_answers_the_mouse(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    dir.write("sub/in.txt", "inner");
    let (win, mut vcx) = files_window(cx, &gateway, &dir);
    let edge = |vcx: &mut Vcx, selector: &'static str| {
        let row = vcx.debug_bounds(selector).expect("row");
        let list = vcx.debug_bounds("files-tree").expect("tree");
        assert!(row.size.width > list.size.width - gpui::px(24.0), "{row:?}");
        gpui::point(row.right() - gpui::px(4.0), row.center().y)
    };
    let at = edge(&mut vcx, "file-row-sub");
    vcx.simulate_click(at, gpui::Modifiers::default());
    wait(&win, &mut vcx, "children", |ws| {
        state(ws).files.names() == ["sub", "in.txt"]
    });
    let at = edge(&mut vcx, "file-row-in.txt");
    vcx.simulate_mouse_down(at, gpui::MouseButton::Right, gpui::Modifiers::default());
    assert!(vcx.debug_bounds("file-menu").is_some());
    let copy = vcx.debug_bounds("file-menu-copy-relative").expect("item");
    vcx.simulate_click(copy.center(), gpui::Modifiers::default());
    let copied = vcx.read_from_clipboard().and_then(|c| c.text());
    assert_eq!(copied.as_deref(), Some("sub/in.txt"));
    let at = edge(&mut vcx, "file-row-in.txt");
    vcx.simulate_click(at, gpui::Modifiers::default());
    vcx.run_until_parked();
    assert!(
        vcx.debug_bounds("file-row-sub").is_some(),
        "single click selects without opening the preview (Desktop files/tree.tsx:353-382)"
    );
    assert_eq!(
        act(&win, &mut vcx, |ws, _, _| state(ws).files.selected.clone()),
        Some(dir.path("sub/in.txt"))
    );
    menukeys::click_at(&mut vcx, at, 2);
    assert!(
        vcx.debug_bounds("file-row-sub").is_none(),
        "double click opens the preview"
    );
}

#[gpui::test]
fn dragging_a_row_into_the_message_box_adds_it(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    dir.write("sub dir/a.txt", "");
    dir.write("b `c.txt", "");
    let (win, mut vcx) = files_window(cx, &gateway, &dir);
    let draft = |vcx: &mut Vcx| {
        act(&win, vcx, |ws, _, cx| {
            ws.composer_input.read(cx).text().to_owned()
        })
    };
    let drag = |vcx: &mut Vcx, row: &'static str, to: Option<&'static str>| {
        let from = vcx.debug_bounds(row).expect("row").center();
        let to = to.map(|t| vcx.debug_bounds(t).expect("target").center());
        let to = to.unwrap_or_else(|| gpui::point(gpui::px(500.0), gpui::px(80.0)));
        let (left, none) = (gpui::MouseButton::Left, gpui::Modifiers::default());
        vcx.simulate_mouse_down(from, left, none);
        vcx.simulate_mouse_move(from + gpui::point(gpui::px(9.0), gpui::px(9.0)), left, none);
        vcx.simulate_mouse_move(to, left, none);
        vcx.run_until_parked();
        assert!(vcx.debug_bounds("file-drag").is_some(), "the drag shows");
        vcx.simulate_mouse_up(to, left, none);
        vcx.run_until_parked();
    };
    // Letting go elsewhere does nothing, and a drag is not a click.
    drag(&mut vcx, "file-row-sub dir", None);
    assert_eq!(draft(&mut vcx), "");
    assert!(act(&win, &mut vcx, |ws, _, _| state(ws)
        .files
        .open
        .is_empty()));
    let spot = Some("portal-composer");
    drag(&mut vcx, "file-row-sub dir", spot);
    assert_eq!(draft(&mut vcx).trim(), "@folder:`sub dir`");
    drag(&mut vcx, "file-row-b `c.txt", spot);
    let text = draft(&mut vcx);
    assert!(text.starts_with("@folder:`sub dir` @file:"), "{text}");
    act(&win, &mut vcx, |ws, w, cx| {
        assert!(ws.composer_input.focus_handle(cx).is_focused(w));
    });
}

#[gpui::test]
fn panel_rename_blur_leaves_typing_in_chat(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    dir.write("old.txt", "ok");
    let (win, mut vcx) = files_window(cx, &gateway, &dir);
    act(&win, &mut vcx, |ws, w, cx| {
        let file = entry(ws, "old.txt");
        begin_rename(ws, file, w, cx);
    });
    vcx.simulate_input("new.txt");
    act(&win, &mut vcx, |ws, w, cx| ws.focus_composer(w, cx));
    settle(&win, &mut vcx);
    assert!(dir.0.join("new.txt").exists());
    assert_eq!(gateway.seen("/api/fs/rename").len(), 1);
    act(&win, &mut vcx, |ws, w, cx| {
        assert!(ws.composer_input.focus_handle(cx).is_focused(w))
    });
    vcx.simulate_input("x");
    act(&win, &mut vcx, |ws, _, cx| {
        assert_eq!(ws.composer_input.read(cx).text(), "x")
    });
}

#[gpui::test]
fn panel_files_reloads_on_gateway_replacement_at_same_path(cx: &mut TestAppContext) {
    let (first, second, dir) = (Gateway::start(), Gateway::start(), Dir::new());
    dir.write("old.txt", "1");
    let (win, mut vcx) = files_window(cx, &first, &dir);
    settle(&win, &mut vcx);
    act(&win, &mut vcx, |ws, w, cx| {
        refresh(ws, cx);
        ws.secondary
            .upstream()
            .set_connection(Some(second.connection()));
        ws.live.connection_generation += 1;
        open(ws, Tool::Files, w, cx);
    });
    settle(&win, &mut vcx);
    act(&win, &mut vcx, |ws, _, _| assert!(!is_reading(ws)));
    assert_eq!(second.seen("/api/fs/list").len(), 1);
}

#[gpui::test]
fn project_tree_read_survives_first_save_and_tab_change(cx: &mut TestAppContext) {
    use wings_shell::model::TabItem;
    let (gateway, dir) = (Gateway::start(), Dir::new());
    dir.write("a.txt", "ok");
    let (win, mut vcx) = open_window(cx, &gateway, &dir.str());
    act(&win, &mut vcx, |ws, w, cx| {
        ws.shell.tabs = vec![TabItem::new("s1", "One")];
        ws.shell.tabs[0].active = true;
        ws.workspace.active_session_id = None;
        open(ws, Tool::Files, w, cx);
    });
    settle(&win, &mut vcx);
    for tab in ["s1", "alias"] {
        gateway.forget();
        act(&win, &mut vcx, |ws, _, cx| {
            refresh(ws, cx);
            ws.shell.tabs[0].id = tab.into();
            ws.workspace.active_session_id = Some("s2".into());
            cx.notify();
        });
        settle(&win, &mut vcx);
        assert_eq!(gateway.seen("/api/fs/list").len(), 1, "{tab}");
        act(&win, &mut vcx, |ws, _, _| {
            assert!(!is_reading(ws));
            assert_eq!(state(ws).files.names(), ["a.txt"]);
        });
    }
}
