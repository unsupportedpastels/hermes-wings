use super::*;
use serde_json::json;

#[test]
fn extracts_cued_files_and_deduplicated_links() {
    let msgs = vec![
        json!({"role": "user", "content": "Read /srv/workspaces/ignored.json https://example.test/x"}),
        json!({
            "role": "assistant",
            "content": "Inspected /srv/workspaces/not-created.json.\n- Saved /srv/workspaces/out/report.json\n- Saved /srv/workspaces/out/shot.png\n- [design](https://docs.example.test/notes/design-doc)\nDup https://docs.example.test/notes/design-doc.",
            "timestamp": 1_797_552_000
        }),
    ];
    let s = extract_chat_items("chat-1", &msgs);
    assert_eq!((s.file_count, s.web_count, s.total()), (2, 1, 3));
    assert!(s.show_filter_pills());
    let badges: Vec<&str> = s.items.iter().map(|i| i.badge.as_str()).collect();
    // `28e866ada7` `use-chat-items.ts:64-65` & `overview-pane.tsx:507-522`: files precede links.
    assert_eq!(badges, vec!["JSON", "PNG", "LINK"]);

    let j = |t: i64, c: &str| json!({"role": "assistant", "timestamp": t, "content": c});
    let ord = [
        j(100, "Saved /srv/a.json and Saved /srv/b.json"),
        j(200, "https://e.test/l1 https://e.test/l2"),
        j(300, "https://e.test/l3 https://e.test/l4"),
        j(150, "Saved /srv/c.png"),
        j(-5, "https://e.test/n"),
        json!({"role": "assistant", "timestamp": "x", "content": "https://e.test/b"}),
    ];
    let got = extract_chat_items("o", &ord).items;
    let lbls: Vec<_> = got.iter().map(|i| i.label.as_str()).collect();
    assert_eq!(lbls.join(","), "c.png,a.json,b.json,l3,l4,l1,l2,n,b");
}

#[test]
fn filter_pills_and_overview_gates() {
    assert!(!extract_chat_items("c0", &[]).show_filter_pills());
    let msg = json!({"role": "assistant", "content": "[sample-design-note](https://docs.example.test/notes/sample-design-note)"});
    let one = extract_chat_items("c1", &[msg]);
    let item = &one.items[0];
    assert_eq!(
        (one.total(), item.label.as_str(), item.badge.as_str()),
        (1, "sample-design-note", "LINK")
    );
    assert!(!one.show_filter_pills());
    use ScreenTone::{Live, Off, Unavailable, Unknown, Unsupported};
    for (loaded, tone, want) in [
        (false, Some(Live), false),
        (true, None, false),
        (true, Some(Unknown), false),
        (true, Some(Unsupported), false),
        (true, Some(Unavailable), false),
        (true, Some(Off), true),
    ] {
        assert_eq!(overview_screen_visible(loaded, tone), want);
    }
    assert_eq!(Off.caption(), "Screen is off");
    let loc = Some("local");
    assert!(overview_show_add_routine(None, loc, false));
    assert!(!overview_show_add_routine(Some("remote"), loc, false));
    assert!(!overview_show_add_routine(loc, loc, true));
}

#[test]
fn markdown_and_cue_scanning_handle_edge_cases_and_linear_scale() {
    let edge = json!({
        "role": "assistant",
        "content": concat!(
            "[a](foo [b](https://docs.example.test/ok)) ",
            "[a]![b](/srv/shot.png) ",
            "[[a] [b](https://docs.example.test/two) ",
            "caf\u{00e9} [r\u{00e9}sum\u{00e9}](https://docs.example.test/r)\n",
            "read /srv/skip1.png then Saved /srv/a.png and [b](/srv/b.png)\n",
            "/srv/skip2.png\n",
            "Rendered[d](/srv/d.png) [e](unclosed [f](#media:%2Fsrv%2Fskip3.png\n",
            "[g](/srv/skip4.png)"
        )
    });
    let got: Vec<String> = extract_chat_items("c-edge", &[edge])
        .items
        .into_iter()
        .map(|i| i.value)
        .collect();
    assert_eq!(
        got,
        vec![
            "/srv/shot.png",
            "/srv/b.png",
            "/srv/d.png",
            "/srv/a.png",
            "https://docs.example.test/ok",
            "https://docs.example.test/two",
            "https://docs.example.test/r",
        ]
    );

    let msgs = vec![
        json!({"role": "assistant", "content": "[".repeat(100_000)}),
        json!({"role": "assistant", "content": format!("{}]", "[".repeat(50_000))}),
        json!({"role": "assistant", "content": "[a](".repeat(30_000)}),
        json!({"role": "assistant", "content": "x /srv/a.png ".repeat(20_000)}),
        json!({"role": "assistant", "content": "[a](/srv/a.png)".repeat(10_000)}),
    ];
    assert_eq!(extract_chat_items("c-scale", &msgs).total(), 0);
}

/// Reading a chat in parts gives what reading it at once gives, in the same order.
#[test]
fn a_chat_read_in_parts_lists_the_same_items() {
    let j = |t: i64, c: &str| json!({"role": "assistant", "timestamp": t, "content": c});
    let msgs = [
        j(100, "Saved /srv/a.json and https://e.test/l1"),
        j(100, "Saved /srv/b.json https://e.test/l1"),
        j(300, "https://e.test/l3 Saved /srv/a.json"),
        j(100, "Saved /srv/c.png https://e.test/l4"),
    ];
    let whole = extract_chat_items("c", &msgs);
    assert_eq!(whole.total(), 6);
    for cut in 0..=msgs.len() {
        let mut parts = extract_chat_items("c", &msgs[..cut]);
        extend_chat_items(&mut parts, "c", &msgs[cut..]);
        assert_eq!(parts, whole);
    }
}

#[test]
fn extracts_json_payload_inside_untrusted_tool_result_wrapper() {
    let wrapped = "<untrusted_tool_result tool=\"read\">\nNotice header\n\n{\"artifact_path\":\"/srv/report.pdf\",\"artifact_url\":\"https://example.invalid/doc\",\"path\":\"/srv/ignored.txt\"}\n</untrusted_tool_result>";
    let msgs = [json!({"role": "tool", "tool_name": "read", "timestamp": 500, "content": wrapped})];
    let got = extract_chat_items("c", &msgs);
    let values: Vec<&str> = got.items.iter().map(|i| i.value.as_str()).collect();
    assert!(
        values.contains(&"/srv/report.pdf"),
        "missing path: {values:?}"
    );
    assert!(
        values.contains(&"https://example.invalid/doc"),
        "missing url: {values:?}"
    );
    assert!(
        !values.contains(&"/srv/ignored.txt"),
        "unexpected read path: {values:?}"
    );
}
