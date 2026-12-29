//! Mounted GPUI tests for non-editable focused controls (buttons, tabs, rows, chips),
//! text-input fail-closed guards, registration invariants, and large unfocused paste.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use gpui::{
    AppContext, ClipboardItem, Context, FocusHandle, Focusable, InteractiveElement, IntoElement,
    Keystroke, Modifiers, Render, TestAppContext, VisualTestContext, Window, WindowHandle, div,
    point, px, size,
};
use serde_json::json;
use tokio::sync::mpsc::unbounded_channel;
use wings_composer::code_editor::CodeEditor;
use wings_composer::edit_menu::{Cut, Delete, PasteAndMatchStyle};
use wings_overview::model::RoutineRowModel;
use wings_protocol::core::{Client, Phase, SessionExtras};
use wings_shell::model::{NavDestination, TabItem};
use wings_sidebar::project_model::ProjectRowModel;
use wings_transcript::model::{MessageRole, ToolCallItem, TranscriptMessage};
use wings_ui::Theme;

use super::composer_focus::{focused_exposes_edit_action, focused_takes_text};
use super::tests::msg;
use crate::bootstrap::install_app_menus;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
use crate::secret_field::SecretField;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{RuntimeOptions, install_test_guards};

type Win = WindowHandle<WingsWorkspace>;

fn open_ws(
    cx: &mut TestAppContext,
    messages: Vec<TranscriptMessage>,
    open_files: bool,
) -> (Win, VisualTestContext) {
    install_test_guards();
    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        install_app_menus(cx);
        crate::keymap_glue::install(cx);
    });
    let mut loaded = LoadedWorkspace::from_value(&json!({
        "meta": {"host": {"connection_id": "m1"}},
        "agents": [
            {"name": "default", "is_default": true},
            {"name": "ops", "is_default": false}
        ],
        "sessions": [
            {"id": "harbor", "profile": "default", "title": "Harbor", "source": "desktop"}
        ]
    }))
    .unwrap();
    loaded.sidebar.projects.push(ProjectRowModel {
        id: "p_1".into(),
        name: "Alpha".into(),
        expanded: true,
        ..Default::default()
    });
    loaded.overview.routines.push(RoutineRowModel {
        id: "daily".into(),
        name: "Daily digest".into(),
        enabled: true,
        ..Default::default()
    });
    loaded.transcript.messages = messages.into();
    let win = cx.open_window(size(px(1440.0), px(900.0)), |_, cx| {
        WingsWorkspace::from_loaded(
            loaded,
            ConnectionMode::Fixture,
            RuntimeOptions::default(),
            cx,
        )
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    win.update(&mut vcx, |ws, w, cx| {
        w.activate_window();
        ws.shell.sidebar_open = true;
        ws.shell.rail_collapsed = false;
        ws.shell.overview_open = !open_files;
        ws.shell.show_tab_bar = true;
        ws.shell.tab_bar_hidden = Some(false);
        ws.shell.status_bar_open = true;
        ws.shell.hidden_items.clear();
        ws.shell.status_bar.cwd = Some("/srv/alpha".into());
        ws.shell.status_bar.mode_label = Some("Ask".into());
        ws.shell.tabs = vec![
            TabItem {
                id: "t1".into(),
                title: "Harbor".into(),
                active: true,
                has_session: true,
                ..TabItem::new("t1", "Harbor")
            },
            TabItem {
                id: "t2".into(),
                title: "Second".into(),
                active: false,
                ..TabItem::new("t2", "Second")
            },
        ];
        if open_files {
            crate::right_panel::open(ws, crate::right_panel::Tool::Files, w, cx);
        }
        ws.transcript_scroll.set_offset(point(px(0.0), px(0.0)));
        w.focus(&ws.focus.clone(), cx);
        cx.notify();
    })
    .unwrap();
    vcx.simulate_accessibility_activation();
    for _ in 0..2 {
        let _ = vcx.refresh();
        vcx.run_until_parked();
    }
    (win, vcx)
}

fn send(win: Win, vcx: &mut VisualTestContext, spec: &str) {
    let os = vcx.update(|_, cx| cx.platform_info().os);
    vcx.dispatch_keystroke(win.into(), Keystroke::parse_with_os(spec, os).unwrap());
    vcx.run_until_parked();
}

fn clear_to_root(win: Win, vcx: &mut VisualTestContext) {
    win.update(vcx, |ws, w, cx| {
        ws.composer_input.update(cx, |i, cx| i.clear(cx));
        ws.workspace.composer.text.clear();
        ws.workspace.composer.attachments.clear();
        w.focus(&ws.focus.clone(), cx);
        cx.notify();
    })
    .unwrap();
    vcx.run_until_parked();
}

fn focus_state(
    win: Win,
    vcx: &mut VisualTestContext,
) -> (&'static str, bool, bool, NavDestination) {
    win.update(vcx, |ws, w, cx| {
        let focused = w.focused(cx);
        let root = ws.focus.clone();
        let comp = ws.composer_input.focus_handle(cx);
        let kind = match focused.as_ref() {
            None => "none",
            Some(f) if *f == root => "root",
            Some(f) if *f == comp => "composer",
            Some(_) => "other",
        };
        let contains = root.contains_focused(w, cx);
        let blocked = crate::menu_gate::any_blocking_surface(ws, w, cx);
        (kind, contains, blocked, ws.shell.active_nav)
    })
    .unwrap()
}

fn composer_snap(win: Win, vcx: &mut VisualTestContext) -> (bool, String, String, usize) {
    win.update(vcx, |ws, w, cx| {
        (
            ws.composer_input.focus_handle(cx).is_focused(w),
            ws.composer_input.read(cx).text().to_owned(),
            ws.workspace.composer.text.clone(),
            ws.workspace.composer.attachments.len(),
        )
    })
    .unwrap()
}

struct ClickSpec {
    label: &'static str,
    selector: &'static str,
    msgs: Vec<TranscriptMessage>,
    open_files: bool,
    hover_reply: bool,
    expand_work_first: bool,
    second_click: bool,
}

fn probe_click(cx: &mut TestAppContext, spec: ClickSpec) -> Result<(), String> {
    let (win, mut vcx) = open_ws(cx, spec.msgs, spec.open_files);
    if spec.expand_work_first {
        let work = vcx
            .debug_bounds("turn-work-summary-1-w1")
            .ok_or_else(|| format!("{}: missing work summary", spec.label))?;
        vcx.simulate_click(work.center(), Modifiers::none());
        vcx.run_until_parked();
        clear_to_root(win, &mut vcx);
    }
    let reply = if spec.hover_reply {
        let r = win
            .read_with(&vcx, |ws, _| {
                ws.workspace
                    .transcript
                    .selection
                    .debug_block_bounds()
                    .into_iter()
                    .nth(1)
                    .map(|(_, _, b)| b)
            })
            .unwrap()
            .ok_or_else(|| format!("{}: missing reply block", spec.label))?;
        vcx.simulate_mouse_move(r.center(), None, Modifiers::none());
        vcx.run_until_parked();
        Some(r)
    } else {
        None
    };

    let click_target = |vcx: &mut VisualTestContext, times: usize| -> Result<(), String> {
        if let Some(r) = reply {
            vcx.simulate_mouse_move(r.center(), None, Modifiers::none());
            vcx.run_until_parked();
        }
        for _ in 0..times {
            let b = vcx
                .debug_bounds(spec.selector)
                .ok_or_else(|| format!("{}: missing bounds for {}", spec.label, spec.selector))?;
            vcx.simulate_click(b.center(), Modifiers::none());
            vcx.run_until_parked();
        }
        Ok(())
    };

    let clicks = if spec.second_click { 2 } else { 1 };
    click_target(&mut vcx, clicks)?;
    let (kind_t, contains_t, blocked_t, nav_t) = focus_state(win, &mut vcx);
    send(win, &mut vcx, "h");
    send(win, &mut vcx, "i");
    let after_type = composer_snap(win, &mut vcx);

    clear_to_root(win, &mut vcx);
    if nav_t == NavDestination::Chats {
        // Re-click from root focus so the paste check tests the real clicked state.
        let _ = click_target(&mut vcx, 1);
    }
    let (kind_p, _, blocked_p, nav_p) = focus_state(win, &mut vcx);
    vcx.write_to_clipboard(ClipboardItem::new_string("clip".into()));
    send(win, &mut vcx, "secondary-v");
    let after_paste = composer_snap(win, &mut vcx);

    eprintln!(
        "PROBE {}: focus=({kind_t}, contains={contains_t}, blocked={blocked_t}, nav={nav_t:?}) type={:?} | paste_focus=({kind_p}, blocked={blocked_p}, nav={nav_p:?}) paste={:?}",
        spec.label,
        (after_type.0, &after_type.1),
        (after_paste.0, &after_paste.1),
    );
    if !blocked_t && nav_t == NavDestination::Chats && (!after_type.0 || after_type.1 != "hi") {
        return Err(format!(
            "{}: type failed (focus={kind_t}, got {:?})",
            spec.label,
            (after_type.0, after_type.1)
        ));
    }
    if !blocked_p && nav_p == NavDestination::Chats && (!after_paste.0 || after_paste.1 != "clip") {
        return Err(format!(
            "{}: paste failed (focus={kind_p}, got {:?})",
            spec.label,
            (after_paste.0, after_paste.1)
        ));
    }
    if nav_t != NavDestination::Chats && (!after_type.1.is_empty() || !after_paste.1.is_empty()) {
        return Err(format!(
            "{}: leaked into composer while on {nav_t:?}",
            spec.label
        ));
    }
    Ok(())
}

fn work_messages() -> Vec<TranscriptMessage> {
    let mut work_tool = msg("w1", MessageRole::Assistant, "");
    work_tool.tool_calls.push(ToolCallItem {
        id: "tc2".into(),
        title: "List dir".into(),
        ..ToolCallItem::default()
    });
    vec![
        msg("u1", MessageRole::User, "Run tools"),
        work_tool,
        msg("a2", MessageRole::Assistant, "Done."),
    ]
}

fn basic_messages() -> Vec<TranscriptMessage> {
    vec![
        msg("u1", MessageRole::User, "Hello"),
        msg("a1", MessageRole::Assistant, "Copyable assistant reply"),
        msg("u2", MessageRole::User, "Next"),
        msg("a2", MessageRole::Assistant, "Done."),
    ]
}

#[gpui::test]
fn composer_focus_controls_clicked_chrome_matrix(cx: &mut TestAppContext) {
    let mk = |label, selector| ClickSpec {
        label,
        selector,
        msgs: basic_messages(),
        open_files: false,
        hover_reply: false,
        expand_work_first: false,
        second_click: false,
    };
    let specs = vec![
        mk("tab", "portal-tab-t1"),
        mk("agent_card", "portal-agent-card-default"),
        mk("project_row", "sidebar-project-row-p_1"),
        mk("sidebar_chat_row", "sidebar-chat-row-harbor"),
        mk("status_chip_cwd_open", "portal-status-bar-cwd"),
        ClickSpec {
            second_click: true,
            ..mk("status_chip_cwd_closed", "portal-status-bar-cwd")
        },
        mk("status_chip_toggle", "portal-status-bar-toggle"),
        mk("overview_routine_row", "overview-routine-row"),
        mk("overview_routine_toggle", "overview-routine-toggle"),
        mk("overview_agent_card", "overview-agent-card"),
        ClickSpec {
            msgs: work_messages(),
            ..mk("work_row", "turn-work-summary-1-w1")
        },
        ClickSpec {
            msgs: work_messages(),
            expand_work_first: true,
            ..mk("tool_row", "transcript-tool-title")
        },
        ClickSpec {
            hover_reply: true,
            ..mk("copy_button", "focus-target-msg-1-a1-copy")
        },
        mk("new_session", "portal-new-session"),
        mk("rail_handle", "portal-rail-handle"),
        ClickSpec {
            open_files: true,
            ..mk("tool_panel_sash", "tool-panel-sash")
        },
    ];

    let mut failures = Vec::new();
    for spec in specs {
        if let Err(err) = probe_click(cx, spec) {
            failures.push(err);
        }
    }
    assert!(
        failures.is_empty(),
        "clicked chrome controls failed:\n{}",
        failures.join("\n")
    );
}

#[gpui::test]
fn composer_focus_controls_space_enter_slash_and_own_keys(cx: &mut TestAppContext) {
    // Clicked project row keeps focus: Space and Enter stay with the row; `/` routes to composer.
    let (win, mut vcx) = open_ws(cx, basic_messages(), false);
    let row = vcx
        .debug_bounds("sidebar-project-row-p_1")
        .expect("project row bounds");
    vcx.simulate_click(row.center(), Modifiers::none());
    vcx.run_until_parked();
    assert_eq!(focus_state(win, &mut vcx).0, "other");
    send(win, &mut vcx, "space");
    assert_eq!(composer_snap(win, &mut vcx).1, "");
    send(win, &mut vcx, "enter");
    assert_eq!(composer_snap(win, &mut vcx).1, "");
    // Re-click so focus is back on the row if Enter toggled it, then verify soft `/`.
    vcx.simulate_click(row.center(), Modifiers::none());
    vcx.run_until_parked();
    send(win, &mut vcx, "/");
    assert!(composer_snap(win, &mut vcx).0);
    assert_eq!(composer_snap(win, &mut vcx).1, "/");

    // Tab-focused chrome controls: Space and arrows stay with the control; typing & paste route.
    let (win, mut vcx) = open_ws(cx, vec![], true);
    let mut hits = 0usize;
    for _ in 0..30 {
        win.update(&mut vcx, |_, w, cx| w.focus_next(cx)).unwrap();
        vcx.run_until_parked();
        let (kind, contains, blocked, nav) = focus_state(win, &mut vcx);
        if kind != "other" || !contains || blocked || nav != NavDestination::Chats {
            continue;
        }
        let takes_text = win
            .update(&mut vcx, |ws, w, cx| focused_takes_text(ws, w, cx))
            .unwrap();
        if takes_text {
            continue;
        }
        hits += 1;
        send(win, &mut vcx, "right");
        send(win, &mut vcx, "left");
        assert_eq!(composer_snap(win, &mut vcx).1, "");
        send(win, &mut vcx, "space");
        assert_eq!(composer_snap(win, &mut vcx).1, "");
        if focus_state(win, &mut vcx).0 != "other" {
            continue;
        }
        send(win, &mut vcx, "h");
        send(win, &mut vcx, "i");
        assert_eq!(composer_snap(win, &mut vcx).1, "hi");
        clear_to_root(win, &mut vcx);
        let row_bounds = vcx
            .debug_bounds("sidebar-project-row-p_1")
            .expect("project row");
        vcx.simulate_click(row_bounds.center(), Modifiers::none());
        vcx.run_until_parked();
        vcx.write_to_clipboard(ClipboardItem::new_string("clip".into()));
        send(win, &mut vcx, "secondary-v");
        assert_eq!(composer_snap(win, &mut vcx).1, "clip");
        break;
    }
    assert!(
        hits > 0,
        "expected Tab to land on at least one chrome control"
    );
}

struct BareHost {
    focus: FocusHandle,
    kind: u8,
}

impl Render for BareHost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let el = div().track_focus(&self.focus);
        match self.kind {
            0 => el.key_context(wings_ui::text_focus::CONTEXT),
            1 => el.on_action(|_: &Cut, _, _| {}),
            2 => el.on_action(|_: &Delete, _, _| {}),
            3 => el.on_action(|_: &PasteAndMatchStyle, _, _| {}),
            _ => el,
        }
    }
}

#[gpui::test]
fn composer_focus_controls_text_inputs_and_unknown_fields_blocked(cx: &mut TestAppContext) {
    let (win, mut vcx) = open_ws(cx, vec![], false);

    // CodeEditor, SecretField, and detached handles must all report focused_takes_text
    // and refuse type-to-focus and paste-to-focus even before painting.
    let handles = win
        .update(&mut vcx, |_, w, cx| {
            let editor = cx.new(|cx| CodeEditor::new("fn main() {}", Theme::dark(), w, cx));
            let secret = cx.new(|cx| SecretField::new("api-key", "API key", true, cx));
            let detached = cx.focus_handle();
            (
                editor.focus_handle(cx),
                secret.focus_handle(cx),
                detached,
                editor,
                secret,
            )
        })
        .unwrap();

    for (label, handle) in [
        ("CodeEditor", handles.0.clone()),
        ("SecretField", handles.1.clone()),
        ("detached handle", handles.2.clone()),
    ] {
        win.update(&mut vcx, |_, w, cx| w.focus(&handle, cx))
            .unwrap();
        vcx.run_until_parked();
        assert!(
            win.update(&mut vcx, |ws, w, cx| focused_takes_text(ws, w, cx))
                .unwrap(),
            "{label} must be flagged by focused_takes_text"
        );
        send(win, &mut vcx, "h");
        vcx.write_to_clipboard(ClipboardItem::new_string("nope".into()));
        send(win, &mut vcx, "secondary-v");
        assert_eq!(
            composer_snap(win, &mut vcx).1,
            "",
            "{label} must block typing and pasting"
        );
    }

    // Registered TextInput key context (used by RenameDraft and pending SteerInput)
    // and unmarked mounted widgets exposing Cut / Delete / PasteAndMatchStyle.
    for (kind, expect_ctx, expect_act) in [
        (0u8, true, false),
        (1, false, true),
        (2, false, true),
        (3, false, true),
        (4, false, false),
    ] {
        let host = cx.add_window(|w, cx| {
            let focus = cx.focus_handle();
            w.focus(&focus, cx);
            BareHost { focus, kind }
        });
        let mut hvcx = VisualTestContext::from_window(host.into(), cx);
        let _ = hvcx.refresh();
        hvcx.run_until_parked();
        let (is_ctx, is_act) = hvcx.update(|w, cx| {
            (
                wings_ui::text_focus::is_focused(w, cx),
                focused_exposes_edit_action(w, cx),
            )
        });
        assert_eq!(
            (is_ctx, is_act),
            (expect_ctx, expect_act),
            "BareHost kind={kind}"
        );
    }
}

#[gpui::test]
fn composer_focus_controls_large_paste_live_focused_vs_unfocused(cx: &mut TestAppContext) {
    install_test_guards();
    let (tx, _rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.phase = Phase::Online;
    client.tabs[0].chat.id = "sess-1".into();
    client.session_extras.insert(
        "sess-1".into(),
        SessionExtras {
            source: "desktop".into(),
            ..Default::default()
        },
    );
    let os = cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        install_app_menus(cx);
        crate::keymap_glue::install(cx);
        cx.set_global(Pcg(client));
        cx.platform_info().os
    });
    let win = cx.open_window(size(px(1200.0), px(800.0)), |w, cx| {
        let mut ws = WingsWorkspace::new_for_options(RuntimeOptions::default(), w, cx);
        ws.gateway_url = Some("https://gateway.example.test".into());
        ws.connection_mode = ConnectionMode::Connected;
        w.activate_window();
        w.focus(&ws.focus.clone(), cx);
        ws
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    let _ = vcx.refresh();
    vcx.run_until_parked();

    let big = "a".repeat(5_000);
    // Unfocused 5,000-char paste stays inline (matches Desktop requestComposerInsert inline).
    vcx.write_to_clipboard(ClipboardItem::new_string(big.clone()));
    vcx.dispatch_keystroke(
        win.into(),
        Keystroke::parse_with_os("secondary-v", os).unwrap(),
    );
    vcx.run_until_parked();
    let unfocused = composer_snap(win, &mut vcx);
    assert_eq!(
        (
            unfocused.0,
            unfocused.1.len(),
            unfocused.2.len(),
            unfocused.3
        ),
        (true, 5_000, 5_000, 0)
    );

    // Focused 5,000-char paste on the same live online rig converts to an attachment chip.
    win.update(&mut vcx, |ws, w, cx| {
        ws.composer_input.update(cx, |i, cx| i.clear(cx));
        ws.workspace.composer.text.clear();
        w.focus(&ws.composer_input.focus_handle(cx), cx);
        cx.notify();
    })
    .unwrap();
    vcx.run_until_parked();
    vcx.write_to_clipboard(ClipboardItem::new_string(big));
    vcx.dispatch_keystroke(
        win.into(),
        Keystroke::parse_with_os("secondary-v", os).unwrap(),
    );
    vcx.run_until_parked();
    let focused = composer_snap(win, &mut vcx);
    assert_eq!((focused.0, focused.1.len(), focused.3), (true, 0, 1));
}

fn collect_rs(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            collect_rs(&path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if name != "tests.rs" && !name.ends_with("_tests.rs") {
                out.push(path);
            }
        }
    }
}

fn prod_prefix(src: &str) -> &str {
    src.find("\n#[cfg(test)]\nmod tests {")
        .map_or(src, |i| &src[..i])
}

#[test]
fn composer_focus_controls_all_input_handlers_and_native_views_registered() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    let mut files = Vec::new();
    collect_rs(&root.join("crates"), &mut files);

    let mut handle_inputs = BTreeSet::new();
    let mut impl_handlers = BTreeSet::new();
    let mut native_views = BTreeSet::new();
    for file in files {
        let rel = file
            .strip_prefix(root)
            .unwrap()
            .to_str()
            .unwrap()
            .replace('\\', "/");
        if rel.contains("/tests/") {
            continue;
        }
        let src = std::fs::read_to_string(&file).unwrap();
        let prod = prod_prefix(&src);
        for line in prod.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with("//") {
                continue;
            }
            if trimmed.contains(".handle_input(") {
                handle_inputs.insert(rel.clone());
            }
            if trimmed.contains("impl EntityInputHandler for ") {
                impl_handlers.insert(rel.clone());
            }
            if trimmed.contains("NativeView::new(") {
                native_views.insert(rel.clone());
            }
        }
    }
    let expected_inputs: BTreeSet<String> = [
        "crates/wings-app/src/right_panel/terminal/pane.rs",
        "crates/wings-app/src/secret_field.rs",
        "crates/wings-composer/src/code_editor/mod.rs",
        "crates/wings-composer/src/input_element.rs",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    assert_eq!(
        handle_inputs, expected_inputs,
        "every window.handle_input call must register its focus handle with wings_ui::text_focus::mark"
    );

    let expected_impls: BTreeSet<String> = [
        "crates/wings-app/src/right_panel/terminal/ime.rs",
        "crates/wings-app/src/secret_field.rs",
        "crates/wings-composer/src/code_editor/ime.rs",
        "crates/wings-composer/src/input.rs",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    assert_eq!(
        impl_handlers, expected_impls,
        "every EntityInputHandler impl must register its focus handle with wings_ui::text_focus::mark"
    );

    let expected_nv: BTreeSet<String> = ["crates/wings-webview/src/macos/mod.rs"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    assert_eq!(
        native_views, expected_nv,
        "every NativeView host must go through mount_native_view (wings_ui::text_focus::mark)"
    );

    for reg_file in [
        "crates/wings-composer/src/input.rs",
        "crates/wings-composer/src/code_editor/mod.rs",
        "crates/wings-app/src/secret_field.rs",
        "crates/wings-app/src/right_panel/terminal/pane.rs",
        "crates/wings-app/src/secondary.rs",
    ] {
        let src = std::fs::read_to_string(root.join(reg_file)).unwrap();
        assert!(
            src.contains("text_focus::mark("),
            "{reg_file} must call text_focus::mark"
        );
    }

    for ctx_file in [
        "crates/wings-sidebar/src/rename_draft.rs",
        "crates/wings-composer/src/steer_input.rs",
    ] {
        let src = std::fs::read_to_string(root.join(ctx_file)).unwrap();
        assert!(
            src.contains("text_focus::CONTEXT"),
            "{ctx_file} must attach text_focus::CONTEXT"
        );
    }
}
