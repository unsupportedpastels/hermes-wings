//! Scoped to one Client. All calls use its normal id allocator and profile.
use super::*;
use std::collections::{HashSet, VecDeque};
#[path = "mail_delta.rs"]
mod mail_delta;
#[path = "mail_skin.rs"]
mod mail_skin;
pub use mail_delta::{MAX_ROW_READS, SessionsDelta};
pub use mail_skin::PendingSkinChange;
#[path = "mail_review.rs"]
pub mod mail_review;
#[path = "mail_routines.rs"]
mod mail_routines;
pub use mail_routines::routines_attention_count;
use mail_routines::{routine_status, stamp};
#[cfg(test)]
mod tests;

const MAX_NOTIFICATION_EVENTS: usize = 64;
const MAX_NOTIFICATION_OWNERS: usize = 256;
const NO_SESSION_OWNER: &str = "\0";

#[derive(Default)]
struct NoticeOwners {
    sessions: HashSet<String>,
    shared: bool,
}
#[derive(serde::Deserialize)]
pub struct Run {
    pub session_id: String,
    pub job_name: String,
    pub preview: String,
    pub delivered_at: f64,
    pub running: bool,
    pub unread: bool,
}
#[derive(serde::Deserialize)]
struct Page {
    items: Vec<Run>,
    unread_count: usize,
}
#[derive(Default)]
pub struct Mail {
    pub version: u64,
    pub items: Vec<Run>,
    pub unread: usize,
    pub loaded: bool,
    pub failed: bool,
    pub unsupported: bool,
    pub fetching: bool,
    again: bool,
    writes: HashMap<String, Option<u64>>,
    locked: HashSet<String>,
    pub jobs_dirty: bool,
    pub projects_dirty: bool,
    pub pushes: bool,
    pub dirty: bool,
    changes: mail_delta::ChangeTracker,
    notifications: VecDeque<NotificationEvent>,
    notification_owners: HashMap<String, NoticeOwners>,
    notification_owner_order: VecDeque<String>,
    pending_skin_change: Option<PendingSkinChange>,
    pub tray: Tray,
}
impl Mail {
    pub fn read_only(&self, tab: &Tab) -> bool {
        self.locked.iter().any(|id| tab.owns_session(id))
    }
    fn remove_notification_owner(&mut self, key: &str) {
        if self.notification_owners.remove(key).is_some()
            && let Some(pos) = self.notification_owner_order.iter().position(|k| k == key)
        {
            self.notification_owner_order.remove(pos);
        }
    }
    /// Release one owner (or all owners when `session_id` is `None`) for a keyed
    /// notification dismissed locally without a wire `notification.clear`.
    pub fn dismiss_notification_owner(&mut self, key: &str, session_id: Option<&str>) {
        let key = key.trim();
        if key.is_empty() {
            return;
        }
        match session_id.map(str::trim) {
            Some(sid) => {
                let sid = if sid.is_empty() {
                    NO_SESSION_OWNER
                } else {
                    sid
                };
                let empty = self.notification_owners.get_mut(key).is_some_and(|entry| {
                    entry.sessions.remove(sid);
                    entry.sessions.is_empty()
                });
                if empty {
                    self.remove_notification_owner(key);
                }
            }
            None => self.remove_notification_owner(key),
        }
    }
    pub(super) fn reset_transport(&mut self) {
        self.pushes = false;
        self.dirty = false;
        self.jobs_dirty = false;
        self.projects_dirty = false;
        self.fetching = false;
        self.again = false;
        self.changes.reset();
        self.notifications.clear();
        self.notification_owners.clear();
        self.notification_owner_order.clear();
        self.pending_skin_change = None;
        for item in &mut self.items {
            if self.writes.get(&item.session_id) == Some(&None) && !item.unread {
                item.unread = true;
                self.unread = self.unread.saturating_add(1);
            }
        }
        self.writes.clear();
    }
    fn commit(&mut self, id: u64, mut page: Page) {
        self.version = id;
        for item in &mut page.items {
            if !item.running {
                self.locked.remove(&item.session_id);
            }
            // An old page can arrive even after inbox.read succeeded. A list SENT after its ack wins.
            if let Some(ack) = self.writes.get(&item.session_id) {
                if ack.is_some_and(|through| id > through) {
                    self.writes.remove(&item.session_id);
                } else if item.unread {
                    item.unread = false;
                    page.unread_count = page.unread_count.saturating_sub(1);
                }
            }
        }
        self.writes
            .retain(|_, ack| !ack.is_some_and(|through| id > through));
        self.locked
            .retain(|sid| page.items.iter().any(|r| r.session_id == *sid && r.running));
        self.items = page.items;
        self.unread = page.unread_count;
        self.loaded = true;
        self.failed = false;
        self.unsupported = false;
    }
}
impl Client {
    pub fn mail_account(&self) -> Option<&Connection> {
        self.connection
            .as_ref()
            .filter(|c| c.oauth && !c.token.is_empty() && !self.one_use)
    }
    pub fn refresh_mail(&mut self) {
        if self.phase != Phase::Online {
            return;
        }
        if self.mail.fetching {
            self.mail.again = true;
            return;
        }
        let before = self.next_id;
        self.rpc(Action::InboxList, "inbox.list", json!({"limit":200}));
        if self.next_id != before && self.pending.contains_key(&self.next_id) {
            self.mail.fetching = true;
        }
    }
    pub fn open_mail(&mut self, version: u64, id: &str) -> bool {
        if self.phase != Phase::Online || self.mail.version != version || id.is_empty() {
            return false;
        }
        let Some(item) = self.mail.items.iter().find(|i| i.session_id == id) else {
            return false;
        };
        let running = item.running;
        let read = item.unread;
        self.open_session(id);
        if self.phase != Phase::Online || !self.owns_session(id) {
            return false;
        }
        if running {
            self.mail.locked.insert(id.to_owned());
        }
        if read {
            let before = self.next_id;
            self.rpc(
                Action::InboxRead {
                    session: id.into(),
                    view: self.view_id,
                },
                "inbox.read",
                json!({"session_id":id,"read":true}),
            );
            if self.next_id != before && self.pending.contains_key(&self.next_id) {
                if let Some(row) = self.mail.items.iter_mut().find(|r| r.session_id == id) {
                    row.unread = false;
                }
                self.mail.unread = self.mail.unread.saturating_sub(1);
                self.mail.writes.insert(id.into(), None);
            }
        }
        true
    }
    pub(super) fn mail_page(&mut self, id: u64, result: Result<Value, &str>) {
        self.mail.fetching = false;
        let error = result.as_ref().err().copied();
        if let Ok(v) = result
            && self.in_scope(&v)
            && v["items"]
                .as_array()
                .is_some_and(|rows| rows.iter().all(|row| self.in_scope(row)))
            && let Ok(page) = serde_json::from_value::<Page>(v)
            && page.items.iter().all(|r| !r.session_id.trim().is_empty())
        {
            self.mail.commit(id, page);
        } else if error.is_some_and(|s| {
            let m = s.to_lowercase();
            m.contains("-32601")
                || m.contains("unknown method")
                || m.contains("method not found")
                || m.contains("method-not-found")
                || m.contains("no such method")
        }) {
            self.mail.unsupported = true;
            self.mail.loaded = false;
            self.mail.failed = false;
            self.mail.items.clear();
            self.mail.unread = 0;
            self.mail.locked.clear();
            self.mail.writes.clear();
        } else if !self.mail.loaded {
            self.mail.failed = true;
        }
        if std::mem::take(&mut self.mail.again) && !self.mail.unsupported {
            self.refresh_mail();
        }
    }
    pub(super) fn mail_read(&mut self, id: String, view: u64, v: Value) {
        if v["session_id"] == id && v["unread"] == false && self.in_scope(&v) {
            self.mail.writes.insert(id, Some(self.next_id));
            return;
        }
        self.mail.writes.remove(&id);
        if let Some(item) = self
            .mail
            .items
            .iter_mut()
            .find(|i| i.session_id == id && !i.unread)
        {
            item.unread = true;
            self.mail.unread = self.mail.unread.saturating_add(1);
        }
        if let Some(tab) = self
            .tabs
            .iter_mut()
            .find(|t| t.view_id == view && t.owns_session(&id))
        {
            tab.error = "Could not mark the result as read".into();
        }
    }
    /// Drain the active slot's `sessions.changed` dirty flag.
    /// Parked agent slots retain their own flag until activated.
    pub fn take_sessions_dirty(&mut self) -> bool {
        self.take_sessions_delta().is_some()
    }
    /// Drain the active slot's `cron.changed` dirty flag.
    /// Parked agent slots retain their own flag until activated.
    pub fn take_jobs_dirty(&mut self) -> bool {
        std::mem::take(&mut self.mail.jobs_dirty)
    }
    /// Drain the active slot's `projects.changed` dirty flag.
    /// Parked agent slots retain their own flag until activated.
    pub fn take_projects_dirty(&mut self) -> bool {
        std::mem::take(&mut self.mail.projects_dirty)
    }
    /// Drain queued gateway `notification.show` / `notification.clear` events
    /// for the active slot in FIFO order.
    pub fn take_notification_events(&mut self) -> Vec<NotificationEvent> {
        self.mail.notifications.drain(..).collect()
    }
    /// Release one owner (or all owners when `session_id` is `None`) for a keyed
    /// notification dismissed locally on the active slot.
    pub fn dismiss_notification_owner(&mut self, key: &str, session_id: Option<&str>) {
        self.mail.dismiss_notification_owner(key, session_id);
    }
    /// Drain the latest pending built-in or custom skin update received via
    /// `skin.changed` for the active slot.
    pub fn take_pending_skin_change(&mut self) -> Option<PendingSkinChange> {
        self.mail.pending_skin_change.take()
    }
    fn change_in_scope(&self, p: &Value, body: &Value) -> bool {
        self.in_scope(p)
            && self.in_scope(body)
            && body["profiles"]
                .as_array()
                .is_none_or(|ps| ps.is_empty() || ps.iter().any(|s| s == self.profile()))
    }
    fn skin_in_scope(&self, p: &Value, body: &Value) -> bool {
        self.in_scope(p)
            && body
                .get("profile")
                .is_none_or(|v| v.is_null() || v == self.profile())
            && body["profiles"]
                .as_array()
                .is_none_or(|ps| ps.is_empty() || ps.iter().any(|s| s == self.profile()))
    }
    fn non_empty_field<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
        let s = field(v, key).trim();
        (!s.is_empty()).then_some(s)
    }
    fn push_notification(&mut self, event: NotificationEvent) {
        if self.mail.notifications.len() >= MAX_NOTIFICATION_EVENTS {
            self.mail.notifications.pop_front();
        }
        self.mail.notifications.push_back(event);
    }
    fn record_notification_show(&mut self, p: &Value, body: &Value) {
        let Some(text) = Self::non_empty_field(body, "text") else {
            return;
        };
        let tone = match field(body, "level").trim().to_ascii_lowercase().as_str() {
            "success" => NotificationTone::Success,
            "warn" | "warning" => NotificationTone::Warn,
            "error" => NotificationTone::Error,
            _ => NotificationTone::Info,
        };
        let is_ttl = field(body, "kind").trim().eq_ignore_ascii_case("ttl");
        let default_ms =
            matches!(tone, NotificationTone::Info | NotificationTone::Success).then_some(5_000);
        let duration_ms = is_ttl
            .then(|| body["ttl_ms"].as_u64().filter(|&ms| ms > 0).or(default_ms))
            .flatten();
        let id = Self::non_empty_field(body, "key")
            .or_else(|| Self::non_empty_field(body, "id"))
            .map(str::to_owned);
        let detail = Self::non_empty_field(body, "detail");
        let review = id
            .as_deref()
            .filter(|_| detail.is_none())
            .and_then(|key| mail_review::parse(key, text));
        let id = id.map(|key| match review {
            Some(_) => mail_review::notice_id(&key, self.profile()),
            None => key,
        });
        let session_id = Self::non_empty_field(p, "session_id").map(str::to_owned);
        if let Some(ref key) = id {
            let owner = session_id.as_deref().unwrap_or(NO_SESSION_OWNER);
            if !self.mail.notification_owners.contains_key(key) {
                while self.mail.notification_owners.len() >= MAX_NOTIFICATION_OWNERS {
                    if let Some(oldest) = self.mail.notification_owner_order.pop_front() {
                        self.mail.notification_owners.remove(&oldest);
                    } else {
                        self.mail.notification_owners.clear();
                    }
                }
                self.mail.notification_owner_order.push_back(key.clone());
            }
            let entry = self
                .mail
                .notification_owners
                .entry(key.clone())
                .or_default();
            if entry.sessions.contains(owner) || entry.sessions.len() < MAX_NOTIFICATION_OWNERS {
                entry.sessions.insert(owner.to_owned());
                if entry.sessions.len() > 1 {
                    entry.shared = true;
                }
            }
        }
        let title = self.redact(review.as_ref().map_or(text, |r| r.title.as_str()));
        let message = review.as_ref().map(|r| r.message.as_str()).or(detail);
        let message = message.map(|d| self.redact(d));
        self.push_notification(NotificationEvent::Show {
            id,
            title,
            message,
            tone,
            duration_ms,
            session_id,
        });
    }
    fn record_notification_clear(&mut self, p: &Value, body: &Value) {
        let Some(key) = Self::non_empty_field(body, "key") else {
            return;
        };
        let review = mail_review::notice_id(key, self.profile());
        let key = if self.mail.notification_owners.contains_key(&review) {
            review.as_str()
        } else {
            key
        };
        let scope = match body.get("scope") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => match s.trim() {
                "session" => Some("session"),
                "account" => Some("account"),
                _ => return,
            },
            Some(_) => return,
        };
        let session_id = Self::non_empty_field(p, "session_id").map(str::to_owned);
        let clear_session = if scope == Some("session") {
            let Some(sid) = session_id else {
                return;
            };
            if let Some(entry) = self.mail.notification_owners.get_mut(key) {
                entry.sessions.remove(&sid);
                if !entry.sessions.is_empty() {
                    return;
                }
                let shared = entry.shared;
                self.mail.remove_notification_owner(key);
                if shared { None } else { Some(sid) }
            } else {
                Some(sid)
            }
        } else {
            self.mail.remove_notification_owner(key);
            None
        };
        self.push_notification(NotificationEvent::Clear {
            id: key.to_owned(),
            session_id: clear_session,
        });
    }
    fn record_skin_change(&mut self, body: &Value) {
        if let Some(change) = mail_skin::parse_skin_change(body) {
            self.mail.pending_skin_change = Some(change);
        }
    }
    pub(super) fn mail_event(&mut self, method: &str, p: &Value) {
        if method != "event" {
            return;
        }
        let body = &p["payload"];
        if p["type"] == "cron.changed"
            && self.in_scope(p)
            && self.in_scope(body)
            && !self.mail.changes.is_duplicate_broadcast("cron", body)
        {
            self.mail.jobs_dirty = true;
        }
        if self.phase == Phase::Connecting && p["type"] == "gateway.ready" {
            self.mail.pushes = body["change_events"] == true;
        }
        if self.phase == Phase::Online {
            if p["type"] == "sessions.changed" && self.in_scope(p) && self.in_scope(body) {
                let profile = self.profile().to_owned();
                self.mail.changes.note_other_profiles(&profile, body);
                self.elsewhere.note(body);
            }
            match p["type"].as_str() {
                Some("sessions.changed") if self.change_in_scope(p, body) => {
                    let profile = self.profile().to_owned();
                    if self.mail.changes.record_sessions_changed(&profile, body) {
                        self.mail.dirty = true;
                    }
                }
                Some("projects.changed") if self.change_in_scope(p, body) => {
                    if !self.mail.changes.is_duplicate_broadcast("projects", body) {
                        self.mail.projects_dirty = true;
                    }
                }
                Some("notification.show") if self.change_in_scope(p, body) => {
                    self.record_notification_show(p, body);
                }
                Some("notification.clear") if self.change_in_scope(p, body) => {
                    self.record_notification_clear(p, body);
                }
                Some("skin.changed") if self.skin_in_scope(p, body) => {
                    self.record_skin_change(body);
                }
                _ => {}
            }
        }
    }
}
// The Portal bell is a single multi-item tray backed by Desktop's 11-item registry
// (`6ecdb1f5:tray-items.tsx:513-544`, `store/notification-tray.ts`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TrayItemId {
    SignUp,
    RoutineResult,
    AppUpdate,
    BackendUpdateWait,
    UsageStats,
    FreeTierNotice,
    NewVersion,
    RenameSplash,
    FirstTimeSplash,
    CheckIn,
    MobileApp,
}

impl TrayItemId {
    pub const ALL: [TrayItemId; 11] = [
        Self::SignUp,
        Self::RoutineResult,
        Self::AppUpdate,
        Self::BackendUpdateWait,
        Self::UsageStats,
        Self::FreeTierNotice,
        Self::NewVersion,
        Self::RenameSplash,
        Self::FirstTimeSplash,
        Self::CheckIn,
        Self::MobileApp,
    ];

    pub const fn slug(self) -> &'static str {
        match self {
            Self::SignUp => "sign-up",
            Self::RoutineResult => "routine-result",
            Self::AppUpdate => "app-update",
            Self::BackendUpdateWait => "backend-update-wait",
            Self::UsageStats => "usage-stats",
            Self::FreeTierNotice => "free-tier-notice",
            Self::NewVersion => "new-version",
            Self::RenameSplash => "rename-splash",
            Self::FirstTimeSplash => "first-time-splash",
            Self::CheckIn => "check-in",
            Self::MobileApp => "mobile-app",
        }
    }

    /// True when seen/cleared tokens persist even while the item is absent
    /// (`6ecdb1f5:tray-items.tsx:543`).
    pub const fn keep_while_absent(self) -> bool {
        matches!(self, Self::MobileApp)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    pub title: String,
    pub job: String,
    pub profile: String,
    pub revision: String,
    pub when: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrayEntry {
    pub id: TrayItemId,
    pub news: String,
}

#[derive(Default)]
pub struct TraySources {
    pub sign_up_required: bool,
    pub app_update_version: Option<String>,
    pub backend_update_wait_tasks: Option<usize>,
    pub usage_stats_in_tray: bool,
    pub free_tier_notice_id: Option<String>,
    pub new_version_ready: bool,
    pub rename_splash_reopenable: bool,
    pub first_time_splash_reopenable: bool,
    pub check_in_reopenable: bool,
    pub mobile_app_notice: bool,
}

#[derive(Default)]
pub struct Tray {
    current: Option<Notice>,
    pub routines_attention: usize,
    pub sources: TraySources,
    pub new: bool,
    pub new_on_open: HashSet<TrayItemId>,
    pub seen: Option<String>,
    pub cleared: Option<String>,
    seen_tokens: HashMap<TrayItemId, String>,
    cleared_tokens: HashMap<TrayItemId, String>,
}

impl Tray {
    fn extract_latest(jobs: &[Value], filter_profile: Option<&str>) -> Option<Notice> {
        jobs.iter()
            .filter(|j| {
                let e = &j["latest_execution"];
                let prof = field(j, "profile");
                let profile_ok = match filter_profile {
                    Some(p) => prof == p,
                    None => true,
                };
                e["status"] == "completed"
                    && j["last_run_silent"] == false
                    && e["delivery_outcome"] != "failed"
                    && j["last_status"] != "delivery_failed"
                    && profile_ok
                    && !field(j, "id").is_empty()
                    && !field(e, "id").is_empty()
            })
            .max_by(|a, b| {
                stamp(a)
                    .cmp(&stamp(b))
                    .then_with(|| field(b, "name").cmp(field(a, "name")))
            })
            .map(|j| {
                let job = field(j, "id").to_owned();
                let exec = field(&j["latest_execution"], "id");
                let prof = match field(j, "profile") {
                    "" => filter_profile.unwrap_or("default"),
                    p => p,
                };
                let title = ["name", "prompt", "script", "id"]
                    .into_iter()
                    .map(|k| field(j, k).trim())
                    .find(|s| !s.is_empty())
                    .unwrap_or("");
                let title = title
                    .strip_prefix("[bot:")
                    .and_then(|s| s.split_once(']'))
                    .map(|(_, v)| v.trim())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(title);
                Notice {
                    revision: format!("{prof}\0{job}\0{exec}"),
                    job,
                    title: title.into(),
                    profile: prof.into(),
                    when: field(j, "last_run_at").into(),
                }
            })
    }

    pub fn jobs(&mut self, jobs: &[Value], profile: &str) {
        self.current = Self::extract_latest(jobs, Some(profile));
        self.routines_attention = jobs
            .iter()
            .filter(|j| {
                field(j, "profile") == profile
                    && matches!(routine_status(j).1, "Failed" | "Not delivered" | "Overdue")
            })
            .count();
    }

    /// Compute latest routine result across ALL agents on the machine (`tray-items.tsx:313`).
    pub fn jobs_all_agents(&mut self, jobs: &[Value]) {
        self.current = Self::extract_latest(jobs, None);
        self.routines_attention = routines_attention_count(jobs);
    }

    fn raw_news(&self, id: TrayItemId) -> Option<String> {
        match id {
            TrayItemId::SignUp => self.sources.sign_up_required.then(|| "v1".into()),
            TrayItemId::RoutineResult => self.current.as_ref().map(|n| n.revision.clone()),
            TrayItemId::AppUpdate => self.sources.app_update_version.clone(),
            TrayItemId::BackendUpdateWait => self
                .sources
                .backend_update_wait_tasks
                .map(|n| format!("waiting:{n}")),
            TrayItemId::UsageStats => self.sources.usage_stats_in_tray.then(|| "v1".into()),
            TrayItemId::FreeTierNotice => self
                .sources
                .free_tier_notice_id
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            TrayItemId::NewVersion => self.sources.new_version_ready.then(|| "ready".into()),
            TrayItemId::RenameSplash => self.sources.rename_splash_reopenable.then(|| "v1".into()),
            TrayItemId::FirstTimeSplash => self
                .sources
                .first_time_splash_reopenable
                .then(|| "v1".into()),
            TrayItemId::CheckIn => self.sources.check_in_reopenable.then(|| "v1".into()),
            TrayItemId::MobileApp => self.sources.mobile_app_notice.then(|| "v1".into()),
        }
    }

    /// Listed items in exact Desktop `TRAY_ITEMS` table order.
    pub fn items(&self) -> Vec<TrayEntry> {
        TrayItemId::ALL
            .into_iter()
            .filter_map(|id| {
                let news = self.raw_news(id)?;
                if self.cleared_tokens.get(&id) == Some(&news) {
                    return None;
                }
                if id == TrayItemId::RoutineResult && self.cleared.as_ref() == Some(&news) {
                    return None;
                }
                Some(TrayEntry { id, news })
            })
            .collect()
    }

    pub fn listed(&self) -> Option<&Notice> {
        self.current.as_ref().filter(|n| {
            self.cleared.as_ref() != Some(&n.revision)
                && self.cleared_tokens.get(&TrayItemId::RoutineResult) != Some(&n.revision)
        })
    }

    pub fn unseen_ids(&self) -> HashSet<TrayItemId> {
        self.items()
            .into_iter()
            .filter(|entry| {
                let seen_match = self.seen_tokens.get(&entry.id) == Some(&entry.news)
                    || (entry.id == TrayItemId::RoutineResult
                        && self.seen.as_ref() == Some(&entry.news));
                !seen_match
            })
            .map(|e| e.id)
            .collect()
    }

    pub fn unseen_count(&self) -> usize {
        self.unseen_ids().len()
    }

    pub fn unseen(&self) -> bool {
        self.unseen_count() > 0
    }

    pub fn has_new_on_open(&self) -> bool {
        self.items()
            .iter()
            .any(|e| self.new_on_open.contains(&e.id))
            || (self.new && self.listed().is_some())
    }

    pub fn open(&mut self) {
        let unseen = self.unseen_ids();
        self.new_on_open = unseen;
        self.new = !self.new_on_open.is_empty();
        for entry in self.items() {
            self.seen_tokens.insert(entry.id, entry.news);
        }
        self.seen = self.current.as_ref().map(|n| n.revision.clone());
    }

    pub fn mark_all_read(&mut self) {
        self.new_on_open.clear();
        self.new = false;
    }

    pub fn clear_item(&mut self, id: TrayItemId) {
        if let Some(news) = self.raw_news(id) {
            self.cleared_tokens.insert(id, news.clone());
            if id == TrayItemId::RoutineResult {
                self.cleared = Some(news);
            }
        }
        if id == TrayItemId::UsageStats {
            self.sources.usage_stats_in_tray = false;
        }
        self.new_on_open.remove(&id);
        self.new = self
            .items()
            .iter()
            .any(|e| self.new_on_open.contains(&e.id));
    }

    pub fn dismiss(&mut self) {
        self.clear_item(TrayItemId::RoutineResult);
    }
}
