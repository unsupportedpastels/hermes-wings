//! Projection and decision tests for approval receipts.
use super::ack_mounted;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::ProtocolClientGlobal;
use crate::live_client::LiveState;
use crate::live_project::project_client;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{RuntimeOptions, install_test_guards};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_protocol::api::Command;
use wings_protocol::core::{Client, Phase, Tab};
use wings_shell::model::ShellState;
use wings_transcript::model::ApprovalChoice;

/// Each test uses its own session id because receipts are shared per thread.
fn client(session: &str) -> (Client, UnboundedReceiver<Command>) {
    let (tx, rx) = unbounded_channel();
    let mut c = Client::new(tx);
    c.phase = Phase::Online;
    let mut tab = Tab::new(41);
    (tab.chat.id, tab.chat.stored) = (session.into(), session.into());
    c.tabs = vec![tab];
    c.selected = 0;
    ask(&mut c, "p1");
    (c, rx)
}

fn ask(c: &mut Client, id: &str) {
    let data = json!({"command": "make", "choices": ["once", "session", "always", "deny"]});
    let generation = Some(c.tabs[0].chat.generation);
    c.tabs[0].chat.ask(json!(id), generation, true, data);
}

fn sent(rx: &mut UnboundedReceiver<Command>, want: &str) -> Vec<Value> {
    std::iter::from_fn(|| rx.try_recv().ok())
        .filter_map(|c| match c {
            Command::Rpc { method, params, .. } if method == want => Some(params),
            _ => None,
        })
        .collect()
}

#[test]
fn projection_acknowledges_each_mounted_card_once() {
    install_test_guards();
    let (mut c, mut rx) = client("glue-once");
    let http = crate::upstream::GatewayPortalUpstream::offline().shared_client();
    let mut live = LiveState::new(http);
    let (mut ws, mut shell) = (LoadedWorkspace::empty(None), ShellState::default());
    project_client(&c, &mut live, &mut ws, &mut shell);
    let want = json!({"session_id": "glue-once", "request_id": "p1", "profile": "default"});
    assert_eq!(sent(&mut rx, "approval.received"), [want]);
    assert_eq!(live.approval_decisions.len(), 1);

    // Forced re-projection remounts the card without another receipt.
    live.last_timeline_rev = None;
    project_client(&c, &mut live, &mut ws, &mut shell);
    assert!(sent(&mut rx, "approval.received").is_empty());

    ask(&mut c, "p2");
    project_client(&c, &mut live, &mut ws, &mut shell);
    let next = sent(&mut rx, "approval.received");
    assert_eq!(next.len(), 1);
    assert_eq!(next[0]["request_id"], "p2");
    assert_eq!(ack_mounted(&c, &c.tabs[0]), 0);
}

#[gpui::test]
fn always_decision_reaches_the_gateway(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let (c, mut rx) = client("glue-always");
    assert_eq!(ack_mounted(&c, &c.tabs[0]), 1);
    let card = c.tabs[0].approval_cards().remove(0);
    assert!(card.allow_always);
    cx.update(|cx| cx.set_global(ProtocolClientGlobal(c)));
    let win = cx.add_window(|_, cx| {
        WingsWorkspace::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Connected,
            RuntimeOptions::default(),
            cx,
        )
    });
    win.update(cx, |ws, _, cx| {
        ws.project_client_now(cx);
        let id = card.key.clone();
        crate::approval_glue::answer(ws, &id, ApprovalChoice::Always, None, cx);
        // The sent card stays mounted as waiting until the gateway confirms it.
        let tab = &cx.global::<ProtocolClientGlobal>().0.tabs[0];
        assert!(tab.approval_cards()[0].waiting);
    })
    .expect("window");
    let calls: Vec<(String, Value)> = std::iter::from_fn(|| rx.try_recv().ok())
        .filter_map(|c| match c {
            Command::Rpc { method, params, .. } => Some((method, params)),
            _ => None,
        })
        .collect();
    let count = |want: &str| calls.iter().filter(|(m, _)| m == want).count();
    assert_eq!(count("approval.received"), 1);
    assert_eq!(count("approval.respond"), 1);
    let respond = calls.iter().find(|(m, _)| m == "approval.respond");
    assert_eq!(respond.expect("respond").1["choice"], "always");
}
