//! Unit tests for Connect-card auth actions, copy alignment, OAuth sign-out,
//! and `Icon::HermesWing` aspect-ratio preservation.
use super::*;
use crate::bootstrap::{WING_GLYPH_HEIGHT, WING_GLYPH_WIDTH};
use crate::connect_card::LastConnection;
use crate::globals::{ProtocolClientGlobal, RuntimeGlobal, register_globals};
use crate::runtime::{Inbox, RuntimeHandle};
use crate::upstream::connection_store::{ConnectionStore, SavedConnection};
use crate::workspace::ConnectionMode;
use crate::{RuntimeOptions, WingsWorkspace, install_test_guards};
use gpui::{BorrowAppContext, Modifiers, VisualTestContext};
use std::sync::{Arc, mpsc};
use tokio::sync::mpsc::unbounded_channel;
use wings_icons::generated::Icon;
use wings_platform::services;
use wings_protocol::api::Connection;
use wings_protocol::credentials::{CredentialStore, NativeTokenSet, RecordingKeychain};
use wings_shell::nav_rail::{BRAND_WING_HEIGHT, BRAND_WING_WIDTH};

const EXPANDED_FALLBACK: &str = "Expanded";
const BROWSER_FALLBACK: &str = "Sign in with browser";
const EXPIRED_MSG: &str = "Your sign-in expired or was declined. Sign in again.";

fn setup_ws(cx: &mut gpui::TestAppContext) -> gpui::WindowHandle<WingsWorkspace> {
    install_test_guards();
    let ((wtx, _wrx), (_etx, erx)) = (unbounded_channel(), mpsc::channel());
    let ((dtx, _drx), (_detx, derx)) = (unbounded_channel(), mpsc::channel());
    let (_, _, broker) = services::Signal::default().wrap((dtx, derx), || {});
    let (inbox, ready) = Inbox::from_channel(erx);
    let rt = RuntimeHandle::from_parts(wtx, inbox, ready, broker);
    let opts = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, opts.clone(), Some(rt)));
    cx.add_window(|w, cx| WingsWorkspace::new_for_options(opts, w, cx))
}

fn state(slim: bool, auth_err: bool, has_oauth: bool) -> CardActionState {
    CardActionState {
        slim,
        dialing: false,
        login: false,
        mode: ConnectionMode::Disconnected,
        auth_err,
        has_oauth,
        can_reconnect: false,
    }
}

fn parse_svg_attr(svg: &str, name: &str) -> f32 {
    let needle = format!("{name}=\"");
    let start = svg.find(&needle).expect("svg attr") + needle.len();
    let end = start + svg[start..].find('"').expect("closing quote");
    svg[start..end].parse::<f32>().expect("numeric attr")
}

#[test]
fn auth_failure_reason_matches_auth_rejections_and_skips_network_errors() {
    for auth in [
        EXPIRED_MSG,
        "Sign in again to connect",
        "Gateway denied access; check the token or obtain a fresh ticket",
        "The server denied access. Check its session token.",
        "Gateway closed the connection (code 4401)",
        "Gateway closed the connection (code 4403)",
        "Gateway closed the connection (code 4401: expired)",
        "4401",
        "4403",
        "Session expired",
        "Your remote Hermes signed you out",
    ] {
        assert!(is_auth_failure_reason(auth), "expected auth: {auth}");
    }
    for non_auth in [
        "",
        "   ",
        "ECONNREFUSED",
        "connect ECONNREFUSED 127.0.0.1:4401",
        "Gateway connection timed out",
        "Gateway address lookup or connection failed",
        "Cannot reach gateway for sign-in",
        "Cannot reach the gateway; check the address and port",
        "Gateway stopped responding",
        "WebSocket closed",
        "Gateway TLS error",
        "Too many connections. Wait a moment, then reconnect.",
        "Gateway closed the connection (code 1000)",
        "Gateway closed the connection (code 4001)",
        "Gateway closed the connection (code 44010)",
        "Browser sign-in is disabled while isolation guards are active.",
    ] {
        assert!(
            !is_auth_failure_reason(non_auth),
            "unexpected auth: {non_auth}"
        );
    }
}

#[test]
fn slim_and_expanded_plans_expose_signin_and_signout_and_consistent_copy() {
    let slim_plain = plan_connect_actions(state(true, false, false), BROWSER_FALLBACK);
    assert_eq!(
        slim_plain
            .iter()
            .map(|a| (a.id, a.label))
            .collect::<Vec<_>>(),
        vec![
            (SETTINGS_BTN_ID, strings::BOOT_FAILURE_GATEWAY_SETTINGS),
            (MANUAL_BTN_ID, strings::INSTALL_REMOTE_URL_TITLE),
        ]
    );

    let slim_auth = plan_connect_actions(state(true, true, false), BROWSER_FALLBACK);
    assert_eq!(
        slim_auth
            .iter()
            .map(|a| (a.id, a.label, a.variant, a.kind))
            .collect::<Vec<_>>(),
        vec![
            (
                SIGNIN_BTN_ID,
                strings::BOOT_ERRORS_SIGN_IN_AGAIN,
                ButtonVariant::Primary,
                Some(CardActionKind::BrowserSignIn),
            ),
            (
                SIGNOUT_BTN_ID,
                strings::SETTINGS_GATEWAY_SIGN_OUT,
                ButtonVariant::Secondary,
                Some(CardActionKind::SignOut),
            ),
            (
                SETTINGS_BTN_ID,
                strings::BOOT_FAILURE_GATEWAY_SETTINGS,
                ButtonVariant::Secondary,
                Some(CardActionKind::Settings),
            ),
            (
                MANUAL_BTN_ID,
                strings::INSTALL_REMOTE_URL_TITLE,
                ButtonVariant::Ghost,
                Some(CardActionKind::Manual),
            ),
        ]
    );

    let slim_oauth = plan_connect_actions(state(true, false, true), BROWSER_FALLBACK);
    assert!(
        slim_oauth
            .iter()
            .any(|a| a.id == SIGNOUT_BTN_ID && a.label == strings::SETTINGS_GATEWAY_SIGN_OUT)
    );
    assert!(!slim_oauth.iter().any(|a| a.id == SIGNIN_BTN_ID));

    let exp_auth = plan_connect_actions(state(false, true, false), BROWSER_FALLBACK);
    assert!(
        exp_auth
            .iter()
            .any(|a| a.id == SIGNIN_BTN_ID && a.label == strings::BOOT_ERRORS_SIGN_IN_AGAIN)
    );
    assert!(
        exp_auth
            .iter()
            .any(|a| a.id == SIGNOUT_BTN_ID && a.label == strings::SETTINGS_GATEWAY_SIGN_OUT)
    );
    let exp_settings = exp_auth.iter().find(|a| a.id == SETTINGS_BTN_ID).unwrap();
    assert_eq!(exp_settings.label, strings::BOOT_FAILURE_GATEWAY_SETTINGS);

    let slim_dial = CardActionState {
        dialing: true,
        can_reconnect: true,
        ..state(true, true, true)
    };
    let dialing_btns = plan_connect_actions(slim_dial, BROWSER_FALLBACK);
    assert!(!dialing_btns.iter().any(|a| a.id == SIGNOUT_BTN_ID));
    assert!(!dialing_btns.iter().any(|a| a.id == RECONNECT_BTN_ID));

    let slim_retry = plan_connect_actions(
        CardActionState {
            can_reconnect: true,
            ..state(true, false, false)
        },
        BROWSER_FALLBACK,
    );
    assert_eq!(
        slim_retry
            .iter()
            .map(|a| (a.id, a.label, a.variant, a.kind))
            .collect::<Vec<_>>(),
        vec![
            (
                RECONNECT_BTN_ID,
                strings::REDESIGN_CONNECTIONS_CARD_RECONNECT,
                ButtonVariant::Primary,
                Some(CardActionKind::Reconnect),
            ),
            (
                SETTINGS_BTN_ID,
                strings::BOOT_FAILURE_GATEWAY_SETTINGS,
                ButtonVariant::Secondary,
                Some(CardActionKind::Settings),
            ),
            (
                MANUAL_BTN_ID,
                strings::INSTALL_REMOTE_URL_TITLE,
                ButtonVariant::Ghost,
                Some(CardActionKind::Manual),
            ),
        ]
    );
    assert!(
        !plan_connect_actions(
            CardActionState {
                can_reconnect: true,
                login: true,
                ..state(true, false, false)
            },
            BROWSER_FALLBACK,
        )
        .iter()
        .any(|a| a.id == RECONNECT_BTN_ID)
    );

    let slim_copy = connect_card_copy(true, false, EXPANDED_FALLBACK);
    let slim_lower = slim_copy.to_ascii_lowercase();
    assert!(slim_lower.contains(&SETTINGS_BTN_LABEL.to_ascii_lowercase()));
    assert!(slim_lower.contains(&MANUAL_BTN_LABEL.to_ascii_lowercase()));
    assert!(!slim_lower.contains("connection settings"));
    assert!(!slim_lower.contains("quick url"));
    assert_eq!(
        connect_card_copy(true, true, EXPANDED_FALLBACK),
        strings::BOOT_ERRORS_GATEWAY_SIGN_IN_REQUIRED_DETAIL
    );
    assert_eq!(
        connect_card_copy(false, true, EXPANDED_FALLBACK),
        EXPANDED_FALLBACK
    );
}

#[test]
fn hermes_wing_dimensions_preserve_natural_svg_aspect_ratio() {
    let svg = std::str::from_utf8(Icon::HermesWing.svg_bytes()).expect("utf-8 svg");
    let nat_w = parse_svg_attr(svg, "width");
    let nat_h = parse_svg_attr(svg, "height");
    let natural = nat_w / nat_h;
    for (site, w, h) in [
        ("connect_card", CONNECT_WING_WIDTH, CONNECT_WING_HEIGHT),
        ("bootstrap", WING_GLYPH_WIDTH, WING_GLYPH_HEIGHT),
        ("nav_rail", BRAND_WING_WIDTH, BRAND_WING_HEIGHT),
    ] {
        let ratio = w / h;
        let rel_err = (ratio - natural).abs() / natural;
        assert!(
            rel_err < 0.01,
            "{site}: {w}x{h} ratio={ratio:.4} vs natural {nat_w}x{nat_h} ({natural:.4})"
        );
    }
}

#[gpui::test]
fn auth_error_buttons_invoke_browser_signin_and_clear_oauth_state(cx: &mut gpui::TestAppContext) {
    let win = setup_ws(cx);
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    let dir = std::env::temp_dir().join(format!("wings-card-signout-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let url = "https://gw.example.test";
    let other = "https://keep.example.test";

    let mut store = ConnectionStore::with_dir(dir.clone());
    let mk = |id: &str, u: &str| SavedConnection {
        id: id.into(),
        kind: "remote".into(),
        label: id.into(),
        url: u.into(),
        auth_mode: "oauth".into(),
        oauth_connected: true,
        is_primary: id == "gw",
        ..SavedConnection::default()
    };
    store
        .save_all(vec![mk("gw", url), mk("keep", other)])
        .unwrap();

    win.update(&mut vcx, |ws, _, cx| {
        ws.secondary
            .upstream()
            .set_connection_store_dir(dir.clone());
        ws.gateway_url = Some(url.into());
        ws.live.saved_connection = Some(LastConnection {
            url: url.into(),
            oauth: true,
        });
        ws.live.connect_error = Some(EXPIRED_MSG.into());
        ws.secondary.upstream().set_connection(Some(Connection {
            url: url.into(),
            token: "expired-tok".into(),
            profile: "default".into(),
            oauth: true,
        }));
        cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
            g.0.lost(EXPIRED_MSG.into());
        });
        assert!(has_stored_oauth(ws, Some(url), cx));
        cx.notify();
    })
    .unwrap();
    vcx.run_until_parked();

    // Clicking Sign in again populates the empty gateway input and calls toggle_browser_signin.
    let signin_pt = vcx
        .debug_bounds(SIGNIN_BTN_ID)
        .expect("signin btn")
        .center();
    vcx.simulate_click(signin_pt, Modifiers::none());
    vcx.run_until_parked();
    win.read_with(&vcx, |ws, cx| {
        assert_eq!(ws.gateway_input.read(cx).text(), url);
        let err = ws.live.connect_error.as_deref().unwrap_or("");
        assert!(err.contains("isolation guards"), "unexpected err: {err}");
    })
    .unwrap();

    // Re-arm expired error and click Sign out -> clears OAuth flag, saved metadata, and error.
    win.update(&mut vcx, |ws, _, cx| {
        ws.live.connect_error = Some(EXPIRED_MSG.into());
        cx.notify();
    })
    .unwrap();
    vcx.run_until_parked();
    let signout_pt = vcx
        .debug_bounds(SIGNOUT_BTN_ID)
        .expect("signout btn")
        .center();
    vcx.simulate_click(signout_pt, Modifiers::none());
    vcx.run_until_parked();

    win.update(&mut vcx, |ws, _, cx| {
        assert!(ws.live.saved_connection.is_none());
        assert!(ws.live.connect_error.is_none());
        assert!(ws.gateway_url.is_none());
        assert!(!has_stored_oauth(ws, Some(url), cx));
        assert!(has_stored_oauth(ws, Some(other), cx));
        assert!(!ws.secondary.upstream().is_connected());
        cx.update_global::<RuntimeGlobal, _>(|rt, _| rt.shutdown());
    })
    .unwrap();
    assert!(vcx.debug_bounds(SIGNOUT_BTN_ID).is_none());

    let mut reloaded = ConnectionStore::with_dir(dir.clone());
    let list = reloaded.list().to_vec();
    assert!(!list.iter().find(|c| c.id == "gw").unwrap().oauth_connected);
    assert!(
        list.iter()
            .find(|c| c.id == "keep")
            .unwrap()
            .oauth_connected
    );

    let mut creds =
        CredentialStore::with_keychain(dir.join("creds"), Arc::new(RecordingKeychain::default()));
    creds
        .save_oauth(
            url,
            NativeTokenSet {
                access_token: "acc-1".into(),
                ..NativeTokenSet::default()
            },
        )
        .unwrap();
    creds.clear_oauth(url).unwrap();
    assert!(creds.load_oauth(url).is_none());

    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn has_stored_oauth_caches_store_reads_until_invalidated(cx: &mut gpui::TestAppContext) {
    let win = setup_ws(cx);
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    let dir = std::env::temp_dir().join(format!("wings-card-oauth-cache-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let url = "https://cache.example.test";
    let mk = |connected: bool| SavedConnection {
        id: "gw".into(),
        kind: "remote".into(),
        label: "gw".into(),
        url: url.into(),
        auth_mode: "oauth".into(),
        oauth_connected: connected,
        is_primary: true,
        ..SavedConnection::default()
    };
    ConnectionStore::with_dir(dir.clone())
        .save_all(vec![mk(true)])
        .unwrap();

    win.update(&mut vcx, |ws, _, cx| {
        ws.secondary
            .upstream()
            .set_connection_store_dir(dir.clone());
        assert!(has_stored_oauth(ws, Some(url), cx));
        // External write behind the store does not trigger a disk reload on subsequent reads.
        ConnectionStore::with_dir(dir.clone())
            .save_all(vec![mk(false)])
            .unwrap();
        assert!(has_stored_oauth(ws, Some(url), cx));
        // Connection state changes invalidate the cached snapshot so the next read observes disk.
        ws.secondary.upstream().set_connection(None);
        assert!(!has_stored_oauth(ws, Some(url), cx));
        // In-process save refreshes the cache immediately.
        ws.secondary
            .upstream()
            .with_store(|s| s.save_all(vec![mk(true)]))
            .unwrap();
        assert!(has_stored_oauth(ws, Some(url), cx));
        cx.update_global::<RuntimeGlobal, _>(|rt, _| rt.shutdown());
    })
    .unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn can_retry_lost_requires_lost_reusable_connection_without_saved_banner(
    cx: &mut gpui::TestAppContext,
) {
    let win = setup_ws(cx);
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    win.update(&mut vcx, |ws, _, cx| {
        assert!(!can_retry_lost(ws, cx));
        cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
            g.0.connect(Connection {
                url: "https://homelab.example.test".into(),
                token: "tok-syn".into(),
                profile: "default".into(),
                oauth: false,
            });
            g.0.event(wings_protocol::api::Event::Connecting(String::new()));
            g.0.event(wings_protocol::api::Event::Disconnected(
                "Gateway closed the connection (code 1000)".into(),
            ));
        });
        assert!(can_retry_lost(ws, cx));
        ws.live.saved_connection = Some(LastConnection {
            url: "https://homelab.example.test".into(),
            oauth: false,
        });
        assert!(!can_retry_lost(ws, cx));
        ws.live.saved_connection = None;
        cx.update_global::<ProtocolClientGlobal, _>(|g, _| g.0.one_use = true);
        assert!(!can_retry_lost(ws, cx));
        cx.update_global::<RuntimeGlobal, _>(|rt, _| rt.shutdown());
    })
    .unwrap();
}
