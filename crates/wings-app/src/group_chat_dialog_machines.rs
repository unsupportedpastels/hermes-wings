//! Narrowing the agents of a new group chat to one machine
//! (`plugins/hermes-bots/create-dialog.tsx` `groupMachineFilter`).

use gpui::{
    Context, Div, InteractiveElement, ParentElement, SharedString, StatefulInteractiveElement,
    Styled, div, prelude::FluentBuilder,
};
use wings_i18n::generated::strings as s;
use wings_icons::generated::Icon;
use wings_protocol::groups::GROUP_CHAT_MAX_MEMBERS;
use wings_tokens::generated::{font_size, radius};
use wings_ui::Theme;
use wings_ui::icon::icon;
use wings_ui::menu::menu_row;
use wings_ui::scale::px;

use super::{CreateGroupChatState, GroupDialogCandidate};
use crate::workspace::WingsWorkspace;

/// The machine list of the dialog.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct MachinePick {
    /// The machine picked; every machine when `None`.
    id: Option<String>,
    open: bool,
}

struct Machine<'a> {
    id: &'a str,
    label: &'a str,
    count: usize,
}

fn machine_id(bot: &GroupDialogCandidate) -> &str {
    bot.connection_id.as_deref().unwrap_or_default()
}

pub(super) fn machine_label(bot: &GroupDialogCandidate) -> &str {
    let there = bot.remote.as_ref();
    there.map_or(s::BOTS_BOT_THIS_DEVICE, |there| there.computer.as_str())
}

/// The machines whose agents can join, in the order of the list.
fn machines(candidates: &[GroupDialogCandidate]) -> Vec<Machine<'_>> {
    let mut out: Vec<Machine<'_>> = Vec::new();
    for bot in candidates.iter().filter(|c| c.is_seatable()) {
        let id = machine_id(bot);
        match out.iter_mut().find(|m| m.id == id) {
            Some(machine) => machine.count += 1,
            None => out.push(Machine {
                id,
                label: machine_label(bot),
                count: 1,
            }),
        }
    }
    out
}

/// True when agents of more than one machine can join, so each row names its own.
pub(super) fn spans_machines(state: &CreateGroupChatState) -> bool {
    machines(&state.candidates).len() > 1
}

/// The picked machine, unless the choice is gone.
fn scope(state: &CreateGroupChatState) -> Option<&str> {
    let all = machines(&state.candidates);
    let picked = state.machine.id.as_deref()?;
    (all.len() > 1 && all.iter().any(|m| m.id == picked)).then_some(picked)
}

/// Whether an agent belongs to the picked machine. Agents already picked stay picked either way.
pub(super) fn in_scope(state: &CreateGroupChatState) -> impl Fn(&GroupDialogCandidate) -> bool {
    let scope = scope(state);
    move |bot| scope.is_none_or(|id| machine_id(bot) == id)
}

fn change(
    ws: &mut WingsWorkspace,
    cx: &mut Context<WingsWorkspace>,
    with: impl FnOnce(&mut MachinePick),
) {
    if let Some(state) = ws.group_chats.create.as_mut() {
        with(&mut state.machine);
        cx.notify();
    }
}

/// The machine list beside the search field, when there is a choice, and how many are picked.
pub(super) fn filter_bar(
    state: &CreateGroupChatState,
    search: Div,
    theme: &Theme,
    cx: &Context<WingsWorkspace>,
) -> Div {
    let all = machines(&state.candidates);
    let now = scope(state);
    let label = all.iter().find(|m| Some(m.id) == now);
    let label = label.map_or(s::BOTS_ROSTER_ALL_GATEWAYS, |m| m.label);
    let (hover, weak) = (theme.control_hover(), cx.weak_entity());
    let trigger = (all.len() > 1).then(|| {
        div()
            .id("portal-group-chat-machine")
            .debug_selector(|| "portal-group-chat-machine".to_owned())
            .flex_none()
            .max_w(gpui::relative(0.45))
            .min_h(px(34.0))
            .px(px(10.0))
            .flex()
            .items_center()
            .gap(px(6.0))
            .rounded(px(radius::PORTAL_RADIUS_CONTROL))
            .bg(theme.field())
            .border_1()
            .border_color(theme.border_field())
            .cursor_pointer()
            .hover(move |st| st.bg(hover))
            .aria_label(s::BOTS_ROSTER_ALL_GATEWAYS)
            .aria_expanded(state.machine.open)
            .text_size(px(font_size::PORTAL_TYPE_COMPACT_SIZE))
            .text_color(theme.text_primary())
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .child(SharedString::from(label.to_owned())),
            )
            .child(icon(Icon::ChevronDown, 13.0, theme.text_tertiary()))
            .on_click(move |_, _, cx| {
                _ = weak.update(cx, |ws, cx| change(ws, cx, |m| m.open = !m.open));
            })
    });
    let picked = format!("{} / {GROUP_CHAT_MAX_MEMBERS}", state.selected.len());
    let bar = div()
        .w_full()
        .min_w_0()
        .flex()
        .items_center()
        .gap(px(8.0))
        .child(div().flex_1().min_w_0().child(search))
        .children(trigger)
        .child(
            div()
                .flex_none()
                .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
                .text_color(theme.text_secondary())
                .child(SharedString::from(picked)),
        );
    let list = (state.machine.open && all.len() > 1).then(|| {
        let every = (None, s::BOTS_ROSTER_ALL_GATEWAYS.to_owned());
        let each = all
            .iter()
            .map(|m| (Some(m.id.to_owned()), format!("{} ({})", m.label, m.count)));
        let rows = std::iter::once(every).chain(each).enumerate();
        let rows = rows.map(|(n, (id, text))| {
            let (on, weak) = (id.as_deref() == now, cx.weak_entity());
            menu_row(("portal-group-chat-machine-row", n), text, None, on, theme)
                .debug_selector(move || format!("portal-group-chat-machine-{n}"))
                .on_click(move |_, _, cx| {
                    let id = id.clone();
                    let pick = MachinePick { id, open: false };
                    _ = weak.update(cx, |ws, cx| change(ws, cx, |m| *m = pick));
                })
        });
        div()
            .id("portal-group-chat-machine-list")
            .max_h(px(200.0))
            .overflow_y_scroll()
            .p(px(4.0))
            .rounded(px(radius::PORTAL_RADIUS_CONTROL))
            .border_1()
            .border_color(theme.border_divider())
            .children(rows)
    });
    div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(4.0))
        .child(bar)
        .when_some(list, |el, list| el.child(list))
}

#[cfg(test)]
#[path = "group_chat_dialog_machines_tests.rs"]
mod tests;
