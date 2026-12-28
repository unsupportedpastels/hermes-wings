use super::super::tests::{next_resume, online_client, pump_history, rest_page, spawn_history};
use super::*;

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
            "replay_epoch": "ep-pre",
            "last_sequence": 1,
            "subscription_id": "sub-pre"
        })),
    });
    pump_history(&mut c);
    server.join().unwrap();
    assert!(c.error.is_empty(), "unexpected error: {}", c.error);
    c
}

const NOTE: &str = "[Triggering message id: `100000000000000001` — use as `message_id` for reply/react/pin via the discord tools.]";

fn single_skill(instruction: Option<&str>) -> String {
    let mut parts = vec![
        "[IMPORTANT: The user has invoked the \"work\" skill, indicating they want you to follow its instructions.",
        "The full skill content is loaded below.]",
        "",
        "FOLLOW THE CHECKLIST.",
        "",
        "[Skill directory: /srv/skills/work]",
    ];
    let tail;
    if let Some(inst) = instruction {
        tail = format!(
            "The user has provided the following instruction alongside the skill invocation: {inst}"
        );
        parts.push("");
        parts.push(&tail);
    }
    parts.join("\n")
}

fn bundle_skill(instruction: Option<&str>) -> String {
    let mut parts = vec![
        "[IMPORTANT: The user has invoked the \"/clean /work\" stacked skill bundle, loading 2 skills together.]",
        "",
        "Skills loaded: clean, work",
    ];
    let tail;
    if let Some(inst) = instruction {
        tail = format!("User instruction: {inst}");
        parts.push("");
        parts.push(&tail);
    }
    parts.extend([
        "",
        "[Loaded as part of the stacked skill invocation \"clean\".]",
        "",
        "BODY",
    ]);
    parts.join("\n")
}

#[test]
fn strips_discord_triggering_note_only_on_exact_user_wrapper() {
    let c = hydrate_tail(
        "s-trigger",
        json!([
            {"id": 1, "role": "user", "content": format!("{NOTE}\n\nCreate a project plan for Q4")},
            {"id": 2, "role": "user", "content": format!("[Replying to: \"Create a project plan for Q4\"]\n\n{NOTE}\n\nyes do that")},
            {"id": 3, "role": "assistant", "content": NOTE},
            {"id": 4, "role": "user", "content": format!("inline {NOTE}")},
            {"id": 5, "role": "user", "content": "[Triggering message id: 123] plain note"},
            {"id": 6, "role": "user", "content": "[Triggering message id: `a\nb` — use as `message_id` for reply/react/pin via the discord tools.]\nhi"},
        ]),
    );
    assert_eq!(c.rows()[0].text, "Create a project plan for Q4");
    assert_eq!(
        c.rows()[1].text,
        "[Replying to: \"Create a project plan for Q4\"]\n\nyes do that"
    );
    assert_eq!(c.rows()[2].text, NOTE);
    assert_eq!(c.rows()[3].text, format!("inline {NOTE}"));
    assert_eq!(c.rows()[4].text, "[Triggering message id: 123] plain note");
    assert!(
        c.rows()[5]
            .text
            .starts_with("[Triggering message id: `a\nb`")
    );
}

#[test]
fn attached_context_and_warnings_strip_hoist_missing_refs_and_spare_prose() {
    let paste = "@file:/srv/attachments/pasted.txt";
    let c = hydrate_tail(
        "s-ctx",
        json!([
            {
                "id": 1,
                "role": "user",
                "content": "what is this file\n\n--- Attached Context ---\n\n@file:tsconfig.json (981 tokens)\n@file:tsconfig.json\n```json\n{}\n```"
            },
            {
                "id": 2,
                "role": "user",
                "content": format!("{paste}\n\nfix these\n\n--- Attached Context ---\n\n{paste} (769 tokens)")
            },
            {
                "id": 3,
                "role": "user",
                "content": "summarize @file:`src/main.ts` for me\n\n--- Attached Context ---\n\n@file:`src/main.ts` (10 tokens)"
            },
            {
                "id": 4,
                "role": "user",
                "content": "check\n\n--- Context Warnings ---\n- skipped big.bin\n\n--- Attached Context ---\n\n@file:small.rs"
            },
            {
                "id": 5,
                "role": "user",
                "content": "hello\n\n--- Context Warnings ---\n- skipped binary"
            },
            {
                "id": 6,
                "role": "user",
                "content": "  Explain Attached Context and Context Warnings  "
            },
            {
                "id": 7,
                "role": "user",
                "content": "inline --- Attached Context ---\nkeep me"
            },
            {
                "id": 8,
                "role": "user",
                "content": "--- Attached Context ---"
            },
            {
                "id": 9,
                "role": "user",
                "content": "--- Attached Context --- extra\nkeep me"
            },
            {
                "id": 10,
                "role": "user",
                "content": "inline --- Context Warnings --- keep me"
            },
            {
                "id": 11,
                "role": "user",
                "content": "see\n\n--- Attached Context ---\n\n@url:https://example.test/doc"
            }
        ]),
    );
    assert_eq!(c.rows()[0].text, "what is this file");
    assert_eq!(
        c.rows()[0]
            .media
            .iter()
            .map(|m| m.src.as_str())
            .collect::<Vec<_>>(),
        vec!["tsconfig.json"]
    );
    assert_eq!(c.rows()[1].text, "fix these");
    assert_eq!(
        c.rows()[1]
            .media
            .iter()
            .map(|m| m.src.as_str())
            .collect::<Vec<_>>(),
        vec!["/srv/attachments/pasted.txt"]
    );
    assert_eq!(c.rows()[2].text, "summarize @file:`src/main.ts` for me");
    assert!(c.rows()[2].media.is_empty());
    assert_eq!(c.rows()[3].text, "check");
    assert_eq!(
        c.rows()[3]
            .media
            .iter()
            .map(|m| m.src.as_str())
            .collect::<Vec<_>>(),
        vec!["small.rs"]
    );
    assert_eq!(c.rows()[4].text, "hello");
    assert_eq!(
        c.rows()[5].text,
        "  Explain Attached Context and Context Warnings  "
    );
    assert_eq!(c.rows()[6].text, "inline --- Attached Context ---\nkeep me");
    assert_eq!(c.rows()[7].text, "--- Attached Context ---");
    assert_eq!(c.rows()[8].text, "--- Attached Context --- extra\nkeep me");
    assert_eq!(c.rows()[9].text, "inline --- Context Warnings --- keep me");
    assert_eq!(c.rows()[10].text, "@url:https://example.test/doc\n\nsee");
}

#[test]
fn skill_invocation_fallback_and_utf8_context_refs_are_safe() {
    let raw_single = single_skill(Some("fix the leak\n\nthen ship\n\n[Runtime note: ignore]"));
    let c = hydrate_tail(
        "s-skill",
        json!([
            {"id": 1, "role": "user", "content": raw_single},
            {"id": 2, "role": "user", "content": single_skill(None)},
            {"id": 3, "role": "user", "content": bundle_skill(Some("ship it"))},
            {"id": 4, "role": "user", "content": format!("{NOTE}\n\n{}", single_skill(Some("go")))},
            {
                "id": 5,
                "role": "user",
                "display_content": format!("{NOTE}\n\n--- Attached Context ---\n\nplain"),
                "content": single_skill(Some("kept"))
            },
            {
                "id": 6,
                "role": "user",
                "display_content": "/work custom",
                "content": single_skill(Some("ignored"))
            },
            {
                "id": 7,
                "role": "user",
                "content": "確認して\n\n--- Attached Context ---\n\n📄 @file:\"日本語 dir/図.png\" @unknown:skip @file:"
            },
            {
                "id": 8,
                "role": "user",
                "content": "[IMPORTANT: The user has invoked the \"\" skill]"
            }
        ]),
    );
    assert_eq!(c.rows()[0].text, "/work fix the leak then ship");
    assert_eq!(c.rows()[1].text, "/work");
    assert_eq!(c.rows()[2].text, "/clean /work ship it");
    assert_eq!(c.rows()[3].text, "/work go");
    assert_eq!(c.rows()[4].text, "/work kept");
    assert_eq!(c.rows()[5].text, "/work custom");
    assert_eq!(c.rows()[6].text, "確認して");
    assert_eq!(
        c.rows()[6]
            .media
            .iter()
            .map(|m| m.src.as_str())
            .collect::<Vec<_>>(),
        vec!["日本語 dir/図.png"]
    );
    assert_eq!(
        c.rows()[7].text,
        "[IMPORTANT: The user has invoked the \"\" skill]"
    );
}
