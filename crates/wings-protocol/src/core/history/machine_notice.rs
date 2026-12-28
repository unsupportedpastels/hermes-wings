//! Shared machine-notice and async-completion classifier for history, snapshots, and live frames.
//!
//! Mirrors Hermes Desktop `6ecdb1f5` (`apps/desktop/src/lib/chat-messages/hydration.ts`) and the
//! gateway notification formatters (`tools/process_registry_notifications.py`).
//!
//! # Fallback limitation
//! When `display_kind` is absent on a `role == "user"` row persisted by an older server, only exact
//! anchored delegation and background-process completion envelopes are classified. A user-pasted
//! verbatim copy of an old-server envelope carries no provenance metadata to distinguish it from an
//! internal notice; its full text is therefore retained in `RowContent::notice_detail`.
use super::media::lift_media_lines;
use super::normalize::{is_model_only, parse_display_metadata};
use super::*;
use crate::core::error_surface::ErrorSurface;

/// Official `display_kind` values that render as backend-authored system notices.
pub(in crate::core) const NOTICE_DISPLAY_KINDS: &[&str] = &[
    "model_switch",
    "async_delegation_complete",
    "process_complete",
    "auto_continue",
    "personality_switch",
    "failed_turn",
    "failed_turn_retry",
    "content_refused",
];

/// Fallback copy for `content_refused` when `display_metadata.content_refused.notice` is absent
/// (`persistence/conversation/messages.py`, `apps/desktop/src/i18n/en.ts`).
pub(in crate::core) const CONTENT_REFUSED_NOTICE: &str =
    "This message was refused by the model's safety filter — try a different query.";

/// Fallback copy for `failed_turn` / `failed_turn_retry` when row text is blank
/// (`agent/turn_failure_copy.py`, `apps/desktop/src/i18n/en.ts`).
pub(in crate::core) const FAILED_TURN_NOTICE: &str =
    "Your request was not processed. Send it again if you still want me to carry it out.";

const TRANSCRIPT_FOOTER_PREFIX: &str = "Full live transcript (complete tool/assistant trace): ";

/// Normalized presentation produced for a machine-authored transcript notice.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::core) struct MachineNotice {
    /// Canonical `display_kind` identifier.
    pub(in crate::core) kind: &'static str,
    /// Collapsed label (or preserved text for `failed_turn`) displayed as a `system` row.
    pub(in crate::core) text: String,
    /// Optional extracted or raw report detail kept for expandable inspection.
    pub(in crate::core) detail: Option<String>,
    /// True when `text` came from explicit metadata/fixed copy rather than a generic fallback.
    pub(in crate::core) explicit_label: bool,
}

/// Returns `true` when `kind` is an official machine-notice `display_kind`.
pub(in crate::core) fn is_machine_notice(kind: &str) -> bool {
    NOTICE_DISPLAY_KINDS.contains(&kind)
}

/// Returns `true` when `kind` carries expandable async-result detail (or marks a delivered
/// background-result turn boundary).
pub(in crate::core) fn has_notice_kind_detail(kind: &str) -> bool {
    matches!(
        kind,
        "async_delegation_complete" | "process_complete" | "internal_notification"
    )
}

fn canonical_kind(kind: &str) -> Option<&'static str> {
    NOTICE_DISPLAY_KINDS.iter().copied().find(|&k| k == kind)
}

fn line_starts(content: &str) -> impl Iterator<Item = usize> + '_ {
    std::iter::once(0).chain(content.match_indices('\n').map(|(i, _)| i + 1))
}

fn split_important_blocks(content: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    for (idx, _) in content.match_indices("\n\n[IMPORTANT: ") {
        out.push(&content[start..idx]);
        start = idx + 2;
    }
    out.push(&content[start..]);
    out
}

fn is_batch_process_header(inner: &str) -> bool {
    let digits = inner.bytes().take_while(u8::is_ascii_digit).count();
    digits > 0 && inner[digits..].starts_with(" background processes completed.")
}

fn find_line_marker(content: &str, markers: &[&str]) -> Option<usize> {
    for start in line_starts(content) {
        let rest = &content[start..];
        let (line, after_nl) = match rest.find('\n') {
            Some(rel) => (&rest[..rel], start + rel + 1),
            None => (rest, content.len()),
        };
        let line = line.strip_suffix('\r').unwrap_or(line);
        if markers.contains(&line) {
            return Some(after_nl);
        }
    }
    None
}

fn find_batch_task_headers(content: &str) -> Vec<(usize, usize)> {
    let mut tails: Vec<(usize, usize)> = Vec::new();
    for (idx, _) in content.match_indices("  (status=") {
        let (line_end, after_nl) = match content[idx..].find('\n') {
            Some(rel) => (idx + rel, idx + rel + 1),
            None => (content.len(), content.len()),
        };
        let line = content[idx..line_end]
            .strip_suffix('\r')
            .unwrap_or(&content[idx..line_end]);
        if line.ends_with(") ---") && line.len() >= "  (status=) ---".len() {
            tails.push((idx, after_nl));
        }
    }
    if tails.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut cursor = 0usize;
    let mut tail_idx = 0usize;
    for start in line_starts(content) {
        if start < cursor {
            continue;
        }
        let Some(after_dash) = content[start..].strip_prefix("--- ") else {
            continue;
        };
        let mut chars = after_dash.chars();
        if !matches!(chars.next(), Some('✓' | '✗' | '⚠')) {
            continue;
        }
        let Some(after_task) = chars.as_str().strip_prefix(" TASK ") else {
            continue;
        };
        let d1 = after_task.bytes().take_while(u8::is_ascii_digit).count();
        if d1 == 0 || !after_task[d1..].starts_with('/') {
            continue;
        }
        let after_slash = &after_task[d1 + 1..];
        let d2 = after_slash.bytes().take_while(u8::is_ascii_digit).count();
        if d2 == 0 {
            continue;
        }
        let after_count_str = &after_slash[d2..];
        let after_count = content.len() - after_count_str.len();
        while tail_idx < tails.len() && tails[tail_idx].0 < after_count {
            tail_idx += 1;
        }
        let Some(&(ts, te)) = tails.get(tail_idx) else {
            break;
        };
        if ts == after_count || after_count_str.starts_with(": ") {
            out.push((start, te));
            cursor = te;
            tail_idx += 1;
        }
    }
    out
}

pub(super) fn strip_transcript_footer(s: &str) -> &str {
    let trimmed_nl = s.trim_end_matches(['\r', '\n']);
    let Some(nl) = trimmed_nl.rfind('\n') else {
        return s;
    };
    if trimmed_nl[nl + 1..].starts_with(TRANSCRIPT_FOOTER_PREFIX) {
        &trimmed_nl[..nl]
    } else {
        s
    }
}

/// Extracts producer-owned report bodies from an async delegation or process completion payload,
/// stripping task preambles, cron wrappers, and trailing live-transcript pointers.
pub(in crate::core) fn async_result_body(raw: &str) -> Option<String> {
    let content = super::internal_notification::without_provenance_footer(raw);
    let bodies: Vec<&str> = if content.starts_with("[IMPORTANT: ") {
        split_important_blocks(content)
            .into_iter()
            .map(|block| {
                let s = block
                    .strip_prefix("[IMPORTANT:")
                    .unwrap_or(block)
                    .trim_start();
                s.strip_suffix(']').unwrap_or(s)
            })
            .filter(|inner| !is_batch_process_header(inner))
            .collect()
    } else if content.starts_with("[ASYNC DELEGATION") {
        if content.starts_with("[ASYNC DELEGATION BATCH COMPLETE") {
            let headers = find_batch_task_headers(content);
            if !headers.is_empty() {
                let mut slices = Vec::with_capacity(headers.len());
                for (i, &(_, end)) in headers.iter().enumerate() {
                    let stop = headers.get(i + 1).map_or(content.len(), |&(s, _)| s);
                    slices.push(&content[end..stop]);
                }
                slices
            } else {
                match find_line_marker(content, &["--- RESULT ---", "--- ERROR ---"]) {
                    Some(after) => vec![&content[after..]],
                    None => Vec::new(),
                }
            }
        } else {
            match find_line_marker(content, &["--- RESULT ---", "--- ERROR ---"]) {
                Some(after) => vec![&content[after..]],
                None if content.starts_with("[ASYNC DELEGATION TASK FAILED") => content
                    .match_indices('\n')
                    .nth(1)
                    .map(|(i, _)| &content[i + 1..])
                    .into_iter()
                    .collect(),
                None => Vec::new(),
            }
        }
    } else {
        vec![content]
    };

    let total = bodies.len();
    let cleaned: Vec<&str> = bodies
        .into_iter()
        .enumerate()
        .map(|(index, body)| {
            let body = if body.starts_with("Cron job ") {
                find_line_marker(body, &["--- JOB OUTPUT ---"]).map_or(body, |after| &body[after..])
            } else {
                body
            };
            let trimmed = if index + 1 < total {
                strip_transcript_footer(body)
            } else {
                body
            };
            trimmed.trim()
        })
        .filter(|s| !s.is_empty())
        .collect();

    (!cleaned.is_empty()).then(|| cleaned.join("\n\n"))
}

/// Returns the extracted report body for `raw`, keeping a scheduled job's run details, and falling back to `raw` itself when non-empty.
pub(in crate::core) fn notice_detail_for(raw: &str) -> Option<String> {
    if let Some(run) = super::scheduled_report::manual_run_text(raw) {
        return Some(run.to_owned());
    }
    async_result_body(raw).or_else(|| (!raw.trim().is_empty()).then(|| raw.to_owned()))
}

fn delegation_count_label(count: u64) -> String {
    if count == 1 {
        "1 background agent finished".to_owned()
    } else {
        format!("{count} background agents finished")
    }
}

fn parse_task_count(meta: &Value) -> Option<u64> {
    let v = meta.get("task_count")?;
    v.as_u64().or_else(|| {
        let f = v.as_f64()?;
        (f.is_finite() && f >= 0.0 && f.fract() == 0.0 && f <= u64::MAX as f64).then_some(f as u64)
    })
}

fn meta_display_text(meta: Option<&Value>, msg: &Value) -> Option<String> {
    meta.and_then(|m| m.get("display_text"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            msg.get("display_text")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
        })
        .map(str::to_owned)
}

fn content_refused_notice(meta: Option<&Value>) -> Option<&str> {
    meta?
        .get("content_refused")?
        .get("notice")?
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn failed_turn_text(raw: &str, meta: Option<&Value>, msg: &Value) -> String {
    if !raw.trim().is_empty() {
        raw.to_owned()
    } else {
        meta_display_text(meta, msg).unwrap_or_else(|| FAILED_TURN_NOTICE.to_owned())
    }
}

fn failed_turn_retry_detail(meta: Option<&Value>, text: &str) -> Option<String> {
    let m = meta?;
    m.get("failed_turn_retry")
        .and_then(|v| v.get("prompt"))
        .or_else(|| m.get("prompt"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != text.trim())
        .map(str::to_owned)
}

fn has_delegation_header(first_line: &str, em: &str, hy: &str) -> bool {
    let Some(rest) = first_line
        .strip_prefix(em)
        .or_else(|| first_line.strip_prefix(hy))
    else {
        return false;
    };
    rest.strip_suffix(']')
        .is_some_and(|id| !id.trim().is_empty())
}

fn is_single_process_completion_block(block: &str) -> bool {
    if !block.starts_with("[IMPORTANT: Background process ") || !block.ends_with(']') {
        return false;
    }
    let inner = &block[..block.len() - 1];
    let mut lines = inner.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l));
    let Some(first) = lines.next() else {
        return false;
    };
    let Some(rest) = first.strip_prefix("[IMPORTANT: Background process ") else {
        return false;
    };
    let Some((sid, after_sid)) = rest.split_once(' ') else {
        return false;
    };
    if sid.is_empty() || !after_sid.ends_with(").") {
        return false;
    }
    let Some((before_exit, _)) = after_sid.split_once(" (exit code ") else {
        return false;
    };
    let known_status = matches!(
        before_exit,
        "completed normally"
            | "exited"
            | "marked lost because the process backend disappeared"
            | "failed to start"
    ) || before_exit.starts_with("terminated by ");
    if !known_status {
        return false;
    }
    let mut saw_command = false;
    for line in lines {
        if !saw_command {
            saw_command = line.starts_with("Command: ");
        } else if line == "Output:" {
            return true;
        }
    }
    false
}

fn classify_legacy_user_text(raw: &str) -> Option<MachineNotice> {
    if raw.starts_with("[ASYNC DELEGATION BATCH COMPLETE") {
        let first = raw
            .split('\n')
            .next()
            .unwrap_or_default()
            .trim_end_matches('\r');
        if !has_delegation_header(
            first,
            "[ASYNC DELEGATION BATCH COMPLETE — ",
            "[ASYNC DELEGATION BATCH COMPLETE - ",
        ) {
            return None;
        }
        let task_count = find_batch_task_headers(raw).len() as u64;
        if task_count > 0 {
            return Some(MachineNotice {
                kind: "async_delegation_complete",
                text: delegation_count_label(task_count),
                detail: notice_detail_for(raw),
                explicit_label: false,
            });
        }
        if find_line_marker(raw, &["--- ERROR ---"]).is_some() {
            return Some(MachineNotice {
                kind: "async_delegation_complete",
                text: "background agent work finished".to_owned(),
                detail: notice_detail_for(raw),
                explicit_label: false,
            });
        }
        return None;
    }
    if raw.starts_with("[ASYNC DELEGATION COMPLETE") {
        let first = raw
            .split('\n')
            .next()
            .unwrap_or_default()
            .trim_end_matches('\r');
        if has_delegation_header(
            first,
            "[ASYNC DELEGATION COMPLETE — ",
            "[ASYNC DELEGATION COMPLETE - ",
        ) && find_line_marker(raw, &["--- RESULT ---", "--- ERROR ---"]).is_some()
        {
            return Some(MachineNotice {
                kind: "async_delegation_complete",
                text: delegation_count_label(1),
                detail: notice_detail_for(raw),
                explicit_label: false,
            });
        }
        return None;
    }
    if raw.starts_with("[IMPORTANT: ") {
        let blocks = split_important_blocks(raw);
        let matched = if blocks.len() == 1 {
            is_single_process_completion_block(blocks[0])
        } else {
            let head = blocks[0]
                .strip_prefix("[IMPORTANT:")
                .map(str::trim_start)
                .and_then(|s| s.strip_suffix(']'));
            head.is_some_and(is_batch_process_header)
                && blocks[1..]
                    .iter()
                    .all(|b| is_single_process_completion_block(b))
        };
        if matched {
            return Some(MachineNotice {
                kind: "process_complete",
                text: "background process finished".to_owned(),
                detail: notice_detail_for(raw),
                explicit_label: false,
            });
        }
    }
    None
}

/// Classifies a wire message (`REST` row, snapshot message, `pending` entry, or `message.start`)
/// using official `display_kind` first, falling back to strict anchored legacy envelopes only when
/// `role == "user"` and `display_kind` is absent or empty.
pub(in crate::core) fn classify_message(
    role: &str,
    msg: &Value,
    content_override: Option<&str>,
) -> Option<MachineNotice> {
    let raw = content_override.unwrap_or_else(|| {
        msg.get("text")
            .and_then(Value::as_str)
            .or_else(|| msg.get("content").and_then(Value::as_str))
            .unwrap_or_default()
    });
    let raw_kind = field(msg, "display_kind").trim();
    let meta = parse_display_metadata(&msg["display_metadata"]);
    if let Some(pres) = super::internal_notification::declared_presentation(raw_kind, meta.as_ref())
    {
        return match pres {
            super::internal_notification::Presentation::User => None,
            super::internal_notification::Presentation::Notice => {
                let display_text = meta_display_text(meta.as_ref(), msg);
                let parsed = super::internal_notification::parse(raw, display_text.as_deref());
                let detail = (!parsed.body.trim().is_empty()).then_some(parsed.body);
                Some(MachineNotice {
                    kind: "internal_notification",
                    text: parsed.title,
                    detail,
                    explicit_label: display_text.is_some(),
                })
            }
        };
    }
    if !raw_kind.is_empty() {
        let kind = canonical_kind(raw_kind)?;
        let (text, detail, explicit_label) = match kind {
            "model_switch" => ("model changed".to_owned(), None, true),
            "auto_continue" => ("resumed interrupted turn".to_owned(), None, true),
            "personality_switch" => ("personality changed".to_owned(), None, true),
            "failed_turn" => (failed_turn_text(raw, meta.as_ref(), msg), None, true),
            "failed_turn_retry" => {
                let text = failed_turn_text(raw, meta.as_ref(), msg);
                let detail = failed_turn_retry_detail(meta.as_ref(), &text);
                (text, detail, true)
            }
            "content_refused" => {
                let text = content_refused_notice(meta.as_ref())
                    .unwrap_or(CONTENT_REFUSED_NOTICE)
                    .to_owned();
                let detail =
                    (!raw.trim().is_empty() && raw.trim() != text.trim()).then(|| raw.to_owned());
                (text, detail, true)
            }
            "async_delegation_complete" => {
                let (label, explicit) = if let Some(t) = meta_display_text(meta.as_ref(), msg) {
                    (t, true)
                } else if let Some(n) = meta.as_ref().and_then(parse_task_count) {
                    (delegation_count_label(n), false)
                } else {
                    ("background agent work finished".to_owned(), false)
                };
                (label, notice_detail_for(raw), explicit)
            }
            "process_complete" => {
                let (label, explicit) = match meta_display_text(meta.as_ref(), msg) {
                    Some(t) => (t, true),
                    None => ("background process finished".to_owned(), false),
                };
                (label, notice_detail_for(raw), explicit)
            }
            _ => return None,
        };
        return Some(MachineNotice {
            kind,
            text,
            detail,
            explicit_label,
        });
    }
    if role == "user" {
        classify_legacy_user_text(raw)
    } else {
        None
    }
}

/// The error card a stored failed turn keeps in its metadata, if the gateway saved one.
pub(in crate::core) fn failed_turn_card(msg: &Value) -> Option<ErrorCardData> {
    if field(msg, "display_kind").trim() != "failed_turn" {
        return None;
    }
    let meta = parse_display_metadata(&msg["display_metadata"])?;
    let error = field(&meta, "error").trim();
    let surface = ErrorSurface::parse(&meta["error_surface"], error)?;
    Some(ErrorCardData {
        error: if error.is_empty() {
            surface.code.clone()
        } else {
            error.to_owned()
        },
        surface: Some(surface),
        ..ErrorCardData::default()
    })
}

/// Returns `true` when `msg` will be classified as a machine notice.
pub(in crate::core) fn is_notice_message(role: &str, msg: &Value) -> bool {
    let raw_kind = field(msg, "display_kind").trim();
    let meta = parse_display_metadata(&msg["display_metadata"]);
    if let Some(pres) = super::internal_notification::declared_presentation(raw_kind, meta.as_ref())
    {
        return pres == super::internal_notification::Presentation::Notice;
    }
    if !raw_kind.is_empty() {
        return is_machine_notice(raw_kind);
    }
    role == "user" && classify_message(role, msg, None).is_some()
}

/// Returns `true` when a persisted and live `Row` represent the same folded machine notice.
pub(in crate::core) fn rows_match(persisted: &Row, live: &Row) -> bool {
    if let (Some(a), Some(b)) = (
        persisted.durable.or(persisted.durable_id),
        live.durable.or(live.durable_id),
    ) && a != b
    {
        return false;
    }
    if persisted.role != "system" || live.role != "system" || persisted.is_other_turn(live) {
        return false;
    }
    match (
        persisted.display_kind.as_deref(),
        live.display_kind.as_deref(),
    ) {
        (Some(pk), Some(lk)) => {
            pk == lk
                && (persisted.text == live.text
                    || (persisted.notice_detail.is_some()
                        && persisted.notice_detail == live.notice_detail))
        }
        (Some(_), None) | (None, Some(_)) => {
            !persisted.text.is_empty() && persisted.text == live.text
        }
        (None, None) => false,
    }
}

fn notice_row_matches(row: &Row, notice: &MachineNotice) -> bool {
    if row.role != "system" {
        return false;
    }
    match row.display_kind.as_deref() {
        Some(k) => {
            k == notice.kind
                && (row.text == notice.text
                    || (notice.detail.is_some() && row.notice_detail == notice.detail))
        }
        None => !row.text.is_empty() && row.text == notice.text,
    }
}

fn merge_into_notice_row(row: &mut Row, notice: MachineNotice) {
    row.display_kind = Some(notice.kind.to_owned());
    if notice.explicit_label {
        row.text = notice.text;
    }
    if row.notice_detail.is_none() {
        row.notice_detail = notice.detail;
    }
}

/// Applies the optional notice card attached to a live `message.start` payload.
pub(in crate::core) fn apply_live_start(chat: &mut Chat, p: &Value, reuse_active: bool) {
    if field(p, "display_kind") == "hidden" || is_model_only(p) {
        return;
    }
    if let Some(notice) = classify_message("user", p, None) {
        if notice.text.is_empty() {
            return;
        }
        let turn = field(p, "turn_id");
        // Sent again after a reload: the card is there already.
        if !turn.is_empty()
            && let Some(i) = chat.rows.iter().rposition(|r| r.turn_uid == turn)
        {
            chat.active_user = Some(i);
            return;
        }
        if reuse_active
            && let Some(i) = chat.active_user
            && let Some(existing) = chat.rows.get_mut(i)
            && notice_row_matches(existing, &notice)
        {
            merge_into_notice_row(existing, notice);
            chat.changed();
            return;
        }
        let i = chat.push("system", notice.text);
        chat.rows[i].display_kind = Some(notice.kind.to_owned());
        chat.rows[i].notice_detail = notice.detail;
        chat.rows[i].turn_uid = turn.to_owned();
        chat.active_user = Some(i);
        return;
    }
    let display_text = field(p, "display_text");
    if !display_text.trim().is_empty() {
        let i = chat.push("system", display_text.to_owned());
        if chat.active_user.is_none() {
            chat.active_user = Some(i);
        }
    }
}

/// Attaches or deduplicates the started `pending` prompt row from `session.info` / `session.updated`.
pub(in crate::core) fn apply_pending_started(chat: &mut Chat, row: &Value) {
    if chat.active_user.is_some()
        || row["display_kind"] == "hidden"
        || row["automation"] == true
        || is_model_only(row)
    {
        return;
    }
    let tail_anchor = chat
        .rows
        .iter()
        .enumerate()
        .rev()
        .find(|(_, m)| !matches!(m.role, "tool" | "reasoning"))
        .map(|(i, _)| i);
    if let Some(notice) = classify_message("user", row, None) {
        if notice.text.is_empty() {
            return;
        }
        if let Some(i) = tail_anchor
            && notice_row_matches(&chat.rows[i], &notice)
        {
            merge_into_notice_row(&mut chat.rows[i], notice);
            chat.changed();
            chat.active_user = Some(i);
            return;
        }
        let i = chat.push("system", notice.text);
        chat.rows[i].display_kind = Some(notice.kind.to_owned());
        chat.rows[i].notice_detail = notice.detail;
        chat.active_user = Some(i);
        return;
    }
    let text = field(row, "text");
    if text.is_empty() {
        return;
    }
    let sub = field(row, "submission_id");
    let existing = tail_anchor.filter(|&i| {
        chat.rows[i].role == "user"
            && (if !sub.is_empty() && !chat.rows[i].submission_ids.is_empty() {
                chat.rows[i].submission_ids.iter().any(|id| id == sub)
            } else {
                chat.rows[i].text == text
            })
    });
    let idx = existing.unwrap_or_else(|| chat.push("user", text.to_owned()));
    chat.rows[idx].bind_submission_id(sub);
    chat.active_user = Some(idx);
}

/// Strips standalone `MEDIA:` directive lines from a settled assistant row and deduplicates them
/// into `row.media`, leaving fenced code blocks and inline backticks untouched.
pub(in crate::core) fn extract_assistant_row_media(row: &mut Row) {
    if row.streaming || !row.text.contains("MEDIA:") {
        return;
    }
    let (cleaned, items, changed) = lift_media_lines(&row.text);
    if !changed {
        return;
    }
    row.text = cleaned;
    for item in items {
        if let Some(prev) = row.media.iter_mut().find(|m| m.src == item.src) {
            if prev.kind == "file" && item.kind != "file" {
                prev.kind = item.kind;
            }
            if prev.alt.is_empty() && !item.alt.is_empty() {
                prev.alt = item.alt;
            }
        } else {
            row.media.push(RowMedia {
                kind: item.kind,
                src: item.src,
                alt: item.alt,
            });
        }
    }
}

/// Returns `true` when `incoming` matches an already-settled assistant row either verbatim or
/// after stripping standalone `MEDIA:` directives whose targets are already in `row.media`.
pub(in crate::core) fn assistant_text_matches_row(row: &Row, incoming: &str) -> bool {
    if row.text == incoming {
        return true;
    }
    if !incoming.contains("MEDIA:") {
        return false;
    }
    let (cleaned, items, changed) = lift_media_lines(incoming);
    changed
        && row.text == cleaned
        && items
            .iter()
            .all(|item| row.media.iter().any(|m| m.src == item.src))
}

#[cfg(test)]
#[path = "machine_notice_tests.rs"]
mod tests;
