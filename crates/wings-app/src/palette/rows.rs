//! The rows, in Desktop's order: where you are going, what you can do, what you can configure,
//! then the long lists that wait for typing.

use gpui::App;
use wings_i18n::{SettingsKind, SettingsRow, settings_catalog};
use wings_icons::generated::Icon;
use wings_shell::model::CHAT_COMMAND_PREFIX;

use super::*;
use crate::workspace_mutations::group_chat_dialog::format_i18n_1;
use crate::workspace_mutations::norm_profile;

/// Ends the id of a row made from the typed text.
pub(super) const ON_TYPED: &str = "#on-typed";

/// A row under `group`, found by `keywords` too.
pub(super) fn row(
    group: &str,
    what: &Row,
    label: impl Into<String>,
    icon: Icon,
    keywords: &[&str],
) -> CommandItem {
    let mut item = CommandItem::new(what.id(), label);
    item.category = Some(group.to_owned());
    item.icon = Some(icon);
    item.keywords = keywords.iter().map(|k| (*k).to_owned()).collect();
    if let Row::Action(id) = what {
        item.action = Some(id);
    }
    item
}

/// Whether another module lists this row and keeps it up to date.
pub(super) fn is_foreign(item: &CommandItem) -> bool {
    item.id.starts_with(CHAT_COMMAND_PREFIX)
        || item
            .id
            .starts_with(crate::plugin_host::contrib::COMMAND_PREFIX)
}

/// Puts plugin commands after the commands, and found chats before the settings fields.
pub(super) fn merge(rows: Vec<CommandItem>, kept: Vec<CommandItem>) -> Vec<CommandItem> {
    let is_chat = |c: &CommandItem| c.id.starts_with(CHAT_COMMAND_PREFIX);
    let (chats, plugins): (Vec<_>, Vec<_>) = kept.into_iter().partition(is_chat);
    let mut out = Vec::with_capacity(rows.len() + chats.len() + plugins.len());
    let (mut chats, mut plugins) = (Some(chats), Some(plugins));
    for item in rows {
        let group = item.category.as_deref();
        if group == Some(s::COMMAND_CENTER_COMMAND_CENTER) {
            out.extend(plugins.take().into_iter().flatten());
        }
        if group == Some(s::COMMAND_CENTER_SETTINGS_FIELDS) {
            out.extend(chats.take().into_iter().flatten());
        }
        out.push(item);
    }
    out.extend(plugins.into_iter().flatten());
    out.extend(chats.into_iter().flatten());
    out
}

pub(super) fn build(ws: &Ws, cx: &Cx<'_>) -> Vec<CommandItem> {
    let mut out = go_to();
    projects(ws, cx, &mut out);
    commands(ws, cx, &mut out);
    command_center(ws, cx, &mut out);
    appearance(&mut out);
    settings(&mut out, None);
    capabilities(ws, &mut out);
    themes::rows(ws, cx, None, &mut out);
    settings_fields(ws, &mut out, None);
    plugins(cx, &mut out);
    remote::rows(ws, None, &mut out);
    own_extras(ws, &mut out);
    branches(ws, &mut out);
    themes::rows(ws, cx, Some(PalettePage::Theme), &mut out);
    themes::rows(ws, cx, Some(PalettePage::ColorMode), &mut out);
    settings(&mut out, Some(PalettePage::Settings));
    settings_fields(ws, &mut out, Some(PalettePage::Settings));
    remote::rows(ws, Some(PalettePage::Settings), &mut out);
    out
}

/// `connectionsSearchTerms`, the redesign's words.
const CONNECTOR_WORDS: &[&str] = &[
    "connectors",
    "connections",
    "apps",
    "mcp",
    "servers",
    "tools",
    "capabilities",
    "messaging",
    "model context protocol",
];

fn go_to() -> Vec<CommandItem> {
    const G: &str = s::COMMAND_CENTER_GO_TO;
    let action =
        |id, label: &str, icon, words: &[&str]| row(G, &Row::Action(id), label, icon, words);
    let page = |route: &str, label: &str, icon, words: &[&str]| {
        row(G, &Row::Route(route.to_owned()), label, icon, words)
    };
    let market = [
        "skills",
        "plugins",
        "tools",
        "capabilities",
        "hermes market",
        "market",
    ];
    let graph = [
        "star map",
        "memory",
        "memories",
        "skills",
        "graph",
        "learning",
        "constellation",
    ];
    let window = ["window", "instance", "open", "new"];
    let title = s::REDESIGN_CONNECTIONS_PAGE_TITLE;
    let mut connections = page("/connections", title, Icon::Plug, CONNECTOR_WORDS);
    connections.action = Some("nav.connections");
    let title = s::COMMAND_CENTER_NAV_MESSAGING_TITLE;
    let mut messaging = page("/messaging", title, Icon::Comment, &[]);
    messaging.action = Some("nav.messaging");
    let new_chat = s::COMMAND_CENTER_NAV_NEW_CHAT_TITLE;
    let new_window = s::KEYBINDS_ACTIONS_SESSION_NEW_WINDOW;
    let settings = s::COMMAND_CENTER_NAV_SETTINGS_TITLE;
    let library = s::SIMPLIFIED_AGENTS_LIBRARY;
    vec![
        action("session.new", new_chat, Icon::Plus, &["chat", "create"]),
        action("session.newWindow", new_window, Icon::WindowFrame, &window),
        action("nav.settings", settings, Icon::SettingsAgent, &[]),
        connections,
        action(
            "nav.capabilities",
            text::HERMES_MARKET,
            Icon::Tools,
            &market,
        ),
        messaging,
        action("nav.artifacts", library, Icon::Package, &["artifacts"]),
        action(
            "nav.cron",
            s::CRON_TITLE,
            Icon::Clock,
            &["schedule", "jobs"],
        ),
        action("nav.profiles", s::PROFILES_TITLE, Icon::Users, &[]),
        action("nav.agents", s::AGENTS_TITLE, Icon::Cpu, &[]),
        page("/starmap", s::STARMAP_TITLE, Icon::Algorithm, &graph),
    ]
}

fn projects(ws: &Ws, cx: &Cx<'_>, out: &mut Vec<CommandItem>) {
    const G: &str = s::COMMAND_CENTER_PROJECTS;
    if ws.is_live_online(cx) {
        let words = [
            "open",
            "folder",
            "directory",
            "project",
            "add",
            "import",
            "workspace",
        ];
        let open = Row::Action("workspace.openFolder");
        let label = s::COMMAND_CENTER_OPEN_FOLDER;
        out.push(row(G, &open, label, Icon::Folder, &words));
    }
    let held = if cfg!(target_os = "macos") {
        "Cmd"
    } else {
        "Ctrl"
    };
    for project in &ws.workspace.sidebar.projects {
        let what = Row::Project(ProjectTarget {
            owner: project.owner.clone(),
            id: project.id.clone(),
        });
        let words = ["project", "workspace", "go to"];
        let mut item = row(G, &what, project.name.clone(), Icon::Library, &words);
        item.keywords.extend(project.path.clone());
        item.shortcut = vec![held.to_owned(), "Enter".to_owned()];
        item.mod_label = Some(format_i18n_1(
            "commandCenter.newSessionInProject",
            "project",
            &project.name,
            &project.name,
        ));
        out.push(item);
    }
}

/// A command that turns something on or off, says which, and leaves the palette open.
fn toggle(
    what: &Row,
    label: &str,
    icon: Icon,
    action: Option<&'static str>,
    on: bool,
    words: &[&str],
) -> CommandItem {
    let mut item = row(s::COMMAND_CENTER_COMMANDS, what, label, icon, words);
    let more = ["on", "off", "enable", "disable"];
    item.keywords.extend(more.map(str::to_owned));
    item.action = action;
    item.detail = Some(if on { text::ON } else { text::OFF }.to_owned());
    (item.detail_is_state, item.keep_open) = (true, true);
    item
}

pub(super) fn show_yolo(row: &mut CommandItem, palette: &PaletteState) {
    row.enabled = palette.yolo.is_some();
    row.detail = palette
        .yolo
        .as_ref()
        .map(|(_, target)| if target.active() { text::ON } else { text::OFF }.to_owned());
}

fn interface_mode_row(cx: &App) -> CommandItem {
    let simple = interface_mode::is_simple(cx);
    let (label, now) = if simple {
        (
            s::INTERFACE_MODE_ACTIONS_SWITCH_TO_ADVANCED,
            s::INTERFACE_MODE_ACTIONS_CURRENTLY_SIMPLE,
        )
    } else {
        (
            s::INTERFACE_MODE_ACTIONS_SWITCH_TO_SIMPLE,
            s::INTERFACE_MODE_ACTIONS_CURRENTLY_ADVANCED,
        )
    };
    let words = [
        "turn on simple mode",
        "turn off simple mode",
        "switch to advanced mode",
        "switch to simple mode",
        "developer",
        "engineer",
        "tabs",
        "panels",
        "layout",
        "interface mode",
        "focus",
        "minimal",
    ];
    let action = Some("view.toggleSimpleMode");
    let icon = Icon::SlidersHorizontal;
    let mut item = toggle(&Row::InterfaceMode, label, icon, action, simple, &words);
    item.detail = Some(now.to_owned());
    item
}

fn commands(ws: &Ws, cx: &Cx<'_>, out: &mut Vec<CommandItem>) {
    const G: &str = s::COMMAND_CENTER_COMMANDS;
    let (sh, online) = (&ws.shell, ws.is_live_online(cx));
    out.push(interface_mode_row(cx));
    let mut layout_edit = toggle(
        &Row::LayoutEditor,
        text::TOGGLE_LAYOUT_EDITOR,
        Icon::Layout,
        Some("layout.editMode"),
        crate::layout_editor::is_open(ws),
        &["layout", "zones", "panes", "edit", "rearrange", "presets"],
    );
    layout_edit.keep_open = false;
    out.push(layout_edit);
    out.push(row(
        s::COMMAND_CENTER_COMMANDS,
        &Row::ResetLayout,
        text::RESET_LAYOUT,
        Icon::Layout,
        &["layout", "reset", "default", "panes", "restore"],
    ));
    out.push(row(
        G,
        &Row::Route("/design-system".to_owned()),
        s::REDESIGN_DESIGN_SYSTEM_TITLE,
        Icon::Layout,
        &[
            "tokens",
            "components",
            "primitives",
            "style guide",
            "colours",
            "colors",
            "type",
        ],
    ));
    let words = ["plugins", "reload", "refresh", "desktop"];
    let label = text::RELOAD_PLUGINS;
    out.push(row(G, &Row::ReloadPlugins, label, Icon::Skills, &words));
    out.push(toggle(
        &Row::StatusBar,
        s::KEYBINDS_ACTIONS_VIEW_TOGGLE_STATUSBAR,
        Icon::Dock,
        Some("view.toggleStatusbar"),
        sh.status_bar_open,
        &["statusbar", "bottom bar", "hide", "show", "chrome"],
    ));
    let mut rail = toggle(
        &Row::AgentRail,
        s::KEYBINDS_ACTIONS_VIEW_TOGGLE_PROFILE_RAIL,
        Icon::Users,
        Some("view.toggleProfileRail"),
        !sh.rail_collapsed,
        &["profile rail", "profile bar", "profile strip", "profiles"],
    );
    // Desktop offers this one only in its classic look.
    rail.typed_only = true;
    out.push(rail);
    out.push(toggle(
        &Row::Tabs,
        s::KEYBINDS_ACTIONS_VIEW_TOGGLE_TAB_STRIP,
        Icon::Layout,
        Some("view.toggleTabStrip"),
        sh.show_tab_bar,
        &["tab strip", "tab bar", "header", "zone", "hide", "show"],
    ));
    let keys = Row::Action("keybinds.openPanel");
    let words = ["keybinds", "hotkeys"];
    out.push(row(
        G,
        &keys,
        text::KEYBOARD_SHORTCUTS,
        Icon::Skills,
        &words,
    ));
    if online {
        let words = ["profile", "share", "bundle", "theme", "settings", "backup"];
        let label = s::PROFILES_EXPORT_PROFILE;
        out.push(row(G, &Row::ExportAgent, label, Icon::Upload, &words));
    }
    if online {
        let words = ["bot", "agent", "profile", "teammate", "create"];
        out.push(row(
            G,
            &Row::NewAgent,
            text::NEW_AGENT,
            Icon::Skills,
            &words,
        ));
    }
    if sh.active_nav.is_native() && !ws.show_connect() {
        let shown = crate::keymap_hooks::terminal_visible(ws);
        let what = Row::Action("view.showTerminal");
        let words = ["terminal", "shell", "console", "pty"];
        let icon = Icon::Terminal;
        let action = Some("view.showTerminal");
        let label = text::TOGGLE_TERMINAL;
        out.push(toggle(&what, label, icon, action, shown, &words));
    }
    out.push(toggle(
        &Row::Sidebar,
        text::TOGGLE_CHATS,
        Icon::Layout,
        None,
        sh.shows(wings_shell::narrow::Side::Left),
        &["chats", "tab", "pane", "sidebar", "show", "hide"],
    ));
    if online {
        let mut yolo = toggle(
            &Row::Yolo,
            text::TOGGLE_YOLO,
            Icon::Skills,
            None,
            false,
            &["approvals", "auto-approve", "bypass", "dangerous"],
        );
        show_yolo(&mut yolo, &ws.palette);
        out.push(yolo);
        let agent = norm_profile(&ws.workspace.active_profile);
        let words = ["screen", "computer", "display", "desktop"];
        let label = s::BOTS_SCREEN_MENU;
        let mut item = row(G, &Row::OpenScreen, label, Icon::Monitor, &words);
        item.detail = Some(agent.to_owned());
        out.push(item);
    }
}

/// Installed desktop plugins. Their page has a row for each.
fn plugins(cx: &App, out: &mut Vec<CommandItem>) {
    let Some(host) = crate::plugin_host::get(cx) else {
        return;
    };
    for plugin in &host.inventory {
        let id = crate::live_rest::percent_encode(&plugin.id);
        let what = Row::Route(format!("/capabilities?tab=plugins&plugin={id}"));
        let words = ["plugin", "extension", "desktop", &plugin.id];
        let group = s::SKILLS_TAB_PLUGINS;
        let mut item = row(group, &what, plugin.name.clone(), Icon::Monitor, &words);
        item.keywords.extend(plugin.description.clone());
        item.detail = Some(s::SETTINGS_PLUGINS_TITLE.to_owned());
        item.typed_only = true;
        out.push(item);
    }
}

/// The checkouts of the chat's repository, as the coding strip has read them.
fn branches(ws: &Ws, out: &mut Vec<CommandItem>) {
    let Some(strip) = ws.workspace.composer.status_ui.git.repo() else {
        return;
    };
    let here = strip.branch.as_deref().map(|b| (b, strip.path.as_str()));
    let others = strip.worktrees.iter();
    let others = others.map(|tree| (tree.branch.as_str(), tree.path.as_str()));
    for (branch, path) in here.into_iter().chain(others) {
        let words = ["branch", "worktree", "switch", branch, path];
        let label = text::in_branch(branch);
        let what = Row::Branch(path.to_owned());
        let group = s::COMMAND_CENTER_BRANCHES;
        out.push(row(group, &what, label, Icon::GitBranch, &words));
    }
}

fn command_center(ws: &Ws, cx: &Cx<'_>, out: &mut Vec<CommandItem>) {
    const G: &str = s::COMMAND_CENTER_COMMAND_CENTER;
    let import = Row::Route("/session-import".to_owned());
    let words = ["import", "claude", "codex", "conversation"];
    let label = s::SESSION_IMPORT_ACTION;
    out.push(row(G, &import, label, Icon::Updates, &words));
    if ws.is_live_online(cx) {
        let words = [
            "machine",
            "hermes",
            "gateway",
            "restart",
            "messaging",
            "reconnect",
            "system",
        ];
        let label = s::COMMAND_CENTER_RESTART_GATEWAY;
        out.push(row(
            G,
            &Row::RestartHermes,
            label,
            Icon::UpdatesSync,
            &words,
        ));
    }
    // The client and its connected Hermes have separate update actions.
    let cloud = ws
        .workspace
        .sidebar
        .is_cloud_connection(&ws.workspace.connection_id);
    let page = Row::Route(crate::self_update::ROUTE.to_owned());
    let mut item = row(
        G,
        &page,
        "Update Hermes Wings",
        Icon::Updates,
        &["client", "update", "version", "check", "restart"],
    );
    item.detail = ws
        .shell
        .status_bar
        .client_update_hint
        .clone()
        .or_else(|| ws.shell.status_bar.client_version.clone());
    out.push(item);
    if let Some(version) = ws.shell.status_bar.backend_version.clone()
        && !cloud
    {
        let words = [
            "update", "upgrade", "hermes", "version", "system", "restart",
        ];
        let page = Row::Route(crate::menu_bar::UPDATES_ROUTE.to_owned());
        let label = s::COMMAND_CENTER_UPDATE_HERMES;
        let mut item = row(G, &page, label, Icon::Updates, &words);
        item.detail = Some(text::backend(&version));
        out.push(item);
    }
    let words = [
        "browser", "web", "url", "address", "open", "close", "navigate", "internet", "site",
    ];
    let label = s::COMMAND_CENTER_TOGGLE_BROWSER;
    let browser = Row::Action("view.showBrowser");
    out.push(row(G, &browser, label, Icon::Globe, &words));
}

fn appearance(out: &mut Vec<CommandItem>) {
    const G: &str = s::COMMAND_CENTER_APPEARANCE;
    let mut nested = |page, label: &str, icon, words: &[&str]| {
        let mut item = row(G, &Row::Page(page), label, icon, words);
        item.to = Some(page);
        out.push(item);
    };
    let words = [
        "theme",
        "appearance",
        "color",
        "palette",
        "skin",
        "dark",
        "light",
        "look",
    ];
    let label = s::COMMAND_CENTER_CHANGE_THEME;
    nested(PalettePage::Theme, label, Icon::ColorsSwatch, &words);
    let words = [
        "appearance",
        "color mode",
        "brightness",
        "dark",
        "light",
        "system",
    ];
    let label = s::COMMAND_CENTER_CHANGE_COLOR_MODE;
    nested(PalettePage::ColorMode, label, Icon::Sun, &words);
}

/// Desktop's icon name in Wings' set (`lib/icons.ts` through `lib/pixel-icons.ts`).
fn catalog_icon(name: &str) -> Icon {
    match name {
        "Activity" => Icon::Activity,
        "Archive" => Icon::Archive,
        "BarChart3" => Icon::Coins,
        "Box" => Icon::Box,
        "Brain" => Icon::Lightbulb,
        "CloudUpload" => Icon::Upload,
        "Globe" => Icon::Globe,
        "Info" => Icon::Info,
        "KeyRound" => Icon::Key,
        "Lock" => Icon::Lock,
        "MessageCircle" => Icon::Comment,
        "Mic" => Icon::Mic,
        "Monitor" => Icon::Monitor,
        "Palette" => Icon::ColorsSwatch,
        "SlidersHorizontal" => Icon::SlidersHorizontal,
        "Wrench" => Icon::Tools,
        "Zap" => Icon::Skills,
        "codicon:extensions" => Icon::Blocks,
        _ => Icon::Settings,
    }
}

fn catalog_row(entry: &SettingsRow, group: &str, route: String) -> CommandItem {
    let words: Vec<_> = entry.keywords().collect();
    let icon = catalog_icon(entry.icon);
    let mut item = row(group, &Row::Route(route), entry.label, icon, &words);
    if !entry.context.is_empty() {
        item.detail = Some(entry.context.to_owned());
        item.keywords.push(entry.context.to_owned());
    }
    if !entry.description.is_empty() {
        item.keywords.push(entry.description.to_owned());
    }
    item
}

/// Lists `item` on `page`, under an id of its own.
pub(super) fn on_page(mut item: CommandItem, page: Option<PalettePage>) -> CommandItem {
    if let Some(at) = page {
        item.page = page;
        item.id = format!("{}{ON_PAGE}{at:?}", item.id);
    }
    item
}

fn settings(out: &mut Vec<CommandItem>, page: Option<PalettePage>) {
    let pages = settings_catalog().filter(|r| r.kind == SettingsKind::Page);
    out.extend(pages.map(|entry| {
        let route = format!("/settings?{}", entry.query);
        let mut item = catalog_row(&entry, s::COMMAND_CENTER_SETTINGS, route);
        // Two rows open the backup page.
        item.id = format!("{}{ON_PAGE}{}{page:?}", item.id, entry.id);
        item.page = page;
        item
    }));
}

/// The agent whose own settings pages the palette lists.
fn agent_query(ws: &Ws) -> String {
    use crate::live_rest::percent_encode;
    let agent = percent_encode(norm_profile(&ws.workspace.active_profile));
    let machine = ws.workspace.connection_id.trim();
    if machine.is_empty() {
        format!("agentProfile={agent}")
    } else {
        format!(
            "agentProfile={agent}&connection={}",
            percent_encode(machine)
        )
    }
}

/// Whether the settings page shows the row of catalog entry `id`.
pub(crate) fn is_shown(id: &str) -> bool {
    let field = id.strip_prefix("setting:").unwrap_or(id);
    !wings_webview::embed::hides_setting(field)
}

fn settings_fields(ws: &Ws, out: &mut Vec<CommandItem>, page: Option<PalettePage>) {
    let has_tray = cfg!(any(target_os = "macos", target_os = "windows"));
    let agent = agent_query(ws);
    let mut own_pages = Vec::new();
    let usable = |r: &SettingsRow| (has_tray || r.needs != "tray") && is_shown(r.id);
    for entry in settings_catalog().filter(usable) {
        let query = entry.query;
        let mut item = match entry.kind {
            SettingsKind::Page => continue,
            SettingsKind::Agent => {
                let route = format!("/settings?panel=settings&tab={query}&{agent}");
                catalog_row(&entry, s::SETTINGS_PLUGIN_PAGES_AGENT_SETTINGS, route)
            }
            _ => {
                let route = format!("/settings?{query}");
                catalog_row(&entry, s::COMMAND_CENTER_SETTINGS_FIELDS, route)
            }
        };
        item.typed_only = true;
        let item = on_page(item, page);
        if entry.kind == SettingsKind::Agent {
            own_pages.push(item);
        } else {
            out.push(item);
        }
    }
    out.extend(own_pages);
}

fn capabilities(ws: &Ws, out: &mut Vec<CommandItem>) {
    const G: &str = text::HERMES_MARKET;
    let mut add = |route: &str, label: &str, icon, words: &[&str]| {
        let mut item = row(G, &Row::Route(route.to_owned()), label, icon, words);
        item.typed_only = true;
        out.push(item);
    };
    let skills = format!("{G}: {}", s::SKILLS_TAB_SKILLS);
    let words = ["skills", "capabilities"];
    add("/capabilities?tab=skills", &skills, Icon::Tools, &words);
    let agent = crate::live_rest::percent_encode(norm_profile(&ws.workspace.active_profile));
    let route = format!("/settings?agentProfile={agent}&panel=capabilities&tab=toolsets");
    let tools = format!(
        "{}: {}",
        s::SIMPLIFIED_AGENTS_SETTINGS,
        s::SKILLS_TAB_TOOLSETS
    );
    let words = ["tools", "toolsets", "capabilities"];
    add(&route, &tools, Icon::SlidersHorizontal, &words);
    let connections = s::REDESIGN_CONNECTIONS_PAGE_TITLE;
    let route = "/connections?tab=connectors";
    add(route, connections, Icon::Layers, CONNECTOR_WORDS);
    let plugins = format!("{G}: {}", s::SKILLS_TAB_PLUGINS);
    let words = [
        "plugins",
        "extensions",
        "desktop plugins",
        "agent plugins",
        "catalog",
        "addon",
        "add-on",
    ];
    add("/capabilities?tab=plugins", &plugins, Icon::Package, &words);
}

/// Commands Desktop does not list. They show only when typed, so the list opens as Desktop's.
fn own_extras(ws: &Ws, out: &mut Vec<CommandItem>) {
    let connected = ws.connection_mode == crate::workspace::ConnectionMode::Connected;
    let extras = crate::fixture_loader::live_extra_palette_commands(connected);
    out.extend(extras.into_iter().map(|mut item| {
        item.typed_only = true;
        item
    }));
}
