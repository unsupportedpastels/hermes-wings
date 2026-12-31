//! Slash commands: local actions, gateway RPCs, `slash.exec`, `command.dispatch`, `/<skill>`.
use super::*;
#[path = "slash_exec_steer.rs"]
mod steer;
#[path = "session_yolo.rs"]
mod yolo;
pub(in crate::core) use steer::allows_slash_attachments;
pub use yolo::YoloTarget;
pub(in crate::core) use yolo::{YoloOwner, YoloState};

pub fn parse_slash(raw: &str) -> Option<(String, String)> {
    let trimmed = raw.trim();
    let rest = trimmed.strip_prefix('/')?;
    let mut parts = rest.splitn(2, char::is_whitespace);
    let head = parts.next()?.trim();
    if head.is_empty() || head.contains('/') {
        return None;
    }
    let arg = parts.next().unwrap_or_default().trim().to_owned();
    Some((head.to_ascii_lowercase(), arg))
}

pub(super) const MAX_SLASH_ALIAS_DEPTH: usize = 4;
const MAX_SLASH_ALIAS_TARGET_BYTES: usize = 256;
const BLOCKED_ALIAS_TARGETS: &str = "yolo stop steer s queue q new reset clear resume sessions switch palette journey learning memory-graph density details logs mouse reasoning model";

pub(super) enum SlashExec {
    Exec {
        name: String,
        arg: String,
    },
    Dispatch {
        name: String,
        arg: String,
        prior_error: Option<String>,
    },
    Alias(Box<Self>, Vec<String>),
    Status(String),
    Help,
    Title(String),
    Compress {
        command: String,
        mutated: bool,
    },
    Btw(String, Vec<attachments::Local>),
    Background(String, Vec<attachments::Local>),
    ReasoningGet,
    ReasoningSet(String),
    /// A typed `/model` value, and whether the user confirmed it.
    Model(String, bool),
    Yolo(Box<yolo::Request>),
    Steer(Box<steer::SteerCommand>),
    ProcessStop,
    Rollback(rollback::RollbackOp),
    App(Box<slash_exec_app::AppOp>),
}

fn unwrap_alias(kind: SlashExec) -> (SlashExec, Vec<String>) {
    match kind {
        SlashExec::Alias(inner, seen) => (*inner, seen),
        other => (other, Vec::new()),
    }
}

fn parse_reasoning_args(arg: &str) -> (String, Option<&'static str>) {
    let (mut scope, mut values) = (None, Vec::new());
    for part in arg.split_whitespace() {
        match part.to_ascii_lowercase().as_str() {
            "--global" | "-g" | "global" => scope = Some("global"),
            "--session" | "-s" | "session" => scope = Some("session"),
            _ => values.push(part),
        }
    }
    (values.join(" "), scope)
}

pub(super) fn is_missing_method(msg: &str) -> bool {
    let lower = msg.trim().to_ascii_lowercase();
    let needles = "-32601|method not found|method-not-found|unknown method|no such method|unsupported method|method not supported";
    !lower.contains("outcome unknown") && needles.split('|').any(|n| lower.contains(n))
}

fn render_slash_status(name: &str, body: &str) -> String {
    let body = body.trim();
    if body.is_empty() {
        format!("/{name}: no output")
    } else {
        format!("/{name}\n{body}")
    }
}

fn render_rpc_body(v: &Value, name: &str) -> String {
    if let Some(s) = v.as_str() {
        return s.to_owned();
    }
    for key in ["output", "text", "message", "summary", "status_text"] {
        if let Some(s) = v[key].as_str().filter(|s| !s.trim().is_empty()) {
            return s.to_owned();
        }
    }
    if let Some(obj) = v.as_object() {
        let lines: Vec<String> = obj
            .iter()
            .filter(|(k, val)| !matches!(k.as_str(), "profile" | "ok") && !val.is_null())
            .filter_map(|(k, val)| {
                let s = val
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| serde_json::to_string(val).unwrap_or_default());
                (!s.is_empty()).then(|| format!("{k}: {s}"))
            })
            .collect();
        if !lines.is_empty() {
            return lines.join("\n");
        }
    }
    format!("/{name}: no output")
}

impl Client {
    pub(super) fn execute_slash(&mut self, raw: String) -> bool {
        let Some((name, arg)) = parse_slash(&raw) else {
            return false;
        };
        self.reset_slash();
        if let Some(notice) = self.slash.retired_notice(&name, self.binding) {
            self.sys(render_slash_status(&name, &notice));
            return true;
        }

        // Desktop plugins/hermes-bots/plugin.tsx:858-888 rewrites /new|/reset in a bot's
        // forever-chat to /compact and notifies; run the normal slash path to rebind if needed.
        let (name, arg, raw) = match name.as_str() {
            "new" | "reset" if arg.is_empty() && self.bot_root.is_some() => {
                self.bot_notice = Some((
                    "This chat never resets".into(),
                    "Bot chats are one continuous conversation — compacting instead. For a throwaway session with this bot, use Sessions mode.".into(),
                ));
                ("compact".to_owned(), String::new(), "/compact".to_owned())
            }
            _ => (name, arg, raw),
        };

        match name.as_str() {
            "new" | "reset" | "clear" => {
                if self.phase != Phase::Online {
                    self.push_offline_slash();
                    return true;
                }
                let before = self.tabs.len();
                self.new_tab();
                if self.tabs.len() > before && !arg.is_empty() {
                    self.chat.title = arg;
                }
                return true;
            }
            "model" if arg.is_empty() => {
                self.model_picker = true;
                if self.models.is_empty() {
                    self.load_models();
                }
                return true;
            }
            "resume" | "sessions" | "switch" => {
                if !arg.is_empty() {
                    let needle = arg.to_ascii_lowercase();
                    if let Some(found) = self
                        .sessions
                        .iter()
                        .find(|s| {
                            s.id.eq_ignore_ascii_case(&arg)
                                || s.title.to_ascii_lowercase().contains(&needle)
                        })
                        .map(|s| s.id.clone())
                    {
                        self.open_session(&found);
                        return true;
                    }
                }
                self.session_picker = true;
                return true;
            }
            "palette" => {
                self.palette_picker = true;
                return true;
            }
            // `/journey` and its aliases open the memory graph; args are ignored.
            "journey" | "learning" | "memory-graph" => {
                self.starmap_open = true;
                return true;
            }
            "density" | "details" | "logs" | "mouse" => {
                self.sys(format!(
                    "/{name} is a terminal-only command and is not available in the desktop app."
                ));
                return true;
            }
            "stop" => {
                let was_busy = self.chat.busy;
                self.stop_run(Some(false));
                if was_busy {
                    self.sys("Stopped the active turn.");
                } else if self.chat.id.is_empty() || self.phase != Phase::Online {
                    self.sys("No active turn to stop.");
                }
                if !self.chat.id.is_empty() && self.phase == Phase::Online {
                    let p = json!({"session_id": self.chat.id});
                    self.slash_rpc(SlashExec::ProcessStop, "process.stop", p);
                }
                return true;
            }
            "steer" | "s" => {
                self.run_steer_slash(arg);
                return true;
            }
            "queue" | "q" => {
                if arg.is_empty() {
                    let n = self.queue.total_visible_len();
                    self.sys(format!(
                        "{n} queued prompt{}",
                        if n == 1 { "" } else { "s" }
                    ));
                } else {
                    let msg = format!("Queued: {arg}");
                    self.enqueue_slash(arg, msg);
                }
                return true;
            }
            "btw" | "bg" | "background" if arg.is_empty() => {
                self.sys(if name == "btw" {
                    "Usage: /btw <question> — answered from a snapshot of this conversation without interrupting it."
                } else {
                    "Usage: /background <prompt> — the task runs in a separate session and the result appears here when done."
                });
                return true;
            }
            "yolo" => {
                if self.phase != Phase::Online {
                    self.push_offline_slash();
                } else if !self.toggle_yolo() {
                    self.sys("error: Could not toggle YOLO");
                }
                return true;
            }
            "handoff" => return self.slash_handoff(&self.handoffs.clone(), &arg),
            _ if self.app_slash(&name, &arg) => return true,
            _ => {}
        }

        // Remaining commands need a session_id; create one first if needed.
        if self.chat.id.is_empty() {
            // Desktop resolve-target-session.ts:91-127 + slash.ts:334-338,868-926: never call
            // `session.create` in a Bot Chat tab; rebind stored via `session.resume` or error.
            if self.bot_root.is_some() {
                if !self.chat.stored.is_empty() && self.phase == Phase::Online {
                    let stored = self.chat.stored.clone();
                    self.creating_slash = Some(raw);
                    self.rpc(
                        Action::Resume,
                        "session.resume",
                        json!({"session_id": stored, "source": "desktop", "omit_messages": true}),
                    );
                } else {
                    self.create_failures.push(CREATE_FAILED_MESSAGE.into());
                    self.error = CREATE_FAILED_MESSAGE.into();
                }
                return true;
            }
            if self.phase != Phase::Online {
                self.push_offline_slash();
                return true;
            }
            let mut params = json!({"request_id": uuid(), "source": "gui"});
            if let Some(model) = self.model_for_create() {
                params["model"] = json!(model.model);
                if !model.provider.trim().is_empty() {
                    params["provider"] = json!(model.provider);
                }
            }
            self.creating_slash = Some(raw);
            self.rpc(Action::Create, "session.create", params);
            return true;
        }

        self.dispatch_session_slash(&name, &arg, raw.trim());
        true
    }

    fn enqueue_slash(&mut self, arg: String, ok_msg: String) {
        let msg = if self.enqueue_text(arg.clone()) {
            ok_msg
        } else {
            // Desktop `slash-session-commands.ts:473`: keep the command on refusal (e.g. full queue).
            self.restore_message(format!("/queue {arg}"), None);
            if self.error.is_empty() {
                "could not queue the message".into()
            } else {
                self.error.clone()
            }
        };
        self.sys(msg);
    }

    fn push_offline_slash(&mut self) {
        self.sys("Offline. Reconnect to the gateway and try again.");
    }

    pub(super) fn slash_rpc(&mut self, kind: SlashExec, method: &str, params: Value) {
        self.rpc(Action::SlashExec(kind), method, params);
    }

    fn dispatch_session_slash(&mut self, name: &str, arg: &str, command: &str) {
        let session_id = self.chat.id.clone();
        if self.phase != Phase::Online {
            return self.push_offline_slash();
        }
        match name {
            "model" if !arg.is_empty() => self.slash_model(arg, command),
            "status" if self.reader.modern => self.send_slash_exec("status", arg, command),
            "status" => self.slash_rpc(
                SlashExec::Status(command.to_owned()),
                "session.status",
                json!({"session_id": session_id}),
            ),
            "help" => self.slash_rpc(
                SlashExec::Help,
                "commands.catalog",
                json!({"session_id": session_id}),
            ),
            "title" if !arg.is_empty() && self.reader.modern => {
                self.send_slash_exec("title", arg, &format!("/title {arg}"));
            }
            "title" if !arg.is_empty() => self.slash_rpc(
                SlashExec::Title(arg.to_owned()),
                "session.title",
                json!({"session_id": session_id, "title": arg}),
            ),
            "compress" | "compact" if self.reader.modern => self.send_compress_mutate(arg, command),
            "compress" | "compact" => {
                let mut params = json!({"session_id": session_id});
                if !arg.is_empty() {
                    params["focus_topic"] = json!(arg);
                }
                let kind = SlashExec::Compress {
                    command: command.to_owned(),
                    mutated: false,
                };
                self.slash_rpc(kind, "session.compress", params);
            }
            "btw" => self.send_side_slash("prompt.btw", &session_id, arg, command),
            "bg" | "background" => {
                self.send_side_slash("prompt.background", &session_id, arg, command)
            }
            "reasoning" => {
                let (value, scope) = parse_reasoning_args(arg);
                if value.is_empty() {
                    let p = json!({"key": "reasoning", "session_id": session_id});
                    self.slash_rpc(SlashExec::ReasoningGet, "config.get", p);
                } else {
                    let mut p =
                        json!({"key": "reasoning", "value": value, "session_id": session_id});
                    if let Some(scope) = scope {
                        p["scope"] = json!(scope);
                    }
                    self.slash_rpc(SlashExec::ReasoningSet(value), "config.set", p);
                }
            }
            "rollback" => self.send_rollback(arg, command),
            "handoff" => _ = self.slash_handoff(&self.handoffs.clone(), arg),
            _ if self.app_slash(name, arg) || self.session_slash(name, arg) => {}
            _ => self.send_slash_exec(name, arg, command),
        }
    }

    fn send_compress_mutate(&mut self, arg: &str, command: &str) {
        let payload = if arg.is_empty() {
            json!({})
        } else {
            json!({"focus": arg})
        };
        let kind = SlashExec::Compress {
            command: command.to_owned(),
            mutated: true,
        };
        self.slash_rpc(
            kind,
            "session.mutate",
            json!({
                "session_id": self.chat.id,
                "request_id": uuid(),
                "operation": "compress",
                "expected_revision": self.chat.revision,
                "expected_generation": self.chat.generation,
                "payload": payload,
            }),
        );
    }

    pub(super) fn send_slash_exec(&mut self, name: &str, arg: &str, command: &str) {
        let kind = SlashExec::Exec {
            name: name.to_owned(),
            arg: arg.to_owned(),
        };
        let params =
            json!({"session_id": self.chat.id, "command": command.trim_start_matches('/')});
        self.slash_rpc(kind, "slash.exec", params);
    }

    /// Adds a note to the chat. Slash output from the backend can carry terminal colors, which
    /// are dropped (`use-prompt-actions/index.ts:415-419`).
    pub(super) fn sys(&mut self, msg: impl Into<String>) {
        let mut msg = msg.into();
        if crate::ansi::has_ansi(&msg) {
            msg = crate::ansi::strip_ansi(&msg);
        }
        self.chat.push("system", msg);
    }

    fn rpc_with_aliases(&mut self, seen: Vec<String>, f: impl FnOnce(&mut Self)) {
        let before = self.next_id;
        f(self);
        if !seen.is_empty()
            && self.next_id > before
            && let Some(p) = self.pending.get_mut(&self.next_id)
            && let Action::SlashExec(inner) = &mut p.action
        {
            let inner = std::mem::replace(inner, SlashExec::ProcessStop);
            p.action = Action::SlashExec(SlashExec::Alias(Box::new(inner), seen));
        }
    }

    pub(super) fn slash_exec_receipt(&mut self, kind: SlashExec, v: &Value) {
        let (kind, seen) = unwrap_alias(kind);
        if !matches!(kind, SlashExec::Yolo(_)) && !self.in_scope(v) {
            return;
        }
        match kind {
            SlashExec::Alias(..) => {}
            SlashExec::Rollback(op) => self.rollback_receipt(op, v),
            SlashExec::App(op) => self.app_op_receipt(*op, v),
            SlashExec::Steer(cmd) => self.steer_slash_receipt(*cmd, v),
            SlashExec::ProcessStop => {
                let text = render_rpc_body(v, "stop");
                if !text.ends_with(": no output") {
                    self.sys(text);
                }
            }
            SlashExec::Yolo(request) => self.finish_yolo(*request, Some(v)),
            SlashExec::Status(_) => {
                self.sys(render_slash_status("status", &render_rpc_body(v, "status")))
            }
            SlashExec::Help => {
                let binding = self.binding;
                self.slash.record_retired(v, binding, true);
                self.sys(render_slash_status("help", &slash::render_catalog(v)));
            }
            SlashExec::Title(requested) => {
                let raw = field(v, "title").trim();
                let title = if raw.is_empty() {
                    requested
                } else {
                    raw.to_owned()
                };
                self.chat.title = title.clone();
                self.sync_title();
                self.list(false);
                let msg = if title.is_empty() {
                    "Title cleared.".into()
                } else {
                    format!("Title set to \"{title}\".")
                };
                self.sys(msg);
            }
            SlashExec::Compress { mutated, .. } => {
                if v["status"] == "pending" {
                    self.chat.compaction.deferred = true;
                    let msg = field(v, "message");
                    return self.sys(if msg.is_empty() {
                        "Compression still running in the background."
                    } else {
                        msg
                    });
                }
                if v["status"] == "preview"
                    && let Some(lines) = v["lines"].as_array()
                {
                    let text: Vec<&str> = lines.iter().filter_map(Value::as_str).collect();
                    if !text.is_empty() {
                        return self.sys(render_slash_status("compress", &text.join("\n")));
                    }
                }
                let aborted = v["status"] == "aborted" || v["summary"]["aborted"] == true;
                let headline = field(&v["summary"], "headline");
                let ack = field(&v["host_ack"], "output");
                let output = if !headline.is_empty() {
                    headline.to_owned()
                } else if !ack.is_empty() {
                    ack.to_owned()
                } else if let Some(removed) = v["removed"].as_u64() {
                    if removed > 0 {
                        format!("Compressed {removed} messages.")
                    } else {
                        "Nothing to compress.".into()
                    }
                } else if aborted {
                    "Compression aborted.".into()
                } else if v["status"] == "noop" {
                    "Nothing to compress.".into()
                } else {
                    "Conversation compressed.".into()
                };
                self.sys(render_slash_status("compress", &output));
                let committed_mutate = mutated
                    && v["operation"] == "compress"
                    && v["status"].is_null()
                    && !aborted
                    && v["applied"] != false
                    && v["message_count"].is_u64();
                if v["messages"].is_array() || v["status"] == "compressed" || committed_mutate {
                    self.refresh_chat();
                }
            }
            SlashExec::Btw(_, _) => {
                let tid = field(v, "task_id");
                let tail = "answering from a conversation snapshot";
                self.sys(if tid.is_empty() {
                    format!("btw — {tail}")
                } else {
                    format!("btw {tid} — {tail}")
                });
            }
            SlashExec::Background(_, _) => {
                let tid = field(v, "task_id");
                let tail =
                    "started — you can continue chatting; the result will appear here when done.";
                self.sys(if tid.is_empty() {
                    format!("Background task {tail}")
                } else {
                    format!("Background task {tid} {tail}")
                });
            }
            SlashExec::Model(value, confirmed) => self.typed_model_reply(value, confirmed, v),
            SlashExec::ReasoningGet => {
                let val = field(v, "value");
                let display = field(v, "display");
                self.sys(format!(
                    "reasoning: {} · display {}",
                    if val.is_empty() { "medium" } else { val },
                    if display.is_empty() { "hide" } else { display }
                ));
            }
            SlashExec::ReasoningSet(value) => {
                let confirmed = field(v, "value");
                let chosen = if confirmed.is_empty() {
                    value.as_str()
                } else {
                    confirmed
                };
                if let Some(level) = effort::level(chosen) {
                    if self.chat.effort != Some(level) {
                        (self.chat.effort, self.chat.effort_wire) = (Some(level), None);
                    }
                } else if chosen.eq_ignore_ascii_case("reset") {
                    (self.chat.effort, self.chat.effort_wire) = (None, None);
                } else if matches!(confirmed, "show" | "hide") {
                    self.show_reasoning = confirmed == "show";
                }
                self.sys(if v["status"] == "deferred" {
                    format!("Reasoning effort set to {chosen} (applies on next turn).")
                } else {
                    format!("reasoning: {chosen}")
                });
            }
            SlashExec::Exec { name, arg, .. } | SlashExec::Dispatch { name, arg, .. } => {
                self.apply_slash_dispatch(&name, &arg, v, seen);
            }
        }
    }

    fn apply_slash_dispatch(&mut self, name: &str, arg: &str, v: &Value, seen: Vec<String>) {
        let kind = field(v, "type");
        if matches!(kind, "prefill" | "send" | "skill") {
            let notice = field(v, "notice").trim();
            if !notice.is_empty() {
                self.sys(render_slash_status(name, notice));
            }
        }
        match kind {
            "exec" | "plugin" => {
                let out = field(v, "output");
                self.sys(render_slash_status(
                    name,
                    if out.is_empty() { "(no output)" } else { out },
                ));
            }
            "alias" => self.follow_slash_alias(name, arg, v, seen),
            "prefill" => {
                let msg = field(v, "message").trim();
                if !msg.is_empty() {
                    self.draft = msg.to_owned();
                }
            }
            "send" | "skill" => {
                let msg = field(v, "message").trim();
                if msg.is_empty() {
                    let why = if kind == "skill" {
                        "skill payload missing message"
                    } else {
                        "empty message"
                    };
                    return self.sys(format!("/{name}: {why}"));
                }
                if self.chat.busy {
                    let notice = if self.enqueue_text(msg.to_owned()) {
                        "session busy — message queued to send when the current turn finishes"
                            .into()
                    } else {
                        self.error.clone()
                    };
                    self.sys(notice);
                } else {
                    self.submit(msg.to_owned());
                }
            }
            _ => {
                let (body, warn) = (field(v, "output"), field(v, "warning"));
                let text = if !warn.is_empty() {
                    let rest = if body.is_empty() {
                        format!("/{name}: no output")
                    } else {
                        body.to_owned()
                    };
                    format!("warning: {warn}\n{rest}")
                } else if !body.is_empty() {
                    body.to_owned()
                } else {
                    render_rpc_body(v, name)
                };
                self.sys(render_slash_status(name, &text));
            }
        }
    }

    fn follow_slash_alias(&mut self, name: &str, arg: &str, v: &Value, mut seen: Vec<String>) {
        let raw = field(v, "target").trim();
        let stripped = raw.strip_prefix('/').unwrap_or(raw);
        if stripped.is_empty()
            || stripped.len() > MAX_SLASH_ALIAS_TARGET_BYTES
            || stripped.contains('/')
            || stripped
                .chars()
                .any(|c| c.is_whitespace() || c.is_control())
        {
            return self.sys(format!("/{name}: ignored invalid alias target"));
        }
        let target = stripped.to_ascii_lowercase();
        if BLOCKED_ALIAS_TARGETS.split(' ').any(|b| b == target)
            || (matches!(target.as_str(), "btw" | "bg" | "background") && arg.is_empty())
        {
            return self.sys(format!("/{name}: blocked alias target /{target}"));
        }
        if seen.is_empty() {
            seen.push(name.to_ascii_lowercase());
        }
        if seen.contains(&target) {
            return self.sys(format!("/{name}: blocked alias cycle /{target}"));
        }
        if seen.len() > MAX_SLASH_ALIAS_DEPTH {
            return self.sys(format!(
                "/{name}: alias redirect limit ({MAX_SLASH_ALIAS_DEPTH}) exceeded"
            ));
        }
        if self.chat.id.is_empty() || self.phase != Phase::Online {
            return;
        }
        seen.push(target.clone());
        let next = if arg.is_empty() {
            format!("/{target}")
        } else {
            format!("/{target} {arg}")
        };
        self.rpc_with_aliases(seen, |c| c.dispatch_session_slash(&target, arg, &next));
    }

    pub(super) fn slash_exec_failed(&mut self, kind: SlashExec, message: &str) {
        let (kind, seen) = unwrap_alias(kind);
        self.rpc_with_aliases(seen, |c| match kind {
            SlashExec::ProcessStop | SlashExec::Alias(..) => {}
            SlashExec::Yolo(request) => c.finish_yolo(*request, None),
            SlashExec::Rollback(op) if is_missing_method(message) => c.rollback_missing(op),
            SlashExec::App(op) => c.app_op_failed(*op, message),
            SlashExec::Steer(cmd) => c.steer_slash_failed(*cmd, None, message),
            SlashExec::Status(command) if is_missing_method(message) => {
                if let Some((name, arg)) = parse_slash(&command) {
                    c.send_slash_exec(&name, &arg, &command);
                }
            }
            SlashExec::Btw(command, files) | SlashExec::Background(command, files) => {
                if files.is_empty() && is_missing_method(message) {
                    if let Some((name, arg)) = parse_slash(&command) {
                        c.send_slash_exec(&name, &arg, &command);
                    }
                } else {
                    c.restore_unconsumed_slash_files(files);
                    let msg = c.plain_reason(Asked::Change, message);
                    c.sys(format!("error: {msg}"));
                }
            }
            SlashExec::Title(requested) if is_missing_method(message) => {
                c.send_slash_exec("title", &requested, &format!("/title {requested}"));
            }
            SlashExec::Compress { command, mutated }
                if is_missing_method(message) && (!mutated || !c.reader.modern) =>
            {
                if let Some((name, arg)) = parse_slash(&command) {
                    if !mutated {
                        c.send_compress_mutate(&arg, &command);
                    } else {
                        c.send_slash_exec(&name, &arg, &command);
                    }
                }
            }
            SlashExec::Exec { name, arg } if is_missing_method(message) => {
                let params = json!({"session_id": c.chat.id, "name": name, "arg": arg});
                let kind = SlashExec::Dispatch {
                    name,
                    arg,
                    prior_error: Some(message.to_owned()),
                };
                c.slash_rpc(kind, "command.dispatch", params);
            }
            SlashExec::Dispatch {
                name,
                prior_error: Some(orig),
                ..
            } if message.to_ascii_lowercase().contains("not a quick/plugin/") => {
                let orig = c.redact(&orig);
                c.sys(format!("error: /{name} failed: {orig}"));
            }
            _ => {
                let msg = c.plain_reason(Asked::Change, message);
                c.sys(format!("error: {msg}"));
            }
        });
    }
}

#[cfg(test)]
#[path = "slash_exec_steer_tests.rs"]
mod steer_tests;
#[cfg(test)]
#[path = "slash_exec_tests.rs"]
mod tests;
#[cfg(test)]
#[path = "session_yolo_tests.rs"]
mod yolo_tests;
