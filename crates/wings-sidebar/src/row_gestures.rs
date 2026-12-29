//! What a click, key press or drop on a chat row asks for.

use std::rc::Rc;

use gpui::{
    App, ClickEvent, Div, Global, InteractiveElement, KeyDownEvent, Modifiers, MouseButton, Role,
    Stateful, StatefulInteractiveElement, Styled, Window, WindowId,
};
use wings_ui::Theme;

use crate::agents::agent_order::machine_order_key;
use crate::chat_list::{ChatListAction, SearchDestination, SearchTarget};
use crate::model::session_drag::{ScopedSessionDrag, drop_in_zone};
use crate::model::{
    ChatRowModel, SelectionOwner, SidebarAction, SidebarActionHandler, SidebarState,
};
use crate::sidebar_layout::LayoutAction;
use crate::tip::tip;

/// Matches `resolveSessionRowClick` in main's `session-row-gesture.ts`.
pub(crate) fn click_action(id: &str, pinned: bool, keys: Modifiers, middle: bool) -> SidebarAction {
    let id = id.to_owned();
    // Command or Control on every system, as on main.
    let primary = keys.platform || keys.control;
    if keys.alt && keys.shift {
        SidebarAction::ArchiveSession(id)
    } else if primary && keys.shift {
        SidebarAction::OpenSessionInNewWindow(id)
    } else if primary || middle {
        SidebarAction::OpenSessionInNewTab(id)
    } else if keys.shift {
        SidebarAction::SetPinned {
            session_id: id,
            pinned: !pinned,
        }
    } else {
        SidebarAction::SelectSession(id)
    }
}

/// `Some(true)` for Alt+Up and `Some(false)` for Alt+Down.
pub(crate) fn move_key(event: &KeyDownEvent) -> Option<bool> {
    let keys = event.keystroke.modifiers;
    if !keys.alt || keys.shift || keys.control || keys.platform {
        return None;
    }
    match event.keystroke.key.as_str() {
        "up" => Some(true),
        "down" => Some(false),
        _ => None,
    }
}

fn profile_of(profile: Option<&str>) -> &str {
    let profile = profile.map(str::trim).filter(|p| !p.is_empty());
    profile.unwrap_or("default")
}

/// Whether `drag` may take `row`'s place: another chat of the same list and agent.
fn can_take_place(drag: &ScopedSessionDrag, row: &ChatRowModel, in_pins: bool) -> bool {
    let payload = &drag.payload;
    let same_list = payload.from_pinned == in_pins;
    // Pins of every agent share one list.
    let same_agent =
        in_pins || profile_of(drag.profile.as_deref()) == profile_of(row.profile.as_deref());
    same_list
        && same_agent
        && payload.machine_key == machine_order_key(row.connection_id.as_deref())
        && (payload.session_id != row.id
            || profile_of(drag.profile.as_deref()) != profile_of(row.profile.as_deref()))
}

// Only the current left-button gesture can complete a Shift-click. Remember
// the bounded set of unavailable pins from its painted frame as well: a reply
// can re-enable the same row before the mouse comes up.
struct HeldPins(WindowId, std::collections::HashSet<String>);
impl Global for HeldPins {}

pub(crate) fn watch_pin_press(el: Stateful<Div>, sb: &SidebarState) -> Stateful<Div> {
    let pending = sb.row_actions.pending_pin_keys.clone();
    el.capture_any_mouse_down(move |event, w, cx| {
        if event.button != MouseButton::Left {
            return;
        }
        if cx.has_global::<HeldPins>() {
            cx.remove_global::<HeldPins>();
        }
        if !pending.is_empty() {
            cx.set_global(HeldPins(w.window_handle().window_id(), pending.clone()));
        }
    })
}

// The pointer and keyboard callbacks carry the menu opening that painted
// them, not just the chat ID. The same anchor can already host another menu.
pub(crate) fn menu_handler(seq: u64, handler: &SidebarActionHandler) -> SidebarActionHandler {
    let handler = Rc::clone(handler);
    Rc::new(move |action, w, cx| {
        if matches!(
            action,
            SidebarAction::TogglePin(_) | SidebarAction::OpenSessionInNewWindow(_)
        ) {
            dispatch_bound(PressSource::Menu(seq), action, &handler, w, cx);
        } else {
            handler(action, w, cx);
        }
    })
}

struct Press {
    window: WindowId,
    action: SidebarAction,
    source: PressSource,
}
impl Global for Press {}

enum PressSource {
    Menu(u64),
    Row(RowPress),
}
struct RowPress {
    owner: SelectionOwner,
    search: Option<Rc<(SearchTarget, u64)>>,
    in_pins: bool,
}

fn dispatch_bound(
    source: PressSource,
    action: SidebarAction,
    handler: &SidebarActionHandler,
    w: &mut Window,
    cx: &mut App,
) {
    let previous = cx
        .has_global::<Press>()
        .then(|| cx.remove_global::<Press>());
    cx.set_global(Press {
        window: w.window_handle().window_id(),
        action: action.clone(),
        source,
    });
    handler(action, w, cx);
    cx.remove_global::<Press>();
    if let Some(previous) = previous {
        cx.set_global(previous);
    }
}

/// A unique replacement can pass the normal ambiguity check. Require the exact
/// painted row as well, including the original search generation and list.
pub fn press_is_current(sb: &SidebarState, action: &SidebarAction, w: &Window, cx: &App) -> bool {
    use crate::context_menu::context_menu_collisions as menus;
    if let SidebarAction::TogglePin(id) = action
        && menus::full_menu_pin_pending(sb, id)
    {
        return false;
    }
    let Some(binding) = cx.try_global::<Press>() else {
        return true;
    };
    if binding.window != w.window_handle().window_id() || &binding.action != action {
        return true;
    }
    let press = match &binding.source {
        PressSource::Menu(seq) => {
            return sb.context_menu.is_some()
                && sb
                    .row_actions
                    .menu_target
                    .as_ref()
                    .is_some_and(|target| target.seq == *seq);
        }
        PressSource::Row(press) => press,
    };
    let id = match action {
        SidebarAction::SetPinned { session_id, .. } => {
            let held = cx
                .try_global::<HeldPins>()
                .filter(|p| p.0 == binding.window);
            if !sb.row_actions.pending_pin_keys.is_empty() || held.is_some() {
                let profile = press
                    .owner
                    .0
                    .as_deref()
                    .unwrap_or_else(|| menus::active_home_profile(sb));
                let owner = crate::model::SessionMenuOwner {
                    profile: Some(profile.into()),
                    connection_id: press.owner.1.clone(),
                };
                if menus::pin_blocked(sb, &owner, session_id, held.map(|p| &p.1)) {
                    return false;
                }
            }
            session_id
        }
        SidebarAction::ArchiveSession(id) => id,
        _ => return true,
    };
    if let Some((target, generation)) = press.search.as_deref() {
        return *generation == sb.chat_list.search.generation
            && sb.contains_search_row(target, press.in_pins);
    }
    let matches = |row: &ChatRowModel| row.id == *id && row.matches_owner(&press.owner);
    if press.in_pins {
        return sb.pinned.iter().any(matches);
    }
    let mut found = false;
    crate::owner_collisions::visit_loaded(sb, "default", |row, _| found |= matches(row));
    found
}

// A key context is inherited by the row's More button. Remember only the
// handle the row itself took on a primary press, never a descendant's.
#[derive(Default)]
struct ClickedRows(
    std::collections::HashMap<WindowId, (gpui::WeakFocusHandle, gpui::SharedString)>,
);
impl Global for ClickedRows {}

fn row_owner(window: &Window) -> Option<gpui::SharedString> {
    window
        .context_stack()
        .last()?
        .get("SidebarChatRow")
        .cloned()
}

fn remember_row(window: &mut Window, cx: &mut App) {
    let Some(owner) = row_owner(window) else {
        return;
    };
    let Some(focus) = window.focused(cx) else {
        return;
    };
    if !cx.has_global::<ClickedRows>() {
        cx.on_window_closed(|cx, id| {
            cx.default_global::<ClickedRows>().0.remove(&id);
        })
        .detach();
    }
    cx.default_global::<ClickedRows>().0.insert(
        window.window_handle().window_id(),
        (focus.downgrade(), owner),
    );
}

/// The clicked chat row is still mounted and directly focused in this window.
pub fn clicked_row_focused(window: &Window, cx: &App) -> bool {
    let id = window.window_handle().window_id();
    let Some((row, owner)) = cx
        .try_global::<ClickedRows>()
        .and_then(|rows| rows.0.get(&id))
    else {
        return false;
    };
    window.focused(cx).is_some_and(|focus| focus == *row)
        && row_owner(window).as_ref() == Some(owner)
}

/// Adds clicks, keyboard focus and reordering to a chat row. `movable` rows are a pin or a
/// loose chat of an agent, the two lists the user can arrange.
pub(crate) fn attach(
    mut row_el: Stateful<Div>,
    row: &ChatRowModel,
    in_pins: bool,
    movable: bool,
    ambiguous: bool,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Stateful<Div> {
    let (id, pinned) = (row.id.clone(), row.pinned);
    let click = Rc::clone(handler);
    let search = row
        .search_scope
        .as_ref()
        .map(|scope| Rc::new(scope.target(row)));
    // GPUI retains a pending press by element id across redraws. A replacement
    // owner of the same row must not receive the previous owner's mouse-up.
    if let Some((target, generation)) = search.as_deref()
        && let Some(id) = row_el.interactivity().element_id.take()
    {
        let machine = &target.connection_id;
        let owner = format!(
            "search:{generation}:{}:{machine}:{}",
            machine.len(),
            target.profile
        );
        row_el.interactivity().element_id =
            Some(gpui::ElementId::NamedChild(id.into(), owner.into()));
    }
    // The primary and middle buttons share the same captured target. Only
    // copy its strings into an action when the gesture actually completes.
    // Ambiguous rows drop Shift (pin) and Alt+Shift (archive) click mutations
    // while keeping all navigation gestures (`simplified-session-list.tsx:309`).
    let (profile, connection) = row.owner_scope();
    let owner = (profile.map(str::to_owned), connection.map(str::to_owned));
    let dispatch = Rc::new(
        move |event: &ClickEvent, middle, window: &mut Window, cx: &mut App| {
            let action = click_action(&id, pinned, event.modifiers(), middle);
            if matches!(
                action,
                SidebarAction::SetPinned { .. } | SidebarAction::ArchiveSession(_)
            ) {
                if ambiguous {
                    return;
                }
                let source = PressSource::Row(RowPress {
                    owner: owner.clone(),
                    search: search.clone(),
                    in_pins,
                });
                return dispatch_bound(source, action, &click, window, cx);
            }
            let Some((target, generation)) = search.as_deref() else {
                return click(action, window, cx);
            };
            let destination = match action {
                SidebarAction::SelectSession(_) => SearchDestination::Current,
                SidebarAction::OpenSessionInNewTab(_) => SearchDestination::NewTab,
                SidebarAction::OpenSessionInNewWindow(_) => SearchDestination::NewWindow,
                _ => return,
            };
            click(
                SidebarAction::ChatList(ChatListAction::OpenSearchResult {
                    target: target.clone(),
                    generation: *generation,
                    pinned: in_pins,
                    destination,
                }),
                window,
                cx,
            );
        },
    );
    let aux = Rc::clone(&dispatch);
    let ring = theme.focus_ring();
    // The observer's focus handle can survive a same-ID owner replacement.
    // Reuse the exact owner key already scoped to this painted button.
    let mut context = gpui::KeyContext::default();
    if let Some(gpui::ElementId::NamedChild(_, owner)) = &row_el.interactivity().element_id {
        context.set("SidebarChatRow", owner.clone());
    }
    let el = row_el
        .key_context(context)
        .on_mouse_down(MouseButton::Left, |_, window, cx| {
            // A child that took focus already prevented the default. Otherwise
            // GPUI focuses this button after our mouse-down listener returns.
            if !window.default_prevented() {
                window.defer(cx, remember_row);
            }
        })
        .role(Role::Button)
        .aria_label(crate::rows::row_meta::spoken_name(row))
        .tab_index(0)
        .focus_visible(move |s| s.border_color(ring))
        .on_click(move |event: &ClickEvent, window, cx| {
            dispatch(event, false, window, cx);
        })
        .on_aux_click(move |event: &ClickEvent, window, cx| {
            if matches!(event, ClickEvent::Mouse(m) if m.down.button == MouseButton::Middle) {
                cx.stop_propagation();
                aux(event, true, window, cx);
            }
        });
    if !movable {
        return el;
    }
    let source = (row.profile.clone(), row.id.clone());
    let key_handler = Rc::clone(handler);
    let (check, target) = (row.clone(), row.clone());
    let drop_handler = Rc::clone(handler);
    el.on_key_down(move |event, window, cx| {
        let Some(up) = move_key(event) else {
            return;
        };
        cx.stop_propagation();
        let action = LayoutAction::NudgeChat {
            profile: source.0.clone(),
            session: source.1.clone(),
            pins: in_pins,
            up,
        };
        key_handler(SidebarAction::Layout(action), window, cx);
    })
    .drag_over::<ScopedSessionDrag>(move |style, drag, _, _| {
        if can_take_place(drag, &check, in_pins) {
            style.border_color(ring)
        } else {
            style
        }
    })
    .on_drop::<ScopedSessionDrag>(move |drag, window, cx| {
        if !can_take_place(drag, &target, in_pins) {
            let machine = target.connection_id.as_deref();
            drop_in_zone(drag, machine, in_pins, &drop_handler, window, cx);
            return;
        }
        let action = LayoutAction::MoveChat {
            profile: drag.profile.clone(),
            session: drag.payload.session_id.clone(),
            onto: (target.profile.clone(), target.id.clone()),
            pins: in_pins,
        };
        drop_handler(SidebarAction::Layout(action), window, cx);
    })
}

/// How to write a chat's exact local date. The app sets it, as this crate has no time zones.
pub struct RowDateFormat(pub fn(f64) -> Option<String>);

impl gpui::Global for RowDateFormat {}

/// The row's tooltip: its whole title, and when it was last active.
pub(crate) fn title_tooltip(
    row: &ChatRowModel,
    theme: &Theme,
) -> impl Fn(&mut gpui::Window, &mut gpui::App) -> gpui::AnyView + 'static {
    let title = row.display_title().to_owned();
    let at = f64::from_bits(row.updated_at_bits);
    let theme = *theme;
    move |window, cx| {
        let format = cx.try_global::<RowDateFormat>();
        let label = match format.and_then(|format| format.0(at)) {
            Some(date) => format!("{title}\n{date}"),
            None => title.clone(),
        };
        tip(label, &theme)(window, cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::session_drag::SessionDragPayload;

    fn keys(raw: &str) -> Modifiers {
        Modifiers {
            alt: raw.contains('a'),
            shift: raw.contains('s'),
            control: raw.contains('c'),
            ..Modifiers::none()
        }
    }

    #[test]
    fn clicks_match_main() {
        let act = |mods: &str, middle| click_action("s", false, keys(mods), middle);
        let id = || "s".to_owned();
        assert_eq!(act("", false), SidebarAction::SelectSession(id()));
        assert_eq!(act("c", false), SidebarAction::OpenSessionInNewTab(id()));
        assert_eq!(act("", true), SidebarAction::OpenSessionInNewTab(id()));
        assert_eq!(
            act("cs", false),
            SidebarAction::OpenSessionInNewWindow(id())
        );
        // Alt+Shift sets shift too, and must not pin.
        assert_eq!(act("as", false), SidebarAction::ArchiveSession(id()));
        assert_eq!(act("a", false), SidebarAction::SelectSession(id()));
        let pin = |pinned| SidebarAction::SetPinned {
            session_id: id(),
            pinned,
        };
        assert_eq!(act("s", false), pin(true));
        assert_eq!(click_action("s", true, keys("s"), false), pin(false));
    }

    #[test]
    fn a_chat_only_takes_a_place_in_its_own_list() {
        let row = |conn: Option<&str>, profile: &str, id: &str| ChatRowModel {
            id: id.into(),
            connection_id: conn.map(str::to_owned),
            profile: Some(profile.into()),
            ..ChatRowModel::default()
        };
        let drag = |pinned, profile: &str| ScopedSessionDrag {
            payload: SessionDragPayload {
                session_id: "a".into(),
                label: String::new(),
                from_pinned: pinned,
                already_pinned: pinned,
                machine_key: machine_order_key(None),
            },
            profile: Some(profile.into()),
        };
        let here = row(None, "default", "b");
        assert!(can_take_place(&drag(false, "default"), &here, false));
        assert!(!can_take_place(&drag(true, "default"), &here, false));
        assert!(!can_take_place(&drag(false, "ops"), &here, false));
        assert!(!can_take_place(
            &drag(false, "default"),
            &row(None, "default", "a"),
            false
        ));
        let lab = row(Some("lab"), "default", "b");
        assert!(!can_take_place(&drag(false, "default"), &lab, false));
        // One id pinned for two agents is two pins.
        assert!(can_take_place(
            &drag(true, "default"),
            &row(None, "ops", "a"),
            true
        ));
    }
}
