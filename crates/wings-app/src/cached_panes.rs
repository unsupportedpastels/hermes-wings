//! The sidebar and the chat as views of their own, drawn again only when they may have changed.
//!
//! The caret, a key press or a streamed token redraws the window. A pane that nobody touched
//! keeps its last drawing. Telling the workspace to redraw covers both panes, so only a caller
//! that knows better, such as streamed text, names one of them. The window around them is a view
//! too, which a spinner or a hovered button tells instead of the workspace.

use std::cell::Cell;
use std::collections::BTreeSet;
use std::time::{SystemTime, UNIX_EPOCH};

use gpui::{
    AnyElement, AppContext, Context, Div, Entity, Hsla, IntoElement, ParentElement, Render,
    StyleRefinement, Styled, Subscription, WeakEntity, Window, div,
};
use wings_protocol::core::Phase;
use wings_shell::model::{ClientUpdateState, ShellState, StatusBarModel};
use wings_shell::status_bar::{STATUS_BAR_BAND_HEIGHT, render_status_bar_band_for_state};
use wings_shell::status_order::StatusLift;
use wings_sidebar::group_chat_section::GroupChatSidebarState;
use wings_sidebar::model::SidebarState;
use wings_transcript::approval_state::ApprovalUi;
use wings_transcript::connection_card::ConnectionUi;
use wings_transcript::error_card_model::ErrorCardUi;
use wings_transcript::model::{InteractiveToolCard, ReadingWidth};
use wings_transcript::turn_facts::PromptUi;
use wings_ui::Theme;
use wings_ui::direction::TextDirection;
use wings_ui::scale::{cache_key, design, px};
use wings_ui::tour_marks;

use super::{WingsWorkspace, action_handler, bind_cb, tl, workspace_panes};

type Ws = WingsWorkspace;

#[path = "offscreen_stream.rs"]
mod offscreen;
pub(crate) use offscreen::Offscreen;

/// The tour mark drawn inside the sidebar.
const NEW_SESSION_MARK: &str = "sidebar-nav-new-session";

/// What a pane was drawn from that the workspace could change without a notice.
#[derive(Clone, PartialEq)]
enum Drawn {
    Nothing,
    Sidebar(Box<Sidebar>),
    Chat {
        messages: u64,
        scroll_y: u32,
        bottom_pad: f32,
        bg: Hsla,
        theme: Box<Theme>,
        anim_paused: bool,
        anim_fps_bits: u32,
        warm_tips: bool,
    },
    StatusBar(Box<StatusBarDrawn>),
}

/// Every input that can alter the bottom status-bar chip band.
#[derive(Clone, PartialEq)]
struct StatusBarDrawn {
    model: StatusBarModel,
    hidden: BTreeSet<String>,
    order: Vec<String>,
    lift: Option<StatusLift>,
    scope: u64,
    theme: Theme,
    scale: (u32, u16, u32, TextDirection),
    viewport_w: u32,
    rail_w: u32,
    anim_paused: bool,
    anim_fps_bits: u32,
}

/// What the sidebar shows.
#[derive(Clone, PartialEq)]
struct Sidebar {
    list: SidebarState,
    groups: GroupChatSidebarState,
    online: bool,
    theme: Theme,
    /// The list says which chats are from today.
    hour: u64,
    anim_paused: bool,
    anim_fps_bits: u32,
}

/// The window around the panes, built by the workspace right before it is drawn.
struct Frame(Option<AnyElement>);

impl Render for Frame {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        self.0.take().unwrap_or_else(|| div().into_any_element())
    }
}

pub(crate) struct Pane {
    #[cfg(test)]
    pub(crate) draws: u64,
    ws: WeakEntity<Ws>,
    drawn: Drawn,
    /// It was told to draw again, so its last drawing is not used.
    due: bool,
    vis_sub: Option<Subscription>,
}

impl Render for Pane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.draws += 1;
        }
        self.due = false;
        if matches!(self.drawn, Drawn::StatusBar(_)) {
            if self.vis_sub.is_none() {
                self.vis_sub = Some(cx.observe_window_visibility(window, |pane, _, window, cx| {
                    let now_paused = !window.is_visible()
                        || cx.reduce_motion()
                        || pane
                            .ws
                            .read_with(cx, |ws, _| ws.image_lightbox.is_open())
                            .unwrap_or(false);
                    let needs_redraw = matches!(
                        &pane.drawn,
                        Drawn::StatusBar(prev)
                            if (prev.model.client_update_state == ClientUpdateState::Updating
                                || prev.model.running_timer.is_some())
                                && prev.anim_paused != now_paused
                    );
                    if needs_redraw {
                        pane.due = true;
                        cx.notify();
                    }
                }));
            }
            let built = self.ws.update(cx, |ws, cx| {
                let paused = status_bar_anim_paused(ws, window, cx);
                let fps = wings_ui::anim::display_indicator_fps(window.refresh_interval(cx));
                let now = snapshot_status_bar(&ws.shell, ws.theme, (paused, fps.to_bits()), window);
                let sh = action_handler(bind_cb(cx, WingsWorkspace::handle_shell_action));
                let el = wings_ui::anim::with_scope(paused, fps, || {
                    render_status_bar_band_for_state(&ws.shell, &now.theme, &sh)
                });
                (now, el)
            });
            if let Ok((now, el)) = built {
                self.drawn = Drawn::StatusBar(Box::new(now));
                return div().size_full().flex().flex_col().min_h_0().child(el);
            }
            return div().size_full().flex().flex_col().min_h_0();
        }
        let drawn = &self.drawn;
        let content = self.ws.update(cx, |ws, cx| {
            let paused = !window.is_visible() || ws.image_lightbox.is_open();
            let fps = wings_ui::anim::display_indicator_fps(window.refresh_interval(cx));
            wings_ui::anim::with_scope(paused, fps, || match drawn {
                Drawn::Nothing | Drawn::StatusBar(_) => div(),
                Drawn::Sidebar(now) => {
                    wings_ui::work::count(|w| w.sidebar_builds += 1);
                    crate::usage_offer::sidebar(ws, &now.theme, cx)
                }
                Drawn::Chat {
                    bottom_pad,
                    bg,
                    theme,
                    ..
                } => {
                    wings_ui::work::count(|w| w.chat_builds += 1);
                    crate::live_client::tool_progress::sync_slots(ws, false, cx);
                    let held = offscreen::Held::capture(ws, window, cx);
                    ws.panes
                        .held
                        .set(held.map(|h| (h, ws.workspace.transcript.messages.revision())));
                    ws.chip_bounds
                        .visibility()
                        .set_scroll(ws.transcript_scroll.clone());
                    crate::inline_preview_glue::media::before_chat(ws);
                    let scroll =
                        workspace_panes::transcript_scroll_container(&ws.transcript_scroll, *bg);
                    tl::build_viewport(ws, scroll, *bottom_pad, theme, cx)
                }
            })
        });
        let pane = div().size_full().flex().flex_col().min_h_0();
        pane.children(content.ok())
    }
}

/// The panes of one window.
pub(crate) struct CachedPanes {
    frame: Entity<Frame>,
    sidebar: Entity<Pane>,
    pub(crate) chat: Entity<Pane>,
    held: Cell<Option<(offscreen::Held, u64)>>,
    chat_in_frame: Cell<bool>,
    chat_shown: Cell<bool>,
    frame_shown: Cell<bool>,
    status_bar: Entity<Pane>,
}

impl CachedPanes {
    pub(crate) fn new(cx: &mut Context<Ws>) -> (Self, Subscription) {
        let ws = cx.weak_entity();
        let pane = |cx: &mut Context<Ws>| {
            let ws = ws.clone();
            cx.new(|_| Pane {
                #[cfg(test)]
                draws: 0,
                ws,
                drawn: Drawn::Nothing,
                due: false,
                vis_sub: None,
            })
        };
        let panes = Self {
            frame: cx.new(|_| Frame(None)),
            sidebar: pane(cx),
            chat: pane(cx),
            held: Cell::new(None),
            chat_in_frame: Cell::new(false),
            chat_shown: Cell::new(false),
            frame_shown: Cell::new(false),
            status_bar: pane(cx),
        };
        let all = cx.observe_self(|ws, cx| {
            redraw(&ws.panes.sidebar, cx);
            redraw(&ws.panes.chat, cx);
        });
        (panes, all)
    }
}

fn redraw(pane: &Entity<Pane>, cx: &mut Context<Ws>) {
    pane.update(cx, |pane, cx| {
        pane.due = true;
        cx.notify();
    });
}

/// Draws the chat again and leaves the sidebar as it is, unless what it shows changed.
pub(crate) fn redraw_chat(ws: &Ws, cx: &mut Context<Ws>) {
    redraw(&ws.panes.chat, cx);
}

/// Draws the sidebar again and leaves the chat as it is.
pub(crate) fn redraw_sidebar(ws: &Ws, cx: &mut Context<Ws>) {
    redraw(&ws.panes.sidebar, cx);
}

/// Redraws the sidebar pane in place once it has been rendered, falling back to `cx.notify()`
/// before first draw or when the sidebar is hosted outside the cached pane.
pub(crate) fn notify_sidebar_change(ws: &Ws, cx: &mut Context<Ws>) {
    if ws.shell.sidebar_open && matches!(ws.panes.sidebar.read(cx).drawn, Drawn::Sidebar(_)) {
        redraw(&ws.panes.sidebar, cx);
    } else {
        cx.notify();
    }
}

/// Draws only the window chrome around the panes (leaving sidebar and chat cached unless
/// their drawn snapshot actually changed).
pub(crate) fn redraw_chrome(ws: &Ws, cx: &mut Context<Ws>) {
    if ws.panes.frame_shown.get() {
        ws.panes.frame.update(cx, |_, cx| cx.notify());
    } else {
        cx.notify();
    }
}

/// Draws only the bottom status-bar chip band, leaving the workspace, sidebar, and chat alone.
pub(crate) fn redraw_status_bar(ws: &Ws, cx: &mut Context<Ws>) {
    redraw(&ws.panes.status_bar, cx);
}

/// Redraws the status bar when its model changed, falling back to `cx.notify()` only when a
/// status-bar popover rendered outside the cached band is currently open.
pub(crate) fn notify_status_bar_change(ws: &Ws, cx: &mut Context<Ws>) {
    if ws.shell.context_usage_panel.is_some() || ws.shell.open_chip_menu().is_some() {
        cx.notify();
    } else {
        redraw_status_bar(ws, cx);
    }
}

/// What the chat shows beside the text of its messages, to tell whether a sync changed it.
#[derive(Clone, PartialEq)]
pub(crate) struct ChatLook {
    messages: u64,
    pictures: usize,
    phase: Option<Phase>,
    flags: [bool; 9],
    texts: [String; 2],
    lines: [Option<String>; 2],
    plugin_empty: Option<wings_ui::plugin_marks::PluginMark>,
    width: ReadingWidth,
    errors: ErrorCardUi,
    connection: ConnectionUi,
    card: Option<InteractiveToolCard>,
    approval: ApprovalUi,
    prompt: PromptUi,
}

impl ChatLook {
    pub(crate) fn of(ws: &Ws, phase: Option<Phase>) -> Self {
        let t = &ws.workspace.transcript;
        Self {
            messages: t.messages.revision(),
            pictures: t.attachment_images.len(),
            phase,
            flags: [
                t.busy,
                t.has_older,
                t.can_review,
                t.session_loading,
                t.has_session,
                t.show_session_spinner,
                t.session_loading_slow,
                t.session_load_failed,
                t.hide_timeline || t.hide_welcome,
            ],
            texts: [t.session_title.clone(), t.agent_name.clone()],
            lines: [t.provider_wait.clone(), t.error_banner.clone()],
            plugin_empty: t.plugin_empty.clone(),
            width: t.reading_width,
            errors: t.error_ui.clone(),
            connection: t.connection_ui.clone(),
            card: t.active_tool_card.clone(),
            approval: t.approval_ui.clone(),
            prompt: t.prompt_ui.clone(),
        }
    }
}

/// Draws after a sync: the whole chat, or only the window around it when nothing in the chat
/// changed since `before`.
pub(crate) fn redraw_after_sync(
    ws: &Ws,
    before: Option<ChatLook>,
    phase: Phase,
    cx: &mut Context<Ws>,
) {
    crate::prompt_suggestion_glue::sync_composer_input_suggestion(ws, cx);
    let t = &ws.workspace.transcript;
    if let (Some(tail), Some(old)) = (&ws.live.stream.offscreen, before.as_ref())
        && tail.unchanged(ws, old, phase, cx)
    {
        // Leave Drawn::Chat at its actual revision. Any subsequent frame (including
        // scrolling, a jump or a resize) will build the current transcript immediately.
        return;
    }
    let quiet = !ws.subagent_hover.is_active()
        && !t.busy
        && t.wait.is_idle()
        && !t.messages.is_empty()
        && before.is_some_and(|b| b == ChatLook::of(ws, Some(phase)));
    if quiet {
        redraw_chrome(ws, cx);
    } else {
        redraw_after_event(ws, cx);
    }
}

/// Draws the chat again after an event of the gateway, which can change an open hover card too.
pub(crate) fn redraw_after_event(ws: &Ws, cx: &mut Context<Ws>) {
    if ws.subagent_hover.is_active() {
        cx.notify();
    } else {
        redraw_chat(ws, cx);
        if !ws.panes.chat_shown.get() {
            redraw_chrome(ws, cx);
        }
    }
}

/// The whole window: `content` as a view of its own.
pub(crate) fn frame(ws: &Ws, content: impl IntoElement, cx: &mut Context<Ws>) -> AnyElement {
    let chat_shown = ws.panes.chat_in_frame.replace(false);
    ws.panes.chat_shown.set(chat_shown);
    ws.panes.frame_shown.set(true);
    let content = content.into_any_element();
    ws.panes
        .frame
        .update(cx, |frame, _| frame.0 = Some(content));
    ws.panes.frame.clone().into_any_element()
}

/// The pane, from its last drawing unless it is `due` or `now` is not what that was made from.
fn show(
    pane: &Entity<Pane>,
    now: Drawn,
    style: StyleRefinement,
    cx: &mut Context<Ws>,
) -> AnyElement {
    let missed = pane.update(cx, |pane, _| {
        let missed = !pane.due && pane.drawn != now;
        pane.drawn = now;
        missed
    });
    if !missed {
        return pane.clone().cached(style).into_any_element();
    }
    // Something changed while this draw was under way, too late to tell the pane.
    let mut host = div();
    *host.style() = style;
    host.child(pane.clone()).into_any_element()
}

/// The chat sidebar.
pub(crate) fn sidebar(ws: &Ws, window: &Window, cx: &mut Context<Ws>) -> Div {
    let (list, groups) = (&ws.workspace.sidebar, &ws.group_chats.sidebar);
    let online = ws.is_live_mode() && ws.workspace.is_online;
    let since_epoch = SystemTime::now().duration_since(UNIX_EPOCH);
    let hour = since_epoch.map_or(0, |t| t.as_secs() / 3_600);
    let anim_paused = !window.is_visible() || ws.image_lightbox.is_open();
    let anim_fps_bits = wings_ui::anim::indicator_fps().to_bits();
    let kept = matches!(&ws.panes.sidebar.read(cx).drawn, Drawn::Sidebar(was)
        if was.list == *list
            && was.groups == *groups
            && (was.online, was.hour, was.theme, was.anim_paused, was.anim_fps_bits)
                == (online, hour, ws.theme, anim_paused, anim_fps_bits));
    let style = StyleRefinement::default().size_full();
    let pane = if kept {
        tour_marks::carry(window, NEW_SESSION_MARK);
        ws.panes.sidebar.clone().cached(style).into_any_element()
    } else {
        let now = Sidebar {
            list: list.clone(),
            groups: groups.clone(),
            online,
            theme: ws.theme,
            hour,
            anim_paused,
            anim_fps_bits,
        };
        show(&ws.panes.sidebar, Drawn::Sidebar(Box::new(now)), style, cx)
    };
    let host = div().size_full().child(pane);
    host.child(tour_marks::mark("sessions-sidebar"))
}

/// The chat above the composer.
pub(crate) fn chat(ws: &Ws, bg: Hsla, bottom_pad: f32, cx: &mut Context<Ws>) -> AnyElement {
    ws.panes.chat_in_frame.set(true);
    let now = Drawn::Chat {
        messages: ws.workspace.transcript.messages.revision(),
        scroll_y: design(ws.transcript_scroll.offset().y).to_bits(),
        bottom_pad,
        bg,
        theme: Box::new(ws.theme),
        anim_paused: wings_ui::anim::is_paused(),
        anim_fps_bits: wings_ui::anim::indicator_fps().to_bits(),
        warm_tips: wings_ui::tooltip::is_warm(),
    };
    let style = StyleRefinement::default().flex_1().min_h_0().w_full();
    let pane = show(&ws.panes.chat, now, style, cx);
    let view = div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .w_full()
        .child(pane)
        .children(crate::workspace::find_glue::chat_overlay(ws, &ws.theme))
        .child(crate::link_preview_glue::transcript_probe(ws, cx));
    // A permission card counts only while it is drawn in every frame, so it is never kept.
    crate::device_consent::dock(ws, view, &ws.theme, cx).into_any_element()
}

/// Returns a copy of `model` with fields belonging to hidden status-bar chips cleared so
/// background ticks of hidden chips (like `running-timer` or `session-timer`) never force a redraw.
pub(crate) fn visible_status_bar(
    model: &StatusBarModel,
    hidden: &BTreeSet<String>,
) -> StatusBarModel {
    let mut out = model.clone();
    if hidden.contains("workspace-cwd") {
        out.cwd = None;
        out.project_name = None;
        out.cwd_is_home = false;
    }
    if hidden.contains("running-timer") {
        out.running_timer = None;
    }
    if hidden.contains("context-usage") {
        out.context_used = None;
        out.context_max = None;
        out.context_pct = None;
        out.context_estimated = false;
        out.context_bar = None;
        out.compressions = None;
        out.route_allowance = None;
        out.route_allowance_now_ms = None;
    }
    if hidden.contains("cache-hit-rate") {
        out.cache_hit_pct = None;
    }
    if hidden.contains("prompt-cache") {
        out.cache_live = false;
        out.prompt_cache_label = None;
        out.cache_miss = None;
    }
    if hidden.contains("tokens-per-second") {
        out.tokens_per_sec = None;
    }
    if hidden.contains("session-timer") {
        out.session_timer = None;
    }
    if hidden.contains("plan-usage") {
        out.plan_usage = None;
    }
    if hidden.contains("system-resources") {
        out.system_resources = None;
    }
    if hidden.contains("approval-mode") {
        out.mode_label = None;
        out.approvals_off = false;
        out.approvals_unread = false;
        out.approvals_per_agent = false;
    }
    out
}

/// Redraws the status bar only when a visible chip changed (or when a status-bar popover is open).
pub(crate) fn notify_status_bar_if_changed(
    ws: &Ws,
    prev_model: &StatusBarModel,
    prev_scope: u64,
    cx: &mut Context<Ws>,
) {
    if ws.shell.context_usage_panel.is_some() || ws.shell.open_chip_menu().is_some() {
        cx.notify();
        return;
    }
    let scope_changed = ws.shell.status_bar_scope != prev_scope;
    let vis_changed = visible_status_bar(prev_model, &ws.shell.hidden_items)
        != visible_status_bar(&ws.shell.status_bar, &ws.shell.hidden_items);
    if scope_changed || vis_changed {
        redraw_status_bar(ws, cx);
    }
}

fn status_bar_anim_paused(ws: &Ws, window: &Window, cx: &gpui::App) -> bool {
    !window.is_visible() || ws.image_lightbox.is_open() || cx.reduce_motion()
}

fn snapshot_status_bar(
    shell: &ShellState,
    theme: Theme,
    (anim_paused, anim_fps_bits): (bool, u32),
    window: &Window,
) -> StatusBarDrawn {
    StatusBarDrawn {
        model: visible_status_bar(&shell.status_bar, &shell.hidden_items),
        hidden: shell.hidden_items.clone(),
        order: shell.status_order.clone(),
        lift: shell.status_lift.clone(),
        scope: shell.status_bar_scope,
        theme,
        scale: cache_key(),
        viewport_w: design(window.viewport_size().width).to_bits(),
        rail_w: shell.docked_rail_width().to_bits(),
        anim_paused,
        anim_fps_bits,
    }
}

/// The bottom status-bar chip band, kept cached whenever none of its inputs changed.
pub(crate) fn status_bar(ws: &Ws, window: &Window, cx: &mut Context<Ws>) -> AnyElement {
    let paused = status_bar_anim_paused(ws, window, cx);
    let fps = wings_ui::anim::display_indicator_fps(window.refresh_interval(cx));
    let now = snapshot_status_bar(&ws.shell, ws.theme, (paused, fps.to_bits()), window);
    let kept = {
        let pane = ws.panes.status_bar.read(cx);
        !pane.due && matches!(&pane.drawn, Drawn::StatusBar(was) if **was == now)
    };
    let style = StyleRefinement::default()
        .flex_none()
        .w_full()
        .h(px(STATUS_BAR_BAND_HEIGHT));
    if kept {
        ws.panes.status_bar.clone().cached(style).into_any_element()
    } else {
        show(
            &ws.panes.status_bar,
            Drawn::StatusBar(Box::new(now)),
            style,
            cx,
        )
    }
}

#[cfg(test)]
#[path = "anim_clock_tests.rs"]
mod anim_tests;
#[cfg(test)]
#[path = "cached_panes_tests.rs"]
mod tests;
