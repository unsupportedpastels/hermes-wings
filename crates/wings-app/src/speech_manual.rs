//! The Read aloud button of a reply. It uses the same single voice as replies read by themselves.
use super::*;
use wings_transcript::turn_facts::{ReadAloud, full_response};

/// The reply being read because its button was pressed.
pub(super) struct Reading {
    id: String,
    window: EntityId,
    pub(super) seq: u64,
}

/// What `ws` shows on its buttons: whether something is being said, and which reply.
pub(crate) fn state(ws: &Ws, window: EntityId, cx: &App) -> (bool, Option<(String, ReadAloud)>) {
    let talking = ws.workspace.composer.voice_active
        || ws.voice.is_busy()
        || crate::voice_ctrl::active_dictation_count(cx) > 0;
    let Some(c) = cx.try_global::<SpeakController>() else {
        return (talking, None);
    };
    let live = |r: &&Reading| c.active.as_ref().is_some_and(|a| a.seq == r.seq);
    let mine = c
        .manual
        .as_ref()
        .filter(live)
        .filter(|r| r.window == window);
    let reading = mine.map(|r| {
        let state = if c.active.as_ref().is_some_and(|a| a.started) {
            ReadAloud::Speaking
        } else {
            ReadAloud::Preparing
        };
        (r.id.clone(), state)
    });
    (talking || c.active.is_some(), reading)
}

pub(crate) fn available(ws: &Ws, cx: &App) -> bool {
    let io = cx.try_global::<SpeakController>().map(|c| c.io.available);
    !ws.is_live_mode() || io.unwrap_or(audio_out::available)()
}

/// Repaints the buttons of `owner` when they changed.
pub(super) fn refresh(owner: &WeakEntity<Ws>, cx: &mut App) {
    let _ = owner.update(cx, crate::prompt_glue::refresh);
}

/// A chat that left the screen is not read any further, also while the automatic voice is off.
pub(super) fn follow(ws: &Ws, cx: &mut Cx<'_>) {
    let window = cx.entity_id();
    let reads = |c: &SpeakController| c.manual.as_ref().is_some_and(|r| r.window == window);
    if !cx.global::<SpeakController>().active.is_some() || !reads(cx.global::<SpeakController>()) {
        return;
    }
    let client = &cx.global::<Pcg>().0;
    let shown = displayed_tab(ws, client);
    let shown = shown.map(|t| watch_tab(t, shared_connection_id(ws, client)));
    cx.update_global::<SpeakController, _>(|c, _| {
        c.cancel_matching(|s| {
            s.owner.entity_id() == window
                && !shown.as_ref().is_some_and(|w| scope_matches_watched(s, w))
        });
    });
}

/// A click on the button of reply `id`: reads it, or stops when it is the one being read.
pub(crate) fn toggle(ws: &mut Ws, id: &str, full: bool, cx: &mut Cx<'_>) {
    let window = cx.entity_id();
    let (blocked, reading) = state(ws, window, cx);
    if reading.as_ref().is_some_and(|(r, _)| r == id) {
        stop_speaking(cx);
        return crate::prompt_glue::refresh(ws, cx);
    }
    let messages = &ws.workspace.transcript.messages;
    let text = if full {
        full_response(messages, id)
    } else {
        let found = messages.iter().find(|m| m.id == id);
        found.map(|m| m.content.trim().to_owned())
    };
    let Some(text) = text.filter(|t| !t.is_empty() && !blocked) else {
        return;
    };
    if !available(ws, cx) {
        return ws.push_toast(
            s::ASSISTANT_THREAD_READ_ALOUD,
            Some(super::player::NO_OUTPUT_MSG.to_owned()),
            ToastTone::Neutral,
        );
    }
    if !cx.has_global::<Pcg>() || !ws.is_live_online(cx) {
        return ws.push_toast(
            s::ASSISTANT_THREAD_READ_ALOUD,
            Some(OFFLINE_MSG.to_owned()),
            ToastTone::Neutral,
        );
    }
    let client = &cx.global::<Pcg>().0;
    let Some(tab) = displayed_tab(ws, client) else {
        return;
    };
    let shown = watch_tab(tab, shared_connection_id(ws, client));
    let Some(conn) = crate::voice_ctrl::active_conn(ws) else {
        return;
    };
    let scope = JobScope {
        owner: cx.weak_entity(),
        connection_id: shown.connection_id,
        profile: shown.profile.clone(),
        view_id: shown.view_id,
        binding: shown.binding,
        session_id: shown.session_id,
    };
    let job = SpeakJob {
        conn,
        profile: shown.profile,
        text,
        started: None,
    };
    let id = id.to_owned();
    // The voice starts outside this update: its first report may come at once.
    cx.defer(move |cx| {
        let owner = scope.owner.clone();
        if !scope_still_valid(&scope, cx)
            || cx.update_default_global::<SpeakController, _>(|c, _| c.active.is_some())
        {
            return;
        }
        launch((job, scope), cx);
        cx.update_global::<SpeakController, _>(|c, _| {
            c.manual = Some(Reading {
                id,
                window,
                seq: c.seq,
            });
        });
        refresh(&owner, cx);
    });
}

/// Both kinds of playback distinguish waiting for the server from playing buffered audio.
pub(super) fn track_audio(
    owner: WeakEntity<Ws>,
    seq: u64,
    cx: &mut App,
) -> async_channel::Sender<()> {
    let (first, heard) = async_channel::bounded(1);
    cx.spawn(async move |cx| {
        if heard.recv().await.is_ok() {
            cx.update(|cx| {
                let manual = cx.update_global::<SpeakController, _>(|c, _| {
                    if let Some(a) = c.active.as_mut().filter(|a| a.seq == seq) {
                        a.started = true;
                        return c.manual.as_ref().is_some_and(|r| r.seq == seq);
                    }
                    false
                });
                if manual {
                    refresh(&owner, cx);
                }
            });
        }
    })
    .detach();
    first
}
