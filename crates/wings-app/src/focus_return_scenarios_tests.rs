//! Focused mounted scenarios: `free_tier_check`, nested overlays, gone openers
//! (including dropped and still-held unrendered handles), no focus stealing across
//! fields, background windows, and approval-card Enter/Escape reachability.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use gpui::{FocusHandle, Focusable, TestAppContext, VisualTestContext, point, px, size};
use serde_json::json;
use wings_composer::model::ComposerMenu;
use wings_shell::model::NavDestination;
use wings_sidebar::model::SidebarAction;
use wings_transcript::model::{AttachmentImage, AttachmentImageFormat};
use wings_ui::field_menu::{self, FieldMenuState};

use super::super::*;
use super::{ATTEMPT, FrRig, Origin, PNG_1X1, matrix};
use crate::RuntimeOptions;
use crate::fixture_loader::LoadedWorkspace;
use crate::workspace::ConnectionMode;
use crate::workspace_actions::session_actions::image_lightbox;

#[gpui::test]
fn focus_return_free_tier_nested_gone_steal_and_background(cx: &mut TestAppContext) {
    // 1. free_tier_check: click beside scrim, click X button, finish async ("done").
    for mode in ["outside", "button", "action"] {
        for origin in Origin::ALL {
            let mut rig = FrRig::open(cx, false);
            rig.set_origin(origin);
            rig.open_free_tier();
            match mode {
                "outside" => rig.click_at(point(px(6.0), px(6.0))),
                "button" => {
                    let card = rig.vcx.debug_bounds("free-tier-check").expect("card");
                    rig.click_at(point(card.right() - px(24.0), card.top() + px(20.0)));
                }
                "action" => {
                    rig.with(|ws, _, cx| crate::free_tier_check::finish_for_test(ws, "done", cx))
                }
                _ => unreachable!(),
            }
            assert!(
                !rig.with(|ws, _, _| ws.live.free_tier_check.is_shown()),
                "free_tier {mode}"
            );
            let (ok, detail) = rig.check_typing_at_origin(origin);
            assert!(ok, "free_tier {mode} from {}: {detail}", origin.label());
            rig.close();
        }
    }

    // 2. Nested: menu inside dialog (rename_modal -> ui.field_menu -> close -> rename -> close -> composer).
    for close_mode in ["escape", "outside"] {
        let mut rig = FrRig::open(cx, false);
        rig.set_origin(Origin::Composer);
        rig.with(|ws, w, cx| {
            ws.begin_rename_session("s1", w, cx);
            ws.rename_input.update(cx, |i, cx| {
                i.set_text("old", cx);
                i.set_cursor_offset(2, cx);
            });
            cx.notify();
        });
        assert_eq!(rig.focus_name(), "rename");
        rig.with(|ws, w, cx| {
            let fh = ws.rename_input.focus_handle(cx);
            let alive = Rc::new(Cell::new(true));
            field_menu::open(
                FieldMenuState {
                    position: point(px(300.0), px(300.0)),
                    has_selection: false,
                    has_text: true,
                    masked: false,
                },
                fh,
                move |_| alive.get(),
                |_, _, _| {},
                w,
                cx,
            );
            cx.notify();
        });
        assert!(rig.with(|_, w, cx| field_menu::is_open(w, cx)));
        if close_mode == "escape" {
            rig.key("escape");
        } else {
            let modal = rig
                .vcx
                .debug_bounds("portal-rename-modal")
                .expect("rename modal");
            rig.click_at(point(modal.left() + px(16.0), modal.top() + px(16.0)));
        }
        assert!(
            !rig.with(|_, w, cx| field_menu::is_open(w, cx)),
            "field_menu {close_mode}"
        );
        assert!(
            rig.with(|ws, _, _| ws.rename.is_some()),
            "rename must stay open ({close_mode})"
        );
        assert_eq!(
            rig.focus_name(),
            "rename",
            "field_menu {close_mode} must return to rename"
        );
        rig.key("Z");
        let rtxt = rig.with(|ws, _, cx| ws.rename_input.read(cx).text().to_owned());
        assert_eq!(
            rtxt, "olZd",
            "rename caret lost after field_menu {close_mode}"
        );
        rig.key("escape");
        assert!(rig.with(|ws, _, _| ws.rename.is_none()));
        let (ok, detail) = rig.check_typing_at_origin(Origin::Composer);
        assert!(ok, "rename after field_menu {close_mode}: {detail}");
        rig.close();
    }
    // 2b. Clicking outside the outer dialog backdrop while `field_menu` is open closes both
    //     and returns focus straight to the original `composer` at caret 2.
    {
        let mut rig = FrRig::open(cx, false);
        rig.set_origin(Origin::Composer);
        rig.with(|ws, w, cx| {
            ws.begin_rename_session("s1", w, cx);
            cx.notify();
        });
        rig.with(|ws, w, cx| {
            let fh = ws.rename_input.focus_handle(cx);
            let alive = Rc::new(Cell::new(true));
            field_menu::open(
                FieldMenuState {
                    position: point(px(500.0), px(500.0)),
                    has_selection: false,
                    has_text: true,
                    masked: false,
                },
                fh,
                move |_| alive.get(),
                |_, _, _| {},
                w,
                cx,
            );
            cx.notify();
        });
        rig.click_at(point(px(6.0), px(6.0)));
        assert!(!rig.with(|_, w, cx| field_menu::is_open(w, cx)));
        assert!(rig.with(|ws, _, _| ws.rename.is_none()));
        let (ok, detail) = rig.check_typing_at_origin(Origin::Composer);
        assert!(ok, "outer backdrop close of menu+rename: {detail}");
        rig.close();
    }

    // 3. Nested: viewer + menu (composer -> image_lightbox -> image_lightbox.menu -> close menu -> close viewer).
    {
        let mut rig = FrRig::open(cx, false);
        rig.set_origin(Origin::Composer);
        rig.with(|ws, w, cx| {
            ws.workspace.transcript.attachment_images.insert(
                "img-1".into(),
                AttachmentImage {
                    format: AttachmentImageFormat::Png,
                    bytes: Arc::from(PNG_1X1),
                },
            );
            assert!(image_lightbox::try_open(ws, "img-1", Some(w), cx));
            cx.notify();
        });
        rig.with(|ws, _, cx| {
            crate::image_context_menu::open(
                ws,
                "img-1",
                "img.png",
                point(px(200.0), px(200.0)),
                cx,
            );
        });
        rig.key("escape");
        assert!(
            rig.with(|ws, _, _| ws.image_lightbox.is_open() && ws.image_lightbox.menu.is_none())
        );
        assert_ne!(
            rig.focus_name(),
            "composer",
            "must not leak to composer while lightbox open"
        );
        rig.key("escape");
        assert!(!rig.with(|ws, _, _| ws.image_lightbox.is_open()));
        let (ok, detail) = rig.check_typing_at_origin(Origin::Composer);
        assert!(ok, "lightbox close: {detail}");
        rig.close();
    }

    // 4. Nested: menu opening dialog (composer -> sidebar.context_menu -> rename_modal -> close).
    {
        let mut rig = FrRig::open(cx, false);
        rig.set_origin(Origin::Composer);
        rig.with(|ws, w, cx| {
            ws.handle_sidebar_action(
                SidebarAction::OpenContextMenu {
                    session_id: "s1".into(),
                    pinned: false,
                    anchor: point(px(120.0), px(120.0)),
                },
                w,
                cx,
            );
            cx.notify();
        });
        rig.with(|ws, w, cx| {
            ws.workspace.sidebar.dismiss_context_menu();
            ws.begin_rename_session("s1", w, cx);
            cx.notify();
        });
        assert_eq!(rig.focus_name(), "rename");
        let cancel = rig
            .vcx
            .debug_bounds("portal-rename-modal-cancel")
            .unwrap()
            .center();
        rig.click_at(cancel);
        assert!(rig.with(|ws, _, _| ws.rename.is_none()));
        let (ok, detail) = rig.check_typing_at_origin(Origin::Composer);
        assert!(ok, "menu->rename cancel: {detail}");
        rig.close();
    }

    // 5. Nested: free_tier_check closes underneath secret_prompts -> secret closes -> returns to composer.
    {
        let mut rig = FrRig::open(cx, false);
        rig.set_origin(Origin::Composer);
        rig.open_free_tier();
        assert!(rig.open_secret_prompt());
        rig.with(|ws, _, cx| crate::free_tier_check::finish_for_test(ws, "done", cx));
        assert!(rig.with(
            |ws, _, _| ws.live.secret_prompts.is_open() && !ws.live.free_tier_check.is_shown()
        ));
        assert_ne!(
            rig.focus_name(),
            "composer",
            "must stay off composer while secret_prompts open"
        );
        rig.key("escape");
        assert!(!rig.with(|ws, _, _| ws.live.secret_prompts.is_open()));
        let (ok, detail) = rig.check_typing_at_origin(Origin::Composer);
        assert!(ok, "secret_prompts after under-close free_tier: {detail}");
        rig.close();
    }

    // 6. Opener is gone: room closed, sidebar search hidden, navigated to Settings, dropped FocusHandle.
    {
        let mut rig = FrRig::open(cx, false);
        rig.set_origin(Origin::Room);
        rig.open_free_tier();
        rig.with(|ws, _, cx| {
            ws.group_chats.active_room = None;
            crate::free_tier_check::finish_for_test(ws, "done", cx);
        });
        let f = rig.focus_name();
        assert_eq!(
            f, "root",
            "gone room opener must fall back to root, got {f}"
        );
        rig.close();
    }
    {
        let mut rig = FrRig::open(cx, false);
        rig.set_origin(Origin::SidebarSearch);
        rig.open_free_tier();
        rig.with(|ws, _, cx| {
            ws.workspace.sidebar.search_open = false;
            ws.workspace.sidebar.search_query.clear();
            ws.workspace.sidebar.search_focused = false;
            ws.shell.sidebar_open = false;
            crate::free_tier_check::finish_for_test(ws, "done", cx);
        });
        let f = rig.focus_name();
        assert_eq!(
            f, "root",
            "gone search opener must fall back to root, got {f}"
        );
        rig.close();
    }
    {
        let mut rig = FrRig::open(cx, false);
        rig.set_origin(Origin::Composer);
        rig.open_free_tier();
        rig.with(|ws, _, cx| {
            ws.shell.active_nav = NavDestination::Settings;
            crate::free_tier_check::finish_for_test(ws, "done", cx);
        });
        assert_ne!(
            rig.focus_name(),
            "composer",
            "must not focus hidden composer on Settings"
        );
        rig.close();
    }
    {
        let mut rig = FrRig::open(cx, false);
        let temp: FocusHandle = rig.with(|_, w, cx| {
            let h = cx.focus_handle();
            w.focus(&h, cx);
            cx.notify();
            h
        });
        rig.with(|ws, w, cx| {
            remember_dialog_opener(ws, Some(w), cx);
        });
        rig.open_free_tier();
        drop(temp);
        rig.with(|ws, _, cx| crate::free_tier_check::finish_for_test(ws, "done", cx));
        let f = rig.focus_name();
        assert_eq!(
            f, "root",
            "dropped handle opener must fall back to root, got {f}"
        );
        rig.close();
    }
    // Retained (still-strongly-held) but unrendered handle: post-draw `is_rendered` check
    // must still retire focus back to `root` instead of leaving a dead owner focused.
    {
        let mut rig = FrRig::open(cx, false);
        let held: FocusHandle = rig.with(|_, w, cx| {
            let h = cx.focus_handle();
            w.focus(&h, cx);
            cx.notify();
            h
        });
        rig.with(|ws, w, cx| remember_dialog_opener(ws, Some(w), cx));
        rig.open_free_tier();
        rig.with(|ws, _, cx| crate::free_tier_check::finish_for_test(ws, "done", cx));
        let f = rig.focus_name();
        assert_eq!(
            f, "root",
            "retained unrendered opener must fall back to root, got {f}"
        );
        drop(held);
        rig.close();
    }

    // 7. No focus stealing when user moved focus into another valid rendered field (find.input).
    {
        let mut rig = FrRig::open(cx, false);
        rig.set_origin(Origin::Composer);
        rig.with(|ws, _, cx| {
            ws.workspace.transcript.find.open = true;
            ws.workspace.composer.open_menu = ComposerMenu::Effort;
            cx.notify();
        });
        rig.with(|ws, w, cx| {
            let fh = ws.find.input.focus_handle(cx);
            w.focus(&fh, cx);
            ws.workspace.composer.open_menu = ComposerMenu::None;
            cx.notify();
        });
        assert_eq!(
            rig.focus_name(),
            "find",
            "must not steal focus from another field"
        );
        rig.close();
    }

    // 8. Background window: async close in inactive window B must not steal focus or activate B.
    {
        let mut a = FrRig::open(cx, false);
        a.set_origin(Origin::Composer);
        let win_b = cx.open_window(size(px(1280.0), px(900.0)), |_, cx| {
            Ws::from_loaded(
                LoadedWorkspace::empty(None),
                ConnectionMode::Connected,
                RuntimeOptions::default(),
                cx,
            )
        });
        let mut vcx_b = VisualTestContext::from_window(win_b.into(), cx);
        win_b
            .update(&mut vcx_b, |ws, w, cx| {
                ws.project_client_now(cx);
                w.activate_window();
                ws.composer_input.update(cx, |i, cx| {
                    i.set_text("bg", cx);
                    i.set_cursor_offset(1, cx);
                });
                ws.focus_composer(w, cx);
                cx.notify();
            })
            .unwrap();
        vcx_b.run_until_parked();
        let attempt = ATTEMPT.fetch_add(1, Ordering::Relaxed);
        let payload = json!({
            "type": "free_tier.challenge", "profile": "default",
            "payload": { "type": "browser", "url": "https://portal.nousresearch.com/challenge/abc#interactive", "required": true, "attempt": attempt }
        });
        wings_webview::guards::opt_in_recording_backend();
        win_b
            .update(&mut vcx_b, |ws, w, cx| {
                crate::free_tier_check::from_event(ws, &payload, w, cx)
            })
            .unwrap();
        vcx_b.executor().advance_clock(Duration::from_millis(600));
        vcx_b.run_until_parked();
        assert!(
            win_b
                .read_with(&vcx_b, |ws, _| ws.live.free_tier_check.is_shown())
                .unwrap()
        );
        // Switch back to window A so B is in the background.
        a.with(|ws, w, cx| {
            w.activate_window();
            ws.focus_composer(w, cx);
            cx.notify();
        });
        vcx_b.run_until_parked();
        assert!(
            !win_b
                .update(&mut vcx_b, |_, w, _| w.is_window_active())
                .unwrap()
        );
        // Close free_tier_check asynchronously in background window B.
        win_b
            .update(&mut vcx_b, |ws, _, cx| {
                crate::free_tier_check::finish_for_test(ws, "done", cx)
            })
            .unwrap();
        vcx_b.run_until_parked();
        a.vcx.run_until_parked();
        assert!(
            a.with(|_, w, _| w.is_window_active()),
            "window A must remain active"
        );
        assert_eq!(
            a.focus_name(),
            "composer",
            "window A focus must stay intact"
        );
        let (b_active, b_comp) = win_b
            .update(&mut vcx_b, |ws, w, cx| {
                (
                    w.is_window_active(),
                    ws.composer_input.focus_handle(cx).is_focused(w),
                )
            })
            .unwrap();
        assert!(!b_active, "background window B must not be activated");
        assert!(
            !b_comp,
            "background window B must not move focus to composer while inactive"
        );
        vcx_b.update(|w, _| w.remove_window());
        a.close();
    }
}

#[gpui::test]
fn focus_return_approval_card_reachable_after_close(cx: &mut TestAppContext) {
    let cases = [
        ("live.free_tier_check", "outside"),
        ("live.free_tier_check", "button"),
        ("live.free_tier_check", "action"),
        ("composer.open_menu", "escape"),
        ("composer.open_menu", "outside"),
        ("rename_modal", "escape"),
        ("rename_modal", "outside"),
        ("delete_modal", "escape"),
        ("delete_modal", "button"),
        ("image_lightbox", "escape"),
        ("live.secret_prompts", "escape"),
        ("shell.command_palette", "escape"),
        ("live.error_report", "escape"),
        ("open_failed", "escape"),
        ("deep_link_confirm", "escape"),
        ("approval_ui.menu", "escape"),
    ];
    for (entry, close_mode) in cases {
        for origin in [Origin::Composer, Origin::Chat] {
            let mut rig = FrRig::open(cx, true);
            rig.with(|ws, w, cx| {
                ws.composer_input.update(cx, |i, cx| i.clear(cx));
                ws.workspace.composer.text.clear();
                if origin == Origin::Composer {
                    ws.focus_composer(w, cx);
                } else {
                    ws.workspace.composer.focused = false;
                    ws.restore_root_focus(Some(w), cx);
                }
                cx.notify();
            });
            rig.with(|_, _, cx| cx.notify());
            assert!(
                matrix::open_surface(&mut rig, entry, origin),
                "approval: failed to open {entry}"
            );
            assert!(
                matrix::close_surface(&mut rig, entry, close_mode),
                "approval: failed to close {entry} via {close_mode}"
            );
            rig.drain();
            // On Chat + composer.open_menu Escape, menu_nav returns to the Effort trigger button
            // (Radix parity: row15_effort_escape_without_composer_focus_returns_to_trigger_not_root),
            // so Enter reopens Effort instead of approving the card.
            let trigger_expected =
                origin == Origin::Chat && entry == "composer.open_menu" && close_mode == "escape";
            rig.key("enter");
            let ans = rig.approval_replied();
            if trigger_expected {
                assert!(ans.is_none(), "trigger-focused Enter should not approve");
            } else {
                assert!(
                    ans.is_some(),
                    "approval Enter lost after {entry} ({close_mode}, {}): foc={}",
                    origin.label(),
                    rig.focus_name()
                );
            }
            rig.close();
        }
    }
    // Also verify Escape denies after free_tier_check outside click & action finish.
    for close_mode in ["outside", "action"] {
        let mut rig = FrRig::open(cx, true);
        rig.with(|ws, w, cx| {
            ws.composer_input.update(cx, |i, cx| i.clear(cx));
            ws.workspace.composer.text.clear();
            ws.focus_composer(w, cx);
            cx.notify();
        });
        rig.open_free_tier();
        assert!(matrix::close_surface(
            &mut rig,
            "live.free_tier_check",
            close_mode
        ));
        rig.drain();
        rig.key("escape");
        assert!(
            rig.approval_replied().is_some(),
            "approval Escape lost after free_tier_check ({close_mode})"
        );
        rig.close();
    }
}

#[gpui::test]
fn focus_return_notification_open_room_dictation_and_approval_once(cx: &mut TestAppContext) {
    use super::ROOM_KEY;
    use crate::workspace_mutations::group_chat_glue as gc;
    use wings_sidebar::group_chat_section::GroupChatAction;

    // 1. Opening another chat from the notification tray while sidebar search was the opener
    //    must not snap focus back to sidebar search (even when `restore_chats_focus` leaves root).
    let mut rig = FrRig::open(cx, false);
    rig.set_origin(Origin::SidebarSearch);
    assert!(matrix::open_surface(
        &mut rig,
        "shell.notifications",
        Origin::SidebarSearch
    ));
    rig.with(|ws, w, cx| {
        ws.shell.notifications_open = false;
        crate::focus_return::suppress_closing_restore(ws);
        ws.navigate_to(NavDestination::Chats, std::time::Instant::now(), w, cx);
        cx.notify();
    });
    let _ = rig.vcx.refresh();
    rig.vcx.run_until_parked();
    assert_ne!(
        rig.focus_name(),
        "search",
        "notification navigation must not restore focus back into sidebar search"
    );
    rig.close();

    // 2. Switching from 1:1 composer into a group room while closing `shell.notifications`
    //    must keep focus on the newly-revealed `room_input()` (unrendered before its first draw).
    let mut rig = FrRig::open(cx, false);
    rig.set_origin(Origin::Composer);
    assert!(matrix::open_surface(
        &mut rig,
        "shell.notifications",
        Origin::Composer
    ));
    rig.with(|ws, w, cx| {
        ws.shell.notifications_open = false;
        crate::focus_return::suppress_closing_restore(ws);
        gc::handle_group_action(ws, GroupChatAction::OpenRoom(ROOM_KEY.into()), w, cx);
        if let Some(inp) = ws.group_chats.room_input() {
            let fh = inp.focus_handle(cx);
            w.focus(&fh, cx);
        }
        cx.notify();
    });
    let _ = rig.vcx.refresh();
    rig.vcx.run_until_parked();
    assert_eq!(
        rig.focus_name(),
        "room",
        "closing notifications into a room must not drop the newly-revealed room input"
    );
    rig.close();

    // 3. Active room with `held_draft` and mounted dictation strip: opening/closing a menu
    //    restores focus to `room_input()` with caret and held words intact.
    let mut rig = FrRig::open(cx, false);
    rig.with(|ws, w, cx| {
        ws.composer_input.update(cx, |i, cx| i.set_text("keep", cx));
        ws.workspace.composer.text = "keep".into();
        ws.options.fixture_mode = true;
        crate::voice_ctrl::preview_room_dictation(ws, "speaking", vec![4, 8], false, 2, w, cx);
        let room = ws.group_chats.active_room.as_mut().expect("active room");
        room.held_draft = Some(Default::default());
        room.held_draft.as_mut().unwrap().text = "held words".into();
        if let Some(inp) = ws.group_chats.room_input() {
            inp.update(cx, |i, cx| {
                i.set_text("hiya", cx);
                i.set_cursor_offset(2, cx);
            });
            let fh = inp.focus_handle(cx);
            w.focus(&fh, cx);
        }
        cx.notify();
    });
    let _ = rig.vcx.refresh();
    assert!(rig.vcx.debug_bounds("group-room-held-draft").is_some());
    assert!(rig.vcx.debug_bounds("group-room-dictation-strip").is_some());
    assert!(matrix::open_surface(
        &mut rig,
        "shell.command_palette",
        Origin::Room
    ));
    assert!(matrix::close_surface(
        &mut rig,
        "shell.command_palette",
        "escape"
    ));
    let (ok, detail) = rig.check_typing_at_origin(Origin::Room);
    assert!(
        ok,
        "room focus lost after menu with held_draft + dictation strip: {detail}"
    );
    let held = rig.with(|ws, _, _| {
        ws.group_chats
            .active_room
            .as_ref()
            .and_then(|r| r.held_draft.as_ref())
            .map(|h| h.text.clone())
    });
    assert_eq!(held.as_deref(), Some("held words"));
    rig.close();

    // 4. Closing a dialog over a waiting approval then pressing Enter answers exactly once.
    let mut rig = FrRig::open(cx, true);
    rig.set_origin(Origin::Chat);
    assert!(matrix::open_surface(&mut rig, "rename_modal", Origin::Chat));
    rig.drain();
    assert!(matrix::close_surface(&mut rig, "rename_modal", "escape"));
    assert!(
        rig.approval_replied().is_none(),
        "closing rename must not answer approval"
    );
    rig.key("enter");
    assert!(
        rig.approval_replied().is_some(),
        "Enter after dialog must answer approval"
    );
    assert!(
        rig.approval_replied().is_none(),
        "Enter must answer approval at most once"
    );
    rig.close();
}

#[gpui::test]
fn focus_return_find_clear_and_suppress_latches_held_key(cx: &mut TestAppContext) {
    use gpui::{KeyDownEvent, KeyUpEvent, Keystroke, Modifiers, PlatformInput};

    let send_key = |rig: &mut FrRig, key: &str, ch: Option<&str>, held: Option<bool>| {
        let keystroke = Keystroke {
            modifiers: Modifiers::none(),
            key: key.to_owned(),
            key_char: ch.map(str::to_owned),
        };
        let input = match held {
            Some(is_held) => PlatformInput::KeyDown(KeyDownEvent {
                keystroke,
                is_held,
                prefer_character_input: true,
            }),
            None => PlatformInput::KeyUp(KeyUpEvent { keystroke }),
        };
        let res = rig.vcx.update(|w, cx| w.dispatch_event(input, cx));
        rig.vcx.run_until_parked();
        res
    };

    // 1. Find-bar clear button clears query, keeps focus in `find.input`, allows same-field
    //    Space repeats before/after clear, and returns to `find.input` after a menu closes.
    let mut rig = FrRig::open(cx, false);
    rig.set_origin(Origin::Composer);
    rig.with(|ws, w, cx| {
        ws.workspace.transcript.find.open = true;
        ws.find.input.update(cx, |i, cx| i.set_text("hello", cx));
        ws.workspace.transcript.find.query = "hello".into();
        let fh = ws.find.input.focus_handle(cx);
        w.focus(&fh, cx);
        cx.notify();
    });
    let _ = rig.vcx.refresh();
    let clear = rig
        .vcx
        .debug_bounds("transcript-find-clear")
        .expect("find clear button");
    rig.click_at(clear.center());
    let _ = rig.vcx.refresh();
    assert_eq!(rig.focus_name(), "find");
    assert_eq!(
        rig.with(|ws, _, cx| ws.find.input.read(cx).text().to_owned()),
        ""
    );
    let _ = send_key(&mut rig, "space", Some(" "), Some(false));
    let rep = send_key(&mut rig, "space", Some(" "), Some(true));
    let _ = send_key(&mut rig, "space", Some(" "), None);
    assert!(
        rep.propagate && !rep.default_prevented,
        "same-field Space hold must still repeat after clicking find clear"
    );
    assert!(matrix::open_surface(
        &mut rig,
        "shell.command_palette",
        Origin::Composer
    ));
    assert!(matrix::close_surface(
        &mut rig,
        "shell.command_palette",
        "escape"
    ));
    assert_eq!(rig.focus_name(), "find");

    // 2. `suppress_closing_restore` latches suppression on held keys so a chat switch sharing
    //    `ws.composer_input` drops repeats until KeyUp.
    rig.set_origin(Origin::Composer);
    let _ = send_key(&mut rig, "space", Some(" "), Some(false));
    rig.with(|ws, _, _| crate::focus_return::suppress_closing_restore(ws));
    let blocked1 = send_key(&mut rig, "space", Some(" "), Some(true));
    let blocked2 = send_key(&mut rig, "space", Some(" "), Some(true));
    assert!(
        !blocked1.propagate && blocked1.default_prevented && !blocked2.propagate,
        "suppress_closing_restore must latch held-key suppression across same-handle chat switch"
    );
    let _ = send_key(&mut rig, "space", Some(" "), None);
    let fresh = send_key(&mut rig, "space", Some(" "), Some(false));
    assert!(fresh.propagate && !fresh.default_prevented);
    rig.close();
}
