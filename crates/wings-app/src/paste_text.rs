//! A large paste in the message box becomes a file instead of flooding it
//! (`composer/large-paste.ts`, `attachPastedText`).

use std::fmt::Write as _;
use std::hash::{BuildHasher, RandomState};

use gpui::Context;
use wings_i18n::generated::strings as s;
use wings_protocol::core::{Attachment, Phase};
use wings_protocol::sidebar_model::is_messaging_source;

use super::stage_live_items;
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_client::helpers::displayed_tab;
use crate::workspace::WingsWorkspace;
use crate::workspace::draft_store::displayed_view_id;

/// Longer pastes become a file; counted in UTF-16 units, as Desktop does.
const THRESHOLD: usize = 3_000;
const PREFIX: &str = "pasted_content_";

/// "Pasted content (12.3 KB)" for a file made from a paste; `None` for a real file.
pub(crate) fn label(name: &str, bytes: usize) -> Option<String> {
    let stamp = name.strip_prefix(PREFIX)?.strip_suffix(".txt")?;
    let ours = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
    if stamp.is_empty() || !stamp.chars().all(ours) {
        return None;
    }
    let title = s::DESKTOP_PASTED_CONTENT;
    let kib = bytes as f64 / 1024.0;
    Some(if bytes < 1024 {
        format!("{title} ({bytes} B)")
    } else if kib < 1024.0 {
        format!("{title} ({kib:.1} KB)")
    } else {
        format!("{title} ({:.1} MB)", kib / 1024.0)
    })
}

fn name() -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    let millis = now.map_or(0, |since| since.as_millis());
    let mut name = format!("{PREFIX}{millis}_");
    let _ = write!(
        name,
        "{:06x}",
        RandomState::new().hash_one(millis) & 0xff_ffff
    );
    name + ".txt"
}

/// Attaches `text` when it is large. `false` leaves it to be inserted, so a paste is never lost:
/// without a gateway, or in a chat from a messaging app, which takes no files.
pub(crate) fn take(
    ws: &mut WingsWorkspace,
    text: &str,
    cx: &mut Context<'_, WingsWorkspace>,
) -> bool {
    if text.len() <= THRESHOLD || text.encode_utf16().count() <= THRESHOLD || !ws.is_live_mode() {
        return false;
    }
    let view = cx.try_global::<Pcg>().and_then(|g| {
        let tab = displayed_tab(&g.0, displayed_view_id(ws))?;
        let source = g.0.session_extras.get(&tab.chat.id);
        let messaging = source.is_some_and(|extras| is_messaging_source(&extras.source));
        let ready = g.0.phase_for(tab) == Phase::Online && !tab.retry && !messaging;
        ready.then_some(tab.view_id)
    });
    let Some(view) = view else {
        return false;
    };
    let data = text.as_bytes().to_vec();
    stage_live_items(ws, view, vec![Attachment::Bytes { name: name(), data }], cx);
    true
}

#[cfg(test)]
#[path = "paste_text_tests.rs"]
mod tests;
