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
