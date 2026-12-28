//! A save through an alias can have a language from the read but none from the name.
use super::*;
use crate::right_panel::{
    self,
    test_gateway::{Dir, Gateway, open_window, settle, wait},
};
use gpui::{Modifiers, TestAppContext, VisualTestContext};
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};
use wings_ui::scale::px;

const READ: &str = "/api/fs/read-text";
const WRITE: &str = "/api/fs/write-text";

fn alias(dir: &Dir) -> Entry {
    Entry {
        name: "latest".into(),
        path: dir.path("latest"),
        is_dir: false,
    }
}

fn click(v: &mut VisualTestContext, id: &'static str) {
    v.run_until_parked();
    let at = v.debug_bounds(id).expect(id).center();
    v.simulate_click(at, Modifiers::none());
    v.run_until_parked();
}

#[gpui::test]
fn local_save_keeps_the_alias_horizontal_in_preview_and_the_next_edit(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let paragraph = "a long line 中文 café 🧭   ".repeat(22);
    let text = format!("First line.\n{paragraph}needle\nThird line.\n");
    dir.write("latest", &text);
    let path = dir.path("latest");
    gateway.answer(move |r| {
        if r.path != READ {
            return None;
        }
        let body = std::fs::read_to_string(&path).unwrap();
        let language = if body == "changed" { "text" } else { "rust" };
        Some((200, json!({"text":body,"language":language})))
    });
    let (win, mut v) = open_window(cx, &gateway, &dir.str());
    win.update(&mut v, |ws, w, cx| {
        right_panel::open(ws, Tool::Files, w, cx);
        preview::show(ws, alias(&dir), cx);
    })
    .unwrap();
    settle(&win, &mut v);
    let save_and_wait = |v: &mut VisualTestContext, button| {
        click(v, button);
        wait(&win, v, "alias save", |ws| {
            let p = state(ws).files.preview.as_ref().unwrap();
            p.edit.as_ref().is_none_or(|e| !e.saving)
        });
        settle(&win, v);
        v.run_until_parked();
    };
    gateway.forget();
    click(&mut v, "file-preview-edit");
    v.simulate_input("α");
    save_and_wait(&mut v, "file-edit-save");
    let row = v.debug_bounds("file-line-1").unwrap();
    assert_eq!(row.size.height, px(20.));
    assert!(row.size.width > v.debug_bounds("file-preview-text").unwrap().size.width);

    // End must reach the final letter, not a soft break in the paragraph.
    click(&mut v, "file-preview-edit");
    v.simulate_keystrokes("down end shift-left");
    v.simulate_input("水");
    save_and_wait(&mut v, "file-edit-save");
    let want = format!("α{text}").replace("needle", "needl水");
    let disk = || std::fs::read_to_string(dir.path("latest")).unwrap();
    assert_eq!(disk(), want);
    assert!(gateway.seen(READ).is_empty() && gateway.seen(WRITE).is_empty());

    // A conflict read supersedes the old hint only after explicit overwrite.
    click(&mut v, "file-preview-edit");
    v.simulate_input("!");
    dir.write("latest", "changed");
    save_and_wait(&mut v, "file-edit-save");
    assert!(v.debug_bounds("file-edit-conflict").is_some());
    assert_eq!(disk(), "changed");
    save_and_wait(&mut v, "file-edit-overwrite");
    assert_eq!(disk(), format!("!{want}"));
    assert!(v.debug_bounds("file-line-1").unwrap().size.height > row.size.height);
    assert_eq!(gateway.seen(READ).len(), 1);
}

#[test]
fn remote_save_prefers_readback_then_preflight_then_the_original_grammar() {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let target = gateway.target();
    let entry = alias(&dir);
    let baseline = Doc::new("old").for_preview(&entry.path, "rust");
    let text = "\tlet x = 7; // é\r\n";
    for (preflight, readback, wraps) in [
        (Some("typescript"), Some("text"), true),
        (Some("text"), None, true),
        (None, None, false),
    ] {
        gateway.forget();
        dir.write("latest", "old");
        let reads = AtomicUsize::new(0);
        gateway.answer(move |r| {
            if r.path != READ {
                return None;
            }
            if reads.fetch_add(1, Ordering::Relaxed) == 0 {
                return preflight.map(|language| (200, json!({"text":"old","language":language})));
            }
            Some(match readback {
                Some(language) => (200, json!({"text":text,"language":language})),
                None => (503, json!({"detail":"down"})),
            })
        });
        let result = store(
            &target,
            &entry,
            false,
            Some(&baseline),
            text,
            baseline.wraps(),
        );
        let Outcome::Saved(doc, stamp) = result else {
            panic!("not saved")
        };
        assert_eq!(stamp.is_some(), readback.is_some());
        assert_eq!(doc.wraps(), wraps);
        assert_eq!(doc.text(), text);
        let calls = gateway.all();
        let routes: Vec<_> = calls.iter().map(|r| r.path.as_str()).collect();
        assert_eq!(routes, [READ, WRITE, "/api/fs/stat", READ]);
        assert_eq!(calls[1].method, "POST");
        assert_eq!(calls[1].body, json!({"path":entry.path,"content":text}));
    }
}
