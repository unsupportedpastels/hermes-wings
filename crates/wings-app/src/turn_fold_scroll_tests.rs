//! Unchanged-revision focus retirement when a virtualized transcript button
//! scrolls out of the rendered window (shared helpers plus scroll matrix).

use gpui::{
    FocusHandle, Focusable, KeyDownEvent, Keystroke, Modifiers, Pixels, PlatformInput, Point,
    ScrollDelta, ScrollEvent, ScrollSource, Size, TouchPhase, VisualTestContext, WindowHandle,
    point, px, size,
};
use tokio::sync::mpsc::UnboundedReceiver;
use wings_protocol::api::Command;
use wings_protocol::core::{Client, Phase};
use wings_transcript::model::{MessageRole, ToolCallItem, TranscriptMessage};
use wings_transcript::windowing::BLOCK_THRESHOLD;
use wings_ui::work;

pub(super) use super::super::{WingsWorkspace, draw, msg, send};
pub(super) use super::tab_to_work;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::{ProtocolClientGlobal, register_globals};
use crate::workspace::ConnectionMode;
use crate::{RuntimeOptions, install_test_guards};

pub(super) const WORK_ID_TOP: &str = "turn-work-summary-1-note0";
pub(super) const WORK_ID_MID: &str = "turn-work-summary-10-notemid";
pub(super) const DRAFT: &str = "keep 🦋";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Target {
    Worked,
    Copy,
}

pub(super) fn work_note(id: &str, text: &str) -> TranscriptMessage {
    let mut note = msg(id, MessageRole::Assistant, text);
    note.tool_calls.push(ToolCallItem {
        id: format!("call-{id}"),
        name: "read_file".into(),
        ..Default::default()
    });
    note
}

pub(super) fn long_messages(pairs: usize, mid_work: bool) -> Vec<TranscriptMessage> {
    let mut out = vec![
        msg("u0", MessageRole::User, "Top question"),
        work_note("note0", "Top interim note"),
        msg("ans0", MessageRole::Assistant, "Top answer"),
    ];
    for i in 1..=pairs {
        out.push(msg(
            &format!("u{i}"),
            MessageRole::User,
            &format!("Filler prompt {i} line1\nline2\nline3\nline4"),
        ));
        if mid_work && i == 4 {
            out.push(work_note("notemid", "Mid interim note"));
        }
        out.push(msg(
            &format!("a{i}"),
            MessageRole::Assistant,
            &format!("Filler reply {i} alpha beta gamma\nline2\nline3\nline4"),
        ));
    }
    out.push(msg(
        "u_end",
        MessageRole::User,
        "Bottom unique-needle café prompt",
    ));
    out.push(msg(
        "a_end",
        MessageRole::Assistant,
        "Bottom unique-needle reply",
    ));
    assert!(out.len() >= BLOCK_THRESHOLD);
    out
}

pub(super) fn open_sized(
    cx: &mut gpui::TestAppContext,
    messages: Vec<TranscriptMessage>,
    has_older: bool,
    connected: bool,
    win_size: Size<Pixels>,
) -> (
    WindowHandle<WingsWorkspace>,
    VisualTestContext,
    Option<UnboundedReceiver<Command>>,
) {
    install_test_guards();
    let rx = cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        crate::bootstrap::install_app_menus(cx);
        if connected {
            let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
            let mut client = Client::new(tx);
            client.phase = Phase::Online;
            let tab = &mut client.tabs[0];
            tab.chat.id = "s1".into();
            tab.chat.stored = "s1".into();
            cx.set_global(ProtocolClientGlobal(client));
            Some(rx)
        } else {
            None
        }
    });
    let mode = if connected {
        ConnectionMode::Connected
    } else {
        ConnectionMode::Fixture
    };
    let win = cx.open_window(win_size, |_, cx| {
        let mut loaded = LoadedWorkspace::empty(Some("fixture".into()));
        loaded.create_new_chat(None);
        loaded.transcript.messages = messages.into();
        loaded.transcript.has_older = has_older;
        WingsWorkspace::from_loaded(loaded, mode, RuntimeOptions::default(), cx)
    });
    let mut v = VisualTestContext::from_window(win.into(), cx);
    win.update(&mut v, |ws, w, cx| {
        w.activate_window();
        w.focus(&ws.focus.clone(), cx);
    })
    .unwrap();
    draw(&mut v);
    (win, v, rx)
}

pub(super) fn seed_draft_and_top(win: WindowHandle<WingsWorkspace>, v: &mut VisualTestContext) {
    win.update(v, |ws, w, cx| ws.focus_composer(w, cx)).unwrap();
    v.simulate_input(DRAFT);
    win.update(v, |ws, w, cx| {
        let max_y = wings_ui::scale::design(ws.transcript_scroll.max_offset().y).max(10_000.0);
        ws.transcript_scroll.set_offset(point(px(0.0), px(0.0)));
        ws.transcript_follow.unpin_for_page_up(0.0, max_y, false);
        w.focus(&ws.focus, cx);
        cx.notify();
    })
    .unwrap();
    draw(v);
    draw(v);
}

fn focused_a11y(v: &mut VisualTestContext) -> Option<(String, String)> {
    let json = v.update(|w, _| w.debug_a11y_tree_json())?;
    let tree: serde_json::Value = serde_json::from_str(&json).ok()?;
    let node = &tree["nodes"][tree["gpui_focus"].as_str()?];
    Some((
        node["element_id"].as_str().unwrap_or_default().to_owned(),
        node["aria"]["label"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
    ))
}

fn focus_copy(v: &mut VisualTestContext, msg_hint: &str, sticky: bool) -> FocusHandle {
    v.simulate_accessibility_activation();
    let mut seen = Vec::new();
    for _ in 0..90 {
        let ks = Keystroke::parse("tab").unwrap();
        v.simulate_event(KeyDownEvent {
            keystroke: ks.clone(),
            is_held: false,
            prefer_character_input: false,
        });
        v.simulate_event(gpui::KeyUpEvent { keystroke: ks });
        v.run_until_parked();
        if let Some((id, label)) = focused_a11y(v) {
            seen.push((id.clone(), label.clone()));
            if label == "Copy" && id.contains("sticky") == sticky && id.contains(msg_hint) {
                return v.update(|w, cx| w.focused(cx).expect("focused copy"));
            }
        }
    }
    panic!("Copy button matching {msg_hint} not reached via Tab; seen={seen:?}");
}

pub(super) fn focus_target(
    v: &mut VisualTestContext,
    target: Target,
    work_id: &'static str,
    copy_hint: &str,
) -> FocusHandle {
    match target {
        Target::Worked => tab_to_work(v, work_id, false),
        Target::Copy => focus_copy(v, copy_hint, false),
    }
}

pub(super) fn wheel_step(v: &mut VisualTestContext, at: Point<Pixels>, delta: ScrollDelta) {
    v.simulate_event(ScrollEvent {
        position: at,
        delta,
        modifiers: Modifiers::default(),
        touch_phase: TouchPhase::Moved,
        source: ScrollSource::Pointer,
    });
    v.run_until_parked();
}

pub(super) fn assert_next_find_works(
    win: WindowHandle<WingsWorkspace>,
    v: &mut VisualTestContext,
    query: &str,
    label: &str,
) {
    send(win, v, "secondary-f");
    v.simulate_input(query);
    draw(v);
    win.update(v, |ws, w, cx| {
        let tr = &ws.workspace.transcript;
        assert_eq!(ws.composer_input.read(cx).text(), DRAFT, "{label}: draft");
        assert!(tr.find.open, "{label}: find did not open");
        assert_eq!(tr.find.query, query, "{label}: query mismatch");
        assert!(!tr.find.matches.is_empty(), "{label}: zero matches");
        assert!(
            ws.find.input.focus_handle(cx).is_focused(w),
            "{label}: find input not focused"
        );
    })
    .unwrap();
    if win
        .read_with(v, |ws, _| ws.workspace.transcript.find.matches.len() > 1)
        .unwrap()
    {
        let before = win
            .read_with(v, |ws, _| {
                ws.workspace.transcript.find.active_match().cloned()
            })
            .unwrap();
        send(win, v, "secondary-g");
        let after = win
            .read_with(v, |ws, _| {
                ws.workspace.transcript.find.active_match().cloned()
            })
            .unwrap();
        assert_ne!(before, after, "{label}: secondary-g did not step");
    }
}

pub(super) fn assert_idle_quiet(v: &mut VisualTestContext, label: &str) {
    v.run_until_parked();
    let before = work::so_far();
    v.run_until_parked();
    v.run_until_parked();
    let after = work::so_far();
    assert_eq!(
        after.window_builds, before.window_builds,
        "{label}: redraw loop (window_builds)"
    );
    assert_eq!(
        after.chat_builds, before.chat_builds,
        "{label}: redraw loop (chat_builds)"
    );
    assert_eq!(
        after.sidebar_builds, before.sidebar_builds,
        "{label}: redraw loop (sidebar_builds)"
    );
    assert_eq!(
        after.rows_projected, before.rows_projected,
        "{label}: idle projection"
    );
}

#[gpui::test]
fn replacing_a_pinned_prompt_retires_its_copy_button_even_without_windowing(
    cx: &mut gpui::TestAppContext,
) {
    let mut messages = Vec::new();
    let body = "Tall assistant line alpha beta gamma delta\n".repeat(18);
    for i in 0..4 {
        messages.push(msg(
            &format!("u{i}"),
            MessageRole::User,
            &format!("Prompt {i}"),
        ));
        messages.push(msg(&format!("a{i}"), MessageRole::Assistant, &body));
    }
    assert!(messages.len() < BLOCK_THRESHOLD);
    let (win, mut v, _) = open_sized(cx, messages, false, false, size(px(1200.), px(420.)));
    seed_draft_and_top(win, &mut v);
    let center = win
        .read_with(&v, |ws, _| ws.transcript_scroll.bounds().center())
        .unwrap();
    wheel_step(
        &mut v,
        center,
        ScrollDelta::Pixels(point(px(0.), px(-120.))),
    );
    draw(&mut v);
    let copy = focus_copy(&mut v, "u0", true);
    send(win, &mut v, "secondary-f");
    send(win, &mut v, "escape");
    draw(&mut v);
    assert!(v.update(|w, _| copy.is_rendered(w) && copy.is_focused(w)));
    win.update(&mut v, |ws, _, cx| {
        ws.transcript_scroll
            .set_offset(point(px(0.), -ws.transcript_scroll.max_offset().y));
        cx.notify();
    })
    .unwrap();
    draw(&mut v);
    assert!(!v.update(|w, _| copy.is_rendered(w)));
    assert_next_find_works(win, &mut v, "Prompt 3", "replaced sticky prompt");
    assert!(!v.update(|w, _| copy.is_focused(w)));
}

#[gpui::test]
fn repeated_bottom_jump_retires_the_disclosure_after_wheeling_back(cx: &mut gpui::TestAppContext) {
    use wings_transcript::model::TranscriptAction;
    let (win, mut v, _) = open_sized(
        cx,
        long_messages(25, false),
        false,
        false,
        size(px(1200.), px(720.)),
    );
    seed_draft_and_top(win, &mut v);
    let jump = |v: &mut VisualTestContext| {
        win.update(v, |ws, w, cx| {
            ws.handle_transcript_action_in(TranscriptAction::ScrollToBottom, w, cx)
        })
        .unwrap();
        draw(v);
        draw(v);
    };
    jump(&mut v);
    assert!(v.debug_bounds(WORK_ID_TOP).is_none());
    let center = win
        .read_with(&v, |ws, _| ws.transcript_scroll.bounds().center())
        .unwrap();
    for _ in 0..25 {
        wheel_step(&mut v, center, ScrollDelta::Pixels(point(px(0.), px(600.))));
        if win
            .read_with(&v, |ws, _| ws.transcript_scroll.offset().y >= px(-1.))
            .unwrap()
        {
            break;
        }
    }
    draw(&mut v);
    let owner = tab_to_work(&mut v, WORK_ID_TOP, false).downgrade();
    jump(&mut v);
    assert!(v.debug_bounds(WORK_ID_TOP).is_none());
    assert!(v.update(|w, _| owner.upgrade().is_none_or(|h| !h.is_rendered(w))));
    assert_next_find_works(win, &mut v, "unique-needle", "repeat jump");
}

#[gpui::test]
fn scroll_retires_worked_and_copy_on_unchanged_revision(cx: &mut gpui::TestAppContext) {
    let modes = [
        "after_find_weak",
        "after_find_strong",
        "no_find_weak",
        "after_find_no_refresh",
        "same_update_escape_then_scroll",
        "same_update_scroll_then_escape",
        "same_update_windowless_then_scroll",
        "find_jump_draw_escape",
        "wheel_pixels_no_manual_draw",
        "wheel_lines_no_find",
        "connected_wheel",
        "pending_bottom",
        "fixture_pending_bottom",
    ];
    for target in [Target::Worked, Target::Copy] {
        for mode in modes {
            let connected = matches!(mode, "connected_wheel" | "pending_bottom");
            let (win, mut v, mut rx) = open_sized(
                cx,
                long_messages(25, false),
                false,
                connected,
                size(px(1200.0), px(720.0)),
            );
            seed_draft_and_top(win, &mut v);
            let rev_before = win
                .read_with(&v, |ws, _| ws.workspace.transcript.messages.revision())
                .unwrap();
            let strong = focus_target(&mut v, target, WORK_ID_TOP, "ans0");
            let weak = strong.downgrade();
            let _keep = (mode == "after_find_strong").then_some(strong);
            let no_find = matches!(
                mode,
                "no_find_weak" | "wheel_lines_no_find" | "fixture_pending_bottom"
            );
            if !no_find {
                send(win, &mut v, "secondary-f");
                if mode == "find_jump_draw_escape" {
                    v.simulate_input("unique-needle");
                    draw(&mut v);
                    draw(&mut v);
                    send(win, &mut v, "escape");
                    draw(&mut v);
                } else if mode.starts_with("same_update_") {
                    v.simulate_input("Top answer");
                    draw(&mut v);
                    v.update(|w, cx| {
                        let root = w.root::<WingsWorkspace>().flatten().unwrap();
                        let do_scroll = |cx: &mut gpui::App| {
                            root.update(cx, |ws, cx| {
                                let max_y = ws.transcript_scroll.max_offset().y;
                                ws.transcript_scroll.set_offset(point(px(0.0), -max_y));
                                cx.notify();
                            });
                        };
                        let do_escape = |w: &mut gpui::Window, cx: &mut gpui::App| {
                            w.dispatch_event(
                                PlatformInput::KeyDown(KeyDownEvent {
                                    keystroke: Keystroke::parse("escape").unwrap(),
                                    is_held: false,
                                    prefer_character_input: false,
                                }),
                                cx,
                            );
                        };
                        match mode {
                            "same_update_escape_then_scroll" => {
                                do_escape(w, cx);
                                do_scroll(cx);
                            }
                            "same_update_scroll_then_escape" => {
                                do_scroll(cx);
                                do_escape(w, cx);
                            }
                            "same_update_windowless_then_scroll" => {
                                root.update(cx, |ws, cx| {
                                    assert!(ws.dismiss_transient_overlays(cx));
                                });
                                do_scroll(cx);
                            }
                            _ => unreachable!(),
                        }
                    });
                    draw(&mut v);
                    draw(&mut v);
                } else {
                    v.simulate_input("Top answer");
                    draw(&mut v);
                    send(win, &mut v, "escape");
                    draw(&mut v);
                    assert!(
                        v.update(|w, _| {
                            weak.upgrade()
                                .is_some_and(|h| h.is_focused(w) && h.is_rendered(w))
                        }),
                        "{target:?}/{mode}: Escape must return to mounted button"
                    );
                }
            }
            if let Some(rx) = rx.as_mut() {
                while rx.try_recv().is_ok() {}
            }
            let scroll_center = win
                .read_with(&v, |ws, _| ws.transcript_scroll.bounds().center())
                .unwrap();
            match mode {
                "after_find_no_refresh" => {
                    win.update(&mut v, |ws, _, cx| {
                        let max_y = ws.transcript_scroll.max_offset().y;
                        ws.transcript_scroll.set_offset(point(px(0.0), -max_y));
                        cx.notify();
                    })
                    .unwrap();
                    for _ in 0..3 {
                        v.run_until_parked();
                        v.update(|w, cx| w.draw(cx).clear(cx));
                    }
                    v.run_until_parked();
                }
                "after_find_weak" | "after_find_strong" | "no_find_weak" => {
                    win.update(&mut v, |ws, _, cx| {
                        let max_y = ws.transcript_scroll.max_offset().y;
                        ws.transcript_scroll.set_offset(point(px(0.0), -max_y));
                        cx.notify();
                    })
                    .unwrap();
                    draw(&mut v);
                    draw(&mut v);
                }
                "wheel_pixels_no_manual_draw" | "connected_wheel" => {
                    for _ in 0..20 {
                        wheel_step(
                            &mut v,
                            scroll_center,
                            ScrollDelta::Pixels(point(px(0.0), px(-600.0))),
                        );
                        if v.update(|w, _| weak.upgrade().is_none_or(|h| !h.is_rendered(w))) {
                            break;
                        }
                    }
                    v.run_until_parked();
                }
                "wheel_lines_no_find" => {
                    for _ in 0..30 {
                        wheel_step(&mut v, scroll_center, ScrollDelta::Lines(point(0.0, -18.0)));
                        if v.update(|w, _| weak.upgrade().is_none_or(|h| !h.is_rendered(w))) {
                            break;
                        }
                    }
                    v.run_until_parked();
                }
                "pending_bottom" | "fixture_pending_bottom" => {
                    win.update(&mut v, |ws, _, cx| {
                        let off = wings_ui::scale::design(ws.transcript_scroll.offset().y);
                        let max = wings_ui::scale::design(ws.transcript_scroll.max_offset().y);
                        ws.transcript_follow.pin_to_bottom(off, max);
                        cx.notify();
                    })
                    .unwrap();
                    for _ in 0..4 {
                        v.run_until_parked();
                        if v.update(|w, _| weak.upgrade().is_none_or(|h| !h.is_rendered(w))) {
                            break;
                        }
                    }
                    v.run_until_parked();
                }
                _ => {}
            }
            if let Some(rx) = rx.as_mut() {
                assert!(
                    rx.try_recv().is_err(),
                    "{target:?}/{mode}: unexpected RPC during scroll"
                );
            }
            let label = format!("{target:?}/{mode}");
            let rev_after = win
                .read_with(&v, |ws, _| ws.workspace.transcript.messages.revision())
                .unwrap();
            assert_eq!(rev_before, rev_after, "{label}: revision changed");
            if target == Target::Worked {
                assert!(
                    v.debug_bounds(WORK_ID_TOP).is_none(),
                    "{label}: did not unmount"
                );
            }
            win.update(&mut v, |ws, w, _| {
                assert!(
                    weak.upgrade().is_none_or(|h| !h.is_rendered(w)),
                    "{label}: handle still rendered"
                );
                assert!(
                    weak.upgrade().is_none_or(|h| !h.is_focused(w)),
                    "{label}: stale handle kept focus"
                );
                assert!(
                    ws.focus.is_focused(w) && ws.focus.is_rendered(w),
                    "{label}: root did not take focus"
                );
            })
            .unwrap();
            assert_idle_quiet(&mut v, &label);
            assert_next_find_works(win, &mut v, "unique-needle", &label);
        }
    }
}
