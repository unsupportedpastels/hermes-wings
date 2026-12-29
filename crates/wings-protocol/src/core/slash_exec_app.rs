//! Slash commands the gateway refuses as text because the app carries them out
//! (`slash-session-commands.ts`, `slash-desktop-commands.ts`).
use super::rewind::{PendingRewind, RewindStage};
use super::slash_exec::SlashExec;
use super::*;

const UNDO_USAGE: &str = "usage: /undo [N]";
const RETRY_UNSUPPORTED: &str = "/retry: retry does not support media or unknown content parts";
const COMPACTION_MARKERS: [&str; 3] = [
    "[CONTEXT COMPACTION",
    "[CONTEXT SUMMARY]:",
    "[END OF PRIOR CONTEXT",
];
const HISTORY_PREVIEW: usize = 400;
const DEFAULT_CDP: &str = "http://127.0.0.1:9222";
/// Settings `/config` may show (`CONFIG_ALLOWED`); `None` shows the whole section.
const CONFIG_SHOWN: [(&str, Option<&[&str]>); 5] = [
    ("display", None),
    ("approvals", None),
    ("paste_collapse_threshold", None),
    ("paste_collapse_char_threshold", None),
    ("voice", Some(&["record_key", "submit_mode"])),
];

/// A command only the app can carry out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AppCommand {
    /// `/profile [name]`: names the agent, or starts new chats with another one.
    Profile(String),
    /// `/wake [on|off|status]`.
    Wake(String),
}

/// `/undo` or `/retry`, between its requests.
#[derive(Clone, Debug)]
pub(super) struct Cut {
    session: String,
    turns: usize,
    retry: bool,
    row: u64,
    content: Value,
}

/// A cut whose answer never came. Sent again as it was, the gateway answers with the first receipt.
#[derive(Clone, Debug)]
pub(super) struct KeptCut {
    cut: Cut,
    params: Value,
}

pub(super) enum AppOp {
    /// Reading the chat as the gateway has it now, to find the turn.
    Find(Cut),
    Cut(Cut),
    /// Asking which files the undone turns changed.
    Hint {
        session: String,
        done: String,
    },
    Agents,
    Processes(Vec<Value>),
    Config,
    History,
    Browser(&'static str),
}

/// Text of a stored prompt; `None` when it holds more than text.
fn plain_text(content: &Value) -> Option<String> {
    let one = std::slice::from_ref(content);
    let parts = content.as_array().map_or(one, Vec::as_slice);
    let mut text = String::new();
    for part in parts {
        let typed = matches!(field(part, "type"), "input_text" | "output_text" | "text");
        text += match part.as_str() {
            Some(s) => s,
            None if typed && part.as_object().is_some_and(|o| o.len() == 2) => {
                part["text"].as_str()?
            }
            None => return None,
        };
    }
    Some(if text.trim().is_empty() {
        String::new()
    } else {
        text
    })
}

fn row_content(row: &Value) -> Value {
    let both = [&row["content"], &row["text"]];
    both.into_iter()
        .find(|v| !v.is_null())
        .cloned()
        .unwrap_or_default()
}

/// The `turns`-th newest prompt a person wrote that is still part of the conversation.
fn turn_from_end(rows: &[Value], turns: usize) -> Option<(u64, Value)> {
    let prompt = |row: &&Value| {
        let kind = field(row, "display_kind");
        let content = row_content(row);
        let text = content.as_str().unwrap_or_default();
        row["role"] == "user"
            && (kind.is_empty() || kind == "steer")
            && row["row_id"].as_u64().is_some()
            && row["archived"] != true
            && !COMPACTION_MARKERS.iter().any(|m| text.contains(m))
    };
    let row = rows
        .iter()
        .rev()
        .filter(prompt)
        .nth(turns.checked_sub(1)?)?;
    Some((row["row_id"].as_u64()?, row_content(row)))
}

fn secret_key(key: &str) -> bool {
    const WHOLE: &str = "apikey|api_key|key|auth|cookie|token|access_token|refresh_token|id_token|secret|client_secret|password|passwd|authorization|private_key|bearer|jwt";
    const ENDS: &str = "_api_key|_token|_secret|_password|_key|_access_key";
    let key = key.to_ascii_lowercase().replace('-', "_");
    WHOLE.split('|').any(|w| key == w) || ENDS.split('|').any(|e| key.ends_with(e))
}

/// Drops `user:password@` from every address in `text`.
fn without_login(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find("://") {
        let (head, tail) = rest.split_at(at + 3);
        out.push_str(head);
        let end = tail
            .find(|c: char| c.is_whitespace() || matches!(c, '/' | '?' | '#'))
            .unwrap_or(tail.len());
        rest = tail[..end].rfind('@').map_or(tail, |i| &tail[i + 1..]);
    }
    out + rest
}

fn scrub(value: &Value) -> Value {
    match value {
        Value::String(s) => json!(without_login(s)),
        Value::Array(items) => items.iter().map(scrub).collect(),
        Value::Object(map) => {
            let kept = map.iter().filter(|(k, _)| !secret_key(k));
            Value::Object(kept.map(|(k, v)| (k.clone(), scrub(v))).collect())
        }
        other => other.clone(),
    }
}

fn config_lines(value: &Value, indent: &str, path: &str, out: &mut Vec<String>) {
    let Some(map) = value.as_object() else {
        return;
    };
    for (key, child) in map {
        let here = format!("{path}{key}");
        if secret_key(key) && here != "voice.record_key" {
            continue;
        }
        if child.as_object().is_some_and(|o| !o.is_empty()) {
            out.push(format!("{indent}{key}:"));
            config_lines(child, &format!("{indent}  "), &format!("{here}."), out);
        } else if !child.is_object() {
            let shown = scrub(child);
            let text = shown
                .as_str()
                .map_or_else(|| shown.to_string(), str::to_owned);
            out.push(format!("{indent}{key}: {text}"));
        }
    }
}

/// `/config`: only the sections that are safe to show, whatever the server sent.
fn config_text(config: &Value) -> String {
    let mut shown = serde_json::Map::new();
    for (key, only) in CONFIG_SHOWN {
        let value = match only {
            None => config[key].clone(),
            Some(names) => {
                let section = config[key].as_object();
                let kept = section.into_iter().flatten();
                let kept = kept.filter(|(k, _)| names.contains(&k.as_str()));
                Value::Object(kept.map(|(k, v)| (k.clone(), v.clone())).collect())
            }
        };
        if !value.is_null() {
            shown.insert(key.to_owned(), value);
        }
    }
    let mut lines = Vec::new();
    config_lines(&Value::Object(shown), "", "", &mut lines);
    if lines.is_empty() {
        lines.push("(defaults)".into());
    }
    format!(
        "Configuration (display, approvals, paste and voice settings; everything else is not shown):\n{}\n\nChange settings in Settings, or edit config.yaml with `hermes config edit` on the machine running Hermes.",
        lines.join("\n")
    )
}

fn agents_text(agents: &[Value], processes: &[Value]) -> String {
    let running = |p: &&Value| matches!(field(p, "status"), "" | "running");
    let running: Vec<_> = processes.iter().filter(running).collect();
    let mut lines = Vec::new();
    if !agents.is_empty() {
        lines.push(format!("Subagents ({}):", agents.len()));
    }
    let first = |options: [&str; 2], or: &str| -> String {
        let found = options.into_iter().find(|s| !s.is_empty());
        found.unwrap_or(or).to_owned()
    };
    for a in agents {
        let depth = a["depth"].as_u64().unwrap_or(1).clamp(1, 16) as usize;
        let tools = a["tool_count"].as_u64().filter(|n| *n > 0);
        let tools = tools.map_or_else(String::new, |n| format!(" · {n} tool calls"));
        let status = first([field(a, "status"), ""], "running");
        let goal = first([field(a, "goal"), field(a, "subagent_id")], "subagent");
        lines.push(format!(
            "{}- [{status}] {goal}{tools}",
            "  ".repeat(depth - 1)
        ));
    }
    if !running.is_empty() {
        lines.push(format!("Background processes ({}):", running.len()));
    }
    for p in running {
        let line = format!("- {} {}", field(p, "session_id"), field(p, "command"));
        lines.push(line.trim_end().to_owned());
    }
    if lines.is_empty() {
        lines.push("No active subagents or background processes in this chat.".into());
    }
    lines.join("\n")
}

fn history_text(rows: &[Row]) -> String {
    let mut lines = vec![String::new()];
    for row in rows {
        let who = match row.role {
            "user" => "You",
            "assistant" | "model" => "Agent",
            _ => continue,
        };
        let text = row.text.trim();
        if !text.is_empty() {
            let cut = text.char_indices().nth(HISTORY_PREVIEW).map(|(i, _)| i);
            let shown = cut.map_or_else(|| text.to_owned(), |i| format!("{}…", &text[..i]));
            lines.push(format!("{who}: {shown}"));
        }
    }
    if lines.len() == 1 {
        return "No messages yet.".into();
    }
    lines[0] = format!("Conversation history ({} messages):", lines.len() - 1);
    lines.join("\n")
}

impl Client {
    fn gateway_is_here(&self) -> bool {
        let url = self.gateway_url().and_then(|u| url::Url::parse(u).ok());
        url.is_some_and(|u| crate::http_proxy::is_loopback_url(&u))
            && !self.gateway_url().is_some_and(crate::ssh_remote::is_ssh)
    }

    /// Commands that need no chat. True when `name` was one.
    pub(super) fn app_slash(&mut self, name: &str, arg: &str) -> bool {
        let here = self.gateway_is_here();
        let sub = arg.split_whitespace().next().unwrap_or_default();
        let sub = sub.to_ascii_lowercase();
        let packaged = |verb: &str| match (verb, here) {
            ("export", true) => {
                "Wings cannot package an agent. Run `hermes profile export` in a terminal."
            }
            (_, true) => {
                "Wings cannot install an agent archive. Run `hermes profile import <archive>` in a terminal."
            }
            ("export", false) => {
                "/export packages an agent from the machine running Hermes, which is not this computer. Run `hermes profile export` on that machine."
            }
            _ => {
                "/import installs an agent on the machine running Hermes, which is not this computer. Run `hermes profile import <archive>` on that machine."
            }
        };
        match name {
            "profile" => self.replays.app.push(AppCommand::Profile(arg.trim().to_owned())),
            "wake" if !matches!(&*sub, "" | "on" | "off" | "status") => {
                self.sys("usage: /wake [on|off|status]");
            }
            "wake" => self.replays.app.push(AppCommand::Wake(sub)),
            "pet" | "hatch" => self.sys(
                "Wings has no pets. Choose or hatch one in Hermes Desktop.",
            ),
            "export" | "import" => self.sys(packaged(name)),
            "backup" if matches!(&*sub, "export" | "import") => self.sys(packaged(&sub)),
            "backup" => self.sys(
                "usage: /backup export [agent] | /backup import — /backup snapshot runs in the terminal",
            ),
            "timestamps" => self.slash_timestamps(&arg.trim().to_ascii_lowercase()),
            _ => return false,
        }
        true
    }

    fn slash_timestamps(&mut self, word: &str) {
        self.display_timestamps = match word {
            "on" => true,
            "off" => false,
            "" | "toggle" => !self.display_timestamps,
            "status" => self.display_timestamps,
            _ => return self.sys("usage: /timestamps [on|off|status]"),
        };
        if word == "status" {
            let on = if self.display_timestamps { "on" } else { "off" };
            self.sys(format!(
                "Timestamps: {on} (this window; set display.timestamps in config.yaml to keep it)"
            ));
        }
    }

    fn app_rpc(&mut self, op: AppOp, method: &str, params: Value) {
        self.slash_rpc(SlashExec::App(Box::new(op)), method, params);
    }

    /// Commands about the open chat. True when `name` was one.
    pub(super) fn session_slash(&mut self, name: &str, arg: &str) -> bool {
        let session = json!({"session_id": self.chat.id});
        match name {
            // An older gateway has no fenced rewind and runs these itself.
            "undo" | "retry" if !self.reader.modern => return false,
            "undo" => {
                let digits = arg.chars().all(|c| c.is_ascii_digit());
                match arg.parse::<usize>() {
                    _ if arg.is_empty() => self.start_cut(1, false),
                    Ok(n) if n > 0 && digits && !arg.starts_with('0') => self.start_cut(n, false),
                    _ => self.sys(UNDO_USAGE),
                }
            }
            "retry" => self.start_cut(1, true),
            "agents" | "tasks" => self.app_rpc(AppOp::Agents, "subagent.list", session),
            "config" => {
                let params = json!({"session_id": self.chat.id, "key": "full"});
                self.app_rpc(AppOp::Config, "config.get", params);
            }
            "history" => self.app_rpc(
                AppOp::History,
                "session.resume",
                json!({"session_id": self.chat.id, "source": "desktop"}),
            ),
            "browser" => self.slash_browser(arg),
            _ => return false,
        }
        true
    }

    fn slash_browser(&mut self, arg: &str) {
        let mut words = arg.split_whitespace();
        let action = words.next().unwrap_or("status").to_ascii_lowercase();
        let action = match &*action {
            "status" => "status",
            "connect" => "connect",
            "disconnect" => "disconnect",
            _ => {
                return self.sys(
                    "usage: /browser [connect|disconnect|status] [url] · persistent: set browser.cdp_url in config.yaml",
                );
            }
        };
        if action != "status" && !self.gateway_is_here() {
            return self.sys(
                "/browser connect manages a Chromium-family browser on the machine running Hermes — only available when connected to the local machine.",
            );
        }
        let mut params = json!({"action": action, "session_id": self.chat.id});
        if action == "connect" {
            let url = words.collect::<Vec<_>>().join(" ");
            let url = if url.is_empty() { DEFAULT_CDP } else { &url };
            self.sys(format!(
                "checking Chromium-family browser remote debugging at {url}..."
            ));
            params["url"] = json!(url);
        }
        self.app_rpc(AppOp::Browser(action), "browser.manage", params);
    }

    fn start_cut(&mut self, turns: usize, retry: bool) {
        // An earlier cut that was never answered is settled first: it may have happened.
        let kept = self.replays.kept_cut.take();
        if let Some(mut kept) = kept.filter(|k| k.cut.session == self.chat.id) {
            kept.cut.retry = retry;
            return self.send_cut(kept);
        }
        let cut = Cut {
            session: self.chat.id.clone(),
            turns,
            retry,
            row: 0,
            content: Value::Null,
        };
        // The gateway's copy decides which turn is last, not this window's.
        let params = json!({"session_id": self.chat.id, "source": "desktop"});
        self.app_rpc(AppOp::Find(cut), "session.resume", params);
    }

    fn send_cut(&mut self, kept: KeptCut) {
        let (cut, params) = (kept.cut.clone(), kept.params.clone());
        self.replays.kept_cut = Some(kept);
        self.app_rpc(AppOp::Cut(cut), "session.mutate", params);
    }

    pub(super) fn app_op_receipt(&mut self, op: AppOp, v: &Value) {
        let current = |c: &Self, session: &str| c.chat.id == session;
        match op {
            AppOp::Find(cut) if current(self, &cut.session) => self.found_turn(cut, v),
            AppOp::Cut(cut) if current(self, &cut.session) => self.cut_done(cut, v),
            AppOp::Hint { session, done } if current(self, &session) => {
                let hint = field(&v["undo_hint"], "text");
                let text = if hint.is_empty() {
                    done
                } else {
                    format!("{done}\n{hint}")
                };
                self.reload_after_rollback(text);
            }
            AppOp::Find(_) | AppOp::Cut(_) | AppOp::Hint { .. } => {}
            AppOp::Agents => {
                let agents = array(&v["subagents"]).to_vec();
                let params = json!({"session_id": self.chat.id});
                self.app_rpc(AppOp::Processes(agents), "process.list", params);
            }
            AppOp::Processes(agents) => {
                self.sys(agents_text(&agents, array(&v["processes"])));
            }
            AppOp::Config => self.sys(config_text(&v["config"])),
            AppOp::History => self.sys(history_text(&Chat::snapshot(v).rows)),
            AppOp::Browser(action) => self.browser_receipt(action, v),
        }
    }

    fn browser_receipt(&mut self, action: &str, v: &Value) {
        for line in array(&v["messages"]).iter().filter_map(Value::as_str) {
            self.sys(line);
        }
        let url = match field(v, "url") {
            "" => "(url unavailable)",
            url => url,
        };
        match (action, v["connected"] == true) {
            ("status", true) => self.sys(format!("browser connected: {url}")),
            ("status", false) => self.sys(
                "browser not connected (try /browser connect <url> or set browser.cdp_url in config.yaml)",
            ),
            ("disconnect", _) => self.sys("browser disconnected"),
            (_, true) => self.sys(format!(
                "Browser connected to live Chromium-family browser via CDP\nEndpoint: {url}\nnext browser tool call will use this CDP endpoint"
            )),
            _ => {}
        }
    }

    /// The chat may have been cut without an answer: then its words exist only here.
    pub(super) fn keep_cut(&mut self, cut: &Cut) {
        if let Some(text) = plain_text(&cut.content).filter(|t| !t.is_empty()) {
            self.keep_rerun(uuid(), text, Vec::new(), cut.row);
        }
    }

    fn nothing_to(&mut self, cut: &Cut) {
        let verb = if cut.retry { "retry" } else { "undo" };
        self.sys(format!("nothing to {verb}"));
    }

    fn found_turn(&mut self, mut cut: Cut, v: &Value) {
        let Some((row, content)) = turn_from_end(array(&v["messages"]), cut.turns) else {
            return self.nothing_to(&cut);
        };
        if cut.retry {
            match plain_text(&content) {
                None => return self.sys(RETRY_UNSUPPORTED),
                Some(text) if text.is_empty() => return self.nothing_to(&cut),
                Some(text) if !self.gate_open() => return self.gated_retry(row, text),
                Some(_) => {}
            }
        }
        (cut.row, cut.content) = (row, content);
        let of = |key: &str, ours: u64| v[key].as_u64().unwrap_or(ours);
        let params = json!({
            "session_id": cut.session,
            "request_id": uuid(),
            "operation": "rewind",
            "expected_revision": of("revision", self.chat.revision),
            "expected_generation": of("execution_generation", self.chat.generation),
            "payload": { "target_message_id": row },
        });
        self.send_cut(KeptCut { cut, params });
    }

    /// With plugins in front, the words pass them before anything is cut.
    fn gated_retry(&mut self, row: u64, text: String) {
        let at = self.chat.rows.iter().position(|r| r.durable == Some(row));
        match at {
            Some(at) => self.gated_rewind(at, text, "regenerate"),
            None => self.sys("This chat has changed. Open it again, then run /retry."),
        }
    }

    fn cut_done(&mut self, cut: Cut, v: &Value) {
        self.replays.kept_cut = None;
        let count = v["rewound_count"].as_u64().unwrap_or(1);
        if v["status"] == "nothing" || count == 0 {
            return self.nothing_to(&cut);
        }
        // A copy kept when an earlier answer was lost is not needed any more.
        self.sends_landed(&[queue::delivery::row_mark(cut.row)].into());
        self.chat.info(v);
        self.note_own_rewind();
        let target = &v["target_message"];
        let content = [&target["content"], &cut.content];
        let content = content.into_iter().find(|c| !c.is_null());
        let text = content.and_then(plain_text).unwrap_or_default();
        let from = |r: &Row| r.durable.is_some_and(|id| id >= cut.row);
        let last = || {
            let mut prompts = self.chat.rows.iter().enumerate();
            prompts.rfind(|(_, r)| r.role == "user").map(|(i, _)| i)
        };
        let at = self.chat.rows.iter().position(from);
        let at = at.or_else(|| last().filter(|_| cut.turns == 1));
        let at = at.unwrap_or(self.chat.rows.len());
        if cut.retry && !self.gate_open() {
            // Cut before the plugins were there: the words wait for the user in the message box.
            self.chat.rows.truncate(at);
            self.recover_edit_draft(text);
            self.error = send_gate::SEND_STOPPED_ERROR.into();
            return;
        }
        if cut.retry {
            return self.submit_rewind(PendingRewind {
                stage: RewindStage::Mutate,
                binding: self.binding,
                session: cut.session,
                request_id: uuid(),
                target_message_id: cut.row,
                prefix_len: at,
                text,
                submission: uuid(),
                files: None,
                edited: false,
            });
        }
        self.chat.rows.truncate(at);
        self.recover_edit_draft(text);
        let s = if count == 1 { "" } else { "s" };
        let done = format!("undid {count} message{s} — the removed message is in the composer");
        let hint = AppOp::Hint {
            session: cut.session.clone(),
            done,
        };
        // Undo never touches files; the gateway names those the undone turns changed.
        let mut params = json!({"session_id": cut.session, "undo_message_id": cut.row});
        match target["timestamp"].as_f64() {
            Some(since) => {
                params["undo_since"] = json!(since);
                self.app_rpc(hint, "rollback.list", params);
            }
            None => self.app_op_receipt(hint, &Value::Null),
        }
    }

    pub(super) fn app_op_failed(&mut self, op: AppOp, message: &str) {
        let lost = message.ends_with("outcome unknown");
        let cut = match op {
            AppOp::Hint { .. } => return self.app_op_receipt(op, &Value::Null),
            AppOp::Cut(cut) => {
                if lost {
                    self.refresh_chat();
                    self.keep_cut(&cut);
                } else {
                    self.replays.kept_cut = None;
                }
                Some(cut)
            }
            AppOp::Find(cut) => Some(cut),
            _ => None,
        };
        let lower = message.to_ascii_lowercase();
        if let Some(cut) = cut
            && (lower.contains("session_busy") || lower.contains("session busy"))
        {
            let verb = if cut.retry { "retry" } else { "undo" };
            return self.sys(if lower.contains("compress") {
                format!("chat busy — a /compress is running; run /{verb} when it finishes.")
            } else {
                format!("chat busy — Hermes is still replying. Stop the current reply first, then run /{verb}.")
            });
        }
        let message = self.plain_reason(Asked::Change, message);
        self.sys(format!("error: {message}"));
    }
}

#[cfg(test)]
#[path = "slash_exec_app_tests.rs"]
mod tests;
