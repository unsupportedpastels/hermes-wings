//! The whole output of a tool row the gateway first sent as a clipped preview.
use super::*;

/// How much of a tool row's output is on hand.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum OutputState {
    #[default]
    Whole,
    /// Only a preview; the rest can be loaded.
    Clipped,
    Loading,
    Failed,
}

impl Tab {
    /// Load state of `row`'s output.
    pub fn output_state(&self, row: &Row) -> OutputState {
        let Some(id) = row.durable.filter(|_| row.preview.is_some()) else {
            return OutputState::Whole;
        };
        let is_this = |kind: &Option<Kind>| matches!(kind, Some(Kind::Detail(d)) if *d == id);
        if is_this(&self.history.pending) {
            OutputState::Loading
        } else if is_this(&self.history.failed) {
            OutputState::Failed
        } else {
            OutputState::Clipped
        }
    }
}

/// Re-reads a tool row from its whole stored `content`, keeping what only the row knew.
pub(super) fn absorb(row: &mut Row, content: &str) {
    let Some(old) = row.tool.clone() else {
        return;
    };
    let args = old
        .args_json
        .as_deref()
        .and_then(|a| serde_json::from_str::<Value>(a).ok())
        .unwrap_or(Value::Null);
    let stored = json!({"messages": [{
        "role": "tool", "name": old.name, "tool_call_id": old.tool_call_id,
        "args": args, "content": content,
    }]});
    let Some(mut fresh) = Chat::snapshot(&stored)
        .rows
        .into_iter()
        .next()
        .and_then(|r| r.tool.clone())
    else {
        return;
    };
    fresh.duration_ms = fresh.duration_ms.or(old.duration_ms);
    let held = || old.inline_diff.as_deref().and_then(crate::ansi::owned_diff);
    fresh.inline_diff = fresh.inline_diff.take().or_else(held);
    fresh.local_device |= old.local_device;
    fresh.labels = old.labels;
    fresh.full_output = true;
    row.tool = Some(fresh);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whole_output_replaces_the_clipped_parse() {
        let clipped = r#"{"exit_code": 0, "output": "line 1\nline"#;
        let whole = r#"{"exit_code": 0, "output": "line 1\nline 2\nline 3", "duration_s": 1.5}"#;
        let stored = json!({"messages": [{
            "role": "tool", "name": "terminal", "tool_call_id": "c1",
            "args": {"command": "seq 3"}, "content": clipped,
        }]});
        let mut row = Chat::snapshot(&stored).rows.remove(0);
        assert_eq!(row.tool.as_ref().unwrap().stdout, None);
        absorb(&mut row, whole);
        let tool = row.tool.as_ref().unwrap();
        assert_eq!(tool.stdout.as_deref(), Some("line 1\nline 2\nline 3"));
        assert_eq!(tool.command.as_deref(), Some("seq 3"));
        assert_eq!(tool.duration_ms, Some(1500));
        assert!(tool.full_output);
    }

    #[test]
    fn output_state_follows_the_load() {
        let mut chat = Chat::default();
        let idx = chat.push("tool", "x".into());
        let mut row = chat.rows.remove(idx);
        let mut tab = Tab::default();
        assert_eq!(tab.output_state(&row), OutputState::Whole);
        (row.durable, row.preview) = (Some(7), Some(0));
        assert_eq!(tab.output_state(&row), OutputState::Clipped);
        tab.history.pending = Some(Kind::Detail(7));
        assert_eq!(tab.output_state(&row), OutputState::Loading);
        tab.history.pending = None;
        tab.history.failed = Some(Kind::Detail(7));
        assert_eq!(tab.output_state(&row), OutputState::Failed);
        tab.history.failed = Some(Kind::Detail(8));
        assert_eq!(tab.output_state(&row), OutputState::Clipped);
    }
}
