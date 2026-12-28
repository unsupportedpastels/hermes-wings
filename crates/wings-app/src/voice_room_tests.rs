//! Tests for group-chat room dictation (`roomdict`, parity13b #1 follow-up).
//! All runs use a fake `VoiceIo` — zero real microphone or network access.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_channel::{Receiver, Sender};
use gpui::{
    BorrowAppContext, Modifiers, MouseButton, TestAppContext, VisualTestContext, WindowHandle, px,
    size,
};
use serde_json::json;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_platform::audio_in::AudioInError;
use wings_platform::audio_out::Pcm;
use wings_platform::voice_clean::Heard;
use wings_protocol::api::{Command, Event};
use wings_protocol::core::{Client, Phase, Tab};
use wings_protocol::groups_room::CanonicalDriverStatus;
use wings_protocol::stt_stream::SttMode;
use wings_protocol::voice_live::line::{Command as LineCommand, Signal};
use wings_protocol::voice_live::session::{Engine, History};
use wings_protocol::voice_prefs::VoicePrefs;
use wings_shell::model::NavDestination;
use wings_sidebar::group_chat_section::{GroupChatAction, GroupChatRow};

use super::*;
use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
use crate::live_client::direct_conn;
use crate::voice_io::{Live, Route, VoiceIo, set_io};
use crate::voice_mic::{Mic, MicFrame};
use crate::workspace::{ConnectionMode, WingsWorkspace as Ws};
use crate::workspace_mutations::group_chat_glue::{
    self as gc, PreparedSend, close_active_room, handle_group_action,
};
use crate::{LoadedWorkspace, RuntimeOptions, install_test_guards};

struct OpenHandle(Arc<AtomicUsize>);
impl Drop for OpenHandle {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

#[derive(Default)]
struct RoomVoiceIo {
    open: Arc<AtomicUsize>,
    opened: AtomicUsize,
    mics: Mutex<Vec<Sender<MicFrame>>>,
    clips: Mutex<Vec<(Option<String>, Sender<WorkerOutcome>)>>,
}

impl RoomVoiceIo {
    fn open_count(&self) -> usize {
        self.open.load(Ordering::SeqCst)
    }
    fn push_audio(&self, idx: usize, sample: i16) {
        let tx = self.mics.lock().unwrap()[idx].clone();
        let heard = Heard {
            samples: vec![sample; 512],
            clean: vec![sample; 512],
            speech: vec![0.8; 2],
        };
        let _ = tx.try_send(Ok(heard));
    }
    fn take_clip(&self) -> (Option<String>, Sender<WorkerOutcome>) {
        self.clips.lock().unwrap().remove(0)
    }
}

impl VoiceIo for RoomVoiceIo {
    fn refusal(&self) -> Option<AudioInError> {
        None
    }
    fn can_speak(&self) -> bool {
        false
    }
    fn open_mic(&self) -> Receiver<Result<Mic, AudioInError>> {
        let (tx, rx) = async_channel::bounded(1);
        let (ftx, frx) = async_channel::unbounded();
        self.mics.lock().unwrap().push(ftx);
        self.open.fetch_add(1, Ordering::SeqCst);
        self.opened.fetch_add(1, Ordering::SeqCst);
        let _ = tx.try_send(Ok(Mic::new(frx, OpenHandle(Arc::clone(&self.open)))));
        rx
    }
    fn prefs(&self, _: Route) -> Receiver<VoicePrefs> {
        let (tx, rx) = async_channel::bounded(1);
        let _ = tx.try_send(VoicePrefs::default());
        rx
    }
    fn stream(&self, _: Route, _: SttMode, _: Sender<String>) -> Live {
        let (live, _in, _cancel, _done) = Live::new();
        live
    }
    fn transcribe(
        &self,
        route: Route,
        _: Pcm,
        _: Arc<std::sync::atomic::AtomicBool>,
    ) -> Receiver<WorkerOutcome> {
        let (tx, rx) = async_channel::bounded(1);
        self.clips.lock().unwrap().push((route.profile, tx));
        rx
    }
    fn speak(
        &self,
        _: Route,
        _: std::sync::mpsc::Receiver<wings_protocol::tts::SpeakInput>,
        _: Arc<std::sync::atomic::AtomicBool>,
        _: Sender<String>,
    ) -> Receiver<Result<(), String>> {
        let (tx, rx) = async_channel::bounded(1);
        let _ = tx.try_send(Ok(()));
        rx
    }
    fn think(&self) -> Box<dyn std::any::Any> {
        Box::new(())
    }
    fn live_status(&self, _: Route) -> Receiver<Result<Option<serde_json::Value>, String>> {
        let (tx, rx) = async_channel::bounded(1);
        let _ = tx.try_send(Ok(None));
        rx
    }
    fn live_prefs(&self, route: Route) -> Receiver<VoicePrefs> {
        self.prefs(route)
    }
    fn call(
        &self,
        _: Route,
        _: Engine,
        _: History,
    ) -> (std::sync::mpsc::Sender<LineCommand>, Receiver<Signal>) {
        let (tx, _) = std::sync::mpsc::channel();
        let (_, rx) = async_channel::unbounded();
        (tx, rx)
    }
}

fn setup_env(cx: &mut TestAppContext) -> (Arc<RoomVoiceIo>, UnboundedReceiver<Command>) {
    install_test_guards();
    let (tx, rx) = unbounded_channel();
    let io = Arc::new(RoomVoiceIo::default());
    let shared: Arc<dyn VoiceIo> = Arc::clone(&io) as _;
    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        set_io(shared, cx);
        let mut client = Client::new(tx);
        client.phase = Phase::Online;
        let mut tab = Tab::new(1);
        tab.profile = "team".into();
        (tab.chat.id, tab.chat.stored) = ("s1".into(), "s1".into());
        client.tabs = vec![tab];
        cx.set_global(Pcg(client));
    });
    (io, rx)
}

fn open_room(win: &WindowHandle<Ws>, vcx: &mut VisualTestContext, profile: &str, room_id: &str) {
    let key = format!("canonical:local:{profile}:{room_id}");
    let _ = win.update(vcx, |ws, w, cx| {
        if !ws.group_chats.sidebar.rooms.iter().any(|r| r.key == key) {
            ws.group_chats.sidebar.rooms.push(GroupChatRow {
                key: key.clone(),
                room_id: room_id.into(),
                name: format!("Room {room_id}"),
                member_count: 2,
                is_canonical: true,
                ..Default::default()
            });
        }
        handle_group_action(ws, GroupChatAction::OpenRoom(key), w, cx);
        if let Some(r) = ws.group_chats.active_room.as_mut() {
            r.journal_restored = true;
            r.state_meta.loaded = true;
            r.state_meta.driver_status = Some(CanonicalDriverStatus::default());
        }
        cx.notify();
    });
    let _ = vcx.refresh();
    vcx.run_until_parked();
}

fn spawn_window(cx: &mut TestAppContext, profile: &str) -> (WindowHandle<Ws>, VisualTestContext) {
    let profile_s = profile.to_owned();
    let win = cx.open_window(size(px(1000.0), px(700.0)), move |_, cx| {
        let mut loaded = LoadedWorkspace::empty(None);
        loaded.active_session_id = Some("s1".into());
        loaded.active_profile = profile_s.clone();
        loaded.connection_id = "local".into();
        loaded.composer.text = "1:1 secret".into();
        loaded.is_online = true;
        let ws = Ws::from_loaded(
            loaded,
            ConnectionMode::Connected,
            RuntimeOptions::default(),
            cx,
        );
        let conn = direct_conn("http://127.0.0.1:9".into(), "tok-room-test".into());
        ws.secondary.upstream().set_connection(Some(conn));
        ws
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    let _ = win.update(&mut vcx, |ws, w, cx| {
        w.activate_window();
        ws.sync_composer_input(cx);
    });
    let _ = vcx.refresh();
    vcx.run_until_parked();
    (win, vcx)
}

fn click_sel(vcx: &mut VisualTestContext, sel: &'static str) {
    let _ = vcx.refresh();
    vcx.run_until_parked();
    let bounds = vcx
        .debug_bounds(sel)
        .unwrap_or_else(|| panic!("expected debug selector {sel}"));
    vcx.simulate_click(bounds.center(), Modifiers::default());
    vcx.run_until_parked();
    let _ = vcx.refresh();
}

fn room_draft(win: &WindowHandle<Ws>, vcx: &VisualTestContext) -> String {
    win.read_with(vcx, |ws, _| {
        ws.group_chats
            .active_room
            .as_ref()
            .map_or_default(|r| r.draft.clone())
    })
    .unwrap()
}

fn sample_pending(room_id: &str) -> PreparedSend {
    PreparedSend::fresh_for_test("local", "team", room_id, "unsent")
}

#[gpui::test]
fn room_dictation_routes_to_room_draft_and_uses_room_profile_without_touching_1to1(
    cx: &mut TestAppContext,
) {
    let (io, _rx) = setup_env(cx);
    let (win, mut vcx) = spawn_window(cx, "team");
    open_room(&win, &mut vcx, "team", "r1");

    // Start via composer.dictate shortcut.
    let _ = win.update(&mut vcx, |ws, w, cx| {
        crate::keymap_run::run_menu(ws, "composer.dictate", w, cx);
    });
    vcx.run_until_parked();
    let _ = vcx.refresh();
    win.read_with(&vcx, |ws, _| {
        assert!(ws.voice.is_recording());
        assert!(ws.voice.room_ui.active);
        assert!(!ws.workspace.composer.voice_active);
        assert!(!ws.workspace.composer.transcribing);
    })
    .unwrap();
    assert_eq!(io.open_count(), 1);
    for sel in [
        "group-room-dictation-strip",
        "room-dictation-cancel",
        "room-dictation-stop",
        "room-dictation-send",
    ] {
        assert!(vcx.debug_bounds(sel).is_some(), "missing {sel}");
    }

    // Audio frames feed the room strip's meter, never the hidden 1:1 composer.
    io.push_audio(0, 4000);
    vcx.run_until_parked();
    win.read_with(&vcx, |ws, _| {
        assert!(!ws.voice.room_ui.voice.levels.is_empty());
        assert!(ws.workspace.composer.voice.levels.is_empty());
    })
    .unwrap();

    // Click Stop -> transcribing on room strip, mic closed, buttons disabled.
    click_sel(&mut vcx, "room-dictation-stop");
    assert_eq!(io.open_count(), 0);
    win.read_with(&vcx, |ws, _| {
        assert!(!ws.voice.room_ui.active);
        assert!(ws.voice.room_ui.transcribing);
        assert!(!ws.workspace.composer.transcribing);
    })
    .unwrap();
    let (prof, done) = io.take_clip();
    assert_eq!(prof.as_deref(), Some("team"));

    // Clicking disabled cancel while transcribing must NOT abort it.
    let cancel_center = vcx.debug_bounds("room-dictation-cancel").unwrap().center();
    vcx.simulate_mouse_down(cancel_center, MouseButton::Left, Modifiers::default());
    vcx.simulate_mouse_up(cancel_center, MouseButton::Left, Modifiers::default());
    vcx.run_until_parked();
    win.read_with(&vcx, |ws, _| assert!(ws.voice.room_ui.transcribing))
        .unwrap();

    // Transcript lands in room draft only; hidden 1:1 draft stays untouched.
    let _ = done.try_send(WorkerOutcome::Done(Ok("hello room".into())));
    vcx.run_until_parked();
    let _ = vcx.refresh();
    assert_eq!(room_draft(&win, &vcx), "hello room");
    win.read_with(&vcx, |ws, cx| {
        assert_eq!(ws.workspace.composer.text, "1:1 secret");
        assert_eq!(
            ws.group_chats.room_input().unwrap().read(cx).text(),
            "hello room"
        );
        assert!(!ws.voice.room_ui.active && !ws.voice.room_ui.transcribing);
    })
    .unwrap();
    assert!(vcx.debug_bounds("group-room-dictation-strip").is_none());

    // Second take appends inline with one space.
    let _ = win.update(&mut vcx, |ws, w, cx| {
        crate::keymap_run::run_menu(ws, "composer.dictate", w, cx);
    });
    vcx.run_until_parked();
    io.push_audio(1, 3000);
    vcx.run_until_parked();
    click_sel(&mut vcx, "room-dictation-stop");
    let (_, done2) = io.take_clip();
    let _ = done2.try_send(WorkerOutcome::Done(Ok("again".into())));
    vcx.run_until_parked();
    assert_eq!(room_draft(&win, &vcx), "hello room again");
}

#[gpui::test]
fn room_dictation_cancel_and_escape_discard_without_stopping_working_room(cx: &mut TestAppContext) {
    let (io, _rx) = setup_env(cx);
    let (win, mut vcx) = spawn_window(cx, "team");
    open_room(&win, &mut vcx, "team", "r1");
    let _ = win.update(&mut vcx, |ws, _, _| {
        ws.group_chats
            .active_room
            .as_mut()
            .unwrap()
            .state_meta
            .driver_status
            .as_mut()
            .unwrap()
            .working = true;
    });

    let _ = win.update(&mut vcx, |ws, w, cx| {
        crate::keymap_run::run_menu(ws, "composer.dictate", w, cx);
    });
    vcx.run_until_parked();
    assert_eq!(io.open_count(), 1);
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    assert_eq!(io.open_count(), 0);
    win.read_with(&vcx, |ws, _| {
        let r = ws.group_chats.active_room.as_ref().unwrap();
        assert!(!ws.voice.is_busy());
        assert!(!r.stopping, "Escape while dictating must not stop the room");
    })
    .unwrap();

    // Cancel button discards cleanly.
    let _ = win.update(&mut vcx, |ws, w, cx| {
        crate::keymap_run::run_menu(ws, "composer.dictate", w, cx);
    });
    vcx.run_until_parked();
    click_sel(&mut vcx, "room-dictation-cancel");
    assert_eq!(io.open_count(), 0);
    assert_eq!(room_draft(&win, &vcx), "");
}

#[gpui::test]
fn room_dictation_ends_and_drops_words_on_leave_switch_disconnect_and_lock(
    cx: &mut TestAppContext,
) {
    let (io, _rx) = setup_env(cx);
    let (win, mut vcx) = spawn_window(cx, "team");
    open_room(&win, &mut vcx, "team", "r1");

    // (a) Locked states refuse to start (0 mics, 0 toasts).
    let toasts0 = win.read_with(&vcx, |ws, _| ws.shell.toasts.len()).unwrap();
    for kind in 0..4 {
        let _ = win.update(&mut vcx, |ws, _, cx| {
            {
                let r = ws.group_chats.active_room.as_mut().unwrap();
                r.is_canonical = kind != 0;
                r.journal_restored = kind != 1;
                r.stopping = kind == 2;
                r.pending_send = (kind == 3).then(|| sample_pending("r1"));
            }
            toggle_voice(ws, cx);
            {
                let r = ws.group_chats.active_room.as_mut().unwrap();
                r.is_canonical = true;
                r.journal_restored = true;
                r.stopping = false;
                r.pending_send = None;
            }
        });
        vcx.run_until_parked();
    }
    assert_eq!(io.opened.load(Ordering::SeqCst), 0);
    assert_eq!(
        win.read_with(&vcx, |ws, _| ws.shell.toasts.len()).unwrap(),
        toasts0
    );

    // (b) Switching to room r2 cancels r1's take and drops late transcript.
    let _ = win.update(&mut vcx, |ws, _, cx| toggle_voice(ws, cx));
    vcx.run_until_parked();
    io.push_audio(0, 2000);
    vcx.run_until_parked();
    let (gen1, tgt1) = win
        .update(&mut vcx, |ws, _, cx| {
            toggle_voice(ws, cx);
            (ws.voice.generation, ws.voice.target.clone().unwrap())
        })
        .unwrap();
    vcx.run_until_parked();
    let (_, _clip1) = io.take_clip();
    open_room(&win, &mut vcx, "team", "r2");
    let _ = win.update(&mut vcx, |ws, _, cx| {
        ws.voice.generation = gen1;
        ws.voice.in_flight_gen = Some(gen1);
        finish_transcription(ws, gen1, &tgt1, "", Some(Ok("leak-r1".into())), cx);
    });
    assert_eq!(room_draft(&win, &vcx), "");
    open_room(&win, &mut vcx, "team", "r1");
    assert_eq!(room_draft(&win, &vcx), "");

    // (c) Closing and reopening r1 (new room_gen) drops late transcript.
    let _ = win.update(&mut vcx, |ws, _, cx| toggle_voice(ws, cx));
    vcx.run_until_parked();
    let (gen2, tgt2) = win
        .read_with(&vcx, |ws, _| {
            (ws.voice.generation, ws.voice.target.clone().unwrap())
        })
        .unwrap();
    let _ = win.update(&mut vcx, |ws, _, cx| close_active_room(ws, cx));
    assert_eq!(io.open_count(), 0);
    open_room(&win, &mut vcx, "team", "r1");
    let _ = win.update(&mut vcx, |ws, _, cx| {
        ws.voice.generation = gen2;
        ws.voice.in_flight_gen = Some(gen2);
        finish_transcription(ws, gen2, &tgt2, "", Some(Ok("leak-reopen".into())), cx);
    });
    assert_eq!(room_draft(&win, &vcx), "");

    // (d) Profile switch, disconnect, nav away, and mid-take hard lock drop late transcript.
    for reason in ["profile", "disconnect", "nav", "lock"] {
        let (rw, mut rv) = spawn_window(cx, "team");
        open_room(&rw, &mut rv, "team", "r1");
        let _ = rw.update(&mut rv, |ws, _, cx| {
            toggle_voice(ws, cx);
        });
        rv.run_until_parked();
        let (g, t) = rw
            .read_with(&rv, |ws, _| {
                (ws.voice.generation, ws.voice.target.clone().unwrap())
            })
            .unwrap();
        let _ = rw.update(&mut rv, |ws, _, cx| {
            match reason {
                "profile" => ws.workspace.active_profile = "other".into(),
                "disconnect" => ws.connection_mode = ConnectionMode::Disconnected,
                "nav" => ws.shell.active_nav = NavDestination::Inbox,
                "lock" => {
                    ws.group_chats.active_room.as_mut().unwrap().pending_send =
                        Some(sample_pending("r1"));
                }
                _ => {}
            }
            cancel_if_disconnected(ws);
            assert!(!ws.voice.is_busy(), "must cancel on {reason}");
            ws.voice.generation = g;
            ws.voice.in_flight_gen = Some(g);
            finish_transcription(ws, g, &t, "", Some(Ok(format!("leak-{reason}"))), cx);
        });
        assert_eq!(room_draft(&rw, &rv), "", "leaked on {reason}");
        rw.read_with(&rv, |ws, _| {
            assert_eq!(ws.workspace.composer.text, "1:1 secret");
        })
        .unwrap();
    }
    win.read_with(&vcx, |ws, _| {
        assert_eq!(ws.workspace.composer.text, "1:1 secret");
    })
    .unwrap();
}

fn drain_sends(
    rx: &mut tokio::sync::mpsc::UnboundedReceiver<Command>,
) -> Vec<(u64, serde_json::Value)> {
    std::iter::from_fn(|| rx.try_recv().ok())
        .filter_map(|c| match c {
            Command::Rpc {
                id, method, params, ..
            } if method == "groups.send" => Some((id, params)),
            _ => None,
        })
        .collect()
}

fn start_send_with_held_dictation(
    cx: &mut TestAppContext,
    room_id: &str,
) -> (
    WindowHandle<WingsWorkspace>,
    VisualTestContext,
    std::sync::Arc<RoomVoiceIo>,
    tokio::sync::mpsc::UnboundedReceiver<Command>,
    u64,
    String,
) {
    let (io, mut rx) = setup_env(cx);
    let (win, mut vcx) = spawn_window(cx, "team");
    open_room(&win, &mut vcx, "team", room_id);
    let _ = win.update(&mut vcx, |ws, _, cx| {
        ws.group_chats.active_room.as_mut().unwrap().draft = "first message".into();
        ws.group_chats
            .room_input()
            .unwrap()
            .update(cx, |i, cx| i.set_text("first message", cx));
        toggle_voice(ws, cx);
    });
    vcx.run_until_parked();
    io.push_audio(0, 3000);
    vcx.run_until_parked();
    let _ = win.update(&mut vcx, |ws, _, cx| {
        gc::set_test_live(true);
        assert!(gc::send_room_message_for_test(ws, cx));
    });
    vcx.run_until_parked();
    let sends = drain_sends(&mut rx);
    assert_eq!(sends.len(), 1, "expected exactly one initial send");
    assert_eq!(sends[0].1["payload"]["text"], "first message");
    let first_id = sends[0].0;
    let ev_id = sends[0].1["event_id"].as_str().unwrap().to_owned();

    // Stop-and-send while first send is in flight holds words without queuing a second send.
    let _ = win.update(&mut vcx, |ws, _, cx| finish_and_send(ws, cx));
    vcx.run_until_parked();
    let (_, done) = io.take_clip();
    let _ = done.try_send(WorkerOutcome::Done(Ok("hello from mic".into())));
    vcx.run_until_parked();
    let _ = win.update(&mut vcx, |ws, _, cx| {
        // Cannot start a brand-new dictation while sending is in flight.
        let before = io.opened.load(Ordering::SeqCst);
        toggle_voice(ws, cx);
        assert_eq!(io.opened.load(Ordering::SeqCst), before);
        // Second stop-and-send merges inline into held_dictation.
        assert!(gc::deliver_dictation(ws, "more", true, cx));
        // User also types ' P' while first send is in flight (separated by space per remainder_after_sent).
        ws.group_chats
            .room_input()
            .unwrap()
            .update(cx, |i, cx| i.set_text("first message P", cx));
        let r = ws.group_chats.active_room.as_ref().unwrap();
        assert_eq!(r.draft, "first message");
        assert_eq!(r.held_dictation, "hello from mic more");
    });
    (win, vcx, io, rx, first_id, ev_id)
}

#[gpui::test]
fn room_dictation_holds_words_without_sending_on_confirmed_failed_and_unconfirmed(
    cx: &mut TestAppContext,
) {
    // 1) Confirmed send: typed text + held words land in draft, NO second send.
    {
        let (win, mut vcx, _io, mut rx, first_id, ev_id) =
            start_send_with_held_dictation(cx, "r-ok");
        vcx.update(|_, cx| {
            cx.update_global::<Pcg, _>(|g, _| {
                g.0.event(Event::Result {
                    id: first_id,
                    result: Ok(json!({ "accepted": true, "client_event_id": ev_id })),
                })
            });
        });
        vcx.run_until_parked();
        assert!(
            drain_sends(&mut rx).is_empty(),
            "Stop-and-send while sending must not auto-send on confirm"
        );
        win.read_with(&vcx, |ws, cx| {
            let r = ws.group_chats.active_room.as_ref().unwrap();
            assert!(!r.sending);
            assert!(r.held_dictation.is_empty());
            assert!(r.held_draft.is_none());
            assert!(r.pending_send.is_none());
            assert_eq!(r.draft, "P hello from mic more");
            assert_eq!(
                ws.group_chats.room_input().unwrap().read(cx).text(),
                "P hello from mic more"
            );
        })
        .unwrap();
    }

    // 2) Failed (unadmitted) send: original restored to edit, typed+held preserved inline, NO second send.
    {
        let (win, mut vcx, _io, mut rx, first_id, _ev_id) =
            start_send_with_held_dictation(cx, "r-fail");
        vcx.update(|_, cx| {
            cx.update_global::<Pcg, _>(|g, _| {
                g.0.event(Event::Result {
                    id: first_id,
                    result: Err(format!("rejected{}", wings_protocol::api::ADMITTED_NOTHING)),
                })
            });
        });
        vcx.run_until_parked();
        assert!(
            drain_sends(&mut rx).is_empty(),
            "Stop-and-send while sending must not auto-send on failed send"
        );
        win.read_with(&vcx, |ws, cx| {
            let r = ws.group_chats.active_room.as_ref().unwrap();
            assert!(!r.sending);
            assert!(r.pending_send.is_none());
            assert!(r.held_dictation.is_empty());
            assert_eq!(r.draft, "first message");
            assert_eq!(
                ws.group_chats.room_input().unwrap().read(cx).text(),
                "first message"
            );
            assert_eq!(
                r.held_draft.as_ref().map(|h| h.text.as_str()),
                Some("P hello from mic more")
            );
        })
        .unwrap();
    }

    // 3) Unconfirmed send: pending_send kept, typed+held preserved inline without doubling, NO second send.
    {
        let (win, mut vcx, _io, mut rx, first_id, _ev_id) =
            start_send_with_held_dictation(cx, "r-unconf");
        vcx.update(|_, cx| {
            cx.update_global::<Pcg, _>(|g, _| {
                g.0.event(Event::Result {
                    id: first_id,
                    result: Err("connection reset".into()),
                })
            });
        });
        vcx.run_until_parked();
        assert!(
            drain_sends(&mut rx).is_empty(),
            "Stop-and-send while sending must not auto-send on unconfirmed send"
        );
        win.read_with(&vcx, |ws, _| {
            let r = ws.group_chats.active_room.as_ref().unwrap();
            assert!(!r.sending);
            assert!(r.pending_send.is_some());
            assert!(r.held_dictation.is_empty());
            assert_eq!(r.draft, "first message");
            assert_eq!(
                r.held_draft.as_ref().map(|h| h.text.as_str()),
                Some("P hello from mic more")
            );
        })
        .unwrap();
        // When the user later explicitly retries and confirms, held text lands once with no auto-send.
        let _ = win.update(&mut vcx, |ws, _, cx| {
            assert!(gc::send_room_message_for_test(ws, cx));
        });
        vcx.run_until_parked();
        let retries = drain_sends(&mut rx);
        assert_eq!(retries.len(), 1);
        let retry_ev = retries[0].1["event_id"].as_str().unwrap().to_owned();
        vcx.update(|_, cx| {
            cx.update_global::<Pcg, _>(|g, _| {
                g.0.event(Event::Result {
                    id: retries[0].0,
                    result: Ok(json!({ "accepted": true, "client_event_id": retry_ev })),
                })
            });
        });
        vcx.run_until_parked();
        assert!(drain_sends(&mut rx).is_empty());
        win.read_with(&vcx, |ws, _| {
            let r = ws.group_chats.active_room.as_ref().unwrap();
            assert_eq!(r.draft, "P hello from mic more");
            assert!(r.held_draft.is_none());
            assert!(r.held_dictation.is_empty());
        })
        .unwrap();
    }
    cx.update(|_| gc::set_test_live(false));
}

#[gpui::test]
fn room_dictation_stop_and_send_submits_when_idle(cx: &mut TestAppContext) {
    let (io, mut rx) = setup_env(cx);
    let (win, mut vcx) = spawn_window(cx, "team");
    open_room(&win, &mut vcx, "team", "r1");
    let _ = win.update(&mut vcx, |ws, w, cx| {
        gc::set_test_live(true);
        crate::keymap_run::run_menu(ws, "composer.dictate", w, cx);
    });
    vcx.run_until_parked();
    io.push_audio(0, 3500);
    vcx.run_until_parked();
    click_sel(&mut vcx, "room-dictation-send");
    let (_, done) = io.take_clip();
    let _ = done.try_send(WorkerOutcome::Done(Ok("ship it".into())));
    vcx.run_until_parked();
    let sends: Vec<serde_json::Value> = std::iter::from_fn(|| rx.try_recv().ok())
        .filter_map(|c| match c {
            Command::Rpc { method, params, .. } if method == "groups.send" => Some(params),
            _ => None,
        })
        .collect();
    assert_eq!(sends.len(), 1);
    assert_eq!(sends[0]["payload"]["text"], "ship it");
    win.read_with(&vcx, |ws, _| {
        assert_eq!(ws.workspace.composer.text, "1:1 secret");
    })
    .unwrap();
    let _ = win.update(&mut vcx, |_, _, _| gc::set_test_live(false));
}

#[gpui::test]
fn room_dictation_shares_single_microphone_across_windows(cx: &mut TestAppContext) {
    let (io, _rx) = setup_env(cx);
    let (w1, mut v1) = spawn_window(cx, "team");
    open_room(&w1, &mut v1, "team", "r1");
    let (w2, mut v2) = spawn_window(cx, "team");

    let _ = w1.update(&mut v1, |ws, _, cx| toggle_voice(ws, cx));
    v1.run_until_parked();
    assert_eq!(io.open_count(), 1);
    io.push_audio(0, 2500);
    v1.run_until_parked();

    // Window 2 starts 1:1 dictation -> takes the mic from Window 1's room.
    let _ = w2.update(&mut v2, |ws, _, cx| toggle_voice(ws, cx));
    v1.run_until_parked();
    v2.run_until_parked();
    assert_eq!(
        io.open_count(),
        1,
        "only one mic may be open across windows"
    );
    w1.read_with(&v1, |ws, _| {
        assert!(!ws.voice.is_recording());
    })
    .unwrap();
    w2.read_with(&v2, |ws, _| {
        assert!(ws.voice.is_recording());
        assert!(ws.workspace.composer.voice_active);
    })
    .unwrap();
}

#[path = "voice_room_seam_tests.rs"]
mod seam_tests;
