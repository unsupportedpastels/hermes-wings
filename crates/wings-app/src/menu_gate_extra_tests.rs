//! Extra window key-path coverage for [`super`]: leaf-crate window pickers
//! (New chat agent picker, emoji reaction picker), submenus, project/folder
//! picker and composer modals, and approval confirm precedence.

use super::tests::{DRAFT, Rig, open_connected_rig};
use super::*;
use gpui::{BorrowAppContext, Keystroke, Modifiers, TestAppContext, point, px};
use wings_composer::attach_menu::{AttachAction, ComposerModal};
use wings_protocol::core::reactions::MessageReactions;
use wings_shell::model::{ShellAction, TabSubmenu};
use wings_sidebar::model::{AgentCardModel, ContextSubmenu, SidebarAction};
use wings_transcript::approval_state::ApprovalUiAction;
use wings_transcript::model::{MessageRole, TranscriptAction, TranscriptMessage};

#[gpui::test]
fn submenus_pickers_and_modals_block_composer(cx: &mut TestAppContext) {
    let mut rig = Rig::open(cx);
    let sid = rig
        .win
        .read_with(&rig.vcx, |ws, _| {
            ws.shell.tabs.first().map(|t| t.id.clone()).expect("tab")
        })
        .expect("tab id");
    let at = point(px(120.0), px(120.0));

    let sid_move = sid.clone();
    rig.check_menu(
        "sidebar::context_submenu_move_to_project",
        move |ws, w, cx| {
            ws.handle_sidebar_action(
                SidebarAction::OpenContextMenu {
                    session_id: sid_move,
                    pinned: false,
                    anchor: at,
                },
                w,
                cx,
            );
            ws.workspace.sidebar.active_submenu = Some(ContextSubmenu::MoveToProject);
        },
        |ws, _, _| ws.workspace.sidebar.active_submenu.is_some(),
    );

    let sid_tab = sid.clone();
    rig.check_menu(
        "shell::tab_context_submenu_color",
        move |ws, w, cx| {
            ws.handle_shell_action(
                ShellAction::OpenTabMenu(sid_tab, Some((100.0, 40.0))),
                w,
                cx,
            );
            ws.shell.tab_chat.open = Some(TabSubmenu::Color);
        },
        |ws, _, _| ws.shell.tab_chat.open.is_some(),
    );

    rig.check_menu(
        "modal::composer_snippets",
        |ws, w, cx| ws.handle_attach_action(AttachAction::OpenSnippets, Some(w), cx),
        |ws, _, _| ws.workspace.composer.menu_ui.modal == ComposerModal::Snippets,
    );
    rig.check_menu(
        "modal::composer_url",
        |ws, w, cx| ws.handle_attach_action(AttachAction::OpenUrl, Some(w), cx),
        |ws, _, _| ws.workspace.composer.menu_ui.modal == ComposerModal::Url,
    );
}

#[gpui::test]
fn new_session_agent_picker_blocks_composer_and_closes_on_escape(cx: &mut TestAppContext) {
    let mut rig = Rig::open(cx);
    rig.win
        .update(&mut rig.vcx, |ws, _, cx| {
            ws.workspace.sidebar.agents = vec![
                AgentCardModel {
                    profile: "default".into(),
                    display_name: "Default".into(),
                    selected: true,
                    ..AgentCardModel::default()
                },
                AgentCardModel {
                    profile: "scout".into(),
                    display_name: "Scout".into(),
                    ..AgentCardModel::default()
                },
            ];
            cx.notify();
        })
        .expect("agents");
    rig.vcx.run_until_parked();

    let before = rig.arm_draft();
    let trigger = rig
        .vcx
        .debug_bounds("portal-new-session-picker")
        .expect("new session picker trigger")
        .center();
    rig.vcx.simulate_click(trigger, Modifiers::none());
    rig.vcx.run_until_parked();

    assert!(
        rig.win
            .update(&mut rig.vcx, |ws, w, cx| {
                wings_sidebar::is_new_session_picker_open(w, cx) && any_popup_open(ws, w, cx)
            })
            .expect("open check"),
        "new session agent picker should report open to menu_gate"
    );
    rig.key("x");
    rig.key("enter");
    assert_eq!(rig.draft(), DRAFT, "new session picker leaked draft");
    assert_eq!(rig.msg_count(), before, "new session picker sent msg");

    rig.key("escape");
    assert!(
        !rig.win
            .update(&mut rig.vcx, |_, w, cx| {
                wings_sidebar::is_new_session_picker_open(w, cx)
            })
            .expect("closed check"),
        "Escape should close new session agent picker"
    );
}

#[gpui::test]
fn reaction_picker_blocks_composer_and_closes_on_escape(cx: &mut TestAppContext) {
    let mut rig = Rig::open(cx);
    rig.win
        .update(&mut rig.vcx, |ws, _, cx| {
            ws.workspace.transcript.messages.push(TranscriptMessage {
                id: "u1".into(),
                role: MessageRole::User,
                content: "react here".into(),
                reactions: MessageReactions {
                    enabled: true,
                    chips: Vec::new(),
                },
                ..Default::default()
            });
            cx.notify();
        })
        .expect("push user msg");
    rig.vcx.run_until_parked();

    let before = rig.arm_draft();
    rig.win
        .update(&mut rig.vcx, |ws, w, cx| {
            wings_transcript::set_reaction_picker_open("msg-0-u1-react", true, w, cx);
            assert!(
                wings_transcript::has_open_reaction_picker(w, cx) && any_popup_open(ws, w, cx),
                "reaction picker must report open to menu_gate"
            );
            cx.notify();
        })
        .expect("open reaction picker");
    rig.vcx.run_until_parked();
    assert!(
        rig.vcx.debug_bounds("aui_msg-reaction-picker").is_some(),
        "reaction picker surface should be mounted"
    );
    rig.key("x");
    rig.key("enter");
    assert_eq!(rig.draft(), DRAFT, "reaction picker leaked draft");
    assert_eq!(rig.msg_count(), before, "reaction picker sent msg");
    rig.key("escape");
    assert!(
        !rig.win
            .update(&mut rig.vcx, |_, w, cx| {
                wings_transcript::has_open_reaction_picker(w, cx)
            })
            .expect("closed check"),
        "Escape should close reaction picker"
    );
}

#[gpui::test]
fn reaction_picker_blocks_approval_enter_and_escape(cx: &mut TestAppContext) {
    use serde_json::json;
    use wings_protocol::api::Command;

    let (win, mut vcx, mut rx) = open_connected_rig(cx);
    let os = cx.update(|cx| cx.platform_info().os);
    let key = |vcx: &mut gpui::VisualTestContext, spec: &str| {
        vcx.dispatch_keystroke(win.into(), Keystroke::parse_with_os(spec, os).expect("ks"));
        vcx.run_until_parked();
    };
    let answered = |rx: &mut tokio::sync::mpsc::UnboundedReceiver<Command>| {
        std::iter::from_fn(|| rx.try_recv().ok()).any(|cmd| {
            matches!(cmd, Command::Rpc { ref method, .. } if method == "approval.respond")
                || matches!(cmd, Command::Reply { id, .. } if id == json!("p0"))
        })
    };

    // Enable display.message_reactions and give both rows durable ids (while the turn is
    // waiting on an approval, non-durable rows also lose the `newest` fallback).
    win.update(&mut vcx, |ws, w, cx| {
        cx.update_global::<crate::globals::ProtocolClientGlobal, _>(|pcg, _| {
            pcg.0
                .reactions
                .set_enabled(&json!({"message_reactions": true}));
            pcg.0.tabs[0].chat.rows[0].durable_id = Some(101);
            pcg.0.tabs[0].chat.rows[1].durable_id = Some(102);
        });
        ws.project_client_now(cx);
        ws.composer_input.update(cx, |i, cx| i.set_text("", cx));
        ws.workspace.composer.text.clear();
        ws.restore_root_focus(Some(w), cx);
        cx.notify();
    })
    .expect("enable reactions");
    vcx.run_until_parked();
    let (user_btn, asst_btn) = win
        .read_with(&vcx, |ws, _| {
            let msgs = &ws.workspace.transcript.messages;
            assert!(
                msgs[0].reactions.enabled && msgs[1].reactions.enabled,
                "both user and assistant rows should expose reactions when enabled with durable ids"
            );
            (
                format!("msg-0-{}-react", msgs[0].id),
                format!("msg-1-{}-react", msgs[1].id),
            )
        })
        .expect("read reaction ids");
    while rx.try_recv().is_ok() {}

    // User message picker: Enter and Escape must not reach the waiting approval card.
    win.update(&mut vcx, |ws, w, cx| {
        wings_transcript::set_reaction_picker_open(&user_btn, true, w, cx);
        assert!(any_surface(ws, w, cx, APPROVAL_COVER));
        cx.notify();
    })
    .expect("open user reaction picker");
    vcx.run_until_parked();
    assert!(
        vcx.debug_bounds("aui_msg-reaction-picker").is_some(),
        "user reaction picker surface should be mounted"
    );
    key(&mut vcx, "enter");
    assert!(
        !answered(&mut rx),
        "Enter leaked to approval card while user picker open"
    );
    key(&mut vcx, "escape");
    assert!(
        !answered(&mut rx),
        "Escape leaked to approval card while user picker open"
    );
    assert!(
        !win.update(&mut vcx, |_, w, cx| {
            wings_transcript::has_open_reaction_picker(w, cx)
        })
        .expect("closed"),
        "Escape should close user reaction picker"
    );

    // Assistant message picker: Enter and Escape must not reach the waiting approval card either.
    win.update(&mut vcx, |ws, w, cx| {
        wings_transcript::set_reaction_picker_open(&asst_btn, true, w, cx);
        assert!(any_surface(ws, w, cx, APPROVAL_COVER));
        cx.notify();
    })
    .expect("open assistant reaction picker");
    vcx.run_until_parked();
    assert!(
        vcx.debug_bounds("aui_msg-reaction-picker").is_some(),
        "assistant reaction picker surface should be mounted"
    );
    key(&mut vcx, "enter");
    assert!(
        !answered(&mut rx),
        "Enter leaked to approval card while assistant picker open"
    );
    key(&mut vcx, "escape");
    assert!(
        !answered(&mut rx),
        "Escape leaked to approval card while assistant picker open"
    );
    assert!(
        !win.update(&mut vcx, |_, w, cx| {
            wings_transcript::has_open_reaction_picker(w, cx)
        })
        .expect("closed"),
        "Escape should close assistant reaction picker"
    );

    // Positive control: once closed, Enter answers the waiting approval card.
    key(&mut vcx, "enter");
    assert!(
        answered(&mut rx),
        "approval card should answer on Enter once picker closes"
    );
}

#[gpui::test]
fn approval_always_confirm_wins_even_when_composer_menu_is_open(cx: &mut TestAppContext) {
    let (win, mut vcx, _rx) = open_connected_rig(cx);
    let os = cx.update(|cx| cx.platform_info().os);
    win.update(&mut vcx, |ws, w, cx| {
        let card_id = ws
            .workspace
            .transcript
            .messages
            .iter()
            .find_map(|m| m.approval.as_ref().map(|a| a.id.clone()))
            .expect("projected approval card");
        ws.composer_input.update(cx, |i, cx| i.set_text(DRAFT, cx));
        ws.workspace.composer.text = DRAFT.into();
        ws.workspace.composer.open_menu = ComposerMenu::Effort;
        ws.handle_transcript_action_in(
            TranscriptAction::ApprovalUi(ApprovalUiAction::AskAlways(card_id)),
            w,
            cx,
        );
        cx.notify();
    })
    .expect("open confirm");
    vcx.run_until_parked();
    assert!(
        win.read_with(&vcx, |ws, _| {
            ws.workspace.transcript.approval_ui.confirm.is_some()
        })
        .expect("confirm open")
    );
    vcx.dispatch_keystroke(win.into(), Keystroke::parse_with_os("x", os).expect("x"));
    vcx.run_until_parked();
    assert_eq!(
        win.read_with(&vcx, |ws, cx| ws.composer_input.read(cx).text().to_owned())
            .expect("draft"),
        DRAFT
    );
    vcx.dispatch_keystroke(
        win.into(),
        Keystroke::parse_with_os("escape", os).expect("esc"),
    );
    vcx.run_until_parked();
    assert!(
        win.read_with(&vcx, |ws, _| {
            ws.workspace.transcript.approval_ui.confirm.is_none()
        })
        .expect("confirm closed"),
        "Escape should close approval confirm before Effort menu"
    );

    // Remote folder picker also blocks typing/Enter and closes on Escape.
    vcx.dispatch_keystroke(
        win.into(),
        Keystroke::parse_with_os("escape", os).expect("esc effort"),
    );
    vcx.run_until_parked();
    win.update(&mut vcx, |ws, w, cx| {
        ws.focus_composer(w, cx);
        crate::folder_picker::open(ws, None, w, cx);
        cx.notify();
    })
    .expect("open folder picker");
    vcx.run_until_parked();
    assert!(
        win.read_with(&vcx, |ws, _| ws.live.folder_picker.is_some())
            .expect("folder picker open")
    );
    vcx.dispatch_keystroke(win.into(), Keystroke::parse_with_os("z", os).expect("z"));
    vcx.dispatch_keystroke(
        win.into(),
        Keystroke::parse_with_os("enter", os).expect("enter"),
    );
    vcx.run_until_parked();
    assert_eq!(
        win.read_with(&vcx, |ws, cx| ws.composer_input.read(cx).text().to_owned())
            .expect("draft"),
        DRAFT,
        "folder picker leaked into composer"
    );
    vcx.dispatch_keystroke(
        win.into(),
        Keystroke::parse_with_os("escape", os).expect("esc"),
    );
    vcx.run_until_parked();
    assert!(
        win.read_with(&vcx, |ws, _| ws.live.folder_picker.is_none())
            .expect("folder picker closed")
    );
}

#[test]
fn shared_surface_registry_covers_every_overlay_file_and_gate_role() {
    use std::collections::{BTreeMap, BTreeSet};
    use std::fs;
    use std::path::{Path, PathBuf};

    const BLOCKING_NO_APPROVAL: &[(&str, &str)] = &[
        (
            "approval_ui.confirm",
            "approval card's own Always-allow dialog; its keys must keep working",
        ),
        (
            "approval_ui.menu",
            "approval card's own dropdown menu; its keys must keep working",
        ),
        (
            "composer.open_menu",
            "covered except ComposerMenu::Voice via composer.open_menu_non_voice; voice in the composer must not block approval keys",
        ),
        (
            "sidebar.project_menu_visible",
            "covered unconditionally via sidebar.project_menu_any, including when the owner agent row is collapsed",
        ),
    ];
    const BLOCKING_NO_WEB_COVER: &[(&str, &str)] = &[(
        "sidebar.project_menu_visible",
        "covered unconditionally via sidebar.project_menu_any, including when the owner agent row is collapsed",
    )];
    const NON_BLOCKING_FILES: &[&str] = &["media_glue.rs", "stage_pill.rs", "tips_view.rs"];

    fn validate_exemptions(
        surfaces: &[(&str, u16)],
        required: u16,
        label: &str,
        exemptions: &[(&str, &str)],
    ) -> Result<(), String> {
        let mut expected = BTreeMap::new();
        for &(name, reason) in exemptions {
            if reason.trim().is_empty() {
                return Err(format!(
                    "{label} exemption for {name} must carry a written reason"
                ));
            }
            if expected.insert(name, reason).is_some() {
                return Err(format!("duplicate {label} exemption {name}"));
            }
        }
        let mut actual = BTreeSet::new();
        for &(name, roles) in surfaces {
            if roles & BLOCKING != 0 && roles & required == 0 {
                if !expected.contains_key(name) {
                    return Err(format!(
                        "BLOCKING surface {name} has no required role and no written reason in {label}"
                    ));
                }
                actual.insert(name);
            }
        }
        let expected_names: BTreeSet<&str> = expected.keys().copied().collect();
        if actual != expected_names {
            return Err(format!(
                "stale or mismatched entries in {label}: actual={actual:?} expected={expected_names:?}"
            ));
        }
        Ok(())
    }
    for (role, label) in [(APPROVAL_COVER, "A"), (WEB_COVER, "W")] {
        assert!(validate_exemptions(&[("x", E)], role, label, &[]).is_err());
        assert!(validate_exemptions(&[("x", E)], role, label, &[("x", "   ")]).is_err());
        assert!(validate_exemptions(&[("x", E | role)], role, label, &[("x", "stale")]).is_err());
    }

    let mut names = BTreeSet::new();
    let mut registered_files = BTreeSet::new();
    let mut surface_roles = Vec::with_capacity(WORKSPACE_SURFACES.len());
    for entry in WORKSPACE_SURFACES {
        assert!(!entry.name.is_empty() && entry.roles != 0);
        assert!(names.insert(entry.name), "duplicate surface {}", entry.name);
        surface_roles.push((entry.name, entry.roles));
        registered_files.extend(entry.files.iter().copied());
    }
    validate_exemptions(
        &surface_roles,
        APPROVAL_COVER,
        "BLOCKING_NO_APPROVAL",
        BLOCKING_NO_APPROVAL,
    )
    .unwrap();
    validate_exemptions(
        &surface_roles,
        WEB_COVER,
        "BLOCKING_NO_WEB_COVER",
        BLOCKING_NO_WEB_COVER,
    )
    .unwrap();
    for entry in WINDOW_SURFACES {
        assert!(!entry.name.is_empty() && entry.roles != 0);
        assert!(names.insert(entry.name), "duplicate surface {}", entry.name);
        assert!(
            entry.roles & APPROVAL_COVER != 0,
            "window surface {} missing APPROVAL_COVER",
            entry.name
        );
        assert!(
            entry.roles & WEB_COVER != 0,
            "window surface {} missing WEB_COVER",
            entry.name
        );
    }

    fn walk(dir: &Path, root: &Path, out: &mut Vec<(String, PathBuf)>) {
        for ent in fs::read_dir(dir).expect("read_dir").flatten() {
            let p = ent.path();
            if p.is_dir() {
                walk(&p, root, out);
            } else if p.extension().is_some_and(|e| e == "rs") {
                let rel = p
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                out.push((rel, p));
            }
        }
    }
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    for rel in &registered_files {
        assert!(src.join(rel).is_file(), "missing registered file {rel}");
    }
    let mut files = Vec::new();
    walk(&src, &src, &mut files);
    let mut non_blocking_seen = BTreeSet::new();
    let markers = [
        "z_order",
        "deferred_anchored_menu(",
        "menu_surface(",
        "menu_nav::shell(",
    ];
    for (rel, path) in files {
        if rel == "menu_gate.rs" || rel.ends_with("_tests.rs") {
            continue;
        }
        let text = fs::read_to_string(&path).expect("read src");
        if !markers.iter().any(|m| text.contains(m)) {
            continue;
        }
        if NON_BLOCKING_FILES.contains(&rel.as_str()) {
            non_blocking_seen.insert(rel);
            continue;
        }
        assert!(
            registered_files.contains(rel.as_str()),
            "overlay file {rel} is missing from menu_gate::WORKSPACE_SURFACES"
        );
    }
    assert_eq!(
        non_blocking_seen,
        NON_BLOCKING_FILES.iter().map(|s| (*s).to_owned()).collect()
    );
    let keymap = fs::read_to_string(src.join("keymap_run.rs")).unwrap();
    let approval = fs::read_to_string(src.join("approval_glue.rs")).unwrap();
    assert!(keymap.contains("menu_gate::any_workspace_surface(ws, crate::menu_gate::LAYER)"));
    assert!(
        approval
            .contains("menu_gate::any_surface(ws, window, cx, crate::menu_gate::APPROVAL_COVER)")
    );
    for (file, needle) in [
        ("plugin_overlay.rs", "menu_gate::any_web_cover("),
        ("secondary_fallback.rs", "menu_gate::any_web_cover("),
        ("inline_preview_glue.rs", "menu_gate::any_web_cover("),
        ("browser_pane_view.rs", "menu_gate::any_web_cover("),
        ("free_tier_check.rs", "menu_gate::any_web_cover("),
    ] {
        let body = fs::read_to_string(src.join(file)).expect(file);
        assert!(body.contains(needle), "{file} must delegate to {needle}");
    }
}
