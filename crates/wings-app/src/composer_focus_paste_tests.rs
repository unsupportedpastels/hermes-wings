//! Mounted GPUI tests for Finding #1 (paste-to-focus into the active composer).

use std::path::PathBuf;

use gpui::{
    ClipboardEntry, ClipboardItem, ClipboardString, ExternalPaths, Focusable, Image, ImageFormat,
    Keystroke, Modifiers, TestAppContext, VisualTestContext, WindowHandle, point, px, size,
};
use serde_json::json;
use tokio::sync::mpsc::unbounded_channel;
use wings_composer::model::ComposerMenu;
use wings_protocol::core::{Client, Phase};
use wings_shell::model::{NavDestination, ShellAction};
use wings_sidebar::group_chat_section::{GroupChatAction, GroupChatRow};
use wings_transcript::model::{MessageRole, TranscriptMessage};

use super::tests::msg;
use crate::bootstrap::{Paste, install_app_menus};
use crate::delete_modal::DeleteSessionState;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
use crate::rename_modal::RenameSessionState;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::workspace_mutations::group_chat_glue::handle_group_action;
use crate::{RuntimeOptions, install_test_guards};

type Win = WindowHandle<WingsWorkspace>;

/// Minimal valid 1x1 PNG image.
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01\x08\x06\0\0\0\x1f\x15\xc4\x89\0\0\0\rIDATx\x9cc\xe0\x12\x91k\0\0\x01%\0\xbd\xeeF9\x1e\0\0\0\0IEND\xaeB`\x82";

fn sample_image() -> Image {
    Image {
        format: ImageFormat::Png,
        bytes: PNG.to_vec(),
        id: 42,
    }
}

fn open_ws(
    cx: &mut TestAppContext,
    messages: Vec<TranscriptMessage>,
    with_menus: bool,
) -> (Win, VisualTestContext) {
    install_test_guards();
    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        if with_menus {
            install_app_menus(cx);
        }
        crate::keymap_glue::install(cx);
    });
    let win = cx.add_window(|_, cx| {
        let mut lw = LoadedWorkspace::empty(Some("fixture".into()));
        lw.create_new_chat(None);
        lw.transcript.messages = messages.into();
        WingsWorkspace::from_loaded(lw, ConnectionMode::Fixture, RuntimeOptions::default(), cx)
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    vcx.simulate_resize(size(px(1280.0), px(820.0)));
    win.update(&mut vcx, |ws, w, cx| {
        w.activate_window();
        w.focus(&ws.focus.clone(), cx);
    })
    .expect("activate fixture window");
    vcx.run_until_parked();
    (win, vcx)
}

fn send_paste(win: Win, vcx: &mut VisualTestContext) {
    let os = vcx.update(|_, cx| cx.platform_info().os);
    vcx.dispatch_keystroke(
        win.into(),
        Keystroke::parse_with_os("secondary-v", os).unwrap(),
    );
    vcx.run_until_parked();
}

fn focus_root(win: Win, vcx: &mut VisualTestContext) {
    win.update(vcx, |ws, w, cx| w.focus(&ws.focus.clone(), cx))
        .expect("focus root");
    vcx.run_until_parked();
}

fn composer_snap(win: Win, vcx: &mut VisualTestContext) -> (bool, String, String, usize) {
    win.update(vcx, |ws, w, cx| {
        (
            ws.composer_input.focus_handle(cx).is_focused(w),
            ws.composer_input.read(cx).text().to_owned(),
            ws.workspace.composer.text.clone(),
            ws.workspace.composer.attachments.len(),
        )
    })
    .expect("read composer")
}

#[gpui::test]
fn composer_focus_paste_text_refs_sanitize_and_append_inline(cx: &mut TestAppContext) {
    // Both with app menus installed (Paste action, no double paste) and without (KeyDown fallback).
    for with_menus in [true, false] {
        let (win, mut vcx) = open_ws(cx, vec![], with_menus);
        vcx.write_to_clipboard(ClipboardItem::new_string("  hello  ".into()));
        send_paste(win, &mut vcx);
        assert_eq!(
            composer_snap(win, &mut vcx),
            (true, "hello".into(), "hello".into(), 0),
            "with_menus={with_menus}"
        );
    }

    let (win, mut vcx) = open_ws(cx, vec![], true);
    // Empty, whitespace-only, and bare data:image/ URL leave focus and draft untouched.
    for raw in ["   \n\t  ", "DATA:IMAGE/png;base64,iVBORw0KGgo="] {
        vcx.write_to_clipboard(ClipboardItem::new_string(raw.into()));
        send_paste(win, &mut vcx);
        assert_eq!(
            composer_snap(win, &mut vcx),
            (false, "".into(), "".into(), 0),
            "should ignore clipboard: {raw}"
        );
    }

    // Edit-menu Paste action promotes links and @paths like Desktop paste-to-focus.ts:46.
    vcx.write_to_clipboard(ClipboardItem::new_string(
        "see https://example.com/docs and @src/main.rs and @src/ui/".into(),
    ));
    vcx.dispatch_action(Paste);
    vcx.run_until_parked();
    let expected = "see @url:https://example.com/docs and @file:src/main.rs and @folder:src/ui";
    assert_eq!(
        composer_snap(win, &mut vcx),
        (true, expected.into(), expected.into(), 0)
    );

    // Existing draft with caret at 0 and stale selection: appends inline with a single space,
    // strips trailing whitespace on base and leaked bracketed-paste markers + artifact tail.
    win.update(&mut vcx, |ws, w, cx| {
        ws.composer_input.update(cx, |i, cx| {
            i.set_text("hello   ", cx);
            i.select_all();
        });
        ws.workspace.composer.text = "hello   ".into();
        w.focus(&ws.focus.clone(), cx);
    })
    .unwrap();
    vcx.run_until_parked();
    vcx.write_to_clipboard(ClipboardItem::new_string(
        "\x1b[200~world\x1b[201~~[[e~[[e~[[e~[[e".into(),
    ));
    send_paste(win, &mut vcx);
    assert_eq!(
        composer_snap(win, &mut vcx),
        (true, "hello world".into(), "hello world".into(), 0)
    );

    // When composer is already focused, normal paste runs once (no double paste).
    win.update(&mut vcx, |ws, w, cx| {
        ws.composer_input.update(cx, |i, cx| i.clear(cx));
        ws.workspace.composer.text.clear();
        ws.focus_composer(w, cx);
    })
    .unwrap();
    vcx.run_until_parked();
    vcx.write_to_clipboard(ClipboardItem::new_string("once".into()));
    send_paste(win, &mut vcx);
    assert_eq!(
        composer_snap(win, &mut vcx),
        (true, "once".into(), "once".into(), 0)
    );
}

#[gpui::test]
fn composer_focus_paste_images_mixed_data_url_and_files(cx: &mut TestAppContext) {
    let (win, mut vcx) = open_ws(cx, vec![], true);

    // Image-only paste attaches and focuses composer.
    vcx.write_to_clipboard(ClipboardItem::new_image(&sample_image()));
    send_paste(win, &mut vcx);
    assert_eq!(
        composer_snap(win, &mut vcx),
        (true, "".into(), "".into(), 1)
    );

    // Image + bare data:image URL attaches image and does NOT insert the data URL text.
    focus_root(win, &mut vcx);
    vcx.write_to_clipboard(ClipboardItem {
        entries: vec![
            ClipboardEntry::Image(sample_image()),
            ClipboardEntry::String(ClipboardString::new(
                "data:image/png;base64,iVBORw0KGgo=".into(),
            )),
        ],
    });
    send_paste(win, &mut vcx);
    assert_eq!(
        composer_snap(win, &mut vcx),
        (true, "".into(), "".into(), 2)
    );

    // Mixed image + caption text attaches image AND inserts caption text.
    focus_root(win, &mut vcx);
    vcx.write_to_clipboard(ClipboardItem {
        entries: vec![
            ClipboardEntry::Image(sample_image()),
            ClipboardEntry::String(ClipboardString::new("look at this".into())),
        ],
    });
    send_paste(win, &mut vcx);
    assert_eq!(
        composer_snap(win, &mut vcx),
        (true, "look at this".into(), "look at this".into(), 3)
    );

    // ExternalPaths + filename string (macOS Finder pasteboard shape): attaches the file
    // and does NOT paste the filename as text.
    let tmp = std::env::temp_dir().join(format!("wings-kf-paste-{}.txt", std::process::id()));
    std::fs::write(&tmp, b"hello file").expect("write temp file");
    focus_root(win, &mut vcx);
    vcx.write_to_clipboard(ClipboardItem {
        entries: vec![
            ClipboardEntry::ExternalPaths(ExternalPaths(
                [PathBuf::from(&tmp)].into_iter().collect(),
            )),
            ClipboardEntry::String(ClipboardString::new("wings-kf-paste.txt".into())),
        ],
    });
    send_paste(win, &mut vcx);
    vcx.run_until_parked();
    let _ = std::fs::remove_file(&tmp);
    let snap = composer_snap(win, &mut vcx);
    assert!(snap.0, "composer focused after file paste");
    assert_eq!(snap.1, "look at this", "filename not pasted as text");
    assert_eq!(snap.3, 4, "file attached");
}

#[gpui::test]
fn composer_focus_paste_blocked_by_fields_overlays_pages_and_edit(cx: &mut TestAppContext) {
    let (win, mut vcx) = open_ws(cx, vec![], true);
    vcx.write_to_clipboard(ClipboardItem::new_string("secret".into()));

    // Another focused field keeps its own paste and does not leak to composer.
    let foreign = win
        .update(&mut vcx, |ws, w, cx| {
            let h = cx.focus_handle();
            w.focus(&ws.find.input.focus_handle(cx), cx);
            h
        })
        .unwrap();
    vcx.run_until_parked();
    send_paste(win, &mut vcx);
    assert_eq!(
        composer_snap(win, &mut vcx),
        (false, "".into(), "".into(), 0)
    );

    win.update(&mut vcx, |_, w, cx| w.focus(&foreign, cx))
        .unwrap();
    vcx.run_until_parked();
    send_paste(win, &mut vcx);
    assert_eq!(
        composer_snap(win, &mut vcx),
        (false, "".into(), "".into(), 0)
    );

    let reset = |ws: &mut WingsWorkspace| {
        ws.rename = None;
        ws.delete = None;
        ws.shell.command_palette_open = false;
        ws.shell.notifications_open = false;
        ws.shell.active_nav = NavDestination::Chats;
        ws.workspace.composer.open_menu = ComposerMenu::None;
        ws.workspace.sidebar.filter.menu_open = false;
        ws.workspace.sidebar.search_focused = false;
        ws.prompts.shown = None;
    };
    type Setup = fn(&mut WingsWorkspace);
    let cases: [(&str, Setup); 9] = [
        ("rename modal", |ws| {
            ws.rename = Some(RenameSessionState::new("s1".into(), "A".into()));
        }),
        ("delete modal", |ws| {
            ws.delete = Some(DeleteSessionState::new("s1".into(), "A".into()));
        }),
        ("command palette", |ws| {
            ws.shell.command_palette_open = true;
        }),
        ("notifications", |ws| {
            ws.shell.notifications_open = true;
        }),
        ("composer menu", |ws| {
            ws.workspace.composer.open_menu = ComposerMenu::More;
        }),
        ("sidebar filter menu", |ws| {
            ws.workspace.sidebar.filter.menu_open = true;
        }),
        ("secondary page", |ws| {
            ws.shell.active_nav = NavDestination::Settings;
        }),
        ("open inline edit", |ws| {
            ws.prompts.shown = Some(1);
        }),
        ("sidebar search focused", |ws| {
            ws.workspace.sidebar.search_focused = true;
        }),
    ];
    for (label, setup) in cases {
        win.update(&mut vcx, |ws, w, cx| {
            reset(ws);
            setup(ws);
            w.focus(&ws.focus.clone(), cx);
        })
        .unwrap();
        vcx.run_until_parked();
        send_paste(win, &mut vcx);
        assert_eq!(
            composer_snap(win, &mut vcx),
            (false, "".into(), "".into(), 0),
            "should block paste: {label}"
        );
    }
}

#[gpui::test]
fn composer_focus_paste_group_room_scroll_sidebar_and_two_windows(cx: &mut TestAppContext) {
    // Scrolled-up reading position is preserved on paste-to-focus.
    let long: Vec<TranscriptMessage> = (0..25)
        .map(|i| {
            msg(
                &format!("m{i}"),
                MessageRole::Assistant,
                &"line ".repeat(40),
            )
        })
        .collect();
    let (win, mut vcx) = open_ws(cx, long, true);
    let _ = vcx.refresh();
    vcx.run_until_parked();
    let before_y = win
        .update(&mut vcx, |ws, _, _| {
            ws.transcript_scroll.set_offset(point(px(0.0), px(-60.0)));
            ws.transcript_scroll.offset().y
        })
        .unwrap();
    vcx.write_to_clipboard(ClipboardItem::new_string("pasted".into()));
    send_paste(win, &mut vcx);
    let after_y = win
        .read_with(&vcx, |ws, _| ws.transcript_scroll.offset().y)
        .unwrap();
    assert_eq!(after_y, before_y);
    assert_eq!(
        composer_snap(win, &mut vcx),
        (true, "pasted".into(), "pasted".into(), 0)
    );

    // Group room: unlocked text routes to room composer (not 1:1); image-only does not leak to 1:1.
    let (tx, mut rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.phase = Phase::Online;
    client.tabs[0].chat.id = "s1".into();
    cx.update(|cx| cx.set_global(Pcg(client)));
    let make_live = |cx: &mut TestAppContext| {
        cx.add_window(|w, cx| {
            let mut ws = WingsWorkspace::new_for_options(RuntimeOptions::default(), w, cx);
            ws.gateway_url = Some("https://gw.example.invalid".into());
            ws.connection_mode = ConnectionMode::Connected;
            ws.project_client_now(cx);
            ws.workspace.transcript.session_loading = true;
            w.focus(&ws.focus.clone(), cx);
            ws
        })
    };
    let win_a = make_live(cx);
    let win_b = make_live(cx);
    let mut vcx_a = VisualTestContext::from_window(win_a.into(), cx);
    let mut vcx_b = VisualTestContext::from_window(win_b.into(), cx);
    vcx_a.update(|w, _| w.activate_window());
    vcx_a.run_until_parked();
    vcx_b.run_until_parked();
    while rx.try_recv().is_ok() {}

    // Two windows on same loading chat: pasting in A updates only A with 0 outbound commands.
    vcx_a.write_to_clipboard(ClipboardItem::new_string("only-a".into()));
    send_paste(win_a, &mut vcx_a);
    assert_eq!(
        composer_snap(win_a, &mut vcx_a),
        (true, "only-a".into(), "only-a".into(), 0)
    );
    assert_eq!(
        composer_snap(win_b, &mut vcx_b),
        (false, "".into(), "".into(), 0)
    );
    assert!(
        rx.try_recv().is_err(),
        "no outbound requests on paste-to-focus"
    );

    // Switching tab in A does not leak pasted draft into new tab.
    win_a
        .update(&mut vcx_a, |ws, w, cx| {
            ws.handle_shell_action(ShellAction::NewTab, w, cx);
        })
        .unwrap();
    vcx_a.run_until_parked();
    assert_eq!(composer_snap(win_a, &mut vcx_a).1, "");

    // Open a canonical group room in A.
    let key = "canonical:local:default:r1".to_owned();
    win_a
        .update(&mut vcx_a, |ws, w, cx| {
            ws.workspace.connection_id = "local".into();
            ws.group_chats.sidebar.rooms.push(GroupChatRow {
                key: key.clone(),
                room_id: "r1".into(),
                name: "Ops".into(),
                member_count: 2,
                is_canonical: true,
                ..Default::default()
            });
            handle_group_action(ws, GroupChatAction::OpenRoom(key), w, cx);
            ws.group_chats
                .active_room
                .as_mut()
                .unwrap()
                .journal_restored = false;
            w.focus(&ws.focus.clone(), cx);
        })
        .unwrap();
    vcx_a.run_until_parked();

    // Locked room ignores paste and never leaks into 1:1 composer.
    vcx_a.write_to_clipboard(ClipboardItem::new_string("locked".into()));
    send_paste(win_a, &mut vcx_a);
    assert_eq!(
        composer_snap(win_a, &mut vcx_a),
        (false, "".into(), "".into(), 0)
    );

    win_a
        .update(&mut vcx_a, |ws, w, cx| {
            ws.group_chats
                .active_room
                .as_mut()
                .unwrap()
                .journal_restored = true;
            w.focus(&ws.focus.clone(), cx);
        })
        .unwrap();
    vcx_a.run_until_parked();

    // ExternalPaths when room lacks upload capability does not leak into 1:1 composer.
    vcx_a.write_to_clipboard(ClipboardItem {
        entries: vec![ClipboardEntry::ExternalPaths(ExternalPaths(
            [std::env::temp_dir().join("no-upload.txt")]
                .into_iter()
                .collect(),
        ))],
    });
    send_paste(win_a, &mut vcx_a);
    assert_eq!(
        composer_snap(win_a, &mut vcx_a),
        (false, "".into(), "".into(), 0)
    );

    vcx_a.write_to_clipboard(ClipboardItem::new_image(&sample_image()));
    send_paste(win_a, &mut vcx_a);
    assert_eq!(
        composer_snap(win_a, &mut vcx_a),
        (false, "".into(), "".into(), 0)
    );

    // Inline append in unlocked room preserves a trailing space without doubling.
    win_a
        .update(&mut vcx_a, |ws, w, cx| {
            ws.group_chats
                .room_input()
                .unwrap()
                .update(cx, |i, cx| i.set_text("hi ", cx));
            w.focus(&ws.focus.clone(), cx);
        })
        .unwrap();
    vcx_a.run_until_parked();
    vcx_a.write_to_clipboard(ClipboardItem::new_string("room".into()));
    send_paste(win_a, &mut vcx_a);
    assert_eq!(
        composer_snap(win_a, &mut vcx_a),
        (false, "".into(), "".into(), 0)
    );
    let room_text = win_a
        .read_with(&vcx_a, |ws, cx| {
            ws.group_chats
                .room_input()
                .unwrap()
                .read(cx)
                .text()
                .to_owned()
        })
        .unwrap();
    assert_eq!(room_text, "hi room");

    // Clicking a sidebar chat row and pasting routes to the composer.
    let loaded = LoadedWorkspace::from_value(&json!({
        "meta": {"host": {"connection_id": "m1"}},
        "agents": [{"name": "default", "is_default": true}],
        "sessions": [{"id": "harbor", "profile": "default", "title": "Harbor", "source": "desktop"}]
    }))
    .unwrap();
    let win_s = cx.open_window(size(px(1280.0), px(700.0)), |_, cx| {
        WingsWorkspace::from_loaded(
            loaded,
            ConnectionMode::Fixture,
            RuntimeOptions::default(),
            cx,
        )
    });
    let mut vcx_s = VisualTestContext::from_window(win_s.into(), cx);
    win_s
        .update(&mut vcx_s, |ws, w, cx| {
            w.activate_window();
            ws.shell.sidebar_open = true;
            ws.focus_composer(w, cx);
        })
        .unwrap();
    vcx_s.simulate_accessibility_activation();
    vcx_s.run_until_parked();
    let row = vcx_s
        .debug_bounds("sidebar-chat-row-harbor")
        .expect("sidebar row bounds");
    vcx_s.simulate_click(row.center(), Modifiers::none());
    vcx_s.run_until_parked();
    vcx_s.write_to_clipboard(ClipboardItem::new_string("from-row".into()));
    send_paste(win_s, &mut vcx_s);
    assert_eq!(
        composer_snap(win_s, &mut vcx_s),
        (true, "from-row".into(), "from-row".into(), 0)
    );
}

#[gpui::test]
fn composer_focus_combined_step4_menus_fields_and_secrets_never_leak(
    cx: &mut gpui::TestAppContext,
) {
    use gpui::{AppContext as _, ParentElement as _, div, point};
    use wings_shell::model::{EmptyPlace, ShellAction};
    use wings_ui::field_menu::{self, FieldMenuState};
    use wings_ui::scale::px;

    let (win, mut vcx) = open_ws(cx, vec![], true);
    vcx.write_to_clipboard(ClipboardItem::new_string("SUPER-SECRET-PW".into()));

    let probe_all = |label: &str, vcx: &mut VisualTestContext| {
        for spec in ["a", "space", "enter", "/", "1"] {
            vcx.simulate_keystrokes(spec);
            vcx.run_until_parked();
        }
        send_paste(win, vcx);
        let snap = composer_snap(win, vcx);
        assert_eq!(snap.1, "", "{label}: composer input leaked draft: {snap:?}");
        assert_eq!(snap.2, "", "{label}: composer state leaked draft: {snap:?}");
        assert_eq!(snap.3, 0, "{label}: composer leaked attachment: {snap:?}");
    };

    let clear_menus =
        |ws: &mut WingsWorkspace, w: &mut gpui::Window, cx: &mut gpui::Context<WingsWorkspace>| {
            let _ = field_menu::dismiss(w, cx);
            let _ = crate::menu_gate::dismiss_extra_menus(ws);
            ws.shell.tab_menu_open = false;
            ws.shell.tab_list = None;
            ws.shell.tab_context_menu = None;
            ws.shell.empty_menu = None;
            ws.shell.command_palette_open = false;
            ws.shell.active_nav = NavDestination::Chats;
            ws.workspace.sidebar.context_menu = None;
            ws.workspace.sidebar.project_menu = None;
            ws.workspace.sidebar.gateway_menu = None;
            ws.workspace.sidebar.fleet.menu_chat = None;
            ws.workspace.sidebar.filter.menu_open = false;
            ws.workspace.composer.open_menu = ComposerMenu::None;
            ws.workspace.transcript.find.open = false;
            ws.prompts.shown = None;
            ws.rename = None;
            ws.image_lightbox.menu = None;
            w.focus(&ws.focus.clone(), cx);
            cx.notify();
        };

    // 1. All menus from menukeys + tabmenu + fieldmenus + overlays.
    type MenuSetup = fn(&mut WingsWorkspace, &mut gpui::Window, &mut gpui::Context<WingsWorkspace>);
    let menu_cases: &[(&str, MenuSetup)] = &[
        ("field_menu", |ws, w, cx| {
            let fh = ws.find.input.focus_handle(cx);
            field_menu::open(
                FieldMenuState {
                    position: point(px(120.0), px(120.0)),
                    has_selection: false,
                    has_text: false,
                    masked: false,
                },
                fh,
                |_| true,
                |_, _, _| {},
                w,
                cx,
            );
        }),
        ("tab_list_shared_input", |ws, w, cx| {
            ws.handle_shell_action(ShellAction::ToggleTabList, w, cx);
        }),
        ("tab_context_menu", |ws, _, _| {
            ws.shell.tab_context_menu = Some("t1".into());
        }),
        ("empty_tab_menu", |ws, _, _| {
            ws.shell.empty_menu = Some((EmptyPlace::Chrome, 100.0, 20.0));
        }),
        ("stage_pill_chip_menu", |ws, _, _| {
            ws.live.chip_menu = true;
        }),
        ("overview_more_menu", |ws, _, _| {
            ws.workspace.overview.more_open = true;
        }),
        ("sidebar_filter_menu", |ws, _, _| {
            ws.workspace.sidebar.filter.menu_open = true;
        }),
        ("sidebar_project_menu", |ws, _, _| {
            ws.workspace.sidebar.project_menu = Some("p1".into());
        }),
        ("sidebar_fleet_menu", |ws, _, _| {
            ws.workspace.sidebar.fleet.menu_chat = Some(("m1".into(), "s1".into()));
        }),
        ("right_panel_add_menu", |ws, _, cx| {
            crate::right_panel::RightPanelState::open_menu_for_test(
                ws,
                "add",
                point(px(100.0), px(40.0)),
                cx,
            );
        }),
        ("right_panel_files_menu", |ws, _, cx| {
            crate::right_panel::RightPanelState::open_menu_for_test(
                ws,
                "files",
                point(px(100.0), px(40.0)),
                cx,
            );
        }),
        ("right_panel_review_menu", |ws, _, cx| {
            crate::right_panel::RightPanelState::open_menu_for_test(
                ws,
                "review",
                point(px(100.0), px(40.0)),
                cx,
            );
        }),
        ("right_panel_terminal_menu", |ws, _, cx| {
            crate::right_panel::RightPanelState::open_menu_for_test(
                ws,
                "terminal",
                point(px(100.0), px(40.0)),
                cx,
            );
        }),
        ("find_bar_focused", |ws, w, cx| {
            ws.workspace.transcript.find.open = true;
            w.focus(&ws.find.input.focus_handle(cx), cx);
        }),
        ("inline_edit_with_completion", |ws, w, cx| {
            ws.prompts.shown = Some(1);
            ws.prompts
                .input
                .update(cx, |i, _| i.set_completion_open(true));
            w.focus(&ws.prompts.input.focus_handle(cx), cx);
        }),
        ("masked_token_input", |ws, w, cx| {
            ws.token_input.update(cx, |i, _| i.set_masked(true));
            w.focus(&ws.token_input.focus_handle(cx), cx);
        }),
        ("rename_dialog", |ws, w, cx| {
            ws.rename = Some(RenameSessionState::new("s1".into(), "Old".into()));
            w.focus(&ws.rename_input.focus_handle(cx), cx);
        }),
        ("command_palette", |ws, _, _| {
            ws.shell.command_palette_open = true;
        }),
        ("secondary_page", |ws, _, _| {
            ws.shell.active_nav = NavDestination::Settings;
        }),
    ];
    for (label, setup) in menu_cases {
        win.update(&mut vcx, |ws, w, cx| {
            clear_menus(ws, w, cx);
            setup(ws, w, cx);
        })
        .unwrap();
        vcx.run_until_parked();
        probe_all(label, &mut vcx);
    }

    // 2. SecretField (masked) and CodeEditor in standalone host keep focus registered in text_focus.
    struct Host {
        secret: gpui::Entity<crate::secret_field::SecretField>,
        editor: gpui::Entity<wings_composer::code_editor::CodeEditor>,
    }
    impl gpui::Render for Host {
        fn render(
            &mut self,
            _: &mut gpui::Window,
            _: &mut gpui::Context<Self>,
        ) -> impl gpui::IntoElement {
            div().child(self.secret.clone()).child(self.editor.clone())
        }
    }
    let hwin = cx.add_window(|w, cx| {
        let secret = cx.new(|cx| crate::secret_field::SecretField::new("pw", "pw", true, cx));
        let editor = cx.new(|cx| {
            wings_composer::code_editor::CodeEditor::new("x", wings_ui::Theme::dark(), w, cx)
        });
        Host { secret, editor }
    });
    let mut hvcx = VisualTestContext::from_window(hwin.into(), cx);
    hwin.update(&mut hvcx, |h, w, cx| {
        w.focus(&h.secret.focus_handle(cx), cx);
        assert!(wings_ui::text_focus::is_focused(w, cx));
        w.focus(&h.editor.focus_handle(cx), cx);
        assert!(wings_ui::text_focus::is_focused(w, cx));
    })
    .unwrap();
    let _ = hwin;
}

/// Alt+Print Screen and Paint offer nothing but a bitmap. One pixel, 32 bits.
#[cfg(windows)]
#[gpui::test]
fn a_bitmap_is_attached_as_png(cx: &mut TestAppContext) {
    let bmp = b"BM\x3a\0\0\0\0\0\0\0\x36\0\0\0\x28\0\0\0\x01\0\0\0\x01\0\0\0\x01\0\x20\0\
        \0\0\0\0\x04\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\xff\0\0\0";
    let (win, mut vcx) = open_ws(cx, Vec::new(), true);
    vcx.write_to_clipboard(ClipboardItem::new_image(&Image::from_bytes(
        ImageFormat::Bmp,
        bmp.to_vec(),
    )));
    // The first paste finds the workspace focused, the second one the message field.
    for pasted in 1..=2 {
        send_paste(win, &mut vcx);
        vcx.run_until_parked();
        win.read_with(&vcx, |ws, _| {
            let chips = &ws.workspace.composer.attachments;
            assert_eq!(chips.len(), pasted);
            for chip in chips {
                assert_eq!(chip.mime, "image/png");
                assert!(chip.is_image && chip.label.ends_with(".png"));
            }
        })
        .expect("window");
    }
}
