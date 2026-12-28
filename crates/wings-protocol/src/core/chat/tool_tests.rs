use super::*;

#[test]
fn snapshot_tool_reads_inline_diff_from_display_metadata_without_rest_normalization() {
    let msgs = json!([
        {"role":"tool","tool_call_id":"t1","name":"patch","content":"applied","display_metadata":{"tool_result_metadata":{"inline_diff":"+obj"}}},
        {"role":"tool","tool_call_id":"t2","name":"patch","content":"applied","display_metadata":"{\"tool_result_metadata\":{\"inline_diff\":\"+str\"}}"},
        {"role":"tool","tool_call_id":"t3","name":"patch","content":"applied","display_metadata":{"tool_result_metadata":"{\"inline_diff\":\"+nested\"}"}},
        {"role":"tool","tool_call_id":"t4","name":"patch","content":"applied","inline_diff":"+top","display_metadata":{"tool_result_metadata":{"inline_diff":"+ignored"}}}
    ]);
    let snap = Chat::snapshot(&json!({"session_id":"s-diff","running":false,"messages":msgs}));
    let diffs: Vec<_> = snap
        .rows
        .iter()
        .map(|r| r.tool.as_ref().and_then(|t| t.inline_diff.as_deref()))
        .collect();
    assert_eq!(
        diffs,
        vec![Some("+obj"), Some("+str"), Some("+nested"), Some("+top")]
    );
}

#[test]
fn delegate_task_preserves_saved_args_on_empty_object_and_result_on_redelivery() {
    let mut chat = Chat::snapshot(
        &json!({"session_id":"s-del","subscription_id":"sub","revision":1,"execution_generation":1,"running":true,"messages":[]}),
    );
    chat.receive(&json!({
        "type": "tool.start",
        "payload": {
            "tool_id": "d1",
            "name": "delegate_task",
            "args": {"goal": "Audit café 🚀"}
        }
    }));
    chat.receive(&json!({
        "type": "tool.complete",
        "payload": {
            "tool_id": "d1",
            "name": "delegate_task",
            "args": {},
            "result": {"results": [{"status": "completed", "summary": "all clear"}]}
        }
    }));
    let check = |c: &Chat| {
        let rows = &c.rows[0].tool.as_ref().expect("tool meta").delegate_rows;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].goal, "Audit café 🚀");
        assert_eq!(rows[0].status, subagents::DelegateRowStatus::Completed);
        assert_eq!(rows[0].activity, vec!["all clear"]);
    };
    check(&chat);

    // Redelivered tool.complete with empty args and empty/null result keeps settled row & text.
    let settled_text = chat.rows[0].text.clone();
    assert!(settled_text.contains("Audit café 🚀") && settled_text.contains("all clear"));
    for empty_res in [Value::Null, json!("")] {
        chat.receive(&json!({
            "type": "tool.complete",
            "payload": {"tool_id": "d1", "name": "delegate_task", "args": {}, "result": empty_res}
        }));
        check(&chat);
        assert_eq!(chat.rows[0].text, settled_text);
    }
}

#[test]
fn tool_dedupes_start_across_steer_recovers_nameless_delegate_and_keeps_settled_fields() {
    let mut chat = Chat::default();
    // Nameless delegate_task start followed by interleaved steer and redelivered start.
    chat.receive(&json!({
        "type": "tool.start",
        "payload": {"tool_id": "d2", "args": {"goal": "Check 🚀"}}
    }));
    chat.push("user", "steer".into());
    chat.receive(&json!({
        "type": "tool.start",
        "payload": {"tool_id": "d2", "args": {}}
    }));
    assert_eq!(chat.rows.iter().filter(|r| r.role == "tool").count(), 1);
    chat.receive(&json!({
        "type": "tool.complete",
        "payload": {
            "tool_id": "d2",
            "name": "delegate_task",
            "args": {},
            "result": {"results": [{"status": "completed", "summary": "ok"}]}
        }
    }));
    let dmeta = chat.rows[0].tool.as_ref().expect("meta");
    assert!(!chat.rows[0].streaming);
    assert_eq!(dmeta.delegate_rows.len(), 1);
    assert_eq!(dmeta.delegate_rows[0].goal, "Check 🚀");

    // Empty result_text redelivery keeps detail, read_lines, durable identity, and media.
    chat.receive(&json!({
        "type": "tool.complete",
        "payload": {"tool_id": "rf1", "name": "read_file", "result": "1|alpha\n2|beta"}
    }));
    let rf_idx = chat.rows.len() - 1;
    chat.rows[rf_idx].durable = Some(77);
    chat.rows[rf_idx].durable_id = Some(77);
    chat.rows[rf_idx].history_tool = Some(77);
    chat.rows[rf_idx].created_at_ms = Some(12_345);
    chat.rows[rf_idx].preview = Some(4);
    chat.receive(&json!({
        "type": "tool.complete",
        "payload": {"tool_id": "rf1", "name": "read_file", "result": "", "result_text": ""}
    }));
    let rf = &chat.rows[rf_idx];
    assert_eq!(
        (
            rf.durable,
            rf.durable_id,
            rf.history_tool,
            rf.created_at_ms,
            rf.preview
        ),
        (Some(77), Some(77), Some(77), Some(12_345), Some(4))
    );
    assert_eq!(rf.tool.as_ref().unwrap().detail, "1|alpha\n2|beta");
    assert!(rf.tool.as_ref().unwrap().read_lines.is_some());

    chat.receive(&json!({
        "type": "tool.complete",
        "payload": {"tool_id": "im1", "name": "image_generate", "result": {"image": "/tmp/a.png"}}
    }));
    let im_idx = chat.rows.len() - 1;
    assert_eq!(chat.rows[im_idx].media.len(), 1);
    chat.receive(&json!({
        "type": "tool.complete",
        "payload": {"tool_id": "im1", "name": "image_generate", "result": null}
    }));
    assert_eq!(chat.rows[im_idx].media.len(), 1);
}

#[test]
fn delegate_task_redelivered_start_preserves_started_at_ms_until_done() {
    let mut chat = Chat::default();
    chat.receive(&json!({
        "type": "tool.start",
        "payload": {
            "tool_id": "d-timer",
            "name": "delegate_task",
            "args": {"tasks": [{"goal": "One"}, {"goal": "Two"}]}
        }
    }));
    {
        let rows = &mut chat.rows[0].tool.as_mut().unwrap().delegate_rows;
        assert_eq!(rows.len(), 2);
        rows[0].started_at_ms = Some(1_111);
        rows[1].started_at_ms = Some(2_222);
    }
    for args in [
        json!({}),
        json!({"tasks": [{"goal": "One"}, {"goal": "Two"}]}),
    ] {
        chat.receive(&json!({
            "type": "tool.start",
            "payload": {"tool_id": "d-timer", "name": "delegate_task", "args": args}
        }));
        let rows = &chat.rows[0].tool.as_ref().unwrap().delegate_rows;
        assert_eq!(rows[0].started_at_ms, Some(1_111));
        assert_eq!(rows[1].started_at_ms, Some(2_222));
    }
    chat.receive(&json!({
        "type": "tool.complete",
        "payload": {
            "tool_id": "d-timer",
            "name": "delegate_task",
            "args": {},
            "result": {"results": [{"status": "ok"}, {"status": "ok"}]}
        }
    }));
    let rows = &chat.rows[0].tool.as_ref().unwrap().delegate_rows;
    assert_eq!(rows[0].started_at_ms, None);
    assert_eq!(rows[1].started_at_ms, None);
}

#[test]
fn drafting_tool_is_cleared_on_tool_start() {
    let mut chat = Chat::default();
    chat.receive(&json!({
        "type": "tool.generating",
        "payload": {"name": "delegate_task"}
    }));
    assert_eq!(chat.drafting_tool().map(|(n, _)| n), Some("delegate_task"));
    chat.receive(&json!({
        "type": "tool.start",
        "payload": {"tool_id": "d-draft", "name": "delegate_task", "args": {"goal": "Check"}}
    }));
    assert!(chat.drafting_tool().is_none());
}

#[test]
fn vision_analyze_extracts_analysis_detail_and_preserves_precedence() {
    let mut chat = Chat::default();
    let local_img = "/srv/cache/vision/frame-1.png";
    chat.receive(&json!({
        "type": "tool.start",
        "payload": {
            "tool_id": "v1",
            "name": "vision_analyze",
            "args": {"image_url": local_img, "question": "Describe"}
        }
    }));
    chat.receive(&json!({
        "type": "tool.complete",
        "payload": {
            "tool_id": "v1",
            "name": "vision_analyze",
            "args": {},
            "result": {"analysis": "Shows a status chart.", "success": true}
        }
    }));
    let v1 = chat.rows[0].tool.as_ref().expect("vision_analyze meta");
    assert_eq!(v1.detail, "Shows a status chart.");
    assert_eq!(v1.image_url.as_deref(), Some(local_img));
    assert!(!v1.is_error);

    // Empty analysis redelivery does not erase existing detail.
    chat.receive(&json!({
        "type": "tool.complete",
        "payload": {
            "tool_id": "v1",
            "name": "vision_analyze",
            "args": {},
            "result": {"analysis": "", "success": true}
        }
    }));
    assert_eq!(
        chat.rows[0].tool.as_ref().unwrap().detail,
        "Shows a status chart."
    );

    // Precedence: error > content > output > analysis, plus JSON-string history result.
    let data_url = "data:image/png;base64,iVBORw0KGgo=";
    let remote_url = "https://cdn.example.test/diagram.webp?v=1";
    let snap = Chat::snapshot(&json!({
        "session_id": "s-vis",
        "running": false,
        "messages": [
            {"role":"tool","tool_call_id":"h1","name":"vision_analyze","args":{"image_url":data_url},"content":r#"{"analysis":"From history","success":true}"#},
            {"role":"tool","tool_call_id":"p1","name":"vision_analyze","args":{"image_url":remote_url},"content":r#"{"error":"boom","content":"c","output":"o","analysis":"a"}"#},
            {"role":"tool","tool_call_id":"p2","name":"vision_analyze","content":r#"{"content":"c","output":"o","analysis":"a"}"#},
            {"role":"tool","tool_call_id":"p3","name":"vision_analyze","content":r#"{"output":"o","analysis":"a"}"#},
            {"role":"tool","tool_call_id":"p4","name":"vision_analyze","content":r#"{"error":"","output":"o","analysis":"a"}"#}
        ]
    }));
    let details: Vec<_> = snap
        .rows
        .iter()
        .map(|r| r.tool.as_ref().unwrap().detail.as_str())
        .collect();
    assert_eq!(details, vec!["From history", "boom", "c", "o", "o"]);
    assert_eq!(
        snap.rows[0].tool.as_ref().unwrap().image_url.as_deref(),
        Some(data_url)
    );
    assert_eq!(
        snap.rows[1].tool.as_ref().unwrap().image_url.as_deref(),
        Some(remote_url)
    );
}

#[test]
fn tool_result_falls_back_to_stdout_and_stderr_for_detail() {
    let mut chat = Chat::default();
    chat.receive(&json!({
        "type": "tool.start",
        "payload": {
            "tool_id": "t-out",
            "name": "terminal",
            "args": {"command": "echo hi"}
        }
    }));
    chat.receive(&json!({
        "type": "tool.complete",
        "payload": {
            "tool_id": "t-out",
            "name": "terminal",
            "args": {},
            "result": {"stdout": "hi", "exit_code": 0}
        }
    }));
    let meta = chat.rows[0].tool.as_ref().expect("terminal meta");
    assert_eq!(meta.detail, "hi");
    assert_eq!(meta.stdout.as_deref(), Some("hi"));
    assert_eq!(meta.stderr, None);
    assert_eq!(meta.exit_code, Some(0));
    assert!(!meta.is_warning);

    // Empty stdout/stderr redelivery preserves existing detail.
    chat.receive(&json!({
        "type": "tool.complete",
        "payload": {
            "tool_id": "t-out",
            "name": "terminal",
            "args": {},
            "result": {"stdout": "", "stderr": ""}
        }
    }));
    assert_eq!(chat.rows[0].tool.as_ref().unwrap().detail, "hi");

    // Precedence: analysis > stdout > stderr; empty stdout falls through to stderr.
    let snap = Chat::snapshot(&json!({
        "session_id": "s-stdio",
        "running": false,
        "messages": [
            {"role":"tool","tool_call_id":"s1","name":"terminal","content":r#"{"analysis":"a","stdout":"out","stderr":"err"}"#},
            {"role":"tool","tool_call_id":"s2","name":"terminal","content":r#"{"stdout":"out","stderr":"err","exit_code":1}"#},
            {"role":"tool","tool_call_id":"s3","name":"terminal","content":r#"{"stdout":"","stderr":"warn only","exit_code":2}"#}
        ]
    }));
    let m0 = snap.rows[0].tool.as_ref().unwrap();
    let m1 = snap.rows[1].tool.as_ref().unwrap();
    let m2 = snap.rows[2].tool.as_ref().unwrap();
    assert_eq!(m0.detail, "a");
    assert_eq!(m1.detail, "out");
    assert_eq!(m1.stdout.as_deref(), Some("out"));
    assert_eq!(m1.stderr.as_deref(), Some("err"));
    assert_eq!(m1.exit_code, Some(1));
    assert!(m1.is_warning);
    assert_eq!(m2.detail, "warn only");
    assert_eq!(m2.stderr.as_deref(), Some("warn only"));
    assert_eq!(m2.exit_code, Some(2));
}

#[test]
fn only_a_call_sent_to_the_users_computer_is_marked_and_from_its_start_on() {
    let marked = |name: &str, args: serde_json::Value| {
        let mut chat = Chat::default();
        let payload = json!({"tool_id": "t1", "name": name, "args": args});
        chat.receive(&json!({"type": "tool.start", "payload": payload}));
        chat.rows[0].tool.as_ref().expect("meta").local_device
    };
    for name in ["terminal", "computer_use", "connectors__drive__upload"] {
        assert!(marked(name, json!({"device": "user"})), "{name}");
    }
    assert!(!marked("terminal", json!({"command": "ls"})));
    assert!(!marked("terminal", json!({"device": "sandbox"})));
    assert!(!marked("web_search", json!({"device": "user"})));
}
