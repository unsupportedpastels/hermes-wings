//! "Share with agents": which agents of a machine see one project.
//!
//! The dialog of the project menu, and the same checklist inside New project, as main's
//! `portal-share-agents.tsx` and `portal-create-project-share.tsx`.

use gpui::{
    AnyElement, Context, Div, InteractiveElement, IntoElement, MouseButton, ParentElement, Role,
    SharedString, Stateful, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder,
};
use wings_i18n::generated::strings as s;
use wings_icons::generated::Icon;
use wings_protocol::remote_owner;
use wings_sidebar::model::ProjectTarget;
use wings_tokens::generated::{font_size, line_height_px, radius, spacing};
use wings_ui::Theme;
use wings_ui::controls::{ButtonSize, ButtonVariant, button};
use wings_ui::icon::icon;
use wings_ui::scale::px;
use wings_ui::theme::FONT_MONO;

use crate::rename_modal::{RenameKind, RenameSessionState};
use crate::workspace::WingsWorkspace;
use crate::workspace_actions::session_actions::project_crud::{local, sidebar_projects};
use crate::workspace_mutations::group_chat_dialog::format_i18n_1;
use crate::workspace_mutations::norm_profile;

type C<'a> = Context<'a, WingsWorkspace>;

const DIALOG_MAX_WIDTH: f32 = 384.0;
const DIALOG_PADDING: f32 = 16.0;
const DIALOG_GAP: f32 = 16.0;
const BOX_PX: f32 = 16.0;
const CHECK_PX: f32 = 14.0;
const ROW_GAP: f32 = 10.0;

/// An agent the checklist offers: its name on the machine, and what the user calls it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Agent {
    pub(crate) profile: String,
    label: String,
}

/// The open "Share with agents" dialog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ShareProject {
    target: ProjectTarget,
    generation: u64,
    remote_url: Option<String>,
    name: String,
    agents: Vec<Agent>,
    /// Names on the machine, those of agents not listed here included.
    checked: Vec<String>,
}

fn has(list: &[String], profile: &str) -> bool {
    list.iter().any(|p| p.eq_ignore_ascii_case(profile))
}

/// Turns `profile` on or off, but never the last one off.
fn toggle(checked: &mut Vec<String>, profile: &str) {
    if !has(checked, profile) {
        checked.push(profile.to_owned());
    } else if checked.len() > 1 {
        checked.retain(|p| !p.eq_ignore_ascii_case(profile));
    }
}

/// Every agent on the machine of agent `owner`.
fn machine_agents(ws: &WingsWorkspace, owner: &str) -> Vec<Agent> {
    let sidebar = &ws.workspace.sidebar;
    let agent = |profile: &str, label: &str| Agent {
        profile: profile.to_owned(),
        label: if label.trim().is_empty() {
            profile.to_owned()
        } else {
            label.to_owned()
        },
    };
    let mut out: Vec<Agent> = match remote_owner::decode(owner) {
        Some((machine, _)) => sidebar
            .fleet_groups
            .iter()
            .filter(|g| g.connection_id == machine)
            .flat_map(|g| &g.agents)
            .map(|a| agent(&a.target_profile, &a.display_name))
            .collect(),
        None => sidebar
            .agents
            .iter()
            .map(|a| agent(norm_profile(&a.profile), &a.display_name))
            .collect(),
    };
    let mut seen = Vec::new();
    out.retain(|a| {
        let new = !has(&seen, &a.profile);
        seen.push(a.profile.clone());
        new
    });
    out
}

/// Agents a new project of `owner` can be shared with, itself first; empty when the machine does
/// not share projects or has no other agent.
pub(crate) fn offered(ws: &WingsWorkspace, owner: &str) -> Vec<Agent> {
    // Only a machine that can share names the agents of its projects.
    let on_machine = |key: &str| {
        remote_owner::decode(key).map(|(m, _)| m) == remote_owner::decode(owner).map(|(m, _)| m)
    };
    let mut known = ws.live.cached_projects.iter();
    let shares =
        known.any(|(key, list)| on_machine(key) && list.iter().any(|p| p.agents.is_some()));
    let agents = if shares {
        machine_agents(ws, owner)
    } else {
        Vec::new()
    };
    if agents.len() > 1 { agents } else { Vec::new() }
}

/// Changes the checklist of New project, where the agent that owns it stays on.
pub(crate) fn toggle_for_new(checked: &mut Vec<String>, owner: &str, profile: &str) {
    if !profile.eq_ignore_ascii_case(remote_owner::wire_profile(owner)) {
        toggle(checked, profile);
    }
}

/// Opens the dialog for the project `target`.
pub(crate) fn open(ws: &mut WingsWorkspace, target: ProjectTarget, w: &mut Window, cx: &mut C<'_>) {
    let owner = match &target.owner {
        Some(owner) => norm_profile(&owner.profile).to_owned(),
        None => norm_profile(&ws.workspace.active_profile).to_owned(),
    };
    let Some(project) = local::find(ws, &owner, &target.id) else {
        return;
    };
    let mut checked = vec![remote_owner::wire_profile(&owner).to_owned()];
    for agent in project.agents.iter().flatten().map(|a| a.trim()) {
        if !agent.is_empty() && !has(&checked, agent) {
            checked.push(agent.to_owned());
        }
    }
    let share = ShareProject {
        generation: ws.live.connection_generation,
        remote_url: remote_owner::account(&owner).map(|c| c.url),
        name: project.name.clone(),
        agents: machine_agents(ws, &owner),
        checked,
        target,
    };
    ws.delete = None;
    crate::menu_gate::remember_dialog_opener(ws, Some(w), cx);
    ws.rename = Some(RenameSessionState {
        kind: RenameKind::Share(share),
        ..RenameSessionState::new(String::new(), String::new())
    });
    ws.restore_root_focus(Some(w), cx);
    cx.notify();
}

/// Saves the dialog when it is the open modal. Returns whether it was.
pub(crate) fn try_confirm(ws: &mut WingsWorkspace, cx: &mut C<'_>) -> bool {
    let share = match ws.rename.as_ref().map(|r| &r.kind) {
        Some(RenameKind::Share(share)) => share.clone(),
        _ => return false,
    };
    ws.cancel_rename_session(None, cx);
    let profile = share
        .target
        .owner
        .as_ref()
        .map(|o| o.profile.as_str())
        .unwrap_or_default();
    if share.generation != ws.live.connection_generation
        || (remote_owner::is_remote(profile)
            && (share.remote_url.is_none()
                || remote_owner::account(profile).map(|c| c.url) != share.remote_url))
    {
        ws.toast(
            s::SIDEBAR_PROJECTS_SHARE_AGENTS,
            Some(s::NOTIFICATIONS_ERRORS_GATEWAY_NOT_CONNECTED.into()),
            wings_shell::model::ToastTone::Warning,
            cx,
        );
        return true;
    }
    sidebar_projects::share(ws, &share.target, share.checked, cx);
    true
}

fn check_box(on: bool, theme: &Theme) -> Div {
    let tile = div()
        .flex_none()
        .size(px(BOX_PX))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL));
    if on {
        tile.flex()
            .items_center()
            .justify_center()
            .bg(theme.brand())
            .child(icon(Icon::Check, CHECK_PX, theme.text_on_brand()))
    } else {
        tile.border_1().border_color(theme.border_strong())
    }
}

/// The checklist. `locked` stays as it is; the last checked agent cannot be unchecked either.
pub(crate) fn checklist(
    agents: &[Agent],
    checked: &[String],
    locked: Option<&str>,
    theme: &Theme,
    on_toggle: impl Fn(&str, &mut WingsWorkspace, &mut C<'_>) + Clone + 'static,
    cx: &Context<WingsWorkspace>,
) -> Div {
    let mut list = div()
        .debug_selector(|| "share-agents".to_owned())
        .flex()
        .flex_col()
        .gap(px(2.0))
        .py(px(spacing::PORTAL_SPACE_TIGHT));
    for agent in agents {
        let on = has(checked, &agent.profile);
        let fixed = locked.is_some_and(|l| l.eq_ignore_ascii_case(&agent.profile))
            || (on && checked.len() <= 1);
        let selector = format!("share-agent-{}", agent.profile);
        let (hover, ring) = (theme.sidebar_hover(), theme.focus_ring());
        let row = div()
            .id(SharedString::from(selector.clone()))
            .debug_selector(move || selector.clone())
            .role(Role::CheckBox)
            .aria_label(agent.label.clone())
            .flex()
            .items_center()
            .gap(px(ROW_GAP))
            .px(px(8.0))
            .py(px(6.0))
            .rounded(px(radius::PORTAL_RADIUS_CONTROL))
            .border_1()
            .border_color(theme.transparent())
            .hover(move |s| s.bg(hover))
            .map(|el| {
                if fixed {
                    return el.cursor_default();
                }
                let (weak, profile) = (cx.entity().downgrade(), agent.profile.clone());
                let on_toggle = on_toggle.clone();
                el.cursor_pointer()
                    .tab_index(0)
                    .focus(move |s| s.border_color(ring))
                    .on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        let _ = weak.update(cx, |ws, cx| {
                            on_toggle(&profile, ws, cx);
                            cx.notify();
                        });
                    })
            })
            .child(check_box(on, theme).when(fixed, |el| el.opacity(theme.opacity_disabled())))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(font_size::PORTAL_TYPE_UI_SIZE))
                    .text_color(theme.text_primary())
                    .child(agent.label.clone()),
            )
            .child(
                div()
                    .flex_none()
                    .font_family(FONT_MONO)
                    .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
                    .text_color(theme.sidebar_meta())
                    .child(agent.profile.clone()),
            );
        list = list.child(row);
    }
    list
}

/// Draws the dialog card in place of the rename card.
pub(crate) fn card(
    share: &ShareProject,
    theme: &Theme,
    cx: &Context<WingsWorkspace>,
) -> Stateful<Div> {
    let title = format_i18n_1(
        "sidebar.projects.shareAgentsTitle",
        "name",
        &share.name,
        &share.name,
    );
    let on_toggle = |profile: &str, ws: &mut WingsWorkspace, _: &mut C<'_>| {
        if let Some(RenameKind::Share(share)) = ws.rename.as_mut().map(|r| &mut r.kind) {
            toggle(&mut share.checked, profile);
        }
    };
    let act = |id: &'static str, label, kind, save: bool| -> AnyElement {
        let weak = cx.entity().downgrade();
        button(id, label, kind, ButtonSize::Sm, theme)
            .debug_selector(move || id.to_owned())
            .tab_index(0)
            .on_click(move |_, window, cx| {
                let _ = weak.update(cx, |ws, cx| {
                    if save {
                        try_confirm(ws, cx);
                    } else {
                        ws.cancel_rename_session(Some(window), cx);
                    }
                });
            })
            .into_any_element()
    };
    div()
        .id("share-project-dialog")
        .debug_selector(|| "share-project-dialog".to_owned())
        .role(Role::Dialog)
        .aria_label(title.clone())
        .w_full()
        .max_w(px(DIALOG_MAX_WIDTH))
        .p(px(DIALOG_PADDING))
        .flex()
        .flex_col()
        .gap(px(DIALOG_GAP))
        .font_family(wings_ui::faces::body())
        .font_weight(Theme::weight_regular())
        .rounded(px(radius::PORTAL_RADIUS_FLOATING))
        .bg(theme.floating())
        .border_1()
        .border_color(theme.border_floating())
        .shadow(theme.shadow_floating())
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(spacing::PORTAL_SPACE_TIGHT))
                .child(
                    div()
                        .text_size(px(font_size::PORTAL_TYPE_SECTION_SIZE))
                        .line_height(px(line_height_px::PORTAL_SIDEBAR_ROW_LINE))
                        .font_weight(Theme::weight_semibold())
                        .text_color(theme.text_primary())
                        .child(title),
                )
                .child(
                    div()
                        .text_size(px(font_size::PORTAL_TYPE_COMPACT_SIZE))
                        .text_color(theme.text_secondary())
                        .child(s::SIDEBAR_PROJECTS_SHARE_AGENTS_HINT),
                ),
        )
        .child(
            div()
                .id("share-project-scroll")
                .max_h(px(288.))
                .overflow_y_scroll()
                .child(checklist(
                    &share.agents,
                    &share.checked,
                    None,
                    theme,
                    on_toggle,
                    cx,
                )),
        )
        .child(
            div()
                .flex()
                .justify_end()
                .gap(px(8.0))
                .child(act(
                    "share-project-cancel",
                    s::COMMON_CANCEL,
                    ButtonVariant::Secondary,
                    false,
                ))
                .child(act(
                    "share-project-save",
                    s::SIDEBAR_PROJECTS_SHARE_AGENTS_SAVE,
                    ButtonVariant::Primary,
                    true,
                )),
        )
}

#[cfg(test)]
#[path = "share_project_tests.rs"]
mod tests;
