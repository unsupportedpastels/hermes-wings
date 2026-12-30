//! Answers approval cards from the pointer and the keyboard (`approval.tsx`, `approval-keys.ts`).
//!
//! Every answer names the card it was given to. It is sent only while that exact request is the
//! one on screen and still open, so a late click never lands on the request that took its place.
use gpui::{
    AppContext, BorrowAppContext, Context, Div, Entity, FocusHandle, Focusable, InteractiveElement,
    KeyDownEvent, KeyUpEvent, ParentElement, Subscription, Window,
};
use wings_composer::input::{ComposerInput, ComposerInputEvent};
use wings_composer::model::ComposerMenu;
use wings_i18n::generated::strings as s;
use wings_protocol::core::approval::TIMED_OUT_ROW;
use wings_protocol::core::{ApprovalCard, Client, Phase, Tab};
use wings_shell::model::{ToastItem, ToastTone};
use wings_transcript::approval_facts_view::fill;
use wings_transcript::model::{
    AlwaysConfirm, AlwaysFocus, ApprovalCardModel, ApprovalChoice, ApprovalMenu, ApprovalUi,
    ApprovalUiAction, DENY_REASON_MAX, TranscriptMessage,
};
use wings_transcript::render_always_dialog;
use wings_ui::Theme;

use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_client::LiveState;
use crate::workspace::{ConnectionMode, WingsWorkspace as Ws};
use crate::workspace_actions::session_actions::connection_notice_glue::RECONNECT_NOW_CMD;

type C<'a> = Context<'a, Ws>;

/// Settings page with the approval rules (`agentSettingsFullHref(owner, 'safety')`).
const SAFETY_QUERY: &str = "&panel=settings&tab=config:safety&full=1";

/// Only one of these shows at a time.
const SEND_FAILED_TOAST: &str = "approval-send-failed";

/// Window state behind the approval card.
#[derive(Default)]
pub(crate) struct ApprovalGlue {
    /// Field for a denial's reason, made when it is first needed.
    pub(crate) input: Option<(Entity<ComposerInput>, Subscription)>,
    /// The reason field should take the keyboard on the next frame.
    pub(crate) focus_input: bool,
    /// The composer had the keyboard before the reason field took it.
    from_composer: bool,
    /// The open "Always allow…" dialog's buttons, and what had the keyboard before it.
    confirm_focus: Option<(AlwaysFocus, Option<FocusHandle>)>,
    /// An Enter or Escape that the card took is still down.
    held: bool,
    /// A settings page was on screen, so `display.*` may have changed.
    settings_open: bool,
}

/// Builds the front card of `tab`'s queue and records which request each card stands for.
pub(crate) fn project(
    client: &Client,
    tab: &Tab,
    live: &mut LiveState,
    ui: &mut ApprovalUi,
) -> Option<ApprovalCardModel> {
    let cards = tab.approval_cards();
    let queued: Vec<String> = cards.iter().map(|card| card.key.clone()).collect();
    let (position, total) = ui.sync_queue(&queued);
    for card in &cards {
        live.approval_decisions
            .insert(card.key.clone(), card.decision.clone());
    }
    let ApprovalCard {
        key,
        facts,
        left_out,
        waiting,
        ..
    } = cards.into_iter().next()?;
    if !waiting {
        ui.sent = None;
    }
    Some(ApprovalCardModel {
        id: key,
        facts,
        left_out,
        waiting,
        position,
        total,
        hide_activity: !client.show_tool_activity,
    })
}

/// The sentence for a request that timed out, given its row's `display_kind` and text.
pub(crate) fn timed_out_text(display_kind: Option<&str>, name: &str) -> Option<String> {
    Some(match display_kind?.strip_prefix(TIMED_OUT_ROW)? {
        "access" => fill("assistant.approval.access.timedOut", name),
        "network" => fill("assistant.approval.network.timedOut", name),
        "schedule" => s::ASSISTANT_APPROVAL_SCHEDULE_TIMED_OUT_SYSTEM_LINE.to_owned(),
        "schedule_edit" => s::ASSISTANT_APPROVAL_SCHEDULE_EDIT_TIMED_OUT_SYSTEM_LINE.to_owned(),
        _ => s::ASSISTANT_APPROVAL_TIMED_OUT_SYSTEM_LINE.to_owned(),
    })
}

/// The card on screen.
fn front(ws: &Ws) -> Option<&ApprovalCardModel> {
    let messages = &ws.workspace.transcript.messages;
    messages.iter().find_map(|m| m.approval.as_ref())
}

/// Whether a card on screen, or its dialog, asks for permission.
pub(crate) fn is_asking(ws: &Ws) -> bool {
    front(ws).is_some() || ws.workspace.transcript.approval_ui.confirm.is_some()
}

/// The card on screen, if it is `id` and can still be answered.
fn open_card(ws: &Ws, id: &str) -> Option<ApprovalCardModel> {
    front(ws)
        .filter(|card| card.id == id && !card.waiting)
        .cloned()
}

/// Sends the decision recorded for `id`, and re-projects when that changed anything.
pub(crate) fn send_decision(
    ws: &mut Ws,
    (approval, id): (bool, &str),
    response: &str,
    reason: Option<&str>,
    cx: &mut C<'_>,
) -> bool {
    let live = &ws.live;
    let map = [&live.clarify_decisions, &live.approval_decisions][usize::from(approval)];
    let decision = map.get(id).cloned().filter(|_| cx.has_global::<Pcg>());
    let Some(decision) = decision else {
        return false;
    };
    let (sent, lost) = cx.update_global::<Pcg, _>(|g, _| {
        let c = &mut g.0;
        let tab = c
            .tabs
            .iter()
            .position(|t| t.answerable(&decision).is_some());
        let was = tab.map(|i| c.phase_for(&c.tabs[i]));
        let sent = c.answer_for_with_reason(&decision, response, reason);
        let now = tab.and_then(|i| c.tabs.get(i)).map(|t| c.phase_for(t));
        (sent, was == Some(Phase::Online) && now == Some(Phase::Lost))
    });
    if sent {
        let live = &mut ws.live;
        [&mut live.clarify_decisions, &mut live.approval_decisions][usize::from(approval)]
            .remove(id);
    }
    if sent || lost {
        // Invalidate the card without dropping the view that pins this window's chat.
        ws.live.last_projection_key = None;
        crate::project_rpcs_ext::reproject(ws, cx);
    }
    sent
}

/// Answers the card `id`. Nothing happens unless that card is on screen, open and offers `choice`.
pub(crate) fn answer(
    ws: &mut Ws,
    id: &str,
    choice: ApprovalChoice,
    reason: Option<&str>,
    cx: &mut C<'_>,
) {
    let sends = |card: ApprovalCardModel| {
        card.offers(choice) && (choice == ApprovalChoice::Deny || card.can_allow())
    };
    if !open_card(ws, id).is_some_and(sends) {
        return;
    }
    let ui = &mut ws.workspace.transcript.approval_ui;
    ui.menu = None;
    ui.confirm = None;
    if !ws.is_live_mode() {
        let shell = Some(&mut ws.shell);
        ws.workspace.settle_fixture_prompt("approval", id, shell);
        after_answer(ws, cx);
        return;
    }
    ws.workspace.transcript.approval_ui.sent = Some((id.to_owned(), choice));
    if send_decision(ws, (true, id), choice.wire(), reason, cx) {
        after_answer(ws, cx);
        return;
    }
    ws.workspace.transcript.approval_ui.sent = None;
    ws.approval.held = false;
    ws.shell.dismiss_toast(SEND_FAILED_TOAST);
    let mut toast = ToastItem::new(
        SEND_FAILED_TOAST,
        s::ASSISTANT_APPROVAL_SEND_FAILED,
        ToastTone::Warning,
    )
    .about_question();
    if ws.connection_mode != ConnectionMode::Connected {
        toast.message = Some(s::ASSISTANT_APPROVAL_GATEWAY_DISCONNECTED.to_owned());
        toast = toast.with_action(s::ASSISTANT_APPROVAL_RECONNECT, RECONNECT_NOW_CMD);
    }
    ws.shell.push_toast(toast);
    cx.notify();
}

/// Closes the reason field with its card, unless another answer to it is still in flight.
fn after_answer(ws: &mut Ws, cx: &mut C<'_>) {
    let front = front(ws).map(|card| card.id.clone());
    let ui = &mut ws.workspace.transcript.approval_ui;
    let was_denying = ui.denying.is_some();
    ui.keep_only(front.as_deref());
    if was_denying && ui.denying.is_none() {
        close_reason(ws, None, cx);
    }
    cx.notify();
}

fn reason_input(ws: &mut Ws, cx: &mut C<'_>) -> Entity<ComposerInput> {
    if let Some((input, _)) = &ws.approval.input {
        return input.clone();
    }
    let placeholder = s::ASSISTANT_APPROVAL_DENY_REASON_PLACEHOLDER;
    let input = cx.new(|cx| ComposerInput::new(placeholder, true, cx).with_primary_selection());
    let events = cx.subscribe(&input, |ws, input, event, cx| match event {
        ComposerInputEvent::Changed(text) if text.chars().count() > DENY_REASON_MAX => {
            let kept: String = text.chars().take(DENY_REASON_MAX).collect();
            input.update(cx, |input, cx| input.set_text(kept, cx));
        }
        ComposerInputEvent::Submit(_) => submit_reason(ws, None, cx),
        ComposerInputEvent::Escape => {
            ws.workspace.transcript.approval_ui.denying = None;
            close_reason(ws, None, cx);
        }
        _ => {}
    });
    ws.approval.input = Some((input.clone(), events));
    input
}

/// Sends the denial for the open reason field; `id` is the card its button belongs to.
fn submit_reason(ws: &mut Ws, id: Option<String>, cx: &mut C<'_>) {
    let open = ws.workspace.transcript.approval_ui.denying.clone();
    let Some(open) = open.filter(|open| id.is_none_or(|id| id == *open)) else {
        return;
    };
    let input = reason_input(ws, cx);
    let typed = input.read(cx).text().trim().chars();
    let reason: String = typed.take(DENY_REASON_MAX).collect();
    answer(ws, &open, ApprovalChoice::Deny, Some(&reason), cx);
}

/// Hands the keyboard back to where it was before the reason field took it.
fn close_reason(ws: &mut Ws, window: Option<&mut Window>, cx: &mut C<'_>) {
    ws.approval.focus_input = false;
    if let Some((input, _)) = &ws.approval.input {
        input.update(cx, |input, cx| input.clear(cx));
    }
    if std::mem::take(&mut ws.approval.from_composer) {
        ws.focus_composer_opt(window, cx);
    } else {
        ws.restore_root_focus(window, cx);
    }
    cx.notify();
}

/// Ticks or unticks a job. The card shows what the answer will send, so it follows at once.
fn toggle_job(ws: &mut Ws, id: &str, job: u64, cx: &mut C<'_>) {
    if open_card(ws, id).is_none() {
        return;
    }
    if ws.is_live_mode() {
        let decision = ws.live.approval_decisions.get(id).cloned();
        let Some(decision) = decision.filter(|_| cx.has_global::<Pcg>()) else {
            return;
        };
        cx.update_global::<Pcg, _>(|g, _| g.0.toggle_job(&decision, job));
        (ws.live.last_timeline_rev, ws.live.last_projection_key) = (None, None);
        return ws.project_client_now(cx);
    }
    let messages = &mut ws.workspace.transcript.messages;
    let cards = messages.iter_mut().filter_map(|m| m.approval.as_mut());
    for card in cards.filter(|card| card.id == id) {
        match card.left_out.iter().position(|ix| *ix == job) {
            Some(at) => _ = card.left_out.remove(at),
            None => card.left_out.push(job),
        }
    }
}

/// Opens and closes the parts of the card, or sends what they confirm.
pub(crate) fn handle_ui(
    ws: &mut Ws,
    action: ApprovalUiAction,
    window: Option<&mut Window>,
    cx: &mut C<'_>,
) {
    use ApprovalUiAction as Ua;
    match action {
        Ua::ToggleJob(id, job) => toggle_job(ws, &id, job, cx),
        Ua::ToggleMenu(id) => {
            let open = open_card(ws, &id)
                .is_some_and(|card| card.can_allow() && !card.menu_choices().is_empty());
            let ui = &mut ws.workspace.transcript.approval_ui;
            let was = ui.menu.take().is_some_and(|menu| menu.card == id);
            if open && !was {
                ui.menu = Some(ApprovalMenu {
                    card: id,
                    selected: None,
                });
            }
        }
        Ua::CloseMenu => ws.workspace.transcript.approval_ui.menu = None,
        Ua::AskAlways(id) => {
            let card = open_card(ws, &id).filter(|card| card.offers(ApprovalChoice::Always));
            let ui = &mut ws.workspace.transcript.approval_ui;
            ui.menu = None;
            ui.confirm = card.map(|card| AlwaysConfirm {
                card,
                focus: AlwaysFocus::new(cx),
            });
        }
        Ua::CancelAlways => ws.workspace.transcript.approval_ui.confirm = None,
        Ua::ConfirmAlways(id) => {
            let ui = &mut ws.workspace.transcript.approval_ui;
            if ui.confirm.take().is_some_and(|c| c.card.id == id) {
                answer(ws, &id, ApprovalChoice::Always, None, cx);
            }
        }
        Ua::BeginDeny(id) => {
            if open_card(ws, &id).is_some_and(|card| !card.asks_in_turn()) {
                let input = reason_input(ws, cx);
                input.update(cx, |input, cx| input.clear(cx));
                let handle = ws.composer_input.focus_handle(cx);
                ws.approval.from_composer = window.is_some_and(|w| handle.is_focused(w));
                ws.approval.focus_input = true;
                let ui = &mut ws.workspace.transcript.approval_ui;
                ui.denying = Some(id);
                ui.deny_input = Some(input.into());
            }
        }
        Ua::CancelDeny => {
            ws.workspace.transcript.approval_ui.denying = None;
            close_reason(ws, window, cx);
        }
        Ua::SubmitDeny(id) => submit_reason(ws, Some(id), cx),
        Ua::OpenSafetySettings => {
            if let Some(window) = window {
                let profile = ws.workspace.active_profile.clone();
                let page = crate::workspace::stage_pill::agent_page_route(&profile, None);
                ws.open_settings_route(&format!("{page}{SAFETY_QUERY}"), window, cx);
            }
        }
    }
    cx.notify();
}

/// Whether the 1:1 chat transcript is hidden behind a secondary page, connect card, or group room.
fn chat_hidden(ws: &Ws) -> bool {
    !ws.shell.active_nav.is_native()
        || ws.show_connect()
        || crate::workspace_mutations::group_chat_glue::has_active_room(ws)
}

/// Whether something in front of the chat owns the keyboard (`composerFocusBlockedBySurface`).
fn is_covered(ws: &Ws, window: &Window, cx: &C<'_>) -> bool {
    crate::menu_gate::any_surface(ws, window, cx, crate::menu_gate::APPROVAL_COVER)
        || chat_hidden(ws)
        || ws.workspace.sidebar.search_focused
}

/// Deliberately stricter than Desktop's target-only check: when focus returns
/// to the chat, Enter (also Cmd/Ctrl+Enter) still belongs to a draft with text
/// or files. The card's own buttons remain explicit decisions.
fn listens(ws: &Ws, key: &str, window: &Window, cx: &C<'_>) -> bool {
    let chat = ws.focus.is_focused(window)
        || ws
            .chat_owner
            .as_ref()
            .is_some_and(|o| o.chrome.is_focused(window));
    if chat && key == "escape" {
        return true;
    }
    if key == "enter" {
        // A file can be staging before its first chip is painted.
        let pending = cx.try_global::<Pcg>().and_then(|g| {
            crate::live_client::helpers::displayed_tab(
                &g.0,
                crate::workspace::draft_store::displayed_view_id(ws),
            )
        });
        if !ws.workspace.composer.attachments.is_empty()
            || pending.is_some_and(|tab| tab.files.reading() || !tab.edit_files().is_empty())
        {
            return false;
        }
    }
    let composer = ws.composer_input.read(cx);
    (chat || composer.focus_handle(cx).is_focused(window))
        && composer.text().trim().is_empty()
        && composer.marked_range().is_none()
}

fn menu_key(ws: &mut Ws, key: &str, shift: bool, window: &mut Window, cx: &mut C<'_>) {
    let Some(card) = front(ws).cloned() else {
        return;
    };
    let rows = card.menu_choices();
    let ui = &mut ws.workspace.transcript.approval_ui;
    let Some(menu) = ui.menu.as_mut().filter(|menu| menu.card == card.id) else {
        ui.menu = None;
        return;
    };
    let last = rows.len().saturating_sub(1);
    match key {
        "tab" => ui.menu = None,
        _ if shift => {}
        "escape" => ui.menu = None,
        "down" => menu.selected = Some(menu.selected.map_or(0, |ix| (ix + 1).min(last))),
        "up" => menu.selected = Some(menu.selected.map_or(last, |ix| ix.saturating_sub(1))),
        "home" => menu.selected = Some(0),
        "end" => menu.selected = Some(last),
        "enter" | "space" => match menu.selected.and_then(|ix| rows.get(ix).copied()) {
            Some(ApprovalChoice::Always) => {
                let ask = ApprovalUiAction::AskAlways(card.id);
                handle_ui(ws, ask, Some(window), cx);
            }
            Some(choice) => answer(ws, &card.id, choice, None, cx),
            None => {}
        },
        _ => {}
    }
}

fn confirm_key(ws: &mut Ws, key: &str, shift: bool, window: &mut Window, cx: &mut C<'_>) {
    let Some(confirm) = &ws.workspace.transcript.approval_ui.confirm else {
        return;
    };
    let focus = &confirm.focus;
    let action = match key {
        "tab" => return window.focus(focus.step(shift, window), cx),
        _ if shift => return,
        "left" | "right" => {
            let on_cancel = focus.cancel.is_focused(window);
            return window.focus([&focus.cancel, &focus.allow][usize::from(on_cancel)], cx);
        }
        "enter" | "space" if focus.allow.is_focused(window) => {
            ApprovalUiAction::ConfirmAlways(confirm.card.id.clone())
        }
        "escape" | "enter" | "space" => ApprovalUiAction::CancelAlways,
        _ => return,
    };
    handle_ui(ws, action, Some(window), cx);
}

/// Runs the card's keys before anything else sees them; returns whether the key was taken.
pub(crate) fn handle_key(
    ws: &mut Ws,
    event: &KeyDownEvent,
    window: &mut Window,
    cx: &mut C<'_>,
) -> bool {
    // A password/model-switch question or an open image viewer owns the keyboard above approvals
    // (the Always allow modal itself prevents the viewer from opening on top of it).
    if ws.live.secret_prompts.is_open()
        || crate::narrow_glue::overview_sheet(ws)
        || (ws.image_lightbox.is_open() && ws.workspace.transcript.approval_ui.confirm.is_none())
    {
        ws.approval.held = false;
        return false;
    }
    let (key, m) = (event.keystroke.key.as_str(), event.keystroke.modifiers);
    if ws.workspace.transcript.approval_ui.confirm.is_none()
        && ws.workspace.transcript.approval_ui.menu.is_some()
        && chat_hidden(ws)
    {
        ws.workspace.transcript.approval_ui.menu = None;
        ws.approval.held = false;
        cx.notify();
        return false;
    }
    let ui = &ws.workspace.transcript.approval_ui;
    if ui.confirm.is_some() || ui.menu.is_some() {
        // The dropdown is below dialogs. Always is itself a dialog, so only
        // yield it to a layer painted higher, not to a menu left below it.
        let mask = if ui.confirm.is_some() {
            crate::menu_gate::OVER_QUESTION
        } else {
            crate::menu_gate::APPROVAL_COVER
        };
        if crate::menu_gate::any_surface(ws, window, cx, mask) {
            ws.approval.held = false;
            return false;
        }
        // Leave modified chords to window/action shortcuts; never answer with them.
        if m.control || m.platform || m.alt || m.function {
            return false;
        }
        // A key held down since before this opened must not answer it.
        if !event.is_held {
            if !m.shift && matches!(key, "enter" | "escape") {
                ws.approval.held = true;
            }
            if ws.workspace.transcript.approval_ui.confirm.is_some() {
                confirm_key(ws, key, m.shift, window, cx);
            } else {
                menu_key(ws, key, m.shift, window, cx);
            }
            cx.notify();
        }
        return true;
    }
    if m.alt
        || m.shift
        || m.function
        || !matches!(key, "enter" | "escape")
        || is_covered(ws, window, cx)
    {
        ws.approval.held = false;
        return false;
    }
    if event.is_held {
        // One press, one answer: holding the key never reaches the next request.
        return ws.approval.held;
    }
    ws.approval.held = false;
    if !listens(ws, key, window, cx) {
        return false;
    }
    let Some(card) = front(ws).cloned() else {
        return false;
    };
    if ws.workspace.composer.open_menu == ComposerMenu::Voice {
        ws.workspace.composer.open_menu = ComposerMenu::None;
    }
    ws.approval.held = true;
    let (enter, denying) = (key == "enter", ui_denying(ws, &card.id));
    match (enter, card.asks_in_turn(), denying) {
        (true, true, _) => answer(ws, &card.id, ApprovalChoice::Once, None, cx),
        (false, true, _) => answer(ws, &card.id, ApprovalChoice::Deny, None, cx),
        (true, false, true) => submit_reason(ws, Some(card.id), cx),
        (false, false, true) => handle_ui(ws, ApprovalUiAction::CancelDeny, Some(window), cx),
        // Enter never allows a folder or a site: such a card can outlive the turn that asked.
        (true, false, false) => {}
        (false, false, false) => {
            handle_ui(ws, ApprovalUiAction::BeginDeny(card.id), Some(window), cx);
        }
    }
    true
}

fn ui_denying(ws: &Ws, id: &str) -> bool {
    ws.workspace.transcript.approval_ui.is_denying(id)
}

/// Adds the card's keys and its confirmation dialog to the window.
pub(crate) fn attach(ws: &Ws, root: Div, theme: &Theme, cx: &Context<Ws>) -> Div {
    let pane = ws.front_pane(cx);
    let weak = pane
        .as_ref()
        .map_or_else(|| cx.weak_entity(), Entity::downgrade);
    let act = move |action, window: &mut Window, cx: &mut gpui::App| {
        let _ = weak.update(cx, |ws, cx| {
            ws.handle_transcript_action_in(action, window, cx);
        });
    };
    let root = crate::narrow_glue::route_input(ws, root, cx);
    root.capture_key_down(cx.listener(|ws, event: &KeyDownEvent, window, cx| {
        if crate::narrow_glue::repeated_activation(ws, event) {
            cx.stop_propagation();
            return;
        }
        let handled = if ws.showing_split() {
            !is_covered(ws, window, cx)
                && ws
                    .on_front(cx, |chat, cx| handle_key(chat, event, window, cx))
                    .unwrap_or(false)
        } else {
            handle_key(ws, event, window, cx)
        };
        if handled {
            cx.stop_propagation();
        }
    }))
    .capture_key_up(cx.listener(|ws, event: &KeyUpEvent, _, cx| {
        if matches!(event.keystroke.key.as_str(), "enter" | "escape") {
            ws.approval.held = false;
            if let Some(chat) = ws.front_pane(cx) {
                chat.update(cx, |chat, _| chat.approval.held = false);
            }
        }
    }))
    .children(render_always_dialog(
        &pane
            .as_ref()
            .map_or(ws, |chat| chat.read(cx))
            .workspace
            .transcript
            .approval_ui,
        theme,
        act,
    ))
}

/// Closes what belonged to a card that is gone, and moves the keyboard into a new reason field.
pub(crate) fn sync_for_render(ws: &mut Ws, window: &mut Window, cx: &mut C<'_>) {
    refresh_settings(ws, cx);
    if is_asking(ws) && ws.workspace.composer.open_menu == ComposerMenu::Voice {
        ws.workspace.composer.open_menu = ComposerMenu::None;
    }
    let hidden = chat_hidden(ws);
    let front = front(ws).map(|card| card.id.clone());
    let ui = &mut ws.workspace.transcript.approval_ui;
    ui.keep_only(front.as_deref());
    if hidden {
        ui.menu = None;
    }
    sync_confirm_focus(ws, window, cx);
    let ui = &ws.workspace.transcript.approval_ui;
    if ui.denying.is_none() {
        if ws
            .approval
            .input
            .as_ref()
            .is_some_and(|(input, _)| input.focus_handle(cx).is_focused(window))
        {
            close_reason(ws, Some(window), cx);
        }
        return;
    }
    if std::mem::take(&mut ws.approval.focus_input)
        && let Some((input, _)) = &ws.approval.input
    {
        let handle = input.focus_handle(cx);
        window.focus(&handle, cx);
    }
}

/// Puts the keyboard on Cancel when the dialog opens, and back where it was once it has closed.
fn sync_confirm_focus(ws: &mut Ws, window: &mut Window, cx: &mut C<'_>) {
    let open = ws.workspace.transcript.approval_ui.confirm.as_ref();
    let open = open.map(|confirm| confirm.focus.clone());
    let known = ws.approval.confirm_focus.as_ref().map(|(focus, _)| focus);
    if open.as_ref() == known {
        return;
    }
    if let Some((focus, _)) = ws.approval.confirm_focus.take()
        && focus.holds(window)
    {
        crate::menu_gate::restore_dialog_opener(ws, Some(window), cx);
    }
    if let Some(focus) = open {
        crate::menu_gate::remember_dialog_opener(ws, Some(window), cx);
        let before = window.focused(cx);
        window.focus(&focus.cancel, cx);
        ws.approval.confirm_focus = Some((focus, before));
    }
}

/// Asks for `display.*` again once the settings page closes. Connecting reads them too. Desktop
/// also asks when a chat opens and when a turn ends; that downloads the whole config each time,
/// so Wings does not. The reply reaches every window, since they share one client.
fn refresh_settings(ws: &mut Ws, cx: &mut C<'_>) {
    if !ws.is_live_mode() || ws.connection_mode != ConnectionMode::Connected {
        ws.approval.settings_open = false;
        return;
    }
    let was_open = std::mem::replace(
        &mut ws.approval.settings_open,
        !ws.shell.active_nav.is_native(),
    );
    if was_open && !ws.approval.settings_open {
        ws.recheck_usage_stats(cx);
        cx.defer(|cx| {
            if cx.has_global::<Pcg>() {
                cx.update_global::<Pcg, _>(|g, _| g.0.refresh_display_prefs());
            }
        });
    }
}

/// Applies `display.tool_progress`, `display.show_reasoning` and `display.timestamps` to
/// projected messages.
pub(crate) mod display {
    use super::{Client, TranscriptMessage};
    use crate::live_project_rows::tool_row_rules::call_of;
    use std::collections::HashMap;
    use wings_platform::local_time::timeline_range_ms;
    use wings_protocol::core::Row;
    use wings_transcript::model::{ToolCallItem, ToolCallStatus};

    /// Calls that draw their own surface and stay when activity is hidden
    /// (`lib/tool-render-class.ts`).
    const CARD_TOOLS: [&str; 10] = [
        "clarify",
        "delegate_task",
        "edit_file",
        "image_generate",
        "manage_catalog",
        "manage_connections",
        "patch",
        "set_theme",
        "setup_beat",
        "write_file",
    ];

    /// What a change of either setting adds to the projection key.
    pub(crate) fn key(client: &Client) -> u64 {
        u64::from(!client.show_reasoning) << 2
            | u64::from(client.display_timestamps) << 1
            | u64::from(client.show_tool_activity)
    }

    /// Whether a call stays while activity is hidden: a card, a failure the user has to see, or a
    /// connector call.
    fn stays(tool: &ToolCallItem) -> bool {
        CARD_TOOLS.contains(&tool.name.as_str())
            || matches!(tool.status, ToolCallStatus::Error | ToolCallStatus::Warning)
            || tool.exit_code.is_some_and(|code| code != 0)
            || tool
                .args_json
                .as_deref()
                .is_some_and(|args| args.contains("\"hermes_tool_labels\""))
    }

    /// Whether a message draws anything besides its thinking.
    fn has_body(msg: &TranscriptMessage) -> bool {
        !msg.tool_calls.is_empty()
            || !msg.content.trim().is_empty()
            || !msg.attachments.is_empty()
            || msg.error_card.is_some()
    }

    fn clock(row: &Row) -> Option<String> {
        let start = row
            .created_at_ms
            .or_else(|| row.created_at.map(|secs| secs.saturating_mul(1000)))?;
        let took = row.tool.as_ref().and_then(|tool| tool.duration_ms);
        let end = took.and_then(|ms| start.checked_add_unsigned(ms));
        timeline_range_ms(start, end)
    }

    fn is_tool(row: &Row) -> bool {
        matches!(row.role, "tool" | "tool_call" | "function")
    }

    fn row_key(id: &str) -> Option<u64> {
        let id = id.strip_prefix("row-")?;
        id.strip_suffix("-msg").unwrap_or(id).parse().ok()
    }

    pub(crate) fn apply(client: &Client, rows: &[Row], messages: &mut Vec<TranscriptMessage>) {
        if client.display_timestamps {
            let by_key: HashMap<u64, &Row> = rows.iter().map(|row| (row.key, row)).collect();
            // Some calls draw no row and others several, so each row is found by its call.
            let calls = rows.iter().filter(|row| is_tool(row));
            let by_call: HashMap<&str, &Row> = calls
                .filter_map(|row| Some((row.tool.as_ref()?.tool_call_id.trim(), row)))
                .filter(|(call, _)| !call.is_empty())
                .collect();
            for msg in messages.iter_mut() {
                let own = row_key(&msg.id).and_then(|key| by_key.get(&key));
                msg.clock = own.filter(|row| !is_tool(row)).and_then(|row| clock(row));
                // `message-hover-time.tsx:48-51`: hide hover timestamps while timeline stamps are on.
                msg.timestamp = None;
                for tool in &mut msg.tool_calls {
                    let call = call_of(&tool.id);
                    let row = by_call.get(call);
                    let row = row.or_else(|| by_key.get(&row_key(call)?));
                    tool.clock = row.and_then(|row| clock(row));
                }
            }
        }
        if !client.show_reasoning {
            // A message that only thought leaves the wait line to speak for it.
            messages.retain_mut(|msg| {
                msg.reasoning_ms = None;
                msg.reasoning_summary.take().is_none() || has_body(msg)
            });
        }
        if client.show_tool_activity {
            return;
        }
        messages.retain_mut(|msg| {
            let had = !msg.tool_calls.is_empty();
            msg.tool_calls.retain(stays);
            msg.keep_unfolded = true;
            !had || has_body(msg) || msg.reasoning_summary.is_some()
        });
    }
}

#[cfg(test)]
#[path = "approval_glue_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "sheet_focus_tests.rs"]
mod sheet_focus;
