//! Rail badges for the Inbox and Routines, and the tab menu's chat actions.

use gpui::{App, Context, Window};
use wings_shell::model::TAB_COMMAND_PREFIX;

pub(crate) use crate::live_client::sync::inbox::refresh_inbox;
use crate::live_client::sync::{conn_key, inbox};
use crate::workspace::WingsWorkspace;
use crate::workspace_mutations::norm_profile;

/// Runs a chat action of the tab menu. `false` when `command` is not one.
pub(crate) fn run_tab_command(
    ws: &mut WingsWorkspace,
    command: &str,
    w: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    let parts = command
        .strip_prefix(TAB_COMMAND_PREFIX)
        .and_then(|rest| rest.split_once(':'));
    let Some((verb, tab_id)) = parts else {
        return false;
    };
    if crate::tab_menu_glue::show_submenu(ws, verb) {
        cx.notify();
        return true;
    }
    crate::tab_menu_glue::actions::run(ws, verb, tab_id, w, cx);
    true
}

/// Copies the unread results of all agents and the active agent's routines into the rail.
pub(crate) fn sync_badges(ws: &mut WingsWorkspace, cx: &mut App) {
    let Some(key) = conn_key(ws, cx) else {
        return;
    };
    let profile = norm_profile(&ws.workspace.active_profile);
    let unread = inbox::unread(&key, cx);
    let attention = ws.live.cached_routines.get(profile).map_or(0, |rows| {
        rows.iter().filter(|r| r.failed || r.overdue).count()
    });
    ws.shell.show_inbox = unread.is_some();
    ws.shell.inbox_unread = unread.unwrap_or_default();
    ws.shell.routines_attention = attention;
}

#[cfg(test)]
#[path = "inbox_delta_tests.rs"]
mod inbox_delta_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
    use crate::live_client::sync::inbox::{touches_inbox, unread_from};
    use crate::{RuntimeOptions, install_test_guards};
    use serde_json::json;
    use wings_overview::model::RoutineRowModel;
    use wings_protocol::core::Client;
    use wings_protocol::sidebar_model::SidebarSession;
    use wings_sidebar::model::SidebarAction;

    #[test]
    fn only_routine_runs_touch_the_inbox() {
        install_test_guards();
        let (tx, _) = tokio::sync::mpsc::unbounded_channel();
        let client = Client::new(tx);
        // With no known runs, leave unrecognized updates to the incoming row read.
        let ids = ["a".to_owned(), "cron_j1_20261222".into()];
        assert!(touches_inbox(ids.iter(), &client, &[], None, false));
        assert!(!touches_inbox(ids[..1].iter(), &client, &[], None, false));
    }

    #[test]
    fn known_chats_skip_the_inbox_unless_they_are_items() {
        install_test_guards();
        let (tx, _) = tokio::sync::mpsc::unbounded_channel();
        let client = Client::new(tx);
        let rows = [SidebarSession {
            id: "a".into(),
            source: "desktop".into(),
            ..Default::default()
        }];
        let ids = ["a".to_owned(), "cron_j1_20261222".into()];
        assert!(touches_inbox(ids.iter(), &client, &rows, None, true));
        assert!(!touches_inbox(ids[..1].iter(), &client, &rows, None, true));
        assert!(touches_inbox(
            ids[..1].iter(),
            &client,
            &rows,
            Some("a"),
            true
        ));
        assert_eq!(
            unread_from(&json!({"items": [], "unread_count": 4})),
            Some(4)
        );
        assert_eq!(unread_from(&json!({"items": []})), None);
    }

    #[gpui::test]
    fn the_tab_menu_acts_on_its_chat(cx: &mut gpui::TestAppContext) {
        use crate::fixture_loader::LoadedWorkspace;
        use crate::workspace::ConnectionMode;
        install_test_guards();
        let opts = RuntimeOptions::default();
        cx.update(|cx| register_globals(cx, opts.clone(), None));
        let window = cx.add_window(|_, cx| {
            let mut loaded = LoadedWorkspace::empty(Some("fixture".into()));
            loaded.create_new_chat(None);
            loaded.create_new_chat(None);
            WingsWorkspace::from_loaded(loaded, ConnectionMode::Fixture, opts, cx)
        });
        window
            .update(cx, |ws, w, cx| {
                let ids: Vec<String> = ws.workspace.sessions.keys().cloned().collect();
                for id in &ids {
                    ws.handle_sidebar_action(SidebarAction::SelectSession(id.clone()), w, cx);
                }
                let open = ws.shell.tabs.len();
                assert!(open >= 2);
                let tab = ws.shell.tabs[0].id.clone();
                assert!(run_tab_command(ws, &format!("tab:rename:{tab}"), w, cx));
                assert!(ws.rename.is_some());
                ws.rename = None;
                assert!(run_tab_command(ws, &format!("tab:archive:{tab}"), w, cx));
                assert!(!ws.shell.tabs.iter().any(|t| t.id == tab));
                assert!(run_tab_command(ws, "tab:close-all:", w, cx));
                assert!(
                    !ws.shell
                        .tabs
                        .iter()
                        .any(|t| t.has_session && ids.contains(&t.id))
                );
                assert!(!run_tab_command(ws, "toggle-sidebar", w, cx));
            })
            .unwrap();
    }

    #[gpui::test]
    fn badges_follow_the_active_agent(cx: &mut gpui::TestAppContext) {
        install_test_guards();
        let opts = RuntimeOptions::default();
        cx.update(|cx| register_globals(cx, opts.clone(), None));
        let window = cx.add_window(|w, cx| WingsWorkspace::new_for_options(opts, w, cx));
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        cx.update(|cx| cx.set_global(Pcg(wings_protocol::core::Client::new(tx))));
        window
            .update(cx, |ws, _, cx| {
                let Some(key) = conn_key(ws, cx) else {
                    panic!("a connection key");
                };
                ws.workspace.active_profile = "a".into();
                inbox::seed_home(key, [("a", Some(3)), ("b", None)], cx);
                let row = |failed| RoutineRowModel {
                    id: "r".into(),
                    name: "R".into(),
                    schedule_label: String::new(),
                    enabled: true,
                    last_run_label: None,
                    failed,
                    overdue: false,
                    result: None,
                };
                ws.live.cached_routines.insert("a".into(), vec![row(true)]);
                ws.live.cached_routines.insert("b".into(), vec![row(false)]);
                sync_badges(ws, cx);
                let sh = &ws.shell;
                assert_eq!(
                    (sh.show_inbox, sh.inbox_unread, sh.routines_attention),
                    (true, 3, 1)
                );
                ws.workspace.active_profile = "b".into();
                sync_badges(ws, cx);
                let sh = &ws.shell;
                assert_eq!(
                    (sh.show_inbox, sh.inbox_unread, sh.routines_attention),
                    (true, 3, 0)
                );
            })
            .unwrap();
    }
}
