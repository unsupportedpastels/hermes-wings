//! Native side of the `chat.overlay` plugin area.
//!
//! The plugin host attaches the transparent layer that shows its page with [`attach`] and
//! passes on what the page posts to `wingsChatOverlay` with [`handle_message`]. This module
//! tells the page where the chat and its composer are, and does what overlays ask for:
//! space above the composer, composer focus, text effects, and clicks on their controls.
//!
//! Without an attached layer nothing here runs, and the element tree is unchanged. With
//! one, the page hears only about changes, and only about geometry it uses.

use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};
use wings_ui::scale::design;
use wings_ui::scale::px;

use gpui::{
    AnyElement, App, AvailableSpace, Bounds, Context, Div, Element, ElementId, GlobalElementId,
    InspectorElementId, IntoElement, LayoutId, MouseDownEvent, MouseExitEvent, MouseMoveEvent,
    Pixels, Size, WeakEntity, Window,
};
use wings_composer::draft::grapheme_ends;
use wings_tokens::generated::colors::UI_ACCENT;
use wings_transcript::cards::render_landing_greeting;
use wings_transcript::text_effect::{TextEffectMode, TextEffectRequest, text_effect_layer};
use wings_ui::Theme;
use wings_webview::embed::{
    OverlayActivity, OverlayComposer, OverlayEffectMode, OverlayMessage, OverlayPane,
    OverlaySnapshot, overlay_activity_script, overlay_update_script,
};
use wings_webview::plugin_overlay::{
    OVERLAY_GESTURE_WINDOW, OverlayVisibility, PluginOverlayLayer,
};

use crate::workspace::WingsWorkspace;
use crate::workspace::workspace_scroll::can_auto_scroll;

type Ws = WingsWorkspace;
type Cx<'a> = Context<'a, WingsWorkspace>;

/// Desktop's cap for `useChatOverlay(clearance)`.
const MAX_CLEARANCE_PX: f32 = 120.0;
/// Redraw this long after an effect's end, so its last frame is always drawn.
const EFFECT_SETTLE: Duration = Duration::from_millis(20);

/// Window rectangles measured while drawing the chat.
#[derive(Default)]
pub(crate) struct ChatGeometry {
    pane: Cell<Option<Bounds<Pixels>>>,
    composer: Cell<Option<Bounds<Pixels>>>,
}

struct Attached {
    layer: Box<dyn PluginOverlayLayer>,
    run_script: Rc<dyn Fn(String)>,
    frame: Option<Bounds<Pixels>>,
    corner_radius: f32,
    visibility: OverlayVisibility,
    sent: Option<OverlaySnapshot>,
    /// Whether any contribution draws in the area, and whether any listens to activity.
    used: bool,
    activity: bool,
    /// Areas the page reported for its overlays.
    regions: Vec<[f32; 4]>,
    /// Size of the plugin page the layer shows instead of overlays.
    page: Option<Size<Pixels>>,
    holds_keyboard: bool,
    pointer: Option<(f32, f32)>,
    pointer_inside: bool,
}

/// Plugin overlay state of one workspace window.
#[derive(Default)]
pub(crate) struct PluginOverlayState {
    geometry: Rc<ChatGeometry>,
    attached: Option<Attached>,
    pane_id: Option<String>,
    clearance: f32,
    last_gesture: Option<Instant>,
}

/// Shows overlays on `layer`, whose page runs scripts through `run_script`.
pub fn attach(
    ws: &mut Ws,
    layer: Box<dyn PluginOverlayLayer>,
    run_script: Rc<dyn Fn(String)>,
    cx: &mut Cx<'_>,
) {
    detach(ws, cx);
    ws.plugin_overlay.attached = Some(Attached {
        layer,
        run_script,
        frame: None,
        corner_radius: 0.0,
        visibility: OverlayVisibility::Parked,
        sent: None,
        used: false,
        activity: false,
        regions: Vec::new(),
        page: None,
        holds_keyboard: false,
        pointer: None,
        pointer_inside: false,
    });
    cx.notify();
}

/// Drops the layer and undoes everything overlays did. Call it before the page goes away
/// and when its process died.
pub fn detach(ws: &mut Ws, cx: &mut Cx<'_>) {
    if ws.plugin_overlay.attached.take().is_some() {
        reset_requests(ws);
        cx.notify();
    }
}

#[cfg(test)]
pub(crate) fn is_attached(ws: &Ws) -> bool {
    ws.plugin_overlay.attached.is_some()
}

/// Lets the page take the keyboard shortly after the user acted on a plugin elsewhere,
/// such as by running its palette command.
pub fn note_user_gesture(ws: &mut Ws, cx: &App) {
    ws.plugin_overlay.last_gesture = Some(cx.background_executor().now());
}

/// Space below the last message, including what overlays reserve above the composer.
pub(crate) fn bottom_pad(ws: &Ws, enabled: bool) -> f32 {
    ws.transcript_pill.sync_bottom_pad(enabled) + ws.plugin_overlay.clearance
}

/// Greeting of the centered landing stage, reachable by text effects while overlays run.
pub(crate) fn landing_greeting(ws: &Ws, theme: &Theme) -> Div {
    let effects = ws.plugin_overlay.attached.is_some();
    let selection = &ws.workspace.transcript.selection;
    render_landing_greeting(theme, effects.then_some(selection))
}

/// Tells overlays that the user typed, without what they typed.
pub(crate) fn on_composer_input(ws: &mut Ws, cx: &mut Cx<'_>) {
    if ws.workspace.transcript.selection.cancel_scatter_effects() {
        cx.notify();
    }
    send_activity(ws, OverlayActivity::Input);
}

fn reset_requests(ws: &mut Ws) {
    ws.plugin_overlay.clearance = 0.0;
    ws.workspace.transcript.selection.clear_text_effects();
}

fn send_activity(ws: &Ws, activity: OverlayActivity) {
    let state = &ws.plugin_overlay;
    let Some(attached) = state.attached.as_ref() else {
        return;
    };
    let wanted = attached.activity || matches!(activity, OverlayActivity::Press { .. });
    if wanted
        && attached.visibility == OverlayVisibility::Shown
        && let Some(script) = state
            .pane_id
            .as_deref()
            .and_then(|pane| overlay_activity_script(pane, activity))
    {
        (attached.run_script)(script);
    }
}

/// Returns `true` while a native dialog or menu may overlap the overlay at `bounds`,
/// or while a secret prompt or device-consent question is shown.
///
/// `MacPluginOverlay` sits above GPUI's view (`NS_WINDOW_ABOVE`), so every overlapping
/// `WEB_COVER` overlay must hide it. Toasts do not cover `chat.overlay` (`!is_page`) so
/// unasked toasts do not flicker; full-stage floating plugin pages (`is_page`) step aside
/// for action toasts. `switcher.is_active()` keeps `pending` (the 220ms `Ctrl+Tab` hold
/// reveal delay) covered so the floating layer does not flash ahead of the switcher list.
fn is_covered(
    ws: &Ws,
    window: &Window,
    cx: &App,
    bounds: Option<Bounds<Pixels>>,
    is_page: bool,
) -> bool {
    let opts = crate::menu_gate::WebCover {
        bounds,
        exclude: 0,
        include_toasts: is_page,
    };
    crate::menu_gate::any_web_cover(ws, window, cx, opts) || ws.switcher.is_active()
}

/// Returns `true` while a native dialog, menu, completion popover, or active switcher is open.
/// Backed by `menu_gate::WEB_COVER` (also read by `device_consent` click guard and `tips`).
pub(crate) fn is_menu_open(ws: &Ws) -> bool {
    crate::menu_gate::any_workspace_web_cover(ws, crate::menu_gate::WebCover::default())
        || ws.switcher.is_active()
}

/// Id of the chat on screen, or `None` when the stage shows something else.
fn current_pane(ws: &Ws) -> Option<String> {
    let chat = ws.shell.active_nav.is_native()
        && !ws.show_connect()
        && ws.group_chats.active_room.is_none();
    chat.then(|| match ws.workspace.active_session_id.as_deref() {
        Some(id) if !id.is_empty() => format!("chat:{id}"),
        _ => "chat".to_owned(),
    })
}

fn snapshot(ws: &Ws, id: &str, pane: Bounds<Pixels>, composer: Bounds<Pixels>) -> OverlayPane {
    let st = &ws.workspace;
    OverlayPane {
        id: id.to_owned(),
        session_id: st.active_session_id.clone().filter(|s| !s.is_empty()),
        busy: st.composer.busy,
        focused: true,
        landing: crate::live_project::session_switch::is_landing_stage(&st.transcript, false),
        left: 0.0,
        top: 0.0,
        width: f32::from(pane.size.width),
        height: f32::from(pane.size.height),
        composer: OverlayComposer {
            left: f32::from(composer.origin.x - pane.origin.x),
            top: f32::from(composer.origin.y - pane.origin.y),
            width: f32::from(composer.size.width),
        },
        scrolled_up: st.composer.scrolled_up,
    }
}

/// Schedules [`sync`] for when this frame is drawn, whatever page it shows.
pub(crate) fn sync_after_draw(ws: &Ws, window: &Window, cx: &mut Cx<'_>) {
    if ws.plugin_overlay.attached.is_some() {
        cx.defer_in(window, sync);
    }
}

/// Brings the layer and its page in line with what was just drawn.
fn sync(ws: &mut Ws, window: &mut Window, cx: &mut Cx<'_>) {
    if ws.plugin_overlay.attached.is_none() {
        return;
    }
    let page = crate::plugin_host::page_area(ws, cx);
    let geometry = Rc::clone(&ws.plugin_overlay.geometry);
    let area =
        |b: Option<Bounds<Pixels>>| b.filter(|b| b.size.width > px(0.0) && b.size.height > px(0.0));
    let shown = current_pane(ws)
        .filter(|_| page.is_none())
        .zip(area(geometry.pane.get()).zip(area(geometry.composer.get())))
        .map(|(id, (pane, composer))| (snapshot(ws, &id, pane, composer), pane));
    let id = shown.as_ref().map(|(next, _)| next.id.clone());
    if ws.plugin_overlay.pane_id != id {
        let had = ws.plugin_overlay.clearance > 0.0
            || ws.workspace.transcript.selection.has_text_effects();
        reset_requests(ws);
        ws.plugin_overlay.pane_id = id;
        if had {
            cx.notify();
        }
    }
    let target_frame = page.or_else(|| shown.as_ref().map(|(_, pane)| *pane));
    let covered = is_covered(ws, window, cx, target_frame, page.is_some());
    let page_radius = if page.is_some() {
        crate::secondary::reveal::frame_inner_radius_pt(ws.shell.rail_docks())
    } else {
        0.0
    };
    let Some(attached) = ws.plugin_overlay.attached.as_mut() else {
        return;
    };
    let visibility = match &shown {
        _ if page.is_some() && covered => OverlayVisibility::Covered,
        _ if page.is_some() => OverlayVisibility::Shown,
        Some(_) if attached.used && covered => OverlayVisibility::Covered,
        Some(_) if attached.used => OverlayVisibility::Shown,
        _ => OverlayVisibility::Parked,
    };
    let mut resized = false;
    if let Some(frame) = page.or_else(|| shown.as_ref().map(|(_, pane)| *pane))
        && attached.frame != Some(frame)
    {
        resized = attached.frame.is_some();
        attached.frame = Some(frame);
        attached.layer.set_frame(frame);
    }
    if attached.corner_radius.to_bits() != page_radius.to_bits() {
        attached.corner_radius = page_radius;
        attached.layer.set_corner_radius(page_radius);
    }
    // A page takes every click; overlays only those on their controls.
    let size = page.map(|p| p.size);
    if attached.page != size {
        attached.page = size;
        match size {
            Some(s) => {
                let all = [0.0, 0.0, f32::from(s.width), f32::from(s.height)];
                attached.layer.set_regions(&[all]);
            }
            None => attached.layer.set_regions(&attached.regions),
        }
    }
    let mut lost_keyboard = false;
    if attached.visibility != visibility {
        attached.visibility = visibility;
        lost_keyboard = visibility != OverlayVisibility::Shown && attached.layer.holds_keyboard();
        attached.layer.set_visibility(visibility);
        (attached.pointer, attached.pointer_inside) = (None, false);
    }
    let next = OverlaySnapshot {
        paused: page.is_some() || visibility != OverlayVisibility::Shown,
        panes: shown.map(|(pane, _)| pane).into_iter().collect(),
    };
    // Until a contribution draws here, the page only has to know which chats exist.
    let stale = match &attached.sent {
        Some(sent) if attached.used => *sent != next,
        Some(sent) => !sent
            .panes
            .iter()
            .map(|p| &p.id)
            .eq(next.panes.iter().map(|p| &p.id)),
        None => true,
    };
    if stale && let Some(script) = overlay_update_script(&next) {
        (attached.run_script)(script);
        attached.sent = Some(next);
    }
    crate::plugin_host::set_drawn(visibility == OverlayVisibility::Shown, cx);
    if resized && ws.workspace.transcript.selection.cancel_scatter_effects() {
        cx.notify();
    }
    if lost_keyboard && !covered {
        ws.focus_composer(window, cx);
    }
}

/// Handles one message the overlay page posted.
pub fn handle_message(ws: &mut Ws, raw: &str, window: &mut Window, cx: &mut Cx<'_>) {
    let Some(message) = OverlayMessage::parse(raw) else {
        return;
    };
    let now = cx.background_executor().now();
    let state = &mut ws.plugin_overlay;
    let Some(attached) = state.attached.as_mut() else {
        return;
    };
    let shown = attached.visibility == OverlayVisibility::Shown;
    let current = |pane: &String| state.pane_id.as_ref() == Some(pane);
    match message {
        OverlayMessage::Mounted => {
            attached.sent = None;
            sync(ws, window, cx);
        }
        OverlayMessage::Unmounted => {
            (attached.used, attached.activity, attached.sent) = (false, false, None);
            attached.regions.clear();
            if attached.page.is_none() {
                attached.layer.set_regions(&[]);
            }
            reset_requests(ws);
            sync(ws, window, cx);
            cx.notify();
        }
        OverlayMessage::Demand { used, activity } => {
            (attached.used, attached.activity) = (used, activity);
            sync(ws, window, cx);
            cx.notify();
        }
        OverlayMessage::Clearance { pane, pixels } => {
            if current(&pane) {
                set_clearance(ws, pixels, cx);
            }
        }
        OverlayMessage::Regions { regions } => {
            if attached.page.is_none() {
                attached.layer.set_regions(&regions);
            }
            attached.regions = regions;
        }
        OverlayMessage::FocusComposer { pane } => {
            if current(&pane) && shown {
                attached.layer.release_keyboard();
                ws.focus_composer(window, cx);
                cx.notify();
            }
        }
        OverlayMessage::Keyboard { held } => {
            attached.holds_keyboard = held;
            if held && ws.workspace.composer.focused {
                // Two carets at once would be confusing.
                ws.restore_root_focus(Some(window), cx);
            }
            cx.notify();
        }
        OverlayMessage::WantKeyboard => {
            let recent = |at: Option<Instant>| {
                at.is_some_and(|at| now.saturating_duration_since(at) <= OVERLAY_GESTURE_WINDOW)
            };
            if shown && (recent(attached.layer.last_press()) || recent(state.last_gesture)) {
                attached.layer.take_keyboard();
            }
        }
        OverlayMessage::ReleaseKeyboard => {
            if attached.layer.holds_keyboard() {
                attached.layer.release_keyboard();
                ws.focus_composer(window, cx);
                cx.notify();
            }
        }
        OverlayMessage::TextEffect {
            pane,
            id,
            mode,
            x,
            y,
            radius,
            duration_ms,
        } => {
            if current(&pane) && shown {
                let mode = match mode {
                    OverlayEffectMode::Ripple => TextEffectMode::Ripple,
                    OverlayEffectMode::Scatter => TextEffectMode::Scatter,
                };
                play_effect(ws, (id, mode, x, y, radius, duration_ms), now, cx);
            }
        }
        OverlayMessage::CancelTextEffect { id } => {
            if ws.workspace.transcript.selection.cancel_text_effect(id) {
                cx.notify();
            }
        }
    }
}

type EffectAsk = (u64, TextEffectMode, f32, f32, Option<f32>, Option<f32>);

fn play_effect(ws: &Ws, ask: EffectAsk, now: Instant, cx: &mut Cx<'_>) {
    let (id, mode, x, y, radius, duration_ms) = ask;
    let geometry = &ws.plugin_overlay.geometry;
    let Some((pane, composer)) = geometry.pane.get().zip(geometry.composer.get()) else {
        return;
    };
    let request = TextEffectRequest {
        id,
        mode,
        x: design(pane.origin.x + Pixels::from(x)),
        y: design(pane.origin.y + Pixels::from(y)),
        radius: radius.map(|r| design(r.into())),
        duration_ms,
        pane,
        floor_y: design(composer.origin.y),
        landing: ws.workspace.transcript.messages.is_empty(),
        accent: ws.theme.accent_color("ui-accent", UI_ACCENT),
        reduced_motion: cx.reduce_motion(),
        graphemes: grapheme_ends,
    };
    let Some(life) = ws
        .workspace
        .transcript
        .selection
        .play_text_effect(request, now)
    else {
        return;
    };
    cx.notify();
    // The effect ends by the clock; this only makes sure a frame shows it.
    cx.spawn(async move |this, cx| {
        cx.background_executor().timer(life + EFFECT_SETTLE).await;
        let _ = this.update(cx, |_, cx| cx.notify());
    })
    .detach();
}

fn set_clearance(ws: &mut Ws, pixels: f32, cx: &mut Cx<'_>) {
    // The page is not zoomed, so what it sends is in window pixels.
    let next = design(pixels.into()).clamp(0.0, MAX_CLEARANCE_PX);
    if (ws.plugin_overlay.clearance - next).abs() < 0.01 {
        return;
    }
    ws.plugin_overlay.clearance = next;
    // Same frame as the new space, so the last message never jumps.
    if can_auto_scroll(ws) && ws.transcript_follow.can_auto_follow() {
        ws.transcript_scroll.scroll_to_bottom();
    }
    cx.notify();
}

fn on_pointer(ws: &mut Ws, at: gpui::Point<Pixels>, window: &Window, cx: &Cx<'_>) {
    let Some(pane) = ws.plugin_overlay.geometry.pane.get() else {
        return;
    };
    let Some(attached) = ws.plugin_overlay.attached.as_mut() else {
        return;
    };
    if !pane.contains(&at) {
        if std::mem::take(&mut attached.pointer_inside) {
            attached.pointer = None;
            send_activity(ws, OverlayActivity::Leave);
        }
        return;
    }
    attached.pointer_inside = true;
    let local = at - pane.origin;
    let waiting = attached
        .pointer
        .replace((f32::from(local.x), f32::from(local.y)))
        .is_some();
    if !waiting {
        let weak = cx.weak_entity();
        window.on_next_frame(move |_, cx| {
            let _ = weak.update(cx, |ws, _| flush_pointer(ws));
        });
    }
}

fn flush_pointer(ws: &mut Ws) {
    let latest = ws
        .plugin_overlay
        .attached
        .as_mut()
        .and_then(|a| a.pointer.take());
    if let Some((x, y)) = latest {
        send_activity(ws, OverlayActivity::Pointer { x, y });
    }
}

/// Tells overlays about a press on native content, which also takes the keyboard back.
fn on_native_press(ws: &mut Ws, at: gpui::Point<Pixels>, window: &mut Window, cx: &mut Cx<'_>) {
    let pane = ws.plugin_overlay.geometry.pane.get();
    let Some(attached) = ws.plugin_overlay.attached.as_mut() else {
        return;
    };
    let held = std::mem::take(&mut attached.holds_keyboard) || attached.layer.holds_keyboard();
    if held {
        attached.layer.release_keyboard();
    }
    if let Some(pane) = pane {
        let local = at - pane.origin;
        let (x, y) = (f32::from(local.x), f32::from(local.y));
        send_activity(ws, OverlayActivity::Press { x, y });
    }
    if !held {
        return;
    }
    // Let the pressed element take focus first; the composer gets it otherwise.
    cx.defer_in(window, |ws, window, cx| {
        let focused = window.focused(cx);
        if focused.is_none() || focused.as_ref() == Some(&ws.focus) {
            ws.focus_composer(window, cx);
            cx.notify();
        }
    });
}

/// Passes `child` through and records where it was drawn.
pub(crate) struct Measured {
    child: AnyElement,
    geometry: Rc<ChatGeometry>,
}

/// Records where the whole composer dock, up to its topmost visible edge, is drawn.
pub(crate) fn measure_composer(
    child: impl IntoElement,
    geometry: Option<Rc<ChatGeometry>>,
) -> AnyElement {
    match geometry {
        Some(geometry) => Measured {
            child: child.into_any_element(),
            geometry,
        }
        .into_any_element(),
        None => child.into_any_element(),
    }
}

/// Geometry to measure into while a layer is attached.
pub(crate) fn geometry(ws: &Ws) -> Option<Rc<ChatGeometry>> {
    let state = &ws.plugin_overlay;
    state.attached.as_ref().map(|_| Rc::clone(&state.geometry))
}

/// Wraps the native chat stage so that overlays know where it is.
pub(crate) fn wrap_pane(ws: &Ws, center: AnyElement, cx: &Cx<'_>) -> AnyElement {
    let Some(attached) = ws.plugin_overlay.attached.as_ref() else {
        return center;
    };
    let geometry = Rc::clone(&ws.plugin_overlay.geometry);
    // A stage without a composer must not reuse the last one's position.
    geometry.composer.set(None);
    OverlayPaneElement {
        center,
        effects: text_effect_layer(&ws.workspace.transcript.selection)
            .map(IntoElement::into_any_element),
        geometry,
        weak: cx.weak_entity(),
        track_pointer: attached.activity,
        track_press: attached.used,
    }
    .into_any_element()
}

struct OverlayPaneElement {
    center: AnyElement,
    effects: Option<AnyElement>,
    geometry: Rc<ChatGeometry>,
    weak: WeakEntity<WingsWorkspace>,
    track_pointer: bool,
    track_press: bool,
}

impl Element for Measured {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.geometry.composer.set(Some(bounds));
        self.child.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.paint(window, cx);
    }
}

impl Element for OverlayPaneElement {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.center.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.geometry.pane.set(Some(bounds));
        self.center.prepaint(window, cx);
        if let Some(effects) = &mut self.effects {
            effects.prepaint_as_root(bounds.origin, AvailableSpace::min_size(), window, cx);
        }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.center.paint(window, cx);
        if let Some(effects) = &mut self.effects {
            effects.paint(window, cx);
        }
        if self.track_pointer {
            let weak = self.weak.clone();
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                if phase.capture() {
                    let _ = weak.update(cx, |ws, cx| on_pointer(ws, event.position, window, cx));
                }
            });
            let weak = self.weak.clone();
            window.on_mouse_event(move |_: &MouseExitEvent, phase, window, cx| {
                if phase.capture() {
                    let outside = gpui::point(px(-1.0), px(-1.0));
                    let _ = weak.update(cx, |ws, cx| on_pointer(ws, outside, window, cx));
                }
            });
        }
        if self.track_press {
            let weak = self.weak.clone();
            window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                if phase.capture() {
                    let at = event.position;
                    let _ = weak.update(cx, |ws, cx| on_native_press(ws, at, window, cx));
                }
            });
        }
    }
}

#[cfg(test)]
#[path = "plugin_overlay_tests.rs"]
mod tests;
