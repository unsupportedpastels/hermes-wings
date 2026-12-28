use super::*;

#[test]
fn denied_history_does_not_switch_auth_or_automatically_retry() {
    let (mut c, mut rx) = online(true);
    let server = serve(
        &mut c,
        vec![
            (401, json!({})),
            (403, json!({})),
            (
                200,
                page(
                    json!([{"id": 17,"profile":"another","role":"user","content":"other"}]),
                    None,
                ),
            ),
            (
                200,
                page(json!([{"id":17,"role":"user","content":"own"}]), None),
            ),
        ],
    );
    attach(&mut c, &mut rx);
    for i in 0..3 {
        load(&mut c);
        assert!(c.rows().is_empty());
        assert_eq!(c.history.button(), Some("Retry history"));
        if i < 2 {
            assert_eq!(c.history.error, Some("History access denied"));
        }
        assert!(rx.try_recv().is_err());
        c.history_click(c.view_id, c.binding);
    }
    load(&mut c);
    assert_eq!(c.rows()[0].text, "own");
    assert!(rx.try_recv().is_err());
    server.join().unwrap();
}

#[test]
fn one_use_never_uses_rest() {
    let (mut c, mut rx) = online(true);
    c.one_use = true;
    c.open_session("case");
    assert!(
        matches!(rx.try_recv(),Ok(Command::Rpc{method,params,..}) if method=="session.resume" && params["display_projection"]==true && params["omit_messages"].is_null())
    );
}

#[test]
fn rest_commit_precedes_websocket_completion() {
    let (mut c, mut rx) = online(true);
    let committed = page(
        json!([{"id":1,"role":"user","content":"question"},{"id":2,"role":"assistant","content":"finished"}]),
        None,
    );
    let server = serve(&mut c, vec![(200, committed.clone()), (200, committed)]);
    c.open_session("case");
    let Command::Rpc { id, .. } = rx.try_recv().unwrap() else {
        panic!()
    };
    c.event(Event::Result{id,result:Ok(json!({"session_id":"case","stored_session_id":"case","messages":[],"message_count":1,"messages_omitted":true,"subscription_id":"binding","running":true,"replay_epoch":"a","last_sequence":1,"pending":[{"status":"started","text":"question","admission_id":"turn"}]}))});
    let _ = rx.try_recv(); // config.get {key: "busy"}
    assert!(
        matches!(rx.try_recv(), Ok(Command::Rpc { method, .. }) if method == "approval.pending")
    );
    delta(&mut c, 2, "part");
    load(&mut c);
    assert_eq!(
        c.rows().iter().map(|r| r.text.as_str()).collect::<Vec<_>>(),
        ["question", "part"]
    );
    c.event(Event::Notification{method:"event".into(),params:json!({"type":"message.complete","seq":3,"session_id":"case","subscription_id":"binding","admission_id":"turn","payload":{"text":"finished"}})});
    assert_eq!(
        c.rows().iter().map(|r| r.text.as_str()).collect::<Vec<_>>(),
        ["question", "finished"]
    );
    load(&mut c);
    assert_eq!(
        c.rows().iter().map(|r| r.text.as_str()).collect::<Vec<_>>(),
        ["question", "finished"]
    );
    assert_eq!(c.history.button(), None);
    while let Ok(cmd) = rx.try_recv() {
        assert!(matches!(cmd,Command::Rpc{method,..} if method=="session.list"));
    }
    server.join().unwrap();
}
