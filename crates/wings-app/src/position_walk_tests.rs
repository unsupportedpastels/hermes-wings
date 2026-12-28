//! Same application, two different viewports, one deterministic event stream.
use super::{Pcg, RichRig as Rig, WsWin, answer_resume, settle};
use crate::right_panel::{self, Tool};
use crate::workspace::WingsWorkspace as Ws;
use crate::workspace::workspace_scroll;
use crate::workspace_mutations::group_chat_glue as rooms;
use gpui::BorrowAppContext;
use gpui::{
    Keystroke, Modifiers, MouseButton, ScrollDelta, ScrollEvent, ScrollHandle, ScrollSource,
    TestAppContext, TouchPhase, VisualTestContext, point, px, size,
};
use serde_json::json;
use wings_protocol::groups_room::CanonicalRoomEvent;
use wings_sidebar::group_chat_section::{GroupChatAction, GroupChatRow};
use wings_transcript::model::{
    ApprovalCardModel, AttachmentImage, AttachmentImageFormat, MessageAttachment, MessageRole,
    ToolCallItem, TranscriptMessage,
};
use wings_ui::{scale, work};

fn reset_scales() {
    scale::set_interface_scale(1.);
    scale::set_chat_text_percent(scale::DEFAULT_CHAT_TEXT_PERCENT);
}
fn one_frame(v: &mut VisualTestContext) {
    v.update(|w, cx| {
        w.refresh();
        w.draw(cx).clear(cx);
    });
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Step {
    Wheel,
    Pad,
    Page,
    Bar,
    Find,
    Quote,
    End,
    Top,
    Fold,
    Image,
    Approve,
    Dictate,
    Resize,
    Panel,
    Sidebar,
    Text,
    ResetText,
    Zoom,
    Older,
    Stream,
    Append,
    Return,
}
use Step::*;

fn text(i: usize) -> String {
    let body = match i % 9 {
        0 => "\n\n```rust\nlet a = 1;\nlet b = 2;\nlet c = a + b;\n```".to_owned(),
        2 => "\n\nA second paragraph with **emphasis** and $x^2$.".to_owned(),
        5 => "\n\n| Part | Amount |\n|---|---|\n| X | 1 |\n| Y | 2 |".to_owned(),
        _ => " A short line for the river survey, with extra words to exercise wrapping."
            .repeat(i % 5),
    };
    format!("marker{i:05} survey.{body}")
}

fn msg(i: usize) -> TranscriptMessage {
    TranscriptMessage {
        id: format!("m{i}"),
        content: text(i),
        role: if i.is_multiple_of(2) {
            MessageRole::User
        } else {
            MessageRole::Assistant
        },
        created_at_ms: Some(1_700_000_000_000 + i as i64 * 60_000),
        clock: Some("10:30".into()),
        ..Default::default()
    }
}

fn event(i: usize) -> CanonicalRoomEvent {
    let (kind, actor) = if i.is_multiple_of(2) {
        ("message.user", json!({"kind":"user","id":"u1"}))
    } else {
        ("message.member", json!({"kind":"member","member_id":"ada"}))
    };
    serde_json::from_value(json!({
        "seq": i+1, "event_id": format!("e{i}"), "room_id": "r1",
        "kind": kind, "actor": actor, "payload": {"text": text(i)}
    }))
    .unwrap()
}

fn open_room(w: WsWin, v: &mut VisualTestContext, events: Vec<CanonicalRoomEvent>) {
    let member = json!({"member_id":"ada","profile":"ada","handle":"ada","display_name":"Ada"});
    w.update(v, |ws, win, cx| {
        let key = "canonical:local:default:r1".to_owned();
        if !ws.group_chats.sidebar.rooms.iter().any(|r| r.key == key) {
            ws.group_chats.sidebar.rooms.push(GroupChatRow {
                key: key.clone(),
                room_id: "r1".into(),
                name: "Survey".into(),
                member_count: 2,
                is_canonical: true,
                ..Default::default()
            });
        }
        rooms::handle_group_action(ws, GroupChatAction::OpenRoom(key), win, cx);
        let room = ws.group_chats.active_room.as_mut().unwrap();
        let head = json!({"room_id":"r1","name":"Survey","members":[member]});
        room.room = Some(serde_json::from_value(head).unwrap());
        room.state_meta.loaded = true;
        room.state_meta.driver_status = Some(Default::default());
        room.journal_restored = true;
        room.last_seq = events.last().unwrap().seq;
        room.events = events;
        room.loading = false;
        cx.notify();
    })
    .unwrap();
}

fn handle(ws: &Ws) -> &ScrollHandle {
    ws.group_chats
        .active_room
        .as_ref()
        .map_or(&ws.transcript_scroll, |r| r.scroll.handle())
}

#[derive(Debug)]
struct View {
    top: f32,
    gap: f32,
    width: f32,
    follow: bool,
    rows: Vec<(String, f32, f32)>,
    glyphs: Vec<String>,
    slice: usize,
}

// Compare message *bodies*, not sticky copies or baselines that change with font size.
// Read the in-flow slots from prepaint and independently check for visible text.
// Use durable IDs, since prepending a page changes all the ordinals.
fn snap(ws: &Ws) -> View {
    let h = handle(ws);
    let vp = h.bounds();
    let top = -f32::from(h.offset().y);
    let room = ws.group_chats.active_room.as_ref();
    let tr = &ws.workspace.transcript;
    let (selection, metrics, follow) = if let Some(r) = room {
        (&r.selection, r.metrics.clone(), r.scroll.is_following())
    } else {
        (
            &tr.selection,
            ws.transcript_follow.window_metrics.active().unwrap(),
            ws.transcript_follow.is_following_bottom(),
        )
    };
    let blocks = selection.debug_block_bounds();

    let sl = metrics.last_slice().unwrap();
    let mut rows = Vec::new();

    let inset = if room.is_some() {
        wings_tokens::generated::spacing::PORTAL_SPACE_COMPACT
    } else {
        (sl.visible_start..sl.visible_end)
            .find_map(|i| {
                let m = &tr.messages[i];
                if m.role != MessageRole::User {
                    return None;
                }
                let y = tr.message_tops.borrow().get(&m.id)?;
                Some(y - metrics.row_body_top(i) + scale::design(px(top)))
            })
            .unwrap_or(0.)
    };
    let id = |i: usize| {
        if let Some(r) = room {
            r.events[i].event_id.clone().unwrap()
        } else {
            tr.messages[i].id.clone()
        }
    };
    let glyphs = blocks
        .into_iter()
        .filter(|(_, _, b)| b.bottom() > vp.top() && b.top() < vp.bottom())
        .map(|(k, _, _)| id(k.msg_idx))
        .collect();
    for i in (sl.visible_start..sl.visible_end).chain(sl.unmeasured_start..sl.unmeasured_end) {
        let y = f32::from(scale::px(metrics.row_body_top(i) + inset)) - top;
        let end = f32::from(scale::px(metrics.row_top_offset(i + 1) + inset)) - top;
        if end > 1. && end > y && y < f32::from(vp.size.height) {
            rows.push((id(i), y, end));
        }
    }
    View {
        top,
        gap: f32::from(h.max_offset().y) - top,
        width: f32::from(vp.size.width),
        follow,
        rows,
        glyphs,
        slice: sl.rendered_count(),
    }
}

fn snapshot(r: &Rig) -> View {
    r.w.read_with(&r.v, |ws, _| snap(ws)).unwrap()
}

fn key(r: &mut Rig, spec: &str) {
    let os = r.v.update(|_, cx| cx.platform_info().os);
    r.v.dispatch_keystroke(r.w.into(), Keystroke::parse_with_os(spec, os).unwrap());
    r.v.run_until_parked();
}

fn step(r: &mut Rig, action: Step, room: bool, n: usize, round: usize) {
    let w = r.w;
    match action {
        Wheel | Pad => {
            let position = w
                .read_with(&r.v, |ws, _| handle(ws).bounds().center())
                .unwrap();
            let delta = if action == Wheel {
                ScrollDelta::Lines(point(0., 6.))
            } else {
                ScrollDelta::Pixels(point(px(0.), px(if round == 0 { 7.5 } else { -4.5 })))
            };
            r.v.simulate_event(ScrollEvent {
                position,
                delta,
                modifiers: Modifiers::none(),
                touch_phase: TouchPhase::Moved,
                source: ScrollSource::Pointer,
            });
        }
        Page | Find => {
            w.update(&mut r.v, |ws, win, cx| {
                win.activate_window();
                win.focus(&ws.focus, cx);
            })
            .unwrap();
            if action == Page {
                key(r, "pageup");
            } else {
                key(r, "secondary-f");
                r.v.simulate_input(&format!("marker{:05}", 100 + n / 3));
                w.read_with(&r.v, |ws, _| {
                    assert!(ws.workspace.transcript.find.open);
                    assert_eq!(ws.workspace.transcript.find.matches.len(), 1);
                })
                .unwrap();
                key(r, "escape");
            }
        }
        Bar => {
            let b =
                r.v.debug_bounds("portal-transcript-scrollbar")
                    .expect("track");
            let p = point(
                b.center().x,
                b.top() + b.size.height * if round == 0 { 0.46 } else { 0.72 },
            );
            r.v.simulate_mouse_move(p, None, Modifiers::none());
            r.v.simulate_mouse_down(p, MouseButton::Left, Modifiers::none());
            r.v.simulate_mouse_up(p, MouseButton::Left, Modifiers::none());
        }
        Fold => {
            let b =
                r.v.debug_bounds("turn-work-summary-1-m101")
                    .expect("work summary");
            let at = point(b.left() + px(16.), b.center().y);
            r.v.simulate_mouse_move(at, None, Modifiers::none());
            let before = w
                .read_with(&r.v, |ws, _| ws.workspace.transcript.messages[1].work_open)
                .unwrap();
            r.v.simulate_click(at, Modifiers::none());
            w.read_with(&r.v, |ws, _| {
                assert_ne!(ws.workspace.transcript.messages[1].work_open, before);
            })
            .unwrap();
        }
        Resize => {
            let width = match (round, room) {
                (0, true) => 936.,
                (0, false) => 1024.,
                (_, true) => 864.,
                _ => 1240.,
            };
            r.v.simulate_window_resize(w.into(), size(px(width), px(760.)));
            w.update(&mut r.v, |_, _, cx| cx.notify()).unwrap();
        }
        Text | ResetText => r.v.update(|_, cx| {
            let pct = if action == ResetText {
                scale::DEFAULT_CHAT_TEXT_PERCENT
            } else if scale::chat_text_percent() == 100 {
                125
            } else {
                100
            };
            let values = [(
                crate::text_prefs::CHAT_TEXT_KEY.to_owned(),
                json!(pct.to_string()),
            )]
            .into_iter()
            .collect();
            crate::text_prefs::apply_live(&values, cx);
        }),
        Zoom => r.v.update(|_, cx| {
            let pct = if scale::interface_scale() == 1.0 {
                110.
            } else {
                100.
            };
            assert!(crate::text_prefs::on_call(
                "zoom.setPercent",
                &[json!(pct)],
                cx
            ));
        }),
        Return if room => {
            let events = w
                .update(&mut r.v, |ws, _, cx| {
                    let events = ws.group_chats.active_room.as_ref().unwrap().events.clone();
                    rooms::close_active_room(ws, cx);
                    events
                })
                .unwrap();
            one_frame(&mut r.v);
            open_room(w, &mut r.v, events);
        }
        Return => {
            let rows = w
                .read_with(&r.v, |ws, _| ws.workspace.transcript.messages.to_vec())
                .unwrap();
            // Files is chat-scoped. Give the peer the same layout to exercise a real
            // warm reuse, not the intentional cold fallback for an incompatible pane.
            let files = w
                .read_with(&r.v, |ws, _| {
                    ws.browser_pane.tools.front() == Some(Tool::Files)
                })
                .unwrap();
            r.close_to_peer();
            let peer_files = w
                .read_with(&r.v, |ws, _| {
                    ws.browser_pane.tools.front() == Some(Tool::Files)
                })
                .unwrap();
            if files != peer_files {
                w.update(&mut r.v, |ws, win, cx| {
                    if files {
                        right_panel::open(ws, Tool::Files, win, cx)
                    } else {
                        right_panel::close(ws, Tool::Files, win, cx)
                    }
                })
                .unwrap();
                settle(&mut r.v);
            }

            let (built, windowed, _, _) = r.reopen_frame1("survey", rows, None, |_| {});
            assert!(
                r.saved_heights_count() > 0 && windowed && built <= 80,
                "warm build: {built}"
            );
            r.v.update(|_, cx| {
                cx.update_global::<Pcg, _>(|g, _| answer_resume(&mut g.0, &mut r.rx, "survey"))
            });
        }
        _ => w
            .update(&mut r.v, |ws, win, cx| {
                match action {
                    Quote => workspace_scroll::scroll_to_message_index(ws, n / 2),
                    Top => workspace_scroll::scroll_to_message_index(ws, 0),
                    End if room => ws.group_chats.active_room.as_ref().unwrap().scroll.to_end(),
                    End => workspace_scroll::scroll_to_bottom(ws),
                    Sidebar => ws.shell.sidebar_open = !ws.shell.sidebar_open,
                    Panel => {
                        if round == 0 {
                            right_panel::open(ws, Tool::Files, win, cx);
                        } else {
                            right_panel::close(ws, Tool::Files, win, cx);
                        }
                    }
                    Older if room => {
                        let a = ws.group_chats.active_room.as_mut().unwrap();
                        let first = a.events[0].seq as usize - 1;
                        a.events.splice(0..0, (first - 32..first).map(event));
                    }
                    Older => {
                        let tr = &mut ws.workspace.transcript;
                        let first = tr.messages[0].id[1..].parse::<usize>().unwrap();
                        tr.messages
                            .replace_head(0, (first - 32..first).map(msg).collect());
                    }
                    Stream => {
                        let tr = &mut ws.workspace.transcript;
                        let i = tr.messages.len() - 1;
                        let tail = &mut tr.messages.edit_from(i)[i];
                        tail.streaming = !tail.streaming;
                        tr.busy = tail.streaming;
                        tail.content
                            .push_str("\n\nMore words from the river report, still arriving.");
                    }
                    Append if room => {
                        let a = ws.group_chats.active_room.as_mut().unwrap();
                        a.events.push(event(a.last_seq as usize));
                        a.last_seq += 1;
                    }
                    Append => {
                        let tr = &mut ws.workspace.transcript;
                        let i = tr.messages.len();
                        tr.messages.edit_from(i).push(TranscriptMessage {
                            id: format!("new{i}"),
                            content: text(i + 10000),
                            ..Default::default()
                        });
                    }
                    Image => {
                        let png = include_bytes!(
                            "../../wings-icons/assets/brand/nous-girl-light-png.png"
                        );
                        ws.workspace.transcript.attachment_images.insert(
                            "survey-image".into(),
                            AttachmentImage {
                                format: AttachmentImageFormat::Png,
                                bytes: png.as_slice().into(),
                            },
                        );
                    }
                    Dictate => {
                        if ws.workspace.composer.voice_active {
                            crate::voice_ctrl::cancel_dictation(ws, cx);
                        } else {
                            crate::voice_ctrl::begin_test_dictation(ws, cx);
                        }
                    }
                    Approve => {
                        let tr = &mut ws.workspace.transcript;
                        let i = tr.messages.len() - 1;
                        let tail = &mut tr.messages.edit_from(i)[i];
                        tail.approval = if tail.approval.is_some() {
                            None
                        } else {
                            Some(ApprovalCardModel {
                                id: "survey".into(),
                                ..Default::default()
                            })
                        };
                    }
                    _ => unreachable!(),
                }
                cx.notify();
            })
            .unwrap(),
    }
}

fn walk(cx: &mut TestAppContext, n: usize, seed: u32, failures: &mut Vec<String>) {
    macro_rules! check {
        ($cond:expr, $($args:tt)*) => {
            if !($cond) {
                failures.push(format!($($args)*));
                eprintln!("{}",failures.last().unwrap());
            }
        };
    }
    reset_scales();
    let mut rows: Vec<_> = (100..100 + n).map(msg).collect();
    rows[1].tool_calls.push(ToolCallItem {
        id: "look".into(),
        name: "read_file".into(),
        ..Default::default()
    });
    rows[2].role = MessageRole::Assistant;
    rows[0].attachments.push(MessageAttachment {
        id: "survey-image".into(),
        label: "section.png".into(),
        badge: None,
        is_image: true,
    });
    rows.last_mut().unwrap().role = MessageRole::Assistant;
    let mut room = Rig::new(cx, (10..34).map(msg).collect());
    let mut chat = Rig::new(cx, rows[n - 40..].to_vec());
    chat.w
        .update(&mut chat.v, |ws, _, cx| {
            ws.workspace.transcript.messages = rows.into();
            cx.notify();
        })
        .unwrap();
    settle(&mut chat.v);
    room.v
        .simulate_window_resize(room.w.into(), size(px(846.), px(760.)));
    for r in [&mut chat, &mut room] {
        r.w.update(&mut r.v, |ws, _, cx| {
            ws.shell.sidebar_open = false;
            ws.workspace.is_online = true;
            ws.workspace.connection_id = "local".into();
            cx.notify();
        })
        .unwrap();
        settle(&mut r.v);
    }
    open_room(room.w, &mut room.v, (100..100 + n).map(event).collect());
    settle(&mut room.v);
    let mut state = seed;
    let mut steps = 0;
    let mut moved = std::collections::HashSet::new();
    let mut peak = [0; 4];
    assert_ne!(snapshot(&chat).width, snapshot(&room).width);
    for round in 0..2 {
        let mut deck = [
            (false, Wheel),
            (false, Pad),
            (false, Page),
            (false, Find),
            (false, Bar),
            (false, Quote),
            (true, Pad),
            (true, Wheel),
            (false, Text),
            (true, Zoom),
            (false, Panel),
            (false, Sidebar),
            (true, Sidebar),
            (true, Resize),
            (false, Resize),
            (false, Older),
            (true, Older),
            (true, Append),
            (false, Append),
            (false, Return),
            (true, Return),
        ];
        for i in (1..deck.len()).rev() {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            deck.swap(i, (state as usize) % (i + 1));
        }
        let mut actions = vec![
            (false, Stream),
            (false, Approve),
            (false, Dictate),
            (true, Append),
            (false, Approve),
            (false, Dictate),
            (false, Stream),
        ];
        if round == 0 {
            actions.extend([(false, Top), (false, Fold), (false, Image), (false, Fold)]);
        }
        actions.extend([(false, Bar), (true, Wheel), (true, Wheel)]);
        actions.extend(deck);
        actions.extend([
            (false, Stream),
            (false, Dictate),
            (false, Stream),
            (false, Dictate),
            (false, End),
            (true, End),
        ]);
        if round == 0 && n == 4591 {
            // Reducing text brings this reader into the 48px follow band without
            // a scroll. Returning must restore the row, not jump to the end.
            actions.splice(
                0..0,
                [
                    (true, Wheel),
                    (false, Text),
                    (true, Return),
                    (true, End),
                    (false, ResetText),
                ],
            );
        }
        for (is_room, action) in actions {
            let prev = [snapshot(&chat), snapshot(&room)];
            let work0 = work::so_far();
            steps += 1;
            let label = format!("n={n} seed={seed} step={steps} room={is_room} {action:?}");

            step(
                if is_room { &mut room } else { &mut chat },
                action,
                is_room,
                n,
                round,
            );
            let frames = if matches!(action, Text | ResetText | Zoom) {
                4
            } else {
                2
            };
            for frame in 0..frames {
                for (idx, r) in [&mut chat, &mut room].into_iter().enumerate() {
                    let before = &prev[idx];
                    if frame > 0 {
                        r.v.update(|w, cx| w.simulate_next_frame(cx));
                    }
                    one_frame(&mut r.v);
                    let now = snapshot(r);
                    assert!(
                        !now.rows.is_empty() && !now.glyphs.is_empty(),
                        "{label} {idx} empty frame {frame}"
                    );
                    assert!(
                        now.top >= -1. && now.gap >= -1. && now.slice <= 80,
                        "{label} {now:?}"
                    );
                    let active = is_room == (idx == 1);
                    let scroll = active
                        && matches!(action, Wheel | Pad | Page | Bar | Find | Quote | Top | End);
                    if scroll && (before.top - now.top).abs() > 0.5 {
                        moved.insert((is_room, action));
                    }
                    if !scroll && before.gap > 1. {
                        let (id, y, end) = &before.rows[0];
                        check!(
                            now.rows.iter().any(|(k, at, bottom)| {
                                // A reflow can shorten a row by more than its visible remainder.
                                // Only when the old top would put the entire row above the
                                // viewport, hold the visible lower edge of that same row.
                                let height = bottom - at;
                                let expected = if y + height <= 1. {
                                    (end - height).min(0.)
                                } else {
                                    *y
                                };
                                k == id && (at - expected).abs() <= 1.
                            }),
                            "{label} win={idx} frame={frame}: {id}@{y} -> {now:?}"
                        );
                    } else if !scroll || action == End {
                        check!(
                            now.follow && now.gap.abs() <= 1.,
                            "{label} win={idx} frame={frame}: {now:?}"
                        );
                    }
                    if active && frame + 1 == frames {
                        match action {
                            Find => check!(
                                now.glyphs.contains(&format!("m{}", 100 + n / 3)),
                                "{label}: {now:?}"
                            ),
                            Quote => {
                                let id =
                                    r.w.read_with(&r.v, |ws, _| {
                                        ws.workspace.transcript.messages[n / 2].id.clone()
                                    })
                                    .unwrap();
                                check!(now.glyphs.contains(&id), "{label}: {now:?}");
                            }
                            Approve | Dictate => {
                                let approval = action == Approve;
                                let shown =
                                    r.w.read_with(&r.v, |ws, _| {
                                        if approval {
                                            ws.workspace
                                                .transcript
                                                .messages
                                                .last()
                                                .unwrap()
                                                .approval
                                                .is_some()
                                        } else {
                                            ws.workspace.composer.voice_active
                                        }
                                    })
                                    .unwrap();
                                let selector = if approval {
                                    "transcript-approval-card"
                                } else {
                                    "composer-dictation-cancel"
                                };
                                assert_eq!(r.v.debug_bounds(selector).is_some(), shown, "{label}");
                            }
                            Image => {
                                check!(
                                    r.v.debug_bounds("transcript-attachment-thumb").is_some(),
                                    "{label}"
                                )
                            }
                            _ => {}
                        }
                    }
                }
            }
            let work1 = work::so_far();
            let builds = (work1.window_builds - work0.window_builds).max(1);
            let rows = work1.rows_built - work0.rows_built;
            let shaped = work1.transcript_lines_shaped - work0.transcript_lines_shaped;
            let planned = work1.rows_planned - work0.rows_planned;
            let projected = work1.rows_projected - work0.rows_projected;
            for (max, count) in peak.iter_mut().zip([rows, shaped, planned, projected]) {
                *max = (*max).max(count);
            }
            // Input events can draw more than once. Count real row construction and shaping
            // across every frame in the step, including the first frame of a warm reopen.
            check!(
                rows <= 24 * builds && shaped <= 72 * builds,
                "{label}: {rows} rows, {shaped} shapes, {builds} draws"
            );
            if matches!(action, Wheel | Pad | Page | Bar) {
                assert_eq!((planned, projected), (0, 0), "{label}");
            }
        }
    }
    for key in [
        (false, Wheel),
        (false, Pad),
        (false, Page),
        (false, Bar),
        (true, Wheel),
        (true, Pad),
    ] {
        check!(moved.contains(&key), "{n} {seed} no movement for {key:?}");
    }
    println!("WALK n={n} seed={seed} steps={steps} peak built/shaped/planned/projected={peak:?}");
    for mut r in [chat, room] {
        r.v.update(|win, _| win.remove_window());
    }
    reset_scales();
}

#[gpui::test]
fn position_walk(cx: &mut TestAppContext) {
    crate::install_test_guards();
    cx.update(crate::keymap_glue::install);
    let mut failures = Vec::new();
    for (n, seed) in [(300, 1427), (2000, 14002), (4591, 14591)] {
        walk(cx, n, seed, &mut failures);
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
