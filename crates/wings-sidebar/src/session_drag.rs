//! Session row drag-to-pin and drag-to-unpin wiring for the Portal sidebar.
//!
//! Mirrors [`crate::agents::agent_order`] with a distinct [`SessionDragPayload`] type
//! so agent-card reorder drags and session pin/unpin drags never cross-trigger.

use std::any::Any;
use std::borrow::Cow;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use wings_ui::scale::{design, px};

use gpui::{
    AnyElement, App, AppContext, AvailableSpace, Bounds, BoxShadow, ContentMask, Context, Div,
    Element, ElementId, Global, GlobalElementId, Hsla, InspectorElementId, InteractiveElement,
    IntoElement, LayoutId, ParentElement, Pixels, Render, SharedString, Stateful,
    StatefulInteractiveElement, Style, StyleRefinement, Styled, Window, div, point, prelude::*,
    relative, size,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_tokens::generated::{colors, font_size, line_height_px, radius, spacing, z_index};
use wings_ui::Theme;
use wings_ui::icon::icon;

use crate::agents::agent_order::{AGENT_DRAG_GHOST_OPACITY, machine_order_key};
use crate::model::{
    BranchClusterModel, ChatRowModel, ProjectRowModel, SidebarAction, SidebarActionHandler,
    SidebarState,
};
use crate::state::render_flags::SidebarRenderFlags;

/// Resting border width (px) reserved on session drop zones to match `drag_over`'s `2px` ring
/// with `-1px` padding compensation (zero layout shift).
pub const SESSION_DROP_BORDER_PX: f32 = 1.0;
/// Minimum height (px) of the empty Pinned drop shelf (`portal-sidebar.css:511`: `6rem`).
pub const EMPTY_PIN_SHELF_MIN_H_PX: f32 = 96.0;
/// Deferred draw priority for the empty Pinned shelf (`--portal-layer-dock`).
pub const EMPTY_PIN_SHELF_PRIORITY: usize = z_index::PORTAL_LAYER_DOCK as usize;
/// Debug selector label attached to the visible empty Pinned drop shelf.
pub const EMPTY_PIN_SHELF_SELECTOR: &str = "sidebar-pinned-shelf";
const EMPTY_PIN_HINT_GAP_PX: f32 = 10.0;
const EMPTY_PIN_HINT_PAD_Y_PX: f32 = 8.0;
const EMPTY_PIN_HINT_PAD_X_PX: f32 = 10.0;
const EMPTY_PIN_ICON_BOX_PX: f32 = 32.0;
const EMPTY_PIN_ICON_PX: f32 = 16.0;
const EMPTY_PIN_HINT_LINE_HEIGHT: f32 = 1.4;
const SESSION_DRAG_GHOST_MAX_W_PX: f32 = 220.0;
const SESSION_DRAG_GHOST_ICON_PX: f32 = 13.0;
const SESSION_DRAG_GHOST_GAP_PX: f32 = 6.0;

static NEXT_SESSION_DRAG_ID: AtomicU64 = AtomicU64::new(1);

/// Drag payload attached to a sidebar session row while dragging to pin or unpin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionDragPayload {
    pub session_id: String,
    pub label: String,
    pub from_pinned: bool,
    pub already_pinned: bool,
    /// Owning machine key (normalized via [`machine_order_key`]).
    pub machine_key: String,
}

/// Active drag value carrying [`SessionDragPayload`] together with the dragged row's profile.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScopedSessionDrag {
    pub payload: SessionDragPayload,
    /// Trimmed originating agent profile when present on the dragged row.
    pub profile: Option<String>,
}

struct ActiveSessionDrag {
    id: u64,
    payload: SessionDragPayload,
}

impl Global for ActiveSessionDrag {}

struct PendingPinDropOwner {
    session_id: String,
    pinned: bool,
    profile: String,
}

impl Global for PendingPinDropOwner {}

fn trimmed_non_empty(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

fn norm_profile_or_default(raw: Option<&str>) -> &str {
    raw.map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("default")
}

fn clear_active_session_drag(cx: &mut App, expected_id: Option<u64>) {
    let should_remove = cx
        .try_global::<ActiveSessionDrag>()
        .is_some_and(|active| expected_id.is_none_or(|id| active.id == id));
    if should_remove {
        cx.remove_global::<ActiveSessionDrag>();
    }
}

fn has_active_pinnable_drag(cx: &mut App, target_machine: &str) -> bool {
    if !cx.has_active_drag() {
        clear_active_session_drag(cx, None);
        return false;
    }
    cx.try_global::<ActiveSessionDrag>()
        .is_some_and(|active| can_drop_session_to_pin(&active.payload, target_machine))
}

/// Consumes the originating profile attached to the currently dispatching drop action when
/// `(session_id, pinned)` matches.
pub fn take_pending_pin_profile(cx: &mut App, session_id: &str, pinned: bool) -> Option<String> {
    let matches = cx
        .try_global::<PendingPinDropOwner>()
        .is_some_and(|owner| owner.session_id == session_id && owner.pinned == pinned);
    matches.then(|| cx.remove_global::<PendingPinDropOwner>().profile)
}

/// Floating ghost chip rendered by GPUI while dragging a session row.
pub struct SessionDragGhost {
    label: SharedString,
    theme: Theme,
}

impl Render for SessionDragGhost {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        session_drag_ghost_surface(self.label.clone(), &self.theme)
    }
}

/// Builds the styled [`SessionDragGhost`] surface using `wings-tokens` and [`Theme`] only.
pub fn session_drag_ghost_surface(label: SharedString, theme: &Theme) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(SESSION_DRAG_GHOST_GAP_PX))
        .max_w(px(SESSION_DRAG_GHOST_MAX_W_PX))
        .px(px(spacing::PORTAL_SIDEBAR_AGENT_PAD_START))
        .py(px(spacing::PORTAL_SPACE_COMPACT))
        .rounded(px(radius::PORTAL_SIDEBAR_AGENT_RADIUS))
        .bg(theme.floating())
        .border_1()
        .border_color(theme.border_floating())
        .shadow(theme.shadow_floating())
        .opacity(AGENT_DRAG_GHOST_OPACITY)
        .font_family(wings_ui::faces::body())
        .text_size(px(font_size::PORTAL_SIDEBAR_LABEL_SIZE))
        .line_height(px(line_height_px::PORTAL_SIDEBAR_ROW_LINE))
        .font_weight(Theme::weight_medium())
        .text_color(theme.text_primary())
        .debug_selector(|| "portal-session-drag-ghost".to_owned())
        .child(div().flex_none().flex().items_center().child(icon(
            Icon::Pin,
            SESSION_DRAG_GHOST_ICON_PX,
            theme.text_tertiary(),
        )))
        .child(
            div()
                .min_w_0()
                .flex_1()
                .truncate()
                .child(wings_ui::one_line(label)),
        )
}

/// Returns `true` when `drag` may be dropped onto the Pinned section for `target_machine`.
pub fn can_drop_session_to_pin(drag: &SessionDragPayload, target_machine: &str) -> bool {
    !drag.from_pinned && !drag.already_pinned && drag.machine_key == target_machine
}

/// Returns `true` when `drag` may be dropped onto an unpinned session list for `target_machine`.
pub fn can_drop_session_to_unpin(drag: &SessionDragPayload, target_machine: &str) -> bool {
    drag.from_pinned && drag.machine_key == target_machine
}

/// Resting `(pad_y, pad_l, pad_r)` for the Pinned section drop target (`portal-sidebar.css:536-539`
/// uses an inset `outline`, reserving zero layout border or padding at rest).
pub(crate) const fn pin_drop_padding() -> (f32, f32, f32) {
    (0.0, 0.0, 0.0)
}

/// Resting `(pad_y, pad_l, pad_r)` for an unpinned agent-session list drop target.
pub(crate) fn unpin_drop_padding() -> (f32, f32, f32) {
    (spacing::PORTAL_SIDEBAR_CHATS_PAD, 0.0, 0.0)
}

/// Applies the `2px` inset focus-ring drop outline without shifting layout (`outline-offset: -2px`).
pub(crate) fn apply_session_drag_over_style(
    style: StyleRefinement,
    ring_color: Hsla,
    _pad_y: f32,
    _pad_l: f32,
    _pad_r: f32,
) -> StyleRefinement {
    style.shadow(vec![BoxShadow {
        color: ring_color,
        offset: point(px(0.0), px(0.0)),
        blur_radius: px(0.0),
        spread_radius: px(2.0),
        inset: true,
    }])
}

/// Attaches GPUI `on_drag` with a [`ScopedSessionDrag`] (carrying [`SessionDragPayload`]
/// and the row's originating profile) to a sidebar session row.
pub(crate) fn attach_session_row_drag(
    row_el: Stateful<Div>,
    row: &ChatRowModel,
    from_pinned: bool,
    theme: &Theme,
) -> Stateful<Div> {
    let scoped = ScopedSessionDrag {
        payload: SessionDragPayload {
            session_id: row.id.clone(),
            label: row.display_title().to_owned(),
            from_pinned,
            already_pinned: row.pinned,
            machine_key: machine_order_key(row.connection_id.as_deref()),
        },
        profile: trimmed_non_empty(row.profile.as_deref()),
    };
    let ghost_theme = *theme;
    row_el.on_drag(scoped, move |drag, _, _, cx| {
        let drag_id = NEXT_SESSION_DRAG_ID.fetch_add(1, Ordering::Relaxed);
        cx.set_global(ActiveSessionDrag {
            id: drag_id,
            payload: drag.payload.clone(),
        });
        let label = SharedString::from(drag.payload.label.clone());
        cx.new(move |cx| {
            cx.on_release(move |_: &mut SessionDragGhost, app: &mut App| {
                clear_active_session_drag(app, Some(drag_id));
            })
            .detach();
            SessionDragGhost {
                label,
                theme: ghost_theme,
            }
        })
    })
}

fn drop_payload(value: &dyn Any) -> Option<&SessionDragPayload> {
    value
        .downcast_ref::<ScopedSessionDrag>()
        .map(|drag| &drag.payload)
        .or_else(|| value.downcast_ref::<SessionDragPayload>())
}

/// Pins or unpins a chat dropped on a row that has no use for it.
///
/// GPUI hands a drop to the innermost target of its type only, even if that one refuses it, so
/// a row must act for the Pinned or Agents zone around it.
pub(crate) fn drop_in_zone(
    drag: &ScopedSessionDrag,
    connection_id: Option<&str>,
    pinned: bool,
    handler: &SidebarActionHandler,
    window: &mut Window,
    cx: &mut App,
) {
    let zone = PinDropSpec {
        target_machine: machine_order_key(connection_id),
        pinned,
        handler: Rc::clone(handler),
    };
    zone.dispatch(&drag.payload, drag.profile.as_deref(), window, cx);
}

struct PinDropSpec {
    target_machine: String,
    pinned: bool,
    handler: SidebarActionHandler,
}

impl PinDropSpec {
    fn accepts(&self, drag: &SessionDragPayload) -> bool {
        if self.pinned {
            can_drop_session_to_pin(drag, &self.target_machine)
        } else {
            can_drop_session_to_unpin(drag, &self.target_machine)
        }
    }

    fn dispatch(
        &self,
        drag: &SessionDragPayload,
        profile: Option<&str>,
        window: &mut Window,
        cx: &mut App,
    ) {
        clear_active_session_drag(cx, None);
        if !self.accepts(drag) {
            return;
        }
        let previous = cx
            .has_global::<PendingPinDropOwner>()
            .then(|| cx.remove_global::<PendingPinDropOwner>());
        if let Some(owner) = trimmed_non_empty(profile) {
            cx.set_global(PendingPinDropOwner {
                session_id: drag.session_id.clone(),
                pinned: self.pinned,
                profile: owner,
            });
        }
        (self.handler)(
            SidebarAction::SetPinned {
                session_id: drag.session_id.clone(),
                pinned: self.pinned,
            },
            window,
            cx,
        );
        if cx.has_global::<PendingPinDropOwner>() {
            cx.remove_global::<PendingPinDropOwner>();
        }
        if let Some(owner) = previous {
            cx.set_global(owner);
        }
    }
}

fn attach_drop_zone(
    container: Div,
    connection_id: Option<&str>,
    (pad_y, pad_l, pad_r): (f32, f32, f32),
    pinned: bool,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Div {
    let target_machine = machine_order_key(connection_id);
    let check_spec = PinDropSpec {
        target_machine: target_machine.clone(),
        pinned,
        handler: Rc::clone(handler),
    };
    let scoped_spec = Rc::new(PinDropSpec {
        target_machine,
        pinned,
        handler: Rc::clone(handler),
    });
    let plain_spec = Rc::clone(&scoped_spec);
    let ring_color = theme.focus_ring();

    container
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .when(pad_y > 0.0, |el| el.py(px(pad_y)))
        .when(pad_l > 0.0, |el| el.pl(px(pad_l)))
        .when(pad_r > 0.0, |el| el.pr(px(pad_r)))
        .can_drop(move |value: &dyn Any, _, _| {
            drop_payload(value).is_some_and(|drag| check_spec.accepts(drag))
        })
        .drag_over::<ScopedSessionDrag>(move |style, _, _, _| {
            apply_session_drag_over_style(style, ring_color, pad_y, pad_l, pad_r)
        })
        .drag_over::<SessionDragPayload>(move |style, _, _, _| {
            apply_session_drag_over_style(style, ring_color, pad_y, pad_l, pad_r)
        })
        .on_drop::<ScopedSessionDrag>(move |drag, window, cx| {
            scoped_spec.dispatch(&drag.payload, drag.profile.as_deref(), window, cx);
        })
        .on_drop::<SessionDragPayload>(move |drag, window, cx| {
            plain_spec.dispatch(drag, None, window, cx);
        })
}

/// Attaches the Pinned-section drop target (accepts unpinned rows from the same machine).
pub(crate) fn attach_pin_drop_zone(
    section: Div,
    connection_id: Option<&str>,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Div {
    attach_drop_zone(
        section,
        connection_id,
        pin_drop_padding(),
        true,
        theme,
        handler,
    )
}

/// Attaches the unpinned session-list drop target (accepts pinned rows from the same machine).
pub(crate) fn attach_unpin_drop_zone(
    body: Div,
    connection_id: Option<&str>,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Div {
    attach_drop_zone(
        body,
        connection_id,
        unpin_drop_padding(),
        false,
        theme,
        handler,
    )
}

/// Returns the visible pinned rows for a single sidebar render pass.
pub(crate) fn visible_pinned<'a>(
    state: &'a SidebarState,
    flags: SidebarRenderFlags<'_>,
) -> Cow<'a, [ChatRowModel]> {
    let rows = if state.pinned.is_empty() {
        Cow::Borrowed(&[][..])
    } else if state.needs_row_transform_with(flags) {
        Cow::Owned(state.visible_pinned_with(flags))
    } else {
        state.arrange_pins(Cow::Borrowed(&state.pinned))
    };
    crate::pinned_extras::rows(state, rows)
}

/// Returns `true` when the out-of-flow empty Pinned drop shelf should be mounted for drags
/// (`portal-sidebar.tsx:740-758`: no visible search query and no status/archived filter).
pub fn should_mount_empty_pin_shelf(state: &SidebarState) -> bool {
    state.normalized_query().is_empty() && !state.filter.has_active_filter(false)
}

/// Builds the visible empty Pinned drop shelf (`portal-sidebar.tsx:170-197`, `portal-sidebar.css:507-527`).
pub(crate) fn build_empty_pin_shelf_surface(
    connection_id: Option<&str>,
    width: Pixels,
    background: Hsla,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Div {
    let header = div()
        .flex_none()
        .flex()
        .items_center()
        .w_full()
        .min_w_0()
        .pt(px(spacing::PORTAL_SIDEBAR_LABEL_TOP))
        .pb(px(spacing::PORTAL_SIDEBAR_LABEL_BOTTOM))
        .pl(px(spacing::PORTAL_SIDEBAR_BLEED))
        .pr(px(4.0))
        .text_size(px(font_size::PORTAL_SIDEBAR_LABEL_SIZE))
        .line_height(px(line_height_px::PORTAL_SIDEBAR_LABEL_LINE))
        .font_weight(Theme::weight_regular())
        .text_color(theme.sidebar_label())
        .child(strings::SIDEBAR_PINNED);
    let hint_icon = div()
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .size(px(EMPTY_PIN_ICON_BOX_PX))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .bg(theme.sidebar_card())
        .child(icon(Icon::Pin, EMPTY_PIN_ICON_PX, theme.text_secondary()));
    let hint_copy = div()
        .min_w_0()
        .flex_1()
        .flex()
        .flex_col()
        .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
        .line_height(relative(EMPTY_PIN_HINT_LINE_HEIGHT))
        .child(
            div()
                .min_w_0()
                .text_color(theme.text_secondary())
                .child(strings::REDESIGN_PINNED_EMPTY_0),
        )
        .child(
            div()
                .min_w_0()
                .text_color(theme.text_tertiary())
                .child(strings::REDESIGN_PINNED_EMPTY_1),
        );
    let empty_box = div()
        .flex_1()
        .min_h_0()
        .flex()
        .items_center()
        .gap(px(EMPTY_PIN_HINT_GAP_PX))
        .px(px(EMPTY_PIN_HINT_PAD_X_PX))
        .py(px(EMPTY_PIN_HINT_PAD_Y_PX))
        .rounded(px(radius::PORTAL_RADIUS_SURFACE))
        .border_1()
        .border_dashed()
        .border_color(theme.color(colors::PORTAL_RAW_INK_10))
        .child(hint_icon)
        .child(hint_copy);
    let shelf = div()
        .flex()
        .flex_col()
        .w(width)
        .min_h(px(EMPTY_PIN_SHELF_MIN_H_PX))
        .min_w_0()
        .rounded(px(radius::PORTAL_RADIUS_SURFACE))
        .bg(background)
        .font_family(wings_ui::faces::body())
        .line_height(px(line_height_px::PORTAL_SIDEBAR_ROW_LINE))
        .occlude()
        .debug_selector(|| EMPTY_PIN_SHELF_SELECTOR.to_owned())
        .child(header)
        .child(empty_box);
    attach_pin_drop_zone(shelf, connection_id, theme, handler)
}

fn is_valid_viewport(bounds: Bounds<Pixels>) -> bool {
    let coords = [
        design(bounds.origin.x),
        design(bounds.origin.y),
        design(bounds.size.width),
        design(bounds.size.height),
    ];
    coords.iter().all(|v| v.is_finite()) && coords[2] > 0.0 && coords[3] > 0.0
}

/// Zero-size sentinel that defer-draws the empty Pinned shelf only while a pinnable session
/// drag targeting the same machine is active (zero resting layout space, zero `.absolute()`).
pub(crate) struct EmptyPinnedShelf {
    connection_id: Option<String>,
    target_machine: String,
    background: Hsla,
    theme: Theme,
    handler: SidebarActionHandler,
}

impl Element for EmptyPinnedShelf {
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
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let style = Style {
            size: size(px(0.0).into(), px(0.0).into()),
            flex_shrink: 0.0,
            ..Style::default()
        };
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        if !has_active_pinnable_drag(cx, &self.target_machine) {
            return;
        }
        let viewport = window.content_mask().bounds;
        if !is_valid_viewport(viewport) {
            return;
        }
        let gutter = px(spacing::PORTAL_SIDEBAR_GUTTER);
        let shelf_width = (viewport.size.width - gutter * 2.0).max(px(0.0));
        if design(shelf_width) <= 0.0 {
            return;
        }
        let mut shelf: AnyElement = build_empty_pin_shelf_surface(
            self.connection_id.as_deref(),
            shelf_width,
            self.background,
            &self.theme,
            &self.handler,
        )
        .into_any_element();
        let avail = size(
            AvailableSpace::Definite(shelf_width),
            AvailableSpace::MinContent,
        );
        let _ = shelf.layout_as_root(avail, window, cx);
        let origin = point(viewport.origin.x + gutter, viewport.origin.y);
        let win_h = window.viewport_size().height;
        let bottom = if design(win_h).is_finite() && win_h > viewport.origin.y {
            viewport.bottom().min(win_h)
        } else {
            viewport.bottom()
        };
        let mask = Bounds::new(
            viewport.origin,
            size(
                viewport.size.width,
                (bottom - viewport.origin.y).max(px(0.0)),
            ),
        );
        window.defer_draw(
            shelf,
            origin,
            EMPTY_PIN_SHELF_PRIORITY,
            Some(ContentMask { bounds: mask }),
        );
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut (),
        _prepaint: &mut (),
        _window: &mut Window,
        _cx: &mut App,
    ) {
    }
}

/// Creates the out-of-flow [`EmptyPinnedShelf`] sentinel for `state`.
pub(crate) fn empty_pin_drop_shelf(
    state: &SidebarState,
    background: Hsla,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> EmptyPinnedShelf {
    EmptyPinnedShelf {
        connection_id: state.connection_id.clone(),
        target_machine: machine_order_key(state.connection_id.as_deref()),
        background,
        theme: *theme,
        handler: Rc::clone(handler),
    }
}

/// Idempotently sets `session_id`'s pinned state without toggling when already matched.
pub(crate) fn apply_set_pinned(state: &mut SidebarState, session_id: &str, pinned: bool) -> bool {
    let dismissed = state.dismiss_menus();
    let was_pinned = state.pinned.iter().any(|row| row.id == session_id);
    let changed = if was_pinned == pinned {
        false
    } else {
        state.toggle_pin(session_id)
    };
    changed | dismissed
}

fn visit_clusters_mut(
    clusters: &mut [BranchClusterModel],
    visit: &mut impl FnMut(&mut ChatRowModel),
) {
    for cluster in clusters {
        visit(&mut cluster.parent);
        cluster.children.iter_mut().for_each(&mut *visit);
    }
}

fn visit_projects_mut(projects: &mut [ProjectRowModel], visit: &mut impl FnMut(&mut ChatRowModel)) {
    for project in projects {
        project.sessions.iter_mut().for_each(&mut *visit);
        visit_clusters_mut(&mut project.clusters, visit);
    }
}

/// Idempotently sets `session_id`'s pinned state scoped to `profile` when provided,
/// leaving colliding session IDs on sibling profiles untouched.
pub fn apply_set_pinned_for_profile(
    state: &mut SidebarState,
    session_id: &str,
    profile: Option<&str>,
    pinned: bool,
) -> bool {
    let Some(owner) = trimmed_non_empty(profile) else {
        return apply_set_pinned(state, session_id, pinned);
    };
    let target = norm_profile_or_default(Some(&owner));
    let dismissed = state.dismiss_menus();
    let matches_pinned = |row: &ChatRowModel| {
        row.id == session_id && norm_profile_or_default(row.profile.as_deref()) == target
    };
    let was_pinned = state.pinned.iter().any(matches_pinned);
    if was_pinned == pinned {
        return dismissed;
    }
    let selected_fallback = norm_profile_or_default(state.selected_agent.as_deref()).to_owned();
    let mut template: Option<ChatRowModel> = None;
    let mut update_row = |row: &mut ChatRowModel, fallback: &str| {
        let row_prof = row
            .profile
            .as_deref()
            .and_then(|p| trimmed_non_empty(Some(p)))
            .unwrap_or_else(|| fallback.to_owned());
        if row.id == session_id && norm_profile_or_default(Some(&row_prof)) == target {
            row.pinned = pinned;
            template.get_or_insert_with(|| {
                let mut cloned = row.clone();
                if trimmed_non_empty(cloned.profile.as_deref()).is_none() {
                    cloned.profile = Some(target.to_owned());
                }
                cloned
            });
        }
    };
    visit_clusters_mut(&mut state.clusters, &mut |r| {
        update_row(r, &selected_fallback);
    });
    visit_projects_mut(&mut state.projects, &mut |r| {
        update_row(r, &selected_fallback);
    });
    for (agent_key, clusters) in &mut state.agent_clusters {
        let fb = norm_profile_or_default(Some(agent_key)).to_owned();
        visit_clusters_mut(clusters, &mut |r| update_row(r, &fb));
    }
    for (agent_key, projects) in &mut state.agent_projects {
        let fb = norm_profile_or_default(Some(agent_key)).to_owned();
        visit_projects_mut(projects, &mut |r| update_row(r, &fb));
    }
    let changed = if was_pinned {
        state.pinned.retain(|row| !matches_pinned(row));
        true
    } else if let Some(mut row) = template {
        row.pinned = true;
        state.pinned.push(row);
        true
    } else {
        false
    };
    changed | dismissed
}

#[cfg(test)]
#[path = "session_drag_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "session_drag_w12_tests.rs"]
mod w12_tests;
