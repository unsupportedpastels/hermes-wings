//! Typed `/steer` (and `/s`) and attachment-bearing slash-command dispatch matching
//! Hermes Desktop `slash-session-commands.ts:406-457`, `slash.ts:254-259,974-1031`,
//! and `desktop-slash-commands.ts:817-837`.
use super::super::attachments::Local;
use super::super::queue::delivery::DELIVERY_UNCONFIRMED_ERROR;
use super::super::queue::drain::pack_prepared_attachments;
use super::super::{Asked, Client, Phase, field};
use super::{SlashExec, parse_slash};
use serde_json::{Value, json};

/// Preview length matching Desktop `PREVIEW_CHARS` (`slash-session-commands.ts:31`).
const PREVIEW_CHARS: usize = 50;

/// Pending `/steer <text>` RPC awaiting its `session.steer` reply.
pub(in crate::core) struct SteerCommand {
    pub binding: u64,
    pub session: String,
    pub text: String,
    pub files: Vec<Local>,
}

/// Whether `raw` is a slash command that accepts staged attachments alongside a prompt
/// (Desktop `desktop-slash-commands.ts:817-837`).
pub(in crate::core) fn allows_slash_attachments(raw: &str) -> bool {
    parse_slash(raw.trim_start()).is_some_and(|(cmd, arg)| {
        !arg.trim().is_empty()
            && matches!(cmd.as_str(), "steer" | "s" | "btw" | "bg" | "background")
    })
}

fn preview_of(text: &str) -> String {
    let mut chars = text.chars();
    let head: String = chars.by_ref().take(PREVIEW_CHARS).collect();
    if chars.next().is_some() {
        format!("{head}\u{2026}")
    } else {
        head
    }
}

fn all_prepared(items: &[Local]) -> bool {
    items
        .iter()
        .all(|f| f.prepared.is_some() && !f.pre_uploading && f.upload_error.is_none())
}

impl Client {
    /// Checks whether staged attachments are allowed for the current slash draft and ready.
    pub(in crate::core) fn check_slash_attachments_ready(&mut self) -> bool {
        if !self.files.any() {
            return true;
        }
        if !allows_slash_attachments(&self.draft) {
            self.error = "Remove attachments before running a slash command.".into();
            return false;
        }
        if let Some(err) = self
            .files
            .items()
            .iter()
            .find_map(|f| f.upload_error.as_deref())
        {
            self.error = err.to_owned();
            return false;
        }
        if !all_prepared(self.files.items()) {
            self.error = "Wait for attachments to finish loading.".into();
            return false;
        }
        true
    }

    pub(super) fn run_steer_slash(&mut self, arg: String) {
        if arg.is_empty() {
            self.sys("usage: /steer <prompt>");
            return;
        }
        if self.phase != Phase::Online {
            self.push_offline_slash();
            return;
        }
        let files = if self.files.any() && all_prepared(self.files.items()) {
            self.files.take_local()
        } else {
            Vec::new()
        };
        if self.chat.busy && !self.chat.id.is_empty() && !self.retry {
            let (binding, session, generation) =
                (self.binding, self.chat.id.clone(), self.chat.generation);
            let (wire, media) = pack_prepared_attachments(&arg, &files);
            let mut params = json!({
                "session_id": session,
                "text": wire,
                "execution_generation": generation,
            });
            if let Some(attachments) = media {
                params["attachments"] = json!(attachments);
            }
            let cmd = SteerCommand {
                binding,
                session,
                text: arg,
                files,
            };
            self.slash_rpc(SlashExec::Steer(Box::new(cmd)), "session.steer", params);
            return;
        }
        let preview = preview_of(&arg);
        self.enqueue_steer_fallback(
            arg,
            files,
            format!("no active turn \u{2014} queued for next: \"{preview}\""),
        );
    }

    pub(super) fn send_side_slash(
        &mut self,
        method: &'static str,
        session_id: &str,
        arg: &str,
        command: &str,
    ) {
        let files = if self.files.any() && all_prepared(self.files.items()) {
            self.files.take_local()
        } else {
            Vec::new()
        };
        let (wire, media) = pack_prepared_attachments(arg, &files);
        let mut params = json!({"session_id": session_id, "text": wire});
        if let Some(attachments) = media {
            params["attachments"] = json!(attachments);
        }
        let kind = if method == "prompt.background" {
            SlashExec::Background(command.to_owned(), files)
        } else {
            SlashExec::Btw(command.to_owned(), files)
        };
        self.slash_rpc(kind, method, params);
    }

    pub(super) fn steer_slash_receipt(&mut self, cmd: SteerCommand, v: &Value) {
        if self.binding != cmd.binding || self.chat.id != cmd.session || !self.in_scope(v) {
            return;
        }
        self.chat.generation = self
            .chat
            .generation
            .max(v["execution_generation"].as_u64().unwrap_or(0));
        if v["voice_stopped"] == true {
            return;
        }
        match field(v, "status") {
            "queued" => {
                self.chat.seal_active_stream();
                let preview = preview_of(&cmd.text);
                self.sys(format!(
                    "steer queued \u{2014} arrives after next tool call: \"{preview}\""
                ));
            }
            "rejected" if v.get("delivered").and_then(Value::as_bool) == Some(false) => {
                self.enqueue_steer_fallback(
                    cmd.text,
                    cmd.files,
                    "steer rejected \u{2014} no active turn, queued for next turn".into(),
                );
            }
            _ => {
                // Plain `rejected` without `delivered: false` may follow delivery
                // (`canonical_sessions.py:381-383`). Return the command to the draft
                // instead of queueing a possible duplicate or reopening the chat.
                self.keep_pending_steer_slash(cmd);
                self.sys(DELIVERY_UNCONFIRMED_ERROR);
            }
        }
    }

    pub(in crate::core) fn steer_slash_failed(
        &mut self,
        cmd: SteerCommand,
        next_gen: Option<u64>,
        message: &str,
    ) {
        if self.binding != cmd.binding || self.chat.id != cmd.session {
            return;
        }
        if let Some(g) = next_gen {
            self.chat.generation = self.chat.generation.max(g);
        }
        self.keep_pending_steer_slash(cmd);
        let msg = self.plain_reason(Asked::Change, message);
        self.sys(format!("error: {msg}"));
    }

    pub(in crate::core) fn keep_unsent_slash(&mut self, kind: SlashExec) {
        match kind {
            SlashExec::Steer(cmd) => self.keep_pending_steer_slash(*cmd),
            SlashExec::Btw(_, files) | SlashExec::Background(_, files) => {
                self.restore_unconsumed_slash_files(files);
            }
            _ => {}
        }
    }

    pub(in crate::core) fn restore_unconsumed_slash_files(&mut self, files: Vec<Local>) {
        if !files.is_empty() {
            self.recover_failed_queue_submission(String::new(), files, None);
        }
    }

    pub(in crate::core) fn keep_pending_steer_slash(&mut self, cmd: SteerCommand) {
        let display = format!("/steer {}", cmd.text);
        if cmd.files.is_empty() {
            self.restore_message(display, None);
        } else {
            self.recover_failed_queue_submission(display, cmd.files, None);
        }
    }

    fn enqueue_steer_fallback(&mut self, text: String, files: Vec<Local>, ok_msg: String) {
        let res = if files.is_empty() {
            self.enqueue_text(text.clone())
                .then_some(())
                .ok_or(Vec::new())
        } else {
            self.enqueue_with_files(text.clone(), files)
        };
        match res {
            Ok(()) => self.sys(ok_msg),
            Err(files) => {
                let err = if self.error.is_empty() {
                    "could not queue prompt".into()
                } else {
                    self.error.clone()
                };
                self.keep_pending_steer_slash(SteerCommand {
                    binding: self.binding,
                    session: self.chat.id.clone(),
                    text,
                    files,
                });
                self.sys(err);
            }
        }
    }
}
