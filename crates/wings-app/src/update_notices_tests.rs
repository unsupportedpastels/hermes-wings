use gpui::{TestAppContext, WindowHandle};

use super::*;
use crate::globals::register_globals;
use crate::{RuntimeOptions, install_test_guards};

const DAY: u64 = SNOOZE_MS;

fn behind(count: i64) -> HostBuild {
    HostBuild {
        fit: Some(Fit::Same),
        behind: Some(count),
        ..HostBuild::default()
    }
}

fn fits(fit: Fit) -> HostBuild {
    HostBuild {
        fit: Some(fit),
        ..HostBuild::default()
    }
}

fn studio() -> Host {
    Host::Other("studio".into())
}

#[test]
fn each_notice_says_where_and_offers_what_can_be_done_there() {
    let ready = &wanted(&behind(3), &studio())[0];
    let text = "On studio: 3 new changes available.";
    assert_eq!(ready.message.as_deref(), Some(text));
    assert_eq!(ready.action_command.as_deref(), Some("update:about"));
    let one = &wanted(&behind(1), &studio())[0];
    assert_eq!(
        one.message.as_deref(),
        Some("On studio: 1 new change available.")
    );

    let mut here = behind(-1);
    here.update_command = Some("nix run".into());
    let here = &wanted(&here, &Host::Here)[0];
    let text = "On this computer: A new update is available.";
    assert_eq!(here.message.as_deref(), Some(text));
    assert_eq!(here.action_command, None, "Wings cannot run it");
    assert_eq!(here.detail.as_ref().unwrap().text, "nix run");

    let old = &wanted(&fits(Fit::AppOlder), &studio())[0];
    assert!(
        old.message
            .as_ref()
            .unwrap()
            .contains("Wings cannot update itself")
    );
    assert_eq!(old.action_command, None);
    assert!(old.life().is_none() && ready.life().is_none());
}

#[test]
fn nothing_is_offered_when_there_is_nothing_to_do() {
    assert!(wanted(&behind(0), &studio()).is_empty());
    assert!(wanted(&fits(Fit::Same), &Host::Here).is_empty());
    assert!(wanted(&behind(5), &Host::Cloud).is_empty());
    // An old agent in the cloud is named, but nobody here can update it.
    let cloud = &wanted(&fits(Fit::GatewayOlder), &Host::Cloud)[0];
    assert!(cloud.action_command.is_none() && cloud.detail.is_none());
}

fn window(cx: &mut TestAppContext) -> WindowHandle<WingsWorkspace> {
    install_test_guards();
    let options = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, options.clone(), None));
    cx.add_window(|w, cx| WingsWorkspace::new_for_options(options, w, cx))
}

fn say(
    win: &WindowHandle<WingsWorkspace>,
    build: &HostBuild,
    now: u64,
    cx: &mut TestAppContext,
) -> Vec<String> {
    let ids = win.update(cx, |ws, _, cx| {
        show(ws, build, wanted(build, &studio()), now, cx);
        let ids = ws.shell.toasts.iter().map(|t| t.id.clone());
        ids.collect()
    });
    ids.unwrap()
}

fn close(win: &WindowHandle<WingsWorkspace>, id: &str, cx: &mut TestAppContext) {
    win.update(cx, |ws, _, cx| crate::toast_life::close(ws, id, cx))
        .unwrap();
}

#[gpui::test]
fn a_closed_notice_stays_away_for_a_day_in_every_window(cx: &mut TestAppContext) {
    let (one, two) = (window(cx), window(cx));
    let now = now_ms();
    assert_eq!(say(&one, &behind(1), now, cx), [READY]);
    assert_eq!(say(&two, &behind(1), now, cx), [READY]);
    close(&one, READY, cx);
    assert!(
        say(&one, &behind(2), now, cx).is_empty(),
        "more changes do not nag"
    );
    assert!(
        say(&two, &behind(2), now, cx).is_empty(),
        "nor does the other window"
    );
    assert_eq!(say(&one, &behind(2), now + DAY + 60_000, cx), [READY]);
    assert!(
        say(&one, &behind(0), now + DAY + 60_000, cx).is_empty(),
        "updated"
    );
}

#[gpui::test]
fn falling_behind_again_is_news(cx: &mut TestAppContext) {
    let win = window(cx);
    let now = now_ms();
    assert_eq!(say(&win, &fits(Fit::GatewayOlder), now, cx), [GATEWAY_OLD]);
    close(&win, GATEWAY_OLD, cx);
    assert!(say(&win, &fits(Fit::GatewayOlder), now, cx).is_empty());
    assert!(say(&win, &fits(Fit::Same), now, cx).is_empty());
    assert_eq!(say(&win, &fits(Fit::GatewayOlder), now, cx), [GATEWAY_OLD]);
    assert_eq!(say(&win, &fits(Fit::AppOlder), now, cx), [APP_OLD]);
}

#[test]
fn what_was_closed_is_remembered_after_a_restart() {
    let dir = std::env::temp_dir().join(format!("wings-snooze-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("notices.json");
    let now = now_ms();
    Snoozed::load(Some(path.clone())).set(READY, now);
    let later = Snoozed::load(Some(path.clone()));
    assert!(later.holds(READY, now + DAY - 1) && !later.holds(READY, now + DAY));
    assert!(!later.holds(GATEWAY_OLD, now));
    assert!(!later.holds(READY, now - 2 * DAY), "the clock was wrong");
    std::fs::remove_dir_all(dir).unwrap();
}

#[gpui::test]
fn an_opened_chat_brings_the_notice_without_asking_for_anything(cx: &mut TestAppContext) {
    let win = window(cx);
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    cx.update(|cx| {
        let mut client = wings_protocol::core::Client::new(tx);
        client.tabs[0].chat.host = behind(4);
        cx.set_global(Pcg(client));
    });
    win.update(cx, |ws, _, cx| {
        sync(ws, cx);
        assert_eq!(ws.shell.toasts[0].id, READY);
        // A new, still empty chat on the same machine changes nothing.
        cx.global_mut::<Pcg>().0.tabs[0].chat = Default::default();
        sync(ws, cx);
        assert_eq!(ws.shell.toasts.len(), 1);
        ws.update_host = Some(Host::Here);
        sync(ws, cx);
        assert!(ws.shell.toasts.is_empty(), "another machine");
    })
    .unwrap();
    assert!(rx.try_recv().is_err(), "no request was made");
}
