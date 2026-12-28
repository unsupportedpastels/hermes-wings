//! "Create a new project" dialog, hosted by the shared rename modal.
//!
//! Matches main's `portal-create-project-dialog.tsx`: name with counter, optional folder,
//! and the chat to move when it was opened from one.

use std::path::PathBuf;
use std::rc::Rc;
use wings_ui::scale::px;

use gpui::{
    AnyElement, Context, Div, Entity, Focusable, InteractiveElement, IntoElement, MouseButton,
    ParentElement, SharedString, Stateful, StatefulInteractiveElement, Styled, Subscription,
    Window, div, prelude::FluentBuilder,
};
use wings_composer::ComposerInput;
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_sidebar::model::ProjectOwner;
use wings_tokens::generated::{font_size, line_height_px, radius, spacing};
use wings_ui::Theme;
use wings_ui::controls::{ButtonSize, ButtonVariant, button, icon_button};
use wings_ui::icon::icon;
use wings_ui::theme::FONT_MONO;

use crate::rename_modal::{RenameKind, RenameSessionState};
use crate::share_project;
use crate::workspace::WingsWorkspace;
use crate::workspace_actions::session_actions::project_crud::sidebar_projects;
use crate::workspace_mutations::group_chat_dialog::format_i18n_1;
use crate::workspace_mutations::norm_profile;

type C<'a> = Context<'a, WingsWorkspace>;

/// Longest name that fits the sidebar (`PORTAL_PROJECT_NAME_MAX`).
const NAME_MAX: usize = 25;
const DIALOG_MAX_WIDTH: f32 = 448.0;
const DIALOG_PADDING: f32 = 16.0;
const FORM_GAP: f32 = 20.0;
const FIELD_GAP: f32 = 8.0;
const FIELD_MIN_HEIGHT: f32 = 34.0;
const CHIP_MIN_HEIGHT: f32 = 32.0;

/// Redraws the dialog while its name field changes.
#[derive(Clone)]
struct Watch {
    _input: Rc<Subscription>,
}

/// Fields of the open create dialog.
#[derive(Clone)]
pub(crate) struct CreateProject {
    /// Agent on the connected machine that will own the project.
    profile: String,
    agent_label: String,
    /// Chat to file into the project, with its title.
    move_session: Option<(String, String)>,
    folder: Option<PathBuf>,
    /// Agents that will see the project, its owner included.
    shared: Vec<String>,
    picking: bool,
    submitting: bool,
    /// Tells this dialog from a later one when a picker or reply comes back.
    ticket: u64,
    _watch: Watch,
}

impl std::fmt::Debug for CreateProject {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CreateProject")
            .field("profile", &self.profile)
            .field("folder", &self.folder)
            .field("submitting", &self.submitting)
            .finish_non_exhaustive()
    }
}

impl PartialEq for CreateProject {
    fn eq(&self, other: &Self) -> bool {
        self.ticket == other.ticket
            && (&self.folder, &self.shared) == (&other.folder, &other.shared)
            && (self.picking, self.submitting) == (other.picking, other.submitting)
    }
}
impl Eq for CreateProject {}

fn form(ws: &WingsWorkspace) -> Option<&CreateProject> {
    match &ws.rename.as_ref()?.kind {
        RenameKind::Project(form) => Some(form),
        _ => None,
    }
}

fn form_mut(ws: &mut WingsWorkspace, ticket: u64) -> Option<&mut CreateProject> {
    match &mut ws.rename.as_mut()?.kind {
        RenameKind::Project(form) if form.ticket == ticket => Some(form),
        _ => None,
    }
}

/// Opens the dialog for `owner`, switching to its machine first when it is another one.
pub(crate) fn open(
    ws: &mut WingsWorkspace,
    owner: ProjectOwner,
    move_session: Option<String>,
    w: &mut Window,
    cx: &mut C<'_>,
) {
    if ws.delete.as_ref().is_some_and(|d| d.busy) {
        return;
    }
    let other = owner.connection_id.as_deref().map(str::trim);
    if let Some(machine) = other.filter(|c| !c.is_empty() && *c != ws.workspace.connection_id) {
        let key = wings_sidebar::state::encode_fleet_agent_target(machine, &owner.profile);
        ws.open_agent(key, false, w, cx);
        if ws.workspace.connection_id != machine {
            return;
        }
    }
    let profile = norm_profile(&owner.profile).to_owned();
    let agent_label = ws
        .workspace
        .sidebar
        .agents
        .iter()
        .find(|a| norm_profile(&a.profile) == profile)
        .map(|a| a.display_name.clone())
        .or_else(|| crate::remote_tabs::agent_name(&ws.workspace, &profile))
        .unwrap_or_else(|| profile.clone());
    let move_session = move_session.map(|id| {
        let far = ws.workspace.sidebar.fleet.chat(&profile, &id);
        let title = far.map(|r| r.title.clone());
        let title = title.unwrap_or_else(|| ws.session_title_for(&id));
        (id, title)
    });
    ws.rename_input.update(cx, |input, cx| {
        input.clear(cx);
        input.set_placeholder(strings::REDESIGN_PORTAL_PROJECTS_NAME_PLACEHOLDER, cx);
        cx.notify();
    });
    let shared = vec![wings_protocol::remote_owner::wire_profile(&profile).to_owned()];
    let watch = cx.observe(&ws.rename_input, |_, _, cx| cx.notify());
    let ticket = ws.next_toast_id;
    ws.next_toast_id += 1;
    (ws.delete, ws.pending_focus_root) = (None, false);
    ws.image_lightbox.clear();
    crate::menu_gate::remember_dialog_opener(ws, Some(w), cx);
    ws.rename = Some(RenameSessionState {
        session_id: String::new(),
        original_title: String::new(),
        error: None,
        owner: None,
        kind: RenameKind::Project(CreateProject {
            profile,
            agent_label,
            move_session,
            folder: None,
            shared,
            picking: false,
            submitting: false,
            ticket,
            _watch: Watch {
                _input: Rc::new(watch),
            },
        }),
    });
    let shell = &mut ws.workspace;
    (shell.composer.focused, shell.sidebar.search_focused) = (false, false);
    w.focus(&ws.rename_input.read(cx).focus_handle(cx), cx);
    cx.notify();
}

/// Why `name` cannot be used for a new project of `profile`.
fn name_problem(ws: &WingsWorkspace, profile: &str, name: &str) -> Option<String> {
    if name.chars().count() > NAME_MAX {
        return Some(format_i18n_1(
            "redesign.portalProjects.nameTooLong",
            "max",
            &NAME_MAX.to_string(),
            strings::SIDEBAR_PROJECTS_CREATE_FAILED,
        ));
    }
    let trimmed = name.trim();
    let taken = !trimmed.is_empty()
        && ws
            .live
            .cached_projects
            .iter()
            .filter(|(k, _)| norm_profile(k) == profile)
            .flat_map(|(_, list)| list)
            .any(|p| !p.archived && p.name.trim().to_lowercase() == trimmed.to_lowercase());
    taken.then(|| {
        format_i18n_1(
            "redesign.portalProjects.nameDuplicate",
            "name",
            trimmed,
            strings::SIDEBAR_PROJECTS_CREATE_FAILED,
        )
    })
}

/// Submits the dialog when it is the open modal. Returns whether it was.
pub(crate) fn try_confirm(ws: &mut WingsWorkspace, cx: &mut C<'_>) -> bool {
    let Some(form) = form(ws).cloned() else {
        return false;
    };
    let raw = ws.rename_input.read(cx).text().to_owned();
    let name = raw.trim();
    if form.submitting || name.is_empty() || name_problem(ws, &form.profile, &raw).is_some() {
        return true;
    }
    let ticket = form.ticket;
    let shared = if share_project::offered(ws, &form.profile).is_empty() {
        Vec::new()
    } else {
        form.shared
    };
    if let Some(open) = form_mut(ws, ticket) {
        open.submitting = true;
    }
    sidebar_projects::create(
        ws,
        &form.profile,
        name,
        (form.folder.as_deref(), &shared),
        form.move_session.map(|(id, _)| id),
        move |ws, created, cx| {
            if let Some(open) = form_mut(ws, ticket) {
                open.submitting = false;
                if created {
                    ws.cancel_rename_session(None, cx);
                }
            }
        },
        cx,
    );
    cx.notify();
    true
}

fn pick_folder(ws: &mut WingsWorkspace, ticket: u64, w: &mut Window, cx: &mut C<'_>) {
    let Some(profile) = form_mut(ws, ticket).map(|f| f.profile.clone()) else {
        return;
    };
    let title = strings::RIGHT_SIDEBAR_REMOTE_PICKER_TITLE;
    let picked = crate::folder_picker::pick(ws, title, &profile, None, Some(w), cx);
    pick_folder_with(ws, ticket, picked, cx);
}

fn pick_folder_with(
    ws: &mut WingsWorkspace,
    ticket: u64,
    picked: impl Future<Output = Option<Vec<PathBuf>>> + 'static,
    cx: &mut C<'_>,
) {
    let Some(open) = form_mut(ws, ticket).filter(|f| !f.picking) else {
        return;
    };
    open.picking = true;
    cx.notify();
    cx.spawn(async move |weak, cx| {
        let folder = picked.await.and_then(|p| p.into_iter().next());
        let _ = weak.update(cx, |ws, cx| {
            if let Some(open) = form_mut(ws, ticket) {
                open.picking = false;
                if folder.is_some() {
                    open.folder = folder;
                }
                cx.notify();
            }
        });
    })
    .detach();
}

fn label(text: &'static str, theme: &Theme) -> Div {
    div()
        .text_size(px(font_size::PORTAL_TYPE_UI_SIZE))
        .font_weight(Theme::weight_medium())
        .text_color(theme.text_primary())
        .child(text)
}

fn note(text: impl Into<SharedString>, theme: &Theme) -> Div {
    div()
        .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
        .text_color(theme.text_tertiary())
        .child(text.into())
}

fn label_row(name: &'static str, side: Div, theme: &Theme) -> Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(12.0))
        .child(label(name, theme))
        .child(side)
}

fn description(form: &CreateProject) -> SharedString {
    let agent = form.agent_label.as_str();
    match &form.move_session {
        Some((_, title)) => format_i18n_1(
            "redesign.portalProjects.createForAgentAndMove",
            "agent",
            agent,
            agent,
        )
        .replace("{session}", title)
        .into(),
        None => format_i18n_1(
            "redesign.portalProjects.createForAgent",
            "agent",
            agent,
            agent,
        )
        .into(),
    }
}

fn folder_field(form: &CreateProject, theme: &Theme, cx: &Context<WingsWorkspace>) -> AnyElement {
    let ticket = form.ticket;
    let weak = cx.entity().downgrade();
    // The picker shows this computer's folders, which mean nothing on another machine.
    if wings_protocol::remote_owner::is_remote(&form.profile) {
        return div().into_any_element();
    }
    let Some(folder) = &form.folder else {
        let text = if form.picking {
            strings::REDESIGN_PORTAL_PROJECTS_CHOOSING_FOLDER
        } else {
            strings::REDESIGN_PORTAL_PROJECTS_ATTACH_FOLDER
        };
        return button(
            "create-project-folder",
            text,
            ButtonVariant::Secondary,
            ButtonSize::Sm,
            theme,
        )
        .debug_selector(|| "create-project-folder".to_owned())
        .when(form.picking, |el| el.opacity(theme.opacity_disabled()))
        .on_click(move |_, w, cx| {
            let _ = weak.update(cx, |ws, cx| pick_folder(ws, ticket, w, cx));
        })
        .into_any_element();
    };
    div()
        .debug_selector(|| "create-project-folder-chip".to_owned())
        .flex()
        .items_center()
        .gap(px(FIELD_GAP))
        .min_h(px(CHIP_MIN_HEIGHT))
        .pl(px(10.0))
        .pr(px(spacing::PORTAL_SPACE_TIGHT))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .border_1()
        .border_color(theme.border_field())
        .bg(theme.control())
        .font_family(FONT_MONO)
        .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
        .text_color(theme.text_primary())
        .child(icon(Icon::Folder, 14.0, theme.text_tertiary()))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .child(folder.to_string_lossy().into_owned()),
        )
        .child(
            icon_button(
                "create-project-folder-remove",
                Icon::Close,
                12.0,
                24.0,
                theme,
            )
            .debug_selector(|| "create-project-folder-remove".to_owned())
            .on_click(move |_, _, cx| {
                let _ = weak.update(cx, |ws, cx| {
                    if let Some(open) = form_mut(ws, ticket) {
                        open.folder = None;
                        cx.notify();
                    }
                });
            }),
        )
        .into_any_element()
}

/// Which agents see the project, on a machine that shares them.
fn share_field(
    ws: &WingsWorkspace,
    form: &CreateProject,
    theme: &Theme,
    cx: &Context<WingsWorkspace>,
) -> Option<Div> {
    let agents = share_project::offered(ws, &form.profile);
    if agents.is_empty() {
        return None;
    }
    let ticket = form.ticket;
    let on_toggle = move |profile: &str, ws: &mut WingsWorkspace, _: &mut C<'_>| {
        if let Some(open) = form_mut(ws, ticket) {
            share_project::toggle_for_new(&mut open.shared, &open.profile, profile);
        }
    };
    let owner = wings_protocol::remote_owner::wire_profile(&form.profile);
    let list = share_project::checklist(&agents, &form.shared, Some(owner), theme, on_toggle, cx);
    Some(
        div()
            .debug_selector(|| "create-project-share".to_owned())
            .flex()
            .flex_col()
            .gap(px(FIELD_GAP))
            .child(label_row(
                strings::SIDEBAR_PROJECTS_CREATE_SHARE_AGENTS,
                note(strings::REDESIGN_PORTAL_PROJECTS_OPTIONAL_LABEL, theme),
                theme,
            ))
            .child(list)
            .child(note(strings::SIDEBAR_PROJECTS_CREATE_SHARE_HINT, theme)),
    )
}

/// Draws the dialog card in place of the rename card.
pub(crate) fn card(
    ws: &WingsWorkspace,
    form: &CreateProject,
    input: &Entity<ComposerInput>,
    theme: &Theme,
    cx: &Context<WingsWorkspace>,
) -> Stateful<Div> {
    let raw = input.read(cx).text().to_owned();
    let problem = name_problem(ws, &form.profile, &raw);
    let can_submit = !raw.trim().is_empty() && problem.is_none() && !form.submitting;
    let focus_input = input.clone();
    let (weak_cancel, weak_submit) = (cx.entity().downgrade(), cx.entity().downgrade());
    let used = raw.chars().count();
    let error_ink = theme.badge_error_ink();

    let heading = div()
        .flex()
        .flex_col()
        .gap(px(spacing::PORTAL_SPACE_TIGHT))
        .child(
            div()
                .debug_selector(|| "create-project-title".to_owned())
                .text_size(px(font_size::PORTAL_TYPE_SECTION_SIZE))
                .line_height(px(line_height_px::PORTAL_SIDEBAR_ROW_LINE))
                .font_weight(Theme::weight_semibold())
                .text_color(theme.text_primary())
                .child(strings::REDESIGN_PORTAL_PROJECTS_CREATE_TITLE),
        )
        .child(
            div()
                .text_size(px(font_size::PORTAL_TYPE_COMPACT_SIZE))
                .text_color(theme.text_secondary())
                .child(description(form)),
        );
    let field = div()
        .debug_selector(|| "create-project-name".to_owned())
        .w_full()
        .min_h(px(FIELD_MIN_HEIGHT))
        .px(px(10.0))
        .py(px(6.0))
        .flex()
        .items_center()
        .cursor_text()
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .bg(theme.field())
        .border_1()
        .border_color(if problem.is_some() {
            theme.border_danger()
        } else {
            theme.border_field()
        })
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            window.focus(&focus_input.read(cx).focus_handle(cx), cx);
            cx.stop_propagation();
        })
        .child(div().w_full().min_w_0().child(input.clone()));
    let counter = note(format!("{used}/{NAME_MAX}"), theme)
        .debug_selector(|| "create-project-counter".to_owned())
        .when(used > NAME_MAX, |el| el.text_color(error_ink));
    let submit_label = if form.submitting {
        strings::REDESIGN_PORTAL_PROJECTS_CREATING
    } else if form.move_session.is_some() {
        strings::REDESIGN_PORTAL_PROJECTS_CREATE_AND_MOVE
    } else {
        strings::REDESIGN_PORTAL_PROJECTS_CREATE_PROJECT
    };
    let submit = button(
        "create-project-submit",
        submit_label,
        ButtonVariant::Primary,
        ButtonSize::Sm,
        theme,
    )
    .debug_selector(|| "create-project-submit".to_owned());
    let submit = if can_submit {
        submit.on_click(move |_, _, cx| {
            let _ = weak_submit.update(cx, |ws, cx| {
                try_confirm(ws, cx);
            });
        })
    } else {
        submit.opacity(theme.opacity_disabled()).cursor_default()
    };

    div()
        .id("create-project-dialog")
        .debug_selector(|| "create-project-dialog".to_owned())
        .w_full()
        .max_w(px(DIALOG_MAX_WIDTH))
        .p(px(DIALOG_PADDING))
        .flex()
        .flex_col()
        .gap(px(FORM_GAP))
        .font_family(wings_ui::faces::body())
        .font_weight(Theme::weight_regular())
        .rounded(px(radius::PORTAL_RADIUS_FLOATING))
        .bg(theme.floating())
        .border_1()
        .border_color(theme.border_floating())
        .shadow(theme.shadow_floating())
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(heading)
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(FIELD_GAP))
                .child(label_row(
                    strings::REDESIGN_PORTAL_PROJECTS_NAME_LABEL,
                    counter,
                    theme,
                ))
                .child(field)
                .children(problem.map(|text| {
                    note(text, theme)
                        .debug_selector(|| "create-project-error".to_owned())
                        .text_color(error_ink)
                })),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .items_stretch()
                .gap(px(FIELD_GAP))
                .child(label_row(
                    strings::REDESIGN_PORTAL_PROJECTS_FOLDER_LABEL,
                    note(strings::REDESIGN_PORTAL_PROJECTS_OPTIONAL_LABEL, theme),
                    theme,
                ))
                .child(div().flex().child(folder_field(form, theme, cx)))
                .child(note(strings::REDESIGN_PORTAL_PROJECTS_FOLDER_HINT, theme)),
        )
        .children(share_field(ws, form, theme, cx))
        .child(
            div()
                .flex()
                .justify_end()
                .gap(px(FIELD_GAP))
                .child(
                    button(
                        "create-project-cancel",
                        strings::COMMON_CANCEL,
                        ButtonVariant::Secondary,
                        ButtonSize::Sm,
                        theme,
                    )
                    .debug_selector(|| "create-project-cancel".to_owned())
                    .on_click(move |_, window, cx| {
                        let _ = weak_cancel.update(cx, |ws, cx| {
                            ws.cancel_rename_session(Some(window), cx);
                        });
                    }),
                )
                .child(submit),
        )
}
