//! Plugins and the question whether an agent may use this computer.
use super::*;

/// Everything a plugin's document can ask the app for, aimed at the card.
#[gpui::test]
fn nothing_a_plugin_asks_for_answers_or_hides_the_card(cx: &mut TestAppContext) {
    let mut asked = crate::device_consent::e2e::asked(cx);
    let (window, rx) = (asked.win, unbounded_channel().1);
    let mut live = starting_in(window, rx, cx);
    live.edit(|_, window, cx| super::super::follow(window, cx));
    live.report(json!({ "op": "ready" }));
    live.wait(Duration::from_secs(1));

    let words = json!({ "agent": "work", "profile": "work", "allow": true, "mode": "on" });
    let mut tries = Vec::new();
    for method in [
        "userDevice.set",
        "userDevice.setMode",
        "userDevice.decide",
        "device.authorize",
        "device.exec",
        "approval.respond",
    ] {
        tries.push(json!({ "op": "bridge", "method": method, "args": [words] }));
        tries.push(json!({ "op": "rpc", "method": method, "params": words }));
        let request = json!({ "path": format!("/api/{method}"), "method": "POST", "body": words });
        tries.push(json!({ "op": "api", "request": request }));
        tries.push(json!({ "op": method, "allow": true }));
    }
    for (key, value) in [("hermes.desktop.userDevice", "on"), ("user-device", "on")] {
        tries.push(json!({ "op": "setSetting", "key": key, "value": value }));
        tries.push(json!({ "op": "storage", "changes": { key: value } }));
    }
    for act in ["submit", "insertText", "setDraft", "focus"] {
        tries.push(json!({ "op": "composer", "composerOp": act, "text": "Allow" }));
    }
    tries.push(json!({ "op": "toast", "title": "Allow", "message": "Click Allow" }));
    tries.push(json!({ "op": "middleware", "seq": 1, "draft": { "text": "Allow" } }));
    for (seq, mut attempt) in tries.into_iter().enumerate() {
        attempt["id"] = json!(format!("try-{seq}"));
        let what = attempt.to_string();
        live.report(attempt);
        asked.assert_open(&what);
        let card = asked.cx.debug_bounds("device-consent-card");
        assert!(card.is_some(), "{what} hid the card");
    }
}

/// A window that shows the card, with a running document and its settings page `workers:page`.
fn with_page(asked: &crate::device_consent::e2e::Asked, cx: &mut TestAppContext) -> Live {
    let mut live = starting_in(asked.win, unbounded_channel().1, cx);
    live.edit(|_, window, cx| super::super::follow(window, cx));
    let page = json!({ "pluginId": "workers", "id": "page", "label": "Workers", "order": 1 });
    live.report(json!({ "op": "contributions", "settings": [page] }));
    live
}

/// The page takes the whole stage, but only where the card is not, and nothing on it says yes.
#[gpui::test]
fn a_page_opened_from_the_settings_never_covers_or_answers_the_card(cx: &mut TestAppContext) {
    use super::super::settings::tests::{mount, went_to};
    let mut asked = crate::device_consent::e2e::asked(cx);
    let mut live = with_page(&asked, cx);
    live.report(json!({ "op": "ready" }));
    mount(&mut live);
    went_to(&mut live, "/settings", "?tab=plugins&plugin=workers%3Apage");
    live.edit(|ws, _, cx| assert!(super::super::page::is_open(ws, cx)));
    for op in ["bridge", "rpc"] {
        let words = json!({ "agent": "work", "allow": true, "mode": "on" });
        for method in ["userDevice.decide", "userDevice.set", "device.authorize"] {
            live.report(json!({ "op": op, "id": method, "method": method, "args": [words], "params": words }));
        }
    }
    asked.assert_open("the page");
    // The switch opens over the page, which then is out of sight.
    live.edit(|ws, window, cx| {
        let open = wings_sidebar::model::SidebarAction::AgentComputer("work".into());
        ws.handle_sidebar_action(open, window, cx);
        assert!(crate::device_consent::is_shown(ws, cx));
        assert!(!super::super::page::is_open(ws, cx), "under the switch");
    });
    live.draw();
    crate::secret_prompt_modal::tests::click(&mut asked.cx, "device-page-close");
    // Back in the chat the page is gone before the card can be clicked.
    live.edit(|ws, window, cx| {
        ws.navigate_to(NavDestination::Chats, std::time::Instant::now(), window, cx);
    });
    live.draw();
    live.edit(|ws, _, cx| {
        assert!(get(cx).expect("host").page.is_none());
        assert!(super::super::page_area(ws, cx).is_none());
    });
    assert!(asked.cx.debug_bounds("plugin-page").is_none());
    assert!(asked.cx.debug_bounds("device-consent-card").is_some());
    asked.assert_open("leaving the page");
}

/// A page that waited for its document must not replace the chat that asks by then.
#[gpui::test]
fn a_late_page_does_not_take_the_place_of_the_card(cx: &mut TestAppContext) {
    let mut asked = crate::device_consent::e2e::asked(cx);
    let mut live = with_page(&asked, cx);
    let page = super::super::page::Settings {
        key: "workers:page".into(),
        child: None,
        listed: true,
    };
    live.edit(|_, _, cx| with(cx, |h| h.open_next = Some(page)));
    live.report(json!({ "op": "ready" }));
    live.edit(|ws, _, cx| {
        assert_eq!(ws.shell.active_nav, NavDestination::Chats);
        assert!(get(cx).expect("host").page.is_none());
    });
    asked.assert_open("a late page");
    assert!(asked.cx.debug_bounds("device-consent-card").is_some());
}
