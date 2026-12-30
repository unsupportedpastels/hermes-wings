//! Mounted overlap, restoration, focus/scroll, geometry, two-window, and
//! `NativeView`-hole hit-test checks for native web surfaces against
//! `WORKSPACE_SURFACES`, `WINDOW_SURFACES`, `device_consent`, and toasts.

#[path = "overlay_cover_extra_tests.rs"]
mod extra;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    AppContext, BorrowAppContext, Bounds, Context, Entity, Focusable, Hitbox, HitboxBehavior,
    IntoElement, Keystroke, Modifiers, ParentElement, Pixels, Render, Styled, TestAppContext,
    VisualTestContext, Window, WindowHandle, canvas, div, point, px, size,
};
use serde_json::json;
use tokio::sync::mpsc::unbounded_channel;
use wings_composer::attach_menu::AttachAction;
use wings_composer::model::{ComposerMenu, StatusMenu, StatusMenuKind};
use wings_protocol::api::Connection;
use wings_protocol::core::{Client, Phase, Tab};
use wings_protocol::url_embeds::detect_embed;
use wings_shell::chip_menu::ChipMenuKind;
use wings_shell::model::{EmptyPlace, NavDestination, ShellAction, TabSubmenu, ToastTone};
use wings_sidebar::model::{AgentCardModel, ContextSubmenu, SidebarAction};
use wings_sidebar::project_model::ProjectRowModel;
use wings_transcript::approval_state::{ApprovalMenu, ApprovalUiAction};
use wings_transcript::embed_state::{EmbedAction, EmbedMode, update_embed_state};
use wings_transcript::model::{AttachmentImage, AttachmentImageFormat, TranscriptAction};
use wings_ui::field_menu::{self, FieldMenuState};
use wings_webview::plugin_overlay::{OverlayVisibility, RecordingOverlayLayer};
use wings_webview::{
    BrowserHost, LoadRefused, NavState, RecordingWebView, SecondarySurface, WebViewBackend,
    WebViewConfig, WebViewHost,
};

use super::*;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::{ProtocolClientGlobal as Pcg, WebViewHostGlobal, register_globals};
use crate::notif_items::MEET_HERMES_ID;
use crate::right_panel::RightPanelState;
use crate::workspace::ConnectionMode;
use crate::workspace_actions::browser_pane::{OpenLinkOutcome, open_link_with};
use crate::workspace_actions::session_actions::image_lightbox;
use crate::{RuntimeOptions, install_test_guards};

const PNG_1X1: &[u8] = &[
    137, 80, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 4, 0, 0,
    0, 181, 28, 12, 2, 0, 0, 0, 11, 73, 68, 65, 84, 120, 218, 99, 252, 255, 31, 0, 3, 3, 2, 0, 239,
    162, 167, 91, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
];

#[derive(Default, Clone)]
pub(super) struct VisLog(
    pub(super) Rc<RefCell<Vec<bool>>>,
    pub(super) Rc<Cell<Option<Bounds<Pixels>>>>,
);

impl VisLog {
    pub(super) fn last(&self) -> Option<bool> {
        self.0.borrow().last().copied()
    }
    pub(super) fn clear(&self) {
        self.0.borrow_mut().clear();
    }
    pub(super) fn saw_false(&self) -> bool {
        self.0.borrow().iter().any(|&v| !v)
    }
}

pub(super) struct Spy(pub(super) RecordingWebView, pub(super) VisLog);

macro_rules! fwd_spy {
    () => {};
    (fn $n:ident(&self $(, $a:ident: $t:ty)*) $(-> $r:ty)?; $($rest:tt)*) => {
        fn $n(&self $(, $a: $t)*) $(-> $r)? { self.0.$n($($a),*) } fwd_spy!($($rest)*);
    };
    (fn $n:ident(&mut self $(, $a:ident: $t:ty)*) $(-> $r:ty)?; $($rest:tt)*) => {
        fn $n(&mut self $(, $a: $t)*) $(-> $r)? { self.0.$n($($a),*) } fwd_spy!($($rest)*);
    };
}

impl WebViewBackend for Spy {
    fwd_spy! {
        fn load_url(&mut self, u: &str) -> Result<(), LoadRefused>;
        fn load_file(&mut self, p: &str) -> Result<(), LoadRefused>;
        fn load_html(&mut self, h: &str);
        fn set_inspectable(&mut self, on: bool);
        fn go_back(&mut self);
        fn go_forward(&mut self);
        fn reload(&mut self);
        fn stop(&mut self);
        fn nav_state(&self) -> NavState;
        fn file_pin(&self) -> Option<wings_webview::policy::FilePin>;
        fn partition(&self) -> String;
        fn evaluate_script(&mut self, s: &str, d: Box<dyn FnOnce(Result<String, String>)>);
    }
    fn sync_bounds(&mut self, b: Option<Bounds<Pixels>>, _s: f32) {
        self.1.1.set(b);
    }
    fn set_visible(&mut self, v: bool) {
        self.1.0.borrow_mut().push(v);
    }
}

/// Inserts a non-blocking hitbox during normal prepaint (before `prepaint_deferred_draws`)
/// at a target rectangle so `Hitbox::is_hovered_at` mirrors `Window::hit_test_native_view`
/// (`gpui-0.3.0/src/window/native_view.rs:321-330`) with zero `unsafe`.
pub(super) struct ProbeRoot {
    pub(super) ws: Entity<Ws>,
    pub(super) target: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(super) hitbox: Rc<RefCell<Option<Hitbox>>>,
}

impl Render for ProbeRoot {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let (target, slot) = (Rc::clone(&self.target), Rc::clone(&self.hitbox));
        let probe = canvas(
            move |_, window, _| {
                *slot.borrow_mut() = target
                    .get()
                    .map(|b| window.insert_hitbox(b, HitboxBehavior::Normal));
            },
            |_, _, _, _| {},
        )
        .size_0();
        div().size_full().child(self.ws.clone()).child(probe)
    }
}

fn seed_client(cx: &mut TestAppContext, opts: &RuntimeOptions) {
    let (tx, rx) = unbounded_channel();
    std::mem::forget(rx);
    let mut c = Client::new(tx);
    c.connect(Connection {
        url: "https://gateway.invalid".into(),
        profile: "default".into(),
        ..Default::default()
    });
    c.phase = Phase::Online;
    let mut tab = Tab::new(77);
    (tab.chat.id, tab.chat.stored) = ("s1".into(), "s1".into());
    for i in 0..30 {
        tab.chat.push(
            if i % 2 == 0 { "user" } else { "assistant" },
            format!("line {i} hello world with enough text to scroll"),
        );
    }
    tab.chat.ask(
        json!("p0"),
        Some(tab.chat.generation),
        true,
        json!({"command": "ls", "description": "list", "choices": ["once", "session", "always", "deny"]}),
    );
    (c.tabs, c.selected) = (vec![tab], 0);
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        cx.set_global(Pcg(c));
    });
}

fn seed_workspace(ws: &mut Ws, w: &mut Window, cx: &mut Context<Ws>) {
    w.activate_window();
    ws.project_client_now(cx);
    ws.gateway_url = Some("https://gateway.invalid".into());
    ws.shell.sidebar_open = true;
    ws.shell.status_bar_open = true;
    ws.shell.status_bar.context_used = Some(10_000);
    ws.workspace.sidebar.agents = vec![
        AgentCardModel {
            profile: "default".into(),
            display_name: "Default".into(),
            selected: true,
            ..Default::default()
        },
        AgentCardModel {
            profile: "alt".into(),
            display_name: "Alt".into(),
            ..Default::default()
        },
    ];
    ws.workspace.sidebar.projects.push(ProjectRowModel {
        id: "p1".into(),
        name: "Proj".into(),
        ..Default::default()
    });
    ws.workspace.transcript.attachment_images.insert(
        "img-1".into(),
        AttachmentImage {
            format: AttachmentImageFormat::Png,
            bytes: Arc::from(PNG_1X1),
        },
    );
    cx.notify();
}

pub(super) fn open_win(
    cx: &mut TestAppContext,
    w_px: f32,
    init_globals: bool,
) -> (WindowHandle<Ws>, VisualTestContext, String) {
    install_test_guards();
    let opts = RuntimeOptions::default();
    if init_globals {
        seed_client(cx, &opts);
    }
    let mut loaded = LoadedWorkspace::empty(None);
    loaded.connection_id = "default".into();
    loaded.active_profile = "default".into();
    loaded.is_online = true;
    let win = cx.open_window(size(px(w_px), px(800.0)), |_, cx| {
        Ws::from_loaded(loaded, ConnectionMode::Connected, opts, cx)
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    vcx.run_until_parked();
    let tab_id = win
        .update(&mut vcx, |ws, w, cx| {
            seed_workspace(ws, w, cx);
            ws.shell
                .tabs
                .first()
                .map(|t| t.id.clone())
                .unwrap_or_else(|| "s1".into())
        })
        .unwrap();
    vcx.run_until_parked();
    (win, vcx, tab_id)
}

pub(super) fn open_probe_win(
    cx: &mut TestAppContext,
    w_px: f32,
) -> (
    WindowHandle<ProbeRoot>,
    Entity<Ws>,
    VisualTestContext,
    String,
) {
    install_test_guards();
    let opts = RuntimeOptions::default();
    seed_client(cx, &opts);
    let mut loaded = LoadedWorkspace::empty(None);
    loaded.connection_id = "default".into();
    loaded.active_profile = "default".into();
    loaded.is_online = true;
    let target = Rc::new(Cell::new(None));
    let hitbox = Rc::new(RefCell::new(None));
    let (tc, hc) = (Rc::clone(&target), Rc::clone(&hitbox));
    let win = cx.open_window(size(px(w_px), px(800.0)), |_, cx| {
        let ws = cx.new(|cx| Ws::from_loaded(loaded, ConnectionMode::Connected, opts, cx));
        ProbeRoot {
            ws,
            target: tc,
            hitbox: hc,
        }
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    vcx.run_until_parked();
    let ws = win.read_with(&vcx, |r, _| r.ws.clone()).unwrap();
    let tab_id = win
        .update(&mut vcx, |_, w, cx| {
            ws.update(cx, |ws, cx| {
                seed_workspace(ws, w, cx);
                ws.shell
                    .tabs
                    .first()
                    .map(|t| t.id.clone())
                    .unwrap_or_else(|| "s1".into())
            })
        })
        .unwrap();
    vcx.run_until_parked();
    (win, ws, vcx, tab_id)
}

pub(super) fn draw<V: Render + 'static>(win: WindowHandle<V>, vcx: &mut VisualTestContext) {
    let _ = win.update(vcx, |_, _, cx| cx.notify());
    vcx.run_until_parked();
    let _ = vcx.refresh();
    vcx.run_until_parked();
}

pub(super) fn close_win<V: 'static>(win: WindowHandle<V>, mut vcx: VisualTestContext) {
    let _ = vcx.update_window(win.into(), |_, w, _| w.remove_window());
    vcx.run_until_parked();
}

pub(super) fn toggle_overlay(
    ws: &mut Ws,
    w: &mut Window,
    cx: &mut Context<Ws>,
    tab_id: &str,
    name: &str,
    on: bool,
) {
    let at_edge = point(px(260.0), px(120.0));
    let at_mid = point(px(560.0), px(220.0));
    match name {
        "composer.open_menu" => {
            ws.workspace.composer.open_menu = if on {
                ComposerMenu::Model
            } else {
                ComposerMenu::None
            };
        }
        "composer.completion" => ws.workspace.composer.completion_open = on,
        "composer.status_menu" => {
            ws.workspace.composer.status_ui.menu = on.then_some(StatusMenu {
                kind: StatusMenuKind::Git,
                at: Some(at_mid),
            });
        }
        "sidebar.context_menu" => {
            if on {
                ws.handle_sidebar_action(
                    SidebarAction::OpenContextMenu {
                        session_id: "s1".into(),
                        pinned: false,
                        anchor: at_edge,
                    },
                    w,
                    cx,
                );
            } else {
                ws.workspace.sidebar.context_menu = None;
            }
        }
        "sidebar.active_submenu" => {
            ws.workspace.sidebar.active_submenu = on.then_some(ContextSubmenu::Appearance);
        }
        "sidebar.fleet_menu" => {
            ws.workspace.sidebar.fleet.menu_chat = on.then(|| ("a".into(), "c".into()));
        }
        "sidebar.gateway_menu" => {
            if on {
                ws.workspace.sidebar.apply(SidebarAction::OpenGatewayMenu {
                    connection_id: None,
                    anchor: at_edge,
                });
            } else {
                ws.workspace.sidebar.gateway_menu = None;
            }
        }
        "sidebar.project_menu_any" => {
            ws.workspace.sidebar.project_menu = on.then(|| "p1".into());
        }
        "sidebar.filter_menu" => ws.workspace.sidebar.filter.menu_open = on,
        "group_chats.sidebar_menu" => {
            ws.group_chats.sidebar.menu_room_id = on.then(|| "r1".into());
        }
        "switcher" => ws.switcher.set_open_for_test(on),
        "shell.command_palette" => ws.shell.command_palette_open = on,
        "shell.notifications" => ws.shell.notifications_open = on,
        "shell.status_bar_menu" => ws.shell.status_bar_menu = on.then_some((100.0, 100.0)),
        "shell.chip_menu" => {
            if on {
                crate::status_menu::open(ws, ChipMenuKind::Workspace, (500.0, 740.0), w, cx);
                ws.shell.status_bar_menu = None;
            } else {
                crate::status_menu::close(ws, w, cx);
            }
        }
        "shell.chip_menu_paired" => {
            if on {
                crate::status_menu::open(ws, ChipMenuKind::Workspace, (500.0, 740.0), w, cx);
            } else {
                crate::status_menu::close(ws, w, cx);
            }
        }
        "shell.context_usage_panel" => {
            if on {
                ws.shell.status_bar_open = true;
                ws.shell.hidden_items.remove("context-usage");
                ws.shell.status_bar.context_used = Some(10_000);
                ws.shell.status_bar.context_max = Some(100_000);
            }
            ws.shell.context_usage_panel = on.then_some((500.0, 740.0));
        }
        "shell.tab_menu" => ws.shell.tab_menu_open = on,
        "shell.tab_context_menu" => {
            if on {
                ws.handle_shell_action(
                    ShellAction::OpenTabMenu(tab_id.into(), Some((500.0, 40.0))),
                    w,
                    cx,
                );
            } else {
                ws.shell.tab_context_menu = None;
            }
        }
        "shell.tab_chat" => ws.shell.tab_chat.open = on.then_some(TabSubmenu::Color),
        "shell.empty_menu" => {
            ws.shell.empty_menu = on.then_some((EmptyPlace::Chrome, 560.0, 220.0));
        }
        "overview.more_menu" => ws.workspace.overview.more_open = on,
        "right_panel.files_menu" => {
            if on {
                RightPanelState::open_menu_for_test(ws, "files", point(px(900.0), px(120.0)), cx);
            } else {
                ws.browser_pane.tools.dismiss_menus();
            }
        }
        "browser_pane.more_menu" => {
            ws.browser_pane.extras.more_menu = on.then_some(point(px(1100.0), px(40.0)));
        }
        "live.chip_menu" => ws.live.chip_menu = on,
        "image_lightbox" => {
            if on {
                let _ = image_lightbox::try_open(ws, "img-1", Some(w), cx);
            } else {
                image_lightbox::close(ws, Some(w), cx);
            }
        }
        "image_lightbox.menu" => {
            if on {
                crate::image_context_menu::open(ws, "img-1", "a.png", at_mid, cx);
            } else {
                ws.image_lightbox.menu = None;
            }
        }
        "approval_ui.menu" => {
            ws.workspace.transcript.approval_ui.menu = on.then(|| {
                let card = ws
                    .workspace
                    .transcript
                    .messages
                    .iter()
                    .find_map(|m| m.approval.as_ref().map(|a| a.id.clone()))
                    .unwrap_or_else(|| "p0".into());
                ApprovalMenu {
                    card,
                    selected: None,
                }
            });
        }
        "approval_ui.confirm" => {
            if on {
                let card = ws
                    .workspace
                    .transcript
                    .messages
                    .iter()
                    .find_map(|m| m.approval.as_ref().map(|a| a.id.clone()))
                    .unwrap_or_else(|| "p0".into());
                ws.handle_transcript_action_in(
                    TranscriptAction::ApprovalUi(ApprovalUiAction::AskAlways(card)),
                    w,
                    cx,
                );
            } else {
                ws.workspace.transcript.approval_ui.confirm = None;
            }
        }
        "transcript.embed_menu" => {
            wings_transcript::embed_state::set_menu(on.then_some("embed-1"), w);
        }
        "rename_modal" => {
            if on {
                ws.begin_rename_session("s1", w, cx);
            } else {
                ws.cancel_rename_session(Some(w), cx);
            }
        }
        "delete_modal" => {
            if on {
                ws.begin_delete_session("s1", w, cx);
            } else {
                ws.cancel_delete_session(Some(w), cx);
            }
        }
        "group_chats.create" => {
            if on {
                gc::open_create_dialog(ws, Some(w), cx);
            } else {
                ws.group_chats.create = None;
            }
        }
        "composer.modal" => {
            if on {
                ws.handle_attach_action(AttachAction::OpenUrl, Some(w), cx);
            } else {
                ws.workspace.composer.menu_ui.modal = ComposerModal::None;
            }
        }
        "shell.guidance" => {
            if on {
                let _ = ws.open_guidance(MEET_HERMES_ID, w, cx);
            } else {
                ws.close_guidance(cx);
            }
        }
        "live.error_report" => {
            if on {
                crate::error_report::open(ws, "boom".into(), Some(w), cx);
            } else {
                ws.live.error_report.dialog = None;
            }
        }
        "live.folder_picker" if on => crate::folder_picker::open(ws, None, w, cx),
        "live.folder_picker" => ws.live.folder_picker = None,
        "live.layout_editor" | "live.layout_zone_editor" if !on => ws.live.layout_editor = None,
        "live.layout_editor" => crate::layout_editor::open(ws, w, cx),
        "live.layout_zone_editor" => {
            crate::layout_editor::open(ws, w, cx);
            crate::layout_editor::open_zone_editor(ws, w, cx);
        }
        "transcript.reaction_picker" => {
            wings_transcript::set_reaction_picker_open("msg-0-react", on, w, cx);
        }
        "ui.field_menu" => {
            if on {
                let fh = ws.find.input.focus_handle(cx);
                field_menu::open(
                    FieldMenuState {
                        position: at_mid,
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
            } else {
                field_menu::dismiss(w, cx);
            }
        }
        "device_consent" => {
            if on {
                crate::device_page::open(ws, "default", w, cx);
            } else {
                ws.live.secret_prompts.device = Default::default();
            }
        }
        "toasts_need_room" => {
            if on {
                ws.push_toast("notice", None, ToastTone::Neutral);
            } else {
                ws.shell.toasts.clear();
            }
        }
        other => panic!("unknown overlay {other}"),
    }
    cx.notify();
}

pub(super) fn is_overlay_open(ws: &Ws, w: &Window, cx: &App, name: &str) -> bool {
    match name {
        "shell.chip_menu_paired" => ws.shell.open_chip_menu().is_some(),
        "device_consent" => crate::device_consent::is_shown(ws, cx),
        "toasts_need_room" => ws.shell.toasts_need_room(),
        "composer.completion" => ws.workspace.composer.completion_open,
        "right_panel.files_menu" => ws.browser_pane.tools.has_any_menu(),
        _ => WORKSPACE_SURFACES
            .iter()
            .find(|e| e.name == name)
            .map(|e| (e.is_open)(ws))
            .or_else(|| {
                WINDOW_SURFACES
                    .iter()
                    .find(|e| e.name == name)
                    .map(|e| (e.is_open)(ws, w, cx))
            })
            .unwrap_or_else(|| panic!("no predicate for {name}")),
    }
}

const OVERLAY_LIST: &[&str] = &[
    "composer.open_menu",
    "composer.completion",
    "composer.status_menu",
    "sidebar.context_menu",
    "sidebar.active_submenu",
    "sidebar.fleet_menu",
    "sidebar.gateway_menu",
    "sidebar.project_menu_any",
    "sidebar.filter_menu",
    "group_chats.sidebar_menu",
    "switcher",
    "shell.command_palette",
    "shell.notifications",
    "shell.status_bar_menu",
    "shell.chip_menu_paired",
    "shell.context_usage_panel",
    "shell.tab_menu",
    "shell.tab_context_menu",
    "shell.tab_chat",
    "shell.empty_menu",
    "overview.more_menu",
    "right_panel.files_menu",
    "browser_pane.more_menu",
    "live.chip_menu",
    "image_lightbox",
    "image_lightbox.menu",
    "approval_ui.menu",
    "approval_ui.confirm",
    "transcript.embed_menu",
    "rename_modal",
    "delete_modal",
    "group_chats.create",
    "composer.modal",
    "shell.guidance",
    "live.error_report",
    "live.folder_picker",
    "live.layout_editor",
    "live.layout_zone_editor",
    "transcript.reaction_picker",
    "ui.field_menu",
    "device_consent",
];

#[gpui::test]
fn overlay_cover_plugin_overlay_kind_a(cx: &mut TestAppContext) {
    let (win, mut vcx, tab_id) = open_win(cx, 1200.0, true);
    let layer = RecordingOverlayLayer::default();
    let layer_ref = layer.clone();
    let os = cx.update(|cx| cx.platform_info().os);
    win.update(&mut vcx, |ws, w, cx| {
        crate::plugin_overlay::attach(ws, Box::new(layer), Rc::new(|_| {}), cx);
        crate::plugin_overlay::handle_message(
            ws,
            r#"{"type":"demand","used":true,"activity":true}"#,
            w,
            cx,
        );
        crate::plugin_overlay::handle_message(
            ws,
            r#"{"type":"regions","regions":[[10,10,30,30]]}"#,
            w,
            cx,
        );
        ws.transcript_scroll.set_offset(point(px(0.0), px(-120.0)));
        ws.focus_composer(w, cx);
        cx.notify();
    })
    .unwrap();
    draw(win, &mut vcx);
    assert_eq!(layer_ref.0.borrow().visibility, OverlayVisibility::Shown);
    let scroll_before = win
        .read_with(&vcx, |ws, _| ws.transcript_scroll.offset())
        .unwrap();
    let now = Instant::now();

    let mut failed = Vec::new();
    let mut not_opened = Vec::new();
    for &name in OVERLAY_LIST {
        win.update(&mut vcx, |ws, w, cx| {
            toggle_overlay(ws, w, cx, &tab_id, name, true)
        })
        .unwrap();
        draw(win, &mut vcx);
        let opened = win
            .update(&mut vcx, |ws, w, cx| is_overlay_open(ws, w, cx, name))
            .unwrap();
        if !opened {
            not_opened.push(name);
            continue;
        }
        let vis = layer_ref.0.borrow().visibility;
        let covered = vis != OverlayVisibility::Shown;
        let press_blocked = !layer_ref.press(20.0, 20.0, now);
        win.update(&mut vcx, |ws, w, cx| {
            toggle_overlay(ws, w, cx, &tab_id, name, false)
        })
        .unwrap();
        draw(win, &mut vcx);
        let restored = layer_ref.0.borrow().visibility == OverlayVisibility::Shown;
        if !(covered && press_blocked && restored) {
            eprintln!("FAIL_A plugin_overlay {name} vis={vis:?} p={press_blocked} r={restored}");
            failed.push(format!("{name}(vis={vis:?},r={restored})"));
        }
    }

    // `sidebar.new_session_picker` (window-scoped picker) via real click.
    if let Some(trig) = vcx.debug_bounds("portal-new-session-picker") {
        vcx.simulate_click(trig.center(), Modifiers::none());
        draw(win, &mut vcx);
        let opened = win
            .update(&mut vcx, |_, w, cx| {
                wings_sidebar::is_new_session_picker_open(w, cx)
            })
            .unwrap();
        assert!(opened, "new session picker should open");
        let covered = layer_ref.0.borrow().visibility == OverlayVisibility::Covered;
        vcx.dispatch_keystroke(win.into(), Keystroke::parse_with_os("escape", os).unwrap());
        draw(win, &mut vcx);
        let restored = layer_ref.0.borrow().visibility == OverlayVisibility::Shown;
        if !(covered && restored) {
            eprintln!("FAIL_A plugin_overlay sidebar.new_session_picker c={covered} r={restored}");
            failed.push(format!(
                "sidebar.new_session_picker(c={covered},r={restored})"
            ));
        }
    }

    // Switcher pending (220ms hold-reveal) stays covered on plugin_overlay.
    win.update(&mut vcx, |ws, _, cx| {
        ws.switcher.set_pending_for_test(true);
        cx.notify();
    })
    .unwrap();
    draw(win, &mut vcx);
    assert_eq!(
        layer_ref.0.borrow().visibility,
        OverlayVisibility::Covered,
        "pending switcher"
    );
    win.update(&mut vcx, |ws, _, cx| {
        ws.switcher.set_pending_for_test(false);
        cx.notify();
    })
    .unwrap();
    draw(win, &mut vcx);

    // Toasts must NOT cover chat.overlay (anti-flicker).
    win.update(&mut vcx, |ws, w, cx| {
        toggle_overlay(ws, w, cx, &tab_id, "toasts_need_room", true)
    })
    .unwrap();
    draw(win, &mut vcx);
    assert_eq!(
        layer_ref.0.borrow().visibility,
        OverlayVisibility::Shown,
        "toast must not hide chat.overlay"
    );
    win.update(&mut vcx, |ws, w, cx| {
        toggle_overlay(ws, w, cx, &tab_id, "toasts_need_room", false)
    })
    .unwrap();
    draw(win, &mut vcx);

    // Scroll & composer focus preserved across command palette Escape.
    win.update(&mut vcx, |ws, w, cx| {
        ws.focus_composer(w, cx);
        ws.shell.command_palette_open = true;
        cx.notify();
    })
    .unwrap();
    draw(win, &mut vcx);
    assert_eq!(layer_ref.0.borrow().visibility, OverlayVisibility::Covered);
    vcx.dispatch_keystroke(win.into(), Keystroke::parse_with_os("escape", os).unwrap());
    draw(win, &mut vcx);
    assert_eq!(layer_ref.0.borrow().visibility, OverlayVisibility::Shown);
    let scroll_after = win
        .read_with(&vcx, |ws, _| ws.transcript_scroll.offset())
        .unwrap();
    assert_eq!(scroll_before, scroll_after, "scroll offset preserved");
    let focused_after = win
        .update(&mut vcx, |ws, w, cx| {
            ws.composer_input.focus_handle(cx).is_focused(w)
        })
        .unwrap();
    assert!(focused_after, "composer focus preserved after Escape");

    // Sidebar non-overlap (no flicker): wide docked sidebar (360px + 48px rail = 408px),
    // anchor at x=16 (16+320=336 <= 408) stays Shown; anchor at x=260 covers.
    win.update(&mut vcx, |ws, w, cx| {
        ws.shell.sidebar_width = 360.0;
        ws.handle_sidebar_action(
            SidebarAction::OpenContextMenu {
                session_id: "s1".into(),
                pinned: false,
                anchor: point(px(16.0), px(120.0)),
            },
            w,
            cx,
        );
        cx.notify();
    })
    .unwrap();
    draw(win, &mut vcx);
    let left_clear = layer_ref.0.borrow().visibility == OverlayVisibility::Shown;
    if !left_clear {
        eprintln!("FAIL_A plugin_overlay sidebar.context_menu_far_left_flicker");
        failed.push("sidebar.context_menu_far_left_flicker".into());
    }
    win.update(&mut vcx, |ws, _, cx| {
        ws.workspace.sidebar.context_menu = None;
        ws.shell.sidebar_width = 260.0;
        cx.notify();
    })
    .unwrap();
    draw(win, &mut vcx);

    close_win(win, vcx);
    eprintln!("SUMMARY_A_OVERLAY not_opened={not_opened:?} failed={failed:?}");
    assert!(
        not_opened.is_empty(),
        "overlays failed to open: {not_opened:?}"
    );
    assert!(failed.is_empty(), "plugin_overlay gaps: {failed:?}");
}
