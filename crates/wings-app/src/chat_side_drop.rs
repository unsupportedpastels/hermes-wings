//! Chat-row drags retain the originating agent and machine. A center drop
//! inserts a reference; a drop near an edge moves or opens that owner's tab.
use super::*;
use gpui::{Bounds, DragMoveEvent, Pixels};
use wings_protocol::remote_owner;
use wings_shell::split_layout::Edge;
use wings_sidebar::agents::agent_order::machine_order_key;
use wings_sidebar::model::session_drag::ScopedSessionDrag as Drag;

struct Preview {
    editor: EntityId,
    target: u64,
    bounds: Bounds<Pixels>,
    edge: Edge,
    row: Drag,
    generation: u64,
    epoch: u128,
    binding: u64,
}
impl Global for Preview {}

pub(crate) fn preview(cx: &Context<Ws>) -> Option<Edge> {
    let p = cx.try_global::<Preview>()?;
    (cx.has_active_drag() && p.editor == cx.entity_id()).then_some(p.edge)
}

pub(crate) fn moving(ws: &mut Ws, ev: &DragMoveEvent<Drag>, _: &mut Window, cx: &mut Context<Ws>) {
    let at = ev.event.position;
    let bounds = ev.bounds;
    let old = preview(cx);
    let above_editor = at.y < bounds.bottom() - px(ws.transcript_follow.dock_height_cell().get().0);
    let edge = tab_drag::radial(bounds, at).filter(|_| bounds.contains(&at) && above_editor);
    if let (Some(edge), Some(target)) = (edge, ws.front_chat()) {
        let Some(c) = cx.try_global::<Pcg>().map(|g| &g.0) else {
            return;
        };
        let Some(tab) = c.index_of(target).and_then(|at| c.tabs.get(at)) else {
            return;
        };
        let p = Preview {
            editor: cx.entity_id(),
            target,
            bounds,
            edge,
            row: ev.drag(cx).clone(),
            generation: ws.live.connection_generation,
            epoch: c.pane_connection_epoch(tab),
            binding: tab.binding,
        };
        cx.set_global(p);
    } else if old.is_some() {
        cx.remove_global::<Preview>();
    }
    if old != edge {
        cx.notify();
    }
}

pub(crate) fn dropped(ws: &mut Ws, row: &Drag, w: &mut Window, cx: &mut Context<Ws>) -> bool {
    if !cx.has_global::<SplitChats>() || !cx.has_global::<Preview>() {
        return false;
    }
    let p = cx.remove_global::<Preview>();
    if p.row != *row || !p.bounds.contains(&w.mouse_position()) {
        return false;
    }
    if p.editor != cx.entity_id() || ws.front_chat() != Some(p.target) || !ws.chat_current(cx) {
        return true;
    }
    if let Some(owner) = ws.chat_owner.clone() {
        w.defer(cx, move |w, cx| {
            let _ = owner.window.update(cx, |root, cx| {
                if owner.current(root.live.connection_generation, cx) {
                    place(root, p, w, cx);
                }
            });
        });
    } else {
        place(ws, p, w, cx);
    }
    true
}

fn place(ws: &mut Ws, p: Preview, w: &mut Window, cx: &mut Context<Ws>) {
    if !ws.shell.active_nav.is_native()
        || ws.show_connect()
        || ws.live.connection_generation != p.generation
        || !ws.is_live_online(cx)
    {
        return;
    }
    let c = &cx.global::<Pcg>().0;
    let Some(tab) = c.index_of(p.target).and_then(|i| c.tabs.get(i)) else {
        return;
    };
    if p.epoch != c.pane_connection_epoch(tab) || p.binding != tab.binding {
        return;
    }
    let payload = p.row.payload;
    let profile = p.row.profile.as_deref().unwrap_or("default");
    let local = machine_order_key(ws.workspace.sidebar.connection_id.as_deref());
    let key = if let Some((machine, _)) = remote_owner::decode(profile) {
        if machine != payload.machine_key {
            return;
        }
        profile.to_owned()
    } else if payload.machine_key == local || payload.machine_key == "local" {
        profile.to_owned()
    } else {
        remote_owner::encode(&payload.machine_key, profile)
    };
    let s = &payload.session_id;
    if s.trim().is_empty() {
        return;
    }
    let Some(mut tree) = ws
        .live
        .splits
        .as_ref()
        .map(|l| l.tree.clone())
        .or_else(|| flat(ws, p.target))
    else {
        return;
    };
    let Some(target) = tree.pane_of(&p.target.to_string()) else {
        return;
    };
    if tree
        .pane(target)
        .and_then(|pane| tree.chat_of(pane.active()))
        != Some(&p.target.to_string())
    {
        return;
    }
    let Some(gateway) = c.gateway_url().map(str::to_owned) else {
        return;
    };
    ws.flush_live_draft_now(cx);
    let selected = cx.update_global::<Pcg, _>(|g, _| {
        let c = &mut g.0;
        if !c.open_session_in_new_tab(&key, s) {
            return None;
        }
        c.tabs
            .get(c.selected)
            .filter(|t| t.profile == key)
            .map(|t| t.view_id)
    });
    let Some(view) = selected else {
        return;
    };
    let id = view.to_string();
    let place = Place::Edge(p.edge);
    if let Some(tab) = tree.tab_of(&id) {
        if !tree.place_block(&[tab], target, &place) {
            tree.show(&id);
        }
    } else {
        tree.open(&id, Some(target), place);
    }
    ws.cancel_voice();
    if tree.is_split() {
        if let Some(layout) = &mut ws.live.splits {
            layout.tree = tree;
        } else {
            ws.live.splits = Some(Box::new(Layout {
                gateway,
                tree,
                host: Some(Default::default()),
            }));
        }
    }
    ws.sync_live_after(w, cx);
    ws.focus_composer(w, cx);
    keep(ws, w, cx);
    cx.notify();
}
