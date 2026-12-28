use super::*;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel as chan};

fn connected_client(url: &str) -> (Client, UnboundedReceiver<Command>) {
    let (tx, mut rx) = chan();
    let mut c = Client::new(tx);
    c.connect(Connection {
        url: url.into(),
        token: "tok-a".into(),
        profile: "default".into(),
        oauth: false,
    });
    let _ = rx.try_recv();
    (c, rx)
}

#[test]
fn poll_history_is_noop_when_tabs_empty_or_selected_oob() {
    let (tx, mut rx) = chan();
    let mut c = Client::new(tx);
    for (clear, sel, route) in [
        (false, 99, Some(42)),
        (true, 0, None),
        (false, 99, Some(42)),
    ] {
        if clear {
            c.tabs.clear();
        }
        (c.selected, c.routing) = (sel, route);
        c.poll_history(|| {});
    }
    assert!(c.tabs.is_empty() && rx.try_recv().is_err());
}

#[test]
fn retarget_copies_oauth_to_matching_url_parked_slots_only() {
    let (mut c, mut rx) = connected_client("https://a.invalid");
    c.set_agents_for_test(vec!["default".into(), "beta".into(), "gamma".into()]);
    let beta = c.ensure_agent("beta").unwrap();
    let _ = rx.try_recv();
    let gamma = c.ensure_agent("gamma").unwrap();
    let _ = rx.try_recv();
    let gp = c.parked.get_mut(&gamma).unwrap();
    let g = gp.connection.as_mut().unwrap();
    (g.url, g.token, g.oauth) = ("https://b.invalid".into(), "tok-b".into(), false);
    let cred = |c: &Client, slot: u64| {
        let conn = c.parked[&slot].connection.as_ref().unwrap();
        (conn.token.clone(), conn.oauth)
    };
    let rt = |c: &mut Client, u: &str, t: &str, o| c.retarget(u.into(), t.into(), o);
    let u = rt(&mut c, "https://a.invalid", "b-1", true).unwrap();
    assert_eq!((u.token.as_str(), u.oauth), ("b-1", true));
    assert!(matches!(rx.try_recv(), Ok(Command::Connect(x)) if x.token == "b-1" && x.oauth));
    assert_eq!(cred(&c, beta), ("b-1".into(), true));
    assert_eq!(cred(&c, gamma), ("tok-b".into(), false));

    rt(&mut c, "https://a.invalid", "st-2", false).unwrap();
    let _ = rx.try_recv();
    assert_eq!(cred(&c, beta), ("st-2".into(), false));

    rt(&mut c, "https://b.invalid", "b-2", true).unwrap();
    assert_eq!(cred(&c, beta), ("st-2".into(), false));
    assert_eq!(cred(&c, gamma), ("b-2".into(), true));

    c.connection = None;
    assert!(rt(&mut c, "https://b.invalid", "x", false).is_none());
    assert_eq!(cred(&c, gamma), ("b-2".into(), true));
}

#[test]
fn approval_cancelled_ignores_null_request_ids() {
    let (tx, _rx) = chan();
    let mut c = Client::new(tx);
    c.phase = Phase::Online;
    c.chat.id = "s1".into();
    c.chat
        .ask(json!("p-no-rid"), None, true, json!({"command": "ls"}));
    c.chat
        .ask(json!("p-rid"), None, true, json!({"request_id": "rid-1"}));

    c.notify(json!({"type": "approval.cancelled", "payload": {"request_ids": [null]}}));
    assert_eq!(c.chat.questions.len(), 2);

    c.notify(json!({"type": "approval.cancelled", "payload": {"request_ids": ["rid-1", null]}}));
    assert_eq!(c.chat.questions.len(), 1);
    assert_eq!(c.chat.questions[0].id, "p-no-rid");
}

#[test]
fn reopen_pops_already_open_tip_alias() {
    let (tx, _rx) = chan();
    let mut c = Client::new(tx);
    c.phase = Phase::Online;
    let mk_closed = |stored: &str| ClosedTab {
        view: 0,
        before: None,
        workspace_mode: WorkspaceMode::Sessions,
        bot_root: None,
        slot: 0,
        parked: false,
        draft_directory: None,
        lookup: stored.into(),
        stored: stored.into(),
        draft: String::new(),
        draft_key: String::new(),
        profile: "default".into(),
        files: attachments::Files::default(),
        by_user: true,
        unsent: queue::Unsent::default(),
        model: Model::default(),
        effort: None,
    };
    c.closed.push(mk_closed("s0"));
    c.closed.push(mk_closed("s1"));
    c.tabs[0].chat.stored = "s1".into();
    c.tabs[0].chat.id = "t1".into();
    c.tabs[0].lookup = "t1".into();
    c.new_tab();
    assert_eq!(c.selected, 1);

    c.reopen();
    assert_eq!(c.selected, 0);
    assert_eq!(c.closed.len(), 1);
    assert_eq!(c.closed[0].stored, "s0");

    c.reopen();
    assert!(c.closed.is_empty());
    assert_eq!(c.tabs[c.selected].chat.stored, "s0");
}

#[test]
fn deref_and_deref_mut_are_total_across_oob_tab_cases() {
    fn assert_send<T: Send>() {}
    assert_send::<Client>();

    let (tx, _rx) = chan();
    let mut fresh = Client::new(tx);
    assert_eq!(
        (fresh.tabs.len(), fresh.selected, fresh.routing),
        (1, 0, None)
    );
    assert_eq!(fresh.active_tab().map(|t| t.view_id), Some(0));
    assert_eq!(fresh.active_tab_mut().map(|t| t.view_id), Some(0));

    for (keep, sel, route) in Client::oob_tab_cases().into_iter().chain([(0, 0, Some(0))]) {
        let (tx, _rx) = chan();
        let mut c = Client::new(tx);
        c.tabs.truncate(keep);
        (c.selected, c.routing) = (sel, route);
        assert!(c.active_tab().is_none());
        let _ = c.view_id;
        assert_eq!(c.tabs.len(), keep);
        assert_eq!(c.tabs.is_empty(), keep == 0);
        c.draft = "ok".into();
        assert_eq!((c.tabs.len(), c.selected, c.routing), (1, 0, None));
        assert_eq!(c.tabs[0].draft, "ok");
    }

    // Valid routing with OOB selected preserves `selected` so background-tab unread checks stay intact.
    let (tx, _rx) = chan();
    let mut c = Client::new(tx);
    (c.selected, c.routing) = (99, Some(0));
    assert_eq!(c.view_id, 0);
    c.draft = "routed".into();
    assert_eq!((c.selected, c.routing), (99, Some(0)));
    assert_eq!(c.tabs[0].draft, "routed");

    // `rpc` records `owner: None` when tabs are empty rather than inventing the fallback `view_id`.
    let (tx, mut rx) = chan();
    let mut c = Client::new(tx);
    c.phase = Phase::Online;
    c.tabs.clear();
    c.rpc(Action::Stop, "prompt.cancel", json!({}));
    assert!(matches!(rx.try_recv(), Ok(Command::Rpc { .. })));
    assert_eq!(c.pending[&c.next_id].owner, None);
    assert!(c.tabs.is_empty());
}

#[test]
fn close_updates_routing_clamps_selected_and_keeps_draft() {
    for initial_route in [None, Some(0), Some(1), Some(5)] {
        let (tx, _rx) = chan();
        let mut c = Client::new(tx);
        c.phase = Phase::Online;
        c.routing = initial_route;
        c.close_confirmed(0);
        assert_eq!((c.tabs.len(), c.selected, c.routing), (1, 0, None));
        let _ = c.view_id;
    }

    for (route, want) in [
        (Some(0), Some(0)),
        (Some(1), None),
        (Some(2), Some(1)),
        (Some(3), None),
    ] {
        let (tx, _rx) = chan();
        let mut c = Client::new(tx);
        c.phase = Phase::Online;
        c.new_tab();
        c.new_tab();
        (c.selected, c.routing) = (99, route);
        c.close_confirmed(1);
        assert_eq!(c.tabs.len(), 2);
        assert_eq!((c.selected, c.routing), (1, want));
        let _ = c.view_id;
    }
}

#[test]
fn unshelve_with_tab_reorder_reopen_and_event_preserve_tab_invariants() {
    // Shorter and empty shelves clear stale routing and keep at least one tab.
    let (tx, _rx) = chan();
    let mut src = Client::new(tx);
    src.draft = "shelved".into();
    let short_shelf = src.shelve();
    src.tabs.clear();
    let empty_shelf = src.shelve();

    let (tx, _rx) = chan();
    let mut c = Client::new(tx);
    c.phase = Phase::Online;
    c.new_tab();
    c.routing = Some(5);
    c.unshelve(short_shelf);
    assert_eq!((c.tabs.len(), c.selected, c.routing), (1, 0, None));
    assert_eq!(c.draft, "shelved");
    c.routing = Some(5);
    c.unshelve(empty_shelf);
    assert_eq!((c.tabs.len(), c.selected, c.routing), (1, 0, None));
    let _ = c.view_id;

    // `with_tab` drops a saved routing cursor when the closure closes that outer tab,
    // while leaving a pre-existing OOB routing guard intact (not silently retargeting `selected`).
    let (tx, _rx) = chan();
    let mut c = Client::new(tx);
    c.phase = Phase::Online;
    c.new_tab();
    c.routing = Some(42);
    c.with_tab(0, |_| {});
    assert_eq!(c.routing, Some(42));
    c.routing = Some(1);
    c.with_tab(0, |c| c.close_confirmed(1));
    assert_eq!((c.tabs.len(), c.selected, c.routing), (1, 0, None));
    let _ = c.view_id;

    // `reorder_tabs` remaps routing by `view_id` and clamps OOB `selected`.
    c.new_tab();
    let (v0, v1) = (c.tabs[0].view_id, c.tabs[1].view_id);
    (c.selected, c.routing) = (99, Some(0));
    c.reorder_tabs(&[v1], Some(v0));
    assert_eq!((c.tabs[0].view_id, c.tabs[1].view_id), (v1, v0));
    assert_eq!((c.selected, c.routing), (1, Some(1)));

    // `open_owned_mode` and `branch_receipt` clamp OOB `selected` on exit.
    c.tabs[0].chat.stored = "s-existing".into();
    (c.selected, c.routing) = (99, Some(0));
    c.open_owned("s-existing");
    assert!(c.selected < c.tabs.len() && c.routing.is_none_or(|i| i < c.tabs.len()));
    (c.selected, c.routing) = (99, Some(0));
    c.open_owned("s-new");
    assert!(c.selected < c.tabs.len() && c.routing.is_none_or(|i| i < c.tabs.len()));
    (c.selected, c.routing) = (99, Some(0));
    c.branch_receipt(&json!({"branched_session_id": "s-child"}));
    assert!(c.selected < c.tabs.len() && c.routing.is_none_or(|i| i < c.tabs.len()));

    // `reopen` with empty tabs and stale cursors restores a draft without panicking.
    c.routing = None;
    c.new_tab();
    c.draft = "restore-me".into();
    c.close_confirmed(c.selected);
    c.tabs.clear();
    (c.selected, c.routing) = (99, Some(7));
    c.reopen();
    assert_eq!((c.tabs.len(), c.selected, c.routing), (1, 0, None));
    assert_eq!(c.draft, "restore-me");

    // `Client::event` with empty tabs and an ownerless `Event::Result` never panics or allocates a tab.
    let (tx, _rx) = chan();
    let mut c = Client::new(tx);
    c.phase = Phase::Online;
    c.rpc(Action::Models, "model.options", json!({}));
    let id = c.next_id;
    assert!(c.pending.contains_key(&id));
    c.tabs.clear();
    c.event(Event::Result {
        id,
        result: Err("down".into()),
    });
    assert!(c.tabs.is_empty());
    c.reduce(Event::Result {
        id,
        result: Err("down".into()),
    });
    assert!(c.tabs.is_empty() && !c.pending.contains_key(&id));
    let _ = c.view_id;
}
