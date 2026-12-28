use std::rc::Rc;

use gpui::{AlignItems, CursorStyle, Display, IntoElement, Overflow, Styled, div, px, relative};
use wings_icons::generated::Icon;
use wings_ui::Theme;

use super::*;
use crate::frame::ShellFrame;
use crate::model::{
    NavDestination, ShellAction, ShellState, StatusBarModel, UpdatePhase, noop_action_handler,
};
use crate::nav_rail::{bottom_nav_items, render_nav_rail, top_nav_items};
use crate::status_bar::{STATUS_CHIP_HEIGHT, render_status_bar};
use crate::tab_bar::{CHROME_TOGGLE_SIZE, render_tab_bar};

const fn assert_copy<T: Copy>() {}

fn nav(plugin_id: &str, id: &str, route: &str, order: i32) -> PluginNavItem {
    PluginNavItem {
        id: id.to_owned(),
        plugin_id: plugin_id.to_owned(),
        label: format!("Label {id}"),
        icon: Some(Icon::Radio),
        route: route.to_owned(),
        order,
        badge: None,
    }
}

fn status(
    plugin_id: &str,
    id: &str,
    side: PluginStatusSide,
    order: i32,
    clickable: bool,
) -> PluginStatusItem {
    PluginStatusItem {
        id: id.to_owned(),
        plugin_id: plugin_id.to_owned(),
        side,
        text: format!("Stat {id}"),
        tooltip: None,
        icon: None,
        order,
        clickable,
    }
}

fn tool(
    plugin_id: &str,
    id: &str,
    order: i32,
    icon: Option<Icon>,
    active: bool,
) -> PluginTitlebarTool {
    PluginTitlebarTool {
        id: id.to_owned(),
        plugin_id: plugin_id.to_owned(),
        label: format!("Tool {id}"),
        tooltip: None,
        icon,
        order,
        active,
    }
}

#[test]
fn nav_destination_stays_copy_and_defaults_are_empty() {
    assert_copy::<NavDestination>();
    assert_copy::<PluginStatusSide>();
    assert_eq!(PluginStatusSide::default(), PluginStatusSide::Right);

    let bar = StatusBarModel::default();
    assert!(bar.plugin_status_items.is_empty());

    let shell = ShellState::default();
    assert!(shell.plugin_nav_items.is_empty());
    assert!(shell.plugin_titlebar_tools.is_empty());
    assert!(shell.status_bar.plugin_status_items.is_empty());
    assert_eq!(shell.active_plugin_route, None);
}

#[test]
fn sort_by_order_then_id_is_deterministic_with_plugin_id_tiebreak() {
    let mut items = vec![
        nav("p2", "b", "/b", 10),
        nav("p2", "a", "/a2", 0),
        nav("p1", "a", "/a1", 0),
        nav("p3", "z", "/z", -5),
        nav("p1", "c", "/c", 0),
        nav("p1", "a", "/a1-second", 0),
    ];
    sort_by_order_then_id(&mut items, |i| {
        (i.order, i.id.as_str(), i.plugin_id.as_str())
    });
    let got: Vec<(&str, &str, &str)> = items
        .iter()
        .map(|i| (i.plugin_id.as_str(), i.id.as_str(), i.route.as_str()))
        .collect();
    assert_eq!(
        got,
        vec![
            ("p3", "z", "/z"),
            ("p1", "a", "/a1"),
            ("p1", "a", "/a1-second"),
            ("p2", "a", "/a2"),
            ("p1", "c", "/c"),
            ("p2", "b", "/b"),
        ]
    );
}

#[test]
fn sanitize_plugin_route_accepts_safe_paths_and_rejects_unsafe_ones() {
    // `?` queries remain explicitly accepted by `wings-app` (`overview_actions`) and below.
    for (raw, want) in [
        ("/kanban", "/kanban"),
        ("  /radio  ", "/radio"),
        ("/plugins/my-app_1", "/plugins/my-app_1"),
        ("/plugins/my-plugin", "/plugins/my-plugin"),
        ("/plugins/foo/bar-1_2", "/plugins/foo/bar-1_2"),
        ("/a/b/c?tab=1", "/a/b/c?tab=1"),
        ("  /plugins/demo?tab=board  ", "/plugins/demo?tab=board"),
    ] {
        assert_eq!(sanitize_plugin_route(raw).as_deref(), Some(want), "{raw}");
    }

    let exact_max = format!("/{}", "a".repeat(MAX_PLUGIN_ROUTE_CHARS - 1));
    assert_eq!(sanitize_plugin_route(&exact_max), Some(exact_max));
    let over_max = format!("/{}", "a".repeat(MAX_PLUGIN_ROUTE_CHARS));
    assert_eq!(sanitize_plugin_route(&over_max), None);

    for bad in [
        "",
        "   ",
        "relative",
        "kanban",
        "javascript:alert(1)",
        "JAVASCRIPT:void(0)",
        "data:text/html,hi",
        "https://example.com/x",
        "//evil.example",
        "///evil",
        "/a//b",
        "/..",
        "/../secret",
        "/a/../b",
        "/a/..",
        "..",
        "/a\\b",
        "/a b",
        "/a\nb",
        "/a\rb",
        "/a\tb",
        "/a\0b",
        "/a\x1fb",
        "/a\x7fb",
        "\r\n/kanban",
        "/kanban\r\n",
        "\n/kanban",
        "/kanban\n",
        "\r/kanban",
        "/kanban\r",
        "\t/kanban",
        "/kanban\t",
        "\0/kanban",
        "/kanban\x7f",
        "  \r\n/kanban  ",
        "\u{00a0}/kanban",
        "/kanban\u{00a0}",
        "/kanban#top",
        "/plugins/demo?tab=board#frag",
        "/#",
        "/%2e%2e/secret",
        "/%2E%2e/secret",
        "/%2e./secret",
        "/.%2e/secret",
        "/.%2E/secret",
        "/plugins/a%2fb",
        "/plugins/a%2Fb",
        "/plugins/a%5cb",
        "/plugins/a%5Cb",
        "/plugins/a%00b",
        "/plugins/a%0db",
        "/plugins/a%0Ab",
        "/%252e%252e/secret",
        "/plugins/demo?x=%2e%2e",
    ] {
        assert_eq!(sanitize_plugin_route(bad), None, "expected reject: {bad:?}");
    }
}

#[test]
fn sanitization_trims_truncates_utf8_drops_invalid_and_dedups() {
    let long_label = "é".repeat(MAX_PLUGIN_LABEL_CHARS + 12);
    let long_badge = "🔥".repeat(MAX_PLUGIN_BADGE_CHARS + 5);
    let long_tip = "中".repeat(MAX_PLUGIN_TOOLTIP_CHARS + 20);
    let long_id = "x".repeat(MAX_PLUGIN_ID_CHARS + 10);

    let mut valid = nav("  demo-plugin  ", &format!("  {long_id}  "), "/demo", 5);
    valid.label = format!("  {long_label}\n\t\0  ");
    valid.badge = Some(format!(" {long_badge} "));

    let mut blank_badge = nav("demo-plugin", "clean", "/clean", 2);
    blank_badge.badge = Some("  \n\t ".to_owned());

    // Duplicate (plugin_id, id): lower order (1) must win over higher order (9).
    let dup_hi = nav("demo-plugin", "dup", "/hi", 9);
    let dup_lo = nav("demo-plugin", "dup", "/lo", 1);

    let mut empty_label = nav("p", "ok", "/ok", 0);
    empty_label.label = "   \0\n ".to_owned();
    let bad_items = vec![
        nav("", "id", "/ok", 0),
        nav("p", "   ", "/ok", 0),
        nav("bad plugin", "id", "/ok", 0),
        nav("p", "bad\nid", "/ok", 0),
        nav("p", "id", "javascript:alert(1)", 0),
        nav("p", "id", "//evil.example", 0),
        nav("p", "id", "/../escape", 0),
        empty_label,
        dup_hi,
        valid,
        blank_badge,
        dup_lo,
    ];
    let out = sanitize_plugin_nav_items(&bad_items);
    assert_eq!(out.len(), 3);
    assert_eq!((out[0].id.as_str(), out[0].route.as_str()), ("dup", "/lo"));
    assert_eq!(
        (out[1].id.as_str(), out[1].badge.as_deref()),
        ("clean", None)
    );
    assert_eq!(out[2].plugin_id, "demo-plugin");
    assert_eq!(out[2].id.chars().count(), MAX_PLUGIN_ID_CHARS);
    assert_eq!(out[2].label, "é".repeat(MAX_PLUGIN_LABEL_CHARS));
    assert_eq!(
        out[2].badge.as_deref(),
        Some("🔥".repeat(MAX_PLUGIN_BADGE_CHARS).as_str())
    );

    let mut st = status("p", "s1", PluginStatusSide::Left, 0, true);
    st.text = format!("\0{long_label}");
    st.tooltip = Some(long_tip.clone());
    let mut blank_st = status("p", "s2", PluginStatusSide::Right, 1, false);
    blank_st.text = "   ".to_owned();
    let st_out = sanitize_plugin_status_items(&[blank_st, st]);
    assert_eq!(st_out.len(), 1);
    assert_eq!(st_out[0].text.chars().count(), MAX_PLUGIN_LABEL_CHARS);
    assert_eq!(
        st_out[0].tooltip.as_deref(),
        Some("中".repeat(MAX_PLUGIN_TOOLTIP_CHARS).as_str())
    );

    let mut tl = tool("p", "t1", 0, None, false);
    tl.label = long_label;
    tl.tooltip = Some("  \t ".to_owned());
    let tl_out = sanitize_plugin_titlebar_tools(&[tl]);
    assert_eq!(tl_out.len(), 1);
    assert_eq!(tl_out[0].label.chars().count(), MAX_PLUGIN_LABEL_CHARS);
    assert_eq!(tl_out[0].tooltip, None);
}

#[test]
fn sanitization_enforces_max_32_cap_keeping_lowest_orders() {
    assert_eq!(MAX_PLUGIN_CHROME_ITEMS, 32);
    let navs: Vec<_> = (0..50)
        .rev()
        .map(|i| nav("p", &format!("n{i:02}"), &format!("/r{i:02}"), i))
        .collect();
    let nav_out = sanitize_plugin_nav_items(&navs);
    assert_eq!(nav_out.len(), 32);
    assert_eq!((nav_out[0].order, nav_out[31].order), (0, 31));

    let statuses: Vec<_> = (0..50)
        .rev()
        .map(|i| status("p", &format!("s{i:02}"), PluginStatusSide::Right, i, false))
        .collect();
    let st_out = sanitize_plugin_status_items(&statuses);
    assert_eq!(st_out.len(), 32);
    assert_eq!((st_out[0].order, st_out[31].order), (0, 31));

    let tools: Vec<_> = (0..50)
        .rev()
        .map(|i| tool("p", &format!("t{i:02}"), i, Some(Icon::Radio), false))
        .collect();
    let tl_out = sanitize_plugin_titlebar_tools(&tools);
    assert_eq!(tl_out.len(), 32);
    assert_eq!((tl_out[0].order, tl_out[31].order), (0, 31));
}

#[test]
fn shell_actions_update_and_guard_active_plugin_route() {
    let mut state = ShellState {
        tab_menu_open: true,
        status_bar_menu: Some((10.0, 20.0)),
        context_usage_panel: Some((30.0, 40.0)),
        notifications_open: true,
        ..ShellState::default()
    };

    for bad in ["javascript:alert(1)", "//evil.example", "/../etc", ""] {
        state.apply_action(&ShellAction::OpenPluginRoute(bad.to_owned()));
        assert_eq!(state.active_plugin_route, None, "{bad}");
    }
    assert!(state.tab_menu_open && state.notifications_open);

    state.apply_action(&ShellAction::OpenPluginRoute("  /kanban  ".to_owned()));
    assert_eq!(state.active_plugin_route.as_deref(), Some("/kanban"));
    assert!(!state.tab_menu_open && !state.notifications_open);
    assert_eq!(state.status_bar_menu, None);
    assert_eq!(state.context_usage_panel, None);

    let snap = state.clone();
    state.apply_action(&ShellAction::InvokePluginStatus {
        plugin_id: "p".to_owned(),
        item_id: "s".to_owned(),
    });
    state.apply_action(&ShellAction::InvokePluginTitlebarTool {
        plugin_id: "p".to_owned(),
        item_id: "t".to_owned(),
    });
    assert_eq!(state, snap);

    state.apply_action(&ShellAction::SelectNav(NavDestination::Chats));
    assert_eq!(state.active_plugin_route, None);
}

#[test]
fn empty_and_invalid_lists_produce_zero_elements_and_zero_extra_handlers() {
    let h = noop_action_handler();
    let count_delta = |f: &dyn Fn() -> gpui::AnyElement| {
        let before = Rc::strong_count(&h);
        let el = f();
        let delta = Rc::strong_count(&h) - before;
        drop(el);
        delta
    };

    let empty = ShellState::default();
    let invalid = ShellState {
        plugin_nav_items: vec![nav("p", "bad", "javascript:alert(1)", 0)],
        plugin_titlebar_tools: vec![tool("", "bad", 0, None, false)],
        status_bar: StatusBarModel {
            plugin_status_items: vec![status("", "bad", PluginStatusSide::Left, 0, true)],
            ..StatusBarModel::default()
        },
        ..ShellState::default()
    };

    for theme in [Theme::dark(), Theme::light()] {
        for state in [&empty, &invalid] {
            let chips =
                plugin_status_chips(&state.status_bar, theme.text_primary(), &theme, &h, |_| {
                    None
                });
            assert!(chips.is_empty());
        }
        assert!(render_plugin_titlebar_tools(&[], &theme, &h).is_empty());
        assert!(
            render_plugin_titlebar_tools(&invalid.plugin_titlebar_tools, &theme, &h).is_empty()
        );

        let base_nav = count_delta(&|| render_nav_rail(&empty, &theme, &h).into_any_element());
        let inv_nav = count_delta(&|| render_nav_rail(&invalid, &theme, &h).into_any_element());
        assert_eq!(base_nav, inv_nav);

        let base_bar =
            count_delta(&|| render_status_bar(&empty.status_bar, &theme, &h).into_any_element());
        let inv_bar =
            count_delta(&|| render_status_bar(&invalid.status_bar, &theme, &h).into_any_element());
        assert_eq!(base_bar, inv_bar);

        let base_tab = count_delta(&|| render_tab_bar(&empty, &theme, &h).into_any_element());
        let inv_tab = count_delta(&|| render_tab_bar(&invalid, &theme, &h).into_any_element());
        assert_eq!(base_tab, inv_tab);
    }
}

#[test]
fn populated_chrome_renders_active_styles_and_handler_counts() {
    let h = noop_action_handler();
    let mut active_nav = nav("p-kb", "board", "/kanban", 0);
    active_nav.badge = Some("3".to_owned());
    let mut idle_nav = nav("p-rd", "radio", "/radio", 1);
    idle_nav.icon = None;

    let mut state = ShellState {
        active_plugin_route: Some("/kanban".to_owned()),
        plugin_nav_items: vec![idle_nav.clone(), active_nav.clone()],
        plugin_titlebar_tools: vec![
            tool("p-kb", "pin", 0, Some(Icon::Radio), true),
            tool("p-rd", "play", 1, None, false),
        ],
        status_bar: StatusBarModel {
            plugin_status_items: vec![
                status("p-rd", "now", PluginStatusSide::Left, 0, true),
                status("p-kb", "sync", PluginStatusSide::Right, 1, false),
            ],
            ..StatusBarModel::default()
        },
        ..ShellState::default()
    };

    // Active plugin route suppresses built-in nav selection except open bell tray.
    assert!(top_nav_items(&state).iter().all(|i| !i.active));
    assert!(bottom_nav_items(&state).iter().all(|i| !i.active));
    state.notifications_open = true;
    assert!(bottom_nav_items(&state)[0].active);
    state.notifications_open = false;

    for theme in [Theme::dark(), Theme::light()] {
        let fg = theme.text_primary();
        let before_st = Rc::strong_count(&h);
        let mut click_chip =
            render_plugin_status_chip(0, &state.status_bar.plugin_status_items[0], fg, &theme, &h);
        assert_eq!(Rc::strong_count(&h) - before_st, 1);
        assert_eq!(
            click_chip.style().mouse_cursor,
            Some(CursorStyle::PointingHand)
        );
        assert_eq!(
            click_chip.style().size.height,
            Some(px(STATUS_CHIP_HEIGHT).into())
        );
        let mut static_chip =
            render_plugin_status_chip(1, &state.status_bar.plugin_status_items[1], fg, &theme, &h);
        assert_eq!(Rc::strong_count(&h) - before_st, 1);
        assert_eq!(static_chip.style().mouse_cursor, None);
        drop((click_chip, static_chip));

        let chips = plugin_status_chips(&state.status_bar, fg, &theme, &h, |_| None);
        let ids: Vec<&String> = chips.iter().map(|(id, ..)| id).collect();
        assert_eq!(ids.len(), 2);
        assert_eq!(
            ids,
            plugin_status_ids(&state.status_bar)
                .iter()
                .collect::<Vec<_>>()
        );
        drop(chips);

        let before_tl = Rc::strong_count(&h);
        let mut tools = render_plugin_titlebar_tools(&state.plugin_titlebar_tools, &theme, &h);
        assert_eq!((tools.len(), Rc::strong_count(&h) - before_tl), (2, 2));
        let [tool_icon, tool_text] = tools.as_mut_slice() else {
            panic!("expected two plugin titlebar tools");
        };
        let (t0, t1) = (tool_icon.style(), tool_text.style());
        assert_eq!(t0.background, Some(theme.chrome_hover().into()));
        assert_eq!(
            (t0.size.width, t0.size.height),
            (
                Some(px(CHROME_TOGGLE_SIZE).into()),
                Some(px(CHROME_TOGGLE_SIZE).into())
            )
        );
        assert_eq!(t1.background, Some(theme.chrome().into()));
        assert_eq!(
            (t1.size.width, t1.size.height),
            (None, Some(px(CHROME_TOGGLE_SIZE).into()))
        );

        let before_tab = Rc::strong_count(&h);
        let _bar_empty = render_tab_bar(&ShellState::default(), &theme, &h).into_any_element();
        let d_empty = Rc::strong_count(&h) - before_tab;
        let before_tab2 = Rc::strong_count(&h);
        let _bar_pop = render_tab_bar(&state, &theme, &h).into_any_element();
        assert_eq!(Rc::strong_count(&h) - before_tab2, d_empty + 2);

        let _frame = ShellFrame::new()
            .build(&state, div().child("main"), &theme, &h)
            .into_any_element();
    }
}

#[test]
fn invalid_direct_mutated_active_plugin_route_preserves_builtin_highlight() {
    let mut state = ShellState {
        active_nav: NavDestination::Library,
        update_phase: Some(UpdatePhase::Available),
        ..ShellState::default()
    };
    for bad in [
        "",
        "   ",
        "relative",
        "javascript:alert(1)",
        "//evil.example",
        "/../secret",
        "/a b",
        "/a\0b",
    ] {
        state.active_plugin_route = Some(bad.to_owned());
        state.active_nav = NavDestination::Library;
        state.notifications_open = false;
        assert!(!has_active_plugin_route(&state), "{bad:?}");
        assert!(
            top_nav_items(&state)
                .iter()
                .any(|i| i.destination == NavDestination::Library && i.active),
            "{bad:?}"
        );
        state.active_nav = NavDestination::Notifications;
        assert!(
            bottom_nav_items(&state)
                .iter()
                .any(|i| i.destination == NavDestination::Notifications && i.active),
            "{bad:?}"
        );
        state.active_nav = NavDestination::Settings;
        assert!(
            bottom_nav_items(&state)
                .iter()
                .any(|i| i.destination == NavDestination::Settings && i.active),
            "{bad:?}"
        );
    }

    for good in ["/kanban", "  /kanban  "] {
        state.active_plugin_route = Some(good.to_owned());
        state.active_nav = NavDestination::Notifications;
        state.notifications_open = false;
        assert!(has_active_plugin_route(&state), "{good:?}");
        assert!(top_nav_items(&state).iter().all(|i| !i.active));
        assert!(bottom_nav_items(&state).iter().all(|i| !i.active));
        state.notifications_open = true;
        assert!(bottom_nav_items(&state)[0].active);
    }
}

#[test]
fn empty_plugin_titlebar_tools_emit_zero_wrapper_and_populated_wrapper_bounds_width() {
    let (theme, h) = (Theme::dark(), noop_action_handler());
    assert!(plugin_titlebar_tools_group(&[], &theme, &h).is_none());
    let invalid = [tool("", "bad", 0, None, false)];
    assert!(plugin_titlebar_tools_group(&invalid, &theme, &h).is_none());

    let items = vec![
        tool("p-a", "one", 0, Some(Icon::Radio), false),
        tool("p-b", "two", 1, None, true),
    ];
    let mut group = plugin_titlebar_tools_group(&items, &theme, &h).expect("wrapper div");
    let st = group.style();
    assert_eq!((st.display, st.flex_direction), (Some(Display::Flex), None));
    assert_eq!(st.align_items, Some(AlignItems::Center));
    assert_eq!(st.gap.width, Some(px(PLUGIN_TITLEBAR_TOOLS_GAP).into()));
    assert_eq!(st.min_size.width, Some(px(0.0).into()));
    assert_eq!((st.flex_grow, st.flex_shrink), (None, Some(1.0)));
    assert_eq!(
        st.max_size.width,
        Some(relative(PLUGIN_TITLEBAR_TOOLS_MAX_WIDTH_FRACTION).into())
    );
    assert_eq!(
        (st.overflow.x, st.overflow.y),
        (Some(Overflow::Hidden), Some(Overflow::Hidden))
    );

    let bar_src = include_str!("tab_bar.rs")
        .split("pub fn render_tab_bar(")
        .nth(1)
        .and_then(|r| r.split("\n#[cfg(test)]").next())
        .expect("render_tab_bar");
    assert!(bar_src.contains("plugin_titlebar_tools_group("));
    assert!(bar_src.contains("Some(g) =>"));
    assert!(bar_src.contains("None =>"));
}
