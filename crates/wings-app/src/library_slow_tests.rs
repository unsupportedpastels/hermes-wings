use super::*;

#[test]
fn slow_library_bridge_publishes_items_before_finishing_despite_one_failed_chat() {
    let srv = MockServer::start(MockState {
        delay_ms: 800,
        chats: vec![
            build_chat("long", 2_000_000, 510, &[509]),
            build_chat("gone", 1_999_000, 12, &[11]),
            build_chat("quick", 1_998_000, 10, &[9]),
        ],
        inject: HashMap::from([("/gone/".into(), VecDeque::from([404]))]),
        ..Default::default()
    });
    let dir = temp_dir("slow");
    let up = make_upstream(&srv.url, "synthetic", dir.clone());
    let call = |method, args| up.handle_bridge_call(method, &[args]).unwrap();
    let watch = "slow-window";
    let start = Instant::now();
    let mut frame = call("library.start", json!({"watchId":watch, "owner":"local"}));
    let mut early = false;
    while frame["done"] != true {
        assert!(start.elapsed() < Duration::from_secs(20), "{frame}");
        if !early && count_items(&frame["snapshot"]) > 0 {
            assert!(frame["snapshot"].to_string().contains("quick-9.md"));
            eprintln!("first Library item at {:?}", start.elapsed());
            early = true;
        }
        frame = call(
            "library.poll",
            json!({"owner":"local", "watchId":watch,
            "sinceRevision": frame["revision"], "waitMs":500}),
        );
    }
    eprintln!("Library finished at {:?}", start.elapsed());
    assert!(early);
    assert!(frame["error"].is_null(), "{frame}");
    assert_eq!(count_items(&frame["snapshot"]), 2);
    assert!(frame["snapshot"].to_string().contains("long-509.md"));
    assert!(srv.take_requests().iter().any(|r| r.contains("/gone/")));
    call("library.leave", json!({"watchId":watch}));
    let _ = std::fs::remove_dir_all(dir);
}
