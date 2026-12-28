use super::*;
use serde_json::json;

// Desktop lib/summarize-command.test.ts, every case with the same expected string.
#[test]
fn desktop_summarize_shell_command_cases() {
    let cases: &[(&str, &str)] = &[
        (
            "cd /Users/me/www/sample-app && pnpm run lint 2>&1 | tail -10; echo \"lint_exit=${PIPESTATUS[0]}\"",
            "pnpm run lint",
        ),
        (
            "cd /x && pnpm run preview --port 4317 2>&1",
            "pnpm run preview --port 4317",
        ),
        ("source .venv/bin/activate && pytest -q", "pytest -q"),
        (
            "cd /x && NODE_ENV=test FOO=bar vitest run 2>&1 | tail -5",
            "NODE_ENV=test FOO=bar vitest run",
        ),
        (
            "git add -A && git commit -m \"wip\"",
            "git add -A + 1 command",
        ),
        ("git status --short", "git status --short"),
        (
            "git commit -m \"fix: a | b && c\"",
            "git commit -m \"fix: a | b && c\"",
        ),
        (
            "cd /x && git commit -m \"a > b\"",
            "git commit -m \"a > b\"",
        ),
        ("", ""),
        ("   ", ""),
        ("cd /x && export FOO=1", "cd /x && export FOO=1"),
        ("cd /x && tsc --noEmit 2>&1 | tail -20", "tsc --noEmit"),
        (
            "echo \"--- proto pnpm direct ---\"; ~/.proto/tools/node/24.11.0/bin/pnpm --version 2>&1 | tail -3",
            "~/.proto/tools/node/24.11.0/bin/pnpm --version",
        ),
        (
            "echo \"--- build ---\"; npm run build 2>&1 | tail -5; echo \"build_exit=$?\"",
            "npm run build",
        ),
        (
            "which node pnpm corepack; node -v; echo \"---\"; corepack --version 2>&1; echo \"---pnpm via corepack---\"; pnpm --version 2>&1 | tail -5",
            "which node pnpm corepack + 3 commands",
        ),
    ];
    for (input, expected) in cases {
        assert_eq!(summarize_shell_command(input), *expected, "input: {input}");
    }
}

fn terminal(command: &str, done: bool) -> String {
    tool_title(&TitleInput {
        name: "terminal",
        done,
        command: Some(command),
        ..Default::default()
    })
    .title
}

// Desktop tool/fallback-model.test.ts 'buildToolView title actions'.
#[test]
fn desktop_fallback_model_title_cases() {
    let rows: &[(&str, &str)] = &[
        (
            "cd /Users/demo/www/sample-app && pnpm run lint 2>&1 | tail -20; echo \"lint_exit=${PIPESTATUS[0]}\"",
            "Ran pnpm run lint",
        ),
        (
            "cd /Users/demo/www/sample-app && pnpm run build 2>&1 | tail -20; echo \"build_exit=${PIPESTATUS[0]}\"",
            "Ran pnpm run build",
        ),
        (
            "which node pnpm corepack; node -v; echo \"---\"; corepack --version 2>&1; echo \"---pnpm via corepack---\"; pnpm --version 2>&1 | tail -5",
            "Ran which node pnpm corepack + 3 commands",
        ),
        (
            "echo \"--- proto pnpm direct ---\"; ~/.proto/tools/node/24.11.0/bin/pnpm --version 2>&1 | tail -3; echo \"--- proto node ---\"; ls ~/.proto/tools/node/ 2>&1; echo \"--- corepack cache ---\"; ls ~/.cache/node/corepack/v1/pnpm/ 2>&1",
            "Ran ~/.proto/tools/node/24.11.0/bin/pnpm --version + 2 commands",
        ),
        (
            "cd /Users/demo/www/sample-app && COREPACK_ENABLE_DOWNLOAD_PROMPT=0 corepack pnpm@10.20.0 --version 2>&1 | tail -3",
            "Ran COREPACK_ENABLE_DOWNLOAD_PROMPT=0 corepack pnpm@10.20.0 --version",
        ),
        (
            "cd /Users/demo/www/sample-app && COREPACK_ENABLE_DOWNLOAD_PROMPT=0 corepack use pnpm@10.20.0 2>&1 | tail -10; echo \"exit=$?\"",
            "Ran COREPACK_ENABLE_DOWNLOAD_PROMPT=0 corepack use pnpm@10.20.0",
        ),
    ];
    for (command, expected) in rows {
        assert_eq!(terminal(command, true), *expected);
    }
    // 'uses inherited backend context for live terminal rows'
    let live = tool_title(&TitleInput {
        name: "terminal",
        command: Some("cd /Users/demo/www/sample-app && pnpm run lint 2>&1 | tail -20"),
        context: "pnpm run lint",
        ..Default::default()
    });
    assert_eq!(live.title, "Running pnpm run lint");
    assert_eq!(
        (live.verb.as_str(), live.subject.as_str()),
        ("Running", "pnpm run lint")
    );
    // 'never stutters the verb ... phrased label'
    assert_eq!(
        tool_title(&TitleInput {
            name: "terminal",
            done: true,
            command: Some("sleep 70; echo \"a\"; echo \"b\""),
            context: "Running sleep 70 + 2 commands",
            ..Default::default()
        })
        .title,
        "Ran sleep 70 + 2 commands"
    );
    // 'does not double the action verb when the context already starts with it'
    assert_eq!(
        tool_title(&TitleInput {
            name: "terminal",
            context: "Running grep -rn -i \"bedrock\" ~/.hermes/",
            ..Default::default()
        })
        .title,
        "Running grep -rn -i \"bedrock\" ~/.hermes/"
    );
    // read_file rows
    let read = |path: &str,
                offset: Option<i64>,
                limit: Option<i64>,
                content: &str,
                done: bool,
                ctx: &str| {
        tool_title(&TitleInput {
            name: "read_file",
            done,
            path: Some(path),
            offset,
            limit,
            context: ctx,
            result_lines: read_result_lines(content),
            ..Default::default()
        })
        .title
    };
    assert_eq!(
        read(
            "./package.json",
            None,
            None,
            "1|{\"name\":\"demo\"}",
            true,
            ""
        ),
        "Read package.json"
    );
    assert_eq!(
        read(
            "./src/main.ts",
            Some(25),
            Some(10),
            "25|function toggleDock() {\n26|  x\n34|}",
            true,
            ""
        ),
        "Read main.ts L25-34"
    );
    assert_eq!(
        read(
            "./package.json",
            Some(1),
            Some(5),
            "1|{\n2|a\n6|b",
            true,
            ""
        ),
        "Read package.json L1-5"
    );
    assert_eq!(
        read("./package.json", None, None, "", false, "package.json L1-5"),
        "Reading package.json L1-5"
    );
    assert_eq!(
        read(
            "./src/main.ts",
            Some(-2),
            Some(2),
            "99|lastLine();\n100|done();",
            true,
            ""
        ),
        "Read main.ts L99-100"
    );
    // 'does not mark completed tool titles as pending actions' (web_extract)
    assert_eq!(
        tool_title(&TitleInput {
            name: "web_extract",
            done: true,
            url: Some("https://example.com/docs"),
            ..Default::default()
        })
        .title,
        "Read example.com/docs"
    );
    // patch rows use the file name
    assert_eq!(
        tool_title(&TitleInput {
            name: "patch",
            done: true,
            path: Some("src/demo.ts"),
            ..Default::default()
        })
        .title,
        "demo.ts"
    );
    // browser_exec leading comment
    assert_eq!(
        tool_title(&TitleInput {
            name: "browser_exec",
            code: Some("# Searching Amazon for paper towels\nnew_tab(\"https://amazon.com\")"),
            ..Default::default()
        })
        .title,
        "Searching Amazon for paper towels"
    );
    // catalog titles (en.ts:5084-5120) and the generic templates (en.ts:5076-5083)
    let bare = |name: &str, done: bool| {
        tool_title(&TitleInput {
            name,
            done,
            ..Default::default()
        })
        .title
    };
    assert_eq!(bare("search_files", true), "Searched files");
    assert_eq!(bare("cronjob", true), "Routine");
    assert_eq!(bare("cronjob", false), "Setting up routine");
    assert_eq!(
        bare("session_search_recall", false),
        "Searching chat history"
    );
    assert_eq!(bare("search_files", false), "Searching files");
    assert_eq!(bare("terminal", false), "Running command");
    assert_eq!(bare("skill_manage", true), "Skill Manage");
    assert_eq!(bare("skill_manage", false), "Running skill manage");
    assert_eq!(bare("custom_tool", true), "Custom Tool");
    assert_eq!(bare("custom_tool", false), "Running custom tool");
    assert_eq!(bare("browser_scroll", true), "Browser Scroll");
    assert_eq!(bare("browser_scroll", false), "Running browser scroll");
}

#[test]
fn desktop_count_labels_and_durations() {
    assert_eq!(
        count_label("search_files", &json!({"total_count": 51, "matches": []})).as_deref(),
        Some("51 totals")
    );
    assert_eq!(
        count_label("search_files", &json!({"matches": [1, 2, 3]})).as_deref(),
        Some("3 matches")
    );
    assert_eq!(
        count_label("web_search", &json!({"results": [1]})).as_deref(),
        Some("1 result")
    );
    assert_eq!(
        count_label("memory", &json!({"entry_count": 4})).as_deref(),
        Some("4 entries")
    );
    assert_eq!(
        count_label("terminal", &json!({"output": "x", "exit_code": 0})),
        None
    );
    assert_eq!(format_duration_seconds(0.67), "670ms");
    assert_eq!(format_duration_seconds(7.4), "7.4s");
    assert_eq!(format_duration_seconds(105.2), "1m 45s");
    assert_eq!(format_duration_seconds(12.3), "12s");
    assert_eq!(format_duration_seconds(3600.), "1h");
}

#[test]
fn desktop_reasoning_snippet() {
    let text = "**Completing Doc Build**\n\nI'm now finishing the docs.";
    assert_eq!(reasoning_snippet(text, false), "Completing Doc Build");
    assert_eq!(reasoning_snippet(text, true), "I'm now finishing the docs.");
    let long = "a ".repeat(120);
    let snip = reasoning_snippet(&long, false);
    assert!(snip.ends_with('…') && snip.chars().count() == 161);
}

#[test]
fn realistic_scripts_summarize_like_desktop_rows() {
    // Shapes of the Desktop screenshot rows (synthetic values).
    let script =
        "set -euo pipefail\nPR=4242\ngh pr view \"$PR\" --json state\ngh pr checks \"$PR\"";
    assert_eq!(terminal(script, true), "Ran PR=4242 + 2 commands");
    let loop_ = "for pr in 101 102 103; do\n  gh pr view $pr --json title\ndone";
    assert_eq!(
        terminal(loop_, true),
        "Ran for pr in 101 102 103 + 3 commands"
    );
    let env = "NEXT_PUBLIC_APP_ID=TESTAPP npm run build 2>&1 | tail -20";
    // A lone segment keeps its pipe tail (summarize-command.ts:197-199 cleans, never strips).
    assert_eq!(
        terminal(env, true),
        "Ran NEXT_PUBLIC_APP_ID=TESTAPP npm run build | tail -20"
    );
    let heredoc =
        "cat > /tmp/demo/body.md <<'EOF'\nhello\nEOF\ngh pr create --body-file /tmp/demo/body.md";
    assert_eq!(terminal(heredoc, true), "Ran cat <<'EOF' + 3 commands");
    assert_eq!(
        terminal("sleep 3; gh pr checks 7 | grep -c pass", false),
        "Running sleep 3 + 1 command"
    );
}

#[test]
fn tool_icon_key_matches_catalog() {
    assert_eq!(tool_icon_key("terminal"), Some("terminal"));
    assert_eq!(tool_icon_key("read_file"), Some("file"));
    assert_eq!(tool_icon_key("patch"), Some("pencil"));
    assert_eq!(tool_icon_key("browser_click"), Some("globe"));
    // Desktop draws no glyph for a tool it has no icon for.
    for name in [
        "unknown_tool",
        "session_search",
        "skill_view",
        "mcp__x__y",
        "delegate_task",
    ] {
        assert_eq!(tool_icon_key(name), None, "tool: {name}");
    }
}

#[test]
fn tool_title_unicode_mcp_connectors_and_whitespace_fallbacks() {
    let long_jp = "日本語のツール引数テスト".repeat(30);
    let long_emoji = "🚀✨🦀🔥".repeat(80);
    assert!(
        tool_title(&TitleInput {
            name: "web_search",
            query: Some(&long_emoji),
            ..Default::default()
        })
        .title
        .ends_with("…”")
    );
    assert!(
        tool_title(&TitleInput {
            name: "terminal",
            command: Some(&long_jp),
            ..Default::default()
        })
        .title
        .starts_with("Running ")
    );
    assert!(
        tool_title(&TitleInput {
            name: "browser_exec",
            code: Some(&format!("# {long_emoji}\nnew_tab()")),
            ..Default::default()
        })
        .title
        .ends_with('…')
    );
    assert_eq!(compact_preview(&long_emoji, 10).chars().count(), 10);
    assert!(!reasoning_snippet(&long_jp, true).is_empty());
    assert_eq!(
        tool_title(&TitleInput {
            name: "write_file",
            done: true,
            path: Some("/tmp/日本語/café.rs"),
            ..Default::default()
        })
        .title,
        "café.rs"
    );
    // MCP, connector, delegate_task, and execute_code naming.
    assert_eq!(
        tool_title(&TitleInput {
            name: "mcp__github__create_issue",
            done: true,
            ..Default::default()
        })
        .title,
        "Mcp Github Create Issue"
    );
    assert_eq!(
        tool_title(&TitleInput {
            name: "connectors__drive__download",
            ..Default::default()
        })
        .title,
        "Running connectors drive download"
    );
    // run-summary.ts:48-118: the drafting word is the tool's category, not its title.
    for (name, want) in [
        ("delegate_task", "Delegating"),
        ("skill_view", "Loading skill"),
        ("read_file", "Exploring"),
        ("browser_click", "Performing"),
        ("custom", "Using"),
    ] {
        assert_eq!(tool_present_verb(name), want);
    }
    assert_eq!(
        tool_title(&TitleInput {
            name: "execute_code",
            command: Some("   "),
            code: Some("print(42)"),
            ..Default::default()
        })
        .title,
        "Scripting print(42)"
    );
    // Whitespace-only strings fall back instead of producing empty targets.
    assert_eq!(
        tool_title(&TitleInput {
            name: "web_search",
            done: true,
            query: Some("   "),
            context: "rust",
            ..Default::default()
        })
        .title,
        "Searched “rust”"
    );
    assert_eq!(
        tool_title(&TitleInput {
            name: "web_search",
            done: true,
            query: Some("   "),
            context: "   ",
            ..Default::default()
        })
        .title,
        "Searched web"
    );
    assert_eq!(
        tool_title(&TitleInput {
            name: "read_file",
            done: true,
            context: "   ",
            path: Some("src/lib.rs"),
            offset: Some(i64::MAX),
            limit: Some(5),
            ..Default::default()
        })
        .title,
        format!("Read lib.rs L{}-{}", i64::MAX, i64::MAX)
    );
    assert_eq!(
        tool_title(&TitleInput {
            name: "patch",
            done: true,
            path: Some("   "),
            ..Default::default()
        })
        .title,
        "Patched file"
    );
    assert_eq!(
        tool_title(&TitleInput {
            name: "web_extract",
            done: true,
            url: Some("https://[::1]:8080/docs?x=1#top"),
            ..Default::default()
        })
        .title,
        "Read [::1]/docs"
    );
    assert_eq!(
        tool_title(&TitleInput {
            name: "browser_navigate",
            done: true,
            url: Some("   "),
            ..Default::default()
        })
        .title,
        "Opened page"
    );
    // execute_code keeps fallback summary & lines; terminal with no output stays empty.
    assert_eq!(
        tool_detail_text(
            "terminal",
            &json!({"command": "true"}),
            Some(&json!({"exit_code": 0}))
        ),
        ""
    );
    assert_eq!(
        tool_detail_text(
            "execute_code",
            &json!({"code": "1+1"}),
            Some(&json!({"lines": ["a", "b"]}))
        ),
        "a\nb"
    );
    assert!(
        tool_detail_text(
            "execute_code",
            &json!({"code": "1+1"}),
            Some(&json!({"exit_code": 0}))
        )
        .contains("Exit Code: 0")
    );
}

#[test]
fn tool_icon_key_covers_all_known_tools_and_unknown_stays_none() {
    let expected = [
        ("terminal", "terminal"),
        ("execute_code", "terminal"),
        ("read_file", "file"),
        ("write_file", "pencil"),
        ("patch", "pencil"),
        ("search_files", "search"),
        ("web_search", "search"),
        ("web_extract", "globe"),
        ("browser_navigate", "globe"),
        ("browser_exec", "globe"),
        ("browser_take_screenshot", "image"),
        ("memory", "lightbulb"),
        ("vision_analyze", "eye"),
        ("clarify", "circle-question"),
    ];
    for (name, slug) in expected {
        assert_eq!(tool_icon_key(name), Some(slug), "tool: {name}");
    }
    assert_eq!(tool_icon_key("unknown_tool"), None);
    assert_eq!(tool_icon_key(""), None);
}

#[test]
fn tool_title_verb_subject_never_duplicates_or_empties() {
    let ran_code = tool_title(&TitleInput {
        name: "execute_code",
        done: true,
        context: "Ran code print(42)",
        ..Default::default()
    });
    assert_eq!(ran_code.title, "Ran code print(42)");
    assert_eq!(
        (ran_code.verb.as_str(), ran_code.subject.as_str()),
        ("Ran code", "print(42)")
    );

    let exact_running = tool_title(&TitleInput {
        name: "terminal",
        context: "Running",
        ..Default::default()
    });
    assert_eq!(exact_running.title, "Running command");
    assert_eq!(
        (exact_running.verb.as_str(), exact_running.subject.as_str()),
        ("Running", "command")
    );

    let done_from_ctx = tool_title(&TitleInput {
        name: "terminal",
        done: true,
        context: "Running sleep 70",
        ..Default::default()
    });
    assert_eq!(done_from_ctx.title, "Ran sleep 70");

    let no_midword = tool_title(&TitleInput {
        name: "terminal",
        done: true,
        context: "Random task",
        ..Default::default()
    });
    assert_eq!(no_midword.title, "Ran Random task");

    // A Read preview is the target itself, even when it looks like an action.
    for (done, verb) in [(false, "Reading"), (true, "Read")] {
        for context in ["Reading package.json", "Read", "Read me.txt L2-4"] {
            let read = tool_title(&TitleInput {
                name: "read_file",
                done,
                context,
                ..Default::default()
            });
            assert_eq!(read.title, format!("{verb} {context}"));
            assert_eq!((read.verb.as_str(), read.subject.as_str()), (verb, context));
        }
    }

    let read_empty_ctx = tool_title(&TitleInput {
        name: "read_file",
        done: true,
        context: "  ",
        ..Default::default()
    });
    assert_eq!(read_empty_ctx.title, "Read file");

    let routine = tool_title(&TitleInput {
        name: "cronjob",
        done: true,
        ..Default::default()
    });
    assert_eq!(
        (
            routine.title.as_str(),
            routine.verb.as_str(),
            routine.subject.as_str()
        ),
        ("Routine", "", "Routine")
    );

    let blank = tool_title(&TitleInput {
        name: "   ",
        done: false,
        ..Default::default()
    });
    assert_eq!(blank.title, "Running tool");
    assert_eq!(
        (blank.verb.as_str(), blank.subject.as_str()),
        ("Running", "tool")
    );

    assert_eq!(compact_preview("hello", 0), "");
    assert_eq!(
        reasoning_snippet("\u{feff}### **Heading**\r\n\u{200b}- *body*", false),
        "Heading"
    );
    assert_eq!(
        reasoning_snippet("\u{feff}### **Heading**\r\n\u{200b}- *body*", true),
        "body"
    );
    assert_eq!(reasoning_snippet("**\u{200b}\u{feff}**\n---", true), "");
}

#[path = "tests_catalog.rs"]
mod catalog_tests;
