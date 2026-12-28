//! One cancellable hover handoff per mounted picker. A host can retire the
//! listeners before the next paint, including two menu toggles in one event.
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use gpui::{App, Div, FocusHandle, InteractiveElement, Stateful, Styled, Task, Window};
use wings_ui::Theme;

use crate::menus::TriggerBounds;
use crate::menus::model_picker::model_picker_p2::{
    PickerAction, RowEditCaps, active_submenu_key, build_visible_picker_plan, row_route_id,
};
use crate::model::model_picker_usage::{PickerSession, picker_model_key};
use crate::model::{ActionHandler, ComposerAction, ComposerState, EffortOption};

// Every dispatch checks the owner; only the old frame needs to resolve a
// concrete target again. A routine click never rebuilds the visible plan.
type Validate = dyn Fn(&App, Option<&ComposerAction>) -> bool;

thread_local! {
    // Bumped on UI-thread filter/sort/mode mutations so held clicks verify
    // target presence before the next paint without penalizing routine clicks.
    static PLAN_REV: Cell<u64> = const { Cell::new(0) };
}

fn current_plan_rev() -> u64 {
    PLAN_REV.with(Cell::get)
}

fn service_tier_supported(
    state: &ComposerState,
    caps: &RowEditCaps,
    active: bool,
    tier: Option<&str>,
) -> bool {
    let current = if active {
        state.model_picker.p2.active_service_tier.as_deref()
    } else {
        caps.saved_service_tier.as_deref()
    };
    let fast_on = current == Some("priority")
        || (active && state.options.contains(&EffortOption::Fast(true)));
    let ultrafast_on = current == Some("ultrafast")
        || (active && state.options.contains(&EffortOption::Ultrafast(true)));
    match tier {
        Some("priority") => caps.fast_param,
        Some("ultrafast") => caps.ultrafast,
        Some("normal") => (caps.fast_param && fast_on) || (caps.ultrafast && ultrafast_on),
        _ => false,
    }
}

impl TriggerBounds {
    /// Bind painted controls to this opening even if no closed frame is painted.
    pub fn begin_picker_session(
        &self,
        validate: impl Fn(&App, Option<&ComposerAction>) -> bool + 'static,
    ) -> PickerSession {
        let session = PickerSession(self.model_search().options());
        session.retire();
        // The normal mount sentinel never unmounts on a same-frame reopen.
        session.0.refocus.set(self.is_model_open());
        session.0.validate.replace(Some(Box::new(validate)));
        session
    }
}

impl PickerSession {
    pub fn retire(&self) {
        self.0.cancel();
        self.0.awaiting_paint.set(true);
        self.0.refocus.set(self.0.owns_keys());
        self.0.release();
        self.0.scope.set(self.0.scope.get().wrapping_add(1));
    }

    /// Capture the first typed result before replacing the catalog. Arrowed
    /// targets already have keys, and a missing key must stay missing.
    pub fn pin_search_target(&self, state: &mut ComposerState) {
        if !state.model_filter.trim().is_empty() && state.model_picker.p2.active_row_key.is_none() {
            let plan = build_visible_picker_plan(state);
            let key = plan.rows.first().map(|row| row.key.clone());
            state.model_picker.p2.active_row_key = key;
            state.model_picker.p2.active_row_cursor = state.model_cursor;
        }
    }

    /// A local favorites or provider change can hide a row without replacing the catalog.
    pub fn rows_changed(&self, state: &mut ComposerState) {
        self.0.cancel();
        if let Some(key) = &state.model_picker.p2.open_submenu_key
            && !build_visible_picker_plan(state).has_submenu(key)
        {
            state.model_picker.p2.open_submenu_key = None;
        }
        self.0.rows_changed.set(true);
    }

    pub fn reconcile(&self, state: &mut ComposerState, present: impl Fn(&str) -> bool) {
        self.0.awaiting_paint.set(true);
        let open = state.model_picker.p2.open_submenu_key.as_deref();
        let pending = self
            .0
            .pending
            .borrow()
            .as_ref()
            .and_then(|(k, _)| k.clone());
        if pending.is_some_and(|key| !present(&key)) {
            self.0.cancel();
        }
        if open.is_some_and(|key| !present(key)) {
            state.model_picker.p2.open_submenu_key = None;
            self.0.refocus.set(self.0.owns_keys());
            self.0.release();
        }
    }
}

impl ComposerState {
    fn has_picker_route(&self, provider: &str, id: &str) -> bool {
        let plan = build_visible_picker_plan(self);
        // A stand-in shows the family but commits its exact serving variant.
        !plan.edit_mode
            && plan.families().any(|row| {
                row.slug.trim().eq_ignore_ascii_case(provider.trim())
                    && row_route_id(self, row.slug, row.model) == id
            })
    }

    /// Recheck the old listener when projection ran before a new frame could be drawn.
    pub fn picker_target_present(&self, action: &ComposerAction) -> bool {
        use ComposerAction as A;
        use PickerAction as P;
        let p2 = &self.model_picker.p2;
        let (provider, id) = match action {
            A::Picker(P::OpenActiveSubmenu) => return active_submenu_key(self).is_some(),
            A::Picker(P::ReconnectProvider(slug)) => {
                let target = slug.trim();
                return !target.is_empty()
                    && !p2.edit_mode
                    && build_visible_picker_plan(self)
                        .expired
                        .iter()
                        .any(|e| e.slug.trim().eq_ignore_ascii_case(target));
            }
            A::Picker(P::SubmitCustomModel { provider, id }) => {
                let target = provider.trim();
                let model = id.trim();
                let plan = build_visible_picker_plan(self);
                return !target.is_empty()
                    && plan.custom_slug.as_deref() == Some(model)
                    && plan
                        .custom_targets
                        .iter()
                        .any(|(slug, _)| slug.trim().eq_ignore_ascii_case(target));
            }
            A::Picker(P::ToggleModelVisibility { provider, id }) => {
                let key = picker_model_key(provider, id);
                return p2.edit_mode
                    && build_visible_picker_plan(self)
                        .rows
                        .iter()
                        .any(|row| row.key == key);
            }
            A::ToggleModelFavorite { provider, id } => (provider, id),
            A::SelectModelFrom { provider, id } => return self.has_picker_route(provider, id),
            A::SelectModel(id) => return self.has_picker_route("", id),
            A::Picker(P::SetRowPreset {
                provider,
                id,
                active,
                patch,
            }) => {
                let key = picker_model_key(provider, id);
                let caps = p2.options_for(&key);
                return p2.open_submenu_key.as_deref() == Some(&key)
                    && *active
                        == crate::menus::model_picker_sub::is_submenu_row_active(
                            self, provider, id, &caps,
                        )
                    && if patch.thinking.is_some() {
                        caps.reasoning && caps.can_disable_reasoning
                    } else if let Some(Some(level)) = &patch.effort {
                        caps.declared_effort_choices()
                            .iter()
                            .any(|l| l.wire_name() == level)
                    } else if patch.extended_context.is_some() {
                        caps.context_variant_id.is_some()
                    } else if patch.daybreak.is_some() {
                        caps.daybreak
                    } else if patch.fast_variant.is_some() {
                        caps.fast_variant_id.is_some()
                    } else if let Some(tier) = &patch.service_tier {
                        service_tier_supported(self, &caps, *active, tier.as_deref())
                    } else {
                        false
                    };
            }
            _ => return true,
        };
        let plan = build_visible_picker_plan(self);
        !plan.edit_mode && plan.has_submenu(&picker_model_key(provider, id))
    }
}

#[derive(Default)]
pub(crate) struct Options {
    search: std::rc::Weak<RefCell<super::ModelSearchInner>>,
    scope: Cell<u64>,
    pub(crate) awaiting_paint: Cell<bool>,
    rows_changed: Cell<bool>,
    painted_rev: Cell<u64>,
    validate: RefCell<Option<Box<Validate>>>,
    pending: RefCell<Option<(Option<String>, Task<()>)>>,
    keyboard: RefCell<Option<(String, FocusHandle)>>,
    cursor: Cell<Option<&'static str>>,
    refocus: Cell<bool>,
}

impl Options {
    pub(super) fn for_search(search: &super::ModelSearchState) -> Self {
        Self {
            search: Rc::downgrade(&search.0),
            ..Self::default()
        }
    }

    // IME commits change the editor before its Changed event updates the plan.
    fn search_ready(&self, cx: &App) -> bool {
        let Some(search) = self.search.upgrade() else {
            return true;
        };
        let search = search.borrow();
        let (Some(input), Some(filter)) = (&search.input, &search.last_filter) else {
            return true;
        };
        let input = input.read(cx);
        input.marked_range().is_none() && input.text() == filter
    }

    pub(crate) fn restore_search(
        self: &Rc<Self>,
        sink: &TriggerBounds,
        window: &mut Window,
        cx: &mut App,
    ) {
        if self.refocus.replace(false)
            && let Some(focus) = sink.model_focus()
        {
            let scope = self.scope();
            let options = self.clone();
            let sink = sink.clone();
            window.defer(cx, move |w, cx| {
                if options.scope() == scope && sink.is_model_open() && !options.owns_keys() {
                    w.focus(&focus, cx);
                }
            });
        }
    }

    pub(crate) fn note_view_changed() {
        PLAN_REV.with(|rev| rev.set(rev.get().wrapping_add(1)));
    }

    fn needs_target_check(&self) -> bool {
        self.awaiting_paint.get()
            || self.rows_changed.get()
            || self.painted_rev.get() != current_plan_rev()
    }

    fn allows(&self, scope: u64, cx: &App, action: Option<&ComposerAction>) -> bool {
        scope == self.scope()
            && self.search_ready(cx)
            && self
                .validate
                .borrow()
                .as_ref()
                .is_some_and(|check| check(cx, action))
    }

    pub(crate) fn scope(&self) -> u64 {
        self.scope.get()
    }

    pub(crate) fn guarded(self: &Rc<Self>, handler: &ActionHandler) -> ActionHandler {
        if self.validate.borrow().is_none() {
            return handler.clone();
        }
        let scope = self.scope();
        let weak = Rc::downgrade(self);
        let handler = handler.clone();
        Rc::new(move |action, window, cx| {
            let Some(options) = weak.upgrade() else {
                return;
            };
            let check = options.needs_target_check().then_some(&action);
            if options.allows(scope, cx, check) {
                handler(action, window, cx);
            }
        })
    }

    /// Runs `first` only while its captured target is valid, then `second` only
    /// while the same opening and owner stay active (skipping target re-lookup
    /// because `first` may have just cleared the filter that produced it).
    pub(crate) fn guarded_pair(
        self: &Rc<Self>,
        handler: &ActionHandler,
    ) -> impl Fn(ComposerAction, ComposerAction, &mut Window, &mut App) -> bool + 'static + use<>
    {
        let guarded = self.validate.borrow().is_some();
        let scope = self.scope();
        let weak = Rc::downgrade(self);
        let handler = handler.clone();
        move |first, second, window, cx| {
            if !guarded {
                handler(first, window, cx);
                handler(second, window, cx);
                return true;
            }
            let Some(options) = weak.upgrade() else {
                return false;
            };
            let check = options.needs_target_check().then_some(&first);
            if !options.allows(scope, cx, check) {
                return false;
            }
            handler(first, window, cx);
            if !options.allows(scope, cx, None) {
                return false;
            }
            handler(second, window, cx);
            true
        }
    }

    pub(crate) fn plain_row(
        self: &Rc<Self>,
        row: Stateful<Div>,
        handler: &ActionHandler,
        open: bool,
    ) -> Stateful<Div> {
        let options = self.clone();
        let handler = handler.clone();
        row.on_mouse_move(move |_, window, cx| {
            if open {
                options.hover(None, &handler, window, cx);
            } else {
                options.cancel();
            }
        })
    }

    pub(crate) fn cancel(&self) {
        self.pending.borrow_mut().take();
    }

    pub(crate) fn leave(&self, key: &str) {
        if self
            .pending
            .borrow()
            .as_ref()
            .is_some_and(|(k, _)| k.as_deref() == Some(key))
        {
            self.cancel();
        }
    }

    pub(crate) fn hover(
        self: &Rc<Self>,
        key: Option<&str>,
        handler: &ActionHandler,
        window: &mut Window,
        cx: &mut App,
    ) {
        if self
            .pending
            .borrow()
            .as_ref()
            .is_some_and(|(k, _)| k.as_deref() == key)
        {
            return;
        }
        let weak = Rc::downgrade(self);
        let handler = handler.clone();
        let task = window.spawn(cx, async move |cx| {
            cx.background_executor()
                .timer(Duration::from_millis(100))
                .await;
            let _ = cx.update(|window, cx| {
                let Some(options) = weak.upgrade() else {
                    return;
                };
                let Some((target, _task)) = options.pending.borrow_mut().take() else {
                    return;
                };
                let action = target.map_or(PickerAction::CloseSubmenu, PickerAction::OpenSubmenu);
                handler(ComposerAction::Picker(action), window, cx);
            });
        });
        self.pending.replace(Some((key.map(str::to_owned), task)));
    }

    pub(crate) fn enter(&self, key: String, window: &mut Window, cx: &mut App) {
        self.cancel();
        let focus = cx.focus_handle();
        self.cursor.set(None);
        window.focus(&focus, cx);
        self.keyboard.replace(Some((key, focus)));
    }

    pub(crate) fn release(&self) {
        self.keyboard.borrow_mut().take();
    }

    pub(crate) fn owns_keys(&self) -> bool {
        self.keyboard.borrow().is_some()
    }

    pub(crate) fn sync(&self, open: Option<&str>) {
        self.awaiting_paint.set(false);
        self.rows_changed.set(false);
        self.painted_rev.set(current_plan_rev());
        if self
            .keyboard
            .borrow()
            .as_ref()
            .is_some_and(|(key, _)| Some(key.as_str()) != open)
        {
            self.release();
            self.refocus.set(true);
        }
    }

    pub(crate) fn decorate(
        &self,
        row: Stateful<Div>,
        id: &'static str,
        theme: &Theme,
    ) -> Stateful<Div> {
        if !self.owns_keys() {
            return row;
        }
        // Pin the first option on entry. A removed effort has no replacement
        // until the user explicitly navigates to another control.
        if self.cursor.get().is_none() {
            self.cursor.set(Some(id));
        }
        if self.cursor.get() == Some(id) {
            row.bg(theme.floating_hover())
        } else {
            row
        }
    }

    pub(crate) fn bind(
        self: &Rc<Self>,
        surface: Div,
        actions: Vec<(&'static str, ComposerAction)>,
        search: Option<FocusHandle>,
        handler: &ActionHandler,
    ) -> Div {
        let keep = self.clone();
        let surface = surface.on_mouse_move(move |_, _, _| keep.cancel());
        let Some((_, focus)) = self.keyboard.borrow().clone() else {
            return surface;
        };
        let nav = self.clone();
        let scope = self.scope();
        let activate = self.guarded(handler);
        let handler = handler.clone();
        surface
            .track_focus(&focus)
            .on_key_down(move |event, window, cx| {
                cx.stop_propagation();
                let key = &event.keystroke;
                // A stale catalog can prevent a write, never trap the keyboard.
                // A retired listener must not dismiss a replacement opening.
                if nav.scope() != scope
                    || !focus.is_focused(window)
                    || key.modifiers != gpui::Modifiers::none()
                {
                    return;
                }
                let last = actions.len().saturating_sub(1);
                let current = actions
                    .iter()
                    .position(|(id, _)| Some(*id) == nav.cursor.get());
                let select = |idx| nav.cursor.set(actions.get(idx).map(|&(id, _)| id));
                match key.key.as_str() {
                    "left" => {
                        nav.release();
                        handler(
                            ComposerAction::Picker(PickerAction::CloseSubmenu),
                            window,
                            cx,
                        );
                        if let Some(search) = &search {
                            window.focus(search, cx);
                        }
                    }
                    "escape" => {
                        nav.release();
                        handler(ComposerAction::DismissMenu, window, cx);
                        handler(ComposerAction::Focus, window, cx);
                    }
                    "enter" | "space" => {
                        if let Some((_, action)) = current.and_then(|idx| actions.get(idx)) {
                            activate(action.clone(), window, cx);
                        }
                    }
                    "up" => select(current.map_or(last, |i| i.saturating_sub(1))),
                    "down" => select(current.map_or(0, |i| (i + 1).min(last))),
                    "home" => select(0),
                    "end" => select(last),
                    _ => return,
                }
                window.refresh();
            })
    }
}
