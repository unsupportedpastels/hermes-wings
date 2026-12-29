//! Mounted focus-return audit & regression tests across all entries in
//! `menu_gate::WORKSPACE_SURFACES` (57) and `menu_gate::WINDOW_SURFACES` (3),
//! plus nested overlays, gone openers, no focus stealing on cross-field click,
//! background windows, and approval-card Enter/Escape reachability.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use gpui::{
    BorrowAppContext, Context, Focusable, Keystroke, Modifiers, MouseButton, MouseDownEvent,
    MouseUpEvent, Pixels, Point, TestAppContext, VisualTestContext, Window, WindowHandle, px, size,
};
use serde_json::json;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_composer::model::EffortLevel;
use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::core::{Phase, Tab};
use wings_shell::model::NavDestination;
use wings_sidebar::group_chat_section::{GroupChatAction, GroupChatRow};
use wings_sidebar::model::SidebarAction;
use wings_sidebar::project_model::ProjectRowModel;
use wings_transcript::mermaid::close_diagram_modal;

use super::*;
use crate::bootstrap::install_app_menus;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
use crate::workspace::ConnectionMode;
use crate::workspace_mutations::group_chat_glue::handle_group_action;
use crate::{RuntimeOptions, install_test_guards};

#[path = "focus_return_matrix_tests.rs"]
mod matrix;
#[path = "focus_return_scenarios_tests.rs"]
mod scenarios;

#[path = "keyboard_matrix_tests.rs"]
mod keyboard_matrix;
#[path = "page_focus_tests.rs"]
mod page_focus;

pub(super) const PNG_1X1: &[u8] = &[
    137, 80, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 4, 0, 0,
    0, 181, 28, 12, 2, 0, 0, 0, 11, 73, 68, 65, 84, 120, 218, 99, 252, 255, 31, 0, 3, 3, 2, 0, 239,
    162, 167, 91, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
];

pub(super) const ROOM_KEY: &str = "canonical:default:default:r1";
pub(super) static ATTEMPT: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Origin {
    Composer,
    Chat,
    SidebarSearch,
    Room,
}

impl Origin {
    pub(super) const ALL: [Self; 4] = [Self::Composer, Self::Chat, Self::SidebarSearch, Self::Room];
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Composer => "composer",
            Self::Chat => "chat",
            Self::SidebarSearch => "search",
            Self::Room => "room",
        }
    }
}

pub(super) struct FrRig {
    pub(super) win: WindowHandle<Ws>,
    pub(super) vcx: VisualTestContext,
    pub(super) rx: UnboundedReceiver<Command>,
}

impl FrRig {
    pub(super) fn open(cx: &mut TestAppContext, with_approval: bool) -> Self {
        install_test_guards();
        let _ = close_diagram_modal();
        let _ = wings_transcript::embed_state::dismiss_menu();
        let (tx, rx) = unbounded_channel();
        let mut c = wings_protocol::core::Client::new(tx);
        c.connect(Connection {
            url: "http://127.0.0.1:9".into(),
            profile: "default".into(),
            ..Default::default()
        });
        c.phase = Phase::Online;
        let mut tab = Tab::new(77);
        (tab.chat.id, tab.chat.stored) = ("s1".into(), "s1".into());
        tab.chat.push("user", "go".into());
        tab.chat.push("assistant", "second answer".into());
        if with_approval {
            tab.chat.ask(
                json!("p0"),
                Some(tab.chat.generation),
                true,
                json!({"command": "ls", "description": "list", "choices": ["once", "session", "always", "deny"]}),
            );
        }
        (c.tabs, c.selected) = (vec![tab], 0);
        let opts = RuntimeOptions::default();
        cx.update(|cx| {
            register_globals(cx, opts.clone(), None);
            install_app_menus(cx);
            cx.set_global(Pcg(c));
        });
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
            Ws::from_loaded(ws, ConnectionMode::Connected, opts, cx)
        });
        let mut vcx = VisualTestContext::from_window(win.into(), cx);
        win.update(&mut vcx, |ws, w, cx| {
            ws.shell.show_tab_bar = true;
            ws.shell.sidebar_open = true;
            ws.project_client_now(cx);
            ws.sync_from_client(w, cx);
            ws.workspace.composer.effort_levels = vec![EffortLevel::Low, EffortLevel::High];
            ws.group_chats.sidebar.rooms.push(GroupChatRow {
                key: ROOM_KEY.into(),
                room_id: "r1".into(),
                name: "Ops".into(),
                member_count: 2,
                is_canonical: true,
                ..Default::default()
            });
            w.activate_window();
            ws.focus_composer(w, cx);
            cx.notify();
        })
        .expect("init");
        vcx.run_until_parked();
        let mut rig = Self { win, vcx, rx };
        rig.drain();
        rig
    }

    /// Every dialog stays live but reads nothing: a thread that answers a request may wake
    /// GPUI's test clock at any moment, and the test then fails by chance.
    pub(super) fn go_offline(&mut self) {
        self.with(|ws, _, _| {
            let client = ws.secondary.upstream().shared_client();
            client.write().unwrap().take();
        });
    }

    pub(super) fn with<R>(
        &mut self,
        f: impl FnOnce(&mut Ws, &mut Window, &mut Context<Ws>) -> R,
    ) -> R {
        let out = self.win.update(&mut self.vcx, f).expect("update");
        self.vcx.run_until_parked();
        out
    }

    pub(super) fn key(&mut self, spec: &str) {
        let os = self.vcx.update(|_, cx| cx.platform_info().os);
        let mut ks = Keystroke::parse_with_os(spec, os).expect("ks");
        if spec.len() == 1 && spec.is_ascii() && ks.key_char.is_none() {
            ks.key_char = Some(spec.to_owned());
        }
        self.vcx.dispatch_keystroke(self.win.into(), ks);
        self.vcx.run_until_parked();
    }

    pub(super) fn click_at(&mut self, p: Point<Pixels>) {
        self.vcx.simulate_mouse_move(p, None, Modifiers::none());
        self.vcx.simulate_event(MouseDownEvent {
            button: MouseButton::Left,
            position: p,
            modifiers: Modifiers::none(),
            click_count: 1,
            first_mouse: false,
        });
        self.vcx.simulate_event(MouseUpEvent {
            button: MouseButton::Left,
            position: p,
            modifiers: Modifiers::none(),
            click_count: 1,
        });
        self.vcx.run_until_parked();
    }

    pub(super) fn drain(&mut self) {
        while self.rx.try_recv().is_ok() {}
    }

    pub(super) fn approval_replied(&mut self) -> Option<String> {
        std::iter::from_fn(|| self.rx.try_recv().ok()).find_map(|cmd| match cmd {
            Command::Rpc { method, params, .. } if method == "approval.respond" => {
                Some(params["response"].as_str().unwrap_or("?").to_owned())
            }
            Command::Reply { id, result, .. } if id == json!("p0") => Some(format!("{result:?}")),
            _ => None,
        })
    }

    pub(super) fn set_origin(&mut self, origin: Origin) {
        self.with(|ws, w, cx| {
            ws.shell.active_nav = NavDestination::Chats;
            ws.shell.sidebar_open = true;
            match origin {
                Origin::Composer => {
                    ws.group_chats.active_room = None;
                    ws.workspace.sidebar.apply(SidebarAction::BlurSearch);
                    ws.workspace.sidebar.search_open = false;
                    ws.workspace.sidebar.search_query.clear();
                    ws.composer_input.update(cx, |i, cx| {
                        i.set_text("abcd", cx);
                        i.set_cursor_offset(2, cx);
                    });
                    ws.workspace.composer.text = "abcd".into();
                    ws.focus_composer(w, cx);
                }
                Origin::Chat => {
                    ws.group_chats.active_room = None;
                    ws.workspace.sidebar.apply(SidebarAction::BlurSearch);
                    ws.workspace.sidebar.search_open = false;
                    ws.workspace.sidebar.search_query.clear();
                    ws.composer_input.update(cx, |i, cx| i.clear(cx));
                    ws.workspace.composer.text.clear();
                    ws.workspace.composer.focused = false;
                    ws.restore_root_focus(Some(w), cx);
                }
                Origin::SidebarSearch => {
                    ws.group_chats.active_room = None;
                    ws.composer_input.update(cx, |i, cx| i.set_text("keep", cx));
                    ws.workspace.composer.text = "keep".into();
                    ws.workspace.sidebar.search_open = true;
                    ws.workspace.sidebar.search_query = "find".into();
                    ws.workspace.sidebar.search_focused = true;
                    ws.workspace.composer.focused = false;
                    crate::chat_search::sync_for_render_in(ws, w, cx);
                    if let Some(inp) = ws.live.chat_searches.input() {
                        inp.update(cx, |i, cx| {
                            i.set_text("find", cx);
                            i.set_cursor_offset(2, cx);
                        });
                        let fh = inp.focus_handle(cx);
                        w.focus(&fh, cx);
                    }
                }
                Origin::Room => {
                    ws.workspace.sidebar.apply(SidebarAction::BlurSearch);
                    ws.workspace.sidebar.search_open = false;
                    ws.workspace.sidebar.search_query.clear();
                    ws.composer_input.update(cx, |i, cx| i.set_text("keep", cx));
                    ws.workspace.composer.text = "keep".into();
                    if ws.group_chats.active_room.is_none() {
                        handle_group_action(ws, GroupChatAction::OpenRoom(ROOM_KEY.into()), w, cx);
                    }
                    if let Some(room) = ws.group_chats.active_room.as_mut() {
                        room.journal_restored = true;
                        room.state_meta.loaded = true;
                        room.state_meta.pushes = true;
                        room.state_meta.context = Some(Default::default());
                        room.state_meta.driver_status =
                            serde_json::from_value(json!({ "running": true })).ok();
                        room.state_flight.reset();
                        room.log_flight.reset();
                        room.read_again = false;
                        room.last_poll_at = Some(std::time::Instant::now());
                        room.loading = false;
                        if room.room.is_none() {
                            room.room = serde_json::from_value(json!({
                                "room_id": "r1", "name": "Ops",
                                "members": [{ "member_id": "ada", "profile": "ada", "handle": "ada", "display_name": "Ada" }]
                            }))
                            .ok();
                        }
                        if room.events.is_empty()
                            && let Ok(ev) = serde_json::from_value(json!({
                                "seq": 1, "event_id": "e1", "room_id": "r1",
                                "kind": "message.user", "actor": { "kind": "user", "id": "u1" },
                                "payload": { "text": "room answer" }
                            }))
                        {
                            room.events.push(ev);
                            room.last_seq = 1;
                        }
                    }
                }
            }
            cx.notify();
        });
        if origin == Origin::Room {
            self.with(|ws, w, cx| {
                let inp = ws.group_chats.room_input().expect("room input");
                inp.update(cx, |i, cx| {
                    i.set_text("hiya", cx);
                    i.set_cursor_offset(2, cx);
                });
                let fh = inp.focus_handle(cx);
                ws.workspace.composer.focused = false;
                w.focus(&fh, cx);
                cx.notify();
            });
        }
        // Extra frame ensures `last_focused` / dispatch tree reflect the chosen origin.
        self.with(|_, _, cx| cx.notify());
    }

    pub(super) fn focus_name(&mut self) -> String {
        self.with(|ws, w, cx| {
            let Some(f) = w.focused(cx) else {
                return "none".into();
            };
            if f == ws.focus {
                return "root".into();
            }
            if f == ws.composer_input.focus_handle(cx) {
                return "composer".into();
            }
            if ws
                .group_chats
                .room_input()
                .is_some_and(|i| i.focus_handle(cx) == f)
            {
                return "room".into();
            }
            if ws
                .live
                .chat_searches
                .input()
                .is_some_and(|i| i.focus_handle(cx) == f)
            {
                return "search".into();
            }
            if f == ws.rename_input.focus_handle(cx) {
                return "rename".into();
            }
            if f == ws.find.input.focus_handle(cx) {
                return "find".into();
            }
            if wings_sidebar::is_search_toggle_focused(w, cx) {
                return "search_toggle".into();
            }
            let rend = f.is_rendered(w);
            format!("other(tab={},rend={rend})", f.tab_stop)
        })
    }

    pub(super) fn check_typing_at_origin(&mut self, origin: Origin) -> (bool, String) {
        let before_focus = self.focus_name();
        match origin {
            Origin::Composer => {
                let caret = self.with(|ws, _, cx| ws.composer_input.read(cx).cursor_offset());
                self.key("X");
                let txt = self.with(|ws, _, cx| ws.composer_input.read(cx).text().to_owned());
                let ok = before_focus == "composer" && caret == 2 && txt == "abXcd";
                (ok, format!("foc={before_focus} c={caret} txt={txt:?}"))
            }
            Origin::Chat => {
                let ok = before_focus == "root"
                    || before_focus.starts_with("other(")
                    || before_focus == "search_toggle";
                self.key("x");
                let txt = self.with(|ws, _, cx| ws.composer_input.read(cx).text().to_owned());
                (ok && txt == "x", format!("foc={before_focus} txt={txt:?}"))
            }
            Origin::SidebarSearch => {
                let (caret, sf) = self.with(|ws, _, cx| {
                    let c = ws
                        .live
                        .chat_searches
                        .input()
                        .map_or(99, |i| i.read(cx).cursor_offset());
                    (c, ws.workspace.sidebar.search_focused)
                });
                self.key("X");
                let (stxt, ctxt) = self.with(|ws, _, cx| {
                    let s = ws
                        .live
                        .chat_searches
                        .input()
                        .map(|i| i.read(cx).text().to_owned())
                        .unwrap_or_default();
                    (s, ws.composer_input.read(cx).text().to_owned())
                });
                let ok = before_focus == "search"
                    && sf
                    && caret == 2
                    && stxt == "fiXnd"
                    && ctxt == "keep";
                (
                    ok,
                    format!("foc={before_focus} sf={sf} c={caret} s={stxt:?} comp={ctxt:?}"),
                )
            }
            Origin::Room => {
                let caret = self.with(|ws, _, cx| {
                    ws.group_chats
                        .room_input()
                        .map_or(99, |i| i.read(cx).cursor_offset())
                });
                self.key("X");
                let (rtxt, ctxt) = self.with(|ws, _, cx| {
                    let r = ws
                        .group_chats
                        .room_input()
                        .map(|i| i.read(cx).text().to_owned())
                        .unwrap_or_default();
                    (r, ws.composer_input.read(cx).text().to_owned())
                });
                let ok = before_focus == "room" && caret == 2 && rtxt == "hiXya" && ctxt == "keep";
                (
                    ok,
                    format!("foc={before_focus} c={caret} r={rtxt:?} comp={ctxt:?}"),
                )
            }
        }
    }

    pub(super) fn open_free_tier(&mut self) {
        let attempt = ATTEMPT.fetch_add(1, Ordering::Relaxed);
        let page = "https://portal.nousresearch.com/challenge/abc#interactive";
        let payload = json!({
            "type": "free_tier.challenge",
            "profile": "default",
            "payload": { "type": "browser", "url": page, "required": true, "attempt": attempt }
        });
        wings_webview::guards::opt_in_recording_backend();
        self.with(|ws, w, cx| {
            crate::free_tier_check::from_event(ws, &payload, w, cx);
        });
        self.vcx
            .executor()
            .advance_clock(Duration::from_millis(600));
        self.vcx.run_until_parked();
        assert!(
            self.with(|ws, _, _| ws.live.free_tier_check.is_shown()),
            "free_tier_check should be shown"
        );
    }

    pub(super) fn open_secret_prompt(&mut self) -> bool {
        let id = ATTEMPT.fetch_add(1, Ordering::Relaxed);
        self.with(|_, w, cx| {
            cx.update_global::<Pcg, _>(|g, _| {
                g.0.event(Event::Request {
                    id: json!(format!("pw-{id}")),
                    method: "sudo".into(),
                    params: json!({"session_id": "s1", "command": "apt update"}),
                });
            });
            w.refresh();
            cx.notify();
        });
        self.with(|ws, _, _| ws.live.secret_prompts.is_open())
    }

    pub(super) fn close(mut self) {
        let _ = close_diagram_modal();
        let _ = wings_transcript::embed_state::dismiss_menu();
        self.vcx.update(|w, _| w.remove_window());
        self.vcx.run_until_parked();
    }
}

#[gpui::test]
fn focus_return_audit_part1(cx: &mut TestAppContext) {
    matrix::run_full_audit(cx, 0..29);
}

#[gpui::test]
fn focus_return_audit_part2(cx: &mut TestAppContext) {
    matrix::run_full_audit(cx, 29..60);
}
