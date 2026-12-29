use super::super::session_move_fallback::wire::Wire;
use super::*;
use serde_json::json;

#[gpui::test]
fn account_tray_reads_the_owner_once_and_advances_after_dismiss(cx: &mut gpui::TestAppContext) {
    let mut w = Wire::open(
        cx,
        json!({
            "free_tier.status":{"has_guest":false,"notices":[
                {"id":"x","title":"Other placement","placement":"limit_card"},
                {"id":"expired","title":"Old","placement":"tray","expires_at":1},
                {"id":"x","title":"First","placement":"tray","tone":"warning","cta_url":"https://portal.nousresearch.com/billing"},
                {"id":"y","title":"Second","placement":"tray","dismissible":false,"cta_url":"https://example.invalid/"}
            ]},
            "GET /api/providers/oauth?profile=default":{"providers":[{"id":"nous","status":{"logged_in":true,"account_email":"account"}}]},
            "subscription.state":{"ok":true,"logged_in":true,"paid_plan":true}
        }),
    );
    assert!(w.peer.calls("subscription.state").is_empty());
    w.win
        .update(&mut w.cx, |ws, window, cx| {
            ws.open_notifications(Instant::now(), window, cx)
        })
        .unwrap();
    w.wait(|w| {
        w.win
            .read_with(&w.cx, |ws, _| {
                ws.shell.free_tier_notice.is_some()
                    && ws
                        .shell
                        .mobile_app_notice
                        .as_ref()
                        .is_some_and(|n| n.offer_cloud)
            })
            .unwrap()
    });
    w.win
        .update(&mut w.cx, |ws, window, cx| {
            let card = ws.shell.free_tier_notice.as_ref().unwrap();
            assert_eq!(card.title, "First");
            assert_eq!(
                card.cta_url.as_deref(),
                Some("https://portal.nousresearch.com/billing")
            );
            assert!(card.unseen);
            ws.handle_notification_command("notif:mark-all-read", window, cx);
            assert!(!ws.shell.free_tier_notice.as_ref().unwrap().unseen);
            ws.handle_notification_command("notif:dismiss:free-tier-notice", window, cx);
            let next = ws.shell.free_tier_notice.as_ref().unwrap();
            assert_eq!(next.title, "Second");
            assert!(next.cta_url.is_none() && next.unseen);
            ws.handle_notification_command("notif:dismiss:free-tier-notice", window, cx);
            assert_eq!(ws.shell.free_tier_notice.as_ref().unwrap().title, "Second");
            ws.handle_notification_command("notif:close", window, cx);
            ws.open_notifications(Instant::now(), window, cx);
        })
        .unwrap();
    w.wait(|w| {
        w.peer
            .calls("GET /api/providers/oauth?profile=default")
            .len()
            == 2
    });
    assert_eq!(
        w.peer.calls("free_tier.status"),
        [json!({"profile":"default"})]
    );
    assert_eq!(
        w.peer.calls("subscription.state"),
        [json!({"profile":"default"})]
    );
}
#[gpui::test]
fn setup_publishes_without_opening_the_tray_and_only_clicks_leave_the_app(
    cx: &mut gpui::TestAppContext,
) {
    use crate::workspace_actions::browser_pane::hotkey_tests::take_external_opens;
    use crate::workspace_actions::session_actions::project_crud::sidebar_projects::tests::click;
    let mut w = Wire::open(
        cx,
        json!({
            "setup.status":{"provider_configured":true},
            "setup.runtime_check":{"ok":true,"free_tier_route":true},
            "free_tier.status":{"has_guest":true,"notices":[
                {"id":"unused","title":"Not assigned","placement":"tray","experiment":"offer"},
                {"id":"trial","title":"Plan","placement":"tray","cta_url":"https://portal.nousresearch.com/billing"}
            ]},
            "GET /api/providers/oauth?profile=default":{"providers":[{"id":"nous","status":{"logged_in":true}}]},
            "POST /api/webapp/experiments/evaluate?profile=default":{"variants":{"offer":"control"}}
        }),
    );
    let _ = take_external_opens();
    w.cx.cx
        .update(|cx| crate::provider_setup::on_wake(&[], false, &[w.win], cx));
    w.wait(|w| {
        w.win
            .read_with(&w.cx, |ws, _| ws.shell.free_tier_notice.is_some())
            .unwrap()
    });
    assert!(
        w.peer
            .calls("POST /api/webapp/experiments/evaluate?profile=default")
            .is_empty()
    );
    w.win
        .update(&mut w.cx, |ws, window, cx| {
            ws.open_notifications(Instant::now(), window, cx)
        })
        .unwrap();
    w.wait(|w| {
        !w.peer
            .calls("POST /api/webapp/experiments/evaluate?profile=default")
            .is_empty()
            && !w.peer.calls("setup.runtime_check").is_empty()
    });
    assert!(take_external_opens().is_empty());
    click(&mut w.cx, "portal-notif-activate-free-tier-notice");
    assert_eq!(
        take_external_opens(),
        ["https://portal.nousresearch.com/billing"]
    );
    assert_eq!(w.peer.calls("free_tier.status").len(), 1);
    assert!(w.peer.calls("subscription.state").is_empty());
    assert!(
        w.peer
            .calls("GET /api/providers/oauth?profile=default")
            .is_empty()
    );
}

#[gpui::test]
fn unknown_account_calls_leave_only_the_mobile_news(cx: &mut gpui::TestAppContext) {
    let mut w = Wire::open(
        cx,
        json!({"free_tier.status":null,"subscription.state":null,
        "GET /api/providers/oauth?profile=default":{"providers":[{"id":"nous","status":{"logged_in":true}}]}}),
    );
    w.win
        .update(&mut w.cx, |ws, window, cx| {
            ws.open_notifications(Instant::now(), window, cx)
        })
        .unwrap();
    w.wait(|w| !w.peer.calls("subscription.state").is_empty());
    w.win
        .read_with(&w.cx, |ws, _| {
            assert!(ws.shell.free_tier_notice.is_none());
            assert!(!ws.shell.mobile_app_notice.as_ref().unwrap().offer_cloud);
        })
        .unwrap();
}
