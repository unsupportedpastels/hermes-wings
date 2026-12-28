//! Which of the voice model's tool calls run: only those that finished, each once. A call in a
//! response the user interrupted must not start work. Desktop `lib/realtime-socket-tool-calls.ts`.

use std::collections::{HashSet, VecDeque};

use serde_json::{Value, json};

use super::{Action, squash};

const FINISHED_KEPT: usize = 64;

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Call {
    pub id: String,
    pub name: String,
    pub args: Value,
}

/// The hand-off a call stands for, its request, and what the model is told at once.
pub(super) fn handoff(name: &str, args: &Value) -> Option<(Action, Option<String>, Value)> {
    let (action, key, status) = match name {
        "ask_hermes" => (Action::Ask, "request", "working"),
        "steer_hermes" => (Action::Steer, "message", "steered"),
        "cancel_hermes" => (Action::Cancel, "", "cancelled"),
        _ => return None,
    };
    let request = args[key].as_str().map(squash).filter(|t| !t.is_empty());
    Some((action, request, json!({ "status": status })))
}

fn read(item: &Value) -> Option<Call> {
    let text = |key: &str| item[key].as_str().unwrap_or_default().to_owned();
    let args = match &item["arguments"] {
        Value::String(raw) => serde_json::from_str(raw).unwrap_or_default(),
        other => other.clone(),
    };
    let call = Call {
        id: text("call_id"),
        name: text("name"),
        args,
    };
    (!call.id.is_empty()).then_some(call)
}

#[derive(Debug, Default)]
pub(super) struct Calls {
    /// Calls whose response has not ended, with its id.
    pending: Vec<(String, Call)>,
    settled: HashSet<String>,
    finished: VecDeque<(String, String)>,
}

impl Calls {
    /// The arguments are complete, which does not yet say that the call stands.
    pub fn arguments(&mut self, event: &Value, response: &str) -> Option<Call> {
        let call = read(event).filter(|c| !self.settled.contains(&c.id))?;
        let ended = self.finished.iter().find(|(id, _)| id == response);
        if let Some((_, status)) = ended.filter(|_| !response.is_empty()) {
            let status = status.clone();
            return self.settle(call, &status);
        }
        self.pending.retain(|(_, c)| c.id != call.id);
        self.pending.push((response.to_owned(), call));
        None
    }

    pub fn item(&mut self, item: &Value, fallback: &str) -> Option<Call> {
        if item["type"] != "function_call" {
            return None;
        }
        let mut call = read(item).filter(|c| !self.settled.contains(&c.id))?;
        if let Some((_, known)) = self.pending.iter().find(|(_, c)| c.id == call.id) {
            if call.name.is_empty() {
                known.name.clone_into(&mut call.name);
            }
            if call.args.is_null() {
                call.args = known.args.clone();
            }
        }
        self.settle(call, item["status"].as_str().unwrap_or(fallback))
    }

    pub fn response(&mut self, response: &Value) -> Vec<Call> {
        let id = response["id"].as_str().unwrap_or_default();
        let status = response["status"].as_str().unwrap_or_default();
        if !id.is_empty() {
            self.finished.push_back((id.to_owned(), status.to_owned()));
            if self.finished.len() > FINISHED_KEPT {
                self.finished.pop_front();
            }
        }
        let items = response["output"].as_array().into_iter().flatten();
        let mut run: Vec<Call> = items.filter_map(|i| self.item(i, status)).collect();
        let pending = std::mem::take(&mut self.pending);
        let (over, open): (Vec<_>, Vec<_>) = pending
            .into_iter()
            .partition(|(r, _)| r.is_empty() || r == id);
        self.pending = open;
        for (_, call) in over {
            run.extend(self.settle(call, status));
        }
        run
    }

    fn settle(&mut self, call: Call, status: &str) -> Option<Call> {
        self.pending.retain(|(_, c)| c.id != call.id);
        let first = self.settled.insert(call.id.clone());
        (first && status == "completed").then_some(call)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(id: &str, status: &str) -> Value {
        json!({"type": "function_call", "call_id": id, "name": "ask_hermes",
               "arguments": "{\"request\": \" book  it \"}", "status": status})
    }

    #[test]
    fn only_finished_calls_run_and_only_once() {
        let mut c = Calls::default();
        assert_eq!(c.item(&call("cut", "incomplete"), ""), None);
        let ran = c.item(&call("a", "completed"), "").unwrap();
        let (action, request, _) = handoff(&ran.name, &ran.args).unwrap();
        assert_eq!((action, request.as_deref()), (Action::Ask, Some("book it")));
        let output = [call("a", "completed"), call("cut", "completed")];
        let done = json!({"id": "r", "status": "completed", "output": output});
        assert_eq!(c.response(&done), []);
        assert!(handoff("delete_everything", &json!({})).is_none());
    }

    #[test]
    fn a_call_known_by_its_arguments_waits_for_its_response() {
        let mut c = Calls::default();
        assert_eq!(c.arguments(&call("a", ""), "r1"), None);
        assert_eq!(c.arguments(&call("b", ""), "r2"), None);
        let ended = |id: &str, status: &str| json!({"id": id, "status": status});
        assert_eq!(c.response(&ended("r1", "completed"))[0].id, "a");
        assert_eq!(c.response(&ended("r2", "cancelled")), []);
        // Arguments that arrive after their response ended.
        assert_eq!(c.arguments(&call("late", ""), "r1").unwrap().id, "late");
        assert_eq!(c.arguments(&call("later", ""), "r2"), None);
    }
}
