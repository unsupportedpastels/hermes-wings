use super::*;

fn call(name: &str, args: &str, stdout: &str) -> ToolCallItem {
    ToolCallItem {
        id: "t".into(),
        name: name.into(),
        args_json: Some(args.into()),
        stdout: Some(stdout.into()),
        ..ToolCallItem::default()
    }
}

#[test]
fn copy_names_and_holds_what_desktop_copies() {
    use strings as s;
    let long = "a line of output long enough to be worth copying";
    let run = r#"{"command": "ls -la"}"#;
    let page = r#"{"urls": ["https://example.com/a"]}"#;
    for (item, label, text) in [
        (
            call("terminal", run, long),
            s::ASSISTANT_TOOL_COPY_OUTPUT,
            long,
        ),
        (
            call("terminal", run, "ok"),
            s::ASSISTANT_TOOL_COPY_COMMAND,
            "ls -la",
        ),
        (
            call("web_extract", page, ""),
            s::ASSISTANT_TOOL_COPY_URL,
            "https://example.com/a",
        ),
        (
            call("read_file", r#"{"path": "/x.rs"}"#, ""),
            s::ASSISTANT_TOOL_COPY_PATH,
            "/x.rs",
        ),
        (
            call("web_search", r#"{"query": "gpui"}"#, ""),
            s::ASSISTANT_TOOL_COPY_QUERY,
            "gpui",
        ),
        (call("custom", "{}", "short"), s::COMMON_COPY, "short"),
    ] {
        assert_eq!(tool_copy_payload(&item), Some((label, text.to_owned())));
    }
    assert_eq!(tool_copy_payload(&call("custom", "{}", " ")), None);
}

#[test]
fn a_cut_output_offers_the_rest_and_a_failed_load_a_retry() {
    use strings as s;
    let button = |state| preview_bar_copy(state).map(|(_, action)| action);
    assert_eq!(button(OutputState::Whole), None);
    assert_eq!(
        button(OutputState::Clipped),
        Some(s::ASSISTANT_TOOL_SHOW_ALL_OUTPUT)
    );
    assert_eq!(
        button(OutputState::Loading),
        Some(s::ASSISTANT_TOOL_LOADING_FULL_OUTPUT)
    );
    let retry = s::ASSISTANT_TOOL_RETRY_LOAD_FULL_OUTPUT;
    assert_eq!(button(OutputState::Failed), Some(retry));
}
