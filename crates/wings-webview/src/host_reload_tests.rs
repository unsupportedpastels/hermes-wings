use std::time::{Duration, Instant};

use serde_json::json;

use super::{HostLifecycleState as State, SecondarySurface as S, *};
use crate::RecordingWebView;
use crate::bridge::{PortalBridgeFromWeb, PortalBridgeToWeb};

fn mount_recording(host: &mut WebViewHost, surface: S) -> (RecordingWebView, WebViewHandle) {
    let bh = BrowserHost::recording(Default::default(), Default::default(), None);
    let rec = RecordingWebView::new(&WebViewConfig::default(), bh);
    let box_rec = rec.clone();
    let handle = host
        .ensure_surface_with(surface, || Ok((Box::new(box_rec), None)))
        .unwrap();
    (rec, handle)
}

#[test]
fn default_routes_match_portal_destinations() {
    let routes: Vec<_> = S::ALL.iter().map(|s| s.default_route()).collect();
    let expected: Vec<_> = "/settings|/capabilities|/settings?tab=billing|/settings?tab=gateway|/inbox|/cron|/artifacts|/connections|/capabilities?tab=plugins|/kanban|/settings?tab=providers&pview=local".split('|').collect();
    assert_eq!(routes, expected);
}

#[test]
fn current_handle_tracks_reuse_and_ensure_reactivates_hidden_slot() {
    let mut host = WebViewHost::new();
    assert_eq!(host.current_handle(), None);
    let (rec, h1) = mount_recording(&mut host, S::Settings);
    assert_eq!(host.current_handle(), Some(h1));
    host.mark_ready();
    let t0 = Instant::now();
    host.set_active_at(false, t0);
    assert_eq!(
        (host.state(), host.current_handle()),
        (State::Hidden, Some(h1))
    );
    assert!(
        host.navigate_surface(S::ConnectorsMcp, "/connections")
            .is_ok()
    );
    host.set_active_at(true, t0);
    let h2 = host.current_handle().unwrap();
    assert_eq!(
        (h2.generation(), h2.surface()),
        (h1.generation(), S::ConnectorsMcp)
    );
    host.set_active_at(false, t0);
    let n = rec.calls().len();
    let h3 = host
        .ensure_surface_with(S::Onboarding, || Err(WebViewError::NotMounted))
        .unwrap();
    assert_eq!(
        (h3.generation(), h3.surface()),
        (h1.generation(), S::Onboarding)
    );
    assert_eq!(
        (host.current_handle(), host.state()),
        (Some(h3), State::Active)
    );
    let all_calls = rec.calls();
    assert_eq!(all_calls.len() - n, 2);
    assert!(
        all_calls[n].contains("/settings?tab=gateway")
            && all_calls[n + 1].contains("visibilityChanged")
    );
    assert!(host.force_evict() && host.current_handle().is_none());
}

#[test]
fn load_url_and_backend_reload_clear_dirty_and_stale_outbound_queue() {
    let mut host = WebViewHost::new();
    let url = "http://127.0.0.1:41937/index.html#/settings";
    assert_eq!(host.load_url(url), Err(WebViewError::NotMounted));

    let (rec, _) = mount_recording(&mut host, S::Settings);
    host.handle_bridge_message(&PortalBridgeFromWeb::Dirty {
        dirty: true,
        reasons: vec!["unsaved".into()],
    });
    host.post_bridge_message(PortalBridgeToWeb::Navigate {
        to: "/stale-before-load".into(),
        replace: Some(false),
    });
    assert!(host.is_dirty());
    assert_eq!(host.dirty_reasons(), &["unsaved"]);
    assert_eq!(host.pending_outbound_len(), 1);

    // Refused load leaves dirty flag and queued messages intact.
    assert!(matches!(host.load_url("javascript:alert(1)"), Ok(Err(_))));
    assert!(host.is_dirty());
    assert_eq!(host.pending_outbound_len(), 1);

    // Accepted load clears dirty state and drops stale queued messages.
    assert_eq!(host.load_url(url), Ok(Ok(())));
    assert!(!host.is_dirty());
    assert!(host.dirty_reasons().is_empty());
    assert_eq!(host.pending_outbound_len(), 0);

    // Messages queued after load_url flush on mark_ready; stale ones do not.
    host.post_bridge_message(bridge_ok_response("fresh", json!({})));
    host.mark_ready();
    let calls = rec.calls();
    assert!(calls.iter().any(|c| c.contains("\"fresh\"")));
    assert!(!calls.iter().any(|c| c.contains("/stale-before-load")));

    // Direct backend reload also clears dirty.
    host.handle_bridge_message(&PortalBridgeFromWeb::Dirty {
        dirty: true,
        reasons: vec!["draft".into()],
    });
    let t0 = Instant::now();
    let ttl = Duration::from_secs(60);
    host.set_active_at(false, t0);

    host.backend_mut().unwrap().reload();
    assert!(!host.is_dirty());
    assert!(host.dirty_reasons().is_empty());
    assert_eq!(host.pending_outbound_len(), 0);
    assert!(host.evict_idle(t0 + ttl, ttl));
    assert_eq!(host.state(), State::Cold);
}

#[test]
fn direct_backend_load_url_drops_stale_queue_before_mark_ready() {
    let mut host = WebViewHost::new();
    let (rec, _) = mount_recording(&mut host, S::Settings);
    host.load_url("http://127.0.0.1:41937/index.html#/settings")
        .unwrap()
        .unwrap();
    host.post_bridge_message(PortalBridgeToWeb::Navigate {
        to: "/stale".into(),
        replace: Some(false),
    });
    host.set_dirty(true);
    host.backend_mut()
        .unwrap()
        .load_url("http://127.0.0.1:41937/index.html#/cron")
        .unwrap();
    assert!(!host.is_dirty());
    assert_eq!(host.pending_outbound_len(), 0);
    host.set_dirty(true);
    assert!(host.is_dirty());
    host.mark_ready();
    assert!(!rec.calls().iter().any(|c| c.contains("/stale")));
}
