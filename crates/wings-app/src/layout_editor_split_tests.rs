//! Applying a layout while a split is already open must preserve unfinished
//! work in non-front panes, keep surviving panes mounted, pause hidden slow
//! openings, and never leak text, sends, or files into another chat.
use super::*;
use crate::layout_editor::grid::{grid_to_tree, init_columns, init_grid, init_rows};
use crate::layout_editor::presets::LayoutPreset;
use gpui::{EntityInputHandler, VisualTestContext, px};
use wings_composer::model::ComposerAction;
use wings_protocol::core::Attachment;
use wings_protocol::core::queue::QueuedPrompt;
use wings_transcript::approval_state::ApprovalUiAction;

fn preset(id: &str, grid: Option<crate::layout_editor::grid::GridNode>) -> LayoutPreset {
    LayoutPreset {
        id: id.into(),
        name: id.into(),
        sidebar_open: true,
        right_open: false,
        flipped: false,
        grid,
    }
}

fn draw(v: &mut VisualTestContext) {
    v.update(|w, app| {
        w.refresh();
        w.draw(app).clear(app);
    });
    v.run_until_parked();
}

fn view_of(cx: &TestAppContext, name: &str) -> u64 {
    cx.read_global::<Pcg, _>(|g, _| {
        g.0.tabs
            .iter()
            .find(|t| t.chat.stored == name)
            .unwrap()
            .view_id
    })
}

fn apply(v: &mut VisualTestContext, win: gpui::WindowHandle<Ws>, p: &LayoutPreset) {
    win.update(v, |ws, w, cx| {
        crate::layout_editor::apply_preset(ws, p, w, cx);
    })
    .unwrap();
    draw(v);
}

#[gpui::test]
fn apply_grid_4_to_2_preserves_non_front_work_and_pauses_slow_opening(cx: &mut TestAppContext) {
    let mut window = saved(&["a", "b", "c", "d"], 0, &[]);
    window.tabs[0].agent = "ops".into();
    window.tabs[1].agent = "ops".into();
    let mut rig = launch(cx, "le-4to2", vec![divided(window, Edge::Right)], true);
    let win = rig.main;
    sync(cx, win);

    // Hold c's resume (slow opening) and reply to a, b, d.
    let mut held_c = Vec::new();
    let mut replies = Vec::new();
    while let Ok(cmd) = rig.wire.try_recv() {
        if let Command::Rpc {
            id, method, params, ..
        } = cmd
            && method == "session.resume"
        {
            let key = params["session_id"].as_str().unwrap().to_owned();
            if key == "c" {
                held_c.push(id);
            } else {
                replies.push(Event::Result {
                    id,
                    result: Ok(json!({
                        "session_id": format!("rt:{key}"),
                        "stored_session_id": key,
                        "messages": (0..12).map(|i| json!({
                            "row_id": 100 + i,
                            "role": if i % 2 == 0 { "user" } else { "assistant" },
                            "content": if i == 0 { "Original".into() } else { format!("line {i} for {key}") }
                        })).collect::<Vec<_>>()
                    })),
                });
            }
        }
    }
    events(&rig, cx, replies);
    sync(cx, win);

    // Move to a 4-pane grid so all 4 chats (a, b, c, d) are mounted, with a in front.
    let mut v = VisualTestContext::from_window(win.into(), cx);
    let p4 = preset("user-quad", grid_to_tree(&init_grid(4)));
    apply(&mut v, win, &p4);
    // Reply to any resume sent when mounting c/d (still holding c!).
    let mut replies2 = Vec::new();
    while let Ok(cmd) = rig.wire.try_recv() {
        if let Command::Rpc {
            id, method, params, ..
        } = cmd
            && method == "session.resume"
        {
            let key = params["session_id"].as_str().unwrap().to_owned();
            if key == "c" {
                held_c.push(id);
            } else {
                replies2.push(Event::Result {
                    id,
                    result: Ok(json!({
                        "session_id": format!("rt:{key}"),
                        "stored_session_id": key,
                        "messages": (0..12).map(|i| json!({
                            "row_id": 100 + i,
                            "role": if i % 2 == 0 { "user" } else { "assistant" },
                            "content": if i == 0 { "Original".into() } else { format!("line {i} for {key}") }
                        })).collect::<Vec<_>>()
                    })),
                });
            }
        }
    }
    if !replies2.is_empty() {
        events(&rig, &mut v, replies2);
        sync(&mut v, win);
        draw(&mut v);
    }

    assert_eq!(
        win.read_with(&v, |ws, _| ws
            .live
            .splits
            .as_ref()
            .unwrap()
            .tree
            .panes()
            .len())
            .unwrap(),
        4
    );

    // Queue a message in slow-opening non-front pane c (must stay unparked while visible).
    let chat_c = pane(&rig, "c", &v);
    v.update(|w, cx| w.focus(&chat_c.read(cx).composer_input.focus_handle(cx), cx));
    v.simulate_input("wait for c");
    v.simulate_keystrokes("enter");
    v.run_until_parked();

    // Seed non-front pane d with: clarify question, queued message, staged file, running stream.
    let vd = view_of(&v, "d");
    let va = view_of(&v, "a");
    let vb = view_of(&v, "b");
    let d_gen = v.update(|_, cx| {
        let g = cx.global_mut::<Pcg>();
        let at = g.0.index_of(vd).unwrap();
        let t = &mut g.0.tabs[at];
        let exec_gen = t.chat.generation;
        t.chat.ask(
            json!("p0"),
            Some(exec_gen),
            false,
            json!({"question": "Where?"}),
        );
        t.queue.entries.push(QueuedPrompt {
            id: "q1".into(),
            text: "waiting".into(),
            ..Default::default()
        });
        t.invalidate_pane();
        g.0.stage_files(
            vd,
            vec![Attachment::Bytes {
                name: "note.txt".into(),
                data: b"keep-note".to_vec(),
            }],
            || {},
        );
        exec_gen
    });
    // Drain staged file + send a streaming delta and an approval card to d.
    for _ in 0..50 {
        v.update(|_, cx| {
            let _ = cx.global_mut::<Pcg>().0.poll_files();
        });
        if v.read_global::<Pcg, _>(|g, _| {
            !g.0.tabs[g.0.index_of(vd).unwrap()].edit_files().is_empty()
        }) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    events(
        &rig,
        &mut v,
        vec![
            Event::Notification {
                method: "event".into(),
                params: json!({
                    "type": "message.start",
                    "session_id": "rt:d",
                    "payload": {"execution_generation": d_gen}
                }),
            },
            Event::Notification {
                method: "event".into(),
                params: json!({
                    "type": "message.delta",
                    "session_id": "rt:d",
                    "payload": {"text": "stream-in-d", "execution_generation": d_gen}
                }),
            },
            Event::Notification {
                method: "event".into(),
                params: json!({
                    "type": "approval.request",
                    "session_id": "rt:d",
                    "payload": {
                        "prompt_id": "appr-d",
                        "kind": "approval",
                        "command": "check",
                        "choices": ["once", "deny"],
                        "execution_generation": d_gen
                    }
                }),
            },
        ],
    );
    sync(&mut v, win);
    draw(&mut v);

    let chat_d = pane(&rig, "d", &v);
    let (clarify_key, edited_prompt, had_deny) = v.update(|w, cx| {
        chat_d.update(cx, |ws, cx| {
            let msg_id = ws.workspace.transcript.messages[0].id.clone();
            ws.handle_transcript_action_in(TranscriptAction::EditMessage(msg_id), w, cx);
            ws.prompts
                .input
                .update(cx, |i, cx| i.replace_text_in_range(None, " changed", w, cx));
            let edited = ws.prompts.input.read(cx).text().to_owned();
            ws.handle_composer_action_in(ComposerAction::EditQueuedMessage("q1".into()), w, cx);
            ws.composer_input
                .update(cx, |i, cx| i.replace_text_in_range(None, " longer", w, cx));
            crate::workspace::find_glue::open_or_refocus(ws, w, cx);
            ws.find
                .input
                .update(cx, |i, cx| i.replace_text_in_range(None, "needle", w, cx));
            let card = ws
                .workspace
                .transcript
                .messages
                .iter()
                .find_map(|m| m.clarify.as_ref())
                .unwrap();
            let key = (card.id.clone(), card.questions[0].qid.clone());
            crate::clarify_input_glue::focus(ws, key.0.clone(), key.1.clone(), Some(w), cx);
            ws.clarify_input
                .update(cx, |i, cx| i.replace_text_in_range(None, "part way", w, cx));
            // Half-filled approval deny reason if the approval card accepts one.
            let mut had_deny = false;
            if let Some(appr) = ws
                .workspace
                .transcript
                .messages
                .iter()
                .find_map(|m| m.approval.as_ref())
                .cloned()
            {
                crate::approval_glue::handle_ui(
                    ws,
                    ApprovalUiAction::BeginDeny(appr.id),
                    Some(w),
                    cx,
                );
                if ws.workspace.transcript.approval_ui.denying.is_some()
                    && let Some((input, _)) = &ws.approval.input
                {
                    input.update(cx, |i, cx| i.set_text("not now", cx));
                    had_deny = true;
                }
            }
            // Start an async file read right before hiding d.
            crate::workspace_mutations::paste_image::stage_live_items(
                ws,
                vd,
                vec![Attachment::Bytes {
                    name: "later.txt".into(),
                    data: b"in-flight".to_vec(),
                }],
                cx,
            );
            (key, edited, had_deny)
        })
    });
    v.run_until_parked();

    // Put a back in front so both c and d are non-front panes.
    act(&mut v, win, Act::SelectTab("a".into()));
    sync(&mut v, win);
    draw(&mut v);
    let a_id_before = pane(&rig, "a", &v).entity_id();
    let b_id_before = pane(&rig, "b", &v).entity_id();

    let c_parked = |cx: &TestAppContext| {
        cx.read_global::<Pcg, _>(|g, _| {
            g.0.tabs
                .iter()
                .find(|t| t.chat.stored == "c")
                .unwrap()
                .queue
                .parked
        })
    };
    assert!(!c_parked(&v), "c is still on screen in 4-pane grid");
    while rig.wire.try_recv().is_ok() {}

    // 4 panes -> 2 zones (c and d leave the screen; a and b stay on screen).
    let p2 = preset("user-pair", grid_to_tree(&init_columns(2)));
    apply(&mut v, win, &p2);
    assert_eq!(
        win.read_with(&v, |ws, _| ws
            .live
            .splits
            .as_ref()
            .unwrap()
            .tree
            .panes()
            .len())
            .unwrap(),
        2
    );
    // Surviving panes keep their live editor entity.
    assert_eq!(pane(&rig, "a", &v).entity_id(), a_id_before);
    assert_eq!(pane(&rig, "b", &v).entity_id(), b_id_before);
    // Hidden slow-opening pane c must be paused immediately (d17426847 rule).
    assert!(c_parked(&v), "4->2 must pause hidden slow-opening chat c");

    // Answering c's resume while hidden must NOT submit c's waiting prompt.
    let c_replies: Vec<_> = held_c
        .into_iter()
        .map(|id| Event::Result {
            id,
            result: Ok(json!({"session_id": "rt:c", "stored_session_id": "c", "messages": []})),
        })
        .collect();
    if !c_replies.is_empty() {
        events(&rig, &mut v, c_replies);
        sync(&mut v, win);
    }
    let submits: usize = std::iter::from_fn(|| rig.wire.try_recv().ok())
        .filter(|c| matches!(c, Command::Rpc { method, .. } if method == "prompt.submit"))
        .count();
    assert_eq!(submits, 0, "no prompt.submit may fire during 4->2");

    // Wait for d's in-flight file read to finish on root window (even though d's pane is hidden!).
    for _ in 0..80 {
        v.run_until_parked();
        let names: Vec<String> = v.read_global::<Pcg, _>(|g, _| {
            g.0.tabs[g.0.index_of(vd).unwrap()]
                .edit_files()
                .iter()
                .map(|f| f.name.clone())
                .collect()
        });
        if names.iter().any(|n| n == "later.txt") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }

    // Nothing from d leaked into a or b.
    for other in ["a", "b"] {
        pane(&rig, other, &v).read_with(&v, |ws, cx| {
            assert!(!ws.workspace.transcript.find.open, "find leaked to {other}");
            assert!(ws.prompts.shown.is_none(), "prompt edit leaked to {other}");
            assert!(
                ws.workspace.transcript.clarify_drafts.is_empty(),
                "clarify leaked to {other}"
            );
            assert_eq!(
                ws.composer_input.read(cx).text(),
                "",
                "draft leaked to {other}"
            );
        });
    }
    v.read_global::<Pcg, _>(|g, _| {
        assert!(g.0.tabs[g.0.index_of(va).unwrap()].edit_files().is_empty());
        assert!(g.0.tabs[g.0.index_of(vb).unwrap()].edit_files().is_empty());
    });

    // Bring d back via 2 -> 4 and verify every piece of d's unfinished work survived.
    apply(&mut v, win, &p4);
    let back_d = pane(&rig, "d", &v);
    back_d.read_with(&v, |ws, cx| {
        assert!(ws.prompts.shown.is_some(), "d inline prompt edit lost");
        assert_eq!(ws.prompts.input.read(cx).text(), edited_prompt);
        assert!(ws.workspace.transcript.find.open, "d Find lost");
        assert_eq!(ws.workspace.transcript.find.query, "needle");
        assert_eq!(
            ws.workspace
                .transcript
                .clarify_drafts
                .get(&clarify_key)
                .map(String::as_str),
            Some("part way"),
            "d clarify draft lost"
        );
        assert_eq!(
            ws.workspace.composer.queue_ui.editing_id.as_deref(),
            Some("q1")
        );
        assert_eq!(ws.composer_input.read(cx).text(), "waiting longer");
        if had_deny {
            assert_eq!(
                ws.approval.input.as_ref().unwrap().0.read(cx).text(),
                "not now",
                "d approval deny reason lost"
            );
        }
    });
    v.read_global::<Pcg, _>(|g, _| {
        let td = &g.0.tabs[g.0.index_of(vd).unwrap()];
        let prior: Vec<&str> = td
            .queue
            .editing
            .as_ref()
            .expect("d queue edit lost")
            .prior_files
            .iter()
            .map(|f| f.name.as_str())
            .collect();
        assert!(
            prior.contains(&"note.txt"),
            "d prior draft note.txt lost: {prior:?}"
        );
        let names: Vec<&str> = td.edit_files().iter().map(|f| f.name.as_str()).collect();
        assert!(
            names.contains(&"later.txt"),
            "d in-flight later.txt lost: {names:?}"
        );
        assert!(td.chat.stream.is_some(), "d running stream lost");
    });

    // Same count (4 -> 4 rows) keeps all 4 live editor entities and sends nothing.
    let d_id_4 = back_d.entity_id();
    let p4r = preset("user-quad-rows", grid_to_tree(&init_rows(4)));
    apply(&mut v, win, &p4r);
    assert_eq!(pane(&rig, "d", &v).entity_id(), d_id_4);

    // Reset (4 -> 1) keeps d's unfinished work when d is selected in flat mode.
    win.update(&mut v, |ws, w, cx| {
        crate::layout_editor::reset_layout(ws, w, cx);
    })
    .unwrap();
    draw(&mut v);
    assert!(win.read_with(&v, |ws, _| ws.live.splits.is_none()).unwrap());
    act(&mut v, win, Act::SelectTab("d".into()));
    draw(&mut v);
    win.read_with(&v, |ws, cx| {
        assert!(
            ws.prompts.shown.is_some(),
            "d inline prompt edit lost on Reset"
        );
        assert_eq!(ws.prompts.input.read(cx).text(), edited_prompt);
        assert_eq!(ws.workspace.transcript.find.query, "needle");
        assert_eq!(
            ws.workspace
                .transcript
                .clarify_drafts
                .get(&clarify_key)
                .map(String::as_str),
            Some("part way"),
        );
        assert_eq!(ws.composer_input.read(cx).text(), "waiting longer");
    })
    .unwrap();
    let _ = px(0.0);
}

#[gpui::test]
fn same_count_split_keeps_non_front_scroll_and_does_not_pause_visible_opening(
    cx: &mut TestAppContext,
) {
    let mut window = saved(&["a", "b"], 0, &[]);
    window.tabs[1].agent = "ops".into();
    let rig = launch(cx, "le-2to2", vec![divided(window, Edge::Right)], true);
    let win = rig.main;
    sync(cx, win);
    let mut v = VisualTestContext::from_window(win.into(), cx);
    draw(&mut v);
    let b_before = pane(&rig, "b", &v);
    let b_id = b_before.entity_id();
    v.update(|w, cx| w.focus(&b_before.read(cx).composer_input.focus_handle(cx), cx));
    v.simulate_input("stay visible b");
    v.simulate_keystrokes("enter");
    v.run_until_parked();
    act(&mut v, win, Act::SelectTab("a".into()));
    sync(&mut v, win);
    // Switch from 2 columns to 2 rows: b stays visible and must NOT be paused.
    let p2r = preset("user-rows2", grid_to_tree(&init_rows(2)));
    apply(&mut v, win, &p2r);
    assert_eq!(pane(&rig, "b", &v).entity_id(), b_id);
    let parked = v.read_global::<Pcg, _>(|g, _| {
        g.0.tabs
            .iter()
            .find(|t| t.chat.stored == "b")
            .unwrap()
            .queue
            .parked
    });
    assert!(!parked, "visible pane b must not be paused on 2->2");
}

#[gpui::test]
fn floating_card_and_zone_editor_typing_in_split_pane(cx: &mut TestAppContext) {
    let mut rig = launch(
        cx,
        "le-split-type",
        vec![divided(saved(&["a", "b"], 0, &[]), Edge::Right)],
        true,
    );
    let win = rig.main;
    resume(&mut rig, cx);
    sync(cx, win);
    let mut v = VisualTestContext::from_window(win.into(), cx);
    draw(&mut v);
    let chat_a = pane(&rig, "a", &v);
    v.update(|w, cx| {
        chat_a.update(cx, |ws, cx| {
            ws.composer_input
                .update(cx, |i, cx| i.set_text("draft-a", cx));
            ws.workspace.composer.text = "draft-a".into();
        });
        w.focus(&chat_a.read(cx).composer_input.focus_handle(cx), cx);
    });
    win.update(&mut v, |ws, w, cx| crate::layout_editor::open(ws, w, cx))
        .unwrap();
    draw(&mut v);
    // Floating card alone stays modeless: typing lands in split pane a.
    v.simulate_input(" +");
    v.run_until_parked();
    assert_eq!(
        pane(&rig, "a", &v).read_with(&v, |ws, cx| ws.composer_input.read(cx).text().to_owned()),
        "draft-a +"
    );
    // Zone editor blocks same-frame and next-frame typing and Enter (no prompt.submit).
    while rig.wire.try_recv().is_ok() {}
    win.update(&mut v, |ws, w, cx| {
        crate::layout_editor::open_zone_editor(ws, w, cx)
    })
    .unwrap();
    v.simulate_input("oops");
    v.simulate_keystrokes("enter");
    v.run_until_parked();
    draw(&mut v);
    v.simulate_keystrokes("x enter");
    v.run_until_parked();
    assert_eq!(
        pane(&rig, "a", &v).read_with(&v, |ws, cx| ws.composer_input.read(cx).text().to_owned()),
        "draft-a +"
    );
    let submits: usize = std::iter::from_fn(|| rig.wire.try_recv().ok())
        .filter(|c| matches!(c, Command::Rpc { method, .. } if method == "prompt.submit"))
        .count();
    assert_eq!(submits, 0);
}
