//! Starts a voice conversation: a live call when the settings ask for one, else normal voice.
//!
//! A live engine that cannot start is never replaced without a word. Which engine is chosen is read
//! once for every conversation the user starts, and never before.

use gpui::Context;
use serde_json::Value;
use wings_i18n::generated::strings as s;
use wings_i18n::voice_live as t;
use wings_protocol::voice_live::session::{Engine, Start, choose};
use wings_shell::model::{ToastItem, ToastTone};

use crate::runtime::sanitize_error_message;
use crate::speech_glue::voice::{TurnSnapshot, turn_snapshot};
use crate::voice_call::LiveCall;
use crate::voice_conv::{self, Talk};
use crate::voice_ctrl::{self, DictationGuard};
use crate::voice_io::{Route, io};
use crate::workspace::WingsWorkspace;

type Ws = WingsWorkspace;
type Cx<'a> = Context<'a, Ws>;

pub(crate) const COMMAND_PREFIX: &str = "voice:";
const NORMAL: &str = "normal";
const AGAIN: &str = "again";
/// One notice about a call at a time.
const TOAST: &str = "voice-live";

/// The window's one conversation. Dropping it closes everything it holds open.
#[derive(Debug)]
pub(crate) enum Conversation {
    /// Waits for the gateway to say how to go on.
    Starting(Box<Starting>),
    Normal(Box<Talk>),
    Live(Box<LiveCall>),
}

/// The chat a conversation belongs to.
#[derive(Clone, Debug)]
pub(crate) struct Place {
    pub(crate) chat: TurnSnapshot,
    generation: u64,
    connection_id: String,
    profile: String,
}

impl Place {
    /// Whether `ws` is currently showing a plain chat page eligible for a voice call.
    pub(crate) fn on_chat_page(ws: &Ws) -> bool {
        ws.shell.active_nav.is_native()
            && !ws.show_connect()
            && !crate::workspace_mutations::group_chat_glue::has_active_room(ws)
    }

    /// Whether `ws` still shows this chat.
    pub(crate) fn is_shown(&self, ws: &Ws) -> bool {
        let view = crate::workspace::draft_store::displayed_view_id(ws);
        ws.live.connection_generation == self.generation
            && ws.workspace.connection_id == self.connection_id
            && ws.workspace.active_profile == self.profile
            && view.is_none_or(|v| v == self.chat.view_id)
            && Self::on_chat_page(ws)
    }

    /// Takes over what a new chat gets with its first message. False for a different chat.
    pub(crate) fn follow(&mut self, now: &TurnSnapshot) -> bool {
        let same = now.view_id == self.chat.view_id
            && (self.chat.stored.is_empty()
                || now.stored == self.chat.stored
                || now.binding == self.chat.binding);
        if same {
            self.chat.stored.clone_from(&now.stored);
            self.chat.binding = now.binding;
        }
        same
    }
}

/// What every conversation starts with.
#[derive(Debug)]
pub(crate) struct Starting {
    pub(crate) id: u64,
    pub(crate) route: Route,
    pub(crate) place: Place,
    pub(crate) busy: DictationGuard,
}

impl Conversation {
    pub(crate) fn place(&self) -> &Place {
        match self {
            Self::Starting(c) => &c.place,
            Self::Normal(c) => &c.place,
            Self::Live(c) => &c.place,
        }
    }
}

/// Starts a conversation in the shown chat. Dictation ends first and keeps its words.
pub(crate) fn start(ws: &mut Ws, cx: &mut Cx<'_>) {
    begin(ws, false, cx);
}

fn begin(ws: &mut Ws, normal: bool, cx: &mut Cx<'_>) {
    if ws.voice.talk.is_some()
        || !Place::on_chat_page(ws)
        || !voice_ctrl::ready_to_record(ws, cx)
        || voice_ctrl::finish_before_talk(ws, cx)
    {
        return;
    }
    let (Some(route), Some(chat)) = (Route::of(ws), turn_snapshot(ws, cx)) else {
        let title = s::NOTIFICATIONS_VOICE_COULD_NOT_START_SESSION;
        ws.push_toast(title, None, ToastTone::Warning);
        return cx.notify();
    };
    ws.shell.dismiss_toast(TOAST);
    voice_ctrl::take_microphone(cx);
    let starting = Starting {
        id: ws.voice.next_id(),
        route,
        place: Place {
            chat,
            generation: ws.live.connection_generation,
            connection_id: ws.workspace.connection_id.clone(),
            profile: ws.workspace.active_profile.clone(),
        },
        busy: DictationGuard::acquire(cx),
    };
    if normal {
        return voice_conv::open(ws, starting, cx);
    }
    let (id, token) = (starting.id, starting.route.conn.token.clone());
    let status = io(cx).live_status(starting.route.clone());
    ws.voice.talk = Some(Conversation::Starting(Box::new(starting)));
    voice_conv::project(ws);
    cx.notify();
    cx.spawn(async move |weak, cx| {
        let status = status.recv().await.unwrap_or_else(|_| Err(String::new()));
        let status = status.map_err(|e| sanitize_error_message(&e, &[&token]));
        let _ = weak.update(cx, |ws, cx| {
            let waits = matches!(&ws.voice.talk, Some(Conversation::Starting(s)) if s.id == id);
            if let Some(Conversation::Starting(starting)) = ws.voice.talk.take_if(|_| waits) {
                decide(ws, *starting, status, Vec::new(), cx);
            }
        });
    })
    .detach();
}

/// Goes on as the gateway's status says. `tried`: engines that did not start in this conversation.
pub(crate) fn decide(
    ws: &mut Ws,
    starting: Starting,
    status: Result<Option<Value>, String>,
    tried: Vec<Engine>,
    cx: &mut Cx<'_>,
) {
    if ws.connection_mode != crate::workspace::ConnectionMode::Connected
        || !starting.place.is_shown(ws)
    {
        drop(starting);
        return voice_conv::closed(ws, cx);
    }
    let status = match status {
        Ok(status) => status.unwrap_or_default(),
        Err(why) => {
            drop(starting);
            let title = s::NOTIFICATIONS_VOICE_COULD_NOT_START_SESSION;
            return refuse(ws, title, why, cx);
        }
    };
    let failed = tried.last().copied();
    match choose(&status, &tried) {
        Start::Normal { instead_of } => {
            if let Some(engine) = failed.or(instead_of) {
                tell_fallback(ws, engine, s::REDESIGN_VOICE_KINDS_CHAT_OPTION);
            }
            voice_conv::open(ws, starting, cx);
        }
        Start::Live {
            engine,
            auto,
            instead_of,
        } => {
            if let Some(first) = failed.or(instead_of) {
                tell_fallback(ws, first, t::engine(engine.id()));
            }
            let auto = auto.then_some((status, tried));
            crate::voice_call::open(ws, starting, engine, auto, cx);
        }
        Start::Refused { engine, why } => {
            drop(starting);
            let name = t::engine(engine.id());
            let why = why.unwrap_or_else(|| t::not_supported(name));
            refuse(ws, &t::could_not_start(name), why, cx);
        }
    }
}

fn tell_fallback(ws: &mut Ws, engine: Engine, next: &str) {
    let name = t::engine(engine.id());
    let text = if engine.supported() {
        t::auto_fallback(name, engine.vendor(), next)
    } else {
        t::auto_not_supported(name, next)
    };
    ws.push_toast(&text, None, ToastTone::Warning);
}

fn show(ws: &mut Ws, title: &str, why: String, button: (&str, &str), cx: &mut Cx<'_>) {
    let command = format!("{COMMAND_PREFIX}{}", button.1);
    let mut toast = ToastItem::new(TOAST, title, ToastTone::Warning).with_action(button.0, command);
    toast.message = Some(why).filter(|w| !w.is_empty());
    ws.shell.dismiss_toast(TOAST);
    ws.shell.push_toast(toast);
    cx.notify();
}

/// Says that no call came about, and offers normal voice.
pub(crate) fn refuse(ws: &mut Ws, title: &str, why: String, cx: &mut Cx<'_>) {
    voice_conv::closed(ws, cx);
    show(ws, title, why, (t::USE_NORMAL, NORMAL), cx);
}

/// Says why a call ended by itself, and offers another one.
pub(crate) fn ended(ws: &mut Ws, why: String, cx: &mut Cx<'_>) {
    voice_conv::closed(ws, cx);
    let again = (s::NOTIFICATIONS_VOICE_LIVE_CALL_AGAIN, AGAIN);
    show(ws, s::NOTIFICATIONS_VOICE_LIVE_ENDED, why, again, cx);
}

/// Runs the button of one of these notices.
pub(crate) fn run(ws: &mut Ws, command: &str, cx: &mut Cx<'_>) {
    begin(ws, command == NORMAL, cx);
}

#[cfg(test)]
#[path = "voice_safety_tests.rs"]
mod safety_tests;
#[cfg(test)]
#[path = "voice_call_tests.rs"]
mod tests;
