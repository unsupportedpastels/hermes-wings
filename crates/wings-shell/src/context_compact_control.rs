//! Context-compaction control rendered inside [`crate::context_usage_panel`].
//!
//! Holds the render-time one-use [`CompactTarget`] supplied by `wings-protocol`
//! (never a tab index) and automatically clears any pending inline confirmation
//! whenever the active target changes, becomes unavailable, or the popover closes.

use std::cell::RefCell;
use std::rc::Rc;
use wings_ui::scale::px;

use gpui::{
    Div, InteractiveElement, ParentElement, StatefulInteractiveElement, Styled, div,
    prelude::FluentBuilder,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_protocol::core::compact::{CompactAction, CompactTarget};
use wings_tokens::generated::{font_size, radius, spacing};
use wings_ui::{
    Theme,
    controls::{ButtonSize, ButtonVariant, button},
    icon::icon,
};

use crate::model::{ShellAction, ShellActionHandler};

/// Prefix for `ShellAction::RunCommand` messages emitted by the compact control.
pub const COMPACT_CMD_PREFIX: &str = "context-usage:compact:";
/// Command emitted when the user opens the inline compaction confirmation step.
pub const COMPACT_CMD_REQUEST: &str = "context-usage:compact:request";
/// Command emitted when the user confirms compacting the captured target.
pub const COMPACT_CMD_CONFIRM: &str = "context-usage:compact:confirm";
/// Command emitted when the user cancels inline compaction confirmation.
pub const COMPACT_CMD_CANCEL: &str = "context-usage:compact:cancel";

const SECONDARY_TEXT_PX: f32 = 11.0;
const SPINNER_ICON_PX: f32 = 12.0;

/// Snapshot of [`CompactAction`] synchronized from `wings-app` onto the UI thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompactControlModel {
    pub label: &'static str,
    pub hint: &'static str,
    pub busy: bool,
    pub pending: bool,
    pub unavailable: bool,
    pub target: Option<CompactTarget>,
}

impl CompactControlModel {
    /// Builds a control snapshot directly from a protocol [`CompactAction`].
    pub fn from_action(action: &CompactAction) -> Self {
        Self {
            label: action.label(),
            hint: action.hint(),
            busy: action.busy,
            pending: action.pending,
            unavailable: action.unavailable,
            target: action.target.clone(),
        }
    }

    /// Returns `true` when the user may open or confirm compaction right now.
    pub fn can_request(&self) -> bool {
        !self.unavailable && !self.busy && !self.pending && self.target.is_some()
    }

    fn active_target(&self) -> Option<&CompactTarget> {
        self.can_request().then_some(self.target.as_ref()).flatten()
    }
}

/// Pure-data view projection for the context-compaction section.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CompactControlView {
    Idle {
        label: &'static str,
        hint: &'static str,
        enabled: bool,
        busy: bool,
        pending: bool,
    },
    Confirm {
        question: String,
        confirm_label: &'static str,
        cancel_label: &'static str,
    },
}

/// Projects `model` and an optional captured `confirm_target` into a view state.
pub fn project_compact_control(
    model: &CompactControlModel,
    confirm_target: Option<&CompactTarget>,
) -> Option<CompactControlView> {
    if model.unavailable {
        return None;
    }
    if let Some(target) = confirm_target
        && model.active_target() == Some(target)
    {
        return Some(CompactControlView::Confirm {
            question: target.question(),
            confirm_label: strings::SHELL_STATUSBAR_CONTEXT_USAGE_PANEL_COMPACT_CONFIRM,
            cancel_label: strings::COMMON_CANCEL,
        });
    }
    Some(CompactControlView::Idle {
        label: model.label,
        hint: model.hint,
        enabled: model.can_request(),
        busy: model.busy,
        pending: model.pending,
    })
}

struct ConfirmGate<T> {
    target: Option<T>,
}

impl<T: Clone + PartialEq> ConfirmGate<T> {
    const fn new() -> Self {
        Self { target: None }
    }

    fn reconcile(&mut self, current: Option<&T>) {
        if self.target.as_ref().is_some_and(|t| current != Some(t)) {
            self.target = None;
        }
    }

    fn begin(&mut self, current: Option<&T>) -> bool {
        self.target = current.cloned();
        self.target.is_some()
    }

    fn cancel(&mut self) -> bool {
        self.target.take().is_some()
    }

    fn take_matching(&mut self, current: Option<&T>) -> Option<T> {
        let pending = self.target.take()?;
        (current == Some(&pending)).then_some(pending)
    }
}

struct CompactSlot {
    model: Option<CompactControlModel>,
    confirm: ConfirmGate<CompactTarget>,
}

impl CompactSlot {
    const fn new() -> Self {
        Self {
            model: None,
            confirm: ConfirmGate::new(),
        }
    }

    fn active_target(&self) -> Option<&CompactTarget> {
        self.model
            .as_ref()
            .and_then(CompactControlModel::active_target)
    }
}

thread_local! {
    static COMPACT_SLOT: RefCell<CompactSlot> = const { RefCell::new(CompactSlot::new()) };
}

fn with_slot<R>(f: impl FnOnce(&mut CompactSlot) -> R) -> R {
    COMPACT_SLOT.with(|slot| f(&mut slot.borrow_mut()))
}

/// Synchronizes the thread-local compact control snapshot with `action`.
///
/// Clears any pending inline confirmation if the active [`CompactTarget`] changed
/// or is no longer requestable.
pub fn sync_compact_control(action: Option<&CompactAction>) {
    with_slot(|slot| {
        slot.model = action
            .map(CompactControlModel::from_action)
            .filter(|m| !m.unavailable);
        let current = slot.active_target().cloned();
        slot.confirm.reconcile(current.as_ref());
    });
}

/// Clears both the synchronized compact snapshot and any pending confirmation.
pub fn clear_compact_control() {
    with_slot(|slot| {
        slot.model = None;
        slot.confirm.target = None;
    });
}

/// Dismisses any pending inline confirmation without dropping the current snapshot.
pub fn clear_confirming() {
    let _ = COMPACT_SLOT.try_with(|slot| {
        if let Ok(mut guard) = slot.try_borrow_mut() {
            guard.confirm.target = None;
        }
    });
}

/// Captures the current [`CompactTarget`] for inline confirmation.
pub fn begin_confirm() -> bool {
    with_slot(|slot| {
        let current = slot.active_target().cloned();
        slot.confirm.begin(current.as_ref())
    })
}

/// Cancels any pending inline confirmation, returning `true` if one was active.
pub fn cancel_confirm() -> bool {
    with_slot(|slot| slot.confirm.cancel())
}

/// Consumes and returns the captured confirmation target if it still matches the
/// live synchronized target; otherwise clears the gate and returns `None`.
pub fn take_confirm_target() -> Option<CompactTarget> {
    with_slot(|slot| {
        let current = slot.active_target().cloned();
        slot.confirm.take_matching(current.as_ref())
    })
}

/// Returns the projected view for the current thread-local compact control state.
pub fn current_compact_view() -> Option<CompactControlView> {
    COMPACT_SLOT.with(|slot| {
        let guard = slot.borrow();
        let model = guard.model.as_ref()?;
        project_compact_control(model, guard.confirm.target.as_ref())
    })
}

fn emit_command(
    on_action: &Option<ShellActionHandler>,
    cmd: &'static str,
) -> impl Fn(&gpui::ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static {
    let handler = on_action.as_ref().map(Rc::clone);
    move |_, window, cx| {
        cx.stop_propagation();
        if let Some(ref cb) = handler {
            cb(ShellAction::RunCommand(cmd.to_owned()), window, cx);
        }
    }
}

/// Builds the divider-separated compact section for [`crate::context_usage_panel`].
pub fn build_compact_control_section(
    view: &CompactControlView,
    theme: &Theme,
    on_action: Option<&ShellActionHandler>,
) -> Div {
    let on_action = on_action.cloned();
    let sec = div()
        .debug_selector(|| "portal-context-usage-compact".to_owned())
        .flex()
        .flex_col()
        .gap(px(6.0))
        .border_t_1()
        .border_color(theme.border_hairline())
        .pt(px(8.0));
    match view {
        CompactControlView::Idle {
            label,
            hint,
            enabled,
            pending,
            ..
        } => {
            let note = div()
                .text_size(px(SECONDARY_TEXT_PX))
                .text_color(theme.text_muted())
                .child(*hint);
            if *enabled {
                let handler = on_action.as_ref().map(Rc::clone);
                let btn = button(
                    "portal-context-usage-compact-btn",
                    *label,
                    ButtonVariant::Secondary,
                    ButtonSize::Sm,
                    theme,
                )
                .debug_selector(|| "portal-context-usage-compact-btn".to_owned())
                .w_full()
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    if begin_confirm() {
                        window.refresh();
                    }
                    if let Some(ref cb) = handler {
                        cb(
                            ShellAction::RunCommand(COMPACT_CMD_REQUEST.to_owned()),
                            window,
                            cx,
                        );
                    }
                });
                sec.child(note).child(btn)
            } else {
                let disabled = div()
                    .id("portal-context-usage-compact-btn")
                    .debug_selector(|| "portal-context-usage-compact-btn".to_owned())
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap(px(6.0))
                    .min_h(px(spacing::PORTAL_TARGET_MIN))
                    .px(px(10.0))
                    .rounded(px(radius::PORTAL_RADIUS_CONTROL))
                    .bg(theme.control())
                    .border_1()
                    .border_color(theme.border_hairline())
                    .text_color(theme.text_muted())
                    .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
                    .font_weight(Theme::weight_medium())
                    .opacity(0.6)
                    .cursor_default()
                    .when(*pending, |el| {
                        el.child(icon(
                            Icon::StatusSpinner,
                            SPINNER_ICON_PX,
                            theme.text_muted(),
                        ))
                    })
                    .child(*label);
                sec.child(note).child(disabled)
            }
        }
        CompactControlView::Confirm {
            question,
            confirm_label,
            cancel_label,
        } => {
            let prompt = div()
                .debug_selector(|| "portal-context-usage-compact-question".to_owned())
                .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
                .text_color(theme.text_primary())
                .child(question.clone());
            let cancel_handler = on_action.as_ref().map(Rc::clone);
            let cancel_btn = button(
                "portal-context-usage-compact-cancel",
                *cancel_label,
                ButtonVariant::Ghost,
                ButtonSize::Sm,
                theme,
            )
            .debug_selector(|| "portal-context-usage-compact-cancel".to_owned())
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                if cancel_confirm() {
                    window.refresh();
                }
                if let Some(ref cb) = cancel_handler {
                    cb(
                        ShellAction::RunCommand(COMPACT_CMD_CANCEL.to_owned()),
                        window,
                        cx,
                    );
                }
            });
            let confirm_btn = button(
                "portal-context-usage-compact-confirm",
                *confirm_label,
                ButtonVariant::Primary,
                ButtonSize::Sm,
                theme,
            )
            .debug_selector(|| "portal-context-usage-compact-confirm".to_owned())
            .on_click(emit_command(&on_action, COMPACT_CMD_CONFIRM));
            let row = div()
                .flex()
                .items_center()
                .justify_end()
                .gap(px(6.0))
                .child(cancel_btn)
                .child(confirm_btn);
            sec.child(prompt).child(row)
        }
    }
}

pub(crate) fn render_current_compact_section(
    theme: &Theme,
    on_action: Option<&ShellActionHandler>,
) -> Option<Div> {
    current_compact_view().map(|view| build_compact_control_section(&view, theme, on_action))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::noop_action_handler;
    use gpui::IntoElement;
    use wings_protocol::core::compact::HINT;

    #[test]
    fn confirm_gate_enforces_one_use_and_reconciles_stale_targets() {
        let mut gate = ConfirmGate::<u32>::new();
        assert!(!gate.begin(None));
        assert!(!gate.cancel());
        assert_eq!(gate.take_matching(Some(&1)), None);

        assert!(gate.begin(Some(&1)));
        gate.reconcile(Some(&1));
        assert_eq!(gate.target, Some(1));
        // Target change clears pending confirmation.
        gate.reconcile(Some(&2));
        assert_eq!(gate.target, None);

        assert!(gate.begin(Some(&2)));
        assert_eq!(gate.take_matching(Some(&3)), None);
        assert_eq!(gate.target, None);

        assert!(gate.begin(Some(&4)));
        assert_eq!(gate.take_matching(Some(&4)), Some(4));
        assert_eq!(gate.take_matching(Some(&4)), None);

        assert!(gate.begin(Some(&5)));
        assert!(gate.cancel());
        assert!(!gate.cancel());
    }

    #[test]
    fn compact_control_projects_unavailable_busy_pending_and_renders_states() {
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                clear_compact_control();
            }
        }
        let _guard = Reset;

        let unavailable = CompactAction::default();
        sync_compact_control(Some(&unavailable));
        assert_eq!(current_compact_view(), None);
        assert!(!begin_confirm());

        let busy = CompactAction {
            busy: true,
            pending: false,
            unavailable: false,
            target: None,
        };
        sync_compact_control(Some(&busy));
        assert_eq!(
            current_compact_view(),
            Some(CompactControlView::Idle {
                label: "Compact conversation",
                hint: "Finish or stop the current reply first",
                enabled: false,
                busy: true,
                pending: false,
            })
        );
        assert!(!begin_confirm());

        let pending = CompactAction {
            busy: false,
            pending: true,
            unavailable: false,
            target: None,
        };
        sync_compact_control(Some(&pending));
        assert_eq!(
            current_compact_view(),
            Some(CompactControlView::Idle {
                label: "Compacting…",
                hint: HINT,
                enabled: false,
                busy: false,
                pending: true,
            })
        );

        let views = [
            CompactControlView::Idle {
                label: "Compact conversation",
                hint: HINT,
                enabled: true,
                busy: false,
                pending: false,
            },
            CompactControlView::Idle {
                label: "Compacting…",
                hint: HINT,
                enabled: false,
                busy: false,
                pending: true,
            },
            CompactControlView::Confirm {
                question: "Compress “Release prep” into a summary?".into(),
                confirm_label: strings::SHELL_STATUSBAR_CONTEXT_USAGE_PANEL_COMPACT_CONFIRM,
                cancel_label: strings::COMMON_CANCEL,
            },
        ];
        let handler = noop_action_handler();
        for theme in [Theme::dark(), Theme::light()] {
            for view in &views {
                let mut el = build_compact_control_section(view, &theme, Some(&handler));
                assert_eq!(el.style().border_widths.top, Some(px(1.0).into()));
                drop(el.into_any_element());
            }
        }
        assert!(COMPACT_CMD_REQUEST.starts_with(COMPACT_CMD_PREFIX));
        assert!(COMPACT_CMD_CONFIRM.starts_with(COMPACT_CMD_PREFIX));
        assert!(COMPACT_CMD_CANCEL.starts_with(COMPACT_CMD_PREFIX));
    }
}
