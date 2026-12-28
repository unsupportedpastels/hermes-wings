//! Vendor logos for the Connect card, shared by every window: one request per app, kept for as long
//! as the app runs. An app without a logo keeps its first letter.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{BorrowAppContext, Context, DevicePixels, Global, RenderImage, SvgRenderer, SvgSize};
use gpui::{WeakEntity, size};
use wings_protocol::marketplace::app_logo::{fetch_app_logo_async, is_plain_svg};

use crate::live_bridge::run_off_thread;
use crate::upstream::bridge_ops::themes::{network_denied, run_proto};
use crate::workspace::WingsWorkspace as Ws;

/// Drawn at 24 px, on displays up to four times as dense.
const SIDE: i32 = 96;
const MAX_LOGOS: usize = 128;
const RETRY_AFTER: Duration = Duration::from_secs(600);

type Fetch = Arc<dyn Fn(String) -> Option<Vec<u8>> + Send + Sync>;

#[derive(Default)]
struct AppLogos {
    ready: HashMap<String, Arc<RenderImage>>,
    /// Who waits for each request under way.
    asked: HashMap<String, Vec<WeakEntity<Ws>>>,
    failed: HashMap<String, Instant>,
}

impl Global for AppLogos {}

fn fetch(slug: String) -> Option<Vec<u8>> {
    if network_denied() {
        return None;
    }
    run_proto(fetch_app_logo_async(slug)).ok()
}

fn draw(renderer: &SvgRenderer, bytes: &[u8]) -> Option<Arc<RenderImage>> {
    if !is_plain_svg(bytes) {
        return None;
    }
    let svg = renderer.parse_svg(bytes).ok()?;
    let side = DevicePixels(SIDE);
    let drawn = renderer.render_parsed(&svg, SvgSize::ExactSize(size(side, side)));
    drawn.ok()
}

/// Gives the cards on show the logos that are here and asks once for the others.
pub(crate) fn sync(ws: &mut Ws, cx: &mut Context<Ws>) {
    let fetch: Fetch = Arc::new(fetch);
    sync_with(ws, &fetch, cx);
}

fn sync_with(ws: &mut Ws, fetch: &Fetch, cx: &mut Context<Ws>) {
    let transcript = &mut ws.workspace.transcript;
    let cards = transcript.messages.iter().flat_map(|m| &m.connections);
    let logos = &transcript.connection_ui.logos;
    let missing: HashSet<String> = cards
        .flat_map(|c| c.vendor_logos())
        .filter(|app| !logos.contains_key(*app))
        .map(str::to_owned)
        .collect();
    if missing.is_empty() {
        return;
    }
    let me = cx.weak_entity();
    let ask = cx.update_default_global::<AppLogos, _>(|all, _| {
        let mut ask = Vec::new();
        for app in missing {
            if let Some(logo) = all.ready.get(&app) {
                let logos = &mut transcript.connection_ui.logos;
                logos.insert(app, Arc::clone(logo));
            } else if let Some(waiting) = all.asked.get_mut(&app) {
                if !waiting.contains(&me) {
                    waiting.push(me.clone());
                }
            } else if all.ready.len() + all.asked.len() < MAX_LOGOS
                && all
                    .failed
                    .get(&app)
                    .is_none_or(|at| at.elapsed() > RETRY_AFTER)
            {
                all.asked.insert(app.clone(), vec![me.clone()]);
                ask.push(app);
            }
        }
        ask
    });
    for app in ask {
        let (fetch, renderer, slug) = (Arc::clone(fetch), cx.svg_renderer(), app.clone());
        cx.spawn(async move |_, cx| {
            let work = move || draw(&renderer, &fetch(slug)?);
            let logo = run_off_thread("wings-app-logo", work).await.flatten();
            cx.update(|cx| finish(app, logo, cx));
        })
        .detach();
    }
}

fn finish(app: String, logo: Option<Arc<RenderImage>>, cx: &mut gpui::App) {
    let waiting = cx.update_global::<AppLogos, _>(|all, _| {
        match &logo {
            Some(logo) => _ = all.ready.insert(app.clone(), Arc::clone(logo)),
            None => _ = all.failed.insert(app.clone(), Instant::now()),
        }
        all.asked.remove(&app).unwrap_or_default()
    });
    let Some(logo) = logo else {
        return;
    };
    for ws in waiting {
        let _ = ws.update(cx, |ws, cx| {
            let logos = &mut ws.workspace.transcript.connection_ui.logos;
            logos.insert(app.clone(), Arc::clone(&logo));
            cx.notify();
        });
    }
}

#[cfg(test)]
#[path = "app_logos_tests.rs"]
mod tests;
