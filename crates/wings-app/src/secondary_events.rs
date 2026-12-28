//! Inbound [`BrowserEvent`] handling for embedded secondary-page webviews.
//!
//! Logs sanitized origin/basename diagnostics to `desktop.log` (matching Hermes Desktop's
//! `rememberLog` in `electron/main.ts:11095`) and forwards download completion/failure events
//! to the owning window for toast notifications using generated `wings-i18n` copy.
use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;

use async_channel::Sender;
use wings_i18n::generated::strings;
use wings_platform::app_log;
use wings_shell::model::ToastTone;
use wings_webview::bridge::PORTAL_BRIDGE_HANDLER;
use wings_webview::embed::script::PORTAL_EMBED_BRIDGE_HANDLER;
use wings_webview::guards::real_web_view_denied;
use wings_webview::policy::describe_denied_url;
use wings_webview::{BrowserEvent, BrowserHost};

use super::{BRIDGE_CHANNEL_CAPACITY, RawBridgeMessage};
use crate::secondary_fallback::{InitFailure, record_init_failure};

const MAX_EVENT_DETAIL_CHARS: usize = 160;

fn strip_ctrl(raw: &str) -> String {
    raw.chars()
        .filter(|c| !c.is_control())
        .take(MAX_EVENT_DETAIL_CHARS)
        .collect::<String>()
        .trim()
        .to_owned()
}

fn sanitize_basename(raw: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or(raw);
    let clean = strip_ctrl(base);
    if clean.is_empty() {
        "download".to_owned()
    } else {
        clean
    }
}

fn path_basename(path: &Path) -> String {
    let raw = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("download");
    sanitize_basename(raw)
}

/// Formats a sanitized log line for `desktop.log`, or `None` for events handled elsewhere.
/// URLs are reduced to their origin via [`describe_denied_url`] so query tokens are never logged,
/// and saved file paths are reduced to their basename.
pub(crate) fn format_browser_event_log(event: &BrowserEvent) -> Option<String> {
    match event {
        BrowserEvent::PopupDenied { origin } => {
            Some(format!("[window-open] denied: {}", strip_ctrl(origin)))
        }
        BrowserEvent::NavigationBlocked { url, reason, kind } => Some(format!(
            "[portal-nav] blocked ({kind:?}/{reason:?}): {}",
            describe_denied_url(url)
        )),
        BrowserEvent::OpenedExternally { url } => Some(format!(
            "[portal-nav] opened externally: {}",
            describe_denied_url(url)
        )),
        BrowserEvent::DownloadStarted { suggested } => Some(format!(
            "[download] started: {}",
            sanitize_basename(suggested)
        )),
        BrowserEvent::DownloadFinished { path } => {
            Some(format!("[download] finished: {}", path_basename(path)))
        }
        BrowserEvent::DownloadFailed { reason } => {
            Some(format!("[download] failed: {}", strip_ctrl(reason)))
        }
        BrowserEvent::Permission {
            permission,
            allowed,
        } => Some(format!(
            "[portal-permission] {}: {}",
            strip_ctrl(permission),
            if *allowed { "allowed" } else { "denied" }
        )),
        BrowserEvent::NavStateChanged
        | BrowserEvent::BridgeMessage { .. }
        | BrowserEvent::InitFailed { .. } => None,
    }
}

/// Maps a [`BrowserEvent`] to an owning-window toast using generated `wings-i18n` labels.
/// Popups and blocked navigations log only (matching Desktop, which shows no popup toast).
pub(crate) fn toast_for_browser_event(
    event: &BrowserEvent,
) -> Option<(&'static str, Option<String>, ToastTone)> {
    match event {
        BrowserEvent::DownloadFinished { path } => Some((
            strings::FILE_MENU_DOWNLOAD_SAVED,
            Some(path_basename(path)),
            ToastTone::Success,
        )),
        BrowserEvent::DownloadFailed { reason } => {
            let clean = strip_ctrl(reason);
            Some((
                strings::FILE_MENU_DOWNLOAD_FAILED,
                (!clean.is_empty()).then_some(clean),
                ToastTone::Warning,
            ))
        }
        _ => None,
    }
}

fn record_browser_event(event: &BrowserEvent) {
    if crate::live_bridge::os_denied() {
        return;
    }
    if let Some(line) = format_browser_event_log(event)
        && let Some(dir) = app_log::config_dir()
    {
        let _ = app_log::append_line_in(&dir, &line);
    }
}

pub(super) fn try_send_bridge_message(
    tx: &Sender<RawBridgeMessage>,
    msg: RawBridgeMessage,
) -> bool {
    match tx.try_send(msg) {
        Ok(()) => true,
        Err(async_channel::TrySendError::Full(dropped)) => {
            let h = dropped.handler.as_str();
            let ok = h == PORTAL_BRIDGE_HANDLER || h == PORTAL_EMBED_BRIDGE_HANDLER;
            let handler = if ok { h } else { "unknown" };
            eprintln!(
                "hermes-wings: dropped inbound bridge message: queue full (capacity={BRIDGE_CHANNEL_CAPACITY}, handler={handler})"
            );
            false
        }
        Err(async_channel::TrySendError::Closed(_)) => false,
    }
}

/// Builds a [`BrowserHost`] forwarding bridge messages, init failures, and sanitized log entries.
pub(crate) fn make_browser_host(
    bridge_tx: Sender<RawBridgeMessage>,
    init_err: Rc<RefCell<Option<InitFailure>>>,
    init_err_tx: Sender<()>,
) -> BrowserHost {
    make_browser_host_with_events(bridge_tx, init_err, init_err_tx, None)
}

/// Same as [`make_browser_host`], plus optional bounded forwarding of toast-worthy browser events
/// to the owning window.
pub(super) fn make_browser_host_with_events(
    bridge_tx: Sender<RawBridgeMessage>,
    init_err: Rc<RefCell<Option<InitFailure>>>,
    init_err_tx: Sender<()>,
    event_tx: Option<Sender<BrowserEvent>>,
) -> BrowserHost {
    let forward: Rc<dyn Fn(&BrowserEvent)> = Rc::new(move |event| match event {
        BrowserEvent::BridgeMessage { handler, payload } => {
            let msg = RawBridgeMessage {
                handler: handler.clone(),
                payload: payload.clone(),
            };
            let _ = try_send_bridge_message(&bridge_tx, msg);
        }
        BrowserEvent::InitFailed {
            reason,
            runtime_missing,
        } => {
            record_init_failure(&init_err, reason, *runtime_missing);
            let _ = init_err_tx.try_send(());
        }
        other => {
            record_browser_event(other);
            if toast_for_browser_event(other).is_some()
                && let Some(ref tx) = event_tx
            {
                let _ = tx.try_send(other.clone());
            }
        }
    });
    if real_web_view_denied() {
        let mut host = BrowserHost::recording(Default::default(), Default::default(), None);
        let prev = host.on_event;
        host.on_event = Rc::new(move |event| {
            prev(event);
            forward(event);
        });
        host
    } else {
        BrowserHost::system(forward)
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use wings_webview::policy::{NavBlock, NavBlockKind};

    use super::*;
    use crate::install_test_guards;

    #[test]
    fn browser_event_logs_redact_tokens_and_paths_and_map_download_toasts() {
        install_test_guards();
        let popup = BrowserEvent::PopupDenied {
            origin: "https://evil.example.test\r\nFAKE".into(),
        };
        assert_eq!(
            format_browser_event_log(&popup).as_deref(),
            Some("[window-open] denied: https://evil.example.testFAKE")
        );
        assert!(toast_for_browser_event(&popup).is_none());

        let blocked = BrowserEvent::NavigationBlocked {
            url: "https://auth.example.test/cb?token=secret-123".into(),
            reason: NavBlock::ExternalProtocol,
            kind: NavBlockKind::NavigationDenied,
        };
        let blocked_log = format_browser_event_log(&blocked).unwrap();
        assert!(blocked_log.contains("https://auth.example.test"));
        assert!(!blocked_log.contains("secret-123"));
        assert!(toast_for_browser_event(&blocked).is_none());

        let ext = BrowserEvent::OpenedExternally {
            url: "https://docs.example.test/page?key=topsecret".into(),
        };
        let ext_log = format_browser_event_log(&ext).unwrap();
        assert_eq!(
            ext_log,
            "[portal-nav] opened externally: https://docs.example.test"
        );

        let started = BrowserEvent::DownloadStarted {
            suggested: "../../Users/alice/report.csv\n".into(),
        };
        assert_eq!(
            format_browser_event_log(&started).as_deref(),
            Some("[download] started: report.csv")
        );
        assert!(toast_for_browser_event(&started).is_none());

        let finished = BrowserEvent::DownloadFinished {
            path: PathBuf::from("/private/users/alice/Downloads/export.json"),
        };
        let fin_log = format_browser_event_log(&finished).unwrap();
        assert_eq!(fin_log, "[download] finished: export.json");
        assert!(!fin_log.contains("alice"));
        assert_eq!(
            toast_for_browser_event(&finished),
            Some((
                strings::FILE_MENU_DOWNLOAD_SAVED,
                Some("export.json".into()),
                ToastTone::Success
            ))
        );

        let failed = BrowserEvent::DownloadFailed {
            reason: "disk full\x07".into(),
        };
        assert_eq!(
            format_browser_event_log(&failed).as_deref(),
            Some("[download] failed: disk full")
        );
        assert_eq!(
            toast_for_browser_event(&failed),
            Some((
                strings::FILE_MENU_DOWNLOAD_FAILED,
                Some("disk full".into()),
                ToastTone::Warning
            ))
        );

        let perm = BrowserEvent::Permission {
            permission: "media".into(),
            allowed: true,
        };
        assert_eq!(
            format_browser_event_log(&perm).as_deref(),
            Some("[portal-permission] media: allowed")
        );
        assert!(toast_for_browser_event(&perm).is_none());
        assert!(format_browser_event_log(&BrowserEvent::NavStateChanged).is_none());
    }

    #[test]
    fn make_browser_host_with_events_forwards_only_toast_events_and_keeps_bridge() {
        install_test_guards();
        let (btx, brx) = async_channel::bounded(4);
        let (etx, erx) = async_channel::bounded(1);
        let (ev_tx, ev_rx) = async_channel::bounded(4);
        let err = Rc::new(RefCell::new(None));
        let host = make_browser_host_with_events(btx, Rc::clone(&err), etx, Some(ev_tx));

        (host.on_event)(&BrowserEvent::PopupDenied {
            origin: "https://evil.example.test".into(),
        });
        assert!(ev_rx.try_recv().is_err());

        let done = BrowserEvent::DownloadFinished {
            path: PathBuf::from("/tmp/out.png"),
        };
        (host.on_event)(&done);
        assert_eq!(ev_rx.try_recv().unwrap(), done);

        (host.on_event)(&BrowserEvent::BridgeMessage {
            handler: PORTAL_BRIDGE_HANDLER.into(),
            payload: "{}".into(),
        });
        assert_eq!(brx.try_recv().unwrap().handler, PORTAL_BRIDGE_HANDLER);

        (host.on_event)(&BrowserEvent::InitFailed {
            reason: "boom".into(),
            runtime_missing: false,
        });
        assert!(erx.try_recv().is_ok());
        assert!(err.borrow().is_some());
    }

    #[gpui::test]
    fn download_toast_reaches_only_the_owning_window(cx: &mut gpui::TestAppContext) {
        use crate::RuntimeOptions;
        use crate::fixture_loader::LoadedWorkspace;
        use crate::globals::register_globals;
        use crate::secondary::reveal::{OpenWatch, RevealGate, schedule_open};
        use crate::workspace::{ConnectionMode, WingsWorkspace};

        install_test_guards();
        cx.update(|cx| register_globals(cx, RuntimeOptions::default(), None));
        let open = |cx: &mut gpui::TestAppContext| {
            cx.add_window(|_, cx| {
                WingsWorkspace::from_loaded(
                    LoadedWorkspace::empty(None),
                    ConnectionMode::Fixture,
                    RuntimeOptions::default(),
                    cx,
                )
            })
        };
        let (w1, w2) = (open(cx), open(cx));
        let (tx1, rx1) = async_channel::bounded(4);
        let (tx2, rx2) = async_channel::bounded(4);
        w1.update(cx, |_, w, cx| {
            schedule_open(
                &RevealGate::default(),
                OpenWatch {
                    browser_events: Some(rx1),
                    ..Default::default()
                },
                true,
                false,
                w,
                cx,
            );
        })
        .unwrap();
        w2.update(cx, |_, w, cx| {
            schedule_open(
                &RevealGate::default(),
                OpenWatch {
                    browser_events: Some(rx2),
                    ..Default::default()
                },
                true,
                false,
                w,
                cx,
            );
        })
        .unwrap();
        let _ = tx1.try_send(BrowserEvent::DownloadFinished {
            path: PathBuf::from("/private/tmp/report.json"),
        });
        let _ = tx2;
        cx.run_until_parked();
        let t1 = w1.read_with(cx, |ws, _| ws.shell.toasts.clone()).unwrap();
        let t2 = w2.read_with(cx, |ws, _| ws.shell.toasts.clone()).unwrap();
        assert_eq!(t1.len(), 1);
        assert_eq!(t1[0].title, strings::FILE_MENU_DOWNLOAD_SAVED);
        assert_eq!(t1[0].message.as_deref(), Some("report.json"));
        assert!(t2.is_empty());
    }
}
