//! Tool-call row construction and result enrichment for `Chat`.
use super::{
    Chat, Row, RowMedia, SearchHit, ToolData, ToolIndex, body, generated_image_from_value, pretty,
    row_sig,
};
use crate::core::*;

#[path = "tool_result.rs"]
mod tool_result;

fn first_field<'a>(p: &'a Value, keys: &[&str]) -> &'a str {
    keys.iter()
        .map(|k| field(p, k))
        .find(|s| !s.is_empty())
        .unwrap_or_default()
}

fn raw_result(p: &Value, history: bool) -> &Value {
    if history {
        &p["content"]
    } else if !p["result"].is_null() && p["result"].as_str() != Some("") {
        &p["result"]
    } else {
        &p["result_text"]
    }
}

fn row_matches_name(row: &Row, name: &str) -> bool {
    row.tool_name == name || row.tool.as_ref().is_some_and(|t| t.name == name)
}

fn row_matches_summary(row: &Row, summary: &str) -> bool {
    !summary.is_empty()
        && row
            .tool
            .as_ref()
            .is_some_and(|t| t.summary == summary || t.context == summary)
}

fn is_tool(rows: &[Row], i: usize, stream: bool) -> Option<&Row> {
    rows.get(i)
        .filter(|r| r.role == "tool" && (!stream || r.streaming))
}

/// The gateway's notes on a stored result (`display_metadata.tool_result_metadata`).
fn metadata_record(v: &Value) -> Value {
    tool_title::result_record(&tool_title::result_record(v)["tool_result_metadata"])
}

fn inline_diff_from_display_metadata(v: &Value) -> Option<String> {
    fn parse_obj(v: &Value) -> Option<Value> {
        let mut cur = v.clone();
        for _ in 0..2 {
            if let Value::String(s) = cur {
                cur = serde_json::from_str(&s).ok()?;
            }
        }
        cur.is_object().then_some(cur)
    }
    let display = parse_obj(v)?;
    let meta = parse_obj(&display["tool_result_metadata"])?;
    meta["inline_diff"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

impl ToolIndex {
    fn set(&self, idless: bool) -> &std::collections::BTreeSet<usize> {
        if idless {
            &self.idless
        } else {
            &self.streaming
        }
    }
    fn pick(&self, rows: &[Row], idless: bool, name: &str, sum: &str) -> Option<usize> {
        let mut first = None;
        for &i in self.set(idless) {
            if let Some(r) = is_tool(rows, i, true)
                && (!idless || r.tool_id.is_empty())
                && row_matches_name(r, name)
            {
                if sum.is_empty() || row_matches_summary(r, sum) {
                    return Some(i);
                }
                first.get_or_insert(i);
            }
        }
        first
    }
    fn unique(&self, rows: &[Row], idless: bool) -> (Option<usize>, u8) {
        let mut it =
            self.set(idless).iter().copied().filter(|&i| {
                is_tool(rows, i, true).is_some_and(|r| !idless || r.tool_id.is_empty())
            });
        match (it.next(), it.next()) {
            (None, _) => (None, 0),
            (Some(i), None) => (Some(i), 1),
            _ => (None, 2),
        }
    }
    fn index_row(&mut self, rows: &[Row], i: usize) {
        let r = &rows[i];
        if r.role != "tool" {
            return;
        }
        let id = &r.tool_id;
        if r.streaming {
            self.streaming.insert(i);
            if id.is_empty() {
                self.idless.insert(i);
            } else {
                self.idless.remove(&i);
            }
        } else {
            self.streaming.remove(&i);
            self.idless.remove(&i);
        }
        if id.is_empty() || (!r.streaming && self.last_user.is_some_and(|u| i <= u)) {
            return;
        }
        let Some(slot) = self.by_id.get_mut(id) else {
            self.by_id.insert(id.clone(), (r.streaming.then_some(i), i));
            return;
        };
        if r.streaming {
            self.dup_streaming |= slot.0.is_some_and(|p| {
                p != i && is_tool(rows, p, true).is_some_and(|x| x.tool_id == *id)
            });
            slot.0 = Some(i);
        } else if slot.0 == Some(i) {
            slot.0 = None;
        }
        slot.1 = slot.1.max(i);
    }
    fn record(&mut self, rows: &[Row], i: usize) {
        if self.valid {
            self.index_row(rows, i);
            self.sig = row_sig(rows);
        }
    }
    fn find_streaming_id(&self, rows: &[Row], id: &str) -> Option<usize> {
        let ok = |i| is_tool(rows, i, true).is_some_and(|r| r.tool_id == id);
        let hit = self.by_id.get(id).and_then(|s| s.0).filter(|&i| ok(i));
        hit.or_else(|| {
            self.dup_streaming
                .then(|| self.streaming.iter().rev().copied().find(|&i| ok(i)))?
        })
    }
    fn find(&mut self, rows: &[Row], id: &str, name: &str, sum: &str, done: bool) -> Option<usize> {
        let sig = row_sig(rows);
        if !self.valid || self.sig != sig {
            self.by_id.clear();
            self.clear_streaming();
            self.last_user = rows.iter().rposition(|r| r.role == "user");
            (0..rows.len()).for_each(|i| self.index_row(rows, i));
            (self.sig, self.valid) = (sig, true);
        }
        if !id.is_empty() {
            let live = self.find_streaming_id(rows, id);
            if live.is_some() || !done {
                return live;
            }
            if let Some(&(_, i)) = self.by_id.get(id)
                && self.last_user.is_none_or(|u| i > u)
                && is_tool(rows, i, false).is_some_and(|r| r.tool_id == id)
            {
                return Some(i);
            }
            return (!name.is_empty())
                .then(|| self.pick(rows, true, name, sum))
                .flatten();
        }
        if !done {
            return None;
        }
        if !name.is_empty() {
            return self
                .pick(rows, true, name, sum)
                .or_else(|| self.pick(rows, false, name, sum));
        }
        match self.unique(rows, true) {
            (Some(i), 1) => Some(i),
            (_, 0) => self.unique(rows, false).0,
            _ => None,
        }
    }
}

impl Chat {
    pub(super) fn tool(&mut self, p: &Value, done: bool, history: bool) {
        if !history {
            self.close_reasoning();
        }
        self.changed();
        let raw_id = first_field(
            p,
            if history {
                &["tool_call_id", "tool_id", "id"]
            } else {
                &["tool_id", "tool_call_id", "id"]
            },
        );
        let raw_name = first_field(p, &["name", "tool_name"]);
        let summary = first_field(p, &["summary", "context", "preview"]);
        let old_idx = (!history)
            .then(|| self.tools.find(&self.rows, raw_id, raw_name, summary, done))
            .flatten();
        let (prev_tool, prev_id, prev_name, prev_was_settled, prev_has_result, prev_has_diff) =
            if let Some(row) = old_idx.map(|i| &self.rows[i]) {
                (
                    row.tool.clone(),
                    row.tool_id.clone(),
                    if !row.tool_name.is_empty() {
                        row.tool_name.clone()
                    } else {
                        row.tool
                            .as_ref()
                            .map(|t| t.name.clone())
                            .unwrap_or_default()
                    },
                    !row.streaming,
                    row.tool.as_ref().is_some_and(|t| t.result_json.is_some()),
                    row.tool.as_ref().is_some_and(|t| t.inline_diff.is_some()),
                )
            } else {
                (None, String::new(), String::new(), false, false, false)
            };
        let id = if !raw_id.is_empty() {
            raw_id.to_owned()
        } else {
            prev_id
        };
        let name = if !raw_name.is_empty() {
            raw_name.to_owned()
        } else {
            prev_name
        };
        let mut text = if name.is_empty() {
            "Result".into()
        } else {
            name.clone()
        };
        if !summary.is_empty() {
            text.push_str("  ·  ");
            text.push_str(summary);
        }
        let parsed_args = if p["args"].is_object() {
            None
        } else {
            p["args"]
                .as_str()
                .and_then(|s| serde_json::from_str::<Value>(s.trim()).ok())
                .filter(|v| v.is_object())
        };
        let args_obj = if p["args"].is_object() {
            Some(&p["args"])
        } else {
            parsed_args.as_ref()
        };
        let args_non_empty = args_obj
            .and_then(Value::as_object)
            .is_some_and(|m| !m.is_empty());
        let empty_args_update = p["args"].is_null() || (args_obj.is_some() && !args_non_empty);
        let reused_settled_text = empty_args_update && prev_was_settled;
        if let Some(idx) = old_idx
            && empty_args_update
        {
            text.clone_from(&self.rows[idx].text);
        } else if !p["args"].is_null() {
            text.push('\n');
            text.push_str(&pretty(&p["args"]));
        }
        if done {
            let output = if history {
                if p["content"].is_null() {
                    body(p)
                } else {
                    pretty(&p["content"])
                }
            } else if !field(p, "result_text").is_empty() {
                field(p, "result_text").to_owned()
            } else {
                pretty(&p["result"])
            };
            if !output.is_empty() && !(reused_settled_text && prev_has_result) {
                text.push_str("\n\n");
                text.push_str(&output);
            }
            let diff = field(p, "inline_diff");
            if !diff.is_empty() && !(reused_settled_text && prev_has_diff) {
                text.push('\n');
                text.push_str(diff);
            }
        }
        let mut row = Row::new("tool", text);
        row.streaming = !done;
        row.tool_id = id.clone();
        row.tool_name = name.clone();
        let mut meta = prev_tool.unwrap_or_else(|| ToolData {
            name: name.clone(),
            summary: summary.to_owned(),
            ..ToolData::default()
        });
        if !name.is_empty() {
            meta.name = name;
        }
        if !id.is_empty() {
            meta.tool_call_id = id;
        }
        if !summary.is_empty() {
            meta.summary = summary.to_owned();
        }
        if meta.name == "delegate_task" {
            if let Some(args) = args_obj
                && (args_non_empty || (meta.delegate_args.is_none() && meta.args_json.is_none()))
            {
                meta.delegate_args = serde_json::to_string(args).ok();
            } else if meta.delegate_args.is_none()
                && let Some(prev_args) = meta.args_json.as_ref()
            {
                meta.delegate_args = Some(prev_args.clone());
            }
        }
        if let Some(args) = args_obj {
            if let Some(cmd) = args["command"]
                .as_str()
                .or_else(|| args["cmd"].as_str())
                .filter(|s| !s.trim().is_empty())
            {
                meta.command = Some(cmd.to_owned());
            }
            if let Some(fp) = args["path"]
                .as_str()
                .or_else(|| args["file_path"].as_str())
                .or_else(|| args["file"].as_str())
                .filter(|s| !s.trim().is_empty())
            {
                meta.file_path = Some(fp.to_owned());
            }
            if let Some(q) = args["query"]
                .as_str()
                .or_else(|| args["q"].as_str())
                .filter(|s| !s.trim().is_empty())
            {
                meta.search_query = Some(q.to_owned());
            }
            // Desktop `user-device-badge.tsx`.
            let elsewhere = |name: &str| {
                name.starts_with("connectors__")
                    || matches!(
                        name,
                        "terminal"
                            | "read_file"
                            | "write_file"
                            | "patch"
                            | "search_files"
                            | "computer_use"
                    )
            };
            if args["device"] == "user" && elsewhere(&meta.name) {
                meta.local_device = true;
            }
            // Desktop's title inputs (fallback-model/index.ts:89-145, :1376-1492).
            if let Some(code) = args["code"].as_str().filter(|s| !s.trim().is_empty()) {
                meta.code = Some(code.to_owned());
            }
            if let Some(url) = args["url"].as_str().filter(|s| !s.trim().is_empty()) {
                meta.url = Some(url.to_owned());
            }
            if let Some(q) = args["search_term"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                && meta.search_query.is_none()
            {
                meta.search_query = Some(q.to_owned());
            }
            if let Some(o) = args["offset"].as_i64() {
                meta.read_offset = Some(o);
            }
            if let Some(l) = args["limit"].as_i64() {
                meta.read_limit = Some(l);
            }
            if meta.context.is_empty()
                && let Some(c) = args["context"]
                    .as_str()
                    .or_else(|| args["preview"].as_str())
            {
                meta.context = c.to_owned();
            }
        }
        // tool.start / history rows carry the gateway's arg preview as `context`
        // (tui_gateway/tool_progress.py:297, session_history.py:339); Desktop merges it
        // into args (lib/chat-messages/tool-parts.ts:300-312).
        for key in ["context", "preview"] {
            if !field(p, key).is_empty() {
                meta.context = field(p, key).to_owned();
                break;
            }
        }
        let labels = super::labels::read(&p["labels"]);
        if !labels.is_empty() {
            meta.labels = labels;
        }
        if done {
            meta.started_at = None;
        } else {
            meta.started_at.get_or_insert_with(std::time::Instant::now);
        }
        if let Some(ms) = p["duration_ms"].as_u64() {
            meta.duration_ms = Some(ms);
        }
        // tool.complete carries `duration_s` (tui_gateway/tool_progress.py:345-348), which
        // Desktop shows as the row's duration (fallback-model/index.ts:750-758).
        if let Some(s) = p["duration_s"]
            .as_f64()
            .filter(|s| s.is_finite() && *s >= 0.)
        {
            meta.duration_ms = Some(((s * 1000.).round() as u64).max(1));
        }
        if !field(p, "inline_diff").is_empty() {
            meta.inline_diff = Some(field(p, "inline_diff").to_owned());
        } else if meta.inline_diff.is_none()
            && let Some(diff) = inline_diff_from_display_metadata(&p["display_metadata"])
        {
            meta.inline_diff = Some(diff);
        }
        if done {
            let raw_res = raw_result(p, history);
            let wrapped = raw_res
                .as_str()
                .filter(|_| history && p["content_truncated"] != true)
                .and_then(tool_result::payload);
            let parsed = wrapped
                .or_else(|| raw_res.as_str())
                .map(str::trim)
                .filter(|s| s.starts_with(['{', '[']))
                .and_then(|s| serde_json::from_str::<Value>(s).ok());
            let decoded = parsed.as_ref().unwrap_or(raw_res);
            let res_obj = decoded.is_object().then_some(decoded);
            if let Some(obj) = res_obj {
                if let Some(code) = obj["exit_code"]
                    .as_i64()
                    .or_else(|| obj["returncode"].as_i64())
                    .or_else(|| obj["status_code"].as_i64())
                {
                    meta.exit_code = Some(code);
                    if code != 0 {
                        meta.is_warning = true;
                    }
                }
                if let Some(out) = obj["stdout"].as_str().or_else(|| obj["output"].as_str()) {
                    meta.stdout = Some(out.to_owned());
                }
                if let Some(err) = obj["stderr"].as_str()
                    && !err.is_empty()
                {
                    meta.stderr = Some(err.to_owned());
                }
                if meta.inline_diff.is_none()
                    && let Some(d) = obj["inline_diff"]
                        .as_str()
                        .or_else(|| obj["diff"].as_str())
                        .filter(|s| !s.is_empty())
                {
                    meta.inline_diff = Some(d.to_owned());
                }
                if meta.name != "web_search"
                    && let Some(arr) = obj["results"]
                        .as_array()
                        .or_else(|| obj["hits"].as_array())
                        .or_else(|| obj["items"].as_array())
                {
                    meta.search_hits.clear();
                    for item in arr {
                        let url = item["url"]
                            .as_str()
                            .or_else(|| item["href"].as_str())
                            .or_else(|| item["link"].as_str())
                            .unwrap_or_default();
                        let title = item["title"]
                            .as_str()
                            .or_else(|| item["name"].as_str())
                            .unwrap_or_default();
                        let snippet = item["snippet"]
                            .as_str()
                            .or_else(|| item["description"].as_str())
                            .or_else(|| item["content"].as_str())
                            .unwrap_or_default();
                        if !url.is_empty() || !title.is_empty() {
                            meta.search_hits.push(SearchHit {
                                title: title.to_owned(),
                                url: url.to_owned(),
                                snippet: snippet.to_owned(),
                            });
                        }
                    }
                }
                if let Some(arr) = obj["responses"].as_array()
                    && meta.name == "clarify"
                {
                    meta.clarify_qa.clear();
                    meta.clarify_cancelled = field(obj, "outcome") == "cancelled";
                    for item in arr {
                        let q = field(item, "question").to_owned();
                        let ans = if let Some(a) = item["user_response"].as_array() {
                            a.iter()
                                .filter_map(Value::as_str)
                                .collect::<Vec<_>>()
                                .join(", ")
                        } else {
                            field(item, "user_response").to_owned()
                        };
                        let unanswered = field(item, "status") == "unanswered";
                        meta.clarify_qa.push((q, ans, unanswered));
                    }
                }
                if obj["success"] == false || obj["ok"] == false || !field(obj, "error").is_empty()
                {
                    meta.is_error = true;
                }
                if let Some(err_text) = obj["error"].as_str().filter(|s| !s.is_empty()) {
                    meta.detail = err_text.to_owned();
                } else if let Some(content) = obj["content"].as_str() {
                    meta.detail = content.to_owned();
                } else if let Some(output) = obj["output"].as_str() {
                    meta.detail = output.to_owned();
                } else if let Some(analysis) = obj["analysis"].as_str().filter(|s| !s.is_empty()) {
                    meta.detail = analysis.to_owned();
                } else if let Some(stdout) = obj["stdout"].as_str().filter(|s| !s.is_empty()) {
                    meta.detail = stdout.to_owned();
                } else if let Some(stderr) = obj["stderr"].as_str().filter(|s| !s.is_empty()) {
                    meta.detail = stderr.to_owned();
                }
            } else if let Some(s) = wrapped.or_else(|| raw_res.as_str())
                && !s.is_empty()
                && (meta.name != "web_search" || !decoded.is_array())
            {
                meta.detail = s.to_owned();
            }
            let top_err = field(p, "error");
            if p["is_error"] == true || !top_err.is_empty() {
                meta.is_error = true;
                if meta.detail.is_empty() && !top_err.is_empty() {
                    meta.detail = top_err.to_owned();
                }
            }
            if !raw_res.is_null() && raw_res.as_str() != Some("") {
                // The changed-files card reads a result object when the call's
                // arguments are on an earlier page. Do not JSON-quote it twice.
                meta.result_json = if parsed.is_some()
                    && (wrapped.is_some()
                        || matches!(meta.name.as_str(), "web_search" | "write_file"))
                {
                    wrapped.or_else(|| raw_res.as_str()).map(str::to_owned)
                } else if let Some(text) = wrapped {
                    serde_json::to_string(text).ok()
                } else {
                    serde_json::to_string(raw_res).ok()
                };
            }
            let result = meta
                .result_json
                .as_deref()
                .and_then(|r| serde_json::from_str::<Value>(r).ok())
                .unwrap_or(Value::Null);
            // Result fields win over the event's own notes (lib/tool-result-metadata.ts:19-34).
            let notes = metadata_record(&p["display_metadata"]);
            let record = tool_title::result_record(&result);
            let noted = |key: &str| {
                let own = &record[key];
                if own.is_null() { &notes[key] } else { own }
            };
            if let Some(s) = noted("duration_s").as_f64().filter(|s| *s >= 0.) {
                meta.duration_ms = Some(((s * 1000.).round() as u64).max(1));
            }
            if meta.exit_code.is_none() {
                meta.exit_code = notes["exit_code"].as_i64();
            }
            let flagged = p["is_error"] == true || !top_err.is_empty();
            meta.outcome = tool_title::tool_outcome(&meta.name, flagged, top_err, &result);
            meta.outcome_unknown = meta.outcome != tool_title::ToolOutcome::Success
                && tool_title::outcome_unknown(&result);
            meta.unanswered = history && raw_res.is_null() && !flagged;
            // Count badge and read_file line range (fallback-model/index.ts:104-117, :510-560).
            if let Some(obj) = res_obj {
                meta.count_label = if meta.outcome == tool_title::ToolOutcome::Error {
                    None
                } else {
                    tool_title::count_label(&meta.name, obj)
                };
                if let Some(content) = obj["content"].as_str() {
                    meta.read_lines = tool_title::read_result_lines(content);
                }
            } else if let Some(s) = raw_res.as_str()
                && !s.is_empty()
            {
                meta.read_lines = tool_title::read_result_lines(s);
            }
            if meta.name == "web_search" {
                tool_result::project_search(&mut meta, &result);
            }
        }
        if let Some(args) = args_obj
            && (args_non_empty || meta.args_json.is_none())
        {
            meta.args_json = serde_json::to_string(args).ok();
        }
        {
            let args = meta
                .args_json
                .as_deref()
                .and_then(|a| serde_json::from_str::<Value>(a).ok())
                .unwrap_or(Value::Null);
            let res = meta
                .result_json
                .as_deref()
                .and_then(|r| serde_json::from_str::<Value>(r).ok())
                .unwrap_or(Value::Null);
            meta.image_url = tool_title::tool_image_url(&args, &res);
            let image_path = field(p, "image_path");
            if meta.image_url.is_none() && done && !meta.is_error && !image_path.is_empty() {
                meta.image_url =
                    tool_title::tool_image_url(&Value::Null, &json!({"image_path": image_path}));
            }
        }
        if meta.name == "delegate_task" {
            let saved_args = meta
                .delegate_args
                .as_deref()
                .and_then(|s| serde_json::from_str::<Value>(s).ok());
            let effective_args = if args_non_empty {
                args_obj
            } else {
                saved_args.as_ref().or(args_obj)
            };
            let saved_res = done
                .then(|| {
                    meta.result_json
                        .as_deref()
                        .and_then(|s| serde_json::from_str::<Value>(s).ok())
                })
                .flatten();
            let raw_res = done
                .then(|| raw_result(p, history))
                .filter(|v| !v.is_null() && v.as_str() != Some(""))
                .or(saved_res.as_ref());
            let prev_rows = std::mem::take(&mut meta.delegate_rows);
            meta.delegate_rows = subagents::delegate_rows_from_call(
                effective_args,
                raw_res,
                done,
                &meta.tool_call_id,
            );
            subagents::preserve_started_at(&mut meta.delegate_rows, &prev_rows, done);
        }
        if status_stack::is_todo_tool_name(&meta.name) {
            let raw_res = done.then(|| raw_result(p, history));
            self.status_stack.apply_todo_event(
                args_obj,
                raw_res,
                p.get("todos"),
                p["revision"].as_u64(),
            );
        }
        let is_image_generate = meta.name == "image_generate";
        let is_error = meta.is_error;
        let status_name = if meta.name.is_empty() {
            "tool".to_owned()
        } else {
            meta.name.clone()
        };
        row.tool = Some(meta);
        if is_image_generate && done {
            let candidate = if history {
                generated_image_from_value(&p["content"])
            } else {
                generated_image_from_value(&p["result"])
                    .or_else(|| generated_image_from_value(&p["result_text"]))
            };
            if let Some(src) = candidate {
                row.media.push(RowMedia {
                    kind: "image",
                    src,
                    alt: "Generated image".into(),
                });
            } else if !is_error && let Some(idx) = old_idx {
                let raw_res = raw_result(p, history);
                if raw_res.is_null() || raw_res.as_str() == Some("") {
                    row.media = self.rows[idx].media.clone();
                }
            }
        }
        let written = if let Some(idx) = old_idx {
            let prev = &self.rows[idx];
            row.key = prev.key;
            row.durable = prev.durable;
            row.call = prev.call.clone();
            row.paired = prev.paired;
            if row.text == prev.text {
                row.preview = prev.preview;
            }
            row.durable_id = prev.durable_id;
            row.history_tool = prev.history_tool;
            row.created_at = prev.created_at;
            row.created_at_ms = prev.created_at_ms;
            row.after_hidden_prompt = prev.after_hidden_prompt;
            self.rows[idx] = row;
            idx
        } else {
            row.after_hidden_prompt = !history && self.boundary.opens(&self.rows);
            self.rows.push(row);
            self.rows.len() - 1
        };
        self.tools.record(&self.rows, written);
        // The running call is named by Desktop's catalog title ("Running command"),
        // never the raw tool id (i18n/en.ts:5084-5120).
        self.status = if !done {
            tool_title::tool_present_title(&status_name)
        } else if let Some(active) = self
            .tools
            .valid
            .then(|| self.tools.last_streaming(&self.rows))
            .flatten()
        {
            tool_title::tool_present_title(if active.tool_name.is_empty() {
                "tool"
            } else {
                &active.tool_name
            })
        } else {
            String::new()
        };
    }
}

#[cfg(test)]
#[path = "tool_tests.rs"]
mod tests;
