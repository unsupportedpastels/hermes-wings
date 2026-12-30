//! Which repository, base branch and existing branch the two worktree dialogs work on
//! (`sidebar/projects/worktree-dialog.tsx`, `base-branch-picker.tsx`).
//!
//! The branch lists are read once per dialog and repository: on opening, on "Convert an existing
//! branch", and after another project is picked. A list for a repository the dialog has left is
//! dropped.

use gpui::{AppContext, Entity, Focusable, KeyDownEvent, ScrollHandle, Subscription, Window};
use serde_json::{Value, json};
use wings_composer::{ComposerInput, ComposerInputEvent};
use wings_i18n::generated::strings as s;
use wings_icons::generated::Icon;
use wings_protocol::sidebar_model::{PortalProject, project_for_cwd};

use super::dialogs::{self, Dialog, Kind};
use super::git::{self, Branch, Folder};
use super::{Cx, Ws};
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::workspace_mutations::norm_profile;

/// A branch a new worktree can start from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Base {
    pub(crate) name: String,
    pub(crate) is_default: bool,
    pub(crate) is_remote: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Which {
    Project,
    Base,
}

/// An open picker with its search field.
pub(crate) struct Picker {
    pub(crate) which: Which,
    pub(crate) input: Entity<ComposerInput>,
    pub(crate) active: usize,
    pub(crate) scroll: ScrollHandle,
    _events: Subscription,
}

/// A worktree the gateway refused because the disk is nearly full.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct LowDisk {
    pub(crate) free: String,
    pub(crate) need: String,
    pub(crate) path: String,
    /// The refused request, to send again.
    body: Value,
}

/// What a worktree dialog works on.
pub(crate) struct Place {
    pub(super) folder: Folder,
    pub(crate) base: Option<String>,
    /// `None` while the list loads.
    pub(crate) bases: Option<Vec<Base>>,
    pub(crate) branches: Option<Vec<Branch>>,
    asked_branches: bool,
    /// The branch name typed before switching to "Convert a branch".
    name: String,
    pub(crate) picker: Option<Picker>,
    pub(crate) active: usize,
    pub(crate) scroll: ScrollHandle,
    pub(crate) low_disk: Option<LowDisk>,
}

impl Place {
    pub(super) fn new(folder: Folder, base: Option<String>) -> Self {
        Self {
            folder,
            base,
            bases: None,
            branches: None,
            asked_branches: false,
            name: String::new(),
            picker: None,
            active: 0,
            scroll: ScrollHandle::new(),
            low_disk: None,
        }
    }
}

/// What a line of a list does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Pick {
    Project(String),
    Base(String),
    Branch(Branch),
}

/// One line of a picker or of the "Convert a branch" list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Row {
    pub(crate) label: String,
    pub(crate) icon: Icon,
    pub(crate) star: bool,
    pub(crate) hint: Option<&'static str>,
    pub(crate) checked: bool,
    pub(crate) pick: Pick,
}

/// `gitRef` of `lib/sanitize.ts`: the name as git accepts it, a trailing separator kept.
pub(crate) fn git_ref(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut space = false;
    for c in raw.chars() {
        let c = if c.is_whitespace() {
            if std::mem::replace(&mut space, true) {
                continue;
            }
            '-'
        } else {
            space = false;
            c
        };
        if !(c.is_ascii_alphanumeric() || "_./-".contains(c)) {
            continue;
        }
        let separator = "./-".contains(c);
        if separator && (out.is_empty() || out.ends_with(c)) {
            continue;
        }
        out.push(c);
    }
    out
}

/// Keeps the name field to what git accepts, with the caret where the typing was.
pub(super) fn clean_name(input: &Entity<ComposerInput>, cx: &mut Cx<'_>) {
    input.update(cx, |input, cx| {
        // An unfinished input-method word is cleaned once it is committed.
        if input.marked_range().is_some() {
            return;
        }
        let clean = git_ref(input.text());
        if clean != input.text() {
            let before = &input.text()[..input.cursor_offset()];
            let caret = git_ref(before).len();
            input.set_text(clean, cx);
            input.set_cursor_offset(caret, cx);
        }
    });
}

fn projects<'a>(ws: &'a Ws, cx: &Cx<'_>) -> &'a [PortalProject] {
    if !cx.has_global::<Pcg>() {
        return &[];
    }
    // The window's projected profile can differ from the global selection.
    let profile = norm_profile(&ws.workspace.active_profile);
    let mut known = ws.live.cached_projects.iter();
    known
        .find(|(name, _)| norm_profile(name) == profile)
        .map_or(&[], |(_, projects)| projects)
}

fn root(project: &PortalProject) -> &str {
    let own = project.primary_path.as_deref().map(str::trim);
    let repo = || project.repos.iter().find_map(|repo| repo.path.as_deref());
    let own = own.filter(|path| !path.is_empty());
    own.or_else(repo).unwrap_or("").trim()
}

/// Prefer the displayed chat's own folder. A default directory or a different
/// window's selection is not evidence that this chat belongs to a repository.
pub(super) fn shortcut_folder(ws: &Ws, cx: &Cx<'_>) -> Option<Folder> {
    let tab = super::shown(ws, cx)?;
    let client = &cx.global::<Pcg>().0;
    let profile = norm_profile(&tab.profile);
    let gateway = client.gateway_url_for(tab)?;
    if crate::workspace::draft_store::displayed_view_id(ws)? != tab.view_id
        || ws.status_card.shown_view != Some(tab.view_id)
        || client.phase_for(tab) != wings_protocol::core::Phase::Online
        || wings_protocol::remote_owner::is_remote(profile)
        || profile != norm_profile(&ws.workspace.active_profile)
    {
        return None;
    }
    let cwd = tab.chat.cwd.as_deref().or_else(|| {
        let draft = tab.draft_directory.as_ref()?;
        (draft.gateway == gateway && norm_profile(&draft.profile) == profile)
            .then_some(draft.path.as_str())
    });
    let cwd = cwd.map(str::trim).filter(|path| !path.is_empty());
    // The backing tab may have changed before the next projection.
    if git::current(ws).as_ref().map(|folder| folder.path.as_str()) != cwd {
        return None;
    }
    let known = |path: &str| git::cached_repo(ws, gateway, path, cx);
    cwd.and_then(known)
        .or_else(|| known(selected_root(ws, profile, cx)?))
}

/// Match the selection on screen to the current project tree. A retained row
/// must not silently follow a replacement with the same id to another folder.
fn selected_root<'a>(ws: &'a Ws, profile: &str, cx: &Cx<'_>) -> Option<&'a str> {
    let id = ws.active_project_id(profile)?;
    let sidebar = &ws.workspace.sidebar;
    if sidebar.active_projects.get(profile)? != id {
        return None;
    }
    let row = sidebar.projects.iter().find(|row| row.id == id)?;
    let project = projects(ws, cx).iter().find(|project| project.id == id)?;
    let primary = project
        .primary_path
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty());
    if !project.is_explicit()
        || project.archived
        || primary != row.path.as_deref()
        || project
            .connection_id
            .as_deref()
            .is_some_and(|id| id.trim() != ws.workspace.connection_id.trim())
    {
        return None;
    }
    Some(root(project))
}

/// Every project with a folder, once per folder.
fn options<'a>(ws: &'a Ws, cx: &Cx<'_>) -> Vec<(&'a PortalProject, &'a str)> {
    let mut out: Vec<(&PortalProject, &str)> = Vec::new();
    for project in projects(ws, cx) {
        let path = root(project);
        if !path.is_empty() && out.iter().all(|(_, seen)| *seen != path) {
            out.push((project, path));
        }
    }
    out
}

/// The option the repository belongs to: often it is a linked worktree inside a project.
fn active_option<'a>(ws: &'a Ws, path: &str, cx: &Cx<'_>) -> Option<(&'a PortalProject, &'a str)> {
    let options = options(ws, cx);
    let owner = project_for_cwd(projects(ws, cx), path).map(|project| &project.id);
    let owned = options
        .iter()
        .find(|(project, _)| Some(&project.id) == owner);
    let owned = owned.or_else(|| options.iter().find(|(_, root)| *root == path));
    owned.copied()
}

/// The picked project's name, or `None` when there is nothing to choose between.
pub(crate) fn project_label(ws: &Ws, place: &Place, cx: &Cx<'_>) -> Option<String> {
    if options(ws, cx).len() < 2 {
        return None;
    }
    let path = &place.folder.path;
    let label = active_option(ws, path, cx).map(|(project, _)| project.name.clone());
    label.or_else(|| path.rsplit('/').next().map(str::to_owned))
}

/// The lines of the open picker, or of the "Convert a branch" list, that match the search.
pub(crate) fn rows(ws: &Ws, dialog: &Dialog, cx: &Cx<'_>) -> Vec<Row> {
    let Some(place) = &dialog.place else {
        return Vec::new();
    };
    let input = match (&place.picker, &dialog.kind, &dialog.input) {
        (Some(picker), _, _) => &picker.input,
        (None, Kind::ConvertBranch, Some(input)) => input,
        _ => return Vec::new(),
    };
    let search = input.read(cx).text().to_lowercase();
    let has = |text: &str| text.to_lowercase().contains(&search);
    let glyph = |remote| {
        if remote {
            Icon::Notebook
        } else {
            Icon::GitBranch
        }
    };
    match place.picker.as_ref().map(|picker| picker.which) {
        Some(Which::Project) => {
            let active = active_option(ws, &place.folder.path, cx).map(|(_, path)| path);
            let options = options(ws, cx).into_iter();
            let options = options.filter(|(p, path)| has(&format!("{} {path}", p.name)));
            let row = |(project, path): (&PortalProject, &str)| Row {
                label: project.name.clone(),
                icon: Icon::Notebook,
                star: false,
                hint: None,
                checked: Some(path) == active,
                pick: Pick::Project(path.to_owned()),
            };
            options.map(row).collect()
        }
        Some(Which::Base) => {
            let mut bases: Vec<&Base> = place.bases.iter().flatten().collect();
            // The chat's own branch comes first; the rest keeps git's most-recent order.
            let strip = ws.workspace.composer.status_ui.git.repo();
            let here = strip.filter(|strip| !strip.detached);
            let here = here.and_then(|strip| strip.branch.as_deref());
            bases.sort_by_key(|base| Some(base.name.as_str()) != here);
            let bases = bases.into_iter().filter(|base| has(&base.name));
            let row = |base: &Base| Row {
                label: base.name.clone(),
                icon: glyph(base.is_remote),
                star: base.is_default,
                hint: None,
                checked: place.base.as_ref() == Some(&base.name),
                pick: Pick::Base(base.name.clone()),
            };
            bases.map(row).collect()
        }
        None => {
            let branches = place.branches.iter().flatten();
            let row = |branch: &Branch| Row {
                label: branch.name.clone(),
                icon: glyph(branch.is_remote),
                star: false,
                hint: Some(match branch {
                    b if b.path.is_some() => s::SIDEBAR_PROJECTS_BRANCH_OPEN_EXISTING,
                    b if b.is_remote => s::SIDEBAR_PROJECTS_BRANCH_TRACK_REMOTE,
                    b if b.is_default => s::SIDEBAR_PROJECTS_BRANCH_SWITCH_HOME,
                    _ => s::SIDEBAR_PROJECTS_BRANCH_CREATE_WORKTREE,
                }),
                checked: false,
                pick: Pick::Branch(branch.clone()),
            };
            branches.filter(|b| has(&b.name)).map(row).collect()
        }
    }
}

fn dialog(ws: &mut Ws, view: u64) -> Option<&mut Dialog> {
    let dialog = ws.status_card.dialogs.get_mut(&view)?;
    (!dialog.busy).then_some(dialog)
}

fn focus_field(dialog: &Dialog, window: &mut Window, cx: &mut Cx<'_>) {
    if let Some(input) = &dialog.input {
        window.focus(&input.read(cx).focus_handle(cx), cx);
    }
}

/// Opens or closes a picker.
pub(crate) fn toggle(ws: &mut Ws, view: u64, which: Which, window: &mut Window, cx: &mut Cx<'_>) {
    let placeholder = match which {
        Which::Project => s::SIDEBAR_PROJECTS_WORKTREE_PROJECT_PLACEHOLDER,
        Which::Base => s::SIDEBAR_PROJECTS_BASE_BRANCH_PLACEHOLDER,
    };
    let input = cx.new(|cx| ComposerInput::new(placeholder, true, cx));
    let events = cx.subscribe(&input, move |ws, _, event, cx| {
        let place = dialog(ws, view).and_then(|dialog| dialog.place.as_mut());
        let picker = place.and_then(|place| place.picker.as_mut());
        if let (ComposerInputEvent::Changed(_), Some(picker)) = (event, picker) {
            picker.active = 0;
            cx.notify();
        }
    });
    let Some(place) = dialog(ws, view).and_then(|dialog| dialog.place.as_mut()) else {
        return;
    };
    let loading = which == Which::Base && place.bases.is_none();
    if loading || place.picker.take().is_some_and(|open| open.which == which) {
        return close_picker(ws, view, window, cx);
    }
    window.focus(&input.read(cx).focus_handle(cx), cx);
    place.picker = Some(Picker {
        which,
        input,
        active: 0,
        scroll: ScrollHandle::new(),
        _events: events,
    });
    cx.notify();
}

pub(crate) fn close_picker(ws: &mut Ws, view: u64, window: &mut Window, cx: &mut Cx<'_>) {
    let Some(dialog) = dialog(ws, view) else {
        return;
    };
    if let Some(place) = &mut dialog.place {
        place.picker = None;
    }
    focus_field(dialog, window, cx);
    cx.notify();
}

/// Does what a line of the list says.
pub(crate) fn pick(ws: &mut Ws, view: u64, pick: Pick, window: &mut Window, cx: &mut Cx<'_>) {
    let Some(place) = dialog(ws, view).and_then(|dialog| dialog.place.as_mut()) else {
        return;
    };
    match pick {
        Pick::Branch(branch) => return dialogs::pick_branch(ws, view, branch, window, cx),
        Pick::Base(name) => place.base = Some(name),
        Pick::Project(path) if path != place.folder.path => {
            // The other repository has its own branches: nothing of the old one stays.
            let folder = Folder {
                gateway: place.folder.gateway.clone(),
                path,
            };
            let name = std::mem::take(&mut place.name);
            *place = Place::new(folder, None);
            place.name = name;
            load(ws, view, cx);
        }
        Pick::Project(_) => {}
    }
    close_picker(ws, view, window, cx);
}

/// Switches between naming a new branch and converting an existing one. The name is kept.
pub(crate) fn switch(ws: &mut Ws, view: u64, window: &mut Window, cx: &mut Cx<'_>) {
    let Some(old) = dialog(ws, view) else {
        return;
    };
    let kind = match old.kind {
        Kind::NewWorktree => Kind::ConvertBranch,
        Kind::ConvertBranch => Kind::NewWorktree,
        _ => return,
    };
    let field = dialogs::field(&kind, view, cx);
    let Some(dialog) = dialog(ws, view) else {
        return;
    };
    let left = dialog.input.as_ref().map(|input| input.read(cx).text());
    let left = left.unwrap_or_default().to_owned();
    dialogs::set_field(dialog, field);
    if let (Some(place), Some(input)) = (&mut dialog.place, &dialog.input) {
        place.picker = None;
        place.active = 0;
        if kind == Kind::ConvertBranch {
            place.name = left;
        } else {
            let name = place.name.clone();
            input.update(cx, |input, cx| input.set_text(name, cx));
        }
    }
    (dialog.kind, dialog.error) = (kind, None);
    focus_field(dialog, window, cx);
    load(ws, view, cx);
    cx.notify();
}

/// Reads the list the dialog shows now, unless it has it or is waiting for it.
pub(super) fn load(ws: &mut Ws, view: u64, cx: &mut Cx<'_>) {
    let Some(dialog) = ws.status_card.dialogs.get_mut(&view) else {
        return;
    };
    let (draft, convert) = (dialog.draft, dialog.kind == Kind::ConvertBranch);
    let Some(place) = &mut dialog.place else {
        return;
    };
    if convert {
        if std::mem::replace(&mut place.asked_branches, true) {
            return;
        }
    } else if place.bases.is_some() {
        return;
    }
    let folder = place.folder.clone();
    let route = if convert { "branches" } else { "base-branches" };
    git::list(ws, folder.clone(), route, cx, move |ws, reply, cx| {
        let dialog = ws.status_card.dialogs.get_mut(&view);
        let Some(dialog) = dialog.filter(|dialog| dialog.draft == draft) else {
            return;
        };
        let Some(place) = dialog.place.as_mut().filter(|p| p.folder == folder) else {
            return;
        };
        if convert {
            let (branches, error) = match reply {
                Ok(reply) => (git::parse_branches(&reply), None),
                Err(error) => {
                    use wings_protocol::core::plain_reason::{Asked, apply};
                    (Vec::new(), Some(apply(Asked::Read, &error)))
                }
            };
            place.branches = Some(branches);
            if dialog.kind == Kind::ConvertBranch {
                dialog.error = error;
            }
        } else {
            // Without a list the worktree starts from the gateway's own default.
            let bases = reply.map(|reply| parse_bases(&reply)).unwrap_or_default();
            if place.base.is_none() {
                let first = bases.iter().find(|base| base.is_default);
                let first = first.or_else(|| bases.first());
                place.base = first.map(|base| base.name.clone());
            }
            place.bases = Some(bases);
        }
        cx.notify();
    });
}

fn parse_bases(v: &Value) -> Vec<Base> {
    let rows = v["branches"].as_array().into_iter().flatten();
    rows.filter_map(|row| {
        Some(Base {
            name: row["name"].as_str()?.to_owned(),
            is_default: row["isDefault"] == true,
            is_remote: row["isRemote"] == true,
        })
    })
    .collect()
}

/// The pointer moved over line `at`: it becomes the one Enter picks.
pub(crate) fn point_at(ws: &mut Ws, view: u64, at: usize, cx: &mut Cx<'_>) {
    let place = dialog(ws, view).and_then(|dialog| dialog.place.as_mut());
    let active = place.map(|place| match &mut place.picker {
        Some(picker) => &mut picker.active,
        None => &mut place.active,
    });
    if let Some(active) = active.filter(|active| **active != at) {
        *active = at;
        cx.notify();
    }
}

/// Up, Down and Enter in a list, and Escape in a picker. `true` when used.
pub(crate) fn key(
    ws: &mut Ws,
    view: u64,
    event: &KeyDownEvent,
    window: &mut Window,
    cx: &mut Cx<'_>,
) -> bool {
    let Some(dialog) = ws.status_card.dialogs.get(&view) else {
        return false;
    };
    let keys = &event.keystroke.modifiers;
    let picker = dialog
        .place
        .as_ref()
        .and_then(|place| place.picker.as_ref());
    let input = picker.map(|picker| &picker.input).or(dialog.input.as_ref());
    let (Some(input), false) = (input, dialog.busy || keys.modified()) else {
        return false;
    };
    let field = input.read(cx);
    if field.marked_range().is_some() || !field.focus_handle(cx).is_focused(window) {
        return false;
    }
    let key = event.keystroke.key.as_str();
    if picker.is_some() && key == "escape" {
        close_picker(ws, view, window, cx);
        return true;
    }
    if key == "escape" && dialog.kind == Kind::NewWorktree {
        // Close with the window in hand so Escape can return to the opener.
        dialogs::close(ws, view, Some(window), cx);
        return true;
    }
    if picker.is_none() && dialog.kind != Kind::ConvertBranch {
        return false;
    }
    let rows = rows(ws, dialog, cx);
    let last = rows.len().saturating_sub(1);
    let Some(place) = self::dialog(ws, view).and_then(|dialog| dialog.place.as_mut()) else {
        return false;
    };
    let (active, scroll) = match &mut place.picker {
        Some(picker) => (&mut picker.active, &picker.scroll),
        None => (&mut place.active, &place.scroll),
    };
    let now = (*active).min(last);
    *active = match key {
        "up" => now.saturating_sub(1),
        "down" => (now + 1).min(last),
        "enter" => {
            if let Some(row) = rows.into_iter().nth(now) {
                pick(ws, view, row.pick, window, cx);
            }
            return true;
        }
        _ => return false,
    };
    scroll.scroll_to_item(*active);
    cx.notify();
    true
}

fn bytes(bytes: f64) -> String {
    let gb = bytes / f64::from(1u32 << 30);
    if gb >= 1.0 {
        format!("{gb:.1} GB")
    } else {
        format!("{:.0} MB", (bytes / f64::from(1u32 << 20)).max(0.0))
    }
}

/// The structured part of a refusal, kept whole for [`LowDisk::of`].
pub(crate) fn refusal(reply: &Value) -> Option<String> {
    let detail = &reply["detail"];
    (detail["code"] == "worktree_low_disk").then(|| detail.to_string())
}

impl LowDisk {
    /// Reads the refusal out of a failed request, or `None` for any other failure.
    pub(super) fn of(error: &str, body: &Value) -> Option<Self> {
        let detail: Value = serde_json::from_str(&error[error.find('{')?..]).ok()?;
        if detail["code"] != "worktree_low_disk" {
            return None;
        }
        Some(Self {
            free: bytes(detail["free_bytes"].as_f64()?),
            need: bytes(detail["need_bytes"].as_f64()?),
            path: detail["path"].as_str().unwrap_or_default().to_owned(),
            body: body.clone(),
        })
    }

    /// The same request, disk check off.
    pub(super) fn anyway(&self) -> Value {
        let mut body = self.body.clone();
        body["ignoreDiskSpace"] = json!(true);
        body
    }
}

#[cfg(test)]
#[path = "worktree_tests.rs"]
mod tests;
