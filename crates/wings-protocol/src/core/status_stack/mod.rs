//! Composer status stack state: live & retained Todo checklists, background
//! processes (`process.list` / `process.kill`), active session control
//! (`session.control.read` / `session.control`), and preview artifact links.
//! Matches Desktop's `lib/todos.ts`, `store/composer-status.ts`,
//! `store/session-control.ts`, and `app/chat/composer/status-stack/index.tsx`.
use serde_json::Value;
use std::collections::{HashMap, HashSet};

mod background;
mod control;
mod control_save;
mod roster;
pub(in crate::core) use background::is_terminal_subagent_status;
pub use background::*;
pub use control::*;
pub use control_save::*;
pub use roster::*;

const MAX_TODOS: usize = 1_000;
const MAX_PREVIEWS: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TodoStatus {
    Pending,
    InProgress,
    Completed,
    Cancelled,
}

impl TodoStatus {
    fn parse(s: &str) -> Option<Self> {
        match s {
            "pending" => Some(Self::Pending),
            "in_progress" => Some(Self::InProgress),
            "completed" => Some(Self::Completed),
            "cancelled" => Some(Self::Cancelled),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TodoItem {
    pub id: String,
    pub content: String,
    pub parent: Option<String>,
    pub status: TodoStatus,
}

pub fn is_todo_tool_name(name: &str) -> bool {
    matches!(name, "todo_list" | "todo")
}

fn parse_todo_array(arr: &[Value]) -> Vec<TodoItem> {
    arr.iter()
        .filter_map(|item| {
            let obj = item.as_object()?;
            let status = TodoStatus::parse(obj.get("status")?.as_str()?)?;
            let id = obj
                .get("id")
                .and_then(|v| {
                    v.as_str()
                        .map(str::to_owned)
                        .or_else(|| v.as_i64().map(|n| n.to_string()))
                })
                .unwrap_or_default()
                .trim()
                .to_owned();
            let content = obj
                .get("content")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_owned();
            if id.is_empty() || content.is_empty() {
                return None;
            }
            let parent = obj
                .get("parent")
                .and_then(|v| {
                    v.as_str()
                        .map(str::to_owned)
                        .or_else(|| v.as_i64().map(|n| n.to_string()))
                })
                .map(|s| s.trim().to_owned())
                .filter(|p| !p.is_empty() && *p != id);
            Some(TodoItem {
                id,
                content,
                parent,
                status,
            })
        })
        .take(MAX_TODOS)
        .collect()
}

pub fn parse_todos(value: Option<&Value>) -> Option<Vec<TodoItem>> {
    parse_todos_depth(value?, 0)
}

fn parse_todos_depth(value: &Value, depth: usize) -> Option<Vec<TodoItem>> {
    if depth > 2 {
        return None;
    }
    if let Some(arr) = value.as_array() {
        return Some(parse_todo_array(arr));
    }
    if let Some(s) = value.as_str() {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return None;
        }
        let parsed = serde_json::from_str::<Value>(trimmed).ok()?;
        return parse_todos_depth(&parsed, depth + 1);
    }
    if let Some(obj) = value.as_object()
        && let Some(inner) = obj.get("todos")
    {
        return parse_todos_depth(inner, depth + 1);
    }
    None
}

struct TodoPatch {
    id: String,
    content: Option<String>,
    status: TodoStatus,
}

fn parse_patch_depth(value: &Value, depth: usize) -> Option<Vec<TodoPatch>> {
    if depth > 2 {
        return None;
    }
    if let Some(arr) = value.as_array() {
        let patches: Vec<TodoPatch> = arr
            .iter()
            .filter_map(|item| {
                let obj = item.as_object()?;
                let status = TodoStatus::parse(obj.get("status")?.as_str()?)?;
                let id = obj
                    .get("id")
                    .and_then(|v| {
                        v.as_str()
                            .map(str::to_owned)
                            .or_else(|| v.as_i64().map(|n| n.to_string()))
                    })
                    .unwrap_or_default()
                    .trim()
                    .to_owned();
                if id.is_empty() {
                    return None;
                }
                let content = obj
                    .get("content")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                Some(TodoPatch {
                    id,
                    content,
                    status,
                })
            })
            .take(MAX_TODOS)
            .collect();
        return Some(patches);
    }
    if let Some(s) = value.as_str() {
        let parsed = serde_json::from_str::<Value>(s.trim()).ok()?;
        return parse_patch_depth(&parsed, depth + 1);
    }
    if let Some(obj) = value.as_object()
        && let Some(inner) = obj.get("todos")
    {
        return parse_patch_depth(inner, depth + 1);
    }
    None
}

pub fn todo_tree(todos: &[TodoItem]) -> Vec<(&TodoItem, usize)> {
    let ids: HashSet<&str> = todos.iter().map(|t| t.id.as_str()).collect();
    let mut kids: HashMap<&str, Vec<&TodoItem>> = HashMap::new();
    let mut roots: Vec<&TodoItem> = Vec::new();
    for item in todos {
        if let Some(parent) = item.parent.as_deref()
            && ids.contains(parent)
            && parent != item.id
        {
            kids.entry(parent).or_default().push(item);
        } else {
            roots.push(item);
        }
    }
    let mut out = Vec::with_capacity(todos.len());
    let mut seen: HashSet<&str> = HashSet::with_capacity(ids.len());
    let mut stack: Vec<(&TodoItem, usize)> = Vec::new();
    for root in roots {
        stack.push((root, 0));
        while let Some((item, depth)) = stack.pop() {
            if !seen.insert(item.id.as_str()) {
                continue;
            }
            out.push((item, depth));
            if let Some(children) = kids.get(item.id.as_str()) {
                for kid in children.iter().rev() {
                    stack.push((kid, depth + 1));
                }
            }
        }
    }
    for item in todos {
        if seen.insert(item.id.as_str()) {
            out.push((item, 0));
        }
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackgroundState {
    Running,
    Done,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BackgroundProcess {
    pub id: String,
    pub title: String,
    pub state: BackgroundState,
    pub exit_code: Option<i64>,
    pub output: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreviewArtifact {
    pub id: String,
    pub label: String,
    pub target: String,
    pub cwd: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StatusStack {
    pub todos: Vec<TodoItem>,
    pub retained_todos: Vec<TodoItem>,
    pub todo_revision: Option<u64>,
    pub background: Vec<BackgroundProcess>,
    pub dismissed_background: HashSet<String>,
    pub control: SessionControlState,
    pub previews: Vec<PreviewArtifact>,
    pub dismissed_previews: HashSet<String>,
}

impl StatusStack {
    pub fn apply_todo_event(
        &mut self,
        args: Option<&Value>,
        result: Option<&Value>,
        todos_payload: Option<&Value>,
        revision: Option<u64>,
    ) {
        if let Some(rev) = revision
            && self.todo_revision.is_some_and(|cur| rev < cur)
        {
            return;
        }
        let next = parse_todos(todos_payload)
            .or_else(|| parse_todos(result))
            .or_else(|| {
                let a = args?;
                if a.get("merge").and_then(Value::as_bool) == Some(true) {
                    let patches = parse_patch_depth(a, 0)?;
                    if patches.is_empty() {
                        return None;
                    }
                    let mut merged = std::mem::take(&mut self.todos);
                    merged.truncate(MAX_TODOS);
                    let mut index: HashMap<String, usize> =
                        HashMap::with_capacity((merged.len() + patches.len()).min(MAX_TODOS));
                    for (i, item) in merged.iter().enumerate() {
                        index.entry(item.id.clone()).or_insert(i);
                    }
                    for patch in patches {
                        if let Some(&idx) = index.get(&patch.id) {
                            let existing = &mut merged[idx];
                            if let Some(c) = patch.content {
                                existing.content = c;
                            }
                            existing.status = patch.status;
                        } else if merged.len() < MAX_TODOS {
                            index.insert(patch.id.clone(), merged.len());
                            merged.push(TodoItem {
                                id: patch.id,
                                content: patch
                                    .content
                                    .unwrap_or_else(|| "(no description)".to_owned()),
                                parent: None,
                                status: patch.status,
                            });
                        }
                    }
                    Some(merged)
                } else {
                    parse_todos(Some(a))
                }
            });
        if let Some(list) = next {
            if let Some(rev) = revision {
                self.todo_revision = Some(rev);
            }
            if !list.is_empty() {
                self.retained_todos = list.clone();
            }
            self.todos = list;
        }
    }

    pub fn on_turn_finished(&mut self) {
        if !self.todos.is_empty() {
            self.retained_todos = self.todos.clone();
            self.todos.clear();
        }
    }

    pub fn apply_process_list(&mut self, v: &Value) {
        let arr = v
            .get("processes")
            .and_then(Value::as_array)
            .or_else(|| v.as_array());
        let Some(procs) = arr else {
            return;
        };
        let mut fresh: HashMap<String, BackgroundProcess> = HashMap::new();
        let mut fresh_order: Vec<String> = Vec::new();
        let mut reported = HashSet::new();
        for p in procs {
            let id = p
                .get("process_id")
                .or_else(|| p.get("session_id"))
                .or_else(|| p.get("id"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            if id.is_empty() {
                continue;
            }
            reported.insert(id.to_owned());
            if self.dismissed_background.contains(id) {
                continue;
            }
            let title = p
                .get("command")
                .or_else(|| p.get("title"))
                .or_else(|| p.get("label"))
                .and_then(Value::as_str)
                .and_then(|s| s.lines().next())
                .unwrap_or("")
                .trim()
                .to_owned();
            let status_str = p.get("status").and_then(Value::as_str);
            // Match Desktop `composer-status.ts:466-477`: real `tui_gateway` process.list rows
            // omit `running` and use `status: "exited"` vs `"running"` (or omitted = running).
            let running = match p.get("running").and_then(Value::as_bool) {
                Some(b) => b,
                None => !matches!(
                    status_str,
                    Some(
                        "exited"
                            | "done"
                            | "completed"
                            | "failed"
                            | "killed"
                            | "stopped"
                            | "timeout"
                            | "error"
                            | "interrupted"
                            | "cancelled"
                            | "canceled"
                    )
                ),
            };
            let exit_code = p
                .get("exit_code")
                .or_else(|| p.get("returncode"))
                .and_then(Value::as_i64);
            let state = if running {
                BackgroundState::Running
            } else if exit_code.is_some_and(|c| c != 0)
                || matches!(status_str, Some("failed" | "timeout" | "error"))
            {
                BackgroundState::Failed
            } else {
                BackgroundState::Done
            };
            let output = p
                .get("output_tail")
                .or_else(|| p.get("output"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            if !fresh.contains_key(id) {
                fresh_order.push(id.to_owned());
            }
            fresh.insert(
                id.to_owned(),
                BackgroundProcess {
                    id: id.to_owned(),
                    title,
                    state,
                    exit_code,
                    output,
                },
            );
        }
        // Layout-stable reconcile (`composer-status.ts:532-539`): keep existing row order,
        // update in place, append newly appeared processes.
        let mut next = Vec::with_capacity(fresh.len());
        for old in &self.background {
            if let Some(updated) = fresh.remove(&old.id) {
                next.push(updated);
            }
        }
        for id in fresh_order {
            if let Some(added) = fresh.remove(&id) {
                next.push(added);
            }
        }
        self.dismissed_background.retain(|id| reported.contains(id));
        self.background = next;
    }

    pub fn dismiss_background(&mut self, id: &str) {
        if id.is_empty() {
            return;
        }
        self.dismissed_background.insert(id.to_owned());
        self.background.retain(|p| p.id != id);
    }

    pub fn add_preview(&mut self, id: String, label: String, target: String, cwd: String) {
        if id.is_empty() || target.is_empty() || self.dismissed_previews.contains(&id) {
            return;
        }
        if let Some(existing) = self.previews.iter_mut().find(|p| p.id == id) {
            existing.label = label;
            existing.target = target;
            existing.cwd = cwd;
        } else {
            if self.previews.len() >= MAX_PREVIEWS {
                self.previews
                    .drain(..self.previews.len() + 1 - MAX_PREVIEWS);
            }
            self.previews.push(PreviewArtifact {
                id,
                label,
                target,
                cwd,
            });
        }
    }

    pub fn dismiss_preview(&mut self, id: &str) {
        if id.is_empty() {
            return;
        }
        self.dismissed_previews.insert(id.to_owned());
        self.previews.retain(|p| p.id != id);
    }

    pub fn visible_previews(&self) -> Vec<&PreviewArtifact> {
        let has_running_bg = self
            .background
            .iter()
            .any(|p| p.state == BackgroundState::Running);
        self.previews
            .iter()
            .filter(|p| has_running_bg || !is_localhost_preview(&p.target))
            .collect()
    }
}

fn is_localhost_preview(target: &str) -> bool {
    let lower = target.to_ascii_lowercase();
    lower.contains("localhost") || lower.contains("127.0.0.1") || lower.contains("0.0.0.0")
}

pub fn format_cadence(seconds: u64) -> String {
    if seconds == 0 {
        return "self-paced".to_owned();
    }
    if seconds >= 3600 && seconds.is_multiple_of(3600) {
        format!("every {}h", seconds / 3600)
    } else if seconds >= 60 && seconds.is_multiple_of(60) {
        format!("every {}m", seconds / 60)
    } else {
        format!("every {seconds}s")
    }
}

#[cfg(test)]
mod tests {
    use super::TodoStatus::{Completed, InProgress, Pending};
    use super::{MAX_TODOS, StatusStack, TodoItem, TodoStatus, parse_todos, todo_tree};
    use serde_json::{Value, json};

    fn item(id: &str, content: &str, parent: Option<&str>, status: TodoStatus) -> TodoItem {
        TodoItem {
            id: id.to_owned(),
            content: content.to_owned(),
            parent: parent.map(str::to_owned),
            status,
        }
    }

    fn merge(stack: &mut StatusStack, todos: Value, rev: u64) {
        let a = json!({"merge": true, "todos": todos});
        stack.apply_todo_event(Some(&a), None, None, Some(rev));
    }

    #[test]
    fn todo_merge_caps_and_preserves_order_and_semantics() {
        let mut stack = StatusStack {
            todos: vec![
                item("dup", "first", None, Pending),
                item("keep", "orig", Some("dup"), Pending),
                item("dup", "second", None, Pending),
                item("tail", "stay", None, Pending),
            ],
            ..Default::default()
        };
        let before = stack.todos.clone();
        merge(&mut stack, json!([]), 2);
        merge(&mut stack, json!([{"id": ""}]), 2);
        assert_eq!(stack.todos, before);
        assert_eq!(stack.todo_revision, None);

        let mut patches = vec![
            json!({"id": "dup", "status": "completed"}),
            json!({"id": "keep", "content": "updated", "status": "in_progress"}),
            json!({"id": "n-0", "status": "pending"}),
        ];
        for i in 1..=(MAX_TODOS - 4) {
            patches.push(json!({"id": format!("n-{i}"), "content": "c", "status": "pending"}));
        }
        assert_eq!(patches.len(), MAX_TODOS - 1);
        // Inside the patch cap after hitting MAX_TODOS: update applies, new items drop.
        patches.push(json!({"id": "n-0", "status": "completed"}));
        // Beyond the MAX_TODOS patch cap: ignored.
        patches.push(json!({"id": "tail", "status": "cancelled"}));
        for i in 0..4_000 {
            patches.push(json!({"id": format!("extra-{i}"), "content": "x", "status": "pending"}));
        }
        merge(&mut stack, Value::Array(patches), 3);

        assert_eq!(stack.todo_revision, Some(3));
        assert_eq!(stack.todos.len(), MAX_TODOS);
        assert_eq!(stack.retained_todos, stack.todos);
        assert_eq!(
            stack.todos[..5],
            [
                item("dup", "first", None, Completed),
                item("keep", "updated", Some("dup"), InProgress),
                item("dup", "second", None, Pending),
                item("tail", "stay", None, Pending),
                item("n-0", "(no description)", None, Completed),
            ]
        );
        for i in 1..(MAX_TODOS - 4) {
            assert_eq!(stack.todos[4 + i].id, format!("n-{i}"));
        }

        let raw: Vec<Value> = (0..MAX_TODOS + 200)
            .map(|i| json!({"id": i.to_string(), "content": "x", "status": "pending"}))
            .collect();
        let parsed = parse_todos(Some(&Value::Array(raw))).expect("parsed");
        assert!(parsed.len() == MAX_TODOS && parsed[MAX_TODOS - 1].id == "999");

        stack
            .todos
            .extend((0..10).map(|i| item(&format!("over-{i}"), "o", None, Pending)));
        let tail = json!([
            {"id": "tail", "status": "completed"},
            {"id": "overflow-new", "content": "nope", "status": "pending"},
        ]);
        merge(&mut stack, tail, 4);
        assert!(stack.todos.len() == MAX_TODOS && stack.retained_todos.len() == MAX_TODOS);
        assert!(
            stack.todos[3].status == Completed
                && !stack.todos.iter().any(|t| t.id == "overflow-new")
        );
    }

    #[test]
    fn todo_tree_iterative_order_cycles_and_deep_chain_on_512k_stack() {
        let spec = "r:,c1:r,c2:r,dup:r,c1a:c1,dup:c1,c2a:c2,self:self,ca:cb,cb:ca";
        let todos: Vec<TodoItem> = spec
            .split(',')
            .map(|pair| {
                let (id, p) = pair.split_once(':').expect("pair");
                item(id, id, (!p.is_empty()).then_some(p), Pending)
            })
            .collect();
        let got: Vec<String> = todo_tree(&todos)
            .into_iter()
            .map(|(t, d)| format!("{}:{d}", t.id))
            .collect();
        assert_eq!(
            got.join(","),
            "r:0,c1:1,c1a:2,dup:2,c2:1,c2a:2,self:0,ca:0,cb:0"
        );

        std::thread::Builder::new()
            .stack_size(512 * 1024)
            .spawn(|| {
                let chain: Vec<TodoItem> = (0..2_000usize)
                    .rev()
                    .map(|i| {
                        item(
                            &i.to_string(),
                            "",
                            i.checked_sub(1).map(|n| n.to_string()).as_deref(),
                            Pending,
                        )
                    })
                    .collect();
                let flat = todo_tree(&chain);
                assert_eq!(flat.len(), 2_000);
                for (d, (node, got_d)) in flat.into_iter().enumerate() {
                    assert!(got_d == d && node.id == d.to_string());
                }
            })
            .expect("spawn")
            .join()
            .expect("deep todo_tree must not overflow 512 KiB stack");
    }

    #[test]
    fn add_preview_caps_and_updates_in_place() {
        let (mut s, cap) = (StatusStack::default(), super::MAX_PREVIEWS);
        s.dismiss_preview("gone");
        for i in 0..(cap + 5) {
            s.add_preview(format!("p-{i}"), "l".into(), "u".into(), String::new());
        }
        s.add_preview("p-5".into(), "upd".into(), "u".into(), String::new());
        s.add_preview("gone".into(), "x".into(), "u".into(), String::new());
        s.add_preview(String::new(), "x".into(), "u".into(), String::new());
        assert!(s.previews.len() == cap && s.previews[0].id == "p-5");
        assert!(s.previews[0].label == "upd" && s.previews[cap - 1].id == format!("p-{}", cap + 4));
    }
}
