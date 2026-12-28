//! What the gateway says about live voice: which engine a call uses, and the short-lived token for
//! it. The provider's key never leaves the gateway. Calls block.

use std::fmt;

use serde_json::{Value, json};

use super::{Fragment, Speaker, clip, squash};
use crate::api::Connection;
use crate::http_proxy::{HttpProxyClient, ProxyError, ProxyRequest};
use crate::tts::profile_query;

const STATUS_PATH: &str = "/api/audio/voice-live/status";
pub(crate) const SESSION_PATH: &str = "/api/audio/voice-live/session";
const HISTORY_TURNS: usize = 24;
const HISTORY_CHARS: usize = 6_000;
const TURN_CHARS: usize = 1_200;
const GAP_NOTE: &str = "[a longer turn after this one is left out]";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Engine {
    Gpt,
    Grok,
    Gemini,
    ElevenLabs,
}

impl Engine {
    pub const ALL: [Self; 4] = [Self::Gpt, Self::Grok, Self::Gemini, Self::ElevenLabs];

    pub const fn id(self) -> &'static str {
        match self {
            Self::Gpt => "gpt-live",
            Self::Grok => "grok-live",
            Self::Gemini => "gemini-live",
            Self::ElevenLabs => "elevenlabs-live",
        }
    }

    pub fn parse(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|e| e.id() == id)
    }

    /// Whose account a call runs on.
    pub const fn vendor(self) -> &'static str {
        match self {
            Self::Gpt => "OpenAI",
            Self::Grok => "xAI",
            Self::Gemini => "Google",
            Self::ElevenLabs => "ElevenLabs",
        }
    }

    /// Whether Wings speaks this engine's protocol. OpenAI's needs WebRTC.
    pub const fn supported(self) -> bool {
        !matches!(self, Self::Gpt)
    }
}

/// How a started conversation runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Start {
    /// Normal voice. `instead_of`: the engine Auto would have taken.
    Normal { instead_of: Option<Engine> },
    /// A live call. `instead_of`: the engine Auto would have taken first.
    Live {
        engine: Engine,
        auto: bool,
        instead_of: Option<Engine>,
    },
    /// The chosen engine cannot run. `why`: the gateway's reason, or none when Wings lacks it.
    Refused { engine: Engine, why: Option<String> },
}

/// Decides how a conversation starts from the gateway's status. `tried`: engines Auto gave up on in
/// this conversation.
pub fn choose(status: &Value, tried: &[Engine]) -> Start {
    let named = |key: &str| status[key].as_str().unwrap_or_default();
    let ready = |e: Engine| status["engines"][e.id()]["available"] == true;
    let selected = if status["selected"].is_null() {
        named("mode")
    } else {
        named("selected")
    };
    if let Some(engine) = Engine::parse(selected) {
        if engine.supported() && ready(engine) {
            return Start::Live {
                engine,
                auto: false,
                instead_of: None,
            };
        }
        let reason = status["engines"][engine.id()]["reason"].as_str();
        let why = engine
            .supported()
            .then(|| reason.unwrap_or_default().to_owned());
        return Start::Refused { engine, why };
    }
    if selected != "auto" {
        return Start::Normal { instead_of: None };
    }
    // Auto never starts ElevenLabs: its key is often there for read-aloud only.
    let first = Engine::parse(named("mode")).filter(|e| !tried.contains(e));
    let auto_ok =
        |e: Engine| matches!(e, Engine::Grok | Engine::Gemini) && ready(e) && !tried.contains(&e);
    let next = first.filter(|&e| auto_ok(e)).or_else(|| {
        [Engine::Grok, Engine::Gemini]
            .into_iter()
            .find(|&e| auto_ok(e))
    });
    let instead_of = first.filter(|f| Some(*f) != next);
    match next {
        Some(engine) => Start::Live {
            engine,
            auto: true,
            instead_of,
        },
        None => Start::Normal { instead_of },
    }
}

fn call(
    conn: &Connection,
    profile: Option<&str>,
    method: &str,
    path: &str,
    body: Option<&Value>,
) -> Result<(u16, Value), ProxyError> {
    let request = ProxyRequest {
        method: method.into(),
        path: path.into(),
        query: profile_query(profile)?,
        content_type: body.map(|_| "application/json".into()),
        body: body.map(|b| b.to_string().into_bytes()).unwrap_or_default(),
        ..Default::default()
    };
    let reply = HttpProxyClient::new(conn.clone())?.forward(&request)?;
    Ok((
        reply.status,
        serde_json::from_slice(&reply.body).unwrap_or_default(),
    ))
}

/// Reads which engine is chosen and which can start. `None` on a gateway without live voice.
pub fn fetch_status(conn: &Connection, profile: Option<&str>) -> Result<Option<Value>, ProxyError> {
    match call(conn, profile, "GET", STATUS_PATH, None)? {
        (200, body) if body["ok"] == true => Ok(Some(body)),
        (200 | 404 | 405, _) => Ok(None),
        (status, _) => Err(ProxyError::HttpStatus(status)),
    }
}

/// Text turns the voice model starts from.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct History(Vec<(Speaker, String)>);

impl History {
    /// The newest turns that fit. One too long for what is left is skipped, and the turn before it
    /// says so.
    pub fn of_chat(turns: &[(Speaker, String)]) -> Self {
        let (mut out, mut room, mut skipped) = (Vec::new(), HISTORY_CHARS, false);
        for (speaker, text) in turns.iter().rev() {
            if out.len() >= HISTORY_TURNS {
                break;
            }
            let clean = squash(text);
            let mut text = clip(&clean, TURN_CHARS).to_owned();
            if text.is_empty() {
                continue;
            }
            if skipped {
                text = format!("{text} {GAP_NOTE}");
            }
            let length = text.chars().count();
            if length > room {
                skipped = !out.is_empty();
                continue;
            }
            skipped = false;
            room -= length;
            out.push((*speaker, text));
        }
        out.reverse();
        Self(out)
    }

    pub(super) fn of_call(window: &[Fragment]) -> Self {
        let mut turns: Vec<(Speaker, String)> = Vec::new();
        for f in window {
            match turns.last_mut() {
                Some(last) if last.0 == f.speaker => last.1.push_str(&f.text),
                _ => turns.push((f.speaker, f.text.clone())),
            }
        }
        Self::of_chat(&turns)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn to_value(&self) -> Value {
        let message = |(speaker, text): &(Speaker, String)| {
            let (role, kind) = match speaker {
                Speaker::User => ("user", "input_text"),
                Speaker::Voice => ("assistant", "output_text"),
            };
            json!({"type": "message", "role": role, "content": [{"type": kind, "text": text}]})
        };
        self.0.iter().map(message).collect()
    }
}

/// A request for a token.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Mint {
    pub history: History,
    pub resume: Option<String>,
    pub model: Option<String>,
    pub voice: Option<String>,
    pub no_search: bool,
}

/// What a call connects with. The token stays in memory and is never printed.
#[derive(Clone)]
pub struct Grant {
    pub engine: Engine,
    pub(super) token: String,
    pub(super) url: String,
    pub(super) setup: Value,
    pub(super) model: String,
    pub(super) voice: String,
    pub(super) greeting: String,
    /// The gateway moved the call to another credential, and why.
    pub fallback: Option<Fallback>,
}

impl Grant {
    /// Values that must never leave the provider thread in an error or close reason.
    pub(super) fn secrets(&self) -> Vec<String> {
        let mut out = Vec::new();
        if !self.token.is_empty() {
            out.push(self.token.clone());
        }
        if let Ok(url) = url::Url::parse(&self.url) {
            if let Some(query) = url.query().filter(|q| !q.is_empty()) {
                out.push(query.to_owned());
            }
            for (_, value) in url.query_pairs() {
                if !value.is_empty() {
                    out.push(value.into_owned());
                }
            }
        }
        out
    }
}

impl fmt::Debug for Grant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Grant")
            .field("engine", &self.engine)
            .finish_non_exhaustive()
    }
}

/// A call that runs on another credential than the one tried first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fallback {
    pub quota: bool,
    pub to_nous: bool,
    pub from_key: bool,
}

fn refusal(body: &Value) -> Option<String> {
    let detail = &body["detail"];
    let text = detail.as_str().or_else(|| detail["message"].as_str())?;
    Some(squash(text)).filter(|t| !t.is_empty())
}

/// Asks the gateway for a token. The error is a sentence for the user.
pub fn mint(
    conn: &Connection,
    profile: Option<&str>,
    engine: Engine,
    wanted: &Mint,
) -> Result<Grant, String> {
    let mut body = json!({"engine": engine.id()});
    if let Some(handle) = &wanted.resume {
        body["resume_handle"] = json!(handle);
    } else if !wanted.history.is_empty() {
        body["history"] = wanted.history.to_value();
    }
    for (key, value) in [("model", &wanted.model), ("voice", &wanted.voice)] {
        if let Some(value) = value.as_ref().filter(|v| !v.is_empty()) {
            body[key] = json!(value);
        }
    }
    if wanted.no_search {
        body["no_search"] = json!(true);
    }
    let (status, reply) =
        call(conn, profile, "POST", SESSION_PATH, Some(&body)).map_err(|e| e.to_string())?;
    if status != 200 || reply["ok"] != true {
        let plain = || format!("{} could not be reached ({status}).", engine.vendor());
        let why = refusal(&reply).unwrap_or_else(plain);
        let token = reply["token"].as_str().unwrap_or_default();
        let clean = if token.is_empty() {
            why
        } else {
            crate::core::Client::scrub_literals(&why, &[token], false)
        };
        return Err(crate::core::Client::redact_credential_shapes(&clean));
    }
    read_grant(engine, &reply).ok_or_else(|| format!("{} sent no usable session.", engine.vendor()))
}

fn read_grant(engine: Engine, reply: &Value) -> Option<Grant> {
    let text = |key: &str| reply[key].as_str().unwrap_or_default().trim().to_owned();
    let url = text(if engine == Engine::Gemini {
        "ws_url"
    } else {
        "url"
    });
    let moved = &reply["auth_fallback"];
    let grant = Grant {
        engine,
        token: text("token"),
        url,
        setup: reply["session_update"].clone(),
        model: text("model"),
        voice: text("voice"),
        greeting: text("greeting"),
        fallback: moved.is_object().then(|| Fallback {
            quota: moved["reason"] == "quota",
            to_nous: moved["to"] == "nous",
            from_key: moved["from"] == "api_key",
        }),
    };
    let ready = if engine == Engine::Gemini {
        !grant.model.is_empty()
    } else {
        grant.setup.is_object()
    };
    (ready && !grant.token.is_empty() && !grant.url.is_empty()).then_some(grant)
}

#[cfg(test)]
#[path = "session_tests.rs"]
mod tests;
