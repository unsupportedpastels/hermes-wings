//! Which guidance the bell offers: the introduction, the check-in and the usage-stats question
//! (`store/{guidance-ledger,check-in,usage-stats-offer,shared-metrics}.ts`).
//!
//! Finished tasks are counted from turns the app already watches. The usage-stats answer lives on
//! the gateway only, so it is read once per gateway and agent while the app runs, and once more
//! when Settings closes with the question still open. The card in the sidebar (`usage_offer`) and
//! the bell's row and dialog all show this one answer. Closing any of them puts the question away
//! on this device; it is not an answer and sends nothing.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Instant;

use gpui::{App, BorrowAppContext, Context, Global, Window};
use serde_json::{Value, json};
use wings_i18n::generated::strings as S;
use wings_platform::device_flags;
use wings_protocol::core::Client;
use wings_shell::model::{GuidanceDialog, NavDestination, ToastTone};

use crate::globals::ProtocolClientGlobal as Pcg;
use crate::notif_items::{CHECK_IN_ID, MEET_HERMES_ID, USAGE_STATS_ID};
use crate::workspace::WingsWorkspace;

const LEDGER_FILE: &str = "guidance";
/// Hermes Desktop `FINISHED_TASK_CHATS_KEPT`.
const CHATS_BEFORE_CHECK_IN: usize = 2;
const METRICS_DOCS_URL: &str =
    "https://hermes-agent.nousresearch.com/docs/developer-guide/relay-shared-metrics";

/// Gateway address and agent the usage-stats answer belongs to.
type Owner = (String, String);

#[derive(Default)]
pub(crate) struct Guidance {
    loaded: bool,
    path: Option<PathBuf>,
    /// Whether the first settled look found an unused Hermes; only a newcomer is asked how it goes.
    newcomer: Option<bool>,
    finished_chats: Vec<String>,
    check_in_answered: bool,
    asked: Option<Owner>,
    /// What each owner said since the app started.
    answers: HashMap<Owner, Option<bool>>,
    /// `Some(reask)` while the owner has not answered.
    usage_offer: Option<bool>,
    /// The question was closed without an answer, on this device.
    put_away: bool,
    /// The card was closed, so the bell asks instead (`usage-stats-offer.ts`).
    card_closed: bool,
    /// An answer is on its way, from whichever window.
    saving: bool,
}

impl Global for Guidance {}

impl Guidance {
    fn load(&mut self) {
        if std::mem::replace(&mut self.loaded, true) {
            return;
        }
        let (card_closed, put_away) = crate::usage_offer::saved_mark();
        self.card_closed |= card_closed;
        self.put_away |= put_away;
        if self.path.is_none() {
            self.path = device_flags::path(LEDGER_FILE);
        }
        let saved = self.path.as_deref().map(device_flags::read_json);
        let saved = saved.unwrap_or_default();
        self.newcomer = saved["newcomer"].as_bool();
        self.check_in_answered = saved["checkInAnswered"] == true;
        let chats = saved["finishedTaskChats"].as_array().into_iter().flatten();
        let ids = chats.filter_map(Value::as_str).map(str::to_owned);
        self.finished_chats = ids.take(CHATS_BEFORE_CHECK_IN).collect();
    }

    fn save(&self) {
        if let Some(path) = &self.path {
            let ledger = json!({
                "newcomer": self.newcomer,
                "finishedTaskChats": self.finished_chats,
                "checkInAnswered": self.check_in_answered,
            });
            let _ = device_flags::write_json(path, &ledger);
        }
    }

    fn check_in_due(&self) -> bool {
        self.newcomer == Some(true)
            && !self.check_in_answered
            && self.finished_chats.len() >= CHATS_BEFORE_CHECK_IN
    }

    /// Hermes Desktop `existingUserVerdict`, decided on the first settled look only.
    fn settle_newcomer(&mut self, client: &Client, routines: usize) {
        if self.newcomer.is_none() && client.sessions_settled() {
            let used = !client.sessions.is_empty()
                || routines > 0
                || client.roster_rows.len() > 1
                || client.tabs.iter().any(|t| !t.chat.stored.is_empty());
            self.newcomer = Some(!used);
            self.save();
        }
    }
}

/// Counts chats in which a task finished; the same chat counts once.
pub(crate) fn note_finished<'a>(sids: impl Iterator<Item = &'a str>, cx: &mut App) {
    let mut sids = sids.filter(|sid| !sid.is_empty()).peekable();
    if sids.peek().is_none() {
        return;
    }
    cx.update_default_global::<Guidance, _>(|g, _| {
        g.load();
        for sid in sids {
            let full = g.finished_chats.len() >= CHATS_BEFORE_CHECK_IN;
            if !full && !g.finished_chats.iter().any(|known| known == sid) {
                g.finished_chats.push(sid.to_owned());
                g.save();
            }
        }
    });
}

fn owner(client: &Client) -> Option<Owner> {
    let url = client.gateway_url()?.to_owned();
    Some((url, client.profile().to_owned()))
}

/// The unanswered question, or `None` when it was answered or the gateway cannot say.
fn offer_of(reply: &Result<Value, String>) -> Option<bool> {
    let consent = reply.as_ref().ok()?;
    (consent["decided"] == false).then(|| consent["reask"] == true)
}

/// Shows the current state in every window.
fn project_everywhere(cx: &mut App) {
    for window in cx.windows() {
        if let Some(window) = window.downcast::<WingsWorkspace>() {
            // A window that closed in the meantime has nothing to show.
            let _ = window.update(cx, |ws, _, cx| ws.project_guidance(cx));
        }
    }
}

impl WingsWorkspace {
    /// Projects the ledger into the shell and asks about usage stats once per gateway and agent.
    pub(crate) fn sync_guidance(&mut self, cx: &mut Context<Self>) {
        if self.options.state_preset.is_some() || !self.is_live_online(cx) {
            return;
        }
        let routines = self.workspace.overview.routines.len();
        let now = cx.try_global::<Pcg>().and_then(|g| owner(&g.0));
        cx.update_default_global::<Guidance, _>(|g, _| g.load());
        if cx.global::<Guidance>().newcomer.is_none() {
            let mut guidance = std::mem::take(cx.global_mut::<Guidance>());
            guidance.settle_newcomer(&cx.global::<Pcg>().0, routines);
            cx.set_global(guidance);
        }
        if now.is_some() && cx.global::<Guidance>().asked != now {
            let guidance = cx.global_mut::<Guidance>();
            let known = now.as_ref().and_then(|o| guidance.answers.get(o).copied());
            guidance.usage_offer = known.flatten();
            guidance.asked.clone_from(&now);
            // An open question was about the agent just left.
            let open = &mut self.shell.guidance.open;
            open.take_if(|which| *which == GuidanceDialog::UsageStats);
            // Coming back to an agent uses what it answered before.
            if let Some(owner) = now.filter(|_| known.is_none() && !guidance.put_away) {
                guidance.answers.insert(owner.clone(), None);
                self.ask_usage_stats(owner, "shared_metrics.status", json!({}), cx);
            }
        }
        self.project_guidance(cx);
    }

    fn project_guidance(&mut self, cx: &mut Context<Self>) {
        let guidance = cx.default_global::<Guidance>();
        let offer = guidance.usage_offer.filter(|_| !guidance.put_away);
        let (check_in, saving) = (guidance.check_in_due(), guidance.saving);
        let card_closed = guidance.card_closed;
        let shown = &mut self.shell.guidance;
        let before = *shown;
        if offer.is_none() {
            // Settled here or in another window.
            shown
                .open
                .take_if(|which| *which == GuidanceDialog::UsageStats);
        }
        shown.saving = saving;
        shown.check_in_due = check_in;
        shown.usage_stats_due = offer.is_some();
        shown.usage_card_closed = card_closed;
        shown.usage_stats_reask = offer == Some(true);
        if *shown != before {
            cx.notify();
        }
    }

    fn ask_usage_stats(
        &mut self,
        owner: Owner,
        method: &'static str,
        mut params: Value,
        cx: &mut Context<Self>,
    ) {
        // The answer belongs to this agent's own configuration, so it is named on every call.
        params["profile"] = json!(owner.1);
        let rx = cx.update_global::<Pcg, _>(|g, _| g.0.agent_rpc(Some(&owner.1), method, params));
        let answering = method == "shared_metrics.set";
        cx.spawn(async move |weak, cx| {
            let reply = rx.recv().await.unwrap_or_else(|e| Err(e.to_string()));
            let saved = reply.as_ref().is_ok_and(|c| c["decided"] == true);
            // The answer is every window's, also when the one that asked has closed.
            cx.update(|cx| {
                let guidance = cx.default_global::<Guidance>();
                if answering {
                    guidance.saving = false;
                }
                // A look that failed says nothing new about a question already known to be open.
                let failed_look = reply.is_err() && guidance.usage_offer.is_some();
                if saved || !(answering || guidance.saving || failed_look) {
                    let offer = offer_of(&reply);
                    if guidance.asked.as_ref() == Some(&owner) {
                        guidance.usage_offer = offer;
                    }
                    guidance.answers.insert(owner, offer);
                }
                project_everywhere(cx);
            });
            if answering && !saved {
                // A closed window has nowhere to say so.
                let _ = weak.update(cx, |ws, cx| {
                    let detail = reply.err();
                    ws.push_toast(S::SHARED_METRICS_SAVE_FAILED, detail, ToastTone::Warning);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Saves the person's answer; only their click calls this.
    pub(crate) fn answer_usage_stats(&mut self, share: bool, cx: &mut Context<Self>) {
        let guidance = cx.default_global::<Guidance>();
        let open = guidance.usage_offer.is_some() && !guidance.saving;
        let Some(owner) = guidance.asked.clone().filter(|_| open) else {
            return;
        };
        guidance.saving = true;
        let params = json!({ "enabled": share, "send": share, "first_run": true });
        self.ask_usage_stats(owner, "shared_metrics.set", params, cx);
        cx.defer(project_everywhere);
    }

    /// Closes the question everywhere without answering it.
    pub(crate) fn put_usage_question_away(&mut self, cx: &mut Context<Self>) {
        let guidance = cx.default_global::<Guidance>();
        if !std::mem::replace(&mut guidance.put_away, true) {
            crate::usage_offer::save_mark(crate::usage_offer::Mark::Cleared);
        }
        cx.defer(project_everywhere);
    }

    /// The card's close mark: the question moves to the bell, unanswered.
    pub(crate) fn close_usage_card(&mut self, cx: &mut Context<Self>) {
        let guidance = cx.default_global::<Guidance>();
        if !std::mem::replace(&mut guidance.card_closed, true) && !guidance.put_away {
            crate::usage_offer::save_mark(crate::usage_offer::Mark::Deferred);
        }
        cx.defer(project_everywhere);
    }

    /// Settings can answer the question too, so look once more if it is still open.
    pub(crate) fn recheck_usage_stats(&mut self, cx: &mut Context<Self>) {
        let guidance = cx.default_global::<Guidance>();
        let open = guidance.usage_offer.is_some() && !guidance.put_away && !guidance.saving;
        if let Some(owner) = guidance.asked.clone().filter(|_| open) {
            self.ask_usage_stats(owner, "shared_metrics.status", json!({}), cx);
        }
    }

    /// Closes the guidance dialog on screen. A question it left open stays where it was asked.
    pub(crate) fn close_guidance(&mut self, cx: &mut Context<Self>) {
        if self.shell.guidance.open.take().is_some() {
            cx.notify();
        }
    }

    fn show_guidance(&mut self, which: GuidanceDialog, w: &mut Window, cx: &mut Context<Self>) {
        self.shell.notifications_open = false;
        if !self.shell.active_nav.is_native() {
            self.navigate_to(NavDestination::Chats, Instant::now(), w, cx);
        }
        self.shell.guidance.open = Some(which);
        cx.notify();
    }

    /// Opens the dialog of a tray row; `false` when the row has none.
    pub(crate) fn open_guidance(
        &mut self,
        row: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let which = match row {
            MEET_HERMES_ID => GuidanceDialog::Introduction,
            CHECK_IN_ID => GuidanceDialog::CheckIn,
            USAGE_STATS_ID => GuidanceDialog::UsageStats,
            _ => return false,
        };
        self.mark_notifications_read(Some(row), None);
        self.show_guidance(which, w, cx);
        true
    }

    fn answer_check_in(&mut self, cx: &mut Context<Self>) {
        cx.update_default_global::<Guidance, _>(|g, _| {
            g.check_in_answered = true;
            g.save();
        });
        self.shell.guidance.open = None;
        self.project_guidance(cx);
    }

    /// Puts a suggestion in a new chat's composer for the person to send.
    fn try_suggestion(&mut self, text: &str, w: &mut Window, cx: &mut Context<Self>) {
        self.shell.guidance.open = None;
        self.start_new_chat(w, cx);
        self.composer_input
            .update(cx, |input, cx| input.insert_undoable(text, Some(&*w), cx));
        crate::workspace::workspace_panes::on_composer_changed(self, text, cx);
        self.focus_composer(w, cx);
    }

    /// Handles what follows `notif:` when it belongs to the introduction or a guidance dialog.
    pub(crate) fn handle_guidance_command(
        &mut self,
        rest: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if rest == "introduction" {
            self.show_guidance(GuidanceDialog::Introduction, w, cx);
            return true;
        }
        let Some(action) = rest.strip_prefix("guide:") else {
            return false;
        };
        match action {
            "going-well" | "could-be-better" => self.answer_check_in(cx),
            "try-video" => self.try_suggestion(S::REDESIGN_FIRST_TIME_CHECK_IN_VIDEO, w, cx),
            "try-weekly" => self.try_suggestion(S::REDESIGN_FIRST_TIME_CHECK_IN_WEEKLY, w, cx),
            "stats-docs" => {
                crate::workspace_actions::browser_pane::open_external(self, METRICS_DOCS_URL, cx);
            }
            "stats-share" => self.answer_usage_stats(true, cx),
            "stats-off" => self.answer_usage_stats(false, cx),
            _ => self.close_guidance(cx),
        }
        cx.notify();
        true
    }
}

#[cfg(test)]
#[path = "guidance_glue_tests.rs"]
mod tests;
