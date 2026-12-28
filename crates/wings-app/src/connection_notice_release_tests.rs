use super::*;
use gpui::TestAppContext;

#[gpui::test]
fn released_workspaces_are_removed_from_escalation_toast_state(cx: &mut TestAppContext) {
    crate::install_test_guards();
    let opts = crate::RuntimeOptions::default();
    cx.update(|cx| crate::globals::register_globals(cx, opts.clone(), None));
    let main = cx.add_window(|_, cx| {
        WingsWorkspace::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Connected,
            opts.clone(),
            cx,
        )
    });
    let _ = main.update(cx, |ws, _, cx| tell_stopped(ws, cx));
    for _ in 0..15 {
        let win = cx.add_window(|_, cx| {
            WingsWorkspace::from_loaded(
                LoadedWorkspace::empty(None),
                ConnectionMode::Connected,
                opts.clone(),
                cx,
            )
        });
        let _ = win.update(cx, |ws, w, cx| {
            tell_stopped(ws, cx);
            w.remove_window();
        });
        cx.run_until_parked();
    }
    let count = cx.read(|cx| {
        cx.try_global::<EscalationToastState>()
            .map_or(0, EscalationToastState::active_len)
    });
    assert_eq!(
        count, 1,
        "closed workspaces must be evicted from EscalationToastState"
    );
}
