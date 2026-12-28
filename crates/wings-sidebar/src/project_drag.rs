//! Dragging project rows, and dropping projects and chats on them.

use std::rc::Rc;

use gpui::{
    AppContext, Div, InteractiveElement, Role, SharedString, Stateful, StatefulInteractiveElement,
    Styled,
};
use wings_ui::Theme;

use crate::agents::agent_order::machine_order_key;
use crate::model::session_drag::{ScopedSessionDrag, drop_in_zone, session_drag_ghost_surface};
use crate::model::{ProjectRowModel, SidebarAction, SidebarActionHandler};
use crate::project_model::{ProjectAction, ProjectTarget};
use crate::row_gestures::move_key;
use crate::sidebar_layout::LayoutAction;

/// A project row being dragged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProjectDrag {
    pub(crate) target: ProjectTarget,
    pub(crate) name: String,
}

struct Ghost(SharedString, Theme);

impl gpui::Render for Ghost {
    fn render(
        &mut self,
        _: &mut gpui::Window,
        _: &mut gpui::Context<Self>,
    ) -> impl gpui::IntoElement {
        session_drag_ghost_surface(self.0.clone(), &self.1)
    }
}

/// Whether another project of the same agent was dragged here.
fn takes_project(drag: &ProjectDrag, target: &ProjectTarget) -> bool {
    drag.target.owner == target.owner && drag.target.id != target.id
}

/// Whether one of the agent's own chats on this machine was dragged here.
fn takes_chat(drag: &ScopedSessionDrag, target: &ProjectTarget) -> bool {
    let profile = drag.profile.as_deref().unwrap_or("default");
    target.owner.as_ref().is_none_or(|owner| {
        let machine = owner.connection_id.as_deref();
        let same_machine =
            machine.is_none_or(|m| machine_order_key(Some(m)) == drag.payload.machine_key);
        owner.profile == profile && same_machine
    })
}

/// Lets the project header be dragged, take drops, and move with Alt+Up and Alt+Down.
pub(crate) fn attach(
    header: Stateful<Div>,
    project: &ProjectRowModel,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Stateful<Div> {
    let target = project.target();
    let drag = ProjectDrag {
        target: target.clone(),
        name: project.name.clone(),
    };
    let (ghost_theme, over) = (*theme, theme.sidebar_press());
    let (check, check_chat) = (target.clone(), target.clone());
    let (on_project, on_chat, nudge) = (target.clone(), target.clone(), target);
    let (h_project, h_chat, h_key) = (Rc::clone(handler), Rc::clone(handler), Rc::clone(handler));
    header
        .on_drag(drag, move |drag, _, _, cx| {
            let name = SharedString::from(drag.name.clone());
            cx.new(|_| Ghost(name, ghost_theme))
        })
        .drag_over::<ProjectDrag>(move |style, drag, _, _| {
            if takes_project(drag, &check) {
                style.bg(over)
            } else {
                style
            }
        })
        .drag_over::<ScopedSessionDrag>(move |style, drag, _, _| {
            if takes_chat(drag, &check_chat) {
                style.bg(over)
            } else {
                style
            }
        })
        .on_drop::<ProjectDrag>(move |drag, window, cx| {
            if !takes_project(drag, &on_project) {
                return;
            }
            let action = ProjectAction::Reorder {
                target: drag.target.clone(),
                onto: on_project.id.clone(),
            };
            h_project(SidebarAction::Project(action), window, cx);
        })
        .on_drop::<ScopedSessionDrag>(move |drag, window, cx| {
            if !takes_chat(drag, &on_chat) {
                let machine = on_chat.owner.as_ref();
                let machine = machine.and_then(|o| o.connection_id.as_deref());
                drop_in_zone(drag, machine, false, &h_chat, window, cx);
                return;
            }
            let action = LayoutAction::FileChat {
                profile: drag.profile.clone(),
                session: drag.payload.session_id.clone(),
                machine: drag.payload.machine_key.clone(),
                project: on_chat.clone(),
            };
            h_chat(SidebarAction::Layout(action), window, cx);
        })
        .role(Role::Button)
        .aria_label(project.name.clone())
        .tab_index(0)
        .focus_visible(move |s| s.bg(over))
        .on_key_down(move |event, window, cx| {
            if let Some(up) = move_key(event) {
                cx.stop_propagation();
                let target = nudge.clone();
                let action = ProjectAction::Nudge { target, up };
                h_key(SidebarAction::Project(action), window, cx);
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::session_drag::SessionDragPayload;
    use crate::project_model::ProjectOwner;

    fn target(profile: &str, id: &str) -> ProjectTarget {
        ProjectTarget {
            owner: Some(ProjectOwner {
                connection_id: Some("home".into()),
                profile: profile.into(),
            }),
            id: id.into(),
        }
    }

    #[test]
    fn a_project_takes_its_own_agents_projects_and_chats_only() {
        let project = |profile: &str, id: &str| ProjectDrag {
            target: target(profile, id),
            name: String::new(),
        };
        let here = target("default", "p_1");
        assert!(takes_project(&project("default", "p_2"), &here));
        assert!(!takes_project(&project("default", "p_1"), &here));
        assert!(!takes_project(&project("ops", "p_2"), &here));
        let chat = |profile: &str, connection: Option<&str>| ScopedSessionDrag {
            payload: SessionDragPayload {
                session_id: "s".into(),
                label: String::new(),
                from_pinned: false,
                already_pinned: false,
                machine_key: machine_order_key(connection),
            },
            profile: Some(profile.into()),
        };
        assert!(takes_chat(&chat("default", Some("home")), &here));
        assert!(!takes_chat(&chat("ops", Some("home")), &here));
        assert!(!takes_chat(&chat("default", Some("lab")), &here));
    }
}
