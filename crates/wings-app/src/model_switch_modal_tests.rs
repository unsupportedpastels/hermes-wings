use super::super::tests::{click, event, open, show};
use super::*;
use crate::workspace::sounds_glue::snapshot_live_client;
use gpui::{Modifiers, VisualTestContext, WindowHandle};
use serde_json::{Value, json};
use std::collections::HashMap;
use tokio::sync::mpsc::UnboundedReceiver;
use wings_protocol::api::{Command, Event};
use wings_protocol::core::{Model, Phase};

fn mdl(name: &str) -> Model {
    Model {
        provider: "p".into(),
        model: name.into(),
    }
}

/// The model requests sent so far.
fn sent(rx: &mut UnboundedReceiver<Command>) -> Vec<(u64, Value)> {
    std::iter::from_fn(|| rx.try_recv().ok())
        .filter_map(|cmd| match cmd {
            Command::Rpc { id, method, params } if method == "session.mutate" => Some((id, params)),
            _ => None,
        })
        .collect()
}

fn refuse(cx: &mut VisualTestContext, id: u64, sid: &str, token: &str) {
    let result = Ok(json!({"session_id": sid, "status": "confirmation_required",
        "confirm": token, "confirm_message": "Large context"}));
    event(cx, Event::Result { id, result });
}

/// Picks a guarded model in `view`'s chat, by the call every native picker makes.
fn guarded(
    cx: &mut VisualTestContext,
    rx: &mut UnboundedReceiver<Command>,
    view: u64,
    token: &str,
) {
    cx.update(|_, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.select_model_for_view(view, mdl("big-900k"), None);
        });
    });
    let id = sent(rx).pop().expect("the pick").0;
    refuse(cx, id, &format!("s{view}"), token);
}

fn on_screen(win: WindowHandle<Ws>, cx: &mut VisualTestContext) -> Option<String> {
    win.read_with(cx, |ws, _| shown(ws).map(|(_, token)| token.to_owned()))
        .unwrap()
}

fn toasts(win: WindowHandle<Ws>, cx: &mut VisualTestContext) -> Vec<String> {
    win.read_with(cx, |ws, _| {
        ws.shell.toasts.iter().map(|t| t.title.clone()).collect()
    })
    .unwrap()
}

fn confirms(rx: &mut UnboundedReceiver<Command>) -> Vec<(Value, Value)> {
    sent(rx)
        .into_iter()
        .map(|(_, p)| (p["session_id"].clone(), p["payload"]["confirm"].clone()))
        .collect()
}

#[gpui::test]
fn switch_anyway_resends_the_token_and_every_other_way_keeps_the_model(
    cx: &mut gpui::TestAppContext,
) {
    let (win, mut cx, mut rx) = open(cx);
    let cx = &mut cx;
    guarded(cx, &mut rx, 1, "tok");
    assert_eq!(on_screen(win, cx).as_deref(), Some("tok"));
    click(cx, "model-switch-confirm");
    assert_eq!(confirms(&mut rx), [(json!("s1"), json!("tok"))]);
    assert_eq!(on_screen(win, cx), None);

    // Enter answers the focused button, and the dialog opens on the safe one.
    for way in ["escape", "enter", "space", "button", "outside"] {
        guarded(cx, &mut rx, 1, way);
        assert_eq!(on_screen(win, cx).as_deref(), Some(way));
        match way {
            "button" => click(cx, "model-switch-keep"),
            "outside" => {
                cx.simulate_click(gpui::point(px(4.0), px(4.0)), Modifiers::none());
                cx.run_until_parked();
            }
            key => cx.simulate_keystrokes(key),
        }
        assert_eq!(on_screen(win, cx), None, "{way}");
        assert!(confirms(&mut rx).is_empty(), "{way}");
        cx.update(|_, cx| assert!(!cx.global::<Pcg>().0.tabs[0].needs_input()));
    }

    guarded(cx, &mut rx, 1, "keys");
    cx.simulate_keystrokes("tab enter");
    assert_eq!(confirms(&mut rx), [(json!("s1"), json!("keys"))]);
}

#[gpui::test]
fn a_background_chats_question_is_marked_and_waits_for_its_own_view(cx: &mut gpui::TestAppContext) {
    let (win, mut cx, mut rx) = open(cx);
    let cx = &mut cx;
    guarded(cx, &mut rx, 2, "two");
    assert_eq!(on_screen(win, cx), None);
    cx.update(|_, cx| {
        let client = &cx.global::<Pcg>().0;
        assert!(client.tabs[1].needs_input() && !client.tabs[0].needs_input());
        let seen = snapshot_live_client(client, true, &HashMap::new());
        let ids: Vec<_> = seen
            .prompts
            .iter()
            .map(|p| (p.view_id, p.detail.as_str()))
            .collect();
        assert_eq!(ids, [(Some(2), "Large context")]);
    });
    guarded(cx, &mut rx, 1, "one");
    assert_eq!(on_screen(win, cx).as_deref(), Some("one"));
    show(win, cx, 1);
    assert_eq!(on_screen(win, cx).as_deref(), Some("two"));
    click(cx, "model-switch-confirm");
    assert_eq!(confirms(&mut rx), [(json!("s2"), json!("two"))]);
    show(win, cx, 0);
    assert_eq!(on_screen(win, cx).as_deref(), Some("one"));
}

#[gpui::test]
fn stale_offline_and_repeated_refusals_tell_the_user(cx: &mut gpui::TestAppContext) {
    let (win, mut cx, mut rx) = open(cx);
    let cx = &mut cx;
    guarded(cx, &mut rx, 1, "tok");
    cx.update(|_, cx| cx.update_global::<Pcg, _>(|g, _| g.0.phase = Phase::Lost));
    click(cx, "model-switch-confirm");
    assert!(confirms(&mut rx).is_empty());
    assert_eq!(on_screen(win, cx).as_deref(), Some("tok"), "it waits");
    assert_eq!(toasts(win, cx), [s::DESKTOP_MODEL_SWITCH_FAILED]);
    cx.update(|_, cx| cx.update_global::<Pcg, _>(|g, _| g.0.phase = Phase::Online));

    click(cx, "model-switch-confirm");
    let id = sent(&mut rx)[0].0;
    refuse(cx, id, "s1", "again");
    assert_eq!(on_screen(win, cx), None, "never a loop");
    assert_eq!(toasts(win, cx).len(), 2);

    cx.update(|_, cx| {
        cx.update_global::<Pcg, _>(|g, _| g.0.tabs[0].chat.model = mdl("current"));
    });
    guarded(cx, &mut rx, 1, "old");
    cx.update(|_, cx| {
        cx.update_global::<Pcg, _>(|g, _| g.0.tabs[0].chat.model = mdl("newer"));
    });
    click(cx, "model-switch-confirm");
    assert!(confirms(&mut rx).is_empty());
    let last = toasts(win, cx).pop();
    assert_eq!(last.as_deref(), Some(s::DESKTOP_MODEL_SWITCH_STALE_NOTICE));
}

#[gpui::test]
fn an_expired_sign_in_offers_the_accounts_page_in_one_notice(cx: &mut gpui::TestAppContext) {
    let (win, mut cx, _rx) = open(cx);
    let cx = &mut cx;
    for seq in 1..3 {
        let payload = json!({"session_id": "s1", "operation": "model", "status": "refused",
            "reason": "provider_reauth_required", "field": "codex", "target_model": "m"});
        let params = json!({"type": "session.updated", "session_id": "s1", "seq": seq,
            "payload": payload});
        let method = "event".to_owned();
        event(cx, Event::Notification { method, params });
    }
    win.update(cx, |ws, window, cx| {
        let [toast] = ws.shell.toasts.as_slice() else {
            panic!("one notice for one sign-in: {:?}", ws.shell.toasts);
        };
        // The sign-in health notice of the same provider takes this id over.
        assert_eq!(toast.id, "notice:default:codex");
        assert_eq!(toast.action_label.as_deref(), Some("Sign in again"));
        let command = toast.action_command.clone().unwrap();
        ws.run_command(&command, window, cx);
        assert!(ws.shell.toasts.is_empty());
        let settings = wings_shell::model::NavDestination::Settings;
        assert_eq!(ws.shell.active_nav, settings);
    })
    .unwrap();
}
