//! Startup configuration classification and modal keyboard dispatch for first-run setup.

use super::{
    FirstRunScreen, click_run_locally, cloud, copy_install_command, go_back, is_isolated, local,
    open_remote, retry_local_detect, setup_mode_path_live, start_saved_local_startup, submit,
    toggle_other_ways, view_install_docs,
};
use crate::connect_card::{
    LastConnection, clean_url, load_last_connection_from, load_or_open, load_primary_remote,
    restore_connection_from,
};
use crate::runtime::{gateway_bridge_mode, open_credential_store};
use crate::upstream::connection_store::{self, ConnectionStore};
use crate::workspace::WingsWorkspace;
use gpui::{Context, Focusable, KeyDownEvent, Window};
use std::io::ErrorKind;
use std::path::Path;
use wings_platform::app_log;
use wings_protocol::api::Connection;
use wings_protocol::credentials::{ACTIVE_SESSION_FILE, CredentialStore};

/// Bound on Tab stops skipped behind the overlay.
const MAX_TAB_STOPS: usize = 512;

type WsCx<'a> = Context<'a, WingsWorkspace>;

/// Classified startup configuration read from persisted non-secret and secret stores.
#[derive(Clone)]
pub(crate) enum StartupConfig {
    Unconfigured,
    ConfiguredRemote {
        meta: Option<LastConnection>,
        conn: Option<Connection>,
    },
    ConfiguredLocal,
}

fn has_primary_non_local(dir: &Path) -> bool {
    let mut cs = ConnectionStore::with_dir(dir.to_path_buf());
    cs.list()
        .iter()
        .any(|c| c.is_primary && matches!(&*c.kind, "remote" | "cloud" | "ssh"))
}

fn present(path: &Path) -> bool {
    !matches!(std::fs::symlink_metadata(path), Err(e) if e.kind() == ErrorKind::NotFound)
}

/// Returns `true` when an earlier run left a connection that cannot be dialed by itself:
/// saved entries without a primary, or a connection file that no longer parses.
fn has_saved_traces(last_path: Option<&Path>, conn_dir: Option<&Path>) -> bool {
    let in_dir = |dir: &Path| {
        let rows = connection_store::load_from(&dir.join(connection_store::CONNECTIONS_FILE_NAME));
        rows.map_or(true, |rows| rows.iter().any(|c| c.kind != "local"))
            || present(&dir.join(ACTIVE_SESSION_FILE))
            || present(&dir.join(crate::upstream::bridge_ops::cloud::CLOUD_BINDINGS_FILE))
    };
    last_path.is_some_and(present) || conn_dir.is_some_and(in_dir)
}

fn remote_meta(url: &str, oauth: bool) -> Option<LastConnection> {
    let url = clean_url(url);
    (!url.is_empty()).then_some(LastConnection { url, oauth })
}

/// The saved connection that outranks the local-mode marker, if any.
fn remote_over_local(store: &CredentialStore, conn_dir: Option<&Path>) -> Option<StartupConfig> {
    if let Some((_, saved)) = store.restore_active_connection() {
        return Some(StartupConfig::ConfiguredRemote {
            meta: remote_meta(&saved.url, saved.oauth),
            conn: Some(saved),
        });
    }
    if let Some(active) = store.load_active()
        && gateway_bridge_mode(Some(&active.url)) == "remote"
    {
        return Some(StartupConfig::ConfiguredRemote {
            meta: remote_meta(&active.url, active.oauth),
            conn: None,
        });
    }
    if let Some(primary) = conn_dir.and_then(load_primary_remote) {
        let oauth = primary.auth_mode == "oauth";
        let url = clean_url(&primary.url);
        return Some(StartupConfig::ConfiguredRemote {
            conn: load_or_open(store, &url, oauth, primary.profile.trim()),
            meta: Some(LastConnection { url, oauth }),
        });
    }
    let other = conn_dir.is_some_and(has_primary_non_local);
    other.then_some(StartupConfig::ConfiguredRemote {
        meta: None,
        conn: None,
    })
}

/// Classifies persisted configuration so a configured user (even with an unreadable
/// keychain secret, a damaged file or no primary entry) never sees the chooser.
///
/// Without the local-mode marker the restore order is exactly the one earlier builds
/// used, so an upgrade dials the same gateway as before.
pub(crate) fn resolve_startup_config(
    store: &CredentialStore,
    last_path: Option<&Path>,
    conn_dir: Option<&Path>,
    setup_mode_path: Option<&Path>,
) -> StartupConfig {
    let local_mode = setup_mode_path.is_some_and(local::load_local_mode_from);
    if let Some((meta, conn)) = connection_store::chosen_at_launch(store, conn_dir) {
        if local_mode && gateway_bridge_mode(Some(&meta.url)) == "local" {
            return StartupConfig::ConfiguredLocal;
        }
        let meta = Some(meta);
        return StartupConfig::ConfiguredRemote { meta, conn };
    }
    if local_mode {
        return remote_over_local(store, conn_dir).unwrap_or(StartupConfig::ConfiguredLocal);
    }
    let (meta, conn) = restore_connection_from(store, last_path, conn_dir);
    if meta.is_some() || conn.is_some() {
        return StartupConfig::ConfiguredRemote { meta, conn };
    }
    if store.load_active().is_some() || has_saved_traces(last_path, conn_dir) {
        let active = store.load_active();
        return StartupConfig::ConfiguredRemote {
            meta: active.and_then(|a| remote_meta(&a.url, a.oauth)),
            conn: None,
        };
    }
    StartupConfig::Unconfigured
}

/// Replaces `restore_saved_connection` inside `try_auto_connect`.
pub(crate) fn try_restore_or_start_local(
    ws: &mut WingsWorkspace,
    win: &mut Window,
    cx: &mut WsCx<'_>,
) -> Option<Connection> {
    crate::connect_card::flush_pending_persists();
    if is_isolated() {
        return None;
    }
    let store = open_credential_store(app_log::config_dir());
    let last_p = crate::connect_card::last_connection_path();
    let conn_d = connection_store::default_dir();
    let mode_p = setup_mode_path_live();
    match resolve_startup_config(
        &store,
        last_p.as_deref(),
        conn_d.as_deref(),
        mode_p.as_deref(),
    ) {
        StartupConfig::Unconfigured => None,
        StartupConfig::ConfiguredRemote { meta, conn } => {
            ws.first_run.configured = true;
            if let Some(m) = meta {
                ws.gateway_input.update(cx, |i, cx| {
                    if i.text().trim().is_empty() {
                        i.set_text(crate::ssh_machine::shown(&m.url), cx);
                    }
                });
                ws.live.saved_connection = Some(m);
            }
            if conn.is_none()
                && let Some(active) = store.load_active()
            {
                let safe = crate::live_client::redact_display_url(&active.url);
                eprintln!(
                    "hermes-wings: could not restore saved credentials for {safe} (keychain unavailable or token missing)"
                );
            }
            conn
        }
        StartupConfig::ConfiguredLocal => {
            ws.first_run.configured = true;
            ws.live.saved_connection = last_p.as_deref().and_then(load_last_connection_from);
            let other = crate::default_agent::on_other_machine(ws);
            if other.is_none() {
                start_saved_local_startup(ws, win, cx);
            }
            other
        }
    }
}

/// Handles keyboard navigation (`Tab`, `Shift+Tab`, `Enter`, `Escape`) while open.
pub(crate) fn handle_key_down(
    ws: &mut WingsWorkspace,
    event: &KeyDownEvent,
    win: &mut Window,
    cx: &mut WsCx<'_>,
) -> bool {
    if !super::is_effectively_open(ws) {
        return false;
    }
    let focused = win.focused(cx);
    if focused.as_ref() == Some(&ws.gateway_input.read(cx).focus_handle(cx))
        || focused.as_ref() == Some(&ws.token_input.read(cx).focus_handle(cx))
    {
        return false;
    }
    let m = event.keystroke.modifiers;
    let key = event.keystroke.key.as_str();
    let plain = !m.platform && !m.control && !m.alt && !m.shift && !m.function;
    let shift_only = m.shift && !m.platform && !m.control && !m.alt && !m.function;
    if key == "escape" && plain && !event.is_held {
        match ws.first_run.screen {
            FirstRunScreen::Remote | FirstRunScreen::OneTimeInstall => go_back(ws, win, cx),
            FirstRunScreen::Choice if ws.first_run.cloud.is_choosing() => {
                cloud::cancel(ws, win, cx);
            }
            FirstRunScreen::Choice if ws.first_run.other_ways => toggle_other_ways(ws, cx),
            FirstRunScreen::Choice => {}
        }
        cx.stop_propagation();
        return true;
    }
    if key == "tab" && (plain || shift_only) {
        cycle_focus(ws, shift_only, win, cx);
        cx.stop_propagation();
        cx.notify();
        return true;
    }
    if key == "enter" && plain && !event.is_held {
        match ws.first_run.screen {
            FirstRunScreen::Choice if !ws.first_run.cloud.is_choosing() => {
                match ws.first_run.choice_focus_idx {
                    0 => cloud::start_signin(ws, false, win, cx),
                    1 => toggle_other_ways(ws, cx),
                    2 if ws.first_run.other_ways => open_remote(ws, win, cx),
                    3 if ws.first_run.other_ways => click_run_locally(ws, win, cx),
                    _ => {}
                }
                cx.stop_propagation();
            }
            FirstRunScreen::Choice => {}
            FirstRunScreen::OneTimeInstall => {
                match ws.first_run.install_focus_idx {
                    0 => copy_install_command(ws, cx),
                    1 => view_install_docs(ws, cx),
                    2 => open_remote(ws, win, cx),
                    _ => retry_local_detect(ws, win, cx),
                }
                cx.stop_propagation();
            }
            FirstRunScreen::Remote if focused.as_ref() == Some(&ws.first_run.focus) => {
                submit(ws, win, cx);
                cx.stop_propagation();
            }
            FirstRunScreen::Remote => {}
        }
        return true;
    }
    true
}

fn cycle_focus(ws: &mut WingsWorkspace, back: bool, win: &mut Window, cx: &mut WsCx<'_>) {
    match ws.first_run.screen {
        FirstRunScreen::Choice => {
            let count = if ws.first_run.other_ways { 4 } else { 2 };
            let cur = ws.first_run.choice_focus_idx % count;
            ws.first_run.choice_focus_idx = if back {
                (cur + count - 1) % count
            } else {
                (cur + 1) % count
            };
        }
        FirstRunScreen::OneTimeInstall => {
            ws.first_run.install_focus_idx = if back {
                (ws.first_run.install_focus_idx + 3) % 4
            } else {
                (ws.first_run.install_focus_idx + 1) % 4
            };
        }
        FirstRunScreen::Remote => {
            // Inputs and enabled buttons are Tab stops; skip those of the window behind.
            let panel = ws.first_run.focus.clone();
            for _ in 0..MAX_TAB_STOPS {
                if back {
                    win.focus_prev(cx);
                } else {
                    win.focus_next(cx);
                }
                if win.focused(cx).is_some_and(|f| panel.contains(&f, win)) {
                    return;
                }
            }
            win.focus(&ws.first_run.url_input.read(cx).focus_handle(cx), cx);
        }
    }
}
