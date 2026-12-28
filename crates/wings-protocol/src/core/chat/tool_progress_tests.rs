use serde_json::json;
use tokio::sync::mpsc::unbounded_channel;

use crate::api::{Connection, Event};
use crate::core::Client;
use crate::core::chat::Chat;

#[test]
fn toolmodel_p07_tracks_parallel_tools_formats_like_desktop_and_clears_on_complete() {
    let mut chat = Chat {
        status: "Working…".into(),
        ..Default::default()
    };
    let rev0 = chat.timeline_revision;

    chat.receive(&json!({
        "type": "tool.progress",
        "payload": {"tool_id": "c1", "name": "mcp_mesh", "percent": 42, "message": "refining mesh"}
    }));
    chat.receive(&json!({
        "type": "tool.progress",
        "payload": {"call_id": "c2", "name": "mcp_fetch", "percent": 80, "message": "Downloading"}
    }));
    // Empty tool_id is ignored and never overwrites chat-wide status.
    chat.receive(&json!({
        "type": "tool.progress",
        "payload": {"name": "orphan", "percent": 99, "message": "ignored"}
    }));

    assert_eq!(
        chat.status, "Working…",
        "tool.progress must not overwrite chat.status"
    );
    assert_eq!(
        chat.timeline_revision, rev0,
        "tool.progress must not bump timeline_revision"
    );
    assert_eq!(
        chat.tool_progress.format_for("c1", ""),
        Some("42% \u{00b7} refining mesh".into())
    );
    // Batched MCP row id `<call_id>:<index>` resolves to `<call_id>`.
    assert_eq!(
        chat.tool_progress.format_for("c1:0", ""),
        Some("42% \u{00b7} refining mesh".into())
    );
    assert_eq!(
        chat.tool_progress.format_for("c2", ""),
        Some("80% \u{00b7} Downloading".into())
    );

    // Duplicate update does not bump tool_progress rev.
    let p_rev = chat.tool_progress.rev();
    chat.receive(&json!({
        "type": "tool.progress",
        "payload": {"tool_id": "c1", "percent": 42, "message": "refining mesh"}
    }));
    assert_eq!(chat.tool_progress.rev(), p_rev);

    // Percent-only and message-only formats match Desktop `formatToolProgress`.
    chat.receive(&json!({
        "type": "tool.progress",
        "payload": {"tool_id": "c1", "percent": 0, "message": null}
    }));
    assert_eq!(chat.tool_progress.format_for("c1", ""), Some("0%".into()));
    chat.receive(&json!({
        "type": "tool.progress",
        "payload": {"tool_id": "c1", "percent": null, "message": "warming"}
    }));
    assert_eq!(
        chat.tool_progress.format_for("c1", ""),
        Some("warming".into())
    );

    // Completing c1 drops only c1; c2 remains.
    chat.receive(&json!({
        "type": "tool.complete",
        "payload": {"tool_id": "c1", "name": "mcp_mesh", "result": "ok"}
    }));
    assert_eq!(chat.tool_progress.format_for("c1", ""), None);
    assert_eq!(
        chat.tool_progress.format_for("c2", ""),
        Some("80% \u{00b7} Downloading".into())
    );

    // message.complete sweeps remaining progress.
    chat.receive(&json!({"type": "message.complete", "payload": {"text": "done"}}));
    assert!(chat.tool_progress.is_empty());
}

#[test]
fn toolmodel_p07_clears_on_error_stop_disconnect_and_reconnect_and_isolates_sessions() {
    let mut chat_a = Chat::default();
    let mut chat_b = Chat::default();
    chat_a.receive(&json!({
        "type": "tool.progress",
        "payload": {"tool_id": "call_0", "percent": 15, "message": "A"}
    }));
    chat_b.receive(&json!({
        "type": "tool.progress",
        "payload": {"tool_id": "call_0", "percent": 75, "message": "B"}
    }));
    assert_eq!(
        chat_a.tool_progress.format_for("call_0", ""),
        Some("15% \u{00b7} A".into())
    );
    assert_eq!(
        chat_b.tool_progress.format_for("call_0", ""),
        Some("75% \u{00b7} B".into())
    );

    chat_a.receive(&json!({"type": "error", "payload": {"message": "boom"}}));
    assert!(chat_a.tool_progress.is_empty());
    assert_eq!(chat_b.tool_progress.len(), 1);

    let (tx, _rx) = unbounded_channel();
    let mut c = Client::new(tx);
    c.connect(Connection {
        url: "http://127.0.0.1:8787".into(),
        token: "synthetic".into(),
        profile: "default".into(),
        oauth: false,
    });
    c.event(Event::Connecting(String::new()));
    c.event(Event::Connected);
    c.chat.busy = true;
    c.chat.receive(&json!({
        "type": "tool.progress",
        "payload": {"tool_id": "c9", "percent": 33, "message": "working"}
    }));
    assert_eq!(c.chat.tool_progress.len(), 1);

    // Stop clears and blocks late frames until next tool/turn starts.
    c.stop();
    assert!(c.chat.tool_progress.is_empty());
    c.chat.receive(&json!({
        "type": "tool.progress",
        "payload": {"tool_id": "c9", "percent": 66, "message": "late"}
    }));
    assert!(c.chat.tool_progress.is_empty());

    // New turn unblocks, and disconnect + reconnect clears.
    c.chat.begin("hi".into(), "s1".into());
    c.chat.receive(&json!({
        "type": "tool.progress",
        "payload": {"tool_id": "c10", "percent": 50, "message": "half"}
    }));
    assert_eq!(c.chat.tool_progress.len(), 1);
    c.event(Event::Disconnected("lost".into()));
    assert!(c.chat.tool_progress.is_empty());

    // Force reconnect clears any in-flight progress.
    c.dial();
    c.event(Event::Connecting(String::new()));
    c.event(Event::Connected);
    c.chat.receive(&json!({
        "type": "tool.progress",
        "payload": {"tool_id": "c11", "percent": 90, "message": "almost"}
    }));
    assert_eq!(c.chat.tool_progress.len(), 1);
    c.force_reconnect();
    assert!(c.chat.tool_progress.is_empty());
}

#[test]
fn clear_slot_inflight_preserves_empty_tabs_and_oob_selected() {
    let (tx, _rx) = unbounded_channel();
    let mut c = Client::new(tx);
    c.chat.begin("hi".into(), "s1".into());
    c.chat.receive(&json!({
        "type": "tool.progress",
        "payload": {"tool_id": "c1", "percent": 10, "message": "working"}
    }));
    let conn = || Connection {
        url: "https://host.invalid".into(),
        token: "synthetic".into(),
        profile: "default".into(),
        oauth: false,
    };
    c.selected = 99;
    c.connect(conn());
    assert_eq!(c.selected, 99);
    assert!(c.tabs[0].chat.tool_progress.is_empty());
    c.status_focus = Some((0, std::time::Instant::now(), true));
    c.lost("drop".into());
    assert!(c.status_focus.is_some());

    c.tabs.clear();
    c.selected = 0;
    c.connect(conn());
    assert!(c.tabs.is_empty());
}
