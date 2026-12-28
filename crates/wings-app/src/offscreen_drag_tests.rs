//! The first press must use the painted hit map, before any hover can refresh it.
use super::{Pcg, Phase, Ws};
use crate::live_client::refetch_tests::harness::synth_runtime;
use crate::{
    ConnectionMode, LoadedWorkspace, RuntimeOptions, install_test_guards, register_globals,
};
use gpui::{
    ClipboardItem, Focusable, Modifiers, MouseButton::Left, TestAppContext, VisualTestContext,
    point, px, size,
};
use serde_json::json;
use std::time::Duration;
use wings_protocol::api::Event;
use wings_ui::work;

#[gpui::test]
fn first_drag_after_composer_focus_and_a_clipped_delta(cx: &mut TestAppContext) {
    install_test_guards();
    let _clock = crate::live_project::reuse::pin_epoch_s(120);
    let (rt, _wire, events, wake) = synth_runtime();
    let opts = RuntimeOptions {
        single_instance_enabled: false,
        ..Default::default()
    };
    cx.update(|app| {
        register_globals(app, opts.clone(), Some(rt));
        let client = &mut app.global_mut::<Pcg>().0;
        client.phase = Phase::Online;
        let chat = &mut client.tabs[0].chat;
        chat.id = "wind".into();
        chat.stored = "wind".into();
        for i in 0..48 {
            chat.push("user", format!("Station {i}"));
            chat.push("assistant", format!("Check the wind at station {i}."));
        }
        chat.push("user", "Latest observation?".into());
    });
    let win = cx.open_window(size(px(1060.), px(600.)), |_, cx| {
        Ws::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Connected,
            opts,
            cx,
        )
    });
    win.update(cx, |ws, w, c| {
        ws.sync_live_after(w, c);
        ws.start_live_pump(w, c);
        w.activate_window();
        w.focus(&ws.focus, c);
    })
    .unwrap();
    cx.run_until_parked();
    let mut v = VisualTestContext::from_window(win.into(), cx);
    let send = |v: &mut VisualTestContext, kind: &str, text: &str| {
        let before = work::so_far();
        events
            .send(Event::Notification {
                method: "event".into(),
                params: json!({"type":kind,"session_id":"wind","payload":{"text":text}}),
            })
            .unwrap();
        wake.signal();
        v.run_until_parked();
        v.executor().advance_clock(Duration::from_millis(50));
        v.run_until_parked();
        work::so_far().chat_builds - before.chat_builds
    };
    send(&mut v, "message.start", "");
    send(&mut v, "message.delta", "Wind:");
    v.simulate_keystrokes("pageup pageup pageup pageup");
    v.executor().advance_clock(Duration::from_millis(1200));
    v.run_until_parked();
    assert_eq!(send(&mut v, "message.delta", " north"), 0);
    let b = win
        .read_with(&v, |ws, _| {
            let bounds = ws.transcript_scroll.bounds();
            ws.workspace
                .transcript
                .selection
                .debug_block_bounds()
                .into_iter()
                .find(|(_, text, r)| {
                    text.starts_with("Check the wind")
                        && r.top() > bounds.top() + px(55.)
                        && r.bottom() < bounds.bottom() - px(45.)
                })
                .unwrap()
                .2
        })
        .unwrap();
    let p = point(b.left() + px(3.), b.top() + px(9.));
    let end = point(p.x + px(70.), p.y);
    let m = Modifiers::default();
    let drag = |v: &mut VisualTestContext| {
        v.simulate_mouse_down(p, Left, m);
        v.simulate_mouse_move(end, Some(Left), m);
        v.simulate_mouse_up(end, Left, m);
        win.read_with(v, |ws, _| {
            let tr = &ws.workspace.transcript;
            tr.selection.selected_text(&tr.messages)
        })
        .unwrap()
    };
    v.simulate_mouse_move(p, None, m);
    assert_eq!(drag(&mut v), "Check the");
    v.simulate_mouse_move(p, None, m);
    v.simulate_keystrokes("enter");
    win.update(&mut v, |ws, w, c| {
        assert!(ws.composer_input.focus_handle(c).is_focused(w));
        assert!(!ws.workspace.transcript.selection.has_selection());
    })
    .unwrap();
    send(&mut v, "message.delta", " west");
    assert_eq!(send(&mut v, "message.delta", " now"), 0);
    v.update(|w, _| assert_eq!(w.mouse_position(), p));
    assert_eq!(drag(&mut v), "Check the");
    v.update(|_, app| app.write_to_clipboard(ClipboardItem::new_string("old".into())));
    v.dispatch_action(crate::bootstrap::Copy);
    assert_eq!(
        v.read(|app| app.read_from_clipboard().unwrap().text().unwrap()),
        "Check the"
    );
}
