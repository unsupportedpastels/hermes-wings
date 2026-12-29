//! The goal, loop and heartbeat sections (`status-stack/session-control*.tsx`).

use gpui::{
    AnyElement, Div, Hsla, InteractiveElement, IntoElement, KeyDownEvent, MouseButton,
    ParentElement, SharedString, StatefulInteractiveElement, Styled, div,
};
use wings_i18n::generated::{format_plural, strings as s};
use wings_i18n::templates;
use wings_icons::generated::Icon;
use wings_protocol::core::control_continuation::{CONTINUATION_BUSY, CONTINUATION_FAILED};
use wings_protocol::core::status_stack::{
    GoalDisplayState, SessionControlGoal, SessionControlHeartbeat, SessionControlLoop,
};
use wings_ui::Theme;
use wings_ui::icon::icon;
use wings_ui::scale::px;

use super::rows::{
    ActionButton, BarButton, LinkStyle, ROW_ICON_PX, ROW_NOTE_PX, Row, RowText, action_button,
    button_bar, glyph_el, pending_ring, text_button, text_column,
};
use super::status_menu::{MenuItem, MenuPlace, status_menu};
use super::{
    ROW_MUTED_ALPHA, SECTION_ICON_OPACITY, SectionSpec, col, fmt_i18n, render_section, row_flex,
};
use crate::model::{
    ActionHandler, ComposerAction, ComposerState, ControlConfirm, ControlKind, StatusAction,
    StatusMenu, StatusMenuKind, on_click_action,
};

/// Height of the red line that reports a failed action.
pub(crate) const CONTROL_ERROR_H_PX: f32 = 28.0;
/// Buttons in the section headers and beside the goal text (`size-6`).
const HEADER_BTN_PX: f32 = 24.0;
/// Line of supporting text (`text-[0.7rem]` at `1.5`).
const NOTE_LINE_PX: f32 = 16.8;
/// The criteria header (`text-[0.68rem]`).
const CRITERIA_HEAD_PX: f32 = 10.88;
const HOUR_SECS: f64 = 3_600.0;
/// Section bodies are as tall as their text; the tray scrolls.
const BODY_MAX_H_PX: f32 = 100_000.0;

/// What the sections need to know besides the snapshot.
struct Ctx<'a> {
    state: &'a ComposerState,
    /// Buttons are drawn disabled while an action is unanswered or the chat is not live.
    disabled: bool,
    now: f64,
    theme: &'a Theme,
    handler: &'a ActionHandler,
}

fn status(action: StatusAction) -> ComposerAction {
    ComposerAction::Status(action)
}

fn run(wire: &'static str) -> ComposerAction {
    ComposerAction::run_session_control(wire)
}

fn fmt1(key: &str, name: &str, value: impl ToString) -> String {
    fmt_i18n(key, &[(&format!("{{{name}}}"), &value.to_string())])
}

/// The error the tray reports, unless the user closed it.
pub(crate) fn visible_error(state: &ComposerState) -> Option<String> {
    let control = &state.status_stack.control;
    let error = control.visible_error(state.busy)?;
    if state.status_ui.dismissed_error.as_deref() == Some(error) || !state.subagents.has_runtime {
        return None;
    }
    Some(
        if error == CONTINUATION_FAILED || error == CONTINUATION_BUSY {
            error.to_owned()
        } else if control.error_from_action {
            templates::control_action_failed(error)
        } else {
            templates::control_unavailable(error)
        },
    )
}

/// `HH:MM:SS`, with days in front when there are any (`formatCountdown`).
pub(crate) fn countdown(until: f64, now: f64) -> String {
    let left = (until - now).ceil().max(0.0) as u64;
    let (days, hours) = (left / 86_400, left % 86_400 / 3_600);
    let clock = format!("{hours:02}:{:02}:{:02}", left % 3_600 / 60, left % 60);
    if days > 0 {
        format!("{days}d {clock}")
    } else {
        clock
    }
}

/// "every 5m" in the largest whole unit; `prefix` picks the loop or heartbeat wording.
fn interval_label(prefix: &str, seconds: u64) -> String {
    let (unit, name, amount) = match seconds {
        n if n % 3_600 == 0 => ("Hours", "hours", n / 3_600),
        n if n % 60 == 0 => ("Minutes", "minutes", n / 60),
        n => ("Seconds", "seconds", n),
    };
    let key = format!("statusStack.control.{prefix}Every{unit}");
    fmt1(&key, name, amount)
}

/// "next 00:04:12", or that the due run waits for the chat to be idle.
fn next_label(key: &str, until: f64, now: f64) -> String {
    if until <= now {
        s::STATUS_STACK_CONTROL_DUE_WAITING_FOR_IDLE.to_owned()
    } else {
        fmt1(key, "time", countdown(until, now))
    }
}

/// The goal header: state, turns and, once it has gone stale, for how long.
pub(crate) fn goal_header(goal: &SessionControlGoal, idle: Option<f64>) -> String {
    use GoalDisplayState as D;
    let state = goal.display_state();
    let name = match state {
        D::Active => s::STATUS_STACK_GOAL_ACTIVE,
        D::Blocked => s::STATUS_STACK_GOAL_BLOCKED,
        D::Done => s::STATUS_STACK_GOAL_DONE,
        D::NeedsYou => s::STATUS_STACK_GOAL_NEEDS_YOU,
        D::Paused => s::STATUS_STACK_GOAL_PAUSED,
        D::Waiting => s::STATUS_STACK_GOAL_WAITING,
    };
    let mut parts = vec![name.to_owned()];
    if state == D::Done {
        let turns = usize::try_from(goal.turns_used).unwrap_or(usize::MAX);
        parts.extend(format_plural("statusStack.control.goalDoneTurns", turns));
    } else {
        parts.extend(super::goal_turn_label(goal.turns_used, goal.max_turns));
    }
    if state != D::Done
        && let Some(idle) = idle.filter(|_| goal.dismissable(idle))
    {
        let hours = (idle / HOUR_SECS) as u64;
        parts.push(if hours >= 24 {
            fmt1("statusStack.control.goalIdleDays", "days", hours / 24)
        } else {
            fmt1("statusStack.control.goalIdleHours", "hours", hours)
        });
    }
    parts.join(" · ")
}

/// The loop header: state, runs and the countdown to the next one.
pub(crate) fn loop_header(l: &SessionControlLoop, now: f64) -> String {
    let mut parts = vec![match l.status.as_str() {
        _ if l.deferred_by_goal => s::STATUS_STACK_CONTROL_LOOP_DEFERRED.to_owned(),
        "paused" => s::STATUS_STACK_CONTROL_LOOP_PAUSED.to_owned(),
        "done" => s::STATUS_STACK_CONTROL_LOOP_FINISHED.to_owned(),
        _ => s::STATUS_STACK_CONTROL_LOOP_ACTIVE.to_owned(),
    }];
    if l.awaiting_response && l.status == "active" && !l.deferred_by_goal {
        parts.push(s::STATUS_STACK_CONTROL_LOOP_AWAITING_RESPONSE.to_owned());
    }
    parts.extend(super::loop_run_label(l.ticks_fired, l.times).or_else(|| {
        let runs = usize::try_from(l.ticks_fired).unwrap_or(usize::MAX);
        format_plural("statusStack.control.loopRuns", runs)
    }));
    if let Some(at) = l.counting_down_to() {
        parts.push(next_label("statusStack.control.loopNext", at, now));
    }
    parts.join(" · ")
}

/// The heartbeat header: state, interval and the countdown to the next beat.
pub(crate) fn heartbeat_header(h: &SessionControlHeartbeat, now: f64) -> String {
    let state = if h.status == "paused" {
        s::STATUS_STACK_CONTROL_HEARTBEAT_PAUSED
    } else {
        s::STATUS_STACK_CONTROL_HEARTBEAT_ACTIVE
    };
    let every = interval_label("heartbeat", h.interval_seconds);
    let mut parts = vec![state.to_owned(), every];
    if let Some(at) = h.counting_down_to() {
        parts.push(next_label("statusStack.control.heartbeatNext", at, now));
    }
    parts.join(" · ")
}

/// One button of a header, which is also a line of its right-click menu.
struct Step {
    icon: Icon,
    label: String,
    action: ComposerAction,
    /// Turns a fresh round adds, shown beside the icon.
    extra_turns: Option<u64>,
}

fn goal_steps(goal: &SessionControlGoal) -> Vec<Step> {
    use GoalDisplayState as D;
    let step = |icon, label: &str, action| Step {
        icon,
        label: label.to_owned(),
        action,
        extra_turns: None,
    };
    let mut steps = Vec::new();
    if goal.status != "done" {
        let edit = status(StatusAction::EditGoal);
        steps.push(step(Icon::Pencil, s::STATUS_STACK_CONTROL_EDIT_GOAL, edit));
    }
    let state = goal.display_state();
    if state == D::Waiting {
        let now = s::STATUS_STACK_CONTROL_RESUME_NOW;
        steps.push(step(Icon::Play, now, run("goal.unwait")));
    }
    match state {
        D::Active | D::Waiting => {
            let pause = s::STATUS_STACK_CONTROL_PAUSE_GOAL;
            steps.push(step(Icon::Pause, pause, run("goal.pause")));
        }
        D::Paused | D::Blocked | D::NeedsYou if goal.budget_spent() => {
            let more = fmt1("statusStack.control.continueGoal", "turns", goal.max_turns);
            steps.push(Step {
                extra_turns: Some(goal.max_turns),
                ..step(Icon::Play, &more, run("goal.resume"))
            });
        }
        D::Paused | D::Blocked | D::NeedsYou => {
            let resume = s::STATUS_STACK_CONTROL_RESUME_GOAL;
            steps.push(step(Icon::Play, resume, run("goal.resume")));
        }
        D::Done => {}
    }
    steps
}

impl Ctx<'_> {
    fn enabled(&self, action: ComposerAction) -> Option<ComposerAction> {
        (!self.disabled).then_some(action)
    }

    fn item(&self, icon: Icon, label: &str, action: ComposerAction) -> MenuItem {
        MenuItem::Action {
            icon: Some(icon),
            label: label.to_owned(),
            action,
            destructive: false,
            enabled: !self.disabled,
        }
    }

    fn destructive(&self, icon: Icon, label: &str, action: ComposerAction) -> MenuItem {
        MenuItem::Action {
            icon: Some(icon),
            label: label.to_owned(),
            action,
            destructive: true,
            enabled: !self.disabled,
        }
    }

    /// The right-click menu of `kind`, when it is open at the pointer.
    fn menu_at_pointer(&self, kind: ControlKind, items: Vec<MenuItem>) -> Option<AnyElement> {
        let open = self.state.status_ui.menu?;
        let at = open.at?;
        (open.kind == StatusMenuKind::Control(kind))
            .then(|| status_menu(items, MenuPlace::At(at), self.theme, self.handler))
    }

    /// The three-dot button of a loop or heartbeat with its menu.
    fn more_button(
        &self,
        kind: ControlKind,
        (id, tip): (&'static str, &'static str),
        items: Vec<MenuItem>,
    ) -> AnyElement {
        let kind = StatusMenuKind::Control(kind);
        let open = status(StatusAction::OpenMenu(StatusMenu { kind, at: None }));
        let button = ActionButton {
            id: SharedString::new_static(id),
            icon: Icon::MoreHorizontal,
            tip: SharedString::new_static(tip),
            selector: id,
            action: self.enabled(open.clone()),
            label: None,
            size: HEADER_BTN_PX,
            destructive: false,
        };
        let menu = self.state.status_ui.menu;
        let menu = menu.filter(|m| m.kind == kind && m.at.is_none());
        let (handler, enabled) = (self.handler.clone(), !self.disabled);
        div()
            .flex_none()
            .relative()
            .on_key_down(move |event: &KeyDownEvent, window, cx| {
                let key = &event.keystroke;
                if enabled && key.key == "f10" && key.modifiers.shift {
                    cx.stop_propagation();
                    handler(open.clone(), window, cx);
                }
            })
            .child(self.bar(id, vec![action_button(button, self.theme, self.handler)]))
            .children(
                menu.map(|_| status_menu(items, MenuPlace::BelowButton, self.theme, self.handler)),
            )
            .into_any_element()
    }

    fn bar(&self, id: &'static str, buttons: Vec<BarButton>) -> AnyElement {
        let id = SharedString::from(format!("{id}-bar"));
        let bar = button_bar(id, buttons, None, self.theme);
        bar.gap(px(0.0)).into_any_element()
    }

    /// Wraps a section so a right-click anywhere on it opens its menu.
    fn section(&self, kind: ControlKind, spec: SectionSpec, items: Vec<MenuItem>) -> Div {
        let handler = self.handler.clone();
        let menu = self.menu_at_pointer(kind, items);
        let kind = StatusMenuKind::Control(kind);
        div()
            .relative()
            .flex_none()
            .w_full()
            .min_w_0()
            .on_mouse_down(MouseButton::Right, move |event, window, cx| {
                cx.stop_propagation();
                let at = Some(event.position);
                let open = StatusAction::OpenMenu(StatusMenu { kind, at });
                handler(status(open), window, cx);
            })
            .child(render_section(spec, self.theme, self.handler))
            .children(menu)
    }

    fn note(&self, id: &'static str, glyph: Option<Icon>, text: String) -> AnyElement {
        let muted = self.theme.text_muted();
        let mut row = Row::new(id);
        if let Some(glyph) = glyph {
            row = row.leading(glyph_el(glyph, muted.opacity(SECTION_ICON_OPACITY)));
        }
        let text_style = RowText {
            size: ROW_NOTE_PX,
            color: muted.opacity(super::ROW_SPINNER_ALPHA),
        };
        let text = text_column(text_style)
            .line_height(px(NOTE_LINE_PX))
            .child(text);
        let row = row.build(text, self.theme);
        row.py(px(2.0)).into_any_element()
    }

    /// Supporting rows end a section 2px further down than other rows do.
    fn end(mut rows: Vec<AnyElement>) -> Vec<AnyElement> {
        rows.push(div().flex_none().h(px(2.0)).into_any_element());
        rows
    }

    /// The first row of a section: its full text, not cut off.
    fn headline(&self, id: &'static str, glyph: Icon, text: &str, copy: bool) -> AnyElement {
        let muted = self.theme.text_muted().opacity(SECTION_ICON_OPACITY);
        let mut row = Row::new(id).leading(glyph_el(glyph, muted));
        if copy {
            row = row.actions(vec![self.copy_button("goal-copy", copy_goal(), text)], true);
        }
        let body = text_column(RowText::normal(self.theme)).child(text.to_owned());
        row.build(body, self.theme).pb(px(2.0)).into_any_element()
    }

    fn copy_button(&self, id: &str, tip: String, text: &str) -> BarButton {
        let copied = self.state.status_ui.copied.as_deref() == Some(text);
        let button = ActionButton {
            id: SharedString::from(id.to_owned()),
            icon: if copied { Icon::Check } else { Icon::Copy },
            tip: if copied {
                SharedString::new_static(s::COMMON_COPIED)
            } else {
                tip.into()
            },
            selector: "status-copy",
            action: Some(status(StatusAction::Copy(text.to_owned()))),
            label: None,
            size: HEADER_BTN_PX,
            destructive: false,
        };
        action_button(button, self.theme, self.handler)
    }

    fn goal(&self, goal: &SessionControlGoal) -> Div {
        use GoalDisplayState as D;
        let theme = self.theme;
        // Data that may be out of date never counts as stale: Dismiss skips the confirm.
        let busy = self.state.busy
            || !self.state.subagents.has_runtime
            || self.state.status_stack.control.error.is_some();
        let idle = goal.idle_secs(busy, self.now);
        let dismissable = goal.dismissable(idle);
        let tint = match goal.display_state() {
            _ if dismissable => theme.text_muted().opacity(SECTION_ICON_OPACITY),
            D::Active => theme.status_success(),
            D::Blocked => theme.status_danger(),
            D::Done => theme.text_muted().opacity(SECTION_ICON_OPACITY),
            D::NeedsYou | D::Paused | D::Waiting => theme.status_warning(),
        };
        let steps = goal_steps(goal);
        let mut buttons: Vec<BarButton> = steps
            .iter()
            .enumerate()
            .map(|(ix, step)| {
                let button = ActionButton {
                    id: SharedString::from(format!("goal-step-{ix}")),
                    icon: step.icon,
                    tip: SharedString::from(step.label.clone()),
                    selector: "goal-step",
                    action: self.enabled(step.action.clone()),
                    label: step.extra_turns.map(|turns| format!("+{turns}")),
                    size: HEADER_BTN_PX,
                    destructive: false,
                };
                action_button(button, theme, self.handler)
            })
            .collect();
        let clear = status(StatusAction::Confirm(ControlConfirm::ClearGoal));
        let (tip, glyph, stop, selector) = if dismissable {
            let tip = s::STATUS_STACK_CONTROL_DISMISS_GOAL;
            (tip, Icon::Close, run("goal.clear"), "goal-dismiss")
        } else {
            let tip = s::STATUS_STACK_CONTROL_STOP_GOAL;
            (tip, Icon::Stop, clear, "goal-stop")
        };
        buttons.push(action_button(
            ActionButton {
                id: SharedString::new_static(selector),
                icon: glyph,
                tip: SharedString::new_static(tip),
                selector,
                action: self.enabled(stop.clone()),
                label: None,
                size: HEADER_BTN_PX,
                destructive: true,
            },
            theme,
            self.handler,
        ));

        let (details, done) = (goal.has_details(), goal.status == "done");
        let mut items = Vec::new();
        if details {
            let show = status(StatusAction::ShowGoalDetails);
            items.push(self.item(Icon::Eye, s::STATUS_STACK_CONTROL_VIEW_DETAILS, show));
        }
        if !done {
            let add = status(StatusAction::AddCriterion);
            items.push(self.item(Icon::Plus, s::STATUS_STACK_CONTROL_ADD_CRITERION, add));
        }
        if !items.is_empty() {
            items.push(MenuItem::Separator);
        }
        items.extend(
            steps
                .into_iter()
                .map(|step| self.item(step.icon, &step.label, step.action)),
        );
        items.push(if dismissable {
            self.item(Icon::Close, tip, stop)
        } else {
            self.destructive(Icon::Trash, s::STATUS_STACK_CONTROL_CLEAR_GOAL, stop)
        });

        let spec = SectionSpec {
            id: "status-ctl-goal",
            body_id: "status-ctl-goal-body",
            glyph: Icon::Target,
            glyph_color: Some(tint),
            label: goal_header(goal, idle),
            collapsed_indicator: None,
            accessory: Some(self.bar("goal", buttons)),
            toggle_action: status(StatusAction::Toggle(ControlKind::Goal)),
            body_max_h: BODY_MAX_H_PX,
            scroll_body: true,
            rows: self.state.status_ui.goal_open.then(|| self.goal_body(goal)),
        };
        self.section(ControlKind::Goal, spec, items)
    }

    fn goal_body(&self, goal: &SessionControlGoal) -> Vec<AnyElement> {
        let theme = self.theme;
        let mut rows = vec![self.headline("goal-title", Icon::Flag, &goal.title, true)];
        if let Some(wait) = &goal.wait_barrier {
            let title = s::STATUS_STACK_CONTROL_WAIT_BARRIER_TITLE;
            rows.push(self.note("goal-wait", None, joined(title, &wait.reason)));
        } else if let Some(reason) = goal.paused_reason.as_ref().or(goal.last_reason.as_ref()) {
            rows.push(self.note("goal-reason", None, reason.clone()));
        }
        if goal.has_details() {
            let muted = theme.text_muted();
            let style = LinkStyle::new(ROW_NOTE_PX, 0.0, Theme::weight_medium(), theme);
            let view = text_button(
                "goal-view-details",
                s::STATUS_STACK_CONTROL_VIEW_DETAILS,
                style,
                Some(status(StatusAction::ShowGoalDetails)),
                theme,
                self.handler,
            );
            let row = Row::new("goal-details")
                .leading(glyph_el(Icon::Eye, muted.opacity(SECTION_ICON_OPACITY)));
            let body = text_column(RowText::tinted(muted));
            let body = body.flex().h(px(NOTE_LINE_PX)).child(view);
            rows.push(row.build(body, theme).py(px(2.0)).into_any_element());
        }
        rows.push(self.criteria(goal).into_any_element());
        rows
    }

    fn criteria(&self, goal: &SessionControlGoal) -> Div {
        let theme = self.theme;
        let muted = theme.text_muted();
        let style = LinkStyle::new(CRITERIA_HEAD_PX, 4.0, Theme::weight_regular(), theme);
        let mut links = vec![BarButton::Off(text_button(
            "goal-add-criterion",
            s::STATUS_STACK_CONTROL_ADD_CRITERION,
            style,
            self.enabled(status(StatusAction::AddCriterion)),
            theme,
            self.handler,
        ))];
        if !goal.subgoals.is_empty() {
            let clear = status(StatusAction::Confirm(ControlConfirm::ClearCriteria));
            links.push(BarButton::Off(text_button(
                "goal-clear-criteria",
                s::STATUS_STACK_CONTROL_CLEAR_CRITERIA,
                LinkStyle {
                    ink: muted.opacity(0.6),
                    hover_ink: theme.text_danger(),
                    ..style
                },
                self.enabled(clear),
                theme,
                self.handler,
            )));
        }
        let head_text = RowText {
            size: CRITERIA_HEAD_PX,
            color: muted.opacity(ROW_MUTED_ALPHA),
        };
        let count = goal.subgoals.len();
        let head = text_column(head_text)
            .font_weight(Theme::weight_medium())
            .child(fmt1("statusStack.control.criteriaHeader", "count", count));
        let glyph = glyph_el(Icon::CheckboxOn, muted.opacity(SECTION_ICON_OPACITY));
        let mut row = Row::new("goal-criteria")
            .leading(glyph)
            .actions(links, true);
        row.tall_actions = true;
        let head = row.build(head, theme);
        let rows = goal.subgoals.iter().enumerate().map(|(ix, text)| {
            let number = ix + 1;
            let remove = ControlConfirm::RemoveCriterion(number);
            let remove = ActionButton {
                id: SharedString::from(format!("goal-criterion-remove-{number}")),
                icon: Icon::Close,
                tip: fmt1("statusStack.control.removeCriterion", "index", number).into(),
                selector: "goal-criterion-remove",
                action: self.enabled(status(StatusAction::Confirm(remove))),
                label: None,
                size: HEADER_BTN_PX,
                destructive: true,
            };
            let copy_id = format!("goal-criterion-copy-{number}");
            let copy_tip = fmt1("statusStack.control.copyCriterion", "index", number);
            let buttons = vec![
                self.copy_button(&copy_id, copy_tip, text),
                action_button(remove, theme, self.handler),
            ];
            let mut row = Row::new(format!("goal-criterion-{number}"))
                .leading(pending_ring(theme))
                .actions(buttons, false);
            row.depth = 1;
            row.tall_actions = true;
            let ink = RowText {
                size: super::fs::PORTAL_TYPE_CAPTION_SIZE,
                color: theme.text_primary().opacity(0.85),
            };
            row.build(text_column(ink).child(text.clone()), theme)
        });
        col()
            .mt(px(6.0))
            // Takes back the section's end padding, which only plain last rows have.
            .mb(px(-super::SECTION_BODY_PB_PX))
            .pt(px(6.0))
            .border_t_1()
            .border_color(theme.border_hairline())
            .child(head)
            .children(rows)
    }

    fn loop_section(&self, l: &SessionControlLoop) -> Div {
        let theme = self.theme;
        let tint = match l.status.as_str() {
            "done" => theme.text_muted().opacity(SECTION_ICON_OPACITY),
            "paused" => theme.status_warning(),
            _ if l.deferred_by_goal => theme.status_warning(),
            _ => theme.status_success(),
        };
        let mut items = Vec::new();
        match l.status.as_str() {
            "active" => {
                let label = s::STATUS_STACK_CONTROL_PAUSE_LOOP;
                items.push(self.item(Icon::Pause, label, run("loop.pause")));
            }
            "paused" => {
                let label = s::STATUS_STACK_CONTROL_RESUME_LOOP;
                items.push(self.item(Icon::Play, label, run("loop.resume")));
            }
            _ => {}
        }
        if l.status == "done" {
            let label = s::STATUS_STACK_CONTROL_DISMISS_LOOP;
            items.push(self.item(Icon::Close, label, run("loop.stop")));
        } else {
            let stop = status(StatusAction::Confirm(ControlConfirm::StopLoop));
            let label = s::STATUS_STACK_CONTROL_STOP_LOOP;
            items.push(MenuItem::Separator);
            items.push(self.destructive(Icon::Stop, label, stop));
        }
        let button = ("status-ctl-loop-more", s::STATUS_STACK_CONTROL_LOOP_ACTIONS);
        let spec = SectionSpec {
            id: "status-ctl-loop",
            body_id: "status-ctl-loop-body",
            glyph: Icon::UpdatesSync,
            glyph_color: Some(tint),
            label: loop_header(l, self.now),
            collapsed_indicator: None,
            accessory: Some(self.more_button(ControlKind::Loop, button, items.clone())),
            toggle_action: status(StatusAction::Toggle(ControlKind::Loop)),
            body_max_h: BODY_MAX_H_PX,
            scroll_body: true,
            rows: self.state.status_ui.loop_open.then(|| self.loop_body(l)),
        };
        self.section(ControlKind::Loop, spec, items)
    }

    fn loop_body(&self, l: &SessionControlLoop) -> Vec<AnyElement> {
        let cadence = if l.mode == "self_paced" {
            s::STATUS_STACK_CONTROL_LOOP_SELF_PACED.to_owned()
        } else {
            interval_label("loop", l.interval_seconds)
        };
        let cadence = joined(s::STATUS_STACK_CONTROL_LOOP_CADENCE_LABEL, &cadence);
        let mut rows = vec![
            self.headline("loop-prompt", Icon::Chats, &l.prompt, false),
            self.note("loop-cadence", Some(Icon::Clock), cadence),
        ];
        if !l.until.is_empty() {
            let until = joined(s::STATUS_STACK_CONTROL_LOOP_UNTIL_LABEL, &l.until);
            rows.push(self.note("loop-until", Some(Icon::Flag), until));
        }
        let deferred = l
            .deferred_by_goal
            .then_some(s::STATUS_STACK_CONTROL_LOOP_DEFERRED_NOTICE);
        let awaiting = l
            .awaiting_response
            .then_some(s::STATUS_STACK_CONTROL_LOOP_AWAITING_RESPONSE);
        let notes = [
            ("loop-deferred", deferred),
            ("loop-awaiting", awaiting),
            ("loop-paused", l.paused_reason.as_deref()),
            ("loop-stopped", l.last_stop_reason.as_deref()),
        ];
        rows.extend(
            notes
                .into_iter()
                .filter_map(|(id, text)| Some(self.note(id, None, text?.to_owned()))),
        );
        Self::end(rows)
    }

    fn heartbeat(&self, h: &SessionControlHeartbeat) -> Div {
        let theme = self.theme;
        let due = h.counting_down_to().is_some_and(|at| at <= self.now);
        let tint: Hsla = if h.status == "paused" {
            theme.status_danger()
        } else if due {
            theme.status_warning()
        } else {
            theme.status_success()
        };
        let mut items = Vec::new();
        if h.status == "paused" {
            let label = s::STATUS_STACK_CONTROL_RESUME_HEARTBEAT;
            items.push(self.item(Icon::Play, label, run("heartbeat.resume")));
        } else {
            let label = s::STATUS_STACK_CONTROL_PAUSE_HEARTBEAT;
            items.push(self.item(Icon::Pause, label, run("heartbeat.pause")));
        }
        items.push(MenuItem::Separator);
        let clear = status(StatusAction::Confirm(ControlConfirm::ClearHeartbeat));
        let label = s::STATUS_STACK_CONTROL_CLEAR_HEARTBEAT;
        items.push(self.destructive(Icon::Trash, label, clear));
        let fired = usize::try_from(h.fire_count).unwrap_or(usize::MAX);
        let rows = self.state.status_ui.heartbeat_open.then(|| {
            let count = format_plural("statusStack.control.heartbeatFiredCount", fired);
            Self::end(vec![
                self.headline("heartbeat-prompt", Icon::Bell, &h.prompt, false),
                self.note(
                    "heartbeat-fired",
                    Some(Icon::Clock),
                    count.unwrap_or_default(),
                ),
            ])
        });
        let tip = s::STATUS_STACK_CONTROL_HEARTBEAT_ACTIONS;
        let button = ("status-ctl-heartbeat-more", tip);
        let spec = SectionSpec {
            id: "status-ctl-heartbeat",
            body_id: "status-ctl-heartbeat-body",
            glyph: Icon::Activity,
            glyph_color: Some(tint),
            label: heartbeat_header(h, self.now),
            collapsed_indicator: None,
            accessory: Some(self.more_button(ControlKind::Heartbeat, button, items.clone())),
            toggle_action: status(StatusAction::Toggle(ControlKind::Heartbeat)),
            body_max_h: BODY_MAX_H_PX,
            scroll_body: true,
            rows,
        };
        self.section(ControlKind::Heartbeat, spec, items)
    }
}

fn copy_goal() -> String {
    s::STATUS_STACK_CONTROL_COPY_GOAL.to_owned()
}

/// `label: value`, or the label alone.
fn joined(label: &str, value: &str) -> String {
    if value.is_empty() {
        label.to_owned()
    } else {
        format!("{label}: {value}")
    }
}

fn error_line(text: String, theme: &Theme, handler: &ActionHandler) -> Div {
    let ink = theme.text_danger();
    let close = row_flex()
        .id("control-error-close")
        .flex_none()
        .justify_center()
        .size(px(HEADER_BTN_PX))
        .cursor_pointer()
        .on_click(on_click_action(
            handler,
            status(StatusAction::DismissControlError),
        ))
        .child(icon(Icon::Close, ROW_ICON_PX, ink));
    row_flex()
        .flex_none()
        .w_full()
        .min_w_0()
        .h(px(CONTROL_ERROR_H_PX))
        .gap(px(6.0))
        .pl(px(12.0))
        .pr(px(4.0))
        .bg(theme.badge_error_fill())
        .text_size(px(super::fs::PORTAL_TYPE_CAPTION_SIZE))
        .text_color(ink)
        .debug_selector(|| "control-error".to_owned())
        .child(icon(Icon::Error, ROW_ICON_PX, ink))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .child(wings_ui::one_line(text)),
        )
        .child(close)
}

/// The goal, loop and heartbeat sections in Desktop's order, below any error.
pub(super) fn render(state: &ComposerState, theme: &Theme, handler: &ActionHandler) -> Vec<Div> {
    let mut out: Vec<Div> = visible_error(state)
        .map(|error| error_line(error, theme, handler))
        .into_iter()
        .collect();
    let Some(snapshot) = &state.status_stack.control.snapshot else {
        return out;
    };
    let live = state.subagents.has_runtime;
    let ctx = Ctx {
        state,
        disabled: !live || state.status_stack.control.pending_action.is_some(),
        now: state.status_ui.now(),
        theme,
        handler,
    };
    out.extend(snapshot.goal.as_ref().map(|g| ctx.goal(g)));
    out.extend(snapshot.loop_ctl.as_ref().map(|l| ctx.loop_section(l)));
    out.extend(snapshot.heartbeat.as_ref().map(|h| ctx.heartbeat(h)));
    out
}

#[cfg(test)]
#[path = "status_stack_controls_tests.rs"]
mod tests;
