//! Inline approval card, matching `approval.tsx` with the Portal rules of `thread/redesign.css`
//! (measured on main `fefaa46`). A command can be run, allowed for longer from a menu or rejected;
//! a scheduled job is allowed or denied the same way; a sandbox's folder or site can be allowed, always allowed or denied with a reason.
use std::rc::Rc;
use wings_ui::scale::px;
use wings_ui::tooltip::{TipKind, TooltipTimingExt as _};

use gpui::{
    Anchor, AnyElement, App, Deferred, Div, ElementId, FontWeight, Hsla, InteractiveElement,
    IntoElement, MouseButton, ParentElement, SharedString, Stateful, StatefulInteractiveElement,
    Styled, Window, anchored, div, point, prelude::FluentBuilder, relative,
};
use wings_i18n::generated::strings as s;
use wings_icons::generated::Icon;
use wings_protocol::core::ApprovalKind;
use wings_protocol::tool_title::{summarize_shell_command, tool_arg_text};
use wings_tokens::generated::colors::CONVERSATION_SCAFFOLD_TEXT;
use wings_tokens::generated::{font_size, radius};
use wings_ui::Theme;
use wings_ui::icon::{icon, spinner};
use wings_ui::menu::{deferred_attached_menu, menu_row_base, menu_surface};
use wings_ui::reveal::{RevealBar, RevealButton};
use wings_ui::theme::FONT_MONO;
use wings_ui::z_order::{POPOVER, POPOVER_BACKDROP, deferred_layer};

use crate::approval_facts_view::{
    FACT_LINE_PX, ROW_INSET_PX, render_effect, render_target, render_where, render_why,
};
use crate::approval_jobs::render_jobs;
use crate::approval_state::{
    ApprovalCardModel, ApprovalChoice, ApprovalMenu, ApprovalUi, ApprovalUiAction as Ua,
};
use crate::message_actions::action_tooltip_view;
use crate::model::{
    ActionHandler, MessageRole, ToolCallItem, ToolCallStatus, TranscriptAction, TranscriptMessage,
    on_click_action,
};
use crate::scrollbar::render_overlay_scrollbar;
use crate::selection_text::selectable_inert;

/// Card button height (`height: 2.25rem`).
pub(crate) const ACTION_HEIGHT_PX: f32 = 36.0;
/// Card button side padding (`padding-inline: 0.75rem`).
const ACTION_PAD_PX: f32 = 12.0;
/// Tallest command box before it scrolls (`max-h-40`).
pub(crate) const COMMAND_MAX_HEIGHT_PX: f32 = 160.0;
/// Measured on main: the command's 12px text sits on a 19.5px line.
const COMMAND_LINE_PX: f32 = 19.5;
/// How far a waiting card peeks out behind the front one (`GAP`, `card-stack.tsx`).
const STACK_PEEK_PX: f32 = 7.0;
/// Clearance above the card for the stack's edge.
const STACK_TOP_PX: f32 = 8.0;

pub(crate) fn eid(tag: &str, id: &str) -> ElementId {
    ElementId::Name(SharedString::from(format!("approval-{tag}-{id}")))
}

/// Renders an approval card with nothing open.
pub fn render_approval_card(
    model: &ApprovalCardModel,
    theme: &Theme,
    on_action: impl Fn(TranscriptAction, &mut Window, &mut App) + 'static,
) -> Div {
    let handler: ActionHandler = Rc::new(on_action);
    render_approval_stack(model, &ApprovalUi::default(), None, theme, &handler)
}

/// Fill, hover, pressed, ink and rim of a card button.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Look {
    Primary,
    Secondary,
    /// Boxless text that underlines on hover (`variant="text"`).
    Text,
}

fn action_button(
    id: ElementId,
    label: &'static str,
    look: Look,
    enabled: bool,
    busy: bool,
    t: &Theme,
) -> Stateful<Div> {
    let clear = t.transparent();
    let (bg, hover, pressed, ink): (Hsla, Hsla, Hsla, Hsla) = match look {
        Look::Primary => (
            t.primary(),
            t.brand_hover(),
            t.brand_pressed(),
            t.text_on_primary(),
        ),
        Look::Secondary => (
            t.control(),
            t.control_hover(),
            t.control_pressed(),
            t.text_primary(),
        ),
        Look::Text => (clear, clear, clear, t.text_tertiary()),
    };
    // The rim is an inset shadow on main, so it takes no room from the padding.
    let rim = f32::from(u8::from(look == Look::Secondary));
    let lit = t.text_primary();
    div()
        .id(id)
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .gap(px(6.0))
        .h(px(ACTION_HEIGHT_PX))
        .px(px(ACTION_PAD_PX - rim))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .bg(bg)
        .text_color(ink)
        .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
        .line_height(px(16.0))
        .font_weight(Theme::weight_medium())
        .whitespace_nowrap()
        .when(look == Look::Secondary, |el| {
            el.border_1().border_color(t.border_control())
        })
        .when(enabled, |el| {
            el.cursor_pointer()
                .hover(move |st| {
                    if look == Look::Text {
                        st.text_color(lit).underline()
                    } else {
                        st.bg(hover)
                    }
                })
                .active(move |st| st.bg(pressed))
        })
        .when(!enabled, |el| el.opacity(t.opacity_disabled()))
        .map(|el| {
            if busy {
                el.child(spinner(12.0, ink))
            } else {
                el.children((!label.is_empty()).then_some(label))
            }
        })
}

/// Runs `action` when `face` is clicked or, once Tab has reached it, when Enter or Space is
/// pressed. Without an action the button is only drawn.
pub(crate) fn reachable(
    id: ElementId,
    label: &'static str,
    face: Stateful<Div>,
    action: Option<TranscriptAction>,
    t: &Theme,
    h: &ActionHandler,
) -> AnyElement {
    reachable_with_tip(id, label, None, face, action, t, h)
}

fn reachable_with_tip(
    id: ElementId,
    label: &'static str,
    tip: Option<&'static str>,
    face: Stateful<Div>,
    action: Option<TranscriptAction>,
    t: &Theme,
    h: &ActionHandler,
) -> AnyElement {
    let Some(action) = action else {
        return face.into_any_element();
    };
    let (bar, group) = ((id.clone(), "bar"), SharedString::from(id.to_string()));
    let face = face.on_click(on_click_action(h, action.clone()));
    let button = RevealButton::host(id, label, face, on_click_action(h, action));
    RevealBar::new(bar, group, div().flex_none().flex(), t)
        .always_shown()
        .button(match tip {
            Some(tip) => button.tooltip(tip),
            None => button,
        })
        .into_any_element()
}

fn enter_key() -> Div {
    div().opacity(0.6).child("↵")
}

fn answer(m: &ApprovalCardModel, choice: ApprovalChoice) -> TranscriptAction {
    let id = m.id.clone();
    match choice {
        ApprovalChoice::Once => TranscriptAction::Approve(id),
        ApprovalChoice::Session => TranscriptAction::ApproveSession(id),
        // A permanent allow is never one click away: the menu only asks.
        ApprovalChoice::Always => TranscriptAction::ApprovalUi(Ua::AskAlways(id)),
        ApprovalChoice::Deny => TranscriptAction::Deny(id),
    }
}

fn choice_label(kind: ApprovalKind, choice: ApprovalChoice) -> &'static str {
    if kind.is_schedule() {
        return match choice {
            ApprovalChoice::Once => s::ASSISTANT_APPROVAL_ALLOW,
            ApprovalChoice::Session => s::ASSISTANT_APPROVAL_SCHEDULE_ALLOW_SESSION,
            ApprovalChoice::Always => s::ASSISTANT_APPROVAL_SCHEDULE_ALWAYS_ALLOW_MENU,
            ApprovalChoice::Deny => s::ASSISTANT_APPROVAL_DENY,
        };
    }
    match choice {
        ApprovalChoice::Once => s::ASSISTANT_APPROVAL_RUN,
        ApprovalChoice::Session => s::ASSISTANT_APPROVAL_ALLOW_SESSION,
        ApprovalChoice::Always => s::ASSISTANT_APPROVAL_ALWAYS_ALLOW_MENU,
        ApprovalChoice::Deny => s::ASSISTANT_APPROVAL_REJECT,
    }
}

fn render_header(m: &ApprovalCardModel, t: &Theme) -> Div {
    let (glyph, title) = match m.facts.kind {
        ApprovalKind::Command if m.shows_description() => {
            (Icon::Terminal, s::ASSISTANT_APPROVAL_COMMAND_DETAILS)
        }
        ApprovalKind::Command => (Icon::Terminal, s::ASSISTANT_APPROVAL_COMMAND),
        ApprovalKind::Schedule if !m.facts.jobs.is_empty() => {
            (Icon::DateTime, s::ASSISTANT_APPROVAL_SCHEDULE_BATCH_TITLE)
        }
        ApprovalKind::Schedule => (Icon::DateTime, s::ASSISTANT_APPROVAL_SCHEDULE_TITLE),
        ApprovalKind::ScheduleEdit => (Icon::DateTime, s::ASSISTANT_APPROVAL_SCHEDULE_EDIT_TITLE),
        ApprovalKind::Folder => (Icon::Folder, s::ASSISTANT_APPROVAL_ACCESS_TITLE),
        ApprovalKind::Website => (Icon::Globe, s::ASSISTANT_APPROVAL_NETWORK_TITLE),
    };
    let count = (m.total > 1).then(|| {
        div()
            .flex_none()
            .ml_auto()
            .text_size(px(11.0))
            .text_color(t.text_tertiary())
            .child(format!("{} / {}", m.position, m.total))
    });
    div()
        .flex()
        .items_center()
        .w_full()
        .min_w_0()
        .gap(px(8.0))
        .px(px(ROW_INSET_PX))
        .pt(px(8.0))
        .line_height(px(16.0))
        .text_color(t.text_secondary())
        .child(icon(glyph, 14.0, t.text_secondary()).flex_none())
        .child(title)
        .children(count)
}

/// The whole command: long lines wrap, and past 160px it scrolls behind a visible scrollbar.
pub(crate) fn command_box(id: &str, text: &str, ui: &ApprovalUi, t: &Theme) -> Div {
    // The bar stays in sight: a cut-off command must never look like all of it.
    ui.scrollbar.set_revealed(true);
    let scroll = div()
        .id(eid("cmd", id))
        .w_full()
        .min_w_0()
        .max_h(px(COMMAND_MAX_HEIGHT_PX))
        .overflow_y_scroll()
        .restrict_scroll_to_axis()
        .track_scroll(&ui.scroll)
        .px(px(ROW_INSET_PX))
        .py(px(8.0))
        .font_family(FONT_MONO)
        .font_weight(FontWeight::NORMAL)
        .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
        .line_height(px(COMMAND_LINE_PX))
        .text_color(t.text_primary())
        .debug_selector(|| "approval-command".to_owned())
        .child(selectable_inert(text.to_owned()));
    div()
        .relative()
        .w_full()
        .min_w_0()
        .child(scroll)
        .child(render_overlay_scrollbar(&ui.scroll, &ui.scrollbar, t))
}

/// What a job does and when, in full.
fn job_text(text: &str) -> Div {
    div()
        .w_full()
        .min_w_0()
        .px(px(ROW_INSET_PX))
        .py(px(8.0))
        .line_height(px(COMMAND_LINE_PX))
        .debug_selector(|| "approval-job".to_owned())
        .child(selectable_inert(text.to_owned()))
}

fn actions_row() -> Div {
    div()
        .flex()
        .flex_wrap()
        .w_full()
        .min_w_0()
        .items_center()
        .justify_end()
        .gap(px(6.0))
        .px(px(8.0))
        .pt(px(4.0))
        .pb(px(8.0))
        .debug_selector(|| "approval-actions".to_owned())
}

fn render_menu(
    m: &ApprovalCardModel,
    menu: &ApprovalMenu,
    ui: &ApprovalUi,
    t: &Theme,
    h: &ActionHandler,
) -> [Deferred; 2] {
    let rows = m
        .menu_choices()
        .into_iter()
        .enumerate()
        .map(|(ix, choice)| {
            let danger = choice == ApprovalChoice::Deny;
            let hover = [t.floating_hover(), t.danger_hover()][usize::from(danger)];
            menu_row_base(t)
                .id(eid(&format!("menu-{}", choice.wire()), &m.id))
                .cursor_pointer()
                .when(danger, |el| el.text_color(t.text_danger()))
                .when(menu.selected == Some(ix), |el| el.bg(hover))
                .hover(move |st| st.bg(hover))
                .debug_selector(move || format!("approval-menu-{}", choice.wire()))
                .on_click(on_click_action(h, answer(m, choice)))
                .child(choice_label(m.facts.kind, choice))
        });
    let close = Rc::clone(h);
    let backdrop = div()
        .id(eid("menu-backdrop", &m.id))
        .occlude()
        .size_full()
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            cx.stop_propagation();
            close(TranscriptAction::ApprovalUi(Ua::CloseMenu), window, cx);
        });
    [
        deferred_layer(Backdrop(backdrop), POPOVER_BACKDROP),
        deferred_attached_menu(
            ui.trigger.get(),
            Anchor::BottomRight,
            Anchor::TopRight,
            Some(point(px(0.0), px(4.0))),
            menu_surface(t).children(rows),
            POPOVER,
        ),
    ]
}

/// Stretches its child over the whole window, wherever the card is.
#[derive(IntoElement)]
struct Backdrop(Stateful<Div>);

impl gpui::RenderOnce for Backdrop {
    fn render(self, window: &mut Window, _: &mut App) -> impl IntoElement {
        let size = window.viewport_size();
        anchored()
            .position(point(px(0.0), px(0.0)))
            .child(div().w(size.width).h(size.height).child(self.0))
    }
}

pub(crate) fn command_actions(
    m: &ApprovalCardModel,
    ui: &ApprovalUi,
    t: &Theme,
    h: &ActionHandler,
) -> Div {
    let kind = m.facts.kind;
    let (idle, sent) = (!m.waiting, ui.sent_for(&m.id));
    let ready = idle && m.can_allow();
    let (id, label) = (eid("deny", &m.id), choice_label(kind, ApprovalChoice::Deny));
    let busy = sent == Some(ApprovalChoice::Deny);
    let reject = action_button(id.clone(), label, Look::Text, idle, busy, t)
        .debug_selector(|| "approval-deny".to_owned());
    let deny = idle.then(|| answer(m, ApprovalChoice::Deny));
    let reject = reachable(id, label, reject, deny, t, h);
    let more = (!m.menu_choices().is_empty()).then(|| {
        let id = eid("more", &m.id);
        // For jobs only the arrow, as its menu is not about "always" alone.
        let (label, words) = if kind.is_schedule() {
            (s::ASSISTANT_APPROVAL_MORE_OPTIONS, "")
        } else {
            let label = s::ASSISTANT_APPROVAL_ALWAYS_ALLOW_MENU;
            (label, label)
        };
        let busy = matches!(sent, Some(ApprovalChoice::Session | ApprovalChoice::Always));
        let toggle = TranscriptAction::ApprovalUi(Ua::ToggleMenu(m.id.clone()));
        let trigger = action_button(id.clone(), words, Look::Secondary, ready, busy, t)
            .debug_selector(|| "approval-more".to_owned())
            .child(icon(Icon::ChevronDown, 12.0, t.text_primary()));
        let trigger = reachable(id, label, trigger, ready.then_some(toggle), t, h);
        let bounds = Rc::clone(&ui.trigger);
        let menu = ui.menu.as_ref().filter(|menu| menu.card == m.id && ready);
        div()
            .flex_none()
            .on_children_prepainted(move |children, _, _| {
                if let Some(trigger) = children.first() {
                    bounds.set(*trigger);
                }
            })
            .child(trigger)
            .children(
                menu.into_iter()
                    .flat_map(|menu| render_menu(m, menu, ui, t, h)),
            )
    });
    let run = m.offers(ApprovalChoice::Once).then(|| {
        let (id, label) = (eid("ok", &m.id), choice_label(kind, ApprovalChoice::Once));
        let busy = sent == Some(ApprovalChoice::Once);
        let face = action_button(id.clone(), label, Look::Primary, ready, busy, t)
            .debug_selector(|| "approval-run".to_owned())
            .child(enter_key());
        let once = ready.then(|| answer(m, ApprovalChoice::Once));
        reachable(id, label, face, once, t, h)
    });
    actions_row().child(reject).children(more).children(run)
}

fn deny_form(m: &ApprovalCardModel, ui: &ApprovalUi, t: &Theme, h: &ActionHandler) -> Div {
    let idle = !m.waiting;
    let field = div()
        .flex_1()
        .min_w_0()
        .flex()
        .items_center()
        .h(px(26.0))
        .px(px(8.0))
        .overflow_hidden()
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .border_1()
        .border_color(t.focus_ring())
        .line_height(px(16.0))
        .debug_selector(|| "approval-reason".to_owned())
        .children(ui.deny_input.clone());
    let ui_action = |action| idle.then_some(TranscriptAction::ApprovalUi(action));
    let (id, label) = (eid("deny-cancel", &m.id), s::COMMON_CANCEL);
    let cancel = action_button(id.clone(), label, Look::Text, idle, false, t)
        .debug_selector(|| "approval-deny-cancel".to_owned());
    let cancel = reachable(id, label, cancel, ui_action(Ua::CancelDeny), t, h);
    let (id, label) = (eid("deny-send", &m.id), s::ASSISTANT_APPROVAL_DENY);
    let busy = ui.sent_for(&m.id) == Some(ApprovalChoice::Deny);
    let send = action_button(id.clone(), label, Look::Primary, idle, busy, t)
        .debug_selector(|| "approval-deny-send".to_owned())
        .child(enter_key());
    let submit = ui_action(Ua::SubmitDeny(m.id.clone()));
    let send = reachable(id, label, send, submit, t, h);
    actions_row().child(field).child(cancel).child(send)
}

pub(crate) fn access_actions(
    m: &ApprovalCardModel,
    ui: &ApprovalUi,
    t: &Theme,
    h: &ActionHandler,
) -> Div {
    if ui.is_denying(&m.id) {
        return deny_form(m, ui, t, h);
    }
    let (idle, sent) = (!m.waiting, ui.sent_for(&m.id));
    let ui_action = |action| idle.then_some(TranscriptAction::ApprovalUi(action));
    let (id, label) = (eid("deny", &m.id), s::ASSISTANT_APPROVAL_DENY);
    let busy = sent == Some(ApprovalChoice::Deny);
    let deny = action_button(id.clone(), label, Look::Text, idle, busy, t)
        .debug_selector(|| "approval-deny".to_owned());
    let begin = ui_action(Ua::BeginDeny(m.id.clone()));
    let deny = reachable(id, label, deny, begin, t, h);
    let always = m.offers(ApprovalChoice::Always).then(|| {
        let (id, label) = (
            eid("always", &m.id),
            s::ASSISTANT_APPROVAL_ALWAYS_ALLOW_MENU,
        );
        let busy = sent == Some(ApprovalChoice::Always);
        let face = action_button(id.clone(), label, Look::Secondary, idle, busy, t)
            .debug_selector(|| "approval-always".to_owned());
        let ask = ui_action(Ua::AskAlways(m.id.clone()));
        reachable(id, label, face, ask, t, h)
    });
    let theme = *t;
    // No Enter key here: this card can outlive its turn, and an Enter meant for something else
    // must not allow a folder or a site.
    let allow = m.offers(ApprovalChoice::Once).then(|| {
        let (id, label) = (eid("ok", &m.id), s::ASSISTANT_APPROVAL_ALLOW);
        let tip = s::ASSISTANT_APPROVAL_ALLOW_HINT;
        let busy = sent == Some(ApprovalChoice::Once);
        let face = action_button(id.clone(), label, Look::Primary, idle, busy, t)
            .debug_selector(|| "approval-allow".to_owned())
            .timed_tooltip(TipKind::Default, move |_, cx| {
                action_tooltip_view(tip, theme, cx)
            });
        let once = idle.then(|| answer(m, ApprovalChoice::Once));
        reachable_with_tip(id, label, Some(tip), face, once, t, h)
    });
    actions_row().child(deny).children(always).children(allow)
}

/// The card's own plate, without the line above it or the cards behind it.
pub(crate) fn approval_plate(
    m: &ApprovalCardModel,
    ui: &ApprovalUi,
    t: &Theme,
    h: &ActionHandler,
) -> Div {
    let body = div()
        .flex()
        .flex_col()
        .relative()
        .w_full()
        .min_w_0()
        // `padding: 0.375rem` inside the transparent 1px border.
        .p(px(7.0))
        .rounded(px(radius::PORTAL_RADIUS_SURFACE))
        .bg(t.card_inline())
        .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
        .line_height(px(FACT_LINE_PX))
        .font_weight(Theme::weight_regular())
        .text_color(t.text_primary())
        .debug_selector(|| "transcript-approval-card".to_owned())
        // A press on the card must not take the keyboard from the composer.
        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
        .child(render_header(m, t));
    if !m.asks_in_turn() {
        return body
            .child(render_target(m, t))
            .child(access_actions(m, ui, t, h));
    }
    let details = m.details();
    body.children(render_where(m, t))
        .when(!details.is_empty(), |el| {
            // A job reads as prose and is never cut off.
            if m.facts.kind.is_schedule() {
                el.child(job_text(details))
            } else {
                el.child(command_box(&m.id, details, ui, t))
            }
        })
        .children(render_jobs(m, t, h))
        .children(render_why(m, t, h))
        .children(render_effect(m, t))
        .child(command_actions(m, ui, t, h))
}

fn command_from_tool(tool: &ToolCallItem) -> Option<String> {
    if let Some(cmd) = tool
        .command
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(cmd.to_owned());
    }
    tool_arg_text(tool.args_json.as_deref(), &["command", "code"])
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

/// Summarizes the current turn's `terminal` / `execute_code` tool calls above a
/// turn-scoped approval card (`approval.tsx:123-138`, `approval-activity.ts:4`,
/// `run-summary.ts:154-230`). Returns `None` when none exist.
pub(crate) fn activity_summary(messages: &[TranscriptMessage]) -> Option<String> {
    let start = messages
        .iter()
        .rposition(|m| m.role == MessageRole::User)
        .map_or(0, |i| i + 1);
    let tools: Vec<&ToolCallItem> = messages[start..]
        .iter()
        .filter(|m| m.role == MessageRole::Assistant)
        .flat_map(|m| m.tool_calls.iter())
        .filter(|t| matches!(t.name.as_str(), "terminal" | "execute_code"))
        .collect();
    if tools.is_empty() {
        return None;
    }
    let live = tools.iter().any(|t| t.status == ToolCallStatus::Running);
    let verb = if live { "Running" } else { "Ran" };
    let mut text = if tools.len() == 1 && live {
        match command_from_tool(tools[0])
            .map(|cmd| summarize_shell_command(&cmd))
            .filter(|s| !s.trim().is_empty())
        {
            Some(target) => format!("{verb} {target}"),
            None => format!("{verb} 1 command"),
        }
    } else {
        let noun = if tools.len() == 1 {
            "command"
        } else {
            "commands"
        };
        format!("{verb} {} {noun}", tools.len())
    };
    let failed = tools
        .iter()
        .filter(|t| t.status == ToolCallStatus::Error)
        .count();
    if failed > 0
        && let Some(label) = crate::turn_work::plural("assistant.tool.failedCalls", failed)
    {
        text.push_str(", ");
        text.push_str(&label);
    }
    Some(text)
}

/// Renders the front approval with the edge of the next one behind it.
pub(crate) fn render_approval_stack(
    m: &ApprovalCardModel,
    ui: &ApprovalUi,
    activity_text: Option<&str>,
    t: &Theme,
    h: &ActionHandler,
) -> Div {
    let activity = (m.asks_in_turn() && !m.hide_activity).then(|| {
        let ink = t.token_color("conversation-scaffold-text", CONVERSATION_SCAFFOLD_TEXT);
        let label = activity_text.filter(|text| !text.is_empty()).map_or_else(
            || SharedString::new_static(s::ASSISTANT_APPROVAL_JUMP_TO_APPROVAL),
            |text| SharedString::from(text.to_owned()),
        );
        div()
            .min_w_0()
            .truncate()
            .mb(px(4.0))
            .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
            .line_height(px(16.0))
            .font_weight(Theme::weight_regular())
            .text_color(ink)
            .debug_selector(|| "approval-activity".to_owned())
            .child(label)
    });
    let behind = (m.position < m.total).then(|| {
        div()
            .absolute()
            .top(px(STACK_TOP_PX - STACK_PEEK_PX))
            .bottom(px(STACK_PEEK_PX))
            .left(relative(0.02))
            .right(relative(0.02))
            .rounded(px(radius::PORTAL_RADIUS_SURFACE))
            .bg(t.card_inline())
            .opacity(0.6)
            .debug_selector(|| "approval-behind".to_owned())
    });
    let stack = div()
        .relative()
        .w_full()
        .min_w_0()
        .pt(px(STACK_TOP_PX))
        .children(behind)
        .child(approval_plate(m, ui, t, h));
    div()
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .py(px(8.0))
        .debug_selector(|| "approval-stack".to_owned())
        .children(activity)
        .child(stack)
}

#[cfg(test)]
#[path = "approval_card_tests.rs"]
mod tests;
