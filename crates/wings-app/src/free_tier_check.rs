//! The browser check the account service can ask for before a free session starts
//! (`electron/challenge-window.ts`).
//!
//! The page belongs to the portal. It loads out of sight in a web view with storage of its own and
//! neither a bridge nor a way to the gateway, held to the portal's address. It says how it stands
//! in the fragment of its address and is shown only when it asks for the person. The gateway is
//! told how it ended and decides by itself whether the free session starts.

use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};
use wings_ui::scale::px;

use gpui::{
    App, BorrowAppContext, Bounds, Context, Div, InteractiveElement, ParentElement, Pixels,
    StatefulInteractiveElement, Styled, Window, canvas, div,
};
use serde_json::{Value, json};
use wings_i18n::host_bridge as copy;
use wings_icons::generated::Icon;
use wings_ui::Theme;
use wings_ui::controls::icon_button;
use wings_ui::focus::deferred_scrim_with_dismiss;
use wings_ui::z_order::{MODAL_CONTENT, deferred_layer};
use wings_webview::backend::BrowserHost;
use wings_webview::challenge_page::{may_load, on_portal, phase};
use wings_webview::guards::{backend_available, real_web_view_denied};
use wings_webview::preview_host::PreviewWebViewHost;

use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_bridge_helpers::{HostOpReplyTarget, deliver_host_op_reply};
use crate::workspace::WingsWorkspace;

type Ws = WingsWorkspace;

const PORTAL: &str = "https://portal.nousresearch.com";
/// Its own storage, apart from the browser pane's.
const PARTITION_PROFILE: &str = "hermes-challenge";
const WIDTH: f32 = 520.0;
const HEIGHT: f32 = 720.0;
const TITLE_HEIGHT: f32 = 40.0;
/// While hidden nobody can see it hang.
const HIDDEN_LIMIT: Duration = Duration::from_secs(90);
const TICKET_LIFE: Duration = Duration::from_secs(600);
/// Long enough to read how it ended.
const DONE_LINGER: Duration = Duration::from_millis(1500);
const FAILED_LINGER: Duration = Duration::from_secs(20);
const TICK: Duration = Duration::from_millis(250);
/// A check that was closed or ruled on does not come back for the same ticket.
const REMEMBER: Duration = Duration::from_secs(600);

/// One request to clear a check.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Request {
    url: String,
    /// Off for a check the service only measures with: never shown.
    required: bool,
    attempt: u64,
    life: Duration,
}

impl Request {
    /// `expiresIn` comes from the page, `expires_in` from the gateway's event.
    fn read(value: &Value) -> Option<Self> {
        let url = value["url"].as_str().filter(|url| url.len() <= 2048)?;
        let life = value["expiresIn"].as_f64().or(value["expires_in"].as_f64());
        let life = life.filter(|s| s.is_finite() && *s > 0.0);
        Some(Self {
            url: url.to_owned(),
            required: value["required"] != false,
            attempt: value["attempt"].as_u64().unwrap_or(0),
            life: life.map_or(TICKET_LIFE, |s| {
                Duration::from_secs_f64(s.clamp(30.0, 900.0))
            }),
        })
    }

    fn key(&self) -> (String, bool, u64) {
        (self.url.clone(), self.required, self.attempt)
    }
}

/// Who waits for the outcome.
enum Asker {
    Page(HostOpReplyTarget, String),
    Gateway(String, String),
}

struct Running {
    request: Request,
    askers: Vec<Asker>,
    view: PreviewWebViewHost,
    shown: bool,
    deadline: Instant,
    /// Where the page was last put, and whether it can be seen there.
    placed: Option<(Bounds<Pixels>, bool)>,
    /// The outcome once known, while its page is still read.
    ending: Option<&'static str>,
}

#[derive(Default)]
pub(crate) struct FreeTierCheck {
    running: Option<Running>,
    settled: HashMap<(String, bool, u64), (&'static str, Instant)>,
}

impl FreeTierCheck {
    /// Whether the check covers the window.
    pub(crate) fn is_shown(&self) -> bool {
        self.running.as_ref().is_some_and(|running| running.shown)
    }

    #[cfg(test)]
    pub(crate) fn placed_visible(&self) -> Option<bool> {
        self.running.as_ref()?.placed.map(|(_, visible)| visible)
    }

    /// Synchronizes bottom-corner clipping on the active verification webview.
    pub(crate) fn sync_corner_clip(&mut self, radius_pt: f32) {
        let Some(running) = &mut self.running else {
            return;
        };
        let (r, mask) = if running.shown {
            (radius_pt, wings_webview::events::CornerMask::BOTTOM)
        } else {
            (0.0, wings_webview::events::CornerMask::NONE)
        };
        if let Some(backend) = running.view.backend_mut() {
            backend.set_corner_clip(r, mask);
        }
    }
}

fn portal() -> String {
    let own = std::env::var("HERMES_PORTAL_BASE_URL").ok();
    let own = own.filter(|v| !v.trim().is_empty());
    own.map_or_else(|| PORTAL.to_owned(), |v| v.trim().to_owned())
}

/// The page asked for a check through the bridge.
pub(crate) fn from_page(
    ws: &mut Ws,
    args: &[Value],
    (target, id): (HostOpReplyTarget, &str),
    window: &mut Window,
    cx: &mut Context<Ws>,
) {
    let asker = Asker::Page(target, id.to_owned());
    run(ws, args.first().unwrap_or(&Value::Null), asker, window, cx);
}

/// The gateway asked for one.
pub(crate) fn from_event(ws: &mut Ws, event: &Value, window: &mut Window, cx: &mut Context<Ws>) {
    if event["replayed"] == true {
        return;
    }
    let Some(client) = cx.try_global::<Pcg>().map(|g| &g.0) else {
        return;
    };
    let own = client.profile().to_owned();
    let profile = event["profile"].as_str().filter(|p| !p.is_empty());
    let asker = Asker::Gateway(
        client.gateway_url().unwrap_or_default().to_owned(),
        profile.map_or(own, str::to_owned),
    );
    run(ws, &event["payload"], asker, window, cx);
}

fn run(ws: &mut Ws, raw: &Value, asker: Asker, window: &mut Window, cx: &mut Context<Ws>) {
    let request = Request::read(raw);
    let portal = portal();
    let allowed = |r: &Request| may_load(&r.url, &portal);
    let Some(request) = request.filter(allowed) else {
        return answer(ws, raw, vec![asker], "refused", cx);
    };
    if !backend_available() && !real_web_view_denied() {
        return answer(ws, raw, vec![asker], "unsupported", cx);
    }
    let check = &mut ws.live.free_tier_check;
    check.settled.retain(|_, (_, at)| at.elapsed() < REMEMBER);
    if let Some((outcome, _)) = check.settled.get(&request.key()) {
        let outcome = *outcome;
        return answer(ws, raw, vec![asker], outcome, cx);
    }
    if let Some(running) = &mut check.running {
        if running.request.key() == request.key() {
            return running.askers.push(asker);
        }
        // A newer attempt replaces the one before it.
        finish(ws, "closed", cx);
    }
    let mut view = PreviewWebViewHost::new().with_profile(Some(PARTITION_PROFILE.to_owned()));
    if view
        .open_with_host(&request.url, host(portal), window, cx)
        .is_err()
    {
        return answer(ws, raw, vec![asker], "error", cx);
    }
    ws.live.free_tier_check.running = Some(Running {
        deadline: Instant::now() + HIDDEN_LIMIT,
        request,
        askers: vec![asker],
        view,
        shown: false,
        placed: None,
        ending: None,
    });
    cx.notify();
    cx.spawn_in(window, async move |ws, cx| {
        loop {
            cx.background_executor().timer(TICK).await;
            let on = ws.update(cx, |ws, cx| step(ws, Instant::now(), cx));
            if !on.unwrap_or(false) {
                return;
            }
        }
    })
    .detach();
}

/// Hands nothing over: no other app, no download, no address off the portal.
fn host(portal: String) -> BrowserHost {
    let mut host = if real_web_view_denied() {
        BrowserHost::recording(Default::default(), Default::default(), None)
    } else {
        BrowserHost::system(Rc::new(|_| {}))
    };
    host.open_external = Rc::new(|_| {});
    host.choose_download_path = Rc::new(|_| None);
    host.block_navigation = Some(Rc::new(move |url| !on_portal(url, &portal)));
    host
}

/// Looks where the page stands; `false` once it is over.
fn step(ws: &mut Ws, now: Instant, cx: &mut Context<Ws>) -> bool {
    let Some(running) = &mut ws.live.free_tier_check.running else {
        return false;
    };
    if now >= running.deadline {
        let outcome = running.ending.unwrap_or("timeout");
        finish(ws, outcome, cx);
        return false;
    }
    if running.ending.is_some() {
        return true;
    }
    let _ = running.view.drain_events();
    let url = running.view.nav_state().url;
    // Nothing is loaded yet.
    if url.is_empty() || url == "about:blank" {
        return true;
    }
    if !on_portal(&url, &portal()) {
        finish(ws, "failed", cx);
        return false;
    }
    match (phase(&url), running.shown) {
        ("interactive", _) if !running.request.required => finish(ws, "failed", cx),
        ("interactive", false) => {
            running.shown = true;
            running.deadline = now + running.request.life;
            cx.notify();
            return true;
        }
        ("done", true) => {
            (running.ending, running.deadline) = (Some("done"), now + DONE_LINGER);
            return true;
        }
        ("failed", true) => {
            (running.ending, running.deadline) = (Some("failed"), now + FAILED_LINGER);
            return true;
        }
        ("done", false) => finish(ws, "done", cx),
        ("failed", false) => finish(ws, "failed", cx),
        _ => return true,
    }
    false
}

fn finish(ws: &mut Ws, outcome: &'static str, cx: &mut Context<Ws>) {
    let check = &mut ws.live.free_tier_check;
    let Some(mut running) = check.running.take() else {
        return;
    };
    running.view.close();
    if !matches!(outcome, "timeout" | "error") {
        let ended = (outcome, Instant::now());
        check.settled.insert(running.request.key(), ended);
    }
    let raw = json!({ "url": running.request.url, "attempt": running.request.attempt });
    answer(ws, &raw, running.askers, outcome, cx);
    cx.notify();
}

#[cfg(test)]
pub(crate) fn finish_for_test(ws: &mut Ws, outcome: &'static str, cx: &mut Context<Ws>) {
    finish(ws, outcome, cx);
}

fn answer(ws: &Ws, raw: &Value, askers: Vec<Asker>, outcome: &'static str, cx: &mut App) {
    for asker in askers {
        match asker {
            // The page tells the gateway itself.
            Asker::Page(target, id) => {
                let reply = json!(outcome);
                deliver_host_op_reply(&ws.secondary, Some(target), &id, reply, cx);
            }
            Asker::Gateway(address, profile) => {
                let params = json!({
                    "profile": profile,
                    "url": raw["url"],
                    "attempt": raw["attempt"].as_u64().unwrap_or(0),
                    "outcome": outcome,
                });
                cx.update_global::<Pcg, _>(|g, _| {
                    if g.0.gateway_url() == Some(address.as_str()) {
                        // A hint. A gateway without the call finds out by asking the portal.
                        let _ =
                            g.0.agent_rpc(Some(&profile), "free_tier.challenge_result", params);
                    }
                });
            }
        }
    }
}

fn cover_opts(bounds: Option<Bounds<Pixels>>) -> crate::menu_gate::WebCover {
    crate::menu_gate::WebCover {
        bounds,
        exclude: crate::menu_gate::FREE_TIER_SELF,
        include_toasts: true,
    }
}

/// On macOS (`NativeView` beneath Metal at `MODAL_CONTENT = 130`), overlays strictly above 130
/// paint cleanly on top without hiding; only hide for `device_consent`, secret prompts, and
/// same-tier (`<= 130`) modals. On Windows/Linux child windows, check full `WEB_COVER`.
fn is_native_covered(ws: &Ws, cx: &App) -> bool {
    if ws.live.free_tier_check.is_shown() {
        crate::menu_gate::any_native_sheet_cover(ws, cx, crate::menu_gate::FREE_TIER_SELF)
    } else {
        ws.live.secret_prompts.is_open() || crate::device_consent::is_shown(ws, cx)
    }
}

/// Where the page is a window of its own (Windows/Linux), it does not follow the layout by itself.
fn place(ws: &mut Ws, bounds: Bounds<Pixels>, scale: f32, covered: bool) {
    let visible = !covered;
    let Some(running) = &mut ws.live.free_tier_check.running else {
        return;
    };
    running.placed = Some((bounds, visible));
    if let Some(backend) = running.view.backend_mut() {
        backend.sync_bounds(Some(bounds), scale);
        backend.set_visible(visible);
    }
}

/// Keeps the page in the window: beside it while it works, in front once it asks for the person.
/// Beside it, because a page that is in no window has its timers slowed down.
pub(crate) fn attach(ws: &Ws, root: Div, theme: &Theme, cx: &Context<Ws>) -> Div {
    let Some(running) = &ws.live.free_tier_check.running else {
        return root;
    };
    let covered = is_native_covered(ws, cx);
    let weak = cx.entity().downgrade();
    let probe = canvas(
        move |bounds, window, cx| {
            let scale = window.scale_factor();
            // The window may be closing.
            let _ = weak.update(cx, |ws, cx| {
                let hidden = if ws.live.free_tier_check.is_shown() {
                    crate::menu_gate::any_web_cover(ws, window, cx, cover_opts(Some(bounds)))
                } else {
                    ws.live.secret_prompts.is_open() || crate::device_consent::is_shown(ws, cx)
                };
                place(ws, bounds, scale, hidden);
            });
        },
        |_, _, _, _| {},
    );
    let page = div()
        .relative()
        .w(px(WIDTH))
        .h(px(HEIGHT))
        .min_h_0()
        .children(running.view.native_view().filter(|_| !covered).cloned())
        .child(deferred_layer(probe.absolute().inset_0(), MODAL_CONTENT));
    if !running.shown {
        let beside = div().absolute().top_0().left(px(-2.0 * WIDTH));
        return root.child(deferred_layer(beside.child(page), MODAL_CONTENT));
    }
    let weak = cx.entity().downgrade();
    let close = move |_: &mut Window, cx: &mut App| {
        // The window may be gone by the time the click arrives.
        let _ = weak.update(cx, |ws, cx| finish(ws, "closed", cx));
    };
    let on_close = close.clone();
    let header = div()
        .flex()
        .flex_none()
        .items_center()
        .justify_between()
        .h(px(TITLE_HEIGHT))
        .px(px(12.0))
        .text_color(theme.text_primary())
        .child(copy::FREE_TIER_CHECK_TITLE)
        .child(
            icon_button("free-tier-check-close", Icon::Close, 14.0, 24.0, theme)
                .on_click(move |_, window, cx| on_close(window, cx)),
        );
    let card = div()
        .debug_selector(|| "free-tier-check".to_owned())
        .occlude()
        .flex()
        .flex_col()
        .overflow_hidden()
        .max_h_full()
        .rounded(px(12.0))
        .border_1()
        .border_color(theme.border_control())
        .bg(theme.stage())
        .font_family(wings_ui::faces::body())
        .child(header)
        .child(page);
    let card_corners = if running.view.native_view().is_some() && !covered {
        wings_ui::backdrop::corners::CornerSet::BOTTOM
    } else {
        wings_ui::backdrop::corners::CornerSet::NONE
    };
    let card_spandrel = wings_ui::backdrop::over(theme.stage(), theme.scrim());
    let card = wings_ui::backdrop::corners::wrap_rounded_frame_corners(
        card,
        px(12.0),
        Pixels::from(1.0),
        card_corners,
        move |_, _, _, _| card_spandrel,
    );
    let sheet = div()
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .p(px(16.0));
    root.child(deferred_scrim_with_dismiss(theme, move |_, window, cx| {
        close(window, cx)
    }))
    .child(deferred_layer(sheet.child(card), MODAL_CONTENT))
}

#[cfg(test)]
#[path = "free_tier_check_tests.rs"]
mod tests;
