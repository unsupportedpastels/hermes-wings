//! Error cards in the live chat: which failures still deserve a card, and what each button does.
//!
//! Nothing here resends a prompt on its own. A resend follows a click, or a wait the user started,
//! and never a turn whose tools may already have run.

use std::hash::{Hash, Hasher};
use std::time::Duration;

use gpui::{BorrowAppContext, ClipboardItem, Context, Window};
use serde_json::json;
use wings_composer::model::{ComposerAction, ComposerMenu};
use wings_i18n::generated::strings;
use wings_platform::external_terminal::is_local_gateway_url;
use wings_platform::local_time;
use wings_protocol::core::chat::Chat;
use wings_protocol::core::error_surface::{
    ErrorAction, ErrorSurface, ModelSuggestion, SETUP_GUIDE_LOCAL_URL, SETUP_GUIDE_TLS_URL,
};
use wings_protocol::core::{Client, Model, Row, Tab};
use wings_shell::model::ToastTone;
use wings_transcript::cards::safe_billing_url;
use wings_transcript::error_card_model::{ErrorCardItem, ErrorCommand, PlanPhase};
use wings_transcript::model::{MessageRole, TranscriptAction, TranscriptMessage};

use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_rest::percent_encode;
use crate::workspace::WingsWorkspace;
use crate::workspace_actions::{browser_pane, tool_card_glue};

type Ws = WingsWorkspace;
type C<'a> = Context<'a, Ws>;

const ACCOUNTS_ROUTE: &str = "/settings?tab=providers&pview=accounts";
const BILLING_ROUTE: &str = "/settings?tab=billing";
const PLANS_URL: &str = "https://portal.nousresearch.com/manage-subscription";
const POLL: Duration = Duration::from_millis(250);
const TICK: Duration = Duration::from_secs(1);

pub(crate) fn now_ms() -> i64 {
    crate::subagent_glue::current_epoch_ms()
}

/// Hashes `owner` and what decides, besides its rows, which error cards a tab shows.
pub(crate) fn hash_cards(owner: impl Hash, tab: &Tab, state: &mut impl Hasher) {
    let (chat, model) = (&tab.chat, &tab.chat.model);
    (owner, chat.rows.len(), chat.busy).hash(state);
    (&model.model, &model.provider).hash(state);
    tab.voice_lines.of(&chat.stored).len().hash(state);
    if let Some(c) = &chat.cards.connection {
        (&c.op_id, c.seq, c.settled, &c.sent, c.send_failed).hash(state);
    }
}

/// Adds the cards of a tab's newest `messages`, projected from `rows`, and settles its error cards.
pub(crate) fn finish_tab(
    client: &Client,
    tab: &Tab,
    rows: &[Row],
    messages: &mut Vec<TranscriptMessage>,
) {
    crate::prompt_glue::mark(rows, messages);
    crate::approval_glue::display::apply(client, rows, messages);
    crate::connection_glue::add_cards(messages, &tab.chat.cards);
    crate::voice_lines::add(messages, tab.voice_lines.of(&tab.chat.stored));
    if messages.iter().all(|m| m.error_card.is_none()) {
        crate::content_cards_glue::add_cards(messages, tab.chat.busy);
        return;
    }
    let remote = !client
        .gateway_url_for(tab)
        .is_some_and(|url| is_local_gateway_url(url) && !wings_protocol::ssh_remote::is_ssh(url));
    let billed = tab.chat.billing_block.as_ref().map(|b| b.provider.as_str());
    settle(messages, &tab.chat.model.model, &tab.chat.model.provider);
    let last = messages.iter().rposition(|m| m.role != MessageRole::System);
    let delivered: Vec<bool> = (0..messages.len())
        .map(|i| wings_transcript::turn_facts::answers_delivered_result_at(messages, i))
        .collect();
    for (i, m) in messages.iter_mut().enumerate() {
        let Some(card) = &mut m.error_card else {
            continue;
        };
        card.remote = remote;
        card.tail = last == Some(i) && !tab.chat.busy;
        card.answers_delivered = delivered[i];
        if let Some(s) = &card.surface {
            card.billing_known |= billed.is_some_and(|b| b.eq_ignore_ascii_case(&s.provider));
            let at = s.resets_at.and_then(|t| i64::try_from(t).ok());
            let clocks = at
                .and_then(|t| t.checked_mul(1000))
                .and_then(local_time::clocks);
            if let Some((time, clock)) = clocks {
                card.set_reset_clocks(time, clock, now_ms());
            }
        }
        m.content.clone_from(&card.body);
    }
    crate::content_cards_glue::add_cards(messages, tab.chat.busy);
}

/// Retires the cards that are history (`lib/chat-messages/error-cards.ts`): a later prompt, or a
/// switch away from the model that failed, removes one; a later reply leaves a rate limit as a note.
fn settle(messages: &mut Vec<TranscriptMessage>, model: &str, provider: &str) {
    let last_user = messages.iter().rposition(|m| m.role == MessageRole::User);
    let last_reply = messages.iter().rposition(|m| {
        m.role == MessageRole::Assistant
            && m.error_card.is_none()
            && !m.streaming
            && !m.content.trim().is_empty()
    });
    let mut at = 0;
    messages.retain_mut(|m| {
        let i = at;
        at += 1;
        let Some(card) = &mut m.error_card else {
            return true;
        };
        let left = |s: &ErrorSurface| s.route_left(model, provider);
        if last_user.is_some_and(|u| i < u) || card.surface.as_ref().is_some_and(left) {
            return false;
        }
        card.resolved = last_reply.is_some_and(|r| i < r)
            && card
                .surface
                .as_ref()
                .is_some_and(|s| s.code == "rate_limit");
        true
    });
}

fn card<'a>(ws: &'a Ws, id: &str) -> Option<&'a ErrorCardItem> {
    let messages = &ws.workspace.transcript.messages;
    messages
        .iter()
        .find(|m| m.id == id)
        .and_then(|m| m.error_card.as_ref())
        .filter(|c| !c.resolved)
}

fn active_view(cx: &C<'_>) -> Option<u64> {
    let client = &cx.try_global::<Pcg>()?.0;
    client.tabs.get(client.selected).map(|t| t.view_id)
}

/// True while `id` is still the open chat's last word, so acting on it later cannot hit another turn.
fn still_waiting(ws: &Ws, view: u64, id: &str, cx: &C<'_>) -> bool {
    active_view(cx) == Some(view) && card(ws, id).is_some_and(|c| c.tail)
}

fn row_key(id: &str) -> Option<u64> {
    id.strip_prefix("row-")?.parse().ok()
}

/// True while the failed row `key` is still the last word of the open, idle chat `view`.
fn still_last(view: u64, key: u64, cx: &C<'_>) -> bool {
    let client = &cx.global::<Pcg>().0;
    client.tabs.get(client.selected).is_some_and(|t| {
        t.view_id == view
            && !t.chat.busy
            && t.rows().iter().rposition(Chat::is_turn_start)
                < t.rows().iter().position(|r| r.key == key)
    })
}

fn may_have_run(ws: &Ws, id: &str) -> bool {
    card(ws, id).is_none_or(|c| {
        c.answers_delivered || c.surface.as_ref().is_some_and(|s| s.tools_may_have_run)
    })
}

/// Sends the failed prompt again: the one place an error card can do so.
fn resend(ws: &mut Ws, id: &str, window: Option<&mut Window>, cx: &mut C<'_>) {
    if may_have_run(ws, id) || !card(ws, id).is_some_and(|c| c.tail) {
        return;
    }
    ws.workspace.transcript.error_ui = Default::default();
    if card(ws, id).is_some_and(|c| c.draft_restored) {
        return tool_card_glue::submit_composer(ws, cx);
    }
    let action = TranscriptAction::RetryErrorTurn(id.to_owned());
    tool_card_glue::handle(ws, action, window, cx);
}

fn warn(ws: &mut Ws, title: &str, detail: Option<&str>, cx: &mut C<'_>) {
    let detail = detail.and_then(|d| ws.sanitize_toast_err(d, cx));
    ws.push_toast(title, detail, ToastTone::Warning);
    cx.notify();
}

fn open_route(ws: &mut Ws, path: &str, window: Option<&mut Window>, cx: &mut C<'_>) {
    if let Some(window) = window {
        ws.open_settings_route(path, window, cx);
    }
}

fn open_model_menu(ws: &mut Ws, window: Option<&mut Window>, cx: &mut C<'_>) {
    if ws.workspace.composer.open_menu == ComposerMenu::Model {
        return;
    }
    let open = ComposerAction::ToggleMenu(ComposerMenu::Model);
    match window {
        Some(w) => ws.handle_composer_action_in(open, w, cx),
        None => ws.handle_composer_action(open, cx),
    }
}

/// Sends "continue" as its own message and leaves any draft where it is.
fn continue_reply(ws: &mut Ws, cx: &mut C<'_>) {
    let draft = std::mem::take(&mut ws.workspace.composer.text);
    if !ws.workspace.composer.attachments.is_empty() {
        // Files staged for the draft would go along: leave the word for the user to send.
        ws.workspace.composer.text = if draft.trim().is_empty() {
            "continue".to_owned()
        } else {
            format!("{draft} continue")
        };
    } else {
        ws.workspace.composer.text = "continue".to_owned();
        ws.sync_composer_input(cx);
        ws.flush_live_draft(cx);
        tool_card_glue::submit_composer(ws, cx);
        if !draft.is_empty() {
            ws.workspace.composer.text = draft;
        }
    }
    ws.sync_composer_input(cx);
    ws.flush_live_draft(cx);
    cx.notify();
}

fn compress(ws: &mut Ws, cx: &mut C<'_>) {
    let sent = cx.has_global::<Pcg>()
        && cx.update_global::<Pcg, _>(|g, _| {
            let target = g.0.compact_action().target;
            target.is_some_and(|t| g.0.confirm_compact(&t))
        });
    if sent {
        ws.sync_status_bar(cx);
        cx.notify();
    } else {
        warn(
            ws,
            strings::ASSISTANT_THREAD_ERROR_COMPRESS_FAILED,
            None,
            cx,
        );
    }
}

fn switch_model(ws: &mut Ws, id: &str, to: ModelSuggestion, cx: &mut C<'_>) {
    let Some(view) = active_view(cx) else { return };
    let model = Model {
        provider: to.provider,
        model: to.model.clone(),
    };
    let before = cx.update_global::<Pcg, _>(|g, _| g.0.switch_only_this_chat(view, model));
    use wings_protocol::core::effort::ModelWriteOutcome as O;
    let O::PendingRpc { rpc_id, .. } = before else {
        return warn(
            ws,
            strings::ASSISTANT_THREAD_ERROR_SWITCH_MODEL_FAILED,
            None,
            cx,
        );
    };
    let failed = card(ws, id)
        .filter(|c| c.tail)
        .map(|_| row_key(id))
        .unwrap_or_default();
    ws.workspace.transcript.error_ui.busy = Some(id.to_owned());
    cx.notify();
    let id = id.to_owned();
    cx.spawn(async move |weak, cx| {
        loop {
            cx.background_executor().timer(POLL).await;
            let done = weak.update(cx, |ws, cx| {
                let client = &cx.global::<Pcg>().0;
                if client.has_pending_rpc_for_view(view, rpc_id) {
                    return false;
                }
                // The switch may have been refused, or be waiting for the user's confirmation.
                let switched = client
                    .tabs
                    .iter()
                    .any(|t| t.view_id == view && t.chat.model.model == to.model);
                if ws.workspace.transcript.error_ui.is_busy(&id) {
                    ws.workspace.transcript.error_ui.busy = None;
                }
                // The switch itself retires the card, so the prompt is found by its stored row.
                if switched && failed.is_some_and(|key| still_last(view, key, cx)) {
                    let action = TranscriptAction::RetryErrorTurn(id.clone());
                    tool_card_glue::handle(ws, action, None, cx);
                }
                cx.notify();
                true
            });
            if done.unwrap_or(true) {
                return;
            }
        }
    })
    .detach();
}

fn use_credits(ws: &mut Ws, id: &str, cx: &mut C<'_>) {
    let Some(view) = active_view(cx) else { return };
    let reply = cx.update_global::<Pcg, _>(|g, _| {
        g.0.rpc_result("billing.keep_going_on_credits", json!({ "enabled": true }))
    });
    ws.workspace.transcript.error_ui.busy = Some(id.to_owned());
    cx.notify();
    let id = id.to_owned();
    let entity = cx.entity_id();
    cx.spawn(async move |weak, cx| {
        let reply = reply.recv().await;
        let refused = weak.update(cx, |ws, cx| {
            if ws.workspace.transcript.error_ui.is_busy(&id) {
                ws.workspace.transcript.error_ui.busy = None;
            }
            cx.notify();
            match reply {
                Ok(Ok(v)) if v["ok"] == true => {
                    if active_view(cx) == Some(view) {
                        resend(ws, &id, None, cx);
                    }
                    false
                }
                // Billing explains the refusal and fixes it.
                Ok(Ok(_)) => true,
                Ok(Err(e)) => {
                    let title = strings::ASSISTANT_THREAD_ERROR_USE_CREDITS_FAILED;
                    warn(ws, title, Some(&e), cx);
                    false
                }
                Err(_) => false,
            }
        });
        if refused.unwrap_or(false) {
            cx.update(|app| {
                in_window(app, entity, |ws, w, cx| {
                    ws.open_settings_route(BILLING_ROUTE, w, cx)
                })
            });
        }
    })
    .detach();
}

/// Runs `f` in the window showing the workspace `entity`.
fn in_window(
    app: &mut gpui::App,
    entity: gpui::EntityId,
    f: impl FnOnce(&mut Ws, &mut Window, &mut C<'_>),
) {
    let handle = app.windows().into_iter().find_map(|w| {
        w.downcast::<Ws>()
            .filter(|h| h.entity(app).is_ok_and(|e| e.entity_id() == entity))
    });
    if let Some(handle) = handle {
        let _ = handle.update(app, f);
    }
}

/// Waits for the reset the user asked for, showing the countdown, then resends once.
fn arm_retry(ws: &mut Ws, id: &str, cx: &mut C<'_>) {
    let Some(view) = active_view(cx).filter(|v| still_waiting(ws, *v, id, cx)) else {
        return;
    };
    let surface = card(ws, id).and_then(|c| c.surface.as_ref());
    let Some(at) = surface.and_then(|s| Some(now_ms() + s.retry_delay_ms(now_ms())?)) else {
        return;
    };
    ws.workspace.transcript.error_ui.retry = Some((id.to_owned(), at));
    cx.notify();
    let id = id.to_owned();
    cx.spawn(async move |weak, cx| {
        loop {
            let left = u64::try_from(at - now_ms()).unwrap_or(0);
            let wait = TICK.min(Duration::from_millis(left));
            cx.background_executor().timer(wait).await;
            let done = weak.update(cx, |ws, cx| {
                let ui = &mut ws.workspace.transcript.error_ui;
                if ui.retry_at(&id) != Some(at) {
                    return true;
                }
                if !still_waiting(ws, view, &id, cx) {
                    ws.workspace.transcript.error_ui.retry = None;
                    return true;
                }
                cx.notify();
                if now_ms() < at {
                    return false;
                }
                resend(ws, &id, None, cx);
                true
            });
            if done.unwrap_or(true) {
                return;
            }
        }
    })
    .detach();
}

fn run(ws: &mut Ws, id: &str, action: ErrorAction, window: Option<&mut Window>, cx: &mut C<'_>) {
    use ErrorAction as A;
    let Some(item) = card(ws, id).cloned() else {
        return;
    };
    let offered = item.actions(now_ms());
    if ![offered.primary, offered.secondary].contains(&Some(action)) {
        return;
    }
    let surface = item.surface.unwrap_or_default();
    match action {
        A::Retry => resend(ws, id, None, cx),
        A::RetryAtReset => arm_retry(ws, id, cx),
        A::UpdateApiKey => {
            let mut path = "/settings?tab=providers&pview=keys".to_owned();
            // The name comes from the gateway: only a plain variable name may join the route.
            if let Some(env) = surface
                .api_key_env
                .filter(|env| env.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
            {
                path.push_str(&format!("&key={env}"));
            }
            open_route(ws, &path, window, cx);
        }
        A::SignInAgain | A::SignInFreeTier => open_route(ws, ACCOUNTS_ROUTE, window, cx),
        A::ConnectProvider => open_route(ws, "/settings?tab=providers", window, cx),
        A::SwitchProvider | A::ChooseModel | A::OpenModelSettings => {
            open_model_menu(ws, window, cx);
        }
        A::Compress => compress(ws, cx),
        A::StartNewSession => {
            if let Some(w) = window {
                ws.start_new_chat(w, cx);
            }
        }
        A::EditMessage => {
            let messages = &ws.workspace.transcript.messages;
            let at = messages.iter().position(|m| m.id == id);
            let prompt = at.and_then(|at| {
                let before = messages[..at].iter().rev();
                let mut users = before.filter(|m| m.role == MessageRole::User);
                users.next().map(|m| m.id.clone())
            });
            if let (Some(prompt), Some(w)) = (prompt, window) {
                ws.handle_transcript_action_in(TranscriptAction::EditMessage(prompt), w, cx);
            }
        }
        A::OpenHermesFolder => {
            let home = wings_platform::hermes_home::resolve_desktop_hermes_home();
            match home.filter(|dir| dir.is_dir()) {
                Some(dir) => cx.reveal_path(&dir),
                None => warn(
                    ws,
                    strings::ASSISTANT_THREAD_ERROR_OPEN_HERMES_FOLDER_FAILED,
                    None,
                    cx,
                ),
            }
        }
        A::Continue => continue_reply(ws, cx),
        A::OpenProviderSettings => {
            if let Some(url) = surface.provider_settings_url() {
                browser_pane::open_external(ws, url, cx);
            }
        }
        A::OpenSetupGuideTls => browser_pane::open_external(ws, SETUP_GUIDE_TLS_URL, cx),
        A::OpenSetupGuideLocal => browser_pane::open_external(ws, SETUP_GUIDE_LOCAL_URL, cx),
        A::SwitchToModel => {
            let limit = surface.usage_limit.unwrap_or_default();
            if let Some(first) = limit.suggestions.into_iter().next() {
                switch_model(ws, id, first, cx);
            }
        }
        A::UseCredits => use_credits(ws, id, cx),
        A::OpenBilling => {
            let block = cx.try_global::<Pcg>().and_then(|g| {
                let tab = g.0.tabs.get(g.0.selected)?;
                tab.chat.billing_block.clone()
            });
            let own = block.filter(|b| {
                surface.code != "usage_window"
                    && !b.is_nous
                    && b.provider.eq_ignore_ascii_case(&surface.provider)
            });
            match own.and_then(|b| safe_billing_url(&b.billing_url?)) {
                Some(url) => browser_pane::open_external(ws, &url, cx),
                None => open_route(ws, BILLING_ROUTE, window, cx),
            }
        }
        A::UpgradePlan => open_route(ws, BILLING_ROUTE, window, cx),
    }
}

/// Plain-text details for a bug report (`formatErrorDiagnostics`).
pub(crate) fn diagnostics(item: &ErrorCardItem) -> String {
    let iso = |ms: Option<i64>| ms.and_then(local_time::iso_utc);
    let s = item.surface.as_ref();
    let or = |own: Option<&str>, fallback: &str| {
        let own = own.filter(|v| !v.is_empty()).unwrap_or(fallback);
        (!own.is_empty()).then(|| own.to_owned())
    };
    let resets = s.and_then(|s| i64::try_from(s.resets_at?).ok()?.checked_mul(1000));
    let lines = [
        ("time", iso(item.failed_at_ms)),
        ("layer", s.map(|s| s.layer.clone())),
        ("code", s.map(|s| s.code.clone())),
        ("retryable", s.map(|s| s.retryable.to_string())),
        ("resets_at", iso(resets)),
        (
            "provider",
            or(s.map(|s| s.provider.as_str()), &item.provider),
        ),
        ("model", or(s.map(|s| s.model.as_str()), &item.model)),
        ("error", Some(item.error.clone())),
    ];
    let mut out = "\u{2500}\u{2500} Hermes error details \u{2500}\u{2500}".to_owned();
    for (name, value) in lines {
        if let Some(value) = value {
            out.push_str(&format!("\n{name}: {value}"));
        }
    }
    out
}

fn open_logs(ws: &mut Ws, cx: &mut C<'_>) {
    match wings_platform::app_log::log_dir().filter(|dir| dir.is_dir()) {
        Some(dir) => cx.reveal_path(&dir),
        None => warn(
            ws,
            strings::ASSISTANT_THREAD_ERROR_OPEN_LOGS_FAILED,
            None,
            cx,
        ),
    }
}

fn dismiss(ws: &mut Ws, id: &str, cx: &mut C<'_>) {
    if let (Some(key), Some(view)) = (row_key(id), active_view(cx)) {
        cx.update_global::<Pcg, _>(|g, _| g.0.dismiss_error(view, key));
        ws.workspace.transcript.error_ui = Default::default();
        tool_card_glue::invalidate_and_sync(ws, None, cx);
    }
}

fn view_plans(ws: &mut Ws, id: &str, window: Option<&mut Window>, cx: &mut C<'_>) {
    let Some(surface) = card(ws, id).and_then(|c| c.surface.clone()) else {
        return;
    };
    let url = surface.billing_url.as_deref().and_then(safe_billing_url);
    let url = url.unwrap_or_else(|| match &surface.org_id {
        Some(org) => format!("{PLANS_URL}?org_id={}", percent_encode(org)),
        None => PLANS_URL.to_owned(),
    });
    browser_pane::open_external(ws, &url, cx);
    // The plan can only have changed by the time the user comes back from that page: look once.
    if let (Some(window), Some(view)) = (window, active_view(cx)) {
        let id = id.to_owned();
        let mut away = false;
        ws.live.error_report.plan_return =
            Some(cx.observe_window_activation(window, move |ws, window, cx| {
                away |= !window.is_window_active();
                if away && window.is_window_active() {
                    ws.live.error_report.plan_return = None;
                    check_plan(ws, view, &id, false, cx);
                }
            }));
    }
}

fn set_plan(ws: &mut Ws, id: &str, phase: PlanPhase, cx: &mut C<'_>) {
    ws.workspace.transcript.error_ui.plan = Some((id.to_owned(), phase));
    cx.notify();
}

/// Reads the plan once. `due` is the deadline of a wait the user started.
fn check_plan(ws: &mut Ws, view: u64, id: &str, due: bool, cx: &mut C<'_>) {
    if !still_waiting(ws, view, id, cx) || may_have_run(ws, id) {
        return;
    }
    let profile = cx.global::<Pcg>().0.profile().to_owned();
    let reply = cx.update_global::<Pcg, _>(|g, _| {
        g.0.rpc_result("subscription.state", json!({ "profile": profile }))
    });
    let org = card(ws, id).and_then(|c| c.surface.as_ref()?.org_id.clone());
    let id = id.to_owned();
    cx.spawn(async move |weak, cx| {
        let state = reply
            .recv()
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default();
        let _ = weak.update(cx, |ws, cx| {
            if !still_waiting(ws, view, &id, cx) {
                return;
            }
            let queued = ws.workspace.transcript.error_ui.plan_phase(&id) == PlanPhase::Queued;
            let known = state["ok"] == true && state["logged_in"] == true;
            let same_org = org.is_some() && state["org_id"].as_str() == org.as_deref();
            if known && !same_org {
                set_plan(ws, &id, PlanPhase::Blocked, cx);
            } else if known && state["paid_plan"] == true {
                set_plan(ws, &id, PlanPhase::Offer, cx);
            } else if due && queued && known && state["paid_plan"] == false {
                resend(ws, &id, None, cx);
            } else if due {
                // The account could not be checked: ask before spending on it.
                set_plan(ws, &id, PlanPhase::Offer, cx);
            }
        });
    })
    .detach();
}

fn queue_send(ws: &mut Ws, id: &str, cx: &mut C<'_>) {
    let Some(view) =
        active_view(cx).filter(|v| still_waiting(ws, *v, id, cx) && !may_have_run(ws, id))
    else {
        return;
    };
    let surface = card(ws, id).and_then(|c| c.surface.as_ref());
    let delay = surface
        .filter(|s| !s.tools_may_have_run)
        .and_then(|s| s.retry_delay_ms(now_ms()));
    let Some(delay) = delay.and_then(|d| u64::try_from(d).ok()) else {
        return;
    };
    set_plan(ws, id, PlanPhase::Queued, cx);
    let id = id.to_owned();
    cx.spawn(async move |weak, cx| {
        cx.background_executor()
            .timer(Duration::from_millis(delay))
            .await;
        let _ = weak.update(cx, |ws, cx| {
            if ws.workspace.transcript.error_ui.plan_phase(&id) == PlanPhase::Queued {
                check_plan(ws, view, &id, true, cx);
            }
        });
    })
    .detach();
}

/// Carries out a control of the error card on message `id`.
pub(crate) fn handle(
    ws: &mut Ws,
    id: &str,
    command: ErrorCommand,
    window: Option<&mut Window>,
    cx: &mut C<'_>,
) {
    if card(ws, id).is_none() {
        return;
    }
    let copy = |text: String, cx: &mut C<'_>| {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
    };
    match command {
        ErrorCommand::CopyError => {
            let text = card(ws, id).map(|c| c.error.clone());
            copy(text.unwrap_or_default(), cx);
        }
        ErrorCommand::CopyDetails => {
            let text = card(ws, id).map(diagnostics);
            copy(text.unwrap_or_default(), cx);
        }
        ErrorCommand::OpenLogs => open_logs(ws, cx),
        _ if !ws.is_live_mode() || !cx.has_global::<Pcg>() => {}
        ErrorCommand::Run(action) => run(ws, id, action, window, cx),
        ErrorCommand::CancelRetry => {
            ws.workspace.transcript.error_ui.retry = None;
            cx.notify();
        }
        ErrorCommand::SendDiagnostics => {
            let text = card(ws, id).map(diagnostics).unwrap_or_default();
            crate::error_report::open(ws, text, window, cx);
        }
        ErrorCommand::Dismiss => dismiss(ws, id, cx),
        ErrorCommand::ViewPlans => view_plans(ws, id, window, cx),
        ErrorCommand::SendWhenResets => queue_send(ws, id, cx),
        ErrorCommand::CancelSend => set_plan(ws, id, PlanPhase::Blocked, cx),
        ErrorCommand::SendPrevious => resend(ws, id, window, cx),
    }
}

#[cfg(test)]
#[path = "error_card_glue_tests.rs"]
mod tests;
