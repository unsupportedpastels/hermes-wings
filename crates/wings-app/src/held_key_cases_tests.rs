//! Mounted held-key repeat scenarios for `Enter`, `Escape`, and `Space`.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use gpui::{
    Focusable, KeyDownEvent, Keystroke, Modifiers, PlatformInput, TestAppContext, point, px,
};
use wings_composer::ComposerInputEvent;
use wings_composer::model::ComposerMenu;
use wings_transcript::approval_state::ApprovalUiAction;
use wings_transcript::model::{AttachmentImage, AttachmentImageFormat, TranscriptAction};
use wings_ui::field_menu::{self, FieldMenuState};

use super::{BoxKind, HkRig, PNG_1X1};
use crate::workspace_actions::session_actions::image_lightbox;

/// Without a gateway. Windows needs two seconds to find out that nobody answers at an address, and
/// a request that outlives its test ends the whole test program.
fn open_folder_picker(rig: &mut HkRig) {
    rig.with(|ws, w, cx| {
        ws.secondary.upstream().set_connection(None);
        crate::folder_picker::open(ws, None, w, cx);
    });
}

#[gpui::test]
fn held_enter_across_dialog_close_does_not_submit_drafts(cx: &mut TestAppContext) {
    let mut leaks = Vec::new();
    for dialog in ["rename", "delete", "folder_picker", "free_tier", "palette"] {
        for kind in [
            BoxKind::Composer,
            BoxKind::Room,
            BoxKind::Edit,
            BoxKind::Clarify,
        ] {
            if dialog == "delete" && kind != BoxKind::Composer && kind != BoxKind::Clarify {
                // `delete` uses Fixture mode (non-live) where `confirm_delete_session` closes synchronously.
                continue;
            }
            if dialog == "folder_picker" && kind == BoxKind::Clarify {
                // Clarify card is mounted on Fixture-free message list; still verify.
            }
            let fixture = dialog == "delete" || kind == BoxKind::Clarify;
            if dialog == "folder_picker" && fixture {
                // Remote folder picker requires `is_live_mode()`; tested on non-fixture boxes.
                continue;
            }
            for park_each in [true, false] {
                let mut rig = HkRig::open(cx, fixture, false, false, false);
                let draft = "unfinished draft";
                rig.setup_box(kind, draft);
                match dialog {
                    "rename" => rig.with(|ws, w, cx| ws.begin_rename_session("s1", w, cx)),
                    "delete" => rig.with(|ws, w, cx| ws.begin_delete_session("s1", w, cx)),
                    "folder_picker" => {
                        open_folder_picker(&mut rig);
                        // List -> New -> Cancel
                        rig.key_down("tab", None, false);
                        rig.key_up("tab", None);
                        rig.key_down("tab", None, false);
                        rig.key_up("tab", None);
                    }
                    "free_tier" => rig.open_free_tier(),
                    "palette" => {
                        rig.with(|ws, w, cx| {
                            ws.toggle_command_palette(w, cx);
                            if let Some(inp) = ws.palette.input() {
                                inp.update(cx, |i, cx| {
                                    i.set_text("toggle overview", cx);
                                    cx.emit(ComposerInputEvent::Changed("toggle overview".into()));
                                });
                            }
                            cx.notify();
                        });
                    }
                    _ => unreachable!(),
                }
                rig.submits.store(0, Ordering::SeqCst);
                rig.drain();

                if dialog == "free_tier" {
                    if matches!(kind, BoxKind::Edit | BoxKind::Clarify) {
                        // Pre-existing base gap: `menu_gate::is_message_box_focused` only covers
                        // `composer_input` and `room_input`, so `free_tier_check` does not move
                        // focus off `prompts.input`/`clarify_input` when opening. Park focus on
                        // `ws.focus` (as if the user interacted with the modal) while remembering
                        // `edit` as opener so we test held-key repeat across close specifically.
                        rig.with(|ws, w, cx| ws.restore_root_focus(Some(w), cx));
                    }
                    // User holds Enter while free-tier finishes asynchronously.
                    rig.key_down("enter", Some("\r"), false);
                    rig.with(|ws, _, cx| crate::free_tier_check::finish_for_test(ws, "done", cx));
                    for _ in 0..3 {
                        rig.key_down("enter", Some("\r"), true);
                    }
                    rig.key_up("enter", Some("\r"));
                } else {
                    rig.hold_sequence("enter", Some("\r"), 3, park_each);
                }

                let subs = rig.submits.load(Ordering::SeqCst);
                let txt = rig.box_text(kind);
                let rpcs = rig.sent_rpcs();
                let sends: Vec<_> = rpcs
                    .iter()
                    .filter(|m| m.contains("send") || m.contains("prompt") || m.contains("clarify"))
                    .collect();
                let label = format!("enter/{dialog}/{}/park={park_each}", kind.label());
                let draft_ok = if kind == BoxKind::Clarify {
                    // `clarify_input_glue` persists the draft in `clarify_drafts` when blurred.
                    txt == draft
                        || rig.with(|ws, _, _| {
                            ws.workspace
                                .transcript
                                .clarify_drafts
                                .get(&("c1".into(), "q1".into()))
                                .map(String::as_str)
                                == Some(draft)
                        })
                } else {
                    txt == draft
                };
                if subs != 0 || !sends.is_empty() || !draft_ok {
                    println!("HK_LEAK {label} subs={subs} sends={sends:?} txt={txt:?}");
                    leaks.push(format!("{label}: subs={subs} sends={sends:?} txt={txt:?}"));
                } else {
                    println!("HK_OK {label}");
                }

                // Fresh non-held Enter afterwards must submit exactly once whenever focus
                // returned to that editable box (`palette` `RunCommand` suppresses return;
                // `clarify_input_glue` intentionally clears `clarify_slot.target` on blur).
                let is_box_focused = rig.with(|ws, w, cx| match kind {
                    BoxKind::Composer => ws.composer_input.focus_handle(cx).is_focused(w),
                    BoxKind::Room => ws
                        .group_chats
                        .room_input()
                        .is_some_and(|i| i.focus_handle(cx).is_focused(w)),
                    BoxKind::Edit => ws.prompts.input.focus_handle(cx).is_focused(w),
                    BoxKind::Clarify => ws.clarify_input.focus_handle(cx).is_focused(w),
                });
                let expect_return = dialog != "palette" && kind != BoxKind::Clarify;
                if expect_return && !is_box_focused && subs == 0 {
                    leaks.push(format!(
                        "{label}: focus did not return to box before fresh Enter"
                    ));
                }
                if is_box_focused && subs == 0 && draft_ok {
                    rig.key_down("enter", Some("\r"), false);
                    rig.key_up("enter", Some("\r"));
                    let after = rig.submits.load(Ordering::SeqCst);
                    if after != 1 {
                        leaks.push(format!(
                            "{label}: fresh Enter after release gave subs={after} (want 1)"
                        ));
                    }
                }
                rig.close();
            }
        }
    }
    assert!(
        leaks.is_empty(),
        "held Enter leaks ({}):\n{}",
        leaks.len(),
        leaks.join("\n")
    );
}

#[gpui::test]
fn held_escape_and_space_and_same_surface_repeat(cx: &mut TestAppContext) {
    let mut leaks = Vec::new();

    // 1. Escape must NOT stop a running 1:1 turn after closing rename_modal.
    {
        let mut rig = HkRig::open(cx, false, false, true, false);
        rig.with(|ws, w, cx| ws.restore_root_focus(Some(w), cx));
        rig.with(|ws, w, cx| ws.begin_rename_session("s1", w, cx));
        rig.drain();
        rig.hold_sequence("escape", None, 3, true);
        let rpcs = rig.sent_rpcs();
        let stopped = rpcs
            .iter()
            .any(|m| m.contains("cancel") || m.contains("abort") || m.contains("stop"));
        if stopped {
            leaks.push(format!("esc/busy_1to1: stopped turn rpcs={rpcs:?}"));
        }
        rig.close();
    }

    // 2. Escape must NOT stop a running room turn after closing rename_modal.
    {
        let mut rig = HkRig::open(cx, false, false, false, false);
        rig.setup_box(BoxKind::Room, "");
        rig.with(|ws, w, cx| {
            if let Some(d) = ws
                .group_chats
                .active_room
                .as_mut()
                .and_then(|r| r.state_meta.driver_status.as_mut())
            {
                d.working = true;
            }
            ws.restore_root_focus(Some(w), cx);
            ws.begin_rename_session("s1", w, cx);
        });
        rig.drain();
        rig.hold_sequence("escape", None, 3, true);
        let rpcs = rig.sent_rpcs();
        let stopped = rpcs
            .iter()
            .any(|m| m.contains("stop") || m.contains("cancel") || m.contains("interrupt"));
        if stopped {
            leaks.push(format!("esc/busy_room: stopped room rpcs={rpcs:?}"));
        }
        rig.close();
    }

    // 3. Escape must NOT close a further layer (field_menu over rename_modal).
    {
        let mut rig = HkRig::open(cx, false, false, false, false);
        rig.setup_box(BoxKind::Composer, "keep");
        rig.with(|ws, w, cx| ws.begin_rename_session("s1", w, cx));
        rig.with(|ws, w, cx| {
            let fh = ws.rename_input.focus_handle(cx);
            field_menu::open(
                FieldMenuState {
                    position: point(px(300.0), px(300.0)),
                    has_selection: false,
                    has_text: true,
                    masked: false,
                },
                fh,
                |_| true,
                |_, _, _| {},
                w,
                cx,
            );
            cx.notify();
        });
        rig.hold_sequence("escape", None, 3, true);
        let fm = rig.with(|_, w, cx| field_menu::is_open(w, cx));
        let ren = rig.with(|ws, _, _| ws.rename.is_some());
        if fm || !ren {
            leaks.push(format!(
                "esc/field_menu_over_rename: field_menu={fm} rename={ren}"
            ));
        }
        rig.close();
    }

    // 4. Escape must NOT close composer Effort menu under approval_ui.confirm.
    {
        let mut rig = HkRig::open(cx, false, false, false, true);
        rig.setup_box(BoxKind::Composer, "keep");
        let cid = rig.with(|ws, _, _| {
            ws.workspace
                .transcript
                .messages
                .iter()
                .find_map(|m| m.approval.as_ref().map(|a| a.id.clone()))
                .unwrap()
        });
        rig.with(|ws, w, cx| {
            ws.workspace.composer.open_menu = ComposerMenu::Effort;
            ws.handle_transcript_action_in(
                TranscriptAction::ApprovalUi(ApprovalUiAction::AskAlways(cid)),
                w,
                cx,
            );
            cx.notify();
        });
        rig.hold_sequence("escape", None, 3, true);
        let (conf, menu) = rig.with(|ws, _, _| {
            (
                ws.workspace.transcript.approval_ui.confirm.is_some(),
                ws.workspace.composer.open_menu,
            )
        });
        if conf || menu != ComposerMenu::Effort {
            leaks.push(format!(
                "esc/confirm_over_effort: conf={conf} menu={menu:?}"
            ));
        }
        rig.close();
    }

    // 5. Escape must NOT close image_lightbox under image_lightbox.menu.
    {
        let mut rig = HkRig::open(cx, false, false, false, false);
        rig.setup_box(BoxKind::Composer, "keep");
        rig.with(|ws, w, cx| {
            ws.workspace.transcript.attachment_images.insert(
                "img-1".into(),
                AttachmentImage {
                    format: AttachmentImageFormat::Png,
                    bytes: Arc::from(PNG_1X1),
                },
            );
            assert!(image_lightbox::try_open(ws, "img-1", Some(w), cx));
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
        rig.hold_sequence("escape", None, 3, true);
        let (menu, lb) = rig.with(|ws, _, _| {
            (
                ws.image_lightbox.menu.is_some(),
                ws.image_lightbox.is_open(),
            )
        });
        if menu || !lb {
            leaks.push(format!("esc/menu_over_lightbox: menu={menu} lb={lb}"));
        }
        rig.close();
    }

    // 6. Escape must NOT close find bar under rename_modal.
    {
        let mut rig = HkRig::open(cx, false, false, false, false);
        rig.with(|ws, w, cx| {
            ws.workspace.transcript.find.open = true;
            ws.restore_root_focus(Some(w), cx);
            ws.begin_rename_session("s1", w, cx);
        });
        rig.hold_sequence("escape", None, 3, true);
        let (ren, find_open) =
            rig.with(|ws, _, _| (ws.rename.is_some(), ws.workspace.transcript.find.open));
        if ren || !find_open {
            leaks.push(format!(
                "esc/rename_over_find: rename={ren} find={find_open}"
            ));
        }
        rig.close();
    }

    // 7. Escape must NOT cancel active dictation after closing an overlay (rename / palette / menu).
    for overlay in ["rename", "palette", "effort_menu"] {
        let mut rig = HkRig::open(cx, false, true, false, false);
        rig.with(|ws, w, cx| {
            ws.restore_root_focus(Some(w), cx);
            crate::keymap_run::run_menu(ws, "composer.dictate", w, cx);
        });
        let rec_before = rig.with(|ws, _, _| ws.voice.is_recording());
        let io_open = rig.voice_io.as_ref().unwrap().open_count();
        assert!(
            rec_before && io_open == 1,
            "dictation did not start ({overlay})"
        );
        match overlay {
            "rename" => rig.with(|ws, w, cx| ws.begin_rename_session("s1", w, cx)),
            "palette" => rig.with(|ws, w, cx| ws.toggle_command_palette(w, cx)),
            "effort_menu" => rig.with(|ws, _, cx| {
                ws.workspace.composer.open_menu = ComposerMenu::Effort;
                cx.notify();
            }),
            _ => unreachable!(),
        }
        rig.hold_sequence("escape", None, 3, true);
        let rec_after = rig.with(|ws, _, _| ws.voice.is_recording());
        if !rec_after {
            leaks.push(format!(
                "esc/dictation/{overlay}: canceled dictation on repeat"
            ));
        } else {
            // Fresh Escape after release cancels dictation cleanly.
            rig.key_down("escape", None, false);
            rig.key_up("escape", None);
            let rec_done = rig.with(|ws, _, _| ws.voice.is_recording());
            if rec_done {
                leaks.push(format!(
                    "esc/dictation/{overlay}: fresh Escape failed to cancel dictation"
                ));
            }
        }
        rig.close();
    }

    // 8. Space held on a Cancel button closing a dialog must NOT insert spaces into composer draft.
    for dlg in ["approval_confirm", "close_tab", "folder_picker"] {
        let mut rig = HkRig::open(cx, false, false, false, dlg == "approval_confirm");
        rig.setup_box(BoxKind::Composer, "abcd");
        rig.with(|ws, _, cx| {
            ws.composer_input
                .update(cx, |i, cx| i.set_cursor_offset(2, cx))
        });
        match dlg {
            "approval_confirm" => {
                let cid = rig.with(|ws, _, _| {
                    ws.workspace
                        .transcript
                        .messages
                        .iter()
                        .find_map(|m| m.approval.as_ref().map(|a| a.id.clone()))
                        .unwrap()
                });
                rig.with(|ws, w, cx| {
                    ws.handle_transcript_action_in(
                        TranscriptAction::ApprovalUi(ApprovalUiAction::AskAlways(cid)),
                        w,
                        cx,
                    );
                });
            }
            "close_tab" => {
                rig.with(|ws, w, cx| {
                    crate::secret_prompt_modal::close_tab::ask(
                        ws,
                        vec![("s1".into(), "One".into())],
                        w,
                        cx,
                    );
                });
            }
            "folder_picker" => {
                open_folder_picker(&mut rig);
                rig.key_down("tab", None, false);
                rig.key_up("tab", None);
                rig.key_down("tab", None, false);
                rig.key_up("tab", None);
            }
            _ => unreachable!(),
        }
        rig.key_down("space", Some(" "), false);
        let still_open = rig.with(|ws, w, cx| crate::menu_gate::any_blocking_surface(ws, w, cx));
        if still_open {
            leaks.push(format!("space/{dlg}: first Space did not close dialog"));
        }
        for _ in 0..3 {
            let ev = KeyDownEvent {
                keystroke: Keystroke {
                    modifiers: Modifiers::none(),
                    key: "space".into(),
                    key_char: Some(" ".into()),
                },
                is_held: true,
                prefer_character_input: true,
            };
            let res = rig
                .vcx
                .update(|w, cx| w.dispatch_event(PlatformInput::KeyDown(ev), cx));
            rig.vcx.run_until_parked();
            if res.propagate {
                leaks.push(format!("space/{dlg}: repeated Space was NOT intercepted"));
            }
        }
        rig.key_up("space", Some(" "));
        let focused = rig.with(|ws, w, cx| ws.composer_input.focus_handle(cx).is_focused(w));
        let txt = rig.box_text(BoxKind::Composer);
        if !focused || txt != "abcd" {
            leaks.push(format!("space/{dlg}: focused={focused} txt={txt:?}"));
        }
        rig.close();
    }

    // 9. Same-surface repeat parity (Desktop pin `composer/index.tsx:1393`):
    //    Enter held starting inside the composer MUST still emit Submit on repeat.
    {
        let mut rig = HkRig::open(cx, false, false, false, false);
        rig.setup_box(BoxKind::Composer, "first");
        rig.key_down("enter", Some("\r"), false);
        rig.with(|ws, _, cx| {
            ws.composer_input
                .update(cx, |i, cx| i.set_text("second", cx));
            ws.workspace.composer.text = "second".into();
        });
        rig.key_down("enter", Some("\r"), true);
        rig.key_up("enter", Some("\r"));
        let subs = rig.submits.load(Ordering::SeqCst);
        if subs != 2 {
            leaks.push(format!(
                "same_surface/enter_repeat: subs={subs} (want 2, Desktop pin parity)"
            ));
        }
        rig.close();
    }

    // 10. Dropped KeyUpEvent: fresh non-held Enter without prior KeyUp must still submit once.
    {
        let mut rig = HkRig::open(cx, false, false, false, false);
        rig.setup_box(BoxKind::Composer, "draft");
        rig.with(|ws, w, cx| ws.begin_rename_session("s1", w, cx));
        rig.key_down("enter", Some("\r"), false);
        rig.key_down("enter", Some("\r"), true);
        // No key_up! Send fresh is_held: false directly.
        rig.key_down("enter", Some("\r"), false);
        rig.key_up("enter", Some("\r"));
        let subs = rig.submits.load(Ordering::SeqCst);
        if subs != 1 {
            leaks.push(format!("dropped_keyup/enter: subs={subs} (want 1)"));
        }
        rig.close();
    }

    // 11. Same-surface held Space inside composer (no overlay) stays un-suppressed.
    {
        let mut rig = HkRig::open(cx, false, false, false, false);
        rig.setup_box(BoxKind::Composer, "ab");
        rig.key_down("space", Some(" "), false);
        let ev = KeyDownEvent {
            keystroke: Keystroke {
                modifiers: Modifiers::none(),
                key: "space".into(),
                key_char: Some(" ".into()),
            },
            is_held: true,
            prefer_character_input: true,
        };
        let res = rig
            .vcx
            .update(|w, cx| w.dispatch_event(PlatformInput::KeyDown(ev), cx));
        rig.vcx.run_until_parked();
        rig.key_up("space", Some(" "));
        if !res.propagate {
            leaks
                .push("same_surface/space_repeat: repeat Space was unexpectedly suppressed".into());
        }
        rig.close();
    }

    assert!(
        leaks.is_empty(),
        "held Escape/Space/parity leaks ({}):\n{}",
        leaks.len(),
        leaks.join("\n")
    );
}
