#[test]
fn clear_during_inflight_refresh_prevents_resurrecting_tokens() {
    let (base, srx, rtx, _, server) =
        spawn_gated_refresh(ok_json("zombie-access", "zombie-refresh"));
    let dir = TempPath::new("ref-epoch");
    let t = tok("live-access", "live-refresh", 10, "u-epoch");
    sync_runtime_record(&base, &rec_with(t.clone(), vec![]));
    let res = run_rt(2, async {
        let (b, d) = (base.clone(), dir.0.clone());
        let task =
            tokio::spawn(async move { refresh_and_persist(&b, t, &[], Some(d), |_| {}).await });
        let _ = srx.recv().unwrap();
        clear_runtime_record(&base);
        let _ = rtx.send(());
        task.await.unwrap()
    });
    server.join().unwrap();
    assert!(matches!(res, Err(RefreshError::Transport(_))) && runtime_oauth(&base).is_none());
    let saved = CredentialStore::open_dir(dir.0.clone()).load_oauth(&base);
    assert!(saved.is_none());
}

/// This computer's clock was set a day ahead: the tokens the gateway issues are already
/// expired by it. One refresh, not one for every request.
#[test]
fn clock_set_ahead_does_not_refresh_on_every_request() {
    let day_ago = now_unix_secs() - 86_400;
    let issued = format!(
        r#"{{"access_token":"skew-new","refresh_token":"skew-ref-2","expires_at":{}}}"#,
        day_ago + 3_600
    );
    let (base, srx, rtx, hits, server) = spawn_gated_refresh(issued);
    let old = tok("skew-old", "skew-ref", day_ago, "u-skew");
    sync_runtime_record(&base, &rec_with(old, vec![]));
    run_rt(2, async {
        rtx.send(()).unwrap();
        let first = ensure_fresh_bearer(&base, "skew-old", false).await;
        assert_eq!(first, Ok(Some("skew-new".into())));
        for _ in 0..20 {
            assert_eq!(ensure_fresh_bearer(&base, "skew-new", false).await, Ok(None));
        }
    });
    drop(srx);
    server.join().unwrap();
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    clear_runtime_record(&base);
}
