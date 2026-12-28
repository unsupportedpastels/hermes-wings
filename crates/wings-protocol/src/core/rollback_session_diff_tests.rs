use super::*;
use crate::api::{Command, Event};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

type Rx = UnboundedReceiver<Command>;

fn online_client() -> (Client, Rx) {
    let (tx, mut rx) = unbounded_channel();
    let mut c = Client::new(tx);
    c.connect(Connection {
        url: "https://gw.example.invalid".into(),
        token: "synth-rb-tok".into(),
        profile: "qa".into(),
        oauth: false,
    });
    let _ = rx.try_recv();
    c.event(Event::Connecting(String::new()));
    c.event(Event::Connected);
    c.install_snapshot(
        &json!({
            "session_id": "s1",
            "stored_session_id": "s1",
            "execution_generation": 2,
            "messages": [],
        }),
        false,
    );
    drain(&mut rx);
    (c, rx)
}

fn drain(rx: &mut Rx) -> Vec<(u64, String, Value)> {
    let mut out = Vec::new();
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { id, method, params } = cmd {
            out.push((id, method, params));
        }
    }
    out
}

#[test]
fn parses_and_renders_session_diff_contract() {
    assert_eq!(ROLLBACK_SESSION_DIFF_METHOD, "rollback.session_diff");
    assert!(!Client::is_upstream_event(ROLLBACK_SESSION_DIFF_METHOD));
    assert!(parse_session_diff_arg("session"));
    assert!(parse_session_diff_arg("  SESSION "));
    assert!(!parse_session_diff_arg(""));
    assert!(!parse_session_diff_arg("session extra"));
    assert!(!parse_session_diff_arg("1"));

    assert_eq!(session_diff_params("s1", None), json!({"session_id": "s1"}));
    assert_eq!(
        session_diff_params("s1", Some("qa")),
        json!({"session_id": "s1", "profile": "qa"})
    );

    assert_eq!(parse_session_diff(&json!({})), None);
    let invalid_rendered = render_session_diff(&json!({}));
    assert!(
        invalid_rendered.contains("invalid"),
        "got {invalid_rendered}"
    );
    assert!(!invalid_rendered.contains("No changes"));
    let parsed = parse_session_diff(&json!({
        "enabled": true,
        "success": true,
        "stat": "1 file changed",
        "diff": "+hi",
        "diff_lines": 1,
        "empty": false,
        "error": null
    }))
    .expect("parsed");
    assert_eq!(
        parsed,
        SessionDiffResult {
            enabled: true,
            success: true,
            stat: "1 file changed".into(),
            diff: "+hi".into(),
            diff_lines: 1,
            empty: false,
            error: None,
        }
    );

    assert!(render_session_diff(&json!({"enabled": false})).contains("not enabled"));
    assert_eq!(
        render_session_diff(&json!({"enabled": true, "error": "git failed"})),
        "Session diff failed: git failed"
    );
    assert_eq!(
        render_session_diff(&json!({"enabled": true, "success": true, "empty": true})),
        "No changes since the start of this session."
    );
    assert_eq!(
        render_session_diff(&json!({"enabled": true, "success": false})),
        "Session diff failed: unknown error"
    );
    assert_eq!(
        render_session_diff(
            &json!({"enabled": true, "success": true, "stat": "1 file", "diff": "+x"})
        ),
        "1 file\n+x"
    );
}

#[test]
fn rollback_session_diff_rpc_routes_and_validates() {
    let (mut c, mut rx) = online_client();
    assert!(
        c.rollback_session_diff(None, "   ")
            .try_recv()
            .unwrap()
            .is_err()
    );
    assert!(drain(&mut rx).is_empty());

    let reply_rx = c.rollback_session_diff(Some("qa"), "s1");
    let sent = drain(&mut rx);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].1, "rollback.session_diff");
    assert_eq!(sent[0].2, json!({"session_id": "s1", "profile": "qa"}));

    let body = json!({"enabled": true, "success": true, "stat": "1 file", "diff": "+ok"});
    c.event(Event::Result {
        id: sent[0].0,
        result: Ok(body.clone()),
    });
    assert_eq!(reply_rx.try_recv().unwrap(), Ok(body));

    // Must not be ingested as a WS event.
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({"type": "rollback.session_diff", "session_id": "s1", "payload": {"enabled": true}}),
    });
    assert_eq!(c.upstream_event_count(), 0);
}

#[test]
fn request_and_finish_session_diff_fence_stale_replies_and_fallback() {
    let (mut c, mut rx) = online_client();
    let view = c.view_id;
    let (ticket, reply_rx) = c.request_session_diff(view).expect("ticket");
    let sent = drain(&mut rx);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].1, "rollback.session_diff");
    assert_eq!(sent[0].2, json!({"session_id": "s1", "profile": "qa"}));

    // Open a second tab in front; reply still lands on the originating tab.
    c.new_tab();
    assert_ne!(c.view_id, view);
    drain(&mut rx);

    c.event(Event::Result {
        id: sent[0].0,
        result: Ok(json!({"enabled": true, "success": true, "stat": "2 files", "diff": "+z"})),
    });
    let reply = reply_rx.try_recv().unwrap();
    assert_eq!(
        c.finish_session_diff(&ticket, reply, Some("/diff session")),
        SessionDiffOutcome::Applied
    );
    assert_eq!(
        c.tabs[0].chat.rows.last().unwrap().text,
        "/diff session\n2 files\n+z"
    );
    assert!(c.chat.rows.is_empty());

    // Foreign profile in reply payload is ignored.
    let rows_before = c.tabs[0].chat.rows.len();
    assert_eq!(
        c.finish_session_diff(
            &ticket,
            Ok(json!({"profile": "other", "enabled": true, "diff": "+bad"})),
            None
        ),
        SessionDiffOutcome::Stale
    );
    assert_eq!(c.tabs[0].chat.rows.len(), rows_before);

    // -32601 returns Unsupported without fallback, or FallbackSent with fallback.
    assert_eq!(
        c.finish_session_diff(&ticket, Err("-32601 Method not found".into()), None),
        SessionDiffOutcome::Unsupported
    );
    assert!(drain(&mut rx).is_empty());
    assert_eq!(
        c.finish_session_diff(
            &ticket,
            Err("-32601 Method not found".into()),
            Some("/diff session")
        ),
        SessionDiffOutcome::FallbackSent
    );
    let fb = drain(&mut rx);
    assert_eq!(fb.len(), 1);
    assert_eq!(fb[0].1, "slash.exec");
    assert_eq!(fb[0].2["command"], json!("diff session"));

    // Non-missing error is redacted before rendering.
    assert_eq!(
        c.finish_session_diff(&ticket, Err("boom synth-rb-tok".into()), None),
        SessionDiffOutcome::Applied
    );
    let last = &c.tabs[0].chat.rows.last().unwrap().text;
    assert_eq!(last, "error: boom [redacted]");

    // Invalid reply (e.g. {} or non-boolean enabled) reports an error, never a clean tree.
    for invalid in [json!({}), json!({"enabled": "true"}), json!(null)] {
        assert_eq!(
            c.finish_session_diff(&ticket, Ok(invalid), None),
            SessionDiffOutcome::Applied
        );
        let text = &c.tabs[0].chat.rows.last().unwrap().text;
        assert!(text.contains("Session diff failed: invalid"), "got {text}");
        assert!(!text.contains("No changes"), "got {text}");
    }

    // -32601 with "Not implemented" text and "Method not found" / "method not found" trigger fallback.
    for err in [
        "-32601: Not implemented",
        "Method not found",
        "method not found",
    ] {
        assert_eq!(
            c.finish_session_diff(&ticket, Err(err.into()), None),
            SessionDiffOutcome::Unsupported,
            "expected Unsupported for {err}"
        );
        assert!(drain(&mut rx).is_empty());
    }
    assert_eq!(
        c.finish_session_diff(
            &ticket,
            Err("-32601: Not implemented".into()),
            Some("/diff session")
        ),
        SessionDiffOutcome::FallbackSent
    );
    assert_eq!(drain(&mut rx).len(), 1);
    assert_eq!(
        c.finish_session_diff(
            &ticket,
            Err("-32601: outcome unknown".into()),
            Some("/diff session")
        ),
        SessionDiffOutcome::Applied
    );
    assert!(drain(&mut rx).is_empty());

    // Binding change, session change, and disconnect mark the ticket stale.
    let mut bad_binding = ticket.clone();
    bad_binding.binding += 1;
    assert_eq!(
        c.finish_session_diff(&bad_binding, Ok(json!({"enabled": true})), None),
        SessionDiffOutcome::Stale
    );
    let mut bad_session = ticket.clone();
    bad_session.session_id = "s-other".into();
    assert_eq!(
        c.finish_session_diff(&bad_session, Ok(json!({"enabled": true})), None),
        SessionDiffOutcome::Stale
    );
    c.event(Event::Disconnected("drop".into()));
    assert_eq!(
        c.finish_session_diff(&ticket, Ok(json!({"enabled": true})), None),
        SessionDiffOutcome::Stale
    );
    assert!(c.request_session_diff(view).is_none());
}
