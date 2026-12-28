use super::*;
use crate::globals::register_globals;
use crate::workspace::WingsWorkspace as Ws;
use crate::{RuntimeOptions, install_test_guards};

#[gpui::test]
fn closing_a_window_retires_only_its_browser_sign_in(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let opts = RuntimeOptions {
        fixture_mode: true,
        ..Default::default()
    };
    cx.update(|cx| register_globals(cx, opts.clone(), None));
    let mut start = || {
        let w = cx.add_window(|w, cx| Ws::new_for_options(opts.clone(), w, cx));
        let upstream = w
            .read_with(cx, |ws, _| ws.secondary.upstream_arc())
            .unwrap();
        (w, upstream.begin_oauth_attempt(), upstream)
    };
    let (a, first, worker) = start();
    let (b, second, peer) = start();
    let _guard = test_lock_mcp();
    let open = |up: &super::super::Up| {
        let reply = listen_after_check(up);
        let id = reply["id"].as_str().unwrap().to_owned();
        let rx = global_registry().spawn_wait(&id, Duration::from_secs(60));
        (id, rx)
    };
    let (first_id, first_wait) = open(&worker);
    let (second_id, second_wait) = open(&peer);
    let stopped = |s: &std::sync::atomic::AtomicBool| s.load(std::sync::atomic::Ordering::Acquire);
    assert!(!stopped(&first) && !stopped(&second));
    a.update(cx, |_, w, _| w.remove_window()).unwrap();
    cx.run_until_parked();
    assert_eq!(
        (stopped(&first), test_has_mcp_listener(&first_id)),
        (true, false),
        "closed window still signing in"
    );
    assert_eq!(first_wait.recv_blocking().unwrap()["error"], "cancelled");
    assert!(test_has_mcp_listener(&second_id) && second_wait.try_recv().is_err());
    assert!(listen_after_check(&worker)["id"].is_null());
    assert!(!stopped(&second));
    assert!(
        stopped(&worker.begin_oauth_attempt()),
        "late worker restarted sign-in"
    );
    b.update(cx, |_, w, _| w.remove_window()).unwrap();
    cx.run_until_parked();
    assert!(stopped(&second));
    assert!(!test_has_mcp_listener(&second_id));
    assert_eq!(second_wait.recv_blocking().unwrap()["error"], "cancelled");
}
