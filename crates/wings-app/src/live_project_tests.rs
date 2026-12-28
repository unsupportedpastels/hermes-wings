//! Unit tests for [`super`] (`live_project`).
use super::*;
use crate::upstream::GatewayPortalUpstream;
use tokio::sync::mpsc::unbounded_channel;
use wings_protocol::api::Connection;
use wings_shell::{PluginStatusItem, PluginStatusSide};

#[test]
fn projects_running_background_count_and_status_grip() {
    crate::install_test_guards();
    let mut c = Client::new(unbounded_channel().0);
    let tok = ["opaque", "live", "tok", "9876"].join("-");
    let (mut cn, up) = (Connection::default(), GatewayPortalUpstream::offline());
    (cn.url, cn.token) = ("http://127.0.0.1:18643".into(), tok.clone());
    let mut live = LiveState::new(up.shared_client());
    let (mut ws, mut sh) = (LoadedWorkspace::empty(None), ShellState::default());
    let g = |w: &LoadedWorkspace| {
        let x = &w.composer;
        (x.background_task_count, x.show_status_grip)
    };
    (ws.composer.voice_active, ws.composer.transcribing) = (true, true);
    project_client(&c, &mut live, &mut ws, &mut sh);
    assert!(ws.composer.voice_active && ws.composer.transcribing);
    assert!(g(&ws) == (0, false) && !sh.tabs[0].has_session);
    let ps = json!({"processes":[{"id":"p1","status":"running","command":"hermes index compact"},{"id":"p2","status":"exited","command":"echo ok"},{"id":"p3","status":"failed","command":"false"},{"id":"p4","command":"sleep 60"}]});
    c.tabs[0].chat.status_stack.apply_process_list(&ps);
    project_client(&c, &mut live, &mut ws, &mut sh);
    assert_eq!(g(&ws), (2, true));
    c.tabs[0].chat.status_stack.dismiss_background("p1");
    project_client(&c, &mut live, &mut ws, &mut sh);
    assert_eq!(ws.composer.background_task_count, 1);
    c.connect(cn.clone());
    c.tabs[0].chat.stored = "s-live".into();
    (c.phase, c.tabs[0].error) = (Phase::Online, format!("rpc failed for {tok}"));
    project_client(&c, &mut live, &mut ws, &mut sh);
    assert!(sh.tabs[0].has_session);
    let bn = |w: &LoadedWorkspace| w.transcript.error_banner.as_deref().unwrap().to_owned();
    assert!(bn(&ws).contains("[redacted]") && !bn(&ws).contains(&tok));
    up.set_connection(Some(cn));
    (c.tabs[0].error, c.phase) = (String::new(), Phase::Lost);
    c.recovery.reason = format!("dropped {tok}");
    project_client(&c, &mut live, &mut ws, &mut sh);
    assert!(!bn(&ws).contains(&tok) && ws.composer.placeholder == "Ask Hermes anything");
    c.tabs.clear();
    project_client(&c, &mut live, &mut ws, &mut sh);
    assert!(g(&ws) == (0, false) && !bn(&ws).contains(&tok));
    let cv = |w: &LoadedWorkspace| w.build_status_bar(None).client_version;
    assert_eq!(cv(&ws).as_deref(), Some(crate::APP_VERSION));
    ws.backend_version = Some("0.20.0".into());
    assert_eq!(cv(&ws).as_deref(), Some("0.20.0"));
    ws.agents[0].card.display_name = "Ada".into();
    assert!(ws.select_agent("default", None) && ws.composer.placeholder == "Ask Ada anything");
}

#[test]
fn clarify_card_id_includes_decision_id_and_isolates_selections() {
    macro_rules! b { ($($t:tt)*) => { $($t)* }; }
    b! {
        crate::install_test_guards(); let mut c = Client::new(unbounded_channel().0);
        let (vid, up, mut live) = (c.tabs[0].view_id, GatewayPortalUpstream::offline(), LiveState::new(GatewayPortalUpstream::offline().shared_client())); let _ = up;
        let (mut ws, mut sh) = (LoadedWorkspace::empty(None), ShellState::default());
        let ask = |c: &mut Client, id: Value, q: &str| { c.tabs[0].chat.questions.clear(); c.tabs[0].chat.ask(id, None, false, json!({"questions":[{"qid":"q0","question":q,"choices":["A","B"]}]})); };
        let cid = |w: &LoadedWorkspace| w.transcript.messages.iter().find_map(|m| m.clarify.as_ref()).unwrap().id.clone();
        ask(&mut c, json!("p1"), "First?"); project_client(&c, &mut live, &mut ws, &mut sh);
        let id1 = cid(&ws); assert!(id1 == format!("clarify-{vid}-{}", json!("p1")) && live.clarify_decisions.contains_key(&id1));
        ws.transcript.clarify_selections.insert(id1.clone(), "A".into());
        ask(&mut c, json!("p2"), "Second?"); project_client(&c, &mut live, &mut ws, &mut sh);
        let id2 = cid(&ws); assert!(id2 == format!("clarify-{vid}-{}", json!("p2")) && id2 != id1 && !ws.transcript.clarify_selections.contains_key(&id2));
        assert!(!live.clarify_decisions.contains_key(&id1) && live.clarify_decisions.contains_key(&id2));
        ask(&mut c, json!(1), "Num?"); project_client(&c, &mut live, &mut ws, &mut sh); let n_id = cid(&ws);
        ask(&mut c, json!("1"), "Str?"); project_client(&c, &mut live, &mut ws, &mut sh);
        assert!(n_id != cid(&ws) && n_id == format!("clarify-{vid}-1"));
    }
}

#[test]
fn roster_display_name_suppresses_machine_name_only_when_remote() {
    crate::install_test_guards();
    let mut c = Client::new(unbounded_channel().0);
    c.phase = Phase::Online;
    let mut def = RosterAgent::from_name("default".into());
    (def.display_name, def.display_name_from_machine) = ("Spark".into(), true);
    let mut ops = RosterAgent::from_name("ops".into());
    (ops.display_name, ops.display_name_from_machine) = ("Spark Ops".into(), true);
    let mut explicit = RosterAgent::from_name("ada".into());
    explicit.display_name = "Ada".into();
    c.roster_rows = vec![def, ops, explicit];
    let mut live = LiveState::new(GatewayPortalUpstream::offline().shared_client());
    let (mut ws, mut sh) = (LoadedWorkspace::empty(None), ShellState::default());
    let item = PluginStatusItem {
        id: "st".into(),
        plugin_id: "demo".into(),
        side: PluginStatusSide::Left,
        text: "OK".into(),
        tooltip: None,
        icon: None,
        order: 0,
        clickable: true,
    };
    sh.status_bar.plugin_status_items = vec![item.clone()];

    ws.connection_id = "LOCAL".into();
    project_client(&c, &mut live, &mut ws, &mut sh);
    let local_names: Vec<&str> = ws
        .agents
        .iter()
        .map(|a| a.card.display_name.as_str())
        .collect();
    assert_eq!(local_names, vec!["Spark", "Spark Ops", "Ada"]);
    assert_eq!(sh.status_bar.plugin_status_items, vec![item]);

    ws.connection_id = "spark".into();
    project_client(&c, &mut live, &mut ws, &mut sh);
    let remote_names: Vec<&str> = ws
        .agents
        .iter()
        .map(|a| a.card.display_name.as_str())
        .collect();
    assert_eq!(remote_names, vec!["Hermes", "ops", "Ada"]);
}
