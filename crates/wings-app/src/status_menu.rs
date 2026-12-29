//! What the status bar's folder and approval menus list and do
//! (`workspace-statusbar-item.tsx`, `approval-mode-menu.tsx`).

use gpui::{BorrowAppContext, ClipboardItem, Context, KeyDownEvent, Window};
use wings_i18n::generated::strings as s;
use wings_icons::generated::Icon;
use wings_protocol::core::{Client, Phase, Tab, types::ProjectDirectory};
use wings_shell::chip_menu::{ChipMenu, ChipMenuKind, ChipMenuRow};
use wings_shell::model::ToastTone;
use wings_webview::guards::real_web_view_denied;

use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_project::live_project_glue::ra::system_resources_poll;
use crate::right_panel::{self, Tool};
use crate::workspace::WingsWorkspace;
use crate::workspace_mutations::{group_chat_glue as gc, norm_profile};

type Ws = WingsWorkspace;

/// Projects listed in the menu itself; the rest sit under More projects.
const MAX_LISTED_PROJECTS: usize = 8;
const PROJECT_ID: &str = "project:";
const MODE_ID: &str = "mode:";

/// The menus' own state in a window.
#[derive(Default)]
pub(crate) struct MenuFocus {
    /// Whether [`crate::menu_gate`] saw a blocking overlay on the previous frame.
    pub(crate) gate_was_open: bool,
    /// Stack-based focus return for all registered `BLOCKING` overlays.
    pub(crate) return_stack: crate::focus_return::FocusReturnStack,
}

/// The chat the bar describes: this window's, even when another window shows a different one.
fn shown_tab<'a>(ws: &Ws, client: &'a Client) -> Option<&'a Tab> {
    crate::live_client::helpers::displayed_tab(client, ws.front_chat())
}

/// How the shown chat can be changed right now.
#[derive(Clone, Copy, Default)]
struct Chat {
    view: Option<u64>,
    online: bool,
    busy: bool,
    mode: Option<&'static str>,
}

fn chat(ws: &Ws, cx: &Context<Ws>) -> Chat {
    let Some(client) = cx.try_global::<Pcg>().filter(|_| ws.is_live_mode()) else {
        return Chat::default();
    };
    let client = &client.0;
    match shown_tab(ws, client) {
        Some(tab) => Chat {
            view: Some(tab.view_id),
            online: client.phase_for(tab) == Phase::Online,
            busy: tab.chat.busy,
            mode: client.approval_mode_for(tab),
        },
        None => Chat {
            online: client.phase == Phase::Online,
            mode: client.active_approval_mode(),
            ..Chat::default()
        },
    }
}

fn row(id: &str, label: &str) -> ChipMenuRow {
    ChipMenuRow {
        id: id.to_owned(),
        label: label.to_owned(),
        ..ChipMenuRow::default()
    }
}

/// Whether `cwd` is `root` or lies below it.
fn is_inside(root: &str, cwd: &str) -> bool {
    let clean = |p: &str| p.trim().replace('\\', "/").trim_end_matches('/').to_owned();
    let (root, cwd) = (clean(root), clean(cwd));
    cwd == root || (!root.is_empty() && cwd.starts_with(&format!("{root}/")))
}

/// `(id, name, folder)` of the shown agent's projects that have a folder.
fn projects(ws: &Ws) -> Vec<(&str, &str, &str)> {
    let rows = ws.workspace.sidebar.projects.iter();
    rows.filter_map(|p| {
        let path = p.path.as_deref()?.trim();
        (!path.is_empty()).then_some((p.id.as_str(), p.name.as_str(), path))
    })
    .collect()
}

/// The project whose folder holds `cwd`, the deepest one if several do.
fn current_project<'a>(projects: &[(&'a str, &str, &str)], cwd: &str) -> Option<&'a str> {
    let inside = projects.iter().filter(|(_, _, path)| is_inside(path, cwd));
    inside.max_by_key(|(_, _, path)| path.len()).map(|p| p.0)
}

fn workspace_menu(ws: &Ws, cx: &Context<Ws>) -> ChipMenu {
    let chat = chat(ws, cx);
    let bar = &ws.shell.status_bar;
    let cwd = bar.cwd.as_deref().filter(|_| !bar.cwd_is_home);
    let tip = cwd.map(ToOwned::to_owned);
    let mut rows = vec![ChipMenuRow {
        icon: Some(Icon::Home),
        checked: cwd.is_none(),
        disabled: chat.busy,
        ..row("home", s::SIDEBAR_PROJECTS_HOME)
    }];
    if chat.online {
        let projects = projects(ws);
        let current = cwd.and_then(|cwd| current_project(&projects, cwd));
        let (mut listed, mut more) = (Vec::new(), Vec::new());
        for (i, (id, name, path)) in projects.into_iter().enumerate() {
            let entry = ChipMenuRow {
                icon: Some(Icon::Folder),
                checked: current == Some(id),
                disabled: chat.busy,
                tip: Some(path.to_owned()),
                ..row(&format!("{PROJECT_ID}{id}"), name)
            };
            // The chat's own project is always listed, even past the first eight.
            if i < MAX_LISTED_PROJECTS || entry.checked {
                listed.push(entry);
            } else {
                more.push(entry);
            }
        }
        rows.append(&mut listed);
        if !more.is_empty() {
            rows.push(ChipMenuRow {
                icon: Some(Icon::Folder),
                disabled: chat.busy,
                children: more,
                ..row("more", s::SHELL_STATUSBAR_MORE_PROJECTS)
            });
        }
    }
    let mut paths = Vec::new();
    if chat.online {
        paths.push(ChipMenuRow {
            disabled: chat.busy,
            ..row("change", s::RIGHT_SIDEBAR_CHANGE_CWD_TITLE)
        });
    }
    if cwd.is_some() {
        paths.push(row("copy", s::FILE_MENU_COPY_PATH));
        if right_panel::is_local(ws) {
            let label = right_panel::files::menu::reveal_label();
            paths.push(row("reveal", label));
        }
        paths.push(row("tree", s::FILE_MENU_REVEAL_IN_SIDEBAR));
    }
    for (i, mut entry) in paths.into_iter().enumerate() {
        entry.separator_before = i == 0;
        entry.tip.clone_from(&tip);
        rows.push(entry);
    }
    ChipMenu {
        rows,
        ..ChipMenu::new(ChipMenuKind::Workspace)
    }
}

/// An action retained across a new menu or a reconnect must not set the
/// same-looking option on the new front chat. Keep the legacy ID when flat.
fn mode_row_id(ws: &Ws, mode: &str, cx: &Context<Ws>) -> Option<String> {
    let prefix = format!("{MODE_ID}{mode}");
    if !ws.live.splits.as_ref().is_some_and(|l| l.host.is_some()) {
        return Some(prefix);
    }
    let c = &cx.try_global::<Pcg>()?.0;
    let view = ws.front_chat()?;
    let tab = c.tabs.get(c.index_of(view)?)?;
    let binding = tab.binding;
    let generation = ws.live.connection_generation;
    let epoch = c.pane_connection_epoch(tab);
    Some(format!("{prefix}:{view}:{generation}:{epoch}:{binding}"))
}

fn approval_menu(ws: &Ws, cx: &Context<Ws>) -> ChipMenu {
    let menu = ChipMenu::new(ChipMenuKind::Approval);
    if gc::has_active_room(ws) {
        return ChipMenu {
            note: Some(s::SHELL_APPROVAL_MODE_PER_PROFILE_DESCRIPTION),
            ..menu
        };
    }
    let chat = chat(ws, cx);
    let mode = |id: &str, label, detail| ChipMenuRow {
        detail: Some(detail),
        checked: chat.online && chat.mode.is_some_and(|m| m.eq_ignore_ascii_case(id)),
        disabled: !chat.online,
        ..row(&mode_row_id(ws, id, cx).unwrap_or_default(), label)
    };
    ChipMenu {
        title: Some(s::SHELL_APPROVAL_MODE_TITLE),
        note: (!chat.online || chat.mode.is_none())
            .then_some(s::SHELL_APPROVAL_MODE_UNREAD_DESCRIPTION),
        rows: vec![
            mode(
                "manual",
                s::SHELL_APPROVAL_MODE_MANUAL,
                s::SHELL_APPROVAL_MODE_MANUAL_DESCRIPTION,
            ),
            mode(
                "smart",
                s::SHELL_APPROVAL_MODE_SMART,
                s::SHELL_APPROVAL_MODE_SMART_DESCRIPTION,
            ),
            mode(
                "off",
                s::SHELL_APPROVAL_MODE_OFF,
                s::SHELL_APPROVAL_MODE_OFF_DESCRIPTION,
            ),
        ],
        ..menu
    }
}

fn build(ws: &Ws, kind: ChipMenuKind, cx: &Context<Ws>) -> ChipMenu {
    match kind {
        ChipMenuKind::Workspace => workspace_menu(ws, cx),
        ChipMenuKind::Approval => approval_menu(ws, cx),
        ChipMenuKind::PromptCache => {
            let bar = &ws.shell.status_bar;
            let clock = |seconds: f64| {
                let ms = (seconds * 1000.) as i64;
                let (short, full) = wings_platform::local_time::clocks(ms)?;
                Some(if wings_platform::local_time::prefers_24_hour_clock() {
                    full
                } else {
                    short
                })
            };
            let until = cx
                .try_global::<Pcg>()
                .filter(|_| bar.cache_live)
                .and_then(|g| {
                    let view = shown_tab(ws, &g.0)?.view_id;
                    g.0.status_metrics_for(view).cache_warm_until
                });
            ChipMenu {
                cache_at: bar
                    .cache_miss
                    .as_ref()
                    .and_then(|m| clock(m.last.as_ref()?.at)),
                cache_until: until.and_then(clock),
                ..ChipMenu::new(kind)
            }
        }
        ChipMenuKind::Resources => ChipMenu {
            hardware: cx
                .try_global::<Pcg>()
                .and_then(|g| system_resources_poll::cached_hardware(&g.0)),
            ..ChipMenu::new(kind)
        },
    }
}

pub(crate) fn open(
    ws: &mut Ws,
    kind: ChipMenuKind,
    anchor: (f32, f32),
    window: &mut Window,
    cx: &mut Context<Ws>,
) {
    if kind == ChipMenuKind::PromptCache && ws.shell.status_bar.cache_miss.is_none() {
        return;
    }
    let menu = build(ws, kind, cx);
    crate::menu_gate::remember_dialog_opener(ws, Some(window), cx);
    ws.shell.show_chip_menu(menu, anchor);
    ws.restore_root_focus(Some(window), cx);
    cx.notify();
}

/// Closes the open menu and gives the keyboard back to the chip.
pub(crate) fn close(ws: &mut Ws, window: &mut Window, cx: &mut Context<Ws>) {
    ws.shell.close_chip_menu();
    crate::menu_gate::restore_focus_if_clear(ws, window, cx);
    cx.notify();
}

/// Keeps an open menu and the approval chip in step with what the server last said.
pub(crate) fn sync(ws: &mut Ws, cx: &Context<Ws>) {
    ws.shell.status_bar.approvals_per_agent = gc::has_active_room(ws);
    let Some(kind) = ws.shell.open_chip_menu().map(|menu| menu.kind) else {
        ws.shell.chip_menu = None;
        return;
    };
    if kind == ChipMenuKind::PromptCache && ws.shell.status_bar.cache_miss.is_none() {
        ws.shell.close_chip_menu();
        return;
    }
    let next = build(ws, kind, cx);
    if let Some(menu) = &mut ws.shell.chip_menu {
        menu.refresh(next);
    }
}

/// Handles the keys of an open menu.
pub(crate) fn handle_key(
    ws: &mut Ws,
    event: &KeyDownEvent,
    window: &mut Window,
    cx: &mut Context<Ws>,
) -> bool {
    if ws.shell.open_chip_menu().is_none() {
        return false;
    }
    let m = event.keystroke.modifiers;
    if m.control || m.platform || m.alt || m.function {
        return false;
    }
    let Some(menu) = &mut ws.shell.chip_menu else {
        return false;
    };
    let mut picked = None;
    match event.keystroke.key.as_str() {
        "down" if !m.shift => menu.step(true),
        "up" if !m.shift => menu.step(false),
        "home" if !m.shift => menu.jump(false),
        "end" if !m.shift => menu.jump(true),
        "right" if !m.shift => _ = menu.open_sub(),
        "left" if !m.shift => _ = menu.close_sub(),
        "enter" | "space" if !m.shift && event.is_held => {}
        "enter" | "space" if !m.shift => {
            picked = menu.chosen().map(ToOwned::to_owned);
            if picked.is_none() {
                menu.open_sub();
            }
        }
        "escape" if !m.shift && menu.close_sub() => {}
        "escape" if !m.shift => {
            close(ws, window, cx);
            return true;
        }
        "tab" => {
            close(ws, window, cx);
            return true;
        }
        _ => {
            if let Some(ch) = wings_ui::menu_nav::typeahead_char(
                &event.keystroke.key,
                event.keystroke.key_char.as_deref(),
                m,
            ) {
                menu.typeahead(ch);
            } else {
                return false;
            }
        }
    }
    if let Some(id) = picked {
        pick(ws, &id, window, cx);
    }
    cx.notify();
    true
}

/// Does what the chosen entry says.
pub(crate) fn pick(ws: &mut Ws, id: &str, window: &mut Window, cx: &mut Context<Ws>) {
    // Rows are rebuilt from the live state, so an entry that went away or was switched off while
    // the menu was open is not acted on.
    let usable = ws.shell.open_chip_menu().is_some_and(|menu| {
        let all = menu.rows.iter().flat_map(|r| r.children.iter().chain([r]));
        all.into_iter().any(|r| r.id == id && !r.disabled)
    });
    close(ws, window, cx);
    if !usable {
        return;
    }
    let cwd = ws.shell.status_bar.cwd.clone();
    if let Some(raw) = id.strip_prefix(MODE_ID) {
        let mode = raw.split_once(':').map_or(raw, |(mode, _)| mode);
        if mode_row_id(ws, mode, cx).as_deref() != Some(id) {
            return;
        }
        return set_mode(ws, mode, cx);
    }
    if let Some(project) = id.strip_prefix(PROJECT_ID) {
        return pick_project(ws, project, window, cx);
    }
    match (id, cwd) {
        ("home", cwd) => {
            if cwd.is_some() && !ws.shell.status_bar.cwd_is_home {
                ws.start_new_chat(window, cx);
            }
        }
        ("change", cwd) => crate::folder_picker::open(ws, cwd.as_deref(), window, cx),
        ("copy", Some(cwd)) => {
            cx.write_to_clipboard(ClipboardItem::new_string(cwd));
            ws.push_toast(s::FILE_MENU_PATH_COPIED, None, ToastTone::Success);
        }
        ("reveal", Some(cwd)) => {
            match crate::live_bridge_helpers::validate_host_open_path(&cwd, false) {
                Ok(path) if !real_web_view_denied() => cx.reveal_path(&path),
                Ok(_) => {}
                Err(_) => {
                    ws.push_toast(s::FILE_MENU_REVEAL_MISSING, Some(cwd), ToastTone::Warning);
                }
            }
        }
        ("tree", Some(_)) => right_panel::open(ws, Tool::Files, window, cx),
        _ => {}
    }
}

fn set_mode(ws: &mut Ws, mode: &str, cx: &mut Context<Ws>) {
    if !cx.has_global::<Pcg>() {
        return;
    }
    let view = chat(ws, cx).view;
    cx.update_global::<Pcg, _>(|g, _| g.0.set_approval_mode_for(view, mode));
}

fn pick_project(ws: &mut Ws, id: &str, window: &mut Window, cx: &mut Context<Ws>) {
    let found = projects(ws).into_iter().find(|p| p.0 == id);
    let Some(path) = found.map(|p| p.2.to_owned()) else {
        return;
    };
    let same = |cwd: &str| is_inside(&path, cwd) && is_inside(cwd, &path);
    if ws.shell.status_bar.cwd.as_deref().is_some_and(same) {
        return;
    }
    move_chat(ws, &path, window, cx);
}

/// Points the shown chat at `path`: a running chat through the server, an unsent one directly.
pub(crate) fn move_chat(ws: &mut Ws, path: &str, window: &mut Window, cx: &mut Context<Ws>) {
    let Some(view) = chat(ws, cx).view else {
        return;
    };
    let drafted = cx.update_global::<Pcg, _>(|g, _| {
        let gateway = g.0.gateway_url().map(ToOwned::to_owned)?;
        let index = g.0.index_of(view)?;
        let tab = &mut g.0.tabs[index];
        if !tab.chat.id.is_empty() || !tab.chat.stored.is_empty() {
            return None;
        }
        tab.draft_directory = Some(ProjectDirectory {
            gateway,
            profile: norm_profile(&tab.profile).to_owned(),
            path: path.to_owned(),
        });
        Some(())
    });
    if drafted.is_some() {
        ws.sync_live_after(window, cx);
    } else {
        ws.change_session_cwd(view, path, window, cx);
    }
    cx.notify();
}

#[cfg(test)]
#[path = "status_menu_tests.rs"]
mod tests;
