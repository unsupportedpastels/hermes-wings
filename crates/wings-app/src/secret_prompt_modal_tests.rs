use super::*;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::register_globals;
use crate::workspace::ConnectionMode;
use crate::workspace::sounds_glue::snapshot_live_client;
use crate::{RuntimeOptions, install_test_guards};
use gpui::{ClipboardItem, Modifiers, VisualTestContext, WindowHandle};
use serde_json::{Value, json};
use std::collections::HashMap;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::core::secret_prompts::SecretPromptKey;
use wings_protocol::core::{Phase, Tab};

const PASSWORD: &str = "synthetic-pass-9d2";

pub(super) fn event(cx: &mut VisualTestContext, event: Event) {
    cx.update(|window, cx| {
        cx.update_global::<Pcg, _>(|g, _| g.0.event(event));
        window.refresh();
    });
    cx.run_until_parked();
}

fn ask(cx: &mut VisualTestContext, id: &str, method: &str, params: Value) {
    event(
        cx,
        Event::Request {
            id: json!(id),
            method: method.into(),
            params,
        },
    );
}

pub(crate) fn open(
    cx: &mut gpui::TestAppContext,
) -> (
    WindowHandle<Ws>,
    VisualTestContext,
    UnboundedReceiver<Command>,
) {
    install_test_guards();
    let (tx, rx) = unbounded_channel();
    let opts = RuntimeOptions {
        fixture_mode: true,
        ..RuntimeOptions::default()
    };
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        let mut client = Client::new(tx);
        client.connect(Connection {
            url: "https://gateway.invalid".into(),
            profile: "default".into(),
            ..Default::default()
        });
        client.event(Event::Connecting(String::new()));
        client.event(Event::Connected);
        client.tabs = ["s1", "s2"]
            .into_iter()
            .zip(1..)
            .map(|(sid, view)| {
                let mut tab = Tab::new(view);
                (tab.chat.id, tab.chat.stored) = (sid.into(), sid.into());
                tab.chat.busy = true;
                tab
            })
            .collect();
        assert_eq!(client.phase, Phase::Online);
        cx.set_global(Pcg(client));
    });
    let win = cx.add_window(|_, cx| {
        WingsWorkspace::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Connected,
            opts,
            cx,
        )
    });
    let vcx = VisualTestContext::from_window(win.into(), cx);
    (win, vcx, rx)
}

pub(crate) fn show(win: WindowHandle<Ws>, cx: &mut VisualTestContext, index: usize) {
    win.update(cx, |ws, window, cx| {
        cx.update_global::<Pcg, _>(|g, _| g.0.selected = index);
        ws.live.last_timeline_rev = None;
        ws.live_draft = None;
        window.refresh();
        cx.notify();
    })
    .unwrap();
    cx.run_until_parked();
}

fn on_screen(win: WindowHandle<Ws>, cx: &mut VisualTestContext) -> Option<String> {
    win.read_with(cx, |ws, _| shown(ws).map(SecretPromptKey::request_id))
        .unwrap()
}

fn replies(rx: &mut UnboundedReceiver<Command>) -> Vec<(Value, Value)> {
    std::iter::from_fn(|| rx.try_recv().ok())
        .filter_map(|cmd| match cmd {
            Command::Reply { id, result } => Some((id, result.expect("a result, not a refusal"))),
            _ => None,
        })
        .collect()
}

pub(crate) fn click(cx: &mut VisualTestContext, id: &'static str) {
    let at = cx.debug_bounds(id).expect(id).center();
    cx.simulate_click(at, Modifiers::none());
    cx.run_until_parked();
}

fn sudo(sid: &str) -> Value {
    json!({"session_id": sid, "command": "apt update"})
}

#[gpui::test]
fn every_dialog_types_and_sends_desktops_reply(cx: &mut gpui::TestAppContext) {
    let (win, mut cx, mut rx) = open(cx);
    let cx = &mut cx;
    for (method, params) in [
        ("sudo", sudo("s1")),
        ("display.install.sudo", json!({"session_id": ""})),
        (
            "secret",
            json!({"session_id": "s1", "env_var": "KEY", "prompt": ""}),
        ),
        (
            "vault.unlock_prompt",
            json!({"session_id": "s1", "backend": "b", "display_name": "Bitwarden"}),
        ),
    ] {
        ask(cx, method, method, params);
        assert_eq!(on_screen(win, cx).as_deref(), Some(method));
        cx.simulate_input(PASSWORD);
        cx.simulate_keystrokes("enter");
        assert_eq!(
            replies(&mut rx),
            [(json!(method), json!({"value": PASSWORD}))]
        );
        assert_eq!(on_screen(win, cx), None);
    }

    ask(
        cx,
        "login",
        "vault.save_login",
        json!({"session_id": "s1", "origin": "https://a.example", "site": "a.example"}),
    );
    cx.simulate_input(" me@a.example ");
    cx.simulate_keystrokes("enter");
    assert!(replies(&mut rx).is_empty(), "a login needs a password");
    cx.simulate_keystrokes("tab");
    cx.simulate_input(PASSWORD);
    click(cx, "secret-prompt-confirm");
    let want = format!(r#"{{"identifier":"me@a.example","password":"{PASSWORD}"}}"#);
    assert_eq!(replies(&mut rx), [(json!("login"), json!({"value": want}))]);

    ask(
        cx,
        "code",
        "vault.code",
        json!({"session_id": "s1", "site": "a.example"}),
    );
    cx.simulate_input("123 45-6");
    cx.simulate_keystrokes("enter");
    assert_eq!(
        replies(&mut rx),
        [(json!("code"), json!({"value": "123456"}))]
    );
}

#[gpui::test]
fn escape_cancel_and_a_click_outside_all_refuse(cx: &mut gpui::TestAppContext) {
    let (win, mut cx, mut rx) = open(cx);
    let cx = &mut cx;
    for way in ["escape", "button", "outside"] {
        ask(
            cx,
            way,
            "secret",
            json!({"session_id": "s1", "env_var": "KEY"}),
        );
        cx.simulate_input(PASSWORD);
        match way {
            "escape" => cx.simulate_keystrokes("escape"),
            "button" => click(cx, "secret-prompt-cancel"),
            _ => {
                cx.simulate_click(gpui::point(px(4.0), px(4.0)), Modifiers::none());
                cx.run_until_parked();
            }
        }
        assert_eq!(
            replies(&mut rx),
            [(json!(way), json!({"value": ""}))],
            "{way}"
        );
        assert_eq!(on_screen(win, cx), None);
    }
    // An empty secret cannot be sent, only refused.
    ask(
        cx,
        "e",
        "secret",
        json!({"session_id": "s1", "env_var": "KEY"}),
    );
    cx.simulate_keystrokes("enter");
    click(cx, "secret-prompt-confirm");
    assert!(replies(&mut rx).is_empty());
}

#[gpui::test]
fn two_wait_their_turn_and_a_background_chat_waits_for_its_view(cx: &mut gpui::TestAppContext) {
    let (win, mut cx, mut rx) = open(cx);
    let cx = &mut cx;
    ask(cx, "other", "sudo", sudo("s2"));
    assert_eq!(
        on_screen(win, cx),
        None,
        "another chat's prompt is not shown here"
    );
    cx.update(|_, cx| {
        let client = &cx.global::<Pcg>().0;
        assert!(client.tabs[1].needs_input() && !client.tabs[0].needs_input());
        let seen = snapshot_live_client(client, true, &HashMap::new());
        let ids: Vec<_> = seen
            .prompts
            .iter()
            .map(|p| (p.view_id, &*p.prompt_id))
            .collect();
        assert_eq!(ids, [(Some(2), "other")]);
    });
    ask(cx, "one", "sudo", sudo("s1"));
    ask(
        cx,
        "two",
        "secret",
        json!({"session_id": "s1", "env_var": "KEY"}),
    );
    assert_eq!(on_screen(win, cx).as_deref(), Some("one"));
    cx.simulate_input("typed-for-one");
    // Leaving the chat drops what was typed; it can never land in the other chat's dialog.
    show(win, cx, 1);
    assert_eq!(on_screen(win, cx).as_deref(), Some("other"));
    cx.simulate_keystrokes("enter");
    assert_eq!(replies(&mut rx), [(json!("other"), json!({"value": ""}))]);
    show(win, cx, 0);
    cx.simulate_input("again");
    cx.simulate_keystrokes("enter");
    assert_eq!(
        replies(&mut rx),
        [(json!("one"), json!({"value": "again"}))]
    );
    assert_eq!(on_screen(win, cx).as_deref(), Some("two"));
}

#[gpui::test]
fn expiry_closes_and_offline_keeps_the_typed_password(cx: &mut gpui::TestAppContext) {
    let (win, mut cx, mut rx) = open(cx);
    let cx = &mut cx;
    ask(cx, "a", "sudo", sudo("s1"));
    cx.simulate_input(PASSWORD);
    event(
        cx,
        Event::Notification {
            method: "event".into(),
            params: json!({"type": "request.cancel", "session_id": "s1",
                "payload": {"id": "a", "method": "sudo", "reason": "timeout"}}),
        },
    );
    assert_eq!(on_screen(win, cx), None);

    ask(cx, "b", "sudo", sudo("s1"));
    cx.simulate_input(PASSWORD);
    cx.update(|_, cx| cx.update_global::<Pcg, _>(|g, _| g.0.phase = Phase::Lost));
    cx.simulate_keystrokes("enter");
    assert!(replies(&mut rx).is_empty());
    win.read_with(cx, |ws, cx| {
        let open = ws.live.secret_prompts.open.as_ref().expect("still open");
        assert_eq!(open.value.read(cx).text().expose(), PASSWORD);
        let toast = ws.shell.toasts.last().expect("a toast");
        assert_eq!(toast.title, s::PROMPTS_SUDO_SEND_FAILED);
        assert_eq!(
            toast.message.as_deref(),
            Some(s::PROMPTS_GATEWAY_DISCONNECTED)
        );
    })
    .unwrap();
    cx.update(|_, cx| cx.update_global::<Pcg, _>(|g, _| g.0.phase = Phase::Online));
    cx.simulate_keystrokes("enter");
    assert_eq!(replies(&mut rx), [(json!("b"), json!({"value": PASSWORD}))]);
}

#[gpui::test]
fn a_password_stays_out_of_the_clipboard_and_every_other_surface(cx: &mut gpui::TestAppContext) {
    let (win, mut cx, _rx) = open(cx);
    let cx = &mut cx;
    cx.update(|_, cx| cx.write_to_clipboard(ClipboardItem::new_string("before".into())));
    ask(cx, "a", "sudo", sudo("s1"));
    cx.simulate_input(PASSWORD);
    let mods = if cfg!(target_os = "macos") {
        "cmd"
    } else {
        "ctrl"
    };
    cx.simulate_keystrokes(&format!("{mods}-a {mods}-c {mods}-x"));
    let check = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            let held = cx.read_from_clipboard().and_then(|item| item.text());
            assert_eq!(held.as_deref(), Some("before"));
        });
        win.read_with(cx, |ws, cx| {
            let client = &cx.global::<Pcg>().0;
            let seen = snapshot_live_client(client, true, &HashMap::new());
            let mut text = format!(
                "{:?}{:?}{:?}{:?}{:?}{:?}{:?}",
                ws.workspace.composer,
                ws.workspace.transcript,
                ws.workspace.sidebar,
                ws.shell.toasts,
                ws.live_draft,
                seen.prompts,
                client.secret_prompts().collect::<Vec<_>>(),
            );
            text.push_str(ws.live.announcer.spoken());
            text.push_str(ws.composer_input.read(cx).text());
            for tab in &client.tabs {
                text.push_str(&tab.draft);
                for row in &tab.chat.rows {
                    text.push_str(&row.text);
                }
            }
            assert!(!text.contains(PASSWORD));
        })
        .unwrap();
    };
    check(cx);
    // The input method sees bullets.
    win.update(cx, |ws, window, cx| {
        let field = ws.live.secret_prompts.open.as_ref().unwrap().value.clone();
        assert_eq!(field.read(cx).text().expose(), PASSWORD);
        field.update(cx, |field, cx| {
            let seen =
                gpui::EntityInputHandler::text_for_range(field, 0..99, &mut None, window, cx);
            assert_eq!(seen, Some("•".repeat(PASSWORD.len())));
        });
    })
    .unwrap();
    cx.simulate_keystrokes("enter");
    check(cx);
}
#[gpui::test]
fn keyboard_matrix_ime_candidate_does_not_answer_or_dismiss(cx: &mut gpui::TestAppContext) {
    use gpui::EntityInputHandler;
    let (win, mut cx, mut rx) = open(cx);
    ask(&mut cx, "candidate", "sudo", sudo("s1"));
    let field = win
        .update(&mut cx, |ws, w, cx| {
            let field = ws.live.secret_prompts.open.as_ref().unwrap().value.clone();
            assert!(field.focus_handle(cx).is_focused(w));
            field.update(cx, |i, cx| {
                i.replace_and_mark_text_in_range(None, "ni", None, w, cx)
            });
            field
        })
        .unwrap();
    for key in [
        "enter",
        "cmd-enter",
        "ctrl-enter",
        "escape",
        "cmd-escape",
        "tab",
        "space",
        "up",
        "down",
    ] {
        cx.simulate_keystrokes(key);
        assert!(
            replies(&mut rx).is_empty(),
            "{key} answered during composition"
        );
        assert_eq!(on_screen(win, &mut cx).as_deref(), Some("candidate"));
        win.update(&mut cx, |_, w, cx| {
            assert!(field.focus_handle(cx).is_focused(w), "{key}");
            field.update(cx, |i, cx| {
                assert!(i.marked_text_range(w, cx).is_some(), "{key}")
            });
        })
        .unwrap();
    }
    win.update(&mut cx, |_, w, cx| {
        field.update(cx, |i, cx| i.replace_text_in_range(None, "你", w, cx))
    })
    .unwrap();
    cx.simulate_keystrokes("enter");
    let sent = replies(&mut rx);
    assert_eq!(sent.len(), 1);
    assert!(sent[0].1["value"] == "你");
}
