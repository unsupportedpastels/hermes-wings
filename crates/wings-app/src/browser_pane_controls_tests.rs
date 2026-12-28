use std::cell::RefCell;
use std::rc::Rc;

use gpui::{Modifiers, TestAppContext, VisualTestContext, WindowHandle};
use wings_webview::{
    PREVIEW_CONSOLE_HANDLER, PreviewConsoleMessage, RecordingWebView,
    preview_console::{PREVIEW_CONSOLE_MAX_ENTRIES, PREVIEW_CONSOLE_MAX_TOTAL_CHARS},
};

use super::super::tests::spawn_workspace;
use super::super::*;
use super::{BrowserConsoleState, format_log_line, format_prompt_block};
use crate::workspace::WingsWorkspace;

fn click(vcx: &mut VisualTestContext, selector: &'static str) {
    let bounds = vcx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("missing selector {selector}"));
    vcx.simulate_click(bounds.center(), Modifiers::none());
    vcx.run_until_parked();
    vcx.refresh().unwrap();
}

fn open_browser(
    win: &WindowHandle<WingsWorkspace>,
    vcx: &mut VisualTestContext,
    url: &str,
) -> RecordingWebView {
    let rec_slot: Rc<RefCell<Option<RecordingWebView>>> = Rc::new(RefCell::new(None));
    win.update(vcx, |ws, _, cx| {
        let r = Rc::clone(&rec_slot);
        let out = open_link_with(
            ws,
            url,
            false,
            |cfg, opts, bhost| {
                let rec = RecordingWebView::with_options(cfg, opts, bhost);
                *r.borrow_mut() = Some(rec.clone());
                Ok((Box::new(rec), None))
            },
            |_| Ok(()),
            cx,
        );
        assert!(matches!(out, OpenLinkOutcome::OpenedInApp(_)));
        cx.notify();
    })
    .unwrap();
    vcx.refresh().unwrap();
    rec_slot.borrow().clone().unwrap()
}

#[test]
fn console_state_enforces_entry_and_total_char_caps_and_safe_fencing() {
    let mut st = BrowserConsoleState::default();
    for i in 0..(PREVIEW_CONSOLE_MAX_ENTRIES + 25) {
        st.append(PreviewConsoleMessage {
            level: (i % 4) as u8,
            message: format!("row-{i}"),
            source: Some("https://example.com:8443/app.js?v=1".into()),
            line: Some(i as u32 + 1),
        });
    }
    assert_eq!(st.logs.len(), PREVIEW_CONSOLE_MAX_ENTRIES);
    assert_eq!(st.logs.front().unwrap().message, "row-25");
    assert_eq!(
        format_log_line(st.logs.front().unwrap()),
        "[info] row-25 (example.com:8443/app.js?v=1:26)"
    );

    // Selecting oldest entry, then overflowing total char cap, evicts entry and drops selection.
    let first_id = st.logs.front().unwrap().id;
    st.toggle_select(first_id);
    assert!(st.selected.contains(&first_id));
    for _ in 0..20 {
        st.append(PreviewConsoleMessage {
            level: 3,
            message: "z".repeat(40_000),
            source: None,
            line: None,
        });
    }
    assert!(!st.selected.contains(&first_id));
    let total: usize = st.logs.iter().map(|e| e.message.chars().count()).sum();
    assert!(total <= PREVIEW_CONSOLE_MAX_TOTAL_CHARS);

    // Backticks inside untrusted log output must expand the enclosing Markdown fence.
    st.clear();
    st.append(PreviewConsoleMessage {
        level: 0,
        message: "break ``` out ```` here".into(),
        source: None,
        line: None,
    });
    let block = format_prompt_block(&st.sendable());
    assert!(block.starts_with("Preview console:\n`````\n"), "{block:?}");
    assert!(block.ends_with("\n`````"), "{block:?}");
}

#[gpui::test]
fn finding5_stop_button_more_menu_devtools_and_console_click_gate(cx: &mut TestAppContext) {
    let (win, mut vcx) = spawn_workspace(cx);
    let rec = open_browser(&win, &mut vcx, "https://example.com/app");

    // Reload stays the reload button while loading (Desktop preview-browser-bar.tsx:338-340
    // never switches to a Stop button); clicking while loading still invokes reload_or_stop.
    assert!(vcx.debug_bounds("browser-pane-reload").is_some());
    win.update(&mut vcx, |ws, _, cx| {
        rec.simulate_progress("Loading", true, 0.4);
        drain_events(ws, cx);
        cx.notify();
    })
    .unwrap();
    vcx.refresh().unwrap();
    assert!(vcx.debug_bounds("browser-pane-reload").is_some());
    click(&mut vcx, "browser-pane-reload");
    assert!(rec.calls().iter().any(|c| c == "stop"));

    // Untrusted console messages arrive passively: drawer stays closed, clipboard & draft stay empty.
    vcx.write_to_clipboard(gpui::ClipboardItem::new_string("sentinel".into()));
    win.update(&mut vcx, |ws, _, cx| {
        rec.emit_bridge_message(
            PREVIEW_CONSOLE_HANDLER,
            r#"{"level":2,"message":"<b>untrusted</b>\u001b[31m","source":"https://example.com/a.js","line":9}"#,
        );
        rec.emit_bridge_message(
            PREVIEW_CONSOLE_HANDLER,
            r#"{"level":3,"message":"second line"}"#,
        );
        // Spoofed privileged handler must be ignored.
        rec.emit_bridge_message("wingsBridge", r#"{"level":0,"message":"spoof"}"#);
        drain_events(ws, cx);
    })
    .unwrap();
    vcx.refresh().unwrap();
    win.read_with(&vcx, |ws, cx| {
        assert!(!ws.browser_pane.extras.console.open);
        assert_eq!(ws.browser_pane.extras.console.logs.len(), 2);
        assert_eq!(
            ws.browser_pane.extras.console.logs[0].message,
            "<b>untrusted</b>[31m"
        );
        assert!(ws.composer_input.read(cx).text().is_empty());
    })
    .unwrap();
    assert_eq!(
        vcx.read_from_clipboard().and_then(|i| i.text()).as_deref(),
        Some("sentinel")
    );

    // Open `···` More actions menu (advanced mode default) -> shows Developer rows, Escape closes.
    click(&mut vcx, "browser-pane-more");
    assert!(vcx.debug_bounds("browser-pane-more-menu").is_some());
    assert!(vcx.debug_bounds("preview-browser-developer").is_some());
    assert!(vcx.debug_bounds("browser-more-console").is_some());
    assert!(vcx.debug_bounds("browser-more-devtools").is_some());
    win.read_with(&vcx, |ws, _| {
        assert!(crate::menu_gate::any_workspace_popup_open(ws));
        assert!(view::workspace_blocks_browser_pane(ws));
    })
    .unwrap();
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    vcx.refresh().unwrap();
    assert!(vcx.debug_bounds("browser-pane-more-menu").is_none());

    // Toggle DevTools (public set_inspectable) on and off.
    assert!(!rec.inspectable());
    click(&mut vcx, "browser-pane-more");
    click(&mut vcx, "browser-more-devtools");
    assert!(rec.inspectable());
    win.read_with(&vcx, |ws, _| assert!(ws.browser_pane.host.is_inspectable()))
        .unwrap();
    click(&mut vcx, "browser-pane-more");
    click(&mut vcx, "browser-more-devtools");
    assert!(!rec.inspectable());

    // Open Preview Console drawer -> select row 2 -> Copy copies only row 2 -> Send inserts draft.
    click(&mut vcx, "browser-pane-more");
    click(&mut vcx, "browser-more-console");
    assert!(vcx.debug_bounds("browser-console-drawer").is_some());
    let first_id = win
        .read_with(&vcx, |ws, _| ws.browser_pane.extras.console.logs[0].id)
        .unwrap();
    let second_id = win
        .read_with(&vcx, |ws, _| ws.browser_pane.extras.console.logs[1].id)
        .unwrap();
    assert_eq!(first_id, 1);
    assert_eq!(second_id, 2);
    click(&mut vcx, "browser-console-badge-2");
    click(&mut vcx, "browser-console-copy");
    assert_eq!(
        vcx.read_from_clipboard().and_then(|i| i.text()).as_deref(),
        Some("[error] second line")
    );
    click(&mut vcx, "browser-console-send");
    win.read_with(&vcx, |ws, cx| {
        let draft = ws.composer_input.read(cx).text();
        assert!(
            draft.contains("Preview console:\n```\n[error] second line\n```"),
            "{draft:?}"
        );
        assert!(ws.browser_pane.extras.console.selected.is_empty());
    })
    .unwrap();

    // Per-row copy on row 1 works without selecting; Clear empties drawer.
    click(&mut vcx, "browser-console-row-copy-1");
    assert_eq!(
        vcx.read_from_clipboard().and_then(|i| i.text()).as_deref(),
        Some("[warn] <b>untrusted</b>[31m (example.com/a.js:9)")
    );
    click(&mut vcx, "browser-console-clear");
    assert!(vcx.debug_bounds("browser-console-empty").is_some());

    // Simple interface mode hides the Developer section in `···` menu (matches preview-browser-bar.tsx).
    win.update(&mut vcx, |ws, _, cx| crate::interface_mode::toggle(ws, cx))
        .unwrap();
    click(&mut vcx, "browser-pane-more");
    assert!(vcx.debug_bounds("browser-more-open-external").is_some());
    assert!(vcx.debug_bounds("preview-browser-developer").is_none());
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();

    // Closing the browser pane clears console logs, drawer state, menu, and inspectable flag.
    win.update(&mut vcx, |ws, _, cx| {
        ws.browser_pane.host.set_inspectable(true);
        ws.browser_pane
            .extras
            .console
            .append(PreviewConsoleMessage {
                level: 0,
                message: "secret-on-page".into(),
                source: None,
                line: None,
            });
        close_pane(ws, cx);
    })
    .unwrap();
    win.read_with(&vcx, |ws, _| {
        assert!(!ws.browser_pane.host.is_inspectable());
        assert!(!ws.browser_pane.extras.console.open);
        assert!(ws.browser_pane.extras.console.logs.is_empty());
        assert!(ws.browser_pane.extras.more_menu.is_none());
    })
    .unwrap();
}

#[gpui::test]
fn finding5_devtools_label_notice_and_reset_per_host(cx: &mut TestAppContext) {
    assert_eq!(
        menu::devtools_menu_label(false, false),
        "Allow Inspect Element"
    );
    assert_eq!(
        menu::devtools_menu_label(false, true),
        "Disable Inspect Element"
    );
    assert_eq!(
        menu::devtools_menu_label(true, false),
        strings::PREVIEW_WEB_OPEN_DEV_TOOLS
    );
    assert_eq!(
        menu::devtools_menu_label(true, true),
        strings::PREVIEW_WEB_HIDE_DEV_TOOLS
    );
    assert!(menu::devtools_enabled_notice(true, true).is_none());
    assert!(menu::devtools_enabled_notice(true, false).is_none());
    let (_, mac_detail) = menu::devtools_enabled_notice(false, true).expect("mac notice");
    assert!(mac_detail.contains("Inspect Element") && mac_detail.contains("Safari"));
    let (_, other_detail) = menu::devtools_enabled_notice(false, false).expect("other notice");
    assert!(other_detail.contains("Inspect Element") && !other_detail.contains("Safari"));

    let (win, mut vcx) = spawn_workspace(cx);
    let rec1 = open_browser(&win, &mut vcx, "https://example.com/one");
    assert!(!rec1.inspectable());
    win.update(&mut vcx, |ws, _, cx| {
        ws.shell.toasts.clear();
        menu::toggle_inspectable(ws, cx);
    })
    .unwrap();
    win.read_with(&vcx, |ws, _| {
        assert!(ws.browser_pane.host.is_inspectable());
        assert_eq!(ws.shell.toasts.len(), 1);
        assert_eq!(
            ws.shell.toasts[0].tone,
            wings_shell::model::ToastTone::Neutral
        );
        assert!(
            ws.shell.toasts[0]
                .message
                .as_deref()
                .is_some_and(|m| m.contains("Inspect Element"))
        );
    })
    .unwrap();

    // Disabling emits no extra toast; enabling again then tearing down resets inspectable.
    win.update(&mut vcx, |ws, _, cx| {
        menu::toggle_inspectable(ws, cx);
        assert_eq!(ws.shell.toasts.len(), 1);
        menu::toggle_inspectable(ws, cx);
        assert_eq!(ws.shell.toasts.len(), 2);
        ws.browser_pane.teardown_host();
        assert!(!ws.browser_pane.host.is_inspectable());
    })
    .unwrap();

    // A fresh page host starts with inspecting off.
    let rec2 = open_browser(&win, &mut vcx, "https://example.com/two");
    assert!(!rec2.inspectable());
    win.read_with(&vcx, |ws, _| {
        assert!(!ws.browser_pane.host.is_inspectable())
    })
    .unwrap();
}

#[gpui::test]
fn finding5_panel_inserts_route_to_visible_composer_block_locked_and_isolate_windows(
    cx: &mut TestAppContext,
) {
    use wings_shell::model::ToastTone;
    use wings_sidebar::group_chat_section::{GroupChatAction, GroupChatRow};

    use crate::globals::register_globals;
    use crate::right_panel::review::ship::hand_to_agent;
    use crate::workspace::ConnectionMode;
    use crate::workspace_mutations::group_chat_glue::handle_group_action;
    use crate::{LoadedWorkspace, RuntimeOptions, install_test_guards};

    install_test_guards();
    let opts = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, opts.clone(), None));
    let spawn_connected = |cx: &mut TestAppContext| {
        let mut lw = LoadedWorkspace::empty(Some("local".into()));
        lw.connection_id = "local".into();
        lw.active_profile = "default".into();
        lw.is_online = true;
        let s1 = lw.create_new_chat(None);
        lw.select_session(Some(&s1), None);
        let win = cx.add_window(|_, cx| {
            WingsWorkspace::from_loaded(lw, ConnectionMode::Connected, opts.clone(), cx)
        });
        let vcx = VisualTestContext::from_window(win.into(), cx);
        (win, vcx)
    };
    let (win_a, mut vcx_a) = spawn_connected(cx);
    let (win_b, mut vcx_b) = spawn_connected(cx);
    vcx_a.run_until_parked();
    vcx_a.refresh().unwrap();
    win_b
        .update(&mut vcx_b, |ws, _, cx| {
            ws.composer_input
                .update(cx, |i, cx| i.set_text("win-b-only", cx));
        })
        .unwrap();

    let key = "canonical:local:default:r1".to_owned();
    win_a
        .update(&mut vcx_a, |ws, w, cx| {
            ws.composer_input
                .update(cx, |i, cx| i.set_text("keep-1to1", cx));
            ws.workspace.composer.text = "keep-1to1".into();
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
                .journal_restored = true;
        })
        .unwrap();
    vcx_a.run_until_parked();
    vcx_a.refresh().unwrap();
    win_a
        .update(&mut vcx_a, |ws, w, cx| {
            assert!(
                ws.group_chats.active_room.is_some(),
                "group room stayed open across render"
            );
            ws.browser_pane
                .extras
                .console
                .append(PreviewConsoleMessage {
                    level: 3,
                    message: "console-err".into(),
                    source: None,
                    line: None,
                });
            ws.browser_pane.extras.console.selected.insert(1);
            ws.shell.toasts.clear();
            super::send_entries(ws, None, w, cx);
            ws.insert_reference("ref-from-panel", w, cx);
            hand_to_agent(ws, w, cx);
        })
        .unwrap();
    vcx_a.run_until_parked();

    win_a
        .read_with(&vcx_a, |ws, cx| {
            assert_eq!(ws.composer_input.read(cx).text(), "keep-1to1");
            assert_eq!(ws.workspace.composer.text, "keep-1to1");
            let room_text = ws
                .group_chats
                .room_input()
                .unwrap()
                .read(cx)
                .text()
                .to_owned();
            assert!(room_text.contains("console-err"), "{room_text:?}");
            assert!(room_text.contains("ref-from-panel"), "{room_text:?}");
            assert!(
                room_text.contains(strings::STATUS_STACK_CODING_AGENT_SHIP_PROMPT),
                "{room_text:?}"
            );
            assert_eq!(
                ws.group_chats.active_room.as_ref().unwrap().draft,
                room_text
            );
            assert!(ws.browser_pane.extras.console.selected.is_empty());
            assert!(ws.shell.toasts.iter().any(|t| t.tone == ToastTone::Success));
        })
        .unwrap();

    // Locked group room (legacy / sending): refuse with warning toast and leave hidden 1:1 untouched.
    let before_locked = win_a
        .read_with(&vcx_a, |ws, cx| {
            ws.group_chats
                .room_input()
                .unwrap()
                .read(cx)
                .text()
                .to_owned()
        })
        .unwrap();
    for (canonical, sending) in [(false, false), (true, true)] {
        win_a
            .update(&mut vcx_a, |ws, w, cx| {
                ws.composer_input.update(cx, |i, cx| i.set_text("", cx));
                ws.workspace.composer.text.clear();
                let room = ws.group_chats.active_room.as_mut().unwrap();
                room.is_canonical = canonical;
                room.sending = sending;
                ws.browser_pane.extras.console.selected.insert(1);
                ws.shell.toasts.clear();
                super::send_entries(ws, None, w, cx);
                ws.insert_reference("blocked-ref", w, cx);
                hand_to_agent(ws, w, cx);
            })
            .unwrap();
        win_a
            .read_with(&vcx_a, |ws, cx| {
                assert_eq!(ws.composer_input.read(cx).text(), "");
                assert_eq!(ws.workspace.composer.text, "");
                assert_eq!(
                    ws.group_chats.room_input().unwrap().read(cx).text(),
                    before_locked
                );
                assert!(ws.browser_pane.extras.console.selected.contains(&1));
                assert_eq!(
                    ws.shell
                        .toasts
                        .iter()
                        .filter(|t| t.tone == ToastTone::Warning)
                        .count(),
                    3
                );
                assert!(!ws.shell.toasts.iter().any(|t| t.tone == ToastTone::Success));
            })
            .unwrap();
    }

    // Closing the group room in Window A inserts into Window A's 1:1 draft only; Window B stays isolated.
    win_a
        .update(&mut vcx_a, |ws, w, cx| {
            ws.group_chats.active_room = None;
            assert!(ws.insert_block("win-a-main", w, cx));
        })
        .unwrap();
    win_a
        .read_with(&vcx_a, |ws, cx| {
            assert_eq!(ws.composer_input.read(cx).text(), "win-a-main");
        })
        .unwrap();
    win_b
        .read_with(&vcx_b, |ws, cx| {
            assert_eq!(ws.composer_input.read(cx).text(), "win-b-only");
        })
        .unwrap();
}

#[gpui::test]
fn int14_s6_browser_console_inspect_lightbox_and_chat_drop_isolated_across_windows(
    cx: &mut TestAppContext,
) {
    use gpui::{WindowHandle, point, size};
    use wings_sidebar::group_chat_section::{GroupChatAction, GroupChatRow};
    use wings_transcript::model::{AttachmentImage, AttachmentImageFormat};
    use wings_ui::scale::px;
    use wings_ui::z_order::{LIGHTBOX_BACKDROP, POPOVER};

    use crate::fixture_loader::LoadedWorkspace;
    use crate::globals::WebViewHostGlobal;
    use crate::workspace::ConnectionMode;
    use crate::workspace_mutations::group_chat_glue::handle_group_action;

    crate::install_test_guards();
    let opts = crate::RuntimeOptions::default();
    cx.update(|cx| crate::globals::register_globals(cx, opts.clone(), None));
    let mk = |cx: &mut TestAppContext| -> (WindowHandle<WingsWorkspace>, VisualTestContext) {
        let mut lw = LoadedWorkspace::empty(Some("fixture".into()));
        lw.is_online = true;
        let win = cx.add_window(|_, cx| {
            WingsWorkspace::from_loaded(lw, ConnectionMode::Connected, opts.clone(), cx)
        });
        let vcx = VisualTestContext::from_window(win.into(), cx);
        vcx.simulate_resize(size(px(1280.0), px(800.0)));
        (win, vcx)
    };
    let (w1, mut v1) = mk(cx);
    let (w2, mut v2) = mk(cx);

    let rec1 = open_browser(&w1, &mut v1, "https://example.com/a");
    let rec2 = open_browser(&w2, &mut v2, "https://example.com/b");

    // 1. Inspect flag, toast, and Preview Console state belong strictly to one window's host
    //    and stay completely independent of WebViewHostGlobal's per-window secondary slots.
    w1.update(&mut v1, |ws, _, cx| {
        ws.shell.toasts.clear();
        menu::toggle_inspectable(ws, cx);
        ws.browser_pane.extras.console.open = true;
        ws.browser_pane
            .extras
            .console
            .append(PreviewConsoleMessage {
                level: 2,
                message: "win1-only-log".into(),
                source: None,
                line: None,
            });
    })
    .unwrap();
    assert!(rec1.inspectable() && !rec2.inspectable());
    w1.read_with(&v1, |ws, _| {
        assert!(ws.browser_pane.host.is_inspectable());
        assert_eq!(ws.shell.toasts.len(), 1);
        assert_eq!(ws.browser_pane.extras.console.logs.len(), 1);
    })
    .unwrap();
    w2.read_with(&v2, |ws, _| {
        assert!(!ws.browser_pane.host.is_inspectable());
        assert!(ws.shell.toasts.is_empty());
        assert!(!ws.browser_pane.extras.console.open);
        assert!(ws.browser_pane.extras.console.logs.is_empty());
    })
    .unwrap();
    assert!(v1.read(|cx| {
        let g = cx.global::<WebViewHostGlobal>();
        g.host(Some(w1.window_id())).is_none() && g.host(Some(w2.window_id())).is_none()
    }));

    // 2. Step-3 lightbox sits above POPOVER (More menu) and blocks only w1's Browser panel
    //    even while console drawer and More menu are open; Escape closes lightbox before menu.
    const { assert!(POPOVER < LIGHTBOX_BACKDROP) };
    w1.update(&mut v1, |ws, w, cx| {
        ws.shell.toasts.clear();
        assert!(
            !view::workspace_blocks_browser_pane(ws),
            "browser pane is unblocked once the inspect-enabled toast is gone"
        );
        ws.browser_pane.extras.more_menu = Some(point(px(1100.0), px(40.0)));
        let img = AttachmentImage {
            format: AttachmentImageFormat::Png,
            bytes: std::sync::Arc::from([1u8, 2, 3, 4]),
        };
        crate::workspace_actions::session_actions::image_lightbox::open_draft(
            ws, "s6-img", "pic.png", img, w, cx,
        );
        assert!(ws.image_lightbox.is_open());
        assert!(view::workspace_blocks_browser_pane(ws));
    })
    .unwrap();
    v1.run_until_parked();
    assert!(v1.debug_bounds("portal-image-lightbox-backdrop").is_some());
    assert!(
        !w2.read_with(&v2, |ws, _| view::workspace_blocks_browser_pane(ws))
            .unwrap()
    );

    w1.update(&mut v1, |ws, w, cx| {
        w.focus(&ws.focus, cx);
    })
    .unwrap();
    v1.simulate_keystrokes("escape");
    v1.run_until_parked();
    w1.read_with(&v1, |ws, _| {
        assert!(!ws.image_lightbox.is_open(), "first Escape closes lightbox");
        assert!(
            ws.browser_pane.extras.more_menu.is_some(),
            "More menu beneath lightbox stays until second Escape"
        );
    })
    .unwrap();
    v1.simulate_keystrokes("escape");
    v1.run_until_parked();
    w1.read_with(&v1, |ws, _| {
        assert!(ws.browser_pane.extras.more_menu.is_none());
        assert!(!view::workspace_blocks_browser_pane(ws));
    })
    .unwrap();

    // 3. chat_drop::link + insert_block route to the visible canonical room composer alongside
    //    existing pasted text without touching the hidden 1:1 draft, and refuse when locked.
    let key = "canonical:local:default:r-s6".to_owned();
    w1.update(&mut v1, |ws, w, cx| {
        ws.composer_input
            .update(cx, |i, cx| i.set_text("main-stay", cx));
        ws.workspace.composer.text = "main-stay".into();
        ws.group_chats.sidebar.rooms.push(GroupChatRow {
            key: key.clone(),
            room_id: "r-s6".into(),
            name: "Ops".into(),
            member_count: 2,
            is_canonical: true,
            ..Default::default()
        });
        handle_group_action(ws, GroupChatAction::OpenRoom(key), w, cx);
        let active = ws.group_chats.active_room.as_mut().unwrap();
        active.journal_restored = true;
        let inp = ws.group_chats.room_input().unwrap();
        inp.update(cx, |i, cx| i.set_text("pasted", cx));
        crate::chat_drop::link(ws, "sid-9", "default", "Chat 9", w, cx);
        assert!(ws.insert_block("from-console", w, cx));
    })
    .unwrap();
    w1.read_with(&v1, |ws, cx| {
        let room_txt = ws
            .group_chats
            .room_input()
            .unwrap()
            .read(cx)
            .text()
            .to_owned();
        assert!(room_txt.contains("pasted"), "{room_txt:?}");
        assert!(room_txt.contains("@session:default/sid-9"), "{room_txt:?}");
        assert!(room_txt.contains("from-console"), "{room_txt:?}");
        assert_eq!(ws.composer_input.read(cx).text(), "main-stay");
    })
    .unwrap();
}
