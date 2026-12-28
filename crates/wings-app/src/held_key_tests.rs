//! Mounted regression tests for held-key repeat leakage across overlay closes
//! (`heldkey` follow-up atop `focusreturn` `bb3c1f9e`).

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_channel::{Receiver, Sender};
use gpui::{
    Focusable, KeyDownEvent, KeyUpEvent, Keystroke, Modifiers, PlatformInput, TestAppContext,
    VisualTestContext, WindowHandle, px, size,
};
use serde_json::json;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_composer::ComposerInputEvent;
use wings_platform::audio_in::AudioInError;
use wings_platform::audio_out::Pcm;
use wings_protocol::api::Command;
use wings_protocol::core::{Client, Phase, Tab};
use wings_protocol::stt_stream::SttMode;
use wings_protocol::voice_prefs::VoicePrefs;
use wings_sidebar::group_chat_section::{GroupChatAction, GroupChatRow};
use wings_sidebar::project_model::ProjectRowModel;
use wings_transcript::model::{
    ClarifyCardModel, ClarifyQuestionItem, MessageRole, TranscriptAction, TranscriptMessage,
};

use crate::bootstrap::install_app_menus;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
use crate::voice_ctrl::WorkerOutcome;
use crate::voice_io::{Live, Route, VoiceIo, set_io};
use crate::voice_mic::{Mic, MicFrame};
use crate::workspace::{ConnectionMode, WingsWorkspace as Ws};
use crate::workspace_mutations::group_chat_glue::handle_group_action;
use crate::{RuntimeOptions, install_test_guards};

const ROOM_KEY: &str = "canonical:default:default:r1";
static ATTEMPT: AtomicU64 = AtomicU64::new(100);
pub(super) const PNG_1X1: &[u8] = &[
    137, 80, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 4, 0, 0,
    0, 181, 28, 12, 2, 0, 0, 0, 11, 73, 68, 65, 84, 120, 218, 99, 252, 255, 31, 0, 3, 3, 2, 0, 239,
    162, 167, 91, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
];

struct OpenHandle(Arc<AtomicUsize>);
impl Drop for OpenHandle {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

#[derive(Default)]
pub(super) struct StubVoiceIo {
    open: Arc<AtomicUsize>,
    mics: Mutex<Vec<Sender<MicFrame>>>,
    hold_open: std::sync::atomic::AtomicBool,
    waiting: Mutex<Vec<Sender<Result<Mic, AudioInError>>>>,
}

impl StubVoiceIo {
    pub(super) fn open_count(&self) -> usize {
        self.open.load(Ordering::SeqCst)
    }
    fn make_mic(&self) -> Mic {
        let (ftx, frx) = async_channel::unbounded();
        self.mics.lock().unwrap().push(ftx);
        self.open.fetch_add(1, Ordering::SeqCst);
        Mic::new(frx, OpenHandle(Arc::clone(&self.open)))
    }
}

impl VoiceIo for StubVoiceIo {
    fn refusal(&self) -> Option<AudioInError> {
        None
    }
    fn can_speak(&self) -> bool {
        false
    }
    fn open_mic(&self) -> Receiver<Result<Mic, AudioInError>> {
        let (tx, rx) = async_channel::bounded(1);
        if self.hold_open.load(Ordering::SeqCst) {
            self.waiting.lock().unwrap().push(tx);
        } else {
            let _ = tx.try_send(Ok(self.make_mic()));
        }
        rx
    }
    fn prefs(&self, _: Route) -> Receiver<VoicePrefs> {
        let (tx, rx) = async_channel::bounded(1);
        let _ = tx.try_send(VoicePrefs::default());
        rx
    }
    fn stream(&self, _: Route, _: SttMode, _: Sender<String>) -> Live {
        let (live, _i, _c, _d) = Live::new();
        live
    }
    fn transcribe(
        &self,
        _: Route,
        _: Pcm,
        _: Arc<std::sync::atomic::AtomicBool>,
    ) -> Receiver<WorkerOutcome> {
        let (tx, rx) = async_channel::bounded(1);
        let _ = tx.try_send(WorkerOutcome::Canceled);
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
        _: wings_protocol::voice_live::session::Engine,
        _: wings_protocol::voice_live::session::History,
    ) -> (
        std::sync::mpsc::Sender<wings_protocol::voice_live::line::Command>,
        Receiver<wings_protocol::voice_live::line::Signal>,
    ) {
        let (tx, _) = std::sync::mpsc::channel();
        let (_, rx) = async_channel::unbounded();
        (tx, rx)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BoxKind {
    Composer,
    Room,
    Edit,
    Clarify,
}

impl BoxKind {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Composer => "composer",
            Self::Room => "room",
            Self::Edit => "edit",
            Self::Clarify => "clarify",
        }
    }
}

pub(super) struct HkRig {
    pub(super) win: WindowHandle<Ws>,
    pub(super) vcx: VisualTestContext,
    pub(super) rx: UnboundedReceiver<Command>,
    pub(super) submits: Arc<AtomicUsize>,
    _subs: Vec<gpui::Subscription>,
    pub(super) voice_io: Option<Arc<StubVoiceIo>>,
}

impl HkRig {
    pub(super) fn open(
        cx: &mut TestAppContext,
        fixture: bool,
        with_voice: bool,
        busy: bool,
        approval: bool,
    ) -> Self {
        install_test_guards();
        let (tx, rx) = unbounded_channel();
        let mut c = Client::new(tx);
        c.connect(wings_protocol::api::Connection {
            url: "http://127.0.0.1:9".into(),
            profile: "default".into(),
            ..Default::default()
        });
        c.phase = Phase::Online;
        let mut tab = Tab::new(77);
        (tab.chat.id, tab.chat.stored) = ("s1".into(), "s1".into());
        tab.chat.push("user", "original prompt".into());
        tab.chat.push("assistant", "reply".into());
        tab.chat.busy = busy;
        if approval {
            tab.chat.ask(
                json!("p0"),
                Some(tab.chat.generation),
                true,
                json!({"command": "ls", "description": "list", "choices": ["once", "always", "deny"]}),
            );
        }
        (c.tabs, c.selected) = (vec![tab], 0);
        let opts = RuntimeOptions {
            fixture_mode: fixture,
            ..Default::default()
        };
        let voice_io = with_voice.then(|| Arc::new(StubVoiceIo::default()));
        cx.update(|cx| {
            register_globals(cx, opts.clone(), None);
            install_app_menus(cx);
            if let Some(io) = &voice_io {
                set_io(Arc::clone(io) as Arc<dyn VoiceIo>, cx);
            }
            cx.set_global(Pcg(c));
        });
        let mode = if fixture {
            ConnectionMode::Fixture
        } else {
            ConnectionMode::Connected
        };
        let win = cx.open_window(size(px(1280.0), px(900.0)), |_, cx| {
            let mut ws = LoadedWorkspace::empty(None);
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
            Ws::from_loaded(ws, mode, opts, cx)
        });
        let mut vcx = VisualTestContext::from_window(win.into(), cx);
        let submits = Arc::new(AtomicUsize::new(0));
        let subs = win
            .update(&mut vcx, |ws, w, cx| {
                ws.shell.show_tab_bar = true;
                ws.shell.sidebar_open = true;
                ws.project_client_now(cx);
                if !fixture {
                    ws.sync_from_client(w, cx);
                }
                ws.workspace.connection_id = "remote".into();
                ws.workspace
                    .sidebar
                    .cloud_connections
                    .insert("remote".into());
                ws.group_chats.sidebar.rooms.push(GroupChatRow {
                    key: ROOM_KEY.into(),
                    room_id: "r1".into(),
                    name: "Ops".into(),
                    member_count: 2,
                    is_canonical: true,
                    ..Default::default()
                });
                w.activate_window();
                let mut out = Vec::new();
                for inp in [&ws.composer_input, &ws.prompts.input, &ws.clarify_input] {
                    let s = Arc::clone(&submits);
                    out.push(cx.subscribe(inp, move |_, _, ev, _| {
                        if matches!(
                            ev,
                            ComposerInputEvent::Submit(_) | ComposerInputEvent::Queue(_)
                        ) {
                            s.fetch_add(1, Ordering::SeqCst);
                        }
                    }));
                }
                cx.notify();
                out
            })
            .expect("init");
        vcx.run_until_parked();
        let mut rig = Self {
            win,
            vcx,
            rx,
            submits,
            _subs: subs,
            voice_io,
        };
        rig.drain();
        rig
    }

    pub(super) fn with<R>(
        &mut self,
        f: impl FnOnce(&mut Ws, &mut gpui::Window, &mut gpui::Context<Ws>) -> R,
    ) -> R {
        let out = self.win.update(&mut self.vcx, f).expect("update");
        self.vcx.run_until_parked();
        out
    }

    pub(super) fn drain(&mut self) {
        while self.rx.try_recv().is_ok() {}
    }

    pub(super) fn sent_rpcs(&mut self) -> Vec<String> {
        std::iter::from_fn(|| self.rx.try_recv().ok())
            .filter_map(|cmd| match cmd {
                Command::Rpc { method, .. } => Some(method),
                _ => None,
            })
            .collect()
    }

    pub(super) fn key_down(&mut self, key: &str, key_char: Option<&str>, is_held: bool) {
        let ev = KeyDownEvent {
            keystroke: Keystroke {
                modifiers: Modifiers::none(),
                key: key.to_owned(),
                key_char: key_char.map(str::to_owned),
            },
            is_held,
            prefer_character_input: false,
        };
        let _ = self
            .vcx
            .update(|w, cx| w.dispatch_event(PlatformInput::KeyDown(ev), cx));
        self.vcx.run_until_parked();
    }

    pub(super) fn key_up(&mut self, key: &str, key_char: Option<&str>) {
        let ev = KeyUpEvent {
            keystroke: Keystroke {
                modifiers: Modifiers::none(),
                key: key.to_owned(),
                key_char: key_char.map(str::to_owned),
            },
        };
        let _ = self
            .vcx
            .update(|w, cx| w.dispatch_event(PlatformInput::KeyUp(ev), cx));
        self.vcx.run_until_parked();
    }

    pub(super) fn hold_sequence(
        &mut self,
        key: &str,
        key_char: Option<&str>,
        repeats: usize,
        park_each: bool,
    ) {
        self.key_down(key, key_char, false);
        for _ in 0..repeats {
            if park_each {
                self.key_down(key, key_char, true);
            } else {
                let ev = KeyDownEvent {
                    keystroke: Keystroke {
                        modifiers: Modifiers::none(),
                        key: key.to_owned(),
                        key_char: key_char.map(str::to_owned),
                    },
                    is_held: true,
                    prefer_character_input: false,
                };
                let _ = self
                    .vcx
                    .update(|w, cx| w.dispatch_event(PlatformInput::KeyDown(ev), cx));
            }
        }
        if !park_each {
            self.vcx.run_until_parked();
        }
        self.key_up(key, key_char);
    }

    pub(super) fn setup_box(&mut self, kind: BoxKind, draft: &str) {
        match kind {
            BoxKind::Composer => {
                self.with(|ws, w, cx| {
                    ws.group_chats.active_room = None;
                    ws.composer_input.update(cx, |i, cx| {
                        i.set_text(draft, cx);
                        i.set_cursor_offset(draft.len(), cx);
                    });
                    ws.workspace.composer.text = draft.into();
                    ws.focus_composer(w, cx);
                    cx.notify();
                });
            }
            BoxKind::Room => {
                self.with(|ws, w, cx| {
                    if ws.group_chats.active_room.is_none() {
                        handle_group_action(ws, GroupChatAction::OpenRoom(ROOM_KEY.into()), w, cx);
                    }
                    if let Some(r) = ws.group_chats.active_room.as_mut() {
                        r.journal_restored = true;
                        r.state_meta.loaded = true;
                        r.state_meta.pushes = true;
                        r.state_meta.context = Some(Default::default());
                        r.state_meta.driver_status =
                            serde_json::from_value(json!({ "running": true })).ok();
                        r.state_flight.reset();
                        r.log_flight.reset();
                        r.read_again = false;
                        r.loading = false;
                        r.room = serde_json::from_value(json!({
                            "room_id": "r1", "name": "Ops",
                            "members": [{ "member_id": "ada", "profile": "ada", "handle": "ada", "display_name": "Ada" }]
                        }))
                        .ok();
                    }
                    cx.notify();
                });
                let submits = Arc::clone(&self.submits);
                let sub = self.with(|ws, w, cx| {
                    let inp = ws.group_chats.room_input().expect("room input");
                    inp.update(cx, |i, cx| i.set_text(draft, cx));
                    if let Some(r) = ws.group_chats.active_room.as_mut() {
                        r.draft = draft.into();
                    }
                    let fh = inp.focus_handle(cx);
                    ws.workspace.composer.focused = false;
                    w.focus(&fh, cx);
                    cx.notify();
                    cx.subscribe(&inp, move |_, _, ev, _| {
                        if matches!(
                            ev,
                            ComposerInputEvent::Submit(_) | ComposerInputEvent::Queue(_)
                        ) {
                            submits.fetch_add(1, Ordering::SeqCst);
                        }
                    })
                });
                self._subs.push(sub);
            }
            BoxKind::Edit => {
                self.with(|ws, w, cx| {
                    let mid = ws
                        .workspace
                        .transcript
                        .messages
                        .iter()
                        .find(|m| m.role == MessageRole::User)
                        .expect("user msg")
                        .id
                        .clone();
                    ws.handle_transcript_action_in(TranscriptAction::OpenPrompt(mid), w, cx);
                    crate::prompt_glue::sync(ws, w, cx);
                    ws.prompts.input.update(cx, |i, cx| {
                        i.set_text(draft, cx);
                        cx.emit(ComposerInputEvent::Changed(draft.into()));
                    });
                    let fh = ws.prompts.input.focus_handle(cx);
                    w.focus(&fh, cx);
                    cx.notify();
                });
            }
            BoxKind::Clarify => {
                self.with(|ws, w, cx| {
                    ws.workspace.transcript.messages = vec![TranscriptMessage {
                        id: "m1".into(),
                        role: MessageRole::Assistant,
                        clarify: Some(ClarifyCardModel {
                            id: "c1".into(),
                            prompt: "Pick".into(),
                            questions: vec![ClarifyQuestionItem {
                                qid: "q1".into(),
                                question: "Details?".into(),
                                choices: Vec::new(),
                                multi_select: false,
                            }],
                        }),
                        ..Default::default()
                    }]
                    .into();
                    ws.handle_transcript_action_in(
                        TranscriptAction::FocusClarifyInput("c1".into(), "q1".into()),
                        w,
                        cx,
                    );
                    ws.clarify_input.update(cx, |i, cx| {
                        i.set_text(draft, cx);
                        cx.emit(ComposerInputEvent::Changed(draft.into()));
                    });
                    let fh = ws.clarify_input.focus_handle(cx);
                    w.focus(&fh, cx);
                    cx.notify();
                });
            }
        }
        self.with(|_, _, cx| cx.notify());
        self.submits.store(0, Ordering::SeqCst);
        self.drain();
    }

    pub(super) fn box_text(&mut self, kind: BoxKind) -> String {
        self.with(|ws, _, cx| match kind {
            BoxKind::Composer => ws.composer_input.read(cx).text().to_owned(),
            BoxKind::Room => ws
                .group_chats
                .room_input()
                .map(|i| i.read(cx).text().to_owned())
                .unwrap_or_default(),
            BoxKind::Edit => ws.prompts.input.read(cx).text().to_owned(),
            BoxKind::Clarify => ws.clarify_input.read(cx).text().to_owned(),
        })
    }

    pub(super) fn open_free_tier(&mut self) {
        let attempt = ATTEMPT.fetch_add(1, Ordering::Relaxed);
        let payload = json!({
            "type": "free_tier.challenge", "profile": "default",
            "payload": { "type": "browser", "url": "https://portal.nousresearch.com/challenge/abc#interactive", "required": true, "attempt": attempt }
        });
        wings_webview::guards::opt_in_recording_backend();
        self.with(|ws, w, cx| crate::free_tier_check::from_event(ws, &payload, w, cx));
        self.vcx
            .executor()
            .advance_clock(Duration::from_millis(600));
        self.vcx.run_until_parked();
        assert!(self.with(|ws, _, _| ws.live.free_tier_check.is_shown()));
    }

    pub(super) fn close(mut self) {
        self.vcx.update(|w, _| w.remove_window());
        self.vcx.run_until_parked();
    }
}

#[path = "held_key_cases_tests.rs"]
mod cases;
#[gpui::test]
fn dictation_releases_the_microphone_on_settings(cx: &mut TestAppContext) {
    let mut rig = HkRig::open(cx, false, true, false, false);
    rig.with(|ws, w, cx| ws.restore_root_focus(Some(w), cx));
    rig.vcx.simulate_keystrokes("ctrl-shift-d");
    rig.vcx.run_until_parked();
    let io = Arc::clone(rig.voice_io.as_ref().unwrap());
    assert_eq!(io.open_count(), 1);
    rig.vcx.simulate_keystrokes("secondary-,");
    rig.vcx.run_until_parked();
    assert_eq!(
        rig.with(|ws, _, _| ws.shell.active_nav),
        wings_shell::model::NavDestination::Settings
    );
    assert_eq!(io.open_count(), 0, "Settings left a hidden microphone open");
    rig.close();
    assert_eq!(io.open_count(), 0);
}

#[gpui::test]
fn held_escape_while_mic_opens_does_not_dismiss_find_or_stop_reply(cx: &mut TestAppContext) {
    let mut rig = HkRig::open(cx, false, true, true, false);
    let io = Arc::clone(rig.voice_io.as_ref().unwrap());
    io.hold_open.store(true, Ordering::SeqCst);
    rig.with(|ws, w, cx| {
        ws.workspace.transcript.find.open = true;
        ws.restore_root_focus(Some(w), cx);
        crate::keymap_run::run_menu(ws, "composer.dictate", w, cx);
    });
    assert!(
        rig.with(|ws, _, _| ws.voice.capturing() && !ws.voice.is_recording()),
        "expected microphone to be starting, not yet recording"
    );
    rig.drain();
    rig.hold_sequence("escape", None, 3, true);
    let rpcs = rig.sent_rpcs();
    assert!(
        !rig.with(|ws, _, _| ws.voice.capturing()),
        "first Escape must cancel the opening microphone"
    );
    assert!(
        rig.with(|ws, _, _| ws.workspace.transcript.find.open),
        "held Escape repeat closed the find bar after canceling the opening mic"
    );
    assert!(
        !rpcs.iter().any(|m| m.contains("interrupt")
            || m.contains("cancel")
            || m.contains("abort")
            || m.contains("stop")),
        "held Escape repeat stopped the running reply after canceling opening mic: {rpcs:?}"
    );
    // Late mic reply after cancel must be discarded.
    if let Some(late) = io.waiting.lock().unwrap().pop() {
        let _ = late.try_send(Ok(io.make_mic()));
        rig.vcx.run_until_parked();
    }
    assert_eq!(io.open_count(), 0);
    // Fresh Escapes after release close find first, then stop the running reply.
    rig.key_down("escape", None, false);
    rig.key_up("escape", None);
    assert!(!rig.with(|ws, _, _| ws.workspace.transcript.find.open));
    rig.key_down("escape", None, false);
    rig.key_up("escape", None);
    let after = rig.sent_rpcs();
    assert!(
        after.iter().any(|m| m.contains("interrupt")),
        "fresh Escape after release must still stop the running reply: {after:?}"
    );
    rig.close();
}
