//! A person's prompt sent from another client: `message.start` carries it, so an open chat shows
//! it at once instead of after the reply is stored.
use super::*;

/// What `message.start` says about the prompt of its turn.
struct Prompt {
    text: String,
    media: Vec<RowMedia>,
    submission: String,
}

impl Prompt {
    /// `None` when the gateway sent no prompt (automation, hidden turns, older gateways).
    fn read(p: &Value) -> Option<Self> {
        let mut lines: Vec<&str> = array(&p["user_attachment_refs"])
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|r| r.starts_with("@image:") || r.starts_with("@file:"))
            .collect();
        // Files are read from the leading lines only.
        lines.sort_by_key(|r| r.starts_with("@image:"));
        lines.push(field(p, "user_text"));
        let mut message = json!({"role": "user", "content": lines.join("\n")});
        media::normalize_user_message(&mut message);
        let (text, media) = chat::types::body_and_media(&message);
        let shown = !text.trim().is_empty() || !media.is_empty();
        shown.then(|| Self {
            text,
            media,
            submission: field(p, "user_submission_id").trim().to_owned(),
        })
    }
}

fn is_prompt_row(row: &Row, prompt: &Prompt) -> bool {
    if row.role != "user" {
        return false;
    }
    if prompt.submission.is_empty() || row.submission_ids.is_empty() {
        row.text.trim() == prompt.text.trim()
    } else {
        row.submission_ids.contains(&prompt.submission)
    }
}

/// The row that already shows the prompt of the turn that starts.
fn shown_at(chat: &Chat, prompt: &Prompt, reuse_active: bool) -> Option<usize> {
    let by_id = |r: &Row| r.submission_ids.contains(&prompt.submission);
    if !prompt.submission.is_empty()
        && let Some(i) = chat.rows.iter().rposition(by_id)
    {
        return Some(i);
    }
    // Only this turn's own rows can be matched by their words: people repeat themselves.
    let active = chat.active_user.filter(|_| reuse_active);
    let tail = || {
        let last = |r: &Row| !matches!(r.role, "tool" | "reasoning");
        let i = chat.rows.iter().rposition(last)?;
        chat.rows[i].durable.is_none().then_some(i)
    };
    active
        .or_else(tail)
        .filter(|&i| chat.rows.get(i).is_some_and(|r| is_prompt_row(r, prompt)))
}

/// Shows the prompt a `message.start` carries, unless this window already does.
pub(in crate::core) fn apply_start(chat: &mut Chat, p: &Value, reuse_active: bool) {
    chat.prompt_deferred = false;
    if !field(p, "display_kind").is_empty() {
        return;
    }
    let submission = field(p, "user_submission_id").trim();
    if !submission.is_empty() && chat.hidden_ids.iter().any(|id| id == submission) {
        return;
    }
    if p["user_prompt_deferred"] == true {
        // The stored prompt has more than the gateway can send now. A batch joins several sends,
        // so a row for one of them does not cover it.
        let has_row = |r: &Row| r.submission_ids.iter().any(|id| id == submission);
        chat.prompt_deferred = p["user_prompt_batch"] == true || !chat.rows.iter().any(has_row);
        return;
    }
    let Some(prompt) = Prompt::read(p) else {
        return;
    };
    let i = match shown_at(chat, &prompt, reuse_active) {
        Some(i) => i,
        None => {
            let i = chat.push("user", prompt.text);
            let now = chat::now_ms();
            chat.rows[i].created_at_ms = Some(now);
            chat.rows[i].created_at = Some(now / 1000);
            i
        }
    };
    // A pending row names only the words.
    if chat.rows[i].media.is_empty() && !prompt.media.is_empty() {
        chat.rows[i].media = prompt.media;
        chat.changed();
    }
    chat.rows[i].bind_submission_id(&prompt.submission);
    chat.active_user = Some(i);
}

/// Whether the turn stored more prompts than are shown, such as a correction another client sent
/// while it ran. Call it before the turn is closed.
pub(in crate::core) fn note_complete(chat: &mut Chat, p: &Value) {
    let stored = array(&p["persisted_turn"]["user_row_ids"]).len();
    let Some(first) = chat.active_user.filter(|_| stored > 1) else {
        return;
    };
    let later = chat.rows.iter().skip(first + 1);
    let shown = 1 + later.filter(|r| r.role == "user").count();
    chat.prompt_deferred |= stored > shown;
}

#[cfg(test)]
#[path = "peer_prompt_tests.rs"]
mod tests;
