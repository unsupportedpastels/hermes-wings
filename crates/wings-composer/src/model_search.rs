//! Single-line [`ComposerInput`] backing the model picker's search field so it shares
//! paste, copy, cut, select all, caret movement, delete, word delete, undo/redo, and IME
//! with the message box and find bar.

use std::cell::{Cell, RefCell};
use std::fmt;
use std::rc::{Rc, Weak};

#[path = "model_picker_options.rs"]
mod options;
pub(crate) use options::Options;

use gpui::{
    AnyElement, App, AppContext, Bounds, Element, ElementId, Entity, FocusHandle, Focusable,
    GlobalElementId, InspectorElementId, InteractiveElement, IntoElement, KeyDownEvent, Keystroke,
    LayoutId, ParentElement, Pixels, Styled, Subscription, Window, div,
};
use wings_i18n::generated::strings;

use crate::input::{ComposerInput, ComposerInputEvent};
use crate::menus::TriggerBounds;
use crate::menus::model_picker::model_picker_p2::PickerAction;
use crate::model::{ActionHandler, ComposerAction};

#[derive(Default)]
struct ModelSearchInner {
    options: Weak<Options>,
    input: Option<Entity<ComposerInput>>,
    handler: Option<ActionHandler>,
    _sub: Option<Subscription>,
    last_filter: Option<String>,
    last_scope: u64,
}

/// Lazily allocated [`ComposerInput`] stored inside [`TriggerBounds`].
#[derive(Clone, Default)]
pub(crate) struct ModelSearchState(Rc<RefCell<ModelSearchInner>>);

impl fmt::Debug for ModelSearchState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ModelSearchState")
            .field("allocated", &self.0.borrow().input.is_some())
            .finish()
    }
}

impl ModelSearchState {
    pub(crate) fn options(&self) -> Rc<Options> {
        let mut inner = self.0.borrow_mut();
        if let Some(existing) = inner.options.upgrade() {
            return existing;
        }
        let options = Rc::new(Options::for_search(self));
        inner.options = Rc::downgrade(&options);
        options
    }

    pub(crate) fn child_owns_keys(&self) -> bool {
        self.0
            .borrow()
            .options
            .upgrade()
            .is_some_and(|o| o.owns_keys())
    }

    pub(crate) fn input(&self) -> Option<Entity<ComposerInput>> {
        self.0.borrow().input.clone()
    }

    pub(crate) fn ensure_input(&self, cx: &mut App) -> Entity<ComposerInput> {
        if let Some(existing) = self.0.borrow().input.clone() {
            return existing;
        }
        let created = cx.new(|cx| {
            let mut input = ComposerInput::new(strings::SHELL_MODEL_MENU_SEARCH, true, cx);
            input.set_list_owned_keys(true);
            input
        });
        self.0.borrow_mut().input = Some(created.clone());
        created
    }

    pub(crate) fn is_focused(&self, window: &Window, cx: &App) -> bool {
        self.input()
            .is_some_and(|i| i.focus_handle(cx).is_focused(window))
    }

    pub(crate) fn is_composing(&self, window: &Window, cx: &App) -> bool {
        self.input().is_some_and(|i| {
            i.focus_handle(cx).is_focused(window) && i.read(cx).marked_range().is_some()
        })
    }

    fn sync_and_subscribe(
        &self,
        sink: &TriggerBounds,
        filter: &str,
        placeholder: &'static str,
        handler: &ActionHandler,
        window: &mut Window,
        cx: &mut App,
    ) -> Entity<ComposerInput> {
        let input = self.ensure_input(cx);
        let needs_sub = {
            let mut inner = self.0.borrow_mut();
            inner.handler = Some(Rc::clone(handler));
            inner._sub.is_none()
        };
        if needs_sub {
            let shared = Rc::clone(&self.0);
            let sink_for_sub = sink.clone();
            let sub = window.subscribe(&input, cx, move |_, event, window, cx| {
                let Some(cb) = shared.borrow().handler.clone() else {
                    return;
                };
                if let ComposerInputEvent::Changed(text) = event {
                    {
                        let mut inner = shared.borrow_mut();
                        if let Some(options) = inner.options.upgrade() {
                            options.cancel();
                        }
                        inner.last_filter = Some(text.clone());
                    }
                    let action = ComposerAction::SetModelFilter(text.clone());
                    sink_for_sub.sync_live_model_filter(&action);
                    cb(action, window, cx);
                }
            });
            self.0.borrow_mut()._sub = Some(sub);
        }
        let scope = self.options().scope();
        let filter_changed = {
            let inner = self.0.borrow();
            inner.last_scope != scope || inner.last_filter.as_deref() != Some(filter)
        };
        let mut synced = false;
        input.update(cx, |inp, cx| {
            inp.set_list_owned_keys(true);
            inp.set_placeholder(placeholder, cx);
            if inp.text() == filter {
                synced = true;
            } else if filter_changed && inp.marked_range().is_none() {
                inp.set_text(filter.to_owned(), cx);
                synced = true;
            }
        });
        if synced {
            let mut inner = self.0.borrow_mut();
            inner.last_filter = Some(filter.to_owned());
            inner.last_scope = scope;
        }
        input
    }
}

/// Wraps `handler` with the active picker session guard (when bound) and returns
/// a flag set to `true` only when the guard lets the action through.
pub(crate) fn wrap_guarded(
    sink: Option<&TriggerBounds>,
    handler: &ActionHandler,
) -> (ActionHandler, Rc<Cell<bool>>) {
    let fired = Rc::new(Cell::new(false));
    let flag = Rc::clone(&fired);
    let inner = Rc::clone(handler);
    let tracked: ActionHandler = Rc::new(move |act, window, cx| {
        flag.set(true);
        inner(act, window, cx);
    });
    let guarded = match sink {
        Some(s) => s.model_search().options().guarded(&tracked),
        None => tracked,
    };
    (guarded, fired)
}

/// Builds the embedded [`ComposerInput`] element synced to `filter` and `placeholder`.
pub(crate) fn build_model_search_slot(
    sink: &TriggerBounds,
    filter: String,
    placeholder: &'static str,
    filter_open: bool,
    handler: &ActionHandler,
) -> AnyElement {
    ModelSearchSlot {
        sink: sink.clone(),
        filter,
        placeholder,
        filter_open,
        handler: Rc::clone(handler),
        child: None,
    }
    .into_any_element()
}

struct ModelSearchSlot {
    sink: TriggerBounds,
    filter: String,
    placeholder: &'static str,
    filter_open: bool,
    handler: ActionHandler,
    child: Option<AnyElement>,
}

impl Element for ModelSearchSlot {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let input = self.sink.model_search().sync_and_subscribe(
            &self.sink,
            &self.filter,
            self.placeholder,
            &self.handler,
            window,
            cx,
        );
        self.sink.record_model_focus(input.focus_handle(cx));
        let input_for_keys = input.clone();
        let filter_open = self.filter_open;
        let sink = self.sink.clone();
        let (guarded, fired) = wrap_guarded(Some(&sink), &self.handler);
        let options = sink.model_search().options();
        // A pointer press can return focus directly to the input, bypassing ArrowLeft.
        if input.focus_handle(cx).is_focused(window) {
            options.release();
        }
        let mut el = div()
            .w_full()
            .min_w_0()
            .capture_key_down(move |ev: &KeyDownEvent, window, cx| {
                let (at_end, stale) = {
                    let inp = input_for_keys.read(cx);
                    if inp.marked_range().is_some() {
                        return;
                    }
                    let at_end =
                        inp.selected_range().is_empty() && inp.cursor_offset() == inp.text().len();
                    (at_end, !sink.model_filter_matches(inp.text()))
                };
                let Some(action) = captured_picker_key(&ev.keystroke, at_end, filter_open) else {
                    return;
                };
                cx.stop_propagation();
                if stale {
                    return;
                }
                options.cancel();
                let open = matches!(
                    action,
                    ComposerAction::Picker(PickerAction::OpenActiveSubmenu)
                );
                if open && options.awaiting_paint.get() {
                    return;
                }
                fired.set(false);
                guarded(action, window, cx);
                // Read the synchronously updated plan; input and arrows can precede the next paint.
                if open
                    && fired.get()
                    && let Some(key) = sink.keyboard_target()
                {
                    options.enter(key, window, cx);
                }
            })
            .child(input)
            .into_any_element();
        let layout_id = el.request_layout(window, cx);
        self.child = Some(el);
        (layout_id, ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(child) = self.child.as_mut() {
            child.prepaint(window, cx);
        }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(child) = self.child.as_mut() {
            child.paint(window, cx);
        }
    }
}

/// Keys intercepted before [`ComposerInput`] consumes them (modified `Enter` for favorites,
/// `Right` to open options only at a collapsed end-of-query caret).
fn captured_picker_key(ks: &Keystroke, at_end: bool, filter_open: bool) -> Option<ComposerAction> {
    let m = ks.modifiers;
    let no_mod = !m.platform && !m.control && !m.alt && !m.function;
    if !no_mod {
        return None;
    }
    match ks.key.as_str() {
        "enter" if m.shift => Some(ComposerAction::Picker(PickerAction::ToggleActiveFavorite)),
        "right" if !m.shift && at_end && !filter_open => {
            Some(ComposerAction::Picker(PickerAction::OpenActiveSubmenu))
        }
        _ => None,
    }
}

/// Returns `true` when `ks` is a list/menu navigation key that the model picker should still
/// handle after bubbling out of a focused [`ComposerInput`]. Editing keys stay in the input.
pub(crate) fn is_forwarded_picker_key(ks: &Keystroke) -> bool {
    let m = ks.modifiers;
    if m.platform || m.control || m.alt || m.function {
        return false;
    }
    matches!(
        ks.key.as_str(),
        "up" | "down" | "enter" | "escape" if !m.shift || ks.key == "enter"
    )
}

impl TriggerBounds {
    fn keyboard_target(&self) -> Option<String> {
        self.0
            .borrow()
            .model_live_key
            .as_ref()?
            .borrow()
            .keyboard_target()
    }

    pub(crate) fn model_search(&self) -> ModelSearchState {
        self.0.borrow().model_search.clone()
    }

    /// Returns the model picker's search [`ComposerInput`], if created.
    pub fn model_search_input(&self) -> Option<Entity<ComposerInput>> {
        self.0.borrow().model_search.input()
    }

    /// Returns `true` while the model picker's search [`ComposerInput`] holds focus.
    pub fn model_search_focused(&self, window: &Window, cx: &App) -> bool {
        self.0.borrow().model_search.is_focused(window, cx)
    }

    pub(crate) fn model_search_composing(&self, window: &Window, cx: &App) -> bool {
        self.0.borrow().model_search.is_composing(window, cx)
    }

    pub(crate) fn model_filter_matches(&self, text: &str) -> bool {
        self.0
            .borrow()
            .model_live_key
            .as_ref()
            .is_none_or(|live| live.borrow().filter() == text)
    }

    pub(crate) fn model_search_filter_stale(&self, window: &Window, cx: &App) -> bool {
        self.model_search_input().is_some_and(|input| {
            input.focus_handle(cx).is_focused(window)
                && !self.model_filter_matches(input.read(cx).text())
        })
    }

    pub(crate) fn ensure_model_search_focus(&self, cx: &mut App) -> FocusHandle {
        if let Some(existing) = self.0.borrow().model_focus.clone() {
            return existing;
        }
        let search = self.model_search();
        let focus = search.ensure_input(cx).focus_handle(cx);
        self.0.borrow_mut().model_focus = Some(focus.clone());
        focus
    }

    pub(crate) fn record_model_focus(&self, focus: FocusHandle) {
        self.0.borrow_mut().model_focus = Some(focus);
    }

    pub(crate) fn sync_live_model_filter(&self, action: &ComposerAction) {
        let live = self.0.borrow().model_live_key.clone();
        if let Some(live) = live
            && let Ok(mut guard) = live.try_borrow_mut()
        {
            guard.sync_filter_action(action, None);
        }
    }
}
