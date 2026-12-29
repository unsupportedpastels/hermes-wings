//! Owner-scoped per-tab transcript windowing persistence (`OPT-7`) and dock height
//! helpers extracted from [`super`] to keep `workspace_scroll.rs` under 800 LOC.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;
use wings_ui::scale::{design, px};

use gpui::{App, Div, Hsla, ListOffset, ParentElement, Pixels, ScrollHandle, Styled, Window, div};
use wings_tokens::generated::spacing;
use wings_transcript::clarify_slot::{
    ClarifyInputSlot, render_transcript_with_clarify_input_windowed,
};
use wings_transcript::model::TranscriptAction;
use wings_transcript::prompt_editor::with_prompt_editor;
use wings_transcript::view::ScrollPillState;
use wings_transcript::windowing::{TabMetricsMap, Viewport, WindowMetrics};
use wings_ui::Theme;

use super::hold::{active_session_key, can_auto_scroll};
use super::{ROUNDING_EPSILON_PX, geometry};
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::workspace::{ConnectionMode, WingsWorkspace};

#[path = "warm_open.rs"]
mod warm_open;

const ACTIVE_FALLBACK_TAB: &str = "__active__";
const SCROLL_DRIFT_EPS_PX: f32 = 0.5;

#[derive(Clone, Debug, PartialEq, Eq)]
struct WindowEpoch {
    mode: ConnectionMode,
    conn_gen: u64,
    connection_id: String,
    client_epoch: Option<u128>,
    state_preset: Option<String>,
}

impl WindowEpoch {
    fn capture(ws: &WingsWorkspace, client_epoch: Option<u128>) -> Self {
        Self {
            mode: ws.connection_mode,
            conn_gen: ws.live.connection_generation,
            connection_id: ws.workspace.connection_id.clone(),
            client_epoch,
            state_preset: ws.options.state_preset.clone(),
        }
    }
}

fn client_epoch_in_app(ws: &WingsWorkspace, cx: &App) -> Option<u128> {
    (ws.connection_mode == ConnectionMode::Connected)
        .then(|| cx.try_global::<Pcg>().map(|g| g.0.sidebar_epoch.as_u128()))
        .flatten()
}

#[derive(Clone, Debug, Default)]
struct TabWindowMetricsInner {
    epoch: Option<WindowEpoch>,
    map: TabMetricsMap,
    active_tab: Option<String>,
    active_metrics: Option<WindowMetrics>,
    follow_tail_this_frame: bool,
    last_rendered_scroll_top: Option<f32>,
    last_rendered_following: bool,
    /// Height added above by older messages, before the scroll container knows of it.
    grown: f32,
    warm: warm_open::WarmOpen,
}

/// Owner-scoped per-tab [`WindowMetrics`] store held by [`super::TranscriptFollowState`].
///
/// Automatically drops when its owning [`WingsWorkspace`] drops (never a global `static`),
/// resets when connection epoch/mode/preset changes or a tab switches sessions, and prunes
/// closed tabs while keeping total entries bounded by `MAX_TAB_WINDOW_METRICS`.
#[derive(Clone, Debug, Default)]
pub(crate) struct TabWindowMetrics(Rc<RefCell<TabWindowMetricsInner>>);

impl TabWindowMetrics {
    /// The row heights of the chat on screen, once it has been drawn.
    pub(crate) fn active(&self) -> Option<WindowMetrics> {
        self.0.borrow().active_metrics.clone()
    }
    pub(super) fn set_grown(&self, by: f32) {
        self.0.borrow_mut().grown = by;
    }
}
/// How far the transcript can scroll, counting older messages this frame is about to add.
pub(super) fn max_offset_y(ws: &WingsWorkspace) -> f32 {
    let grown = ws.transcript_follow.window_metrics.0.borrow().grown;
    design(ws.transcript_scroll.max_offset().y) + grown
}
#[cfg(test)]
impl TabWindowMetrics {
    pub(crate) fn len(&self) -> usize {
        self.0.borrow().map.len()
    }
    pub(crate) fn contains_tab(&self, key: &str) -> bool {
        self.0.borrow().map.contains_tab(key)
    }
}

fn resolve_tabs_in_app(ws: &WingsWorkspace, cx: &App) -> (String, HashSet<String>) {
    if ws.is_live_mode()
        && let Some(global) = cx.try_global::<Pcg>()
    {
        let client = &global.0;
        if !client.tabs.is_empty() {
            let live: HashSet<String> = client
                .tabs
                .iter()
                .map(|t| format!("view-{}", t.view_id))
                .collect();
            let active = client.tabs.get(client.selected).map_or_else(
                || ACTIVE_FALLBACK_TAB.to_owned(),
                |t| format!("view-{}", t.view_id),
            );
            return (active, live);
        }
    }
    resolve_tabs_without_app(ws)
}

fn resolve_tabs_without_app(ws: &WingsWorkspace) -> (String, HashSet<String>) {
    if ws.shell.tabs.is_empty() {
        let mut live = HashSet::with_capacity(1);
        live.insert(ACTIVE_FALLBACK_TAB.to_owned());
        return (ACTIVE_FALLBACK_TAB.to_owned(), live);
    }
    let live: HashSet<String> = ws
        .shell
        .tabs
        .iter()
        .map(|t| format!("tab:{}", t.id))
        .collect();
    let active = ws.shell.active_tab().map_or_else(
        || ACTIVE_FALLBACK_TAB.to_owned(),
        |t| format!("tab:{}", t.id),
    );
    (active, live)
}

fn sync_inner(
    ws: &WingsWorkspace,
    active_tab: String,
    live_tabs: &HashSet<String>,
    client_epoch: Option<u128>,
    cx: Option<&App>,
) -> WindowMetrics {
    let epoch = WindowEpoch::capture(ws, client_epoch);
    let session = active_session_key(ws);
    let mut inner = ws.transcript_follow.window_metrics.0.borrow_mut();
    if inner.epoch.as_ref() != Some(&epoch) {
        inner.map.clear();
        inner.active_tab = None;
        inner.active_metrics = None;
        inner.last_rendered_scroll_top = None;
        inner.warm.clear_saved();
        inner.epoch = Some(epoch);
    }
    let TabWindowMetricsInner { map, warm, .. } = &mut *inner;
    warm.sync_tabs(map, &active_tab, live_tabs, session.as_deref(), ws, cx);
    let metrics = inner.map.get_or_insert(&active_tab, session.as_deref());
    if ws.workspace.transcript.messages.is_empty() {
        metrics.clear();
    }
    (inner.active_tab, inner.active_metrics) = (Some(active_tab), Some(metrics.clone()));
    (inner.follow_tail_this_frame, inner.grown) = (false, 0.0);
    if let Some(cx) = cx {
        inner.warm.arm(ws, &metrics, cx);
    }
    metrics
}
/// Synchronizes epoch, prunes closed tabs, and selects/resets the active tab's [`WindowMetrics`].
pub(crate) fn sync_for_render(ws: &WingsWorkspace, cx: &App) {
    let (active, live) = resolve_tabs_in_app(ws, cx);
    let _ = sync_inner(ws, active, &live, client_epoch_in_app(ws, cx), Some(cx));
}

/// Marks the active render frame as explicitly following the transcript tail (used when
/// a non-live `ScrollToBottom` consumes `arm_bottom` before rendering).
pub(crate) fn mark_follow_tail(ws: &WingsWorkspace) {
    ws.transcript_follow
        .window_metrics
        .0
        .borrow_mut()
        .follow_tail_this_frame = true;
}

/// Returns `true` when post-layout geometry drifted away from the rendered window slice
/// (or a mid-frame resize requested remeasurement) and a single redraw is required.
pub(crate) fn needs_refresh(ws: &WingsWorkspace, raw_offset_y: f32, raw_max_y: f32) -> bool {
    let count = ws.workspace.transcript.messages.len();
    let inner = ws.transcript_follow.window_metrics.0.borrow();
    let Some(metrics) = inner.active_metrics.as_ref().filter(|m| m.windows(count)) else {
        return false;
    };
    if metrics.take_needs_remeasure() {
        return true;
    }
    if inner.last_rendered_following {
        return false;
    }
    let Some(rendered_top) = inner.last_rendered_scroll_top else {
        return false;
    };
    if metrics.measured_len() == 0 {
        return false;
    }
    let (_, clamped_y, _) = geometry(raw_offset_y, raw_max_y);
    let current_top = (-clamped_y).max(0.0);
    (current_top - rendered_top).abs() > SCROLL_DRIFT_EPS_PX
}

fn viewport_for_render(ws: &WingsWorkspace, follow_tail: bool) -> (Viewport, f32) {
    let bounds = ws.transcript_scroll.bounds();
    let raw_off = design(ws.transcript_scroll.offset().y);
    let (max_y, clamped_y, _) = geometry(raw_off, max_offset_y(ws));
    let scroll_top = if max_y > 0.0 {
        (-clamped_y).max(0.0)
    } else if raw_off.is_finite() && raw_off < 0.0 {
        -raw_off
    } else {
        0.0
    };
    let anchor = (!follow_tail).then_some(ListOffset {
        item_ix: 0,
        offset_in_item: px(scroll_top),
    });
    (
        Viewport {
            size: bounds.size,
            anchor,
        },
        scroll_top,
    )
}

/// Renders the workspace transcript, activating [`WindowMetrics`] virtualization whenever
/// `messages.len() >= BLOCK_THRESHOLD` and preserving the unwindowed path below it.
pub(crate) fn render_transcript(
    ws: &WingsWorkspace,
    slot: Option<ClarifyInputSlot>,
    theme: &Theme,
    on_action: impl Fn(TranscriptAction, &mut Window, &mut App) + 'static,
) -> Div {
    let (metrics, follow_tail) = {
        let inner = ws.transcript_follow.window_metrics.0.borrow();
        let client_epoch = inner.epoch.as_ref().and_then(|e| e.client_epoch);
        let epoch = WindowEpoch::capture(ws, client_epoch);
        let needs_sync = inner.active_metrics.is_none() || inner.epoch.as_ref() != Some(&epoch);
        let follow = inner.follow_tail_this_frame
            || (can_auto_scroll(ws)
                && (ws.transcript_follow.can_auto_follow()
                    || ws.transcript_follow.is_pending_bottom()));
        if needs_sync {
            drop(inner);
            let (active, live) = resolve_tabs_without_app(ws);
            (sync_inner(ws, active, &live, client_epoch, None), follow)
        } else {
            let m = inner.active_metrics.clone().unwrap_or_default();
            (m, follow)
        }
    };
    metrics.set_scroll(&ws.transcript_scroll);
    let (mut viewport, mut scroll_top) = viewport_for_render(ws, follow_tail);
    let count = ws.workspace.transcript.messages.len();
    {
        let mut inner = ws.transcript_follow.window_metrics.0.borrow_mut();
        inner.follow_tail_this_frame = false;
        let TabWindowMetricsInner { map, warm, .. } = &mut *inner;
        let (vp, st) = (&mut viewport, &mut scroll_top);
        warm.prepare(ws, map, &metrics, (follow_tail, *theme), vp, st);
        inner.last_rendered_following = follow_tail;
        inner.last_rendered_scroll_top = metrics.windows(count).then_some(scroll_top);
    }
    let root = with_prompt_editor(crate::prompt_glue::slot_with_theme(ws, theme), || {
        render_transcript_with_clarify_input_windowed(
            &ws.workspace.transcript,
            Some((viewport, &metrics)),
            Some(&ws.chip_bounds),
            Some(&ws.transcript_pill),
            slot,
            theme,
            on_action,
        )
    });
    warm_open::observe(ws, root, follow_tail, *theme)
}

/// Builds the stacked composer dock footer and records measured `composer-surface` height.
pub(crate) fn dock_foot(
    mut composer: Div,
    bg: Hsla,
    has_grip: bool,
    geometry: Option<Rc<crate::plugin_overlay::ChatGeometry>>,
) -> (Div, Rc<Cell<Pixels>>) {
    let surf_h = Rc::new(Cell::new(px(0.0)));
    let s = Rc::clone(&surf_h);
    let g = px(spacing::PORTAL_COLUMN_CONVERSATION_GUTTER);
    let mut foot = div().flex_none().w_full().flex().justify_center().bg(bg);
    if has_grip {
        composer = composer.on_children_prepainted(move |ch, _, _| {
            s.set(ch.last().map_or(px(0.0), |b| b.size.height));
        });
    } else {
        foot = foot.on_children_prepainted(move |ch, _, _| {
            s.set(ch.first().map_or(px(0.0), |b| b.size.height));
        });
    }
    let composer = crate::plugin_overlay::measure_composer(composer, geometry);
    (foot.px(g).pt(px(16.0)).pb(px(12.0)).child(composer), surf_h)
}

/// Wraps `foot` so its measured height is recorded immediately after its own prepaint
/// (before `scroll` when `stage` uses `with_dynamic_prepaint_order`), arming
/// `scroll_to_bottom()` inside the same frame instead of waiting for Frame N+1.
pub(crate) fn track_dock_foot(
    foot: Div,
    pill: ScrollPillState,
    scroll: ScrollHandle,
    dock_h: Rc<Cell<(f32, bool)>>,
    surf_h: Rc<Cell<Pixels>>,
    pane: Option<gpui::WeakEntity<WingsWorkspace>>,
) -> Div {
    div()
        .flex_none()
        .w_full()
        .child(foot)
        .on_children_prepainted(move |children, window, cx| {
            let Some(fb) = children.first() else {
                return;
            };
            let old_pad = pill.dock_bucket_delta_px().max(0.0);
            let sf = surf_h.get();
            let pinned = dock_h.get().1;
            let (max_y, eps) = (scroll.max_offset().y, px(ROUNDING_EPSILON_PX));
            let at_bottom = max_y > px(0.0) && scroll.offset().y <= -max_y + eps;
            if !record_dock(&pill, &scroll, &dock_h, fb.size.height, sf) {
                return;
            }
            let new_pad = pill.dock_bucket_delta_px().max(0.0);
            // When `bottom_pad_px` grows, Frame N's `scroll` still carries `old_pad` and
            // consumes the immediate `scroll_to_bottom()`; re-arm for the deferred refresh
            // frame that applies `new_pad`.
            let pad_grew = at_bottom && pinned && new_pad > old_pad + 0.5;
            let (sh, dh) = (scroll.clone(), Rc::clone(&dock_h));
            let pane = pane.clone();
            window.defer(cx, move |w, cx| {
                let (cur_max, eps) = (sh.max_offset().y, px(ROUNDING_EPSILON_PX));
                if pad_grew && dh.get().1 && cur_max > px(0.0) && sh.offset().y <= -cur_max + eps {
                    sh.scroll_to_bottom();
                }
                if let Some(pane) = pane {
                    let _ = pane.update(cx, |_, cx| cx.notify());
                } else {
                    w.refresh();
                }
            });
        })
}

/// Records dock and surface heights. A chat that follows the newest message goes on showing it.
pub(crate) fn record_dock(
    p: &ScrollPillState,
    sh: &ScrollHandle,
    surf_cell: &Cell<(f32, bool)>,
    dh: Pixels,
    sf: Pixels,
) -> bool {
    let (dh, sf) = (design(dh), design(sf));
    let old_pad = p.dock_bucket_delta_px().max(0.0);
    let (inset, fold) = (
        p.record_dock_height(dh),
        p.record_fold_extension(ScrollPillState::fold_extension_for_dock(dh, sf)),
    );
    let new_pad = p.dock_bucket_delta_px().max(0.0);
    let (prev, pinned) = surf_cell.get();
    let valid = sf.is_finite() && sf > 0.0;
    let defer_shrink = valid && prev > 0.0 && sf < prev - 0.5 && new_pad < old_pad - 0.5;
    let changed = valid && (sf - prev).abs() > 0.5;
    if valid && !defer_shrink {
        surf_cell.set((sf, pinned));
    }
    let (max_y, eps) = (sh.max_offset().y, px(ROUNDING_EPSILON_PX));
    if (inset || changed) && pinned && max_y > px(0.0) && sh.offset().y <= -max_y + eps {
        sh.scroll_to_bottom();
    }
    inset || fold || changed
}

#[cfg(test)]
mod tests {
    use gpui::{TestAppContext, VisualTestContext, point, px};
    use wings_shell::model::{ShellAction, TabItem};
    use wings_transcript::model::{MessageRole, TranscriptAction, TranscriptMessage};
    use wings_transcript::windowing::BLOCK_THRESHOLD;

    use crate::install_test_guards;
    use crate::workspace::ConnectionMode;
    use crate::workspace::workspace_scroll::tests::{
        draw_frame, edit, long_transcript_workspace, open_ws, scroll_pos,
    };
    use crate::workspace::workspace_scroll::timeline_glue;

    #[gpui::test]
    fn windowed_workspace_virtualizes_jumps_off_window_and_cleans_up_tabs(cx: &mut TestAppContext) {
        install_test_guards();
        let mut loaded = long_transcript_workspace("w-1", 48);
        loaded.transcript.messages[4].content = "Early user prompt four".into();
        loaded.transcript.messages[5].role = MessageRole::Assistant;
        loaded.transcript.messages[5].content = "Early assistant reply five".into();
        let (w, mut v) = open_ws(loaded, ConnectionMode::Connected, (1200.0, 500.0), cx);
        edit(&w, &mut v, |ws| {
            ws.shell.tabs = vec![TabItem::new("w-1", "One"), TabItem::new("w-2", "Two")];
            ws.shell.select_tab("w-1");
        });
        draw_frame(&mut v);
        let (m0, o0) = scroll_pos(&w, &v);
        assert!(
            m0 > px(400.0) && o0 == -m0,
            "bottom-follow stays pinned at tail"
        );
        let snap = w
            .read_with(&v, |ws, _| {
                let m = ws.transcript_follow.window_metrics.active().unwrap();
                (
                    m.measured_len(),
                    m.last_slice().unwrap(),
                    ws.transcript_follow.window_metrics.len(),
                )
            })
            .unwrap();
        assert_eq!(snap.0, 48);
        assert!(
            snap.1.is_virtualized(),
            "expected < 48 rendered, got {:?}",
            snap.1
        );
        assert!(
            snap.1.visible_start > 5,
            "m-4/m-5 must be off-window: {:?}",
            snap.1
        );
        assert_eq!(snap.2, 1);

        // JumpToMessage to off-window user row m-4 scrolls there and renders it.
        let cb = w
            .update(&mut v, |_, _, cx| timeline_glue::bind_transcript_cb(cx))
            .unwrap();
        v.update(|win, app| cb(TranscriptAction::JumpToMessage("m-4".into()), win, app));
        draw_frame(&mut v);
        let after_m4 = w
            .read_with(&v, |ws, _| {
                let sl = ws
                    .transcript_follow
                    .window_metrics
                    .active()
                    .unwrap()
                    .last_slice()
                    .unwrap();
                (
                    !ws.transcript_follow.is_pinned(),
                    sl.visible_start <= 4 && 4 < sl.visible_end,
                )
            })
            .unwrap();
        assert_eq!(after_m4, (true, true), "m-4 rendered and pinned disarmed");

        // Scroll back to bottom, then JumpToReply to off-window assistant row m-5.
        edit(&w, &mut v, |ws| {
            let max_y = ws.transcript_scroll.max_offset().y;
            ws.transcript_scroll.set_offset(point(px(0.0), -max_y));
        });
        draw_frame(&mut v);
        w.update(&mut v, |ws, win, cx| {
            ws.handle_transcript_action_in(TranscriptAction::JumpToReply("m-5".into()), win, cx);
        })
        .unwrap();
        draw_frame(&mut v);
        let after_m5 = w
            .read_with(&v, |ws, _| {
                let sl = ws
                    .transcript_follow
                    .window_metrics
                    .active()
                    .unwrap()
                    .last_slice()
                    .unwrap();
                let tr = &ws.workspace.transcript;
                assert_eq!(
                    tr.selection.reply_highlight_target().as_deref(),
                    Some("m-5")
                );
                let reply = tr
                    .selection
                    .debug_block_bounds()
                    .into_iter()
                    .find(|b| b.1 == "Early assistant reply five")
                    .expect("mounted original")
                    .2;
                let viewport = ws.transcript_scroll.bounds();
                let prompt = ws.transcript_follow.window_metrics.active().unwrap();
                let pinned = prompt.row_top_offset(5) - prompt.row_body_top(4) + 1.0;
                let top = tr.message_tops.borrow().get("m-5").unwrap();
                assert!(top >= pinned && reply.bottom() <= viewport.bottom());
                assert!((reply.origin.y - viewport.origin.y - px(top)).abs() <= px(1.0));
                (
                    sl.visible_start <= 5 && 5 < sl.visible_end,
                    reply.center().y - viewport.center().y,
                )
            })
            .unwrap();
        assert!(after_m5.0, "m-5 rendered after JumpToReply");
        assert!(
            after_m5.1.abs() <= px(1.0),
            "m-5 center error: {:?}",
            after_m5.1
        );

        // Switching sessions inside the same tab resets metrics; switching tabs retains & closes cleanly.
        w.update(&mut v, |ws, win, cx| {
            ws.handle_shell_action(ShellAction::SelectTab("w-2".into()), win, cx);
        })
        .unwrap();
        draw_frame(&mut v);
        assert!(
            w.read_with(&v, |ws, _| ws
                .transcript_follow
                .window_metrics
                .contains_tab("tab:w-1"))
                .unwrap()
        );
        w.update(&mut v, |ws, win, cx| {
            ws.handle_shell_action(ShellAction::CloseTab("w-1".into()), win, cx);
        })
        .unwrap();
        draw_frame(&mut v);
        assert!(
            !w.read_with(&v, |ws, _| ws
                .transcript_follow
                .window_metrics
                .contains_tab("tab:w-1"))
                .unwrap()
        );

        // Below BLOCK_THRESHOLD stays unwindowed.
        edit(&w, &mut v, |ws| {
            ws.workspace.transcript.messages = (0..(BLOCK_THRESHOLD - 1))
                .map(|i| TranscriptMessage {
                    id: format!("s-{i}"),
                    role: MessageRole::User,
                    content: format!("Short {i}"),
                    ..Default::default()
                })
                .collect();
        });
        let small = w
            .read_with(&v, |ws, _| {
                ws.transcript_follow
                    .window_metrics
                    .active()
                    .unwrap()
                    .last_slice()
            })
            .unwrap();
        assert!(small.is_none());
        let _: &mut VisualTestContext = &mut v;
    }

    #[gpui::test]
    fn windowed_height_feedback_converges_and_session_switch_resets(cx: &mut TestAppContext) {
        install_test_guards();
        let loaded = long_transcript_workspace("conv-1", 40);
        let (w, mut v) = open_ws(loaded, ConnectionMode::Fixture, (1000.0, 440.0), cx);
        draw_frame(&mut v);
        let (m1, h1, max1) = w
            .read_with(&v, |ws, _| {
                let m = ws.transcript_follow.window_metrics.active().unwrap();
                (
                    m.measured_len(),
                    m.total_height(),
                    ws.transcript_scroll.max_offset().y,
                )
            })
            .unwrap();
        assert_eq!(m1, 40);
        assert!(h1 > 800.0 && max1 > px(300.0));

        // Second frame virtualizes while preserving total height and max_offset.
        draw_frame(&mut v);
        let (sl2, h2, max2) = w
            .read_with(&v, |ws, _| {
                let m = ws.transcript_follow.window_metrics.active().unwrap();
                (
                    m.last_slice().unwrap(),
                    m.total_height(),
                    ws.transcript_scroll.max_offset().y,
                )
            })
            .unwrap();
        assert!(sl2.is_virtualized());
        assert!((h2 - h1).abs() <= 0.5 && f32::from(max2 - max1).abs() <= 0.5);

        // Growing the visible assistant message updates total height without un-virtualizing.
        edit(&w, &mut v, |ws| {
            ws.workspace.transcript.messages[1]
                .content
                .push_str("\n\nExtra A\n\nExtra B\n\nExtra C\n\nExtra D");
        });
        let (h3, sl3) = w
            .read_with(&v, |ws, _| {
                let m = ws.transcript_follow.window_metrics.active().unwrap();
                (m.total_height(), m.last_slice().unwrap())
            })
            .unwrap();
        assert!(h3 > h2 + 40.0 && sl3.is_virtualized());

        // Switching sessions clears cached metrics (re-measured only on next frame).
        w.update(&mut v, |ws, win, cx| {
            ws.workspace.active_session_id = Some("conv-2".into());
            crate::workspace::workspace_scroll::sync(ws, win, cx);
            assert!(
                ws.transcript_follow
                    .window_metrics
                    .active()
                    .unwrap()
                    .is_empty()
            );
        })
        .unwrap();

        // Exactly at BLOCK_THRESHOLD (32) still virtualizes after measuring.
        edit(&w, &mut v, |ws| {
            ws.workspace.transcript.messages.truncate(BLOCK_THRESHOLD);
        });
        draw_frame(&mut v);
        let sl_eq = w
            .read_with(&v, |ws, _| {
                ws.transcript_follow
                    .window_metrics
                    .active()
                    .unwrap()
                    .last_slice()
                    .unwrap()
            })
            .unwrap();
        assert_eq!(sl_eq.count, BLOCK_THRESHOLD);
        assert!(sl_eq.is_virtualized());
    }

    #[gpui::test]
    fn passive_disconnect_collapsed_reconnect_and_fixture_resize_reset(cx: &mut TestAppContext) {
        use gpui::{BorrowAppContext, size};
        use wings_protocol::api::{Connection, Event};
        use wings_protocol::core::{Client, Phase};

        use super::{Pcg, sync_for_render};
        use crate::workspace::workspace_scroll::hold::can_auto_scroll;

        install_test_guards();
        let loaded = long_transcript_workspace("s-1", 40);
        let (w, mut v) = open_ws(loaded, ConnectionMode::Connected, (1000.0, 440.0), cx);
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut client = Client::new(tx);
        client.connect(Connection {
            url: "https://example.invalid".into(),
            token: "t1".into(),
            profile: "default".into(),
            oauth: false,
        });
        client.event(Event::Connecting("dialing".into()));
        client.event(Event::Connected);
        while client.tabs.len() < 2 {
            client.new_tab();
        }
        let tab2_key = format!("view-{}", client.tabs[1].view_id);
        v.update(|_, cx| cx.set_global(Pcg(client)));

        let seed_two_tabs = |w: &gpui::WindowHandle<crate::workspace::WingsWorkspace>,
                             v: &mut VisualTestContext,
                             cid: &str| {
            w.update(v, |ws, _, cx| {
                ws.connection_mode = ConnectionMode::Connected;
                ws.live.last_phase = Some(Phase::Online);
                ws.workspace.connection_id = cid.into();
                cx.update_global::<Pcg, _>(|g, _| g.0.selected = 0);
                sync_for_render(ws, cx);
                let m1 = ws.transcript_follow.window_metrics.active().unwrap();
                m1.record_slot_heights(px(800.0), &[50.0; 40]);
                cx.update_global::<Pcg, _>(|g, _| g.0.selected = 1);
                sync_for_render(ws, cx);
                ws.transcript_follow
                    .window_metrics
                    .active()
                    .unwrap()
                    .record_slot_heights(px(800.0), &[50.0; 40]);
                cx.update_global::<Pcg, _>(|g, _| g.0.selected = 0);
                sync_for_render(ws, cx);
                assert_eq!(ws.transcript_follow.window_metrics.len(), 2);
                m1
            })
            .unwrap()
        };

        // 1. Same-epoch re-sync preserves active handle and inactive tab.
        let m1 = seed_two_tabs(&w, &mut v, "local");
        w.update(&mut v, |ws, _, cx| {
            sync_for_render(ws, cx);
            let cur = ws.transcript_follow.window_metrics.active().unwrap();
            assert!(cur.ptr_eq(&m1) && cur.measured_len() == 40);
            assert!(ws.transcript_follow.window_metrics.contains_tab(&tab2_key));
        })
        .unwrap();

        // 2. Passive disconnect (mode -> Disconnected, connection_generation unchanged) clears all tabs.
        w.update(&mut v, |ws, _, cx| {
            let gen_before = ws.live.connection_generation;
            ws.connection_mode = ConnectionMode::Disconnected;
            ws.live.last_phase = Some(Phase::Lost);
            sync_for_render(ws, cx);
            assert_eq!(ws.live.connection_generation, gen_before);
            let cur = ws.transcript_follow.window_metrics.active().unwrap();
            assert!(cur.is_empty() && !cur.ptr_eq(&m1));
            assert!(!ws.transcript_follow.window_metrics.contains_tab(&tab2_key));
            assert_eq!(ws.transcript_follow.window_metrics.len(), 1);
        })
        .unwrap();

        // 3. Collapsed reconnect (Online -> Lost -> Online without an intervening render) resets.
        let m2 = seed_two_tabs(&w, &mut v, "local");
        w.update(&mut v, |ws, _, cx| {
            let gen_before = ws.live.connection_generation;
            cx.update_global::<Pcg, _>(|g, _| {
                g.0.phase = Phase::Online;
                g.0.event(Event::Disconnected("drop".into()));
                assert_eq!(g.0.phase, Phase::Lost);
                g.0.phase = Phase::Connecting;
                g.0.event(Event::Connected);
                assert_eq!(g.0.phase, Phase::Online);
            });
            ws.record_collapsed_drop(Phase::Lost, false);
            ws.connection_mode = ConnectionMode::Connected;
            ws.live.last_phase = Some(Phase::Online);
            sync_for_render(ws, cx);
            assert_eq!(ws.live.connection_generation, gen_before);
            let cur = ws.transcript_follow.window_metrics.active().unwrap();
            assert!(cur.is_empty() && !cur.ptr_eq(&m2));
            assert!(!ws.transcript_follow.window_metrics.contains_tab(&tab2_key));
        })
        .unwrap();

        // 4. Connection ID switch resets without changing mode or connection_generation.
        let m3 = seed_two_tabs(&w, &mut v, "local");
        w.update(&mut v, |ws, _, cx| {
            let gen_before = ws.live.connection_generation;
            ws.workspace.connection_id = "remote-2".into();
            sync_for_render(ws, cx);
            assert_eq!(ws.live.connection_generation, gen_before);
            let cur = ws.transcript_follow.window_metrics.active().unwrap();
            assert!(cur.is_empty() && !cur.ptr_eq(&m3));
            assert!(!ws.transcript_follow.window_metrics.contains_tab(&tab2_key));
        })
        .unwrap();

        // 5. Fixture mode (!can_auto_scroll) schedules deferred redraw on mid-frame resize and converges.
        let fx = long_transcript_workspace("fx-1", 40);
        let (fw, mut fv) = open_ws(fx, ConnectionMode::Fixture, (1000.0, 440.0), cx);
        draw_frame(&mut fv);
        draw_frame(&mut fv);
        let w_before = fw
            .read_with(&fv, |ws, _| {
                assert!(!can_auto_scroll(ws));
                let m = ws.transcript_follow.window_metrics.active().unwrap();
                assert!(m.last_slice().unwrap().is_virtualized());
                m.measured_width()
            })
            .unwrap();
        fv.simulate_resize(size(px(640.0), px(440.0)));
        fv.run_until_parked();
        let (len_after, w_after, pending) = fw
            .read_with(&fv, |ws, _| {
                let m = ws.transcript_follow.window_metrics.active().unwrap();
                (
                    m.measured_len(),
                    m.measured_width(),
                    m.take_needs_remeasure(),
                )
            })
            .unwrap();
        assert_eq!(len_after, 40);
        assert!(w_after < w_before && w_after > px(0.0));
        assert!(!pending);
    }
}
