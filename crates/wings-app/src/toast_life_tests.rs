use gpui::{TestAppContext, WindowHandle};
use wings_shell::model::{ToastItem, ToastTone as T};

use super::*;
use crate::globals::register_globals;
use crate::{RuntimeOptions, install_test_guards};

fn window(cx: &mut TestAppContext) -> WindowHandle<WingsWorkspace> {
    install_test_guards();
    let options = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, options.clone(), None));
    cx.add_window(|w, cx| {
        let mut ws = WingsWorkspace::new_for_options(options, w, cx);
        ws.shell.toasts.clear();
        ws
    })
}

fn edit(
    win: &WindowHandle<WingsWorkspace>,
    cx: &mut TestAppContext,
    f: impl FnOnce(&mut WingsWorkspace, &mut Cx<'_>),
) {
    win.update(cx, |ws, _, cx| {
        f(ws, cx);
        cx.notify();
    })
    .unwrap();
    cx.run_until_parked();
}

fn wait(cx: &mut TestAppContext, ms: u64) {
    cx.executor().advance_clock(Duration::from_millis(ms));
    cx.run_until_parked();
}

fn shown(win: &WindowHandle<WingsWorkspace>, cx: &mut TestAppContext) -> Vec<String> {
    let titles = |ws: &WingsWorkspace| ws.shell.toasts.iter().map(|t| t.title.clone()).collect();
    win.read_with(cx, |ws, _| titles(ws)).unwrap()
}

#[gpui::test]
fn a_message_leaves_after_five_seconds_and_an_error_stays(cx: &mut TestAppContext) {
    let win = window(cx);
    edit(&win, cx, |ws, cx| {
        ws.toast("Saved", None, T::Success, cx);
        ws.toast("Failed", None, T::Danger, cx);
        ws.toast("Careful", None, T::Warning, cx);
    });
    wait(cx, 4_900);
    assert_eq!(shown(&win, cx).len(), 3);
    wait(cx, 200);
    assert_eq!(shown(&win, cx), ["Failed", "Careful"]);
    wait(cx, 3_600_000);
    assert_eq!(shown(&win, cx).len(), 2);
}

#[gpui::test]
fn the_clock_stops_while_it_is_read_and_starts_over_when_shown_again(cx: &mut TestAppContext) {
    let win = window(cx);
    let hover = |cx: &mut TestAppContext, over| {
        edit(&win, cx, |ws, _| {
            ws.shell.apply_action(&ShellAction::HoverToasts(over));
        });
    };
    let show = |cx: &mut TestAppContext| {
        edit(&win, cx, |ws, _| {
            ws.shell
                .push_toast(ToastItem::new("same", "Saved", T::Success));
        });
    };
    show(cx);
    wait(cx, 3_000);
    hover(cx, true);
    wait(cx, 60_000);
    assert_eq!(shown(&win, cx).len(), 1, "it is being read");
    hover(cx, false);
    wait(cx, 1_900);
    assert_eq!(shown(&win, cx).len(), 1, "two seconds were left");
    show(cx);
    wait(cx, 4_900);
    assert_eq!(shown(&win, cx).len(), 1, "it was shown again");
    wait(cx, 200);
    assert!(shown(&win, cx).is_empty());
}

#[gpui::test]
fn messages_wait_until_a_password_question_is_answered(cx: &mut TestAppContext) {
    let win = window(cx);
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    cx.update(|cx| {
        let mut client = wings_protocol::core::Client::new(tx);
        client.tabs[0].secret_waiting = true;
        cx.set_global(Pcg(client));
    });
    edit(&win, cx, |ws, cx| {
        ws.toast("Saved", None, T::Success, cx);
        ws.toast("Failed", None, T::Danger, cx);
    });
    wait(cx, 60_000);
    let drawn = |cx: &mut TestAppContext| {
        win.read_with(cx, |ws, _| ws.shell.toast_order().len())
            .unwrap()
    };
    assert_eq!((drawn(cx), shown(&win, cx).len()), (0, 2));
    cx.update(|cx| cx.global_mut::<Pcg>().0.tabs[0].secret_waiting = false);
    edit(&win, cx, |_, _| {});
    assert_eq!(drawn(cx), 2);
    wait(cx, 5_100);
    assert_eq!(shown(&win, cx), ["Failed"]);
}

#[gpui::test]
fn details_are_copied_whole_and_clear_all_leaves_nothing(cx: &mut TestAppContext) {
    let win = window(cx);
    let long = "line\n".repeat(100);
    let (text, id) = (long.clone(), "e".to_owned());
    edit(&win, cx, move |ws, cx| {
        ws.toast("Failed", Some(text), T::Danger, cx);
        ws.shell.toasts[0].id.clone_from(&id);
        copy_detail(ws, id, cx);
    });
    let copied = cx.read_from_clipboard().and_then(|c| c.text());
    assert_eq!(copied.as_deref(), Some(long.as_str()));
    edit(&win, cx, |ws, cx| {
        ws.toast("Saved", None, T::Success, cx);
        clear(ws, cx);
    });
    assert!(shown(&win, cx).is_empty());
}
