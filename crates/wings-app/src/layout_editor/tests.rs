use super::grid::*;
use super::presets::*;
use super::*;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
use crate::tabs_file::{self, Gateways, SavedWindow};
use crate::workspace::ConnectionMode;
use crate::{RuntimeOptions, install_test_guards};
use gpui::{Keystroke, Modifiers, TestAppContext};
use serde_json::json;
use tokio::sync::mpsc::unbounded_channel;
use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::core::Client;
use wings_protocol::core::saved_tabs::SavedTab;
use wings_shell::frame::{DEFAULT_OVERVIEW_WIDTH, DEFAULT_SIDEBAR_WIDTH};
use wings_shell::model::ShellAction;
use wings_shell::tab_bar::CMD_VIEW_LAYOUT_EDITOR;

pub(super) fn open_live(
    cx: &mut TestAppContext,
    name: &str,
) -> (gpui::WindowHandle<Ws>, std::path::PathBuf) {
    install_test_guards();
    let dir = std::env::temp_dir().join(format!("wings-le-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let options = RuntimeOptions {
        fixture_mode: false,
        ..RuntimeOptions::default()
    };
    let (tx, mut wire) = unbounded_channel();
    let mut client = Client::new(tx);
    client.connect(Connection {
        url: "https://le.example.test".into(),
        token: "synthetic-token".into(),
        profile: "default".into(),
        ..Connection::default()
    });
    client.event(Event::Connecting(String::new()));
    client.event(Event::Connected);
    let roster = std::iter::from_fn(|| wire.try_recv().ok()).find_map(|c| match c {
        Command::Rpc { id, method, .. } if method == "profiles.list" => Some(id),
        _ => None,
    });
    if let Some(id) = roster {
        client.event(Event::Result {
            id,
            result: Ok(json!({
                "profiles": [
                    { "name": "default", "last_session": null, "canonical_session": null, "worker_session": null },
                    { "name": "ops", "last_session": null, "canonical_session": null, "worker_session": null }
                ]
            })),
        });
    }
    client.resume_last_session = Some(true);
    let saved = SavedWindow {
        front: Some(0),
        tabs: vec![
            SavedTab {
                agent: "default".into(),
                chat: "d1".into(),
                title: "Alpha".into(),
                draft: String::new(),
            },
            SavedTab {
                agent: "ops".into(),
                chat: "o1".into(),
                title: "Beta".into(),
                draft: String::new(),
            },
            SavedTab {
                agent: "ops".into(),
                chat: "o2".into(),
                title: "Gamma".into(),
                draft: String::new(),
            },
        ],
        ..Default::default()
    };
    let _ = client.restore_tabs(&saved.tabs);
    client.select(1);
    client.close_confirmed(0);
    client.tabs[0].draft = "draft-d1".into();
    client.tabs[1].draft = "draft-o1".into();
    client.tabs[2].draft = "draft-o2".into();
    cx.update(|cx| {
        register_globals(cx, options.clone(), None);
        cx.set_global(Pcg(client));
    });
    let win = cx.add_window(|_, cx| {
        let mut ws = Ws::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Connected,
            options,
            cx,
        );
        ws.shell.narrow.resize(1280.0, 800.0);
        ws
    });
    win.update(cx, |ws, w, cx| {
        ws.workspace.composer.text = "draft-d1".into();
        ws.composer_input
            .update(cx, |i, cx| i.set_text("draft-d1", cx));
        ws.sync_live_after(w, cx);
    })
    .unwrap();
    cx.run_until_parked();
    (win, dir)
}

#[test]
fn grid_templates_and_invariants() {
    assert_eq!(
        GridNode::from_json(&json!({"kind": "leaf"}), 0),
        Some(GridNode::Leaf)
    );
    for (name, m, want) in [
        ("cols-3", init_columns(3), 3),
        ("rows-3", init_rows(3), 3),
        ("grid-4", init_grid(4), 4),
        ("grid-5", init_grid(5), 5),
        ("prio-2", init_priority(2), 2),
        ("prio-3", init_priority(3), 3),
    ] {
        assert_eq!(m.row_percents.iter().sum::<i32>(), MULTIPLIER, "{name}");
        assert_eq!(m.column_percents.iter().sum::<i32>(), MULTIPLIER, "{name}");
        let zones = model_to_zones(&m).unwrap_or_else(|| panic!("{name} invalid"));
        assert_eq!(zones.len(), want, "{name}");
        assert!(is_tree_expressible(&m), "{name}");
    }
}

#[test]
fn grid_split_merge_closure_and_resize() {
    let m = init_columns(1);
    let m = split_zone(&m, 0, 5000, Orientation::Vertical);
    assert_eq!(model_to_zones(&m).unwrap().len(), 2);
    let same = split_zone(&m, 0, MIN_ZONE_SIZE - 10, Orientation::Vertical);
    assert_eq!(same, m);
    let m = split_zone(&m, 0, 4000, Orientation::Horizontal);
    assert_eq!(model_to_zones(&m).unwrap().len(), 3);
    // Zones sorted by (top, left): 0=top-left, 1=right (full height), 2=bottom-left.
    let mut closure = merge_closure(&m, &[0, 1]);
    closure.sort_unstable();
    assert_eq!(closure, vec![0, 1, 2]);
    let merged = merge_zones(&m, &[0, 2]);
    assert_eq!(model_to_zones(&merged).unwrap().len(), 2);
    let resizers = model_to_resizers(&merged);
    assert_eq!(resizers.len(), 1);
    let moved = drag_resizer(&merged, 0, 1000);
    let zones = model_to_zones(&moved).unwrap();
    assert_eq!((zones[0].right, zones[1].left), (6000, 6000));
    assert_eq!(drag_resizer(&moved, 0, 9000), moved);
}

#[test]
fn grid_pinwheel_is_rejected() {
    let pinwheel = GridLayout {
        rows: 3,
        columns: 3,
        row_percents: vec![3333, 3334, 3333],
        column_percents: vec![3333, 3334, 3333],
        cell_child_map: vec![vec![0, 0, 1], vec![3, 4, 1], vec![3, 2, 2]],
    };
    assert_eq!(model_to_zones(&pinwheel).unwrap().len(), 5);
    assert!(!is_tree_expressible(&pinwheel));
    assert!(grid_to_tree(&pinwheel).is_none());
}

#[test]
fn grid_round_trips_through_split_layout_without_live_ids() {
    let m = init_columns(3);
    let node = grid_to_tree(&m).unwrap();
    let views: Vec<String> = ["10", "20", "30", "40"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let layout = tree_to_split_layout(&node, &views).unwrap();
    assert!(layout.is_split());
    assert_eq!(layout.panes().len(), 3);
    for v in &views {
        assert!(layout.tab_of(v).is_some(), "missing view {v}");
    }
    let saved = layout.save();
    let extracted = from_saved_splits(&saved).unwrap();
    let text = extracted.to_json().to_string();
    assert!(!text.contains("10") && !text.contains("20") && !text.contains("30"));
    let two: Vec<String> = ["10", "20"].into_iter().map(str::to_owned).collect();
    let small = tree_to_split_layout(&node, &two).unwrap();
    assert_eq!(small.panes().len(), 2);

    // tabs_file v1 contract stays intact with exact 5 window keys.
    let mut gw = Gateways::new();
    gw.insert(
        "https://le.example.test".into(),
        vec![SavedWindow {
            front: Some(0),
            tabs: vec![SavedTab {
                agent: "default".into(),
                chat: "a".into(),
                title: "A".into(),
                draft: String::new(),
            }],
            splits: Some(saved),
            ..Default::default()
        }],
    );
    let serialized = tabs_file::serialize(&gw);
    let raw: serde_json::Value = serde_json::from_str(&serialized).unwrap();
    assert_eq!(raw["version"], 1);
    let keys: Vec<&str> = raw["gateways"]["https://le.example.test"][0]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(keys, ["bounds", "front", "pinned", "tabs", "splits"]);
    assert_eq!(tabs_file::parse(serialized.as_bytes()).len(), 1);
}

#[test]
fn presets_round_trip_and_reject_corrupt_input() {
    let dir = std::env::temp_dir().join(format!("wings-presets-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("wings-layout-presets.json");

    let item = LayoutPreset {
        id: "user-two-cols".into(),
        name: "Two columns".into(),
        sidebar_open: true,
        right_open: false,
        flipped: false,
        grid: grid_to_tree(&init_columns(2)),
    };
    save_to(&path, std::slice::from_ref(&item)).unwrap();
    assert_eq!(load_from(&path), vec![item]);

    std::fs::write(&path, b"{not json").unwrap();
    assert!(load_from(&path).is_empty());

    std::fs::write(&path, br#"{"version":99,"presets":[]}"#).unwrap();
    assert!(load_from(&path).is_empty());

    assert_eq!(builtin(true).len(), 2);
    assert_eq!(builtin(false).len(), 4);
    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn editor_opens_from_view_menu_and_hides_in_compact(cx: &mut TestAppContext) {
    let (win, dir) = open_live(cx, "view-menu");
    win.update(cx, |ws, w, cx| {
        assert!(!is_open(ws));
        ws.shell.narrow.resize(1280.0, 800.0);
        ws.handle_shell_action(ShellAction::ToggleTabMenu, w, cx);
        offer(ws);
        assert!(
            ws.shell
                .commands
                .iter()
                .any(|c| c.id == CMD_VIEW_LAYOUT_EDITOR)
        );
        assert!(toggle(ws, w, cx));
        assert!(is_open(ws));
        close(ws, w, cx);
        assert!(!is_open(ws));
        ws.shell.commands.retain(|c| c.id != CMD_VIEW_LAYOUT_EDITOR);
        ws.shell.narrow.resize(500.0, 800.0);
        offer(ws);
        assert!(
            !ws.shell
                .commands
                .iter()
                .any(|c| c.id == CMD_VIEW_LAYOUT_EDITOR)
        );
    })
    .unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn preset_apply_and_reset_keep_all_tabs_and_drafts(cx: &mut TestAppContext) {
    let (win, dir) = open_live(cx, "apply-reset");
    win.update(cx, |ws, w, cx| {
        ws.shell.sidebar_open = false;
        ws.shell.overview_open = true;
        ws.shell.panes_flipped = true;
        ws.shell.tab_bar_hidden = Some(true);
        ws.shell.status_bar_open = false;
        ws.shell.sidebar_width = 210.0;
        ws.shell.overview_width = 510.0;
        let focus = LayoutPreset {
            id: "focus".into(),
            name: "Focus".into(),
            sidebar_open: false,
            right_open: false,
            flipped: false,
            grid: None,
        };
        apply_preset(ws, &focus, w, cx);
        assert!(!ws.shell.sidebar_open && !ws.shell.overview_open && !ws.shell.panes_flipped);
        reset_layout(ws, w, cx);
        assert!(ws.shell.sidebar_open);
        assert!(!ws.shell.overview_open);
        assert!(!ws.shell.panes_flipped);
        assert_eq!(ws.shell.tab_bar_hidden, Some(false));
        assert_eq!(ws.shell.sidebar_width, DEFAULT_SIDEBAR_WIDTH);
        assert_eq!(ws.shell.overview_width, DEFAULT_OVERVIEW_WIDTH);
        assert!(ws.live.splits.is_none());
    })
    .unwrap();
    cx.run_until_parked();
    cx.read_global::<Pcg, _>(|g, _| {
        assert_eq!(g.0.tabs.len(), 3);
        let drafts: Vec<&str> = g.0.tabs.iter().map(|t| t.draft.as_str()).collect();
        assert_eq!(drafts, ["draft-d1", "draft-o1", "draft-o2"]);
    });
    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn keymap_registers_layout_edit_mode_shortcut(cx: &mut TestAppContext) {
    let _ = cx;
    let ks = Keystroke {
        modifiers: Modifiers {
            control: !cfg!(target_os = "macos"),
            platform: cfg!(target_os = "macos"),
            shift: true,
            ..Default::default()
        },
        key: "\\".into(),
        key_char: None,
    };
    let map = crate::keymap::Keymap::new(None, cfg!(target_os = "macos"));
    assert_eq!(map.combos("layout.editMode"), vec!["mod+shift+\\"]);
    let combo = crate::keymap::combo_from_keystroke(&ks, cfg!(target_os = "macos")).unwrap();
    assert!(
        map.actions_for(&combo)
            .iter()
            .any(|a| a == "layout.editMode")
    );
}

#[gpui::test]
fn palette_lists_and_runs_layout_commands(cx: &mut TestAppContext) {
    let (win, dir) = open_live(cx, "palette");
    win.update(cx, |ws, w, cx| {
        ws.shell.sidebar_open = false;
        crate::palette::rebuild(ws, cx);
        let toggle_id = ws
            .shell
            .commands
            .iter()
            .find(|c| c.label == wings_i18n::palette::TOGGLE_LAYOUT_EDITOR)
            .expect("missing Toggle layout edit mode")
            .id
            .clone();
        let reset_id = ws
            .shell
            .commands
            .iter()
            .find(|c| c.label == wings_i18n::palette::RESET_LAYOUT)
            .expect("missing Reset layout")
            .id
            .clone();
        assert!(crate::palette::run(ws, &toggle_id, w, cx));
        assert!(is_open(ws));
        assert!(crate::palette::run(ws, &toggle_id, w, cx));
        assert!(!is_open(ws));
        assert!(crate::palette::run(ws, &reset_id, w, cx));
        assert!(ws.shell.sidebar_open);
    })
    .unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn escape_layering_and_custom_save_apply_split(cx: &mut TestAppContext) {
    let (win, dir) = open_live(cx, "escape-custom");
    let preset_path = dir.join(presets::FILE_NAME);
    win.update(cx, |ws, w, cx| {
        open(ws, w, cx);
        set_path_for_test(ws, Some(preset_path.clone()), cx);
        assert!(is_open(ws));

        // Open inline save input, type text, press Escape -> closes input, keeps card open.
        begin_save_current(ws, w, cx);
        let input = ws
            .live
            .layout_editor
            .as_ref()
            .unwrap()
            .saving
            .as_ref()
            .unwrap()
            .input
            .clone();
        input.update(cx, |i, cx| i.set_text("Temporary", cx));
        w.focus(&input.focus_handle(cx), cx);
        let esc = gpui::KeyDownEvent {
            keystroke: Keystroke::parse("escape").unwrap(),
            is_held: false,
            prefer_character_input: false,
        };
        assert!(handle_capture_key(ws, &esc, w, cx));
        assert!(ws.live.layout_editor.as_ref().unwrap().saving.is_none());
        assert!(is_open(ws));

        // Open zone editor, press Escape in name input -> clears input & keeps zone editor open.
        open_zone_editor(ws, w, cx);
        let zin = ws
            .live
            .layout_editor
            .as_ref()
            .unwrap()
            .zone
            .as_ref()
            .unwrap()
            .name_input
            .clone();
        zin.update(cx, |i, cx| i.set_text("DraftName", cx));
        w.focus(&zin.focus_handle(cx), cx);
        assert!(handle_capture_key(ws, &esc, w, cx));
        assert!(zin.read(cx).text().is_empty());
        assert!(ws.live.layout_editor.as_ref().unwrap().zone.is_some());

        // Next Escape closes zone editor, keeps card open.
        assert!(handle_capture_key(ws, &esc, w, cx));
        assert!(ws.live.layout_editor.as_ref().unwrap().zone.is_none());
        assert!(is_open(ws));

        // Re-open zone editor, pick 2 columns, save & apply -> splits 2 of the 3 chats and saves file.
        open_zone_editor(ws, w, cx);
        {
            let z = ws
                .live
                .layout_editor
                .as_mut()
                .unwrap()
                .zone
                .as_mut()
                .unwrap();
            z.model = init_columns(2);
            let zin = z.name_input.clone();
            zin.update(cx, |i, cx| i.set_text("Pair Deck", cx));
        }
        save_and_apply_zone(ws, w, cx);
        assert!(
            ws.live
                .splits
                .as_ref()
                .is_some_and(|l| l.tree.panes().len() == 2)
        );
        let loaded = load_from(&preset_path);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].name, "Pair Deck");

        // Resetting from an active split collapses back to one pane and keeps all chats.
        reset_layout(ws, w, cx);
        assert!(ws.live.splits.is_none());

        // Final Escape closes the floating Layouts card completely.
        assert!(handle_capture_key(ws, &esc, w, cx));
        assert!(!is_open(ws));
    })
    .unwrap();
    cx.run_until_parked();
    // All 3 chats and drafts across both agents remain intact.
    cx.read_global::<Pcg, _>(|g, _| {
        assert_eq!(g.0.tabs.len(), 3);
        let drafts: Vec<&str> = g.0.tabs.iter().map(|t| t.draft.as_str()).collect();
        assert_eq!(drafts, ["draft-d1", "draft-o1", "draft-o2"]);
    });
    let _ = std::fs::remove_dir_all(&dir);
}
