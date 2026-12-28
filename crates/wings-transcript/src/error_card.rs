//! The card of a failed turn (`thread/assistant-message.tsx` `TurnErrorCard`, `styles.css`
//! `.aui-error-card`, `thread/redesign.css`): what happened in plain words, one main action, at most
//! one more, and the raw error behind a link.

use std::time::{SystemTime, UNIX_EPOCH};
use wings_ui::scale::{chat_px, px};

use gpui::{
    App, BorderStyle, Bounds, ClickEvent, Div, ElementId, FontWeight, Hsla, InteractiveElement,
    IntoElement, ParentElement, SharedString, Stateful, StatefulInteractiveElement, Styled, Window,
    canvas, div, point, prelude::FluentBuilder, quad, relative, size,
};
use wings_i18n::generated::strings;
use wings_i18n::text;
use wings_icons::generated::Icon;
use wings_protocol::core::error_surface::{ErrorAction, ErrorSurface};
use wings_tokens::generated::{colors, font_size, line_height_px, radius};
use wings_ui::Theme;
use wings_ui::controls::icon_button;
use wings_ui::icon::icon;
use wings_ui::theme::FONT_MONO;

use crate::cards::build_tool_running_spinner;
use crate::error_card_model::{ErrorCardItem, ErrorCommand, PlanPhase};
use crate::error_copy::{countdown, provider_name};
use crate::link_card_parts::is_http_url;
use crate::model::{
    ActionHandler, TranscriptAction, TranscriptMessage, TranscriptState, on_click_action,
};

/// One line of 14 px error text: `line-height: normal` in the interface font.
pub(crate) const ERROR_LINE_HEIGHT_PX: f32 = 19.0;
const MAX_WIDTH_PX: f32 = 640.0;
const PADDING_PX: f32 = 16.0;
const GAP_PX: f32 = 12.0;
const ICON_PX: f32 = 20.0;
const HEAD_GAP_PX: f32 = 6.0;
/// The actions and details hang under the title, not the icon.
const INDENT_PX: f32 = ICON_PX + HEAD_GAP_PX;
const SMALL_TEXT_PX: f32 = 12.0;
pub(crate) const DETAILS_MAX_HEIGHT_PX: f32 = 168.0;

/// Returns a trimmed `https://` link that is safe to open, or `None`.
pub fn safe_billing_url(raw: &str) -> Option<String> {
    if raw.chars().any(char::is_control) {
        return None;
    }
    let trimmed = raw.trim();
    if !trimmed
        .get(..8)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("https://"))
    {
        return None;
    }
    is_http_url(trimmed).then(|| format!("https://{}", &trimmed[8..]))
}

pub(crate) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

/// Label of a recovery button.
pub(crate) fn action_label(
    action: ErrorAction,
    surface: Option<&ErrorSurface>,
    link: bool,
) -> String {
    use ErrorAction as A;
    let provider = surface.map(provider_name).unwrap_or_default();
    match action {
        A::Retry => strings::ASSISTANT_THREAD_ERROR_RETRY,
        A::RetryAtReset => return String::new(),
        A::UpdateApiKey => strings::ASSISTANT_THREAD_ERROR_UPDATE_API_KEY,
        A::SignInAgain => {
            return text(
                "assistant.thread.errorSignInAgain",
                &[("provider", provider)],
            );
        }
        A::SignInFreeTier => strings::ASSISTANT_THREAD_ERROR_SIGN_IN_FREE_TIER,
        A::ConnectProvider => strings::ASSISTANT_THREAD_ERROR_CONNECT_PROVIDER,
        A::SwitchProvider => strings::ASSISTANT_THREAD_ERROR_SWITCH_PROVIDER,
        A::ChooseModel if link => strings::ASSISTANT_THREAD_ERROR_CHOOSE_MODEL_LINK,
        A::ChooseModel => strings::ASSISTANT_THREAD_ERROR_CHOOSE_MODEL,
        A::Compress => strings::ASSISTANT_THREAD_ERROR_COMPRESS_CONVERSATION,
        A::StartNewSession if link => strings::ASSISTANT_THREAD_ERROR_START_NEW_CHAT_LINK,
        A::StartNewSession => strings::ASSISTANT_THREAD_ERROR_START_NEW_SESSION,
        A::EditMessage => strings::ASSISTANT_THREAD_EDIT_MESSAGE,
        A::OpenHermesFolder => strings::ASSISTANT_THREAD_ERROR_OPEN_HERMES_FOLDER,
        A::Continue => strings::ASSISTANT_THREAD_ERROR_CONTINUE,
        A::OpenProviderSettings => {
            return text(
                "assistant.thread.errorOpenProviderSettings",
                &[("provider", provider)],
            );
        }
        A::OpenSetupGuideTls | A::OpenSetupGuideLocal if link => {
            strings::ASSISTANT_THREAD_ERROR_SETUP_GUIDE_LINK
        }
        A::OpenSetupGuideTls | A::OpenSetupGuideLocal => {
            strings::ASSISTANT_THREAD_ERROR_OPEN_SETUP_GUIDE
        }
        A::OpenModelSettings => strings::ASSISTANT_THREAD_ERROR_OPEN_MODEL_SETTINGS,
        A::SwitchToModel => {
            let first = surface
                .and_then(|s| s.usage_limit.as_ref())
                .and_then(|limit| limit.suggestions.first());
            return first.map_or_else(String::new, |s| {
                text(
                    "assistant.thread.errorSwitchToModel",
                    &[("model", &s.label), ("note", &s.note)],
                )
            });
        }
        A::UseCredits => strings::ASSISTANT_THREAD_ERROR_USE_CREDITS,
        A::OpenBilling => strings::ASSISTANT_THREAD_ERROR_OPEN_BILLING_SETTINGS,
        A::UpgradePlan => strings::ASSISTANT_THREAD_ERROR_UPGRADE_PLAN,
    }
    .to_owned()
}

/// The square pixel alert (`components/ui/square-alert.tsx`), drawn on its 20-unit grid.
fn square_alert(color: Hsla) -> impl IntoElement {
    const RECTS: [[f32; 4]; 6] = [
        [3.333, 1.667, 13.333, 1.667],
        [3.333, 16.667, 13.333, 1.667],
        [16.667, 3.333, 1.667, 13.333],
        [1.667, 3.333, 1.667, 13.333],
        [9.167, 5.0, 1.667, 6.667],
        [9.167, 13.333, 1.667, 1.667],
    ];
    canvas(
        |_, _, _| (),
        move |bounds, (), window, _| {
            for [x, y, w, h] in RECTS {
                let at = Bounds {
                    origin: bounds.origin + point(px(x), px(y)),
                    size: size(px(w), px(h)),
                };
                window.paint_quad(quad(
                    at,
                    px(0.0),
                    color,
                    px(0.0),
                    color,
                    BorderStyle::default(),
                ));
            }
        },
    )
    .flex_none()
    .size(px(ICON_PX))
}

/// How a card's button is drawn.
#[derive(Clone, Copy, PartialEq)]
enum Face {
    /// The main action: a quiet slab.
    Slab,
    /// The other action: a hairline on hover.
    Ghost,
    /// View plans.
    Solid,
}

struct Card<'a> {
    scope: &'a str,
    id: &'a str,
    item: &'a ErrorCardItem,
    state: &'a TranscriptState,
    theme: &'a Theme,
    handler: &'a ActionHandler,
    now_ms: i64,
}

impl Card<'_> {
    fn element_id(&self, part: &str) -> ElementId {
        ElementId::Name(format!("error-{part}-{}", self.scope).into())
    }

    fn click(
        &self,
        command: ErrorCommand,
    ) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
        on_click_action(
            self.handler,
            TranscriptAction::ErrorCard {
                id: self.id.to_owned(),
                command,
            },
        )
    }

    fn head(&self, title: &str, body: &str, ink: Hsla, icon_color: Hsla) -> Div {
        let line = |text: &str| {
            div()
                .w_full()
                .min_w_0()
                .child(crate::find::marks::track_find_text(text.to_owned()))
        };
        div()
            .flex()
            .items_start()
            .gap(px(HEAD_GAP_PX))
            .w_full()
            .min_w_0()
            .child(square_alert(icon_color))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap(px(4.0))
                    .pt(px(1.0))
                    .text_size(chat_px(font_size::CONVERSATION_TEXT_FONT_SIZE))
                    .line_height(chat_px(ERROR_LINE_HEIGHT_PX))
                    .text_color(ink)
                    .child(line(title).font_weight(FontWeight::BOLD))
                    .child(line(body).font_weight(Theme::weight_regular())),
            )
    }

    fn button(&self, part: &str, label: String, face: Face, disabled: bool) -> Stateful<Div> {
        let theme = self.theme;
        let none = theme.transparent();
        let mut ink = theme.text_primary();
        let (rest, over, edge) = match face {
            Face::Slab => (ink.opacity(0.05), ink.opacity(0.10), none),
            Face::Ghost => (
                none,
                none,
                theme.token_color("ui-accent-secondary", colors::UI_ACCENT_SECONDARY),
            ),
            Face::Solid => {
                ink = theme.token_color(
                    "dt-primary-solid-foreground",
                    colors::DT_PRIMARY_SOLID_FOREGROUND,
                );
                let solid = theme.token_color("dt-primary-solid", colors::DT_PRIMARY_SOLID);
                (solid, solid.opacity(0.85), none)
            }
        };
        div()
            .id(self.element_id(part))
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .gap(px(6.0))
            .min_h(px(32.0))
            .px(px(11.5))
            .border(px(0.5))
            .border_color(self.theme.transparent())
            .rounded(px(3.0))
            .bg(rest)
            .text_color(ink)
            .text_size(px(font_size::PORTAL_TYPE_COMPACT_SIZE))
            .line_height(relative(1.4))
            .font_weight(Theme::weight_medium())
            .whitespace_nowrap()
            .map(|b| {
                if disabled {
                    return b.opacity(0.4).cursor_default();
                }
                b.cursor_pointer()
                    .hover(move |s| s.bg(over).border_color(edge))
            })
            .child(SharedString::from(label))
    }

    fn link(&self, part: &str, label: &'static str) -> Stateful<Div> {
        let ink = self.theme.text_primary();
        div()
            .id(self.element_id(part))
            .flex_none()
            .text_size(px(SMALL_TEXT_PX))
            .line_height(px(line_height_px::CONVERSATION_CAPTION_LINE_HEIGHT))
            .text_color(self.theme.text_tertiary())
            .underline()
            .whitespace_nowrap()
            .cursor_pointer()
            .hover(move |s| s.text_color(ink))
            .child(label)
    }

    fn action(&self, action: ErrorAction, link: bool) -> Option<Div> {
        let part = if link { "secondary" } else { "primary" };
        let ui = &self.state.error_ui;
        let mut label = action_label(action, self.item.surface.as_ref(), link);
        if action == ErrorAction::RetryAtReset {
            let clock = self.item.reset_clock.as_str();
            if let Some(at) = ui.retry_at(self.id) {
                let wait = countdown(at - self.now_ms);
                let line = text(
                    "assistant.thread.errorRetryScheduled",
                    &[("time", clock), ("wait", &wait)],
                );
                let cancel = self
                    .button(
                        "cancel-retry",
                        strings::ASSISTANT_THREAD_ERROR_RETRY_SCHEDULED_CANCEL.to_owned(),
                        Face::Ghost,
                        false,
                    )
                    .on_click(self.click(ErrorCommand::CancelRetry));
                let waiting = div()
                    .px(px(4.0))
                    .text_size(px(SMALL_TEXT_PX))
                    .text_color(self.theme.text_muted())
                    .child(SharedString::from(line));
                return Some(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(waiting)
                        .child(cancel),
                );
            }
            label = text(
                "assistant.thread.errorRetryAtResetShort",
                &[("time", clock)],
            );
        }
        if label.is_empty() {
            return None;
        }
        let busy = ui.is_busy(self.id);
        let slow = matches!(action, ErrorAction::SwitchToModel | ErrorAction::UseCredits);
        let button = self
            .button(
                part,
                label,
                if link { Face::Ghost } else { Face::Slab },
                busy,
            )
            .when(busy && slow, |b| {
                b.child(build_tool_running_spinner(self.theme))
            })
            .when(!busy, |b| b.on_click(self.click(ErrorCommand::Run(action))));
        Some(div().flex_none().child(button))
    }

    fn details(&self) -> Div {
        let theme = self.theme;
        let accent = theme.token_color("ui-accent-secondary", colors::UI_ACCENT_SECONDARY);
        let slab_ink = gpui::white();
        // A code slab that stays dark in every theme, like a terminal.
        let raw = div()
            .id(self.element_id("raw"))
            .flex_1()
            .min_w_0()
            .max_h(px(DETAILS_MAX_HEIGHT_PX))
            .overflow_y_scroll()
            .restrict_scroll_to_axis()
            .font_family(FONT_MONO)
            .text_size(px(SMALL_TEXT_PX))
            .line_height(relative(1.7))
            .debug_selector(|| "transcript-error-card-details".to_owned())
            .child(SharedString::from(self.item.error.clone()));
        let copy = div()
            .id(self.element_id("copy-raw"))
            .flex()
            .flex_none()
            .items_center()
            .h(px(20.0))
            .opacity(0.7)
            .hover(|s| s.opacity(1.0))
            .cursor_pointer()
            .child(icon(Icon::Copy, 14.0, slab_ink))
            .on_click(self.click(ErrorCommand::CopyError));
        let slab = div()
            .flex()
            .items_start()
            .gap(px(12.0))
            .w_full()
            .min_w_0()
            .rounded(px(3.0))
            .border_1()
            .border_color(theme.border_hairline())
            .bg(gpui::black().blend(accent.opacity(0.12)))
            .text_color(slab_ink)
            .py(px(11.0))
            .pl(px(13.0))
            .pr(px(11.0))
            .child(raw)
            .child(copy);
        let logs = if self.item.remote {
            strings::ASSISTANT_THREAD_ERROR_OPEN_DESKTOP_LOGS
        } else {
            strings::ASSISTANT_THREAD_ERROR_OPEN_LOGS
        };
        div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .min_w_0()
            .ml(px(INDENT_PX))
            .when(!self.item.error.is_empty(), |d| d.child(slab))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(24.0))
                    .child(
                        self.link("copy", strings::ASSISTANT_THREAD_ERROR_DETAILS_COPY)
                            .on_click(self.click(ErrorCommand::CopyDetails)),
                    )
                    .child(
                        self.link("logs", logs)
                            .on_click(self.click(ErrorCommand::OpenLogs)),
                    )
                    .child(
                        self.link("send", strings::ASSISTANT_THREAD_ERROR_SEND_DIAGNOSTICS)
                            .on_click(self.click(ErrorCommand::SendDiagnostics)),
                    ),
            )
    }

    fn shell(&self) -> Div {
        div()
            .relative()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .mt(px(6.0))
            .overflow_hidden()
            .rounded(px(radius::PORTAL_RADIUS_SURFACE))
            .border_1()
            .debug_selector(|| "transcript-error-card".to_owned())
    }

    fn render(&self) -> Div {
        let (theme, item) = (self.theme, self.item);
        let degraded = item.is_degraded(self.now_ms);
        let alert = theme.token_color("dt-destructive", colors::DT_DESTRUCTIVE);
        let (fill, border, icon_color) = if degraded {
            (
                crate::chat_cards::card_fill(theme),
                theme.transparent(),
                theme.text_tertiary(),
            )
        } else {
            (alert.opacity(0.08), alert.opacity(0.40), alert)
        };
        let actions = item.actions(self.now_ms);
        let expanded = self.state.is_error_expanded(self.scope);
        let details = item.shows_details();
        let toggle = if expanded {
            strings::ASSISTANT_THREAD_ERROR_HIDE_DETAILS
        } else {
            strings::ASSISTANT_THREAD_ERROR_DETAILS
        };
        let ink = theme.text_primary();
        let row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .min_h(px(30.0))
            .min_w_0()
            .gap_x(px(12.0))
            .gap_y(px(8.0))
            .ml(px(INDENT_PX))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(12.0))
                    .children(actions.primary.and_then(|a| self.action(a, false)))
                    .children(actions.secondary.and_then(|a| self.action(a, true))),
            )
            .when(details, |row| {
                row.child(self.link("toggle", toggle).on_click(on_click_action(
                    self.handler,
                    TranscriptAction::ToggleErrorDetails(self.scope.to_owned()),
                )))
            });
        self.shell()
            .max_w(px(MAX_WIDTH_PX))
            .gap(px(GAP_PX))
            .p(px(PADDING_PX - 1.0))
            .bg(fill)
            .border_color(border)
            .child(
                self.head(&item.title, &item.body, ink, icon_color)
                    .when(degraded, |head| {
                        // Pulled into the padding, 10 px from the corner.
                        head.child(
                            icon_button(self.element_id("dismiss"), Icon::Close, 14.0, 16.0, theme)
                                .mt(px(-7.0))
                                .mr(px(-6.0))
                                .on_click(self.click(ErrorCommand::Dismiss)),
                        )
                    }),
            )
            .child(row)
            .when(details && expanded, |card| card.child(self.details()))
    }

    /// The free plan's own card (`components/free-tier/plan-limit.tsx`).
    fn render_plan_limit(&self) -> Div {
        let theme = self.theme;
        let due = !self.item.answers_delivered
            && self.item.surface.as_ref().is_some_and(|s| {
                !s.tools_may_have_run
                    && s.resets_at
                        .is_some_and(|at| (at as i64).saturating_mul(1000) <= self.now_ms)
            });
        let phase = match self.state.error_ui.plan_phase(self.id) {
            _ if !self.item.tail => PlanPhase::Inactive,
            PlanPhase::Inactive if due => PlanPhase::Offer,
            PlanPhase::Inactive => PlanPhase::Blocked,
            phase => phase,
        };
        if phase == PlanPhase::Offer {
            return div()
                .flex()
                .flex_col()
                .items_start()
                .gap(px(6.0))
                .text_size(chat_px(font_size::CONVERSATION_TEXT_FONT_SIZE))
                .line_height(chat_px(ERROR_LINE_HEIGHT_PX))
                .text_color(theme.text_primary())
                .child(strings::FREE_PLAN_LIMIT_WELCOME_BACK)
                .child(
                    self.button(
                        "send-previous",
                        strings::FREE_PLAN_LIMIT_SEND_PROMPT.to_owned(),
                        Face::Slab,
                        false,
                    )
                    .on_click(self.click(ErrorCommand::SendPrevious)),
                );
        }
        let accent = theme.token_color("ui-accent-secondary", colors::UI_ACCENT_SECONDARY);
        let time = self.item.reset_time.as_str();
        let can_wait =
            !self.item.answers_delivered
                && self.item.surface.as_ref().is_some_and(|s| {
                    !s.tools_may_have_run && s.retry_delay_ms(self.now_ms).is_some()
                });
        let later = match phase {
            PlanPhase::Queued => Some((
                Some(text("freePlanLimit.sendsAt", &[("time", time)])),
                strings::COMMON_CANCEL,
                ErrorCommand::CancelSend,
            )),
            PlanPhase::Blocked if can_wait => Some((
                None,
                strings::FREE_PLAN_LIMIT_SEND_WHEN_RESETS,
                ErrorCommand::SendWhenResets,
            )),
            _ => None,
        };
        let row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_x(px(20.0))
            .gap_y(px(6.0))
            .ml(px(INDENT_PX))
            .child(
                self.button(
                    "plans",
                    strings::FREE_PLAN_LIMIT_VIEW_PLANS.to_owned(),
                    Face::Solid,
                    false,
                )
                .on_click(self.click(ErrorCommand::ViewPlans)),
            )
            .children(later.map(|(line, label, command)| {
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .text_size(px(font_size::PORTAL_TYPE_COMPACT_SIZE))
                    .text_color(theme.text_secondary())
                    .children(line.map(SharedString::from))
                    .child(self.link("send-later", label).on_click(self.click(command)))
            }));
        self.shell()
            .gap(px(10.0))
            .p(px(PADDING_PX - 1.0))
            .bg(accent.opacity(0.01))
            .border_color(accent.opacity(0.40))
            .child(self.head(
                strings::FREE_PLAN_LIMIT_TITLE,
                &text("freePlanLimit.body", &[("time", time)]),
                theme.text_primary(),
                accent,
            ))
            .when(phase != PlanPhase::Inactive, |card| card.child(row))
    }

    fn render_resolved(&self) -> Div {
        let muted = self.theme.text_muted();
        div()
            .flex()
            .items_center()
            .gap(px(6.0))
            .py(px(4.0))
            .text_size(px(SMALL_TEXT_PX))
            .line_height(px(line_height_px::CONVERSATION_CAPTION_LINE_HEIGHT))
            .text_color(muted)
            .debug_selector(|| "transcript-error-resolved".to_owned())
            .child(icon(Icon::CheckboxOn, 14.0, muted))
            .child(SharedString::from(text(
                "assistant.thread.errorResolvedNote",
                &[("title", &self.item.title)],
            )))
    }
}

pub(crate) fn render_error_card_with_handler(
    scope: &str,
    msg: &TranscriptMessage,
    item: &ErrorCardItem,
    state: &TranscriptState,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let card = Card {
        scope,
        id: &msg.id,
        item,
        state,
        theme,
        handler,
        now_ms: now_ms(),
    };
    if item.resolved {
        card.render_resolved()
    } else if item.is_free_plan_limit() {
        card.render_plan_limit()
    } else {
        card.render()
    }
}
