use gpui::{KeyDownEvent, Keystroke, TestAppContext};

use super::super::test_gateway::{Dir, Gateway, open_window, settle, wait};
use super::super::{Tool, open, persist};
use super::*;
use crate::live_rest_ext::RestTarget;

type Win = gpui::WindowHandle<Ws>;
type Vcx = gpui::VisualTestContext;

fn act<R>(win: &Win, vcx: &mut Vcx, f: impl FnOnce(&mut Ws, &mut Window, &mut Cx<'_>) -> R) -> R {
    let out = win.update(vcx, f).expect("window");
    vcx.run_until_parked();
    out
}

impl ReviewState {
    pub(crate) fn names(&self) -> Vec<String> {
        self.files.iter().map(|f| f.path.clone()).collect()
    }
}

fn paths(ws: &mut Ws) -> Vec<String> {
    let files = &state(ws).review.files;
    files.iter().map(|f| f.path.clone()).collect()
}

fn change(ws: &mut Ws, path: &str) -> Change {
    let found = state(ws).review.files.iter().find(|f| f.path == path);
    found.unwrap_or_else(|| panic!("no change {path}")).clone()
}

fn review_window(cx: &mut TestAppContext, gateway: &Gateway, cwd: &str) -> (Win, Vcx) {
    let (win, mut vcx) = open_window(cx, gateway, cwd);
    act(&win, &mut vcx, |ws, w, cx| open(ws, Tool::Review, w, cx));
    settle(&win, &mut vcx);
    (win, vcx)
}

fn answer(win: &Win, vcx: &mut Vcx, agreed: bool) {
    act(win, vcx, |ws, _, cx| confirm::answer(ws, agreed, cx));
    settle(win, vcx);
}

#[test]
fn diffs_are_numbered_and_bounded() {
    let raw = "diff --git a/f b/f\nindex 1..2\n--- a/f\n+++ b/f\n@@ -3,3 +3,3 @@ fn x\n a\n-b\n+c\n \
               d\n\\ No newline at end of file\n@@ -9 +9 @@\n--- looks like a header\n";
    let lines: Vec<(LineKind, Option<u64>, String)> = api::parse_diff(raw)
        .into_iter()
        .map(|l| (l.kind, l.number, l.text))
        .collect();
    use api::LineKind::{self, *};
    assert_eq!(
        lines,
        [
            (Hunk, None, "@@ -3,3 +3,3 @@ fn x".into()),
            (Context, Some(3), "a".into()),
            (Removed, Some(4), "b".into()),
            (Added, Some(4), "c".into()),
            (Context, Some(5), "d".into()),
            (Hunk, None, "@@ -9 +9 @@".into()),
            (Removed, Some(9), "-- looks like a header".into()),
        ]
    );
    let huge = format!("@@ -1 +1 @@\n{}", "+x\n".repeat(200_000));
    assert_eq!(api::parse_diff(&huge).len(), 50_000);
    let wide = api::parse_diff(&format!("@@ -1 +1 @@\n+{}", "é".repeat(9_000)));
    assert_eq!(wide[1].text.chars().count(), 2_000);
    assert_eq!(
        api::parse_diff("Binary files a/x and b/x differ\n").len(),
        1
    );
    assert!(api::parse_diff("").is_empty());
}

#[test]
fn paths_outside_the_repository_never_reach_git() {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (target, root): (RestTarget, _) = (gateway.target(), dir.str());
    for bad in [
        "",
        "/etc/passwd",
        "../x",
        "a/../../x",
        "a//b",
        ".git/config",
        "a\0b",
    ] {
        for m in [Mutation::Stage, Mutation::Unstage, Mutation::Revert] {
            assert!(
                api::mutate(&target, &root, m, Some(bad)).is_err(),
                "{bad:?}"
            );
        }
    }
    assert!(gateway.all().is_empty());
    gateway.answer(|r| {
        (r.path == "/api/git/review/list").then(|| {
            let row = |p: &str| serde_json::json!({ "path": p, "status": "M" });
            let rows = [
                "ok",
                "../up",
                "/etc/passwd",
                "node_modules/x",
                ".git/config",
            ]
            .map(row);
            (200, serde_json::json!({ "files": rows }))
        })
    });
    let list = api::list(&target, &root, DiffScope::Uncommitted, None).expect("list");
    assert_eq!(list.len(), 1);
}

#[gpui::test]
fn staging_and_confirmed_discards_touch_one_file(cx: &mut TestAppContext) {
    /// A name that would match other files as a pattern. Windows does not allow `*`.
    const GLOB: &str = if cfg!(windows) { "[ka]eep.txt" } else { "*" };
    let (gateway, dir) = (Gateway::start(), Dir::new());
    for file in [GLOB, "a b.txt", "keep.txt"] {
        dir.write(file, "old\n");
    }
    dir.commit_all();
    for file in [GLOB, "a b.txt", "keep.txt"] {
        dir.write(file, "new\n");
    }
    let (win, mut vcx) = review_window(cx, &gateway, &dir.str());
    assert_eq!(
        act(&win, &mut vcx, |ws, _, _| paths(ws)),
        [GLOB, "a b.txt", "keep.txt"]
    );

    act(&win, &mut vcx, |ws, _, cx| {
        let file = change(ws, "a b.txt");
        toggle_staged(ws, &file, cx);
    });
    wait(&win, &mut vcx, "staging", |ws| {
        let files = &state(ws).review.files;
        files.iter().any(|f| f.path == "a b.txt" && f.staged)
    });
    assert_eq!(
        dir.git(&["diff", "--cached", "--name-only"]).trim(),
        "a b.txt"
    );
    act(&win, &mut vcx, |ws, _, cx| {
        let file = change(ws, "a b.txt");
        toggle_staged(ws, &file, cx);
    });
    wait(&win, &mut vcx, "unstaging", |ws| {
        state(ws).review.files.iter().all(|f| !f.staged)
    });

    // Declining changes nothing; agreeing discards only the named file, even one named like a pattern.
    let ask =
        |ws: &mut Ws, w: &mut Window, cx: &mut Cx<'_>| ask_revert(ws, Some(GLOB.into()), w, cx);
    act(&win, &mut vcx, ask);
    assert!(vcx.debug_bounds("tool-confirm").is_some());
    settle(&win, &mut vcx);
    assert!(gateway.seen("/api/git/review/revert").is_empty());
    answer(&win, &mut vcx, false);
    assert_eq!(std::fs::read(dir.0.join(GLOB)).expect("file"), b"new\n");
    act(&win, &mut vcx, ask);
    answer(&win, &mut vcx, true);
    wait(&win, &mut vcx, "the discard", |ws| {
        paths(ws) == ["a b.txt", "keep.txt"]
    });
    assert_eq!(std::fs::read(dir.0.join(GLOB)).expect("file"), b"old\n");
    assert_eq!(
        std::fs::read(dir.0.join("keep.txt")).expect("file"),
        b"new\n"
    );

    act(&win, &mut vcx, |ws, w, cx| ask_revert(ws, None, w, cx));
    answer(&win, &mut vcx, true);
    wait(&win, &mut vcx, "an empty list", |ws| paths(ws).is_empty());
}

#[gpui::test]
fn a_subfolder_chat_reviews_its_whole_repository(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    dir.write("sub/deep/in.txt", "1\n");
    dir.write("top.txt", "1\n");
    dir.commit_all();
    dir.write("sub/deep/in.txt", "2\n");
    dir.write("top.txt", "2\n");
    let (win, mut vcx) = review_window(cx, &gateway, &dir.path("sub/deep"));
    act(&win, &mut vcx, |ws, _, cx| {
        let file = change(ws, "sub/deep/in.txt");
        select(ws, file, cx);
    });
    wait(&win, &mut vcx, "the diff", |ws| {
        let selected = state(ws).review.selected.as_ref();
        selected
            .and_then(|q| q.lines.as_ref())
            .is_some_and(|l| l.len() == 3)
    });
    assert!(vcx.debug_bounds("review-diff-lines").is_some());
    act(&win, &mut vcx, |ws, w, cx| {
        let file = change(ws, "sub/deep/in.txt");
        open_file(ws, &file, w, cx);
        assert_eq!(state(ws).front(), Some(Tool::Files));
    });
    assert!(vcx.debug_bounds("files-pane").is_some());
}

#[gpui::test]
fn last_turn_compares_with_the_turn_start_and_is_read_only(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    dir.write("a.txt", "1\n");
    dir.commit_all();
    let start = dir.git(&["rev-parse", "HEAD"]).trim().to_owned();
    let (win, mut vcx) = review_window(cx, &gateway, &dir.str());
    // Without a recorded turn there is nothing to compare with.
    act(&win, &mut vcx, |ws, _, cx| {
        set_scope(ws, DiffScope::LastTurn, cx)
    });
    settle(&win, &mut vcx);
    assert!(act(&win, &mut vcx, |ws, _, _| paths(ws)).is_empty());

    let cwd = dir.str();
    act(&win, &mut vcx, |ws, _, cx| {
        record_turn_base(ws, cwd, "default", cx)
    });
    wait(&win, &mut vcx, "the turn base", |ws| {
        base_for(ws, DiffScope::LastTurn).as_deref() == Some(start.as_str())
    });
    dir.write("a.txt", "2\n");
    dir.git(&["commit", "-qam", "turn"]);
    act(&win, &mut vcx, |ws, _, cx| refresh(ws, cx));
    wait(&win, &mut vcx, "the turn's file", |ws| {
        paths(ws) == ["a.txt"]
    });
    act(&win, &mut vcx, |ws, _, cx| {
        mutate(ws, Mutation::Revert, Some("a.txt".into()), cx);
        ship::commit(ws, false, cx);
    });
    assert!(vcx.debug_bounds("review-ship").is_none());
    settle(&win, &mut vcx);
    assert!(gateway.seen("/api/git/review/revert").is_empty());
    assert!(gateway.seen("/api/git/review/commit").is_empty());
}

#[gpui::test]
fn commits_with_the_written_message(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    dir.commit_all();
    dir.write("a.txt", "1\n");
    let (win, mut vcx) = review_window(cx, &gateway, &dir.str());
    assert!(vcx.debug_bounds("review-ship").is_some());
    let message = "fix: \"quoted\" $(touch pwned) `x`\n\nbody";
    // An empty message commits nothing.
    act(&win, &mut vcx, |ws, _, cx| ship::commit(ws, false, cx));
    settle(&win, &mut vcx);
    assert!(gateway.seen("/api/git/review/commit").is_empty());
    act(&win, &mut vcx, |ws, _, cx| {
        ship::set_message(ws, message, cx);
        ship::commit(ws, false, cx);
        ship::commit(ws, false, cx);
    });
    wait(&win, &mut vcx, "the commit", |ws| paths(ws).is_empty());
    assert_eq!(gateway.seen("/api/git/review/commit").len(), 1, "sent once");
    assert_eq!(
        gateway.seen("/api/git/review/commit")[0].body["push"],
        false
    );
    assert_eq!(dir.git(&["log", "-1", "--format=%B"]).trim(), message);
    assert!(!dir.0.join("pwned").exists());
}

#[gpui::test]
fn drafts_stop_and_never_replace_a_newer_message(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    dir.commit_all();
    dir.write("a.txt", "1\n");
    let (win, mut vcx) = review_window(cx, &gateway, &dir.str());
    act(&win, &mut vcx, |ws, _, cx| {
        ship::set_message(ws, "mine", cx);
        ship::finish_draft(ws, 7, Ok("late".into()), cx);
        assert_eq!(ship::message(ws, cx), "mine");
        ship::draft_message(ws, cx);
        assert!(state(ws).review.ship.is_drafting());
        ship::draft_message(ws, cx);
        assert!(!state(ws).review.ship.is_drafting());
        ship::finish_draft(ws, 1, Ok("late".into()), cx);
        assert_eq!(ship::message(ws, cx), "mine");
    });
}

#[gpui::test]
fn folders_without_a_repository_and_deleted_ones_say_so(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (win, mut vcx) = review_window(cx, &gateway, &dir.str());
    assert!(vcx.debug_bounds("tool-panel-notice").is_some());
    assert!(vcx.debug_bounds("review-scope-branch").is_none());
    // Running `git init` is noticed on the next read.
    dir.commit_all();
    dir.write("a.txt", "");
    act(&win, &mut vcx, |ws, _, cx| refresh(ws, cx));
    wait(&win, &mut vcx, "the repository", |ws| {
        paths(ws) == ["a.txt"]
    });
    std::fs::remove_dir_all(&dir.0).expect("remove");
    act(&win, &mut vcx, |ws, _, cx| refresh(ws, cx));
    wait(&win, &mut vcx, "the empty state", |ws| paths(ws).is_empty());
}

#[gpui::test]
fn shortcut_toggles_review_unless_find_is_open(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (win, mut vcx) = open_window(cx, &gateway, &dir.str());
    let press = |ws: &mut Ws, w: &mut Window, cx: &mut Cx<'_>| {
        let name = if cfg!(target_os = "macos") {
            "cmd-g"
        } else {
            "ctrl-g"
        };
        let event = KeyDownEvent {
            keystroke: Keystroke::parse(name).expect("key"),
            is_held: false,
            prefer_character_input: false,
        };
        let used = crate::keymap_run::try_key(ws, &event, w, cx);
        (used, state(ws).front())
    };
    assert_eq!(act(&win, &mut vcx, press), (true, Some(Tool::Review)));
    assert_eq!(act(&win, &mut vcx, press), (true, None));
    act(&win, &mut vcx, |ws, _, _| {
        ws.workspace.transcript.find.open = true
    });
    assert_eq!(act(&win, &mut vcx, press), (false, None));
}

#[test]
fn menu_edits_only_uncommitted_changes_and_preferences_survive() {
    use menu::Item::*;
    let flat = |local, editable| menu::items(local, editable).concat();
    assert!(flat(true, true).contains(&Revert) && flat(true, true).contains(&Reveal));
    let remote = flat(false, false);
    assert!(remote.contains(&Download) && !remote.contains(&Reveal));
    assert!(!remote.contains(&Revert) && !remote.contains(&ToggleStaged));

    let dir = Dir::new();
    let path = dir.0.join("panel.json");
    let mut saved = persist::Saved::default();
    saved.review = persist::ReviewPrefs {
        scope: DiffScope::Branch,
        flat: true,
        push: true,
    };
    saved.save_to(&path);
    assert_eq!(persist::Saved::load_from(&path), saved);
}

#[gpui::test]
fn the_whole_row_answers_the_mouse(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    dir.commit_all();
    dir.write("sub/new.txt", "x\n");
    let (win, mut vcx) = review_window(cx, &gateway, &dir.str());
    let list = vcx.debug_bounds("review-files").expect("list");
    let row = vcx.debug_bounds("review-row-new.txt").expect("row");
    assert!(row.size.width > list.size.width - gpui::px(20.0), "{row:?}");
    let left = gpui::point(row.left() + gpui::px(4.0), row.center().y);
    vcx.simulate_click(left, gpui::Modifiers::default());
    wait(&win, &mut vcx, "the diff", |ws| {
        state(ws).review.selected.is_some()
    });
    vcx.simulate_mouse_down(left, gpui::MouseButton::Right, gpui::Modifiers::default());
    let item = vcx.debug_bounds("review-menu-revert").expect("item");
    vcx.simulate_click(item.center(), gpui::Modifiers::default());
    assert!(vcx.debug_bounds("tool-confirm").is_some());
    let accept = vcx.debug_bounds("tool-confirm-accept").expect("button");
    vcx.simulate_click(accept.center(), gpui::Modifiers::default());
    wait(&win, &mut vcx, "the discard", |ws| paths(ws).is_empty());
    assert!(!dir.0.join("sub/new.txt").exists());
}

#[gpui::test]
fn a_changed_file_in_the_chat_opens_its_diff(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    dir.commit_all();
    dir.write("a.txt", "1\n");
    dir.write("b.txt", "2\n");
    let (win, mut vcx) = open_window(cx, &gateway, &dir.str());
    // A tool names the file from the root of the disk.
    let path = format!("{}/b.txt", dir.str());
    act(&win, &mut vcx, |ws, w, cx| {
        let review = wings_transcript::model::TranscriptAction::OpenReview(Some(path));
        ws.handle_transcript_action_in(review, w, cx);
        assert_eq!(state(ws).front(), Some(Tool::Review));
    });
    wait(&win, &mut vcx, "the file's diff", |ws| {
        let selected = ws.browser_pane.tools.review.selected.as_ref();
        selected.is_some_and(|s| s.change.path == "b.txt" && s.lines.is_some())
    });
    let lists = gateway.seen("/api/git/review/list").len();
    assert_eq!(lists, 1, "one read lists the files and finds this one");
}

#[gpui::test]
fn menukeys_p11_review_menu_keyboard_nav(cx: &mut TestAppContext) {
    use gpui::{point, px};
    use wings_ui::menu_nav;
    let (gateway, dir) = (Gateway::start(), Dir::new());
    dir.write("a.txt", "1\n");
    dir.commit_all();
    dir.write("a.txt", "2\n");
    let (win, mut vcx) = review_window(cx, &gateway, &dir.str());
    wait(&win, &mut vcx, "review list", |ws| {
        paths(ws).iter().any(|p| p == "a.txt")
    });
    let panel_focus = act(&win, &mut vcx, |ws, w, cx| {
        let c = change(ws, "a.txt");
        select(ws, c, cx);
        let focus = crate::right_panel::focus_handle(ws, cx);
        w.focus(&focus, cx);
        focus
    });
    let key = |vcx: &mut Vcx, spec: &str| {
        let os = vcx.update(|_, cx| cx.platform_info().os);
        vcx.dispatch_keystroke(win.into(), Keystroke::parse_with_os(spec, os).expect("ks"));
        vcx.run_until_parked();
    };
    let cursor = |vcx: &mut Vcx| vcx.update(|w, cx| menu_nav::active_cursor("review-menu", w, cx));
    let label = |vcx: &mut Vcx| vcx.update(|w, cx| menu_nav::active_label("review-menu", w, cx));

    act(&win, &mut vcx, |ws, _, cx| {
        let c = change(ws, "a.txt");
        menu::open(ws, c, point(px(120.0), px(120.0)), cx);
    });
    assert!(vcx.debug_bounds("review-menu").is_some());
    key(&mut vcx, "down");
    assert_eq!(cursor(&mut vcx), Some(0));
    key(&mut vcx, "end");
    let last = cursor(&mut vcx).expect("last");
    assert!(last >= 3);
    key(&mut vcx, "home");
    assert_eq!(cursor(&mut vcx), Some(0));
    key(&mut vcx, "up");
    assert_eq!(cursor(&mut vcx), Some(last));

    // Escape closes only the review menu (keeps the open diff!) and restores panel focus.
    key(&mut vcx, "escape");
    act(&win, &mut vcx, |ws, w, _| {
        assert!(!state(ws).review.has_menu());
        assert!(
            state(ws).review.selected.is_some(),
            "Escape must close only review-menu, not the open diff"
        );
        assert!(panel_focus.is_focused(w));
    });

    // Reopen, typeahead to Copy relative path, activate with Enter.
    act(&win, &mut vcx, |ws, _, cx| {
        let c = change(ws, "a.txt");
        menu::open(ws, c, point(px(120.0), px(120.0)), cx);
    });
    key(&mut vcx, "c");
    key(&mut vcx, "o");
    key(&mut vcx, "p");
    assert_eq!(label(&mut vcx).as_deref(), Some(s::FILE_MENU_COPY_PATH));
    key(&mut vcx, "down");
    assert_eq!(
        label(&mut vcx).as_deref(),
        Some(s::FILE_MENU_COPY_RELATIVE_PATH)
    );
    key(&mut vcx, "enter");
    assert!(!act(&win, &mut vcx, |ws, _, _| state(ws).review.has_menu()));
    assert_eq!(
        vcx.read_from_clipboard().and_then(|c| c.text()).as_deref(),
        Some("a.txt")
    );
}

#[gpui::test]
fn panel_review_uses_the_current_project_and_keeps_its_message(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    dir.commit_all();
    dir.write("first.txt", "1\n");
    let (win, mut vcx) = review_window(cx, &gateway, &dir.str());
    let original = act(&win, &mut vcx, |ws, w, cx| {
        ship::focus_input(ws, w, cx);
        ws.workspace.connection_id.clone()
    });
    vcx.simulate_input("mine");
    act(&win, &mut vcx, |ws, _, cx| {
        assert_eq!(ship::message(ws, cx), "mine")
    });
    let other = Gateway::start();
    other.answer(|r| {
        (r.path == "/api/git/review/list").then(|| {
            (
                200,
                serde_json::json!({ "files": [{"path":"second.txt", "status":"M"}] }),
            )
        })
    });
    for (server, connection, file, expected) in [
        (&other, "other", "second.txt", ""),
        (&gateway, original.as_str(), "first.txt", "mine"),
    ] {
        act(&win, &mut vcx, |ws, w, cx| {
            ws.secondary
                .upstream()
                .set_connection(Some(server.connection()));
            ws.live.connection_generation += 1;
            ws.workspace.connection_id = connection.to_owned();
            open(ws, Tool::Review, w, cx);
        });
        settle(&win, &mut vcx);
        act(&win, &mut vcx, |ws, _, cx| {
            assert_eq!(paths(ws), [file]);
            assert_eq!(ship::message(ws, cx), expected);
        });
    }
}

#[gpui::test]
fn panel_commit_keeps_text_typed_after_submit(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    dir.commit_all();
    dir.write("first.txt", "1\n");
    let (win, mut vcx) = review_window(cx, &gateway, &dir.str());
    act(&win, &mut vcx, |ws, _, cx| {
        ship::set_message(ws, "first", cx);
        ship::commit(ws, false, cx);
        ship::set_message(ws, "second", cx);
    });
    settle(&win, &mut vcx);
    assert_eq!(dir.git(&["log", "-1", "--format=%B"]).trim(), "first");
    act(&win, &mut vcx, |ws, _, cx| {
        assert_eq!(ship::message(ws, cx), "second")
    });
}

#[gpui::test]
fn panel_generated_message_cannot_erase_newer_typing(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    dir.commit_all();
    dir.write("first.txt", "1\n");
    let (win, mut vcx) = review_window(cx, &gateway, &dir.str());
    act(&win, &mut vcx, |ws, _, cx| {
        ship::draft_message(ws, cx);
        assert!(state(ws).review.ship.is_drafting());
        ship::set_message(ws, "mine", cx);
        ship::finish_draft(ws, 1, Ok("late".into()), cx);
        assert_eq!(ship::message(ws, cx), "mine");
    });
}

#[gpui::test]
fn project_review_survives_chat_and_tab_switches(cx: &mut TestAppContext) {
    same_project_review(cx, Some("s1"));
}

#[gpui::test]
fn project_review_survives_first_save(cx: &mut TestAppContext) {
    same_project_review(cx, None);
}

fn same_project_review(cx: &mut TestAppContext, from: Option<&str>) {
    use wings_shell::model::TabItem;
    let (gateway, dir) = (Gateway::start(), Dir::new());
    dir.write("a.txt", "old\n");
    dir.commit_all();
    dir.write("a.txt", "new\n");
    let (win, mut vcx) = open_window(cx, &gateway, &dir.str());
    act(&win, &mut vcx, |ws, w, cx| {
        ws.shell.tabs = vec![TabItem::new("s1", "One")];
        ws.shell.tabs[0].active = true;
        ws.workspace.active_session_id = from.map(str::to_owned);
        open(ws, Tool::Review, w, cx);
    });
    settle(&win, &mut vcx);
    act(&win, &mut vcx, |ws, _, cx| {
        let file = change(ws, "a.txt");
        select(ws, file, cx);
        ship::set_message(ws, "pending", cx);
    });
    settle(&win, &mut vcx);
    let picked = act(&win, &mut vcx, |ws, _, _| {
        let review = &mut state(ws).review;
        assert!(review.select_all_text().1);
        review.selected_text()
    });
    assert!(picked.contains("new"));
    gateway.forget();
    for tab in ["s1", "alias"] {
        act(&win, &mut vcx, |ws, w, cx| {
            ws.shell.tabs[0].id = tab.into();
            ws.workspace.active_session_id = Some("s2".into());
            if from.is_some() {
                open(ws, Tool::Review, w, cx);
            } else {
                cx.notify();
            }
        });
        settle(&win, &mut vcx);
        act(&win, &mut vcx, |ws, _, cx| {
            assert_eq!(state(ws).front(), Some(Tool::Review));
            assert_eq!(paths(ws), ["a.txt"]);
            assert_eq!(state(ws).review.selected_text(), picked);
            assert_eq!(ship::message(ws, cx), "pending");
        });
        assert!(
            gateway.all().is_empty(),
            "no project change: {:?}",
            gateway.all()
        );
    }
}
