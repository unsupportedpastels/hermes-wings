//! Same position, ID, label and query; only the listed owner changes under the press.
use super::*;
use crate::live_client::refetch_tests::harness::wait_until;
use crate::pin_sync_glue;
use wings_protocol::api::Connection;

const ID: &str = "shared";
const ROW: &str = "sidebar-chat-row-shared";
const MORE: &str = "sidebar-chat-more-shared";
const PIN: &str = "sidebar-ctx-pin";
const NEW_WINDOW: &str = "sidebar-ctx-new-window";
const BRANCH: &str = "sidebar-ctx-branch";
const URL: &str = "http://127.0.0.1:18649";

fn list(ws: &mut WingsWorkspace, profile: &str) {
    let hit = ChatRowModel {
        connection_id: Some("local".into()),
        title: "Quartz".into(),
        ..row(ID, profile)
    };
    let sb = &mut ws.workspace.sidebar;
    sb.pinned = vec![hit.clone()];
    if sb.is_searching() {
        sb.chat_list.search.rows = vec![hit];
    }
}

impl Rig {
    fn mounted(cx: &mut TestAppContext, search: bool) -> Self {
        let mut r = Rig::new(cx, ID);
        r.cx.background_executor.allow_parking();
        r.win
            .update(&mut r.cx, |ws, _, cx| {
                ws.shell.toasts.clear();
                ws.workspace.connection_id = "local".into();
                let sb = &mut ws.workspace.sidebar;
                sb.connection_id = Some("local".into());
                sb.clusters.clear();
                sb.agent_clusters.clear();
                sb.projects.clear();
                sb.agent_projects.clear();
                if search {
                    sb.apply(SidebarAction::SetSearch("quartz".into()));
                    crate::chat_search::sync_with_http(ws, None, cx);
                }
                list(ws, "default");
                for profile in ["default", "ops"] {
                    ws.live
                        .cached_pinned
                        .insert(profile.into(), [ID.into()].into());
                }
                pin_sync_glue::on_sync(ws, cx);
                cx.notify();
            })
            .unwrap();
        r.cx.run_until_parked();
        r.hover_hit();
        r
    }

    fn hover_hit(&mut self) {
        let at = self.cx.debug_bounds(ROW).expect(ROW).center();
        self.cx.simulate_mouse_move(at, None, Modifiers::none());
        self.cx.run_until_parked();
    }

    fn swap_during_press(&mut self, selector: &'static str, mods: Modifiers, draw: bool) {
        self.replace_during_press(selector, mods, draw, false);
    }

    fn replace_during_press(
        &mut self,
        selector: &'static str,
        mods: Modifiers,
        draw: bool,
        reopen: bool,
    ) {
        let update = |ws: &mut WingsWorkspace,
                      w: &mut gpui::Window,
                      cx: &mut gpui::Context<WingsWorkspace>| {
            list(ws, "ops");
            if reopen {
                let anchor = ws.workspace.sidebar.context_menu.as_ref().unwrap().anchor;
                let owner = SessionMenuOwner::from_row(&ws.workspace.sidebar.pinned[0]);
                ws.handle_sidebar_action(owner.open_menu(ID, true, anchor), w, cx);
            }
            cx.notify();
        };
        let at = self.cx.debug_bounds(selector).expect(selector).center();
        self.cx.simulate_mouse_down(at, MouseButton::Left, mods);
        if draw {
            self.win.update(&mut self.cx, update).unwrap();
            self.cx.run_until_parked();
            if !reopen && matches!(selector, BRANCH | PIN | NEW_WINDOW) {
                assert!(self.cx.debug_bounds(selector).is_none());
            } else {
                assert_eq!(self.cx.debug_bounds(selector).expect(selector).center(), at);
            }
            self.cx.simulate_mouse_up(at, MouseButton::Left, mods);
        } else {
            self.cx.update(|w, cx| {
                w.root::<WingsWorkspace>()
                    .flatten()
                    .unwrap()
                    .update(cx, |ws, cx| update(ws, w, cx));
                w.dispatch_event(
                    PlatformInput::MouseUp(MouseUpEvent {
                        position: at,
                        button: MouseButton::Left,
                        modifiers: mods,
                        click_count: 1,
                    }),
                    cx,
                );
            });
        }
        self.cx.run_until_parked();
        self.win
            .read_with(&self.cx, |ws, cx| {
                assert_eq!(
                    ws.workspace
                        .sidebar
                        .pinned
                        .first()
                        .and_then(|row| row.profile.as_deref()),
                    Some("ops")
                );
                assert_eq!(
                    ws.workspace.sidebar.context_menu.is_some(),
                    reopen,
                    "{selector} draw={draw} reopen={reopen}"
                );
                assert_eq!(cx.global::<Pcg>().0.selected, 0);
            })
            .unwrap();
        let calls = self.calls();
        assert!(calls.is_empty(), "{selector} draw={draw} {calls:?}");
    }
}

#[gpui::test]
fn held_search_open_does_not_select_the_replacement(cx: &mut TestAppContext) {
    for draw in [false, true] {
        let mut r = Rig::mounted(cx, true);
        r.swap_during_press(ROW, Modifiers::none(), draw);
        click(&mut r.cx, ROW);
        r.win
            .read_with(&r.cx, |ws, cx| {
                let c = &cx.global::<Pcg>().0;
                assert_eq!(c.tabs[c.selected].profile, "ops");
                assert_eq!(c.tabs[c.selected].chat.stored, ID);
                assert_eq!(ws.workspace.active_profile, "ops");
            })
            .unwrap();
    }
}

#[gpui::test]
fn held_more_cannot_open_a_menu_for_the_replacement(cx: &mut TestAppContext) {
    for draw in [false, true] {
        let mut r = Rig::mounted(cx, true);
        r.swap_during_press(MORE, Modifiers::none(), draw);
        r.hover_hit();
        click(&mut r.cx, MORE);
        click(&mut r.cx, BRANCH);
        r.ops_branch();
    }
}

#[gpui::test]
fn held_branch_cannot_branch_the_replacement(cx: &mut TestAppContext) {
    for draw in [false, true] {
        let mut r = Rig::mounted(cx, true);
        click(&mut r.cx, MORE);
        r.swap_during_press(BRANCH, Modifiers::none(), draw);
        r.hover_hit();
        click(&mut r.cx, MORE);
        click(&mut r.cx, BRANCH);
        r.ops_branch();
    }
}

fn pin_case(cx: &mut TestAppContext, search: bool, menu: bool, draw: bool, reopen: bool) {
    let mut r = Rig::mounted(cx, search);
    let writes = Arc::new(Mutex::new(Vec::new()));
    let seen = writes.clone();
    let _guard = PinWriteHookGuard::install(Arc::new(move |url, profile, id, pin| {
        seen.lock()
            .unwrap()
            .push((url.to_owned(), profile.to_owned(), id.to_owned(), pin));
        Ok(pin)
    }));
    r.win
        .update(&mut r.cx, |ws, _, _| {
            ws.secondary.upstream().set_connection(Some(Connection {
                profile: "default".into(),
                url: URL.into(),
                token: "synthetic".into(),
                ..Default::default()
            }));
        })
        .unwrap();
    let (selector, mods) = if menu {
        click(&mut r.cx, MORE);
        (PIN, Modifiers::none())
    } else {
        (ROW, Modifiers::shift())
    };
    r.replace_during_press(selector, mods, draw, reopen);
    let settle = |v: &mut VisualTestContext| {
        wait_until(v, |v| {
            v.update(|_, cx| pin_sync_glue::in_flight(cx).is_empty())
        })
    };
    settle(&mut r.cx);
    assert!(writes.lock().unwrap().is_empty(), "{writes:?}");
    if !reopen {
        r.hover_hit();
    }
    if menu && !reopen {
        click(&mut r.cx, MORE);
    }
    let at = r.cx.debug_bounds(selector).expect(selector).center();
    r.cx.simulate_click(at, mods);
    settle(&mut r.cx);
    assert_eq!(
        *writes.lock().unwrap(),
        [(URL.into(), "ops".into(), ID.into(), false)]
    );
    r.win
        .read_with(&r.cx, |ws, _| {
            assert!(ws.live.cached_pinned["default"].contains(ID))
        })
        .unwrap();
}

#[gpui::test]
fn held_shift_does_not_unpin_a_new_search_owner(cx: &mut TestAppContext) {
    for draw in [false, true] {
        pin_case(cx, true, false, draw, false);
    }
}

#[gpui::test]
fn held_shift_does_not_unpin_a_new_list_owner(cx: &mut TestAppContext) {
    for draw in [false, true] {
        pin_case(cx, false, false, draw, false);
    }
}

#[gpui::test]
fn held_unpin_does_not_follow_a_refreshed_search_result(cx: &mut TestAppContext) {
    for draw in [false, true] {
        pin_case(cx, true, true, draw, false);
    }
}

#[gpui::test]
fn held_unpin_does_not_follow_a_replacement_list_owner(cx: &mut TestAppContext) {
    for draw in [false, true] {
        pin_case(cx, false, true, draw, false);
    }
}

#[gpui::test]
fn held_pin_cannot_activate_a_reopened_menu(cx: &mut TestAppContext) {
    for draw in [false, true] {
        pin_case(cx, true, true, draw, true);
    }
}

#[gpui::test]
fn held_archive_does_not_remove_a_new_search_owner(cx: &mut TestAppContext) {
    let mods = Modifiers {
        alt: true,
        ..Modifiers::shift()
    };
    for draw in [false, true] {
        let mut r = Rig::mounted(cx, true);
        r.win
            .update(&mut r.cx, |ws, _, cx| {
                ws.connection_mode = crate::workspace::ConnectionMode::Fixture;
                ws.workspace.active_session_id = None;
                cx.notify();
            })
            .unwrap();
        r.cx.run_until_parked();
        r.swap_during_press(ROW, mods, draw);
        let at = r.cx.debug_bounds(ROW).expect(ROW).center();
        r.cx.simulate_click(at, mods);
        r.cx.run_until_parked();
        r.win
            .read_with(&r.cx, |ws, _| {
                assert!(ws.workspace.sidebar.pinned.is_empty())
            })
            .unwrap();
    }
}

#[gpui::test]
fn held_new_window_does_not_open_the_replacement(cx: &mut TestAppContext) {
    for draw in [false, true] {
        new_window_case(cx, draw, false);
    }
}

#[gpui::test]
fn held_new_window_cannot_activate_a_reopened_menu(cx: &mut TestAppContext) {
    for draw in [false, true] {
        new_window_case(cx, draw, true);
    }
}

fn new_window_case(cx: &mut TestAppContext, draw: bool, reopen: bool) {
    let mut r = Rig::mounted(cx, !reopen);
    let windows = |v: &mut VisualTestContext| {
        v.update(|_, cx| {
            cx.windows()
                .into_iter()
                .filter_map(|w| w.downcast::<WingsWorkspace>())
                .collect::<Vec<_>>()
        })
    };
    let existing = windows(&mut r.cx);
    click(&mut r.cx, MORE);
    r.replace_during_press(NEW_WINDOW, Modifiers::none(), draw, reopen);
    assert_eq!(
        windows(&mut r.cx).len(),
        existing.len(),
        "stale release opened a window"
    );
    if !reopen {
        r.hover_hit();
        click(&mut r.cx, MORE);
    }
    if reopen && draw {
        r.cx.simulate_keystrokes("n enter");
        r.cx.run_until_parked();
    } else if reopen {
        let at = r.cx.debug_bounds(NEW_WINDOW).unwrap().center();
        r.cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
        r.win.update(&mut r.cx, |_, _, cx| cx.notify()).unwrap();
        r.cx.run_until_parked();
        assert_eq!(r.cx.debug_bounds(NEW_WINDOW).unwrap().center(), at);
        r.cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
        r.cx.run_until_parked();
    } else {
        click(&mut r.cx, NEW_WINDOW);
    }
    let after = windows(&mut r.cx);
    assert_eq!(after.len(), existing.len() + 1);
    let opened = after
        .into_iter()
        .find(|w| !existing.iter().any(|old| old.window_id() == w.window_id()))
        .unwrap();
    opened
        .read_with(&r.cx, |ws, _| {
            assert_eq!(ws.workspace.active_profile, "ops");
            assert_eq!(ws.workspace.active_session_id.as_deref(), Some(ID));
        })
        .unwrap();
}
