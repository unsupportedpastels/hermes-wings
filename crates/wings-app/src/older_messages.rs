//! Loads a chat's older messages when the reader nears them, and all of them when find, select
//! all or a reply jump needs the whole chat.

use super::hold::can_auto_scroll;
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::workspace::WingsWorkspace;
use crate::workspace_actions::reply_glue;
use gpui::{
    App, Bounds, Context, Element, ElementId, GlobalElementId, InspectorElementId, LayoutId,
    Pixels, ScrollHandle, Style, Window, point, size,
};
use wings_transcript::model::TranscriptMessage;
use wings_transcript::windowing::WindowMetrics;
use wings_ui::scale::{design, px};

/// Older messages are asked for this many screens before the reader reaches the first loaded one.
const SCREENS_AHEAD: f32 = 1.5;
/// While the end of the chat is on screen, only a page that hardly fills it is not enough: opening
/// a chat is one read.
const SCREENS_AHEAD_AT_END: f32 = 0.25;

/// What to do once the whole chat is loaded.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum AfterWhole {
    SelectAll,
    JumpToReply(String, Box<ReplyOwner>),
    Target(Box<super::timeline_glue::actions::Target>),
}

pub(crate) fn displayed_tab<'a>(
    ws: &WingsWorkspace,
    cx: &'a App,
) -> Option<&'a wings_protocol::core::Tab> {
    crate::live_client::helpers::displayed_tab(
        &cx.try_global::<Pcg>()?.0,
        ws.live.last_timeline_rev.map(|t| t.0),
    )
}

/// A session ID alone can also belong to another window or a reopened tab.
/// One-use connections support older reads without offering a timeline scope.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ReplyOwner {
    generation: u64,
    view: u64,
    binding: u64,
    scope: Option<wings_protocol::core::history::timeline::Scope>,
}

impl ReplyOwner {
    fn capture(ws: &WingsWorkspace, cx: &App) -> Option<Self> {
        let tab = displayed_tab(ws, cx)?;
        Some(Self {
            generation: ws.live.connection_generation,
            view: tab.view_id,
            binding: tab.binding,
            scope: cx.global::<Pcg>().0.timeline_scope(tab.view_id),
        })
    }
}

pub(crate) fn load_reply(ws: &mut WingsWorkspace, id: &str, cx: &mut Context<WingsWorkspace>) {
    if ws.workspace.transcript.has_older
        && let Some(owner) = ReplyOwner::capture(ws, cx)
    {
        let after = AfterWhole::JumpToReply(id.to_owned(), Box::new(owner));
        want_whole(ws, Some(after), cx);
    }
}

pub(super) fn cancel_reply_jump(ws: &mut WingsWorkspace) {
    ws.transcript_follow
        .after_whole
        .take_if(|(_, action)| matches!(action, AfterWhole::JumpToReply(..)));
}

fn read(ws: &WingsWorkspace, cx: &mut Context<WingsWorkspace>, whole: bool) {
    let Some(tab) = displayed_tab(ws, cx) else {
        return;
    };
    queue(tab.view_id, whole, cx);
}

pub(super) fn show_earlier(view: u64, cx: &mut Context<WingsWorkspace>) {
    queue(view, false, cx);
}

fn queue(view: u64, whole: bool, cx: &mut Context<WingsWorkspace>) {
    let client = &mut cx.global_mut::<Pcg>().0;
    let queued = if whole {
        client.read_whole(view)
    } else {
        client.read_older(view)
    };
    if queued && let Some(wake) = WingsWorkspace::runtime_wake(cx) {
        wake.signal();
    }
}

/// Asks for every message of the open chat, then does `after`.
pub(crate) fn want_whole(
    ws: &mut WingsWorkspace,
    after: Option<AfterWhole>,
    cx: &mut Context<WingsWorkspace>,
) {
    if !ws.workspace.transcript.has_older {
        return;
    }
    super::timeline_glue::navigation::latest(ws);
    cancel_reply_jump(ws);
    if let Some(after) = after {
        let chat = ws.workspace.active_session_id.clone();
        ws.transcript_follow.after_whole = Some((chat, after));
    }
    read(ws, cx, true);
}

/// Makes room for older messages that arrived since the last frame, leaving the reader in place.
pub(super) fn before_layout(ws: &mut WingsWorkspace) {
    let Some(metrics) = ws.transcript_follow.window_metrics.active() else {
        return;
    };
    let added = metrics.absorb_older(&ws.workspace.transcript.messages);
    if added == 0.0 || !can_auto_scroll(ws) {
        return;
    }
    ws.transcript_follow.window_metrics.set_grown(added);
    if ws.transcript_follow.can_auto_follow() || ws.transcript_follow.is_pending_bottom() {
        return;
    }
    let at = ws.transcript_scroll.offset();
    ws.transcript_scroll
        .set_offset(point(at.x, at.y - px(added)));
    ws.transcript_follow.shift_down(added);
}

/// A deliberate wheel at the live edge may page during a drag, but never during a restore.
pub(super) fn held_wheel(ws: &mut WingsWorkspace, cx: &mut Context<WingsWorkspace>) {
    if ws.workspace.transcript.has_older
        && can_auto_scroll(ws)
        && !ws.transcript_follow.reading.is_restoring()
        && !super::timeline_glue::at_landing(ws)
    {
        read(ws, cx, false);
    }
}

/// After each layout: reads on when the reader is close to the first loaded message.
pub(super) fn after_layout(ws: &mut WingsWorkspace, cx: &mut Context<WingsWorkspace>) {
    let screen = design(ws.transcript_scroll.bounds().size.height);
    if screen > 0.0 && cx.has_global::<Pcg>() {
        cx.global_mut::<Pcg>().0.set_view_height(screen);
    }
    if let Some((chat, AfterWhole::JumpToReply(_, owner))) = &ws.transcript_follow.after_whole
        && ReplyOwner::capture(ws, cx).as_ref() != Some(owner.as_ref())
    {
        let here = *chat == ws.workspace.active_session_id;
        ws.transcript_follow.after_whole = None;
        if here {
            super::timeline_glue::navigation::wanted::gone(ws, cx);
        }
    }
    let has_older = ws.workspace.transcript.has_older;
    if !has_older {
        if let Some((chat, after)) = ws.transcript_follow.after_whole.take()
            && chat == ws.workspace.active_session_id
        {
            finish(ws, after, cx);
        }
        return;
    }
    if super::timeline_glue::navigation::after_layout(ws) || super::timeline_glue::at_landing(ws) {
        return;
    }
    let above = -design(ws.transcript_scroll.offset().y);
    let ahead = if ws.transcript_follow.can_auto_follow() {
        SCREENS_AHEAD_AT_END
    } else {
        SCREENS_AHEAD
    };
    // The release refresh runs this check again at the final position. Don't queue a
    // page just because the reader passed through the prefetch band during a drag.
    if screen > 0.0 && above < screen * ahead && !ws.workspace.transcript.scrollbar.is_dragging() {
        read(ws, cx, false);
    }
}

fn finish(ws: &mut WingsWorkspace, after: AfterWhole, cx: &mut Context<WingsWorkspace>) {
    match after {
        AfterWhole::SelectAll => {
            let tr = &ws.workspace.transcript;
            // A selection the user has dropped or changed meanwhile is theirs.
            if tr.selection.is_select_all() && tr.selection.select_all(&tr.messages) {
                cx.notify();
            }
        }
        AfterWhole::Target(target) => target.resume(ws, cx),
        AfterWhole::JumpToReply(id, _) => reply_glue::jump_to_reply(ws, &id, cx),
    }
}

/// A quoted message that is only not loaded yet can still be jumped to.
pub(crate) fn open_unloaded_replies(messages: &mut [TranscriptMessage], has_older: bool) {
    for reply in messages.iter_mut().filter_map(|m| m.reply_to.as_mut()) {
        let addressed = reply_glue::synthetic_row(&reply.message_id).is_some();
        reply.unavailable &= !(has_older && addressed);
    }
}

/// Zero-size element prepainted before the scroll container: when rows above the reader turn out
/// taller or shorter than estimated, it moves the viewport by the difference in the same frame.
pub(crate) struct ScrollHold {
    scroll: ScrollHandle,
    held: std::rc::Rc<std::cell::Cell<f32>>,
    metrics: Option<WindowMetrics>,
}

impl ScrollHold {
    pub(super) fn new(ws: &WingsWorkspace) -> Self {
        Self {
            scroll: ws.transcript_scroll.clone(),
            held: ws.transcript_follow.reading.held_slot(),
            metrics: ws.transcript_follow.window_metrics.active(),
        }
    }

    pub(crate) fn for_handle(scroll: ScrollHandle, metrics: WindowMetrics) -> Self {
        Self {
            scroll,
            held: std::rc::Rc::new(std::cell::Cell::new(0.0)),
            metrics: Some(metrics),
        }
    }
}

impl Element for ScrollHold {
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
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let style = Style {
            size: size(px(0.0).into(), px(0.0).into()),
            flex_shrink: 0.0,
            ..Style::default()
        };
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut (),
        window: &mut Window,
        _cx: &mut App,
    ) {
        let delta = self.metrics.as_ref().map_or(0.0, |m| m.hold_delta(window));
        if delta != 0.0 {
            let at = self.scroll.offset();
            self.scroll.set_offset(point(at.x, at.y - px(delta)));
            self.held.set(self.held.get() + delta);
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut (),
        _prepaint: &mut (),
        _window: &mut Window,
        _cx: &mut App,
    ) {
    }
}

#[cfg(test)]
#[path = "older_messages_tests.rs"]
mod tests;
