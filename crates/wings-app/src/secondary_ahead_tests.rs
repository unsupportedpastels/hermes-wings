use gpui::{TestAppContext, WindowHandle};
use wings_shell::model::{NavDestination as Nd, ShellAction};

use super::*;
use crate::globals::{WebViewHostGlobal, register_globals};
use crate::{RuntimeOptions, install_test_guards};

fn rig(name: &str, cx: &mut TestAppContext) -> (WindowHandle<Ws>, std::path::PathBuf) {
    install_test_guards();
    let dir = std::env::temp_dir().join(format!("wings-ahead-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("index.html"), "<!doctype html>").unwrap();
    cx.update(|cx| register_globals(cx, RuntimeOptions::default(), None));
    let options = RuntimeOptions {
        fixture_mode: true,
        webapp_dir: Some(dir.clone()),
        ..Default::default()
    };
    let win = cx.add_window(|w, cx| Ws::new_for_options(options, w, cx));
    cx.run_until_parked();
    (win, dir)
}

fn act(win: WindowHandle<Ws>, action: ShellAction, cx: &mut TestAppContext) {
    win.update(cx, |ws, w, cx| ws.handle_shell_action(action, w, cx))
        .unwrap();
    cx.run_until_parked();
}

fn pass(time: Duration, cx: &mut TestAppContext) {
    cx.background_executor.advance_clock(time);
    cx.run_until_parked();
}

/// The one web view: what it shows, whether it is hidden and whether it showed another page before.
fn page(cx: &mut TestAppContext) -> Option<(String, bool, bool)> {
    cx.update(|cx| {
        let host = cx.try_global::<WebViewHostGlobal>()?.test_host()?;
        let nav = host.backend()?.nav_state();
        let path = nav.url.splitn(4, '/').last().unwrap_or_default().to_owned();
        Some((path, host.is_hidden(), nav.can_go_back))
    })
}

const POINT: ShellAction = ShellAction::PointAtNav(Some(Nd::Settings));

#[gpui::test]
fn pointing_at_a_page_starts_an_empty_one_that_the_click_uses(cx: &mut TestAppContext) {
    let (win, dir) = rig("click", cx);
    act(win, POINT, cx);
    act(win, ShellAction::PointAtNav(None), cx);
    pass(POINTED_FOR, cx);
    assert_eq!(page(cx), None, "passing over starts nothing");

    act(win, POINT, cx);
    pass(POINTED_FOR, cx);
    assert_eq!(page(cx).unwrap(), ("__wings_blank".to_owned(), true, false));
    act(win, ShellAction::SelectNav(Nd::Settings), cx);
    let (path, hidden, used_before) = page(cx).unwrap();
    assert!(!hidden && used_before, "the prepared one is used");
    assert!(path.contains("#/settings"), "{path}");
    pass(KEPT_FOR * 2, cx);
    assert_eq!(page(cx).unwrap().0, path, "an opened page stays");
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn an_empty_page_goes_without_a_click_or_when_the_settings_changed(cx: &mut TestAppContext) {
    let (win, dir) = rig("unused", cx);
    act(win, POINT, cx);
    pass(POINTED_FOR, cx);
    pass(KEPT_FOR, cx);
    assert_eq!(page(cx), None);

    act(win, POINT, cx);
    pass(POINTED_FOR, cx);
    assert_eq!(page(cx).unwrap().0, "__wings_blank");
    win.update(cx, |ws, _, _| ws.workspace.active_profile = "other".into())
        .unwrap();
    act(win, ShellAction::SelectNav(Nd::Settings), cx);
    let (path, _, used_before) = page(cx).unwrap();
    assert!(!used_before, "its script names the agent it was made for");
    assert!(path.contains("#/settings"), "{path}");
    let _ = std::fs::remove_dir_all(dir);
}
