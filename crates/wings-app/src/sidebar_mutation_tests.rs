//! Exercise dispatch through the window, including mouse-up against the last painted frame.
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
use crate::live_client::refetch_tests::harness::{drain_rpcs, wait_until};
use crate::pin_sync_glue;
use crate::tab_menu_glue::owner_collisions::PinWriteHookGuard;
use crate::workspace::{ConnectionMode, WingsWorkspace as Ws};
use crate::{RuntimeOptions, install_test_guards};
use gpui::{
    BorrowAppContext, Modifiers, MouseButton, MouseUpEvent, Pixels, PlatformInput, Point,
    TestAppContext, VisualTestContext, WindowHandle,
};
use serde_json::json;
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc::unbounded_channel;
use wings_protocol::api::{Connection, Event};
use wings_protocol::core::Client;
use wings_sidebar::model::{
    AgentCardModel, BranchClusterModel, ChatRowModel, SessionColor, SessionMenuOwner,
    SidebarAction as Sa,
};

const URL: &str = "http://127.0.0.1:18647";
const ID: &str = "share-42";
type Write = (String, String, String, bool);

fn connection() -> Connection {
    Connection {
        url: URL.into(),
        profile: "alpha".into(),
        token: "synthetic".into(),
        ..Default::default()
    }
}

fn row(profile: &str) -> ChatRowModel {
    ChatRowModel {
        id: ID.into(),
        title: "One".into(),
        profile: Some(profile.into()),
        connection_id: Some("local".into()),
        pinned: true,
        ..Default::default()
    }
}

fn window(cx: &mut TestAppContext) -> WindowHandle<Ws> {
    cx.add_window(|w, cx| {
        let mut ws = Ws::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Connected,
            RuntimeOptions::default(),
            cx,
        );
        w.activate_window();
        ws.workspace.active_profile = "alpha".into();
        ws.workspace.connection_id = "local".into();
        ws.secondary.upstream().set_connection(Some(connection()));
        ws.live.connection_generation = 7;
        ws.live
            .cached_pinned
            .insert("alpha".into(), [ID.to_owned()].into());
        let sb = &mut ws.workspace.sidebar;
        sb.connection_id = Some("local".into());
        sb.selected_agent = Some("alpha".into());
        sb.agents = vec![AgentCardModel {
            profile: "alpha".into(),
            selected: true,
            ..Default::default()
        }];
        sb.pinned = vec![row("alpha")];
        pin_sync_glue::on_sync(&mut ws, cx);
        ws
    })
}

struct Rig {
    win: WindowHandle<Ws>,
    vcx: VisualTestContext,
    writes: Arc<Mutex<Vec<Write>>>,
    _hook: PinWriteHookGuard,
}

impl Rig {
    fn new(cx: &mut TestAppContext) -> Self {
        install_test_guards();
        let writes = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&writes);
        let hook = PinWriteHookGuard::install(Arc::new(move |url, profile, id, pinned| {
            sink.lock()
                .unwrap()
                .push((url.to_owned(), profile.to_owned(), id.to_owned(), pinned));
            Ok(pinned)
        }));
        let (tx, mut rx) = unbounded_channel();
        let mut c = Client::new(tx);
        c.connect(connection());
        c.event(Event::Connecting(String::new()));
        c.event(Event::Connected);
        for (id, method, params) in drain_rpcs(&mut rx) {
            if method == "session.list" {
                let result = if params["scope"] == "stored" {
                    json!({"sessions":[{"id":ID,"title":"One","last_active":1.0}]})
                } else {
                    json!({"sessions":[]})
                };
                c.event(Event::Result {
                    id,
                    result: Ok(result),
                });
            }
        }
        cx.update(|cx| {
            register_globals(cx, RuntimeOptions::default(), None);
            cx.set_global(Pcg(c));
        });
        let win = window(cx);
        let vcx = VisualTestContext::from_window(win.into(), cx);
        vcx.background_executor.allow_parking();
        vcx.run_until_parked();
        Self {
            win,
            vcx,
            writes,
            _hook: hook,
        }
    }

    fn release(
        &mut self,
        selector: &'static str,
        modifiers: Modifiers,
        change: impl FnOnce(&mut Ws),
    ) {
        let position = self.vcx.debug_bounds(selector).expect(selector).center();
        self.vcx
            .simulate_mouse_down(position, MouseButton::Left, modifiers);
        self.vcx.update(|w, cx| {
            w.root::<Ws>()
                .flatten()
                .unwrap()
                .update(cx, |ws, _| change(ws));
            w.dispatch_event(
                PlatformInput::MouseUp(MouseUpEvent {
                    button: MouseButton::Left,
                    position,
                    modifiers,
                    click_count: 1,
                }),
                cx,
            );
        });
    }

    fn check(&mut self, expected: &[Write]) {
        wait_until(&mut self.vcx, |v| {
            v.update(|_, cx| pin_sync_glue::in_flight(cx).is_empty())
        });
        assert_eq!(*self.writes.lock().unwrap(), expected);
    }
}

fn add_twin(ws: &mut Ws) {
    let other = ChatRowModel {
        pinned: false,
        ..row("beta")
    };
    ws.workspace
        .sidebar
        .agent_clusters
        .insert("beta".into(), vec![BranchClusterModel::leaf(other)]);
}

#[gpui::test]
fn shift_rechecks_the_list_before_optimistic_unpin(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx);
    r.release("sidebar-chat-row-share-42", Modifiers::shift(), add_twin);
    let stayed = r
        .win
        .read_with(&r.vcx, |ws, _| ws.live.cached_pinned["alpha"].contains(ID))
        .unwrap();
    r.check(&[]);
    assert!(stayed);
    r.win
        .update(&mut r.vcx, |ws, _, cx| {
            ws.workspace.sidebar.agent_clusters.clear();
            cx.notify();
        })
        .unwrap();
    r.vcx.run_until_parked();
    r.release("sidebar-chat-row-share-42", Modifiers::shift(), |_| {});
    r.check(&[(URL.into(), "alpha".into(), ID.into(), false)]);
}

#[gpui::test]
fn alt_shift_rechecks_lineage_before_removing_fixture_rows(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx);
    let mods = Modifiers {
        alt: true,
        ..Modifiers::shift()
    };
    r.win
        .update(&mut r.vcx, |ws, _, cx| {
            ws.connection_mode = ConnectionMode::Fixture;
            ws.workspace.sidebar.pinned[0].lineage_root_id = Some("ancestor".into());
            cx.notify();
        })
        .unwrap();
    r.vcx.run_until_parked();
    r.release("sidebar-chat-row-share-42", mods, |ws| {
        ws.workspace.sidebar.pinned.push(ChatRowModel {
            id: "other-tip".into(),
            lineage_ids: vec!["ancestor".into()],
            ..row("beta")
        });
    });
    r.win
        .update(&mut r.vcx, |ws, _, cx| {
            assert_eq!(ws.workspace.sidebar.pinned.len(), 2);
            ws.workspace.sidebar.pinned.pop();
            cx.notify();
        })
        .unwrap();
    r.vcx.run_until_parked();
    r.release("sidebar-chat-row-share-42", mods, |_| {});
    assert!(
        r.win
            .read_with(&r.vcx, |ws, _| ws.workspace.sidebar.pinned.is_empty())
            .unwrap()
    );
}

#[gpui::test]
fn menu_pin_cannot_follow_a_replacement_or_machine_change(cx: &mut TestAppContext) {
    for change in 0..4 {
        let mut r = Rig::new(cx);
        let pt = r
            .vcx
            .debug_bounds("sidebar-chat-row-share-42")
            .unwrap()
            .center();
        r.vcx
            .simulate_mouse_down(pt, MouseButton::Right, Modifiers::none());
        r.vcx.run_until_parked();
        r.release("sidebar-ctx-pin", Modifiers::none(), |ws| match change {
            0 => ws.workspace.sidebar.pinned[0] = row("beta"),
            1 => ws.live.connection_generation += 1,
            2 => ws.workspace.sidebar.pinned.clear(),
            _ => ws.workspace.sidebar.pinned[0].connection_id = Some("other".into()),
        });
        r.check(&[]);
        r.win
            .read_with(&r.vcx, |ws, _| {
                assert!(ws.live.cached_pinned["alpha"].contains(ID))
            })
            .unwrap();
    }
}

#[gpui::test]
fn menu_pin_uses_the_clicked_profile_not_the_foreground(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx);
    r.win
        .update(&mut r.vcx, |ws, _, cx| {
            ws.workspace.sidebar.pinned[0] = row("beta");
            ws.live
                .cached_pinned
                .insert("beta".into(), [ID.to_owned()].into());
            cx.notify();
        })
        .unwrap();
    r.vcx.run_until_parked();
    let pt = r
        .vcx
        .debug_bounds("sidebar-chat-row-share-42")
        .unwrap()
        .center();
    r.vcx
        .simulate_mouse_down(pt, MouseButton::Right, Modifiers::none());
    r.vcx.run_until_parked();
    r.release("sidebar-ctx-pin", Modifiers::none(), |_| {});
    r.check(&[(URL.into(), "beta".into(), ID.into(), false)]);
    r.win
        .read_with(&r.vcx, |ws, _| {
            assert!(ws.live.cached_pinned["alpha"].contains(ID))
        })
        .unwrap();
}

#[gpui::test]
fn direct_mutations_reject_a_search_collision_with_no_secondary_effects(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx);
    r.win
        .update(&mut r.vcx, |ws, w, cx| {
            ws.secondary.upstream().set_connection(None);
            ws.shell.toasts.clear();
            ws.workspace.sidebar.search_query = "One".into();
            ws.workspace.sidebar.chat_list.search.rows = vec![ChatRowModel {
                connection_id: Some("elsewhere".into()),
                ..row("alpha")
            }];
            for action in [
                Sa::RenameSession(ID.into()),
                Sa::DeleteSession(ID.into()),
                Sa::ToggleUnread(ID.into()),
                Sa::ArchiveSession(ID.into()),
                Sa::UnarchiveSession(ID.into()),
                Sa::SetSessionColor {
                    session_id: ID.into(),
                    color: Some(SessionColor::Orange),
                },
            ] {
                ws.handle_sidebar_action(action, w, cx);
            }
            assert!(ws.rename.is_none() && ws.delete.is_none());
            assert!(ws.shell.toasts.is_empty());
            assert!(
                !cx.global::<Pcg>()
                    .0
                    .session_extras
                    .get(ID)
                    .is_some_and(|s| s.unread)
            );
            assert!(!ws.workspace.sidebar.is_session_unread(ID));
            assert!(ws.workspace.sidebar.session_colors.is_empty());
            ws.workspace.sidebar.chat_list.search.rows.clear();
            ws.handle_sidebar_action(Sa::ToggleUnread(ID.into()), w, cx);
            assert!(cx.global::<Pcg>().0.session_extras[ID].unread);
            ws.handle_sidebar_action(
                Sa::SetSessionColor {
                    session_id: ID.into(),
                    color: Some(SessionColor::Orange),
                },
                w,
                cx,
            );
            assert_eq!(
                ws.workspace.sidebar.session_colors.get(ID),
                Some(&SessionColor::Orange)
            );
        })
        .unwrap();
}

#[gpui::test]
fn offline_set_pin_rechecks_owner_and_keeps_valid_clicks(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx);
    r.win
        .update(&mut r.vcx, |ws, w, cx| {
            ws.connection_mode = ConnectionMode::Fixture;
            add_twin(ws);
            let action = Sa::SetPinned {
                session_id: ID.into(),
                pinned: false,
            };
            ws.handle_sidebar_action(action.clone(), w, cx);
            assert_eq!(ws.workspace.sidebar.pinned, [row("alpha")]);
            ws.workspace.sidebar.agent_clusters.clear();
            ws.handle_sidebar_action(action, w, cx);
            assert!(ws.workspace.sidebar.pinned.is_empty());
        })
        .unwrap();
}

fn unpin_menu(anchor: Point<Pixels>) -> Sa {
    Sa::OpenUnpinContextMenu {
        session_id: ID.into(),
        owner: SessionMenuOwner::from_row(&row("alpha")),
        generation: 7,
        anchor,
    }
}

#[gpui::test]
fn unpin_replaces_group_and_full_menu_in_only_its_window(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx);
    let other = window(cx);
    let anchor = Point::default();
    let owner = SessionMenuOwner::from_row(&row("alpha"));
    for win in [other, r.win] {
        win.update(&mut r.vcx, |ws, w, cx| {
            ws.handle_sidebar_or_hover(owner.open_menu(ID, true, anchor), w, cx);
            assert!(ws.workspace.sidebar.context_menu.is_some());
        })
        .unwrap();
    }
    r.win
        .update(&mut r.vcx, |ws, w, cx| {
            add_twin(ws);
            ws.group_chats.sidebar.menu_room_id = Some("room".into());
            ws.group_chats.sidebar.menu_anchor = Some(anchor);
            ws.handle_sidebar_or_hover(unpin_menu(anchor), w, cx);
            assert!(ws.workspace.sidebar.is_unpin_menu_open_for(ID, &owner, 7));
            let old = crate::export_unopened_glue::take_menu_owner(ws, ID, cx);
            assert_eq!(
                (ws.group_chats.sidebar.menu_room_id.as_ref(), old),
                (None, None)
            );
        })
        .unwrap();
    other
        .update(&mut r.vcx, |ws, _, cx| {
            assert_eq!(
                crate::export_unopened_glue::take_menu_owner(ws, ID, cx),
                Some(owner)
            );
        })
        .unwrap();
}

#[gpui::test]
fn saved_chat_holds_both_unpin_actions_until_confirmed(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx);
    let folder = std::env::temp_dir().join(format!("wings-saved-unpin-{}", std::process::id()));
    r.win
        .update(&mut r.vcx, |ws, w, cx| {
            cx.update_global::<Pcg, _>(|g, _| {
                g.0.keep_chats_in(folder.clone());
                let (path, _) = g.0.list_image(json!({})).unwrap().write(None);
                assert!(path.is_file());
                let (tx, _rx) = unbounded_channel();
                g.0 = Client::new(tx);
                g.0.keep_chats_in(folder.clone());
                g.0.connect(connection());
                g.0.show_saved_list().unwrap();
                assert!(g.0.chats_unconfirmed());
            });
            std::fs::remove_dir_all(&folder).unwrap();
            add_twin(ws);
            let menu = unpin_menu(Point::default());
            let unpin = Sa::UnpinOwnedSession {
                session_id: ID.into(),
                owner: SessionMenuOwner::from_row(&row("alpha")),
                generation: 7,
            };
            ws.handle_sidebar_or_hover(menu.clone(), w, cx);
            assert!(ws.workspace.sidebar.context_menu.is_none());
            assert!(crate::saved_sidebar::holds(ws, &unpin, cx));
            cx.update_global::<Pcg, _>(|g, _| {
                g.0.confirm_list(std::iter::empty());
            });
            assert!(!crate::saved_sidebar::holds(ws, &unpin, cx));
            ws.handle_sidebar_or_hover(menu, w, cx);
            assert!(ws.workspace.sidebar.context_menu.is_some());
        })
        .unwrap();
}

#[gpui::test]
fn shifted_search_refresh_and_ambiguous_press_cannot_pin(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx);
    r.win
        .update(&mut r.vcx, |ws, _, cx| {
            ws.live.cached_pinned.get_mut("alpha").unwrap().clear();
            let sb = &mut ws.workspace.sidebar;
            sb.pinned.clear();
            sb.agent_clusters.insert(
                "alpha".into(),
                vec![BranchClusterModel::leaf(ChatRowModel {
                    pinned: false,
                    ..row("alpha")
                })],
            );
            cx.notify();
        })
        .unwrap();
    r.vcx.run_until_parked();
    r.release("sidebar-chat-row-share-42", Modifiers::shift(), |ws| {
        ws.workspace.sidebar.search_query = "One".into();
        ws.workspace.sidebar.chat_list.search.rows = vec![row("beta")];
    });
    r.check(&[]);
    r.win
        .update(&mut r.vcx, |ws, w, cx| {
            assert!(!ws.live.cached_pinned["alpha"].contains(ID));
            ws.handle_sidebar_action(Sa::TogglePin(ID.into()), w, cx);
            ws.workspace.sidebar.search_query.clear();
            add_twin(ws);
            cx.notify();
        })
        .unwrap();
    r.check(&[]);
    r.vcx.run_until_parked();
    r.release("sidebar-chat-row-share-42", Modifiers::shift(), |ws| {
        ws.workspace.sidebar.agent_clusters.remove("beta");
    });
    r.check(&[]);
    r.win.update(&mut r.vcx, |_, _, cx| cx.notify()).unwrap();
    r.vcx.run_until_parked();
    r.release("sidebar-chat-row-share-42", Modifiers::shift(), |_| {});
    r.check(&[(URL.into(), "alpha".into(), ID.into(), true)]);
}

#[gpui::test]
fn captured_menu_pins_dialog_owner_and_rejects_a_late_twin(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx);
    r.win
        .update(&mut r.vcx, |ws, w, cx| {
            ws.workspace.sidebar.pinned[0] = row("beta");
            let menu =
                SessionMenuOwner::from_row(&row("beta")).open_menu(ID, true, Point::default());
            ws.handle_sidebar_or_hover(menu.clone(), w, cx);
            ws.handle_sidebar_or_hover(Sa::RenameSession(ID.into()), w, cx);
            assert_eq!(ws.rename.take().unwrap().owner.as_deref(), Some("beta"));
            ws.handle_sidebar_or_hover(menu.clone(), w, cx);
            ws.handle_sidebar_or_hover(Sa::DeleteSession(ID.into()), w, cx);
            assert_eq!(ws.delete.take().unwrap().profile.as_deref(), Some("beta"));
            ws.handle_sidebar_or_hover(menu, w, cx);
            ws.workspace.sidebar.pinned.push(row("alpha"));
            ws.handle_sidebar_or_hover(Sa::DeleteSession(ID.into()), w, cx);
            assert!(ws.delete.is_none());
            assert!(ws.workspace.sidebar.context_menu.is_none());
        })
        .unwrap();
}
#[gpui::test]
fn dismissed_menu_cannot_turn_into_a_shortcut(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx);
    let pt = r
        .vcx
        .debug_bounds("sidebar-chat-row-share-42")
        .unwrap()
        .center();
    r.vcx
        .simulate_mouse_down(pt, MouseButton::Right, Modifiers::none());
    r.vcx.run_until_parked();
    r.release("sidebar-ctx-pin", Modifiers::none(), |ws| {
        ws.workspace.sidebar.dismiss_context_menu();
    });
    r.check(&[]);
    // The window's direct shortcut still targets its tab, even if only the other
    // agent's same-ID pin is in this list.
    r.win
        .update(&mut r.vcx, |ws, w, cx| {
            ws.workspace.active_session_id = Some(ID.into());
            ws.workspace.sidebar.pinned = vec![row("beta")];
            ws.live
                .cached_pinned
                .insert("beta".into(), [ID.to_owned()].into());
            ws.handle_sidebar_action(Sa::TogglePin(ID.into()), w, cx);
            assert!(ws.live.cached_pinned["beta"].contains(ID));
        })
        .unwrap();
    r.check(&[(URL.into(), "alpha".into(), ID.into(), false)]);
}

#[gpui::test]
fn old_row_cannot_archive_after_a_rebind_before_sync(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx);
    r.win
        .update(&mut r.vcx, |ws, _, _| {
            ws.secondary.upstream().set_connection(None);
            ws.shell.toasts.clear();
        })
        .unwrap();
    let mods = Modifiers {
        alt: true,
        ..Modifiers::shift()
    };
    r.release("sidebar-chat-row-share-42", mods, |ws| {
        ws.live.connection_generation += 1
    });
    r.win
        .update(&mut r.vcx, |ws, _, cx| {
            assert!(ws.shell.toasts.is_empty());
            pin_sync_glue::on_sync(ws, cx);
        })
        .unwrap();
    r.vcx.run_until_parked();
    r.release("sidebar-chat-row-share-42", mods, |_| {});
    r.win
        .read_with(&r.vcx, |ws, _| assert_eq!(ws.shell.toasts.len(), 1))
        .unwrap();
}
#[gpui::test]
fn move_rejects_a_late_machine_twin_before_readiness(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx);
    r.win
        .update(&mut r.vcx, |ws, w, cx| {
            ws.connection_mode = ConnectionMode::Disconnected;
            ws.shell.toasts.clear();
            let menu =
                SessionMenuOwner::from_row(&row("alpha")).open_menu(ID, true, Point::default());
            let action = Sa::MoveSessionToProject {
                session_id: ID.into(),
                project_id: Some("project".into()),
            };
            ws.handle_sidebar_or_hover(menu.clone(), w, cx);
            ws.workspace.sidebar.pinned.push(ChatRowModel {
                connection_id: Some("other".into()),
                ..row("alpha")
            });
            ws.handle_sidebar_or_hover(action.clone(), w, cx);
            assert!(ws.shell.toasts.is_empty());
            ws.workspace.sidebar.pinned.pop();
            ws.handle_sidebar_or_hover(menu, w, cx);
            ws.handle_sidebar_or_hover(action, w, cx);
            assert_eq!(ws.shell.toasts.len(), 1);
        })
        .unwrap();
}
