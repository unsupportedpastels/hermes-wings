use std::rc::Rc;

use gpui::{IntoElement, Modifiers, MouseButton, MouseUpEvent, PlatformInput, TestAppContext};
use wings_ui::Theme;

use super::collision_tests::{agent, base_state, chat, hover, midpoint, open, owner};
use crate::context_menu::context_menu_collisions::{reset_scan_counters, scan_counters};
use crate::model::{BranchClusterModel, SidebarAction};

#[gpui::test]
fn sideactions_retained_press_across_redraw_and_aba(cx: &mut TestAppContext) {
    let mut sb = base_state();
    sb.agents.push(agent("gamma", false));
    sb.pinned = vec![
        chat("p0", "alpha", true),
        chat("twin", "beta", true),
        chat("p1", "alpha", true),
    ];
    sb.agent_clusters.insert(
        "alpha".into(),
        vec![BranchClusterModel::leaf(chat("twin", "alpha", false))],
    );
    sb.agent_clusters.insert(
        "gamma".into(),
        vec![BranchClusterModel::leaf(chat("twin", "gamma", false))],
    );
    let (win, mut vcx, log) = open(cx, sb, Theme::dark());
    let pt = midpoint(&mut vcx, "sidebar-chat-row-p0", "sidebar-chat-row-p1");
    hover(&mut vcx, pt);
    let more = vcx.debug_bounds("sidebar-chat-more-twin").unwrap().center();

    // Hold More on beta/twin, swap to gamma/twin at same index, redraw, release -> nothing.
    vcx.simulate_mouse_down(more, MouseButton::Left, Modifiers::none());
    win.update(&mut vcx, |h, _, cx| {
        h.state.pinned[1] = chat("twin", "gamma", true);
        cx.notify();
    })
    .unwrap();
    vcx.run_until_parked();
    vcx.simulate_mouse_up(more, MouseButton::Left, Modifiers::none());
    vcx.run_until_parked();
    assert!(log.take().is_empty(), "stale More release must do nothing");

    // Open gamma/twin menu, hold Unpin, swap A -> B -> A with redraws, release -> nothing.
    vcx.simulate_click(more, Modifiers::none());
    vcx.run_until_parked();
    let _ = log.take();
    let anchor = win
        .read_with(&vcx, |h, _| h.state.context_menu.as_ref().unwrap().anchor)
        .unwrap();
    let unpin_pt = vcx.debug_bounds("sidebar-ctx-pin").unwrap().center();
    vcx.simulate_mouse_down(unpin_pt, MouseButton::Left, Modifiers::none());
    for prof in ["beta", "gamma"] {
        win.update(&mut vcx, |h, _, cx| {
            h.state.pinned[1] = chat("twin", prof, true);
            h.state.apply(SidebarAction::OpenUnpinContextMenu {
                session_id: "twin".into(),
                owner: owner("local", prof),
                generation: 0,
                anchor,
            });
            cx.notify();
        })
        .unwrap();
        vcx.run_until_parked();
    }
    assert_eq!(
        vcx.debug_bounds("sidebar-ctx-pin").unwrap().center(),
        unpin_pt
    );
    vcx.update(|w, cx| {
        w.dispatch_event(
            PlatformInput::MouseUp(MouseUpEvent {
                button: MouseButton::Left,
                position: unpin_pt,
                modifiers: Modifiers::none(),
                click_count: 1,
            }),
            cx,
        );
    });
    vcx.run_until_parked();
    assert!(
        log.take().is_empty(),
        "A->B->A Unpin release must do nothing"
    );

    // Same-update retained bare-ID mutations on ambiguous or removed rows are rejected.
    let mut bare = base_state();
    bare.pinned.push(chat("twin", "beta", true));
    bare.agent_clusters.insert(
        "alpha".into(),
        vec![BranchClusterModel::leaf(chat("twin", "alpha", false))],
    );
    assert!(!bare.apply(SidebarAction::TogglePin("twin".into())));
    assert!(!bare.apply(SidebarAction::SetPinned {
        session_id: "twin".into(),
        pinned: true,
    }));
    assert!(!bare.apply(SidebarAction::DeleteSession("twin".into())));
    assert!(!bare.apply(SidebarAction::ToggleUnread("twin".into())));
    assert_eq!(bare.pinned.len(), 1);
    assert_eq!(bare.agent_clusters["alpha"].len(), 1);
}

#[test]
fn sideactions_scan_counts_30_500_5000() {
    let handler: crate::model::SidebarActionHandler = Rc::new(|_, _, _| {});
    for n in [30_usize, 500, 5_000] {
        for with_twin in [false, true] {
            for extra in [0_usize, 10_000] {
                if !with_twin && extra == 0 {
                    continue;
                }
                let mut sb = base_state();
                sb.agents.extend(
                    ["gamma", "delta", "eps"]
                        .into_iter()
                        .map(|p| agent(p, false)),
                );
                sb.agent_clusters.insert(
                    "alpha".into(),
                    (0..n)
                        .map(|i| BranchClusterModel::leaf(chat(&format!("s-{i}"), "alpha", false)))
                        .collect(),
                );
                if extra > 0 {
                    sb.chat_list.extra.insert("alpha".into(), extra);
                }
                if with_twin {
                    sb.agent_clusters.get_mut("alpha").unwrap()[0].parent.id = "twin".into();
                    sb.pinned.push(chat("twin", "beta", true));
                }
                for (label, theme) in [("dark", Theme::dark()), ("light", Theme::light())] {
                    reset_scan_counters();
                    let _ = crate::view::render_sidebar_with_groups(&sb, None, &theme, &handler)
                        .into_any_element();
                    let c = scan_counters();
                    println!(
                        "scan_count n={n} twin={with_twin} extra={extra} theme={label} scans={} visited={} stamped={}",
                        c.scans, c.rows_visited, c.stamp_checks
                    );
                    assert_eq!(c.scans, 1, "must scan once per render across 5 agents");
                    assert_eq!(c.rows_visited, n + usize::from(with_twin));
                    if !with_twin {
                        assert_eq!(c.stamp_checks, 0);
                    } else if extra == 0 {
                        assert!(c.stamp_checks <= 30, "capped render must not stamp all {n}");
                    }
                }
            }
        }
    }
}
