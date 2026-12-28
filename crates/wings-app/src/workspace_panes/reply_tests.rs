//! A tab round trip can leave the same Reply under a held pointer.
use super::{ConnectionMode, WingsWorkspace as Ws, take_pane_render_counts};
use crate::bootstrap::{NextTab, PreviousTab, install_app_menus};
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
use crate::{RuntimeOptions, install_test_guards};
use gpui::{
    Focusable, MouseButton::Left, MouseUpEvent, PlatformInput, TestAppContext, VisualTestContext,
};
use wings_protocol::core::{Client, Phase, ReplyTo, ReplyToAuthor};

const REPLY: &str = "aui_user-reply-action";

fn held_reply(cx: &mut TestAppContext, redraw: bool) {
    install_test_guards();
    let (tx, mut wire) = tokio::sync::mpsc::unbounded_channel();
    let options = RuntimeOptions {
        single_instance_enabled: false,
        ..Default::default()
    };
    cx.update(|cx| {
        register_globals(cx, options.clone(), None);
        install_app_menus(cx);
        let mut client = Client::new(tx);
        client.phase = Phase::Online;
        for id in ["one", "two"] {
            if id == "two" {
                client.new_tab();
            }
            client.chat.id = id.into();
            client.chat.stored = id.into();
            let row = client.chat.push("user", format!("topic {id}"));
            client.chat.rows[row].durable_id = Some(43);
            client.draft = format!("draft {id}");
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
    let prompt = v.debug_bounds("transcript-user-message").unwrap().center();
    v.simulate_mouse_move(prompt, None, Default::default());
    v.run_until_parked();
    let position = v.debug_bounds(REPLY).unwrap().center();
    v.simulate_mouse_move(position, None, Default::default());
    v.simulate_mouse_down(position, Left, Default::default());
    v.run_until_parked();
    assert_eq!(v.debug_bounds(REPLY).unwrap().center(), position);
    // Each menu action defers its update. Observe both hops before GPUI draws.
    take_pane_render_counts();
    v.update(|w, cx| {
        let focus = w.focused(cx).unwrap();
        focus.dispatch_action(&NextTab, w, cx);
        w.defer(cx, |w, cx| {
            let root = w.root::<Ws>().flatten().unwrap();
            assert_eq!(
                root.read(cx).workspace.active_session_id.as_deref(),
                Some("two")
            );
        });
        focus.dispatch_action(&PreviousTab, w, cx);
        w.defer(cx, move |w, cx| {
            let root = w.root::<Ws>().flatten().unwrap();
            assert_eq!(
                root.read(cx).workspace.active_session_id.as_deref(),
                Some("one")
            );
            assert_eq!(take_pane_render_counts().transcript, 0);
            if redraw {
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
        });
    });
    v.run_until_parked();
    if redraw {
        assert!(take_pane_render_counts().transcript > 0);
        assert_eq!(v.debug_bounds(REPLY).unwrap().center(), position);
        v.simulate_mouse_up(position, Left, Default::default());
        v.run_until_parked();
    }
    let check = |v: &mut VisualTestContext, quote: Option<ReplyTo>| {
        v.update(|w, cx| {
            let root = w.root::<Ws>().flatten().unwrap();
            let ws = root.read(cx);
            let c = &cx.global::<Pcg>().0;
            assert_eq!(c.chat.id, "one");
            assert_eq!(c.pending_reply(), quote.as_ref());
            assert!(c.tabs[1].pending_reply().is_none());
            assert_eq!(c.tabs[1].draft, "draft two");
            assert_eq!(c.draft, "draft one");
            assert_eq!(ws.composer_input.read(cx).text(), "draft one");
            assert_eq!(ws.workspace.composer.pending_reply, quote);
            assert_eq!(
                ws.composer_input.focus_handle(cx).is_focused(w),
                quote.is_some()
            );
        });
        assert_eq!(
            v.debug_bounds("composer-reply-bar").is_some(),
            quote.is_some()
        );
    };
    check(&mut v, None);
    while let Ok(command) = wire.try_recv() {
        if let wings_protocol::api::Command::Rpc { method, .. } = command {
            assert_ne!(method, "prompt.submit");
        }
    }
    v.simulate_click(position, Default::default());
    v.run_until_parked();
    check(
        &mut v,
        Some(ReplyTo {
            author: ReplyToAuthor::User,
            excerpt: "topic one".into(),
            message_id: None,
            row_id: Some(43),
        }),
    );
    assert!(wire.is_empty());
}

#[gpui::test]
fn reply_rejects_a_tab_round_trip_before_redraw(cx: &mut TestAppContext) {
    held_reply(cx, false);
}

#[gpui::test]
fn reply_rejects_a_tab_round_trip_after_redraw(cx: &mut TestAppContext) {
    held_reply(cx, true);
}
