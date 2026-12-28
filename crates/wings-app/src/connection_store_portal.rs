//! Preserves native Light Portal `portalAgentId` on saved Cloud connections
//! (`57e13c5aca`: `SERVER_FIELDS` in `hermes_cli/gateway_connections.py`).
//!
//! `portalAgentId` is never accepted from a client/editor save payload, is kept
//! across edits only for the same `cloud` kind and normalized URL, and yields to
//! a complete `cloudAccountId` + `cloudMachineId` machine-sync pair.

use serde_json::{Map, Value};

use super::{ConnectionExtras, merge_extras, opt_str, put_opt};

/// Writes kind-specific optional fields (`agentExec`, `portalAgentId`) to a disk entry.
pub(super) fn write_kind_fields(ext: &ConnectionExtras, kind: &str, m: &mut Map<String, Value>) {
    if kind == "ssh" {
        put_opt(m, "agentExec", ext.agent_exec.filter(|&b| b));
    } else if kind == "cloud" {
        put_opt(m, "portalAgentId", ext.portal_agent_id.clone());
    }
}

/// Drops kind-specific fields that do not belong to `kind`.
pub(super) fn strip_foreign_kind(ext: &mut ConnectionExtras, kind: &str) {
    if kind != "ssh" {
        ext.agent_exec = None;
    }
    if kind != "cloud" {
        ext.portal_agent_id = None;
    }
}

fn has_cloud_machine_link(o: &Map<String, Value>) -> bool {
    opt_str(o, "cloudAccountId").is_some() && opt_str(o, "cloudMachineId").is_some()
}

/// Reads `portalAgentId` from a stored/desktop connection object when `kind` is
/// `"cloud"` and no complete `cloudAccountId` + `cloudMachineId` pair is present.
pub(super) fn parse_portal_agent_id(kind: &str, o: &Map<String, Value>) -> Option<String> {
    if kind != "cloud" || has_cloud_machine_link(o) {
        return None;
    }
    opt_str(o, "portalAgentId")
        .or_else(|| opt_str(o, "portal_agent_id"))
        .map(str::to_owned)
}

/// Merges incoming editor/bridge extras while preserving `portal_agent_id` as a
/// server-owned field: kept only when editing the same `kind` at the same URL.
pub(crate) fn merge_saved_extras(
    patch: Option<(&Map<String, Value>, bool)>,
    prev: Option<&ConnectionExtras>,
    same_kind: bool,
    same_url: bool,
) -> ConnectionExtras {
    let mut ext = patch.map_or_else(
        || prev.cloned().unwrap_or_default(),
        |(o, rk)| merge_extras(o, prev, same_kind, rk),
    );
    ext.portal_agent_id = if same_kind && same_url {
        prev.and_then(|p| p.portal_agent_id.clone())
    } else {
        None
    };
    ext.sanitize()
}

#[cfg(test)]
mod tests {
    use super::super::{load_registry_from, save_registry_to};
    use super::*;
    use serde_json::json;

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "wings-portal-agent-{tag}-{}-{}",
            std::process::id(),
            super::super::now_epoch_ms()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn round_trips_portal_agent_id_and_respects_sync_link_precedence() {
        let dir = temp_dir("rt");
        let path = dir.join("connections.json");
        let raw = json!({
            "version": 2,
            "primary": "atlas",
            "connections": [
                { "id": "atlas", "kind": "cloud", "label": "Atlas", "url": "https://a.example.test", "portalAgentId": "  agt_1  " },
                { "id": "synced", "kind": "cloud", "label": "Synced", "url": "https://s.example.test", "cloudAccountId": "u1", "cloudMachineId": "m1", "portalAgentId": "stale" },
                { "id": "half", "kind": "cloud", "label": "Half", "url": "https://h.example.test", "cloudAccountId": "u1", "portalAgentId": " agt_3 " },
                { "id": "plain", "kind": "remote", "label": "Plain", "url": "https://r.example.test", "portalAgentId": "drop-me" }
            ]
        });
        std::fs::write(&path, serde_json::to_vec(&raw).unwrap()).unwrap();
        let loaded = load_registry_from(&path).unwrap();
        assert_eq!(
            loaded.extras["atlas"].portal_agent_id.as_deref(),
            Some("agt_1")
        );
        assert!(!loaded.extras.contains_key("synced"));
        assert_eq!(
            loaded.extras["half"].portal_agent_id.as_deref(),
            Some("agt_3")
        );
        assert!(!loaded.extras.contains_key("plain"));

        save_registry_to(&path, &loaded).unwrap();
        let reloaded = load_registry_from(&path).unwrap();
        assert_eq!(
            reloaded.extras["atlas"].portal_agent_id.as_deref(),
            Some("agt_1")
        );
        let atlas = reloaded.entries.iter().find(|c| c.id == "atlas").unwrap();
        assert_eq!(
            atlas.to_desktop_json(&reloaded.extras["atlas"])["portalAgentId"],
            "agt_1"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn merge_saved_extras_keeps_portal_agent_id_only_for_same_cloud_url_and_ignores_editor_input() {
        let prev = ConnectionExtras {
            portal_agent_id: Some("agt-atlas".into()),
            cloud_org: Some("org-a".into()),
            ..ConnectionExtras::default()
        };
        let editor = json!({ "label": "Renamed", "portalAgentId": "spoofed", "org": "org-b" });
        let map = editor.as_object().unwrap();

        // Same kind + same URL keeps stored portalAgentId and ignores editor's value.
        let same = merge_saved_extras(Some((map, true)), Some(&prev), true, true);
        assert_eq!(same.portal_agent_id.as_deref(), Some("agt-atlas"));
        assert_eq!(same.cloud_org.as_deref(), Some("org-b"));

        // Moving to a different URL drops portalAgentId.
        let moved = merge_saved_extras(Some((map, true)), Some(&prev), true, false);
        assert_eq!(moved.portal_agent_id, None);

        // Changing kind drops portalAgentId.
        let switched = merge_saved_extras(Some((map, true)), Some(&prev), false, true);
        assert_eq!(switched.portal_agent_id, None);

        // New row ignores portalAgentId from editor.
        let created = merge_saved_extras(Some((map, true)), None, false, false);
        assert_eq!(created.portal_agent_id, None);
    }
}
