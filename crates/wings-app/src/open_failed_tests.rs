use gpui::{Modifiers, TestAppContext, VisualTestContext, WindowHandle, size};

use super::*;
use crate::globals::register_globals;
use crate::{RuntimeOptions, install_test_guards};

fn window(cx: &mut TestAppContext) -> WindowHandle<WingsWorkspace> {
    install_test_guards();
    let options = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, options.clone(), None));
    cx.open_window(size(px(1_200.0), px(800.0)), |w, cx| {
        WingsWorkspace::new_for_options(options, w, cx)
    })
}

fn fail(win: &WindowHandle<WingsWorkspace>, address: &str, cx: &mut TestAppContext) {
    let why = "no browser";
    win.update(cx, |ws, _, cx| {
        ws.push_open_external_failure(address, why, cx);
        cx.notify();
    })
    .unwrap();
    cx.run_until_parked();
}

fn open(win: &WindowHandle<WingsWorkspace>, cx: &TestAppContext) -> Option<OpenFailed> {
    win.read_with(cx, |ws, _| ws.open_failed.clone()).unwrap()
}

#[gpui::test]
fn a_link_that_does_not_open_shows_its_whole_address_to_copy(cx: &mut TestAppContext) {
    let win = window(cx);
    let address = "https://example.com/a?token=abc&next=%2Fb#part";
    fail(&win, address, cx);
    let shown = open(&win, cx).unwrap();
    assert_eq!(
        (shown.address.as_str(), shown.missing_file),
        (address, false)
    );
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    let copy = vcx
        .debug_bounds("portal-open-failed-copy")
        .unwrap()
        .center();
    vcx.simulate_click(copy, Modifiers::default());
    let text = vcx.read_from_clipboard().and_then(|c| c.text());
    assert_eq!(text.as_deref(), Some(address));
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("portal-open-failed").is_none());
    let toasts = win.read_with(&vcx, |ws, _| ws.shell.toasts.len()).unwrap();
    assert_eq!(toasts, 0, "one message is enough");
}

#[gpui::test]
fn a_file_that_is_not_here_is_called_missing(cx: &mut TestAppContext) {
    let win = window(cx);
    let dir = std::env::temp_dir().join(format!("wings-open-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("a b.txt");
    let address = format!("file://{}", file.display()).replace(' ', "%20");
    fail(&win, &address, cx);
    let shown = open(&win, cx).unwrap();
    assert_eq!((shown.address, shown.missing_file), (address.clone(), true));

    win.update(cx, |ws, _, _| ws.open_failed = None).unwrap();
    std::fs::write(&file, "x").unwrap();
    fail(&win, &address, cx);
    assert_eq!(open(&win, cx), None, "the file is there");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[gpui::test]
fn a_link_that_is_not_allowed_gets_no_dialog(cx: &mut TestAppContext) {
    let win = window(cx);
    fail(&win, "javascript:alert(1)", cx);
    assert_eq!(open(&win, cx), None);
    let title = win.read_with(cx, |ws, _| ws.shell.toasts[0].title.clone());
    assert_eq!(title.unwrap(), "Blocked link");
}
