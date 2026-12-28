//! Reads what the open model picker shows about local models.
//!
//! The gateway sends no event for a download or a model being loaded. Opening the picker asks once
//! for both; it asks again only while something moves, only what moves, and never while it is
//! closed or the app is in the background. A gateway without these addresses is asked once.
use std::time::Duration;

use gpui::{BorrowAppContext, Context, Task};
use wings_composer::local_models::{LOCAL_PROVIDER, LocalDownload};
use wings_composer::model::ComposerMenu;
use wings_i18n::generated::function_signature;
use wings_protocol::core::local_models::{
    self as api, LocalStatus, LocalSuggestion, parse_jobs, parse_status, parse_suggestion,
};
use wings_protocol::http_proxy::{HttpProxyClient, ProxyRequest};

use crate::globals::ProtocolClientGlobal;
use crate::live_bridge::run_off_thread;
use crate::live_rest::{percent_encode, shared_runtime};
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::workspace_actions::session_actions::project_crud::open_terminal_glue;

/// How often something that moves is read (Desktop: 0.7 s downloads, 2 s loading).
pub(super) const MOVING: Duration = Duration::from_secs(2);
/// How long to wait before looking whether the app is in front again.
const BEHIND: Duration = Duration::from_secs(5);
const SETUP_TEXT: &str = "shell.modelMenu.localSetup.text";

/// The Settings page where a local model is set up.
pub(super) const SETUP_ROUTE: &str = "/settings?tab=providers&pview=local";

pub(super) fn is_local_provider(slug: &str) -> bool {
    slug.trim().eq_ignore_ascii_case(LOCAL_PROVIDER)
}

/// What is known about the gateway's machine, for one connection.
#[derive(Debug, Default)]
pub(super) struct LocalReads {
    generation: u64,
    /// The gateway has no such addresses.
    missing: bool,
    /// The model to offer, once the catalog was read.
    suggestion: Option<Option<LocalSuggestion>>,
    task: Option<Task<()>>,
}

impl Clone for LocalReads {
    /// A copy of the picker's state does not read.
    fn clone(&self) -> Self {
        Self {
            generation: self.generation,
            missing: self.missing,
            suggestion: self.suggestion.clone(),
            task: None,
        }
    }
}

/// What to ask for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Ask {
    status: bool,
    jobs: bool,
    /// The catalog, if the status shows no model.
    catalog: bool,
}

#[derive(Default)]
struct Answer {
    missing: bool,
    status: Option<LocalStatus>,
    jobs: Option<Vec<LocalDownload>>,
    suggestion: Option<Option<LocalSuggestion>>,
}

fn get(client: &HttpProxyClient, path: &str, query: &str) -> Result<Vec<u8>, u16> {
    let request = ProxyRequest {
        method: "GET".into(),
        path: path.into(),
        query: Some(query.to_owned()),
        ..Default::default()
    };
    let (client, (tx, rx)) = (client.clone(), std::sync::mpsc::sync_channel(1));
    shared_runtime().ok_or(0u16)?.spawn(async move {
        let reply = client.forward_async_with_limit(&request, api::MAX_BYTES);
        let _ = tx.send(reply.await);
    });
    let reply = rx.recv().map_err(|_| 0u16)?.map_err(|_| 0u16)?;
    match reply.status {
        200..=299 => Ok(reply.body),
        status => Err(status),
    }
}

fn read(client: &HttpProxyClient, query: &str, ask: Ask) -> Answer {
    let mut out = Answer::default();
    if ask.status {
        match get(client, api::STATUS_PATH, query) {
            Ok(body) => out.status = parse_status(&body),
            Err(404 | 405 | 501) => {
                out.missing = true;
                return out;
            }
            Err(_) => {}
        }
    }
    if ask.jobs {
        out.jobs = get(client, api::JOBS_PATH, query)
            .ok()
            .and_then(|b| parse_jobs(&b));
    }
    if ask.catalog && out.status.as_ref().is_some_and(|s| !s.has_models) {
        let body = get(client, api::CATALOG_PATH, query);
        out.suggestion = body.ok().map(|b| parse_suggestion(&b));
    }
    out
}

fn offer_text(model: &LocalSuggestion) -> Option<String> {
    let (_, sentence) = function_signature(SETUP_TEXT)?.split_once("=>")?;
    let sentence = sentence.trim().replace("{size}", &model.size);
    Some(sentence.replace("{model}", &model.name))
}

/// Starts reading for a picker that just opened.
pub(super) fn open(ws: &mut WingsWorkspace, cx: &mut Context<WingsWorkspace>) {
    let generation = ws.live.connection_generation;
    let local = open_terminal_glue::is_local_connection(ws);
    let client = ws.secondary.upstream().http_client();
    let reads = &mut ws.live.project_cache.picker.local;
    if reads.generation != generation {
        *reads = LocalReads {
            generation,
            ..LocalReads::default()
        };
        ws.workspace.composer.model_picker.p2.local = Default::default();
    }
    let reads = &mut ws.live.project_cache.picker.local;
    reads.task = None;
    let Some(client) = client.filter(|_| ws.connection_mode == ConnectionMode::Connected) else {
        return;
    };
    if reads.missing {
        return;
    }
    let mut ask = Ask {
        status: true,
        jobs: true,
        // Another machine's hardware is not this computer's.
        catalog: local && reads.suggestion.is_none(),
    };
    let query = format!("profile={}", percent_encode(&ws.workspace.active_profile));
    reads.task = Some(cx.spawn(async move |weak, cx| {
        loop {
            let (proxy, asked) = (client.clone(), query.clone());
            let answer =
                run_off_thread("wings-local-models", move || read(&proxy, &asked, ask)).await;
            let Some(answer) = answer else { return };
            let Ok(Some(next)) = weak.update(cx, |ws, cx| apply(ws, answer, cx)) else {
                return;
            };
            ask = next;
            cx.background_executor().timer(MOVING).await;
            while !cx.update(|cx| cfg!(test) || cx.active_window().is_some()) {
                cx.background_executor().timer(BEHIND).await;
            }
        }
    }));
}

/// Stops reading. What moved is forgotten, so the next opening shows nothing old.
pub(super) fn close(ws: &mut WingsWorkspace) {
    ws.live.project_cache.picker.local.task = None;
    let shown = &mut ws.workspace.composer.model_picker.p2.local;
    shown.loading.clear();
    shown.downloads.clear();
}

/// Shows an answer and says what is worth asking again.
fn apply(ws: &mut WingsWorkspace, answer: Answer, cx: &mut Context<WingsWorkspace>) -> Option<Ask> {
    let reads = &mut ws.live.project_cache.picker.local;
    if answer.missing {
        reads.missing = true;
        return None;
    }
    if answer.suggestion.is_some() {
        reads.suggestion = answer.suggestion;
    }
    let shown = &mut ws.workspace.composer.model_picker.p2.local;
    let before = shown.clone();
    if let Some(jobs) = answer.jobs {
        shown.downloads = jobs;
    }
    if let Some(status) = answer.status {
        shown.loading = status.loading;
        let model = reads.suggestion.as_ref().and_then(Option::as_ref);
        shown.offer = model.filter(|_| !status.has_models).and_then(offer_text);
    }
    let landed = before.downloads.len() > shown.downloads.len();
    let next = Ask {
        // A finished download may be the first model, which retires the offer.
        status: !shown.loading.is_empty() || landed,
        jobs: shown.downloads.iter().any(|d| !d.paused),
        catalog: false,
    };
    if *shown != before {
        cx.notify();
    }
    if landed && cx.has_global::<ProtocolClientGlobal>() {
        cx.update_global::<ProtocolClientGlobal, _>(|g, _| g.0.load_models());
    }
    let open = ws.workspace.composer.open_menu == ComposerMenu::Model;
    (open && (next.status || next.jobs)).then_some(next)
}

#[cfg(test)]
#[path = "picker_usage_local_tests.rs"]
mod tests;
