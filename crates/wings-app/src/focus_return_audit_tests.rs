//! Surface dismissal helpers and exhaustive `menu_gate` registry audit runner.

use std::collections::BTreeSet;

use gpui::{TestAppContext, point, px};
use wings_composer::model::{ComposerAction, EffortLevel};
use wings_transcript::mermaid::{close_diagram_modal, is_diagram_modal_open};

use super::super::{FrRig, Origin};
use super::{ALL_REGISTRY_NAMES, is_surface_open, open_surface, seed_for_surface};
use crate::menu_gate::{BLOCKING, WINDOW_SURFACES, WORKSPACE_SURFACES, any_blocking_surface};
use crate::workspace::ConnectionMode;

pub(in super::super) fn close_surface(rig: &mut FrRig, name: &str, mode: &str) -> bool {
    match mode {
        "escape" => {
            rig.key("escape");
            if is_surface_open(rig, name)
                && matches!(name, "sidebar.active_submenu" | "shell.tab_chat")
            {
                rig.key("escape");
            }
        }
        "outside" => {
            // Top-left corner hits modal/popup backdrops without clicking inside centered dialogs.
            rig.click_at(point(px(6.0), px(6.0)));
            if is_surface_open(rig, name) && name == "composer.open_menu" {
                rig.click_at(point(px(640.0), px(200.0)));
            }
        }
        "button" => {
            let sel = match name {
                "delete_modal" => Some("portal-delete-modal-cancel"),
                "rename_modal" => Some("portal-rename-modal-cancel"),
                "open_failed" => Some("portal-open-failed-close"),
                "live.layout_editor" => Some("portal-layout-editor-done"),
                "live.layout_zone_editor" => Some("portal-zone-editor-cancel"),
                "live.free_tier_check" => {
                    if let Some(card) = rig.vcx.debug_bounds("free-tier-check") {
                        rig.click_at(point(card.right() - px(24.0), card.top() + px(20.0)));
                    }
                    return !is_surface_open(rig, name);
                }
                _ => None,
            };
            let Some(sel) = sel else { return false };
            let Some(b) = rig.vcx.debug_bounds(sel) else {
                return false;
            };
            rig.click_at(b.center());
        }
        "action" => match name {
            "live.free_tier_check" => {
                rig.with(|ws, _, cx| crate::free_tier_check::finish_for_test(ws, "done", cx));
            }
            "rename_modal" => {
                rig.with(|ws, _, cx| {
                    let orig = ws
                        .rename
                        .as_ref()
                        .map(|r| r.original_title.clone())
                        .unwrap_or_default();
                    ws.rename_input.update(cx, |i, cx| i.set_text(&orig, cx));
                    ws.confirm_rename_session(cx);
                    cx.notify();
                });
            }
            "composer.open_menu" => {
                rig.with(|ws, w, cx| {
                    ws.handle_composer_action_in(
                        ComposerAction::SelectEffort(EffortLevel::High),
                        w,
                        cx,
                    );
                    cx.notify();
                });
            }
            "live.error_report" => {
                rig.with(|ws, _, cx| crate::error_report::close(ws, cx));
            }
            "live.layout_editor" => rig.with(crate::layout_editor::close),
            "live.layout_zone_editor" => rig.with(crate::layout_editor::close_zone_editor),
            "open_failed" => {
                rig.with(crate::open_failed::close);
            }
            "deep_link_confirm" => {
                rig.with(|ws, w, cx| {
                    crate::globals::deep_link::modal::cancel_deep_link(ws, Some(w), cx);
                });
            }
            "first_run" => {
                rig.with(|ws, w, cx| {
                    ws.connection_mode = ConnectionMode::Connected;
                    ws.gateway_url = Some("http://127.0.0.1:9".into());
                    ws.first_run = crate::first_run::FirstRunState::new(cx);
                    let _ = w;
                    cx.notify();
                });
            }
            "transcript.mermaid_modal" => {
                let _ = close_diagram_modal();
                rig.with(|_, _, cx| cx.notify());
            }
            _ => return false,
        },
        _ => return false,
    }
    !is_surface_open(rig, name) && !rig.with(|ws, w, cx| any_blocking_surface(ws, w, cx))
}

pub(in super::super) fn run_full_audit(cx: &mut TestAppContext, range: std::ops::Range<usize>) {
    let mut reg: BTreeSet<&str> = BTreeSet::new();
    for e in WORKSPACE_SURFACES {
        assert!(
            reg.insert(e.name),
            "duplicate WORKSPACE_SURFACES {}",
            e.name
        );
    }
    for e in WINDOW_SURFACES {
        assert!(reg.insert(e.name), "duplicate WINDOW_SURFACES {}", e.name);
    }
    let listed: BTreeSet<&str> = ALL_REGISTRY_NAMES.iter().copied().collect();
    assert_eq!(
        reg, listed,
        "ALL_REGISTRY_NAMES drifted from menu_gate tables"
    );
    assert_eq!(reg.len(), 62, "expected 59 workspace + 3 window entries");

    let mut fails = Vec::new();
    let mut tested = 0usize;
    for &name in &ALL_REGISTRY_NAMES[range] {
        let is_blocking = WORKSPACE_SURFACES
            .iter()
            .find(|e| e.name == name)
            .is_some_and(|e| e.roles & BLOCKING != 0)
            || WINDOW_SURFACES
                .iter()
                .find(|e| e.name == name)
                .is_some_and(|e| e.roles & BLOCKING != 0);
        if !is_blocking {
            println!("FR_ROW {name} ALL non_blocking");
            continue;
        }
        let needs_approval = matches!(name, "approval_ui.menu" | "approval_ui.confirm");
        let mut opened_any = false;
        for origin in Origin::ALL {
            if name == "ui.field_menu" && origin == Origin::Chat {
                // `field_menu` only opens on editable text inputs, never on workspace root.
                continue;
            }
            for mode in ["escape", "outside", "button", "action"] {
                let mut rig = FrRig::open(cx, needs_approval);
                seed_for_surface(&mut rig, name);
                rig.go_offline();
                rig.set_origin(origin);
                if !open_surface(&mut rig, name, origin) {
                    rig.close();
                    continue;
                }
                opened_any = true;
                if !close_surface(&mut rig, name, mode) {
                    if matches!(mode, "escape" | "outside") {
                        println!(
                            "FR_ROW {name} {} {mode} NO_CLOSE foc={}",
                            origin.label(),
                            rig.focus_name()
                        );
                    }
                    rig.close();
                    continue;
                }
                tested += 1;
                let (ok, detail) = if name == "group_chats.room_menu" {
                    // Opened by clicking the focusable `group-room-more` button; Radix returns
                    // focus to that trigger button rather than the room message box.
                    let f = rig.focus_name();
                    (
                        f == "other(tab=true,rend=true)",
                        format!("foc={f} (trigger)"),
                    )
                } else if (name == "transcript.mermaid_modal" && origin == Origin::SidebarSearch)
                    || (name == "first_run" && origin == Origin::Room)
                {
                    // Left-clicking a diagram card blurs sidebar search (matching Electron);
                    // `first_run` disconnects and tears down the active room input. Both fall
                    // back cleanly to `root` rather than stranding focus on a dead handle.
                    let f = rig.focus_name();
                    (f == "root", format!("foc={f} (fallback_root)"))
                } else {
                    rig.check_typing_at_origin(origin)
                };
                let tag = if ok { "OK" } else { "FAIL" };
                println!("FR_ROW {name} {} {mode} {tag} {detail}", origin.label());
                if !ok {
                    fails.push(format!("{name} {} {mode}: {detail}", origin.label()));
                }
                rig.close();
            }
        }
        assert!(opened_any, "surface {name} was never opened by the audit");
    }
    println!("FR_SUMMARY tested={tested} fails={}", fails.len());
    assert!(
        fails.is_empty(),
        "focus return failures ({}/{tested}):\n{}",
        fails.len(),
        fails.join("\n")
    );
    assert!(tested > 0);
    let _ = is_diagram_modal_open();
}
