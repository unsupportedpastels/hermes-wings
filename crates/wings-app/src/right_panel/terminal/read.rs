//! Reading a terminal on behalf of the agent of the chat it belongs to.

use gpui::App;
use serde_json::{Value, json};

use super::super::{Ws, state};
use super::Tab;
use crate::globals::ProtocolClientGlobal;
use crate::workspace_mutations::norm_profile;

/// The terminal text the agent of one chat asked for with `terminal.read`, as Desktop's
/// `makeTerminalReader` gives it: lines count from the oldest one kept, and the visible screen is
/// the default. `None` when the chat has no terminal.
///
/// Only terminals opened in that chat, and tabs of its own processes, are read. The one in front
/// goes first, then the one used last.
pub(crate) fn read(
    ws: &mut Ws,
    session: &str,
    profile: &str,
    params: &Value,
    cx: &App,
) -> Option<Value> {
    let client = &cx.try_global::<ProtocolClientGlobal>()?.0;
    let same = |a: &str, b: &str| norm_profile(a) == norm_profile(b);
    let mut chats = client.tabs.iter();
    let asking = chats.find(|t| t.chat.id == session && same(&t.profile, profile))?;
    let connection = ws.workspace.connection_id.clone();
    let terminal = &state(ws).terminal;
    let own = |t: &&Tab| {
        let named = [&asking.chat.id, &asking.chat.stored];
        let here = t.machine == connection && same(&t.profile, profile);
        here && !t.chat.is_empty() && named.contains(&&t.chat)
    };
    let mut tabs: Vec<&Tab> = terminal.tabs.iter().filter(own).collect();
    tabs.sort_by_key(|t| (t.id == terminal.active, t.used));
    let screen = &tabs.last()?.pane.read(cx).vt.screen;
    let (cols, rows) = screen.size();
    let (oldest, top) = (screen.first_line(), screen.screen_line());
    let (base, total) = (top - oldest, top - oldest + rows);
    let number = |key: &str| {
        let n = params[key].as_i64()?;
        Some(usize::try_from(n).unwrap_or(0))
    };
    let start = number("start").unwrap_or(base).min(total);
    let count = number("count").unwrap_or(rows).clamp(1, total);
    let end = (start + count).min(total);
    let line = |n| screen.text((n, 0), (n, cols)).trim_end().to_owned();
    let mut lines: Vec<String> = (oldest + start..oldest + end).map(line).collect();
    while lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    Some(json!({
        "total_lines": total, "start": start, "end": end, "viewport_rows": rows,
        "cursor_row": base + screen.cursor().1, "text": lines.join("\n"),
    }))
}
