use super::*;
use crate::core::chat::Chat;
use serde_json::{Value, json};

fn call(id: &str, args: Value) -> Value {
    json!({"id":id,"type":"function","function":{"name":"read_file","arguments":args.to_string()}})
}

fn result(id: &str) -> Value {
    json!({"role":"tool","tool_call_id":id,"tool_name":"read_file",
        "content":r#"{"path":"ignore.rs","content":"19|\n20|"}"#})
}

fn titles(messages: Value) -> Vec<String> {
    let chat = Chat::snapshot(&json!({"session_id":"s","messages":messages}));
    chat.rows
        .iter()
        .filter_map(|row| {
            let tool = row.tool.as_ref()?;
            assert!(tool.args_json.is_none());
            Some(
                tool_title(&TitleInput {
                    name: &tool.name,
                    done: !row.streaming,
                    context: &tool.context,
                    path: tool.file_path.as_deref(),
                    offset: tool.read_offset,
                    limit: tool.read_limit,
                    result_lines: tool.read_lines,
                    ..Default::default()
                })
                .title,
            )
        })
        .collect()
}

#[test]
fn raw_snapshot_reads_take_their_own_call_once() {
    let a = call("a", json!({"path":"dir/Read me","offset":7,"limit":3}));
    let b = call("b", json!({"path":"dir/d","offset":-2}));
    let mut second = result("b");
    second["_tool_call_uid"] = json!("u");
    assert_eq!(
        titles(json!([
            {"role":"assistant","tool_calls":[a,b],"_tool_call_uids":{"b":"u"}},
            second,result("a"),result("a"),
            {"role":"user","content":"again"},
            {"role":"assistant","tool_calls":[call("a",json!({"path":"next/ing"}))]},result("a")
        ])),
        [
            "Read d L19-20",
            "Read Read me L7-9",
            "Read file",
            "Read ing"
        ]
    );
}

#[test]
fn unmatched_reads_do_not_borrow_filenames() {
    let a = call("a", json!({"path":"dir/wrong.rs"}));
    let batch = json!({"role":"assistant","tool_calls":[a]});
    let r = result("a");
    for messages in [
        json!([{"role":"assistant","tool_calls":[a,a]},r]),
        json!([batch,{"role":"user","content":"new turn"},r]),
        json!([batch,{"role":"assistant","display_kind":"hidden"},r]),
        json!([{"role":"assistant","tool_calls":[a],"session_id":"other"},r]),
        json!([{"role":"assistant","tool_calls":[a],"archived":true},r]),
        json!([{"role":"assistant","tool_calls":[a],"_tool_call_uids":{"a":"x"}},r]),
        json!([{"role":"assistant","tool_calls":[a],"_tool_call_uids":"broken"},r]),
        json!([{"role":"assistant","tool_calls":[call("a",json!({"path":42}))]},r]),
    ] {
        assert_eq!(titles(messages), ["Read file"]);
    }
}

#[test]
fn read_basename_keeps_spaces_after_the_separator() {
    let args = json!({"path":"dir/  literal.rs", "offset":4});
    let title = tool_title_with_args("read_file", Some(&args), "", true);
    assert_eq!(title.title, "Read   literal.rs L4");
    assert_eq!(title.subject, "  literal.rs L4");
}
