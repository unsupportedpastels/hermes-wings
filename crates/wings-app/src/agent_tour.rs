//! Guided tours: the window dims, one part stays lit, and a card explains it (Desktop
//! `lib/tour`, `app/chat/built-in-tour.ts`). A tour of the open web page runs in that page.
use gpui::{
    AnyElement, Context, Div, FocusHandle, InteractiveElement, IntoElement, KeyDownEvent,
    MouseButton, ParentElement, SharedString, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder,
};
use serde_json::{Value, json};
use wings_i18n::generated::strings as s;
use wings_i18n::prompts as copy;
use wings_protocol::core::window_requests::WindowRequest;
use wings_tokens::generated::{font_size, radius};
use wings_ui::Theme;
use wings_ui::controls::{ButtonSize, ButtonVariant, button};
use wings_ui::scale::px;
use wings_ui::tour_marks::bounds_of;
use wings_ui::z_order::{MODAL_CONTENT, deferred_layer};

use super::{Ws, failed, respond};
use crate::prefs::load_shared_ui_prefs;
use crate::workspace_actions::browser_pane::view::agent_preview::page::{Trip, run as run_in_page};

pub(super) const NOT_ACTIVE: &str = "Tours only run in the session the user is looking at.";
const TURNED_OFF: &str = "The user has turned guided tours off.";
const NOTHING_SHOWN: &str = "None of the built-in tour targets are on screen.";
const NOT_RUNNING: &str = "No tour is running — start one first.";
const RESCAN: &str = "Re-scan with 'targets': only what is on screen can be pointed at.";
const SILENT: &str = "The page did not answer the tour action.";
const TOURS_KEY: &str = "hermes.desktop.tours.v1";
const MAX_STEPS: usize = 50;

const CARD_WIDTH: f32 = 300.0;
/// Room a card needs above or below its target.
const CARD_ROOM: f32 = 200.0;
const GAP: f32 = 14.0;
const PAD: f32 = 6.0;
const LINE: f32 = 1.4;

/// The parts of the window a tour can name, with the app's own words for them.
pub(super) const STOPS: [(&str, &str, &str); 5] = [
    (
        "sessions-sidebar",
        s::APP_TOUR_SESSIONS_TITLE,
        s::APP_TOUR_SESSIONS_TEXT,
    ),
    (
        "composer",
        s::APP_TOUR_COMPOSER_TITLE,
        s::APP_TOUR_COMPOSER_TEXT,
    ),
    (
        "sidebar-nav-new-session",
        s::APP_TOUR_NEW_SESSION_TITLE,
        s::APP_TOUR_NEW_SESSION_TEXT,
    ),
    (
        "model-pill",
        s::APP_TOUR_MODEL_TITLE,
        s::APP_TOUR_MODEL_TEXT,
    ),
    (
        "right-pane-toggle",
        s::APP_TOUR_RIGHT_PANE_TITLE,
        s::APP_TOUR_RIGHT_PANE_TEXT,
    ),
];
/// How many of `STOPS` the quick tour shows.
const QUICK: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Area {
    pub(super) x: f32,
    pub(super) y: f32,
    pub(super) w: f32,
    pub(super) h: f32,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Step {
    /// A mark's id. A step without one is a card in the middle.
    target: Option<&'static str>,
    title: SharedString,
    text: SharedString,
    side: String,
}

struct Tour {
    steps: Vec<Step>,
    at: usize,
    focus: FocusHandle,
    /// Where the step's target and the window's edge were when last drawn.
    lit: Option<Area>,
    view: (f32, f32),
}

/// The tour on screen in one window.
#[derive(Default)]
pub(crate) struct TourUi(Option<Tour>);

impl TourUi {
    pub(crate) fn is_open(&self) -> bool {
        self.0.is_some()
    }
}

pub(super) fn area(ws: &Ws, id: &str, window: &Window) -> Option<Area> {
    let bounds = match id {
        // The pill reports its own place; it only counts while the composer is drawn.
        "model-pill" => bounds_of(window, "composer").and(ws.trigger_bounds.model_trigger_bounds()),
        _ => bounds_of(window, id),
    }?;
    let area = Area {
        x: bounds.origin.x.into(),
        y: bounds.origin.y.into(),
        w: bounds.size.width.into(),
        h: bounds.size.height.into(),
    };
    (area.w >= 4.0 && area.h >= 4.0).then_some(area)
}

pub(super) fn selector(id: &str) -> String {
    format!("[data-tour=\"{id}\"]")
}

fn tour(ws: &mut Ws) -> &mut Option<Tour> {
    &mut ws.live.secret_prompts.tour.0
}

/// Reads a step. `Err` names a selector nothing on screen matches.
fn step(ws: &Ws, p: &Value, window: &Window) -> Result<Step, String> {
    let text = |key: &str| p[key].as_str().unwrap_or_default().trim().to_owned();
    let wanted = text("selector");
    let target = STOPS.iter().map(|(id, ..)| *id).find(|id| {
        let named = wanted == selector(id);
        named && area(ws, id, window).is_some()
    });
    if target.is_none() && !wanted.is_empty() {
        return Err(wanted);
    }
    Ok(Step {
        target,
        title: text("title").into(),
        text: text("text").into(),
        side: text("side"),
    })
}

fn missing(selectors: &[String]) -> Value {
    let mut answer = failed(format!(
        "No element matches selector(s): {}",
        selectors.join(", ")
    ));
    answer["hint"] = json!(RESCAN);
    answer
}

pub(super) fn run(ws: &mut Ws, request: WindowRequest, window: &mut Window, cx: &mut Context<Ws>) {
    let WindowRequest { key, params, .. } = request;
    if load_shared_ui_prefs()
        .get(TOURS_KEY)
        .is_some_and(|on| on == "false")
    {
        return respond(&key, Ok(Some(failed(TURNED_OFF))), cx);
    }
    if params["surface"] != "preview" {
        let answer = act(ws, &params, window, cx);
        return respond(&key, Ok(Some(answer)), cx);
    }
    let mut action = params;
    action["kind"] = action["action"].clone();
    action["startAt"] = action["step_index"].clone();
    let script = wings_webview::page::tour(&action);
    cx.spawn(async move |ws, cx| {
        let answer = match run_in_page(&ws, &key, script, cx).await {
            Trip::Answered(answer) => answer,
            Trip::Silent => failed(SILENT),
            Trip::Failed(why) => failed(why),
        };
        let _ = ws.update(cx, |_, cx| respond(&key, Ok(Some(answer)), cx));
    })
    .detach();
}

/// One action on the app itself.
fn act(ws: &mut Ws, p: &Value, window: &mut Window, cx: &mut Context<Ws>) -> Value {
    let action = p["action"].as_str().unwrap_or("stop");
    match action {
        "targets" => {
            let targets = STOPS.iter().filter_map(|(id, title, _)| {
                let at = area(ws, id, window)?;
                let rect = [at.x, at.y, at.w, at.h].map(|v| v.round() as i64);
                Some(json!({"label": title, "rect": rect, "role": "region",
                    "selector": selector(id), "stable": true}))
            });
            let targets: Vec<Value> = targets.collect();
            json!({"success": true, "targets": targets, "title": "Hermes", "url": ""})
        }
        "show" => match step(ws, p, window) {
            Ok(step) => {
                begin(ws, vec![step], 0, window, cx);
                json!({"action": "show", "success": true})
            }
            Err(gone) => missing(&[gone]),
        },
        "start" => {
            let steps = match p["steps"].as_array() {
                Some(list) => {
                    let read = list.iter().take(MAX_STEPS).map(|p| step(ws, p, window));
                    let (steps, gone): (Vec<_>, Vec<_>) = read.partition(Result::is_ok);
                    let gone: Vec<String> = gone.into_iter().filter_map(Result::err).collect();
                    if !gone.is_empty() {
                        return missing(&gone);
                    }
                    steps.into_iter().flatten().collect()
                }
                None => built_in(ws, p["preset"] == "quick", window),
            };
            if steps.is_empty() {
                return failed(NOTHING_SHOWN);
            }
            let first = p["step_index"].as_u64().unwrap_or_default();
            let at = usize::try_from(first)
                .unwrap_or_default()
                .min(steps.len() - 1);
            let count = steps.len();
            begin(ws, steps, at, window, cx);
            json!({"action": "start", "activeStep": at, "steps": count, "success": true})
        }
        "next" | "prev" => match turn(ws, action == "next", window, cx) {
            None => failed(NOT_RUNNING),
            Some(None) => json!({"action": action, "done": true, "success": true}),
            Some(Some(at)) => json!({"action": action, "activeStep": at, "success": true}),
        },
        _ => {
            end(ws, window, cx);
            json!({"action": "stop", "success": true})
        }
    }
}

/// The app's own tour, without the stops that are not on screen.
fn built_in(ws: &Ws, quick: bool, window: &Window) -> Vec<Step> {
    let count = if quick { QUICK } else { STOPS.len() };
    let shown = STOPS[..count]
        .iter()
        .filter(|(id, ..)| area(ws, id, window).is_some());
    shown
        .map(|(id, title, text)| Step {
            target: Some(*id),
            title: (*title).into(),
            text: (*text).into(),
            side: String::new(),
        })
        .collect()
}

fn begin(ws: &mut Ws, steps: Vec<Step>, at: usize, window: &mut Window, cx: &mut Context<Ws>) {
    let focus = cx.focus_handle();
    window.focus(&focus, cx);
    *tour(ws) = Some(Tour {
        steps,
        at,
        focus,
        lit: None,
        view: Default::default(),
    });
    cx.notify();
}

fn end(ws: &mut Ws, window: &mut Window, cx: &mut Context<Ws>) {
    if tour(ws).take().is_some() {
        ws.restore_root_focus(Some(window), cx);
        cx.notify();
    }
}

/// Turns the page. `None` when no tour runs, `Some(None)` when it went past the last step.
fn turn(
    ws: &mut Ws,
    forward: bool,
    window: &mut Window,
    cx: &mut Context<Ws>,
) -> Option<Option<usize>> {
    let tour = tour(ws).as_mut()?;
    cx.notify();
    if forward && tour.at + 1 >= tour.steps.len() {
        end(ws, window, cx);
        return Some(None);
    }
    tour.at = if forward {
        tour.at + 1
    } else {
        tour.at.saturating_sub(1)
    };
    Some(Some(tour.at))
}

/// Finds the step's target before each render, and draws again when it turned out to move.
pub(crate) fn sync(ws: &mut Ws, window: &mut Window, cx: &mut Context<Ws>) {
    let Some(target) = tour(ws).as_ref().map(|t| t.steps[t.at].target) else {
        return;
    };
    let find = move |ws: &Ws, window: &Window| target.and_then(|id| area(ws, id, window));
    let size = window.viewport_size();
    let (lit, view) = (find(ws, window), (size.width.into(), size.height.into()));
    if let Some(tour) = tour(ws) {
        (tour.lit, tour.view) = (lit, view);
    }
    cx.on_next_frame(window, move |ws, window, cx| {
        let now = find(ws, window);
        if tour(ws).as_ref().is_some_and(|t| t.lit != now) {
            cx.notify();
        }
    });
}

/// Escape ends a tour and the arrows page it. Other keys are not the tour's.
pub(crate) fn handle_key(
    ws: &mut Ws,
    event: &KeyDownEvent,
    window: &mut Window,
    cx: &mut Context<Ws>,
) -> bool {
    let Some(tour) = tour(ws) else {
        return false;
    };
    let focused = tour.focus.contains_focused(window, cx);
    match event.keystroke.key.as_str() {
        "escape" => end(ws, window, cx),
        "right" if focused => _ = turn(ws, true, window, cx),
        "left" if focused => _ = turn(ws, false, window, cx),
        _ => return false,
    }
    cx.stop_propagation();
    true
}

/// The window around the lit part.
fn dimmed(lit: Option<Area>, (w, h): (f32, f32)) -> Vec<Area> {
    let Some(lit) = lit else {
        return vec![Area {
            x: 0.0,
            y: 0.0,
            w,
            h,
        }];
    };
    let (left, top) = (lit.x.clamp(0.0, w), lit.y.clamp(0.0, h));
    let (right, bottom) = (
        (lit.x + lit.w).clamp(left, w),
        (lit.y + lit.h).clamp(top, h),
    );
    let part = |x, y, w, h| Area { x, y, w, h };
    vec![
        part(0.0, 0.0, w, top),
        part(0.0, bottom, w, h - bottom),
        part(0.0, top, left, bottom - top),
        part(right, top, w - right, bottom - top),
    ]
}

/// Puts the card beside the lit part, on the side asked for if it fits there.
fn place(card: Div, lit: Option<Area>, side: &str, (w, h): (f32, f32)) -> Div {
    let Some(lit) = lit else {
        return card
            .left(px(((w - CARD_WIDTH) / 2.0).max(GAP)))
            .top(px((h / 2.0 - CARD_ROOM / 2.0).max(GAP)));
    };
    let fits = |side: &str| match side {
        "top" => lit.y >= CARD_ROOM,
        "bottom" => h - lit.y - lit.h >= CARD_ROOM,
        "left" => lit.x >= CARD_WIDTH + GAP * 2.0,
        "right" => w - lit.x - lit.w >= CARD_WIDTH + GAP * 2.0,
        _ => false,
    };
    let order = [side, "bottom", "top", "right", "left"];
    let side = order.into_iter().find(|s| fits(s));
    let along_x = px((lit.x + lit.w / 2.0 - CARD_WIDTH / 2.0)
        .min(w - CARD_WIDTH - GAP)
        .max(GAP));
    let along_y = px(lit.y.min(h - CARD_ROOM - GAP).max(GAP));
    match side {
        Some("top") => card.left(along_x).bottom(px(h - lit.y + GAP)),
        Some("bottom") => card.left(along_x).top(px(lit.y + lit.h + GAP)),
        Some("left") => card.top(along_y).right(px(w - lit.x + GAP)),
        Some("right") => card.top(along_y).left(px(lit.x + lit.w + GAP)),
        _ => card.left(along_x).bottom(px(GAP)),
    }
}

fn card(tour: &Tour, theme: &Theme, cx: &Context<Ws>) -> Div {
    let step = &tour.steps[tour.at];
    let (at, count) = (tour.at, tour.steps.len());
    let line = |size: f32| px(size * LINE);
    let action = |id: &'static str, label, variant, forward: Option<bool>| {
        button(id, label, variant, ButtonSize::Sm, theme)
            .debug_selector(move || id.to_owned())
            .on_click(cx.listener(move |ws, _, window, cx| {
                match forward {
                    Some(forward) => _ = turn(ws, forward, window, cx),
                    None => end(ws, window, cx),
                }
                cx.stop_propagation();
            }))
    };
    let last = at + 1 == count;
    let forward = if last {
        copy::TOUR_DONE
    } else {
        copy::TOUR_NEXT
    };
    let foot = div()
        .flex()
        .items_center()
        .justify_between()
        .pt(px(4.0))
        .child(
            div()
                .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
                .text_color(theme.text_tertiary())
                .when(count > 1, |el| el.child(copy::tour_progress(at + 1, count))),
        )
        .child(
            div()
                .flex()
                .gap(px(6.0))
                .when(at > 0, |el| {
                    let back = copy::TOUR_PREVIOUS;
                    el.child(action(
                        "tour-previous",
                        back,
                        ButtonVariant::Secondary,
                        Some(false),
                    ))
                })
                .when(count > 1 && !last, |el| {
                    el.child(action(
                        "tour-close",
                        s::COMMON_CLOSE,
                        ButtonVariant::Ghost,
                        None,
                    ))
                })
                .child(action(
                    "tour-next",
                    forward,
                    ButtonVariant::Primary,
                    Some(true),
                )),
        );
    div()
        .debug_selector(|| "tour-card".to_owned())
        .track_focus(&tour.focus)
        .absolute()
        .w(px(CARD_WIDTH))
        .p(px(14.0))
        .flex()
        .flex_col()
        .gap(px(6.0))
        .font_family(wings_ui::faces::body())
        .rounded(px(radius::PORTAL_RADIUS_SURFACE))
        .bg(theme.elevated())
        .border_1()
        .border_color(theme.border_floating())
        .shadow(theme.shadow_floating())
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .when(!step.title.is_empty(), |el| {
            el.child(
                div()
                    .text_size(px(font_size::PORTAL_TYPE_UI_SIZE))
                    .line_height(line(font_size::PORTAL_TYPE_UI_SIZE))
                    .font_weight(Theme::weight_medium())
                    .text_color(theme.text_primary())
                    .child(step.title.clone()),
            )
        })
        .when(!step.text.is_empty(), |el| {
            el.child(
                div()
                    .text_size(px(font_size::PORTAL_TYPE_UI_SIZE))
                    .line_height(line(font_size::PORTAL_TYPE_UI_SIZE))
                    .text_color(theme.text_secondary())
                    .child(step.text.clone()),
            )
        })
        .child(foot)
}

/// Draws the tour over the window. A click outside the card ends it.
pub(crate) fn attach(ws: &Ws, root: Div, theme: &Theme, cx: &Context<Ws>) -> Div {
    let Some(tour) = &ws.live.secret_prompts.tour.0 else {
        return root;
    };
    let lit = tour.lit.map(|a| Area {
        x: a.x - PAD,
        y: a.y - PAD,
        w: a.w + PAD * 2.0,
        h: a.h + PAD * 2.0,
    });
    let set = |el: Div, a: Area| {
        el.absolute()
            .left(px(a.x))
            .top(px(a.y))
            .w(px(a.w))
            .h(px(a.h))
    };
    let shade = dimmed(lit, tour.view).into_iter();
    let shade = shade.map(|a| set(div(), a).bg(theme.scrim()).into_any_element());
    let ring: Option<AnyElement> = lit.map(|a| {
        set(div(), a)
            .border_1()
            .border_color(theme.brand())
            .rounded(px(radius::PORTAL_RADIUS_CONTROL))
            .into_any_element()
    });
    let side = &tour.steps[tour.at].side;
    let layer = div()
        .absolute()
        .inset_0()
        .occlude()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|ws, _, window, cx| end(ws, window, cx)),
        )
        .children(shade)
        .children(ring)
        .child(place(card(tour, theme, cx), lit, side, tour.view));
    root.child(deferred_layer(layer, MODAL_CONTENT))
}
