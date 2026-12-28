use std::cell::RefCell;
use std::rc::Rc;

use gpui::{
    Context, IntoElement, Modifiers, MouseButton, MouseUpEvent, PlatformInput, Render,
    TestAppContext, VisualTestContext, Window, size,
};
use wings_ui::Theme;
use wings_ui::scale::px;

use crate::context_menu::context_menu_collisions::{reset_scan_counters, scan_counters};
use crate::model::{
    AgentCardModel, BranchClusterModel, ChatRowModel, SessionMenuOwner, SidebarAction,
    SidebarState, action_handler,
};
use crate::state::render_flags::SidebarRenderFlags;

fn row(id: &str, profile: &str) -> ChatRowModel {
    ChatRowModel {
        id: id.into(),
        title: id.into(),
        profile: Some(profile.into()),
        relative_time: "5m".into(),
        ..Default::default()
    }
}

fn list(n: usize) -> SidebarState {
    let mut sb = SidebarState {
        agents: vec![AgentCardModel {
            profile: "alpha".into(),
            display_name: "Alpha".into(),
            selected: true,
            ..Default::default()
        }],
        ..Default::default()
    };
    let mut chats: Vec<_> = (0..n)
        .map(|i| BranchClusterModel::leaf(row(&format!("s-{i}"), "alpha")))
        .collect();
    chats[0].parent.selected = true;
    sb.agent_clusters.insert("alpha".into(), chats);
    sb
}

fn draw(sb: &SidebarState, theme: &Theme) {
    let _ = crate::view::render_sidebar_with_groups(sb, None, theme, &action_handler(|_, _, _| {}))
        .into_any_element();
}

fn open_first(sb: &mut SidebarState) {
    sb.apply(SidebarAction::OpenContextMenu {
        session_id: "s-0".into(),
        pinned: false,
        anchor: Default::default(),
    });
}

#[test]
fn open_and_redraw_do_not_reindex_the_list() {
    for n in [30, 500, 5000] {
        for twin in [false, true] {
            let mut sb = list(n);
            if twin {
                sb.pinned.push(ChatRowModel {
                    pinned: true,
                    ..row("s-1", "beta")
                });
            }
            reset_scan_counters();
            draw(&sb, &Theme::dark());
            let cold = scan_counters();
            reset_scan_counters();
            open_first(&mut sb);
            assert!(sb.context_menu.is_some());
            draw(&sb, &Theme::dark());
            let open = scan_counters();
            reset_scan_counters();
            draw(&sb, &Theme::light());
            let redraw = scan_counters();
            println!("n={n} twin={twin} cold={cold:?} open={open:?} redraw={redraw:?}");
            let count = n + usize::from(twin);
            assert_eq!(cold.rows_visited, count);
            assert!(open.candidate_visits <= count);
            assert_eq!(redraw.candidate_visits, 0);
            assert_eq!((open.map_builds, redraw.map_builds), (0, 0));
            assert_eq!(redraw.rows_visited, count);
            assert_eq!(redraw.stamp_checks, cold.stamp_checks);
            assert!(redraw.stamp_checks <= 30);
        }
    }
}

#[test]
fn search_and_archive_stop_collecting_flags_after_the_first_row() {
    for search in [false, true] {
        let mut sb = list(5000);
        if search {
            sb.search_query = "s-0".into();
            sb.chat_list.search.rows.push(row("s-0", "alpha"));
        } else {
            sb.pinned.push(ChatRowModel {
                archived: true,
                selected: true,
                pinned: true,
                ..row("archive", "alpha")
            });
        }
        draw(&sb, &Theme::light());
        reset_scan_counters();
        let flags = SidebarRenderFlags::for_render(&sb);
        assert_eq!(flags.has_archived, !search);
        assert_eq!(
            flags.selected_id,
            Some(if search { "s-0" } else { "archive" })
        );
        let work = scan_counters();
        println!("search={search} work={work:?}");
        assert_eq!(work.flag_rows, 1);
        assert_eq!(work.map_builds, 0);
    }
}

struct Host {
    sb: SidebarState,
    theme: Theme,
    log: Rc<RefCell<Vec<SidebarAction>>>,
}
impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let log = self.log.clone();
        crate::view::render_sidebar(&self.sb, &self.theme, move |act, _, _| {
            if !matches!(
                act,
                SidebarAction::PointAtChat(_) | SidebarAction::PointAtAgent(..)
            ) {
                log.borrow_mut().push(act);
            }
        })
    }
}

#[gpui::test]
fn more_press_tracks_the_original_owner(cx: &mut TestAppContext) {
    for theme in [Theme::light(), Theme::dark()] {
        let mut sb = list(3);
        sb.pinned.push(ChatRowModel {
            pinned: true,
            ..row("solo", "alpha")
        });
        let log = Rc::new(RefCell::new(Vec::new()));
        let track = log.clone();
        let win = cx.open_window(size(px(360.), px(810.)), move |_, _| Host {
            sb,
            theme,
            log: track,
        });
        let mut vcx = VisualTestContext::from_window(win.into(), cx);
        vcx.run_until_parked();
        let center = vcx.debug_bounds("sidebar-chat-row-solo").unwrap().center();
        vcx.simulate_mouse_move(center, None, Modifiers::none());
        vcx.run_until_parked();
        let more = vcx.debug_bounds("sidebar-chat-more-solo").unwrap().center();
        let press = |vcx: &mut VisualTestContext| {
            vcx.simulate_mouse_down(more, MouseButton::Left, Modifiers::none())
        };
        let release = |vcx: &mut VisualTestContext| {
            vcx.simulate_mouse_up(more, MouseButton::Left, Modifiers::none())
        };
        let repaint = |vcx: &mut VisualTestContext, profile: &str| {
            win.update(vcx, |h, _, cx| {
                h.sb.pinned[0].profile = Some(profile.into());
                cx.notify();
            })
            .unwrap();
            vcx.run_until_parked();
            assert_eq!(
                vcx.debug_bounds("sidebar-chat-more-solo").unwrap().center(),
                more
            );
        };
        let check = |profile: &str| {
            assert!(matches!(
                log.take().as_slice(),
                [SidebarAction::OpenOwnedContextMenu(id, true, _, SessionMenuOwner { profile: Some(p), .. })]
                if p == profile && id == "solo"
            ))
        };
        press(&mut vcx);
        repaint(&mut vcx, "alpha");
        release(&mut vcx);
        check("alpha");
        press(&mut vcx);
        repaint(&mut vcx, "beta");
        release(&mut vcx);
        assert!(
            log.take().is_empty(),
            "replacement inherited the original press"
        );
        vcx.simulate_click(more, Modifiers::none());
        check("beta");
        press(&mut vcx);
        repaint(&mut vcx, "alpha");
        repaint(&mut vcx, "beta");
        release(&mut vcx);
        assert!(
            log.take().is_empty(),
            "restored owner inherited a retired press"
        );
        // Without repaint the old listener must send the painted owner, never the replacement.
        press(&mut vcx);
        vcx.update(|w, cx| {
            w.root::<Host>()
                .flatten()
                .unwrap()
                .update(cx, |h, _| h.sb.pinned[0].profile = Some("alpha".into()));
            w.dispatch_event(
                PlatformInput::MouseUp(MouseUpEvent {
                    button: MouseButton::Left,
                    position: more,
                    modifiers: Modifiers::none(),
                    click_count: 1,
                }),
                cx,
            );
        });
        check("beta");
    }
}
#[test]
fn same_size_offscreen_replacements_invalidate_menu_and_row_together() {
    use super::{ResolvedMenu, resolve_open_menu};
    let mut sb = list(1009);
    let rows = sb.agent_clusters.get_mut("alpha").unwrap();
    rows[0].parent.lineage_root_id = Some("root".into());
    rows.last_mut().unwrap().parent = row("distant", "beta");
    open_first(&mut sb);
    let menu = sb.context_menu.clone().unwrap();
    let check = |sb: &SidebarState, blocked, builds| {
        reset_scan_counters();
        let flags = SidebarRenderFlags::for_render(sb);
        let (shown, hidden) = sb.visible_clusters_for_render_with("alpha", true, flags);
        assert!(sb.is_searching() || hidden > 0);
        assert!(shown.iter().all(|c| c.parent.id != "distant"));
        assert_eq!(shown[0].parent.row_actions.is_some(), blocked);
        assert_eq!(
            resolve_open_menu(sb, &menu),
            if blocked {
                ResolvedMenu::Stale
            } else {
                ResolvedMenu::Full
            }
        );
        let counters = scan_counters();
        assert_eq!(counters.map_builds, builds);
        assert_eq!(counters.candidate_visits, 0);
    };
    check(&sb, false, 0);
    sb.agent_clusters.get_mut("alpha").unwrap()[1008]
        .parent
        .title
        .push('!');
    check(&sb, false, 0);
    sb.agent_clusters.get_mut("alpha").unwrap()[1008]
        .parent
        .lineage_ids
        .push("root".into());
    check(&sb, true, 1);
    check(&sb, true, 0);
    sb.agent_clusters.get_mut("alpha").unwrap()[1008]
        .parent
        .lineage_ids[0] = "else".into();
    check(&sb, false, 1);
    sb.search_query = "s-0".into();
    sb.chat_list.search.rows = vec![row("s-0", "alpha")];
    check(&sb, false, 1);
    sb.chat_list.search.rows[0].connection_id = Some("alias".into());
    check(&sb, true, 1);
    sb.row_actions.connection_install_ids = [
        ("local".into(), "gateway".into()),
        ("alias".into(), "gateway".into()),
    ]
    .into();
    check(&sb, false, 1);
    // A mutation between paint and release must not trust the preceding paint result.
    let _ = SidebarRenderFlags::for_render(&sb);
    sb.chat_list.search.rows[0].profile = Some("beta".into());
    assert!(super::block_bare_mutation(&sb, "s-0"));
    check(&sb, true, 1);
}

#[test]
fn an_early_twin_stops_the_action_probe_without_poisoning_the_next_frame() {
    let mut sb = list(1507);
    draw(&sb, &Theme::dark());
    sb.pinned.push(ChatRowModel {
        pinned: true,
        ..row("s-0", "beta")
    });
    reset_scan_counters();
    open_first(&mut sb);
    assert!(sb.context_menu.is_none());
    assert_eq!(scan_counters().candidate_visits, 2);
    assert_eq!(scan_counters().map_builds, 0);
    let flags = SidebarRenderFlags::for_render(&sb);
    let pins = sb.visible_pinned_with(flags);
    assert!(pins[0].row_actions.as_ref().unwrap().unpin_eligible);
    sb.pinned[0].archived = true;
    let flags = SidebarRenderFlags::for_render(&sb);
    assert!(!flags.has_ambiguous);
    assert!(sb.visible_pinned_with(flags).is_empty());
    sb.filter.show_archived = true;
    let flags = SidebarRenderFlags::for_render(&sb);
    assert!(flags.has_ambiguous);
    assert!(
        !sb.visible_pinned_with(flags)[0]
            .row_actions
            .as_ref()
            .unwrap()
            .unpin_eligible
    );
}

#[test]
fn expanded_lists_stamp_only_collisions_and_recheck_after_folding_changes() {
    let mut sb = list(1011);
    sb.pinned.push(ChatRowModel {
        pinned: true,
        ..row("s-991", "beta")
    });
    sb.chat_list.extra.insert("alpha".into(), 1500);
    sb.agent_clusters.insert(
        "gamma".into(),
        (0..80)
            .map(|i| BranchClusterModel::leaf(row(&format!("other-{i}"), "gamma")))
            .collect(),
    );
    sb.chat_list.extra.insert("gamma".into(), 100);
    for _ in 0..2 {
        reset_scan_counters();
        let flags = SidebarRenderFlags::for_render(&sb);
        let (shown, hidden) = sb.visible_clusters_for_render_with("alpha", true, flags);
        assert_eq!((shown.len(), hidden), (1011, 0));
        for (i, cluster) in shown.iter().enumerate() {
            assert_eq!(cluster.parent.id, format!("s-{i}"));
            assert_eq!(cluster.parent.row_actions.is_some(), i == 991);
        }
        let (other, _) = sb.visible_clusters_for_render_with("gamma", false, flags);
        assert!(matches!(other, std::borrow::Cow::Borrowed(_)));
        assert_eq!(scan_counters().stamp_checks, 1);
    }
    // Same identities in the same order, now one nested child. A stale flat
    // offset would mark the wrong chat, even though the owner map is current.
    let chats = sb.agent_clusters.get_mut("alpha").unwrap();
    let nested = chats.remove(991).parent;
    chats[990].children.push(nested);
    reset_scan_counters();
    let flags = SidebarRenderFlags::for_render(&sb);
    let (shown, _) = sb.visible_clusters_for_render_with("alpha", true, flags);
    assert!(shown[990].children[0].row_actions.is_some());
    assert!(shown[991].parent.row_actions.is_none());
    assert_eq!(scan_counters().map_builds, 0);
}
