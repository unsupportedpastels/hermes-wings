use super::*;

#[test]
fn optional_layout_cannot_make_a_flat_file_unreadable() {
    let mut window = saved(&["a", "b"], 1, &[0]);
    window.splits = Some("x".repeat(1 << 20));
    let all = Gateways::from([(GATEWAY.to_owned(), vec![window.clone()])]);
    let output = tabs_file::serialize(&all);
    assert!(output.len() <= 1 << 20, "oversized: {}", output.len());
    window.splits = None;
    assert_eq!(tabs_file::parse(output.as_bytes())[GATEWAY], [window]);
}

#[test]
fn rebinding_drops_closed_hints_and_rejects_ambiguous_owners() {
    let window = divided(saved(&["a", "b", "c"], 1, &[]), Edge::Right);
    let tree = arrangement(&window);
    let epoch = tree.epoch();
    assert!(tree.clone().map_open(|_| Some("shared".into())).is_none());
    let mut tree = tree
        .map_open(|name| match name {
            "default/a" => Some("first".to_owned()),
            "default/c" => Some("third".to_owned()),
            _ => None,
        })
        .unwrap();
    assert_ne!(tree.epoch(), epoch);
    assert_eq!(tree.on_screen(), ["first", "third"]);
    assert!(!tree.save().contains("default"));
    assert!(tree.reopen().is_none());
}

use crate::tabs_file::split_id;
use wings_shell::split_layout::{Edge, Place, SplitLayout};

fn divided(mut window: SavedWindow, edge: Edge) -> SavedWindow {
    let mut layout = SplitLayout::new(Some(split_id(&window.tabs[0])));
    layout.open(&split_id(&window.tabs[1]), None, Place::Edge(edge));
    for tab in &window.tabs[2..] {
        layout.open(&split_id(tab), None, Place::END);
    }
    layout.show(&split_id(&window.tabs[window.front.unwrap()]));
    window.splits = Some(layout.save());
    window
}

fn arrangement(window: &SavedWindow) -> SplitLayout {
    let names: HashSet<_> = window.tabs.iter().map(split_id).collect();
    let raw = window.splits.as_deref().expect("missing split on restart");
    let layout = SplitLayout::restore(raw, |_| true).unwrap();
    let present: HashSet<_> = layout
        .panes()
        .into_iter()
        .flat_map(|p| p.tabs())
        .map(|t| layout.chat_of(t).unwrap().to_owned())
        .collect();
    assert_eq!(present, names);
    layout
}

#[gpui::test]
fn restart_keeps_each_windows_groups_and_forgets_retired_views(cx: &mut TestAppContext) {
    let main = divided(saved(&["a", "b", "c"], 1, &[0]), Edge::Right);
    let second = divided(saved(&["d", "e"], 1, &[]), Edge::Bottom);
    let rig = launch(cx, "split-back", vec![main.clone(), second.clone()], true);
    let other = others(cx, rig.main)[0];
    sync(cx, rig.main);
    sync(cx, other);
    cx.update(flush);
    let file = tabs_file::load(&rig.dir.join("wings-tabs.json"));
    let back = &file[GATEWAY];
    assert_eq!(arrangement(&back[0]).save(), main.splits.unwrap());
    assert_eq!(arrangement(&back[1]).save(), second.splits.unwrap());
    assert_eq!(back[0].front, Some(1));
    assert_eq!(back[0].pinned, [0]);
    let id = tab_id(cx, rig.main, "c");
    act(cx, rig.main, Act::CloseTab(id));
    let back = cx.update(saved_now);
    assert_eq!(
        arrangement(&back[GATEWAY][0]).on_screen(),
        ["default/a", "default/b"]
    );
    assert_eq!(back[GATEWAY][1].splits, file[GATEWAY][1].splits);
    let id = tab_id(cx, other, "d");
    act(cx, other, Act::CloseTab(id));
    assert!(cx.update(saved_now)[GATEWAY][1].splits.is_none());
}

#[gpui::test]
fn two_unsent_chats_and_a_stored_chat_have_distinct_places(cx: &mut TestAppContext) {
    let mut window = saved(&["same", "", ""], 0, &[]);
    window.tabs[1].draft = "default:__new__:a".into();
    window.tabs[2].draft = "default:__new__:b".into();
    let window = divided(window, Edge::Left);
    let rig = launch(cx, "split-drafts", vec![window], true);
    sync(cx, rig.main);
    let file = cx.update(saved_now);
    let back = &file[GATEWAY][0];
    assert_eq!(back.tabs.len(), 3);
    assert_eq!(arrangement(back).panes()[0].tabs().len(), 2);
    assert_ne!(split_id(&back.tabs[1]), split_id(&back.tabs[2]));
}
