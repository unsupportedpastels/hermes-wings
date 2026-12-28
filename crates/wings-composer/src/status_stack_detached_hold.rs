//! Detached-worker pause row shown above the queue panel while a previous run may
//! still be working: countdown, expired controls, compact row, and saved progress.

use std::time::{Duration, Instant};
use wings_ui::scale::px;

use gpui::{
    AnyElement, App, Div, Entity, FocusHandle, InteractiveElement, IntoElement, KeyDownEvent,
    MouseButton, ParentElement, RenderOnce, SharedString, StatefulInteractiveElement, Styled, Task,
    Window, anchored, div, point, relative,
};
use wings_i18n::generated::strings as s;
use wings_icons::generated::Icon;
use wings_protocol::core::queue::detached_hold::state::{
    DetachedHoldAction, DetachedHoldVerb, DetachedHoldView, HoldCheck, HoldProgress,
    HoldProgressLine, copy,
};
use wings_tokens::generated::{font_size as fs, line_height_px as lh, radius};
use wings_ui::Theme;
use wings_ui::controls::{ButtonSize, ButtonVariant, button};
use wings_ui::icon::icon;
use wings_ui::z_order;

use crate::menus::model_picker::stop_mouse_down;
use crate::model::{ActionHandler, ComposerAction, on_click_action};

use super::super::{
    CODING_ROW_GAP_PX, CODING_ROW_ICON_SLOT_PX, ROW_ICON_PX, ROW_MIN_H, SECTION_ICON_OPACITY,
    SECTION_LABEL_OPACITY, row_flex,
};

const TICK_KEY: &str = "composer-detached-hold-tick";
const DIALOG_KEY: &str = "composer-detached-hold-dialog";
const PROGRESS_BAR_H: f32 = 4.0;
const EXPANDED_H: f32 = ROW_MIN_H * 2.0 + 8.0;
const DIALOG_W: f32 = 512.0;
const DIALOG_BODY_FRACTION: f32 = 0.55;

/// Carries a pause control through the composer's action channel.
pub(crate) fn hold_action(verb: DetachedHoldVerb, admission_id: &str) -> ComposerAction {
    ComposerAction::ToggleQueuedExpand(DetachedHoldAction::new(verb, admission_id).to_row_id())
}

/// Tray height taken by the pause row, withheld from the queue body budget.
pub(crate) fn pause_reserved_h(view: &DetachedHoldView) -> f32 {
    if view.compact { ROW_MIN_H } else { EXPANDED_H }
}

/// Whole seconds left, rounded up so the countdown never shows zero early.
pub(crate) fn countdown_label(remaining: Duration) -> String {
    let secs = remaining.as_secs() + u64::from(remaining.subsec_nanos() > 0);
    format!("{secs}s")
}

/// Redraws the row once a second while automatic checks are still running.
#[derive(Default)]
struct HoldTick {
    timer: Option<Task<()>>,
}

fn arm_tick(remaining: Duration, window: &mut Window, cx: &mut App) {
    let tick = window.use_keyed_state(TICK_KEY, cx, |_, _| HoldTick::default());
    if remaining.is_zero() || tick.read(cx).timer.is_some() {
        return;
    }
    let delay = remaining.min(Duration::from_secs(1));
    tick.update(cx, |state, cx| {
        state.timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let _ = this.update(cx, |state: &mut HoldTick, cx| {
                state.timer = None;
                cx.notify();
            });
        }));
    });
}

/// Pause row for the first held admission.
#[derive(IntoElement)]
pub(crate) struct DetachedHoldPause {
    pub(crate) view: DetachedHoldView,
    pub(crate) theme: Theme,
    pub(crate) handler: ActionHandler,
}

impl RenderOnce for DetachedHoldPause {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let now = Instant::now();
        arm_tick(self.view.remaining(now), window, cx);
        let dialog = self.view.progress.clone().map(|progress| {
            render_progress_dialog(
                &self.view.admission_id,
                progress,
                &self.theme,
                &self.handler,
                window,
                cx,
            )
        });
        div()
            .w_full()
            .min_w_0()
            .flex_none()
            .child(render_pause_row(
                &self.view,
                now,
                &self.theme,
                &self.handler,
            ))
            .children(dialog)
    }
}

fn caption(theme: &Theme) -> Div {
    div()
        .text_size(px(fs::PORTAL_TYPE_CAPTION_SIZE))
        .line_height(px(lh::PORTAL_BREADCRUMB_LINE))
        .text_color(theme.text_primary().opacity(SECTION_LABEL_OPACITY))
}

fn pause_frame(glyph: Icon, theme: &Theme) -> Div {
    let ink = theme.text_muted().opacity(SECTION_ICON_OPACITY);
    row_flex()
        .w_full()
        .min_w_0()
        .min_h(px(ROW_MIN_H))
        .gap(px(CODING_ROW_GAP_PX))
        .px(px(10.0))
        .py(px(2.0))
        .child(
            row_flex()
                .flex_none()
                .justify_center()
                .size(px(CODING_ROW_ICON_SLOT_PX))
                .child(icon(glyph, ROW_ICON_PX, ink)),
        )
}

/// Builds the countdown, compact, or expired-controls row for `view` at `now`.
pub(crate) fn render_pause_row(
    view: &DetachedHoldView,
    now: Instant,
    theme: &Theme,
    handler: &ActionHandler,
) -> AnyElement {
    let remaining = view.remaining(now);
    if !remaining.is_zero() {
        let bar = div()
            .w_full()
            .h(px(PROGRESS_BAR_H))
            .rounded_full()
            .overflow_hidden()
            .bg(theme.badge_neutral_fill())
            .child(
                div()
                    .h_full()
                    .w(relative(view.elapsed_fraction(now)))
                    .rounded_full()
                    .bg(theme.brand()),
            );
        let line = caption(theme)
            .flex()
            .justify_between()
            .gap(px(8.0))
            .child(div().min_w_0().truncate().child(copy::CHECKING))
            .child(div().flex_none().child(countdown_label(remaining)));
        return pause_frame(Icon::Clock, theme)
            .debug_selector(|| "detached-hold-countdown".to_owned())
            .child(div().flex_1().min_w_0().child(line).child(bar))
            .into_any_element();
    }
    let id = view.admission_id.as_str();
    if view.compact {
        let hover = theme.row_hover();
        return pause_frame(Icon::Pause, theme)
            .id("composer-detached-hold-compact")
            .cursor_pointer()
            .rounded(px(radius::PORTAL_RADIUS_SURFACE))
            .hover(move |st| st.bg(hover))
            .debug_selector(|| "detached-hold-compact".to_owned())
            .on_mouse_down(MouseButton::Left, stop_mouse_down)
            .on_click(on_click_action(
                handler,
                hold_action(DetachedHoldVerb::Expand, id),
            ))
            .child(caption(theme).min_w_0().truncate().child(copy::PAUSED))
            .child(
                caption(theme)
                    .flex_none()
                    .text_color(theme.text_muted())
                    .child(s::COMPOSER_QUEUE_EXPAND),
            )
            .into_any_element();
    }
    let checking = view.check == HoldCheck::Checking;
    let control = |elem: &'static str, label, variant, verb, enabled: bool| {
        let btn = button(elem, label, variant, ButtonSize::Sm, theme)
            .on_mouse_down(MouseButton::Left, stop_mouse_down)
            .debug_selector(move || elem.to_owned());
        if enabled {
            btn.on_click(on_click_action(handler, hold_action(verb, id)))
        } else {
            btn.opacity(theme.opacity_disabled()).cursor_default()
        }
    };
    let controls = row_flex()
        .flex_wrap()
        .gap(px(4.0))
        .child(control(
            "detached-hold-check",
            copy::CHECK_AGAIN,
            ButtonVariant::Secondary,
            DetachedHoldVerb::CheckAgain,
            view.enabled && !checking,
        ))
        .child(control(
            "detached-hold-inspect",
            copy::INSPECT,
            ButtonVariant::Ghost,
            DetachedHoldVerb::Inspect,
            view.enabled,
        ))
        .child(control(
            "detached-hold-leave",
            copy::LEAVE_PAUSED,
            ButtonVariant::Ghost,
            DetachedHoldVerb::Collapse,
            true,
        ));
    pause_frame(Icon::Pause, theme)
        .debug_selector(|| "detached-hold-expired".to_owned())
        .child(
            row_flex()
                .flex_1()
                .min_w_0()
                .flex_wrap()
                .gap(px(4.0))
                .child(caption(theme).child(view.check.message()))
                .child(controls),
        )
        .into_any_element()
}

struct DialogFocus {
    handle: FocusHandle,
    previous: Option<FocusHandle>,
}

fn dialog_focus(window: &mut Window, cx: &mut App) -> Entity<DialogFocus> {
    window.use_keyed_state(DIALOG_KEY, cx, |window, cx| {
        let handle = cx.focus_handle();
        let previous = window.focused(cx);
        window.focus(&handle, cx);
        DialogFocus { handle, previous }
    })
}

fn render_progress_dialog(
    admission_id: &str,
    progress: HoldProgress,
    theme: &Theme,
    handler: &ActionHandler,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement + use<> {
    let state = dialog_focus(window, cx);
    let handle = state.read(cx).handle.clone();
    let viewport = window.viewport_size();
    let action = hold_action(DetachedHoldVerb::CloseInspect, admission_id);
    let close = {
        let handler = handler.clone();
        move |window: &mut Window, cx: &mut App| {
            if let Some(previous) = state.read(cx).previous.clone() {
                window.focus(&previous, cx);
            }
            handler(action.clone(), window, cx);
        }
    };
    let (on_key, on_scrim) = (close.clone(), close.clone());
    let title = caption(theme)
        .flex_1()
        .text_size(px(fs::PORTAL_TYPE_UI_SIZE))
        .line_height(px(lh::PORTAL_SIDEBAR_ROW_LINE))
        .font_weight(Theme::weight_medium())
        .child(copy::INSPECT);
    let close_btn = button(
        "detached-hold-close",
        s::COMMON_CLOSE,
        ButtonVariant::Ghost,
        ButtonSize::Sm,
        theme,
    )
    .on_click(move |_, window, cx| close(window, cx));
    let card = div()
        .id("detached-hold-dialog")
        .debug_selector(|| "detached-hold-dialog".to_owned())
        .track_focus(&handle)
        .on_key_down(move |ev: &KeyDownEvent, window, cx| {
            if ev.keystroke.key == "escape" {
                cx.stop_propagation();
                on_key(window, cx);
            }
        })
        .on_mouse_down(MouseButton::Left, stop_mouse_down)
        .occlude()
        .w(px(DIALOG_W))
        .max_w(relative(0.92))
        .flex()
        .flex_col()
        .gap(px(12.0))
        .p(px(16.0))
        .rounded(px(radius::PORTAL_RADIUS_CARD))
        .border_1()
        .border_color(theme.border_floating())
        .bg(theme.floating())
        .child(row_flex().w_full().child(title).child(close_btn))
        .child(
            div()
                .id("detached-hold-transcript")
                .w_full()
                .max_h(viewport.height * DIALOG_BODY_FRACTION)
                .overflow_y_scroll()
                .children(progress_body(&progress, theme)),
        );
    let scrim = div()
        .w(viewport.width)
        .h(viewport.height)
        .flex()
        .items_center()
        .justify_center()
        .bg(theme.scrim())
        .occlude()
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            cx.stop_propagation();
            on_scrim(window, cx);
        })
        .child(card);
    z_order::deferred_layer(
        anchored().position(point(px(0.0), px(0.0))).child(scrim),
        z_order::MODAL,
    )
}

/// Read-only transcript lines, or the single loading, failed, or empty notice.
pub(crate) fn progress_body(progress: &HoldProgress, theme: &Theme) -> Vec<Div> {
    let line = |text: SharedString| {
        caption(theme)
            .w_full()
            .whitespace_normal()
            .pb(px(8.0))
            .child(text)
    };
    let lines = match progress {
        HoldProgress::Loading { .. } => return vec![line(s::COMMON_LOADING.into())],
        HoldProgress::Failed => return vec![line(copy::READ_FAILED.into())],
        HoldProgress::Ready(lines) if lines.is_empty() => {
            return vec![line(copy::NO_PROGRESS.into())];
        }
        HoldProgress::Ready(lines) => lines,
    };
    lines
        .iter()
        .map(|entry| match entry {
            HoldProgressLine::User(text) => line(text.clone().into())
                .p(px(8.0))
                .mb(px(8.0))
                .rounded(px(radius::PORTAL_RADIUS_CONTROL))
                .bg(theme.badge_neutral_fill()),
            HoldProgressLine::Assistant(text) => line(text.clone().into()),
            HoldProgressLine::Tool { name, failed } => {
                let outcome = if *failed {
                    s::COMMON_FAILED
                } else {
                    s::COMMON_DONE
                };
                line(format!("{name} · {outcome}").into()).text_color(theme.text_muted())
            }
        })
        .collect()
}

#[cfg(test)]
#[path = "status_stack_detached_hold_tests.rs"]
mod tests;
