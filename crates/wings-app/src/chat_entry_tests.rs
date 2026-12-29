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
