use super::super::*;
use serde_json::json;

#[test]
fn browser_exec_step_label_and_extended_tool_titles() {
    assert_eq!(
        browser_exec_step_label("# Searching Amazon for paper towels\nnew_tab()", 80).as_deref(),
        Some("Searching Amazon for paper towels")
    );
    assert_eq!(
        browser_exec_step_label("  \n  ##   検索テスト  \r\nprint(1)", 80).as_deref(),
        Some("検索テスト")
    );
    let long_jp = format!("# {}\nprint(1)", "検索テスト".repeat(25));
    let truncated = browser_exec_step_label(&long_jp, 80).expect("label");
    assert_eq!(truncated.chars().count(), 80);
    assert!(truncated.ends_with('…'));
    assert_eq!(browser_exec_step_label("# 検索テスト", 0), None);
    assert_eq!(browser_exec_step_label("#   \nnew_tab()", 80), None);
    assert_eq!(
        browser_exec_step_label("new_tab(\"https://example.test\")", 80),
        None
    );

    assert_eq!(
        tool_title(&TitleInput {
            name: "browser_exec",
            done: true,
            code: Some("new_tab(\"https://example.test\")"),
            ..Default::default()
        })
        .title,
        "Browser Exec"
    );
    assert_eq!(
        tool_title(&TitleInput {
            name: "browser_exec",
            done: false,
            ..Default::default()
        })
        .title,
        "Running browser exec"
    );
    assert_eq!(
        tool_title_with_args(
            "browser_exec",
            Some(&json!({"code": "# Searching Amazon for paper towels\nnew_tab()"})),
            "",
            true,
        )
        .title,
        "Searching Amazon for paper towels"
    );
    assert_eq!(
        tool_title_with_args(
            "skill_view",
            Some(&json!({"name": "research-notes"})),
            "",
            true
        )
        .title,
        "Loaded skill: research-notes"
    );
    assert_eq!(
        tool_title_with_args(
            "skill_view",
            Some(&json!({"name": "research-notes", "file_path": "references/api.md"})),
            "",
            false,
        )
        .title,
        "Reading skill resource: research-notes → references/api.md"
    );
    assert_eq!(
        tool_title(&TitleInput {
            name: "skill_view",
            done: false,
            context: "research-notes → references/api.md",
            path: Some("references/api.md"),
            ..Default::default()
        })
        .title,
        "Reading skill resource: research-notes → references/api.md"
    );
    assert_eq!(
        tool_title_with_args("skill_view", None, "", false).title,
        "Loading skill"
    );
    assert_eq!(
        tool_title_with_args("skills_list", Some(&json!({"name": "devops"})), "", true).title,
        "Listed skills: devops"
    );
    // Desktop has no wording of its own for these: they read as their names.
    for (name, args, done, want) in [
        (
            "skill_manage",
            json!({"action": "create", "name": "x"}),
            true,
            "Skill Manage",
        ),
        (
            "computer_use",
            json!({"action": "click"}),
            false,
            "Running computer use",
        ),
        (
            "mobile_contacts_search",
            json!({"query": "A"}),
            true,
            "Mobile Contacts Search",
        ),
        (
            "security_scan_start",
            json!({"name": "api"}),
            true,
            "Security Scan Start",
        ),
        (
            "delegate_task",
            json!({"action": "steer"}),
            true,
            "Delegate Task",
        ),
    ] {
        assert_eq!(
            tool_title_with_args(name, Some(&args), "", done).title,
            want
        );
    }
    assert_eq!(
        tool_title_with_args(
            "read_file",
            Some(&json!({"path": "src/lib.rs", "name": "ignored"})),
            "",
            true,
        )
        .title,
        "Read lib.rs"
    );
    // Multi-byte UTF-8 and wrong-typed args never panic.
    let utf8_name = "日本語スキル".repeat(30);
    let styled = tool_title_with_args(
        "skill_view",
        Some(&json!({"name": utf8_name, "file_path": 123})),
        "",
        true,
    );
    assert!(styled.title.starts_with("Loaded skill: "));
    assert!(styled.title.ends_with('…'));
}
