use super::*;

#[gpui::test]
fn split_from_the_flat_strip_keeps_the_pinned_stack(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, VisualTestContext, point, px};
    cx.update(|cx| cx.set_global(splits::entry::SplitChats));
    let rig = launch(
        cx,
        "split-flat",
        vec![saved(&["a", "b", "c"], 0, &[1])],
        true,
    );
    let mut v = VisualTestContext::from_window(rig.main.into(), cx);
    let from = v.debug_bounds("portal-tab-c").expect("source").center();
    let stage = rig
        .main
        .read_with(cx, |ws, _| ws.transcript_scroll.bounds())
        .unwrap();
    let to = point(stage.right() - px(8.), stage.center().y);
    v.simulate_mouse_move(from, None, Modifiers::none());
    v.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
    v.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::none());
    v.run_until_parked();
    assert!(
        v.debug_bounds("split-drop-Right").is_some(),
        "missing right target"
    );
    v.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
    v.run_until_parked();
    assert!(v.debug_bounds("close-chat-group").is_some());
    let saved = cx.update(saved_now);
    let first = &saved[GATEWAY][0];
    assert_eq!(arrangement(first).on_screen(), ["default/a", "default/c"]);
    assert_eq!(first.pinned, [0]);
    rig.main
        .read_with(cx, |ws, _| {
            assert_eq!(ws.front_chat(), Some(ws.live.tab_view_ids["c"]))
        })
        .unwrap();
}

#[gpui::test]
fn restore_mounts_both_windows_without_waking_stacked_chats(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_global(splits::entry::SplitChats));
    let main = divided(saved(&["a", "b", "c"], 1, &[0]), Edge::Right);
    let second = divided(saved(&["d", "e"], 1, &[]), Edge::Bottom);
    let mut rig = launch(cx, "split-mounted", vec![main, second], true);
    let other = others(cx, rig.main)[0];
    for (win, front) in [(rig.main, "b"), (other, "e")] {
        sync(cx, win);
        win.read_with(cx, |ws, cx| {
            assert_eq!(ws.front_chat(), Some(ws.live.tab_view_ids[front]));
            assert!(ws.front_pane(cx).is_some());
        })
        .unwrap();
        let mut v = gpui::VisualTestContext::from_window(win.into(), cx);
        assert!(v.debug_bounds("close-chat-group").is_some());
    }
    let mut resumed = asked(&mut rig);
    resumed.sort();
    assert_eq!(resumed, ["a", "b", "d", "e"]);
}

#[gpui::test]
fn sidebar_chat_to_left_edge_opens_beside_the_current_chat(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, VisualTestContext, point, px};
    use wings_sidebar::model::ChatRowModel;
    cx.update(|cx| cx.set_global(splits::entry::SplitChats));
    let mut rig = launch(cx, "split-sidebar", vec![saved(&["a", "b"], 0, &[])], true);
    let _ = asked(&mut rig);
    rig.main
        .update(cx, |ws, _, cx| {
            ws.workspace.sidebar.pinned = vec![ChatRowModel {
                id: "b".into(),
                title: "Second chat".into(),
                profile: Some("default".into()),
                pinned: true,
                ..Default::default()
            }];
            crate::workspace::cached_panes::redraw_sidebar(ws, cx);
            cx.notify();
        })
        .unwrap();
    let mut v = VisualTestContext::from_window(rig.main.into(), cx);
    v.update(|w, cx| {
        w.refresh();
        w.draw(cx).clear(cx);
    });
    v.run_until_parked();
    let from = v
        .debug_bounds("sidebar-chat-row-b")
        .expect("sidebar row")
        .center();
    let stage = rig
        .main
        .read_with(cx, |ws, _| ws.transcript_scroll.bounds())
        .unwrap();
    let to = point(stage.left() + px(8.), stage.center().y);
    let none = Modifiers::none();
    v.simulate_mouse_move(from, None, none);
    v.simulate_mouse_down(from, MouseButton::Left, none);
    v.simulate_mouse_move(from + point(px(20.), px(0.)), MouseButton::Left, none);
    v.simulate_mouse_move(to, MouseButton::Left, none);
    v.run_until_parked();
    assert!(
        v.debug_bounds("split-drop-Left").is_some(),
        "left drop target"
    );
    v.simulate_mouse_up(to, MouseButton::Left, none);
    v.run_until_parked();
    let back = cx.update(saved_now);
    assert_eq!(
        arrangement(&back[GATEWAY][0]).on_screen(),
        ["default/b", "default/a"]
    );
    assert_eq!(asked(&mut rig), ["b"]);
}
#[gpui::test]
fn a_visible_unsent_chat_keeps_its_name_while_the_journal_loads(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_global(splits::entry::SplitChats));
    let mut window = saved(&["a", "b", ""], 0, &[1]);
    window.tabs[2].draft = "default:__new__:a".into();
    let first = divided(window, Edge::Right);
    let rig = launch(cx, "split-keep-unsent", vec![first], true);
    sync(cx, rig.main);
    cx.update(flush);
    let back = tabs_file::load(&rig.dir.join("wings-tabs.json"));
    let reopened = &back[GATEWAY][0];
    assert_eq!(reopened.tabs.len(), 3);
    assert_eq!(reopened.tabs[2].draft, "default:__new__:a");
    assert!(arrangement(reopened).is_split());
}

#[gpui::test]
fn open_in_split_menu_defaults_to_right_and_keeps_the_unsent_slot(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, VisualTestContext};
    cx.update(|cx| cx.set_global(splits::entry::SplitChats));
    let rig = launch(cx, "split-menu", vec![saved(&["a"], 0, &[])], true);
    let mut v = VisualTestContext::from_window(rig.main.into(), cx);
    let button = v.debug_bounds("sidebar-new-chat").unwrap().center();
    let none = Modifiers::none();
    let open = |v: &mut VisualTestContext| {
        v.simulate_mouse_move(button, None, none);
        v.simulate_mouse_down(button, MouseButton::Right, none);
        v.simulate_mouse_up(button, MouseButton::Right, none);
        v.run_until_parked();
        v.debug_bounds("new-chat-in-split")
            .expect("Open in split")
            .center()
    };
    let row = open(&mut v);
    rig.main
        .read_with(cx, |ws, _| {
            for mask in [
                crate::menu_gate::POPUP,
                crate::menu_gate::APPROVAL_COVER,
                crate::menu_gate::WEB_COVER,
            ] {
                assert!(
                    crate::menu_gate::any_workspace_surface(ws, mask),
                    "uncovered role {mask}"
                );
            }
        })
        .unwrap();
    v.simulate_mouse_move(row, None, none);
    v.run_until_parked();
    for label in [
        "new-split-Right",
        "new-split-Down",
        "new-split-Left",
        "new-split-Up",
    ] {
        assert!(v.debug_bounds(label).is_some(), "{label}");
    }
    v.simulate_mouse_down(row, MouseButton::Left, none);
    v.simulate_mouse_up(row, MouseButton::Left, none);
    v.run_until_parked();
    let back = cx.update(saved_now);
    let first = &back[GATEWAY][0];
    assert_eq!(first.tabs.len(), 2);
    let layout = arrangement(first);
    assert_eq!(layout.on_screen()[0], "default/a");
    assert_eq!(layout.on_screen().len(), 2);
    assert!(!first.tabs[1].draft.is_empty());
    assert!(v.debug_bounds("new-chat-in-split").is_none());
    open(&mut v);
    press(cx, rig.main, "escape");
    assert!(v.debug_bounds("new-chat-in-split").is_none());
    assert_eq!(cx.update(saved_now)[GATEWAY][0].tabs.len(), 2);
}

#[gpui::test]
fn closing_one_split_window_does_not_change_the_others_layout(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_global(splits::entry::SplitChats));
    let main = divided(saved(&["a", "b"], 0, &[]), Edge::Right);
    let second = divided(saved(&["c", "d"], 1, &[]), Edge::Bottom);
    let rig = launch(cx, "split-closed", vec![main, second], true);
    let peer = others(cx, rig.main)[0];
    sync(cx, rig.main);
    sync(cx, peer);
    let expected = cx.update(saved_now)[GATEWAY][0].clone();
    peer.update(cx, |_, w, cx| {
        w.defer(cx, crate::window_bounds::close_window)
    })
    .unwrap();
    cx.run_until_parked();
    sync(cx, rig.main);
    cx.update(flush);
    let file = tabs_file::load(&rig.dir.join("wings-tabs.json"));
    assert_eq!(file[GATEWAY].len(), 1);
    assert_eq!(
        arrangement(&file[GATEWAY][0]).save(),
        arrangement(&expected).save()
    );
    assert!(others(cx, rig.main).is_empty());
}

#[gpui::test]
fn existing_view_opens_here_without_spending_the_neighbor_window(cx: &mut TestAppContext) {
    use wings_sidebar::model::SidebarAction;
    cx.update(|cx| cx.set_global(splits::entry::SplitChats));
    let main = divided(saved(&["a", "b"], 1, &[]), Edge::Right);
    let second = divided(saved(&["c", "d"], 0, &[]), Edge::Bottom);
    let mut rig = launch(cx, "split-reveal", vec![main, second], true);
    let peer = others(cx, rig.main)[0];
    sync(cx, rig.main);
    sync(cx, peer);
    let _ = asked(&mut rig);
    let c = peer
        .read_with(cx, |ws, _| ws.live.tab_view_ids["c"])
        .unwrap();
    rig.main
        .update(cx, |ws, w, cx| {
            ws.handle_sidebar_or_hover(SidebarAction::SelectSession("c".into()), w, cx);
        })
        .unwrap();
    cx.run_until_parked();
    rig.main
        .read_with(cx, |ws, cx| {
            assert_eq!(ws.front_chat(), Some(c));
            assert_eq!(ws.front_pane(cx).unwrap().read(cx).front_chat(), Some(c));
            let t = &ws.live.splits.as_ref().unwrap().tree;
            assert_eq!(
                t.on_screen(),
                [ws.live.tab_view_ids["a"].to_string(), c.to_string()]
            );
            assert!(t.tab_of(&ws.live.tab_view_ids["b"].to_string()).is_some());
        })
        .unwrap();
    assert_eq!(strip(cx, peer), ["*d"]);
    assert!(asked(&mut rig).is_empty());
}
