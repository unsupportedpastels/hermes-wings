//! Right-click New chat. A held row can only add a chat to the window,
//! machine and anchor seen when the user opened this menu.
use super::*;
use gpui::{
    Div, FocusHandle, InteractiveElement, KeyDownEvent, MouseDownEvent, ParentElement, Pixels,
    Point, StatefulInteractiveElement, Styled, anchored, div,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_shell::split_layout::Edge;
use wings_ui::menu::{MENU_VIEWPORT_MARGIN, menu_row, menu_surface};
use wings_ui::z_order;

const OPTIONS: [(&str, Edge, Icon); 4] = [
    ("Right", Edge::Right, Icon::ArrowRight),
    ("Down", Edge::Bottom, Icon::ArrowDown),
    ("Left", Edge::Left, Icon::ArrowLeft),
    ("Up", Edge::Top, Icon::ChevronUp),
];
#[derive(Clone)]
struct Menu {
    window: EntityId,
    anchor: u64,
    generation: u64,
    epoch: u128,
    binding: u64,
    position: Point<Pixels>,
    selection: Option<usize>,
    focus: FocusHandle,
    prior: Option<FocusHandle>,
}
impl Global for Menu {}

pub(super) fn open(e: &MouseDownEvent, w: &mut Window, cx: &mut App) {
    let Some(root) = w.root::<Ws>().flatten() else {
        return;
    };
    root.update(cx, |ws, cx| {
        if !cx.has_global::<SplitChats>()
            || !ws.is_live_online(cx)
            || !ws.shell.active_nav.is_native()
            || crate::workspace_mutations::group_chat_glue::has_active_room(ws)
        {
            return;
        }
        let Some(anchor) = ws.front_chat() else {
            return;
        };
        let c = &cx.global::<Pcg>().0;
        let Some(tab) = c.index_of(anchor).and_then(|i| c.tabs.get(i)) else {
            return;
        };
        let (epoch, binding) = (c.pane_connection_epoch(tab), tab.binding);
        let focus = cx.focus_handle();
        let menu = Menu {
            window: cx.entity_id(),
            anchor,
            generation: ws.live.connection_generation,
            epoch,
            binding,
            position: e.position,
            selection: None,
            focus: focus.clone(),
            prior: w.focused(cx),
        };
        cx.set_global(menu);
        w.focus(&focus, cx);
        cx.stop_propagation();
        cx.notify();
    });
}

fn active<'a>(cx: &'a Context<Ws>) -> Option<&'a Menu> {
    cx.try_global::<Menu>()
        .filter(|m| m.window == cx.entity_id())
}
fn close(w: &mut Window, cx: &mut Context<Ws>) -> Option<Menu> {
    active(cx)?;
    let m = cx.remove_global::<Menu>();
    if let Some(f) = &m.prior
        && m.focus.is_focused(w)
        && f.is_rendered(w)
    {
        w.focus(f, cx);
    }
    cx.notify();
    Some(m)
}
fn choose(ws: &mut Ws, edge: Edge, w: &mut Window, cx: &mut Context<Ws>) {
    let Some(m) = close(w, cx) else { return };
    if !ws.shell.active_nav.is_native()
        || ws.front_chat() != Some(m.anchor)
        || ws.live.connection_generation != m.generation
        || !ws.is_live_online(cx)
    {
        return;
    }
    let c = &cx.global::<Pcg>().0;
    let Some(tab) = c.index_of(m.anchor).and_then(|i| c.tabs.get(i)) else {
        return;
    };
    if tab.binding != m.binding
        || c.pane_connection_epoch(tab) != m.epoch
        || c.phase_for(tab) != Phase::Online
    {
        return;
    }
    let Some(gateway) = c.gateway_url().map(str::to_owned) else {
        return;
    };
    let Some(mut tree) = ws
        .live
        .splits
        .as_ref()
        .map(|l| l.tree.clone())
        .or_else(|| flat(ws, m.anchor))
    else {
        return;
    };
    let Some(pane) = tree.pane_of(&m.anchor.to_string()) else {
        return;
    };
    let Some(prev) =
        cx.update_global::<Pcg, _>(|g, _| focus_view_guard(&mut g.0, m.anchor).map(|(_, p)| p))
    else {
        return;
    };
    ws.start_new_chat(w, cx);
    let c = &cx.global::<Pcg>().0;
    if let Some(id) = ws.front_chat().map(|v| v.to_string())
        && tree.tab_of(&id).is_none()
        && c.gateway_url() == Some(gateway.as_str())
    {
        tree.open(&id, Some(pane), Place::Edge(edge));
        if let Some(l) = &mut ws.live.splits {
            l.tree = tree;
        } else {
            ws.live.splits = Some(Box::new(Layout {
                gateway,
                tree,
                host: Some(Default::default()),
            }));
        }
        crate::workspace::chat_host::sync(ws, cx);
        ws.focus_composer(w, cx);
        keep(ws, w, cx);
        cx.notify();
    }
    if prev.is_some() {
        cx.update_global::<Pcg, _>(|g, _| restore_view_guard(&mut g.0, prev));
    }
}
fn key(ws: &mut Ws, e: &KeyDownEvent, w: &mut Window, cx: &mut Context<Ws>) {
    let Some(m) = active(cx) else { return };
    let at = m.selection;
    cx.stop_propagation();
    if e.is_held {
        return;
    }
    let next = match e.keystroke.key.as_str() {
        "escape" => {
            close(w, cx);
            return;
        }
        "right" => Some(0),
        "left" => None,
        "up" => Some((at.unwrap_or(0) + OPTIONS.len() - 1) % OPTIONS.len()),
        "down" => Some(at.map_or(0, |i| (i + 1) % OPTIONS.len())),
        "enter" | "space" => return choose(ws, OPTIONS[at.unwrap_or(0)].1, w, cx),
        _ => return,
    };
    cx.global_mut::<Menu>().selection = next;
    cx.notify();
}

pub(crate) fn attach(ws: &Ws, root: Div, cx: &Context<Ws>) -> Div {
    let Some(m) = active(cx) else {
        return root;
    };
    let theme = &ws.theme;
    let shown = m.selection;
    let row = menu_row(
        "new-chat-in-split",
        strings::SIDEBAR_ROW_OPEN_IN_SPLIT,
        Some(Icon::ArrowsHorizontal),
        false,
        theme,
    )
    .debug_selector(|| "new-chat-in-split".to_owned())
    .on_hover(cx.listener(|_, over: &bool, _, cx| {
        if *over && active(cx).is_some_and(|m| m.selection.is_none()) {
            cx.global_mut::<Menu>().selection = Some(0);
            cx.notify();
        }
    }))
    .on_click(cx.listener(|ws, _, w, cx| {
        cx.stop_propagation();
        choose(ws, Edge::Right, w, cx);
    }))
    .child(div().ml_auto().child(wings_ui::icon::icon(
        Icon::ChevronRight,
        14.,
        theme.text_secondary(),
    )));
    let mut menus = div()
        .occlude()
        .flex()
        .items_start()
        .track_focus(&m.focus)
        .on_key_down(cx.listener(key))
        .on_mouse_down_out(cx.listener(|_, _, w, cx| {
            close(w, cx);
        }))
        .child(menu_surface(theme).w(px(178.)).child(row));
    if let Some(at) = shown {
        let mut sub = menu_surface(theme).w(px(124.));
        for (index, (title, edge, icon)) in OPTIONS.into_iter().enumerate() {
            let mut item = menu_row(("new-split", index), title, Some(icon), false, theme)
                .debug_selector(move || format!("new-split-{title}"))
                .on_click(cx.listener(move |ws, _, w, cx| {
                    cx.stop_propagation();
                    choose(ws, edge, w, cx);
                }));
            if index == at {
                item = item.bg(theme.floating_hover());
            }
            sub = sub.child(item);
        }
        menus = menus.child(sub);
    }
    let popup = anchored()
        .position(m.position)
        .snap_to_window_with_margin(px(MENU_VIEWPORT_MARGIN))
        .child(menus);
    root.child(z_order::deferred_layer(popup, z_order::POPOVER))
}
