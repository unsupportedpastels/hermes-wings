//! Paging through the mounted keymap, including the row's own nested menu button.
use crate::bootstrap::install_app_menus;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::register_globals;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{RuntimeOptions, install_test_guards};
use gpui::{
    FocusHandle, Focusable, Modifiers, ScrollHandle, TestAppContext, VisualTestContext,
    WindowHandle, point, px, size,
};
use wings_transcript::model::{MessageRole, TranscriptMessage};

fn setup(cx: &mut TestAppContext) {
    install_test_guards();
    cx.update(|app| {
        register_globals(app, RuntimeOptions::default(), None);
        install_app_menus(app);
    });
}

fn fixture(machine: &str, id: &str) -> LoadedWorkspace {
    let mut loaded = LoadedWorkspace::from_value(&serde_json::json!({
        "meta": {"host":{"connection_id":machine}},
        "agents": [{"name":"default", "is_default":true}],
        "sessions": [{"id":id, "profile":"default", "title":"Harbor", "source":"desktop"}]
    }))
    .unwrap();
    loaded.sessions.get_mut(id).unwrap().messages = (0..40)
        .map(|n| TranscriptMessage {
            id: format!("row-{n}"),
            role: if n % 2 == 0 {
                MessageRole::User
            } else {
                MessageRole::Assistant
            },
            content: format!("{machine} observation {n}"),
            ..Default::default()
        })
        .collect();
    loaded
}

struct Chat {
    win: WindowHandle<WingsWorkspace>,
    v: VisualTestContext,
    row: FocusHandle,
    scroll: ScrollHandle,
}

impl Chat {
    fn open(cx: &mut TestAppContext, machine: &str) -> Self {
        let loaded = fixture(machine, "harbor");
        let win = cx.open_window(size(px(1280.), px(700.)), |_, c| {
            WingsWorkspace::from_loaded(
                loaded,
                ConnectionMode::Fixture,
                RuntimeOptions::default(),
                c,
            )
        });
        let mut v = VisualTestContext::from_window(win.into(), cx);
        win.update(&mut v, |ws, w, c| {
            w.activate_window();
            ws.focus_composer(w, c);
        })
        .unwrap();
        v.simulate_accessibility_activation();
        v.run_until_parked();
        let row = v.debug_bounds("sidebar-chat-row-harbor").unwrap();
        v.simulate_click(row.center(), Modifiers::default());
        v.simulate_mouse_move(point(px(800.), px(380.)), None, Modifiers::default());
        v.run_until_parked();
        let (row, scroll) = win
            .update(&mut v, |ws, w, c| {
                assert_eq!(ws.workspace.active_session_id.as_deref(), Some("harbor"));
                assert_eq!(ws.workspace.connection_id, machine);
                (w.focused(c).unwrap(), ws.transcript_scroll.clone())
            })
            .unwrap();
        let page = scroll.bounds().size.height;
        assert!(page > px(0.) && scroll.max_offset().y > page * 2.);
        let mut chat = Self {
            win,
            v,
            row,
            scroll,
        };
        chat.assert_focus("sidebar-row");
        chat
    }

    fn assert_focus(&mut self, id: &str) {
        let json = self.v.update(|w, _| w.debug_a11y_tree_json().unwrap());
        let tree: serde_json::Value = serde_json::from_str(&json).unwrap();
        let node = &tree["nodes"][tree["gpui_focus"].as_str().unwrap()];
        assert!(node["element_id"].as_str().unwrap().contains(id), "{node}");
        assert!(node["aria"]["label"].as_str().unwrap().contains("Harbor"));
    }

    fn step(&mut self, key: &str, pages: f32) {
        let at = self.scroll.offset().y;
        let page = self.scroll.bounds().size.height;
        let focus = self.v.update(|w, c| w.focused(c).unwrap());
        self.v.simulate_keystrokes(key);
        self.v.run_until_parked();
        assert_eq!(self.scroll.offset().y, at + page * pages, "{key}");
        assert!(self.v.update(|w, _| focus.is_focused(w)));
    }
}

#[gpui::test]
fn page_keys_after_clicking_a_chat_row(cx: &mut TestAppContext) {
    setup(cx);
    let mut a = Chat::open(cx, "west");
    let mut b = Chat::open(cx, "east");
    assert_ne!(a.row, b.row);
    let start = a.scroll.offset().y;
    b.v.refresh().unwrap();
    b.v.run_until_parked();
    // Dispatch to B even though A is globally active and shows the same chat ID.
    a.v.update(|w, _| w.activate_window());
    a.v.run_until_parked();
    assert_eq!(a.v.read(|cx| cx.active_window()), Some(a.win.into()));
    b.step("pagedown", -1.);
    assert_eq!(a.scroll.offset().y, start);
    b.v.update(|w, _| w.activate_window());
    b.v.simulate_keystrokes("tab");
    b.assert_focus("sidebar-more");
    b.step("pageup", 0.);
    b.step("pagedown", 0.);
    b.v.simulate_keystrokes("tab");
    b.assert_focus("portal-tab-harbor");
    b.step("pageup", 0.);
    b.v.simulate_keystrokes("shift-tab shift-tab");
    assert!(b.v.update(|w, _| b.row.is_focused(w) && b.row.is_rendered(w)));
    b.step("pageup", 1.);
    a.v.update(|w, _| w.activate_window());
    a.step("pagedown", -1.);
    assert_eq!(b.scroll.offset().y, px(0.));
}

#[gpui::test]
fn row_pages_respect_bindings_and_editors(cx: &mut TestAppContext) {
    setup(cx);
    let mut chat = Chat::open(cx, "west");
    for key in ["shift-pagedown", "alt-pagedown"] {
        chat.step(key, 0.);
    }
    chat.v
        .update(|_, c| super::set_stored(Some(r#"{"conversation.scrollPageDown":[]}"#), c));
    chat.step("pagedown", 0.);
    chat.v.update(|_, c| super::set_stored(None, c));
    chat.step("pagedown", -1.);
    chat.win
        .update(&mut chat.v, |ws, w, c| {
            ws.begin_rename_session("harbor", w, c)
        })
        .unwrap();
    chat.v.run_until_parked();
    chat.v.simulate_input("Reef");
    chat.step("pageup", 0.);
    chat.step("pagedown", 0.);
    chat.win
        .update(&mut chat.v, |ws, w, c| {
            assert!(ws.rename_input.focus_handle(c).is_focused(w));
            assert_eq!(ws.rename_input.read(c).text(), "Reef");
        })
        .unwrap();
}

#[gpui::test]
fn retired_row_does_not_grant_paging_to_a_replacement(cx: &mut TestAppContext) {
    setup(cx);
    let mut chat = Chat::open(cx, "west");
    chat.win
        .update(&mut chat.v, |ws, _, c| {
            let replacement = fixture("west", "pier");
            ws.workspace.sidebar = replacement.sidebar;
            ws.workspace.sessions.extend(replacement.sessions);
            crate::workspace::cached_panes::redraw_sidebar(ws, c);
            c.notify();
        })
        .unwrap();
    chat.v.run_until_parked();
    assert!(chat.v.debug_bounds("sidebar-chat-row-harbor").is_none());
    let pier = chat.v.debug_bounds("sidebar-chat-row-pier").unwrap();
    chat.v.update(|w, c| {
        assert!(!chat.row.is_rendered(w));
        w.focus(&chat.row, c);
    });
    chat.step("pagedown", 0.);
    chat.v.simulate_click(pier.center(), Modifiers::default());
    chat.v.run_until_parked();
    chat.assert_focus("sidebar-row");
    assert!(
        chat.win
            .read_with(&chat.v, |ws, _| ws.workspace.active_session_id.as_deref()
                == Some("pier"))
            .unwrap()
    );
    chat.step("pagedown", -1.);
}

#[gpui::test]
fn paging_excludes_nested_input_and_reused_row_handle(cx: &mut TestAppContext) {
    use gpui::{AppContext, Entity, InteractiveElement, ParentElement, Styled, div};
    use wings_composer::ComposerInput;
    use wings_sidebar::{
        model::ChatRowModel, row_gestures::clicked_row_focused, rows::render_chat_row,
    };

    struct Row {
        input: Entity<ComposerInput>,
        button: FocusHandle,
        machine: String,
    }
    impl gpui::Render for Row {
        fn render(
            &mut self,
            _: &mut gpui::Window,
            _: &mut gpui::Context<Self>,
        ) -> impl gpui::IntoElement {
            let row = ChatRowModel {
                id: "twin".into(),
                title: "Harbor".into(),
                connection_id: Some(self.machine.clone()),
                ..Default::default()
            };
            render_chat_row(&row, &wings_ui::Theme::dark(), |_, _, _| {})
                .track_focus(&self.button)
                .child(
                    div()
                        .id("inner")
                        .tab_index(0)
                        .size(px(30.))
                        .debug_selector(|| "nested-button".into()),
                )
                .child(
                    div()
                        .w(px(230.))
                        .h(px(34.))
                        .debug_selector(|| "nested-input".into())
                        .child(self.input.clone()),
                )
        }
    }
    setup(cx);
    let win = cx.open_window(size(px(640.), px(100.)), |w, c| {
        w.activate_window();
        Row {
            input: c.new(|c| ComposerInput::new("", true, c)),
            button: c.focus_handle().tab_stop(true),
            machine: "west".into(),
        }
    });
    let mut v = VisualTestContext::from_window(win.into(), cx);
    v.run_until_parked();
    let row = v.debug_bounds("sidebar-chat-row-twin").unwrap();
    let at = point(row.origin.x + px(55.), row.center().y);
    v.simulate_click(at, Modifiers::default());
    assert!(v.update(|w, c| clicked_row_focused(w, c)));
    win.update(&mut v, |row, _, c| {
        row.machine = "east".into();
        c.notify()
    })
    .unwrap();
    v.run_until_parked();
    win.update(&mut v, |row, w, c| {
        assert!(row.button.is_focused(w) && row.button.is_rendered(w));
        assert!(!clicked_row_focused(w, c));
    })
    .unwrap();
    v.simulate_click(at, Modifiers::default());
    assert!(v.update(|w, c| clicked_row_focused(w, c)));
    let button = v.debug_bounds("nested-button").unwrap();
    v.simulate_click(button.center(), Modifiers::default());
    win.update(&mut v, |row, w, c| {
        assert!(row.button.contains_focused(w, c) && !row.button.is_focused(w));
        assert!(!clicked_row_focused(w, c));
    })
    .unwrap();
    let input = v.debug_bounds("nested-input").unwrap();
    v.simulate_click(input.center(), Modifiers::default());
    v.simulate_input("tide");
    win.update(&mut v, |row, w, c| {
        assert!(row.input.focus_handle(c).is_focused(w));
        assert_eq!(row.input.read(c).text(), "tide");
        assert!(!clicked_row_focused(w, c));
    })
    .unwrap();
}

#[gpui::test]
fn window_picker_owns_pages_even_if_the_chat_row_keeps_focus(cx: &mut TestAppContext) {
    setup(cx);
    let mut chat = Chat::open(cx, "west");
    chat.win
        .update(&mut chat.v, |ws, _, c| {
            ws.workspace
                .sidebar
                .agents
                .push(wings_sidebar::model::AgentCardModel {
                    profile: "scout".into(),
                    display_name: "Scout".into(),
                    ..Default::default()
                });
            crate::workspace::cached_panes::redraw_sidebar(ws, c);
            c.notify();
        })
        .unwrap();
    chat.v.run_until_parked();
    let trigger = chat.v.debug_bounds("portal-new-session-picker").unwrap();
    chat.v
        .simulate_click(trigger.center(), Modifiers::default());
    chat.v.run_until_parked();
    chat.v.update(|w, c| w.focus(&chat.row, c));
    chat.v.run_until_parked();
    chat.v.update(|w, c| {
        assert!(wings_sidebar::is_new_session_picker_open(w, c));
        assert!(wings_sidebar::row_gestures::clicked_row_focused(w, c));
    });
    chat.step("pagedown", 0.);
    chat.v.simulate_keystrokes("escape");
    chat.v.update(|w, c| {
        assert!(!wings_sidebar::is_new_session_picker_open(w, c));
        w.focus(&chat.row, c);
    });
    chat.step("pagedown", -1.);
}
