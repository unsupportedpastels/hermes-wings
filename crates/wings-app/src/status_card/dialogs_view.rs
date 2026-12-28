//! Drawing and keys of the status stack dialogs (`status-stack/goal-dialogs.tsx`,
//! `session-control-goal-details.tsx`, `sidebar/projects/worktree-dialog.tsx`).

use gpui::{
    App, Div, FocusHandle, Focusable, Hsla, InteractiveElement, IntoElement, KeyDownEvent,
    MouseButton, ParentElement, RenderOnce, SharedString, Stateful, StatefulInteractiveElement,
    Styled, Window, accesskit::Role, div, prelude::FluentBuilder, relative,
};
use wings_composer::model::ControlConfirm;
use wings_i18n::generated::{function_signature, strings as s};
use wings_i18n::templates;
use wings_icons::generated::Icon;
use wings_platform::local_time;
use wings_protocol::core::status_stack::{SessionControlGoal, WaitTarget};
use wings_tokens::generated::{
    colors, font_size as fs, letter_spacing_px, line_height_px as lh, radius,
};
use wings_ui::controls::{ButtonSize, ButtonVariant, button, icon_button};
use wings_ui::scale::px;
use wings_ui::theme::FONT_MONO;
use wings_ui::z_order::{MODAL_BACKDROP, MODAL_CONTENT, deferred_layer};
use wings_ui::{Theme, TrackedDisplayText};

use super::dialogs::{Dialog, Kind, accept, blocker, can_accept, close};
use super::worktree;
use super::worktree_view::{Pane, is_worktree, low_disk};
use super::{Cx, Ws, shown};

/// `max-w-lg` and `max-w-md`.
const WIDE_PX: f32 = 512.0;
const NARROW_PX: f32 = 448.0;
const PAD_PX: f32 = 24.0;
const TITLE_LINE_PX: f32 = 33.0;
const DESCRIPTION_LINE_PX: f32 = 19.6;
/// Buttons of the shared dialog; the two goal editors keep small ones.
const TALL_BUTTON_PX: f32 = 44.0;
const SMALL_BUTTON_PX: f32 = 28.0;
const LABEL_PX: f32 = 10.88;
const LABEL_LINE_PX: f32 = 14.5;
const LABEL_TRACKING_PX: f32 = 0.544;
/// Heights of the 6-line goal field, the 3-line criterion field and one line.
const GOAL_FIELD_PX: f32 = 138.0;
const CRITERION_FIELD_PX: f32 = 66.0;
const LINE_FIELD_PX: f32 = 36.0;

fn fill(key: &str, pairs: &[(&str, &str)]) -> String {
    let text = function_signature(key).and_then(|s| s.split_once("=>"));
    let text = text.map_or("", |(_, text)| text.trim()).to_owned();
    pairs
        .iter()
        .fold(text, |text, (name, value)| text.replace(name, value))
}

struct Words {
    title: String,
    body: Option<String>,
    accept: String,
}

fn words(kind: &Kind) -> Words {
    let of = |title: &str, body: &str, accept: &str| Words {
        title: title.to_owned(),
        body: (!body.is_empty()).then(|| body.to_owned()),
        accept: accept.to_owned(),
    };
    match kind {
        Kind::Confirm(ControlConfirm::ClearGoal) => of(
            s::STATUS_STACK_CONTROL_CLEAR_GOAL_CONFIRM_TITLE,
            s::STATUS_STACK_CONTROL_CLEAR_GOAL_CONFIRM_BODY,
            s::STATUS_STACK_CONTROL_CLEAR_GOAL,
        ),
        Kind::Confirm(ControlConfirm::ClearCriteria) => of(
            s::STATUS_STACK_CONTROL_CLEAR_CRITERIA_CONFIRM_TITLE,
            s::STATUS_STACK_CONTROL_CLEAR_CRITERIA_CONFIRM_BODY,
            s::STATUS_STACK_CONTROL_CLEAR_CRITERIA,
        ),
        Kind::Confirm(ControlConfirm::RemoveCriterion(number)) => {
            let number = *number;
            let index = number.to_string();
            of(
                &templates::remove_criterion_title(number),
                &templates::remove_criterion_body(number),
                &fill(
                    "statusStack.control.removeCriterion",
                    &[("{index}", &index)],
                ),
            )
        }
        Kind::Confirm(ControlConfirm::StopLoop) => of(
            s::STATUS_STACK_CONTROL_STOP_LOOP_CONFIRM_TITLE,
            s::STATUS_STACK_CONTROL_STOP_LOOP_CONFIRM_BODY,
            s::STATUS_STACK_CONTROL_STOP_LOOP,
        ),
        Kind::Confirm(ControlConfirm::ClearHeartbeat) => of(
            s::STATUS_STACK_CONTROL_CLEAR_HEARTBEAT_CONFIRM_TITLE,
            s::STATUS_STACK_CONTROL_CLEAR_HEARTBEAT_CONFIRM_BODY,
            s::STATUS_STACK_CONTROL_CLEAR_HEARTBEAT,
        ),
        Kind::EditGoal => of(s::STATUS_STACK_CONTROL_EDIT_GOAL, "", s::COMMON_SAVE),
        Kind::AddCriterion => of(
            s::STATUS_STACK_CONTROL_ADD_CRITERION_DIALOG_TITLE,
            s::STATUS_STACK_CONTROL_ADD_CRITERION_PLACEHOLDER,
            s::STATUS_STACK_CONTROL_ADD,
        ),
        Kind::Details => of(
            s::STATUS_STACK_CONTROL_GOAL_DETAILS_TITLE,
            "",
            s::COMMON_CLOSE,
        ),
        Kind::NewWorktree => of(
            s::SIDEBAR_PROJECTS_NEW_WORKTREE_TITLE,
            s::SIDEBAR_PROJECTS_NEW_WORKTREE_DESC,
            s::SIDEBAR_PROJECTS_START_WORK,
        ),
        Kind::ConvertBranch => of(
            s::SIDEBAR_PROJECTS_CONVERT_BRANCH_TITLE,
            s::SIDEBAR_PROJECTS_CONVERT_BRANCH_DESC,
            "",
        ),
    }
}

/// The two goal editors use Desktop's plain dialog, the others its shared one.
fn plain(kind: &Kind) -> bool {
    matches!(kind, Kind::EditGoal | Kind::AddCriterion)
}

/// Mounts the displayed chat's dialog over the window.
pub(crate) fn attach(ws: &Ws, root: Div, theme: &Theme, cx: &Cx<'_>) -> Div {
    let Some(tab) = shown(ws, cx) else {
        return root;
    };
    let view = tab.view_id;
    let Some(dialog) = ws.status_card.dialogs.get(&view) else {
        return root;
    };
    let snapshot = tab.chat.status_stack.control.snapshot.as_ref();
    let goal = snapshot.and_then(|s| s.goal.as_ref());
    if dialog.kind == Kind::Details && goal.is_none() {
        return root;
    }
    let weak = cx.weak_entity();
    let backdrop = div()
        .id("status-dialog-backdrop")
        .debug_selector(|| "status-dialog-backdrop".to_owned())
        .absolute()
        .inset_0()
        .bg(theme.scrim())
        .occlude()
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            cx.stop_propagation();
            let _ = weak.update(cx, |ws, cx| close(ws, view, Some(window), cx));
        });
    let centered = div()
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .p(px(16.0))
        .child(card(ws, view, dialog, goal, theme, cx));
    root.child(deferred_layer(backdrop, MODAL_BACKDROP))
        .child(deferred_layer(centered, MODAL_CONTENT))
}

fn card(
    ws: &Ws,
    view: u64,
    dialog: &Dialog,
    goal: Option<&SessionControlGoal>,
    theme: &Theme,
    cx: &Cx<'_>,
) -> Stateful<Div> {
    let low = dialog.place.as_ref().and_then(|p| p.low_disk.as_ref());
    let words = match low {
        Some(low) => Words {
            title: s::SIDEBAR_PROJECTS_LOW_DISK_TITLE.to_owned(),
            body: Some(templates::low_disk_body(&low.free, &low.need)),
            accept: s::SIDEBAR_PROJECTS_LOW_DISK_CREATE_ANYWAY.to_owned(),
        },
        None => words(&dialog.kind),
    };
    let name = words.title.clone();
    let confirm = matches!(dialog.kind, Kind::Confirm(_)) || low.is_some();
    let wide = matches!(dialog.kind, Kind::EditGoal | Kind::Details);
    let plain = plain(&dialog.kind);
    let title = div()
        .debug_selector(|| "status-dialog-title".to_owned())
        .font_family(wings_ui::faces::display())
        .font_weight(Theme::weight_display())
        .text_size(px(fs::PORTAL_TYPE_DISPLAY_LG_SIZE))
        .line_height(px(TITLE_LINE_PX))
        .child(TrackedDisplayText::new(
            words.title.clone(),
            letter_spacing_px::PORTAL_TRACKING_DISPLAY,
        ));
    let weak = cx.weak_entity();
    // Confirmations have no corner button; Cancel is the way out.
    let corner = (!confirm).then(|| {
        icon_button("status-dialog-close", Icon::Close, 16.0, 24.0, theme)
            .absolute()
            .top(px(10.0))
            .right(px(10.0))
            .on_click(move |_, window, cx| {
                let _ = weak.update(cx, |ws, cx| close(ws, view, Some(window), cx));
            })
    });
    let body = words.body.clone().map(|body| {
        div()
            .text_size(px(fs::PORTAL_TYPE_UI_SIZE))
            .line_height(px(DESCRIPTION_LINE_PX))
            .text_color(theme.text_tertiary())
            .child(body)
    });
    let head = div().flex().flex_col().gap(px(4.0));
    let head = head.child(title).children(body);

    let mut card = div()
        .id("status-dialog-body")
        .min_h_0()
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .gap(px(match dialog.kind {
            Kind::AddCriterion => 8.0,
            _ if plain => 12.0,
            _ => PAD_PX,
        }))
        .child(head);
    if let (Kind::Details, Some(goal)) = (&dialog.kind, goal) {
        card = card.child(details(goal, theme));
    }
    card = match (&dialog.place, low) {
        (_, Some(low)) => card.child(low_disk(low, theme)),
        (None, None) => card.children(field(dialog, theme, cx)),
        (Some(place), None) => {
            let pane = Pane {
                ws,
                view,
                dialog,
                place,
                theme,
                cx,
            };
            let card = card.children(pane.project());
            if dialog.kind == Kind::ConvertBranch {
                card.child(pane.branches())
            } else {
                card.children(field(dialog, theme, cx)).child(pane.base())
            }
        }
    };
    let waits = matches!(dialog.kind, Kind::EditGoal | Kind::AddCriterion)
        .then(|| blocker(ws, view, cx))
        .flatten();
    let note = |id: &'static str, text: String| {
        div()
            .debug_selector(move || id.to_owned())
            .text_size(px(fs::PORTAL_TYPE_CAPTION_SIZE))
            .line_height(px(lh::PORTAL_SIDEBAR_LABEL_LINE))
            .child(text)
    };
    let waits = waits.map(|text| {
        note("status-dialog-waiting", text.to_owned()).text_color(theme.text_tertiary())
    });
    let error = dialog.error.clone();
    let error = error.map(|text| note("status-dialog-error", text).text_color(theme.text_danger()));
    let (surface, corners) = if plain {
        let surface = theme.token_color(
            "ui-chat-bubble-background",
            colors::UI_CHAT_BUBBLE_BACKGROUND,
        );
        (surface, radius::RADIUS_XL)
    } else {
        (theme.elevated(), radius::PORTAL_RADIUS_SURFACE)
    };
    div()
        .id("status-dialog")
        .debug_selector(|| "status-dialog".to_owned())
        .key_context("StatusDialog")
        .relative()
        .w_full()
        .max_w(px(if wide { WIDE_PX } else { NARROW_PX }))
        .max_h(relative(0.85))
        .p(px(PAD_PX))
        .flex()
        .flex_col()
        .font_family(wings_ui::faces::body())
        .font_weight(Theme::weight_regular())
        .text_color(theme.text_primary())
        .rounded(px(corners))
        .bg(surface)
        .border_1()
        .border_color(theme.border_floating())
        .shadow(theme.shadow_floating())
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .role(if confirm {
            Role::AlertDialog
        } else {
            Role::Dialog
        })
        .aria_label(name)
        .capture_key_down(list_keys(view, cx))
        .on_key_down(keys(view, cx))
        .child(card.children(waits).children(error))
        // The buttons stay in view when the text above them scrolls.
        .child(footer(ws, view, dialog, words, theme, cx))
        .children(corner)
}

/// Lists take the arrows and Enter before their search field does.
fn list_keys(
    view: u64,
    cx: &Cx<'_>,
) -> impl Fn(&KeyDownEvent, &mut gpui::Window, &mut gpui::App) + 'static {
    let weak = cx.weak_entity();
    move |event, window, cx| {
        let used = weak.update(cx, |ws, cx| worktree::key(ws, view, event, window, cx));
        if used.unwrap_or(false) {
            cx.stop_propagation();
            window.prevent_default();
        }
    }
}

fn keys(
    view: u64,
    cx: &Cx<'_>,
) -> impl Fn(&KeyDownEvent, &mut gpui::Window, &mut gpui::App) + 'static {
    let weak = cx.weak_entity();
    move |event, window, cx| {
        let key = &event.keystroke;
        match key.key.as_str() {
            "escape" => {
                cx.stop_propagation();
                let _ = weak.update(cx, |ws, cx| close(ws, view, Some(window), cx));
            }
            "tab" => {
                cx.stop_propagation();
                if key.modifiers.shift {
                    window.focus_prev(cx);
                } else {
                    window.focus_next(cx);
                }
            }
            _ => {}
        }
    }
}

/// Frame of the dialog's text field, outlined while the field has the keyboard.
#[derive(IntoElement)]
struct Field {
    frame: Div,
    focus: FocusHandle,
    ring: Hsla,
    pad: (f32, f32),
}

impl RenderOnce for Field {
    fn render(self, window: &mut Window, _: &mut App) -> impl IntoElement {
        let ring = self.ring;
        self.frame.when(self.focus.is_focused(window), |el| {
            // Not a shadow: GPUI fills those, and the field has no fill of its own to cover it.
            let (x, y) = self.pad;
            let el = el.border_color(ring).border_2();
            el.px(px(x - 1.0)).py(px(y - 1.0))
        })
    }
}

fn field(dialog: &Dialog, theme: &Theme, cx: &Cx<'_>) -> Option<Field> {
    let input = dialog.input.clone()?;
    let height = match dialog.kind {
        Kind::EditGoal => GOAL_FIELD_PX,
        Kind::AddCriterion => CRITERION_FIELD_PX,
        _ => LINE_FIELD_PX,
    };
    let focus: FocusHandle = input.read(cx).focus_handle(cx);
    let (size, line) = match dialog.kind {
        Kind::AddCriterion => (fs::PORTAL_TYPE_CAPTION_SIZE, lh::PORTAL_BREADCRUMB_LINE),
        _ => (fs::PORTAL_TYPE_UI_SIZE, lh::PORTAL_SIDEBAR_ROW_LINE),
    };
    let ring = theme.focus_ring();
    let edge = theme.token_color("ui-stroke-secondary", colors::UI_STROKE_SECONDARY);
    let handle = focus.clone();
    // The shared dialog's field is filled and 36px tall; the goal editors have plain ones.
    let shared = dialog.kind == Kind::NewWorktree;
    let (pad, corners, edge, ring) = if shared {
        let corners = radius::PORTAL_RADIUS_CONTROL;
        let (edge, ring) = (theme.border_field(), theme.text_brand());
        ((12.0, 7.0), corners, edge, ring)
    } else {
        ((8.0, 8.0), radius::RADIUS_MD, edge, ring)
    };
    let frame = div()
        .debug_selector(|| "status-dialog-field".to_owned())
        .when(shared, |el| el.bg(theme.field()))
        .w_full()
        .min_h(px(height))
        .px(px(pad.0))
        .py(px(pad.1))
        .cursor_text()
        .text_size(px(size))
        .line_height(px(line))
        .font_weight(Theme::weight_regular())
        .rounded(px(corners))
        .border_1()
        .border_color(edge)
        .when(dialog.busy, |el| el.opacity(theme.opacity_disabled()))
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            cx.stop_propagation();
            window.focus(&handle, cx);
        })
        .child(input);
    Some(Field {
        frame,
        focus,
        ring,
        pad,
    })
}

/// The filled button of a plain dialog, which takes the theme's primary color.
fn save_button(id: &'static str, label: SharedString, theme: &Theme) -> Stateful<Div> {
    let fill = theme.token_color("color-primary", colors::COLOR_PRIMARY);
    let ink = theme.token_color("color-primary-foreground", colors::COLOR_PRIMARY_FOREGROUND);
    let hover = fill.opacity(0.9);
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .bg(fill)
        .text_color(ink)
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .child(label)
}

/// The dialog button in Desktop's size for this dialog, with room for its 1px border.
fn sized(button: Stateful<Div>, plain: bool) -> Stateful<Div> {
    let button = button.font_weight(Theme::weight_semibold());
    if plain {
        button
            .h(px(SMALL_BUTTON_PX))
            .px(px(11.0))
            .text_size(px(fs::PORTAL_TYPE_CAPTION_SIZE))
    } else {
        button
            .h(px(TALL_BUTTON_PX))
            .px(px(15.0))
            .text_size(px(fs::PORTAL_TYPE_UI_SIZE))
    }
}

fn footer(ws: &Ws, view: u64, dialog: &Dialog, words: Words, theme: &Theme, cx: &Cx<'_>) -> Div {
    let plain = plain(&dialog.kind);
    let row = div()
        .flex()
        .flex_none()
        .items_center()
        .justify_end()
        .gap(px(8.0))
        .mt(px(match dialog.kind {
            Kind::AddCriterion => 13.5,
            _ if plain => 17.5,
            _ => PAD_PX,
        }))
        .pt(px(8.0));
    let confirm = matches!(dialog.kind, Kind::Confirm(_));
    let ring = theme.focus_ring();
    let accept_button = (!words.accept.is_empty()).then(|| {
        let variant = if confirm {
            ButtonVariant::DangerSolid
        } else {
            ButtonVariant::Primary
        };
        let label = SharedString::from(words.accept);
        let id = "status-dialog-accept";
        let accept_button = if plain {
            save_button(id, label, theme)
        } else {
            button(id, label, variant, ButtonSize::Md, theme)
        };
        let accept_button = sized(accept_button, plain)
            .debug_selector(|| "status-dialog-accept".to_owned())
            .tab_index(0)
            .border_1()
            .border_color(theme.transparent())
            .focus_visible(move |s| s.border_color(ring))
            .when(dialog.kind == Kind::Details, |el| {
                el.track_focus(&dialog.focus)
            });
        if !can_accept(ws, view, cx) {
            let accept_button = accept_button.opacity(theme.opacity_disabled());
            return accept_button.cursor_default();
        }
        let weak = cx.weak_entity();
        accept_button.on_click(move |_, window, cx| {
            let _ = weak.update(cx, |ws, cx| accept(ws, view, Some(window), cx));
        })
    });
    let low = dialog.place.as_ref().is_some_and(|p| p.low_disk.is_some());
    let link = |id: &'static str, label: &'static str| {
        let (weak, hover) = (cx.weak_entity(), theme.text_primary());
        div()
            .id(id)
            .debug_selector(move || id.to_owned())
            .role(Role::Button)
            .aria_label(label)
            .tab_index(0)
            .border_1()
            .border_color(theme.transparent())
            .focus_visible(move |s| s.border_color(ring))
            .text_size(px(fs::PORTAL_TYPE_CAPTION_SIZE))
            .font_weight(Theme::weight_semibold())
            .text_color(theme.text_secondary())
            .cursor_pointer()
            .hover(move |s| s.text_color(hover))
            .child(label)
            .on_click(move |_, window, cx| {
                let _ = weak.update(cx, |ws, cx| worktree::switch(ws, view, window, cx));
            })
    };
    match dialog.kind {
        Kind::Details => return row.children(accept_button),
        Kind::ConvertBranch if !low => {
            let back = div().h(px(SMALL_BUTTON_PX)).flex().items_center();
            let back = back.child(link("status-dialog-back", s::COMMON_CANCEL));
            return row.child(back).child(div().flex_1());
        }
        _ => {}
    }
    let convert = (dialog.kind == Kind::NewWorktree && !low).then(|| {
        let label = s::SIDEBAR_PROJECTS_CONVERT_BRANCH_INSTEAD;
        link("status-dialog-convert", label)
    });
    let weak = cx.weak_entity();
    let filled = confirm || is_worktree(&dialog.kind);
    let variant = if filled {
        ButtonVariant::Secondary
    } else {
        ButtonVariant::Ghost
    };
    let id = "status-dialog-cancel";
    let cancel = button(id, s::COMMON_CANCEL, variant, ButtonSize::Md, theme);
    let cancel = sized(cancel, plain)
        .debug_selector(|| "status-dialog-cancel".to_owned())
        .tab_index(0)
        .when(!filled, |el| {
            let edge = theme.transparent();
            let ink = theme.text_secondary();
            el.border_1().border_color(edge).text_color(ink)
        })
        .when(dialog.input.is_none() || low, |el| {
            el.track_focus(&dialog.focus)
        })
        .focus_visible(move |s| s.border_color(ring))
        .when(dialog.busy, |el| el.opacity(theme.opacity_disabled()))
        .on_click(move |_, window, cx| {
            let _ = weak.update(cx, |ws, cx| close(ws, view, Some(window), cx));
        });
    let gap = convert.is_some().then(|| div().flex_1());
    row.children(convert)
        .children(gap)
        .child(cancel)
        .children(accept_button)
}

fn details(goal: &SessionControlGoal, theme: &Theme) -> Div {
    let label = |text: &str| {
        div()
            .text_size(px(LABEL_PX))
            .line_height(px(LABEL_LINE_PX))
            .font_weight(Theme::weight_semibold())
            .text_color(theme.text_muted().opacity(0.75))
            .child(TrackedDisplayText::new(
                text.to_uppercase(),
                LABEL_TRACKING_PX,
            ))
    };
    let part = |name: &str, text: String| {
        let text = div().line_height(px(19.5)).child(text);
        let part = div().flex().flex_col().gap(px(2.0));
        part.child(label(name)).child(text)
    };
    let muted = theme.text_muted();
    let contract = &goal.contract;
    let fields = [
        (s::STATUS_STACK_CONTROL_OBJECTIVE_LABEL, &goal.title),
        (s::STATUS_STACK_CONTROL_CONTRACT_OUTCOME, &contract.outcome),
        (
            s::STATUS_STACK_CONTROL_CONTRACT_VERIFICATION,
            &contract.verification,
        ),
        (
            s::STATUS_STACK_CONTROL_CONTRACT_CONSTRAINTS,
            &contract.constraints,
        ),
        (
            s::STATUS_STACK_CONTROL_CONTRACT_BOUNDARIES,
            &contract.boundaries,
        ),
        (
            s::STATUS_STACK_CONTROL_CONTRACT_STOP_WHEN,
            &contract.stop_when,
        ),
    ];
    let wait = goal.wait_barrier.as_ref().map(|wait| {
        let (key, name, value) = match &wait.target {
            WaitTarget::Until(at) => ("waitUntil", "{target}", local_time::clock(at.secs())),
            WaitTarget::Session(id) => ("waitSession", "{target}", id.clone()),
            WaitTarget::Pid(pid) => ("waitPid", "{pid}", pid.to_string()),
        };
        let text = fill(&format!("statusStack.control.{key}"), &[(name, &value)]);
        let reason = (!wait.reason.is_empty()).then(|| {
            let reason = div().italic().text_color(theme.text_tertiary());
            reason.child(wait.reason.clone())
        });
        part(s::STATUS_STACK_CONTROL_WAIT_BARRIER_TITLE, text).children(reason)
    });
    let gates = goal.gates.iter().map(|gate| {
        let (attempts, max) = (gate.attempts.to_string(), gate.max_retries.to_string());
        let seconds = gate.timeout_seconds.to_string();
        let facts = [
            fill(
                "statusStack.control.gateAttempts",
                &[("{attempts}", &attempts), ("{max}", &max)],
            ),
            fill(
                "statusStack.control.gateTimeout",
                &[("{seconds}", &seconds)],
            ),
            templates::gate_last_exit(gate.last_exit_code),
        ];
        div()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .p(px(8.0))
            .rounded(px(radius::PORTAL_RADIUS_CARD))
            .border_1()
            .border_color(theme.border_hairline())
            .child(
                div()
                    .font_family(FONT_MONO)
                    .font_weight(Theme::weight_regular())
                    .text_size(px(11.2))
                    .line_height(px(15.0))
                    .child(gate.command.clone()),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_x(px(8.0))
                    .text_size(px(LABEL_PX))
                    .line_height(px(LABEL_LINE_PX))
                    .text_color(muted.opacity(0.8))
                    .children(facts.into_iter().enumerate().map(|(at, fact)| {
                        let dot = div().text_color(muted.opacity(0.4)).child("·");
                        let dot = (at > 0).then_some(dot);
                        div().flex().gap(px(8.0)).children(dot).child(fact)
                    })),
            )
    });
    let gates = (!goal.gates.is_empty()).then(|| {
        let title = label(s::STATUS_STACK_CONTROL_QUALITY_GATES_TITLE);
        let list = div().flex().flex_col().gap(px(6.0)).children(gates);
        div()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(title)
            .child(list)
    });
    let fields = fields.into_iter().filter(|(_, text)| !text.is_empty());
    div()
        .debug_selector(|| "status-dialog-details".to_owned())
        .flex()
        .flex_col()
        .gap(px(12.0))
        .py(px(8.0))
        .text_size(px(fs::PORTAL_TYPE_CAPTION_SIZE))
        .children(fields.map(|(name, text)| part(name, text.clone())))
        .children(wait)
        .children(gates)
}
