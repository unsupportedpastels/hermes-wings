//! Keep search, the right sheet and the command with the chat showing them.
use super::*;

#[gpui::test]
fn model_search_and_overview_leave_each_tabs_command_alone(cx: &mut TestAppContext) {
    let mut rx = setup(cx, true);
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            let c = &mut g.0;
            c.load_models();
            let Command::Rpc { id, method, .. } = rx.try_recv().unwrap() else {
                panic!("expected catalog read")
            };
            assert_eq!(method, "model.options");
            c.event(Event::Result {
                id,
                result: Ok(json!({
                    "model":"alpha", "provider":"sample",
                    "providers":[{"slug":"sample", "name":"Sample", "models":["alpha", "swift"]}]
                })),
            });
            c.tabs[0].chat.model = c.default_model.clone();
            let mut other = Tab::new(78);
            other.chat.id = "s2".into();
            other.chat.stored = "s2".into();
            other.chat.model = c.default_model.clone();
            other.chat.push("assistant", "waiting".into());
            other.chat.ask(
                json!("same"),
                None,
                true,
                json!({
                    "command":"second", "choices":["once", "deny"]
                }),
            );
            c.tabs.push(other);
        });
    });
    let mut chat = Chat::mount(cx, &mut rx);
    chat.pending("first");
    let pill = chat.with(|ws, _, _| ws.trigger_bounds.model_trigger_bounds().unwrap());
    chat.1.simulate_click(pill.center(), Modifiers::none());
    chat.1.run_until_parked();
    chat.with(|ws, w, cx| {
        assert!(ws.trigger_bounds.model_search_focused(w, cx));
        assert!(ws.workspace.composer.model_filter.is_empty());
    });
    chat.1.simulate_input("swift");
    chat.with(|ws, w, cx| {
        assert!(ws.trigger_bounds.model_search_focused(w, cx));
        let composer = &ws.workspace.composer;
        assert_eq!(composer.model_filter, "swift");
        assert_eq!(composer.model_id, "alpha");
        assert_eq!(composer.active_model_selection().unwrap().1, "swift");
    });
    chat.press("escape");
    chat.pending("first");
    chat.click(OPEN);
    chat.opened();
    assert!(chat.1.debug_bounds("overview-add-tool").is_none());
    chat.press("secondary-g");
    chat.opened();
    assert!(chat.1.debug_bounds("tool-tab-strip").is_none());
    chat.1.simulate_input("hidden");
    chat.press("enter");
    chat.press("escape");
    assert!(chat.focus_id().contains(OPEN));
    chat.pending("first");
    quiet(&rx);

    // Change the displayed owner with the drawer up. The request id alone is ambiguous.
    chat.click(OPEN);
    let pane = chat.opened();
    chat.change(|c| assert!(c.select_silent(1)));
    chat.pending("second");
    chat.with(|ws, w, cx| {
        assert!(!pane.is_rendered(w));
        assert_eq!(cx.global::<Pcg>().0.selected, 1);
        assert!(ws.composer_input.read(cx).text().is_empty());
    });
    chat.change(|c| assert!(c.select_silent(0)));
    chat.pending("first");
    chat.with(|ws, _, cx| {
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.selected, 0);
        assert!(c.tabs.iter().all(|tab| tab.draft.is_empty()));
        assert!(ws.composer_input.read(cx).text().is_empty());
        assert_eq!(ws.workspace.composer.model_id, "alpha");
    });
    // Count both projections together: only the newly shown chat needs its first read.
    let Command::Rpc { method, params, .. } = rx.try_recv().unwrap() else {
        panic!("expected control read for the new session")
    };
    assert_eq!(method, "session.control.read");
    assert_eq!(params["session_id"], "s2");
    quiet(&rx);
}
