//! Deferred floating popover menus for the Portal composer (Effort, Model, More).
//!
//! Every popover wraps its surface in `wings_ui::z_order::deferred_layer(..., POPOVER)` with
//! `.occlude()` so the composer border and focus edge never paint over the menu.

use std::cell::RefCell;
use std::rc::Rc;
use wings_ui::scale::{design, px};

#[cfg(test)]
use gpui::Stateful;
use gpui::{
    Anchor, App, Bounds, Deferred, Div, FocusHandle, InteractiveElement, MouseButton,
    MouseDownEvent, ParentElement, Pixels, Point, ScrollHandle, SharedString, Styled, Window,
    anchored, div, point, relative,
};
use wings_i18n::generated::strings;
#[cfg(test)]
use wings_icons::generated::Icon;
#[cfg(test)]
use wings_tokens::generated::radius;
use wings_tokens::generated::{colors, font_size, line_height_px};
use wings_ui::Theme;
use wings_ui::controls::{BadgeStyle, BadgeTone, badge};
#[cfg(test)]
use wings_ui::menu::menu_row;
use wings_ui::menu::{deferred_anchored_menu, deferred_attached_menu, menu_heading};
use wings_ui::z_order;

use crate::model::{
    ActionHandler, ComposerAction, ComposerMenu, ComposerState, EffortOption, ModelOption,
    effort_pill_label,
};

#[path = "grown.rs"]
pub(crate) mod grown;
#[path = "model_picker.rs"]
pub(crate) mod model_picker;
#[path = "model_picker_render.rs"]
pub(crate) mod model_picker_render;
#[path = "model_picker_sub.rs"]
pub(crate) mod model_picker_sub;
pub use crate::model::model_picker_usage::{
    MODEL_MENU_COMPACT_ROW_HEIGHT, MODEL_MENU_MIN_LIST_HEIGHT, model_menu_list_max_height,
};

/// Catalog model picker popover width (`26rem` / `416px`,
/// `519585b` `portal-floating.css:518`).
pub const MODEL_MENU_WIDTH: f32 = 416.0;
/// Maximum width of the model picker filter bar (`26rem` / `416px`).
pub const MODEL_FILTER_MAX_WIDTH: f32 = 416.0;
/// Effort popover width (`14rem` / `224px`, matching `519585b` Portal menu floor).
pub(crate) const EFFORT_MENU_WIDTH: f32 = 224.0;
/// Maximum scrollable height of the model catalog list (`320px`).
pub const MODEL_MENU_MAX_LIST_HEIGHT: f32 = 320.0;
/// Minimum height of model picker catalog and footer rows (`2.25rem` / `36px`,
/// `519585b` `portal-floating.css:531`).
#[cfg(test)]
pub(crate) const MODEL_MENU_ROW_HEIGHT: f32 = 36.0;
/// Height of the model picker search field and filter trigger (`2.5rem` / `40px`,
/// `519585b` `model-picker-filters.css:35, 75`).
pub(crate) const MODEL_FILTER_CONTROL_HEIGHT: f32 = 40.0;
/// Minimum width of the model picker `Filter` trigger (`96px`,
/// `519585b` `model-picker-filters.css:76`).
pub(crate) const MODEL_FILTER_BUTTON_MIN_WIDTH: f32 = 96.0;
/// Vertical gap separating an opened menu from its trigger button (`8px`,
/// `sideOffset={8}` in `model-pill.tsx:249` and `reasoning-pill.tsx:96`).
const MENU_GAP_PX: f32 = 8.0;
/// Minimum margin kept between a snapped popover and the window edge (`8px`).
const MENU_VIEWPORT_MARGIN_PX: f32 = 8.0;

/// Optional positioning hint for a composer popover menu.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum MenuAnchor {
    /// Anchor relative to the layout origin where the deferred menu is mounted.
    #[default]
    InPlace,
    /// Anchor to explicit window-space coordinates.
    Point(Point<Pixels>),
    /// Attach to a trigger element's window-space bounds with automatic flip.
    Bounds(Bounds<Pixels>),
}

/// Optional per-menu trigger bounds passed to [`crate::view::render_composer_with_anchors`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ComposerAnchors {
    pub effort: MenuAnchor,
    pub model: MenuAnchor,
    pub more: MenuAnchor,
    pub attach: MenuAnchor,
}

/// Responsive inline-size thresholds for `[data-slot='composer-surface']`
/// (`519585b` `portal-composer.css:311, 1763, 1783`).
pub(crate) const COMPOSER_NARROW_WIDTH_PX: f32 = 520.0;
pub(crate) const COMPOSER_STACK_WIDTH_PX: f32 = 380.0;
pub(crate) const COMPOSER_TIGHT_PAD_WIDTH_PX: f32 = 320.0;

/// Responsive layout tier derived from the composer surface's measured inline
/// content width (`container: portal-composer / inline-size`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ComposerWidthTier {
    /// Content width `> 520px` (or not yet measured).
    #[default]
    Wide,
    /// `380px < width <= 520px`: folds effort pill and voice options chevron into `…`.
    Narrow,
    /// `320px < width <= 380px`: also stacks the field above `add . tools`.
    Stacked,
    /// `width <= 320px`: also applies `8px` (`0.5rem`) inline fade padding.
    Tight,
}

impl ComposerWidthTier {
    pub(crate) fn from_width(width_px: Option<f32>) -> Self {
        let Some(w) = width_px.filter(|v| v.is_finite() && *v > 0.0) else {
            return Self::Wide;
        };
        if w <= COMPOSER_TIGHT_PAD_WIDTH_PX {
            Self::Tight
        } else if w <= COMPOSER_STACK_WIDTH_PX {
            Self::Stacked
        } else if w <= COMPOSER_NARROW_WIDTH_PX {
            Self::Narrow
        } else {
            Self::Wide
        }
    }

    pub(crate) const fn folds_secondary(self) -> bool {
        !matches!(self, Self::Wide)
    }

    pub(crate) const fn stacks_body(self) -> bool {
        matches!(self, Self::Stacked | Self::Tight)
    }

    pub(crate) const fn has_tight_pad(self) -> bool {
        matches!(self, Self::Tight)
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct TriggerBoundsInner {
    anchors: ComposerAnchors,
    container_width_px: Option<f32>,
    pub(crate) model_focus: Option<FocusHandle>,
    pub(crate) model_search: crate::model_search::ModelSearchState,
    pub(crate) steer_input: crate::steer_input::SteerInputState,
    draft_input: Option<gpui::WeakEntity<crate::ComposerInput>>,
    editor_scroll: ScrollHandle,
    model_scroll: ScrollHandle,
    model_open: bool,
    model_has_active: bool,
    model_active_closes: bool,
    last_model_active: Option<usize>,
    pub(crate) model_live_key: Option<crate::live_key::SharedLiveKeyState>,
    model_sub_bounds: Option<(String, Bounds<Pixels>)>,
    model_sub_surface_bounds: Option<(String, Bounds<Pixels>)>,
    model_menu_width_px: Option<f32>,
    grown: grown::Grown,
}

fn is_valid_trigger_bounds(bounds: Bounds<Pixels>) -> bool {
    let (ox, oy) = (design(bounds.origin.x), design(bounds.origin.y));
    let (w, h) = (design(bounds.size.width), design(bounds.size.height));
    [ox, oy, w, h, ox + w, oy + h]
        .into_iter()
        .all(f32::is_finite)
        && w >= 0.0
        && h >= 0.0
}

/// Shared store of the last painted trigger bounds, the composer's content width, and whether
/// the draft has its own row.
#[derive(Clone, Debug, Default)]
pub struct TriggerBounds(pub(crate) Rc<RefCell<TriggerBoundsInner>>);

/// GPUI remembers mouse-down by element ID, then calls the next frame's listener.
/// Bind that state to the editor incarnation, and stop in capture (before GPUI
/// arms the click) if the live editor is composing, even on an old frame.
pub(crate) fn draft_control(
    mut base: gpui::Stateful<Div>,
    slot: &'static str,
    bounds: Option<&TriggerBounds>,
) -> gpui::Stateful<Div> {
    let Some(input) = bounds.and_then(|b| b.0.borrow().draft_input.clone()) else {
        return base;
    };
    base.interactivity().element_id = Some((slot, input.entity_id()).into());
    base.capture_any_mouse_down(move |event, window, cx| {
        if event.button == MouseButton::Left
            && input
                .upgrade()
                .is_none_or(|i| i.read(cx).marked_range().is_some())
        {
            window.prevent_default();
            cx.stop_propagation();
        }
    })
}

impl TriggerBounds {
    /// Identifies the live editor for Send, completion rows and the inline hint.
    pub fn bind_draft_input(&self, input: &gpui::Entity<crate::ComposerInput>) {
        self.0.borrow_mut().draft_input = Some(input.downgrade());
    }

    /// Creates an empty [`TriggerBounds`] store (all menus default to [`MenuAnchor::InPlace`]).
    pub fn new() -> Self {
        Self::default()
    }

    /// Stores the measured window-space `bounds` for `menu`'s trigger button.
    pub fn record(&self, menu: ComposerMenu, bounds: Bounds<Pixels>) {
        if !is_valid_trigger_bounds(bounds) {
            return;
        }
        let (mut inner, at) = (self.0.borrow_mut(), MenuAnchor::Bounds(bounds));
        match menu {
            ComposerMenu::Effort => inner.anchors.effort = at,
            ComposerMenu::Model => inner.anchors.model = at,
            ComposerMenu::More | ComposerMenu::Voice => inner.anchors.more = at,
            ComposerMenu::Attach => inner.anchors.attach = at,
            ComposerMenu::None | ComposerMenu::Context => {}
        }
    }

    /// Records the composer's content width; `true` when its [`ComposerWidthTier`] changed.
    pub(crate) fn record_container_width(&self, width_px: f32) -> bool {
        if !width_px.is_finite() || width_px <= 0.0 {
            return false;
        }
        let mut inner = self.0.borrow_mut();
        let prev = ComposerWidthTier::from_width(inner.container_width_px);
        inner.container_width_px = Some(width_px);
        ComposerWidthTier::from_width(inner.container_width_px) != prev
    }

    /// Returns the active responsive layout tier from the last measured width.
    pub(crate) fn width_tier(&self) -> ComposerWidthTier {
        ComposerWidthTier::from_width(self.0.borrow().container_width_px)
    }

    /// Returns the recorded window-space bounds of the model trigger pill, if any.
    pub fn model_trigger_bounds(&self) -> Option<Bounds<Pixels>> {
        match self.0.borrow().anchors.model {
            MenuAnchor::Bounds(b) => Some(b),
            MenuAnchor::InPlace | MenuAnchor::Point(_) => None,
        }
    }

    /// Returns a snapshot of the recorded [`ComposerAnchors`].
    pub fn anchors(&self) -> ComposerAnchors {
        self.0.borrow().anchors
    }

    /// Returns the allocated model-picker [`FocusHandle`], if created.
    pub fn model_focus(&self) -> Option<FocusHandle> {
        self.0.borrow().model_focus.clone()
    }

    pub(crate) fn ensure_model_focus(&self, cx: &mut App) -> FocusHandle {
        self.ensure_model_search_focus(cx)
    }

    pub(crate) fn editor_scroll(&self) -> ScrollHandle {
        self.0.borrow().editor_scroll.clone()
    }

    pub(crate) fn model_scroll(&self) -> ScrollHandle {
        self.0.borrow().model_scroll.clone()
    }

    pub(crate) fn set_model_open(&self, open: bool) {
        let mut inner = self.0.borrow_mut();
        inner.model_open = open;
        if !open {
            inner.model_active_closes = false;
            inner.last_model_active = None;
            inner.model_live_key = None;
            inner.model_sub_bounds = None;
            inner.model_sub_surface_bounds = None;
        }
    }

    pub(crate) fn record_model_sub_bounds(&self, key: &str, bounds: Bounds<Pixels>) {
        if is_valid_trigger_bounds(bounds) {
            self.0.borrow_mut().model_sub_bounds = Some((key.to_owned(), bounds));
        }
    }

    pub(crate) fn model_sub_bounds_for(&self, key: &str) -> Option<Bounds<Pixels>> {
        self.0
            .borrow()
            .model_sub_bounds
            .as_ref()
            .filter(|(k, _)| k == key)
            .map(|(_, b)| *b)
    }

    pub(crate) fn record_model_sub_surface_bounds(&self, key: &str, bounds: Bounds<Pixels>) {
        if is_valid_trigger_bounds(bounds) {
            self.0.borrow_mut().model_sub_surface_bounds = Some((key.to_owned(), bounds));
        }
    }

    pub(crate) fn clear_model_sub_surface_bounds(&self) {
        self.0.borrow_mut().model_sub_surface_bounds = None;
    }

    pub(crate) fn model_sub_surface_bounds_for(&self, key: &str) -> Option<Bounds<Pixels>> {
        self.0
            .borrow()
            .model_sub_surface_bounds
            .as_ref()
            .filter(|(k, _)| k == key)
            .map(|(_, b)| *b)
    }

    pub(crate) fn record_model_menu_width(&self, width_px: f32) {
        if width_px.is_finite() && width_px > 0.0 {
            self.0.borrow_mut().model_menu_width_px = Some(width_px);
        }
    }

    pub(crate) fn is_model_menu_narrow(&self) -> bool {
        self.0
            .borrow()
            .model_menu_width_px
            .is_some_and(|w| w <= model_picker::model_picker_p2::MODEL_PICKER_NARROW_WIDTH_PX)
    }

    pub(crate) fn is_model_open(&self) -> bool {
        self.0.borrow().model_open
    }

    pub(crate) fn set_model_has_active(&self, active: bool) {
        let mut inner = self.0.borrow_mut();
        inner.model_has_active = active;
        inner.model_active_closes = active;
    }

    pub(crate) fn set_model_active_closes(&self, closes: bool) {
        self.0.borrow_mut().model_active_closes = closes;
    }

    pub(crate) fn model_active_closes(&self) -> bool {
        self.0.borrow().model_active_closes
    }

    pub(crate) fn model_has_active(&self) -> bool {
        self.0.borrow().model_has_active
    }

    pub(crate) fn set_model_live_key(&self, live: Option<crate::live_key::SharedLiveKeyState>) {
        self.0.borrow_mut().model_live_key = live;
    }

    pub(crate) fn sync_model_live_key(&self, act: &ComposerAction) {
        let live = self.0.borrow().model_live_key.clone();
        if let Some(live) = live {
            live.borrow_mut().sync_filter_action(act, Some(self));
        }
    }

    #[cfg(test)]
    pub(crate) fn model_live_key(&self) -> Option<crate::live_key::SharedLiveKeyState> {
        self.0.borrow().model_live_key.clone()
    }

    pub(crate) fn should_scroll_model_to(&self, active: Option<usize>) -> bool {
        let mut inner = self.0.borrow_mut();
        let changed = inner.last_model_active != active;
        inner.last_model_active = active;
        changed && active.is_some()
    }

    /// Clears all recorded trigger bounds back to [`MenuAnchor::InPlace`].
    pub fn clear(&self) {
        *self.0.borrow_mut() = TriggerBoundsInner::default();
    }
}

pub(crate) fn bind_trigger_bounds(
    wrapper: Div,
    menu: ComposerMenu,
    sink: Option<&TriggerBounds>,
) -> Div {
    let Some(sink) = sink.cloned() else {
        return crate::menu_nav::wrap_trigger(menu, wrapper);
    };
    let bound = wrapper.on_children_prepainted(move |children, _, _| {
        if let Some(&bounds) = children.first() {
            sink.record(menu, bounds);
        }
    });
    crate::menu_nav::wrap_trigger(menu, bound)
}

pub(crate) use crate::toolbar::FocusRing;

pub(crate) fn dismiss_on_outside(
    handler: &ActionHandler,
) -> impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static {
    let handler = Rc::clone(handler);
    move |_, window, cx| {
        if !wings_ui::field_menu::is_open(window, cx) {
            handler(ComposerAction::DismissMenu, window, cx);
        }
    }
}

/// Returns `true` when `pos` falls outside the optional attached submenu and trigger bounds.
pub(crate) fn should_dismiss_outside(
    pos: Point<Pixels>,
    excluded: Option<Bounds<Pixels>>,
    trigger: Option<Bounds<Pixels>>,
) -> bool {
    !excluded.is_some_and(|b| b.contains(&pos)) && !trigger.is_some_and(|b| b.contains(&pos))
}

/// Returns `true` when an outside press should dismiss the model picker (skipping the
/// attached submenu and left presses on the model trigger pill).
pub(crate) fn should_dismiss_model_press(
    pos: Point<Pixels>,
    button: MouseButton,
    sink: Option<&TriggerBounds>,
    open_submenu_key: Option<&str>,
) -> bool {
    let sub = sink
        .zip(open_submenu_key)
        .and_then(|(s, k)| s.model_sub_surface_bounds_for(k));
    let trig = (button == MouseButton::Left)
        .then(|| sink.and_then(TriggerBounds::model_trigger_bounds))
        .flatten();
    should_dismiss_outside(pos, sub, trig)
}

/// Dismisses the model picker and restores composer focus on an outside press,
/// excluding the attached submenu and left presses on the trigger pill.
pub(crate) fn dismiss_model_on_outside(
    handler: &ActionHandler,
    sink: Option<TriggerBounds>,
    open_submenu_key: Option<String>,
) -> impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static {
    let handler = Rc::clone(handler);
    move |ev, window, cx| {
        if wings_ui::field_menu::is_open(window, cx) {
            return;
        }
        let key = open_submenu_key.as_deref();
        if should_dismiss_model_press(ev.position, ev.button, sink.as_ref(), key) {
            handler(ComposerAction::DismissMenu, window, cx);
            handler(ComposerAction::Focus, window, cx);
        }
    }
}

/// Returns `true` when dispatching `action` from a picker row should restore composer focus.
pub(crate) fn should_restore_focus_for_action(action: &ComposerAction) -> bool {
    match action {
        ComposerAction::SelectModel(_) | ComposerAction::SelectModelFrom { .. } => true,
        ComposerAction::Picker(p) => model_picker::model_picker_p2::picker_action_closes_menu(p),
        _ => false,
    }
}

pub(crate) fn model_row_action_handler(handler: &ActionHandler) -> ActionHandler {
    let inner = Rc::clone(handler);
    Rc::new(move |action, window, cx| {
        let restore = should_restore_focus_for_action(&action);
        inner(action, window, cx);
        if restore {
            inner(ComposerAction::Focus, window, cx);
        }
    })
}

pub(crate) fn wrap_deferred_popover(
    anchor: MenuAnchor,
    menu_corner: Anchor,
    target_corner: Anchor,
    offset: Point<Pixels>,
    surface: Div,
) -> Deferred {
    match anchor {
        MenuAnchor::Bounds(bounds) => deferred_attached_menu(
            bounds,
            target_corner,
            menu_corner,
            Some(offset),
            surface,
            z_order::POPOVER,
        ),
        MenuAnchor::Point(pos) => {
            deferred_anchored_menu(menu_corner, pos, Some(offset), surface, z_order::POPOVER)
        }
        MenuAnchor::InPlace => z_order::deferred_layer(
            anchored()
                .anchor(menu_corner)
                .offset(offset)
                .snap_to_window_with_margin(px(MENU_VIEWPORT_MARGIN_PX))
                .child(div().occlude().child(surface)),
            z_order::POPOVER,
        ),
    }
}

/// Renders the Effort/Options popover anchored above the effort trigger pill.
pub fn render_effort_menu(
    state: &ComposerState,
    theme: &Theme,
    on_action: impl Fn(ComposerAction, &mut Window, &mut App) + 'static,
) -> Deferred {
    render_effort_menu_anchored(state, MenuAnchor::InPlace, theme, on_action)
}

/// Renders the Effort/Options popover with an explicit [`MenuAnchor`].
pub fn render_effort_menu_anchored(
    state: &ComposerState,
    anchor: MenuAnchor,
    theme: &Theme,
    on_action: impl Fn(ComposerAction, &mut Window, &mut App) + 'static,
) -> Deferred {
    let handler: ActionHandler = Rc::new(on_action);
    render_effort_menu_with_handler(state, anchor, theme, &handler)
}

pub(crate) fn render_effort_menu_with_handler(
    state: &ComposerState,
    anchor: MenuAnchor,
    theme: &Theme,
    handler: &ActionHandler,
) -> Deferred {
    let surface = build_effort_menu_surface(state, theme, handler);
    wrap_deferred_popover(
        anchor,
        Anchor::BottomRight,
        Anchor::TopRight,
        point(px(0.0), px(-MENU_GAP_PX)),
        surface,
    )
}

/// Builds `Effort · <Model>` (`28e866ada7` `reasoning-menu-panel.tsx:59-65`): its explicit
/// `data-slot="reasoning-menu-context"` overrides `dropdown-menu-label` (`dropdown-menu.tsx:652`),
/// so `menuLabelClass` (`menu.ts:23`, `px-2 py-1 text-xs font-medium` = `24px`, weight `600`) wins.
pub(crate) fn build_effort_menu_heading(text: impl Into<SharedString>, theme: &Theme) -> Div {
    let mut h = menu_heading(text, theme).min_w_0().truncate();
    h = h
        .px(px(8.0))
        .py(px(4.0))
        .font_weight(Theme::weight_medium());
    h = h.line_height(px(line_height_px::PORTAL_BREADCRUMB_LINE));
    h.debug_selector(|| "effort-heading".to_owned())
}

fn build_effort_menu_surface(state: &ComposerState, theme: &Theme, handler: &ActionHandler) -> Div {
    crate::menu_nav::build_effort_surface(state, theme, handler)
}

pub(crate) use self::model_picker::model_menu_key_handler;
#[cfg(test)]
pub(crate) use self::model_picker::{
    build_model_footer_row, build_model_menu_footer, model_menu_key_action,
};

/// Renders the `26rem` model catalog picker popover anchored above the model trigger.
pub fn render_model_menu(
    state: &ComposerState,
    theme: &Theme,
    on_action: impl Fn(ComposerAction, &mut Window, &mut App) + 'static,
) -> Deferred {
    render_model_menu_anchored(state, MenuAnchor::InPlace, theme, on_action)
}

/// Renders the model catalog picker popover with an explicit [`MenuAnchor`].
pub fn render_model_menu_anchored(
    state: &ComposerState,
    anchor: MenuAnchor,
    theme: &Theme,
    on_action: impl Fn(ComposerAction, &mut Window, &mut App) + 'static,
) -> Deferred {
    let handler: ActionHandler = Rc::new(on_action);
    render_model_menu_with_handler(state, anchor, None, None, theme, &handler)
}

pub(crate) fn render_model_menu_with_handler(
    state: &ComposerState,
    anchor: MenuAnchor,
    bounds_sink: Option<&TriggerBounds>,
    ordered: Option<&[&ModelOption]>,
    theme: &Theme,
    handler: &ActionHandler,
) -> Deferred {
    let model_focus = bounds_sink.and_then(TriggerBounds::model_focus);
    let owned;
    let ordered = match ordered {
        Some(list) => list,
        None => {
            owned = state.ordered_filtered_models();
            &owned
        }
    };
    let row_handler = model_row_action_handler(handler);
    let key_down = model_menu_key_handler(state, ordered, handler, bounds_sink.cloned());
    let surface = build_model_menu_surface_at(
        state,
        ordered,
        anchor,
        model_focus.as_ref(),
        bounds_sink,
        theme,
        &row_handler,
    )
    .on_key_down(key_down);
    wrap_deferred_popover(
        anchor,
        Anchor::BottomRight,
        Anchor::TopRight,
        point(px(0.0), px(-MENU_GAP_PX)),
        surface,
    )
}

#[cfg(test)]
pub(crate) use model_picker_sub::build_model_empty_state;

/// Resolves the keyboard-active row index inside the flattened, provider-grouped
/// model catalog (`519585b` `model-catalog-menu.tsx:548-560`).
#[cfg(test)]
pub(crate) fn active_model_row_index(
    state: &ComposerState,
    ordered: &[&ModelOption],
) -> Option<usize> {
    state.active_model_index_in(ordered)
}

/// Resolves the display label rendered for a catalog row, falling back to `id`
/// only when `display_name` is blank.
pub(crate) fn model_row_label(model: &ModelOption) -> &str {
    if model.display_name.trim().is_empty() {
        model.id.as_str()
    } else {
        model.display_name.as_str()
    }
}

/// Leading `mp-favorite-star` slot (`size-4 -mx-0.5`, `28e866ada7` `model-catalog-menu.tsx:1210`).
pub(crate) const MODEL_ROW_STAR_SLOT_PX: f32 = 16.0;
pub(crate) const MODEL_ROW_STAR_MARGIN_X_PX: f32 = -2.0;
/// Model-picker row line-height ratio (`28e866ada7` `portal-floating.css:536`).
pub(crate) const MODEL_ROW_LINE_HEIGHT: f32 = 1.42857;

/// Reserves the fixed `16px` (`-2px` inline margin) favorite-star slot without drawing a star
/// glyph until `ModelOption` and `ComposerAction` carry favorite state/toggling.
#[cfg(test)]
pub(crate) fn build_model_star_slot() -> Div {
    let s = div().flex_none().size(px(MODEL_ROW_STAR_SLOT_PX));
    s.mx(px(MODEL_ROW_STAR_MARGIN_X_PX))
}

/// Active-row trailing setting chips (`28e866ada7` `model-catalog-menu.tsx:1125-1135`).
/// Non-selected rows stay empty because `ModelOption` carries no remembered per-model presets.
pub(crate) fn model_row_settings(state: &ComposerState, selected: bool) -> Vec<&str> {
    if !selected {
        return Vec::new();
    }
    let mut out = Vec::new();
    let has = |o| state.options.contains(&o);
    if has(EffortOption::Ultrafast(true)) {
        out.push(strings::SHELL_MODEL_OPTIONS_ULTRAFAST);
    } else if has(EffortOption::Fast(true)) {
        out.push(strings::SHELL_MODEL_OPTIONS_FAST);
    }
    if has(EffortOption::Daybreak(true)) {
        out.push(strings::SHELL_MODEL_OPTIONS_DAYBREAK);
    }
    let eff = effort_pill_label(&state.effort_label);
    if !state.effort_levels.is_empty() && !eff.is_empty() && eff != "…" {
        out.push(eff);
    }
    out
}

/// Outlined `ModelChip` (`28e866ada7` `model-catalog-menu.tsx:1315-1321`, `badge.tsx:10,19,25`).
pub(crate) fn build_model_setting_chip(label: &str, theme: &Theme) -> Div {
    let bdr = theme.token_color("ui-stroke-secondary", colors::UI_STROKE_SECONDARY);
    let up = label.to_ascii_uppercase();
    let mut c = badge(up, BadgeTone::Neutral, BadgeStyle::Outline, theme);
    c = c.px(px(4.0)).py(px(1.0)).border_color(bdr);
    c = c.text_color(theme.text_tertiary());
    c = c.text_size(px(font_size::PORTAL_TYPE_MICRO_SIZE));
    c.line_height(relative(MODEL_ROW_LINE_HEIGHT))
}

/// Builds a `36px` selectable model row (`28e866ada7` `model-catalog-menu.tsx:1205-1267`).
/// Reserves the leading `16px` star slot and trailing `16px` submenu-chevron slot
/// (`dropdown-menu.tsx:779`) without drawing inactive glyphs until those actions are wired.
#[cfg(test)]
pub(crate) fn build_model_menu_row(
    flat_idx: usize,
    model: &ModelOption,
    selected: bool,
    active: bool,
    settings: &[&str],
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    let spec = model_picker_render::ModelRowSpec {
        flat_idx,
        model,
        slug: model.provider.trim(),
        row_h: MODEL_MENU_ROW_HEIGHT,
        selected,
        active,
        favorite: false,
        settings,
        meta: None,
        query: "",
        edit_mode: false,
        visible_checked: true,
        has_submenu: false,
        submenu_open: false,
        click_action: model_picker_render::select_model_action_with_slug(
            model.provider.trim(),
            model,
        ),
    };
    model_picker_render::build_model_row(spec, theme, handler)
}

#[cfg(test)]
pub(crate) fn build_model_menu_surface_with_focus(
    state: &ComposerState,
    ordered: &[&ModelOption],
    model_focus: Option<&FocusHandle>,
    bounds_sink: Option<&TriggerBounds>,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    build_model_menu_surface_at(
        state,
        ordered,
        MenuAnchor::InPlace,
        model_focus,
        bounds_sink,
        theme,
        handler,
    )
}

pub(crate) use model_picker_sub::build_model_menu_surface_at;

#[cfg(test)]
pub(crate) fn build_model_menu_surface(
    state: &ComposerState,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let ordered = state.ordered_filtered_models();
    build_model_menu_surface_with_focus(state, &ordered, None, None, theme, handler)
}

pub(crate) use crate::more_menu::render_more_menu_with_handler;
pub use crate::more_menu::{render_more_menu, render_more_menu_anchored};

#[cfg(test)]
#[path = "menus_tests.rs"]
mod tests;
