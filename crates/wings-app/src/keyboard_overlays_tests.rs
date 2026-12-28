//! Reuse real window/surface openers. A surface can be present without being a
//! blocker: completion is inline; the approval menu/dialog own their own keys.
use super::*;
use wings_platform::services::{DeviceAsk, DeviceView};
use wings_shell::model::ShellAction;

const KEYS: &[&str] = &[
    "enter",
    "escape",
    "cmd-enter",
    "ctrl-enter",
    "cmd-escape",
    "space",
    "tab",
    "left",
    "right",
    "up",
    "down",
    "cmd-.",
    "ctrl-.",
];

fn clear_http_client(rig: &mut FrRig) {
    // Keep every overlay and its keyboard handlers live, but clear the shared
    // HTTP client so Enter/Space (delete_modal, rename_modal, folder_picker,
    // sidebar/right-panel/status-card actions, etc.) cannot spawn a real REST
    // worker thread that wakes GPUI's single-thread test scheduler.
    rig.with(|ws, _, _| {
        ws.secondary
            .upstream()
            .shared_client()
            .write()
            .unwrap()
            .take();
    });
}

fn open_offline(cx: &mut TestAppContext, with_approval: bool) -> FrRig {
    let mut rig = FrRig::open(cx, with_approval);
    clear_http_client(&mut rig);
    rig
}

fn waiting(cx: &mut TestAppContext, kind: &str, name: &str) -> FrRig {
    let mut rig = open_offline(cx, false);
    // A replay snapshot replaces the question queue. Ask in its generation.
    if name == "composer.detached_hold" {
        matrix::seed_for_surface(&mut rig, name);
    }
    let payload = match kind {
        "command" => json!({"command":"ls", "choices":["once","session","always","deny"]}),
        "folder" => {
            json!({"kind":"access", "path":"/synthetic", "access":"read_write", "choices":["once","always","deny"]})
        }
        "site" => {
            json!({"kind":"network", "host":"test.invalid", "choices":["once","always","deny"]})
        }
        "clarify" => json!({"question":"Proceed?", "choices":["One","Two"]}),
        _ => unreachable!(),
    };
    rig.with(|ws, w, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            let chat = &mut g.0.tabs[0].chat;
            chat.busy = true;
            chat.ask(
                json!("p0"),
                Some(chat.generation),
                kind != "clarify",
                payload,
            );
        });
        crate::device_consent::show(
            DeviceView {
                asks: vec![DeviceAsk {
                    key: ATTEMPT.fetch_add(1, Ordering::Relaxed),
                    slot: 0,
                    machine: "https://test.invalid".into(),
                    profile: Some("default".into()),
                    session: "s1".into(),
                    summary: "synthetic".into(),
                }],
                machine: Some("https://test.invalid".into()),
                ..Default::default()
            },
            cx,
        );
        ws.project_client_now(cx);
        ws.sync_from_client(w, cx);
        cx.notify();
    });
    assert!(rig.vcx.debug_bounds("device-consent-card").is_some());
    assert!(
        rig.with(|ws, _, _| ws.workspace.transcript.messages.iter().any(|m| {
            if kind == "clarify" {
                m.clarify.is_some()
            } else {
                m.approval
                    .as_ref()
                    .is_some_and(|a| !a.waiting && a.asks_in_turn() == (kind == "command"))
            }
        })),
        "{kind}"
    );
    rig
}

fn show_cover(rig: &mut FrRig, name: &str) {
    let origin = if name.starts_with("group_chats.room_") || name == "room" {
        Origin::Room
    } else {
        Origin::Chat
    };
    if name != "composer.detached_hold" {
        matrix::seed_for_surface(rig, name);
    }
    rig.set_origin(origin);
    clear_http_client(rig);
    match name {
        "room" => assert!(rig.with(|ws, _, _| ws.group_chats.active_room.is_some())),
        "page" | "plugin" => rig.with(|ws, w, cx| {
            if name == "page" {
                ws.navigate_to(NavDestination::Settings, std::time::Instant::now(), w, cx);
                assert_eq!(ws.shell.active_nav, NavDestination::Settings);
            } else {
                ws.handle_shell_action(ShellAction::OpenPluginRoute("/board".into()), w, cx);
                assert!(ws.shell.active_plugin_route.is_some());
            }
        }),
        "composer.completion" => {
            rig.with(|ws, w, cx| {
                ws.focus_composer(w, cx);
                ws.composer_input.update(cx, |i, cx| i.set_text("/", cx));
                ws.workspace.composer.text = "/".into();
                ws.workspace.composer.completion_open = true;
                cx.notify();
            });
            assert!(matrix::is_surface_open(rig, name));
        }
        _ => {
            let open = match name {
                "composer.open_menu_non_voice" => "composer.open_menu",
                "sidebar.project_menu_any" => "sidebar.project_menu_visible",
                _ => name,
            };
            assert!(matrix::open_surface(rig, open, origin), "open {name}");
            if name == "approval_ui.menu" {
                // Actual opening has no highlighted decision; arrow keys highlight one.
                rig.with(|ws, _, cx| {
                    ws.workspace
                        .transcript
                        .approval_ui
                        .menu
                        .as_mut()
                        .unwrap()
                        .selected = None;
                    cx.notify();
                });
            }
            assert!(matrix::is_surface_open(rig, name), "missing {name}");
        }
    }
    clear_http_client(rig);
}

fn effects(rig: &mut FrRig) -> Vec<String> {
    std::iter::from_fn(|| rig.rx.try_recv().ok())
        .filter_map(|cmd| match cmd {
            Command::Rpc { method, .. }
                if matches!(
                    method.as_str(),
                    "approval.respond"
                        | "clarify.respond"
                        | "session.interrupt"
                        | "prompt.submit"
                        | "prompt.queue"
                        | "prompt.steer"
                ) =>
            {
                Some(method)
            }
            Command::Reply { id, .. } => Some(format!("reply:{id}")),
            _ => None,
        })
        .collect()
}

fn still_open(rig: &mut FrRig, name: &str) -> bool {
    match name {
        "room" => rig.with(|ws, _, _| ws.group_chats.active_room.is_some()),
        "page" => rig.with(|ws, _, _| ws.shell.active_nav == NavDestination::Settings),
        "plugin" => rig.with(|ws, _, _| ws.shell.active_plugin_route.is_some()),
        _ => matrix::is_surface_open(rig, name),
    }
}

// Delivery while a surface is already open exercises the other ordering: a
// question can become visible after the key target has taken focus. A hidden
// chat still retains a chat-scoped prompt in the client.
fn setup(cx: &mut TestAppContext, kind: &str, name: &str) -> FrRig {
    let queued = kind == "clarify" && name.starts_with("approval_ui.");
    let nested = queued || matches!(kind, "secret" | "always");
    let mut rig = waiting(cx, if nested { "command" } else { kind }, name);
    if queued {
        // Only the front question projects; the approval owns these two surfaces.
        rig.with(|ws, _, cx| {
            cx.update_global::<Pcg, _>(|g, _| {
                let chat = &mut g.0.tabs[0].chat;
                chat.ask(
                    json!("q1"),
                    Some(chat.generation),
                    false,
                    json!({"question":"Next?","choices":["Yes","No"]}),
                );
                assert_eq!(chat.questions.len(), 2);
            });
            ws.project_client_now(cx);
            cx.notify();
        });
    }
    show_cover(&mut rig, name);
    if kind == "secret" && name != "live.secret_prompts" {
        let visible = rig.open_secret_prompt();
        assert!(
            visible || rig.with(|_, _, cx| cx.global::<Pcg>().0.secret_prompts().count() == 1),
            "secret lost at {name}"
        );
    }
    if kind == "always" && name != "approval_ui.confirm" {
        // A menu hands off to the dialog. The image viewer and Always cannot
        // coexist; the viewer closes on the handoff (image_lightbox::clear_if_stale).
        assert!(
            matrix::open_surface(&mut rig, "approval_ui.confirm", Origin::Chat),
            "confirm on {name}"
        );
    }
    rig
}

fn needs_reopen(rig: &mut FrRig, kind: &str, name: &str) -> bool {
    match kind {
        "always" => !matrix::is_surface_open(rig, "approval_ui.confirm"),
        "secret" => rig.with(|_, _, cx| cx.global::<Pcg>().0.secret_prompts().count() == 0),
        _ => !still_open(rig, name),
    }
}

fn sweep(cx: &mut TestAppContext, kind: &str, dialogs: bool) {
    let mut checked = 0;
    let mut failures = Vec::new();
    let mut in_dialogs = false;
    for name in matrix::ALL_REGISTRY_NAMES
        .iter()
        .copied()
        .chain(["room", "page", "plugin"])
    {
        in_dialogs |= name == "first_run";
        if in_dialogs != dialogs {
            continue;
        }
        let pending = if kind == "clarify" && name.starts_with("approval_ui.") {
            2
        } else {
            1
        };
        let mut rig = setup(cx, kind, name);
        for &key in KEYS {
            // Keep one workspace for navigation, but never type a test key into a
            // dismissed surface, a submenu or a newly selected menu choice.
            if key == "escape"
                || key == "cmd-enter"
                || key == "space"
                || needs_reopen(&mut rig, kind, name)
            {
                rig.close();
                rig = setup(cx, kind, name);
            }
            rig.drain();
            clear_http_client(&mut rig);
            rig.vcx.update(|w, cx| {
                down(w, cx, key, false);
            });
            rig.vcx.run_until_parked();
            let first = effects(&mut rig);
            let state = |ws: &mut Ws, w: &mut Window, cx: &mut Context<Ws>| {
                (
                    crate::focus_return::open_blocking_mask(ws, w, cx),
                    ws.shell.active_nav,
                )
            };
            let before_repeat = rig.with(state);
            if matches!(
                key,
                "enter" | "escape" | "space" | "cmd-enter" | "ctrl-enter" | "cmd-escape"
            ) {
                rig.vcx.update(|w, cx| {
                    down(w, cx, key, true);
                });
                rig.vcx.run_until_parked();
                if rig.with(state) != before_repeat {
                    failures.push(format!("{kind}/{name}/{key} repeat switched a layer"));
                }
            }
            rig.vcx.update(|w, cx| up(w, cx, key));
            rig.vcx.run_until_parked();
            let repeats = effects(&mut rig);
            let intact = rig.with(|ws, _, cx| {
                let c = &cx.global::<Pcg>().0;
                c.tabs.iter().any(|t| {
                    t.chat.id == "s1"
                        && t.chat.questions.len() == pending
                        && c.device_waits_of(t).count() == 1
                }) && ws.workspace.transcript.approval_ui.denying.is_none()
                    && ws.workspace.transcript.approval_ui.sent.is_none()
                    && ws.clarify_slot.cursor.is_none()
                    && ws.clarify_slot.target.is_none()
                    && ws.workspace.transcript.clarify_selections.is_empty()
            });
            let refusal = (name == "live.secret_prompts"
                || (kind == "secret"
                    && !matches!(
                        name,
                        "image_lightbox"
                            | "image_lightbox.menu"
                            | "first_run"
                            | "open_failed"
                            | "transcript.mermaid_modal"
                            | "shell.command_palette"
                            | "switcher"
                    )))
                && matches!(
                    key,
                    "escape" | "cmd-escape" | "enter" | "cmd-enter" | "ctrl-enter"
                )
                && first.len() == 1
                && first[0].starts_with("reply:");
            if !intact || (!first.is_empty() && !refusal) || !repeats.is_empty() {
                failures.push(format!(
                    "{kind}/{name}/{key} intact={intact} first={first:?} repeats={repeats:?}"
                ));
            }
            checked += 1;
        }
        rig.close();
        eprintln!(
            "matrix {kind} {name} checked={checked} errors={}",
            failures.len()
        );
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[gpui::test]
fn always_dialogs(cx: &mut TestAppContext) {
    sweep(cx, "always", true);
}
#[gpui::test]
fn always_menus(cx: &mut TestAppContext) {
    sweep(cx, "always", false);
}
#[gpui::test]
fn secret_dialogs(cx: &mut TestAppContext) {
    sweep(cx, "secret", true);
}
#[gpui::test]
fn secret_menus(cx: &mut TestAppContext) {
    sweep(cx, "secret", false);
}
#[gpui::test]
fn command_dialogs(cx: &mut TestAppContext) {
    sweep(cx, "command", true);
}
#[gpui::test]
fn command_menus(cx: &mut TestAppContext) {
    sweep(cx, "command", false);
}
#[gpui::test]
fn clarify_dialogs(cx: &mut TestAppContext) {
    sweep(cx, "clarify", true);
}
#[gpui::test]
fn clarify_menus(cx: &mut TestAppContext) {
    sweep(cx, "clarify", false);
}
#[gpui::test]
fn site_dialogs(cx: &mut TestAppContext) {
    sweep(cx, "site", true);
}
#[gpui::test]
fn site_menus(cx: &mut TestAppContext) {
    sweep(cx, "site", false);
}
#[gpui::test]
fn folder_dialogs(cx: &mut TestAppContext) {
    sweep(cx, "folder", true);
}
#[gpui::test]
fn folder_menus(cx: &mut TestAppContext) {
    sweep(cx, "folder", false);
}
#[gpui::test]
fn incoming_secret_behind_an_image_cannot_be_refused_by_dismissing_the_image(
    cx: &mut TestAppContext,
) {
    for key in ["escape", "enter", "cmd-enter", "ctrl-enter", "cmd-escape"] {
        let mut rig = open_offline(cx, true);
        rig.set_origin(Origin::Chat);
        assert!(matrix::open_surface(
            &mut rig,
            "image_lightbox",
            Origin::Chat
        ));
        assert!(rig.open_secret_prompt());
        assert!(matrix::is_surface_open(&mut rig, "image_lightbox"));
        rig.drain();
        rig.key(key);
        let sent = effects(&mut rig);
        assert!(sent.is_empty(), "{key} while viewing image: {sent:?}");
        assert!(matrix::is_surface_open(&mut rig, "live.secret_prompts"));
        if key == "escape" {
            assert!(!matrix::is_surface_open(&mut rig, "image_lightbox"));
            rig.key("escape");
            assert_eq!(effects(&mut rig).len(), 1);
            assert!(!matrix::is_surface_open(&mut rig, "live.secret_prompts"));
        }
        rig.close();
    }
}
#[gpui::test]
fn dialog_yields_no_shortcut_to_the_workspace(cx: &mut TestAppContext) {
    use crate::keymap::{Keymap, binding_source};
    use crate::keymap_glue::{register_test_hook, set_stored, with_keymap};
    use std::sync::{OnceLock, atomic::AtomicUsize};
    static IDS: OnceLock<Vec<String>> = OnceLock::new();
    static RUNS: AtomicUsize = AtomicUsize::new(0);
    let mut rig = open_offline(cx, true);
    rig.set_origin(Origin::Chat);
    let ids = IDS.get_or_init(|| Keymap::default().ids());
    let bindings = rig.with(|_, _, cx| {
        for id in ids {
            register_test_hook(
                id,
                |_, _, _| {
                    RUNS.fetch_add(1, Ordering::Relaxed);
                    true
                },
                cx,
            );
        }
        with_keymap(cx, |m| {
            ids.iter()
                .flat_map(|id| m.combos(id))
                .collect::<std::collections::BTreeSet<_>>()
        })
    });
    assert!(matrix::open_surface(
        &mut rig,
        "approval_ui.confirm",
        Origin::Chat
    ));
    rig.drain();
    for combo in &bindings {
        // Plain Enter belongs to the dialog. Test that separately last.
        if combo != "enter" {
            rig.key(&binding_source(combo));
            assert_eq!(RUNS.load(Ordering::Relaxed), 0, "{combo}");
            assert!(
                matrix::is_surface_open(&mut rig, "approval_ui.confirm"),
                "{combo}"
            );
        }
    }
    for id in ids {
        let stored = json!({ (id): ["mod+alt+y"] }).to_string();
        rig.with(|_, _, cx| {
            set_stored(Some(&stored), cx);
            assert_eq!(
                with_keymap(cx, |m| m.actions_for("mod+alt+y")),
                [id.as_str()]
            );
        });
        rig.key("secondary-alt-y");
        assert_eq!(RUNS.load(Ordering::Relaxed), 0, "{id}");
        assert!(
            matrix::is_surface_open(&mut rig, "approval_ui.confirm"),
            "{id}"
        );
    }
    rig.key("enter");
    assert!(!matrix::is_surface_open(&mut rig, "approval_ui.confirm"));
    assert!(effects(&mut rig).is_empty());
    rig.with(|_, _, cx| set_stored(None, cx));
    rig.key("secondary-b");
    assert_eq!(RUNS.swap(0, Ordering::Relaxed), 1);
    eprintln!(
        "keyboard: {} default combos, {} individually rebound actions",
        bindings.len(),
        ids.len()
    );
    rig.close();
}
#[gpui::test]
fn same_update_open_and_close_dont_route_repeats_to_the_card(cx: &mut TestAppContext) {
    for key in [
        "enter",
        "escape",
        "space",
        "cmd-enter",
        "ctrl-enter",
        "cmd-escape",
    ] {
        let mut rig = open_offline(cx, true);
        rig.set_origin(Origin::Chat);
        rig.drain();
        rig.vcx.update(|w, cx| {
            let root = w.root::<Ws>().flatten().unwrap();
            root.update(cx, |ws, cx| {
                ws.shell.notifications_open = true;
                cx.notify();
            });
            down(w, cx, key, false);
            root.update(cx, |ws, cx| {
                if key == "escape" {
                    assert!(!ws.shell.notifications_open);
                }
                ws.shell.notifications_open = false;
                cx.notify();
            });
            down(w, cx, key, true);
            up(w, cx, key);
        });
        rig.vcx.run_until_parked();
        assert!(effects(&mut rig).is_empty(), "{key}");
        rig.key("enter");
        assert_eq!(effects(&mut rig), ["approval.respond"], "{key}");
        rig.close();
    }
}
#[gpui::test]
fn late_dialog_cannot_answer_highlighted_approval(cx: &mut TestAppContext) {
    let mut leaks = Vec::new();
    for (under, over) in [
        ("approval_ui.menu", "deep_link_confirm"),
        ("approval_ui.menu", "open_failed"),
        ("approval_ui.confirm", "open_failed"),
        ("approval_ui.confirm", "live.secret_prompts"),
    ] {
        for &key in KEYS {
            let mut rig = open_offline(cx, true);
            rig.set_origin(Origin::Chat);
            assert!(matrix::open_surface(&mut rig, under, Origin::Chat));
            if under == "approval_ui.confirm" {
                rig.key("right");
                assert!(rig.with(|ws, w, _| {
                    ws.workspace
                        .transcript
                        .approval_ui
                        .confirm
                        .as_ref()
                        .unwrap()
                        .focus
                        .allow
                        .is_focused(w)
                }));
            }
            assert!(matrix::open_surface(&mut rig, over, Origin::Chat));
            rig.drain();
            rig.key(key);
            let sent = effects(&mut rig);
            let answered = sent.iter().any(|m| m == "approval.respond");
            let dismissed_lower = !matrix::is_surface_open(&mut rig, under);
            let stayed = matrix::is_surface_open(&mut rig, over);
            if answered || dismissed_lower || (key == "escape" && stayed) {
                leaks.push(format!("{under} under {over}, {key}: sent={sent:?} lower_closed={dismissed_lower} top_stayed={stayed}"));
            }
            rig.close();
        }
    }
    assert!(leaks.is_empty(), "{}", leaks.join("\n"));
}
#[gpui::test]
fn incoming_prompt_does_not_steal_a_higher_layers_escape(cx: &mut TestAppContext) {
    for name in [
        "shell.command_palette",
        "transcript.mermaid_modal",
        "open_failed",
    ] {
        let mut rig = open_offline(cx, true);
        show_cover(&mut rig, name);
        assert!(rig.open_secret_prompt());
        assert!(matrix::is_surface_open(&mut rig, name));
        rig.drain();
        rig.key("escape");
        assert!(effects(&mut rig).is_empty(), "refused prompt behind {name}");
        assert!(matrix::is_surface_open(&mut rig, "live.secret_prompts"));
        assert!(
            !matrix::is_surface_open(&mut rig, name),
            "{name} stayed open"
        );
        rig.key("escape");
        assert_eq!(effects(&mut rig).len(), 1);
        rig.close();
    }
}
