//! What the command palette lists and what its rows do (`app/command-palette/index.tsx`).
//!
//! Rows are built when the palette opens, from what is already loaded. Rows that need the server
//! are asked for once something is typed, or when their page opens.

use gpui::{BorrowAppContext, Context, Window};
use wings_i18n::generated::strings as s;
use wings_i18n::palette as text;
use wings_protocol::core::slash_exec::YoloTarget;
use wings_protocol::http_proxy::HttpProxyClient;
use wings_shell::command_rank::rank_commands;
use wings_shell::model::{CommandItem, NavDestination, PalettePage, ShellAction};
use wings_sidebar::model::{
    ProfileMenuAction, ProfileMenuKind, ProjectAction, ProjectTarget, SessionMenuOwner,
    SidebarAction,
};
use wings_ui::ThemeMode;

use crate::globals::ProtocolClientGlobal;
use crate::workspace::WingsWorkspace;
use crate::{interface_mode, keymap_run};

mod input;
mod remote;
pub(crate) mod rows;
mod themes;
mod typed;

type Ws = WingsWorkspace;
type Cx<'a> = Context<'a, Ws>;

/// Starts the id of every row this module runs.
const PREFIX: &str = "palette:";

/// What the palette remembers between two of its events.
#[derive(Default)]
pub(crate) struct PaletteState {
    preview: themes::Preview,
    remote: remote::Remote,
    input: Option<input::PaletteInput>,
    yolo: Option<(u64, YoloTarget)>,
    yolo_updates: Option<gpui::Subscription>,
}

impl PaletteState {
    /// Returns the palette's search input once created.
    pub(crate) fn input(&self) -> Option<gpui::Entity<wings_composer::ComposerInput>> {
        self.input.as_ref().map(input::PaletteInput::entity)
    }
}

/// What one of this module's rows does. The text form is the row's id.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Row {
    /// Runs the shortcut action of that name.
    Action(&'static str),
    /// Opens a page at a route.
    Route(String),
    Project(ProjectTarget),
    ExportAgent,
    InterfaceMode,
    LayoutEditor,
    ResetLayout,
    StatusBar,
    AgentRail,
    Tabs,
    Sidebar,
    Yolo,
    RestartHermes,
    /// Starts a chat in this checkout.
    Branch(String),
    Chats,
    NewAgent,
    OpenScreen,
    /// Reads the open chat again.
    ReloadChat,
    /// Checks the chat list again.
    ReloadList,
    /// Adds a typed folder path as a project.
    Folder(String),
    ReloadPlugins,
    Theme(String),
    Mode(ThemeModePick),
    /// Opens another list of the palette.
    Page(PalettePage),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ThemeModePick {
    Light,
    Dark,
    System,
}

impl ThemeModePick {
    const ALL: [Self; 3] = [Self::Light, Self::Dark, Self::System];

    const fn fixed(self) -> Option<ThemeMode> {
        match self {
            Self::Light => Some(ThemeMode::Light),
            Self::Dark => Some(ThemeMode::Dark),
            Self::System => None,
        }
    }
}

/// Lists the rows for the current state. Rows owned by plugins and found chats stay.
pub(crate) fn rebuild(ws: &mut Ws, cx: &mut Cx<'_>) {
    ws.palette.yolo = displayed_yolo(ws, cx);
    let listed = rows::build(ws, cx);
    let old = std::mem::take(&mut ws.shell.commands);
    let kept: Vec<CommandItem> = old.into_iter().filter(rows::is_foreign).collect();
    ws.shell.commands = rows::merge(listed, kept);
    typed::sync(ws);
}

/// Lists the rows again without moving the highlight off the row it is on.
fn rebuild_in_place(ws: &mut Ws, cx: &mut Cx<'_>) {
    // The first row stays first: nobody moved to it.
    let held = highlighted(ws).filter(|_| ws.shell.command_selected_index > 0);
    rebuild(ws, cx);
    let sh = &mut ws.shell;
    let shown = rank_commands(&sh.commands, &sh.command_query, sh.command_page);
    if let Some(at) = held.and_then(|id| shown.iter().position(|c| c.id == id)) {
        sh.command_selected_index = at;
    }
    cx.notify();
}

fn highlighted(ws: &Ws) -> Option<String> {
    let sh = &ws.shell;
    let shown = rank_commands(&sh.commands, &sh.command_query, sh.command_page);
    let at = sh.command_selected_index.min(shown.len().saturating_sub(1));
    shown.get(at).map(|item| item.id.clone())
}

/// Lists what only this search has, and asks the server for lists that show in a search.
fn search_changed(ws: &mut Ws, cx: &mut Cx<'_>) {
    typed::sync(ws);
    remote::want(ws, cx);
}

/// The palette opened.
pub(crate) fn opened(ws: &mut Ws, window: &mut Window, cx: &mut Cx<'_>) {
    ws.shell.command_mod_held = window.modifiers().secondary(cx);
    rebuild(ws, cx);
    // An idle chat may redraw only its cached pane, not the surrounding palette.
    if cx.has_global::<ProtocolClientGlobal>() {
        ws.palette.yolo_updates = Some(cx.observe_global::<ProtocolClientGlobal>(|ws, cx| {
            if ws.shell.command_palette_open && refresh_yolo(ws, cx) {
                cx.notify();
            }
        }));
    }
    input::opened(ws, window, cx);
}

/// The palette is closing: a theme that was only looked at goes away again.
pub(crate) fn closed(ws: &mut Ws, cx: &mut Cx<'_>) {
    ws.palette.yolo_updates = None;
    ws.palette.yolo = None;
    themes::end_preview(ws, cx);
    input::closed(ws, cx);
}

/// Keeps the palette search input aligned with `command_query` and `command_page`.
pub(crate) fn sync_input(ws: &mut Ws, cx: &mut Cx<'_>) {
    input::sync(ws, cx);
}

/// Attaches the palette search input to `frame` when the palette is open.
pub(crate) fn attach_input(
    ws: &mut Ws,
    frame: wings_shell::frame::ShellFrame,
    cx: &mut Cx<'_>,
) -> wings_shell::frame::ShellFrame {
    if ws.shell.command_palette_open {
        refresh_yolo(ws, cx);
    }
    input::attach(ws, frame)
}

/// Steps back from a nested palette page on plain `Backspace` when the search field is empty.
pub(crate) fn try_step_back(
    ws: &mut Ws,
    ev: &gpui::KeyDownEvent,
    window: &mut Window,
    cx: &mut Cx<'_>,
) -> bool {
    input::try_step_back(ws, ev, window, cx)
}

/// Follows the highlighted row, whose theme shows while it is highlighted.
pub(crate) fn follow_highlight(ws: &mut Ws, cx: &mut Cx<'_>) {
    if !ws.shell.command_palette_open {
        return;
    }
    match highlighted(ws).as_deref().and_then(parse) {
        Some(Row::Theme(name)) => themes::preview(ws, Some(&name), None, cx),
        Some(Row::Mode(mode)) => themes::preview(ws, None, Some(mode), cx),
        _ => themes::end_preview(ws, cx),
    }
}

/// Cmd or Ctrl went down or up while the palette is open.
pub(crate) fn follow_modifiers(ws: &mut Ws, held: bool, cx: &mut Cx<'_>) {
    if ws.shell.command_palette_open && ws.shell.command_mod_held != held {
        ws.shell.command_mod_held = held;
        cx.notify();
    }
}

/// Handles a key press while the palette is open (`CommandInput` `onKeyDown`).
pub(crate) fn key(ws: &mut Ws, ks: &gpui::Keystroke, window: &mut Window, cx: &mut Cx<'_>) {
    if input::is_composing(ws, window, cx) {
        return;
    }
    let input_focused = input::is_focused(ws, window, cx);
    let (m, name) = (ks.modifiers, ks.key.as_str());
    let no_mod = !m.platform && !m.control && !m.alt && !m.function;
    let plain = no_mod && !m.shift;
    let combo = crate::keymap::combo_from_keystroke(ks, cfg!(target_os = "macos"));
    let toggles = combo.is_some_and(|combo| {
        crate::keymap_glue::with_keymap(cx, |map| map.combos("nav.commandPalette")).contains(&combo)
    });
    let sh = &mut ws.shell;
    let empty_back = name == "backspace" && no_mod && sh.command_query.is_empty();
    let steps_back = sh.command_page.is_some() && ((name == "escape" && plain) || empty_back);
    if steps_back {
        cx.stop_propagation();
        ws.handle_shell_action(ShellAction::CommandPaletteBack, window, cx);
        return;
    }
    if toggles || (name == "escape" && plain) {
        cx.stop_propagation();
        return ws.close_command_palette(true, Some(window), cx);
    }
    let shown = rank_commands(&sh.commands, &sh.command_query, sh.command_page);
    let len = shown.len();
    let at = sh.command_selected_index.min(len.saturating_sub(1));
    match name {
        // Held modifiers change what a row does, so Enter works with them.
        "enter" => {
            cx.stop_propagation();
            let chosen = shown.get(at).map(|c| (c.id.clone(), c.enabled));
            if let Some((id, true)) = chosen {
                ws.handle_shell_action(ShellAction::RunCommand(id), window, cx);
            }
            return;
        }
        "down" if plain && len > 0 => {
            cx.stop_propagation();
            sh.command_selected_index = (at + 1) % len;
        }
        "up" if plain && len > 0 => {
            cx.stop_propagation();
            sh.command_selected_index = (at + len - 1) % len;
        }
        "backspace" if no_mod && !input_focused => {
            sh.command_query.pop();
            sh.command_selected_index = 0;
            search_changed(ws, cx);
        }
        _ if no_mod && !input_focused => {
            let space = (name == "space").then_some(" ");
            let typed = ks.key_char.as_deref().or(space).unwrap_or_default();
            if typed.is_empty() || typed.chars().all(char::is_control) {
                return;
            }
            sh.command_query.push_str(typed);
            sh.command_selected_index = 0;
            search_changed(ws, cx);
        }
        _ => return,
    }
    follow_highlight(ws, cx);
    cx.notify();
}

/// Runs a row that is not simply "close, then act". Returns `false` when the caller should.
pub(crate) fn choose(ws: &mut Ws, id: &str, window: &mut Window, cx: &mut Cx<'_>) -> bool {
    if !ws.shell.command_palette_open {
        return false;
    }
    let Some(row) = parse(id) else { return false };
    if let Row::Page(page) = row {
        ws.shell.open_palette_page(Some(page));
        input::sync(ws, cx);
        follow_highlight(ws, cx);
        cx.notify();
        return true;
    }
    let stays = ws.shell.commands.iter().any(|c| c.id == id && c.keep_open);
    if stays {
        run_row(ws, row, window, cx);
        rebuild(ws, cx);
        cx.notify();
    }
    stays
}

/// Runs one of this module's rows by id. `false` when it is another module's.
pub(crate) fn run(ws: &mut Ws, id: &str, window: &mut Window, cx: &mut Cx<'_>) -> bool {
    let Some(row) = parse(id) else { return false };
    run_row(ws, row, window, cx);
    true
}

fn run_row(ws: &mut Ws, row: Row, window: &mut Window, cx: &mut Cx<'_>) {
    match row {
        // A keep-open row is an explicit command, not a keystroke through
        // a popup. Leave the search field in charge of the next key.
        Row::Action("view.showTerminal") if ws.shell.command_palette_open => {
            let focus = window.focused(cx);
            crate::keymap_hooks::toggle_terminal(ws, window, cx);
            if let Some(focus) = focus {
                window.focus(&focus, cx);
            }
        }
        Row::Action(id) => keymap_run::run_menu(ws, id, window, cx),
        Row::Route(route) => open_route(ws, &route, window, cx),
        Row::Project(target) => {
            let open = SidebarAction::Project(ProjectAction::NewChat(target));
            ws.handle_sidebar_action(open, window, cx);
        }
        Row::ExportAgent => run_agent(ws, ProfileMenuKind::ExportAgent, window, cx),
        Row::InterfaceMode => interface_mode::toggle(ws, cx),
        Row::LayoutEditor => {
            let _ = crate::layout_editor::toggle(ws, window, cx);
        }
        Row::ResetLayout => crate::layout_editor::reset_layout(ws, window, cx),
        Row::StatusBar => ws.handle_shell_action(ShellAction::ToggleStatusBar, window, cx),
        Row::AgentRail => ws.handle_shell_action(ShellAction::ToggleRail, window, cx),
        Row::Tabs => ws.handle_shell_action(ShellAction::ToggleTabBar, window, cx),
        Row::Sidebar => ws.toggle_sidebar(cx),
        Row::Yolo => toggle_yolo(ws, cx),
        Row::NewAgent => ws.handle_sidebar_action(SidebarAction::NewAgent, window, cx),
        Row::OpenScreen => run_agent(ws, ProfileMenuKind::OpenScreen, window, cx),
        Row::ReloadChat => {
            if crate::workspace_mutations::group_chat_glue::reload(ws, cx) {
                return;
            }
            if let Some(id) = ws.workspace.active_session_id.clone() {
                let owner = SessionMenuOwner {
                    profile: Some(ws.workspace.active_profile.clone()),
                    connection_id: None,
                };
                let act = SidebarAction::ReloadSessionOwned(id, owner);
                ws.handle_sidebar_action(act, window, cx);
            }
        }
        Row::ReloadList => {
            if let Some(http) = crate::live_client::sync::rest_client(ws) {
                reload_list(ws, &http, window, cx);
            }
        }
        Row::RestartHermes => crate::machine_menu::ask_restart(ws, window, cx),
        Row::Branch(path) => crate::status_card::git::open_checkout(ws, path, window, cx),
        Row::Chats => ws.navigate_to(NavDestination::Chats, std::time::Instant::now(), window, cx),
        Row::Folder(path) => {
            crate::workspace_keys_extra::open_folder_at(ws, path.into(), window, cx);
        }
        Row::ReloadPlugins => crate::plugin_host::review_soon(cx),
        Row::Theme(name) => themes::pick(ws, Some(&name), None, cx),
        Row::Mode(mode) => themes::pick(ws, None, Some(mode), cx),
        Row::Page(page) => ws.shell.open_palette_page(Some(page)),
    }
}

/// Runs a command of the open agent's own menu.
fn run_agent(ws: &mut Ws, kind: ProfileMenuKind, window: &mut Window, cx: &mut Cx<'_>) {
    let action = ProfileMenuAction {
        connection_id: None,
        profile: None,
        kind,
    };
    ws.handle_sidebar_action(SidebarAction::ProfileMenu(action), window, cx);
}

/// Checks the open agent's chat list, which costs the gateway almost nothing when nothing changed.
fn reload_list(ws: &mut Ws, http: &HttpProxyClient, window: &mut Window, cx: &mut Cx<'_>) {
    use crate::live_client::sync::rest::refresh_session_meta_and_sync_list as refresh;
    let agent = ws.workspace.active_profile.clone();
    refresh(ws, http, &agent, window, cx);
}

fn displayed_yolo(ws: &Ws, cx: &Cx<'_>) -> Option<(u64, YoloTarget)> {
    let generation = ws.live.connection_generation;
    if !ws.is_live_online(cx)
        || crate::workspace_mutations::group_chat_glue::has_active_room(ws)
        || ws
            .live_draft
            .as_ref()
            .is_some_and(|(g, _, _)| *g != generation)
    {
        return None;
    }
    let view = crate::workspace::draft_store::displayed_view_id(ws)?;
    let client = &cx.try_global::<ProtocolClientGlobal>()?.0;
    Some((generation, client.yolo_target(view)?))
}

// A receipt or session.info can arrive while the palette stays open. Update just this row,
// without rebuilding search results, asking for data, moving focus or changing the highlight.
fn refresh_yolo(ws: &mut Ws, cx: &Cx<'_>) -> bool {
    let now = displayed_yolo(ws, cx);
    if ws.palette.yolo != now {
        ws.palette.yolo = now;
        let id = Row::Yolo.id();
        if let Some(row) = ws.shell.commands.iter_mut().find(|item| item.id == id) {
            rows::show_yolo(row, &ws.palette);
            return true;
        }
    }
    false
}

fn toggle_yolo(ws: &Ws, cx: &mut Cx<'_>) {
    let Some(now) = displayed_yolo(ws, cx) else {
        return;
    };
    if ws.shell.command_palette_open && ws.palette.yolo.as_ref() == Some(&now) {
        cx.update_global::<ProtocolClientGlobal, _>(|g, _| g.0.toggle_palette_yolo(now.1));
    }
}

pub(crate) fn open_route(ws: &mut Ws, route: &str, window: &mut Window, cx: &mut Cx<'_>) {
    let page = route.split('?').next().unwrap_or(route);
    let dest = match page {
        "/capabilities" => NavDestination::Market,
        "/connections" | "/messaging" => NavDestination::Connections,
        "/agents" => NavDestination::Agents,
        _ => NavDestination::Settings,
    };
    // The page reports its own failure.
    let _ = ws.open_dest_route(dest, route, window, cx);
}

const PAGE_IDS: [(&str, PalettePage); 3] = [
    ("theme", PalettePage::Theme),
    ("color-mode", PalettePage::ColorMode),
    ("settings", PalettePage::Settings),
];

/// The shortcut actions rows run.
const ACTIONS: [&str; 12] = [
    "session.new",
    "session.newWindow",
    "nav.settings",
    "nav.capabilities",
    "nav.artifacts",
    "nav.cron",
    "nav.profiles",
    "nav.agents",
    "workspace.openFolder",
    "view.showBrowser",
    "view.showTerminal",
    "keybinds.openPanel",
];

impl Row {
    fn id(&self) -> String {
        let body = match self {
            Self::Action(id) => format!("action:{id}"),
            Self::Route(route) => format!("go:{route}"),
            Self::Project(target) => {
                let owner = target.owner.as_ref();
                let machine = owner.and_then(|o| o.connection_id.as_deref());
                let agent = owner.map_or("", |o| o.profile.as_str());
                let (machine, id) = (machine.unwrap_or_default(), &target.id);
                format!("project:{machine}\x1f{agent}\x1f{id}")
            }
            Self::ExportAgent => "export-agent".to_owned(),
            Self::InterfaceMode => "interface-mode".to_owned(),
            Self::LayoutEditor => "layout-editor".to_owned(),
            Self::ResetLayout => "reset-layout".to_owned(),
            Self::StatusBar => "status-bar".to_owned(),
            Self::AgentRail => "agent-rail".to_owned(),
            Self::Tabs => "tabs".to_owned(),
            Self::Sidebar => "sidebar".to_owned(),
            Self::Yolo => "yolo".to_owned(),
            Self::RestartHermes => "restart".to_owned(),
            Self::NewAgent => "new-agent".to_owned(),
            Self::OpenScreen => "open-screen".to_owned(),
            Self::ReloadChat => "reload-chat".to_owned(),
            Self::ReloadList => "reload-list".to_owned(),
            Self::Branch(path) => format!("branch:{path}"),
            Self::Chats => "chats".to_owned(),
            Self::Folder(path) => format!("folder:{path}"),
            Self::ReloadPlugins => "reload-plugins".to_owned(),
            Self::Theme(name) => format!("theme:{name}"),
            Self::Mode(ThemeModePick::Light) => "mode:light".to_owned(),
            Self::Mode(ThemeModePick::Dark) => "mode:dark".to_owned(),
            Self::Mode(ThemeModePick::System) => "mode:system".to_owned(),
            Self::Page(page) => {
                let name = PAGE_IDS.iter().find(|(_, p)| p == page);
                format!("page:{}", name.map_or("", |(name, _)| name))
            }
        };
        format!("{PREFIX}{body}")
    }
}

/// Reads a row back from its id. Rows listed on two pages carry a `#page` ending.
fn parse(id: &str) -> Option<Row> {
    let body = id.strip_prefix(PREFIX)?;
    let body = body.split_once(ON_PAGE).map_or(body, |(body, _)| body);
    let (kind, rest) = body.split_once(':').unwrap_or((body, ""));
    Some(match kind {
        "action" => Row::Action(ACTIONS.into_iter().find(|a| *a == rest)?),
        "go" => Row::Route(rest.to_owned()),
        "project" => {
            let mut parts = rest.splitn(3, '\x1f');
            let (machine, agent, id) = (parts.next()?, parts.next()?, parts.next()?);
            let owner = wings_sidebar::model::ProjectOwner {
                connection_id: (!machine.is_empty()).then(|| machine.to_owned()),
                profile: agent.to_owned(),
            };
            Row::Project(ProjectTarget {
                owner: (!agent.is_empty()).then_some(owner),
                id: id.to_owned(),
            })
        }
        "export-agent" => Row::ExportAgent,
        "interface-mode" => Row::InterfaceMode,
        "layout-editor" => Row::LayoutEditor,
        "reset-layout" => Row::ResetLayout,
        "status-bar" => Row::StatusBar,
        "agent-rail" => Row::AgentRail,
        "tabs" => Row::Tabs,
        "sidebar" => Row::Sidebar,
        "yolo" => Row::Yolo,
        "restart" => Row::RestartHermes,
        "new-agent" => Row::NewAgent,
        "open-screen" => Row::OpenScreen,
        "reload-chat" => Row::ReloadChat,
        "reload-list" => Row::ReloadList,
        "branch" => Row::Branch(rest.to_owned()),
        "chats" => Row::Chats,
        "folder" => Row::Folder(rest.to_owned()),
        "reload-plugins" => Row::ReloadPlugins,
        "theme" => Row::Theme(rest.to_owned()),
        "mode" => Row::Mode(match rest {
            "light" => ThemeModePick::Light,
            "dark" => ThemeModePick::Dark,
            "system" => ThemeModePick::System,
            _ => return None,
        }),
        "page" => Row::Page(PAGE_IDS.iter().find(|(name, _)| *name == rest)?.1),
        _ => return None,
    })
}

const ON_PAGE: &str = "#on-";

const fn mode_label(mode: ThemeModePick) -> &'static str {
    match mode {
        ThemeModePick::Light => s::SETTINGS_MODE_OPTIONS_LIGHT_LABEL,
        ThemeModePick::Dark => s::SETTINGS_MODE_OPTIONS_DARK_LABEL,
        ThemeModePick::System => s::SETTINGS_MODE_OPTIONS_SYSTEM_LABEL,
    }
}

#[cfg(test)]
mod effect_tests;
#[cfg(test)]
mod search_fields_tests;
#[cfg(test)]
mod stub_server;
#[cfg(test)]
#[path = "tests.rs"]
mod tests;
