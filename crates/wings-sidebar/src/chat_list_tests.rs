use super::*;
use crate::model::{AgentCardModel, ProjectRowModel};

fn row(id: &str, title: &str, profile: &str) -> ChatRowModel {
    ChatRowModel {
        id: id.into(),
        title: title.into(),
        profile: Some(profile.into()),
        ..ChatRowModel::default()
    }
}

fn leaf(id: &str, title: &str) -> BranchClusterModel {
    BranchClusterModel::leaf(row(id, title, "a"))
}

fn state(chats: usize) -> SidebarState {
    SidebarState {
        agents: ["a", "b"]
            .map(|p| AgentCardModel {
                profile: p.into(),
                display_name: p.to_uppercase(),
                selected: p == "a",
                ..AgentCardModel::default()
            })
            .to_vec(),
        selected_agent: Some("a".into()),
        clusters: (0..chats)
            .map(|i| leaf(&format!("c{i}"), &format!("Chat {i}")))
            .collect(),
        ..SidebarState::default()
    }
}

fn shown(s: &SidebarState) -> (usize, usize) {
    let (rows, hidden) = s.visible_clusters_for("a", true);
    (rows.len(), hidden)
}

fn act(s: &mut SidebarState, action: ChatListAction) -> bool {
    s.apply(SidebarAction::ChatList(action))
}

#[test]
fn show_more_steps_by_ten_and_show_less_folds_only_that_agent() {
    let mut s = state(40);
    s.chat_list.extra.insert("b".into(), 10);
    assert_eq!(shown(&s), (3, 37));
    for want in [(13, 27), (23, 17), (33, 7), (40, 0)] {
        assert!(act(&mut s, ChatListAction::ShowMore("a".into())));
        assert_eq!(shown(&s), want);
    }
    assert!(!act(&mut s, ChatListAction::ShowMore("a".into())));
    assert!(act(&mut s, ChatListAction::ShowLess("a".into())));
    assert_eq!(shown(&s), (3, 37));
    assert_eq!(s.chat_list.extra.get("b"), Some(&10));
    // Twelve or fewer left are shown at once.
    assert_eq!(shown(&state(15)), (3, 12));
    let mut few = state(15);
    act(&mut few, ChatListAction::ShowMore("a".into()));
    assert_eq!(shown(&few), (15, 0));
}

#[test]
fn a_loaded_page_lands_in_view() {
    let mut s = state(40);
    act(&mut s, ChatListAction::LoadOlder("a".into()));
    s.clusters
        .extend((40..140).map(|i| leaf(&format!("c{i}"), "Older")));
    assert_eq!(shown(&s), (50, 90));
}

#[test]
fn server_results_join_local_matches_without_twins() {
    let mut s = state(5);
    s.clusters[4].parent.lineage_root_id = Some("root4".into());
    s.apply(SidebarAction::SetSearch("chat 1".into()));
    assert_eq!(shown(&s), (1, 0));
    // c3 matches by its text only, root4 is the first segment of c4, and two are not loaded.
    let mut renewed = row("c4-new", "Same talk", "a");
    renewed.lineage_root_id = Some("root4".into());
    s.chat_list.search.rows = vec![
        row("c3", "Chat 3", "a"),
        renewed,
        row("old", "Very old", "a"),
        row("other", "Elsewhere", "b"),
    ];
    let ids = |s: &SidebarState, p: &str| -> Vec<String> {
        let (rows, _) = s.visible_clusters_for(p, p == "a");
        rows.into_iter().map(|c| c.parent.id).collect()
    };
    assert_eq!(ids(&s, "a"), ["c1", "c3", "c4", "old"]);
    assert_eq!(ids(&s, "b"), ["other"]);
    assert_eq!(s.search_results(), ["c1", "c3", "c4", "old", "other"]);
    assert_eq!(s.search_result_owner("other"), Some("b"));
    // A new query drops the answer to the old one; a trailing space is not a new query.
    s.apply(SidebarAction::SetSearch("chat 1 ".into()));
    assert_eq!(s.chat_list.search.rows.len(), 4);
    s.apply(SidebarAction::SetSearch("chat".into()));
    assert!(s.chat_list.search.rows.is_empty());
}

#[test]
fn arrow_keys_stop_at_the_ends_and_enter_opens_the_marked_result() {
    let mut s = state(3);
    s.clusters[0].parent.selected = true;
    s.apply(SidebarAction::SetSearch("chat".into()));
    assert_eq!(s.search_target().as_deref(), Some("c0"));
    assert!(!s.move_search_cursor(false));
    for _ in 0..5 {
        s.move_search_cursor(true);
    }
    assert_eq!(s.search_target().as_deref(), Some("c2"));
    let (rows, _) = s.visible_clusters_for("a", true);
    let marked: Vec<bool> = rows.iter().map(|c| c.parent.selected).collect();
    assert_eq!(marked, [false, false, true]);
    assert!(s.move_search_cursor(false));
    assert_eq!(s.search_target().as_deref(), Some("c1"));
}

#[test]
fn escape_clears_the_query_before_it_closes_the_field() {
    let mut s = state(1);
    s.apply(SidebarAction::FocusSearch);
    s.apply(SidebarAction::SetSearch("x".into()));
    assert!(s.escape_search());
    assert!(s.search_query.is_empty() && s.search_focused && s.search_open);
    assert!(s.escape_search());
    assert!(!s.is_search_visible());
}

#[test]
fn a_long_answer_is_folded_and_a_huge_list_filters_quickly() {
    let mut s = state(20_000);
    s.apply(SidebarAction::SetSearch("chat".into()));
    assert_eq!(shown(&s), (SEARCH_ROWS, 20_000 - SEARCH_ROWS));
    act(&mut s, ChatListAction::ShowMore("a".into()));
    assert_eq!(shown(&s).0, 2 * SEARCH_ROWS);
    assert_eq!(s.find_chats("chat", 20).len(), 20);
    let start = std::time::Instant::now();
    for _ in 0..10 {
        assert_eq!(s.visible_clusters_for("a", true).0.len(), 2 * SEARCH_ROWS);
    }
    println!("filtering 20,000 chats once: {:?}", start.elapsed() / 10);
}

fn quartz(ordering: crate::filter::SidebarOrdering) -> SidebarState {
    let mut s = state(0);
    s.connection_id = Some("local".into());
    s.filter.ordering = ordering;
    s.pinned.push(ChatRowModel {
        pinned: true,
        connection_id: Some("local".into()),
        ..row("tip", "Quartz", "b")
    });
    let mut cluster = leaf("root", "Quartz");
    for (id, parent, depth) in [
        ("one", "root", 1),
        ("two", "root", 1),
        ("a", "root", 1),
        ("b", "a", 2),
        ("c", "b", 3),
        ("d", "c", 4),
        ("e", "d", 5),
        ("tip", "e", 6),
        ("sib", "e", 6),
    ] {
        cluster.nesting.insert(id.into(), depth);
        cluster.children.push(ChatRowModel {
            selected: id == "one",
            parent_session_id: Some(parent.into()),
            is_branch_child: true,
            ..row(id, "Other", "a")
        });
    }
    s.clusters.push(cluster);
    s.apply(SidebarAction::SetSearch("quartz".into()));
    s
}

#[test]
fn quartz_pin_does_not_select_a_folded_twin_or_reveal_descendants() {
    use crate::filter::SidebarOrdering::{Created, Updated};
    for order in [Updated, Created] {
        for answered in [false, true] {
            let mut s = quartz(order);
            assert!(s.move_search_cursor(true));
            if answered {
                s.chat_list.search.rows = vec![row("tip", "Body match", "b")];
            }
            assert!(s.visible_pinned()[0].selected);
            let (rows, _) = s.visible_clusters_for("a", true);
            let (children, hidden) = rows[0].visible_children(s.selected_session_id());
            let ids: Vec<_> = children.iter().map(|(r, _)| (&r.id, r.selected)).collect();
            assert!(
                ids.is_empty() && hidden == 0,
                "{order:?} answer={answered}: {ids:?}, hidden={hidden}"
            );
            assert_eq!(s.search_results(), ["tip", "root"]);
            assert_eq!(s.selected_session_id(), Some("one"));
        }
    }
}

#[test]
fn quartz_server_hits_stay_with_their_owner_and_both_twins_are_reachable() {
    use crate::filter::SidebarOrdering::{Created, Updated};
    for order in [Updated, Created] {
        let mut s = quartz(order);
        s.clusters[0].parent.title = "Context".into();
        s.chat_list.search.rows = vec![row("tip", "Body match", "b")];
        assert!(s.visible_clusters_for("a", true).0.is_empty(), "{order:?}");
        assert!(s.move_search_cursor(true));
        s.chat_list
            .search
            .rows
            .insert(0, row("tip", "Also found", "a"));
        assert_eq!(s.search_results(), ["tip", "tip"]);
        assert_eq!(s.search_result_owner("tip"), None);
        assert!(s.visible_pinned()[0].selected);
        let rows = s.visible_clusters_for("a", true).0;
        assert_eq!(rows[0].parent.id, "root");
        assert_eq!(rows[0].children.len(), 1);
        assert!(!rows[0].children[0].selected);
        assert!(s.move_search_cursor(true));
        assert!(!s.visible_pinned()[0].selected);
        assert!(s.visible_clusters_for("a", true).0[0].children[0].selected);
        assert!(!s.move_search_cursor(true));
        assert!(s.move_search_cursor(false));
        assert!(s.visible_pinned()[0].selected);
    }
}

#[test]
fn quartz_search_only_hit_is_not_shadowed_by_another_agents_pin_or_alias() {
    let mut s = quartz(crate::filter::SidebarOrdering::Created);
    s.clusters.clear();
    s.pinned[0].title = "Unrelated".into();
    s.chat_list.search.rows = vec![row("tip", "Body match", "a")];
    assert!(s.visible_pinned().is_empty());
    assert_eq!(s.visible_clusters_for("a", true).0[0].parent.id, "tip");
    s.projects.push(ProjectRowModel {
        sessions: vec![ChatRowModel {
            lineage_ids: vec![" tip ".into()],
            ..row("latest", "Not a title match", "a")
        }],
        ..Default::default()
    });
    assert!(s.visible_clusters_for("a", true).0.is_empty());
    assert_eq!(s.search_results(), ["latest"]);
    assert!(s.move_search_cursor(true));
    assert!(s.visible_projects()[0].sessions[0].selected);
    s.chat_list.search.rows[0].connection_id = Some("away".into());
    assert!(s.search_results().is_empty());
    assert!(s.search_target().is_none());
    assert!(s.visible_projects().is_empty());
}

#[test]
fn quartz_only_matches_in_a_named_folder_are_shown_and_the_cursor_tracks_a_rotation() {
    let mut s = quartz(crate::filter::SidebarOrdering::Updated);
    let mut folder = ProjectRowModel {
        id: "p".into(),
        name: "Quartz".into(),
        expanded: true,
        count: 10,
        clusters: std::mem::take(&mut s.clusters),
        ..Default::default()
    };
    folder.clusters[0].parent.title = "Context".into();
    s.projects.push(folder);
    assert!(s.move_search_cursor(true));
    assert!(s.visible_projects()[0].clusters.is_empty());
    let pin = &mut s.pinned[0];
    pin.lineage_ids
        .push(std::mem::replace(&mut pin.id, "current".into()));
    assert_eq!(s.search_result_owner("tip"), Some("b"));
    let target = s.owned_search_target().unwrap();
    assert_eq!(
        (
            target.connection_id.as_str(),
            target.profile.as_str(),
            target.id.as_str()
        ),
        ("local", "b", "current")
    );
    s.pinned.clear();
    s.chat_list.search.rows.push(row("tip", "Body only", "a"));
    // An otherwise valid result cannot inherit a different agent's stale cursor.
    assert_eq!(s.search_results(), ["tip"]);
    assert!(s.owned_search_target().is_none());
    assert!(s.move_search_cursor(true));
    assert_eq!(s.owned_search_target().unwrap().profile, "a");
}

#[gpui::test]
fn search_row_activation_preserves_click_modifiers_and_focus(cx: &mut gpui::TestAppContext) {
    use crate::agents::agent_card::tests::{open, press};
    use gpui::{Modifiers, MouseButton};
    wings_protocol::credentials::deny_os_keychain();
    let mut s = quartz(crate::filter::SidebarOrdering::Updated);
    s.chat_list.search.rows.push(row("tip", "Other", "a"));
    let (_, mut vcx, seen) = open(cx, s, wings_ui::Theme::dark());
    let pin = vcx.debug_bounds("sidebar-pinned-scroll").unwrap().center();
    let actions = || {
        seen.take()
            .into_iter()
            .filter(|a| !matches!(a, SidebarAction::PointAtChat(_)))
            .collect::<Vec<_>>()
    };
    let check_open = || {
        let events = actions();
        let [
            SidebarAction::ChatList(ChatListAction::OpenSearchResult {
                target,
                destination: SearchDestination::Current,
                pinned: true,
                ..
            }),
        ] = events.as_slice()
        else {
            panic!("{events:?}")
        };
        assert_eq!((target.profile.as_str(), target.id.as_str()), ("b", "tip"));
    };
    vcx.simulate_click(pin, Modifiers::none());
    vcx.run_until_parked();
    check_open();
    for key in ["enter", "space"] {
        press(&mut vcx, key);
        check_open();
    }
    let alt = Modifiers {
        alt: true,
        ..Modifiers::none()
    };
    vcx.simulate_click(pin, alt);
    vcx.run_until_parked();
    check_open();
    let ctrl = Modifiers {
        control: true,
        ..Modifiers::none()
    };
    let cmd = Modifiers {
        platform: true,
        ..Modifiers::none()
    };
    vcx.simulate_mouse_down(pin, MouseButton::Middle, Modifiers::none());
    vcx.simulate_mouse_up(pin, MouseButton::Middle, Modifiers::none());
    vcx.run_until_parked();
    let scoped = |destination| {
        SidebarAction::ChatList(ChatListAction::OpenSearchResult {
            target: SearchTarget {
                connection_id: "local".into(),
                profile: "b".into(),
                id: "tip".into(),
                root: None,
            },
            generation: 0,
            pinned: true,
            destination,
        })
    };
    let tab = scoped(SearchDestination::NewTab);
    let window = scoped(SearchDestination::NewWindow);
    assert_eq!(actions(), std::slice::from_ref(&tab));
    for (mods, expected) in [
        (ctrl, tab.clone()),
        (cmd, tab),
        (
            Modifiers {
                shift: true,
                ..ctrl
            },
            window.clone(),
        ),
        (Modifiers { shift: true, ..cmd }, window),
    ] {
        vcx.simulate_click(pin, mods);
        vcx.run_until_parked();
        assert_eq!(actions(), [expected]);
    }
    // Ambiguous twins (`a/tip` and `b/tip`) drop bare-ID Shift/Alt+Shift mutations
    // while keeping navigation above (`simplified-session-list.tsx:309,896`).
    let mut_mods = [
        (
            Modifiers { shift: true, ..alt },
            SidebarAction::ArchiveSession("tip".into()),
        ),
        (
            Modifiers {
                shift: true,
                ..Modifiers::none()
            },
            SidebarAction::SetPinned {
                session_id: "tip".into(),
                pinned: false,
            },
        ),
    ];
    for (mods, _) in &mut_mods {
        vcx.simulate_click(pin, *mods);
        vcx.run_until_parked();
        assert_eq!(actions(), []);
    }
    // Once `a/tip` is gone, the unique `b/tip` pin keeps both mutation shortcuts.
    let mut solo = quartz(crate::filter::SidebarOrdering::Updated);
    solo.clusters[0].children.retain(|r| r.id != "tip");
    let (_, mut svcx, sseen) = open(cx, solo, wings_ui::Theme::dark());
    let spin = svcx.debug_bounds("sidebar-pinned-scroll").unwrap().center();
    for (mods, expected) in mut_mods {
        svcx.simulate_click(spin, mods);
        svcx.run_until_parked();
        let got: Vec<_> = sseen
            .take()
            .into_iter()
            .filter(|a| !matches!(a, SidebarAction::PointAtChat(_)))
            .collect();
        assert_eq!(got, [expected]);
    }
}
