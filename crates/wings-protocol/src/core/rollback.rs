//! `/rollback` requests and replies (`rollback.list`, `rollback.diff`, `rollback.restore`)
//! and the `/save` request with its `session.save` fallback rule.
use super::*;

#[path = "slash_exec_rollback.rs"]
mod slash_exec_rollback;

pub const ROLLBACK_USAGE: &str =
    "usage: /rollback [list] | diff <n|hash> | <n|hash> [file] [--all]";

/// One parsed `/rollback` command. `hash` is a checkpoint hash or its number in the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RollbackRequest {
    List,
    Diff {
        hash: String,
    },
    Restore {
        hash: String,
        file_path: Option<String>,
        /// Also overwrite the user's own edits.
        all: bool,
    },
}

impl RollbackRequest {
    /// Reads the words after `/rollback`; `None` is a usage error.
    pub fn parse(arg: &str) -> Option<Self> {
        let trimmed = arg.trim();
        if trimmed.is_empty() {
            return Some(Self::List);
        }
        let (first, rest) = split_first_word(trimmed);
        if first == "--all" {
            return None;
        }
        match first.to_ascii_lowercase().as_str() {
            "list" | "ls" => rest.is_empty().then_some(Self::List),
            "diff" => {
                let (hash, extra) = split_first_word(rest);
                (!hash.is_empty() && hash != "--all" && extra.is_empty()).then(|| Self::Diff {
                    hash: hash.to_owned(),
                })
            }
            _ => {
                let (path, all) = strip_trailing_all(rest);
                if path.split_whitespace().any(|w| w == "--all") {
                    return None;
                }
                Some(Self::Restore {
                    hash: first.to_owned(),
                    file_path: (!path.is_empty()).then(|| path.to_owned()),
                    all,
                })
            }
        }
    }

    pub fn method(&self) -> &'static str {
        match self {
            Self::List => "rollback.list",
            Self::Diff { .. } => "rollback.diff",
            Self::Restore { .. } => "rollback.restore",
        }
    }

    /// Closed key set: optional keys are left out rather than sent as null.
    pub fn params(&self, session_id: &str) -> Value {
        let mut p = json!({"session_id": session_id});
        match self {
            Self::List => {}
            Self::Diff { hash } => p["hash"] = json!(hash),
            Self::Restore {
                hash,
                file_path,
                all,
            } => {
                p["hash"] = json!(hash);
                if let Some(path) = file_path {
                    p["file_path"] = json!(path);
                }
                if *all {
                    p["all"] = json!(true);
                }
            }
        }
        p
    }

    /// The reply as chat text.
    pub fn render(&self, v: &Value) -> String {
        match self {
            Self::List => render_checkpoints(v),
            Self::Diff { .. } => {
                let parts = [field(v, "stat"), field(v, "diff")];
                let shown: Vec<&str> = parts.into_iter().filter(|s| !s.is_empty()).collect();
                if shown.is_empty() {
                    "No changes since that checkpoint.".into()
                } else {
                    shown.join("\n")
                }
            }
            Self::Restore { .. } => render_restore(v),
        }
    }

    /// A whole-tree restore also removed turns, so the transcript on screen is out of date.
    pub fn rewound(&self, v: &Value) -> bool {
        matches!(self, Self::Restore { file_path, .. } if file_path.is_none())
            && v["success"] == true
            && removed_messages(v) > 0
    }
}

fn removed_messages(v: &Value) -> u64 {
    v["history_removed"].as_u64().unwrap_or_default()
}

fn render_checkpoints(v: &Value) -> String {
    if v["enabled"] == false {
        return "Checkpoints are not enabled for this chat (set checkpoints.enabled in config.yaml)."
            .into();
    }
    let rows = array(&v["checkpoints"]);
    if rows.is_empty() {
        return "No checkpoints yet for this working directory.".into();
    }
    let mut lines = vec!["Checkpoints (newest first):".to_owned()];
    lines.extend(rows.iter().enumerate().map(|(i, row)| {
        let hash: String = field(row, "hash").chars().take(8).collect();
        let (at, message) = (field(row, "timestamp"), field(row, "message"));
        let line = format!("{}. {hash}  {at}  {message}", i + 1);
        line.trim_end().to_owned()
    }));
    lines.push(String::new());
    lines.push(
        "Restore with /rollback <n> [file] (add --all to also overwrite your own edits); preview with /rollback diff <n>."
            .into(),
    );
    lines.join("\n")
}

fn render_restore(v: &Value) -> String {
    if v["success"] != true {
        let why = match field(v, "error") {
            "" => "unknown error",
            e => e,
        };
        return format!("Rollback failed: {why}");
    }
    let mut lines = vec![match field(v, "restored_to") {
        "" => "Restored checkpoint.".to_owned(),
        hash => format!("Restored checkpoint {hash}."),
    }];
    let reason = field(v, "reason");
    if !reason.is_empty() {
        lines.push(reason.to_owned());
    }
    let removed = removed_messages(v);
    if removed > 0 {
        lines.push(format!(
            "Rewound {removed} message(s) from this conversation."
        ));
    }
    lines.join("\n")
}

/// One parsed `/save` command: `[json|md|html] [filename] [redact]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SaveRequest {
    /// `json`, `md` or `html`.
    pub format: &'static str,
    pub filename: Option<String>,
    pub redact: bool,
}

impl SaveRequest {
    /// Reads the words after `/save`; `None` is a usage error.
    pub fn parse(arg: &str) -> Option<Self> {
        let mut words: Vec<&str> = arg.split_whitespace().collect();
        let redact = words.last().is_some_and(|w| {
            w.eq_ignore_ascii_case("redact") || w.eq_ignore_ascii_case("--redact")
        });
        if redact {
            words.pop();
        }
        let first = words.first().map(|w| w.to_ascii_lowercase());
        let format = match first.as_deref().unwrap_or("json") {
            "json" | "snapshot" => "json",
            "md" | "markdown" => "md",
            "html" => "html",
            _ => return None,
        };
        (words.len() <= 2).then(|| Self {
            format,
            filename: words.get(1).map(|w| (*w).to_owned()),
            redact,
        })
    }

    /// `session.save` writes unredacted JSON under a default name on the gateway's machine,
    /// so only a plain `/save` may use it.
    pub fn can_save_on_host(&self) -> bool {
        self.format == "json" && self.filename.is_none() && !self.redact
    }
}

/// What a pending `/rollback` or `session.save` reply belongs to.
pub(super) enum RollbackOp {
    Request {
        request: RollbackRequest,
        session: String,
        arg: String,
        command: String,
    },
    SaveOnHost {
        session: String,
    },
    /// Not an RPC: confirmation text to show again once the rewound transcript has loaded.
    Restored {
        binding: u64,
        text: String,
    },
}

/// Canonical request/response RPC behind `/diff session` (not a WS push event).
pub const ROLLBACK_SESSION_DIFF_METHOD: &str = "rollback.session_diff";

/// Tab and connection state captured when `rollback.session_diff` is sent so a
/// late, rebound, or cross-profile reply is ignored.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionDiffTicket {
    pub view_id: u64,
    pub binding: u64,
    pub slot: u64,
    pub epoch: uuid::Uuid,
    pub session_id: String,
    pub profile: String,
}

/// Parsed `RollbackSessionDiffResult` returned by `rollback.session_diff`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionDiffResult {
    pub enabled: bool,
    pub success: bool,
    pub stat: String,
    pub diff: String,
    pub diff_lines: u64,
    pub empty: bool,
    pub error: Option<String>,
}

/// Outcome of applying a `rollback.session_diff` reply against a [`SessionDiffTicket`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionDiffOutcome {
    /// Rendered the diff or error into the owning tab.
    Applied,
    /// Gateway lacks `rollback.session_diff` (`-32601`); forwarded to `slash.exec`.
    FallbackSent,
    /// Gateway lacks `rollback.session_diff` (`-32601`) and no fallback was requested.
    Unsupported,
    /// Tab closed, rebound, switched session/profile, reconnected, or reply was out of scope.
    Stale,
}

/// Returns `true` when the `/diff` argument selects the session diff (`session`).
pub fn parse_session_diff_arg(arg: &str) -> bool {
    arg.trim().eq_ignore_ascii_case("session")
}

/// Builds the closed-schema `RollbackSessionDiffParams` payload.
pub fn session_diff_params(session_id: &str, profile: Option<&str>) -> Value {
    let mut params = json!({"session_id": session_id});
    if let Some(profile) = profile.map(str::trim).filter(|p| !p.is_empty()) {
        params["profile"] = json!(profile);
    }
    params
}

/// Parses a `RollbackSessionDiffResult` JSON payload.
pub fn parse_session_diff(v: &Value) -> Option<SessionDiffResult> {
    let enabled = v.get("enabled")?.as_bool()?;
    Some(SessionDiffResult {
        enabled,
        success: v["success"].as_bool().unwrap_or(false),
        stat: field(v, "stat").to_owned(),
        diff: field(v, "diff").to_owned(),
        diff_lines: v["diff_lines"].as_u64().unwrap_or(0),
        empty: v["empty"].as_bool().unwrap_or(false),
        error: v
            .get("error")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
    })
}

const INVALID_SESSION_DIFF_REPLY: &str = "Session diff failed: invalid gateway reply";

/// Renders a `rollback.session_diff` reply body as chat text.
pub fn render_session_diff(v: &Value) -> String {
    if parse_session_diff(v).is_none() {
        return INVALID_SESSION_DIFF_REPLY.into();
    }
    if v["enabled"] == false {
        return "Checkpoints are not enabled for this chat (set checkpoints.enabled in config.yaml)."
            .into();
    }
    let err = field(v, "error").trim();
    if !err.is_empty() {
        return format!("Session diff failed: {err}");
    }
    let parts = [field(v, "stat"), field(v, "diff")];
    let shown: Vec<&str> = parts.into_iter().filter(|s| !s.is_empty()).collect();
    if v["empty"] == true || (shown.is_empty() && v["success"] != false) {
        return "No changes since the start of this session.".into();
    }
    if shown.is_empty() {
        return "Session diff failed: unknown error".into();
    }
    shown.join("\n")
}

impl Client {
    /// Calls `rollback.session_diff` on the matching profile or session slot.
    pub fn rollback_session_diff(
        &mut self,
        profile: Option<&str>,
        session_id: &str,
    ) -> async_channel::Receiver<Result<Value, String>> {
        let sid = session_id.trim();
        if sid.is_empty() {
            return upstream_rpc::immediate_err("Session id is required.");
        }
        let params = json!({"session_id": sid});
        self.send_scoped_rpc(
            profile,
            Some(sid),
            true,
            ROLLBACK_SESSION_DIFF_METHOD,
            params,
        )
    }

    /// Starts `rollback.session_diff` for the open tab `view_id` on its own slot,
    /// returning a fencing ticket paired with the reply receiver.
    pub fn request_session_diff(
        &mut self,
        view_id: u64,
    ) -> Option<(
        SessionDiffTicket,
        async_channel::Receiver<Result<Value, String>>,
    )> {
        let index = self.index_of(view_id)?;
        let mut out = None;
        self.with_tab(index, |c| {
            if c.phase != Phase::Online || c.chat.id.trim().is_empty() {
                return;
            }
            let session_id = c.chat.id.clone();
            let profile = c.profile().to_owned();
            let ticket = SessionDiffTicket {
                view_id,
                binding: c.binding,
                slot: c.slot,
                epoch: c.sidebar_epoch,
                session_id: session_id.clone(),
                profile: profile.clone(),
            };
            let params = json!({"session_id": session_id});
            let rx = c.agent_rpc(Some(&profile), ROLLBACK_SESSION_DIFF_METHOD, params);
            out = Some((ticket, rx));
        });
        out
    }

    /// Applies a `rollback.session_diff` reply to its originating tab if `ticket`
    /// is still current. On `-32601` / missing method, falls back to `slash.exec`
    /// when `fallback_command` is supplied and the slot is online.
    pub fn finish_session_diff(
        &mut self,
        ticket: &SessionDiffTicket,
        reply: Result<Value, String>,
        fallback_command: Option<&str>,
    ) -> SessionDiffOutcome {
        let Some(index) = self.index_of(ticket.view_id).filter(|&i| {
            let tab = &self.tabs[i];
            tab.slot == ticket.slot
                && tab.binding == ticket.binding
                && tab.chat.id == ticket.session_id
                && tab.profile == ticket.profile
        }) else {
            return SessionDiffOutcome::Stale;
        };
        let mut outcome = SessionDiffOutcome::Stale;
        self.with_tab(index, |c| {
            if c.phase != Phase::Online
                || c.sidebar_epoch != ticket.epoch
                || c.profile() != ticket.profile
            {
                return;
            }
            match reply {
                Ok(v) => {
                    if !c.in_scope(&v) {
                        return;
                    }
                    let body = match parse_session_diff(&v) {
                        None => INVALID_SESSION_DIFF_REPLY.to_owned(),
                        Some(parsed) => match parsed.error.as_deref() {
                            Some(err) => format!("Session diff failed: {}", c.redact(err)),
                            None => render_session_diff(&v),
                        },
                    };
                    c.sys(format!("/diff session\n{body}"));
                    outcome = SessionDiffOutcome::Applied;
                }
                Err(msg) if Client::upstream_rpc_is_missing_method(&msg) => {
                    if let Some(cmd) = fallback_command.filter(|_| c.phase == Phase::Online) {
                        c.send_slash_exec("diff", "session", cmd);
                        outcome = SessionDiffOutcome::FallbackSent;
                    } else {
                        outcome = SessionDiffOutcome::Unsupported;
                    }
                }
                Err(msg) => {
                    let msg = c.plain_reason(Asked::Read, &msg);
                    c.sys(format!("error: {msg}"));
                    outcome = SessionDiffOutcome::Applied;
                }
            }
        });
        outcome
    }
}

fn split_first_word(s: &str) -> (&str, &str) {
    match s.find(char::is_whitespace) {
        Some(i) => (&s[..i], s[i..].trim_start()),
        None => (s, ""),
    }
}

fn strip_trailing_all(mut s: &str) -> (&str, bool) {
    let mut all = false;
    while let Some(before) = s.strip_suffix("--all") {
        if before.is_empty() {
            return ("", true);
        }
        if !before.chars().next_back().is_some_and(char::is_whitespace) {
            break;
        }
        s = before.trim_end();
        all = true;
    }
    (s, all)
}

#[cfg(test)]
#[path = "rollback_session_diff_tests.rs"]
mod session_diff_tests;
