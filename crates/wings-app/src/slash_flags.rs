//! Consumes one-shot UI flags produced by local slash commands in `wings-protocol`
//! (`model_picker`, `palette_picker`, `session_picker`, `starmap_open`, `bot_notice`).
//!
//! Each workspace window drains only the tab whose `view_id` it currently displays so
//! multi-window sessions never steal another window's picker or toast.

use gpui::{BorrowAppContext, Context, Window};
use wings_composer::model::{ComposerAction, ComposerMenu};
use wings_protocol::core::Tab;
use wings_shell::model::{ShellAction, ToastTone};

use crate::globals::ProtocolClientGlobal as Pcg;
use crate::workspace::WingsWorkspace;

type Ws = WingsWorkspace;
type Cx<'a> = Context<'a, Ws>;

#[derive(Default)]
struct Pending {
    model_picker: bool,
    palette_picker: bool,
    session_picker: bool,
    starmap_open: bool,
    bot_notice: Option<(String, String)>,
}

impl Pending {
    fn has_any(tab: &Tab) -> bool {
        tab.model_picker
            || tab.palette_picker
            || tab.session_picker
            || tab.starmap_open
            || tab.bot_notice.is_some()
    }

    fn take(tab: &mut Tab) -> Self {
        Self {
            model_picker: std::mem::take(&mut tab.model_picker),
            palette_picker: std::mem::take(&mut tab.palette_picker),
            session_picker: std::mem::take(&mut tab.session_picker),
            starmap_open: std::mem::take(&mut tab.starmap_open),
            bot_notice: tab.bot_notice.take(),
        }
    }
}

/// Drains pending slash-command UI flags on `view_id` and opens the matching surface.
pub(crate) fn drain(ws: &mut Ws, view_id: u64, window: &mut Window, cx: &mut Cx<'_>) {
    if !cx.has_global::<Pcg>() || !ws.is_live_mode() {
        return;
    }
    let waiting = |t: &Tab| t.view_id == view_id && Pending::has_any(t);
    if !cx.global::<Pcg>().0.tabs.iter().any(waiting) {
        return;
    }
    let pending = cx.update_global::<Pcg, _>(|g, _| {
        g.0.tabs
            .iter_mut()
            .find(|t| t.view_id == view_id)
            .map(Pending::take)
    });
    let Some(pending) = pending else {
        return;
    };
    cx.defer_in(window, move |ws, window, cx| {
        apply(ws, pending, window, cx);
    });
}

fn apply(ws: &mut Ws, pending: Pending, window: &mut Window, cx: &mut Cx<'_>) {
    if let Some((title, body)) = pending.bot_notice {
        ws.push_toast(&title, Some(body), ToastTone::Neutral);
    }
    if pending.model_picker && ws.workspace.composer.open_menu != ComposerMenu::Model {
        ws.handle_composer_action_in(ComposerAction::ToggleMenu(ComposerMenu::Model), window, cx);
    }
    if pending.palette_picker || pending.session_picker {
        ws.handle_shell_action(ShellAction::OpenCommandPalette, window, cx);
    }
    if pending.starmap_open {
        crate::palette::open_route(ws, "/starmap", window, cx);
    }
    cx.notify();
}

#[cfg(test)]
mod tests {
    use gpui::{BorrowAppContext, TestAppContext, VisualTestContext, WindowHandle};
    use serde_json::json;
    use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
    use wings_composer::model::ComposerMenu;
    use wings_protocol::api::Command;
    use wings_protocol::core::chat::Chat;
    use wings_protocol::core::{Client, Phase, Tab};
    use wings_shell::model::{NavDestination, ShellAction};

    use crate::fixture_loader::LoadedWorkspace;
    use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
    use crate::workspace::{ConnectionMode, WingsWorkspace};
    use crate::{RuntimeOptions, install_test_guards};

    type Win = WindowHandle<WingsWorkspace>;
    type Rx = UnboundedReceiver<Command>;

    fn open_live(cx: &mut TestAppContext) -> (Win, VisualTestContext, Rx) {
        install_test_guards();
        let opts = RuntimeOptions::default();
        let (tx, rx) = unbounded_channel();
        cx.update(|cx| {
            register_globals(cx, opts.clone(), None);
            let mut client = Client::new(tx);
            client.phase = Phase::Online;
            let mut tab = Tab::new(1);
            tab.chat = Chat::snapshot(&json!({
                "session_id": "sess-1",
                "stored_session_id": "sess-1",
                "messages": [],
            }));
            client.tabs = vec![tab];
            cx.set_global(Pcg(client));
        });
        let win = cx.add_window(|_, cx| {
            WingsWorkspace::from_loaded(
                LoadedWorkspace::empty(None),
                ConnectionMode::Connected,
                opts,
                cx,
            )
        });
        let mut vcx = VisualTestContext::from_window(win.into(), cx);
        win.update(&mut vcx, |ws, w, cx| {
            ws.project_client_now(cx);
            crate::prompt_glue::sync(ws, w, cx);
        })
        .unwrap();
        vcx.run_until_parked();
        (win, vcx, rx)
    }

    fn run_slash(win: Win, vcx: &mut VisualTestContext, text: &str) {
        win.update(vcx, |ws, w, cx| {
            cx.update_global::<Pcg, _>(|g, _| {
                g.0.draft = text.to_owned();
                g.0.send();
            });
            ws.project_client_now(cx);
            crate::prompt_glue::sync(ws, w, cx);
        })
        .unwrap();
        vcx.run_until_parked();
    }

    fn reset_ui(win: Win, vcx: &mut VisualTestContext) {
        win.update(vcx, |ws, w, cx| {
            if ws.shell.command_palette_open {
                ws.handle_shell_action(ShellAction::CloseCommandPalette, w, cx);
            }
            ws.workspace.composer.open_menu = ComposerMenu::None;
            ws.shell.select_nav(NavDestination::Chats);
            ws.shell.toasts.clear();
            cx.notify();
        })
        .unwrap();
        vcx.run_until_parked();
    }

    #[gpui::test]
    fn local_slash_commands_open_expected_surfaces(cx: &mut TestAppContext) {
        let (win, mut vcx, _rx) = open_live(cx);

        run_slash(win, &mut vcx, "/model");
        assert_eq!(
            win.read_with(&vcx, |ws, _| ws.workspace.composer.open_menu)
                .unwrap(),
            ComposerMenu::Model
        );
        reset_ui(win, &mut vcx);

        for cmd in ["/palette", "/resume", "/sessions", "/switch"] {
            run_slash(win, &mut vcx, cmd);
            assert!(
                win.read_with(&vcx, |ws, _| ws.shell.command_palette_open)
                    .unwrap(),
                "{cmd} should open the command palette"
            );
            reset_ui(win, &mut vcx);
        }

        for cmd in ["/journey", "/learning", "/memory-graph"] {
            run_slash(win, &mut vcx, cmd);
            assert_eq!(
                win.read_with(&vcx, |ws, _| ws.shell.active_nav).unwrap(),
                NavDestination::Settings,
                "{cmd} should navigate to /starmap (Settings destination)"
            );
            reset_ui(win, &mut vcx);
        }
    }

    #[gpui::test]
    fn bot_chat_new_and_reset_show_explanation_toast(cx: &mut TestAppContext) {
        let (win, mut vcx, mut rx) = open_live(cx);
        vcx.update(|_, cx| {
            cx.update_global::<Pcg, _>(|g, _| {
                g.0.tabs[0].bot_root = Some("bot-root-1".into());
            });
        });

        for cmd in ["/new", "/reset"] {
            while rx.try_recv().is_ok() {}
            reset_ui(win, &mut vcx);
            run_slash(win, &mut vcx, cmd);
            let titles: Vec<(String, Option<String>)> = win
                .read_with(&vcx, |ws, _| {
                    ws.shell
                        .toasts
                        .iter()
                        .map(|t| (t.title.clone(), t.message.clone()))
                        .collect()
                })
                .unwrap();
            assert!(
                titles.iter().any(|(t, m)| {
                    t.contains("never resets")
                        && m.as_deref().is_some_and(|b| b.contains("compacting"))
                }),
                "{cmd} in bot chat should explain why nothing resets; got {titles:?}"
            );
            assert!(rx.try_recv().is_ok(), "{cmd} should rewrite to /compact");
        }
    }

    #[gpui::test]
    fn no_known_slash_command_is_swallowed_silently(cx: &mut TestAppContext) {
        const COMMANDS: &[&str] = &[
            "/new",
            "/reset",
            "/clear",
            "/model",
            "/model gpt-4o",
            "/resume",
            "/sessions",
            "/switch",
            "/palette",
            "/journey",
            "/learning",
            "/memory-graph",
            "/density",
            "/details",
            "/logs",
            "/mouse",
            "/stop",
            "/steer",
            "/s",
            "/queue",
            "/q",
            "/btw",
            "/bg",
            "/background",
            "/yolo",
            "/handoff",
            "/profile",
            "/wake",
            "/pet",
            "/hatch",
            "/export",
            "/import",
            "/backup",
            "/timestamps",
            "/help",
            "/status",
            "/title hello",
            "/compress",
            "/compact",
            "/skin",
            "/undo",
            "/rollback",
            "/retry",
            "/insights",
            "/skills",
            "/usage",
            "/copy",
            "/history",
            "/personality",
            "/search test",
            "/cron",
            "/unknown-cmd",
        ];

        let (win, mut vcx, mut rx) = open_live(cx);
        for &cmd in COMMANDS {
            reset_ui(win, &mut vcx);
            vcx.update(|_, cx| {
                cx.update_global::<Pcg, _>(|g, _| {
                    g.0.tabs.truncate(1);
                    g.0.selected = 0;
                    g.0.tabs[0] = Tab::new(1);
                    g.0.tabs[0].chat = Chat::snapshot(&json!({
                        "session_id": "sess-1",
                        "stored_session_id": "sess-1",
                        "messages": [],
                    }));
                });
            });
            while rx.try_recv().is_ok() {}
            let (before_msgs, before_tabs) = vcx.read(|cx| {
                let c = &cx.global::<Pcg>().0;
                (c.tabs[0].chat.rows.len(), c.tabs.len())
            });
            run_slash(win, &mut vcx, cmd);
            let sent_rpc = rx.try_recv().is_ok();
            let (after_msgs, after_tabs, selected) = vcx.read(|cx| {
                let c = &cx.global::<Pcg>().0;
                (c.tabs[0].chat.rows.len(), c.tabs.len(), c.selected)
            });
            let (menu, palette, nav, toasts) = win
                .read_with(&vcx, |ws, _| {
                    (
                        ws.workspace.composer.open_menu,
                        ws.shell.command_palette_open,
                        ws.shell.active_nav,
                        ws.shell.toasts.len(),
                    )
                })
                .unwrap();
            let acted = sent_rpc
                || after_msgs > before_msgs
                || after_tabs != before_tabs
                || selected != 0
                || menu != ComposerMenu::None
                || palette
                || nav != NavDestination::Chats
                || toasts > 0;
            assert!(acted, "slash command {cmd:?} was swallowed silently");
        }
    }
}
