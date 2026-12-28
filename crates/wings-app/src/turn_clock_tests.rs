use super::*;
use serde_json::json;
use wings_protocol::core::Chat;
use wings_transcript::wait_status::format_elapsed;

#[test]
fn cold_attach_shows_the_running_wait_then_times_silence_after_progress() {
    crate::install_test_guards();
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let mut client = Client::new(tx);
    let mut polls = SubagentPollState::default();
    // Anchor both clocks once. Project at fixed instants in the middle of each
    // displayed second, independent of how long the snapshot takes to load.
    let wall = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let first = Instant::now() + Duration::from_millis(500);
    let started = wall.as_secs_f64() - 73.0;
    client.tabs[0].chat = Chat::snapshot(&json!({
        "session_id": "turn-test", "running": true, "execution_generation": 9, "revision": 12,
        "turn_started_at": started, "info": {"turn_started_at": started},
        "messages": [{"role": "user", "content": "Start a task"}]
    }));
    let mut project = |client: &Client, seconds| {
        let mut row = WaitRowModel::default();
        let now = first + Duration::from_secs(seconds);
        project_wait_row_at(client, &client.tabs[0], &mut polls, &mut row, now);
        row
    };
    let row = project(&client, 0);
    assert_eq!(format_elapsed(row.elapsed_s), "1:13");
    assert_eq!((row.kind, row.settling), (WaitPhaseKind::Ttft, false));
    assert_eq!(format_elapsed(project(&client, 4).elapsed_s), "1:17");
    client.tabs[0]
        .chat
        .receive(&json!({"type": "tool.complete", "payload": {
            "name": "terminal", "tool_id": "t", "call_id": "t", "result": "done"
        }}));
    assert!(project(&client, 5).settling);
    let row = project(&client, 8);
    assert_eq!(format_elapsed(row.elapsed_s), "3s");
    assert_eq!((row.kind, row.settling), (WaitPhaseKind::AfterTool, false));
    assert!(rx.is_empty());
}
