//! A diff the gateway colored for a terminal, from the live event to the drawn box.
use serde_json::json;
use wings_protocol::core::Chat;
use wings_transcript::cards::{count_diff_lines, tool_copy_payload};
use wings_transcript::find::search_messages;

use super::*;

const PATH: &str = "/srv/notes/body_after.md";
const RAW: &str = concat!(
    "  \u{250a} review diff\n",
    "\x1b[38;2;218;165;32ma//srv/notes/body_after.md \u{2192} b//srv/notes/body_after.md\x1b[0m\n",
    "\x1b[38;2;139;134;130m@@ -24,3 +24,3 @@\x1b[0m\n",
    "\x1b[38;2;184;134;11m - **Store outage:** access stays denied.\x1b[0m\n",
    "\x1b[38;2;255;255;255;48;2;119;20;20m-- **Docs:** old rule\x1b[0m\n",
    "\x1b[38;2;255;255;255;48;2;19;87;20m+- **Docs:** quartz\x1b[1mneedle\x1b[22m stays in the notes\x1b[0m",
);
const CLEAN: &str = concat!(
    "a//srv/notes/body_after.md \u{2192} b//srv/notes/body_after.md\n",
    "@@ -24,3 +24,3 @@\n",
    " - **Store outage:** access stays denied.\n",
    "-- **Docs:** old rule\n",
    "+- **Docs:** quartzneedle stays in the notes",
);

fn edited() -> Chat {
    let mut chat = Chat::default();
    chat.push("user", "Update the docs.".into());
    let args = json!({"path": PATH});
    let start = json!({"tool_id": "e1", "name": "patch", "context": PATH, "args": args});
    chat.receive(&json!({"type": "tool.start", "payload": start}));
    let done = json!({"tool_id": "e1", "name": "patch", "args": args, "inline_diff": RAW,
        "duration_s": 0.103, "result": {"success": true, "diff": CLEAN}});
    chat.receive(&json!({"type": "tool.complete", "payload": done}));
    chat
}

fn projected(chat: &Chat) -> Vec<TranscriptMessage> {
    let mut messages = crate::live_project_rows::project_rows(&chat.rows, 0);
    for m in &mut messages {
        m.work_open = true;
        for t in &mut m.tool_calls {
            t.work_open = true;
        }
    }
    messages
}

#[test]
fn a_colored_edit_opens_on_its_clean_diff() {
    let messages = projected(&edited());
    let item = &messages[1].tool_calls[0];
    assert!(item.expanded);
    assert_eq!(item.inline_diff.as_deref(), Some(CLEAN));
    assert_eq!(count_diff_lines(CLEAN), (1, 1));
    assert_eq!(
        tool_copy_payload(item).map(|(_, t)| t).as_deref(),
        Some(CLEAN)
    );
    assert_eq!(search_messages(&messages, "quartzneedle").len(), 1);
    assert!(search_messages(&messages, "38;2").is_empty());
    assert!(search_messages(&messages, "review diff").is_empty());
}

#[test]
fn any_call_with_a_diff_opens_on_it() {
    let mut chat = Chat::default();
    let done = json!({"tool_id": "k1", "name": "skill_manage", "args": {"name": "notes"},
        "inline_diff": RAW, "result": {"success": true}});
    chat.receive(&json!({"type": "tool.complete", "payload": done}));
    assert!(projected(&chat)[0].tool_calls[0].expanded);
}

#[test]
fn a_diff_held_raw_in_memory_is_drawn_clean() {
    let mut chat = edited();
    chat.rows[1].tool.as_mut().unwrap().inline_diff = Some(RAW.into());
    let messages = projected(&chat);
    assert_eq!(
        messages[1].tool_calls[0].inline_diff.as_deref(),
        Some(CLEAN)
    );
}

#[test]
fn the_changed_files_list_and_review_get_the_clean_diff() {
    let mut messages = projected(&edited());
    let edits = crate::content_cards_glue::turn_edits(&messages);
    assert_eq!((edits[0].added, edits[0].removed), (1, 1));
    assert_eq!(edits[0].diffs, [CLEAN]);
    // A result kept as the gateway sent it is cleaned too.
    let item = &mut messages[1].tool_calls[0];
    item.inline_diff = None;
    for key in ["inline_diff", "diff"] {
        messages[1].tool_calls[0].result_json = Some(json!({key: RAW}).to_string());
        let edits = crate::content_cards_glue::turn_edits(&messages);
        assert_eq!(edits[0].diffs, [CLEAN], "{key}");
    }
    messages.push(msg("end", MessageRole::Assistant, "Done."));
    crate::content_cards_glue::add_cards(&mut messages, false);
    let file = &messages[2].changed_files[0];
    assert_eq!((file.added, file.removed), (1, 1));
}

#[gpui::test]
fn the_box_shows_counts_and_finds_selects_and_copies_clean_text(cx: &mut gpui::TestAppContext) {
    let (win, mut vcx) = open_ws(cx, projected(&edited()));
    pump_n(&mut vcx, 3);
    assert!(vcx.debug_bounds("transcript-tool-diff").is_some());
    assert!(vcx.debug_bounds("transcript-tool-diff-stats").is_some());
    assert!(vcx.debug_bounds("transcript-tool-duration").is_none());
    let blocks: Vec<String> = win
        .read_with(&vcx, |ws, _| {
            let all = ws.workspace.transcript.selection.debug_block_bounds();
            all.into_iter().map(|(_, t, _)| t).collect()
        })
        .unwrap();
    assert!(
        blocks.iter().any(|t| t == "- **Docs:** old rule"),
        "{blocks:?}"
    );
    for gone in ["38;2", "review diff", "@@", PATH] {
        assert!(
            !blocks.iter().any(|t| t.contains(gone)),
            "{gone}: {blocks:?}"
        );
    }

    let (from, to) = block_center_span(win, &vcx, "quartzneedle").expect("selectable line");
    drag_across(&mut vcx, from, to);
    let picked = win
        .read_with(&vcx, |ws, _| {
            let t = &ws.workspace.transcript;
            t.selection.selected_text(&t.messages)
        })
        .unwrap();
    assert!(picked.contains("quartzneedle"), "{picked:?}");

    let copy = vcx
        .debug_bounds("transcript-tool-copy")
        .expect("copy control");
    let at = point(copy.origin.x - px(10.0), copy.origin.y + px(10.0));
    vcx.simulate_mouse_move(at, None, Modifiers::none());
    pump(&mut vcx);
    vcx.simulate_click(at, Modifiers::none());
    pump(&mut vcx);
    let clip = vcx.read(|app| app.read_from_clipboard().and_then(|c| c.text()));
    assert_eq!(clip.as_deref(), Some(CLEAN), "{copy:?}");

    send(win, &mut vcx, "secondary-f");
    pump(&mut vcx);
    win.update(&mut vcx, |ws, _, cx| {
        ws.find
            .input
            .update(cx, |inp, cx| inp.set_text("quartzneedle", cx));
        super::super::super::apply_query(ws, "quartzneedle".into(), true, cx);
    })
    .unwrap();
    pump_n(&mut vcx, 2);
    let marks = win
        .read_with(&vcx, |ws, _| {
            debug_painted_marks(&ws.workspace.transcript.selection).len()
        })
        .unwrap();
    assert_eq!(marks, 1);
}

#[test]
fn colored_tool_output_is_drawn_found_and_copied_plain() {
    let out = "\x1b[32mbuild\x1b[0m finished without errors";
    let plain = "build finished without errors";
    for (name, result, hits) in [
        ("terminal", json!({"output": out, "exit_code": 0}), 1),
        ("execute_code", json!({"stdout": out, "stderr": out}), 2),
        ("execute_code", json!(out), 1),
        ("custom_tool", json!({"content": out}), 1),
    ] {
        let mut chat = Chat::default();
        let done =
            json!({"tool_id": "o1", "name": name, "args": {"command": "make"}, "result": result});
        chat.receive(&json!({"type": "tool.complete", "payload": done}));
        let messages = projected(&chat);
        let item = &messages[0].tool_calls[0];
        let shown = [&item.stdout, &item.stderr].into_iter().flatten();
        let shown: Vec<&String> = shown.chain(&item.summary_lines).collect();
        assert!(shown.iter().any(|t| *t == plain), "{name}: {shown:?}");
        assert!(
            shown.iter().all(|t| !t.contains("32m")),
            "{name}: {shown:?}"
        );
        assert_eq!(search_messages(&messages, plain).len(), hits, "{name}");
        let copied = tool_copy_payload(item).unwrap().1;
        assert!(copied.starts_with(plain), "{name}: {copied:?}");
    }
}
