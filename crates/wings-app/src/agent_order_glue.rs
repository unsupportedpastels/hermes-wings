//! Hydration, connection-key sync, and persistence glue for per-machine sidebar agent order.

use std::path::Path;

use wings_sidebar::agents::agent_order::sanitize_agent_order_map;
use wings_sidebar::model::{BranchClusterModel as Bc, ChatRowModel as Cr, ProjectRowModel as Pr};

use crate::prefs;
use crate::workspace::{ConnectionMode, WingsWorkspace};

/// Hydrates persisted per-machine agent order once into `ws.workspace.sidebar` when no state
/// preset is active, preserving any machine keys already populated in memory.
pub(crate) fn hydrate_agent_order_at(ws: &mut WingsWorkspace, path: Option<&Path>) -> bool {
    if ws.options.state_preset.is_some() || ws.workspace.sidebar.agent_order_hydrated {
        return false;
    }
    ws.workspace.sidebar.agent_order_hydrated = true;
    let loaded = match path {
        Some(p) => prefs::load_agent_order_by_machine_from(p),
        None => prefs::load_agent_order_by_machine(),
    };
    let mut inserted = false;
    for (machine, entries) in sanitize_agent_order_map(&loaded) {
        if let std::collections::hash_map::Entry::Vacant(slot) =
            ws.workspace.sidebar.agent_order_by_machine.entry(machine)
        {
            slot.insert(entries);
            inserted = true;
        }
    }
    inserted
}

/// Keeps `ws.workspace.sidebar.connection_id` synchronized with `ws.workspace.connection_id`.
pub(crate) fn sync_connection_id(ws: &mut WingsWorkspace) -> bool {
    let trimmed = ws.workspace.connection_id.trim();
    let next = (!trimmed.is_empty()).then(|| trimmed.to_owned());
    if ws.workspace.sidebar.connection_id != next {
        ws.workspace.sidebar.connection_id = next;
        true
    } else {
        false
    }
}

/// Persists `ws.workspace.sidebar.agent_order_by_machine` when marked dirty by a reorder action.
pub(crate) fn flush_dirty_agent_order_at(ws: &mut WingsWorkspace, path: Option<&Path>) -> bool {
    if !std::mem::take(&mut ws.workspace.sidebar.agent_order_dirty) {
        return false;
    }
    if ws.options.state_preset.is_some() {
        return false;
    }
    let clean = sanitize_agent_order_map(&ws.workspace.sidebar.agent_order_by_machine);
    ws.workspace.sidebar.agent_order_by_machine = clean;
    prefs::prefs_aux::persist_agent_order_by_machine_at(
        path,
        &ws.workspace.sidebar.agent_order_by_machine,
    )
}

/// Hydrates (once), syncs `connection_id`, and flushes any dirty agent order reorder to prefs.
pub(crate) fn sync_agent_order(ws: &mut WingsWorkspace) {
    let _ = hydrate_agent_order_at(ws, None);
    crate::sidebar_order_glue::hydrate(ws, None);
    let _ = sync_connection_id(ws);
    let _ = flush_dirty_agent_order_at(ws, None);
    // The machine answered (or failed): the card's `+` stops spinning.
    if ws.connection_mode != ConnectionMode::Connecting && ws.live.pending_fleet_profile.is_none() {
        ws.workspace.sidebar.creating_agent_chat = None;
    }
}

pub(super) fn rename_sidebar_session_for(
    ws: &mut WingsWorkspace,
    sid: &str,
    title: &str,
    profile: Option<&str>,
) {
    let hit = |p: &str| profile.is_none_or(|t| crate::workspace_mutations::norm_profile(p) == t);
    let sb = &mut ws.workspace.sidebar;
    if hit(&ws.workspace.active_profile) {
        let (p, c, r) = (&mut sb.pinned, &mut sb.clusters, &mut sb.projects);
        rename_rows_in(p, c, r, sid, title);
    }
    for (_, c) in sb.agent_clusters.iter_mut().filter(|(k, _)| hit(k)) {
        rename_rows_in(&mut [], c, &mut [], sid, title);
    }
    for (_, p) in sb.agent_projects.iter_mut().filter(|(k, _)| hit(k)) {
        rename_rows_in(&mut [], &mut [], p, sid, title);
    }
    for a in &mut ws.workspace.agents {
        if hit(&a.card.profile) {
            rename_rows_in(&mut a.pinned, &mut a.clusters, &mut a.projects, sid, title);
        }
    }
}

fn rename_rows_in(pin: &mut [Cr], cls: &mut [Bc], prj: &mut [Pr], sid: &str, title: &str) {
    let cr = cls
        .iter_mut()
        .flat_map(|c| [&mut c.parent].into_iter().chain(&mut c.children));
    let pr = prj.iter_mut().flat_map(|p| &mut p.sessions);
    for r in pin.iter_mut().chain(cr).chain(pr).filter(|r| r.id == sid) {
        title.clone_into(&mut r.title);
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use serde_json::{Value, json};
    use wings_sidebar::agents::agent_order::{
        MAX_AGENT_ORDER_ENTRIES, MAX_AGENT_ORDER_MACHINES, sort_agents_with_order,
    };
    use wings_sidebar::model::{AgentCardModel, SidebarAction};

    use super::*;
    use crate::fixture_loader::LoadedWorkspace;
    use crate::globals::register_globals;
    use crate::prefs::{
        AGENT_ORDER_BY_MACHINE_KEY, PREFS_FILE_NAME, UiPrefs, load_agent_order_by_machine,
        load_agent_order_by_machine_from, load_from, save_agent_order_by_machine,
        save_agent_order_by_machine_to, save_to,
    };
    use crate::{RuntimeOptions, install_test_guards};

    static SEQ: AtomicUsize = AtomicUsize::new(1);

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "wings-agent-order-{tag}-{}-{n}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&dir);
            Self(dir)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn sv(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    fn agent(profile: &str, name: &str) -> AgentCardModel {
        AgentCardModel {
            profile: profile.into(),
            display_name: name.into(),
            active_chat_count: 2,
            ..AgentCardModel::default()
        }
    }

    #[test]
    fn prefs_aux_agent_order_round_trip_sanitizes_and_preserves_siblings() {
        install_test_guards();
        assert!(load_agent_order_by_machine().is_empty());
        assert!(!save_agent_order_by_machine(&HashMap::new()));

        let dir = TempDir::new("rt");
        let path = dir.0.join(PREFS_FILE_NAME);
        assert!(load_agent_order_by_machine_from(&path).is_empty());

        let base_prefs = UiPrefs {
            skin: "noir".into(),
            theme_dark: Some(false),
            ..UiPrefs::default()
        };
        save_to(&path, &base_prefs).unwrap();

        let mut order = HashMap::new();
        order.insert(
            " local ".into(),
            sv(&["gamma", "alpha", "gamma", "", "bad\0id"]),
        );
        order.insert("remote-1".into(), sv(&["ops", "removed"]));
        order.insert("empty".into(), sv(&["   "]));
        save_agent_order_by_machine_to(&path, &order).unwrap();

        let loaded = load_agent_order_by_machine_from(&path);
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded["local"], sv(&["gamma", "alpha"]));
        assert_eq!(loaded["remote-1"], sv(&["ops", "removed"]));
        assert_eq!(load_from(&path), base_prefs);

        // Sibling save_to preserves agent_order_by_machine verbatim.
        save_to(&path, &base_prefs).unwrap();
        assert_eq!(load_agent_order_by_machine_from(&path), loaded);

        // Corrupt / non-object JSON values load empty and are dropped on save_to.
        for bad in [json!(null), json!([]), json!("local"), json!(42)] {
            let body = json!({ "skin": "mono", "agent_order_by_machine": bad });
            fs::write(&path, serde_json::to_vec(&body).unwrap()).unwrap();
            assert!(load_agent_order_by_machine_from(&path).is_empty());
            save_to(&path, &base_prefs).unwrap();
            let after: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            assert!(after.get(AGENT_ORDER_BY_MACHINE_KEY).is_none());
        }

        // Mixed array entries and empty save clear the key.
        fs::write(
            &path,
            br#"{"agent_order_by_machine":{"local":["b",123,"a","b",""],"bad":"nope"}}"#,
        )
        .unwrap();
        assert_eq!(
            load_agent_order_by_machine_from(&path),
            HashMap::from([("local".into(), sv(&["b", "a"]))])
        );
        save_agent_order_by_machine_to(&path, &HashMap::new()).unwrap();
        let after: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert!(after.get(AGENT_ORDER_BY_MACHINE_KEY).is_none());

        // Caps stay aligned with wings-sidebar constants.
        assert_eq!(
            (MAX_AGENT_ORDER_MACHINES, MAX_AGENT_ORDER_ENTRIES),
            (256, 256)
        );

        #[cfg(unix)]
        {
            let target = dir.0.join("target.json");
            let link = dir.0.join("link.json");
            fs::write(&target, br#"{"agent_order_by_machine":{"local":["a"]}}"#).unwrap();
            std::os::unix::fs::symlink(&target, &link).unwrap();
            assert!(load_agent_order_by_machine_from(&link).is_empty());
        }
    }

    #[gpui::test]
    fn agent_order_glue_hydrates_syncs_connection_and_persists_reorder(
        cx: &mut gpui::TestAppContext,
    ) {
        install_test_guards();
        let dir = TempDir::new("glue");
        let path = dir.0.join(PREFS_FILE_NAME);
        let initial = HashMap::from([("remote-1".into(), sv(&["removed", "beta", "alpha"]))]);
        save_agent_order_by_machine_to(&path, &initial).unwrap();

        let opts = RuntimeOptions {
            fixture_mode: true,
            ..Default::default()
        };
        cx.update(|cx| register_globals(cx, opts.clone(), None));
        let mut loaded = LoadedWorkspace::empty(Some("remote".into()));
        loaded.connection_id = "remote-1".into();
        loaded.sidebar.agents = vec![
            agent("alpha", "Alpha"),
            agent("beta", "Beta"),
            agent("hidden", "Hidden"),
            agent("gamma", "Gamma"),
        ];
        loaded.sidebar.hidden_agents = sv(&["hidden"]);

        let win = cx.add_window(|_, cx| {
            WingsWorkspace::from_loaded(loaded.clone(), ConnectionMode::Fixture, opts.clone(), cx)
        });
        let p1 = path.clone();
        win.update(cx, |ws, w, cx| {
            // First window frame already ran `sync_agent_order` via `clarify::sync`.
            assert!(ws.workspace.sidebar.agent_order_hydrated);
            assert_eq!(
                ws.workspace.sidebar.connection_id.as_deref(),
                Some("remote-1")
            );
            ws.workspace.sidebar.agent_order_hydrated = false;
            ws.workspace.sidebar.connection_id = None;
            assert!(hydrate_agent_order_at(ws, Some(&p1)));
            assert!(!hydrate_agent_order_at(ws, Some(&p1)));
            assert!(sync_connection_id(ws));
            assert!(!sync_connection_id(ws));
            assert_eq!(
                ws.workspace.sidebar.connection_id.as_deref(),
                Some("remote-1")
            );

            let before: Vec<&str> = sort_agents_with_order(
                ws.workspace.sidebar.visible_agents(),
                ws.workspace
                    .sidebar
                    .agent_order_by_machine
                    .get("remote-1")
                    .map(Vec::as_slice),
            )
            .into_iter()
            .map(|a| a.profile.as_str())
            .collect();
            assert_eq!(before, vec!["beta", "alpha", "gamma"]);

            assert!(ws.workspace.sidebar.apply(SidebarAction::ReorderAgent {
                machine_key: "remote-1".into(),
                from_profile: "gamma".into(),
                to_profile: "beta".into(),
            }));
            assert!(flush_dirty_agent_order_at(ws, Some(&p1)));
            assert!(!ws.workspace.sidebar.agent_order_dirty);

            // End-to-end handle_sidebar_action routes through sidebar_extra + clear_if_stale.
            ws.handle_sidebar_action(
                SidebarAction::ReorderAgent {
                    machine_key: "remote-1".into(),
                    from_profile: "alpha".into(),
                    to_profile: "gamma".into(),
                },
                w,
                cx,
            );
            assert!(!ws.workspace.sidebar.agent_order_dirty);
            assert_eq!(
                ws.workspace.sidebar.agent_order_by_machine["remote-1"],
                sv(&["removed", "alpha", "gamma", "beta"])
            );

            ws.handle_sidebar_action(SidebarAction::ToggleAgent("alpha".into()), w, cx);
            assert!(ws.workspace.sidebar.is_agent_collapsed("alpha"));
        })
        .unwrap();

        assert_eq!(
            load_agent_order_by_machine_from(&path)["remote-1"],
            sv(&["removed", "gamma", "beta", "alpha"])
        );

        // State presets skip hydration and persistence.
        let mut preset_opts = opts;
        preset_opts.state_preset = Some("landing".into());
        let p2 = path.clone();
        let win2 = cx.add_window(|_, cx| {
            WingsWorkspace::from_loaded(loaded, ConnectionMode::Fixture, preset_opts, cx)
        });
        win2.update(cx, |ws, _, _| {
            assert!(!hydrate_agent_order_at(ws, Some(&p2)));
            ws.workspace.sidebar.agent_order_dirty = true;
            assert!(!flush_dirty_agent_order_at(ws, Some(&p2)));
        })
        .unwrap();
    }
}
