use super::*;
use crate::workspace_actions::browser_pane::view::agent_preview::tests::{Rx, open_chats};
use gpui::{TestAppContext, VisualTestContext};
use wings_protocol::api::{Command, Event};

fn next_id() -> usize {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

fn answer_to(
    win: WindowHandle<Ws>,
    cx: &mut VisualTestContext,
    rx: &mut Rx,
    method: &str,
    session: &str,
    mut params: Value,
) -> Value {
    params["session_id"] = json!(session);
    cx.run_until_parked();
    cx.update(|_, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Request {
                id: json!(next_id()),
                method: method.into(),
                params,
            });
        });
    });
    cx.cx.update(|cx| {
        let waiting = take(cx);
        run(waiting, &[win], cx);
    });
    cx.run_until_parked();
    let answer = std::iter::from_fn(|| rx.try_recv().ok())
        .find_map(|cmd| match cmd {
            Command::Reply { result, .. } => Some(result.expect("an answer")),
            _ => None,
        })
        .expect("answered");
    answer["value"].clone()
}

fn ask(
    win: WindowHandle<Ws>,
    cx: &mut VisualTestContext,
    rx: &mut Rx,
    method: &str,
    session: &str,
    params: Value,
) -> Value {
    let answer = answer_to(win, cx, rx, method, session, params);
    serde_json::from_str(answer.as_str().unwrap()).unwrap()
}

#[gpui::test]
fn a_theme_applies_whole_or_not_at_all_and_only_for_the_shown_chat(cx: &mut TestAppContext) {
    let (win, mut cx, mut rx) = open_chats(cx);
    let cx = &mut cx;
    let look = |cx: &mut VisualTestContext| {
        win.read_with(cx, |ws, _| (ws.theme.is_dark(), ws.theme.accent))
            .unwrap()
    };
    let before = look(cx);
    let mode = if before.0 { "light" } else { "dark" };
    for refused in [
        json!({"mode": mode, "accent": "plaid"}),
        json!({"mode": mode, "layout": "focus"}),
    ] {
        let got = ask(win, cx, &mut rx, "theme.apply", "s1", refused);
        assert_eq!(got["success"], false);
        assert_eq!(look(cx), before);
    }
    let pick = json!({"mode": mode, "accent": "mono"});
    let got = ask(win, cx, &mut rx, "theme.apply", "s2", pick.clone());
    assert_eq!((got["error"].as_str(), look(cx)), (Some(NO_THEME), before));

    let got = ask(win, cx, &mut rx, "theme.apply", "s1", pick);
    assert_eq!(
        got,
        json!({"success": true, "applied": {"mode": mode, "accent": "mono"}})
    );
    let mono = if before.0 { [0; 3] } else { [255; 3] };
    let custom = wings_ui::PortalAccent::Custom(mono);
    assert_eq!(look(cx), (!before.0, custom), "mono for the new surface");
    let own = json!({"accent": "theme"});
    let got = ask(win, cx, &mut rx, "theme.apply", "s1", own);
    assert_eq!(got["applied"], json!({"accent": null}));
    assert_eq!(look(cx).1, wings_ui::PortalAccent::default());
}

#[gpui::test]
fn a_tour_points_at_what_is_on_screen_and_the_user_can_page_or_leave(cx: &mut TestAppContext) {
    let (win, mut cx, mut rx) = open_chats(cx);
    let cx = &mut cx;
    let mut tour = |cx: &mut VisualTestContext, session: &str, params: Value| {
        ask(win, cx, &mut rx, "tour", session, params)
    };
    let shown = |cx: &mut VisualTestContext| {
        cx.run_until_parked();
        cx.debug_bounds("tour-card").is_some()
    };
    let got = tour(cx, "s2", json!({"action": "start"}));
    assert_eq!(got["error"], tour::NOT_ACTIVE);
    assert!(!shown(cx));

    let targets = tour(cx, "s1", json!({"action": "targets"}));
    let targets = targets["targets"].as_array().unwrap().clone();
    let composer = "[data-tour=\"composer\"]";
    assert!(
        targets.iter().any(|t| t["selector"] == composer),
        "{targets:?}"
    );
    assert!(targets.iter().all(|t| t["rect"][2].as_i64() > Some(3)));

    let got = tour(cx, "s1", json!({"action": "show", "selector": "#gone"}));
    assert_eq!(got["success"], false);
    let started = tour(cx, "s1", json!({"action": "start"}));
    assert_eq!(started["steps"], targets.len());
    assert!(shown(cx));
    let got = tour(cx, "s1", json!({"action": "next"}));
    assert_eq!(got["activeStep"], 1);
    cx.simulate_keystrokes("left");
    let got = tour(cx, "s1", json!({"action": "next"}));
    assert_eq!(got["activeStep"], 1, "the arrow went back one");
    cx.simulate_keystrokes("escape");
    assert!(!shown(cx));
    let got = tour(cx, "s1", json!({"action": "next"}));
    assert_eq!(got["success"], false, "no tour is running");

    let steps = json!([{"selector": composer, "title": "One"}, {"text": "Two"}]);
    tour(cx, "s1", json!({"action": "start", "steps": steps}));
    let button = cx.debug_bounds("tour-next").unwrap();
    cx.simulate_click(button.center(), Default::default());
    assert!(shown(cx));
    let button = cx.debug_bounds("tour-next").unwrap();
    cx.simulate_click(button.center(), Default::default());
    assert!(!shown(cx), "the last button closes it");
}

/// An artifact runs in the preview slot, which no agent request looks at.
#[gpui::test]
fn agents_cannot_read_or_act_in_an_artifact(cx: &mut TestAppContext) {
    use crate::inline_preview_glue::artifact::mounted_html;
    use crate::right_panel::artifacts;
    wings_webview::guards::opt_in_recording_backend();
    let (win, mut cx, mut rx) = open_chats(cx);
    let cx = &mut cx;
    cx.run_until_parked();
    let page = artifacts::tests::page("Plan", "private words");
    cx.update(|_, cx| {
        let client = &mut cx.global_mut::<crate::globals::ProtocolClientGlobal>().0;
        let text = format!("```html\n{page}\n```\n");
        client.tabs[client.selected].chat.push("assistant", text);
    });
    win.update(cx, |ws, _, cx| ws.project_client_now(cx))
        .unwrap();
    cx.run_until_parked();
    win.update(cx, |ws, window, cx| {
        let all = &ws.workspace.transcript.artifacts;
        let found = all.get("Html:html:plan").expect("artifact");
        let newest = found.versions[0].clone();
        artifacts::open(ws, "Html:html:plan".into(), newest, window, cx);
    })
    .unwrap();
    cx.run_until_parked();
    let live = win.read_with(cx, |ws, _| mounted_html(ws)).unwrap();
    assert!(live.is_some());
    for session in ["s1", "s2"] {
        let read = answer_to(win, cx, &mut rx, "preview.read", session, json!({}));
        assert!(!read.to_string().contains("private"), "{session}: {read}");
        for action in ["elements", "click", "type"] {
            let params = json!({"action": action, "selector": "p", "text": "x"});
            let got = ask(win, cx, &mut rx, "preview.act", session, params);
            assert_eq!(got["success"], false, "{session} {action}: {got}");
        }
    }
    let kept = win.read_with(cx, |ws, _| mounted_html(ws)).unwrap();
    assert!(kept.is_some_and(|html| html.contains("private words")));
}
