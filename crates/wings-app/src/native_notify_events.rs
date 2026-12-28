//! Native `BackgroundDone` and `Inbox` notification emitters (`parity13b #16`)
//! backed purely by already-fetched snapshots (zero extra RPCs or timers) plus
//! command-secret scrubbing so OS banners stay plain text, short, and secret-free.

use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use gpui::{BorrowAppContext, Context, Global, Window};
use serde_json::Value;
use wings_i18n::generated::strings as s;
use wings_protocol::core::status_stack::BackgroundState;
use wings_protocol::core::{Client, Phase, Tab};

use super::text::{cap_chars, is_bidi, tab_profile};
use super::{NativeNotifyKind as Kind, NativeNotifyRequest as Req, dispatch_request, tab_sid};
use crate::workspace::WingsWorkspace as Ws;
use crate::workspace::sounds_glue::notify::{ObservationKey, SEED_QUIET_MS, tab_is_online};
use crate::workspace_mutations::norm_profile;

const MAX_BG_VIEWS: usize = 128;
const MAX_INBOX_SCOPES: usize = 64;
const MAX_SETTLED_INBOX_IDS: usize = 256;
const MAX_BG_TITLE_CHARS: usize = 120;
const MAX_BG_LINE_CHARS: usize = 120;
const MAX_BG_BODY_CHARS: usize = 240;
const MAX_INBOX_TITLE_CHARS: usize = 120;
const MAX_INBOX_BODY_CHARS: usize = 240;
const EVENT_COALESCE_TTL_MS: u64 = 30_000;
const INBOX_ROUTE: &str = "/inbox";

const SECRET_KEY_SUFFIXES: &[&str] = &[
    "key",
    "token",
    "secret",
    "password",
    "passwd",
    "pwd",
    "auth",
    "cookie",
    "credential",
    "credentials",
    "private",
    "bearer",
    "apikey",
    "api_key",
    "access_key",
];

fn is_secret_token(raw: &str) -> bool {
    let t = raw.trim_matches(|c: char| matches!(c, '"' | '\'' | ',' | ';' | ')' | '(' | ']' | '['));
    if t.len() < 12 {
        return false;
    }
    let prefixes = [
        "sk-",
        "pk_live_",
        "sk_live_",
        "rk_live_",
        "ghp_",
        "gho_",
        "ghu_",
        "ghs_",
        "ghr_",
        "github_pat_",
        "glpat-",
        "xoxb-",
        "xoxa-",
        "xoxp-",
        "xoxr-",
        "xoxs-",
        "AIza",
        "npm_",
        "hf_",
        "eyJ",
    ];
    if prefixes.iter().any(|p| t.starts_with(p)) {
        return true;
    }
    t.starts_with("AKIA")
        && t.len() == 20
        && t[4..]
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
}

fn is_secret_env_name(name: &str) -> bool {
    let low = name
        .trim_matches(|c: char| matches!(c, '"' | '\'' | ',' | ';'))
        .trim_start_matches('-')
        .to_ascii_lowercase();
    if low.is_empty() {
        return false;
    }
    SECRET_KEY_SUFFIXES.iter().any(|suf| {
        low == *suf || low.ends_with(&format!("_{suf}")) || low.ends_with(&format!("-{suf}"))
    })
}

fn is_auth_header_name(name: &str) -> bool {
    let low = name
        .trim_matches(|c: char| matches!(c, '"' | '\'' | ',' | ';'))
        .to_ascii_lowercase();
    matches!(low.as_str(), "authorization" | "proxy-authorization")
}

/// Returns `true` when `raw` looks like an encoded credential (base64, hex, mixed-case +
/// digit, or known secret prefix) rather than ordinary prose like `"count"` or `"tests"`.
fn looks_like_credential(raw: &str) -> bool {
    let t = raw.trim_matches(|c: char| matches!(c, '"' | '\'' | ',' | ';' | ')' | '(' | ']' | '['));
    if is_secret_token(t) {
        return true;
    }
    if t.len() < 8
        || !t.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=' | b'_' | b'-' | b'.')
        })
    {
        return false;
    }
    let has_digit = t.bytes().any(|b| b.is_ascii_digit());
    let has_upper = t.bytes().any(|b| b.is_ascii_uppercase());
    let has_lower = t.bytes().any(|b| b.is_ascii_lowercase());
    let has_sym = t.bytes().any(|b| matches!(b, b'+' | b'/' | b'=' | b'_'));
    (has_digit && (has_lower || has_upper)) || (has_upper && has_lower) || has_sym
}

fn preserve_quotes(tok: &str, replacement: &str) -> String {
    let lead: String = tok
        .chars()
        .take_while(|c| matches!(c, '"' | '\''))
        .collect();
    let trail: String = tok
        .chars()
        .rev()
        .take_while(|c| matches!(c, '"' | '\'' | ',' | ';'))
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    format!("{lead}{replacement}{trail}")
}

fn scrub_url_userinfo(tok: &str) -> String {
    let Some(scheme_end) = tok.find("://") else {
        return tok.to_owned();
    };
    let after = scheme_end + 3;
    let rest = &tok[after..];
    let auth_end = rest.find(['/', '?', '#', '"', '\'']).unwrap_or(rest.len());
    let auth = &rest[..auth_end];
    let Some(at_pos) = auth.rfind('@') else {
        return tok.to_owned();
    };
    let userinfo = &auth[..at_pos];
    if !userinfo.contains(':') {
        return tok.to_owned();
    }
    let host_and_rest = &rest[at_pos + 1..];
    format!("{}[redacted]@{host_and_rest}", &tok[..after])
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RedactNext {
    None,
    Always,
    IfCredential,
    AuthHeaderValue,
    UserPass,
}

fn strip_ansi_ctrl_bidi(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            if chars.peek() == Some(&'[') {
                let _ = chars.next();
                for n in chars.by_ref() {
                    if ('@'..='~').contains(&n) {
                        break;
                    }
                }
            }
            continue;
        }
        if is_bidi(c) {
            continue;
        }
        if c.is_control() {
            out.push(' ');
        } else {
            out.push(c);
        }
    }
    out
}

fn scrub_line_secrets(line: &str, sec: &[&str]) -> String {
    use wings_protocol::core::Client;
    let pre = Client::redact_credential_shapes(&Client::scrub_literals(line, sec, false));
    let stripped = strip_ansi_ctrl_bidi(&pre);
    let clean = Client::redact_credential_shapes(&Client::scrub_literals(&stripped, sec, false));
    let upper = clean.to_ascii_uppercase();
    if upper.contains("-----BEGIN ") && upper.contains(" KEY-----") {
        return "[redacted]".to_owned();
    }
    let mut out = Vec::new();
    let mut pending = RedactNext::None;
    for tok in clean.split_whitespace() {
        let bare = tok.trim_matches(|c: char| matches!(c, '"' | '\'' | ',' | ';'));
        let low = bare.to_ascii_lowercase();
        match std::mem::replace(&mut pending, RedactNext::None) {
            RedactNext::Always => {
                out.push(preserve_quotes(tok, "[redacted]"));
                continue;
            }
            RedactNext::AuthHeaderValue => {
                if matches!(low.as_str(), "bearer" | "basic" | "token" | "digest") {
                    pending = RedactNext::Always;
                    out.push(tok.to_owned());
                } else {
                    out.push(preserve_quotes(tok, "[redacted]"));
                }
                continue;
            }
            RedactNext::IfCredential => {
                if looks_like_credential(bare) {
                    out.push(preserve_quotes(tok, "[redacted]"));
                    continue;
                }
            }
            RedactNext::UserPass => {
                if let Some((user, _)) = bare.split_once(':') {
                    out.push(preserve_quotes(tok, &format!("{user}:[redacted]")));
                    continue;
                }
            }
            RedactNext::None => {}
        }
        if low == "bearer" {
            pending = RedactNext::Always;
            out.push(tok.to_owned());
            continue;
        }
        if matches!(low.as_str(), "basic" | "token") {
            pending = RedactNext::IfCredential;
            out.push(tok.to_owned());
            continue;
        }
        if matches!(low.as_str(), "-u" | "--user") {
            pending = RedactNext::UserPass;
            out.push(tok.to_owned());
            continue;
        }
        if bare.starts_with("--") && !bare.contains(['=', ':']) && is_secret_env_name(bare) {
            pending = RedactNext::Always;
            out.push(tok.to_owned());
            continue;
        }
        if let Some(stem) = bare.strip_suffix(':')
            && !stem.is_empty()
        {
            if is_auth_header_name(stem) {
                pending = RedactNext::AuthHeaderValue;
                out.push(tok.to_owned());
                continue;
            }
            if is_secret_env_name(stem) {
                pending = RedactNext::Always;
                out.push(tok.to_owned());
                continue;
            }
        }
        let url_clean = scrub_url_userinfo(tok);
        if url_clean != tok {
            out.push(url_clean);
            continue;
        }
        if let Some((k, v)) = tok.split_once('=')
            && !v.is_empty()
            && (is_secret_env_name(k) || is_secret_token(v))
        {
            out.push(format!("{k}=[redacted]"));
            continue;
        }
        if let Some((k, v)) = tok.split_once(':')
            && !v.is_empty()
            && !v.starts_with("//")
            && (is_secret_env_name(k) || is_auth_header_name(k))
        {
            out.push(format!("{k}:[redacted]"));
            continue;
        }
        if is_secret_token(tok) {
            out.push(preserve_quotes(tok, "[redacted]"));
        } else {
            out.push(tok.to_owned());
        }
    }
    out.join(" ")
}

/// Scrubs control/BiDi/ANSI escapes, active connection tokens, and common command/env secrets
/// from a single line or multiline text block.
pub(crate) fn scrub_command_secrets(raw: &str, sec: &[&str]) -> String {
    let norm = raw.replace("\r\n", "\n").replace('\r', "\n");
    let mut lines = Vec::new();
    let mut in_pem = false;
    for line in norm.split('\n') {
        let up = line.to_ascii_uppercase();
        if up.contains("-----BEGIN ") && up.contains(" KEY-----") {
            in_pem = true;
            lines.push("[redacted]".to_owned());
            continue;
        }
        if in_pem {
            if up.contains("-----END ") && up.contains(" KEY-----") {
                in_pem = false;
            }
            continue;
        }
        let scrubbed = scrub_line_secrets(line, sec);
        if !scrubbed.trim().is_empty() {
            lines.push(scrubbed);
        }
    }
    lines.join("\n")
}

/// Formats a `BackgroundDone` OS notification body matching Desktop `composer-status.ts:529-542`,
/// kept plain text, short (`<= 240` chars), and scrubbed of command/output secrets.
pub(crate) fn format_background_body(
    title: &str,
    exit_code: Option<i64>,
    output: Option<&str>,
    sec: &[&str],
) -> String {
    let head_clean = scrub_command_secrets(&title.replace(['\r', '\n', '\t'], " "), sec);
    let mut body = cap_chars(head_clean.trim(), MAX_BG_TITLE_CHARS);
    if let Some(code) = exit_code {
        if body.is_empty() {
            body = format!("exit {code}");
        } else {
            body.push_str(&format!(" (exit {code})"));
        }
    }
    if let Some(out) = output {
        let scrubbed = scrub_command_secrets(out, sec);
        let tail: Vec<String> = scrubbed
            .lines()
            .filter(|l| !l.trim().is_empty())
            .rev()
            .take(3)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .map(|l| cap_chars(l.trim(), MAX_BG_LINE_CHARS))
            .collect();
        if !tail.is_empty() {
            if !body.is_empty() {
                body.push('\n');
            }
            body.push_str(&tail.join("\n"));
        }
    }
    cap_chars(body.trim(), MAX_BG_BODY_CHARS)
}

fn format_inbox_text(raw: &str, max_chars: usize, sec: &[&str]) -> String {
    let flat = raw.replace(['\r', '\n', '\t'], " ");
    let scrubbed = scrub_command_secrets(&flat, sec);
    cap_chars(scrubbed.trim(), max_chars)
}

/// Minimal snapshot of one Inbox routine result row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct InboxItemSnap {
    pub(crate) session_id: String,
    pub(crate) job_name: String,
    pub(crate) preview: String,
    pub(crate) running: bool,
    pub(crate) unread: bool,
}

/// Extracts `items` from a JSON `inbox.list` reply.
pub(crate) fn parse_inbox_items(reply: &Value) -> Vec<InboxItemSnap> {
    let Some(arr) = reply.get("items").and_then(Value::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|v| {
            let sid = v.get("session_id")?.as_str()?.trim();
            if sid.is_empty() {
                return None;
            }
            Some(InboxItemSnap {
                session_id: sid.to_owned(),
                job_name: v
                    .get("job_name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                preview: v
                    .get("preview")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                running: v.get("running").and_then(Value::as_bool).unwrap_or(false),
                unread: v.get("unread").and_then(Value::as_bool).unwrap_or(false),
            })
        })
        .collect()
}

#[derive(Default)]
struct InboxScopeState {
    seeded: bool,
    quiet_until: Option<Instant>,
    last_unread: Option<usize>,
    last_mail_version: u64,
    settled: VecDeque<String>,
}

impl InboxScopeState {
    fn contains(&self, id: &str) -> bool {
        self.settled.iter().any(|s| s == id)
    }

    fn insert(&mut self, id: String) {
        if self.contains(&id) {
            return;
        }
        while self.settled.len() >= MAX_SETTLED_INBOX_IDS {
            self.settled.pop_front();
        }
        self.settled.push_back(id);
    }
}

/// Process-wide tracker for background-task completion and Inbox arrivals so multiple
/// windows share one transition view and never emit duplicate OS notifications.
#[derive(Default)]
pub(crate) struct EventNotifyTracker {
    bg_gen: u64,
    bg_states: HashMap<u64, (ObservationKey, HashMap<String, BackgroundState>)>,
    inbox_gen: u64,
    inbox_scopes: HashMap<String, InboxScopeState>,
}

impl Global for EventNotifyTracker {}

/// Transition baselines belong to the shared protocol client. A second window starts
/// its own connection counter at zero, even when joining a long-running connection.
pub(crate) fn observation_epoch(cx: &gpui::App) -> u64 {
    cx.try_global::<crate::globals::ProtocolClientGlobal>()
        .map_or(0, |g| g.0.notification_generation)
}

/// Borrowed Inbox observation payload passed to [`EventNotifyTracker::observe_inbox`].
pub(crate) struct InboxBatch<'a> {
    pub(crate) gen_id: u64,
    pub(crate) scope_key: &'a str,
    pub(crate) profile: &'a str,
    pub(crate) items: &'a [InboxItemSnap],
    pub(crate) unread_count: Option<usize>,
    pub(crate) from_full_list: bool,
}

impl EventNotifyTracker {
    /// Observes online tabs' background-process rows and returns requests for any task
    /// that transitioned `Running -> Done | Failed` since the previous observation.
    pub(crate) fn observe_background_tabs(
        &mut self,
        gen_id: u64,
        any_online: bool,
        tabs: &[&Tab],
        profile_slots: &HashMap<String, u64>,
        sec: &[&str],
    ) -> Vec<Req> {
        if self.bg_gen != gen_id {
            self.bg_states.clear();
            self.bg_gen = gen_id;
        }
        if !any_online {
            return Vec::new();
        }
        let mut out = Vec::new();
        for &tab in tabs {
            let current: HashMap<String, BackgroundState> = tab
                .chat
                .status_stack
                .background
                .iter()
                .map(|p| (p.id.clone(), p.state))
                .collect();
            let prev = self.bg_states.get(&tab.view_id);
            let key = ObservationKey::of(tab);
            let same_binding = prev.is_some_and(|(b, _)| *b == key);
            if same_binding
                && let Some((_, prev_map)) = prev
                && let Some(sid) = tab_sid(tab)
            {
                let prof = tab_profile(&tab.profile);
                let owner = prof.as_deref().unwrap_or("");
                let slot = profile_slots.get(&tab.profile).copied();
                let stored = (!tab.chat.stored.is_empty()).then(|| tab.chat.stored.clone());
                for proc in &tab.chat.status_stack.background {
                    if proc.state != BackgroundState::Running
                        && prev_map.get(&proc.id) == Some(&BackgroundState::Running)
                    {
                        let title = if proc.state == BackgroundState::Failed {
                            s::NOTIFICATIONS_NATIVE_BACKGROUND_FAILED_TITLE
                        } else {
                            s::NOTIFICATIONS_NATIVE_BACKGROUND_DONE_TITLE
                        };
                        let body = format_background_body(
                            &proc.title,
                            proc.exit_code,
                            proc.output.as_deref(),
                            sec,
                        );
                        let mut req = Req::new(Kind::BackgroundDone, title, body);
                        req.profile = prof.clone();
                        req.slot = slot;
                        req.view_id = Some(tab.view_id);
                        req.session_id = Some(sid.clone());
                        req.focus_session_id = stored.clone();
                        req.tag = Some(format!("{owner}:{sid}:{}", proc.id));
                        req.coalesce_key = Some(format!("bg-done:{owner}:{sid}:{}", proc.id));
                        req.coalesce_ttl_ms = Some(EVENT_COALESCE_TTL_MS);
                        out.push(req);
                    }
                }
            }
            if !self.bg_states.contains_key(&tab.view_id)
                && self.bg_states.len() >= MAX_BG_VIEWS
                && let Some(evict) = self.bg_states.keys().min().copied()
            {
                self.bg_states.remove(&evict);
            }
            self.bg_states.insert(tab.view_id, (key, current));
        }
        out
    }

    /// Observes an Inbox snapshot for `(scope_key, profile)`, seeding on first reply and
    /// suppressing during [`SEED_QUIET_MS`]. Returns a request when new finished unread
    /// routine results arrive.
    pub(crate) fn observe_inbox(
        &mut self,
        batch: InboxBatch<'_>,
        sec: &[&str],
        now: Instant,
    ) -> Option<Req> {
        let InboxBatch {
            gen_id,
            scope_key,
            profile,
            items,
            unread_count,
            from_full_list,
        } = batch;
        if self.inbox_gen != gen_id {
            self.inbox_scopes.clear();
            self.inbox_gen = gen_id;
        }
        let norm_prof = norm_profile(profile);
        let key = format!("{scope_key}\0{norm_prof}");
        if !self.inbox_scopes.contains_key(&key)
            && self.inbox_scopes.len() >= MAX_INBOX_SCOPES
            && let Some(evict) = self.inbox_scopes.keys().min().cloned()
        {
            self.inbox_scopes.remove(&evict);
        }
        let entry = self.inbox_scopes.entry(key).or_default();
        if !entry.seeded {
            for item in items.iter().filter(|i| !i.running) {
                entry.insert(item.session_id.clone());
            }
            entry.seeded = true;
            entry.last_unread = unread_count;
            entry.quiet_until = now.checked_add(Duration::from_millis(SEED_QUIET_MS));
            return None;
        }
        if entry.quiet_until.is_some_and(|until| now < until) {
            for item in items.iter().filter(|i| !i.running) {
                entry.insert(item.session_id.clone());
            }
            if unread_count.is_some() {
                entry.last_unread = unread_count;
            }
            return None;
        }
        entry.quiet_until = None;
        let prev_unread = entry.last_unread.unwrap_or(0);
        if unread_count.is_some() {
            entry.last_unread = unread_count;
        }
        let mut fresh: Vec<&InboxItemSnap> = Vec::new();
        for item in items.iter().filter(|i| !i.running) {
            if item.unread && !entry.contains(&item.session_id) {
                fresh.push(item);
            }
        }
        let finished_ids: Vec<String> = items
            .iter()
            .filter(|i| !i.running)
            .map(|i| i.session_id.clone())
            .collect();
        let first_clone = fresh.first().copied().cloned();
        let fresh_len = fresh.len();
        for id in finished_ids {
            entry.insert(id);
        }
        let first = first_clone?;
        let unread_delta = unread_count
            .map(|u| u.saturating_sub(prev_unread))
            .unwrap_or(0);
        let count = if from_full_list {
            fresh_len
        } else {
            fresh_len.max(unread_delta)
        };
        let (title, body, tag) = if count <= 1 {
            let t = format_inbox_text(&first.job_name, MAX_INBOX_TITLE_CHARS, sec);
            let t = if t.is_empty() { "Inbox".to_owned() } else { t };
            let b = format_inbox_text(&first.preview, MAX_INBOX_BODY_CHARS, sec);
            let b = if b.is_empty() {
                s::INBOX_NO_PREVIEW.to_owned()
            } else {
                b
            };
            (t, b, format!("inbox:{norm_prof}:{}", first.session_id))
        } else {
            (
                wings_i18n::templates::inbox_new_results_title(count),
                s::INBOX_NEW_RESULTS_BODY.to_owned(),
                format!("inbox:{norm_prof}"),
            )
        };
        let mut req = Req::new(Kind::Inbox, title, body);
        req.global = true;
        req.profile = Some(norm_prof.to_owned());
        req.activate = Some(INBOX_ROUTE.to_owned());
        req.tag = Some(tag);
        req.coalesce_key = Some(format!(
            "inbox:{scope_key}:{norm_prof}:{}",
            first.session_id
        ));
        req.coalesce_ttl_ms = Some(EVENT_COALESCE_TTL_MS);
        Some(req)
    }

    /// Observes the active slot's full `client.mail` list when its version advances,
    /// sharing the same `settled` set and coalesce key as `inbox_read::refresh_inbox`.
    pub(crate) fn observe_mail(
        &mut self,
        gen_id: u64,
        selected_connected: bool,
        client: &Client,
        sec: &[&str],
        now: Instant,
    ) -> Option<Req> {
        if !selected_connected || client.phase != Phase::Online || !client.mail.loaded {
            return None;
        }
        let scope = client.gateway_url().unwrap_or("").trim_end_matches('/');
        let profile = norm_profile(client.profile());
        let key = format!("{scope}\0{profile}");
        if self.inbox_gen == gen_id
            && self
                .inbox_scopes
                .get(&key)
                .is_some_and(|e| e.last_mail_version == client.mail.version && e.seeded)
        {
            return None;
        }
        let items: Vec<InboxItemSnap> = client
            .mail
            .items
            .iter()
            .map(|r| InboxItemSnap {
                session_id: r.session_id.clone(),
                job_name: r.job_name.clone(),
                preview: r.preview.clone(),
                running: r.running,
                unread: r.unread,
            })
            .collect();
        let version = client.mail.version;
        let unread = Some(client.mail.unread);
        let req = self.observe_inbox(
            InboxBatch {
                gen_id,
                scope_key: scope,
                profile,
                items: &items,
                unread_count: unread,
                from_full_list: true,
            },
            sec,
            now,
        );
        if let Some(entry) = self.inbox_scopes.get_mut(&key) {
            entry.last_mail_version = version;
        }
        req
    }

    /// Collects all `BackgroundDone` and `Inbox` requests for the current sync tick.
    pub(crate) fn observe_client(
        &mut self,
        gen_id: u64,
        selected_connected: bool,
        client: &Client,
        profile_slots: &HashMap<String, u64>,
        sec: &[&str],
        now: Instant,
    ) -> Vec<Req> {
        let live_views: HashSet<_> = client.tabs.iter().map(|t| t.view_id).collect();
        self.bg_states.retain(|vid, _| live_views.contains(vid));
        let online_tabs: Vec<&Tab> = client
            .tabs
            .iter()
            .filter(|t| tab_is_online(client, t, selected_connected))
            // A reconnect clears these rows until the new process.list arrives.
            .filter(|t| {
                !t.chat.status_stack.background.is_empty() || client.process_list_settled_for(t)
            })
            .collect();
        let mut reqs = self.observe_background_tabs(
            gen_id,
            !online_tabs.is_empty(),
            &online_tabs,
            profile_slots,
            sec,
        );
        if let Some(mail_req) = self.observe_mail(gen_id, selected_connected, client, sec, now) {
            reqs.push(mail_req);
        }
        reqs
    }
}

/// Observes a newly published `inbox.list` reply from `inbox_read::refresh_inbox` and
/// dispatches an `Inbox` native notification when new finished unread items arrive.
pub(crate) fn notify_inbox_reply(
    ws: &Ws,
    scope_key: &str,
    profile: &str,
    reply: &Value,
    w: &mut Window,
    cx: &mut Context<'_, Ws>,
) {
    let items = parse_inbox_items(reply);
    let unread = reply
        .get("unread_count")
        .and_then(Value::as_u64)
        .and_then(|n| usize::try_from(n).ok());
    let (card, conn) = (ws.active_card_token(cx), ws.secondary.active_secret());
    let sec = [card.as_str(), conn.as_str()];
    let gen_id = observation_epoch(cx);
    let now = Instant::now();
    let req = cx.update_default_global::<EventNotifyTracker, _>(|tr, _| {
        tr.observe_inbox(
            InboxBatch {
                gen_id,
                scope_key,
                profile,
                items: &items,
                unread_count: unread,
                from_full_list: false,
            },
            &sec,
            now,
        )
    });
    if let Some(req) = req {
        let _ = dispatch_request(ws, req, w, cx);
    }
}

#[cfg(test)]
#[path = "native_notify_scrub_tests.rs"]
mod scrub_tests;
#[cfg(test)]
#[path = "native_notify_windows_tests.rs"]
mod windows_tests;
