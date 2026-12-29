//! First placement from the ordinary strip. A launch without a mounted
//! split surface must keep the flat path, even when the file has a layout.
use super::*;
use wings_shell::tab_drag::{self, GroupDrop};

#[path = "chat_split_menu.rs"]
pub(crate) mod menu;

pub(crate) struct SplitChats;
impl Global for SplitChats {}

pub(crate) fn watch(ws: &Ws, w: &Window, cx: &mut Context<Ws>) {
    if !cx.has_global::<SplitChats>() || !ws.is_live_mode() || ws.chat_owner.is_some() {
        return;
    }
    if !cx.has_global::<wings_sidebar::view::NewChatContext>() {
        cx.set_global(wings_sidebar::view::NewChatContext(menu::open));
    }
    let weak = cx.weak_entity();
    tab_drag::watch_flat(w.window_handle().window_id(), cx, move |ids, cx| {
        let entity = weak.upgrade()?;
        capture(entity.read(cx), ids, cx)
    });
}

fn capture(ws: &Ws, ids: &[String], cx: &App) -> Option<GroupDrop> {
    if ws.live.splits.is_some()
        || !ws.shell.active_nav.is_native()
        || ws.show_connect()
        || ids.is_empty()
        || ids.len() >= ws.shell.tabs.len()
        || crate::workspace_mutations::group_chat_glue::has_active_room(ws)
    {
        return None;
    }
    let client = &cx.try_global::<Pcg>()?.0;
    let front = ws.front_chat()?;
    let source = ids
        .iter()
        .map(|id| Some((id.clone(), *ws.live.tab_view_ids.get(id)?)))
        .collect::<Option<Vec<_>>>()?;
    let initial = source
        .iter()
        .map(|(_, v)| *v)
        .chain([front])
        .map(|view| {
            let t = client.tabs.get(client.index_of(view)?)?;
            Some((client.pane_connection_epoch(t), t.binding))
        })
        .collect::<Option<Vec<_>>>()?;
    Some(GroupDrop {
        epoch: ws.live.connection_generation,
        front,
        edge: None,
        before: None,
        source,
        initial: Some(initial),
    })
}

#[path = "chat_side_drop.rs"]
pub(crate) mod sidebar;

fn flat(ws: &Ws, front: u64) -> Option<SplitLayout> {
    let mut ids = ws
        .shell
        .visual_tabs()
        .into_iter()
        .map(|t| ws.live.tab_view_ids.get(&t.id).map(u64::to_string));
    let mut tree = SplitLayout::new(Some(ids.next()??));
    for id in ids {
        tree.open(&id?, None, Place::END);
    }
    tree.show(&front.to_string());
    Some(tree)
}

pub(super) fn start(
    ws: &mut Ws,
    ids: &[String],
    drop: GroupDrop,
    w: &mut Window,
    cx: &mut Context<Ws>,
) {
    if !cx.has_global::<SplitChats>() {
        return;
    }
    let Some(edge) = drop.edge else {
        return;
    };
    let Some(mut held) = capture(ws, ids, cx) else {
        return;
    };
    held.edge = Some(edge);
    if held != drop {
        return;
    }
    let Some(mut tree) = flat(ws, drop.front) else {
        return;
    };
    let source = drop
        .source
        .iter()
        .map(|(_, v)| tree.tab_of(&v.to_string()))
        .collect::<Option<Vec<_>>>();
    let Some(source) = source else {
        return;
    };
    if !tree.place_block(&source, tree.focused_pane(), &Place::Edge(edge)) || !tree.is_split() {
        return;
    }
    let Some(gateway) = cx.global::<Pcg>().0.gateway_url().map(str::to_owned) else {
        return;
    };
    ws.flush_live_draft_now(cx);
    ws.live.splits = Some(Box::new(Layout {
        gateway,
        tree,
        host: Some(Default::default()),
    }));
    ws.handle_shell_action(
        wings_shell::model::ShellAction::SelectTab(ids[0].clone()),
        w,
        cx,
    );
    keep(ws, w, cx);
    cx.notify();
}
