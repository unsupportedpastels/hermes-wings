//! Lifecycle state and dismissal guards for the sidebar subagent hover popover.
//!
//! Pairs a 280 ms hover open delay with a 160 ms hide grace so the pointer can cross the gap
//! between a row and its popover without flashing or sticking when rows move, rebuild, or vanish.

use std::time::Duration;

use gpui::{
    AnyElement, Context, DispatchPhase, IntoElement, MouseExitEvent, ParentElement, Styled, canvas,
    div,
};
use wings_protocol::core::Client;
use wings_sidebar::subagent_popover::{
    ActiveSubagentHover, SUBAGENT_POPOVER_OPEN_DELAY_MS, SubagentHoverEvent, SubagentHoverSource,
    apply_subagent_hover, is_popover_anchor_visible, sanitize_popover_px,
};
use wings_transcript::HoverController;
use wings_transcript::model::LinkHoverState;

use super::build_popover_state;
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::workspace::{ConnectionMode, WingsWorkspace};

/// Hover open delay (`280 ms`) before showing a sidebar subagent popover.
pub(crate) const fn hover_open_delay() -> Duration {
    Duration::from_millis(SUBAGENT_POPOVER_OPEN_DELAY_MS)
}

/// Hover hide-grace duration (`160 ms`) bridging the row-to-popover gap.
pub(crate) const fn hover_hide_grace() -> Duration {
    HoverController::hide_grace()
}

/// Result of applying a scoped [`SubagentHoverEvent`] to [`SubagentHoverState`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct HoverTransition {
    /// Whether the visible active hover target changed immediately.
    pub(crate) changed: bool,
    /// Generation token when a `280 ms` open delay was armed.
    pub(crate) schedule_open: Option<u64>,
    /// Generation token when a `160 ms` hide grace was armed.
    pub(crate) schedule_hide: Option<u64>,
}

/// Per-workspace sidebar subagent hover target with open-delay and hide-grace timers.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct SubagentHoverState {
    active: Option<ActiveSubagentHover>,
    pending_open: Option<(u64, ActiveSubagentHover)>,
    pending_leave: Option<SubagentHoverEvent>,
    pub(super) ctrl: HoverController,
    last_active_session: Option<String>,
}

impl SubagentHoverState {
    /// Creates an idle hover state seeded with the workspace's current `active_session`.
    pub(crate) const fn new(last_active_session: Option<String>) -> Self {
        Self {
            active: None,
            pending_open: None,
            pending_leave: None,
            ctrl: HoverController::new(),
            last_active_session,
        }
    }

    /// Returns the currently visible hovered row/popover target, if any.
    pub(crate) const fn active(&self) -> Option<&ActiveSubagentHover> {
        self.active.as_ref()
    }

    /// Returns `true` when a subagent popover is currently visible.
    pub(crate) const fn is_active(&self) -> bool {
        self.active.is_some()
    }

    /// Returns `true` when a popover is visible or waiting on its open delay.
    pub(crate) const fn is_open_or_pending(&self) -> bool {
        self.active.is_some() || self.pending_open.is_some()
    }

    fn arm_active_hide(&mut self) -> Option<u64> {
        let cur = self.active.as_ref()?;
        let same_pending = self.ctrl.is_hide_pending()
            && matches!(
                &self.pending_leave,
                Some(SubagentHoverEvent::Leave { session_id, source })
                    if *session_id == cur.session_id && *source == cur.source
            );
        if same_pending {
            return None;
        }
        let event = SubagentHoverEvent::Leave {
            session_id: cur.session_id.clone(),
            source: cur.source,
        };
        let token = self.ctrl.on_leave();
        self.pending_leave = Some(event);
        Some(token)
    }

    /// Applies `event`, delaying fresh row opens by `280 ms` and matching leaves by `160 ms`.
    pub(crate) fn apply_event(&mut self, event: SubagentHoverEvent) -> HoverTransition {
        match event {
            SubagentHoverEvent::Enter {
                session_id,
                anchor_y,
                source,
            } => {
                let anchor_y = sanitize_popover_px(anchor_y);
                let same_active = self
                    .active
                    .as_ref()
                    .is_some_and(|cur| cur.session_id == session_id);
                if same_active || source == SubagentHoverSource::Popover {
                    self.ctrl.on_enter();
                    self.pending_open = None;
                    self.pending_leave = None;
                    let ev = SubagentHoverEvent::Enter {
                        session_id,
                        anchor_y,
                        source,
                    };
                    let changed = apply_subagent_hover(&mut self.active, &ev);
                    return HoverTransition {
                        changed,
                        ..HoverTransition::default()
                    };
                }
                if let Some((_, pending)) = self.pending_open.as_mut()
                    && pending.session_id == session_id
                    && pending.source == source
                {
                    pending.anchor_y = anchor_y;
                    return HoverTransition::default();
                }
                let token = self.ctrl.on_enter();
                self.pending_leave = None;
                self.pending_open = Some((
                    token,
                    ActiveSubagentHover {
                        session_id,
                        anchor_y,
                        source,
                    },
                ));
                HoverTransition {
                    schedule_open: Some(token),
                    ..HoverTransition::default()
                }
            }
            SubagentHoverEvent::Leave { session_id, source } => {
                let canceled_open = self
                    .pending_open
                    .as_ref()
                    .is_some_and(|(_, p)| p.session_id == session_id && p.source == source);
                if canceled_open {
                    self.pending_open = None;
                    self.ctrl.cancel();
                    return HoverTransition {
                        schedule_hide: self.arm_active_hide(),
                        ..HoverTransition::default()
                    };
                }
                let hit = self
                    .active
                    .as_ref()
                    .is_some_and(|c| c.session_id == session_id && c.source == source);
                if !hit {
                    return HoverTransition::default();
                }
                HoverTransition {
                    schedule_hide: self.arm_active_hide(),
                    ..HoverTransition::default()
                }
            }
            SubagentHoverEvent::Drift { session_id } => {
                if self
                    .pending_open
                    .as_ref()
                    .is_some_and(|(_, p)| p.session_id == session_id)
                {
                    self.pending_open = None;
                    self.ctrl.cancel();
                }
                if self
                    .active
                    .as_ref()
                    .is_some_and(|c| c.session_id == session_id)
                {
                    return HoverTransition {
                        schedule_hide: self.arm_active_hide(),
                        ..HoverTransition::default()
                    };
                }
                HoverTransition::default()
            }
        }
    }

    /// Promotes the pending open target when its `token` is still current.
    pub(crate) fn confirm_open(&mut self, token: u64) -> bool {
        let matches = self.pending_open.as_ref().is_some_and(|(t, _)| *t == token);
        if !matches {
            return false;
        }
        let Some((_, target)) = self.pending_open.take() else {
            return false;
        };
        let changed = self.active.as_ref() != Some(&target);
        self.active = Some(target);
        changed
    }

    /// Drops a pending open matching `token` (e.g. row vanished during delay) and arms hide for any
    /// still-visible older popover so it does not linger.
    fn drop_pending_open(&mut self, token: u64) -> Option<u64> {
        if self.pending_open.as_ref().is_some_and(|(t, _)| *t == token) {
            self.pending_open = None;
            return self.arm_active_hide();
        }
        None
    }

    /// Finalizes a deferred `Leave` when its `token` still matches the active epoch.
    pub(crate) fn confirm_hide(&mut self, token: u64) -> bool {
        self.ctrl.confirm_hide(token)
            && self
                .pending_leave
                .take()
                .is_some_and(|l| apply_subagent_hover(&mut self.active, &l))
    }

    /// Clears active and pending hover targets immediately and cancels any pending timers.
    /// Returns `true` when a visible popover was dismissed.
    pub(crate) fn clear(&mut self) -> bool {
        self.ctrl.cancel();
        self.pending_open = None;
        self.pending_leave = None;
        self.active.take().is_some()
    }

    /// Clears hover state on disconnect, sidebar close, or active-session switch.
    pub(crate) fn sync_context(&mut self, online: bool, open: bool, active: Option<&str>) -> bool {
        let switched = self.last_active_session.as_deref() != active;
        if switched {
            self.last_active_session = active.map(str::to_owned);
        }
        if !online || !open || switched {
            self.clear()
        } else {
            false
        }
    }
}

fn can_show(ws: &WingsWorkspace) -> bool {
    ws.workspace.is_online
        && ws.connection_mode == ConnectionMode::Connected
        && ws.shell.sidebar_open
        && ws.shell.active_nav.is_native()
}

fn is_target_valid(
    ws: &WingsWorkspace,
    target: &ActiveSubagentHover,
    client: Option<&Client>,
) -> bool {
    is_popover_anchor_visible(&ws.workspace.sidebar, &target.session_id)
        && client.is_none_or(|c| build_popover_state(c, &ws.workspace, target).is_some())
}

fn clear_link_hover(ws: &mut WingsWorkspace) -> bool {
    ws.hover_ctrl.cancel();
    if ws.workspace.transcript.active_hover != LinkHoverState::None {
        ws.workspace.transcript.clear_hover();
        true
    } else {
        false
    }
}

/// Immediately dismisses both the sidebar subagent popover and any transcript link hover card.
pub(crate) fn dismiss_all_hovers(ws: &mut WingsWorkspace, cx: &mut Context<WingsWorkspace>) {
    let sub = ws.subagent_hover.clear();
    let link = clear_link_hover(ws);
    if sub || link {
        cx.notify();
    }
}

/// Synchronizes `ws.subagent_hover` against connection, sidebar visibility, active session,
/// and whether the hovered row is still visible and eligible.
pub(crate) fn sync_hover_for_render(ws: &mut WingsWorkspace, client: Option<&Client>) {
    let online = ws.workspace.is_online && ws.connection_mode == ConnectionMode::Connected;
    let open = ws.shell.sidebar_open && ws.shell.active_nav.is_native();
    let _ = ws
        .subagent_hover
        .sync_context(online, open, ws.workspace.active_session_id.as_deref());
    if let Some((_, pending)) = ws.subagent_hover.pending_open.as_ref()
        && !is_target_valid(ws, pending, client)
    {
        ws.subagent_hover.pending_open = None;
    }
    if let Some(active) = ws.subagent_hover.active.as_ref()
        && !is_target_valid(ws, active, client)
    {
        let _ = ws.subagent_hover.clear();
    }
}

fn spawn_hide(token: u64, cx: &mut Context<WingsWorkspace>) {
    cx.spawn(async move |weak, cx| {
        cx.background_executor().timer(hover_hide_grace()).await;
        let _ = weak.update(cx, |this, cx| {
            let _ = this.subagent_hover.confirm_hide(token).then(|| cx.notify());
        });
    })
    .detach();
}

/// Applies `event` to `ws.subagent_hover`, enforcing one hover card at a time and scheduling
/// generation-stamped open-delay (`280 ms`) and hide-grace (`160 ms`) timers.
pub(crate) fn handle_hover(
    ws: &mut WingsWorkspace,
    event: SubagentHoverEvent,
    cx: &mut Context<WingsWorkspace>,
) {
    if !can_show(ws) {
        let _ = ws.subagent_hover.clear().then(|| cx.notify());
        return;
    }
    let tr = ws.subagent_hover.apply_event(event);
    let link_cleared = tr.changed && ws.subagent_hover.is_active() && clear_link_hover(ws);
    if tr.changed || link_cleared {
        cx.notify();
    }
    if let Some(token) = tr.schedule_open {
        cx.spawn(async move |weak, cx| {
            cx.background_executor().timer(hover_open_delay()).await;
            let _ = weak.update(cx, |this, cx| {
                let client = cx.try_global::<Pcg>().map(|g| &g.0);
                let valid = can_show(this)
                    && this
                        .subagent_hover
                        .pending_open
                        .as_ref()
                        .is_some_and(|(t, p)| *t == token && is_target_valid(this, p, client));
                if !valid {
                    if let Some(hide_tok) = this.subagent_hover.drop_pending_open(token) {
                        spawn_hide(hide_tok, cx);
                    }
                    return;
                }
                if this.subagent_hover.confirm_open(token) {
                    let _ = clear_link_hover(this);
                    cx.notify();
                }
            });
        })
        .detach();
    }
    if let Some(token) = tr.schedule_hide {
        spawn_hide(token, cx);
    }
}

/// Zero-size paint listener that clears active hover cards when the pointer exits the window.
/// Returns `None` while no hover card is open or pending, keeping idle renders free.
pub(crate) fn mouse_exit_guard(
    ws: &WingsWorkspace,
    cx: &Context<WingsWorkspace>,
) -> Option<AnyElement> {
    if !ws.subagent_hover.is_open_or_pending()
        && ws.workspace.transcript.active_hover == LinkHoverState::None
    {
        return None;
    }
    let weak = cx.entity().downgrade();
    let probe = canvas(
        |_, _, _| {},
        move |_, _, window, _| {
            let weak = weak.clone();
            window.on_mouse_event(move |_: &MouseExitEvent, phase, _, cx| {
                if phase == DispatchPhase::Bubble {
                    let _ = weak.update(cx, dismiss_all_hovers);
                }
            });
        },
    );
    Some(div().flex_none().size_0().child(probe).into_any_element())
}
