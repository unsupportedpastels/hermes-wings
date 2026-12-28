use super::tests::{next_resume, online_client, pump_history, rest_page, spawn_history};
use super::*;
use std::sync::mpsc;
use std::time::Duration;

fn hydrate_tail(sid: &str, rows: Value) -> Client {
    let (mut c, mut rx) = online_client("default");
    let count = rows.as_array().map_or(0, Vec::len);
    let server = spawn_history(
        &mut c,
        vec![(200, rest_page(sid, "default", rows, None).to_string())],
    );
    c.open_session_in_place(sid);
    let (id, _) = next_resume(&mut rx);
    c.event(Event::Result {
        id,
        result: Ok(json!({
            "session_id": sid,
            "stored_session_id": sid,
            "messages": [],
            "messages_omitted": true,
            "message_count": count,
            "running": false,
            "replay_epoch": "ep-m",
            "last_sequence": 1,
            "subscription_id": "sub-m"
        })),
    });
    pump_history(&mut c);
    server.join().unwrap();
    assert!(c.error.is_empty(), "unexpected error: {}", c.error);
    c
}

#[test]
fn user_image_refs_survive_inline_images_false_and_strip_only_paired_placeholders() {
    let c = hydrate_tail(
        "s-img-refs",
        json!([
            {"id": 1, "role": "user", "content": "look at this\n@image:/srv/uploads/shot.png\n[image]"},
            {"id": 2, "role": "user", "content": "@image:`/srv/my dir/cap 1.webp`\n[screenshot]"},
            {"id": 3, "role": "user", "content": "literal [image] note\n[image]"},
            {"id": 4, "role": "user", "content": "keep extra\n@image:/srv/a.png\n[image]\n[image]"},
            {"id": 5, "role": "user", "content": "  keep raw spacing  "}
        ]),
    );
    assert_eq!(c.rows().len(), 5);
    assert_eq!(c.rows()[0].text, "look at this");
    assert_eq!(
        c.rows()[0].media,
        vec![RowMedia {
            kind: "image",
            src: "/srv/uploads/shot.png".into(),
            alt: "shot.png".into(),
        }]
    );
    // Image-only turn stays visible with empty text and unquoted path.
    assert_eq!(c.rows()[1].text, "");
    assert_eq!(
        c.rows()[1].media,
        vec![RowMedia {
            kind: "image",
            src: "/srv/my dir/cap 1.webp".into(),
            alt: "cap 1.webp".into(),
        }]
    );
    // Without an @image: ref, standalone [image] stays verbatim.
    assert_eq!(c.rows()[2].text, "literal [image] note\n[image]");
    assert!(c.rows()[2].media.is_empty());
    // Only one [image] line is stripped for one @image: ref.
    assert_eq!(c.rows()[3].text, "keep extra\n[image]");
    assert_eq!(c.rows()[3].media.len(), 1);
    // Plain user prompts without directives keep whitespace untouched.
    assert_eq!(c.rows()[4].text, "  keep raw spacing  ");
}

#[test]
fn multipart_content_explicit_media_and_embedded_data_urls_preserve_usable_fields() {
    let b64 = "A".repeat(80);
    let data_url = format!("data:image/png;base64,{b64}");
    let c = hydrate_tail(
        "s-multipart",
        json!([
            {
                "id": 1,
                "role": "user",
                "content": [
                    {"type": "text", "text": "compare\n@image:/srv/uploads/diff.png"},
                    {"type": "image_url", "image_url": {"url": data_url}}
                ]
            },
            {
                "id": 2,
                "role": "user",
                "content": [
                    {"type": "input_image", "image_url": "https://cdn.example.test/pic.webp"},
                    {"type": "input_audio", "data_url": "data:audio/ogg;base64,T2dnUw==", "filename": "clip.ogg"}
                ]
            },
            {
                "id": 3,
                "role": "user",
                "content": "asset",
                "media": [{"url": "https://cdn.example.test/blob/42", "mime_type": "image/jpeg", "filename": "hero.jpg", "kind": "image"}]
            },
            {
                "id": 4,
                "role": "user",
                "content": format!("inline {data_url}")
            }
        ]),
    );
    assert_eq!(c.rows().len(), 4);
    // 1:1 paired ref + data URL emits one RowMedia with data URL src and basename alt.
    assert_eq!(c.rows()[0].text, "compare");
    assert_eq!(
        c.rows()[0].media,
        vec![RowMedia {
            kind: "image",
            src: data_url.clone(),
            alt: "diff.png".into(),
        }]
    );
    assert_eq!(c.rows()[1].media.len(), 2);
    assert_eq!(c.rows()[1].media[0].kind, "image");
    assert_eq!(
        c.rows()[1].media[0].src,
        "https://cdn.example.test/pic.webp"
    );
    assert_eq!(c.rows()[1].media[0].alt, "pic.webp");
    assert_eq!(c.rows()[1].media[1].kind, "audio");
    assert_eq!(c.rows()[1].media[1].alt, "clip.ogg");
    // Extensionless URL keeps kind="image" via mime_type and filename as alt.
    assert_eq!(
        c.rows()[2].media,
        vec![RowMedia {
            kind: "image",
            src: "https://cdn.example.test/blob/42".into(),
            alt: "hero.jpg".into(),
        }]
    );
    assert_eq!(c.rows()[3].text, "inline");
    assert_eq!(c.rows()[3].media[0].src, data_url);
}

#[test]
fn image_hints_media_clips_media_lines_and_leading_files_match_desktop_rules() {
    let c = hydrate_tail(
        "s-hints",
        json!([
            {"id": 1, "role": "user", "content": "bug\n\n[Image attached at: /srv/a.png]\n[Image attached: /srv/b.jpg]\n[screenshot]\n[screenshot]"},
            {"id": 2, "role": "user", "content": "Explain [Image attached at: /literal.png]\n\n[Image attached at: /literal.png]"},
            {"id": 3, "role": "user", "content": "What's in this attachment?\n[Audio attached at: /srv/voice.ogg | 12s]\n[Video frames from clip.mp4]\n[screenshot detail=low]\n[audio omitted: not kept in saved history]"},
            {"id": 4, "role": "user", "content": "listen\nMEDIA:/srv/voice/note.ogg\n@file:voice/note.ogg"},
            {"id": 5, "role": "user", "content": "```\nMEDIA:/srv/fenced.png\n```"},
            {"id": 6, "role": "user", "content": "@file:/srv/brief.pdf\n@file:/srv/photo.png\n\nsummarize"}
        ]),
    );
    assert_eq!(c.rows()[0].text, "bug");
    assert_eq!(c.rows()[0].media.len(), 2);
    assert_eq!(c.rows()[0].media[1].src, "/srv/b.jpg");
    // Unmatched hint without [screenshot] stays literal prose.
    assert!(c.rows()[1].media.is_empty());
    assert!(
        c.rows()[1]
            .text
            .contains("[Image attached at: /literal.png]")
    );
    // Clip hint strips default caption, frame group, and omission marker.
    assert_eq!(c.rows()[2].text, "");
    assert_eq!(
        c.rows()[2].media,
        vec![RowMedia {
            kind: "audio",
            src: "/srv/voice.ogg".into(),
            alt: "voice.ogg".into(),
        }]
    );
    // Mobile MEDIA: drops its matching relative @file: twin.
    assert_eq!(c.rows()[3].text, "listen");
    assert_eq!(c.rows()[3].media.len(), 1);
    assert_eq!(c.rows()[3].media[0].src, "/srv/voice/note.ogg");
    // Fenced code blocks are untouched.
    assert!(c.rows()[4].media.is_empty());
    assert!(c.rows()[4].text.contains("MEDIA:/srv/fenced.png"));
    // Leading @file: refs classify image vs file by extension.
    assert_eq!(c.rows()[5].text, "summarize");
    assert_eq!(c.rows()[5].media[0].kind, "file");
    assert_eq!(c.rows()[5].media[1].kind, "image");
}

#[test]
fn assistant_reasoning_commentary_codex_items_and_model_only_rows() {
    let c = hydrate_tail(
        "s-assist",
        json!([
            {"id": 1, "role": "user", "content": "hidden merge", "display_metadata": {"model_only": true}},
            {"id": 2, "role": "user", "content": "hidden str", "display_metadata": "{\"model_only\":true}"},
            {
                "id": 3,
                "role": "assistant",
                "reasoning": "leaked commentary",
                "display_reasoning": "",
                "display_commentary": ["Checking status."],
                "content": null
            },
            {
                "id": 4,
                "role": "assistant",
                "reasoning_details": [
                    {"type": "thinking", "thinking": "deep thought", "signature": "opaque-sig"},
                    {"type": "native_assistant", "data": "opaque", "messages": [
                        {"role": "assistant", "content": [
                            {"type": "text", "text": "not reasoning"},
                            {"type": "reasoning.summary", "summary": "brief plan"}
                        ]}
                    ]}
                ],
                "codex_message_items": [
                    {"type": "message", "role": "assistant", "phase": "analysis", "content": [{"type": "output_text", "text": "secret"}]},
                    {"type": "message", "role": "assistant", "phase": "final", "content": [{"type": "output_text", "text": "Final answer."}]}
                ],
                "content": null
            },
            {
                "id": 5,
                "role": "assistant",
                "reasoning_details": "{malformed json",
                "display_commentary": ["Same text"],
                "content": "Same   text"
            },
            {
                "id": 6,
                "role": "assistant",
                "display_content": "",
                "codex_message_items": [
                    {"type": "message", "role": "assistant", "phase": "final", "content": [{"type": "output_text", "text": "Must stay hidden"}]}
                ],
                "content": "raw"
            }
        ]),
    );
    let pairs: Vec<(&str, &str)> = c.rows().iter().map(|r| (r.role, r.text.as_str())).collect();
    assert_eq!(
        pairs,
        vec![
            ("assistant", "Checking status."),
            ("reasoning", "deep thought\n\nbrief plan"),
            ("assistant", "Final answer."),
            ("assistant", "Same   text"),
        ]
    );
}

#[test]
fn tool_call_metadata_diff_timestamp_and_edge_repair_populate_tool_data() {
    let (mut c, mut rx) = online_client("default");
    let sid = "s-tools";
    let tail = json!([
        {"id": 12, "session_id": sid, "role": "tool", "tool_call_id": "tc-edge", "tool_name": "terminal", "content": "ok", "timestamp": 1700000100.0},
        {
            "id": 13,
            "session_id": sid,
            "role": "assistant",
            "content": null,
            "tool_calls": [{"call_id": "tc-alt", "name": "patch", "args": {"path": "src/lib.rs"}}]
        },
        {
            "id": 14,
            "session_id": sid,
            "role": "tool",
            "tool_call_id": "tc-alt",
            "content": "applied",
            "display_metadata": "{\"tool_result_metadata\":{\"inline_diff\":\"+new\"}}",
            "content_truncated": true,
            "timestamp": 1700000200.0
        }
    ]);
    let older = json!([
        {
            "id": 11,
            "session_id": sid,
            "role": "assistant",
            "content": null,
            "tool_calls": [{"id": "tc-edge", "function": {"name": "terminal", "arguments": "{\"command\":\"git status\"}"}}]
        }
    ]);
    let server = spawn_history(
        &mut c,
        vec![
            (
                200,
                rest_page(sid, "default", tail, Some("cur-1")).to_string(),
            ),
            (200, rest_page(sid, "default", older, None).to_string()),
        ],
    );
    c.open_session_in_place(sid);
    let (id, _) = next_resume(&mut rx);
    c.event(Event::Result {
        id,
        result: Ok(json!({
            "session_id": sid, "stored_session_id": sid,
            "messages": [], "messages_omitted": true, "message_count": 4,
            "running": false, "replay_epoch": "ep-t", "last_sequence": 1, "subscription_id": "sub-t"
        })),
    });
    pump_history(&mut c);
    let edge_key = c.rows()[0].key;
    assert_eq!(c.rows()[0].created_at, Some(1_700_000_100));
    let alt_tool = c.rows()[1].tool.as_ref().unwrap();
    assert_eq!(alt_tool.file_path.as_deref(), Some("src/lib.rs"));
    assert_eq!(alt_tool.inline_diff.as_deref(), Some("+new"));
    let preview_off = c.rows()[1].preview.unwrap();
    assert!(c.rows()[1].text[preview_off..].starts_with("applied"));

    let (view, binding) = (c.view_id, c.binding);
    c.history_click(view, binding);
    pump_history(&mut c);
    assert_eq!(c.rows()[0].key, edge_key);
    assert_eq!(c.rows()[0].tool_name, "terminal");
    let repaired = c.rows()[0].tool.as_ref().unwrap();
    assert_eq!(repaired.command.as_deref(), Some("git status"));
    assert!(
        repaired
            .args_json
            .as_deref()
            .is_some_and(|s| s.contains("git status"))
    );
    server.join().unwrap();
}

#[test]
fn attached_running_session_dedupes_reasoning_interim_preserves_media_and_mid_turn_order() {
    let (mut c, mut rx) = online_client("default");
    let sid = "s-live";
    let tail = json!([
        {"id": 1, "session_id": sid, "role": "user", "content": "check this\n[image]"},
        {"id": 2, "session_id": sid, "role": "assistant", "reasoning": "inspecting", "content": "step one", "tool_calls": [
            {"id": "tc-1", "function": {"name": "terminal", "arguments": "{\"command\":\"ls\"}"}}
        ]},
        {"id": 3, "session_id": sid, "role": "tool", "tool_call_id": "tc-1", "tool_name": "terminal", "content": "out"},
        {"id": 4, "session_id": sid, "role": "assistant", "content": "step two"}
    ]);
    let server = spawn_history(
        &mut c,
        vec![(200, rest_page(sid, "default", tail, None).to_string())],
    );
    c.open_session_in_place(sid);
    let (id, _) = next_resume(&mut rx);
    c.event(Event::Result {
        id,
        result: Ok(json!({
            "session_id": sid, "stored_session_id": sid,
            "messages": [], "messages_omitted": true, "message_count": 4,
            "running": true, "replay_epoch": "ep-l", "last_sequence": 1, "subscription_id": "sub-l",
            "pending": [{"status": "started", "text": "check this", "admission_id": "adm-l"}]
        })),
    });
    // Attach optimistic media on the live pending user row.
    c.chat.rows[0].media.push(RowMedia {
        kind: "image",
        src: "data:image/png;base64,iVBORw==".into(),
        alt: "local.png".into(),
    });
    let (tx, done_rx) = mpsc::channel();
    c.poll_history(move || {
        let _ = tx.send(());
    });
    // Closed reasoning, non-last interim assistant, and completed tool with duration_s arrive mid-GET.
    for (seq, kind, payload) in [
        (2, "reasoning.delta", json!({"text": "inspecting"})),
        (3, "message.interim", json!({"text": "step one"})),
        (
            4,
            "tool.start",
            json!({"tool_id": "tc-1", "name": "terminal"}),
        ),
        (
            5,
            "tool.complete",
            json!({"tool_id": "tc-1", "name": "terminal", "result": "out", "duration_s": 1.5}),
        ),
    ] {
        c.event(Event::Notification {
            method: "event".into(),
            params: json!({"type": kind, "seq": seq, "session_id": sid, "subscription_id": "sub-l", "payload": payload}),
        });
    }
    done_rx.recv_timeout(Duration::from_secs(15)).unwrap();
    c.poll_history(|| {});
    let roles: Vec<&str> = c.rows().iter().map(|r| r.role).collect();
    assert_eq!(
        roles,
        vec!["user", "reasoning", "assistant", "tool", "assistant"]
    );
    assert_eq!(c.rows()[0].media.len(), 1);
    assert_eq!(c.rows()[0].media[0].alt, "local.png");
    assert_eq!(
        c.rows()[3].tool.as_ref().and_then(|t| t.duration_ms),
        Some(1500)
    );
    server.join().unwrap();

    // Attaching to a running turn without `pending` still dedupes mid-turn tools.
    let (mut c2, mut rx2) = online_client("default");
    let sid2 = "s-nopending";
    let tail2 = json!([
        {"id": 1, "session_id": sid2, "role": "user", "content": "run"},
        {"id": 2, "session_id": sid2, "role": "assistant", "content": null, "tool_calls": [
            {"id": "tc-9", "function": {"name": "terminal", "arguments": "{\"command\":\"pwd\"}"}}
        ]},
        {"id": 3, "session_id": sid2, "role": "tool", "tool_call_id": "tc-9", "tool_name": "terminal", "content": "/srv"}
    ]);
    let server2 = spawn_history(
        &mut c2,
        vec![(200, rest_page(sid2, "default", tail2, None).to_string())],
    );
    c2.open_session_in_place(sid2);
    let (id2, _) = next_resume(&mut rx2);
    c2.event(Event::Result {
        id: id2,
        result: Ok(json!({
            "session_id": sid2, "stored_session_id": sid2,
            "messages": [], "messages_omitted": true, "message_count": 3,
            "running": true, "replay_epoch": "ep-n", "last_sequence": 1, "subscription_id": "sub-n"
        })),
    });
    c2.event(Event::Notification {
        method: "event".into(),
        params: json!({"type": "tool.complete", "seq": 2, "session_id": sid2, "subscription_id": "sub-n", "payload": {"tool_id": "tc-9", "name": "terminal", "result": "/srv"}}),
    });
    c2.event(Event::Notification {
        method: "event".into(),
        params: json!({"type": "tool.start", "seq": 3, "session_id": sid2, "subscription_id": "sub-n", "payload": {"tool_id": "tc-10", "name": "read_file"}}),
    });
    pump_history(&mut c2);
    let roles2: Vec<&str> = c2.rows().iter().map(|r| r.role).collect();
    assert_eq!(roles2, vec!["user", "tool", "tool"]);
    assert!(c2.rows()[2].streaming);
    server2.join().unwrap();
}

#[test]
fn retain_history_keeps_mid_turn_rows_after_active_user_and_preserves_media() {
    let (mut c, mut rx) = online_client("default");
    let sid = "s-retain";
    c.open_session_in_place(sid);
    let (id, _) = next_resume(&mut rx);
    c.event(Event::Result {
        id,
        result: Ok(json!({
            "session_id": sid, "stored_session_id": sid,
            "messages": [], "messages_omitted": true, "message_count": 1,
            "running": true, "execution_generation": 2,
            "replay_epoch": "ep-r", "last_sequence": 1, "subscription_id": "sub-r",
            "pending": [{"status": "started", "text": "go", "admission_id": "adm-r"}]
        })),
    });
    let user_key = c.chat.rows[0].key;
    c.chat.rows[0].media.push(RowMedia {
        kind: "image",
        src: "/srv/pic.png".into(),
        alt: "pic.png".into(),
    });
    c.chat.push("tool", "ls".into());
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({"type": "message.delta", "seq": 2, "session_id": sid, "subscription_id": "sub-r", "payload": {"text": "wip"}}),
    });
    // Trigger refresh_chat with same generation/epoch while streaming.
    c.refresh_chat();
    let (id2, _) = next_resume(&mut rx);
    c.event(Event::Result {
        id: id2,
        result: Ok(json!({
            "session_id": sid, "stored_session_id": sid,
            "messages": [], "messages_omitted": true, "message_count": 2,
            "running": true, "execution_generation": 2,
            "replay_epoch": "ep-r", "last_sequence": 2, "subscription_id": "sub-r2",
            "pending": [{"status": "started", "text": "go", "admission_id": "adm-r"}]
        })),
    });
    let roles: Vec<&str> = c.rows().iter().map(|r| r.role).collect();
    assert_eq!(roles, vec!["user", "tool", "assistant"]);
    assert_eq!(c.rows()[0].key, user_key);
    assert_eq!(c.rows()[0].media.len(), 1);
    assert_eq!(c.chat.active_user, Some(0));
    assert_eq!(c.chat.stream, Some(2));
}

#[test]
fn streaming_reasoning_defers_final_reply_and_matcher_rejects_ambiguous_rows() {
    // Active reasoning stream defers trailing persisted assistant reply while painting prior turns.
    let (mut c, mut rx) = online_client("default");
    let sid = "s-rdefer";
    let committed = json!([
        {"id": 1, "session_id": sid, "role": "user", "content": "old"},
        {"id": 2, "session_id": sid, "role": "assistant", "content": "old-ans"},
        {"id": 3, "session_id": sid, "role": "user", "content": "ask"},
        {"id": 4, "session_id": sid, "role": "assistant", "reasoning": "done thinking", "content": "answer"}
    ]);
    let server = spawn_history(
        &mut c,
        vec![
            (
                200,
                rest_page(sid, "default", committed.clone(), None).to_string(),
            ),
            (200, rest_page(sid, "default", committed, None).to_string()),
        ],
    );
    c.open_session_in_place(sid);
    let (id, _) = next_resume(&mut rx);
    c.event(Event::Result {
        id,
        result: Ok(json!({
            "session_id": sid, "stored_session_id": sid,
            "messages": [], "messages_omitted": true, "message_count": 4,
            "running": true, "replay_epoch": "ep-rd", "last_sequence": 1, "subscription_id": "sub-rd",
            "pending": [{"status": "started", "text": "ask", "admission_id": "adm-rd"}]
        })),
    });
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({"type": "reasoning.delta", "seq": 2, "session_id": sid, "subscription_id": "sub-rd", "payload": {"text": "still..."}}),
    });
    pump_history(&mut c);
    assert_eq!(
        c.rows()
            .iter()
            .map(|r| (r.role, r.text.as_str()))
            .collect::<Vec<_>>(),
        vec![
            ("user", "old"),
            ("assistant", "old-ans"),
            ("user", "ask"),
            ("reasoning", "still...")
        ]
    );
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({"type": "message.complete", "seq": 3, "session_id": sid, "subscription_id": "sub-rd", "admission_id": "adm-rd", "payload": {"text": "answer"}}),
    });
    pump_history(&mut c);
    assert_eq!(
        c.rows()
            .iter()
            .map(|r| (r.role, r.text.as_str()))
            .collect::<Vec<_>>(),
        vec![
            ("user", "old"),
            ("assistant", "old-ans"),
            ("user", "ask"),
            ("reasoning", "done thinking"),
            ("assistant", "answer"),
        ]
    );
    server.join().unwrap();

    // Captionless paste and un-evidenced plain prompt never match tolerantly.
    let mut persisted_empty = Row::test("user", "");
    persisted_empty.media.push(RowMedia {
        kind: "image",
        src: "/srv/a.png".into(),
        alt: "a.png".into(),
    });
    let live_empty_ref = Row::test("user", "@image:/srv/a.png\n");
    assert!(!media::user_row_matches_live(
        &persisted_empty,
        &live_empty_ref
    ));
    let persisted_plain_img = Row::test("user", "hello\n[image]");
    let live_plain = Row::test("user", "hello");
    assert!(!media::user_row_matches_live(
        &persisted_plain_img,
        &live_plain
    ));
    let mut persisted_ref = Row::test("user", "hello");
    persisted_ref.media.push(RowMedia {
        kind: "image",
        src: "/srv/a.png".into(),
        alt: "a.png".into(),
    });
    let live_prefixed = Row::test("user", "@image:/srv/a.png\n\nhello");
    assert!(media::user_row_matches_live(&persisted_ref, &live_prefixed));

    // A page containing only model_only rows succeeds without raising an empty-history error.
    let c_only = hydrate_tail(
        "s-model-only",
        json!([{"id": 1, "role": "user", "content": "merged", "display_metadata": {"model_only": true}}]),
    );
    assert!(c_only.rows().is_empty());
    assert!(c_only.history.error.is_none());
}

#[test]
fn history_media_aligns_with_chat_types_and_handles_utf8_and_stringified_diff() {
    let c = hydrate_tail(
        "s-w30-14",
        json!([
            {
                "id": 1,
                "role": "user",
                "content": "MEDIA:日本語.png",
                "attachments": [
                    {"src": "/srv/blob/4", "mime": "application/octet-stream", "kind": "image", "metadata": {"filename": "meta.png"}},
                    {"url": "https://cdn.example.test/x", "kind": "file", "mime_type": "image/png", "filename": "x.png"},
                    {"url": "https://cdn.example.test/5.png", "mime": "text/plain", "filename": "plain.txt"},
                    {"url": "https://cdn.example.test/dup", "kind": "file"},
                    {"path": "日本語.png"}
                ],
                "media": [
                    {"url": "https://cdn.example.test/dup", "mime_type": "video/mp4"},
                    {"url": "https://cdn.example.test/a.amr"},
                    {"url": "https://cdn.example.test/b.3gp"},
                    {"url": "https://cdn.example.test/c.wmv"},
                    {"url": "https://cdn.example.test/d.flv"}
                ]
            },
            {
                "id": 2,
                "role": "user",
                "content": [
                    {"type": "input_audio", "data_url": "data:audio/ogg;codecs=opus;base64,T2dnUw=="},
                    {"type": "file", "data_url": "data:application/pdf;base64,JVBERi0=", "metadata": {"path": "   "}},
                    {"type": "file", "url": "/srv/blob/6", "mime_type": "application/octet-stream", "kind": "audio"},
                    {"type": "input_image", "image_url": "https://cdn.example.test/bare.webp", "metadata": {"filename": "bare.webp"}}
                ]
            },
            {
                "id": 3,
                "role": "tool",
                "tool_call_id": "tc-nested",
                "name": "patch",
                "content": "applied",
                "inline_diff": "",
                "content_truncated": true,
                "display_metadata": {"tool_result_metadata": "{\"inline_diff\":\"+nested\"}"}
            }
        ]),
    );
    let m0: Vec<(&str, &str, &str)> = c.rows()[0]
        .media
        .iter()
        .map(|m| (m.kind, m.src.as_str(), m.alt.as_str()))
        .collect();
    assert_eq!(
        m0,
        vec![
            ("image", "/srv/blob/4", "meta.png"),
            ("image", "https://cdn.example.test/x", "x.png"),
            ("file", "https://cdn.example.test/5.png", "plain.txt"),
            ("video", "https://cdn.example.test/dup", "dup"),
            ("image", "日本語.png", "日本語.png"),
            ("audio", "https://cdn.example.test/a.amr", "a.amr"),
            ("video", "https://cdn.example.test/b.3gp", "b.3gp"),
            ("video", "https://cdn.example.test/c.wmv", "c.wmv"),
            ("video", "https://cdn.example.test/d.flv", "d.flv"),
        ]
    );
    let m1: Vec<(&str, &str)> = c.rows()[1]
        .media
        .iter()
        .map(|m| (m.kind, m.alt.as_str()))
        .collect();
    assert_eq!(
        m1,
        vec![
            ("audio", "audio"),
            ("file", "file"),
            ("audio", "6"),
            ("image", "bare.webp"),
        ]
    );
    let tool = &c.rows()[2];
    assert_eq!(
        tool.tool.as_ref().and_then(|t| t.inline_diff.as_deref()),
        Some("+nested")
    );
    let off = tool.preview.unwrap();
    assert!(tool.text[off..].starts_with("applied\n+nested"));
}

#[test]
fn omitted_reconnect_without_pending_keeps_unpersisted_tool_and_anchors_reasoning() {
    let (mut c, mut rx) = online_client("default");
    let sid = "s-nopend-rec";
    let tail1 = json!([
        {"id": 1, "role": "user", "content": "run"},
        {"id": 2, "role": "tool", "tool_call_id": "t1", "name": "terminal", "content": "ok"}
    ]);
    let server = spawn_history(
        &mut c,
        vec![
            (
                200,
                rest_page(sid, "default", tail1.clone(), None).to_string(),
            ),
            (200, rest_page(sid, "default", tail1, None).to_string()),
        ],
    );
    c.open_session_in_place(sid);
    let (id, _) = next_resume(&mut rx);
    c.event(Event::Result {
        id,
        result: Ok(json!({
            "session_id": sid, "stored_session_id": sid, "messages": [],
            "messages_omitted": true, "message_count": 2, "running": true,
            "execution_generation": 1, "replay_epoch": "ep", "last_sequence": 1,
            "subscription_id": "sub-1"
        })),
    });
    // Closed reasoning before t1, plus live t1 and unpersisted t2 arrive before tail1.
    for (seq, kind, payload) in [
        (2, "reasoning.delta", json!({"text": "before-t1"})),
        (
            3,
            "tool.complete",
            json!({"tool_id": "t1", "name": "terminal", "result": "ok"}),
        ),
        (
            4,
            "tool.start",
            json!({"tool_id": "t2", "name": "read_file"}),
        ),
    ] {
        c.event(Event::Notification {
            method: "event".into(),
            params: json!({"type": kind, "seq": seq, "session_id": sid, "subscription_id": "sub-1", "payload": payload}),
        });
    }
    pump_history(&mut c);
    assert_eq!(
        c.rows().iter().map(|r| r.role).collect::<Vec<_>>(),
        vec!["user", "reasoning", "tool", "tool"]
    );
    assert_eq!(c.rows()[1].text, "before-t1");

    // Reconnect mid-turn without `pending`: t2 must stay past prefix and reasoning survives.
    c.refresh_chat();
    let (id2, _) = next_resume(&mut rx);
    c.event(Event::Result {
        id: id2,
        result: Ok(json!({
            "session_id": sid, "stored_session_id": sid, "messages": [],
            "messages_omitted": true, "message_count": 2, "running": true,
            "execution_generation": 1, "replay_epoch": "ep", "last_sequence": 4,
            "subscription_id": "sub-2"
        })),
    });
    pump_history(&mut c);
    assert_eq!(
        c.rows().iter().map(|r| r.role).collect::<Vec<_>>(),
        vec!["user", "reasoning", "tool", "tool"]
    );
    assert_eq!(c.rows()[1].text, "before-t1");
    assert_eq!(c.rows()[3].tool_name, "read_file");
    server.join().unwrap();
}

#[test]
fn assistant_media_lines_extract_dedupe_and_keep_fences_and_user_unchanged() {
    let c = hydrate_tail(
        "s-asst-media",
        json!([
            {
                "id": 1,
                "role": "assistant",
                "content": "Here:\nMEDIA:/abs/path/e2e-win-cua.png\nMEDIA:\"/abs/path/my shot.jpg\"",
                "attachments": [{"url": "/abs/path/e2e-win-cua.png", "mime": "image/png", "name": "e2e-win-cua.png"}]
            },
            {
                "id": 2,
                "role": "assistant",
                "content": "```\nMEDIA:/abs/path/fenced.png\n```\n`MEDIA:/abs/path/inline.png`"
            },
            {"id": 3, "role": "assistant", "content": "MEDIA:/abs/path/only.webp"},
            {"id": 4, "role": "user", "content": "see\nMEDIA:/abs/path/user.png"}
        ]),
    );
    assert_eq!(c.rows()[0].text, "Here:");
    let srcs: Vec<&str> = c.rows()[0].media.iter().map(|m| m.src.as_str()).collect();
    assert_eq!(
        srcs,
        vec!["/abs/path/e2e-win-cua.png", "/abs/path/my shot.jpg"]
    );
    assert!(c.rows()[1].media.is_empty());
    assert!(c.rows()[1].text.contains("MEDIA:/abs/path/fenced.png"));
    assert!(c.rows()[1].text.contains("`MEDIA:/abs/path/inline.png`"));
    assert_eq!(c.rows()[2].text, "");
    assert_eq!(c.rows()[2].media.len(), 1);
    assert_eq!(c.rows()[3].text, "see");
    assert_eq!(c.rows()[3].media[0].src, "/abs/path/user.png");
}
