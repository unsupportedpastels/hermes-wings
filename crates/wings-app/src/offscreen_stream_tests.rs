//! Exercise the ready channel and automatic draws, not a direct reducer or forced frame.
use super::*;
use crate::workspace::workspace_scroll::scroll_page_key;
use gpui::{px, size};
use wings_transcript::model::TranscriptAction;

struct Reader {
    win: Win,
    events: mpsc::Sender<Event>,
    wake: Wake,
    _wire: UnboundedReceiver<Command>,
}

impl Reader {
    fn new(cx: &mut TestAppContext) -> Self {
        Self::at_width(cx, 1060.)
    }

    fn at_width(cx: &mut TestAppContext, width: f32) -> Self {
        install_test_guards();
        let (rt, wire, events, wake) = tests::synthetic_runtime();
        let opts = RuntimeOptions {
            single_instance_enabled: false,
            ..Default::default()
        };
        cx.update(|app| {
            register_globals(app, opts.clone(), Some(rt));
            let c = &mut app.global_mut::<Pcg>().0;
            c.phase = Phase::Online;
            let ch = &mut c.tabs[0].chat;
            ch.id = "read".into();
            ch.stored = "read".into();
            for i in 0..48 {
                ch.push("user", format!("Station {i}"));
                ch.push("assistant", "Check the wind direction. ".repeat(1 + i % 3));
            }
            ch.push("user", "Latest observation?".into());
        });
        let win = cx.open_window(size(px(width), px(600.)), |_, cx| {
            WingsWorkspace::from_loaded(
                LoadedWorkspace::empty(None),
                ConnectionMode::Connected,
                opts,
                cx,
            )
        });
        win.update(cx, |ws, w, cx| {
            ws.sync_live_after(w, cx);
            ws.start_live_pump(w, cx);
            w.focus(&ws.focus, cx);
        })
        .unwrap();
        cx.run_until_parked();
        Self {
            win,
            events,
            wake,
            _wire: wire,
        }
    }

    fn send(&self, cx: &mut TestAppContext, batch: impl IntoIterator<Item = Event>) -> [u64; 2] {
        let before = wings_ui::work::so_far();
        for ev in batch {
            self.events.send(ev).unwrap();
        }
        self.wake.signal();
        cx.run_until_parked();
        tick(cx, 50);
        let now = wings_ui::work::so_far();
        [
            now.window_builds - before.window_builds,
            now.chat_builds - before.chat_builds,
        ]
    }

    fn hold(&self, cx: &mut TestAppContext) {
        for _ in 0..4 {
            self.win
                .update(cx, |ws, w, c| scroll_page_key(ws, "pageup", w, c))
                .unwrap();
            cx.run_until_parked();
        }
        for _ in 0..12 {
            tick(cx, 100);
        }
    }
}

#[gpui::test]
fn expanded_code_copy_does_not_jump_to_a_timeline_tick(cx: &mut TestAppContext) {
    let _pin = crate::live_project::reuse::pin_epoch_s(120);
    let r = Reader::at_width(cx, 960.);
    let code = "+ Port 水\n".repeat(10);
    r.send(cx, [event("read", "message.start", json!({}))]);
    r.send(cx, [delta("read", &format!("~~~diff\n{code}\n~~~"))]);
    r.win
        .update(cx, |ws, w, c| {
            let id = &ws.workspace.transcript.messages.last().unwrap().id;
            let action = TranscriptAction::ToggleCodeBlock(format!("{id}:code:0"));
            ws.handle_transcript_action_in(action, w, c);
        })
        .unwrap();
    tick(cx, 100);
    let mut v = gpui::VisualTestContext::from_window(r.win.into(), cx);
    let block = v.debug_bounds("transcript-code-block").unwrap();
    v.simulate_mouse_move(block.center(), None, Default::default());
    v.run_until_parked();
    let copy = v.debug_bounds("transcript-code-copy").unwrap();
    let rail = v.debug_bounds("thread-timeline").unwrap();
    assert!(rail.top() <= copy.center().y && copy.center().y < rail.bottom());
    v.write_to_clipboard(gpui::ClipboardItem::new_string("sentinel".into()));
    v.simulate_mouse_move(copy.center(), None, Default::default());
    v.simulate_click(copy.center(), Default::default());
    v.run_until_parked();
    assert_eq!(v.read_from_clipboard().unwrap().text(), Some(code));
    assert!(copy.right() <= rail.left(), "{copy:?} overlaps {rail:?}");
}

#[gpui::test]
fn offscreen_stream_skips_only_held_continuations(cx: &mut TestAppContext) {
    let _pin = crate::live_project::reuse::pin_epoch_s(120);
    let r = Reader::new(cx);
    r.send(cx, [event("read", "message.start", json!({}))]);
    let mut expected = String::from("Wind:");
    assert_ne!(r.send(cx, [delta("read", &expected)]), [0, 0]);
    r.hold(cx);
    r.win
        .read_with(cx, |ws, _| {
            let t = &ws.workspace.transcript;
            let m = t.messages.last().unwrap();
            assert!(
                t.message_tops.borrow().get(&m.id).unwrap()
                    > f32::from(ws.transcript_scroll.bounds().size.height)
            );
        })
        .unwrap();
    // Enough projections to exhaust an edit log that records each write separately.
    let chunks = [
        " west", " at", " nine", " knots", " ", "a", "t", " ", "n", "o", "o", "n",
    ];
    let held = wings_ui::work::so_far();
    let mut counts = Vec::new();
    for chunk in chunks {
        counts.push(r.send(cx, [delta("read", chunk)]));
        expected.push_str(chunk);
        assert_eq!(text(r.win, cx), expected);
    }
    let before = wings_ui::work::so_far();
    r.win
        .update(cx, |ws, w, c| {
            ws.handle_transcript_action_in(TranscriptAction::ScrollToBottom, w, c)
        })
        .unwrap();
    cx.run_until_parked();
    let revealed = wings_ui::work::so_far();
    assert!(revealed.chat_builds > before.chat_builds);
    r.win
        .read_with(cx, |ws, _| {
            let t = &ws.workspace.transcript;
            assert!(
                t.selection
                    .debug_block_bounds()
                    .iter()
                    .any(|(_, s, _)| s == &expected)
            );
            assert!(ws.transcript_follow.is_following_bottom());
        })
        .unwrap();
    let mut bottom = Vec::new();
    for chunk in [" and", " rising", " now"] {
        bottom.push(r.send(cx, [delta("read", chunk)]));
        expected.push_str(chunk);
        assert_eq!(text(r.win, cx), expected);
    }
    println!("held={counts:?} bottom={bottom:?}");
    assert!(bottom.iter().all(|c| c[0] > 0 && c[1] > 0));
    let held_plans = before.rows_planned - held.rows_planned;
    let reveal_plans = revealed.rows_planned - before.rows_planned;
    println!("held plans={held_plans} reveal plans={reveal_plans}");
    assert_eq!(counts, vec![[0, 0]; chunks.len()]);
    assert_eq!(held_plans, 0);
    // Replan two turns for row facts and just the last for fingerprints.
    assert_eq!(reveal_plans, 6);
}
impl Reader {
    fn reading(cx: &mut TestAppContext) -> Self {
        let r = Self::at_width(cx, 960.);
        r.send(cx, [event("read", "message.start", json!({}))]);
        r.send(cx, [delta("read", "Birds")]);
        r.hold(cx);
        assert_eq!(r.send(cx, [delta("read", " seen")]), [0, 0]);
        r
    }

    fn drawn(&self, cx: &TestAppContext, expected: &str) {
        self.win
            .read_with(cx, |ws, _| {
                let t = &ws.workspace.transcript;
                assert!(
                    t.selection
                        .debug_block_bounds()
                        .iter()
                        .any(|(_, s, _)| s == expected),
                    "{expected}"
                );
            })
            .unwrap();
    }
}

#[gpui::test]
fn resize_and_scroll_use_fresh_text_without_a_wake(cx: &mut TestAppContext) {
    let _pin = crate::live_project::reuse::pin_epoch_s(120);
    let r = Reader::reading(cx);
    r.win
        .update(cx, |ws, w, c| scroll_page_key(ws, "pagedown", w, c))
        .unwrap();
    cx.run_until_parked();
    r.drawn(cx, "Birds seen");
    assert_eq!(r.send(cx, [delta("read", " today")]), [0, 0]);
    cx.simulate_window_resize(r.win.into(), size(px(1000.), px(710.)));
    cx.run_until_parked();
    r.drawn(cx, "Birds seen today");
}

#[gpui::test]
fn selection_copy_and_find_use_the_projected_reply(cx: &mut TestAppContext) {
    use crate::workspace::{find_glue, selection_glue};
    let _pin = crate::live_project::reuse::pin_epoch_s(120);
    let r = Reader::reading(cx);
    for part in [" ", "a", "t", " ", "n", "o", "o", "n"] {
        assert_eq!(r.send(cx, [delta("read", part)]), [0, 0]);
    }
    r.win
        .update(cx, |ws, w, c| {
            assert!(selection_glue::try_select_all_shortcut(ws, w, c));
            assert!(selection_glue::try_copy_shortcut(ws, w, c));
            assert!(
                c.read_from_clipboard()
                    .unwrap()
                    .text()
                    .unwrap()
                    .contains("Birds seen at noon")
            );
        })
        .unwrap();
    cx.run_until_parked();
    assert!(r.send(cx, [delta("read", " now")])[1] > 0);
    r.win
        .update(cx, |ws, w, c| {
            ws.workspace.transcript.selection.clear();
            find_glue::open_or_refocus(ws, w, c);
            find_glue::apply_query(ws, "eagle".into(), false, c);
        })
        .unwrap();
    cx.run_until_parked();
    assert!(r.send(cx, [delta("read", " eagle")])[1] > 0);
    r.win
        .read_with(cx, |ws, _| {
            let t = &ws.workspace.transcript;
            assert!(t.find.open);
            assert_eq!(t.find.active_message_index(), Some(t.messages.len() - 1));
        })
        .unwrap();
}

#[gpui::test]
fn held_turn_still_draws_indicators_and_completion(cx: &mut TestAppContext) {
    let _pin = crate::live_project::reuse::pin_epoch_s(120);
    let r = Reader::reading(cx);
    r.win
        .update(cx, |ws, _, _| {
            ws.workspace.transcript.scrollbar.set_revealed(true);
        })
        .unwrap();
    assert!(r.send(cx, [delta("read", " a")])[1] > 0);
    r.win
        .update(cx, |ws, _, _| {
            ws.workspace.transcript.scrollbar.set_revealed(false);
            ws.workspace.composer.speak_replies = true;
        })
        .unwrap();
    assert!(r.send(cx, [delta("read", " b")])[1] > 0);
    r.win
        .update(cx, |ws, _, _| ws.workspace.composer.speak_replies = false)
        .unwrap();
    assert!(
        r.send(
            cx,
            [
                delta("read", " c"),
                event(
                    "read",
                    "tool.start",
                    json!({"name":"terminal","tool_id":"t"})
                )
            ]
        )[1] > 0
    );
    assert!(
        r.send(
            cx,
            [event("read", "message.complete", json!({"text":"Final"}))]
        )[1] > 0
    );
    r.win
        .read_with(cx, |ws, _| assert!(!ws.workspace.transcript.busy))
        .unwrap();
}

#[gpui::test]
fn stale_geometry_and_partial_visibility_do_not_suppress_frames(cx: &mut TestAppContext) {
    let _pin = crate::live_project::reuse::pin_epoch_s(120);
    let r = Reader::reading(cx);
    r.win
        .update(cx, |ws, _, _| {
            let mut p = ws.transcript_scroll.offset();
            p.y += px(37.);
            ws.transcript_scroll.set_offset(p);
        })
        .unwrap();
    assert!(r.send(cx, [delta("read", " today")])[1] > 0);
    r.win
        .update(cx, |ws, _, _| {
            ws.workspace.transcript.message_tops.borrow_mut().clear()
        })
        .unwrap();
    assert!(r.send(cx, [delta("read", " here")])[1] > 0);
    assert!(r.send(cx, [delta("read", &" long words".repeat(900))])[1] > 0);
    r.win
        .update(cx, |ws, w, c| {
            ws.handle_transcript_action_in(TranscriptAction::ScrollToBottom, w, c)
        })
        .unwrap();
    cx.run_until_parked();
    r.hold(cx);
    r.win
        .read_with(cx, |ws, _| {
            let t = &ws.workspace.transcript;
            let tail = t.messages.last().unwrap();
            assert!(t.message_tops.borrow().get(&tail.id).unwrap() < 0.);
            let sh = &ws.transcript_scroll;
            assert!(sh.max_offset().y + sh.offset().y > sh.bounds().size.height);
        })
        .unwrap();
    assert!(r.send(cx, [delta("read", " visible")])[1] > 0);
}

#[gpui::test]
fn owner_change_and_accessibility_keep_drawing(cx: &mut TestAppContext) {
    let _pin = crate::live_project::reuse::pin_epoch_s(120);
    let r = Reader::reading(cx);
    cx.update(|c| c.global_mut::<Pcg>().0.tabs[0].binding += 1);
    assert!(r.send(cx, [delta("read", " after")])[1] > 0);
    assert_eq!(text(r.win, cx), "Birds seen after");
    let mut v = gpui::VisualTestContext::from_window(r.win.into(), cx);
    v.simulate_accessibility_activation();
    v.run_until_parked();
    assert!(v.update(|w, _| w.is_a11y_active()));
    assert!(r.send(cx, [delta("read", " dawn")])[1] > 0);
}
#[gpui::test]
fn unrelated_projection_and_an_approval_still_render(cx: &mut TestAppContext) {
    let _pin = crate::live_project::reuse::pin_epoch_s(120);
    let r = Reader::reading(cx);
    cx.update(|c| c.global_mut::<Pcg>().0.tabs[0].chat.title = "New title".into());
    assert!(r.send(cx, [delta("read", " again")])[1] > 0);
    r.win
        .read_with(cx, |ws, _| assert_eq!(ws.shell.tabs[0].title, "New title"))
        .unwrap();
    let request = Event::Request {
        id: json!("confirm"),
        method: "approval".into(),
        params: json!({"session_id":"read","command":"check","choices":["once","deny"]}),
    };
    assert!(r.send(cx, [delta("read", " near"), request])[1] > 0);
    r.win
        .read_with(cx, |ws, _| assert_eq!(ws.live.approval_decisions.len(), 1))
        .unwrap();
}
#[gpui::test]
fn clipped_text_can_continue_after_a_painted_usage_sample(cx: &mut TestAppContext) {
    let _pin = crate::live_project::reuse::pin_epoch_s(120);
    let r = Reader::reading(cx);
    let sample = || {
        [
            delta("read", " near"),
            event("read", "session.usage", json!({"usage": {"total": 334}})),
        ]
    };
    // A mixed batch still projects and draws immediately.
    assert_eq!(r.send(cx, sample()), [1, 1]);
    let extra = r.send(cx, [delta("read", " port")]);
    assert_eq!(text(r.win, cx), "Birds seen near port");
    assert_eq!(extra, [0, 0]);
    // Restoring composer focus can clear the painted hit map without a redraw.
    assert_eq!(r.send(cx, sample()), [1, 1]);
    r.win
        .update(cx, |ws, w, c| ws.focus_composer(w, c))
        .unwrap();
    cx.run_until_parked();
    r.win
        .update(cx, |ws, w, c| ws.focus_composer(w, c))
        .unwrap();
    cx.run_until_parked();
    assert_eq!(r.send(cx, [delta("read", " shore")]), [1, 1]);
    r.win
        .update(cx, |ws, w, c| {
            ws.handle_transcript_action_in(TranscriptAction::ScrollToBottom, w, c)
        })
        .unwrap();
    cx.run_until_parked();
    r.drawn(cx, "Birds seen near port near shore");
    assert_eq!(r.send(cx, sample()), [1, 1]);
    assert_eq!(r.send(cx, [delta("read", " water")]), [1, 1]);
}
