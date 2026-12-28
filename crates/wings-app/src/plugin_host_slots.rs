//! Plugin items inside native rows and chats: what is on screen goes to the document, and the
//! plain data that comes back goes into the native views.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use gpui::{App, Context};
use serde_json::{Value, json};
use wings_sidebar::state::session_colors::durable_session_id;
use wings_sidebar::subagent_popover::visit_sidebar_rows;
use wings_ui::CustomSkin;
use wings_ui::custom_skin::validate_skin_name;
use wings_ui::plugin_marks::{self, ModelNote, PluginMark, PluginMarks};

use super::contrib::{list, target, text};
use super::{PluginHost, get, with};
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_client::helpers::displayed_tab;
use crate::theme_glue;
use crate::workspace::WingsWorkspace;
use crate::workspace::draft_store::displayed_view_id;

type Cx<'a> = Context<'a, WingsWorkspace>;

const MAX_CHATS: usize = 12;
const MAX_ROWS: usize = 200;
/// Decorations of one row or lines above one composer.
const MAX_PER_PLACE: usize = 4;
/// Upper bound on plugin attachment rows accepted into the composer Attach menu.
const MAX_ATTACH_ROWS: usize = 32;

/// A theme a plugin contributes.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct PluginTheme {
    pub(super) name: String,
    pub(super) label: String,
    skin: CustomSkin,
}

/// Which of the lists in `views` any plugin asks for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Wants {
    chats: bool,
    models: bool,
    rows: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Slots {
    marks: PluginMarks,
    /// Lines above the composer and greetings of empty chats, by session id.
    top: HashMap<String, Vec<PluginMark>>,
    empty: HashMap<String, PluginMark>,
    pub(super) themes: Vec<PluginTheme>,
    wants: Wants,
}

fn mark(value: &Value) -> Option<PluginMark> {
    let who = target(value)?;
    let channel = |v: &Value| u8::try_from(v.as_u64()?).ok();
    let color = value["color"].as_array().and_then(|c| {
        let [r, g, b] = c.as_slice() else { return None };
        Some([channel(r)?, channel(g)?, channel(b)?])
    });
    let words = text(value, "text");
    let detail = text(value, "detail");
    (!words.is_empty() || color.is_some()).then(|| PluginMark {
        plugin: who.plugin,
        id: who.id,
        text: words,
        detail,
        color,
        clickable: value["clickable"] == true,
    })
}

fn theme(value: &Value) -> Option<PluginTheme> {
    let name = validate_skin_name(value["name"].as_str()?)?;
    // A built-in theme keeps its name, as on Desktop.
    theme_glue::builtin_name(name)
        .is_none()
        .then(|| theme_glue::desktop_theme(value))
        .flatten()
        .map(|skin| PluginTheme {
            name: name.to_owned(),
            label: text(value, "label"),
            skin,
        })
}

impl Slots {
    pub(super) fn parse(raw: &Value) -> Self {
        let mut slots = Self {
            themes: list(raw, "themes").iter().filter_map(theme).collect(),
            wants: Wants {
                chats: raw["wants"]["chats"] == true,
                models: raw["wants"]["models"] == true,
                rows: raw["wants"]["rows"] == true,
            },
            ..Self::default()
        };
        let mut seen_attach = HashSet::new();
        slots.marks.attach = list(raw, "attach")
            .iter()
            .filter_map(mark)
            .filter(|m| !m.text.is_empty() && seen_attach.insert((m.plugin.clone(), m.id.clone())))
            .take(MAX_ATTACH_ROWS)
            .collect();
        for value in list(raw, "models") {
            let note = ModelNote {
                icon: text(value, "icon").chars().take(4).collect(),
                badge: text(value, "badge").chars().take(24).collect(),
            };
            let key = (text(value, "provider"), text(value, "model"));
            slots.marks.models.insert(key, note);
        }
        for value in raw["marks"].as_array().into_iter().flatten() {
            let Some(mark) = mark(value) else { continue };
            let key = text(value, "key");
            let place = match value["area"].as_str() {
                Some("chat.empty") => {
                    slots.empty.entry(key).or_insert(mark);
                    continue;
                }
                Some("composer.top") => &mut slots.top,
                Some("sessionRow.leading") => &mut slots.marks.row_leading,
                Some("sessionRow.trailing") => &mut slots.marks.row_trailing,
                _ => continue,
            };
            let place = place.entry(key).or_default();
            if place.len() < MAX_PER_PLACE {
                place.push(mark);
            }
        }
        slots
    }
}

/// The chats, rows and models plugins may add something to.
fn views(ws: &WingsWorkspace, wants: Wants, cx: &App) -> Value {
    let mut out = json!({ "chats": [], "models": [], "rows": [] });
    if wants.chats
        && let Some(client) = cx.try_global::<Pcg>().map(|g| &g.0)
    {
        let id = |raw: &str| (!raw.is_empty()).then(|| raw.to_owned());
        let mut seen = HashSet::new();
        let chats = client.tabs.iter().map(|tab| &tab.chat);
        let chats = chats.filter(|chat| seen.insert(chat.id.clone()));
        let chat = |chat: &wings_protocol::core::Chat| {
            json!({
                "sessionId": id(&chat.id),
                "storedSessionId": id(&chat.stored).or_else(|| id(&chat.id)),
                "empty": chat.rows.is_empty() && !chat.busy,
            })
        };
        out["chats"] = chats.take(MAX_CHATS).map(chat).collect();
    }
    if wants.rows {
        let (mut seen, mut rows) = (HashSet::new(), Vec::new());
        visit_sidebar_rows(&ws.workspace.sidebar, |row| {
            let id = durable_session_id(row);
            if rows.len() < MAX_ROWS && seen.insert(id) {
                rows.push(id);
            }
        });
        out["rows"] = json!(rows);
    }
    if wants.models {
        let models = &ws.workspace.composer.available_models;
        let model = |m: &wings_composer::model::ModelOption| {
            let label = Some(&m.display_name).filter(|n| !n.trim().is_empty());
            json!({ "label": label.unwrap_or(&m.id), "model": m.id, "provider": m.provider })
        };
        let most = super::contrib::MAX_COMMANDS;
        out["models"] = models.iter().take(most).map(model).collect();
    }
    out
}

/// Tells the document what is on screen, when a plugin asked for it and it changed.
pub(super) fn send_views(ws: &WingsWorkspace, cx: &mut Cx<'_>) {
    let Some(host) = get(cx) else { return };
    let wants = host.contributions.slots.wants;
    if wants == Wants::default() {
        return;
    }
    let next = views(ws, wants, cx);
    if host.sent_views != next {
        with(cx, |host| {
            host.post("views", &next);
            host.sent_views = next;
        });
    }
}

/// Puts the marks into the native views of `ws`. Returns whether anything changed.
pub(super) fn project(ws: &mut WingsWorkspace, host: &PluginHost, cx: &App) -> bool {
    let slots = &host.contributions.slots;
    let mut changed = plugin_marks::replace(slots.marks.clone());
    let client = cx.try_global::<Pcg>().map(|g| &g.0);
    let tab = client.and_then(|client| displayed_tab(client, displayed_view_id(ws)));
    let id = tab.map(|tab| tab.chat.id.as_str()).unwrap_or_default();
    let top = slots.top.get(id).map_or(&[][..], Vec::as_slice);
    if ws.workspace.composer.plugin_top != top {
        ws.workspace.composer.plugin_top = top.to_vec();
        changed = true;
    }
    let empty = slots.empty.get(id);
    if ws.workspace.transcript.plugin_empty.as_ref() != empty {
        ws.workspace.transcript.plugin_empty = empty.cloned();
        changed = true;
    }
    changed
}

/// Runs a clicked line or Attach menu row.
pub(crate) fn run(area: &str, plugin: &str, id: &str, cx: &mut Cx<'_>) {
    let from = cx.weak_entity();
    with(cx, |host| host.insert_into = Some(from));
    super::invoke(area, plugin, id, cx);
}

/// Paints the contributed theme `name` everywhere and keeps the choice.
pub(super) fn pick_theme(ws: &mut WingsWorkspace, name: &str, cx: &mut Cx<'_>) {
    let themes = get(cx).map(|h| &h.contributions.slots.themes);
    let found = themes.and_then(|all| all.iter().find(|t| t.name == name));
    if let Some(PluginTheme { name, skin, .. }) = found.cloned() {
        ws.apply_custom_skin(&name, skin, cx);
        ws.secondary.sync_theme(ws.theme, cx);
        theme_glue::commit(ws, cx);
    }
}

/// A plugin that reloads is without its theme for a moment.
const RELOAD_GRACE: Duration = Duration::from_secs(3);

/// Returns to the default theme when the plugin that brought the current one is gone.
pub(super) fn drop_theme(ws: &WingsWorkspace, before: &[PluginTheme], cx: &mut Cx<'_>) {
    let skin = ws.skin.clone();
    let gone = move |cx: &App| {
        let all = get(cx).map(|h| &h.contributions.slots.themes);
        !all.is_some_and(|all| all.iter().any(|t| t.name == skin))
    };
    if !before.iter().any(|t| t.name == ws.skin) || !gone(cx) {
        return;
    }
    let skin = ws.skin.clone();
    let timer = cx.background_executor().timer(RELOAD_GRACE);
    cx.spawn(async move |ws, cx| {
        timer.await;
        let _ = ws.update(cx, |ws, cx| {
            if ws.skin == skin && gone(cx) {
                ws.apply_skin(crate::DEFAULT_SKIN, cx);
                ws.secondary.sync_theme(ws.theme, cx);
                theme_glue::commit(ws, cx);
            }
        });
    })
    .detach();
}

#[cfg(test)]
pub(crate) fn clear_marks_and_refresh_for_test(cx: &mut App) {
    with(cx, |host| {
        host.contributions.slots.marks = Default::default();
    });
    super::refresh_windows(cx);
}

#[cfg(test)]
#[path = "plugin_host_slots_tests.rs"]
mod tests;
