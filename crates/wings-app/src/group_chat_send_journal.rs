//! Durable compare-and-set journal for canonical group chat send intents
//! (Hermes Desktop `plugins/hermes-bots/canonical-group-send.ts`).
//!
//! One unresolved intent per `(connection_id, profile, room_id)` slot, persisted
//! atomically (`0600`, `sync_all` + rename) before any `groups.send` leaves.
//! All windows in the process share [`GroupSendJournalGlobal`], so concurrent
//! sends converge on a single durable `event_id`.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, ErrorKind, Read};
use std::path::{Path, PathBuf};

use gpui::{App, BorrowAppContext, Global};
use serde_json::{Map, Value};
use wings_i18n::generated::strings;
use wings_protocol::groups::attachments::{MAX_ATTACHMENTS_PER_MESSAGE, RoomAttachmentManifest};
use wings_protocol::groups::new_group_uuid;

use super::super::room_view::RoomReply;
use crate::upstream::bridge_ops::themes::{
    atomic_write_0600, ensure_private_dir, is_real_dir, open_regular_readonly,
};
use crate::workspace::draft_store;

/// File name storing durable group send intents beside `wings-drafts.json`.
pub(crate) const JOURNAL_FILE_NAME: &str = "wings-group-sends.json";
const MAX_JOURNAL_FILE_BYTES: u64 = 4 * 1024 * 1024;
const JOURNAL_NS: &str = "canonical-group-send-v1";

fn default_attempts() -> u64 {
    // Entries persisted before `attempts` existed may already have been sent.
    1
}

/// Authority binding isolating one canonical group chat room in the journal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RoomBinding {
    pub(crate) connection_id: String,
    pub(crate) profile: String,
    pub(crate) room_id: String,
}

impl RoomBinding {
    pub(crate) fn new(connection_id: &str, profile: &str, room_id: &str) -> Self {
        Self {
            connection_id: connection_id.to_owned(),
            profile: profile.to_owned(),
            room_id: room_id.to_owned(),
        }
    }

    fn key(&self) -> Result<String, &'static str> {
        let ok = |s: &str| !s.trim().is_empty() && !s.chars().any(char::is_control);
        if !ok(&self.connection_id) || !ok(&self.profile) || !ok(&self.room_id) {
            return Err(strings::BOTS_GROUP_SEND_ROUTE_REQUIRED);
        }
        serde_json::to_string(&[
            JOURNAL_NS,
            &self.connection_id,
            &self.profile,
            &self.room_id,
        ])
        .map_err(|_| strings::BOTS_GROUP_SEND_ROUTE_REQUIRED)
    }
}

/// One prepared canonical group send intent kept until proven posted or withdrawn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PreparedSend {
    pub(crate) connection_id: String,
    pub(crate) profile: String,
    pub(crate) room_id: String,
    pub(crate) event_id: String,
    pub(crate) text: String,
    pub(crate) thread_id: String,
    pub(crate) attachments: Vec<RoomAttachmentManifest>,
    /// Requests that may have posted this intent (`+1` before each send, `-1`
    /// when proven unadmitted or stopped before leaving). `0` means nothing posted.
    pub(crate) attempts: u64,
    /// `true` for entries saved without an `attempts` count (cannot be decremented below 1).
    legacy_attempts: bool,
    /// `true` once the last attempt was withdrawn so a reopen shows an editable draft.
    pub(crate) handed_back: bool,
}

impl PreparedSend {
    #[cfg(test)]
    pub(crate) fn fresh_for_test(
        connection_id: &str,
        profile: &str,
        room_id: &str,
        text: &str,
    ) -> Self {
        Self::fresh(
            &RoomBinding::new(connection_id, profile, room_id),
            text,
            &[],
            None,
        )
    }

    fn fresh(
        binding: &RoomBinding,
        text: &str,
        attachments: &[RoomAttachmentManifest],
        thread: Option<&str>,
    ) -> Self {
        let event_id = new_group_uuid();
        let thread_id = thread
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&event_id)
            .to_owned();
        Self {
            connection_id: binding.connection_id.clone(),
            profile: binding.profile.clone(),
            room_id: binding.room_id.clone(),
            event_id,
            text: text.to_owned(),
            thread_id,
            attachments: attachments.to_vec(),
            attempts: 0,
            legacy_attempts: false,
            handed_back: false,
        }
    }

    fn to_json(&self) -> Result<Value, String> {
        let mut obj = Map::new();
        obj.insert(
            "connection_id".into(),
            Value::String(self.connection_id.clone()),
        );
        obj.insert("profile".into(), Value::String(self.profile.clone()));
        obj.insert("room_id".into(), Value::String(self.room_id.clone()));
        obj.insert("event_id".into(), Value::String(self.event_id.clone()));
        obj.insert("text".into(), Value::String(self.text.clone()));
        obj.insert("thread_id".into(), Value::String(self.thread_id.clone()));
        if !self.attachments.is_empty() {
            obj.insert(
                "attachments".into(),
                serde_json::to_value(&self.attachments).map_err(|e| e.to_string())?,
            );
        }
        if !self.legacy_attempts {
            obj.insert("attempts".into(), Value::from(self.attempts));
        }
        if self.handed_back {
            obj.insert("handed_back".into(), Value::Bool(true));
        }
        Ok(Value::Object(obj))
    }

    fn from_json(value: &Value) -> Result<Self, &'static str> {
        let bad = strings::BOTS_GROUP_SAVED_MESSAGE_UNREADABLE;
        let obj = value.as_object().ok_or(bad)?;
        let req = |k: &str| {
            obj.get(k)
                .and_then(Value::as_str)
                .map(str::to_owned)
                .ok_or(bad)
        };
        let attachments = match obj.get("attachments") {
            None | Some(Value::Null) => Vec::new(),
            Some(raw) => serde_json::from_value(raw.clone()).map_err(|_| bad)?,
        };
        let (attempts, legacy_attempts) = match obj.get("attempts") {
            None => (default_attempts(), true),
            Some(raw) => (raw.as_u64().ok_or(bad)?, false),
        };
        let handed_back = match obj.get("handed_back") {
            None => false,
            Some(raw) => raw.as_bool().ok_or(bad)?,
        };
        Ok(Self {
            connection_id: req("connection_id")?,
            profile: req("profile")?,
            room_id: req("room_id")?,
            event_id: req("event_id")?,
            text: req("text")?,
            thread_id: req("thread_id")?,
            attachments,
            attempts,
            legacy_attempts,
            handed_back,
        })
    }

    /// Matches `sameGroupPayload` in `canonical-group-workspace.tsx:47-50`,
    /// normalizing whitespace around `text` to match `build_room_send_params`.
    pub(crate) fn same_payload(
        &self,
        text: &str,
        attachments: &[RoomAttachmentManifest],
        thread: Option<&str>,
    ) -> bool {
        self.text.trim() == text.trim()
            && self.attachments == attachments
            && thread.is_none_or(|t| self.thread_id == t)
    }

    /// Preserves a reply thread across editing without locking a new-thread `event_id`.
    pub(crate) fn draft_thread(&self) -> Option<String> {
        (self.thread_id != self.event_id).then(|| self.thread_id.clone())
    }

    fn validate(&self, binding: &RoomBinding, expected_key: &str) -> Result<(), &'static str> {
        let own = RoomBinding::new(&self.connection_id, &self.profile, &self.room_id);
        let ok_id = |s: &str| !s.trim().is_empty() && !s.chars().any(char::is_control);
        let valid = own.key().ok().as_deref() == Some(expected_key)
            && self.room_id == binding.room_id
            && ok_id(&self.event_id)
            && ok_id(&self.thread_id)
            && !self.text.contains('\0')
            && self.attachments.len() <= MAX_ATTACHMENTS_PER_MESSAGE
            && (!self.handed_back || self.attempts == 0);
        if valid {
            Ok(())
        } else {
            Err(strings::BOTS_GROUP_SAVED_MESSAGE_UNREADABLE)
        }
    }
}

/// This window's own unsent draft held while the room's pending intent occupies the box.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct HeldDraft {
    pub(crate) text: String,
    pub(crate) attachments: Vec<RoomAttachmentManifest>,
    pub(crate) reply: Option<RoomReply>,
}

impl HeldDraft {
    pub(crate) fn is_empty(&self) -> bool {
        self.text.trim().is_empty() && self.attachments.is_empty() && self.reply.is_none()
    }
}

/// Joins newer held words onto an existing [`HeldDraft`] without overwriting it
/// (Hermes Desktop `holdDraft`, `canonical-group-workspace.tsx:84-93`).
pub(crate) fn hold_draft(held: Option<HeldDraft>, next: HeldDraft) -> Option<HeldDraft> {
    if next.is_empty() {
        return held;
    }
    let Some(held) = held.filter(|h| !h.is_empty()) else {
        return Some(next);
    };
    let text = match (held.text.trim().is_empty(), next.text.trim().is_empty()) {
        (true, true) => String::new(),
        (false, true) => held.text,
        (true, false) => next.text,
        (false, false) => format!("{}\n\n{}", held.text, next.text),
    };
    let mut ids: HashSet<String> = held
        .attachments
        .iter()
        .map(|a| a.attachment_id.clone())
        .collect();
    let mut attachments = held.attachments;
    for att in next.attachments {
        if ids.insert(att.attachment_id.clone()) {
            attachments.push(att);
        }
    }
    Some(HeldDraft {
        text,
        attachments,
        reply: held.reply,
    })
}

fn split_journal_path(path: &Path) -> io::Result<(&Path, PathBuf)> {
    let raw = path.to_string_lossy();
    let (Some(name), Some(raw_parent)) = (path.file_name(), path.parent()) else {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "invalid journal path",
        ));
    };
    let parent = raw_parent.components().as_path();
    let bad_tail = raw.ends_with(['/', '\\']) || raw.ends_with("/.") || raw.ends_with("\\.");
    if raw.is_empty() || raw.contains('\0') || bad_tail || !parent.is_absolute() {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "invalid journal path",
        ));
    }
    Ok((parent, parent.join(name)))
}

fn load_map(path: &Path) -> Result<HashMap<String, Value>, String> {
    let unreadable = || strings::BOTS_GROUP_SAVED_MESSAGES_UNREADABLE.to_owned();
    let (parent, dest) = split_journal_path(path).map_err(|_| unreadable())?;
    match fs::symlink_metadata(parent) {
        Ok(_) if !is_real_dir(parent) => return Err(unreadable()),
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(HashMap::new()),
        Err(_) => return Err(unreadable()),
        Ok(_) => {}
    }
    match fs::symlink_metadata(&dest) {
        Ok(meta) if !meta.file_type().is_file() => return Err(unreadable()),
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(HashMap::new()),
        Err(_) => return Err(unreadable()),
        Ok(_) => {}
    }
    let (file, len) = open_regular_readonly(&dest).map_err(|_| unreadable())?;
    if len > MAX_JOURNAL_FILE_BYTES {
        return Err(unreadable());
    }
    let mut buf = Vec::new();
    if file
        .take(MAX_JOURNAL_FILE_BYTES + 1)
        .read_to_end(&mut buf)
        .is_err()
        || buf.len() as u64 > MAX_JOURNAL_FILE_BYTES
    {
        return Err(unreadable());
    }
    let Value::Object(obj) = serde_json::from_slice::<Value>(&buf).map_err(|_| unreadable())?
    else {
        return Err(unreadable());
    };
    Ok(obj.into_iter().collect())
}

fn save_map(path: &Path, entries: &HashMap<String, Value>) -> Result<(), String> {
    let (parent, dest) = split_journal_path(path).map_err(|e| e.to_string())?;
    let mut obj = Map::with_capacity(entries.len());
    for (k, v) in entries {
        obj.insert(k.clone(), v.clone());
    }
    let body = serde_json::to_vec(&Value::Object(obj)).map_err(|e| e.to_string())?;
    if body.len() as u64 > MAX_JOURNAL_FILE_BYTES {
        return Err("journal exceeds size limit".to_owned());
    }
    ensure_private_dir(parent).map_err(|e| e.to_owned())?;
    atomic_write_0600(&dest, &body).map_err(|e| e.to_string())
}

/// Process-wide owner of the canonical group send journal.
#[derive(Default)]
pub(crate) struct GroupSendJournalGlobal {
    path: Option<PathBuf>,
    load_error: Option<String>,
    entries: HashMap<String, Value>,
}

impl Global for GroupSendJournalGlobal {}

impl GroupSendJournalGlobal {
    /// Opens a journal backed by `path` (failing read leaves `load_error` set without writing).
    pub(crate) fn for_path(path: PathBuf) -> Self {
        let mut this = Self {
            path: Some(path),
            load_error: None,
            entries: HashMap::new(),
        };
        this.reload_inner();
        this
    }

    fn reload_inner(&mut self) {
        let Some(path) = self.path.as_deref() else {
            self.load_error = None;
            return;
        };
        match load_map(path) {
            Ok(entries) => {
                self.entries = entries;
                self.load_error = None;
            }
            Err(err) => {
                self.load_error = Some(err);
            }
        }
    }

    fn ensure_ready(&self) -> Result<(), String> {
        match &self.load_error {
            Some(err) => Err(err.clone()),
            None => Ok(()),
        }
    }

    fn get_parsed(
        &self,
        binding: &RoomBinding,
        key: &str,
    ) -> Result<Option<PreparedSend>, &'static str> {
        let Some(raw) = self.entries.get(key) else {
            return Ok(None);
        };
        let entry = PreparedSend::from_json(raw)?;
        entry.validate(binding, key)?;
        Ok(Some(entry))
    }

    fn compare_and_set(
        &mut self,
        binding: &RoomBinding,
        key: &str,
        expected: Option<&PreparedSend>,
        next: Option<PreparedSend>,
    ) -> Result<(bool, Option<PreparedSend>), String> {
        self.ensure_ready()?;
        let current = self.get_parsed(binding, key).map_err(str::to_owned)?;
        if current.as_ref() != expected {
            return Ok((false, current));
        }
        let encoded = next.as_ref().map(PreparedSend::to_json).transpose()?;
        let prev = match encoded {
            Some(val) => self.entries.insert(key.to_owned(), val),
            None => self.entries.remove(key),
        };
        if let Some(path) = self.path.as_deref()
            && let Err(err) = save_map(path, &self.entries)
        {
            match prev {
                Some(old) => {
                    self.entries.insert(key.to_owned(), old);
                }
                None => {
                    self.entries.remove(key);
                }
            }
            return Err(err);
        }
        Ok((true, next))
    }
}

fn ensure_global(preset: Option<&str>, cx: &mut App) {
    if cx.has_global::<GroupSendJournalGlobal>() {
        return;
    }
    let path = draft_store::io_allowed(preset)
        .then(wings_platform::app_log::config_dir)
        .flatten()
        .map(|dir| dir.join(JOURNAL_FILE_NAME));
    let global = match path {
        Some(p) => GroupSendJournalGlobal::for_path(p),
        None => GroupSendJournalGlobal::default(),
    };
    cx.set_global(global);
}

fn with_journal<R>(
    preset: Option<&str>,
    cx: &mut App,
    f: impl FnOnce(&mut GroupSendJournalGlobal) -> R,
) -> R {
    ensure_global(preset, cx);
    cx.update_global::<GroupSendJournalGlobal, _>(|g, _| f(g))
}

pub(crate) fn reload(preset: Option<&str>, cx: &mut App) {
    with_journal(preset, cx, GroupSendJournalGlobal::reload_inner);
}

pub(crate) fn read(
    preset: Option<&str>,
    binding: &RoomBinding,
    cx: &mut App,
) -> Result<Option<PreparedSend>, String> {
    let key = binding.key().map_err(str::to_owned)?;
    with_journal(preset, cx, |g| {
        g.ensure_ready()?;
        g.get_parsed(binding, &key).map_err(str::to_owned)
    })
}

/// Payload fields for creating or replacing a journaled send intent.
pub(crate) struct SendPayload<'a> {
    pub(crate) text: &'a str,
    pub(crate) attachments: &'a [RoomAttachmentManifest],
    pub(crate) thread: Option<&'a str>,
}

/// Create-if-absent: returns the single durable winner for `binding`.
pub(crate) fn prepare(
    preset: Option<&str>,
    binding: &RoomBinding,
    payload: SendPayload<'_>,
    cx: &mut App,
) -> Result<PreparedSend, String> {
    let key = binding.key().map_err(str::to_owned)?;
    with_journal(preset, cx, |g| {
        g.ensure_ready()?;
        if let Some(existing) = g.get_parsed(binding, &key).map_err(str::to_owned)? {
            return Ok(existing);
        }
        let fresh = PreparedSend::fresh(binding, payload.text, payload.attachments, payload.thread);
        let (_, stored) = g.compare_and_set(binding, &key, None, Some(fresh.clone()))?;
        Ok(stored.unwrap_or(fresh))
    })
}

/// Replaces an unadmitted (`attempts == 0`) intent with edited words; returns the
/// existing intent if another window is sending it again, or `None` if settled.
pub(crate) fn replace(
    preset: Option<&str>,
    binding: &RoomBinding,
    event_id: &str,
    payload: SendPayload<'_>,
    cx: &mut App,
) -> Result<Option<PreparedSend>, String> {
    let key = binding.key().map_err(str::to_owned)?;
    with_journal(preset, cx, |g| {
        g.ensure_ready()?;
        let Some(existing) = g.get_parsed(binding, &key).map_err(str::to_owned)? else {
            return Ok(None);
        };
        if existing.event_id != event_id {
            return Ok(None);
        }
        if existing.attempts != 0 {
            return Ok(Some(existing));
        }
        let fresh = PreparedSend::fresh(binding, payload.text, payload.attachments, payload.thread);
        let (applied, stored) =
            g.compare_and_set(binding, &key, Some(&existing), Some(fresh.clone()))?;
        if applied {
            Ok(Some(fresh))
        } else {
            Ok(stored.filter(|s| s.event_id == event_id))
        }
    })
}

/// Compare-and-delete `event_id` after a confirmed `groups.send` receipt.
pub(crate) fn retire(
    preset: Option<&str>,
    binding: &RoomBinding,
    event_id: &str,
    cx: &mut App,
) -> Result<(), String> {
    let key = binding.key().map_err(str::to_owned)?;
    with_journal(preset, cx, |g| {
        g.ensure_ready()?;
        let Some(entry) = g.get_parsed(binding, &key).map_err(str::to_owned)? else {
            return Ok(());
        };
        if entry.event_id != event_id {
            return Ok(());
        }
        let _ = g.compare_and_set(binding, &key, Some(&entry), None)?;
        Ok(())
    })
}

/// Records one outgoing attempt before dispatch. Returns `None` when another window
/// already finished with `event_id`.
pub(crate) fn attempt(
    preset: Option<&str>,
    binding: &RoomBinding,
    event_id: &str,
    override_text: Option<&str>,
    cx: &mut App,
) -> Result<Option<PreparedSend>, String> {
    let key = binding.key().map_err(str::to_owned)?;
    with_journal(preset, cx, |g| {
        g.ensure_ready()?;
        let Some(entry) = g.get_parsed(binding, &key).map_err(str::to_owned)? else {
            return Ok(None);
        };
        if entry.event_id != event_id {
            return Ok(None);
        }
        let mut next = entry.clone();
        next.attempts = next.attempts.saturating_add(1);
        next.handed_back = false;
        if entry.attempts == 0
            && let Some(text) = override_text
        {
            text.clone_into(&mut next.text);
        }
        let (applied, stored) = g.compare_and_set(binding, &key, Some(&entry), Some(next))?;
        Ok(if applied { stored } else { None })
    })
}

/// Withdraws one request that provably admitted nothing. Returns remaining attempts
/// (`0` = safe to hand back for editing), or `None` if the slot moved on.
pub(crate) fn withdraw(
    preset: Option<&str>,
    binding: &RoomBinding,
    event_id: &str,
    cx: &mut App,
) -> Result<Option<u64>, String> {
    release_attempt(preset, binding, event_id, true, cx)
}

/// Marks `event_id` handed back only when zero attempts were ever recorded (used when
/// a send is cancelled before `attempt` runs, so prior uncertain attempts stay counted).
pub(crate) fn hand_back_if_unattempted(
    preset: Option<&str>,
    binding: &RoomBinding,
    event_id: &str,
    cx: &mut App,
) -> Result<Option<u64>, String> {
    release_attempt(preset, binding, event_id, false, cx)
}

fn release_attempt(
    preset: Option<&str>,
    binding: &RoomBinding,
    event_id: &str,
    decrement: bool,
    cx: &mut App,
) -> Result<Option<u64>, String> {
    let key = binding.key().map_err(str::to_owned)?;
    with_journal(preset, cx, |g| {
        g.ensure_ready()?;
        let Some(entry) = g.get_parsed(binding, &key).map_err(str::to_owned)? else {
            return Ok(None);
        };
        if entry.event_id != event_id {
            return Ok(None);
        }
        let left = if decrement && !entry.legacy_attempts {
            entry.attempts.saturating_sub(1)
        } else {
            entry.attempts
        };
        let mut next = entry.clone();
        next.attempts = left;
        next.handed_back = left == 0;
        if next == entry {
            return Ok(Some(left));
        }
        let (applied, _) = g.compare_and_set(binding, &key, Some(&entry), Some(next))?;
        Ok(applied.then_some(left))
    })
}
