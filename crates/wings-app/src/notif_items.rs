//! Rows of the notification tray and what was read or dismissed in it
//! (`app/discovery/tray-items.tsx`, `store/notification-tray.ts`).
//!
//! An item is remembered by what it announces, not by its name: opening the tray reads nothing,
//! an action or Mark all read does, and the next routine run or update is news again.
//! Everything here is built from state the app already holds; it never asks the gateway.

use std::path::Path;
use std::time::Instant;

use gpui::{Context, Window};
use serde_json::Value;
use wings_i18n::generated::strings as S;
use wings_overview::model::{RoutineResult, RoutineRowModel};
use wings_protocol::core::mail::TrayItemId;
use wings_shell::model::{
    MobileAppNoticeCard, NavDestination, NotificationTrayRow, ShellState, TrayLedger, UpdatePhase,
};
use wings_shell::overlays::HERMES_MOBILE_URL;
use wings_sidebar::waiting::{Lead, Waiter};
use wings_transcript::format_short_relative_time;

use crate::live_client::attention::rooms;
use crate::prefs::{
    load_notification_ledger, load_notification_ledger_from, save_notification_ledger,
    save_notification_ledger_to,
};
use crate::workspace::{ConnectionMode, WingsWorkspace};

pub(crate) const ROUTINE_RESULT_ID: &str = TrayItemId::RoutineResult.slug();
pub(crate) const APP_UPDATE_ID: &str = TrayItemId::AppUpdate.slug();
pub(crate) const USAGE_STATS_ID: &str = TrayItemId::UsageStats.slug();
pub(crate) const MEET_HERMES_ID: &str = TrayItemId::FirstTimeSplash.slug();
pub(crate) const CHECK_IN_ID: &str = TrayItemId::CheckIn.slug();
/// Starts the row of an agent that waits for the user.
const WAITING: &str = "waiting-";
#[path = "tray_account.rs"]
pub(crate) mod account;

pub(crate) const MOBILE_APP_ID: &str = TrayItemId::MobileApp.slug();

/// One listed item and the token of what it announces now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NotificationItem {
    pub(crate) row: NotificationTrayRow,
    pub(crate) token: String,
}

/// `{id}@{news}`, with characters the saved list cannot hold replaced.
pub(crate) fn token(id: &str, news: &str) -> String {
    let clean = |c: char| {
        if c.is_whitespace() || c.is_control() {
            '_'
        } else {
            c
        }
    };
    format!("{id}@{}", news.chars().map(clean).collect::<String>())
}

/// The latest run of a cron job when it finished and had something to show
/// (`routine-model.ts` `latestRoutineResult`).
pub(crate) fn routine_result(job: &Value) -> Option<RoutineResult> {
    let run = &job["latest_execution"];
    let shown = run["status"] == "completed"
        && job["last_run_silent"] == false
        && run["delivery_outcome"] != "failed"
        && job["last_status"] != "delivery_failed";
    let execution_id = run["id"].as_str().filter(|s| shown && !s.is_empty())?;
    let finished_at = job["last_run_at"].as_str().unwrap_or_default().to_owned();
    Some(RoutineResult {
        execution_id: execution_id.to_owned(),
        finished_at,
    })
}

/// An item whose words never change, news once.
fn fixed_item(id: &str, title: &str, description: &str, action: &str) -> NotificationItem {
    NotificationItem {
        token: token(id, "v1"),
        row: NotificationTrayRow {
            id: id.to_owned(),
            title: title.to_owned(),
            description: description.to_owned(),
            action_label: Some(action.to_owned()),
            when: None,
            unseen: true,
        },
    }
}

/// Keep command targets and read tokens distinct even for identical stored IDs on two agents.
fn waiting_id(connection: &str, waiter: &Waiter) -> String {
    use std::fmt::Write;
    let mut id = WAITING.to_owned();
    let owner = waiter.profile.as_deref().unwrap_or_default();
    for part in [connection, owner, &waiter.chat] {
        for byte in part.bytes() {
            if byte.is_ascii_alphanumeric() {
                id.push(char::from(byte));
            } else {
                let _ = write!(id, "_{byte:02x}");
            }
        }
        id.push('-');
    }
    id.pop();
    id
}

/// A question is news once, and again when the same chat asks the next one.
fn waiting_item(connection: &str, waiter: &Waiter) -> NotificationItem {
    let id = waiting_id(connection, waiter);
    let about = [waiter.words.as_str(), waiter.title.trim()];
    let about: Vec<&str> = about.into_iter().filter(|s| !s.is_empty()).collect();
    NotificationItem {
        token: token(&id, &waiter.since.to_string()),
        row: NotificationTrayRow {
            title: waiter.label.clone(),
            description: about.join("\n"),
            action_label: Some(S::REDESIGN_LIBRARY_OPEN_CHAT.to_owned()),
            when: None,
            unseen: true,
            id,
        },
    }
}

/// The tray's items in `TRAY_ITEMS` order, before anything read or dismissed is applied.
pub(crate) fn build_notification_items(
    shell: &ShellState,
    routines: &[RoutineRowModel],
    agent: &str,
    online: bool,
    now: i64,
) -> Vec<NotificationItem> {
    let mut items = Vec::new();
    let newest = routines
        .iter()
        .filter_map(|row| Some((row, row.result.as_ref()?)))
        .min_by(|(a, ra), (b, rb)| {
            // One gateway writes every stamp in the same ISO form, so text order is time order.
            let newer = rb.finished_at.cmp(&ra.finished_at);
            newer.then_with(|| a.name.cmp(&b.name))
        });
    if let Some((routine, result)) = newest {
        let name = routine.name.trim();
        let title = if name.is_empty() { &routine.id } else { name };
        items.push(NotificationItem {
            token: token(
                ROUTINE_RESULT_ID,
                &format!("{}/{}", routine.id, result.execution_id),
            ),
            row: NotificationTrayRow {
                id: ROUTINE_RESULT_ID.to_owned(),
                title: title.to_owned(),
                description: agent.trim().to_owned(),
                action_label: Some(S::REDESIGN_DISCOVERY_ROUTINE_RESULT_ACTION.to_owned()),
                when: format_short_relative_time(&result.finished_at, now),
                unseen: true,
            },
        });
    }
    // An installing update shows in the rail's update row, not here.
    let pending = shell
        .update_phase
        .filter(|p| matches!(p, UpdatePhase::Available | UpdatePhase::Ready));
    if pending.is_some() {
        items.push(NotificationItem {
            token: token(APP_UPDATE_ID, "available"),
            row: NotificationTrayRow {
                id: APP_UPDATE_ID.to_owned(),
                title: S::REDESIGN_DISCOVERY_UPDATE_ITEM_TITLE.to_owned(),
                description: S::REDESIGN_DISCOVERY_UPDATE_ITEM_DESCRIPTION.to_owned(),
                action_label: Some(S::REDESIGN_DISCOVERY_UPDATE_ITEM_ACTION.to_owned()),
                when: None,
                unseen: true,
            },
        });
    }
    if shell.guidance.usage_stats_due && !shell.guidance.usage_card_shown {
        items.push(fixed_item(
            USAGE_STATS_ID,
            S::REDESIGN_USAGE_STATS_TRAY_TITLE,
            S::REDESIGN_USAGE_STATS_TRAY_DESCRIPTION,
            S::REDESIGN_USAGE_STATS_TRAY_ACTION,
        ));
    }
    if online {
        items.push(fixed_item(
            MEET_HERMES_ID,
            S::REDESIGN_FIRST_TIME_TRAY_MEET_TITLE,
            S::REDESIGN_FIRST_TIME_TRAY_MEET_DESCRIPTION,
            S::REDESIGN_FIRST_TIME_TRAY_MEET_ACTION,
        ));
    }
    if shell.guidance.check_in_due {
        items.push(fixed_item(
            CHECK_IN_ID,
            S::REDESIGN_FIRST_TIME_TRAY_CHECK_IN_TITLE,
            S::REDESIGN_FIRST_TIME_TRAY_CHECK_IN_DESCRIPTION,
            S::REDESIGN_FIRST_TIME_TRAY_CHECK_IN_ACTION,
        ));
    }
    if online {
        items.push(NotificationItem {
            token: token(MOBILE_APP_ID, "v1"),
            row: NotificationTrayRow {
                id: MOBILE_APP_ID.to_owned(),
                title: S::REDESIGN_DISCOVERY_MOBILE_APP_TITLE.to_owned(),
                unseen: true,
                ..NotificationTrayRow::default()
            },
        });
    }
    items
}

/// Remembers `token`, replacing what was remembered of the same item before.
fn remember(list: &mut Vec<String>, token: String) {
    let owner = token.split('@').next().unwrap_or_default().to_owned();
    list.retain(|t| t.split_once('@').is_some_and(|(id, _)| id != owner));
    list.push(token);
}

impl WingsWorkspace {
    /// Agents that wait in a chat the user is not looking at.
    fn waiters(&self) -> Vec<Waiter> {
        let looking = self.shell.active_nav == NavDestination::Chats;
        let mut all = self.workspace.sidebar.waiters(None);
        if looking {
            let (profile, chat) = match self.group_chats.active_room.as_ref() {
                Some(room) => (None, Some(room.room_key.as_str())),
                None => (
                    Some(self.workspace.active_profile.as_str()),
                    self.workspace.active_session_id.as_deref(),
                ),
            };
            all.retain(|w| w.profile.as_deref() != profile || Some(w.chat.as_str()) != chat);
        }
        all
    }

    /// Opens the chat behind the tray row `id`. Returns `false` when it is no such row.
    pub(crate) fn open_waiting(
        &mut self,
        id: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !id.starts_with(WAITING) {
            return false;
        }
        let mut all = self.waiters().into_iter();
        if let Some(waiter) = all.find(|x| waiting_id(&self.workspace.connection_id, x) == id) {
            crate::focus_return::suppress_closing_restore(self);
            match waiter.open {
                Lead::Room(key) => rooms::open(self, &key, w, cx),
                Lead::Chat(open) => {
                    if self.shell.active_nav != NavDestination::Chats {
                        self.navigate_to(NavDestination::Chats, Instant::now(), w, cx);
                    }
                    self.handle_sidebar_action(open, w, cx);
                }
            }
        }
        true
    }

    fn notification_items(&self) -> Vec<NotificationItem> {
        let overview = &self.workspace.overview;
        let agent = self.workspace.transcript.agent_name.as_str();
        let online = matches!(
            self.connection_mode,
            ConnectionMode::Connected | ConnectionMode::Fixture
        );
        let now = if self.options.fixture_mode && self.workspace.reference_epoch_s > 0 {
            self.workspace.reference_epoch_s
        } else {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs() as i64)
        };
        let mut items: Vec<_> = self
            .waiters()
            .iter()
            .map(|w| waiting_item(&self.workspace.connection_id, w))
            .collect();
        items.extend(build_notification_items(
            &self.shell,
            &overview.routines,
            agent,
            online,
            now,
        ));
        if let Some(item) = self.live.tray.item(&self.shell.tray_ledger.dismissed) {
            let at = items
                .iter()
                .position(|i| {
                    matches!(
                        i.row.id.as_str(),
                        MEET_HERMES_ID | CHECK_IN_ID | MOBILE_APP_ID
                    )
                })
                .unwrap_or(items.len());
            items.insert(at, item);
        }
        items
    }

    /// Rebuilds the listed rows and the bell's unread count from current state.
    /// Saved tokens are read from disk once.
    pub(crate) fn sync_notifications(&mut self, prefs: Option<&Path>) {
        let preset = self.options.state_preset.is_some();
        if !self.shell.tray_ledger.loaded {
            let (seen, dismissed) = if preset {
                Default::default()
            } else {
                prefs.map_or_else(load_notification_ledger, load_notification_ledger_from)
            };
            self.shell.tray_ledger = TrayLedger {
                loaded: true,
                seen,
                dismissed,
            };
        }
        self.shell.agents_waiting = self.waiters().len();
        let items = self.notification_items();
        // What was read of a question is of no use once it is answered.
        let current = |t: &String| !t.starts_with(WAITING) || items.iter().any(|i| i.token == *t);
        self.shell.tray_ledger.seen.retain(current);
        self.shell.tray_ledger.dismissed.retain(current);
        let ledger = &self.shell.tray_ledger;
        self.shell.free_tier_notice = self.live.tray.card(&ledger.dismissed, &ledger.seen);
        let rows: Vec<NotificationTrayRow> = items
            .into_iter()
            .filter(|item| item.row.id == account::FREE || !ledger.dismissed.contains(&item.token))
            .map(|item| NotificationTrayRow {
                unseen: !ledger.seen.contains(&item.token),
                ..item.row
            })
            .collect();
        self.shell.mobile_app_notice =
            rows.iter()
                .find(|row| row.id == MOBILE_APP_ID)
                .map(|row| MobileAppNoticeCard {
                    cta_url: Some(HERMES_MOBILE_URL.to_owned()),
                    offer_cloud: self.live.tray.paid,
                    unseen: row.unseen,
                });
        // Reference captures pin the bell's count while the tray is closed.
        if !preset || self.shell.notifications_open {
            self.shell.unread_notifications = rows.iter().filter(|row| row.unseen).count();
        }
        self.shell.notification_items = rows;
    }

    fn save_tray_ledger(&self, prefs: Option<&Path>) {
        if self.options.state_preset.is_some() {
            return;
        }
        let (seen, dismissed) = (
            &self.shell.tray_ledger.seen,
            &self.shell.tray_ledger.dismissed,
        );
        if let Some(path) = prefs {
            let _ = save_notification_ledger_to(path, seen, dismissed);
        } else {
            save_notification_ledger(seen, dismissed);
        }
    }

    /// Marks one row read, or every listed row when `id` is `None`.
    pub(crate) fn mark_notifications_read(&mut self, id: Option<&str>, prefs: Option<&Path>) {
        self.sync_notifications(prefs);
        for item in self.notification_items() {
            if id.is_none_or(|id| id == item.row.id) {
                remember(&mut self.shell.tray_ledger.seen, item.token);
            }
        }
        self.save_tray_ledger(prefs);
        self.sync_notifications(prefs);
    }

    /// Takes one row out of the tray until it announces something else.
    pub(crate) fn dismiss_notification(&mut self, id: &str, prefs: Option<&Path>) {
        self.sync_notifications(prefs);
        let mut items = self.notification_items().into_iter();
        if let Some(item) = items.find(|item| item.row.id == id.trim()) {
            if item.row.id == account::FREE {
                if self
                    .shell
                    .free_tier_notice
                    .as_ref()
                    .is_some_and(|n| n.dismissible == Some(false))
                {
                    return;
                }
                let list = &mut self.shell.tray_ledger.dismissed;
                list.retain(|s| s != &item.token);
                let is_notice = |s: &&String| s.starts_with("free-tier-notice@");
                if list.iter().filter(is_notice).count() >= 50
                    && let Some(at) = list.iter().position(|s| is_notice(&s))
                {
                    list.remove(at);
                }
                list.push(item.token);
            } else {
                remember(&mut self.shell.tray_ledger.dismissed, item.token);
            }
            self.save_tray_ledger(prefs);
        }
        self.sync_notifications(prefs);
    }
}

#[cfg(test)]
#[path = "notif_items_tests.rs"]
mod tests;
