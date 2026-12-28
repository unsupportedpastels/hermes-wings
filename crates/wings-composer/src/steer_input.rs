//! Single-line [`ComposerInput`] backing the inline subagent steer field inside
//! the above-composer status stack so it shares select-all, copy/cut/paste,
//! caret/word/line movement, selection, word/line delete, undo/redo, macOS
//! `Ctrl+A/E/K/U/W` (and any shared edits added to `ComposerInput`), and IME
//! composition with the message box, find bar, and model-picker search field.

use std::cell::RefCell;
use std::fmt;
use std::rc::Rc;

use gpui::{
    AnyElement, App, AppContext, Bounds, Div, Element, ElementId, Entity, FocusHandle, Focusable,
    GlobalElementId, InspectorElementId, InteractiveElement, IntoElement, KeyDownEvent, Keystroke,
    LayoutId, MouseButton, ParentElement, Pixels, SharedString, Stateful, Styled, Subscription,
    Window, div, prelude::FluentBuilder,
};
use wings_i18n::generated::strings as s;
use wings_tokens::generated::{font_size as fs, line_height_px as lh, radius};
use wings_ui::Theme;
use wings_ui::scale::px;

use crate::input::{ComposerInput, ComposerInputEvent};
use crate::menus::TriggerBounds;
use crate::menus::model_picker::stop_mouse_down;
use crate::model::{ActionHandler, ComposerAction};
use crate::status_stack::row_flex;
use crate::status_stack_subagents::{
    DISABLED_CONTROL_OPACITY, STEER_INPUT_BOX_ID, STEER_INPUT_ELEMENT_ID,
    SUBAGENT_STEER_INPUT_MIN_H_PX,
};
use crate::status_stack_subagents_model::SubagentAction;

thread_local! {
    static ACTIVE_BOUNDS: RefCell<Option<TriggerBounds>> = const { RefCell::new(None) };
}

struct BoundsGuard(Option<TriggerBounds>);

impl Drop for BoundsGuard {
    fn drop(&mut self) {
        ACTIVE_BOUNDS.with(|slot| *slot.borrow_mut() = self.0.take());
    }
}

/// Scopes `bounds` for nested status-stack construction (including `ViewportStatusTray`
/// deferred layout) so `SteerInput` attaches to the window's [`TriggerBounds`] without
/// changing every internal status-stack helper signature.
pub(crate) fn with_bounds<R>(bounds: Option<TriggerBounds>, f: impl FnOnce() -> R) -> R {
    let prev = ACTIVE_BOUNDS.with(|slot| std::mem::replace(&mut *slot.borrow_mut(), bounds));
    let _guard = BoundsGuard(prev);
    f()
}

/// Captures the currently scoped [`TriggerBounds`], if any.
pub(crate) fn current_bounds() -> Option<TriggerBounds> {
    ACTIVE_BOUNDS.with(|slot| slot.borrow().clone())
}

#[derive(Default)]
struct SteerInputInner {
    input: Option<Entity<ComposerInput>>,
    _sub: Option<Subscription>,
    handler: Option<ActionHandler>,
    subagent_id: String,
    last_synced: Option<String>,
    pending: bool,
}

/// Lazily allocated [`ComposerInput`] state stored inside [`TriggerBounds`]
/// (or inside GPUI element state when rendered without [`TriggerBounds`]).
#[derive(Clone, Default)]
pub(crate) struct SteerInputState(Rc<RefCell<SteerInputInner>>);

impl fmt::Debug for SteerInputState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SteerInputState")
            .field("allocated", &self.0.borrow().input.is_some())
            .finish()
    }
}

impl SteerInputState {
    pub(crate) fn input(&self) -> Option<Entity<ComposerInput>> {
        self.0.borrow().input.clone()
    }

    pub(crate) fn is_focused(&self, window: &Window, cx: &App) -> bool {
        self.input()
            .is_some_and(|i| i.focus_handle(cx).is_focused(window))
    }

    fn ensure_input(&self, cx: &mut App) -> Entity<ComposerInput> {
        if let Some(existing) = self.0.borrow().input.clone() {
            return existing;
        }
        let created = cx.new(|cx| {
            ComposerInput::new(s::AGENTS_STEER_PLACEHOLDER, true, cx).with_primary_selection()
        });
        self.0.borrow_mut().input = Some(created.clone());
        created
    }

    fn sync_and_subscribe(
        &self,
        subagent_id: &str,
        draft: &str,
        pending: bool,
        handler: &ActionHandler,
        window: &mut Window,
        cx: &mut App,
    ) -> Entity<ComposerInput> {
        let input = self.ensure_input(cx);
        let (needs_sub, subagent_changed, draft_changed) = {
            let mut inner = self.0.borrow_mut();
            let subagent_changed = inner.subagent_id != subagent_id;
            let draft_changed = inner.last_synced.as_deref() != Some(draft);
            inner.subagent_id.clear();
            inner.subagent_id.push_str(subagent_id);
            inner.pending = pending;
            inner.handler = Some(Rc::clone(handler));
            (inner._sub.is_none(), subagent_changed, draft_changed)
        };
        if needs_sub {
            let shared = Rc::clone(&self.0);
            let sub = window.subscribe(&input, cx, move |_, event, window, cx| {
                let (cb, sid, is_pending) = {
                    let inner = shared.borrow();
                    (
                        inner.handler.clone(),
                        inner.subagent_id.clone(),
                        inner.pending,
                    )
                };
                match event {
                    ComposerInputEvent::Changed(text) => {
                        if is_pending {
                            return;
                        }
                        shared.borrow_mut().last_synced = Some(text.clone());
                        if let Some(cb) = cb {
                            cb(
                                ComposerAction::Subagent(SubagentAction::SetDraft(
                                    sid,
                                    text.clone(),
                                )),
                                window,
                                cx,
                            );
                        }
                    }
                    ComposerInputEvent::Submit(text) => {
                        if is_pending || text.trim().is_empty() {
                            return;
                        }
                        let Some(cb) = cb else {
                            return;
                        };
                        let need_sync = {
                            let mut inner = shared.borrow_mut();
                            let stale = inner.last_synced.as_deref() != Some(text.as_str());
                            if stale {
                                inner.last_synced = Some(text.clone());
                            }
                            stale
                        };
                        if need_sync {
                            cb(
                                ComposerAction::Subagent(SubagentAction::SetDraft(
                                    sid.clone(),
                                    text.clone(),
                                )),
                                window,
                                cx,
                            );
                        }
                        cb(
                            ComposerAction::Subagent(SubagentAction::Steer(sid)),
                            window,
                            cx,
                        );
                    }
                    ComposerInputEvent::Escape => {
                        window.blur(cx);
                    }
                    _ => {}
                }
            });
            self.0.borrow_mut()._sub = Some(sub);
        }
        if subagent_changed || draft_changed {
            input.update(cx, |inp, cx| {
                if inp.text() == draft && (!subagent_changed || inp.marked_range().is_none()) {
                    return;
                }
                if subagent_changed || inp.marked_range().is_none() {
                    if draft.is_empty() {
                        inp.clear(cx);
                    } else {
                        inp.set_text(draft.to_owned(), cx);
                    }
                }
            });
            self.0.borrow_mut().last_synced = Some(draft.to_owned());
        }
        input
    }
}

impl TriggerBounds {
    pub(crate) fn steer_input_state(&self) -> SteerInputState {
        self.0.borrow().steer_input.clone()
    }

    /// Returns the inline subagent steer [`ComposerInput`], if created.
    pub fn steer_input(&self) -> Option<Entity<ComposerInput>> {
        self.0.borrow().steer_input.input()
    }

    /// Returns `true` while the inline subagent steer [`ComposerInput`] holds focus.
    pub fn steer_input_focused(&self, window: &Window, cx: &App) -> bool {
        self.0.borrow().steer_input.is_focused(window, cx)
    }
}

fn is_plain_escape(ks: &Keystroke) -> bool {
    let m = ks.modifiers;
    ks.key == "escape" && !m.platform && !m.control && !m.alt && !m.shift && !m.function
}

/// Keys consumed while `pending == true` so edits/submits cannot mutate the in-flight
/// draft and editing chords cannot leak to global shortcuts (e.g. `CloseTab`), while
/// `Tab` and unrelated global shortcuts still propagate.
fn is_pending_consumed_key(ks: &Keystroke) -> bool {
    let m = ks.modifiers;
    let key = ks.key.as_str();
    let clear = (m.platform || m.control)
        && !m.alt
        && !m.shift
        && !m.function
        && (key.eq_ignore_ascii_case("u") || (m.platform && key == "backspace"));
    let delete_word = (m.control
        && !m.platform
        && !m.alt
        && !m.shift
        && !m.function
        && (key == "backspace" || key.eq_ignore_ascii_case("w")))
        || (m.alt && !m.platform && !m.control && !m.function && key == "backspace");
    let mutate_cmd = (m.platform || m.control)
        && !m.alt
        && !m.function
        && (key.eq_ignore_ascii_case("v")
            || key.eq_ignore_ascii_case("x")
            || key.eq_ignore_ascii_case("z")
            || (m.control
                && !m.shift
                && (key.eq_ignore_ascii_case("y") || key.eq_ignore_ascii_case("k"))));
    let plain_non_tab = !m.platform && !m.control && !m.alt && key != "tab";
    clear || delete_word || mutate_cmd || plain_non_tab
}

/// Builds the styled outer box for the inline steer input (`29px` min height).
/// When `live_input` is `None` (standalone layout/chrome tests), paints static text/placeholder.
pub(crate) fn build_steer_input_box(
    draft: &str,
    pending: bool,
    is_focused: bool,
    live_input: Option<AnyElement>,
    focus: Option<FocusHandle>,
    theme: &Theme,
) -> Stateful<Div> {
    let border = if is_focused && !pending {
        theme.focus_ring()
    } else {
        theme.border_field()
    };
    let inner = if let Some(el) = live_input {
        div()
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .text_size(px(fs::PORTAL_TYPE_CAPTION_SIZE))
            .line_height(px(lh::PORTAL_BREADCRUMB_LINE))
            .font_weight(Theme::weight_regular())
            .text_color(theme.text_primary())
            .child(el)
    } else {
        let has_text = !draft.is_empty();
        let fg = if has_text {
            theme.text_primary()
        } else {
            theme.text_tertiary()
        };
        let display: SharedString = if has_text {
            SharedString::from(draft.to_owned())
        } else {
            SharedString::new_static(s::AGENTS_STEER_PLACEHOLDER)
        };
        row_flex().flex_1().min_w_0().overflow_hidden().child(
            div()
                .min_w_0()
                .truncate()
                .text_size(px(fs::PORTAL_TYPE_CAPTION_SIZE))
                .line_height(px(lh::PORTAL_BREADCRUMB_LINE))
                .text_color(fg)
                .child(display),
        )
    };

    div()
        .id(SharedString::new_static(STEER_INPUT_BOX_ID))
        .w_full()
        .min_w_0()
        .flex()
        .items_center()
        .min_h(px(SUBAGENT_STEER_INPUT_MIN_H_PX))
        .px(px(10.0))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .bg(theme.field())
        .border_1()
        .border_color(border)
        .when(pending, |el| {
            el.opacity(DISABLED_CONTROL_OPACITY).cursor_default()
        })
        .when(!pending, |el| el.cursor_text())
        .on_mouse_down(MouseButton::Left, move |event, window, cx| {
            stop_mouse_down(event, window, cx);
            if !pending && let Some(fh) = focus.as_ref() {
                window.focus(fh, cx);
            }
        })
        .debug_selector(|| "composer-subagent-steer-input".to_owned())
        .child(inner)
}

/// Builds the [`Element`] mounting the shared single-line [`ComposerInput`] for
/// steering `subagent_id`.
pub(crate) fn build_steer_input(
    subagent_id: String,
    draft: String,
    pending: bool,
    theme: Theme,
    handler: ActionHandler,
) -> AnyElement {
    SteerInput {
        bounds: current_bounds(),
        subagent_id,
        draft,
        pending,
        theme,
        handler,
    }
    .into_any_element()
}

struct SteerInput {
    bounds: Option<TriggerBounds>,
    subagent_id: String,
    draft: String,
    pending: bool,
    theme: Theme,
    handler: ActionHandler,
}

impl Element for SteerInput {
    type RequestLayoutState = AnyElement;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        Some(ElementId::Name(SharedString::new_static(
            STEER_INPUT_ELEMENT_ID,
        )))
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        global_id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let state = if let Some(sink) = self.bounds.as_ref() {
            sink.steer_input_state()
        } else if let Some(gid) = global_id {
            window.with_element_state::<SteerInputState, _>(gid, |prev, _| {
                let st = prev.unwrap_or_default();
                (st.clone(), st)
            })
        } else {
            SteerInputState::default()
        };
        let input = state.sync_and_subscribe(
            &self.subagent_id,
            &self.draft,
            self.pending,
            &self.handler,
            window,
            cx,
        );
        let focus = input.focus_handle(cx);
        let is_focused = focus.is_focused(window);
        let pending = self.pending;
        let boxed = build_steer_input_box(
            &self.draft,
            pending,
            is_focused,
            (!pending).then(|| input.into_any_element()),
            Some(focus.clone()),
            &self.theme,
        );
        let mut child = if pending {
            boxed
                .key_context(wings_ui::text_focus::CONTEXT)
                .track_focus(&focus)
                .on_key_down(|ev: &KeyDownEvent, window, cx| {
                    if is_plain_escape(&ev.keystroke) {
                        window.blur(cx);
                        cx.stop_propagation();
                    } else if is_pending_consumed_key(&ev.keystroke) {
                        cx.stop_propagation();
                    }
                })
                .into_any_element()
        } else {
            boxed.into_any_element()
        };
        let layout_id = child.request_layout(window, cx);
        (layout_id, child)
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        child: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) {
        child.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        child: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        child.paint(window, cx);
    }
}

#[cfg(test)]
#[path = "steer_input_tests.rs"]
mod tests;
