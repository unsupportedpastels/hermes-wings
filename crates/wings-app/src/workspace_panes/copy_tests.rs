//! Hold a real Copy gesture across navigation without a second pointer press.
use super::{ConnectionMode, WingsWorkspace as Ws, take_pane_render_counts};
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
use crate::{RuntimeOptions, install_test_guards};
use gpui::{
    App, ClipboardItem, MouseButton::Left, MouseUpEvent, PlatformInput, TestAppContext,
    VisualTestContext, Window,
};
use wings_protocol::core::{Client, Phase};

const COPY: &str = "transcript-code-copy";
const A: &str = "\t水 e\u{301}  \n";
const B: &str = "\t木 e\u{301}  \n";

fn check(w: &Window, cx: &App, id: &str, code: &str) -> (usize, u64) {
    let root = w.root::<Ws>().flatten().unwrap();
    let ws = root.read(cx);
    let client = &cx.global::<Pcg>().0;
    let selected = &client.tabs[client.selected];
    assert_eq!(selected.chat.stored, id);
    assert_eq!(ws.live.last_timeline_rev.unwrap().0, selected.view_id);
    assert_eq!(ws.workspace.active_session_id.as_deref(), Some(id));
    let tr = &ws.workspace.transcript;
    assert!(tr.messages[1].content.contains(code));
    assert!(tr.selection.selected_text(&tr.messages).is_empty());
    assert!(ws.focus.is_focused(w));
    (ws.shell.toasts.len(), ws.next_toast_id)
}

fn held_copy(cx: &mut TestAppContext, round_trip: bool) {
    install_test_guards();
    let (tx, mut wire) = tokio::sync::mpsc::unbounded_channel();
    let options = RuntimeOptions {
        single_instance_enabled: false,
        ..Default::default()
    };
    cx.update(|cx| {
        register_globals(cx, options.clone(), None);
        crate::bootstrap::install_app_menus(cx);
        let mut client = Client::new(tx);
        client.phase = Phase::Online;
        for (id, text) in [("one", A), ("two", B)] {
            if id == "two" {
                client.new_tab();
            }
            client.chat.id = id.into();
            client.chat.stored = id.into();
            client.chat.push("user", "prompt".into());
            client
                .chat
                .push("assistant", format!("~~~diff\n{text}\n~~~"));
        }
        client.select(0);
        cx.set_global(Pcg(client));
    });
    let win = cx.add_window(|_, cx| {
        Ws::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Connected,
            options,
            cx,
        )
    });
    win.update(cx, |ws, w, cx| {
        w.activate_window();
        ws.sync_live_after(w, cx);
        w.focus(&ws.focus, cx);
        cx.notify();
    })
    .unwrap();
    cx.run_until_parked();
    let mut v = VisualTestContext::from_window(win.into(), cx);
    let block = v.debug_bounds("transcript-code-block").unwrap();
    v.simulate_mouse_move(block.center(), None, Default::default());
    v.run_until_parked();
    let position = v.debug_bounds(COPY).unwrap().center();
    v.simulate_mouse_move(position, None, Default::default());
    v.write_to_clipboard(ClipboardItem::new_string("untouched".into()));
    v.simulate_mouse_down(position, Left, Default::default());
    v.run_until_parked();
    assert_eq!(v.debug_bounds(COPY).unwrap().center(), position);
    let (id, code) = if round_trip { ("one", A) } else { ("two", B) };
    take_pane_render_counts();
    let before = v.update(|w, cx| {
        let root = w.root::<Ws>().flatten().unwrap();
        let before = check(w, cx, "one", A);
        root.update(cx, |ws, cx| {
            crate::keymap_run::run_menu(ws, "session.next", w, cx)
        });
        assert_eq!(check(w, cx, "two", B), before);
        if round_trip {
            root.update(cx, |ws, cx| {
                crate::keymap_run::run_menu(ws, "session.prev", w, cx)
            });
            assert_eq!(check(w, cx, "one", A), before);
        }
        // Separate normal navigation requests from any work done by Copy.
        while wire.try_recv().is_ok() {}
        assert_eq!(take_pane_render_counts().transcript, 0);
        if round_trip {
            w.refresh();
        } else {
            w.dispatch_event(
                PlatformInput::MouseUp(MouseUpEvent {
                    button: Left,
                    position,
                    click_count: 1,
                    ..Default::default()
                }),
                cx,
            );
        }
        before
    });
    v.run_until_parked();
    if round_trip {
        assert!(take_pane_render_counts().transcript > 0);
        assert_eq!(v.debug_bounds(COPY).unwrap().center(), position);
        v.simulate_mouse_up(position, Left, Default::default());
        v.run_until_parked();
    }
    assert_eq!(
        v.read_from_clipboard().unwrap().text().as_deref(),
        Some("untouched")
    );
    assert_eq!(v.update(|w, cx| check(w, cx, id, code)), before);
    assert!(wire.is_empty());
    assert_eq!(v.debug_bounds(COPY).unwrap().center(), position);
    v.simulate_click(position, Default::default());
    v.run_until_parked();
    assert_eq!(
        v.read_from_clipboard().unwrap().text().as_deref(),
        Some(code)
    );
    assert_eq!(
        v.update(|w, cx| check(w, cx, id, code)),
        (before.0 + 1, before.1 + 1)
    );
    assert!(wire.is_empty());
}

#[gpui::test]
fn copy_rejects_the_previous_chat_before_redraw(cx: &mut TestAppContext) {
    held_copy(cx, false);
}
#[gpui::test]
fn copy_rejects_a_round_trip_after_redraw(cx: &mut TestAppContext) {
    held_copy(cx, true);
}
