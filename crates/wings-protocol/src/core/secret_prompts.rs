//! Password, secret and vault requests the gateway raises mid-turn: `sudo`,
//! `display.install.sudo`, `secret`, `vault.unlock_prompt`, `vault.save_login` and
//! `vault.code` (tui_gateway/contracts/server_requests.py; Desktop `store/prompts.ts`,
//! `gateway-event/server-requests.ts`, `components/prompt-overlays.tsx`).
//!
//! Each request is queued under the connection, profile and session that raised it. The
//! answer is the JSON-RPC response `{value}` to that request on that connection, so it
//! cannot reach another chat. An empty value is the refusal every kind understands.
use super::*;
use crate::api::SESSION_INTERRUPTED;
use crate::secret::SecretText;
use std::collections::VecDeque;

const MAX_PROMPTS: usize = 32;
const MAX_SETTLED: usize = 64;

/// What the prompt asks for, with the request's own (never secret) fields.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SecretPromptKind {
    Sudo { command: String },
    InstallSudo,
    Secret { env_var: String, prompt: String },
    VaultUnlock { name: String },
    VaultSave { origin: String, site: String },
    VaultCode { site: String },
}

impl SecretPromptKind {
    fn read(method: &str, p: &Value) -> Option<Self> {
        let text = |key| field(p, key).to_owned();
        let either = |first, second| match field(p, first) {
            "" => text(second),
            found => found.to_owned(),
        };
        Some(match method {
            "sudo" => Self::Sudo {
                command: text("command"),
            },
            "display.install.sudo" => Self::InstallSudo,
            "secret" => Self::Secret {
                env_var: text("env_var"),
                prompt: text("prompt"),
            },
            "vault.unlock_prompt" => Self::VaultUnlock {
                name: either("display_name", "backend"),
            },
            "vault.save_login" => Self::VaultSave {
                origin: text("origin"),
                site: either("site", "origin"),
            },
            "vault.code" => Self::VaultCode { site: text("site") },
            _ => return None,
        })
    }
}

/// Names one request on one connection. Capture it when drawing the prompt: a late click
/// answers that request or nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SecretPromptKey {
    slot: u64,
    profile: String,
    url: String,
    session: String,
    id: Value,
}

impl SecretPromptKey {
    /// The JSON-RPC request id, as text.
    pub fn request_id(&self) -> String {
        self.id
            .as_str()
            .map_or_else(|| self.id.to_string(), str::to_owned)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SecretPrompt {
    pub key: SecretPromptKey,
    pub kind: SecretPromptKind,
    /// The connection generation that delivered it. Another generation cannot answer it
    /// until the gateway delivers it again (`open_requests`).
    epoch: uuid::Uuid,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SecretAnswer {
    Sent,
    /// Nothing waits for this answer any more: expired, answered elsewhere or abandoned.
    Closed,
    /// The connection is down. The prompt stays so the user can answer again.
    Offline,
}

struct TurnWatch {
    index: usize,
    view: u64,
    was_busy: bool,
    ended: bool,
}

/// A chat whose agent asks to use this computer.
pub struct DeviceWait {
    pub key: u64,
    pub slot: u64,
    pub session: String,
    /// Who asks, for a notification. Never what for.
    pub title: String,
}

impl DeviceWait {
    fn raised_by(&self, tab: &Tab) -> bool {
        !self.session.is_empty() && self.slot == tab.slot && self.session == tab.chat.id
    }
}

#[derive(Default)]
pub(in crate::core) struct SecretPrompts {
    open: VecDeque<SecretPrompt>,
    /// Requests closed on a live connection. A snapshot read before the answer landed must
    /// not bring one back.
    settled: VecDeque<(uuid::Uuid, Value)>,
    watch: Option<TurnWatch>,
    device_waits: Vec<DeviceWait>,
}

impl Client {
    pub(in crate::core) fn secret_prompt_on(&self, slot: u64) -> bool {
        self.secrets.open.iter().any(|p| p.key.slot == slot)
    }
}

impl SecretPrompts {
    fn waits_on_device(&self, tab: &Tab) -> bool {
        self.device_waits.iter().any(|wait| wait.raised_by(tab))
    }

    fn settle(&mut self, epoch: uuid::Uuid, id: Value) {
        if self.settled.len() >= MAX_SETTLED {
            self.settled.pop_front();
        }
        self.settled.push_back((epoch, id));
    }

    fn close(&mut self, gone: impl Fn(&SecretPrompt) -> bool) {
        for prompt in std::mem::take(&mut self.open) {
            if gone(&prompt) {
                self.settle(prompt.epoch, prompt.key.id);
            } else {
                self.open.push_back(prompt);
            }
        }
    }
}

impl Client {
    /// Oldest first, across every chat and connection.
    pub fn secret_prompts(&self) -> impl Iterator<Item = &SecretPrompt> {
        self.secrets.open.iter()
    }

    /// The prompt the window showing `view` must draw: that chat's oldest, or one that
    /// belongs to no chat (the screen package install).
    pub fn secret_prompt_for(&self, view: Option<u64>) -> Option<&SecretPrompt> {
        let tab = view.and_then(|v| self.tabs.iter().find(|t| t.view_id == v));
        self.secrets.open.iter().find(|p| {
            p.key.session.is_empty()
                || tab.is_some_and(|t| !t.history.is_unconfirmed() && Self::raised_by(p, t))
        })
    }

    /// The prompts `tab`'s chat raised.
    pub fn secret_prompts_of<'a>(
        &'a self,
        tab: &'a Tab,
    ) -> impl Iterator<Item = &'a SecretPrompt> + 'a {
        self.secrets.open.iter().filter(|p| Self::raised_by(p, tab))
    }

    fn raised_by(prompt: &SecretPrompt, tab: &Tab) -> bool {
        !prompt.key.session.is_empty()
            && prompt.key.slot == tab.slot
            && prompt.key.session == tab.chat.id
    }

    /// Answers `key` with `{value}`. An empty value refuses. `value` is taken only when it is
    /// sent, so an offline attempt keeps what was typed.
    pub fn answer_secret_prompt(
        &mut self,
        key: &SecretPromptKey,
        value: &mut SecretText,
    ) -> SecretAnswer {
        let Some(index) = self.secrets.open.iter().position(|p| &p.key == key) else {
            return SecretAnswer::Closed;
        };
        if self
            .tabs
            .iter()
            .any(|t| Self::raised_by(&self.secrets.open[index], t) && t.history.is_unconfirmed())
        {
            return SecretAnswer::Offline;
        }
        let epoch = self.secrets.open[index].epoch;
        let live = self
            .slot_state(key.slot)
            .is_some_and(|(phase, now, profile, url)| {
                phase == Phase::Online && now == epoch && profile == key.profile && url == key.url
            });
        if !live && !value.is_empty() {
            return SecretAnswer::Offline;
        }
        let mut sent = false;
        let back = self.slot;
        if live && self.activate(key.slot) {
            let mut result = serde_json::Map::new();
            result.insert("value".into(), std::mem::take(value).into_value());
            sent = self
                .tx
                .send(Command::Reply {
                    id: key.id.clone(),
                    result: Ok(Value::Object(result)),
                })
                .is_ok();
            self.activate(back);
        }
        self.secrets.close(|p| &p.key == key);
        self.sync_secret_prompts();
        if sent {
            SecretAnswer::Sent
        } else {
            SecretAnswer::Closed
        }
    }

    /// Takes a prompt request off the wire; true when it is dealt with. A request for a chat
    /// that is still attaching is left for `route_frame` to hold. Notifications are only read.
    pub(in crate::core) fn take_secret_frame(&mut self, event: &Event) -> bool {
        match event {
            Event::Request { id, method, params } => {
                self.park_secret(id, method, params) || self.park_window_request(id, method, params)
            }
            Event::Notification { method, params } if method == "event" => {
                self.cancel_window_request(params);
                self.note_secret_event(params);
                false
            }
            _ => false,
        }
    }

    fn park_secret(&mut self, id: &Value, method: &str, params: &Value) -> bool {
        let Some(kind) = SecretPromptKind::read(method, params) else {
            return false;
        };
        if !self.in_scope(params) {
            return false;
        }
        // The screen install belongs to the connection that asked for it, never to a chat.
        let session = match kind {
            SecretPromptKind::InstallSudo => "",
            _ => field(params, "session_id"),
        };
        if !session.is_empty() {
            let slot = self.slot;
            let Some(tab) = self
                .tabs
                .iter()
                .find(|t| t.slot == slot && t.chat.id == session)
            else {
                return false;
            };
            // Desktop `declineIfSessionStopped`: a turn being stopped gets no new prompt.
            let view = tab.view_id;
            let stopping = self
                .pending
                .values()
                .any(|p| p.owner == Some(view) && matches!(p.action, Action::Stop));
            if stopping {
                let _ = self.tx.send(Command::Reply {
                    id: id.clone(),
                    result: Err(SESSION_INTERRUPTED.into()),
                });
                return true;
            }
        }
        self.hold_secret(id, session, kind)
    }

    fn hold_secret(&mut self, id: &Value, session: &str, kind: SecretPromptKind) -> bool {
        let epoch = self.sidebar_epoch;
        if self
            .secrets
            .settled
            .iter()
            .any(|(at, done)| *at == epoch && done == id)
        {
            return true;
        }
        let key = SecretPromptKey {
            slot: self.slot,
            profile: self.profile().to_owned(),
            url: self
                .connection
                .as_ref()
                .map_or_else(String::new, |c| c.url.clone()),
            session: session.to_owned(),
            id: id.clone(),
        };
        let prompt = SecretPrompt { key, kind, epoch };
        if let Some(held) = self.secrets.open.iter_mut().find(|p| p.key == prompt.key) {
            *held = prompt;
        } else if self.secrets.open.len() < MAX_PROMPTS {
            self.secrets.open.push_back(prompt);
        } else {
            return false;
        }
        self.sync_secret_prompts();
        true
    }

    fn note_secret_event(&mut self, params: &Value) {
        if self.secrets.open.is_empty()
            || !self.in_scope(params)
            || !self.in_scope(&params["payload"])
        {
            return;
        }
        let slot = self.slot;
        let kind = field(params, "type");
        if kind == "request.cancel" {
            // Request ids are connection-wide, and a late cancel names only its own request.
            let id = &params["payload"]["id"];
            self.secrets
                .close(|p| p.key.slot == slot && p.key.id == *id);
            return;
        }
        let session = field(params, "session_id");
        if session.is_empty() {
            return;
        }
        self.secrets.watch = self
            .tabs
            .iter()
            .position(|t| t.slot == slot && t.chat.id == session)
            .map(|index| TurnWatch {
                index,
                view: self.tabs[index].view_id,
                was_busy: self.tabs[index].chat.busy,
                ended: matches!(kind, "message.complete" | "error"),
            });
    }

    /// Run after a frame is reduced. Desktop `clearAllPrompts(id, 'turn-end')`: a prompt does
    /// not outlive the turn that raised it.
    pub(in crate::core) fn settle_secret_prompts(&mut self) {
        if let Some(watch) = self.secrets.watch.take()
            && let Some(tab) = self
                .tabs
                .get(watch.index)
                .filter(|t| t.view_id == watch.view && !t.chat.busy)
            && (watch.was_busy || watch.ended)
        {
            let (slot, session) = (tab.slot, tab.chat.id.clone());
            self.secrets
                .close(|p| p.key.slot == slot && p.key.session == session && !session.is_empty());
        }
        self.sync_secret_prompts();
    }

    /// Desktop `stop-turn.ts`: Stop takes the chat's prompts down at once.
    pub(in crate::core) fn stop_secret_prompts(&mut self) {
        self.stop_window_requests();
        let (slot, session) = (self.slot, self.chat.id.clone());
        self.secrets
            .close(|p| p.key.slot == slot && p.key.session == session);
        self.secrets
            .device_waits
            .retain(|wait| wait.slot != slot || wait.session != session);
        self.sync_secret_prompts();
    }

    /// A resume snapshot lists every request still waiting. It drops the ones that ended
    /// while the connection was down and restores those of a chat that was closed here; the
    /// transport does not deliver a request twice on one connection.
    pub(in crate::core) fn restore_secret_prompts(&mut self, snapshot: &Value) {
        let Some(open) = snapshot["open_requests"].as_array() else {
            return self.sync_secret_prompts();
        };
        let (slot, session) = (self.slot, self.chat.id.clone());
        if session.is_empty() {
            return;
        }
        self.secrets.open.retain(|p| {
            p.key.slot != slot
                || p.key.session != session
                || open.iter().any(|r| r["id"] == p.key.id)
        });
        for request in open {
            let params = &request["params"];
            // An owner's snapshot may omit the session: the entry is inside its own.
            if let Some(kind) = SecretPromptKind::read(field(request, "method"), params)
                && kind != SecretPromptKind::InstallSudo
                && self.in_scope(params)
                && matches!(field(params, "session_id"), sid if sid.is_empty() || sid == session)
            {
                self.hold_secret(&request["id"], &session, kind);
            }
        }
        self.sync_secret_prompts();
    }

    /// The chats whose agent waits for the user to let it use this computer. This marks them;
    /// the answer never comes through here.
    pub fn set_device_waits(&mut self, waits: Vec<DeviceWait>) {
        self.secrets.device_waits = waits;
        self.sync_secret_prompts();
    }

    pub fn device_waits_of<'a>(&'a self, tab: &'a Tab) -> impl Iterator<Item = &'a DeviceWait> {
        let waits = self.secrets.device_waits.iter();
        waits.filter(|wait| wait.raised_by(tab))
    }

    /// Drops prompts whose chat or account is gone, then marks the chats still waiting.
    fn sync_secret_prompts(&mut self) {
        let mut open = std::mem::take(&mut self.secrets.open);
        open.retain(|p| {
            let same_account = self
                .slot_state(p.key.slot)
                .is_some_and(|(_, _, profile, url)| profile == p.key.profile && url == p.key.url);
            same_account
                && (p.key.session.is_empty() || self.tabs.iter().any(|t| Self::raised_by(p, t)))
        });
        for tab in &mut self.tabs {
            tab.secret_waiting =
                open.iter().any(|p| Self::raised_by(p, tab)) || self.secrets.waits_on_device(tab);
        }
        self.secrets.open = open;
    }
}

#[cfg(test)]
#[path = "secret_prompts_tests.rs"]
mod tests;
