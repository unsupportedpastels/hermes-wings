//! A short connection loss is not a reason to lose typed text, and one chat
//! that cannot be shown is not a reason to hide the others.
use super::unfinished::resume;
use super::*;
use gpui::{Entity, EntityInputHandler, Focusable, VisualTestContext};
use wings_transcript::model::TranscriptAction;

fn pane(rig: &Rig, name: &str, cx: &TestAppContext) -> Entity<Ws> {
    rig.main
        .read_with(cx, |ws, cx| {
            let host = ws.live.splits.as_ref().unwrap().host.as_ref().unwrap();
            let c = &cx.global::<Pcg>().0;
            let tab = c.tabs.iter().find(|t| t.chat.stored == name).unwrap();
            host.chat(tab.view_id)
        })
        .unwrap()
}

fn events(rig: &Rig, cx: &mut TestAppContext, list: Vec<Event>) {
    rig.main
        .update(cx, |ws, w, cx| {
            for event in list {
                cx.global_mut::<Pcg>().0.event(event);
            }
            crate::live_client::live_pump::apply_drained(ws, true, None, false, false, w, cx);
        })
        .unwrap();
    cx.run_until_parked();
}

/// The gateway goes away and is back, but has not opened any chat yet.
fn lose_and_redial(rig: &Rig, cx: &mut TestAppContext) {
    events(rig, cx, vec![Event::Disconnected("lost".into())]);
    sync(cx, rig.main);
    cx.update_global::<Pcg, _>(|g, _| g.0.force_reconnect());
    events(rig, cx, vec![Event::Connecting(String::new())]);
    events(rig, cx, vec![Event::Connected]);
    sync(cx, rig.main);
    let phase = cx.read_global::<Pcg, _>(|g, _| g.0.phase);
    assert_eq!(phase, Phase::Online);
}

fn drop_and_return(rig: &mut Rig, cx: &mut TestAppContext) {
    lose_and_redial(rig, cx);
    // The answer to a resume can take a while. Nothing may vanish before it.
    resume(rig, cx);
    events(rig, cx, vec![]);
    sync(cx, rig.main);
}

fn ask(cx: &mut TestAppContext, name: &str) {
    cx.update_global::<Pcg, _>(|g, _| {
        let t = g.0.tabs.iter_mut().find(|t| t.chat.stored == name).unwrap();
        t.chat.ask(
            json!("p0"),
            Some(t.chat.generation),
            false,
            json!({"question":"Where?"}),
        );
        t.invalidate_pane();
    });
}

/// A message being edited, Find, half an answer and a draft, all typed in one view.
fn type_in(ws: &Entity<Ws>, tag: &str, v: &mut VisualTestContext) {
    v.update(|w, cx| {
        ws.update(cx, |ws, cx| {
            let id = ws.workspace.transcript.messages[0].id.clone();
            ws.handle_transcript_action_in(TranscriptAction::EditMessage(id), w, cx);
        })
    });
    v.run_until_parked();
    v.update(|w, cx| {
        ws.update(cx, |ws, cx| {
            let text = format!(" edit {tag}");
            ws.prompts
                .input
                .update(cx, |i, cx| i.replace_text_in_range(None, &text, w, cx));
            crate::workspace::find_glue::open_or_refocus(ws, w, cx);
            let text = format!("find {tag}");
            ws.find
                .input
                .update(cx, |i, cx| i.replace_text_in_range(None, &text, w, cx));
        })
    });
    v.run_until_parked();
    v.update(|w, cx| {
        ws.update(cx, |ws, cx| {
            let card = ws
                .workspace
                .transcript
                .messages
                .iter()
                .find_map(|m| m.clarify.as_ref())
                .unwrap();
            let key = (card.id.clone(), card.questions[0].qid.clone());
            crate::clarify_input_glue::focus(ws, key.0, key.1, Some(w), cx);
            let text = format!("answer {tag}");
            ws.clarify_input
                .update(cx, |i, cx| i.replace_text_in_range(None, &text, w, cx));
        })
    });
    v.run_until_parked();
    v.update(|w, cx| {
        ws.update(cx, |ws, cx| {
            w.focus(&ws.composer_input.focus_handle(cx), cx);
            let text = format!("draft {tag}");
            ws.composer_input
                .update(cx, |i, cx| i.replace_text_in_range(None, &text, w, cx));
        })
    });
    v.run_until_parked();
}

fn typed(ws: &Ws, cx: &gpui::App) -> [String; 4] {
    let t = &ws.workspace.transcript;
    [
        ws.prompts
            .shown
            .map(|_| ws.prompts.input.read(cx).text().to_owned())
            .unwrap_or_default(),
        t.find.query.clone(),
        t.clarify_drafts.values().cloned().collect(),
        ws.composer_input.read(cx).text().to_owned(),
    ]
}

fn wanted(tag: &str) -> [String; 4] {
    [
        format!("Original edit {tag}"),
        format!("find {tag}"),
        format!("answer {tag}"),
        format!("draft {tag}"),
    ]
}

#[gpui::test]
fn the_flat_view_keeps_typed_text_through_a_reconnect(cx: &mut TestAppContext) {
    let mut rig = launch(cx, "flat-return", vec![saved(&["a"], 0, &[])], true);
    resume(&mut rig, cx);
    ask(cx, "a");
    sync(cx, rig.main);
    let root = rig.main.entity(cx).unwrap();
    let mut v = VisualTestContext::from_window(rig.main.into(), cx);
    type_in(&root, "a", &mut v);
    root.read_with(cx, |ws, cx| assert_eq!(typed(ws, cx), wanted("a")));
    drop_and_return(&mut rig, cx);
    root.read_with(cx, |ws, cx| assert_eq!(typed(ws, cx), wanted("a")));
}

#[gpui::test]
fn every_pane_keeps_typed_text_through_a_reconnect(cx: &mut TestAppContext) {
    let window = divided(saved(&["a", "b", "c"], 1, &[]), Edge::Right);
    let mut rig = launch(cx, "split-return", vec![window], true);
    resume(&mut rig, cx);
    act(cx, rig.main, Act::SelectTab("c".into()));
    resume(&mut rig, cx);
    for name in ["a", "b", "c"] {
        ask(cx, name);
    }
    sync(cx, rig.main);
    let mut v = VisualTestContext::from_window(rig.main.into(), cx);
    type_in(&pane(&rig, "c", cx), "c", &mut v);
    // `c` waits behind `b` while the connection is gone.
    act(cx, rig.main, Act::SelectTab("b".into()));
    for name in ["a", "b"] {
        type_in(&pane(&rig, name, cx), name, &mut v);
    }
    act(cx, rig.main, Act::SelectTab("b".into()));
    let front = pane(&rig, "b", cx);
    v.update(|w, cx| w.focus(&front.read(cx).composer_input.focus_handle(cx), cx));
    v.run_until_parked();
    drop_and_return(&mut rig, cx);
    for name in ["a", "b"] {
        pane(&rig, name, cx).read_with(cx, |ws, cx| {
            assert_eq!(typed(ws, cx), wanted(name), "pane {name}")
        });
    }
    // The caret stays where the person is typing.
    let front = pane(&rig, "b", cx);
    v.update(|w, cx| {
        let input = front.read(cx).composer_input.clone();
        assert!(input.focus_handle(cx).is_focused(w), "focus left the draft");
        input.update(cx, |i, cx| i.replace_text_in_range(None, " more", w, cx));
    });
    v.run_until_parked();
    cx.read_global::<Pcg, _>(|g, _| {
        let b = g.0.tabs.iter().find(|t| t.chat.stored == "b").unwrap();
        assert_eq!(b.draft, "draft b more");
    });
    act(cx, rig.main, Act::SelectTab("c".into()));
    cx.run_until_parked();
    pane(&rig, "c", cx).read_with(cx, |ws, cx| {
        assert_eq!(typed(ws, cx), wanted("c"), "stacked chat")
    });
}

#[gpui::test]
fn typed_text_never_follows_a_view_into_another_chat(cx: &mut TestAppContext) {
    typed_text_stays("chat", cx);
}

#[gpui::test]
fn typed_text_never_follows_a_view_to_another_agent(cx: &mut TestAppContext) {
    typed_text_stays("agent", cx);
}

fn typed_text_stays(change: &str, cx: &mut TestAppContext) {
    let window = divided(saved(&["a", "b"], 1, &[]), Edge::Right);
    let mut rig = launch(cx, "split-other", vec![window], true);
    resume(&mut rig, cx);
    ask(cx, "a");
    sync(cx, rig.main);
    let old = pane(&rig, "a", cx);
    let mut v = VisualTestContext::from_window(rig.main.into(), cx);
    type_in(&old, "a", &mut v);
    let view = cx.update_global::<Pcg, _>(|g, _| {
        let t = g.0.tabs.iter_mut().find(|t| t.chat.stored == "a").unwrap();
        t.binding += 1;
        if change == "chat" {
            let binding = t.binding;
            *t = wings_protocol::core::Tab::new(t.view_id);
            t.binding = binding;
            t.chat.stored = "z".into();
            t.chat.id = "rt:z".into();
        } else {
            t.profile = "other".into();
        }
        t.draft = "theirs".into();
        t.view_id
    });
    events(&rig, cx, vec![]);
    rig.main
        .read_with(cx, |ws, cx| {
            let host = ws.live.splits.as_ref().unwrap().host.as_ref().unwrap();
            let new = host.chat(view);
            assert_ne!(new.entity_id(), old.entity_id(), "{change}");
            let text = typed(new.read(cx), cx);
            assert_eq!(text[..3], ["", "", ""], "{change}");
            assert_eq!(text[3], "theirs", "{change}");
        })
        .unwrap();
}

/// A sign-in ticket that works once cannot open the second agent's connection.
#[gpui::test]
fn one_chat_that_cannot_open_leaves_the_others_on_screen(cx: &mut TestAppContext) {
    let mut window = saved(&["a", "b", "c"], 0, &[]);
    window.tabs[1].agent = "ops".into();
    let [a, b, c] = [0, 1, 2].map(|i| split_id(&window.tabs[i]));
    let mut tree = SplitLayout::new(Some(a.clone()));
    tree.open(&b, None, Place::Edge(Edge::Right));
    tree.open(&c, tree.pane_of(&a), Place::END);
    tree.show(&a);
    window.splits = Some(tree.save());
    let mut rig = launch_with(cx, "split-gone", vec![window], true, |c| c.one_use = true);
    resume(&mut rig, cx);
    sync(cx, rig.main);
    let view = cx.read_global::<Pcg, _>(|g, _| {
        let t = g.0.tabs.iter().find(|t| t.profile == "ops");
        t.expect("the chat keeps its tab").view_id
    });
    let mut v = VisualTestContext::from_window(rig.main.into(), cx);
    assert!(
        v.debug_bounds("chat-missing").is_some(),
        "no word about the lost chat"
    );
    let healthy = pane(&rig, "a", cx);
    assert!(
        on_screen(&healthy, &mut v),
        "the working chat left the screen"
    );
    v.update(|w, cx| {
        healthy.update(cx, |ws, cx| {
            ws.composer_input
                .update(cx, |i, cx| i.replace_text_in_range(None, "mine", w, cx))
        })
    });
    v.run_until_parked();
    click(&mut v, "chat-missing-retry");
    assert!(v.debug_bounds("chat-missing").is_some());
    // The lost chat in front must not hold the window's own keys.
    let id = tab_id(cx, rig.main, "b");
    act(cx, rig.main, Act::SelectTab(id.clone()));
    press(cx, rig.main, "ctrl-tab");
    assert_ne!(
        rig.main.read_with(cx, |ws, _| ws.front_chat()).unwrap(),
        Some(view),
        "ctrl-tab did nothing"
    );
    act(cx, rig.main, Act::SelectTab("a".into()));
    let healthy = pane(&rig, "a", cx);
    cx.update_global::<Pcg, _>(|g, _| g.0.one_use = false);
    click(&mut v, "chat-missing-retry");
    assert!(v.debug_bounds("chat-missing").is_none());
    assert!(on_screen(&pane(&rig, "b", cx), &mut v));
    let same = pane(&rig, "a", cx);
    assert_eq!(same.entity_id(), healthy.entity_id());
    same.read_with(cx, |ws, cx| {
        assert_eq!(ws.composer_input.read(cx).text(), "mine")
    });
}

fn bounds(chat: &Entity<Ws>, v: &mut VisualTestContext) -> Option<gpui::Bounds<gpui::Pixels>> {
    let view = chat.read_with(v, |ws, _| ws.chat_owner.as_ref().unwrap().view);
    v.debug_bounds(Box::leak(format!("chat-slot-{view}").into()))
}

fn on_screen(chat: &Entity<Ws>, v: &mut VisualTestContext) -> bool {
    bounds(chat, v).is_some()
}

fn click(v: &mut VisualTestContext, id: &'static str) {
    let p = v.debug_bounds(id).expect(id).center();
    v.simulate_click(p, gpui::Modifiers::none());
    v.run_until_parked();
}

#[gpui::test]
fn a_lost_chat_can_be_closed_from_its_pane(cx: &mut TestAppContext) {
    let mut window = saved(&["a", "b"], 0, &[]);
    window.tabs[1].agent = "ops".into();
    let window = divided(window, Edge::Right);
    let mut rig = launch_with(cx, "split-gone-close", vec![window], true, |c| {
        c.one_use = true
    });
    resume(&mut rig, cx);
    sync(cx, rig.main);
    let mut v = VisualTestContext::from_window(rig.main.into(), cx);
    click(&mut v, "chat-missing-close");
    assert_eq!(strip(cx, rig.main), ["*a"]);
    assert!(v.debug_bounds("chat-missing").is_none());
}

/// An empty new chat in front must not cover its neighbors with the connect card.
#[gpui::test]
fn an_empty_chat_in_front_does_not_cover_the_others_when_offline(cx: &mut TestAppContext) {
    let mut window = saved(&["a", ""], 1, &[]);
    window.tabs[1].draft = "default:__new__:x".into();
    let window = divided(window, Edge::Right);
    let mut rig = launch(cx, "split-empty-front", vec![window], true);
    resume(&mut rig, cx);
    sync(cx, rig.main);
    let near = pane(&rig, "a", cx);
    let mut v = VisualTestContext::from_window(rig.main.into(), cx);
    assert!(on_screen(&near, &mut v));
    events(&rig, cx, vec![Event::Disconnected("lost".into())]);
    sync(cx, rig.main);
    assert!(on_screen(&near, &mut v), "the other chat left the screen");
}

/// Quit and start: places, sizes, front, every draft; a chat deleted meanwhile.
#[gpui::test]
fn a_restart_keeps_sizes_front_and_drafts_without_a_deleted_chat(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, point, px};
    let mut window = saved(&["a", "b", "c"], 1, &[]);
    let [a, b, c] = [0, 1, 2].map(|i| split_id(&window.tabs[i]));
    let mut tree = SplitLayout::new(Some(a.clone()));
    tree.open(&b, None, Place::Edge(Edge::Right));
    tree.open(&c, tree.pane_of(&a), Place::Edge(Edge::Bottom));
    tree.show(&b);
    window.splits = Some(tree.save());
    let mut rig = launch(cx, "split-again", vec![window], true);
    resume(&mut rig, cx);
    sync(cx, rig.main);
    let mut v = VisualTestContext::from_window(rig.main.into(), cx);
    let right = pane(&rig, "b", cx);
    let before = bounds(&right, &mut v).unwrap();
    // Drag the upright divider a hundred points to the left.
    let from = point(before.left(), before.center().y);
    let to = from - point(px(100.), px(0.));
    v.simulate_mouse_move(from, None, Modifiers::none());
    v.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
    v.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::none());
    v.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
    v.run_until_parked();
    let after = bounds(&right, &mut v).unwrap();
    let moved = before.left() - after.left() - px(100.);
    assert!(moved.abs() < px(2.), "{before:?} {after:?}");
    for name in ["a", "b", "c"] {
        let chat = pane(&rig, name, cx);
        v.update(|w, cx| {
            chat.update(cx, |ws, cx| {
                let text = format!("draft {name}");
                ws.composer_input
                    .update(cx, |i, cx| i.replace_text_in_range(None, &text, w, cx))
            })
        });
        v.run_until_parked();
    }
    act(cx, rig.main, Act::SelectTab("b".into()));
    cx.read_global::<Pcg, _>(|g, _| {
        for t in &g.0.tabs {
            assert_eq!(t.draft, format!("draft {}", t.chat.stored));
        }
    });
    cx.update(flush);
    let kept = tabs_file::load(&rig.dir.join("wings-tabs.json"))[GATEWAY].clone();
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].front, Some(1));
    let shape = arrangement(&kept[0]).save();
    assert_ne!(shape, tree.save(), "the new size was not saved");
    rig.main.update(cx, |_, w, _| w.remove_window()).unwrap();
    cx.run_until_parked();
    drop(rig);

    // A new process knows nothing but the file.
    cx.update(|cx| cx.remove_global::<WindowTabs>());
    let mut rig = launch(cx, "split-again-2", kept, true);
    sync(cx, rig.main);
    cx.update(flush);
    let back = tabs_file::load(&rig.dir.join("wings-tabs.json"))[GATEWAY].clone();
    assert_eq!(arrangement(&back[0]).save(), shape, "places and sizes");
    assert_eq!(back[0].front, Some(1));
    // `c` was deleted on another device.
    let gone = std::iter::from_fn(|| rig.wire.try_recv().ok())
        .find_map(|cmd| match cmd {
            Command::Rpc {
                id, method, params, ..
            } if method == "session.resume" && params["session_id"] == "c" => Some(id),
            _ => None,
        })
        .expect("the lower chat was asked for");
    let result = Err("session not found".to_owned());
    events(&rig, cx, vec![Event::Result { id: gone, result }]);
    sync(cx, rig.main);
    assert_eq!(strip(cx, rig.main), ["a", "*b"]);
    let panes = |ws: &Ws, _: &gpui::App| ws.live.splits.as_ref().unwrap().tree.panes().len();
    let count = rig.main.read_with(cx, panes).unwrap();
    assert_eq!(count, 2, "the deleted chat leaves its place");
}

/// The chat in front at the last quit is the one that cannot open now. It
/// waits behind a new chat, as in one view, and that one takes the typing.
#[gpui::test]
fn a_lost_chat_in_front_leaves_an_editor_to_type_in(cx: &mut TestAppContext) {
    let mut window = saved(&["a", "b"], 1, &[]);
    window.tabs[1].agent = "ops".into();
    let window = divided(window, Edge::Right);
    let mut rig = launch_with(cx, "split-gone-front", vec![window], true, |c| {
        c.one_use = true
    });
    resume(&mut rig, cx);
    sync(cx, rig.main);
    let mut v = VisualTestContext::from_window(rig.main.into(), cx);
    assert!(on_screen(&pane(&rig, "a", cx), &mut v));
    let front = rig.main.read_with(cx, |ws, cx| ws.front_pane(cx)).unwrap();
    assert!(on_screen(&front.expect("an editor in front"), &mut v));
    let root = rig.main.entity(cx).unwrap();
    v.update(|w, cx| root.update(cx, |ws, cx| ws.focus_composer(w, cx)));
    v.run_until_parked();
    v.simulate_input("new");
    cx.read_global::<Pcg, _>(|g, _| assert_eq!(g.0.tabs[g.0.selected].draft, "new"));
}

/// Typing and switching within one frame: the window has not drawn in between.
#[gpui::test]
fn a_fast_switch_keeps_the_last_letters(cx: &mut TestAppContext) {
    let window = divided(saved(&["a", "b"], 1, &[]), Edge::Right);
    let mut rig = launch(cx, "split-fast", vec![window], true);
    resume(&mut rig, cx);
    sync(cx, rig.main);
    let chat = pane(&rig, "b", cx);
    let root = rig.main.entity(cx).unwrap();
    let mut v = VisualTestContext::from_window(rig.main.into(), cx);
    v.update(|w, cx| {
        chat.update(cx, |ws, cx| {
            ws.composer_input
                .update(cx, |i, cx| i.replace_text_in_range(None, "one", w, cx))
        })
    });
    v.run_until_parked();
    v.update(|w, cx| {
        chat.update(cx, |ws, cx| {
            ws.composer_input
                .update(cx, |i, cx| i.replace_text_in_range(None, " two", w, cx))
        });
        w.defer(cx, move |w, cx| {
            root.update(cx, |ws, cx| {
                ws.handle_shell_action(Act::SelectTab("a".into()), w, cx)
            })
        });
    });
    v.run_until_parked();
    cx.read_global::<Pcg, _>(|g, _| {
        let b = g.0.tabs.iter().find(|t| t.chat.stored == "b").unwrap();
        assert_eq!(b.draft, "one two");
    });
}

/// The rows of a pane count seconds and read progress, in front or not.
#[gpui::test]
fn the_clocks_of_every_pane_run(cx: &mut TestAppContext) {
    let window = divided(saved(&["a", "b"], 1, &[]), Edge::Right);
    let mut rig = launch(cx, "split-clock", vec![window], true);
    resume(&mut rig, cx);
    let child = |id: &str| {
        json!({"type":"subagent.start","session_id":format!("rt:{id}"),"payload":{
            "subagent_id":format!("sa-{id}"),"goal":"Check it","task_count":1,"task_index":0}})
    };
    let start =
        |id: &str| json!({"type":"message.start","session_id":format!("rt:{id}"),"payload":{}});
    let list = [start("a"), child("a"), start("b"), child("b")];
    let note = |params| Event::Notification {
        method: "event".into(),
        params,
    };
    events(&rig, cx, list.map(note).into());
    sync(cx, rig.main);
    for name in ["a", "b"] {
        pane(&rig, name, cx).update(cx, |ws, _| {
            let rows = &mut ws.workspace.composer.subagents;
            assert!(rows.has_items(), "{name}");
            (rows.expanded, rows.now_ms) = (true, 0);
        });
    }
    rig.main
        .update(cx, |ws, w, cx| ws.poll_live_housekeeping(w, cx))
        .unwrap();
    for name in ["a", "b"] {
        pane(&rig, name, cx).read_with(cx, |ws, _| {
            assert!(
                ws.workspace.composer.subagents.now_ms > 0,
                "{name} stands still"
            )
        });
    }
}

/// The right panel belongs to the window. A card in a pane opens it for the
/// chat of that pane, also when another one was in front.
#[gpui::test]
fn a_file_card_in_a_pane_opens_the_windows_panel(cx: &mut TestAppContext) {
    let window = divided(saved(&["a", "b"], 1, &[]), Edge::Right);
    let mut rig = launch(cx, "split-card", vec![window], true);
    // The panel reads the file on a real thread. Nothing here waits for it.
    cx.executor().allow_parking();
    resume(&mut rig, cx);
    let text = "Here:\nMEDIA:/srv/synthetic/notes.md";
    let note = |params| Event::Notification {
        method: "event".into(),
        params,
    };
    let start = json!({"type":"message.start","session_id":"rt:a","payload":{}});
    let done = json!({"type":"message.complete","session_id":"rt:a","payload":{"text":text}});
    events(&rig, cx, [start, done].map(note).into());
    sync(cx, rig.main);
    let mut v = VisualTestContext::from_window(rig.main.into(), cx);
    let left = pane(&rig, "a", cx).read_with(cx, |ws, _| ws.chat_owner.as_ref().unwrap().view);
    click(&mut v, "filecard-open");
    rig.main
        .read_with(cx, |ws, _| {
            assert_eq!(ws.front_chat(), Some(left));
            assert_eq!(
                ws.browser_pane.tools.front(),
                Some(crate::right_panel::Tool::Files),
                "the click opened nothing"
            );
        })
        .unwrap();
    v.run_until_parked();
    assert!(
        v.debug_bounds("filecard-hide")
            .or_else(|| v.debug_bounds("filecard-opening"))
            .is_some(),
        "the card does not say that its file is shown"
    );
}

/// Windows and Linux draw their window buttons over the last strip. It has to
/// know whether a panel is there, not whether one could be.
#[gpui::test]
fn the_last_strip_leaves_room_for_the_window_buttons(cx: &mut TestAppContext) {
    use crate::workspace::chat_host::groups::column_at_end;
    let window = divided(saved(&["a", "b"], 1, &[]), Edge::Right);
    let mut rig = launch(cx, "split-buttons", vec![window], true);
    resume(&mut rig, cx);
    sync(cx, rig.main);
    let mut v = VisualTestContext::from_window(rig.main.into(), cx);
    let mut seen = std::collections::HashSet::new();
    for (overview, tool, flipped, list) in [
        (false, false, false, true),
        (true, false, false, true),
        (false, true, false, true),
        (false, false, true, true),
        (false, false, true, false),
    ] {
        rig.main
            .update(&mut v, |ws, w, cx| {
                ws.shell.overview_open = overview;
                ws.shell.panes_flipped = flipped;
                ws.shell.sidebar_open = list;
                let files = crate::right_panel::Tool::Files;
                if tool {
                    crate::right_panel::open(ws, files, w, cx);
                } else {
                    crate::right_panel::close(ws, files, w, cx);
                }
                cx.notify();
            })
            .unwrap();
        v.run_until_parked();
        let chats = v.debug_bounds("portal-center-slot").unwrap();
        let end = v.debug_bounds("portal-workspace-frame").unwrap();
        let drawn = end.right() - chats.right() > gpui::px(20.);
        let says = rig.main.read_with(&v, |ws, _| column_at_end(ws)).unwrap();
        let case = (overview, tool, flipped, list);
        assert_eq!(says, drawn, "{case:?}");
        seen.insert(drawn);
    }
    assert_eq!(seen.len(), 2);
}

/// The agent card, a link, a plugin and the Inbox each put another chat in place
/// of the one in front. It takes over the pane, with its size and neighbors.
#[gpui::test]
fn a_chat_opened_in_place_takes_over_the_front_pane(cx: &mut TestAppContext) {
    for (agent, chat) in [("default", "new"), ("ops", "other")] {
        let mut window = divided(saved(&["a", "b", "c"], 1, &[]), Edge::Right);
        window.tabs[2].agent = "ops".into();
        let mut tree = SplitLayout::new(Some(split_id(&window.tabs[0])));
        for (tab, edge) in window.tabs[1..].iter().zip([Edge::Right, Edge::Bottom]) {
            tree.open(&split_id(tab), None, Place::Edge(edge));
        }
        tree.show(&split_id(&window.tabs[1]));
        window.splits = Some(tree.save());
        let mut rig = launch(cx, "in-place", vec![window], true);
        resume(&mut rig, cx);
        sync(cx, rig.main);
        let shape = |ws: &Ws| {
            let tree = &ws.live.splits.as_ref().expect("the split is gone").tree;
            let front = tree.chat_of(tree.focused_tab()).unwrap().to_owned();
            (tree.save().replace(&format!("={front}"), "=front"), front)
        };
        let before = rig.main.read_with(cx, |ws, _| shape(ws)).unwrap();
        cx.update(|cx| {
            cx.update_global::<Pcg, _>(|g, _| {
                assert!(g.0.open_agent_session_in_place(agent, chat));
            })
        });
        sync(cx, rig.main);
        let after = rig.main.read_with(cx, |ws, _| shape(ws)).unwrap();
        assert_eq!(after.0, before.0, "{agent}: another arrangement");
        assert_ne!(after.1, before.1);
        cx.read_global::<Pcg, _>(|g, _| {
            let tab = &g.0.tabs[g.0.selected];
            assert_eq!(tab.view_id.to_string(), after.1);
            assert_eq!(
                (tab.profile.as_str(), tab.chat.stored.as_str()),
                (agent, chat)
            );
        });
        rig.main.update(cx, |_, w, _| w.remove_window()).unwrap();
        cx.run_until_parked();
        cx.update(|cx| drop(cx.remove_global::<WindowTabs>()));
    }
}

/// Every pane names the agent its messages go to, not the one in front.
#[gpui::test]
fn each_pane_names_its_own_agent(cx: &mut TestAppContext) {
    let mut window = saved(&["a", "b"], 0, &[]);
    window.tabs[1].agent = "ops".into();
    let mut rig = launch(cx, "names", vec![divided(window, Edge::Right)], true);
    resume(&mut rig, cx);
    sync(cx, rig.main);
    let mut v = VisualTestContext::from_window(rig.main.into(), cx);
    for front in ["a", "b"] {
        act(&mut v, rig.main, Act::SelectTab(front.into()));
        v.run_until_parked();
        let names = ["a", "b"].map(|chat| {
            pane(&rig, chat, &v).read_with(&v, |ws, _| {
                // What the box was given, not what it should get.
                let given = ws.suggestion_sync.0.borrow();
                given.as_ref().unwrap().placeholder.clone()
            })
        });
        assert_eq!(
            names,
            ["Ask Hermes anything", "Ask ops anything"],
            "{front}"
        );
    }
    // A pane that opens now takes some of its look from the window.
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            assert!(g.0.open_agent_session_in_place("default", "new"));
            assert!(g.0.open_agent_session_in_place("ops", "other"));
        })
    });
    sync(cx, rig.main);
    v.run_until_parked();
    pane(&rig, "other", &v).read_with(&v, |ws, _| {
        let given = ws.suggestion_sync.0.borrow();
        assert_eq!(given.as_ref().unwrap().placeholder, "Ask ops anything");
    });
}

/// The window's editor has the keys at a start, before its panes are back.
#[gpui::test]
fn typing_right_after_a_start_goes_to_the_front_pane(cx: &mut TestAppContext) {
    let window = divided(saved(&["a", "b"], 1, &[]), Edge::Right);
    let mut rig = launch(cx, "typing", vec![window], true);
    resume(&mut rig, cx);
    let mut v = VisualTestContext::from_window(rig.main.into(), cx);
    rig.main
        .update(&mut v, |ws, w, cx| {
            w.focus(&ws.composer_input.focus_handle(cx), cx);
        })
        .unwrap();
    sync(&mut v, rig.main);
    v.simulate_input("typed at once");
    v.run_until_parked();
    let texts = ["a", "b"].map(|chat| {
        pane(&rig, chat, &v).read_with(&v, |ws, cx| ws.composer_input.read(cx).text().to_owned())
    });
    assert_eq!(texts, ["", "typed at once"]);
}

#[path = "chat_fin_tests.rs"]
mod fin;
#[path = "layout_editor_split_tests.rs"]
mod layout_split;
#[path = "chat_slow_tests.rs"]
mod slow;

/// Choosing a chat in the list puts the keys in its box, as in a flat window.
#[gpui::test]
fn a_chat_chosen_in_the_list_takes_the_keys(cx: &mut TestAppContext) {
    for (split, chosen) in [
        (false, "new"),
        (false, "a"),
        (true, "new"),
        (true, "b"),
        (true, "a"),
    ] {
        let mut window = saved(&["a", "b"], 1, &[]);
        if split {
            window = divided(window, Edge::Right);
        }
        let mut rig = launch(cx, "chosen", vec![window], true);
        resume(&mut rig, cx);
        sync(cx, rig.main);
        let mut v = VisualTestContext::from_window(rig.main.into(), cx);
        rig.main
            .update(&mut v, |ws, w, cx| {
                // A press on a row gives it the focus, as Tab gives it to a button.
                w.focus(&ws.focus, cx);
                w.focus_next(cx);
                assert!(!ws.focus.is_focused(w) && ws.focus.contains_focused(w, cx));
                let choose = wings_sidebar::model::SidebarAction::SelectSession(chosen.into());
                ws.handle_sidebar_action(choose, w, cx);
            })
            .unwrap();
        v.run_until_parked();
        v.simulate_input("typed at once");
        v.run_until_parked();
        sync(&mut v, rig.main);
        let draft = v.read_global::<Pcg, _>(|g, _| {
            let tab = &g.0.tabs[g.0.selected];
            (tab.chat.stored.clone(), tab.draft.clone())
        });
        let want = (chosen.to_owned(), "typed at once".to_owned());
        assert_eq!(draft, want, "split {split}");
        rig.main.update(cx, |_, w, _| w.remove_window()).unwrap();
        cx.run_until_parked();
        cx.update(|cx| drop(cx.remove_global::<WindowTabs>()));
    }
}
