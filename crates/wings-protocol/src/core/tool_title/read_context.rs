//! Title inputs for raw history: only the immediately preceding call batch can
//! supply a filename. Display rows and paged history already carry their args.
use crate::core::chat::{Row, array, field};
use serde_json::Value;
use std::collections::HashMap;

#[derive(Default)]
pub(in crate::core) struct ReadCalls<'a> {
    next: usize,
    pending: HashMap<&'a str, Option<(&'a Value, &'a Value)>>,
}

#[derive(serde::Deserialize)]
struct ReadArgs {
    path: String,
    offset: Option<i64>,
    limit: Option<i64>,
}

impl<'a> ReadCalls<'a> {
    pub(in crate::core) fn project(&mut self, index: usize, message: &'a Value, rows: &mut [Row]) {
        // A skipped (hidden or model-only) message is also a boundary.
        if self.next != index || message["role"] != "tool" {
            self.pending.clear();
        }
        self.next = index + 1;
        if message["role"] == "assistant" {
            let calls = array(&message["tool_calls"]);
            if !calls
                .iter()
                .any(|call| call["function"]["name"] == "read_file")
            {
                return;
            }
            for call in calls {
                let id = field(call, "id");
                if !id.trim().is_empty() {
                    // Even a different tool with the same id makes it ambiguous.
                    self.pending
                        .entry(id)
                        .and_modify(|slot| *slot = None)
                        .or_insert(Some((message, call)));
                }
            }
            return;
        }
        let id = field(message, "tool_call_id");
        let Some((batch, call)) = self.pending.remove(id).flatten() else {
            return;
        };
        let uid = &batch["_tool_call_uids"][id];
        if call["function"]["name"] != "read_file"
            || message["tool_name"] != "read_file"
            || message["_projected_orphan"] == true
            || batch["archived"] != message["archived"]
            || batch["session_id"] != message["session_id"]
            || batch["profile"] != message["profile"]
            || (!batch["_tool_call_uids"].is_null() && !batch["_tool_call_uids"].is_object())
            || uid != &message["_tool_call_uid"]
            || (!uid.is_null() && uid.as_str().is_none_or(|s| s.trim().is_empty()))
        {
            return;
        }
        let args = field(&call["function"], "arguments").trim_start();
        if let [row] = rows
            && let Some(tool) = row.tool.as_mut()
            && tool.name == "read_file"
            && tool.context.is_empty()
            && tool.args_json.is_none()
            && tool.result_json.is_some()
            && args.starts_with('{')
            && let Ok(read) = serde_json::from_str::<ReadArgs>(args)
            && !read.path.trim().is_empty()
        {
            tool.file_path = Some(read.path);
            tool.read_offset = read.offset;
            tool.read_limit = read.limit;
        }
    }
}
