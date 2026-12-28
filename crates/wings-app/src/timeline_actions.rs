//! Actions from a detached page must never be interpreted as indices in the
//! live tail. Resolve quotes and tool detail in place. Mutations which need a
//! canonical prefix first load that prefix through the normal history reader.
use super::super::older::{AfterWhole, want_whole};
use super::{Owner, WingsWorkspace as Ws, navigation};
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_client::helpers::{focus_view_guard, restore_view_guard};
use crate::live_project_rows::tool_row_rules::call_of;
use gpui::{App, Context, Window};
use wings_protocol::core::{
    Row,
    history::{OutputState, timeline::Read},
};
use wings_transcript::model::TranscriptAction as Action;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Target {
    owner: Owner,
    row: u64,
    role: &'static str,
    action: Action,
}

fn message_id(action: &mut Action) -> Option<&mut String> {
    match action {
        Action::BranchFrom(id)
        | Action::RestorePrompt(id)
        | Action::OpenPrompt(id)
        | Action::EditMessage(id)
        | Action::RegenerateMessage(id)
        | Action::RetryErrorTurn(id) => Some(id),
        _ => None,
    }
}

pub(crate) fn rows<'a>(ws: &'a Ws, cx: &App) -> Option<&'a [Row]> {
    let display = ws.live.project_cache.finished.display.as_ref()?;
    (Owner::displayed(ws, cx).as_ref() == Some(&display.owner)).then_some(&display.page.rows)
}

/// Returns true when the historical action was handled or no longer has a target.
pub(crate) fn intercept(
    ws: &mut Ws,
    action: &Action,
    window: Option<&Window>,
    cx: &mut Context<Ws>,
) -> bool {
    let Some(shown) = ws.live.project_cache.finished.display.as_ref() else {
        return false;
    };
    if matches!(action, Action::ScrollToBottom) {
        return false;
    }
    let owner = shown.owner.clone();
    if Owner::displayed(ws, cx).as_ref() != Some(&owner) {
        return true;
    }
    // These are already addressed by durable ID. Let the normal picker and
    // double-click handlers use the displayed page without fetching a prefix.
    if matches!(action, Action::Heart(_) | Action::React { .. }) {
        return !cx.global::<Pcg>().0.reactions.enabled();
    }
    if let Action::ShowFullOutput(id) | Action::CopyToolOutput(id) = action {
        let Some(item) = ws
            .workspace
            .transcript
            .messages
            .iter()
            .flat_map(|m| &m.tool_calls)
            .find(|t| t.id == *id)
        else {
            return true;
        };
        if item.output == OutputState::Whole {
            if matches!(action, Action::CopyToolOutput(_)) {
                return false;
            }
            ws.workspace.transcript.messages.update(|messages| {
                for (i, m) in messages.iter_mut().enumerate() {
                    if let Some(item) = m.tool_calls.iter_mut().find(|t| t.id == *id) {
                        item.full_output = true;
                        return Some(i);
                    }
                }
                None
            });
            cx.notify();
            return true;
        }
        let matches = |r: &Row, target: &str| {
            r.tool
                .as_ref()
                .is_some_and(|t| t.tool_call_id.trim() == target)
                || navigation::key(target) == Some(r.key)
        };
        let found = shown
            .page
            .rows
            .iter()
            .find(|r| matches(r, id))
            .or_else(|| shown.page.rows.iter().find(|r| matches(r, call_of(id))));
        if let Some(row) = found
            && let Some(durable) = row.durable_id
        {
            navigation::start(
                ws,
                owner,
                Read::Detail(durable),
                vec![],
                Some((row.clone(), action.clone())),
                cx,
            );
        }
        return true;
    }
    if matches!(action, Action::OpenPrompt(_))
        && ws
            .workspace
            .transcript
            .selection
            .takes_click(window.map(|w| w.mouse_position()))
    {
        return true;
    }
    let mut action = action.clone();
    let Some(id) = message_id(&mut action) else {
        return false;
    };
    let Some(key) = navigation::key(id) else {
        return true;
    };
    let Some(r) = shown.page.rows.iter().find(|r| r.key == key) else {
        return true;
    };
    let Some(row) = r.durable_id else {
        return true;
    };
    let target = Target {
        owner,
        row,
        role: r.role,
        action,
    };
    want_whole(ws, Some(AfterWhole::Target(Box::new(target))), cx);
    cx.notify();
    true
}

impl Target {
    pub(crate) fn resume(mut self, ws: &mut Ws, cx: &mut Context<Ws>) {
        if Owner::displayed(ws, cx).as_ref() != Some(&self.owner) {
            return;
        }
        let c = &mut cx.global_mut::<Pcg>().0;
        let view = self.owner.scope.view;
        let Some(tab) = c.tabs.iter().find(|t| t.view_id == view) else {
            return;
        };
        let Some(row) = tab
            .rows()
            .iter()
            .find(|r| r.durable_id == Some(self.row) && r.role == self.role)
        else {
            return;
        };
        let Some(id) = message_id(&mut self.action) else {
            return;
        };
        *id = format!("row-{}", row.key);
        let Some((_, previous)) = focus_view_guard(c, view) else {
            return;
        };
        super::jump_to_message(ws, id, cx);
        ws.handle_transcript_action(self.action, cx);
        restore_view_guard(&mut cx.global_mut::<Pcg>().0, previous);
    }
}
