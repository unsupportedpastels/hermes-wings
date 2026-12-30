//! Runs a prompt again with the files it carried. Every file is uploaded before the conversation is
//! cut, so a refused upload costs nothing.
use super::attachments::{Local, PreparedRef};
use super::*;

/// What an earlier prompt or command of a tab still owes.
#[derive(Default)]
pub struct Replays {
    /// Files uploaded for the prompt that is about to run again.
    pub(super) ready: Option<ResendFiles>,
    pub(super) kept_cut: Option<slash_exec_app::KeptCut>,
    pub(super) left_out: schedule_pick::LeftOut,
    /// Commands only the app can carry out.
    pub app: Vec<slash_exec_app::AppCommand>,
}

impl Replays {
    pub(super) fn take_ready(&mut self, key: u64) -> Option<ResendFiles> {
        self.ready.take().filter(|f| f.key == key)
    }
}

/// The gateway's names for the files of prompt `key`, and how its bubble shows them.
#[derive(Clone, Debug, Default)]
pub(super) struct ResendFiles {
    key: u64,
    refs: Vec<String>,
    media: Vec<Value>,
    shown: Vec<chat::RowMedia>,
    /// The pictures themselves, for when the message comes back.
    local: Vec<Local>,
}

impl ResendFiles {
    /// The message as it can stand in the message box: files on the gateway by name.
    pub(super) fn give_back(self, text: String) -> (String, Vec<Local>) {
        let (named, _) = self.unsent_parts(&text);
        (named, self.local)
    }

    /// The message text (with gateway file names) and local files, without taking ownership.
    pub(super) fn unsent_parts(&self, text: &str) -> (String, &[Local]) {
        if self.refs.is_empty() {
            return (text.to_owned(), &self.local);
        }
        let named = format!("{}\n\n{text}", self.refs.join("\n"));
        (named.trim_end().to_owned(), &self.local)
    }

    /// The text as it goes over the wire, file references first, like a new message.
    pub(super) fn apply(&self, params: &mut Value) {
        let text = field(params, "text").to_owned();
        let mut parts = Vec::new();
        if !self.refs.is_empty() {
            parts.push(self.refs.join("\n"));
        }
        if !text.trim().is_empty() {
            parts.push(text);
        }
        if parts.is_empty() {
            parts.push("What do you see in this image?".into());
        }
        params["text"] = json!(parts.join("\n\n"));
        if !self.media.is_empty() {
            params["attachments"] = json!(self.media);
        }
    }
}

fn file_ref(m: &chat::RowMedia) -> String {
    if m.src.contains(char::is_whitespace) {
        format!("@file:`{}`", m.src)
    } else {
        format!("@file:{}", m.src)
    }
}

impl Tab {
    /// Puts an edit that did not go out back into the message box, with its files.
    pub(super) fn return_edit(&mut self, text: String, files: Option<ResendFiles>) {
        let (text, files) = files.unwrap_or_default().give_back(text);
        if files.is_empty() {
            return self.recover_edit_draft(text);
        }
        self.recover_failed_queue_submission(text, files, None);
    }
}

/// A prompt whose files are being uploaded.
pub(super) struct Resend {
    binding: u64,
    session: String,
    text: String,
    edited: bool,
    local: Vec<Local>,
    /// How many of `local` are uploaded.
    done: usize,
    files: ResendFiles,
}

impl Resend {
    /// An edit whose files are on their way: nothing but this holds it.
    pub(super) fn unsent_edit(&self) -> Option<(String, &[Local])> {
        let (text, _) = self.files.unsent_parts(&self.text);
        self.edited.then_some((text, &self.local))
    }
}

impl Client {
    /// Runs the prompt at `row_index` again with `text`, and everything after it is removed.
    /// `images` are the pictures it goes out with: first its own, in order, then added ones.
    /// Returns false, with the chat untouched, when it cannot be sent whole.
    pub fn resend_prompt(
        &mut self,
        view_id: u64,
        row_index: usize,
        text: String,
        images: Vec<Attachment>,
        edited: bool,
    ) -> bool {
        let Some(tab) = self.index_of(view_id) else {
            return false;
        };
        let mut started = false;
        self.with_tab(tab, |c| {
            started = c.start_resend(row_index, text.trim().to_owned(), images, edited);
        });
        started
    }

    /// The displayed chat takes changes: it is online, loaded and not read-only.
    pub fn can_rewrite(&self, tab: &Tab) -> bool {
        self.phase_for(tab) == Phase::Online
            && !tab.retry
            && !tab.chat.id.is_empty()
            && !self.mail.read_only(tab)
    }

    /// Puts text the user wrote back into the message box of a chat, beside a newer draft.
    pub fn keep_text(&mut self, view_id: u64, text: String) {
        if let Some(tab) = self.index_of(view_id) {
            self.with_tab(tab, |c| c.recover_edit_draft(text));
        }
    }

    fn start_resend(
        &mut self,
        index: usize,
        text: String,
        images: Vec<Attachment>,
        edited: bool,
    ) -> bool {
        let Some(row) = self.chat.rows.get(index).filter(|r| r.role == "user") else {
            return false;
        };
        if self.phase != Phase::Online || self.chat.id.is_empty() || self.retry || self.opening() {
            return false;
        }
        let own_images = row.media.iter().filter(|m| m.kind == "image").count();
        let whole = |m: &chat::RowMedia| matches!(m.kind, "image" | "file");
        let unchanged = edited && row.text.trim() == text && images.len() == own_images;
        if unchanged || (text.is_empty() && row.media.is_empty() && images.is_empty()) {
            return false;
        }
        if images.len() < own_images || !row.media.iter().all(whole) {
            self.error =
                "This message has an attachment that cannot be sent again from here.".into();
            return false;
        }
        let refs = row.media.iter().filter(|m| m.kind == "file");
        let mut files = ResendFiles {
            key: row.key,
            refs: refs.map(file_ref).collect(),
            media: Vec::new(),
            shown: row.media.clone(),
            local: Vec::new(),
        };
        let mut local = Vec::with_capacity(images.len());
        for image in images {
            match Local::read(image, 25) {
                Ok(file) => local.push(file),
                Err(why) => {
                    self.error = why;
                    return false;
                }
            }
        }
        files
            .shown
            .extend(local[own_images..].iter().map(|f| f.row_media(None)));
        self.replays.ready = None;
        self.error.clear();
        self.advance_resend(Resend {
            binding: self.binding,
            session: self.chat.id.clone(),
            text,
            edited,
            local,
            done: 0,
            files,
        });
        true
    }

    /// Uploads the next file, or cuts and sends once there is none.
    fn advance_resend(&mut self, mut resend: Resend) {
        if let Some(file) = resend.local.get(resend.done) {
            let (method, params) = file.params(&resend.session);
            return self.rpc(Action::Resend(Box::new(resend)), method, params);
        }
        let key = resend.files.key;
        let Some(index) = self.chat.rows.iter().position(|r| r.key == key) else {
            return self.resend_failed(resend, "the chat changed");
        };
        let verb = if resend.edited { "edit" } else { "regenerate" };
        resend.files.local = std::mem::take(&mut resend.local);
        let plain = resend.files.refs.is_empty() && resend.files.media.is_empty();
        self.replays.ready = (!plain).then_some(resend.files);
        self.gated_rewind(index, resend.text, verb);
    }

    pub(super) fn resend_uploaded(&mut self, mut resend: Resend, v: &Value) {
        if self.binding != resend.binding || self.chat.id != resend.session || !self.in_scope(v) {
            return self.resend_failed(resend, "the chat changed");
        }
        match resend.local.get(resend.done).and_then(|f| f.receipt(v)) {
            Some(PreparedRef::Media(media)) => resend.files.media.push(media),
            Some(PreparedRef::File(file)) => {
                // Shown under its new address, so the prompt can run again from there.
                let new = resend.files.shown.len() - resend.local.len() + resend.done;
                resend.files.shown[new] = resend.local[resend.done].row_media(Some(&file));
                resend.files.refs.push(file);
            }
            None => return self.resend_failed(resend, "invalid gateway receipt"),
        }
        resend.done += 1;
        self.advance_resend(resend);
    }

    /// Nothing was cut yet: the chat stays, and an edit goes back to the message box.
    pub(super) fn resend_failed(&mut self, mut resend: Resend, message: &str) {
        let name = resend.local.get(resend.done);
        let name = name.map_or_else(|| "the message".to_owned(), |f| f.name.clone());
        if resend.edited && self.owns_session(&resend.session) {
            resend.files.local = resend.local;
            self.return_edit(resend.text, Some(resend.files));
        }
        let reason = self.plain_reason(super::Asked::Change, message);
        self.error = super::plain_reason::attach_sentence(&name, &reason);
    }

    pub(super) fn take_resend_files(&mut self, key: u64) -> Option<ResendFiles> {
        self.replays.take_ready(key)
    }

    /// Starts the replacement turn on screen, with the files it goes out with.
    pub(super) fn begin_resend(&mut self, pending: &rewind::PendingRewind) {
        let (text, id) = (pending.text.clone(), pending.submission.clone());
        self.chat.begin(text, id);
        if let (Some(i), Some(files)) = (self.chat.active_user, &pending.files) {
            self.chat.rows[i].media = files.shown.clone();
        }
    }
}

#[cfg(test)]
#[path = "resend_tests.rs"]
pub(super) mod tests;
