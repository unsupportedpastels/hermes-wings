use super::*;
use crate::core::chat::ToolData;

#[path = "tests_graft_anchor.rs"]
mod anchor;

fn wire_msg(id: u64, role: &str, content: &str, extra: Value) -> Value {
    let mut obj = json!({
        "id": id,
        "role": role,
        "content": content,
        "timestamp": 1_000 + id,
    });
    if let (Some(dst), Some(src)) = (obj.as_object_mut(), extra.as_object()) {
        for (k, v) in src {
            dst.insert(k.clone(), v.clone());
        }
    }
    obj
}

fn wire_call(id: u64, call_id: &str, reasoning: &str) -> Value {
    wire_msg(
        id,
        "assistant",
        "",
        json!({
            "reasoning": reasoning,
            "tool_calls": [{
                "id": call_id,
                "type": "function",
                "function": {"name": "terminal", "arguments": "{\"cmd\":\"pwd\"}"}
            }]
        }),
    )
}

fn wire_result(id: u64, call_id: &str) -> Value {
    wire_msg(
        id,
        "tool",
        "ok",
        json!({"tool_call_id": call_id, "tool_name": "terminal"}),
    )
}

fn compaction_head_and_tail() -> (Vec<Value>, Vec<Value>) {
    let head = vec![
        wire_call(10, "c1", "checking"),
        wire_result(11, "c1"),
        wire_msg(12, "assistant", "archived reply", json!({})),
        wire_msg(13, "user", "archived question", json!({})),
        wire_msg(14, "assistant", "archived answer", json!({})),
    ];
    let tail = vec![
        wire_msg(15, "user", "older question", json!({})),
        wire_call(16, "c2", "checking"),
        wire_result(17, "c2"),
        wire_msg(18, "assistant", "older reply", json!({})),
        wire_msg(19, "user", "newest question", json!({})),
        wire_msg(20, "assistant", "newest reply", json!({})),
    ];
    (head, tail)
}

fn compaction_page_wire(head: &[Value], tail: &[Value]) -> Vec<Value> {
    let summary = wire_msg(
        21,
        "user",
        "summary of earlier turns",
        json!({"display_kind": "hidden", "timestamp": 1_014}),
    );
    let mut page: Vec<Value> = head[1..].to_vec();
    page.push(summary);
    for (idx, msg) in tail.iter().enumerate() {
        let mut copy = msg.clone();
        copy["id"] = json!(22 + idx as u64);
        page.push(copy);
    }
    page
}

pub(super) fn durable_row(id: Option<u64>, role: &'static str, text: &str) -> Row {
    let mut r = Row::test(role, text);
    r.durable = id;
    r.durable_id = id;
    r
}

pub(super) fn tool_row(id: Option<u64>, call_id: &str, text: &str, paired: bool) -> Row {
    let mut r = durable_row(id, "tool", text);
    r.tool_name = "terminal".into();
    r.paired = paired;
    if id.is_some() {
        r.call = Some(("s".into(), call_id.into()));
        r.history_tool = id;
    }
    r.tool = Some(ToolData {
        name: "terminal".into(),
        tool_call_id: call_id.into(),
        ..ToolData::default()
    });
    r
}

pub(super) fn make_page(
    rows: Vec<Row>,
    ids: impl IntoIterator<Item = u64>,
    cursor: Option<&str>,
) -> Page {
    Page {
        rows,
        ids: ids.into_iter().collect(),
        cursor: cursor.map(str::to_owned),
        ..Default::default()
    }
}

fn resume_omitted(
    c: &mut Client,
    rx: &mut tokio::sync::mpsc::UnboundedReceiver<Command>,
    sid: &str,
    count: u64,
) {
    let (id, _) = tests::next_resume(rx);
    c.event(Event::Result {
        id,
        result: Ok(json!({
            "session_id": sid,
            "stored_session_id": sid,
            "messages": [],
            "messages_omitted": true,
            "message_count": count,
            "running": false
        })),
    });
}

fn fetch_page_via_http(sid: &str, messages: &[Value], cursor: Option<&str>) -> Page {
    let (mut c, _rx) = tests::online_client("default");
    let body = tests::rest_page(sid, "default", Value::Array(messages.to_vec()), cursor);
    let server = tests::spawn_history(&mut c, vec![(200, body.to_string())]);
    let conn = c.connection.as_ref().unwrap().clone();
    let page = http::fetch(&conn, sid, &[sid.into()], &Kind::Tail, Vec::new()).unwrap();
    server.join().unwrap();
    page
}

#[test]
fn compaction_graft_rest_after_rest_drops_superseded_and_keeps_paired_head() {
    let sid = "s-compact-rest";
    let (head, tail) = compaction_head_and_tail();
    let initial: Vec<Value> = head.iter().chain(&tail).cloned().collect();
    let refreshed = compaction_page_wire(&head, &tail);
    let (mut c, mut rx) = tests::online_client("default");
    let server = tests::spawn_history(
        &mut c,
        vec![
            (
                200,
                tests::rest_page(sid, "default", Value::Array(initial), Some("cur-head"))
                    .to_string(),
            ),
            (
                200,
                tests::rest_page(sid, "default", Value::Array(refreshed), Some("cur-new"))
                    .to_string(),
            ),
        ],
    );
    c.open_session_in_place(sid);
    resume_omitted(&mut c, &mut rx, sid, 11);
    tests::pump_history(&mut c);
    let t11_before = c.rows().iter().find(|r| r.durable == Some(11)).unwrap();
    let t11_key = t11_before.key;
    assert!(t11_before.paired);
    assert!(t11_before.text.contains("pwd"));

    c.refresh_chat();
    resume_omitted(&mut c, &mut rx, sid, 11);
    tests::pump_history(&mut c);
    server.join().unwrap();

    let rows = c.rows();
    let texts: Vec<&str> = rows
        .iter()
        .filter(|r| matches!(r.role, "user" | "assistant"))
        .map(|r| r.text.trim())
        .collect();
    for expected in [
        "archived answer",
        "older question",
        "older reply",
        "newest question",
        "newest reply",
    ] {
        assert_eq!(
            texts.iter().filter(|&&t| t == expected).count(),
            1,
            "row count mismatch for {expected}: {texts:?}"
        );
    }
    assert_eq!(
        &texts[texts.len() - 4..],
        [
            "older question",
            "older reply",
            "newest question",
            "newest reply"
        ]
    );
    assert!(
        rows.iter()
            .all(|r| r.durable.is_none_or(|id| !(15..=20).contains(&id)))
    );
    assert!(
        rows.iter()
            .any(|r| r.durable == Some(10) && r.role == "reasoning")
    );
    let t11_after = rows.iter().find(|r| r.durable == Some(11)).unwrap();
    assert_eq!(t11_after.key, t11_key);
    assert!(t11_after.paired);
    assert!(t11_after.text.contains("pwd"));
    for gone in 15..=20 {
        assert!(!c.history.ids.contains(&gone));
    }
    assert!(c.history.ids.contains(&21));
    assert_eq!(c.history.cursor.as_deref(), Some("cur-head"));
}

#[test]
fn compaction_graft_snapshot_seeded_and_mid_turn_live_drops_superseded() {
    let sid = "s-compact-snap";
    let (head, tail) = compaction_head_and_tail();
    let all: Vec<Value> = head.iter().chain(&tail).cloned().collect();
    let refreshed = compaction_page_wire(&head, &tail);
    let page = fetch_page_via_http(sid, &refreshed, Some("cur-page"));

    // Snapshot-seeded window lacks durable IDs on tool and reasoning rows.
    let mut tab = Tab::new(1);
    tab.chat = Chat::snapshot(&json!({"session_id": sid, "running": false, "messages": all}));
    tab.chat.rows[1].paired = true;
    tab.chat.rows[1].text = "terminal\n{\"cmd\":\"pwd\"}\n\nok".into();
    let t11_key = tab.chat.rows[1].key;
    assert_eq!(tab.chat.rows[1].durable, None);
    tab.history.prefix = tab.chat.rows.len();
    tab.history.cursor = Some("cur-snap".into());
    tab.apply_page(&Kind::Tail, page).unwrap();

    assert_eq!(tab.chat.rows[0].role, "reasoning");
    assert_eq!(tab.chat.rows[0].text, "checking");
    assert_eq!(tab.chat.rows[1].key, t11_key);
    assert_eq!(tab.chat.rows[1].durable, Some(11));
    assert!(tab.chat.rows[1].paired);
    assert!(
        tab.chat
            .rows
            .iter()
            .all(|r| r.durable.is_none_or(|id| !(15..=20).contains(&id)))
    );
    let t24 = tab
        .chat
        .rows
        .iter()
        .find(|r| r.role == "tool" && merge::row_tool_call_id(r) == Some("c2"))
        .unwrap();
    assert_eq!(t24.durable, Some(24));
    assert_eq!(tab.history.cursor.as_deref(), Some("cur-snap"));

    // Mid-turn live compaction with joined_user present: superseded 16..=18 drop,
    // while unpersisted live rows and rows newer than page_newest (26) stay.
    let mut live_tab = Tab::new(2);
    live_tab.chat.busy = true;
    live_tab.chat.rows = vec![
        durable_row(Some(10), "reasoning", "checking"),
        tool_row(Some(11), "c1", "terminal\n\nok", true),
        durable_row(Some(14), "assistant", "archived answer"),
        durable_row(Some(15), "user", "older question"),
        durable_row(Some(16), "reasoning", "superseded thought"),
        tool_row(Some(17), "c2", "superseded tool", true),
        durable_row(Some(18), "assistant", "older reply"),
        tool_row(None, "c3", "in-flight tool", false),
        durable_row(Some(26), "assistant", "post-page reply"),
    ];
    live_tab.chat.active_user = Some(3);
    live_tab.history.prefix = 3;
    let mid_page = make_page(
        vec![
            tool_row(Some(11), "c1", "terminal\n\nok", false),
            durable_row(Some(14), "assistant", "archived answer"),
            durable_row(Some(22), "user", "older question"),
            durable_row(Some(23), "reasoning", "copied thought"),
            tool_row(Some(24), "c2", "copied tool", true),
            durable_row(Some(25), "assistant", "older reply"),
        ],
        [11, 14, 21, 22, 23, 24, 25],
        None,
    );
    live_tab.apply_page(&Kind::Tail, mid_page).unwrap();
    let durables: Vec<Option<u64>> = live_tab.chat.rows.iter().map(|r| r.durable).collect();
    assert_eq!(
        durables,
        vec![
            Some(10),
            Some(11),
            Some(14),
            Some(22),
            Some(23),
            Some(24),
            Some(25),
            None,
            Some(26)
        ]
    );
    assert_eq!(merge::row_tool_call_id(&live_tab.chat.rows[7]), Some("c3"));

    // Mid-turn live compaction when joined_user is None (page ends on a later user/assistant).
    let mut unjoined = Tab::new(3);
    unjoined.chat.busy = true;
    unjoined.chat.rows = vec![
        durable_row(Some(11), "assistant", "archived"),
        durable_row(Some(14), "assistant", "archived answer"),
        durable_row(Some(15), "user", "older question"),
        durable_row(Some(18), "assistant", "older reply"),
        tool_row(None, "c4", "live tool", false),
    ];
    unjoined.chat.active_user = Some(2);
    unjoined.history.prefix = 2;
    let later_page = make_page(
        vec![
            durable_row(Some(11), "assistant", "archived"),
            durable_row(Some(14), "assistant", "archived answer"),
            durable_row(Some(26), "user", "newest question"),
            durable_row(Some(27), "assistant", "newest reply"),
        ],
        [11, 14, 21, 26, 27],
        None,
    );
    unjoined.apply_page(&Kind::Tail, later_page).unwrap();
    let kept: Vec<Option<u64>> = unjoined.chat.rows.iter().map(|r| r.durable).collect();
    assert_eq!(kept, vec![Some(11), Some(14), Some(26), Some(27), None]);
    assert!(unjoined.history.refresh_on_settle);
}

#[test]
fn no_shared_raw_stored_rows_drops_nothing_from_superseded_guard() {
    let mut tab = Tab::new(1);
    let mut live_t = tool_row(None, "c1", "terminal\n{\"cmd\":\"ls\"}\n\nok", true);
    live_t.tool.as_mut().unwrap().duration_ms = Some(42);
    let live_key = live_t.key;
    tab.chat.rows = vec![
        durable_row(Some(5), "user", "earlier"),
        durable_row(Some(8), "reasoning", "prior thought"),
        live_t,
    ];
    tab.history.prefix = 3;
    tab.history.cursor = Some("cur-keep".into());

    let page = make_page(
        vec![
            tool_row(Some(11), "c1", "terminal\n\nok", false),
            durable_row(Some(12), "assistant", "done"),
        ],
        [11, 12],
        None,
    );
    assert_eq!(graft::superseded_span(&tab.chat.rows, &page.ids), None);
    tab.apply_page(&Kind::Tail, page).unwrap();

    let durables: Vec<Option<u64>> = tab.chat.rows.iter().map(|r| r.durable).collect();
    assert_eq!(durables, vec![Some(5), Some(8), Some(11), Some(12)]);
    assert_eq!(tab.chat.rows[2].key, live_key);
    assert!(tab.chat.rows[2].paired);
    assert_eq!(tab.chat.rows[2].call, Some(("s".into(), "c1".into())));
    assert_eq!(tab.history.cursor.as_deref(), Some("cur-keep"));

    // Mid-turn live row 9 is never dropped when zero raw stored rows are shared.
    let mut live_tab = Tab::new(2);
    live_tab.chat.busy = true;
    live_tab.chat.rows = vec![
        tool_row(None, "c1", "terminal\n\nok", false),
        durable_row(Some(9), "assistant", "must stay"),
    ];
    live_tab.history.prefix = 1;
    let disjoint = make_page(
        vec![
            durable_row(Some(10), "user", "go"),
            tool_row(Some(11), "c1", "terminal\n\nok", true),
        ],
        [10, 11],
        None,
    );
    live_tab.apply_page(&Kind::Tail, disjoint).unwrap();
    assert!(live_tab.chat.rows.iter().any(|r| r.durable == Some(9)));
}

#[test]
fn silent_tool_turn_cut_by_page_boundary_draws_once_rest_and_snapshot() {
    let sid = "s-silent";
    let rows = vec![
        wire_msg(1, "user", "old prompt", json!({})),
        wire_call(2, "quiet-1", "checking quiet-1"),
        wire_result(3, "quiet-1"),
        wire_call(4, "quiet-2", "checking quiet-2"),
        wire_result(5, "quiet-2"),
        wire_msg(6, "assistant", "old answer", json!({})),
        wire_msg(7, "user", "next prompt", json!({})),
        wire_msg(8, "assistant", "next answer", json!({})),
    ];
    let full_rest = fetch_page_via_http(sid, &rows, None);
    let expected_sig: Vec<(&'static str, String)> = full_rest
        .rows
        .iter()
        .map(|r| (r.role, r.text.trim().to_owned()))
        .collect();

    for snapshot_seeded in [false, true] {
        for start in [2usize, 3, 4] {
            let mut tab = Tab::new(1);
            if snapshot_seeded {
                tab.chat =
                    Chat::snapshot(&json!({"session_id": sid, "running": false, "messages": rows}));
                assert_eq!(tab.chat.rows[2].durable, None);
                assert_eq!(tab.chat.rows[3].durable, None);
            } else {
                let seed = fetch_page_via_http(sid, &rows, Some("cur-0"));
                tab.history.ids = seed.ids;
                tab.chat.rows = seed.rows;
            }
            tab.history.prefix = tab.chat.rows.len();
            let page = fetch_page_via_http(sid, &rows[start..], None);
            tab.apply_page(&Kind::Tail, page).unwrap();

            let answer_count = tab
                .chat
                .rows
                .iter()
                .filter(|r| r.role == "assistant" && r.text.trim() == "old answer")
                .count();
            let tool_count = tab.chat.rows.iter().filter(|r| r.role == "tool").count();
            let r2_count = tab
                .chat
                .rows
                .iter()
                .filter(|r| r.role == "reasoning" && r.text.trim() == "checking quiet-2")
                .count();
            assert_eq!(answer_count, 1, "snap={snapshot_seeded} start={start}");
            assert_eq!(tool_count, 2, "snap={snapshot_seeded} start={start}");
            assert_eq!(r2_count, 1, "snap={snapshot_seeded} start={start}");
            let got_roles: Vec<&str> = tab.chat.rows.iter().map(|r| r.role).collect();
            let want_roles: Vec<&str> = expected_sig.iter().map(|(role, _)| *role).collect();
            assert_eq!(
                got_roles, want_roles,
                "snap={snapshot_seeded} start={start}"
            );
            if snapshot_seeded && start == 3 {
                assert_eq!(tab.chat.rows[3].durable, Some(4));
            }
        }
    }
}

#[test]
fn absorbed_row_in_prior_tool_turn_span_requires_same_role_and_shared_row() {
    let base_prior = || {
        vec![
            durable_row(Some(1), "user", "u1"),
            durable_row(Some(2), "assistant", "start"),
            durable_row(Some(6), "assistant", "end"),
            durable_row(Some(7), "user", "u7"),
            durable_row(Some(8), "assistant", "a8"),
        ]
    };

    // Same role + inside (2, 6) + unlisted + shares row 6 in same non-user run -> dropped.
    let mut t1 = Tab::new(1);
    t1.chat.rows = base_prior();
    t1.history.prefix = 5;
    t1.apply_page(
        &Kind::Tail,
        make_page(
            vec![
                durable_row(Some(4), "assistant", "partial"),
                durable_row(Some(6), "assistant", "end"),
                durable_row(Some(7), "user", "u7"),
                durable_row(Some(8), "assistant", "a8"),
            ],
            [4, 6, 7, 8],
            None,
        ),
    )
    .unwrap();
    let ids1: Vec<_> = t1.chat.rows.iter().filter_map(|r| r.durable).collect();
    assert_eq!(ids1, vec![1, 2, 6, 7, 8]);

    // Different role ("tool" absent from span roles) -> retained.
    let mut t2 = Tab::new(2);
    t2.chat.rows = base_prior();
    t2.history.prefix = 5;
    t2.apply_page(
        &Kind::Tail,
        make_page(
            vec![
                tool_row(Some(4), "c-new", "tool", true),
                durable_row(Some(6), "assistant", "end"),
            ],
            [4, 6],
            None,
        ),
    )
    .unwrap();
    let ids2: Vec<_> = t2.chat.rows.iter().filter_map(|r| r.durable).collect();
    assert_eq!(ids2, vec![1, 2, 4, 6]);

    // Separate non-user run (no shared row with span) -> retained.
    let mut t3 = Tab::new(3);
    t3.chat.rows = base_prior();
    t3.history.prefix = 5;
    t3.apply_page(
        &Kind::Tail,
        make_page(
            vec![
                durable_row(Some(4), "assistant", "other-turn"),
                durable_row(Some(7), "user", "u7"),
                durable_row(Some(8), "assistant", "a8"),
            ],
            [4, 7, 8],
            None,
        ),
    )
    .unwrap();
    let ids3: Vec<_> = t3.chat.rows.iter().filter_map(|r| r.durable).collect();
    assert_eq!(ids3, vec![1, 2, 6, 4, 7, 8]);

    // Tool-role span absorbs unlisted tool row in the same run sharing row 6.
    let mut t4 = Tab::new(4);
    t4.chat.rows = vec![
        durable_row(Some(1), "user", "u1"),
        tool_row(Some(2), "c1", "t1", true),
        durable_row(Some(6), "assistant", "end"),
    ];
    t4.history.prefix = 3;
    t4.apply_page(
        &Kind::Tail,
        make_page(
            vec![
                tool_row(Some(4), "c-mid", "mid", false),
                durable_row(Some(6), "assistant", "end"),
            ],
            [4, 6],
            None,
        ),
    )
    .unwrap();
    let ids4: Vec<_> = t4.chat.rows.iter().filter_map(|r| r.durable).collect();
    assert_eq!(ids4, vec![1, 2, 6]);
}

#[test]
fn idempotent_remerge_preserves_rows_keys_ids_and_cursor() {
    let sid = "s-idem";
    let (head, tail) = compaction_head_and_tail();
    let all: Vec<Value> = head.iter().chain(&tail).cloned().collect();
    let refreshed = compaction_page_wire(&head, &tail);
    let page1 = fetch_page_via_http(sid, &refreshed, Some("cur-p"));
    let page2 = Page {
        rows: page1.rows.clone(),
        ids: page1.ids.clone(),
        cursor: page1.cursor.clone(),
        ..Default::default()
    };

    let mut tab = Tab::new(1);
    tab.chat = Chat::snapshot(&json!({"session_id": sid, "running": false, "messages": all}));
    tab.history.prefix = tab.chat.rows.len();
    tab.history.cursor = Some("cur-orig".into());
    tab.apply_page(&Kind::Tail, page1).unwrap();

    let snap = |t: &Tab| -> Vec<_> {
        t.chat
            .rows
            .iter()
            .map(|r| (r.role, r.durable, r.text.clone(), r.key, r.paired))
            .collect()
    };
    let first = snap(&tab);
    let first_ids = tab.history.ids.clone();
    let first_cursor = tab.history.cursor.clone();

    tab.history.prefix = tab.chat.rows.len();
    tab.apply_page(&Kind::Tail, page2).unwrap();
    assert_eq!(snap(&tab), first);
    assert_eq!(tab.history.ids, first_ids);
    assert_eq!(tab.history.cursor, first_cursor);

    // Boundary checks on SupersededSpan open-interval semantics.
    let prior = vec![durable_row(Some(10), "user", "x")];
    assert_eq!(graft::superseded_span(&prior, &HashSet::new()), None);
    assert_eq!(graft::superseded_span(&prior, &HashSet::from([10])), None);
    assert_eq!(
        graft::superseded_span(&prior, &HashSet::from([10, 11])),
        None
    );
    assert_eq!(
        graft::superseded_span(&prior, &HashSet::from([10, 12])),
        Some(graft::SupersededSpan {
            newest_shared: 10,
            page_newest: 12,
        })
    );
    let max_prior = vec![durable_row(Some(u64::MAX), "user", "m")];
    assert_eq!(
        graft::superseded_span(&max_prior, &HashSet::from([u64::MAX])),
        None
    );
}

#[test]
fn reused_tool_call_id_across_turns_respects_durable_bracket() {
    let mut tab = Tab::new(1);
    tab.chat.rows = vec![
        durable_row(Some(1), "user", "u1"),
        tool_row(None, "c1", "turn1", true),
        durable_row(Some(3), "assistant", "a3"),
        durable_row(Some(4), "user", "u4"),
        tool_row(None, "c1", "turn2", true),
        durable_row(Some(6), "assistant", "a6"),
    ];
    tab.history.prefix = 6;
    tab.apply_page(
        &Kind::Tail,
        make_page(
            vec![
                tool_row(Some(5), "c1", "turn2-rest", false),
                durable_row(Some(6), "assistant", "a6"),
                durable_row(Some(7), "user", "u7"),
            ],
            [5, 6, 7],
            None,
        ),
    )
    .unwrap();
    let texts: Vec<&str> = tab.chat.rows.iter().map(|r| r.text.as_str()).collect();
    assert_eq!(texts, vec!["u1", "turn1", "a3", "u4", "turn2", "a6", "u7"]);
    assert_eq!(tab.chat.rows[4].durable, Some(5));

    // Disjoint compaction copy outside durable bracket does not falsely anchor onto row 15..18.
    let mut comp = Tab::new(2);
    comp.chat.rows = vec![
        durable_row(Some(15), "user", "old"),
        tool_row(None, "c1", "old-tool", false),
        durable_row(Some(18), "assistant", "old-reply"),
    ];
    comp.history.prefix = 3;
    comp.apply_page(
        &Kind::Tail,
        make_page(
            vec![
                tool_row(Some(24), "c1", "copy-tool", true),
                durable_row(Some(25), "assistant", "copy-reply"),
            ],
            [24, 25],
            None,
        ),
    )
    .unwrap();
    let durables: Vec<_> = comp.chat.rows.iter().filter_map(|r| r.durable).collect();
    assert_eq!(durables, vec![24, 25]);
}

#[test]
fn empty_malformed_segments_ordering_stability_and_window_cap() {
    // Empty prior accepts incoming page cleanly; empty expected tail is rejected.
    let mut tab = Tab::new(1);
    tab.apply_page(
        &Kind::Tail,
        make_page(vec![durable_row(Some(1), "user", "hi")], [1], None),
    )
    .unwrap();
    assert_eq!(tab.chat.rows.len(), 1);
    tab.history.prefix = 1;
    tab.history.expected = true;
    assert_eq!(
        tab.apply_page(&Kind::Tail, make_page(Vec::new(), [], None)),
        Err("History has not arrived yet")
    );
    assert_eq!(tab.chat.rows.len(), 1);

    // Hidden-only page (empty rows, non-empty ids) succeeds without panic.
    tab.history.prefix = 1;
    tab.apply_page(&Kind::Tail, make_page(Vec::new(), [2], None))
        .unwrap();
    assert!(tab.chat.rows.is_empty());

    // Malformed durable id 0 and empty page.ids do not trigger panics or false drops.
    let mut mal = Tab::new(2);
    let mut bad_zero = durable_row(Some(0), "user", "zero");
    bad_zero.durable_id = Some(0);
    mal.chat.rows = vec![
        bad_zero,
        durable_row(Some(1), "user", "u1"),
        durable_row(Some(2), "assistant", "a2"),
        durable_row(Some(3), "user", "u3"),
    ];
    mal.history.prefix = 4;
    mal.apply_page(
        &Kind::Tail,
        make_page(
            vec![
                durable_row(Some(3), "user", "u3"),
                durable_row(Some(1), "user", "dup-u1"),
                durable_row(Some(4), "assistant", "a4"),
            ],
            [0],
            None,
        ),
    )
    .unwrap();
    let texts: Vec<&str> = mal.chat.rows.iter().map(|r| r.text.as_str()).collect();
    assert_eq!(texts, vec!["zero", "u1", "a2", "u3", "a4"]);

    // Non-monotonic prior drops superseded row 15 from prefix and clears cursor when emptied.
    let mut nm = Tab::new(3);
    nm.chat.rows = vec![
        durable_row(Some(15), "user", "superseded"),
        durable_row(Some(10), "user", "shared"),
    ];
    nm.history.prefix = 2;
    nm.history.cursor = Some("stale-cur".into());
    nm.apply_page(
        &Kind::Tail,
        make_page(
            vec![
                durable_row(Some(10), "user", "shared"),
                durable_row(Some(22), "assistant", "new"),
            ],
            [10, 22],
            Some("fresh-cur"),
        ),
    )
    .unwrap();
    let nm_ids: Vec<_> = nm.chat.rows.iter().filter_map(|r| r.durable).collect();
    assert_eq!(nm_ids, vec![10, 22]);
    assert_eq!(nm.history.cursor.as_deref(), Some("fresh-cur"));

    // Empty-id call tuple falls through to ToolData.tool_call_id.
    let mut empty_call = tool_row(Some(9), "fallback-id", "ok", false);
    empty_call.call = Some(("s".into(), String::new()));
    assert_eq!(merge::row_tool_call_id(&empty_call), Some("fallback-id"));

    // Leading non-duplicate rows preserve stable relative order before anchor.
    let mut ord = Tab::new(4);
    ord.chat.rows = vec![
        durable_row(Some(1), "user", "u1"),
        durable_row(Some(2), "assistant", "a2"),
        durable_row(Some(10), "user", "u10"),
    ];
    ord.history.prefix = 3;
    ord.apply_page(
        &Kind::Tail,
        make_page(
            vec![
                durable_row(Some(5), "user", "u5"),
                durable_row(Some(6), "assistant", "a6"),
                durable_row(Some(10), "user", "u10"),
                durable_row(Some(11), "assistant", "a11"),
            ],
            [5, 6, 10, 11],
            None,
        ),
    )
    .unwrap();
    let ord_ids: Vec<_> = ord.chat.rows.iter().filter_map(|r| r.durable).collect();
    assert_eq!(ord_ids, vec![1, 2, 5, 6, 10, 11]);

    // Window cap rejects overflow without mutating prior rows or history cursor.
    let mut capped = Tab::new(5);
    capped.chat.rows = (1..=12_000)
        .map(|i| durable_row(Some(i), "assistant", "x"))
        .collect();
    capped.history.prefix = 12_000;
    capped.history.cursor = Some("keep-cur".into());
    capped.history.edge.insert(1);
    let err = capped.apply_page(
        &Kind::Tail,
        make_page(
            vec![
                durable_row(Some(12_000), "assistant", "x"),
                durable_row(Some(12_001), "assistant", "overflow"),
            ],
            [12_000, 12_001],
            Some("drop-cur"),
        ),
    );
    assert_eq!(err, Err("History window full"));
    assert_eq!(capped.chat.rows.len(), 12_000);
    assert_eq!(capped.history.cursor.as_deref(), Some("keep-cur"));
    assert!(capped.history.edge.contains(&1));
}
