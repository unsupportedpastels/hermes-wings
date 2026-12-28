//! Untrusted-text sanitization, cap, and visibility-toggle tests for plugin status-bar
//! chips in the right-click status-bar customization menu (`parity13b #18`).

use std::cell::RefCell;
use std::rc::Rc;

use gpui::{
    App, Context, IntoElement, Render, TestAppContext, VisualTestContext, Window, px, size,
};
use wings_ui::Theme;

use crate::model::{ShellAction, ShellActionHandler, ShellState};
use crate::plugin_contrib::{
    MAX_PLUGIN_CHROME_ITEMS, MAX_PLUGIN_LABEL_CHARS, PluginStatusItem, PluginStatusSide,
    sanitize_plugin_status_items,
};
use crate::status_bar::status_bar_menu::{
    STATUS_BAR_CMD_RESET, STATUS_BAR_CMD_SHOW_ALL, apply_status_bar_command,
    build_status_bar_menu_surface, default_hidden_status_items, is_status_bar_layout_default,
    status_bar_toggle_command,
};

fn chip(
    plugin_id: &str,
    id: &str,
    text: &str,
    side: PluginStatusSide,
    order: i32,
) -> PluginStatusItem {
    PluginStatusItem {
        id: id.to_owned(),
        plugin_id: plugin_id.to_owned(),
        side,
        text: text.to_owned(),
        tooltip: None,
        icon: None,
        order,
        clickable: true,
    }
}

struct MenuHost {
    state: ShellState,
    handler: ShellActionHandler,
}

impl Render for MenuHost {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        build_status_bar_menu_surface(&self.state, &Theme::dark(), &self.handler)
    }
}

#[test]
fn plugin_status_items_strip_bidi_and_reject_slash_ids() {
    let items = vec![
        chip(
            "demo",
            "ok",
            " \u{202E}Build\x07\n OK\u{2066} ",
            PluginStatusSide::Right,
            1,
        ),
        chip(
            "demo",
            "only-ctrl",
            "\u{200F}\x1b\n\t",
            PluginStatusSide::Right,
            2,
        ),
        chip("a/b", "c", "Spoofed plugin", PluginStatusSide::Right, 3),
        chip("a", "b/c", "Spoofed id", PluginStatusSide::Right, 4),
        chip(
            "demo",
            "long",
            &"x".repeat(MAX_PLUGIN_LABEL_CHARS + 20),
            PluginStatusSide::Left,
            0,
        ),
        chip(
            "demo",
            "ok",
            "Duplicate later order",
            PluginStatusSide::Right,
            9,
        ),
    ];
    let clean = sanitize_plugin_status_items(&items);
    assert_eq!(clean.len(), 2, "got {clean:?}");
    assert_eq!(clean[0].id, "long");
    assert_eq!(clean[0].text.chars().count(), MAX_PLUGIN_LABEL_CHARS);
    assert_eq!(clean[1].id, "ok");
    assert_eq!(clean[1].text, "Build OK");

    let many: Vec<_> = (0..MAX_PLUGIN_CHROME_ITEMS + 10)
        .map(|i| {
            chip(
                "demo",
                &format!("c{i}"),
                &format!("Chip {i}"),
                PluginStatusSide::Right,
                i as i32,
            )
        })
        .collect();
    assert_eq!(
        sanitize_plugin_status_items(&many).len(),
        MAX_PLUGIN_CHROME_ITEMS
    );
}

#[gpui::test]
fn plugin_chips_toggle_and_appear_in_status_bar_menu(cx: &mut TestAppContext) {
    let mut state = ShellState {
        hidden_items: default_hidden_status_items(),
        ..ShellState::default()
    };
    state.status_bar.plugin_status_items = vec![
        chip("demo", "left", "Left Chip", PluginStatusSide::Left, 0),
        chip(
            "demo",
            "right",
            "Right\u{202E} Chip",
            PluginStatusSide::Right,
            1,
        ),
        chip("demo", "left", "Dup", PluginStatusSide::Left, 5),
        chip("bad/p", "x", "Nope", PluginStatusSide::Right, 2),
    ];

    let seen = Rc::new(RefCell::new(Vec::<ShellAction>::new()));
    let seen_cb = Rc::clone(&seen);
    let handler: ShellActionHandler = Rc::new(move |act, _: &mut Window, _: &mut App| {
        seen_cb.borrow_mut().push(act);
    });
    let st_clone = state.clone();
    let win = cx.open_window(size(px(600.0), px(900.0)), |_, _| MenuHost {
        state: st_clone,
        handler,
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    let _ = vcx.refresh();
    vcx.run_until_parked();

    let left_b = vcx
        .debug_bounds("portal-status-bar-menu-item-demo/left")
        .expect("demo/left menu row");
    let right_b = vcx
        .debug_bounds("portal-status-bar-menu-item-demo/right")
        .expect("demo/right menu row");
    let ver_b = vcx
        .debug_bounds("portal-status-bar-menu-item-version-client")
        .expect("version-client menu row");
    assert!(left_b.top() < right_b.top(), "left before right");
    assert!(
        right_b.top() < ver_b.top(),
        "plugin rows before trailing version pills"
    );
    assert!(
        vcx.debug_bounds("portal-status-bar-menu-item-bad/p/x")
            .is_none()
    );

    vcx.simulate_click(right_b.center(), gpui::Modifiers::none());
    vcx.run_until_parked();
    assert_eq!(
        seen.borrow().as_slice(),
        &[ShellAction::RunCommand(status_bar_toggle_command(
            "demo/right"
        ))]
    );

    // Unknown plugin ID is rejected; active plugin ID toggles hidden_items.
    assert!(!apply_status_bar_command(
        &mut state,
        &status_bar_toggle_command("ghost/missing")
    ));
    assert!(apply_status_bar_command(
        &mut state,
        &status_bar_toggle_command("demo/right")
    ));
    assert!(state.hidden_items.contains("demo/right"));
    assert!(
        !is_status_bar_layout_default(&state.hidden_items),
        "hiding a plugin chip marks layout non-default so prefs persist it"
    );

    // Show all and reset restore hidden plugin chips.
    assert!(apply_status_bar_command(
        &mut state,
        STATUS_BAR_CMD_SHOW_ALL
    ));
    assert!(!state.hidden_items.contains("demo/right"));
    assert!(apply_status_bar_command(
        &mut state,
        &status_bar_toggle_command("demo/left")
    ));
    assert!(apply_status_bar_command(&mut state, STATUS_BAR_CMD_RESET));
    assert!(!state.hidden_items.contains("demo/left"));
    assert!(is_status_bar_layout_default(&state.hidden_items));
}
