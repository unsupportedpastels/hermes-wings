//! Speech and turn tracking lent to the voice conversation, which speaks its own replies.

use super::*;

/// The chat a conversation follows, as of one client sync.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TurnSnapshot {
    pub(crate) view_id: u64,
    pub(crate) binding: u64,
    pub(crate) stored: String,
    pub(crate) busy: bool,
    pub(crate) reply_key: Option<u64>,
    /// The newest reply, unless its turn failed.
    pub(crate) reply: Option<String>,
    /// Every piece of the agent's text since the newest user message, finished or not.
    pub(crate) said: Vec<(u64, String)>,
    /// Stamp of the newest stop or failure, or 0 when a turn completed after it.
    pub(crate) stopped: u64,
}

impl TurnSnapshot {
    /// The newest piece of the agent's text.
    pub(crate) fn newest(&self) -> Option<u64> {
        self.said.last().map(|s| s.0).or(self.reply_key)
    }

    /// The turn's text after the piece with key `before`, as one growing reply.
    pub(crate) fn reply_after(&self, before: Option<u64>) -> Option<String> {
        let old = self.said.iter().rposition(|s| Some(s.0) == before);
        let new = &self.said[old.map_or(0, |i| i + 1)..];
        let new: Vec<&str> = new.iter().map(|s| s.1.as_str()).collect();
        (!new.is_empty()).then(|| new.join("\n\n"))
    }
}

fn said(tab: &Tab) -> Vec<(u64, String)> {
    let rows = tab.rows().iter().rev().take_while(|r| r.role != "user");
    let text = rows.filter(|r| is_reply(r.role) && !r.text.trim().is_empty());
    let mut said: Vec<_> = text
        .map(|r| (r.key, r.text.trim_start().to_owned()))
        .collect();
    said.reverse();
    said
}

/// Reads the chat shown in `ws`.
pub(crate) fn turn_snapshot(ws: &Ws, cx: &App) -> Option<TurnSnapshot> {
    let client = &cx.try_global::<Pcg>()?.0;
    let tab = displayed_tab(ws, client).filter(|t| client.phase_for(t) == Phase::Online)?;
    let outcome = turn_outcome_epoch(tab.view_id);
    let stopped = outcome.interrupted > outcome.completed;
    Some(TurnSnapshot {
        view_id: tab.view_id,
        binding: tab.binding,
        stored: tab.chat.stored.clone(),
        busy: tab.chat.busy,
        reply_key: latest_reply_row(tab).map(|r| r.key),
        reply: latest_reply(tab).filter(|_| tab.error.is_empty()),
        said: said(tab),
        stopped: if stopped { outcome.interrupted } else { 0 },
    })
}

/// Speaks what `input` hands over and returns when it has been heard or `cancel` is set. `heard`
/// is told each sentence as it is spoken, and is first called when sound starts. Blocks.
pub(crate) fn speak_now(
    conn: &Connection,
    profile: Option<&str>,
    input: &mut dyn FnMut() -> Option<SpeakInput>,
    cancel: &AtomicBool,
    heard: &mut dyn FnMut(String),
) -> Out {
    let sink = audio_out::platform_sink().ok_or_else(|| NO_OUTPUT_MSG.to_owned())?;
    play(&Gateway { conn, profile }, sink, input, cancel, heard)
}
