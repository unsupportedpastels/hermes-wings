//! Native items contributed by plugins: sidebar, title bar, status bar, palette and shortcuts.

use std::collections::{BTreeMap, HashSet};

use gpui::{App, KeyDownEvent, Modifiers};
use serde_json::{Value, json};
use wings_i18n::generated::strings::COMMAND_CENTER_APPEARANCE;
use wings_shell::model::{CommandItem, NavDestination, ToastTone};
use wings_shell::sanitize_plugin_route;
use wings_webview::embed::bot_screen_page::is_valid_scope_id;

use super::settings::SettingsPage;
use super::slots::Slots;
use super::store::Record;
use super::{PluginHost, get, invoke, page};
use crate::live_bridge::plugin_chrome_bridge::{
    SanitizedPluginChrome, apply_snapshot, nav_prefs, sanitize_snapshot,
};
use crate::workspace::WingsWorkspace;

/// Prefix of the palette rows owned by this module.
pub(crate) const COMMAND_PREFIX: &str = "plugin:";
pub(super) const MAX_COMMANDS: usize = 256;
/// Shown on the plugin's row and when one of its commands runs. Desktop has no such case, so
/// there is no string of its own to use.
pub(super) const UNDRAWN_NOTICE: &str =
    "Hermes Wings can’t show what this plugin draws. Its commands still run.";
/// Opens the page plugins are switched on and off on.
pub(super) const MANAGE_COMMAND: &str = "plugin:manage";
const MAX_TEXT_CHARS: usize = 120;
/// The rebinding map written by the keyboard settings page.
const KEYBINDS_PREF: &str = "hermes.desktop.keybinds";

/// A command or shortcut, addressed the way the document knows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Target {
    pub(super) plugin: String,
    pub(super) id: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Command {
    target: Target,
    label: String,
    detail: String,
    keywords: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Shortcut {
    target: Target,
    info: ShortcutInfo,
}

/// A shortcut as the keyboard settings page lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ShortcutInfo {
    id: String,
    label: String,
    defaults: Vec<String>,
}

impl ShortcutInfo {
    pub(super) fn to_json(&self) -> Value {
        json!({ "id": self.id, "label": self.label, "defaults": self.defaults })
    }
}

/// Everything the document reported, checked and bounded.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Contributions {
    pub(crate) chrome: SanitizedPluginChrome,
    commands: Vec<Command>,
    shortcuts: Vec<Shortcut>,
    routes: Vec<String>,
    pub(super) settings: Vec<SettingsPage>,
    /// How many `composer.middleware` handlers there are.
    pub(crate) middleware: u64,
    /// The plugins they belong to.
    pub(super) middleware_by: Vec<String>,
    pub(crate) overlays: u64,
    pub(crate) unsupported: Vec<String>,
    /// Plugins that draw something, but only where the app shows nothing.
    pub(super) undrawn: Vec<String>,
    pub(super) slots: Slots,
}

pub(super) fn text(value: &Value, key: &str) -> String {
    let raw = value.get(key).and_then(Value::as_str).unwrap_or_default();
    let clean: String = raw.chars().filter(|c| !c.is_control()).collect();
    clean.trim().chars().take(MAX_TEXT_CHARS).collect()
}

pub(super) fn target(value: &Value) -> Option<Target> {
    let (plugin, id) = (text(value, "pluginId"), text(value, "id"));
    (is_valid_scope_id(&plugin) && is_valid_scope_id(&id)).then_some(Target { plugin, id })
}

pub(super) fn list<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    let items = value.get(key).and_then(Value::as_array);
    let items = items.map_or(&[][..], Vec::as_slice);
    &items[..items.len().min(MAX_COMMANDS)]
}

fn strings(value: &Value, key: &str) -> Vec<String> {
    let items = list(value, key).iter().take(16);
    items.filter_map(Value::as_str).map(str::to_owned).collect()
}

/// Status and title bar items share one native click message, so a status item whose id is also
/// a title bar item's gets a name of its own.
fn separate_status_ids(status: &[Value], titlebar: &[Value]) -> Vec<Value> {
    let taken: HashSet<_> = titlebar
        .iter()
        .filter_map(target)
        .map(|t| (t.plugin, t.id))
        .collect();
    let rename = |item: &Value| {
        let mut item = item.clone();
        if let Some(t) = target(&item).filter(|t| taken.contains(&(t.plugin.clone(), t.id.clone())))
        {
            item["id"] = json!(format!("{}{STATUS_SUFFIX}", t.id));
        }
        item
    };
    status.iter().map(rename).collect()
}
const STATUS_SUFFIX: &str = "--status";

/// The title bar wants a label where the document reports text.
fn with_label(item: &Value) -> Value {
    let mut item = item.clone();
    item["label"] = item["text"].clone();
    item
}

impl Contributions {
    pub(super) fn parse(raw: &Value) -> Self {
        let titlebar = list(raw, "titlebar");
        let tools: Vec<_> = titlebar.iter().map(with_label).collect();
        let status = separate_status_ids(list(raw, "status"), titlebar);
        let command = |v: &Value| {
            let label = text(v, "label");
            Some(Command {
                target: target(v).filter(|_| !label.is_empty())?,
                label,
                detail: text(v, "detail"),
                keywords: strings(v, "keywords"),
            })
        };
        let shortcut = |v: &Value| {
            Some(Shortcut {
                target: target(v)?,
                info: ShortcutInfo {
                    id: text(v, "action"),
                    label: text(v, "label"),
                    defaults: strings(v, "defaults"),
                },
            })
        };
        let route = |v: &Value| sanitize_plugin_route(v.get("path")?.as_str()?);
        Self {
            chrome: SanitizedPluginChrome {
                nav_prefs: nav_prefs(list(raw, "navPrefs")),
                ..sanitize_snapshot(list(raw, "nav"), &tools, &status)
            },
            commands: list(raw, "palette").iter().filter_map(command).collect(),
            shortcuts: list(raw, "keybinds").iter().filter_map(shortcut).collect(),
            routes: list(raw, "routes").iter().filter_map(route).collect(),
            settings: list(raw, "settings")
                .iter()
                .filter_map(SettingsPage::parse)
                .collect(),
            middleware: raw["middleware"].as_u64().unwrap_or(0),
            middleware_by: strings(raw, "middlewareBy"),
            overlays: raw["overlay"].as_u64().unwrap_or(0),
            unsupported: strings(raw, "unsupported"),
            undrawn: strings(raw, "undrawn"),
            slots: Slots::parse(raw),
        }
    }

    /// Whether a plugin draws the page at `route`.
    pub(super) fn draws(&self, route: &str) -> bool {
        let path = route.split(['?', '#']).next().unwrap_or_default();
        self.routes.iter().any(|known| known == path)
    }

    /// The plugin's name on rows that another plugin labels the same, with its id where the
    /// names are the same too.
    fn owner_of(&self, command: &Command, inventory: &[Record]) -> Option<String> {
        let plugin = &command.target.plugin;
        let twin = |c: &Command| c.label == command.label && c.target.plugin != *plugin;
        if !self.commands.iter().any(twin) {
            return None;
        }
        let name = |id: &str| inventory.iter().find(|r| r.id == id).map(|r| &r.name);
        let own = name(plugin).unwrap_or(plugin);
        let same = |r: &Record| r.id != *plugin && r.name == *own;
        Some(if inventory.iter().any(same) {
            format!("{own} ({plugin})")
        } else {
            own.clone()
        })
    }

    fn rows(&self, inventory: &[Record]) -> Vec<CommandItem> {
        let commands = self.commands.iter().map(|c| {
            let id = format!("{COMMAND_PREFIX}run:{}:{}", c.target.plugin, c.target.id);
            let mut row = CommandItem::new(id, c.label.clone());
            row.description = Some(c.detail.clone()).filter(|d| !d.is_empty());
            row.keywords.clone_from(&c.keywords);
            row.category = self.owner_of(c, inventory);
            row
        });
        let settings = self.settings.iter().map(|page| {
            let id = format!("{COMMAND_PREFIX}settings:{}", page.key());
            let mut row = CommandItem::new(id, &page.title);
            row.category = Some(wings_i18n::generated::strings::SETTINGS_NAV_PLUGINS.to_owned());
            row
        });
        let themes = self.slots.themes.iter().map(|theme| {
            let mut row = CommandItem::new(
                format!("{COMMAND_PREFIX}theme:{}", theme.name),
                &theme.label,
            );
            row.category = Some(COMMAND_CENTER_APPEARANCE.to_owned());
            row
        });
        commands.chain(settings).chain(themes).collect()
    }
}

/// Puts the contributions into `ws`'s shell. Returns whether anything changed.
pub(crate) fn project(ws: &mut WingsWorkspace, cx: &App) -> bool {
    let Some(host) = get(cx) else { return false };
    if ws.options.state_preset.is_some() {
        return false;
    }
    let rows = host.contributions.rows(&host.inventory);
    let shown = ws
        .shell
        .commands
        .iter()
        .filter(|c| c.id.starts_with(COMMAND_PREFIX));
    let commands_changed = !shown.eq(rows.iter());
    if commands_changed {
        ws.shell
            .commands
            .retain(|c| !c.id.starts_with(COMMAND_PREFIX));
        ws.shell.commands.extend(rows);
    }
    // Once this host has run, it alone says which plugin items exist.
    let chrome =
        host.next_id > 1 && apply_snapshot(&mut ws.shell, host.contributions.chrome.clone());
    let slots = super::slots::project(ws, host, cx);
    commands_changed || chrome || slots
}

/// Runs a palette row owned by this module.
pub(crate) fn run_command(
    ws: &mut WingsWorkspace,
    command: &str,
    window: &mut gpui::Window,
    cx: &mut super::Cx<'_>,
) -> bool {
    let Some(rest) = command.strip_prefix(COMMAND_PREFIX) else {
        return false;
    };
    if command == MANAGE_COMMAND {
        ws.navigate_to(
            NavDestination::Plugins,
            std::time::Instant::now(),
            window,
            cx,
        );
    } else if let Some(key) = rest.strip_prefix("settings:") {
        let open = page::Settings {
            key: key.to_owned(),
            child: None,
            listed: false,
        };
        page::open_settings(ws, open, window, cx);
    } else if let Some(name) = rest.strip_prefix("theme:") {
        super::slots::pick_theme(ws, name, cx);
    } else if let Some((plugin, id)) = rest.strip_prefix("run:").and_then(|r| r.split_once(':')) {
        crate::plugin_overlay::note_user_gesture(ws, cx);
        invoke("palette", plugin, id, cx);
        tell_undrawn(ws, plugin, cx);
    }
    true
}

/// Says once per plugin that its command ran without anything to see.
fn tell_undrawn(ws: &mut WingsWorkspace, plugin: &str, cx: &mut super::Cx<'_>) {
    let undrawn = |h: &PluginHost| h.contributions.undrawn.iter().any(|id| id == plugin);
    let Some(host) = get(cx).filter(|h| undrawn(h)) else {
        return;
    };
    let record = host.inventory.iter().find(|r| r.id == plugin);
    let name = record.map_or_else(|| plugin.to_owned(), |r| r.name.clone());
    if super::with(cx, |h| h.told_undrawn.insert(plugin.to_owned())) {
        ws.toast(
            &name,
            Some(UNDRAWN_NOTICE.to_owned()),
            ToastTone::Warning,
            cx,
        );
    }
}

/// Runs a clicked status or title bar item. Returns whether the plugin host owns it.
pub(crate) fn click(plugin: &str, item: &str, cx: &mut App) -> bool {
    let Some(host) = get(cx).filter(|h| h.is_running()) else {
        return false;
    };
    let chrome = &host.contributions.chrome;
    let area = if let Some(s) = chrome
        .status_items
        .iter()
        .find(|s| s.plugin_id == plugin && s.id == item)
    {
        match s.side {
            wings_shell::PluginStatusSide::Left => "statusBar.left",
            wings_shell::PluginStatusSide::Right => "statusBar.right",
        }
    } else {
        // Every title bar position is one group of native tools; the document tries each.
        "titleBar"
    };
    let id = item.strip_suffix(STATUS_SUFFIX).unwrap_or(item).to_owned();
    if area == "titleBar" {
        for area in ["titleBar.left", "titleBar.center", "titleBar.right"] {
            invoke(area, plugin, &id, cx);
        }
    } else {
        invoke(area, plugin, &id, cx);
    }
    true
}

/// `mod+shift+y` for a key press, in the order Desktop writes combinations.
fn combo(m: Modifiers, key: &str, is_macos: bool) -> Option<String> {
    let primary = if is_macos { m.platform } else { m.control };
    let mut parts = Vec::new();
    if primary {
        parts.push("mod");
    }
    if is_macos && m.control {
        parts.push("ctrl");
    }
    if m.alt {
        parts.push("alt");
    }
    if m.shift {
        parts.push("shift");
    }
    let function_key = key.len() > 1
        && key.starts_with('f')
        && key[1..].parse::<u8>().is_ok_and(|n| (1..=24).contains(&n));
    // A bare letter is typing.
    let modified = primary || m.alt || (is_macos && m.control);
    if m.function && !function_key || !(modified || function_key) {
        return None;
    }
    let key = key.to_ascii_lowercase();
    parts.push(&key);
    Some(parts.join("+"))
}

/// Native shortcuts always win, so a plugin can never take one over.
fn is_native(combo: &str) -> bool {
    let Some(rest) = combo.strip_prefix("mod+") else {
        return combo.starts_with("ctrl+");
    };
    match rest.strip_prefix("shift+") {
        Some(key) => "f [ { ] } k t o m s l 0 ) z d".split(' ').any(|k| k == key),
        None => {
            rest == "alt+t"
                || "n t k p b . j w f , l z c v x a d o / 1 2 3 4 5 6 7 8 9 enter"
                    .split(' ')
                    .any(|k| k == rest)
        }
    }
}

/// The user's own combinations by action id. An empty list means "no shortcut".
fn rebound(raw: Option<&String>) -> BTreeMap<String, Vec<String>> {
    raw.and_then(|raw| serde_json::from_str(raw).ok())
        .unwrap_or_default()
}

fn find<'a>(
    host: &'a PluginHost,
    pressed: &str,
    own: &BTreeMap<String, Vec<String>>,
) -> Option<&'a Target> {
    let bound = |s: &&Shortcut| {
        let combos = own.get(&s.info.id).unwrap_or(&s.info.defaults);
        combos.iter().any(|c| c == pressed)
    };
    // The first registration keeps a combination two plugins ask for.
    host.contributions
        .shortcuts
        .iter()
        .find(bound)
        .map(|s| &s.target)
}

/// Runs the plugin shortcut for a key press, if there is one.
pub(crate) fn try_key(event: &KeyDownEvent, is_macos: bool, cx: &mut App) -> bool {
    let Some(host) = get(cx).filter(|h| !h.contributions.shortcuts.is_empty()) else {
        return false;
    };
    let keystroke = &event.keystroke;
    let Some(pressed) = combo(keystroke.modifiers, &keystroke.key, is_macos) else {
        return false;
    };
    let prefs = crate::prefs::prefs_aux::prefs_shared::load_shared_ui_prefs();
    let own = rebound(prefs.get(KEYBINDS_PREF));
    if is_native(&pressed) {
        return false;
    }
    let Some(target) = find(host, &pressed, &own).cloned() else {
        return false;
    };
    if !event.is_held {
        invoke("keybinds", &target.plugin, &target.id, cx);
    }
    true
}

/// The shortcuts of `plugin`, for the keyboard settings page.
pub(super) fn shortcuts_of(host: &PluginHost, plugin: &str) -> Vec<ShortcutInfo> {
    let all = host.contributions.shortcuts.iter();
    let own = all.filter(|s| s.target.plugin == plugin);
    own.map(|s| s.info.clone()).collect()
}

#[cfg(test)]
#[path = "plugin_host_contrib_tests.rs"]
mod tests;
