//! A fresh tab has no layout. Reuse previously measured row heights when every
//! layout-affecting input and the warm cache entry match; otherwise fall back to
//! the plain-text opening measurer (or the ordinary full layout). A scrolled-up
//! reader is placed at the saved reply only when that row and its text are
//! proven unchanged; never keep a prior tab's scroll state.
use super::{
    App, Div, ListOffset, Pcg, ROUNDING_EPSILON_PX, TabMetricsMap, Theme, Viewport, WindowMetrics,
    WingsWorkspace, active_session_key, can_auto_scroll,
};
use crate::workspace_actions::browser_pane::RightPaneMode;
use gpui::{Pixels, Size, TextSystem, point};
use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::mem::size_of;
use std::sync::{Arc, Weak};
use wings_protocol::core::Client;
use wings_shell::narrow::Side;
use wings_transcript::model::{MessageRole, TranscriptMessage};
use wings_transcript::windowing::{BLOCK_THRESHOLD, RestoreOutcome, SavedHeights};
use wings_ui::scale::{design, device_scale, interface_scale, px};

const MAX_SAVED: usize = 24;
const MAX_SAVED_HEIGHT_CHATS: usize = 24;
const MAX_SAVED_HEIGHT_BYTES: usize = 4 * 1024 * 1024;
const MAX_EXACT_CONTENT_BYTES: usize = 4096;
const MIN_WARM_ROWS: usize = BLOCK_THRESHOLD;
const OFFSET_MATCH_EPS_PX: f32 = 0.5;
const SHIFT_APPLY_EPS_PX: f32 = 0.01;
const DIGEST_SEED_B: u64 = 0x9e37_79b9_7f4a_7c15;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LayoutStamp {
    win_w: u32,
    win_h: u32,
    scale: u32,
    left: bool,
    left_w: u32,
    right: bool,
    right_kind: u8,
    right_w: u32,
    right_bot: bool,
    status_bar: bool,
}

fn layout_stamp(ws: &WingsWorkspace, window_size: Size<Pixels>) -> LayoutStamp {
    let sh = &ws.shell;
    let bp = &ws.browser_pane;
    let left = sh.shows(Side::Left) && sh.docks(Side::Left);
    let right_shown = sh.shows(Side::Right) && sh.docks(Side::Right);
    let right_kind = if !right_shown {
        0
    } else if bp.tools.front().is_some() {
        1
    } else if bp.mode.is_active() {
        2
    } else if sh.overview_open {
        3
    } else {
        0
    };
    let right = right_kind != 0;
    let right_w = if !right {
        0
    } else if !bp.tools.tabs().is_empty() {
        bp.tools.width().to_bits()
    } else if right_kind == 2 {
        bp.width_px.to_bits()
    } else {
        sh.overview_width.to_bits()
    };
    LayoutStamp {
        win_w: f32::from(window_size.width).to_bits(),
        win_h: f32::from(window_size.height).to_bits(),
        scale: interface_scale().to_bits(),
        left,
        left_w: if left { sh.sidebar_width.to_bits() } else { 0 },
        right,
        right_kind,
        right_w,
        right_bot: right_kind == 2 && matches!(bp.mode, RightPaneMode::BotScreen),
        status_bar: sh.status_bar_shown(),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ContentCheck {
    Exact(Box<str>),
    Digest { len: usize, h1: u64, h2: u64 },
}

fn digest_str(s: &str) -> (u64, u64) {
    let mut a = DefaultHasher::new();
    0_u64.hash(&mut a);
    s.len().hash(&mut a);
    s.as_bytes().hash(&mut a);
    let mut b = DefaultHasher::new();
    DIGEST_SEED_B.hash(&mut b);
    s.len().hash(&mut b);
    s.as_bytes().hash(&mut b);
    (a.finish(), b.finish())
}

impl ContentCheck {
    fn from_str(s: &str) -> Self {
        if s.len() <= MAX_EXACT_CONTENT_BYTES {
            Self::Exact(s.into())
        } else {
            let (h1, h2) = digest_str(s);
            Self::Digest {
                len: s.len(),
                h1,
                h2,
            }
        }
    }

    fn matches(&self, s: &str) -> bool {
        match self {
            Self::Exact(want) => want.as_ref() == s,
            Self::Digest { len, h1, h2 } => s.len() == *len && digest_str(s) == (*h1, *h2),
        }
    }
}

#[derive(Clone, Debug)]
struct SavedPlace {
    key: String,
    row_id: String,
    created_at_ms: Option<i64>,
    content: ContentCheck,
    line_y: f32,
    row_y: f32,
    offset_y: f32,
    is_simple: bool,
}

impl SavedPlace {
    fn matches(
        &self,
        key: &str,
        msg: &TranscriptMessage,
        line_y: f32,
        row_y: f32,
        offset_y: f32,
        is_simple: bool,
    ) -> bool {
        self.key == key
            && self.row_id == msg.id
            && self.created_at_ms == msg.created_at_ms
            && self.content.matches(msg.content.as_str())
            && self.line_y == line_y
            && self.row_y == row_y
            && self.offset_y == offset_y
            && self.is_simple == is_simple
    }
}

#[derive(Clone, Debug)]
struct PaintedEnv {
    key: String,
    profile: String,
    stored_id: String,
    theme: Theme,
    backing: f32,
    layout: LayoutStamp,
    image_hints_rev: u64,
    generation: u64,
}

#[derive(Clone, Debug)]
struct SavedHeightEntry {
    key: String,
    profile: String,
    stored_id: String,
    token: u64,
    theme: Theme,
    layout: LayoutStamp,
    heights: SavedHeights,
}

impl SavedHeightEntry {
    fn bytes(&self) -> usize {
        size_of::<Self>()
            .saturating_add(self.key.len())
            .saturating_add(self.profile.len())
            .saturating_add(self.stored_id.len())
            .saturating_add(self.heights.bytes())
    }
}

#[derive(Clone, Debug)]
struct PendingOpen {
    text: Weak<TextSystem>,
    cache_token: Option<u64>,
}

#[derive(Clone, Debug)]
struct PendingShift {
    key: String,
    prev_y: f32,
}

#[derive(Clone, Debug, Default)]
pub(super) struct WarmOpen {
    backing: Option<f32>,
    window_size: Option<Size<Pixels>>,
    painted_layout: Option<LayoutStamp>,
    observer: Option<std::rc::Rc<gpui::Subscription>>,
    pending: Option<PendingOpen>,
    active_cache_id: Option<(String, String)>,
    saved: Vec<SavedPlace>,
    saved_heights: Vec<SavedHeightEntry>,
    saved_height_bytes: usize,
    last_cache_gen: Option<u64>,
    last_theme: Option<Theme>,
    tab_envs: HashMap<String, PaintedEnv>,
    pending_shift: Option<PendingShift>,
}

impl WarmOpen {
    fn current_layout(&self, ws: &WingsWorkspace) -> Option<LayoutStamp> {
        let stamp = layout_stamp(ws, self.window_size?);
        (self.painted_layout == Some(stamp)).then_some(stamp)
    }

    fn layout_matches(&self, ws: &WingsWorkspace) -> bool {
        self.current_layout(ws).is_some()
    }

    pub(super) fn clear_saved(&mut self) {
        self.pending = None;
        self.pending_shift = None;
        self.active_cache_id = None;
        self.saved.clear();
        self.saved_heights.clear();
        self.saved_height_bytes = 0;
        self.last_cache_gen = None;
        self.last_theme = None;
        self.tab_envs.clear();
    }

    fn forget(&mut self, key: &str) {
        if !self.saved.is_empty() {
            self.saved.retain(|p| p.key != key);
        }
    }

    fn save(
        &mut self,
        key: String,
        msg: &TranscriptMessage,
        line_y: f32,
        row_y: f32,
        offset_y: f32,
        is_simple: bool,
    ) {
        if self
            .saved
            .last()
            .is_some_and(|p| p.matches(&key, msg, line_y, row_y, offset_y, is_simple))
        {
            return;
        }
        self.forget(&key);
        if self.saved.len() >= MAX_SAVED {
            self.saved.remove(0);
        }
        self.saved.push(SavedPlace {
            key,
            row_id: msg.id.clone(),
            created_at_ms: msg.created_at_ms,
            content: ContentCheck::from_str(msg.content.as_str()),
            line_y,
            row_y,
            offset_y,
            is_simple,
        });
    }

    fn prune_heights(&mut self, client: &Client) {
        if self.saved_heights.is_empty() {
            return;
        }
        self.saved_heights
            .retain(|e| client.cached_transcript_token(&e.profile, &e.stored_id) == Some(e.token));
        self.saved_height_bytes = self.saved_heights.iter().map(SavedHeightEntry::bytes).sum();
    }

    fn store_heights(&mut self, entry: SavedHeightEntry) {
        let bytes = entry.bytes();
        if bytes > MAX_SAVED_HEIGHT_BYTES {
            return;
        }
        self.saved_heights.retain(|e| e.key != entry.key);
        self.saved_height_bytes = self.saved_heights.iter().map(SavedHeightEntry::bytes).sum();
        while !self.saved_heights.is_empty()
            && (self.saved_heights.len() >= MAX_SAVED_HEIGHT_CHATS
                || self.saved_height_bytes.saturating_add(bytes) > MAX_SAVED_HEIGHT_BYTES)
        {
            let evicted = self.saved_heights.remove(0);
            self.saved_height_bytes = self.saved_height_bytes.saturating_sub(evicted.bytes());
        }
        self.saved_height_bytes = self.saved_height_bytes.saturating_add(bytes);
        self.saved_heights.push(entry);
    }

    fn capture_tab(&mut self, tab: &str, metrics: &WindowMetrics, client: &Client) {
        let Some(env) = self.tab_envs.get(tab) else {
            return;
        };
        if env.generation != metrics.generation() {
            return;
        }
        let Some(token) = client.cached_transcript_token(&env.profile, &env.stored_id) else {
            return;
        };
        let Some(heights) = metrics.capture_saved_heights(env.backing, env.image_hints_rev) else {
            return;
        };
        let entry = SavedHeightEntry {
            key: env.key.clone(),
            profile: env.profile.clone(),
            stored_id: env.stored_id.clone(),
            token,
            theme: env.theme,
            layout: env.layout,
            heights,
        };
        self.store_heights(entry);
    }

    pub(super) fn sync_tabs(
        &mut self,
        map: &mut TabMetricsMap,
        active_tab: &str,
        live_tabs: &HashSet<String>,
        session: Option<&str>,
        ws: &WingsWorkspace,
        cx: Option<&App>,
    ) {
        let client = cx
            .filter(|_| ws.is_live_mode())
            .and_then(|c| c.try_global::<Pcg>())
            .map(|g| &g.0);
        let switched = map
            .session_of(active_tab)
            .is_some_and(|old| Some(old) != session);
        if let Some(client) = client {
            let cache_gen = client.transcript_cache_generation();
            if self.last_cache_gen != Some(cache_gen) {
                self.last_cache_gen = Some(cache_gen);
                self.prune_heights(client);
                map.retain_left(|k| {
                    k.split_once(':')
                        .is_some_and(|(p, id)| client.cached_transcript_token(p, id).is_some())
                });
            }
            if switched && let Some(old_metrics) = map.get(active_tab) {
                self.capture_tab(active_tab, &old_metrics, client);
            }
            map.retain_tabs_with(
                |k| live_tabs.contains(k),
                |tab, _sk, m| self.capture_tab(tab, &m, client),
            );
        } else {
            map.retain_tabs(|k| live_tabs.contains(k));
        }
        self.tab_envs.retain(|tab, _| live_tabs.contains(tab));
        if switched {
            self.tab_envs.remove(active_tab);
        }
    }

    pub(super) fn arm(&mut self, ws: &WingsWorkspace, metrics: &WindowMetrics, cx: &App) {
        self.pending = None;
        self.active_cache_id = None;
        if ws.live.multi_window_pinned || !ws.is_live_mode() {
            return;
        }
        let Some(g) = cx.try_global::<Pcg>() else {
            return;
        };
        let rev_ok = ws
            .live
            .last_timeline_rev
            .is_some_and(|rev| rev.0 == g.0.view_id);
        if !rev_ok {
            return;
        }
        let cache_id = g.0.active_tab_cache_key();
        self.active_cache_id = cache_id.map(|(p, id)| (p.to_owned(), id.to_owned()));
        if metrics.is_empty()
            && ws.workspace.transcript.messages.len() >= MIN_WARM_ROWS
            && g.0.opening()
        {
            let cache_token = cache_id.and_then(|(p, id)| g.0.cached_transcript_token(p, id));
            self.pending = Some(PendingOpen {
                text: Arc::downgrade(cx.text_system()),
                cache_token,
            });
        }
    }

    fn try_restore_heights(
        &self,
        ws: &WingsWorkspace,
        metrics: &WindowMetrics,
        key: &str,
        cache_token: Option<u64>,
        theme: Theme,
        anchor: Option<(usize, f32)>,
    ) -> bool {
        let (Some(token), Some(dpr), Some(stamp)) =
            (cache_token, self.backing, self.current_layout(ws))
        else {
            return false;
        };
        let Some(entry) =
            self.saved_heights.iter().rev().find(|e| {
                e.key == key && e.token == token && e.theme == theme && e.layout == stamp
            })
        else {
            return false;
        };
        let hints_rev = ws.live.media_viewport.tracker.hints_rev();
        matches!(
            metrics.restore_saved_heights(
                &entry.heights,
                &ws.workspace.transcript,
                ws.transcript_scroll.bounds(),
                dpr,
                hints_rev,
                anchor,
            ),
            RestoreOutcome::Applied { .. }
        )
    }

    pub(super) fn prepare(
        &mut self,
        ws: &WingsWorkspace,
        map: &mut TabMetricsMap,
        metrics: &WindowMetrics,
        (follow, theme): (bool, Theme),
        viewport: &mut Viewport,
        scroll_top: &mut f32,
    ) {
        if self.last_theme.is_some_and(|prev| prev != theme) {
            map.retain_left(|_| false);
        }
        self.last_theme = Some(theme);
        self.pending_shift = None;
        let msgs = &ws.workspace.transcript.messages;
        if follow
            && !self.saved.is_empty()
            && can_auto_scroll(ws)
            && !msgs.is_empty()
            && !ws.transcript_follow.is_historical()
            && let Some(key) = active_session_key(ws)
        {
            self.forget(&key);
        }
        let Some(pending) = self.pending.take() else {
            return;
        };
        let (Some(dpr), Some(text)) = (self.backing, pending.text.upgrade()) else {
            return;
        };
        if follow {
            if let Some(key) = active_session_key(ws)
                && self.try_restore_heights(ws, metrics, &key, pending.cache_token, theme, None)
            {
                return;
            }
            metrics.measure_opening(
                &ws.workspace.transcript,
                ws.transcript_scroll.bounds(),
                dpr,
                text,
            );
            return;
        }
        if !can_auto_scroll(ws)
            || !ws.transcript_follow.reading.is_restoring()
            || ws.transcript_follow.is_historical()
            || ws.transcript_follow.is_reader_hold_active()
            || ws.transcript_follow.gates.text_selection
            || !self.layout_matches(ws)
        {
            return;
        }
        let bounds = ws.transcript_scroll.bounds();
        let view_h = design(bounds.size.height);
        if !view_h.is_finite() || view_h <= 0.0 {
            return;
        }
        let Some(key) = active_session_key(ws) else {
            return;
        };
        let Some(saved) = self.saved.iter().rev().find(|p| p.key == key) else {
            return;
        };
        if saved.line_y >= view_h {
            return;
        }
        let cur_offset = ws.transcript_scroll.offset();
        let prev_y = design(cur_offset.y);
        if !prev_y.is_finite() || (prev_y - saved.offset_y).abs() > OFFSET_MATCH_EPS_PX {
            return;
        }
        let Some(idx) = find_unchanged(msgs, saved) else {
            return;
        };
        let (line_y, row_y, is_simple, count) =
            (saved.line_y, saved.row_y, saved.is_simple, msgs.len());
        let target_anchor_y = if self.try_restore_heights(
            ws,
            metrics,
            &key,
            pending.cache_token,
            theme,
            Some((idx, row_y)),
        ) {
            row_y
        } else if is_simple {
            metrics.measure_opening(&ws.workspace.transcript, bounds, dpr, text);
            if metrics.measured_len() != count {
                metrics.clear();
                return;
            }
            line_y
        } else {
            return;
        };
        let body_top = metrics.row_body_top(idx);
        if !body_top.is_finite() {
            metrics.clear();
            return;
        }
        let target_top = (body_top - target_anchor_y).max(0.0);
        if target_anchor_y < 0.0 {
            let row_end = if idx + 1 < count {
                metrics.row_top_offset(idx + 1)
            } else {
                metrics.total_height()
            };
            if !row_end.is_finite() || row_end <= target_top {
                metrics.clear();
                return;
            }
        }
        let target_y = -target_top;
        if (target_y - prev_y).abs() > SHIFT_APPLY_EPS_PX {
            ws.transcript_scroll
                .set_offset(point(cur_offset.x, px(target_y)));
            self.pending_shift = Some(PendingShift { key, prev_y });
        }
        *scroll_top = target_top;
        viewport.anchor = Some(ListOffset {
            item_ix: 0,
            offset_in_item: px(target_top),
        });
    }
}

fn find_unchanged(msgs: &[TranscriptMessage], saved: &SavedPlace) -> Option<usize> {
    let mut found = None;
    for (i, m) in msgs.iter().enumerate() {
        if m.id == saved.row_id {
            if found.is_some()
                || m.role != MessageRole::Assistant
                || m.created_at_ms != saved.created_at_ms
                || !saved.content.matches(m.content.as_str())
            {
                return None;
            }
            found = Some(i);
        }
    }
    found
}

fn record_saved(ws: &WingsWorkspace) {
    let tr = &ws.workspace.transcript;
    if !can_auto_scroll(ws) || ws.transcript_follow.is_historical() || tr.messages.is_empty() {
        return;
    }
    let Some(key) = active_session_key(ws) else {
        return;
    };
    if ws.transcript_follow.last_session_key.as_deref() != Some(key.as_str()) {
        return;
    }
    if ws.transcript_follow.is_following_bottom() {
        ws.transcript_follow
            .window_metrics
            .0
            .borrow_mut()
            .warm
            .forget(&key);
        return;
    }
    if tr.messages.len() < MIN_WARM_ROWS {
        return;
    }
    let max_y = design(ws.transcript_scroll.max_offset().y);
    let offset_y = design(ws.transcript_scroll.offset().y);
    if !max_y.is_finite() || max_y <= 0.0 || !offset_y.is_finite() {
        return;
    }
    let offset_y = offset_y.clamp(-max_y, 0.0);
    let view = ws.transcript_scroll.bounds();
    let Some(anchor) = WindowMetrics::warm_saved_anchor(tr, view) else {
        ws.transcript_follow
            .window_metrics
            .0
            .borrow_mut()
            .warm
            .forget(&key);
        return;
    };
    ws.transcript_follow
        .window_metrics
        .0
        .borrow_mut()
        .warm
        .save(
            key,
            &tr.messages[anchor.index],
            anchor.line_y,
            anchor.row_y,
            offset_y,
            anchor.is_simple,
        );
}

// The pane builder has no Window. Observe its own backing scale, including
// changes while another tab is displayed, sync any first-frame restore shift,
// record the painted environment for detached height snapshots, and record the
// verified reading anchor when scrolled up. No observer owns the workspace.
pub(super) fn observe(ws: &WingsWorkspace, root: Div, follow: bool, theme: Theme) -> Div {
    let hints_rev = ws.live.media_viewport.tracker.hints_rev();
    let session_key = active_session_key(ws);
    let msg_len = ws.workspace.transcript.messages.len();
    let (track, rendered_tab, rendered_cache_id) = {
        let store = ws.transcript_follow.window_metrics.0.borrow();
        let tab = store.active_tab.clone();
        let cache_id = store.warm.active_cache_id.clone();
        let cur_gen = store.active_metrics.as_ref().map(WindowMetrics::generation);
        let needs_env = msg_len >= MIN_WARM_ROWS
            && session_key.is_some()
            && cache_id.is_some()
            && tab.as_deref().is_some_and(|t| {
                store.warm.tab_envs.get(t).is_none_or(|env| {
                    env.theme != theme
                        || env.image_hints_rev != hints_rev
                        || Some(env.generation) != cur_gen
                        || Some(env.key.as_str()) != session_key.as_deref()
                        || store
                            .warm
                            .backing
                            .is_none_or(|b| b.to_bits() != env.backing.to_bits())
                        || !store.warm.layout_matches(ws)
                })
            });
        let track = store.warm.backing.is_none()
            || store.warm.window_size.is_none()
            || store.warm.pending_shift.is_some()
            || needs_env
            || (!store.warm.saved.is_empty() && !store.warm.layout_matches(ws))
            || (!follow
                && can_auto_scroll(ws)
                && msg_len >= MIN_WARM_ROWS
                && !ws.transcript_follow.is_historical());
        (track, tab, cache_id)
    };
    if !track {
        return root;
    }
    root.on_children_prepainted(move |_, window, cx| {
        let Some(Some(root)) = window.root::<WingsWorkspace>() else {
            return;
        };
        let mut refresh = false;
        let mut defer_capture = false;
        root.update(cx, |ws, cx| {
            let win_size = window.viewport_size();
            let backing = device_scale(window) / interface_scale();
            let stamp = layout_stamp(ws, win_size);
            let cur_key = active_session_key(ws);
            let shift = {
                let mut store = ws.transcript_follow.window_metrics.0.borrow_mut();
                store.warm.backing = Some(backing);
                store.warm.window_size = Some(win_size);
                store.warm.painted_layout = Some(stamp);
                if store.warm.observer.is_none() {
                    store.warm.observer = Some(std::rc::Rc::new(cx.observe_window_bounds(
                        window,
                        |ws, w, _| {
                            let mut store = ws.transcript_follow.window_metrics.0.borrow_mut();
                            store.warm.backing = Some(device_scale(w) / interface_scale());
                            store.warm.window_size = Some(w.viewport_size());
                        },
                    )));
                }
                if let (Some(tab), Some((profile, stored_id)), Some(key), Some(metrics)) = (
                    rendered_tab.as_deref(),
                    rendered_cache_id.as_ref(),
                    cur_key.as_ref(),
                    store.active_metrics.as_ref(),
                ) && store.active_tab.as_deref() == Some(tab)
                    && session_key.as_deref() == Some(key.as_str())
                    && metrics.measured_len() >= MIN_WARM_ROWS
                {
                    let env = PaintedEnv {
                        key: key.clone(),
                        profile: profile.clone(),
                        stored_id: stored_id.clone(),
                        theme,
                        backing,
                        layout: stamp,
                        image_hints_rev: hints_rev,
                        generation: metrics.generation(),
                    };
                    store.warm.tab_envs.insert(tab.to_owned(), env);
                }
                store.warm.pending_shift.take()
            };
            if let Some(shift) = shift
                && active_session_key(ws).as_deref() == Some(shift.key.as_str())
                && ws.transcript_follow.reading.is_restoring()
            {
                let cur_y = design(ws.transcript_scroll.offset().y);
                if cur_y.is_finite() {
                    let by = shift.prev_y - cur_y;
                    if by.abs() > SHIFT_APPLY_EPS_PX {
                        ws.transcript_follow.shift_down(by);
                    }
                    if by.abs() > ROUNDING_EPSILON_PX {
                        refresh = true;
                    }
                }
            }
            if ws.transcript_follow.reading.is_restoring() {
                defer_capture = !refresh;
            } else {
                record_saved(ws);
            }
        });
        if refresh {
            window.defer(cx, |w, _| w.refresh());
        } else if defer_capture {
            window.defer(cx, |window, cx| {
                if let Some(Some(root)) = window.root::<WingsWorkspace>() {
                    root.update(cx, |ws, _| {
                        if !ws.transcript_follow.reading.is_restoring() {
                            record_saved(ws);
                        }
                    });
                }
            });
        }
    })
}

#[cfg(test)]
#[path = "warm_open_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "warm_heights_tests.rs"]
mod heights_tests;
