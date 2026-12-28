//! Mounted regression tests for inline message edit completions and file drops (parity13 #10).

use std::sync::Arc;
use std::time::Duration;

use gpui::{ClipboardItem, ExternalPaths, FileDropEvent, point};
use wings_composer::model::{CompletionItem, CompletionKind};
use wings_composer::{EmojiIndex, EmojiNames};
use wings_protocol::api::Event;

use super::*;

fn draw(vcx: &mut VisualTestContext) {
    for _ in 0..3 {
        vcx.update(|w, cx| {
            w.refresh();
            w.draw(cx).clear(cx);
        });
        vcx.run_until_parked();
    }
}

fn rpcs(rx: &mut Rx) -> Vec<(u64, String, Value)> {
    let mut out = Vec::new();
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { id, method, params } = cmd {
            out.push((id, method, params));
        }
    }
    out
}

fn seed_draft_and_catalogs(win: WindowHandle<Ws>, vcx: &mut VisualTestContext) {
    win.update(vcx, |ws, w, cx| {
        w.activate_window();
        ws.workspace.composer.text = "keep-my-draft".into();
        ws.composer_input
            .update(cx, |i, cx| i.set_text("keep-my-draft", cx));
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.tabs[0].draft = "keep-my-draft".into();
        });
        ws.workspace.composer.slash_catalog = vec![
            CompletionItem {
                trigger: '/',
                insert: "/clear".into(),
                label: "/clear".into(),
                description: Some("Clear chat".into()),
                kind: CompletionKind::Command,
            },
            CompletionItem {
                trigger: '/',
                insert: "/help".into(),
                label: "/help".into(),
                description: Some("Show help".into()),
                kind: CompletionKind::Command,
            },
        ];
        let mut idx = EmojiIndex::default();
        idx.add("🚀", vec!["rocket".into()]);
        ws.workspace.composer.completion_answers.emoji = EmojiNames::Ready(Arc::new(idx));
    })
    .unwrap();
    draw(vcx);
}

fn assert_draft_untouched(win: WindowHandle<Ws>, vcx: &VisualTestContext) {
    win.read_with(vcx, |ws, cx| {
        assert_eq!(ws.workspace.composer.text, "keep-my-draft");
        assert_eq!(ws.composer_input.read(cx).text(), "keep-my-draft");
        assert!(ws.workspace.composer.attachments.is_empty());
        assert_eq!(cx.global::<Pcg>().0.tabs[0].draft, "keep-my-draft");
    })
    .unwrap();
}

#[gpui::test]
fn inline_edit_supports_slash_at_emoji_completions_and_escape_order(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = open(cx);
    seed_draft_and_catalogs(win, &mut vcx);
    let _ = rpcs(&mut rx);

    let one = prompt(win, &vcx, "One");
    act(win, &mut vcx, Ta::EditMessage(one));
    draw(&mut vcx);

    // 1. Slash `/` opens popover, keyboard navigation + Enter inserts without submitting.
    type_in(win, &mut vcx, "/");
    draw(&mut vcx);
    assert!(
        vcx.debug_bounds("composer-completion-popover").is_some(),
        "typing / in inline edit should open completion popover"
    );
    win.read_with(&vcx, |ws, _| {
        assert!(completion_open(ws));
        assert!(!ws.workspace.composer.completion_open);
    })
    .unwrap();
    vcx.simulate_keystrokes("down");
    draw(&mut vcx);
    let _ = rpcs(&mut rx);
    vcx.simulate_keystrokes("enter");
    draw(&mut vcx);
    win.read_with(&vcx, |ws, cx| {
        assert_eq!(ws.prompts.input.read(cx).text(), "/help ");
        assert!(
            slot(ws).is_some(),
            "Enter on completion must not submit edit"
        );
        // Matches `slash_at_glue::accept_completion_and_sync`: waits for `/help ` argument rows.
        let cp = &ws.prompts.edits[&ws.prompts.shown.unwrap()].completions;
        assert!(cp.completion_answers.waiting);
        assert!(cp.completion_items.is_empty());
    })
    .unwrap();
    // Advance debounce and return empty options -> popover closes cleanly without touching draft.
    vcx.background_executor
        .advance_clock(Duration::from_millis(80));
    vcx.run_until_parked();
    for (id, method, _) in rpcs(&mut rx) {
        if method.contains("slash") || method.contains("complete") {
            vcx.update(|_, cx| {
                cx.update_global::<Pcg, _>(|g, _| {
                    g.0.event(Event::Result {
                        id,
                        result: Ok(json!({"suggestions": [], "items": []})),
                    });
                });
            });
        }
    }
    draw(&mut vcx);
    assert!(!completion_open_in(win, &vcx));
    assert_draft_untouched(win, &vcx);

    // 2. Emoji `:` opens popover and Enter inserts the emoji and closes the popover.
    type_in(win, &mut vcx, "Launch :rock");
    draw(&mut vcx);
    assert!(vcx.debug_bounds("composer-completion-popover").is_some());
    vcx.simulate_keystrokes("enter");
    draw(&mut vcx);
    win.read_with(&vcx, |ws, cx| {
        assert_eq!(ws.prompts.input.read(cx).text(), "Launch 🚀 ");
        assert!(!completion_open(ws));
    })
    .unwrap();

    // 3. Builtin `@` opens popover, and Escape dismisses popover first, edit second.
    type_in(win, &mut vcx, "See @di");
    draw(&mut vcx);
    assert!(vcx.debug_bounds("composer-completion-popover").is_some());
    vcx.simulate_keystrokes("escape");
    draw(&mut vcx);
    assert!(vcx.debug_bounds("composer-completion-popover").is_none());
    win.read_with(&vcx, |ws, _| assert!(slot(ws).is_some()))
        .unwrap();

    // 4. Blur on a dirty edit dismisses the open popover while keeping the edit open.
    type_in(win, &mut vcx, "See @di");
    draw(&mut vcx);
    assert!(completion_open_in(win, &vcx));
    win.update(&mut vcx, |ws, _, cx| {
        on_input(ws, &ComposerInputEvent::FocusChanged(false), cx);
    })
    .unwrap();
    draw(&mut vcx);
    assert!(!completion_open_in(win, &vcx));
    win.read_with(&vcx, |ws, _| assert!(slot(ws).is_some()))
        .unwrap();

    // Second Escape (with popover closed) cancels the edit without touching the main draft.
    win.update(&mut vcx, |ws, _, cx| {
        on_input(ws, &ComposerInputEvent::Escape, cx);
    })
    .unwrap();
    draw(&mut vcx);
    win.read_with(&vcx, |ws, _| assert!(slot(ws).is_none()))
        .unwrap();
    assert_draft_untouched(win, &vcx);
}

fn completion_open_in(win: WindowHandle<Ws>, vcx: &VisualTestContext) -> bool {
    win.read_with(vcx, |ws, _| completion_open(ws)).unwrap()
}

#[gpui::test]
fn debounced_gateway_completion_never_overwrites_main_draft(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = open(cx);
    seed_draft_and_catalogs(win, &mut vcx);
    let _ = rpcs(&mut rx);

    let one = prompt(win, &vcx, "One");
    act(win, &mut vcx, Ta::EditMessage(one));
    draw(&mut vcx);

    type_in(win, &mut vcx, "Check @file:src");
    draw(&mut vcx);
    assert_draft_untouched(win, &vcx);

    // Advance past the 60ms debounce so `ask` invokes `Client::complete_at`.
    vcx.background_executor
        .advance_clock(Duration::from_millis(80));
    vcx.run_until_parked();
    draw(&mut vcx);

    let sent = rpcs(&mut rx);
    assert!(
        sent.iter()
            .any(|(_, m, _)| m.contains("complete") || m.contains("mention")),
        "expected debounced gateway completion request, got {sent:?}"
    );
    assert_draft_untouched(win, &vcx);
    win.read_with(&vcx, |ws, _| {
        assert!(!ws.workspace.composer.completion_open);
    })
    .unwrap();
}

#[gpui::test]
fn dropping_file_on_inline_edit_attaches_there_cancels_cleanly_and_sends_through_resend(
    cx: &mut TestAppContext,
) {
    let (win, mut vcx, mut rx) = open(cx);
    seed_draft_and_catalogs(win, &mut vcx);
    let _ = rpcs(&mut rx);

    let dir = std::env::temp_dir().join(format!(
        "wings-edit-drop-{}-{}",
        std::process::id(),
        "parity10"
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("spec.txt");
    std::fs::write(&file, "payload").unwrap();

    let two = prompt(win, &vcx, "Two");
    act(win, &mut vcx, Ta::EditMessage(two.clone()));
    draw(&mut vcx);

    let bubble = vcx
        .debug_bounds("aui_edit-composer-root")
        .expect("edit bubble");
    let drop_at = point(bubble.left() + wings_ui::scale::px(24.0), bubble.center().y);
    vcx.simulate_event(FileDropEvent::Entered {
        position: drop_at,
        paths: ExternalPaths([file.clone()].into_iter().collect()),
    });
    draw(&mut vcx);
    vcx.simulate_event(FileDropEvent::Submit { position: drop_at });
    draw(&mut vcx);

    win.read_with(&vcx, |ws, _| {
        let s = slot(ws).expect("edit stays open");
        assert_eq!(s.added, vec!["spec.txt".to_owned()]);
        assert!(s.can_send);
    })
    .unwrap();
    assert_draft_untouched(win, &vcx);
    assert!(
        rpcs(&mut rx).is_empty(),
        "dropping a file must not send RPCs before Send"
    );

    // Canceling drops the attachment and sends nothing, leaving the main draft untouched.
    act(win, &mut vcx, Ta::CancelEdit);
    draw(&mut vcx);
    win.read_with(&vcx, |ws, _| assert!(slot(ws).is_none()))
        .unwrap();
    assert_draft_untouched(win, &vcx);
    assert!(rpcs(&mut rx).is_empty());

    // Reopen, drop the file again, insert a workspace reference, and send -> file.attach -> mutate -> submit.
    act(win, &mut vcx, Ta::EditMessage(two));
    draw(&mut vcx);
    let bubble = vcx
        .debug_bounds("aui_edit-composer-root")
        .expect("edit bubble");
    let drop_at = point(bubble.left() + wings_ui::scale::px(24.0), bubble.center().y);
    vcx.simulate_event(FileDropEvent::Entered {
        position: drop_at,
        paths: ExternalPaths([file].into_iter().collect()),
    });
    draw(&mut vcx);
    vcx.simulate_event(FileDropEvent::Submit { position: drop_at });
    draw(&mut vcx);

    act(win, &mut vcx, Ta::SendEdit);
    draw(&mut vcx);
    let up = rpcs(&mut rx);
    assert_eq!(
        up.len(),
        1,
        "expected file.attach before rewind, got {up:?}"
    );
    assert_eq!(up[0].1, "file.attach");
    vcx.update(|_, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Result {
                id: up[0].0,
                result: Ok(json!({"attached": true, "ref_text": "@file:/up/spec.txt"})),
            });
        });
    });
    let cut = rpcs(&mut rx);
    assert_eq!(cut[0].1, "session.mutate");
    vcx.update(|_, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Result {
                id: cut[0].0,
                result: Ok(json!({"operation": "rewind"})),
            });
        });
    });
    let submit = rpcs(&mut rx);
    let prompt_req = submit
        .iter()
        .find(|(_, m, _)| m == "prompt.submit")
        .expect("prompt.submit");
    assert_eq!(prompt_req.2["text"], "@file:/up/spec.txt\n\nTwo");
    assert_draft_untouched(win, &vcx);
    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn large_paste_stays_inline_matching_desktop_user_edit_composer(cx: &mut TestAppContext) {
    let (win, mut vcx, _rx) = open(cx);
    seed_draft_and_catalogs(win, &mut vcx);

    let one = prompt(win, &vcx, "One");
    act(win, &mut vcx, Ta::EditMessage(one));
    draw(&mut vcx);

    let big = "x".repeat(5_000);
    vcx.write_to_clipboard(ClipboardItem::new_string(big.clone()));
    win.update(&mut vcx, |ws, w, cx| {
        ws.prompts.input.update(cx, |i, cx| {
            i.select_all();
            i.run_edit_command(wings_composer::context_menu::EditCommand::Paste, w, cx);
        });
    })
    .unwrap();
    draw(&mut vcx);

    win.read_with(&vcx, |ws, cx| {
        assert_eq!(ws.prompts.input.read(cx).text(), big);
        assert!(slot(ws).unwrap().added.is_empty());
    })
    .unwrap();
    assert_draft_untouched(win, &vcx);
}

#[gpui::test]
fn insert_reference_at_caret_spaces_around_words_without_touching_main_draft(
    cx: &mut TestAppContext,
) {
    let (win, mut vcx, _rx) = open(cx);
    seed_draft_and_catalogs(win, &mut vcx);

    let one = prompt(win, &vcx, "One");
    act(win, &mut vcx, Ta::EditMessage(one));
    draw(&mut vcx);

    win.update(&mut vcx, |ws, w, cx| {
        let input = ws.prompts.input.clone();
        crate::composer_menu_glue::insert_reference_at_caret(
            &input,
            "@file:src/lib.rs",
            Some(w),
            cx,
        );
    })
    .unwrap();
    draw(&mut vcx);

    win.read_with(&vcx, |ws, cx| {
        assert_eq!(ws.prompts.input.read(cx).text(), "One @file:src/lib.rs ");
    })
    .unwrap();
    assert_draft_untouched(win, &vcx);
}
