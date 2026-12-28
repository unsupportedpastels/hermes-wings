use serde_json::json;

use super::{CanonicalQueue, SnapshotFence};

#[test]
fn automation_flag_marks_new_and_existing_rows_without_stale_regression() {
    let mut q = CanonicalQueue::default();
    let f1 = Some(SnapshotFence::from_parts("ep-1", Some(1)).unwrap());
    let f2 = Some(SnapshotFence::from_parts("ep-1", Some(2)).unwrap());
    let wake = json!({
        "admission_id": "wake",
        "input_id": "in-1",
        "sequence": 1,
        "status": "queued",
        "text": "[Background process proc_1 heartbeat]"
    });
    q.reconcile(Some(&json!([wake.clone()])), f1.clone(), None, &[]);
    assert!(!q.find_row("wake").unwrap().automatic);

    // Later snapshot adds automation: true to the existing row and automation: false to a user row.
    q.reconcile(
        Some(&json!([
            {
                "admission_id": "wake",
                "input_id": "in-1",
                "sequence": 1,
                "status": "queued",
                "text": "[Background process proc_1 heartbeat]",
                "automation": true
            },
            {
                "admission_id": "mine",
                "input_id": "in-2",
                "sequence": 2,
                "status": "queued",
                "text": "my follow-up",
                "automation": false
            }
        ])),
        f2,
        None,
        &[],
    );
    assert!(q.find_row("wake").unwrap().automatic);
    assert!(!q.find_row("mine").unwrap().automatic);

    // Stale fence must not drop the automatic flag.
    q.reconcile(Some(&json!([wake])), f1, None, &[]);
    assert!(q.find_row("wake").unwrap().automatic);
}
