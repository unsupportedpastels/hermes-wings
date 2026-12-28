use gpui::{Entity, TestAppContext, VisualTestContext};
use wings_transcript::model::{MessageRole, TranscriptMessage};
use wings_webview::guards::opt_in_recording_backend;

use super::*;
use crate::content_cards_glue::click_tests::{click, draw, open_chat, row};

pub(crate) fn page(title: &str, words: &str) -> String {
    let body = format!("<p>{words}</p>").repeat(20);
    format!("<!DOCTYPE html>\n<html><head><title>{title}</title></head><body>{body}</body></html>")
}

fn reply(id: &str, page: &str) -> TranscriptMessage {
    let content = format!("Here:\n\n```html\n{page}\n```\n");
    row(MessageRole::Assistant, id, content)
}

fn html(ws: &Entity<Ws>, vcx: &mut VisualTestContext) -> Option<String> {
    ws.read_with(vcx, |ws, _| live_page::mounted_html(ws))
}

fn add(ws: &Entity<Ws>, vcx: &mut VisualTestContext, messages: Vec<TranscriptMessage>) {
    vcx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            let transcript = &mut ws.workspace.transcript;
            transcript.artifacts = wings_transcript::artifact::index(&messages);
            transcript.messages = messages.into();
            cx.notify();
        });
    });
    draw(vcx);
}

#[gpui::test]
fn a_card_opens_its_page_in_the_side_pane(cx: &mut TestAppContext) {
    opt_in_recording_backend();
    let first = reply("a1", &page("Plan", "first words"));
    let (ws, mut vcx) = open_chat(vec![first.clone()], cx);
    let vcx = &mut vcx;
    assert!(
        html(&ws, vcx).is_none(),
        "no web view until the card is opened"
    );

    click("transcript-artifact-card", vcx);
    assert!(vcx.debug_bounds("tool-tab-artifact-0").is_some());
    assert!(vcx.debug_bounds("artifact-live").is_some());
    let chat = vcx
        .debug_bounds("transcript-artifact-card")
        .expect("chat beside it");
    let pane = vcx.debug_bounds("artifact-viewer").expect("pane");
    assert!(chat.right() <= pane.left(), "the chat stays in view");
    let shown = html(&ws, vcx).expect("live page");
    assert!(shown.contains("first words") && shown.contains("sandbox=\"allow-scripts\""));
    assert!(!shown.contains("hermes"), "a page cannot write to the chat");

    click("artifact-source-tab", vcx);
    assert!(vcx.debug_bounds("artifact-source").is_some());
    assert!(
        html(&ws, vcx).is_none(),
        "the page stops when its source shows"
    );
    click("artifact-rendered", vcx);
    assert!(html(&ws, vcx).is_some());

    // The open tab follows a new version; the stepper goes back and Latest returns.
    let second = reply("a2", &page("Plan", "second words"));
    add(&ws, vcx, vec![first, second]);
    assert!(html(&ws, vcx).expect("page").contains("second words"));
    click("artifact-older", vcx);
    assert!(html(&ws, vcx).expect("page").contains("first words"));
    click("artifact-latest", vcx);
    assert!(html(&ws, vcx).expect("page").contains("second words"));
    assert!(vcx.debug_bounds("artifact-latest").is_none());

    click("artifact-copy", vcx);
    let copied = vcx.read_from_clipboard().and_then(|c| c.text());
    assert!(copied.expect("text").contains("second words"));

    // Escape belongs to the chat, not to the pane.
    let closed = vcx.update(|_, cx| ws.update(cx, |ws, cx| ws.dismiss_inline_preview(cx)));
    assert!(!closed && html(&ws, vcx).is_some());
    click("tool-tab-artifact-0-close", vcx);
    assert!(vcx.debug_bounds("artifact-viewer").is_none());
    assert!(html(&ws, vcx).is_none());
}

#[gpui::test]
fn each_artifact_has_a_tab_that_returns_with_its_chat(cx: &mut TestAppContext) {
    opt_in_recording_backend();
    let messages = vec![
        reply("a1", &page("Plan", "plan words")),
        reply("a2", &page("Chart", "chart words")),
    ];
    let (ws, mut vcx) = open_chat(messages.clone(), cx);
    let vcx = &mut vcx;
    let show = |ws: &Entity<Ws>, vcx: &mut VisualTestContext, id: &str| {
        let id = id.to_owned();
        vcx.update(|_, cx| {
            ws.update(cx, |ws, cx| {
                ws.workspace.active_session_id = Some(id);
                cx.notify();
            });
        });
        draw(vcx);
    };
    show(&ws, vcx, "one");
    for title in ["Plan", "Chart", "Plan"] {
        vcx.update(|window, cx| {
            ws.update(cx, |ws, cx| {
                let all = &ws.workspace.transcript.artifacts;
                let slug = format!("Html:html:{}", title.to_lowercase());
                let found = all.get(&slug).expect(title);
                let newest = found.versions[0].clone();
                open(ws, slug, newest, window, cx);
            });
        });
        draw(vcx);
    }
    let titles = |ws: &Entity<Ws>, vcx: &mut VisualTestContext| {
        ws.read_with(vcx, |ws, _| {
            let open = &ws.browser_pane.tools.artifacts;
            open.titles().map(str::to_owned).collect::<Vec<_>>()
        })
    };
    assert_eq!(titles(&ws, vcx), ["Plan", "Chart"], "one tab each");
    assert!(html(&ws, vcx).expect("page").contains("plan words"));

    show(&ws, vcx, "two");
    assert!(titles(&ws, vcx).is_empty() && html(&ws, vcx).is_none());
    assert!(vcx.debug_bounds("tool-panel").is_none());
    show(&ws, vcx, "one");
    assert_eq!(titles(&ws, vcx), ["Plan", "Chart"]);
    assert!(html(&ws, vcx).expect("page").contains("plan words"));

    // Another tool in front stops the page; a page that left the chat says so.
    vcx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            super::super::open(ws, Tool::Review, window, cx)
        });
    });
    draw(vcx);
    assert!(html(&ws, vcx).is_none());
    click("tool-tab-artifact-1", vcx);
    assert!(html(&ws, vcx).expect("page").contains("chart words"));
    add(&ws, vcx, vec![messages[0].clone()]);
    assert!(html(&ws, vcx).is_none());
    assert!(vcx.debug_bounds("tool-panel-notice").is_some());
}

#[gpui::test]
fn without_a_web_view_the_source_opens(cx: &mut TestAppContext) {
    let code = "let a = 1;\n".repeat(60);
    for (web, body) in [
        (false, format!("```html\n{}\n```\n", page("Plan", "words"))),
        (true, format!("```rust\n{code}\n```\n")),
    ] {
        if web {
            opt_in_recording_backend();
        }
        let (ws, mut vcx) = open_chat(vec![row(MessageRole::Assistant, "a1", body)], cx);
        let vcx = &mut vcx;
        click("transcript-artifact-card", vcx);
        assert!(vcx.debug_bounds("artifact-source").is_some());
        assert!(
            vcx.debug_bounds("artifact-rendered").is_none(),
            "no dead button"
        );
        assert_eq!(
            vcx.debug_bounds("artifact-browser").is_some(),
            !web,
            "pages only"
        );
        assert!(html(&ws, vcx).is_none());
    }
}

#[test]
fn pages_for_the_browser_are_private_and_do_not_pile_up() {
    let dir = std::env::temp_dir().join(format!("wings-pages-{}", std::process::id()));
    let mut last = PathBuf::new();
    for n in 0..MAX_PAGES + 5 {
        last = write_page(&dir, &format!("<p>{n}</p>")).expect("written");
    }
    std::fs::write(dir.join("notes.html"), "mine").expect("other file");
    assert_eq!(
        write_page(&dir, &format!("<p>{}</p>", MAX_PAGES + 4)),
        Ok(last.clone())
    );
    assert_eq!(std::fs::read_to_string(&last).expect("page"), "<p>24</p>");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&last).expect("file").permissions().mode();
        assert_eq!(mode & 0o077, 0);
    }
    let count = std::fs::read_dir(&dir).expect("dir").count();
    assert!(count <= MAX_PAGES + 1, "{count}");
    assert!(dir.join("notes.html").exists());
    std::fs::remove_dir_all(&dir).expect("removed");
}

#[gpui::test]
fn finding23_artifact_source_select_drag_copy_and_live_guard(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, point};
    use wings_ui::scale::px;
    opt_in_recording_backend();
    let html_v1 = format!(
        "<!DOCTYPE html>\n<html><head><title>Plan</title></head>\n<body>\n<p>first_line</p>\n<p>second_line</p>\n{}</body></html>",
        "<p>pad</p>\n".repeat(200)
    );
    let html_v2 = format!(
        "<!DOCTYPE html>\n<html><head><title>Plan</title></head>\n<body>\n<p>updated_v2</p>\n{}</body></html>",
        "<p>pad</p>\n".repeat(200)
    );
    let (ws, mut vcx) = open_chat(vec![reply("a1", &html_v1)], cx);
    let vcx = &mut vcx;
    click("transcript-artifact-card", vcx);
    assert!(vcx.debug_bounds("artifact-live").is_some());

    // Live rendered view must not intercept Cmd/Ctrl+A or Cmd/Ctrl+C.
    let live_handled = vcx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            let focus = super::super::focus_handle(ws, cx);
            window.focus(&focus, cx);
            (
                super::super::panel_sel::select_all(ws, window, cx),
                super::super::panel_sel::copy(ws, window, cx),
            )
        })
    });
    assert_eq!(live_handled, (false, false));

    // Switch to Source view -> drag across lines 3..4 and copy.
    click("artifact-source-tab", vcx);
    assert!(vcx.debug_bounds("artifact-source").is_some());
    let l3 = vcx.debug_bounds("artifact-source-line-3").expect("line 3");
    let l4 = vcx.debug_bounds("artifact-source-line-4").expect("line 4");
    vcx.simulate_mouse_down(
        point(l3.origin.x + px(2.0), l3.center().y),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.simulate_mouse_move(
        point(l4.origin.x + px(90.0), l4.center().y),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    vcx.simulate_mouse_up(
        point(l4.origin.x + px(90.0), l4.center().y),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.run_until_parked();
    let drag_ok = vcx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            assert!(!ws.workspace.transcript.selection.has_selection());
            crate::workspace::selection_glue::try_key(ws, "c", window, cx)
        })
    });
    assert!(drag_ok);
    let dragged = vcx
        .read_from_clipboard()
        .and_then(|i| i.text())
        .unwrap_or_default();
    assert!(dragged.contains('\n'), "dragged={dragged:?}");
    assert!(dragged.contains("first_line"), "dragged={dragged:?}");

    // Escape clears artifact selection.
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    assert!(!ws.read_with(vcx, |ws, _| {
        ws.browser_pane.tools.artifacts.selection.has_selection()
    }));

    // Cmd/Ctrl+A + Cmd/Ctrl+C copies the entire artifact buffer verbatim.
    let all_ok = vcx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            let focus = super::super::focus_handle(ws, cx);
            window.focus(&focus, cx);
            let a = crate::workspace::selection_glue::try_key(ws, "a", window, cx);
            let c = crate::workspace::selection_glue::try_key(ws, "c", window, cx);
            (a, c)
        })
    });
    assert_eq!(all_ok, (true, true));
    let copied = vcx
        .read_from_clipboard()
        .and_then(|i| i.text())
        .unwrap_or_default();
    assert_eq!(copied, html_v1);

    // Stepping to an older/newer version clears selection.
    add(&ws, vcx, vec![reply("a1", &html_v1), reply("a2", &html_v2)]);
    click("artifact-older", vcx);
    assert!(!ws.read_with(vcx, |ws, _| {
        ws.browser_pane.tools.artifacts.selection.has_selection()
    }));

    // Theme flip reuses LazyLineColors without re-tokenizing.
    let before_colors = ws.read_with(vcx, |ws, _| {
        ws.browser_pane
            .tools
            .artifacts
            .lines
            .borrow()
            .as_ref()
            .unwrap()
            .colors
            .colored_count()
    });
    assert!(
        before_colors > 0 && before_colors < 120,
        "before_colors={before_colors}"
    );
    vcx.update(|_, cx| ws.update(cx, |ws, cx| ws.toggle_theme(cx)));
    draw(vcx);
    let after_colors = ws.read_with(vcx, |ws, _| {
        ws.browser_pane
            .tools
            .artifacts
            .lines
            .borrow()
            .as_ref()
            .unwrap()
            .colors
            .colored_count()
    });
    assert_eq!(after_colors, before_colors);

    // Pin 584faaea: ArtifactPreview omits data-find-scope="preview", so Cmd+F opens chat find.
    let find_key = if cfg!(target_os = "macos") {
        "cmd-f"
    } else {
        "ctrl-f"
    };
    vcx.simulate_keystrokes(find_key);
    vcx.run_until_parked();
    assert!(ws.read_with(vcx, |ws, _| ws.workspace.transcript.find.open));
}
