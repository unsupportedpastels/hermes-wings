use super::*;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

fn fixture() -> (Client, UnboundedReceiver<Command>) {
    let (tx, mut rx) = unbounded_channel();
    let mut c = Client::new(tx);
    c.connect(Connection {
        url: "https://gateway.invalid".into(),
        token: "tok".into(),
        profile: "atlas".into(),
        ..Default::default()
    });
    while rx.try_recv().is_ok() {}
    c.phase = Phase::Online;
    c.tabs[0].profile = "atlas".into();
    c.chat = Chat::snapshot(&json!({
        "session_id": "run", "stored_session_id": "saved", "subscription_id": "sub",
        "revision": 4, "execution_generation": 9, "messages": [],
        "info": {"cwd": "/srv/old", "branch": "old"},
    }));
    c.chat.cwd = Some("/srv/old".into());
    c.chat.branch = Some("old".into());
    (c, rx)
}

fn rpc(rx: &mut UnboundedReceiver<Command>) -> (u64, String, Value) {
    match rx.try_recv() {
        Ok(Command::Rpc { id, method, params }) => (id, method, params),
        _ => panic!("expected one rpc"),
    }
}

fn receipt() -> Value {
    json!({"session_id": "run", "operation": "workspace", "cwd": "/srv/new", "branch": "main",
        "git_repo_root": "/srv/new", "revision": 5, "execution_generation": 10})
}

#[test]
fn move_sends_only_a_fenced_mutation_and_applies_its_receipt() {
    let (mut c, mut rx) = fixture();
    let mut moves = WorkspaceMoves::default();
    let target = c.workspace_target(c.view_id).unwrap();
    assert_eq!((target.profile(), target.session()), ("atlas", "run"));
    // An unrelated edit while the picker is open moves the fence, not the target.
    c.chat.revision = 6;
    let reply = c.move_workspace(&mut moves, &target, " /srv/new ").unwrap();
    let (id, method, p) = rpc(&mut rx);
    assert_eq!(method, "session.mutate");
    assert!(uuid::Uuid::parse_str(p["request_id"].as_str().unwrap()).is_ok());
    assert_eq!(
        p,
        json!({"session_id": "run", "profile": "atlas", "operation": "workspace",
            "request_id": p["request_id"], "expected_revision": 6, "expected_generation": 9,
            "payload": {"cwd": "/srv/new"}})
    );
    assert!(rx.try_recv().is_err());
    let mut done = receipt();
    done["revision"] = json!(7);
    c.event(Event::Result {
        id,
        result: Ok(done),
    });
    let v = reply.try_recv().unwrap().unwrap();
    let moved = c.apply_workspace_receipt("atlas", "run", &v).unwrap();
    assert_eq!(moved.git_repo_root.as_deref(), Some("/srv/new"));
    assert_eq!(c.chat.cwd.as_deref(), Some("/srv/new"));
    assert_eq!(c.chat.branch.as_deref(), Some("main"));
    assert_eq!((c.chat.revision, c.chat.generation), (7, 10));
}

#[test]
fn receipts_for_other_owners_or_older_revisions_change_nothing() {
    let (mut c, _rx) = fixture();
    for (key, bad) in [
        ("session_id", json!("other")),
        ("operation", json!("model")),
        ("profile", json!("birch")),
        ("cwd", json!("")),
        ("cwd", Value::Null),
    ] {
        let mut v = receipt();
        v[key] = bad;
        assert_eq!(c.apply_workspace_receipt("atlas", "run", &v), None, "{key}");
    }
    assert_eq!(c.chat.cwd.as_deref(), Some("/srv/old"));
    // A newer event already repainted this chat: the late receipt loses.
    c.chat
        .info(&json!({"revision": 8, "execution_generation": 12, "cwd": "/srv/newest"}));
    assert!(
        c.apply_workspace_receipt("atlas", "run", &receipt())
            .is_some()
    );
    assert_eq!(c.chat.cwd.as_deref(), Some("/srv/newest"));
}

#[test]
fn a_receipt_without_a_branch_clears_the_old_one() {
    let (mut c, _rx) = fixture();
    let mut v = receipt();
    v.as_object_mut().unwrap().remove("branch");
    let moved = c.apply_workspace_receipt("atlas", "run", &v).unwrap();
    assert_eq!((moved.branch, c.chat.branch.clone()), (None, None));
}

#[test]
fn the_gateway_event_alone_repaints_another_viewer() {
    let (mut c, _rx) = fixture();
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({"type": "session.updated", "profile": "atlas", "session_id": "run",
            "subscription_id": "sub", "seq": 3, "payload": receipt()}),
    });
    assert_eq!(c.chat.cwd.as_deref(), Some("/srv/new"));
    assert_eq!(c.chat.branch.as_deref(), Some("main"));
}

#[test]
fn busy_detached_offline_and_rebound_chats_are_blocked() {
    let (mut c, mut rx) = fixture();
    let view = c.view_id;
    let mut moves = WorkspaceMoves::default();
    let target = c.workspace_target(view).unwrap();
    let blocked = |c: &mut Client, m: &mut WorkspaceMoves, want| {
        assert_eq!(c.move_workspace(m, &target, "/srv/new").err(), Some(want));
    };
    c.chat.busy = true;
    blocked(&mut c, &mut moves, WorkspaceMoveBlock::Busy);
    c.chat.busy = false;
    c.chat.queued = 1;
    blocked(&mut c, &mut moves, WorkspaceMoveBlock::Busy);
    c.chat.queued = 0;
    c.chat.id = "elsewhere".into();
    blocked(&mut c, &mut moves, WorkspaceMoveBlock::Unavailable);
    c.chat.id.clear();
    blocked(&mut c, &mut moves, WorkspaceMoveBlock::Unavailable);
    c.chat.id = "run".into();
    c.phase = Phase::Lost;
    blocked(&mut c, &mut moves, WorkspaceMoveBlock::Unavailable);
    c.phase = Phase::Online;
    assert_eq!(
        c.workspace_target(view + 99),
        Err(WorkspaceMoveBlock::Unavailable)
    );
    assert_eq!(
        c.move_workspace(&mut moves, &target, "relative/dir").err(),
        Some(WorkspaceMoveBlock::InvalidFolder)
    );
    assert!(rx.try_recv().is_err());
}

#[test]
fn a_background_tab_moves_over_its_own_agent_connection() {
    let (mut c, mut rx) = fixture();
    let target = c.workspace_target(c.view_id).unwrap();
    c.set_agents_for_test(vec!["atlas".into(), "birch".into()]);
    assert!(c.new_agent_tab("birch"));
    let Ok(Command::Fork {
        commands: mut other,
        ..
    }) = rx.try_recv()
    else {
        panic!("expected a second agent connection");
    };
    while other.try_recv().is_ok() {}
    let (slot, selected) = (c.agent_slot(), c.selected);
    let mut moves = WorkspaceMoves::default();
    assert!(c.move_workspace(&mut moves, &target, "/srv/new").is_ok());
    assert_eq!(rpc(&mut rx).2["profile"], "atlas");
    assert!(other.try_recv().is_err());
    assert_eq!((c.agent_slot(), c.selected), (slot, selected));
}

#[test]
fn an_unknown_outcome_replays_the_exact_request_until_it_is_known() {
    let mut moves = WorkspaceMoves::default();
    let mut fence = WorkspaceFence {
        session: "run".into(),
        revision: 4,
        generation: None,
    };
    let first = moves.request("atlas", &fence, "/srv/a");
    assert!(first.get("expected_generation").is_none());
    let lost = Err("Gateway request timed out; outcome unknown".to_owned());
    moves.settle("atlas", "run", &lost);
    fence.revision = 5;
    assert_eq!(moves.request("atlas", &fence, "/srv/a"), first);
    // Another agent's same-id chat and another folder are separate requests.
    let other = moves.request("birch", &fence, "/srv/a");
    assert_ne!(other["request_id"], first["request_id"]);
    let second = moves.request("atlas", &fence, "/srv/b");
    assert_ne!(second["request_id"], first["request_id"]);
    assert_eq!(second["expected_revision"], 5);
    for known in [Ok(receipt()), Err("revision_conflict".to_owned())] {
        let before = moves.request("atlas", &fence, "/srv/b");
        moves.settle("atlas", "run", &known);
        let after = moves.request("atlas", &fence, "/srv/b");
        assert_ne!(after["request_id"], before["request_id"]);
    }
    for i in 0..200 {
        fence.session = format!("s{i}");
        moves.request("atlas", &fence, "/srv/a");
        assert!(moves.retained.len() <= MAX_RETAINED);
    }
}

#[test]
fn refusals_and_folders_are_classified() {
    use WorkspaceMoveError as E;
    for (raw, want) in [
        ("session_busy", E::Busy),
        ("revision_conflict", E::Changed),
        ("stale_generation", E::Changed),
        ("unknown method: session.mutate", E::Unsupported),
        ("Method not found", E::Unsupported),
        ("Gateway request timed out; outcome unknown", E::Unknown),
        ("invalid_params", E::Refused("invalid_params".into())),
    ] {
        assert_eq!(E::read(raw), want, "{raw}");
    }
    for ok in [
        "/",
        "/srv/a b",
        "~",
        "~/work",
        "C:\\work",
        "d:/work",
        "\\\\host\\share",
    ] {
        assert_eq!(clean_workspace_cwd(ok), Some(ok));
    }
    let long = format!("/{}", "x".repeat(MAX_CWD_BYTES));
    for bad in [
        "", "  ", "work", "./a", "../a", "~other", "C:work", "/a\nb", &long,
    ] {
        assert_eq!(clean_workspace_cwd(bad), None, "{bad:.20}");
    }
}

#[test]
fn slot_rpc_routes_to_parked_agent_and_checks_live_subscription_ownership() {
    let (mut c, mut rx) = fixture();
    assert_eq!(c.workspace_slot("atlas"), Some(0));
    assert_eq!(c.workspace_slot("cedar"), None);
    assert_eq!(c.workspace_target(c.view_id).unwrap().slot(), 0);
    c.set_agents_for_test(vec!["atlas".into(), "birch".into()]);
    assert!(c.new_agent_tab("birch"));
    let Ok(Command::Fork {
        slot: birch_slot,
        commands: mut other,
    }) = rx.try_recv()
    else {
        panic!("expected a second agent connection");
    };
    while other.try_recv().is_ok() {}
    c.phase = Phase::Online;
    let selected = c.selected;
    assert_eq!(c.workspace_slot("atlas"), Some(0));
    assert_eq!(c.workspace_slot("birch"), Some(birch_slot));

    for method in ["session.resume", "session.mutate", "session.detach"] {
        assert!(
            c.workspace_slot_rpc(0, "atlas", method, json!({"session_id": "cold"}))
                .is_some()
        );
        let (_, got, params) = rpc(&mut rx);
        assert_eq!(
            (got.as_str(), params["profile"].as_str()),
            (method, Some("atlas"))
        );
        assert!(other.try_recv().is_err());
        assert_eq!((c.agent_slot(), c.selected), (birch_slot, selected));
    }

    // Disconnecting the active agent does not block or redirect the parked online slot.
    c.phase = Phase::Lost;
    assert!(c.workspace_slot_online(0, "atlas"));
    assert!(!c.workspace_slot_online(birch_slot, "birch"));
    assert!(
        c.workspace_slot_rpc(0, "atlas", "session.detach", json!({"session_id": "cold"}))
            .is_some()
    );
    assert_eq!(rpc(&mut rx).1, "session.detach");
    assert!(other.try_recv().is_err());
    assert!(
        c.workspace_slot_rpc(0, "birch", "session.detach", json!({}))
            .is_none()
    );
    assert_eq!((c.agent_slot(), c.selected), (birch_slot, selected));

    // Only a live, non-retrying tab on the same slot with the matching subscription owns it.
    assert!(c.workspace_subscription_owned(0, "atlas", "run", "saved", "sub"));
    assert!(!c.workspace_subscription_owned(0, "atlas", "run", "saved", "tmp"));
    assert!(!c.workspace_subscription_owned(birch_slot, "birch", "run", "saved", "sub"));
    assert!(!c.workspace_subscription_owned(0, "atlas", "run", "saved", ""));
    c.tabs[0].retry = true;
    assert!(!c.workspace_subscription_owned(0, "atlas", "run", "saved", "sub"));
    c.tabs[0].chat.id.clear();
    c.tabs[0].chat.subscription.clear();
    assert!(!c.workspace_subscription_owned(0, "atlas", "run", "saved", "sub"));
}
