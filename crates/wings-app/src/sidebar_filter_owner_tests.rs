use super::*;
use crate::upstream::GatewayPortalUpstream;
use tokio::sync::mpsc::unbounded_channel;
use wings_sidebar::model::{
    BranchClusterModel, FleetMachineGroup, HostConnectionState, encode_fleet_agent_target,
};

fn archived_entry(id: &str, root: Option<&str>) -> Entry {
    let mut s = SidebarSession::default();
    (s.id, s.archived, s.profile, s.connection_id) = (
        id.into(),
        true,
        Some("default".into()),
        Some("local".into()),
    );
    s.lineage_root_id = root.map(str::to_owned);
    (s, 0, 0.0)
}

#[test]
fn rebuild_archived_selects_scoped_session_and_preserves_filter_menu_open() {
    crate::install_test_guards();
    let client = Client::new(unbounded_channel().0);
    let live = LiveState::new(GatewayPortalUpstream::offline().shared_client());
    let mut ws = LoadedWorkspace::empty(None);
    ws.active_session_id = Some("old-alias".into());
    ws.sidebar.selected_agent = Some("default".into());
    ws.sidebar.filter.menu_open = true;
    let archived = [archived_entry("new-live", Some("old-alias"))];

    rebuild_archived_active_agent(&client, &live, &mut ws, &archived);
    assert!(ws.sidebar.filter.menu_open);
    assert!(ws.sidebar.clusters[0].parent.selected);

    ws.sidebar.filter.menu_open = false;
    rebuild_archived_active_agent(&client, &live, &mut ws, &archived);
    assert!(!ws.sidebar.filter.menu_open);
    assert!(ws.sidebar.clusters[0].parent.selected);

    // Secondary fleet target must not be biased by a local row with the same session id.
    ws.active_session_id = Some("shared".into());
    ws.sidebar.selected_agent = Some(encode_fleet_agent_target("studio", "default"));
    ws.sidebar.fleet_groups = vec![FleetMachineGroup {
        connection_id: "studio".into(),
        label: "Studio".into(),
        status: HostConnectionState::Connected,
        deferred: false,
        agents: Vec::new(),
    }];
    let mut remote_row = ChatRowModel::default();
    (remote_row.id, remote_row.profile, remote_row.connection_id) = (
        "shared".into(),
        Some("default".into()),
        Some("studio".into()),
    );
    ws.sidebar.agent_clusters.insert(
        "studio".into(),
        vec![BranchClusterModel {
            parent: remote_row,
            ..BranchClusterModel::default()
        }],
    );
    let dup = [archived_entry("shared", None)];
    rebuild_archived_active_agent(&client, &live, &mut ws, &dup);
    assert!(!ws.sidebar.clusters[0].parent.selected);
    assert!(ws.sidebar.agent_clusters["studio"][0].parent.selected);
}
