//! The header of one stack. A pane close keeps every chat, unlike a tab close.
use super::{Owner, Ws};
use crate::window_tabs;
use gpui::{App, Bounds, Context, Div, Pixels, Window};
use std::collections::HashMap;
use std::rc::Rc;
use wings_shell::model::{ShellAction, ShellActionHandler};
use wings_shell::split_layout::{Pane, PaneId, SplitLayout};
use wings_shell::tab_bar::{COMPACT_GROUP_TOOLS_BELOW_PX, GroupChrome, render_chat_group};

/// `owner` is absent while the chat has no editor. Its tab still works.
fn current(ws: &Ws, epoch: u64, pane: PaneId, view: u64, owner: Option<&Owner>, cx: &App) -> bool {
    let generation = ws.live.connection_generation;
    if !ws.shell.active_nav.is_native() || owner.is_some_and(|o| !o.current(generation, cx)) {
        return false;
    }
    let Some(layout) = &ws.live.splits else {
        return false;
    };
    let tree = &layout.tree;
    let active = tree.pane(pane).and_then(|p| tree.chat_of(p.active()));
    layout.host.is_some()
        && tree.epoch() == epoch
        && active.and_then(|id| id.parse().ok()) == Some(view)
}

fn close(ws: &mut Ws, pane: PaneId, window: &mut Window, cx: &mut Context<Ws>) {
    let Some(layout) = &mut ws.live.splits else {
        return;
    };
    let mut next = layout.tree.clone();
    if !next.close_pane(pane) {
        return;
    }
    let view = next
        .chat_of(next.focused_tab())
        .and_then(|id| id.parse::<u64>().ok());
    let Some((id, _)) = ws.live.tab_view_ids.iter().find(|(_, v)| Some(**v) == view) else {
        return;
    };
    let id = id.clone();
    layout.tree = next;
    ws.handle_shell_action(ShellAction::SelectTab(id), window, cx);
    if ws.live.splits.as_ref().is_some_and(|l| !l.tree.is_split()) {
        super::work::collapse(&mut ws.live);
        super::work::sync(ws, cx);
        ws.sync_live_draft(cx);
    }
    if ws.shell.active_nav.is_native() && !ws.showing_split() {
        ws.focus_composer(window, cx);
    }
    window_tabs::keep(ws, window, cx);
    cx.notify();
}

pub(super) fn pane_widths(
    ws: &Ws,
    tree: &SplitLayout,
    area: Option<Bounds<Pixels>>,
    window: &Window,
) -> HashMap<PaneId, f32> {
    use wings_shell::narrow::Side;
    use wings_shell::split_layout::Area;
    use wings_ui::scale::design;
    let vw = f64::from(design(window.viewport_size().width));
    let stage = area.map_or_else(
        || {
            let rail = f64::from(ws.shell.docked_rail_width());
            let side = if ws.shell.docks(Side::Left) && ws.shell.shows(Side::Left) {
                f64::from(ws.shell.sidebar_width)
            } else {
                0.0
            };
            let right = if column_at_end(ws) && !ws.shell.mirrored_dock() {
                f64::from(ws.shell.overview_width)
            } else {
                0.0
            };
            (vw - rail - side - right).max(0.0)
        },
        |b| f64::from(design(b.size.width)),
    );
    tree.arrange(Area::new(0.0, 0.0, stage, 600.0), vw)
        .panes
        .into_iter()
        .map(|(id, rect)| (id, rect.width as f32))
        .collect()
}

pub(super) fn header(
    ws: &Ws,
    tree: &SplitLayout,
    pane: &Pane,
    view: u64,
    pane_width: Option<f32>,
    owner: Option<&Owner>,
    cx: &Context<Ws>,
) -> Option<(Div, wings_shell::split_frame::SplitArea)> {
    let (leading, trailing) = tree.corners();
    let id = pane.id();
    let epoch = tree.epoch();
    let mut state = ws.shell.clone();
    state.tabs = pane
        .tabs()
        .iter()
        .map(|tab| {
            let view = tree.chat_of(tab)?.parse::<u64>().ok()?;
            let mut item = ws
                .shell
                .tabs
                .iter()
                .find(|t| ws.live.tab_view_ids.get(&t.id) == Some(&view))?
                .clone();
            item.active = pane.active() == tab;
            Some(item)
        })
        .collect::<Option<_>>()?;
    let weak = cx.weak_entity();
    let old = owner.cloned();
    let close = Rc::new(move |window: &mut Window, cx: &mut App| {
        let _ = weak.update(cx, |ws, cx| {
            if current(ws, epoch, id, view, old.as_ref(), cx) {
                close(ws, id, window, cx);
            }
        });
    });
    let is_trailing = id == trailing;
    let info = GroupChrome {
        leading: id == leading,
        trailing: is_trailing,
        compact_tools: is_trailing
            && pane_width.is_some_and(|w| w.is_finite() && w < COMPACT_GROUP_TOOLS_BELOW_PX),
        close,
    };
    let weak = cx.weak_entity();
    let old = owner.cloned();
    let expected: Vec<_> = state
        .tabs
        .iter()
        .map(|t| (t.id.clone(), ws.live.tab_view_ids[&t.id]))
        .collect();
    let bounds = ws
        .live
        .splits
        .as_ref()?
        .host
        .as_ref()?
        .zones
        .add(epoch, view, expected.clone());
    let on_action: ShellActionHandler = Rc::new(move |action, window, cx| {
        let _ = weak.update(cx, |ws, cx| {
            if current(ws, epoch, id, view, old.as_ref(), cx)
                && expected
                    .iter()
                    .all(|(key, v)| ws.live.tab_view_ids.get(key) == Some(v))
            {
                ws.handle_shell_action(action, window, cx);
            }
        });
    });
    let beside = column_at_end(ws);
    Some((
        render_chat_group(&state, beside, &ws.theme, &on_action, Some(info)),
        bounds,
    ))
}

/// Whether a side column lies between the chats and the window's end. It then
/// makes room for the window buttons, otherwise the last strip has to.
pub(crate) fn column_at_end(ws: &Ws) -> bool {
    use crate::workspace_actions::browser_pane::RightPaneMode;
    use wings_shell::narrow::Side;
    if ws.shell.mirrored_dock() {
        return ws.shell.shows(Side::Left);
    }
    let pane = &ws.browser_pane;
    ws.shell.docks(Side::Right)
        && (ws.shell.overview_open
            || pane.tools.front().is_some()
            || pane.mode != RightPaneMode::Closed)
}

/// A key first tries the strip under the pointer, then the selected one and
/// finally the strip holding the main tab. One-tab strips cannot cycle.
pub(crate) enum Key {
    Number(usize),
    Cycle(bool),
    Close,
}

pub(crate) fn target(ws: &Ws, key: Key, window: &Window) -> Option<Option<String>> {
    use wings_shell::split_layout::Area;
    use wings_ui::scale::design;
    let layout = ws.live.splits.as_ref()?;
    let host = layout.host.as_ref()?;
    let mut tree = layout.tree.clone();
    let at = window.mouse_position();
    let hover = host.area.get().filter(|b| b.contains(&at)).and_then(|b| {
        let area = Area::new(
            0.,
            0.,
            design(b.size.width).into(),
            design(b.size.height).into(),
        );
        let x = f64::from(design(at.x - b.left()));
        let y = f64::from(design(at.y - b.top()));
        tree.arrange(area, design(window.viewport_size().width).into())
            .panes
            .into_iter()
            .find(|(_, r)| x >= r.x && x < r.x + r.width && y >= r.y && y < r.y + r.height)
            .map(|(p, _)| p)
    });
    let target = match key {
        Key::Number(n) => tree.select_nth(hover, n),
        Key::Cycle(forward) => tree.cycle(hover, forward),
        Key::Close => tree
            .pane(hover.unwrap_or_else(|| tree.focused_pane()))
            .map(|p| p.active().clone()),
    };
    let view = target
        .as_ref()
        .and_then(|t| tree.chat_of(t))
        .and_then(|s| s.parse::<u64>().ok());
    Some(
        ws.live
            .tab_view_ids
            .iter()
            .find(|(_, v)| Some(**v) == view)
            .map(|(id, _)| id.clone()),
    )
}
