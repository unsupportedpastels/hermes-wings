use super::*;

fn apply_tail(prior: Vec<Row>, prior_cursor: Option<&str>, page: Page) -> Tab {
    let mut tab = Tab::new(1);
    tab.history.prefix = prior.len();
    tab.chat.rows = prior;
    tab.history.cursor = prior_cursor.map(str::to_owned);
    tab.apply_page(&Kind::Tail, page).unwrap();
    tab
}

#[test]
fn tail_refresh_does_not_anchor_unstored_tool_past_turn_boundary() {
    // Single settled live tool turn replaced cleanly on Kind::Tail refresh.
    let single = apply_tail(
        vec![
            durable_row(None, "user", "q"),
            tool_row(None, "c1", "ok", true),
            durable_row(None, "assistant", "a"),
        ],
        Some("cur-old"),
        make_page(
            vec![
                durable_row(Some(10), "user", "q"),
                tool_row(Some(11), "c1", "ok", true),
                durable_row(Some(12), "assistant", "a"),
            ],
            [10, 11, 12],
            Some("cur-new"),
        ),
    );
    let durables: Vec<_> = single.chat.rows.iter().map(|r| r.durable).collect();
    let texts: Vec<_> = single.chat.rows.iter().map(|r| r.text.as_str()).collect();
    assert_eq!(durables, vec![Some(10), Some(11), Some(12)]);
    assert_eq!(texts, vec!["q", "ok", "a"]);
    assert_eq!(single.history.cursor.as_deref(), Some("cur-new"));

    // Multi-turn live chat does not duplicate earlier turns or the active prompt.
    let multi = apply_tail(
        vec![
            durable_row(None, "user", "q1"),
            durable_row(None, "assistant", "a1"),
            durable_row(None, "user", "q2"),
            tool_row(None, "c1", "ok", true),
            durable_row(None, "assistant", "a2"),
        ],
        None,
        make_page(
            vec![
                durable_row(Some(10), "user", "q1"),
                durable_row(Some(11), "assistant", "a1"),
                durable_row(Some(12), "user", "q2"),
                tool_row(Some(13), "c1", "ok", true),
                durable_row(Some(14), "assistant", "a2"),
            ],
            [10, 11, 12, 13, 14],
            None,
        ),
    );
    let durables: Vec<_> = multi.chat.rows.iter().map(|r| r.durable).collect();
    assert_eq!(
        durables,
        vec![Some(10), Some(11), Some(12), Some(13), Some(14)]
    );

    // Unmatched assistant row before an unstored tool also blocks tool_call_id anchoring.
    let asst = apply_tail(
        vec![
            durable_row(Some(1), "user", "q"),
            durable_row(None, "assistant", "intro"),
            tool_row(None, "c1", "ok", true),
        ],
        None,
        make_page(
            vec![
                durable_row(Some(20), "assistant", "intro"),
                tool_row(Some(21), "c1", "ok", true),
            ],
            [20, 21],
            None,
        ),
    );
    let durables: Vec<_> = asst.chat.rows.iter().map(|r| r.durable).collect();
    assert_eq!(durables, vec![Some(20), Some(21)]);

    // Unmatched user followed by reasoning still blocks tool_call_id anchoring.
    let user_then_reason = apply_tail(
        vec![
            durable_row(None, "user", "q"),
            durable_row(None, "reasoning", "think"),
            tool_row(None, "c1", "ok", true),
        ],
        None,
        make_page(
            vec![
                durable_row(Some(10), "user", "q"),
                durable_row(Some(11), "reasoning", "think"),
                tool_row(Some(12), "c1", "ok", true),
            ],
            [10, 11, 12],
            None,
        ),
    );
    let durables: Vec<_> = user_then_reason
        .chat
        .rows
        .iter()
        .map(|r| r.durable)
        .collect();
    assert_eq!(durables, vec![Some(10), Some(11), Some(12)]);

    // Leading reasoning without a user/assistant boundary still anchors the cut tool turn,
    // and a later durable (id, role) match after an unmatched user still anchors.
    let cut = apply_tail(
        vec![
            durable_row(Some(5), "user", "q"),
            durable_row(None, "reasoning", "think"),
            tool_row(None, "c1", "full", true),
        ],
        Some("cur-keep"),
        make_page(
            vec![
                durable_row(Some(10), "reasoning", "think"),
                tool_row(Some(11), "c1", "rest", false),
            ],
            [10, 11],
            None,
        ),
    );
    let durables: Vec<_> = cut.chat.rows.iter().map(|r| r.durable).collect();
    assert_eq!(durables, vec![Some(5), Some(10), Some(11)]);
    assert!(cut.chat.rows[2].paired);
    assert_eq!(cut.chat.rows[2].text, "full");
    assert_eq!(cut.history.cursor.as_deref(), Some("cur-keep"));

    let later_durable = apply_tail(
        vec![
            durable_row(Some(5), "user", "q"),
            durable_row(Some(20), "user", "anchor"),
        ],
        None,
        make_page(
            vec![
                durable_row(Some(15), "user", "mid"),
                durable_row(Some(20), "user", "anchor"),
                durable_row(Some(21), "assistant", "reply"),
            ],
            [15, 20, 21],
            None,
        ),
    );
    let durables: Vec<_> = later_durable.chat.rows.iter().map(|r| r.durable).collect();
    assert_eq!(durables, vec![Some(5), Some(15), Some(20), Some(21)]);
}

#[test]
fn disjoint_compaction_and_reused_tool_call_id_do_not_cross_user_boundary() {
    // Disjoint compaction after a snapshot-seeded turn ending on an unstored tool.
    let compacted = apply_tail(
        vec![
            durable_row(Some(15), "user", "q"),
            tool_row(None, "c1", "old-out", true),
        ],
        Some("cur-snap"),
        make_page(
            vec![
                durable_row(Some(22), "user", "q"),
                tool_row(Some(24), "c1", "copied-out", true),
            ],
            [22, 24],
            Some("cur-compact"),
        ),
    );
    let durables: Vec<_> = compacted.chat.rows.iter().map(|r| r.durable).collect();
    let texts: Vec<_> = compacted
        .chat
        .rows
        .iter()
        .map(|r| r.text.as_str())
        .collect();
    assert_eq!(durables, vec![Some(22), Some(24)]);
    assert_eq!(texts, vec!["q", "copied-out"]);
    assert_eq!(compacted.history.cursor.as_deref(), Some("cur-compact"));

    // Provider-reused tool_call_id on a disjoint turn does not splice or overwrite preview text.
    let mut new_tool = tool_row(Some(101), "c1", "new-truncated", true);
    new_tool.preview = Some(0);
    let reused = apply_tail(
        vec![
            durable_row(Some(15), "user", "q1"),
            tool_row(None, "c1", "old-full-output", true),
        ],
        None,
        make_page(
            vec![durable_row(Some(100), "user", "q2"), new_tool],
            [100, 101],
            None,
        ),
    );
    let durables: Vec<_> = reused.chat.rows.iter().map(|r| r.durable).collect();
    assert_eq!(durables, vec![Some(100), Some(101)]);
    assert_eq!(reused.chat.rows[1].text, "new-truncated");
    assert_eq!(reused.chat.rows[1].preview, Some(0));

    // Malformed Some(0) durable IDs on a prior matched tool are replaced by the incoming ID.
    let old_zero = tool_row(Some(0), "c1", "full-local", true);
    let mut incoming = tool_row(Some(16), "c1", "trunc", false);
    incoming.preview = Some(0);
    let zero_fixed = apply_tail(
        vec![durable_row(Some(15), "user", "q"), old_zero],
        None,
        make_page(
            vec![durable_row(Some(15), "user", "q"), incoming],
            [15, 16],
            None,
        ),
    );
    assert_eq!(zero_fixed.chat.rows[1].durable, Some(16));
    assert_eq!(zero_fixed.chat.rows[1].durable_id, Some(16));
    assert_eq!(zero_fixed.chat.rows[1].text, "full-local");
}

#[test]
fn non_monotonic_leading_durable_row_does_not_anchor_onto_older_prior() {
    // A newer durable row before an older matching row replaces the window rather
    // than retaining stale earlier rows ahead of it.
    let replaced = apply_tail(
        vec![
            durable_row(Some(3001), "user", "old-1"),
            durable_row(Some(3002), "assistant", "old-2"),
            durable_row(Some(3006), "assistant", "tail"),
        ],
        Some("cur-old"),
        make_page(
            vec![
                durable_row(
                    Some(950_001),
                    "assistant",
                    "[Summary of 2 earlier message(s)]",
                ),
                durable_row(Some(3006), "assistant", "tail"),
            ],
            [950_001, 3006],
            Some("cur-new"),
        ),
    );
    let durables: Vec<_> = replaced.chat.rows.iter().map(|r| r.durable).collect();
    assert_eq!(durables, vec![Some(950_001), Some(3006)]);
    assert_eq!(replaced.history.cursor.as_deref(), Some("cur-new"));

    // Non-monotonic leading durable rows also block unstored-tool anchoring.
    let tool_replaced = apply_tail(
        vec![
            durable_row(Some(5), "user", "q"),
            tool_row(None, "c1", "old-tool", true),
        ],
        Some("cur-old"),
        make_page(
            vec![
                tool_row(Some(20), "c-new", "new-tool", true),
                tool_row(Some(10), "c1", "older-id-tool", true),
            ],
            [20, 10],
            None,
        ),
    );
    let tool_durables: Vec<_> = tool_replaced.chat.rows.iter().map(|r| r.durable).collect();
    assert_eq!(tool_durables, vec![Some(20), Some(10)]);
    assert_eq!(tool_replaced.history.cursor, None);

    // Equal durable IDs emitted from the same message (reasoning + assistant) still anchor.
    let same_id = apply_tail(
        vec![
            durable_row(Some(5), "user", "q"),
            durable_row(Some(10), "assistant", "a"),
        ],
        Some("cur-keep"),
        make_page(
            vec![
                durable_row(Some(10), "reasoning", "think"),
                durable_row(Some(10), "assistant", "a"),
            ],
            [10],
            None,
        ),
    );
    let same_roles: Vec<_> = same_id
        .chat
        .rows
        .iter()
        .map(|r| (r.durable, r.role))
        .collect();
    assert_eq!(
        same_roles,
        vec![
            (Some(5), "user"),
            (Some(10), "reasoning"),
            (Some(10), "assistant"),
        ]
    );
    assert_eq!(same_id.history.cursor.as_deref(), Some("cur-keep"));
}
