//! Connect-card auth-failure classification, action planning, sign-in/out wiring,
//! and wing-glyph geometry constants shared with [`super`].
use super::{
    ConnectionMode, ProtocolClientGlobal, Ws, WsCx, WsFn, clean_url, connect_actions_enabled,
    normalize_gateway_url,
};
use gpui::{Focusable, Window};
use serde_json::Value;
use wings_i18n::generated::strings;
use wings_protocol::core::Phase;
use wings_protocol::transport::gateway_failure_kind;
use wings_ui::controls::ButtonVariant;

/// Wing glyph width inside the Connect card badge, preserving the `78.1:156.92` ratio.
pub(crate) const CONNECT_WING_WIDTH: f32 = 11.0;
/// Wing glyph height inside the Connect card badge, preserving the `78.1:156.92` ratio.
pub(crate) const CONNECT_WING_HEIGHT: f32 = 22.0;

pub(crate) const SETTINGS_BTN_ID: &str = "workspace-connection-settings";
pub(crate) const MANUAL_BTN_ID: &str = "workspace-connect-manual";
pub(crate) const SUBMIT_BTN_ID: &str = "workspace-connect-submit";
pub(crate) const CANCEL_BTN_ID: &str = "workspace-connect-cancel";
pub(crate) const DISCONNECT_BTN_ID: &str = "workspace-connect-disconnect";
pub(crate) const SIGNIN_BTN_ID: &str = "workspace-browser-signin";
pub(crate) const SIGNOUT_BTN_ID: &str = "workspace-connect-signout";
pub(crate) const RECONNECT_BTN_ID: &str = "workspace-connect-reconnect";

pub(crate) const SETTINGS_BTN_LABEL: &str = strings::BOOT_FAILURE_GATEWAY_SETTINGS;
pub(crate) const MANUAL_BTN_LABEL: &str = strings::INSTALL_REMOTE_URL_TITLE;

const AUTH_CLOSE_PATTERNS: &[&str] = &[
    "code 4401",
    "code: 4401",
    "code=4401",
    "code 4403",
    "code: 4403",
    "code=4403",
];

const AUTH_PHRASES: &[&str] = &[
    "sign-in expired",
    "sign in expired",
    "sign-in was declined",
    "sign in again",
    "signed you out",
    "session expired",
    "denied access",
    "auth rejected",
];

/// Returns `true` when `raw` reports a gateway authentication rejection or expired
/// sign-in rather than a transient/transport failure classified by
/// [`gateway_failure_kind`].
pub(crate) fn is_auth_failure_reason(raw: &str) -> bool {
    let text = raw.trim();
    if text.is_empty() || gateway_failure_kind(text).is_some() {
        return false;
    }
    let lower = text.to_ascii_lowercase();
    matches!(lower.as_str(), "4401" | "4403")
        || AUTH_CLOSE_PATTERNS
            .iter()
            .any(|pat| has_ascii_token(&lower, pat))
        || AUTH_PHRASES.iter().any(|needle| lower.contains(needle))
}

fn has_ascii_token(haystack: &str, needle: &str) -> bool {
    let bytes = haystack.as_bytes();
    let mut offset = 0;
    while let Some(rel) = haystack[offset..].find(needle) {
        let start = offset + rel;
        let end = start + needle.len();
        let left = start == 0 || !bytes[start - 1].is_ascii_alphanumeric();
        let right = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
        if left && right {
            return true;
        }
        offset = start + 1;
    }
    false
}

/// Interactive handler slot bound to a planned Connect-card action button.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CardActionKind {
    Submit,
    Reconnect,
    Cancel,
    Disconnect,
    BrowserSignIn,
    SignOut,
    Settings,
    Manual,
}

/// Declarative descriptor for a single Connect-card button row entry.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct CardAction {
    pub(crate) id: &'static str,
    pub(crate) label: &'static str,
    pub(crate) variant: ButtonVariant,
    pub(crate) kind: Option<CardActionKind>,
}

/// Inputs governing which Connect-card action buttons are rendered and enabled.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct CardActionState {
    pub(crate) slim: bool,
    pub(crate) dialing: bool,
    pub(crate) login: bool,
    pub(crate) mode: ConnectionMode,
    pub(crate) auth_err: bool,
    pub(crate) has_oauth: bool,
    pub(crate) can_reconnect: bool,
}

/// Returns `true` when `Client` is in `Phase::Lost` with a reusable connection
/// and no saved-connection banner is already displayed.
pub(crate) fn can_retry_lost(ws: &Ws, cx: &WsCx<'_>) -> bool {
    ws.live.saved_connection.is_none()
        && cx
            .try_global::<ProtocolClientGlobal>()
            .is_some_and(|g| g.0.phase == Phase::Lost && g.0.can_force_reconnect())
}

/// Returns the Connect-card lead sentence aligned with the slim button labels.
pub(crate) const fn connect_card_copy(
    slim: bool,
    auth_err: bool,
    expanded_copy: &'static str,
) -> &'static str {
    if !slim {
        expanded_copy
    } else if auth_err {
        strings::BOOT_ERRORS_GATEWAY_SIGN_IN_REQUIRED_DETAIL
    } else {
        strings::BOOT_FAILURE_REMOTE_FAILURE_HINT
    }
}

/// Builds the ordered Connect-card action button list for `state`.
pub(crate) fn plan_connect_actions(
    state: CardActionState,
    browser_label: &'static str,
) -> Vec<CardAction> {
    use ButtonVariant::{Ghost as G, Primary as P, Secondary as S};
    use CardActionKind as K;
    let (can_submit, can_signin) = connect_actions_enabled(state.dialing, state.login);
    let show_sign_out = !state.dialing && !state.login && (state.auth_err || state.has_oauth);
    let mut out = Vec::new();
    let mut add = |id, label, variant, kind| {
        out.push(CardAction {
            id,
            label,
            variant,
            kind,
        });
    };
    if state.slim && !state.dialing {
        if state.auth_err {
            add(
                SIGNIN_BTN_ID,
                strings::BOOT_ERRORS_SIGN_IN_AGAIN,
                P,
                can_signin.then_some(K::BrowserSignIn),
            );
            add(
                SIGNOUT_BTN_ID,
                strings::SETTINGS_GATEWAY_SIGN_OUT,
                S,
                Some(K::SignOut),
            );
            add(SETTINGS_BTN_ID, SETTINGS_BTN_LABEL, S, Some(K::Settings));
            add(MANUAL_BTN_ID, MANUAL_BTN_LABEL, G, Some(K::Manual));
        } else {
            if !state.login && state.can_reconnect {
                add(
                    RECONNECT_BTN_ID,
                    strings::REDESIGN_CONNECTIONS_CARD_RECONNECT,
                    P,
                    Some(K::Reconnect),
                );
                add(SETTINGS_BTN_ID, SETTINGS_BTN_LABEL, S, Some(K::Settings));
                add(MANUAL_BTN_ID, MANUAL_BTN_LABEL, G, Some(K::Manual));
            } else {
                add(SETTINGS_BTN_ID, SETTINGS_BTN_LABEL, P, Some(K::Settings));
                add(MANUAL_BTN_ID, MANUAL_BTN_LABEL, S, Some(K::Manual));
            }
            if show_sign_out {
                add(
                    SIGNOUT_BTN_ID,
                    strings::SETTINGS_GATEWAY_SIGN_OUT,
                    G,
                    Some(K::SignOut),
                );
            }
        }
        return out;
    }
    let submit_label = if state.dialing {
        strings::CONNECTORS_PAGE_CARD_STATE_SERVER_CONNECTING
    } else {
        strings::COMMON_CONNECT
    };
    add(
        SUBMIT_BTN_ID,
        submit_label,
        P,
        can_submit.then_some(K::Submit),
    );
    if state.dialing {
        add(CANCEL_BTN_ID, strings::COMMON_CANCEL, S, Some(K::Cancel));
    } else if state.mode == ConnectionMode::Connected {
        add(
            DISCONNECT_BTN_ID,
            strings::REDESIGN_CLOUD_MACHINES_DISCONNECT,
            S,
            Some(K::Disconnect),
        );
    }
    if !state.slim {
        let signin_label = if state.login {
            strings::SETTINGS_GATEWAY_CLOUD_CANCEL_SIGN_IN
        } else if state.auth_err {
            strings::BOOT_ERRORS_SIGN_IN_AGAIN
        } else {
            browser_label
        };
        add(
            SIGNIN_BTN_ID,
            signin_label,
            S,
            can_signin.then_some(K::BrowserSignIn),
        );
    }
    if show_sign_out {
        add(
            SIGNOUT_BTN_ID,
            strings::SETTINGS_GATEWAY_SIGN_OUT,
            G,
            Some(K::SignOut),
        );
    }
    add(SETTINGS_BTN_ID, SETTINGS_BTN_LABEL, G, Some(K::Settings));
    out
}

/// Maps a [`CardActionKind`] to its workspace click callback.
pub(crate) fn action_handler(kind: CardActionKind) -> WsFn {
    match kind {
        CardActionKind::Submit => Ws::connect_from_card,
        CardActionKind::Reconnect => |s, w, cx| {
            crate::workspace_actions::session_actions::connection_notice_glue::retry_active_connection(
                s,
                Some(w),
                cx,
            );
        },
        CardActionKind::Cancel => |s, _, cx| s.cancel_connect(cx),
        CardActionKind::Disconnect => |s, _, cx| s.disconnect(cx),
        CardActionKind::BrowserSignIn => sign_in_again_from_card,
        CardActionKind::SignOut => sign_out_from_card,
        CardActionKind::Settings => Ws::open_machine_settings_connect,
        CardActionKind::Manual => |s, w, cx| {
            s.connect_card_expanded = true;
            w.focus(&s.gateway_input.focus_handle(cx), cx);
            cx.notify();
        },
    }
}

/// Resolves the normalized active gateway URL from the card input, live URL, or saved entry.
pub(crate) fn active_connect_gateway_url(ws: &Ws, gw_raw: &str) -> Option<String> {
    let saved = ws
        .live
        .saved_connection
        .as_ref()
        .map_or("", |s| s.url.as_str());
    for raw in [gw_raw, ws.gateway_url.as_deref().unwrap_or(""), saved] {
        let normalized = clean_url(&normalize_gateway_url(raw));
        if !normalized.is_empty() {
            return Some(normalized);
        }
    }
    None
}

/// Returns `true` when OAuth credentials are recorded for `active_url` without touching
/// the OS keychain during rendering.
pub(crate) fn has_stored_oauth(ws: &Ws, active_url: Option<&str>, cx: &WsCx<'_>) -> bool {
    let matches_url = |candidate: &str| {
        let norm = clean_url(candidate);
        !norm.is_empty() && active_url.is_none_or(|u| u == norm)
    };
    if ws
        .secondary
        .upstream()
        .active_connection()
        .is_some_and(|c| c.oauth && !c.token.trim().is_empty() && matches_url(&c.url))
        || cx.try_global::<ProtocolClientGlobal>().is_some_and(|g| {
            g.0.home_rest_account()
                .is_some_and(|c| c.oauth && !c.token.trim().is_empty() && matches_url(&c.url))
        })
    {
        return true;
    }
    if let Some(url) = active_url {
        let stored = ws.secondary.upstream().with_cached_connections(|list| {
            let mut saw_oauth = false;
            for entry in list {
                if clean_url(&entry.url) == url {
                    if entry.oauth_connected {
                        return Some(true);
                    }
                    if entry.auth_mode == "oauth" {
                        saw_oauth = true;
                    }
                }
            }
            saw_oauth.then_some(false)
        });
        if let Some(flag) = stored {
            return flag;
        }
    }
    ws.live
        .saved_connection
        .as_ref()
        .is_some_and(|s| s.oauth && matches_url(&s.url))
}

/// Seeds the gateway input from the active gateway URL when empty, then invokes the
/// shared browser OAuth sign-in toggle.
pub(crate) fn sign_in_again_from_card(ws: &mut Ws, win: &mut Window, cx: &mut WsCx<'_>) {
    if !ws.live.login.busy() {
        let gw_raw = ws.gateway_input.read(cx).text().to_owned();
        if let Some(url) = active_connect_gateway_url(ws, &gw_raw) {
            ws.set_gateway_text(&url, true, cx);
        }
    }
    ws.toggle_browser_signin(win, cx);
}

/// Clears stored OAuth state for the active gateway via `oauthLogoutConnectionConfig`
/// and resets in-memory sign-in and connection state.
pub(crate) fn sign_out_from_card(ws: &mut Ws, _win: &mut Window, cx: &mut WsCx<'_>) {
    let gw_raw = ws.gateway_input.read(cx).text().to_owned();
    let target = active_connect_gateway_url(ws, &gw_raw);
    ws.live.login.cancel();
    let arg = Value::String(target.clone().unwrap_or_default());
    let _ = ws
        .secondary
        .upstream()
        .handle_bridge_call("oauthLogoutConnectionConfig", &[arg]);
    if ws
        .live
        .saved_connection
        .as_ref()
        .is_some_and(|s| s.oauth && target.as_deref().is_none_or(|u| clean_url(&s.url) == u))
    {
        ws.live.saved_connection = None;
    }
    ws.live.connect_error = None;
    ws.disconnect(cx);
    ws.secondary.notify_connection_changed(cx);
}

#[cfg(test)]
#[path = "connect_card_actions_tests.rs"]
mod tests;
