//! Minimal `ContextUsagePanel` popover and 1:1 `PlanAllowanceSection` anchored
//! above the `context-usage` status-bar item (`app/shell/context-usage-panel.tsx`).

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gpui::{
    Anchor, AnyWindowHandle, App, Deferred, Div, ElementId, Hsla, InteractiveElement, IntoElement,
    MouseButton, MouseDownEvent, ParentElement, SharedString, StatefulInteractiveElement, Styled,
    Subscription, Task, Window, anchored, div, point, prelude::FluentBuilder, relative,
};
use wings_i18n::generated::{function_signature, strings};
use wings_icons::generated::Icon;
use wings_protocol::core::status::allowance::{
    RouteAllowance, RouteAllowanceState, format_percent_used, format_resets_in,
    stale_allowance_note,
};
use wings_protocol::core::status::compact as compact_tokens;
use wings_tokens::generated::{font_size, line_height_ratio};
use wings_ui::scale::{design, px};
use wings_ui::{Theme, icon::icon, menu::menu_surface, z_order};

use crate::context_compact_control::{clear_confirming, render_current_compact_section};
pub use crate::model::{
    ALLOWANCE_LIVE_BUCKET_MS, ALLOWANCE_STALE_BUCKET_MS, allowance_clock_bucket_ms,
};
use crate::model::{ShellAction, ShellActionHandler, ShellState, StatusBarModel};
use crate::overlays::{clamp_to_viewport, lazy_in_viewport, stop_mouse_down};
pub use crate::status_bar::status_bar_items::can_display_context_usage_panel;
pub(crate) use crate::status_bar::status_bar_items::clear_panel_after_status_cmd;
use crate::status_bar::{STATUS_BAR_BAND_HEIGHT, effective_context_pct};

/// Popover width (`w-72` = `288px`, `context-usage-panel.tsx:58`).
pub const CONTEXT_USAGE_PANEL_WIDTH: f32 = 288.0;
/// Inner padding (`p-3` = `12px`, `context-usage-panel.tsx:58`).
pub const CONTEXT_USAGE_PANEL_PADDING: f32 = 12.0;
/// Vertical gap between panel sections (`gap-3` = `12px`, `context-usage-panel.tsx:58`).
pub const CONTEXT_USAGE_PANEL_SECTION_GAP: f32 = 12.0;
/// Gap between the status bar / trigger and the popover (`sideOffset={8}`).
pub const CONTEXT_USAGE_PANEL_GAP: f32 = 8.0;
/// Viewport edge margin kept around the popover (`8px`).
pub const CONTEXT_USAGE_PANEL_MARGIN: f32 = 8.0;
/// Default maximum scroll-viewport height for the popover (`480px`).
pub const CONTEXT_USAGE_PANEL_MAX_HEIGHT: f32 = 480.0;
/// Secondary typography size (`text-[0.6875rem]` = `11px`, `context-usage-panel.tsx:62`).
const SECONDARY_TEXT_PX: f32 = 11.0;

struct RefreshEntry<H, T> {
    handle: H,
    generation: u64,
    next_edge: u64,
    armed: T,
}

struct RefreshSlot<H, T> {
    next_generation: u64,
    active: Option<RefreshEntry<H, T>>,
}

impl<H: Copy + PartialEq, T> RefreshSlot<H, T> {
    const fn new() -> Self {
        Self {
            next_generation: 0,
            active: None,
        }
    }

    fn is_active(&self, handle: H, generation: u64, next_edge: u64) -> bool {
        self.active.as_ref().is_some_and(|e| {
            e.handle == handle && e.generation == generation && e.next_edge == next_edge
        })
    }

    fn next_gen(&mut self) -> u64 {
        self.next_generation = self.next_generation.wrapping_add(1);
        self.next_generation
    }

    fn replace(&mut self, handle: H, generation: u64, next_edge: u64, armed: T) -> Option<T> {
        self.active
            .replace(RefreshEntry {
                handle,
                generation,
                next_edge,
                armed,
            })
            .map(|old| old.armed)
    }

    fn take_matching(&mut self, handle: H, generation: u64, next_edge: u64) -> Option<T> {
        self.is_active(handle, generation, next_edge)
            .then(|| self.active.take().map(|e| e.armed))
            .flatten()
    }

    fn clear(&mut self) -> Option<T> {
        self.active.take().map(|e| e.armed)
    }
}

struct ArmedRefresh {
    task: Task<()>,
    close_sub: Subscription,
}

struct RefreshMountGuard {
    handle: AnyWindowHandle,
    generation: u64,
    next_edge: u64,
}

impl Drop for RefreshMountGuard {
    fn drop(&mut self) {
        drop(take_matching_allowance_refresh(
            self.handle,
            self.generation,
            self.next_edge,
        ));
    }
}

thread_local! {
    static ALLOWANCE_REFRESH: RefCell<RefreshSlot<AnyWindowHandle, ArmedRefresh>> =
        const { RefCell::new(RefreshSlot::new()) };
}

fn current_epoch_ms() -> u64 {
    let d = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}
fn clear_allowance_refresh() {
    let old = ALLOWANCE_REFRESH
        .try_with(|s| s.try_borrow_mut().ok().and_then(|mut g| g.clear()))
        .ok()
        .flatten();
    drop(old);
}
fn is_active_allowance_refresh(handle: AnyWindowHandle, generation: u64, next_edge: u64) -> bool {
    ALLOWANCE_REFRESH
        .try_with(|s| {
            s.try_borrow()
                .ok()
                .is_some_and(|g| g.is_active(handle, generation, next_edge))
        })
        .unwrap_or(false)
}
fn take_matching_allowance_refresh(
    handle: AnyWindowHandle,
    generation: u64,
    next_edge: u64,
) -> Option<ArmedRefresh> {
    ALLOWANCE_REFRESH
        .try_with(|s| {
            s.try_borrow_mut()
                .ok()
                .and_then(|mut g| g.take_matching(handle, generation, next_edge))
        })
        .ok()
        .flatten()
}
fn arm_allowance_refresh(
    window: &mut Window,
    cx: &mut App,
    handle: AnyWindowHandle,
    next_edge: u64,
    delay_ms: u64,
) -> u64 {
    let generation = ALLOWANCE_REFRESH.with(|s| s.borrow_mut().next_gen());
    let delay = Duration::from_millis(delay_ms.max(1_000));
    let task = window.spawn(cx, async move |cx| {
        cx.background_executor().timer(delay).await;
        if let Some(armed) = take_matching_allowance_refresh(handle, generation, next_edge) {
            let _ = cx.update(|w, _| w.refresh());
            armed.task.detach();
            drop(armed.close_sub);
        }
    });
    let window_id = handle.window_id();
    let close_sub = cx.on_window_closed(move |_, closed_id| {
        if closed_id == window_id {
            drop(take_matching_allowance_refresh(
                handle, generation, next_edge,
            ));
        }
    });
    let old = ALLOWANCE_REFRESH.with(|s| {
        s.borrow_mut().replace(
            handle,
            generation,
            next_edge,
            ArmedRefresh { task, close_sub },
        )
    });
    drop(old);
    generation
}
fn schedule_allowance_refresh(window: &mut Window, cx: &mut App, next_edge: u64, delay_ms: u64) {
    let handle = window.window_handle();
    let id = ElementId::Name(SharedString::new_static("portal-context-usage-refresh"));
    window.with_global_id(id, |gid, w| {
        w.with_element_state::<RefreshMountGuard, _>(gid, |prev, w| {
            let keep = prev.as_ref().is_some_and(|g| {
                g.handle == handle
                    && g.next_edge == next_edge
                    && is_active_allowance_refresh(handle, g.generation, next_edge)
            });
            let guard = match prev {
                Some(g) if keep => g,
                old => {
                    drop(old);
                    let generation = arm_allowance_refresh(w, cx, handle, next_edge, delay_ms);
                    RefreshMountGuard {
                        handle,
                        generation,
                        next_edge,
                    }
                }
            };
            ((), guard)
        });
    });
}
fn allowance_refresh_tick(model: &StatusBarModel, now_ms: u64) -> Option<(u64, u64)> {
    if model.route_allowance_now_ms.is_some() {
        return None;
    }
    let allowance = model.route_allowance.as_ref()?;
    let bucket = allowance_clock_bucket_ms(allowance)?;
    if let RouteAllowanceState::Live { windows } = &allowance.state
        && !windows
            .iter()
            .any(|w| w.resets_at_ms.is_some_and(|r| r > now_ms))
    {
        return None;
    }
    project_plan_allowance(allowance, now_ms)?;
    let delay = bucket - (now_ms % bucket);
    Some((now_ms.saturating_add(delay), delay))
}
/// Returns `true` when `model` exposes the `context-usage` status-bar slot.
pub fn has_context_usage_slot(model: &StatusBarModel) -> bool {
    crate::status_bar::status_bar_items::context_usage_chip_label(model).is_some()
}
pub(crate) fn has_displayable_allowance(model: &StatusBarModel) -> bool {
    let Some(a) = &model.route_allowance else {
        return false;
    };
    if let Some(now) = model.route_allowance_now_ms {
        return project_plan_allowance(a, now).is_some();
    }
    match &a.state {
        RouteAllowanceState::Unavailable => true,
        RouteAllowanceState::Live { windows } => !windows.is_empty(),
        RouteAllowanceState::Stale {
            windows,
            expires_at_ms,
            ..
        } => !windows.is_empty() && *expires_at_ms > 0,
    }
}

use crate::status_chip::tabular_nums;

fn finite_non_neg(value: f32) -> f32 {
    if value.is_finite() {
        value.max(0.0)
    } else {
        0.0
    }
}

fn format_i18n(key: &str, replacements: &[(&str, &str)]) -> Option<String> {
    let (_, template) = function_signature(key)?.split_once("=>")?;
    let mut out = template.trim().to_owned();
    for (needle, value) in replacements {
        out = out.replace(needle, value);
    }
    Some(out)
}

/// Resolves a plan-allowance gauge label using generated `wings-i18n` labels
/// (`context-usage-panel.tsx:138-143, 163`), falling back to `title` then `id`.
pub fn allowance_window_label<'a>(id: &'a str, title: Option<&'a str>) -> &'a str {
    match id {
        "day" => strings::MODEL_PICKER_TODAY,
        "week" => strings::MODEL_PICKER_WEEK,
        "month" => strings::MODEL_PICKER_MONTH,
        "top_tier" => strings::MODEL_PICKER_TOP_TIER,
        _ => title.filter(|t| !t.is_empty()).unwrap_or(id),
    }
}

/// Projected single window row inside `PlanAllowanceSection`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AllowanceWindowRow {
    pub id: String,
    pub label: String,
    pub used_label: String,
    pub resets_label: Option<String>,
}

/// Projected body state for `PlanAllowanceSection`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlanAllowanceBody {
    Unavailable,
    Live {
        rows: Vec<AllowanceWindowRow>,
    },
    Stale {
        rows: Vec<AllowanceWindowRow>,
        note: String,
    },
}

/// Pure-data projection of Desktop's `PlanAllowanceSection` (`context-usage-panel.tsx:134-185`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanAllowanceView {
    pub title: &'static str,
    pub provider: String,
    pub body: PlanAllowanceBody,
    pub fresh_chat: &'static str,
}

/// Projects `allowance` at `now_ms`, dropping expired windows and expired stale readings.
pub fn project_plan_allowance(
    allowance: &RouteAllowance,
    now_ms: u64,
) -> Option<PlanAllowanceView> {
    const K_USED: &str = "shell.statusbar.contextUsagePanel.allowance.used";
    const K_RESETS: &str = "shell.statusbar.contextUsagePanel.allowance.resetsIn";
    let map_rows = |ws: &[wings_protocol::core::status::allowance::AllowanceWindow]| {
        let rows: Vec<_> = ws
            .iter()
            .filter(|w| w.resets_at_ms.is_none_or(|r| r > now_ms))
            .map(|w| {
                let pct = format_percent_used(w.used_fraction);
                let used_label = format_i18n(K_USED, &[("{percent}", &pct)]).unwrap_or(pct);
                let resets_label = format_resets_in(w.resets_at_ms, now_ms)
                    .and_then(|when| format_i18n(K_RESETS, &[("{when}", &when)]));
                AllowanceWindowRow {
                    id: w.id.clone(),
                    label: allowance_window_label(&w.id, w.title.as_deref()).to_owned(),
                    used_label,
                    resets_label,
                }
            })
            .collect();
        (!rows.is_empty()).then_some(rows)
    };
    let body = match &allowance.state {
        RouteAllowanceState::Unavailable => PlanAllowanceBody::Unavailable,
        RouteAllowanceState::Live { windows } => PlanAllowanceBody::Live {
            rows: map_rows(windows)?,
        },
        RouteAllowanceState::Stale {
            windows,
            as_of_ms,
            expires_at_ms,
            retry_at_ms,
            reason,
        } => {
            (*expires_at_ms > now_ms).then_some(())?;
            let note = stale_allowance_note(*as_of_ms, *retry_at_ms, *reason, now_ms);
            PlanAllowanceBody::Stale {
                rows: map_rows(windows)?,
                note,
            }
        }
    };
    Some(PlanAllowanceView {
        title: strings::SHELL_STATUSBAR_CONTEXT_USAGE_PANEL_ALLOWANCE_TITLE,
        provider: allowance.provider.clone(),
        body,
        fresh_chat: strings::SHELL_STATUSBAR_CONTEXT_USAGE_PANEL_ALLOWANCE_FRESH_CHAT,
    })
}

/// Pure-data header projection for `ContextUsagePanel` backed strictly by
/// existing `wings-i18n` templates and `StatusBarModel` fields.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContextUsageHeaderView {
    pub title: &'static str,
    pub token_summary: Option<String>,
    pub percent_full: Option<String>,
    pub empty_label: Option<&'static str>,
}

/// Projects the `ContextUsagePanel` header from `model`.
pub fn project_context_usage_header(model: &StatusBarModel) -> ContextUsageHeaderView {
    let prefix = if model.context_estimated { "~" } else { "" };
    let token_summary = match (model.context_used, model.context_max) {
        (Some(used), Some(max)) if max > 0 => {
            let used_text = format!("{prefix}{}", compact_tokens(used));
            let max_text = compact_tokens(max);
            format_i18n(
                "shell.statusbar.contextUsagePanel.tokenSummary",
                &[("{used}", &used_text), ("{max}", &max_text)],
            )
        }
        (Some(used), _) if used > 0 => Some(format!("{prefix}{} tok", compact_tokens(used))),
        _ => None,
    };
    let percent_full = effective_context_pct(model)
        .filter(|_| model.context_used.is_some() && model.context_max.is_some_and(|m| m > 0))
        .and_then(|pct| {
            let rounded = pct.round().clamp(0.0, 100.0) as u8;
            let pct_text = rounded.to_string();
            let formatted = format_i18n(
                "shell.statusbar.contextUsagePanel.percentFull",
                &[("{percent}", &pct_text)],
            )?;
            Some(format!("{prefix}{formatted}"))
        });
    let empty_label = (token_summary.is_none() && percent_full.is_none())
        .then_some(strings::SHELL_STATUSBAR_CONTEXT_USAGE_PANEL_EMPTY);
    ContextUsageHeaderView {
        title: strings::SHELL_STATUSBAR_CONTEXT_USAGE_PANEL_TITLE,
        token_summary,
        percent_full,
        empty_label,
    }
}

/// Clamps an `(anchor_right_x, anchor_bottom_y)` trigger corner for the
/// upward-opening (`Anchor::BottomRight`) popover strictly inside `viewport`
/// above the status-bar band.
pub fn clamp_context_panel_anchor(anchor: (f32, f32), viewport: (f32, f32)) -> (f32, f32) {
    let (vw, vh) = (finite_non_neg(viewport.0), finite_non_neg(viewport.1));
    let m = CONTEXT_USAGE_PANEL_MARGIN;
    let max_rx = (vw - m).max(m);
    let min_rx = (CONTEXT_USAGE_PANEL_WIDTH + m).min(max_rx);
    let raw_x = if anchor.0.is_finite() {
        anchor.0
    } else {
        max_rx
    };
    let rx = raw_x.clamp(min_rx, max_rx);
    let max_by = (vh - STATUS_BAR_BAND_HEIGHT - CONTEXT_USAGE_PANEL_GAP).max(m);
    let raw_y = if anchor.1.is_finite() {
        anchor.1 - CONTEXT_USAGE_PANEL_GAP
    } else {
        max_by
    };
    let by = raw_y.clamp(m, max_by);
    (rx, by)
}

fn muted_note(text: impl Into<SharedString>, theme: &Theme) -> Div {
    div()
        .text_size(px(SECONDARY_TEXT_PX))
        .text_color(theme.text_muted())
        .child(text.into())
}
fn heading(text: &'static str, theme: &Theme) -> Div {
    let mut el = div().flex_none().whitespace_nowrap();
    el = el
        .font_weight(Theme::weight_medium())
        .text_color(theme.text_primary());
    el.child(text)
}
fn row_between() -> Div {
    div().flex().items_baseline().justify_between().gap(px(8.0))
}
fn render_allowance_rows(rows: &[AllowanceWindowRow], stale: bool, theme: &Theme) -> Div {
    let fg = if stale {
        theme.text_muted()
    } else {
        theme.text_primary()
    };
    let muted = theme.text_muted();
    let mut col = div().flex().flex_col().gap(px(4.0));
    for row in rows {
        let resets = row.resets_label.as_deref().map(|r| format!(" · {r}"));
        let lhs = div()
            .min_w_0()
            .truncate()
            .text_color(muted)
            .child(row.label.clone());
        let rhs = div()
            .flex_none()
            .flex()
            .items_center()
            .font_features(tabular_nums())
            .text_color(fg)
            .child(row.used_label.clone())
            .when_some(resets, |el, text| {
                el.child(div().text_color(muted).child(text))
            });
        col = col.child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(lhs)
                .child(rhs),
        );
    }
    col
}
fn render_plan_allowance_section(view: &PlanAllowanceView, theme: &Theme) -> Div {
    let provider = muted_note(view.provider.clone(), theme)
        .min_w_0()
        .truncate();
    let mut sec = div()
        .debug_selector(|| "portal-context-usage-allowance".to_owned())
        .flex()
        .flex_col()
        .gap(px(6.0))
        .border_t_1()
        .border_color(theme.border_hairline())
        .pt(px(8.0))
        .child(
            row_between()
                .child(heading(view.title, theme))
                .child(provider),
        );
    match &view.body {
        PlanAllowanceBody::Unavailable => {
            let msg = strings::SHELL_STATUSBAR_CONTEXT_USAGE_PANEL_ALLOWANCE_UNAVAILABLE;
            let note = muted_note(msg, theme)
                .debug_selector(|| "portal-context-usage-allowance-unavailable".to_owned());
            sec = sec.child(note);
        }
        PlanAllowanceBody::Live { rows } => {
            sec = sec.child(render_allowance_rows(rows, false, theme))
        }
        PlanAllowanceBody::Stale { rows, note } => {
            let note = muted_note(note.clone(), theme)
                .debug_selector(|| "portal-context-usage-allowance-stale".to_owned());
            sec = sec
                .child(render_allowance_rows(rows, true, theme))
                .child(note);
        }
    }
    sec.child(muted_note(view.fresh_chat, theme))
}
/// Builds the Portal floating `ContextUsagePanel` surface (`288px` wide, `12px` inner padding)
/// using `model.route_allowance_now_ms.unwrap_or(0)` for deterministic projection.
pub fn build_context_usage_panel_surface(model: &StatusBarModel, theme: &Theme) -> Div {
    let now = model.route_allowance_now_ms.unwrap_or(0);
    build_panel_sized(
        model,
        now,
        CONTEXT_USAGE_PANEL_WIDTH,
        CONTEXT_USAGE_PANEL_MAX_HEIGHT,
        theme,
    )
}
fn build_panel_sized(m: &StatusBarModel, now: u64, mw: f32, mh: f32, t: &Theme) -> Div {
    build_panel_with_action(m, now, mw, mh, t, None)
}
fn build_panel_with_action(
    model: &StatusBarModel,
    now: u64,
    max_w: f32,
    max_h: f32,
    theme: &Theme,
    on_action: Option<&ShellActionHandler>,
) -> Div {
    let h = project_context_usage_header(model);
    let allowance = model
        .route_allowance
        .as_ref()
        .and_then(|a| project_plan_allowance(a, now));
    let hdr = row_between()
        .child(heading(h.title, theme))
        .when_some(h.token_summary, |el, s| {
            el.child(muted_note(s, theme).flex_none())
        });
    let inner = div()
        .w_full()
        .flex()
        .flex_col()
        .p(px(CONTEXT_USAGE_PANEL_PADDING))
        .gap(px(CONTEXT_USAGE_PANEL_SECTION_GAP))
        .child(hdr)
        .when_some(h.percent_full, |el, pct| {
            el.child(muted_note(pct, theme).text_color(theme.text_primary()))
        })
        .when_some(h.empty_label, |el, empty| {
            el.child(muted_note(empty, theme))
        })
        .when_some(allowance, |el, view| {
            el.child(render_plan_allowance_section(&view, theme))
        })
        .when_some(render_current_compact_section(theme, on_action), |el, s| {
            el.child(s)
        });
    // Keep `overflow_y_scroll()` on a block container wrapping an inner flex column.
    let scroll = div()
        .id("portal-context-usage-panel-scroll")
        .w_full()
        .max_h(px(max_h))
        .overflow_y_scroll()
        .child(inner);
    menu_surface(theme)
        .debug_selector(|| "portal-context-usage-panel".to_owned())
        .min_w_0()
        .w(px(CONTEXT_USAGE_PANEL_WIDTH))
        .max_w(px(max_w))
        .p(px(0.0))
        .overflow_hidden()
        .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
        .line_height(relative(line_height_ratio::TEXT_DS_CAPTION_LINE_HEIGHT))
        .font_weight(Theme::weight_regular())
        .on_any_mouse_down(stop_mouse_down)
        .child(scroll)
}

fn viewport_dismiss_backdrop(theme: &Theme, on_action: &ShellActionHandler) -> Deferred {
    let fired = Rc::new(Cell::new(false));
    let mk = |f: Rc<Cell<bool>>, h: ShellActionHandler| {
        move |_: &MouseDownEvent, w: &mut Window, cx: &mut App| {
            cx.stop_propagation();
            if !f.replace(true) {
                h(ShellAction::CloseContextUsagePanel, w, cx);
            }
        }
    };
    let (on_l, on_r, bg) = (
        mk(Rc::clone(&fired), Rc::clone(on_action)),
        mk(fired, Rc::clone(on_action)),
        theme.transparent(),
    );
    let layer = lazy_in_viewport(move |vp, _| {
        let (w, h) = (
            finite_non_neg(design(vp.width)),
            finite_non_neg(design(vp.height)),
        );
        let sheet = div()
            .debug_selector(|| "portal-context-usage-backdrop".to_owned())
            .w(px(w))
            .h(px(h))
            .bg(bg)
            .occlude()
            .on_mouse_down(MouseButton::Left, on_l)
            .on_mouse_down(MouseButton::Right, on_r);
        anchored()
            .anchor(Anchor::TopLeft)
            .position(point(px(0.0), px(0.0)))
            .snap_to_window()
            .child(sheet)
            .into_any_element()
    });
    z_order::deferred_layer(layer, z_order::POPOVER_BACKDROP)
}
const CONTEXT_COMPRESSIONS_ICON_SIZE: f32 = 11.0;

/// Render inputs for the `context-usage` status-bar trigger chip.
pub(crate) struct ContextChipData {
    pub(crate) label: String,
    pub(crate) bar: Option<String>,
    pub(crate) compressions: Option<u64>,
    pub(crate) min_w: Option<f32>,
}

fn build_context_chip_detail(bar: String, compressions: Option<u64>, detail_fg: Hsla) -> Div {
    let base = div()
        .flex()
        .items_center()
        .gap(px(6.0))
        .text_color(detail_fg)
        .child(bar);
    match compressions.filter(|&count| count > 0) {
        Some(count) => base.child(
            div()
                .flex()
                .items_center()
                .gap(px(2.0))
                .font_features(tabular_nums())
                .debug_selector(|| "context-meter-compressions".to_owned())
                .child(icon(
                    Icon::Layers,
                    CONTEXT_COMPRESSIONS_ICON_SIZE,
                    detail_fg,
                ))
                .child(count.to_string()),
        ),
        None => base,
    }
}

/// Renders the clickable `context-usage` chip, anchoring its popover above the chip's right edge.
pub(crate) fn build_context_usage_chip(
    data: ContextChipData,
    fg: Hsla,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Div {
    let bounds: Rc<Cell<Option<gpui::Bounds<gpui::Pixels>>>> = Rc::new(Cell::new(None));
    let (rec, handler, detail_fg) = (Rc::clone(&bounds), on_action.clone(), fg.opacity(0.8));
    let compressions = data.compressions;
    let chip = crate::status_chip::context_chip(theme, fg)
        .when_some(data.min_w, |el, w| el.min_w(px(w)).justify_between())
        .cursor_pointer()
        .on_click(move |ev, w, cx| {
            cx.stop_propagation();
            let pos = bounds.get().map_or_else(
                || (design(ev.position().x), design(ev.position().y)),
                |b| (design(b.right()), design(b.top())),
            );
            handler(ShellAction::ToggleContextUsagePanel(Some(pos)), w, cx);
        })
        .child(data.label)
        .when_some(data.bar, |el, bar| {
            el.child(build_context_chip_detail(bar, compressions, detail_fg))
        });
    div()
        .flex_none()
        .on_children_prepainted(move |cs, _, _| {
            if let Some(first) = cs.first().copied() {
                rec.set(Some(first));
            }
        })
        .child(chip)
}
/// Returns the dismiss backdrop and deferred popover when open and unsuppressed.
pub fn render_context_usage_panel(
    state: &ShellState,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Vec<Deferred> {
    let Some(anchor) = state
        .context_usage_panel
        .filter(|(x, y)| x.is_finite() && y.is_finite())
    else {
        clear_allowance_refresh();
        clear_confirming();
        return Vec::new();
    };
    if !can_display_context_usage_panel(state) {
        clear_allowance_refresh();
        clear_confirming();
        return Vec::new();
    }
    let explicit = state.status_bar.route_allowance_now_ms;
    let now_ms = explicit.unwrap_or_else(current_epoch_ms);
    let tick = allowance_refresh_tick(&state.status_bar, now_ms);
    if tick.is_none() {
        clear_allowance_refresh();
    }
    let (backdrop, model, theme, handler) = (
        viewport_dismiss_backdrop(theme, on_action),
        state.status_bar.clone(),
        *theme,
        Rc::clone(on_action),
    );
    let panel = lazy_in_viewport(move |vp, _| {
        let (vw, vh, m) = (
            finite_non_neg(design(vp.width)),
            finite_non_neg(design(vp.height)),
            CONTEXT_USAGE_PANEL_MARGIN,
        );
        let (rx, by) = clamp_context_panel_anchor(anchor, (vw, vh));
        let max_w = (vw - 2.0 * m).clamp(0.0, CONTEXT_USAGE_PANEL_WIDTH);
        let max_h = (by - m)
            .clamp(96.0, CONTEXT_USAGE_PANEL_MAX_HEIGHT)
            .min((vh - 2.0 * m).max(0.0));
        let body = div()
            .occlude()
            .when_some(tick, |el, (edge, delay)| {
                el.on_children_prepainted(move |_, w, cx| {
                    schedule_allowance_refresh(w, cx, edge, delay)
                })
            })
            .child(build_panel_with_action(
                &model,
                now_ms,
                max_w,
                max_h,
                &theme,
                Some(&handler),
            ));
        anchored()
            .anchor(Anchor::BottomRight)
            .position(point(px(rx), px(by)))
            .snap_to_window_with_margin(px(m))
            .child(clamp_to_viewport(m, body))
            .into_any_element()
    });
    vec![
        backdrop,
        z_order::deferred_layer(panel, z_order::POPOVER + 1),
    ]
}

#[cfg(test)]
#[path = "context_usage_panel_tests.rs"]
mod tests;
