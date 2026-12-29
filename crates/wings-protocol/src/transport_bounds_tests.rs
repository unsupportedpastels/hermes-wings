use super::*;
fn ui() -> (Ui, Rx) {
    let (events, rx) = mpsc::channel();
    let (slot, wake) = (0, std::sync::Arc::new(|| {}));
    (Ui { events, slot, wake }, rx)
}
#[test]
fn pre_open_server_requests_are_dropped_without_saturating_questions() {
    let (ui, rx) = ui();
    let mut s = Session::new(&ui, "work".into());
    for phase in [Phase::ReadyFrame, Phase::Hello, Phase::Capabilities] {
        s.phase = phase;
        for i in 0..=MAX_QUESTIONS {
            let r = json!({"jsonrpc":"2.0","id":i,"method":"clarify","params":{}});
            assert_eq!(s.incoming(r), Ok(None));
        }
        s.question(json!("direct"), "clarify".into(), json!({}));
        assert!(s.questions.is_empty() && rx.try_recv().is_err());
    }
    s.phase = Phase::Open;
    let live = json!({"jsonrpc":"2.0","id":"live-1","method":"clarify","params":{}});
    assert!(s.incoming(live) == Ok(None) && s.questions.len() == 1);
    assert!(matches!(rx.try_recv(), Ok(Event::Request { id, .. }) if id == "live-1"));
}
#[test]
fn a_secret_answer_and_a_stopped_turn_send_desktops_exact_frames() {
    let (ui, _rx) = ui();
    let mut s = Session::new(&ui, "work".into());
    s.phase = Phase::Open;
    let mut answer = |result| {
        s.question(json!("srq-1"), "sudo".into(), json!({}));
        s.outgoing(Command::Reply {
            id: json!("srq-1"),
            result,
        })
    };
    assert_eq!(
        answer(Ok(json!({"value": "synthetic"}))),
        Some(json!({"jsonrpc": "2.0", "id": "srq-1", "result": {"value": "synthetic"}}))
    );
    for (message, code) in [(crate::api::SESSION_INTERRUPTED, -32603), ("no", -32601)] {
        let error = json!({"code": code, "message": message});
        assert_eq!(
            answer(Err(message.into())),
            Some(json!({"jsonrpc": "2.0", "id": "srq-1", "error": error}))
        );
    }
}
#[test]
fn queued_controls_and_active_uploads_do_not_expire_before_they_leave() {
    let (ui, rx) = ui();
    let mut s = Session::new(&ui, "work".into());
    s.phase = Phase::Open;
    for (id, method, params) in [
        (1, "file.attach", json!({"data": "x".repeat(50_000)})),
        (2, "session.interrupt", json!({})),
    ] {
        let frame = s
            .outgoing(Command::Rpc {
                id,
                method: method.into(),
                params,
            })
            .unwrap();
        s.outbound.push_frame(frame);
    }
    assert!(!s.expire_pending(Instant::now() + Duration::from_secs(121)));
    assert!(rx.try_recv().is_err());
    assert_eq!(s.pending.len(), 2);
}

#[test]
fn pending_rpcs_are_capped_and_cache_next_deadline() {
    let (ui, rx) = ui();
    let mut s = Session::new(&ui, "work".into());
    s.phase = Phase::Open;
    let rpc = |id, m: &str, params| {
        let method = m.into();
        Command::Rpc { id, method, params }
    };
    let list = |s: &mut Session, id| s.outgoing(rpc(id, "session.list", json!({}))).is_some();
    let reply = |id| json!({"jsonrpc":"2.0","id":id,"result":{}});
    let err = |rx: &Rx| match rx.try_recv() {
        Ok(Event::Result { id, result: Err(m) }) => (id, m),
        _ => panic!("expected err result"),
    };
    let cap = MAX_PENDING_RPCS as u64;
    for id in 1..=cap {
        assert!(list(&mut s, id));
    }
    assert!(s.pending.len() == MAX_PENDING_RPCS && !list(&mut s, 1));
    assert_eq!(err(&rx), (1, "Duplicate pending request ID".into()));
    let extra = cap + 1;
    assert!(!list(&mut s, extra) && s.pending.len() == MAX_PENDING_RPCS);
    let (eid, emsg) = err(&rx);
    assert!(eid == extra && !emsg.ends_with("outcome unknown"));
    for id in 1..=cap {
        assert_eq!(s.incoming(reply(id)), Ok(None));
        let ok = matches!(rx.try_recv(), Ok(Event::Result { result: Ok(_), .. }));
        assert!(ok);
    }
    assert!(s.pending.is_empty() && s.next_deadline.is_none() && list(&mut s, extra));
    assert_eq!(s.incoming(reply(extra)), Ok(None));
    let _ = rx.try_recv();
    let cmp = json!({"operation":"compress"});
    assert!(s.outgoing(rpc(10, "session.mutate", cmp)).is_some());
    let d_long = s.next_deadline.unwrap();
    assert!(list(&mut s, 11));
    let d_short = s.next_deadline.unwrap();
    let sec = Duration::from_secs;
    let deadline = d_short - sec(10);
    // Synthetic earlier entry with `next_deadline` still `d_short` proves no scan before due.
    let (restores_questions, inbox_list) = (false, false);
    let p = Pending {
        first: false,
        deadline,
        restores_questions,
        inbox_list,
        prompt_submit: false,
        upload: false,
        send: false,
        correction: false,
        group_refusal: false,
        model_list: false,
        late: false,
    };
    s.pending.insert(12, p);
    s.expire_pending(d_short - sec(1));
    assert!(d_short < d_long && s.pending.contains_key(&12));
    assert!(s.next_deadline == Some(d_short) && rx.try_recv().is_err());
    s.expire_pending(d_short);
    assert!(!s.pending.contains_key(&11) && !s.pending.contains_key(&12));
    assert!(s.next_deadline == Some(d_long) && err(&rx).1.ends_with("outcome unknown"));
    assert!(err(&rx).1.ends_with("outcome unknown") && rx.try_recv().is_err());
    assert!(list(&mut s, 13));
    let d_mid = s.next_deadline.unwrap();
    assert_eq!(s.incoming(reply(13)), Ok(None));
    let _ = rx.try_recv();
    assert_eq!(s.next_deadline, Some(d_mid));
    s.expire_pending(d_mid);
    assert!(s.pending.contains_key(&10) && s.next_deadline == Some(d_long));
    assert!(rx.try_recv().is_err());
}

#[test]
fn an_oversized_rpc_error_is_named_instead_of_quoted() {
    let (ui, rx) = ui();
    let mut s = Session::new(&ui, "work".into());
    s.phase = Phase::Open;
    let (id, method, params) = (1, "session.list".into(), json!({}));
    s.outgoing(Command::Rpc { id, method, params });
    let huge = "x".repeat(crate::error_size::MAX_ERROR_TEXT_BYTES + 1);
    let frame = json!({"jsonrpc":"2.0","id":1,"error":{"code":5000,"message":huge}});
    assert_eq!(s.incoming(frame), Ok(None));
    let Ok(Event::Result { result: Err(m), .. }) = rx.try_recv() else {
        panic!("expected err result");
    };
    assert_eq!(m, crate::error_size::ERROR_TOO_LARGE);
}
