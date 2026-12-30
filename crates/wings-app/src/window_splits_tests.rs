use super::*;
#[path = "chat_entry_tests.rs"]
mod entry;
#[path = "chat_light_tests.rs"]
mod light;
#[path = "chat_recover_tests.rs"]
mod recover;
#[path = "chat_unfinished_tests.rs"]
mod unfinished;
#[path = "chat_fin_update_tests.rs"]
mod update_fin;

#[gpui::test]
fn held_editors_cannot_write_across_rebind_or_reconnect(cx: &mut TestAppContext) {
    use gpui::EntityInputHandler;
    let first = divided(saved(&["a", "b"], 1, &[]), Edge::Right);
    let rig = launch(cx, "split-retire", vec![first], true);
    sync(cx, rig.main);
    let chats = rig
        .main
        .read_with(cx, |ws, _| {
            let host = ws.live.splits.as_ref().unwrap().host.as_ref().unwrap();
            ["a", "b"].map(|id| host.chat(ws.live.tab_view_ids[id]))
        })
        .unwrap();
    let late = |index: usize, cx: &mut TestAppContext| {
        let mut v = gpui::VisualTestContext::from_window(rig.main.into(), cx);
        v.update(|w, cx| {
            chats[index].update(cx, |ws, cx| {
                ws.composer_input.update(cx, |input, cx| {
                    input.replace_text_in_range(None, "late", w, cx)
                });
            })
        });
        v.run_until_parked();
    };
    cx.update_global::<Pcg, _>(|g, _| {
        let a = g.0.tabs.iter_mut().find(|t| t.chat.stored == "a").unwrap();
        a.binding += 1;
    });
    late(0, cx);
    rig.main
        .update(cx, |ws, _, _| {
            crate::live_project::live_project_glue::bump_connection_generation(ws);
        })
        .unwrap();
    late(1, cx);
    cx.read_global::<Pcg, _>(|g, _| {
        let drafts: Vec<_> = g.0.tabs.iter().map(|t| t.draft.as_str()).collect();
        assert_eq!(drafts, ["", ""]);
    });
}

#[gpui::test]
fn drag_to_an_edge_then_stack_in_the_other_chat(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, VisualTestContext, point, px};
    let window = divided(saved(&["a", "b", "c"], 2, &[]), Edge::Right);
    let rig = launch(cx, "split-drag", vec![window], true);
    sync(cx, rig.main);
    let mut v = VisualTestContext::from_window(rig.main.into(), cx);
    let drag = |v: &mut VisualTestContext, edge: bool| {
        let from = v.debug_bounds("portal-tab-c").expect("source").center();
        let target = rig
            .main
            .read_with(v, |ws, cx| {
                let host = ws.live.splits.as_ref().unwrap().host.as_ref().unwrap();
                let id = if edge { "a" } else { "b" };
                let view = *ws.live.tab_view_ids.get(id).unwrap();
                host.chat(view).read(cx).transcript_scroll.bounds()
            })
            .unwrap();
        assert!(!target.is_empty(), "{target:?}");
        let to = if edge {
            point(target.left() + px(8.), target.center().y)
        } else {
            target.center()
        };
        v.simulate_mouse_move(from, None, Modifiers::none());
        v.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
        v.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::none());
        v.run_until_parked();
        assert_eq!(v.debug_bounds("split-drop-Left").is_some(), edge);
        v.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
        v.run_until_parked();
        assert!(v.debug_bounds("split-drop-Left").is_none());
    };
    drag(&mut v, true);
    assert_eq!(
        arrangement(&cx.update(saved_now)[GATEWAY][0]).on_screen(),
        ["default/c", "default/a", "default/b"]
    );
    drag(&mut v, false);
    let file = cx.update(saved_now);
    let tree = arrangement(&file[GATEWAY][0]);
    assert_eq!(tree.on_screen(), ["default/a", "default/c"]);
    assert_eq!(tree.panes()[1].tabs().len(), 2);
}

#[gpui::test]
fn group_cycle_and_close_keep_the_other_chats(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, VisualTestContext};
    let first = divided(saved(&["a", "b", "c"], 2, &[]), Edge::Right);
    let mut rig = launch(cx, "split-groups", vec![first], true);
    assert_eq!(asked(&mut rig), ["c", "a"]);
    rig.main
        .update(cx, |ws, w, cx| {
            w.focus(&ws.focus, cx);
            cx.notify();
        })
        .unwrap();
    sync(cx, rig.main);
    assert!(asked(&mut rig).is_empty());
    press(cx, rig.main, "ctrl-tab");
    assert_eq!(strip(cx, rig.main), ["a", "*b", "c"]);
    assert_eq!(asked(&mut rig), ["b"]);
    let mut vcx = VisualTestContext::from_window(rig.main.into(), cx);
    let at = vcx
        .debug_bounds("close-chat-group")
        .expect("close the right pane")
        .center();
    vcx.simulate_mouse_move(at, None, Modifiers::none());
    vcx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
    vcx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
    vcx.run_until_parked();
    assert_eq!(strip(cx, rig.main), ["*a", "b", "c"]);
    assert!(vcx.debug_bounds("close-chat-group").is_none());
    let file = cx.update(saved_now);
    let saved = &file[GATEWAY][0];
    assert!(saved.splits.is_none());
    assert_eq!(saved.tabs.len(), 3);
    assert_eq!(saved.front, Some(0));
    assert!(asked(&mut rig).is_empty());
}

use crate::tabs_file::split_id;
use wings_shell::split_layout::{Edge, Place, SplitLayout};
#[gpui::test]
fn a_change_in_one_chat_leaves_three_other_panes_cached(cx: &mut TestAppContext) {
    let mut window = saved(&["a", "b", "c", "d"], 0, &[]);
    let [a, b, c, d] = [0, 1, 2, 3].map(|i| split_id(&window.tabs[i]));
    let mut layout = SplitLayout::new(Some(a.clone()));
    layout.open(&b, None, Place::Edge(Edge::Right));
    layout.open(&c, layout.pane_of(&a), Place::Edge(Edge::Bottom));
    layout.open(&d, layout.pane_of(&b), Place::Edge(Edge::Bottom));
    window.splits = Some(layout.save());
    let mut rig = launch(cx, "four-chats", vec![window], true);
    sync(cx, rig.main);
    cx.update_global::<Pcg, _>(|g, _| {
        let mut count = 0;
        while let Ok(cmd) = rig.wire.try_recv() {
            if let Command::Rpc {
                id, method, params, ..
            } = cmd
                && method == "session.resume"
            {
                let chat = params["session_id"].as_str().unwrap();
                g.0.event(Event::Result {
                    id,
                    result: Ok(json!({
                        "session_id":format!("rt:{chat}"),"stored_session_id":chat,
                        "messages":[{"role":"user","content":format!("Question {chat}")}],
                        "running":false
                    })),
                });
                count += 1;
            }
        }
        assert_eq!(count, 4);
    });
    sync(cx, rig.main);
    let receive = |cx: &mut TestAppContext, kind: &str, payload: serde_json::Value| {
        rig.main
            .update(cx, |ws, w, cx| {
                cx.global_mut::<Pcg>().0.event(Event::Notification {
                    method: "event".into(),
                    params: json!({"type":kind,"session_id":"rt:d","payload":payload}),
                });
                crate::live_client::live_pump::apply_drained(ws, true, None, false, false, w, cx);
            })
            .unwrap();
        cx.run_until_parked();
    };
    receive(cx, "message.start", json!({}));
    receive(cx, "message.delta", json!({"text":"First"}));
    let counts = |cx: &TestAppContext| {
        rig.main
            .read_with(cx, |root, cx| {
                let host = root.live.splits.as_ref().unwrap().host.as_ref().unwrap();
                let mut result = [0; 4];
                for (i, tab) in cx.global::<Pcg>().0.tabs.iter().enumerate() {
                    result[i] = host.chat(tab.view_id).read(cx).panes.chat.read(cx).draws;
                }
                result
            })
            .unwrap()
    };
    let initial = counts(cx);
    assert!(initial.iter().all(|count| *count > 0), "{initial:?}");
    let before = wings_ui::work::so_far();
    receive(cx, "message.delta", json!({"text":" and last"}));
    let after = wings_ui::work::so_far();
    rig.main
        .read_with(cx, |root, cx| {
            let host = root.live.splits.as_ref().unwrap().host.as_ref().unwrap();
            let client = &cx.global::<Pcg>().0;
            assert_eq!(client.chat.id, "rt:a");
            for t in &client.tabs {
                let guest = host.chat(t.view_id);
                let rows = &guest.read(cx).workspace.transcript.messages;
                let expected = if t.chat.stored == "d" {
                    "First and last".to_owned()
                } else {
                    format!("Question {}", t.chat.stored)
                };
                assert_eq!(rows.last().unwrap().content, expected);
            }
        })
        .unwrap();
    let drawn = counts(cx);
    let delta: [u64; 4] = std::array::from_fn(|i| drawn[i] - initial[i]);
    eprintln!("chat draws by slot: {delta:?}");
    assert_eq!(&delta[..3], &[0, 0, 0]);
    assert!(delta[3] > 0);
    assert_eq!(after.chat_builds - before.chat_builds, delta[3]);
    receive(cx, "session.title", json!({"title":"New heading"}));
    rig.main
        .read_with(cx, |root, cx| {
            let host = root.live.splits.as_ref().unwrap().host.as_ref().unwrap();
            let c = &cx.global::<Pcg>().0;
            assert_eq!(c.tabs[3].chat.title, "New heading");
            let pane = host.chat(c.tabs[3].view_id);
            assert_eq!(
                pane.read(cx).workspace.transcript.session_title,
                "New heading"
            );
        })
        .unwrap();
    assert_eq!(&counts(cx)[..3], &drawn[..3]);
    let pane = rig
        .main
        .read_with(cx, |root, cx| {
            let host = root.live.splits.as_ref().unwrap().host.as_ref().unwrap();
            host.chat(cx.global::<Pcg>().0.tabs[3].view_id)
        })
        .unwrap();
    let generation = cx.read_global::<Pcg, _>(|g, _| g.0.tabs[3].chat.generation);
    let update = |cx: &mut TestAppContext, kind: &str, body: serde_json::Value| {
        let old = counts(cx);
        receive(cx, kind, body);
        let new = counts(cx);
        assert_eq!(&new[..3], &old[..3], "unrelated redraw for {kind}");
        assert!(new[3] > old[3], "missed update {kind}");
    };
    update(cx, "session.info", json!({"model":"model-b"}));
    pane.read_with(cx, |ws, _| {
        assert_eq!(ws.workspace.composer.model_id, "model-b")
    });
    update(cx, "session.info", json!({"reasoning_effort":"high"}));
    pane.read_with(cx, |ws, _| {
        assert_eq!(
            ws.workspace
                .composer
                .model_picker
                .p2
                .active_effort_requested
                .as_deref(),
            Some("high")
        )
    });
    update(
        cx,
        "session.usage",
        json!({"last_prompt_tokens":123,"context_length":1024}),
    );
    pane.read_with(cx, |ws, _| {
        assert_eq!(ws.shell.status_bar.context_used, Some(123))
    });
    update(
        cx,
        "background.updated",
        json!({"processes":[{"process_id":"bg","command":"build","running":true}]}),
    );
    pane.read_with(cx, |ws, _| {
        assert_eq!(ws.workspace.composer.background_task_count, 1)
    });
    for text in ["first", "other"] {
        update(
            cx,
            "session.info",
            json!({"pending":[{"admission_id":"pending","status":"queued","text":text,"sequence":1}]}),
        );
        pane.read_with(cx, |ws, _| {
            assert_eq!(ws.workspace.composer.queued_messages[0].preview, text)
        });
    }
    for text in ["first?", "other?"] {
        update(
            cx,
            "clarify.request",
            json!({"prompt_id":"ask","kind":"clarify","question":text,"execution_generation":generation}),
        );
        pane.read_with(cx, |ws, _| {
            assert_eq!(
                ws.workspace
                    .transcript
                    .messages
                    .iter()
                    .find_map(|m| m.clarify.as_ref())
                    .unwrap()
                    .prompt,
                text
            )
        });
    }
    update(cx, "clarify.settled", json!({"prompt_id":"ask"}));
    update(
        cx,
        "approval.request",
        json!({"prompt_id":"allow","kind":"approval","command":"check","choices":["once"],"execution_generation":generation}),
    );
    pane.read_with(cx, |ws, _| {
        assert!(
            ws.workspace
                .transcript
                .messages
                .iter()
                .any(|m| m.approval.is_some())
        )
    });
    update(cx, "approval.settled", json!({"prompt_id":"allow"}));
    pane.read_with(cx, |ws, _| {
        assert!(
            ws.workspace
                .transcript
                .messages
                .iter()
                .all(|m| m.approval.is_none())
        )
    });
    // Unlike a chat frame, access policy is shared by all views on this socket.
    receive(cx, "session.info", json!({"approval_mode":"off"}));
    pane.read_with(cx, |ws, _| assert!(ws.shell.status_bar.approvals_off));
}

#[gpui::test]
fn every_visible_chat_has_its_own_editor_and_keeps_its_draft(cx: &mut TestAppContext) {
    let first = divided(saved(&["a", "b", "c"], 1, &[]), Edge::Right);
    let mut rig = launch(cx, "split-host", vec![first], true);
    assert_eq!(asked(&mut rig), ["b", "a"], "resume only the visible tabs");
    sync(cx, rig.main);
    assert!(asked(&mut rig).is_empty(), "do not wake a chat twice");
    let tabs = cx.update(|cx| global(cx).windows.len());
    assert_eq!(tabs, 1);
    let mut vcx = gpui::VisualTestContext::from_window(rig.main.into(), cx);
    let chats = rig
        .main
        .read_with(cx, |ws, cx| {
            let layout = ws.live.splits.as_ref().unwrap();
            let host = layout.host.as_ref().unwrap();
            ["a", "b"].map(|name| {
                let client = &cx.global::<Pcg>().0;
                let view = client
                    .tabs
                    .iter()
                    .find(|t| t.chat.stored == name)
                    .unwrap()
                    .view_id;
                (view, host.chat(view))
            })
        })
        .unwrap();
    use gpui::{EntityInputHandler, Focusable};
    for ((_, chat), text) in chats.iter().zip(["first", "second"]) {
        vcx.update(|w, cx| {
            chat.update(cx, |ws, cx| {
                assert!(ws.composer_input.focus_handle(cx).is_rendered(w));
                w.focus(&ws.composer_input.focus_handle(cx), cx);
                ws.composer_input.update(cx, |input, cx| {
                    input.replace_text_in_range(None, text, w, cx)
                });
            })
        });
        vcx.run_until_parked();
    }
    sync(cx, rig.main);
    for ((view, chat), text) in chats.iter().zip(["first", "second"]) {
        chat.read_with(cx, |ws, cx| {
            assert_eq!(ws.composer_input.read(cx).text(), text);
            let client = &cx.global::<Pcg>().0;
            assert_eq!(client.tabs[client.index_of(*view).unwrap()].draft, text);
        });
    }
    assert!(asked(&mut rig).is_empty());
    // A retained input must not write into a view that has changed owners.
    let (view, chat) = &chats[0];
    cx.update_global::<Pcg, _>(|g, _| {
        let i = g.0.index_of(*view).unwrap();
        g.0.tabs[i].profile = "other".into();
        g.0.tabs[i].draft = "replacement".into();
    });
    vcx.update(|w, cx| {
        chat.update(cx, |ws, cx| {
            ws.composer_input.update(cx, |input, cx| {
                input.replace_text_in_range(None, "late", w, cx)
            })
        })
    });
    vcx.run_until_parked();
    cx.read_global::<Pcg, _>(|g, _| {
        assert_eq!(g.0.tabs[g.0.index_of(*view).unwrap()].draft, "replacement")
    });
}

#[test]
fn optional_layout_cannot_make_a_flat_file_unreadable() {
    let mut window = saved(&["a", "b"], 1, &[0]);
    window.splits = Some("x".repeat(1 << 20));
    let all = Gateways::from([(GATEWAY.to_owned(), vec![window.clone()])]);
    let output = tabs_file::serialize(&all);
    assert!(output.len() <= 1 << 20, "oversized: {}", output.len());
    window.splits = None;
    assert_eq!(tabs_file::parse(output.as_bytes())[GATEWAY], [window]);
}

#[test]
fn rebinding_drops_closed_hints_and_rejects_ambiguous_owners() {
    let window = divided(saved(&["a", "b", "c"], 1, &[]), Edge::Right);
    let tree = arrangement(&window);
    let epoch = tree.epoch();
    assert!(tree.clone().map_open(|_| Some("shared".into())).is_none());
    let mut tree = tree
        .map_open(|name| match name {
            "default/a" => Some("first".to_owned()),
            "default/c" => Some("third".to_owned()),
            _ => None,
        })
        .unwrap();
    assert_ne!(tree.epoch(), epoch);
    assert_eq!(tree.on_screen(), ["first", "third"]);
    assert!(!tree.save().contains("default"));
    assert!(tree.reopen().is_none());
}

fn divided(mut window: SavedWindow, edge: Edge) -> SavedWindow {
    let mut layout = SplitLayout::new(Some(split_id(&window.tabs[0])));
    layout.open(&split_id(&window.tabs[1]), None, Place::Edge(edge));
    for tab in &window.tabs[2..] {
        layout.open(&split_id(tab), None, Place::END);
    }
    layout.show(&split_id(&window.tabs[window.front.unwrap()]));
    window.splits = Some(layout.save());
    window
}

fn arrangement(window: &SavedWindow) -> SplitLayout {
    let names: HashSet<_> = window.tabs.iter().map(split_id).collect();
    let raw = window.splits.as_deref().expect("missing split on restart");
    let layout = SplitLayout::restore(raw, |_| true).unwrap();
    let present: HashSet<_> = layout
        .panes()
        .into_iter()
        .flat_map(|p| p.tabs())
        .map(|t| layout.chat_of(t).unwrap().to_owned())
        .collect();
    assert_eq!(present, names);
    layout
}

#[gpui::test]
fn restart_keeps_each_windows_groups_and_forgets_retired_views(cx: &mut TestAppContext) {
    let main = divided(saved(&["a", "b", "c"], 1, &[0]), Edge::Right);
    let second = divided(saved(&["d", "e"], 1, &[]), Edge::Bottom);
    let rig = launch(cx, "split-back", vec![main.clone(), second.clone()], true);
    let other = others(cx, rig.main)[0];
    sync(cx, rig.main);
    sync(cx, other);
    cx.update(flush);
    let file = tabs_file::load(&rig.dir.join("wings-tabs.json"));
    let back = &file[GATEWAY];
    assert_eq!(arrangement(&back[0]).save(), main.splits.unwrap());
    assert_eq!(arrangement(&back[1]).save(), second.splits.unwrap());
    assert_eq!(back[0].front, Some(1));
    assert_eq!(back[0].pinned, [0]);
    let id = tab_id(cx, rig.main, "c");
    act(cx, rig.main, Act::CloseTab(id));
    let back = cx.update(saved_now);
    assert_eq!(
        arrangement(&back[GATEWAY][0]).on_screen(),
        ["default/a", "default/b"]
    );
    assert_eq!(back[GATEWAY][1].splits, file[GATEWAY][1].splits);
    let id = tab_id(cx, other, "d");
    act(cx, other, Act::CloseTab(id));
    assert!(cx.update(saved_now)[GATEWAY][1].splits.is_none());
}

#[gpui::test]
fn two_unsent_chats_and_a_stored_chat_have_distinct_places(cx: &mut TestAppContext) {
    let mut window = saved(&["same", "", ""], 0, &[]);
    window.tabs[1].draft = "default:__new__:a".into();
    window.tabs[2].draft = "default:__new__:b".into();
    let window = divided(window, Edge::Left);
    let rig = launch(cx, "split-drafts", vec![window], true);
    sync(cx, rig.main);
    let file = cx.update(saved_now);
    let back = &file[GATEWAY][0];
    assert_eq!(back.tabs.len(), 3);
    assert_eq!(arrangement(back).panes()[0].tabs().len(), 2);
    assert_ne!(split_id(&back.tabs[1]), split_id(&back.tabs[2]));
}

/// Closing the last window is how the app is quit on Windows and Linux. On a
/// Mac the app stays, and the Dock opens a new window over the same chats.
#[gpui::test]
fn closing_the_last_window_keeps_its_tabs_and_panes(cx: &mut TestAppContext) {
    for split in [false, true] {
        let mut window = saved(&["a", "b", "c"], 1, &[0]);
        if split {
            window = divided(window, Edge::Right);
        }
        let rig = launch(cx, "last", vec![window], true);
        sync(cx, rig.main);
        let path = rig.dir.join("wings-tabs.json");
        let shown = strip(cx, rig.main);
        cx.update(flush);
        let on_disk = || tabs_file::load(&path).remove(GATEWAY);
        let before = on_disk().unwrap();
        assert_eq!(before[0].splits.is_some(), split);

        rig.main
            .update(cx, |_, w, cx| w.defer(cx, window_closing))
            .unwrap();
        cx.run_until_parked();
        // It may draw once more before the system takes it away.
        sync(cx, rig.main);
        assert_eq!(on_disk().as_ref(), Some(&before), "after closing");
        rig.main.update(cx, |_, w, _| w.remove_window()).unwrap();
        cx.run_until_parked();
        cx.update(flush);
        assert_eq!(on_disk().as_ref(), Some(&before), "after quitting");

        let again = cx.add_window(|_, cx| {
            let options = RuntimeOptions {
                fixture_mode: false,
                ..RuntimeOptions::default()
            };
            let empty = LoadedWorkspace::empty(None);
            Ws::from_loaded(empty, ConnectionMode::Connected, options, cx)
        });
        sync(cx, again);
        sync(cx, again);
        assert_eq!(strip(cx, again), shown, "from the Dock");
        let now = cx.update(saved_now).remove(GATEWAY).unwrap();
        assert_eq!(now.len(), 1);
        assert_eq!(now[0].pinned, before[0].pinned);
        assert_eq!(now[0].splits, before[0].splits);
        again.update(cx, |_, w, _| w.remove_window()).unwrap();
        cx.run_until_parked();
        cx.update(|cx| drop(cx.remove_global::<WindowTabs>()));
    }
}
