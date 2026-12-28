//! End-to-end window key-path tests for [`super`] (feel audit Part 1, rows 1 & 3).
//!
//! Each test focuses the real message box with draft text `"keep"`, opens a
//! menu/picker/popover/list/modal, and sends real window key events (`x`, `enter`,
//! `escape`, plus `secondary-v` paste and same-frame without `notify`).

use super::*;
use crate::bootstrap::install_app_menus;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
use crate::right_panel::RightPanelState;
use crate::workspace::ConnectionMode;
use crate::{RuntimeOptions, install_test_guards};
use gpui::{
    BorrowAppContext, ClipboardItem, Keystroke, Modifiers, MouseButton, MouseDownEvent,
    MouseUpEvent, TestAppContext, VisualTestContext, WindowHandle, point, px, size,
};
use serde_json::json;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_composer::attach_menu::AttachAction;
use wings_composer::model::{ComposerMenu, ControlKind, StatusMenu, StatusMenuKind};
use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::core::{Phase, Tab};
use wings_shell::chip_menu::ChipMenuKind;
use wings_shell::model::{EmptyPlace, ShellAction};
use wings_sidebar::model::{ContextSubmenu, SidebarAction};
use wings_sidebar::project_model::ProjectRowModel;
use wings_transcript::approval_state::ApprovalMenu;
use wings_transcript::model::{MessageRole, TranscriptMessage};

pub(super) const DRAFT: &str = "keep";

pub(super) struct Rig {
    pub(super) win: WindowHandle<Ws>,
    pub(super) vcx: VisualTestContext,
}

impl Rig {
    pub(super) fn open(cx: &mut TestAppContext) -> Self {
        install_test_guards();
        cx.update(|cx| {
            register_globals(cx, RuntimeOptions::default(), None);
            install_app_menus(cx);
        });
        let win = cx.open_window(size(px(1280.0), px(900.0)), |_, cx| {
            let mut ws = LoadedWorkspace::empty(Some("fixture".into()));
            ws.create_new_chat(None);
            ws.create_new_chat(None);
            ws.sidebar.projects.push(ProjectRowModel {
                id: "p1".into(),
                name: "Alpha".into(),
                icon: None,
                color: None,
                count: 0,
                uncounted: false,
                unread: false,
                expanded: false,
                sessions: Vec::new(),
                clusters: Vec::new(),
                owner: None,
                path: None,
                agents: Vec::new(),
            });
            Ws::from_loaded(ws, ConnectionMode::Fixture, RuntimeOptions::default(), cx)
        });
        let mut vcx = VisualTestContext::from_window(win.into(), cx);
        win.update(&mut vcx, |ws, w, cx| {
            ws.shell.show_tab_bar = true;
            let _ = ws.workspace.create_new_chat(Some(&mut ws.shell));
            let _ = ws.workspace.create_new_chat(Some(&mut ws.shell));
            w.activate_window();
            ws.focus_composer(w, cx);
            cx.notify();
        })
        .expect("activate");
        vcx.run_until_parked();
        Self { win, vcx }
    }

    pub(super) fn arm_draft(&mut self) -> usize {
        let count = self
            .win
            .update(&mut self.vcx, |ws, w, cx| {
                ws.composer_input.update(cx, |inp, cx| {
                    inp.set_text(DRAFT, cx);
                });
                ws.workspace.composer.text = DRAFT.into();
                ws.focus_composer(w, cx);
                cx.notify();
                ws.workspace.transcript.messages.len()
            })
            .expect("arm draft");
        self.vcx.run_until_parked();
        count
    }

    pub(super) fn key(&mut self, spec: &str) {
        let os = self.vcx.update(|_, cx| cx.platform_info().os);
        let ks = Keystroke::parse_with_os(spec, os).expect("keystroke");
        self.vcx.dispatch_keystroke(self.win.into(), ks);
        self.vcx.run_until_parked();
    }

    pub(super) fn draft(&self) -> String {
        self.win
            .read_with(&self.vcx, |ws, cx| {
                ws.composer_input.read(cx).text().to_owned()
            })
            .expect("read draft")
    }

    pub(super) fn msg_count(&self) -> usize {
        self.win
            .read_with(&self.vcx, |ws, _| ws.workspace.transcript.messages.len())
            .expect("read messages")
    }

    pub(super) fn composer_focused(&mut self) -> bool {
        self.win
            .update(&mut self.vcx, |ws, w, cx| {
                ws.composer_input.focus_handle(cx).is_focused(w)
            })
            .expect("read focus")
    }

    pub(super) fn check_menu(
        &mut self,
        name: &str,
        open: impl FnOnce(&mut Ws, &mut Window, &mut Context<Ws>),
        is_open: impl Fn(&Ws, &Window, &App) -> bool,
    ) {
        self.check_menu_with(name, open, |_, _, _| {}, is_open, 1);
    }

    fn check_menu_with(
        &mut self,
        name: &str,
        open: impl FnOnce(&mut Ws, &mut Window, &mut Context<Ws>),
        after_keys: impl FnOnce(&Ws, &Window, &App),
        is_open: impl Fn(&Ws, &Window, &App) -> bool,
        escapes: usize,
    ) {
        let before = self.arm_draft();
        self.win
            .update(&mut self.vcx, |ws, w, cx| {
                open(ws, w, cx);
                assert!(
                    any_blocking_surface(ws, w, cx),
                    "{name}: menu_gate must report blocking surface open"
                );
                assert!(is_open(ws, w, cx), "{name}: opener did not open menu");
                cx.notify();
            })
            .expect("open menu");
        self.vcx.run_until_parked();

        // Typing a letter and pressing Enter must not alter or send the draft.
        self.key("x");
        self.key("enter");
        assert_eq!(self.draft(), DRAFT, "{name}: draft changed while open");
        assert_eq!(
            self.msg_count(),
            before,
            "{name}: Enter sent message while open"
        );
        self.win
            .update(&mut self.vcx, |ws, w, cx| after_keys(ws, w, cx))
            .expect("after_keys");

        // Escape dismisses the menu and keeps draft untouched.
        for _ in 0..escapes {
            self.key("escape");
        }
        self.win
            .update(&mut self.vcx, |ws, w, cx| {
                assert!(!is_open(ws, w, cx), "{name}: Escape did not close menu");
            })
            .expect("verify closed");
        assert_eq!(self.draft(), DRAFT, "{name}: draft changed after Escape");
        assert_eq!(
            self.msg_count(),
            before,
            "{name}: message sent after Escape"
        );
    }
}

fn first_session_id(rig: &Rig) -> String {
    rig.win
        .read_with(&rig.vcx, |ws, _| {
            ws.shell.tabs.first().map(|t| t.id.clone()).expect("tab")
        })
        .expect("tab id")
}

#[gpui::test]
fn every_workspace_menu_blocks_composer_and_reacts_to_escape(cx: &mut TestAppContext) {
    let mut rig = Rig::open(cx);
    let sid = first_session_id(&rig);
    let at = point(px(120.0), px(120.0));

    // A. Composer menus & status stack menus
    rig.check_menu(
        "composer::effort",
        |ws, _, _| ws.workspace.composer.open_menu = ComposerMenu::Effort,
        |ws, _, _| ws.workspace.composer.open_menu == ComposerMenu::Effort,
    );
    rig.check_menu(
        "composer::attach",
        |ws, _, _| ws.workspace.composer.open_menu = ComposerMenu::Attach,
        |ws, _, _| ws.workspace.composer.open_menu == ComposerMenu::Attach,
    );
    rig.check_menu(
        "composer::more",
        |ws, _, _| ws.workspace.composer.open_menu = ComposerMenu::More,
        |ws, _, _| ws.workspace.composer.open_menu == ComposerMenu::More,
    );
    rig.check_menu(
        "composer::context",
        |ws, w, cx| {
            ws.handle_attach_action(AttachAction::OpenContext(at), Some(w), cx);
        },
        |ws, _, _| ws.workspace.composer.open_menu == ComposerMenu::Context,
    );
    rig.check_menu_with(
        "composer::model",
        |ws, _, _| ws.workspace.composer.open_menu = ComposerMenu::Model,
        |ws, _, _| {
            assert_eq!(
                ws.workspace.composer.model_filter, "x",
                "composer::model should receive typed filter letter"
            );
        },
        |ws, _, _| ws.workspace.composer.open_menu == ComposerMenu::Model,
        1,
    );
    rig.check_menu(
        "composer::status_git",
        |ws, _, _| {
            ws.workspace.composer.status_ui.menu = Some(StatusMenu {
                kind: StatusMenuKind::Git,
                at: Some(at),
            });
        },
        |ws, _, _| ws.workspace.composer.status_ui.menu.is_some(),
    );
    rig.check_menu(
        "composer::status_control",
        |ws, _, _| {
            ws.workspace.composer.status_ui.menu = Some(StatusMenu {
                kind: StatusMenuKind::Control(ControlKind::Goal),
                at: Some(at),
            });
        },
        |ws, _, _| ws.workspace.composer.status_ui.menu.is_some(),
    );

    // B. Sidebar menus
    let sid_ctx = sid.clone();
    rig.check_menu(
        "sidebar::context",
        move |ws, w, cx| {
            ws.handle_sidebar_action(
                SidebarAction::OpenContextMenu {
                    session_id: sid_ctx,
                    pinned: false,
                    anchor: at,
                },
                w,
                cx,
            );
        },
        |ws, _, _| ws.workspace.sidebar.context_menu.is_some(),
    );
    let sid_sub = sid.clone();
    rig.check_menu(
        "sidebar::context_submenu_appearance",
        move |ws, w, cx| {
            ws.handle_sidebar_action(
                SidebarAction::OpenContextMenu {
                    session_id: sid_sub,
                    pinned: false,
                    anchor: at,
                },
                w,
                cx,
            );
            ws.workspace.sidebar.active_submenu = Some(ContextSubmenu::Appearance);
        },
        |ws, _, _| ws.workspace.sidebar.active_submenu.is_some(),
    );
    rig.check_menu(
        "sidebar::gateway",
        |ws, _, _| {
            ws.workspace.sidebar.apply(SidebarAction::OpenGatewayMenu {
                connection_id: None,
                anchor: at,
            });
        },
        |ws, _, _| ws.workspace.sidebar.gateway_menu.is_some(),
    );
    rig.check_menu(
        "sidebar::agent",
        |ws, w, cx| {
            ws.handle_sidebar_action(SidebarAction::OpenAgentMenu("default".into(), at), w, cx);
        },
        |ws, _, _| ws.workspace.sidebar.gateway_menu.is_some(),
    );
    rig.check_menu(
        "sidebar::project",
        |ws, w, cx| {
            ws.handle_sidebar_action(SidebarAction::OpenProjectMenu("p1".into()), w, cx);
        },
        |ws, _, _| ws.workspace.sidebar.project_menu.is_some(),
    );
    rig.check_menu(
        "sidebar::filter",
        |ws, w, cx| {
            ws.handle_sidebar_action(SidebarAction::ToggleFilterMenu, w, cx);
        },
        |ws, _, _| ws.workspace.sidebar.filter.menu_open,
    );
    rig.check_menu(
        "sidebar::group_chat_row",
        |ws, _, _| ws.group_chats.sidebar.menu_room_id = Some("room-1".into()),
        |ws, _, _| ws.group_chats.sidebar.menu_room_id.is_some(),
    );
    rig.check_menu(
        "sidebar::switcher",
        |ws, _, _| ws.switcher.set_open_for_test(true),
        |ws, _, _| ws.switcher.is_open(),
    );

    // C. Shell menus, trays, panels & lists
    {
        let before = rig.arm_draft();
        rig.win
            .update(&mut rig.vcx, |ws, w, cx| {
                ws.toggle_command_palette(w, cx);
                cx.notify();
            })
            .expect("palette");
        rig.vcx.run_until_parked();
        rig.key("z");
        rig.key("q");
        rig.key("x");
        rig.key("enter");
        assert_eq!(rig.draft(), DRAFT, "palette leaked draft");
        assert_eq!(rig.msg_count(), before, "palette enter sent msg");
        assert_eq!(
            rig.win
                .read_with(&rig.vcx, |ws, _| ws.shell.command_query.clone())
                .expect("query"),
            "zqx"
        );
        rig.key("escape");
        assert!(
            !rig.win
                .read_with(&rig.vcx, |ws, _| ws.shell.command_palette_open)
                .expect("closed")
        );
    }
    rig.check_menu(
        "shell::notifications",
        |ws, _, _| ws.shell.notifications_open = true,
        |ws, _, _| ws.shell.notifications_open,
    );
    rig.check_menu(
        "shell::status_bar_customize",
        |ws, _, _| ws.shell.status_bar_menu = Some((100.0, 100.0)),
        |ws, _, _| ws.shell.status_bar_menu.is_some(),
    );
    for (label, kind) in [
        ("shell::chip_workspace", ChipMenuKind::Workspace),
        ("shell::chip_approval", ChipMenuKind::Approval),
        ("shell::chip_resources", ChipMenuKind::Resources),
    ] {
        rig.check_menu(
            label,
            move |ws, w, cx| crate::status_menu::open(ws, kind, (100.0, 100.0), w, cx),
            |ws, _, _| ws.shell.chip_menu.is_some(),
        );
    }
    rig.check_menu(
        "shell::context_usage",
        |ws, _, _| ws.shell.context_usage_panel = Some((100.0, 100.0)),
        |ws, _, _| ws.shell.context_usage_panel.is_some(),
    );
    rig.check_menu(
        "shell::tab_overflow",
        |ws, _, _| ws.shell.tab_menu_open = true,
        |ws, _, _| ws.shell.tab_menu_open,
    );
    rig.check_menu(
        "shell::tab_list",
        crate::tab_menu_glue::toggle_list,
        |ws, _, _| ws.shell.tab_menu_open && ws.shell.tab_list.is_some(),
    );
    let sid_tab = sid.clone();
    rig.check_menu(
        "shell::tab_context",
        move |ws, w, cx| {
            ws.handle_shell_action(
                ShellAction::OpenTabMenu(sid_tab, Some((100.0, 40.0))),
                w,
                cx,
            );
        },
        |ws, _, _| ws.shell.tab_context_menu.is_some(),
    );
    rig.check_menu(
        "shell::empty_context",
        |ws, _, _| ws.shell.empty_menu = Some((EmptyPlace::Chrome, 100.0, 100.0)),
        |ws, _, _| ws.shell.empty_menu.is_some(),
    );

    // D. Overview, right panel, stage pill, image, embed
    rig.check_menu(
        "overview::more",
        |ws, _, _| ws.workspace.overview.more_open = true,
        |ws, _, _| ws.workspace.overview.more_open,
    );
    for kind in ["add", "files", "export", "review", "terminal"] {
        rig.check_menu(
            &format!("right_panel::{kind}"),
            move |ws, _, cx| RightPanelState::open_menu_for_test(ws, kind, at, cx),
            |ws, _, _| ws.browser_pane.tools.has_any_menu(),
        );
    }
    rig.check_menu(
        "stage_pill::chip_menu",
        |ws, _, _| ws.live.chip_menu = true,
        |ws, _, _| ws.live.chip_menu,
    );
    rig.check_menu(
        "image::context_menu",
        |ws, _, cx| {
            crate::image_context_menu::open(ws, "https://example.invalid/a.png", "a.png", at, cx);
        },
        |ws, _, _| ws.image_lightbox.menu.is_some(),
    );
    rig.check_menu(
        "transcript::embed_menu",
        |_, w, _| wings_transcript::embed_state::set_menu(Some("embed-1"), w),
        |_, _, _| wings_transcript::embed_state::has_open_menu(),
    );
}

#[gpui::test]
fn same_frame_no_notify_and_paste_and_focus_return(cx: &mut TestAppContext) {
    let mut rig = Rig::open(cx);
    let before = rig.arm_draft();
    assert!(rig.composer_focused());

    // Open WITHOUT calling cx.notify(): root capture guard must still stop keys.
    rig.win
        .update(&mut rig.vcx, |ws, _, _| {
            ws.workspace.composer.open_menu = ComposerMenu::Effort;
        })
        .expect("set menu");
    rig.key("z");
    rig.key("enter");
    assert_eq!(rig.draft(), DRAFT, "same-frame typing/enter leaked");
    assert_eq!(rig.msg_count(), before, "same-frame enter sent message");

    // After a redraw, Paste (secondary-v) must not mutate the draft either.
    rig.win
        .update(&mut rig.vcx, |_, _, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string("PASTED".into()));
            cx.notify();
        })
        .expect("clipboard");
    rig.vcx.run_until_parked();
    assert!(
        !rig.composer_focused(),
        "menu should move focus off composer"
    );
    rig.key("secondary-v");
    assert_eq!(
        rig.draft(),
        DRAFT,
        "paste leaked into draft while menu open"
    );

    // Escape closes the menu and restores focus to the composer.
    rig.key("escape");
    assert_eq!(
        rig.win
            .read_with(&rig.vcx, |ws, _| ws.workspace.composer.open_menu)
            .expect("read"),
        ComposerMenu::None
    );
    assert!(
        rig.composer_focused(),
        "Escape should return focus to composer"
    );
}

#[gpui::test]
fn transcript_context_menu_blocks_composer_and_inline_completion_allows_typing(
    cx: &mut TestAppContext,
) {
    let mut rig = Rig::open(cx);
    rig.win
        .update(&mut rig.vcx, |ws, _, cx| {
            ws.workspace.transcript.messages.push(TranscriptMessage {
                id: "a1".into(),
                role: MessageRole::Assistant,
                content: "second answer".into(),
                ..Default::default()
            });
            cx.notify();
        })
        .expect("push msg");
    rig.vcx.run_until_parked();

    let blocks = rig
        .win
        .read_with(&rig.vcx, |ws, _| {
            ws.workspace.transcript.selection.debug_block_bounds()
        })
        .expect("bounds");
    let (_, _, bounds) = blocks
        .iter()
        .find(|(_, t, _)| t == "second answer")
        .expect("rendered block");
    let p = point(
        bounds.origin.x + px(4.0),
        bounds.origin.y + bounds.size.height * 0.5,
    );
    rig.vcx.simulate_mouse_move(p, None, Modifiers::none());
    rig.vcx.simulate_event(MouseDownEvent {
        button: MouseButton::Left,
        position: p,
        modifiers: Modifiers::none(),
        click_count: 2,
        first_mouse: false,
    });
    rig.vcx.simulate_event(MouseUpEvent {
        button: MouseButton::Left,
        position: p,
        modifiers: Modifiers::none(),
        click_count: 2,
    });
    rig.vcx.run_until_parked();
    rig.vcx.simulate_event(MouseDownEvent {
        button: MouseButton::Right,
        position: p,
        modifiers: Modifiers::none(),
        click_count: 1,
        first_mouse: false,
    });
    rig.vcx.simulate_event(MouseUpEvent {
        button: MouseButton::Right,
        position: p,
        modifiers: Modifiers::none(),
        click_count: 1,
    });
    rig.vcx.run_until_parked();

    let before = rig
        .win
        .update(&mut rig.vcx, |ws, w, cx| {
            assert!(
                ws.workspace.transcript.selection.has_context_menu(),
                "transcript context menu should be open"
            );
            ws.composer_input.update(cx, |i, cx| i.set_text(DRAFT, cx));
            ws.workspace.composer.text = DRAFT.into();
            let handle = ws.composer_input.focus_handle(cx);
            w.focus(&handle, cx);
            cx.notify();
            ws.workspace.transcript.messages.len()
        })
        .expect("arm without clearing selection");
    rig.vcx.run_until_parked();
    rig.key("q");
    rig.key("enter");
    assert_eq!(rig.draft(), DRAFT, "transcript context menu leaked draft");
    assert_eq!(rig.msg_count(), before, "transcript context menu sent msg");
    rig.key("escape");
    assert!(
        !rig.win
            .read_with(&rig.vcx, |ws, _| {
                ws.workspace.transcript.selection.has_context_menu()
            })
            .expect("ctx closed"),
        "Escape should close transcript context menu"
    );

    // Inline completion popover must NOT block typing into the composer.
    rig.arm_draft();
    rig.win
        .update(&mut rig.vcx, |ws, _, cx| {
            ws.workspace.composer.completion_open = true;
            cx.notify();
        })
        .expect("completion");
    rig.vcx.run_until_parked();
    rig.key("a");
    assert_eq!(
        rig.draft(),
        format!("{DRAFT}a"),
        "inline completion must still allow typing into composer"
    );
}

pub(super) fn open_connected_rig(
    cx: &mut TestAppContext,
) -> (
    WindowHandle<Ws>,
    VisualTestContext,
    UnboundedReceiver<Command>,
) {
    install_test_guards();
    let (tx, rx) = unbounded_channel();
    let mut c = wings_protocol::core::Client::new(tx);
    c.connect(Connection {
        url: "https://gateway.invalid".into(),
        profile: "default".into(),
        ..Default::default()
    });
    c.phase = Phase::Online;
    let mut tab = Tab::new(77);
    (tab.chat.id, tab.chat.stored) = ("s1".into(), "s1".into());
    tab.chat.push("user", "go".into());
    tab.chat.push("assistant", "working".into());
    tab.chat.ask(
        json!("p0"),
        Some(tab.chat.generation),
        true,
        json!({"command": "ls", "description": "list", "choices": ["once", "session", "always", "deny"]}),
    );
    (c.tabs, c.selected) = (vec![tab], 0);
    let opts = RuntimeOptions::default();
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        install_app_menus(cx);
        cx.set_global(Pcg(c));
    });
    let win = cx.open_window(size(px(1280.0), px(900.0)), |_, cx| {
        Ws::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Connected,
            opts,
            cx,
        )
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    win.update(&mut vcx, |ws, w, cx| {
        w.activate_window();
        ws.project_client_now(cx);
        ws.focus_composer(w, cx);
        cx.notify();
    })
    .expect("activate connected");
    vcx.run_until_parked();
    (win, vcx, rx)
}

#[gpui::test]
fn approval_menu_and_password_card_still_win_over_menu_gate(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = open_connected_rig(cx);
    let os = cx.update(|cx| cx.platform_info().os);
    let key = |vcx: &mut VisualTestContext, spec: &str| {
        let ks = Keystroke::parse_with_os(spec, os).expect("ks");
        vcx.dispatch_keystroke(win.into(), ks);
        vcx.run_until_parked();
    };

    // 1. Approval options menu wins over composer (blocks draft, closes on Escape).
    win.update(&mut vcx, |ws, w, cx| {
        let card_id = ws
            .workspace
            .transcript
            .messages
            .iter()
            .find_map(|m| m.approval.as_ref().map(|a| a.id.clone()))
            .expect("projected approval card");
        ws.composer_input.update(cx, |i, cx| i.set_text(DRAFT, cx));
        ws.workspace.composer.text = DRAFT.into();
        ws.workspace.transcript.approval_ui.menu = Some(ApprovalMenu {
            card: card_id,
            selected: Some(0),
        });
        ws.focus_composer(w, cx);
        cx.notify();
    })
    .expect("open approval menu");
    vcx.run_until_parked();
    key(&mut vcx, "x");
    assert_eq!(
        win.read_with(&vcx, |ws, cx| ws.composer_input.read(cx).text().to_owned())
            .expect("draft"),
        DRAFT
    );
    key(&mut vcx, "escape");
    assert!(
        win.read_with(&vcx, |ws, _| ws
            .workspace
            .transcript
            .approval_ui
            .menu
            .is_none())
            .expect("closed")
    );

    // 2. Password card (secret prompt) receives typing/Escape even while composer was focused.
    win.update(&mut vcx, |ws, w, cx| {
        ws.focus_composer(w, cx);
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Request {
                id: json!("pw1"),
                method: "sudo".into(),
                params: json!({"session_id": "s1", "command": "apt update"}),
            });
        });
        w.refresh();
        cx.notify();
    })
    .expect("open secret prompt");
    vcx.run_until_parked();
    assert!(
        win.read_with(&vcx, |ws, _| ws.live.secret_prompts.is_open())
            .expect("pw open")
    );
    key(&mut vcx, "a");
    assert_eq!(
        win.read_with(&vcx, |ws, cx| ws.composer_input.read(cx).text().to_owned())
            .expect("draft"),
        DRAFT,
        "password keystroke must not leak into composer"
    );
    key(&mut vcx, "escape");
    assert!(
        !win.read_with(&vcx, |ws, _| ws.live.secret_prompts.is_open())
            .expect("pw closed")
    );

    // 3. Uncovered approval card with empty draft still answers on Enter.
    win.update(&mut vcx, |ws, w, cx| {
        ws.composer_input.update(cx, |i, cx| i.set_text("", cx));
        ws.workspace.composer.text.clear();
        ws.focus_composer(w, cx);
        cx.notify();
    })
    .expect("clear draft");
    vcx.run_until_parked();
    while rx.try_recv().is_ok() {}
    key(&mut vcx, "enter");
    let replied = std::iter::from_fn(|| rx.try_recv().ok()).any(|cmd| {
        matches!(
            cmd,
            Command::Rpc { ref method, .. } if method == "approval.respond"
        ) || matches!(cmd, Command::Reply { id, .. } if id == json!("p0"))
    });
    assert!(replied, "approval card should still answer on Enter");
}
