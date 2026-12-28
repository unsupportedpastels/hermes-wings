use super::tests_graft::{durable_row, make_page, tool_row};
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
fn row12_cutoff_refresh_preserves_order_and_earlier_tool_calls() {
    // Overlapping tail starting mid-turn keeps earlier tool calls and prior cursor.
    let mid = apply_tail(
        vec![
            durable_row(Some(1), "user", "q1"),
            tool_row(Some(2), "c1", "first-tool", true),
            tool_row(Some(3), "c2", "second-tool", true),
            durable_row(Some(4), "assistant", "a1"),
        ],
        Some("cur-older"),
        make_page(
            vec![
                tool_row(Some(3), "c2", "second-tool", true),
                durable_row(Some(4), "assistant", "a1"),
                durable_row(Some(5), "user", "q2"),
                durable_row(Some(6), "assistant", "a2"),
            ],
            [3, 4, 5, 6],
            Some("cur-newer"),
        ),
    );
    let ids: Vec<_> = mid.chat.rows.iter().map(|r| r.durable).collect();
    assert_eq!(
        ids,
        vec![Some(1), Some(2), Some(3), Some(4), Some(5), Some(6)]
    );
    assert_eq!(mid.history.cursor.as_deref(), Some("cur-older"));

    // Compaction re-saving a prompt with a higher row_id ahead of its answer keeps transcript order
    // (never sorts by row_id).
    let resaved = apply_tail(
        vec![
            durable_row(Some(10), "user", "old"),
            durable_row(Some(11), "assistant", "old-a"),
        ],
        Some("cur-old"),
        make_page(
            vec![
                durable_row(Some(900), "user", "compacted-q"),
                durable_row(Some(300), "assistant", "compacted-a"),
            ],
            [900, 300],
            Some("cur-new"),
        ),
    );
    let order: Vec<_> = resaved
        .chat
        .rows
        .iter()
        .map(|r| (r.durable, r.text.as_str()))
        .collect();
    assert_eq!(
        order,
        vec![(Some(900), "compacted-q"), (Some(300), "compacted-a")]
    );

    // Cut-off disjoint refresh drops stale prefix rows and adopts the page's cursor.
    let disjoint = apply_tail(
        vec![
            durable_row(Some(1), "user", "ancient"),
            durable_row(None, "system", "local-note"),
            durable_row(Some(2), "assistant", "ancient-a"),
        ],
        Some("cur-ancient"),
        make_page(
            vec![
                durable_row(Some(50), "user", "fresh"),
                durable_row(Some(51), "assistant", "fresh-a"),
            ],
            [50, 51],
            Some("cur-fresh"),
        ),
    );
    let ids: Vec<_> = disjoint.chat.rows.iter().map(|r| r.durable).collect();
    assert_eq!(ids, vec![Some(50), Some(51)]);
    assert_eq!(disjoint.history.cursor.as_deref(), Some("cur-fresh"));
}

#[test]
fn row12_partial_page_keeps_sealed_tool_progress_before_answer_without_duplicating() {
    // Unstored live tool turn where the partial tail page starts at the second tool call.
    let partial = apply_tail(
        vec![
            durable_row(Some(10), "user", "q"),
            tool_row(None, "c1", "step-1", true),
            tool_row(None, "c2", "step-2", true),
        ],
        Some("cur-1"),
        make_page(
            vec![
                tool_row(Some(12), "c2", "step-2", true),
                durable_row(Some(13), "assistant", "done"),
            ],
            [12, 13],
            Some("cur-2"),
        ),
    );
    let summary: Vec<_> = partial
        .chat
        .rows
        .iter()
        .map(|r| (r.durable, r.role, r.text.as_str()))
        .collect();
    assert_eq!(
        summary,
        vec![
            (Some(10), "user", "q"),
            (None, "tool", "step-1"),
            (Some(12), "tool", "step-2"),
            (Some(13), "assistant", "done"),
        ]
    );
    assert_eq!(partial.history.cursor.as_deref(), Some("cur-1"));
}

#[test]
fn row12_reply_replaced_while_streaming_does_not_lose_or_double() {
    // Case A: joined user prompt + actively streaming assistant when REST commit beats message.complete.
    let mut tab = Tab::new(1);
    tab.chat.busy = true;
    tab.chat.rows = vec![
        durable_row(Some(1), "user", "earlier"),
        durable_row(None, "user", "now"),
        tool_row(None, "c1", "ran", true),
        durable_row(None, "assistant", "partial..."),
    ];
    tab.chat.active_user = Some(1);
    tab.chat.stream = Some(3);
    tab.history.prefix = 1;
    let page = make_page(
        vec![
            durable_row(Some(1), "user", "earlier"),
            durable_row(Some(2), "assistant", "earlier-a"),
            durable_row(Some(10), "user", "now"),
            tool_row(Some(11), "c1", "ran", true),
            durable_row(Some(12), "assistant", "final"),
        ],
        [1, 2, 10, 11, 12],
        None,
    );
    tab.apply_page(&Kind::Tail, page).unwrap();
    assert!(tab.history.wait_for_settlement);
    assert!(matches!(tab.history.pending, Some(Kind::Tail)));
    let texts: Vec<_> = tab
        .chat
        .rows
        .iter()
        .map(|r| (r.durable, r.role, r.text.as_str()))
        .collect();
    assert_eq!(
        texts,
        vec![
            (Some(1), "user", "earlier"),
            (Some(2), "assistant", "earlier-a"),
            (None, "user", "now"),
            (None, "tool", "ran"),
            (None, "assistant", "partial..."),
        ]
    );
    assert_eq!(tab.chat.stream, Some(4));

    // Case B: actively streaming reply with no matching user prompt (e.g. background-result turn
    // whose prompt is a system notice, or a page starting after the prompt).
    let mut bg = Tab::new(2);
    bg.chat.busy = true;
    let mut wake = durable_row(None, "system", "Shell Hook Wake");
    wake.display_kind = Some("internal_notification".into());
    bg.chat.rows = vec![
        durable_row(Some(1), "user", "earlier"),
        wake,
        durable_row(None, "assistant", "streaming..."),
    ];
    bg.chat.stream = Some(2);
    bg.history.prefix = 1;
    let mut stored_wake = durable_row(Some(10), "system", "Shell Hook Wake");
    stored_wake.display_kind = Some("internal_notification".into());
    let bg_page = make_page(
        vec![
            durable_row(Some(1), "user", "earlier"),
            stored_wake,
            durable_row(Some(11), "assistant", "final-bg"),
        ],
        [1, 10, 11],
        None,
    );
    bg.apply_page(&Kind::Tail, bg_page).unwrap();
    let assistants = bg
        .chat
        .rows
        .iter()
        .filter(|r| r.role == "assistant")
        .count();
    assert_eq!(
        assistants,
        1,
        "streaming background reply must not be doubled: {:?}",
        bg.chat
            .rows
            .iter()
            .map(|r| (r.durable, r.role, &r.text))
            .collect::<Vec<_>>()
    );
    assert!(bg.history.wait_for_settlement);

    // Case C: cold open while streaming a background turn does not defer an earlier completed turn.
    let mut cold = Tab::new(3);
    cold.chat.busy = true;
    let mut wake2 = durable_row(None, "system", "Shell Hook Wake");
    wake2.display_kind = Some("internal_notification".into());
    cold.chat.rows = vec![wake2, durable_row(None, "assistant", "streaming...")];
    cold.chat.stream = Some(1);
    cold.history.prefix = 0;
    let older_done = make_page(
        vec![
            durable_row(Some(1), "user", "earlier"),
            durable_row(Some(2), "assistant", "earlier-a"),
        ],
        [1, 2],
        None,
    );
    cold.apply_page(&Kind::Tail, older_done).unwrap();
    assert!(!cold.history.wait_for_settlement);
    assert_eq!(cold.chat.rows.len(), 4);
}
