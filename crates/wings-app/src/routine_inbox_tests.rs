//! A full mail page can change what a pinned window shows between two equal counts.
use super::*;
use crate::live_client::refetch_tests::harness::{drain_rpcs, scoped_sessions_changed};
use std::time::Instant;

#[gpui::test]
fn deleting_a_run_repaints_the_parked_home_agent_after_a_newer_mail_page(
    cx: &mut gpui::TestAppContext,
) {
    let mut r = ForkRig::open(cx, "default", false);
    let key = r.def_key();
    r.def_win
        .update(&mut r.def_vcx, |ws, _, cx| {
            inbox::seed_home(key, [("default", Some(6))], cx);
            sync_badges(ws, cx);
        })
        .unwrap();
    let slot = r.ops_slot;
    r.select(1);
    r.on_client(|c| {
        bring_online(c, slot, "ops");
        c.read_when_shown(Instant::now());
    });
    r.sync_ops();
    // Settle the startup page and the independent one-item badge read, then
    // let a newer full page report a run that the saved count did not include.
    r.ops_win
        .update(&mut r.ops_vcx, |ws, w, cx| {
            inbox::refresh_inbox(ws, "ops", false, w, cx);
        })
        .unwrap();
    let startup = drain_rpcs(&mut r.ops_rx);
    let mut limits = Vec::new();
    for (id, method, p) in startup {
        if method == "inbox.list" {
            limits.push(p["limit"].as_u64().unwrap());
            r.on_client(|c| {
                slot_event(
                    c,
                    slot,
                    Event::Result {
                        id,
                        result: Ok(json!({"items":[], "unread_count":0})),
                    },
                )
            });
        }
    }
    limits.sort();
    assert_eq!(limits, [1, 200]);
    // Only the main connection may ask for `lab`, which has none of its own here.
    let home = drain_rpcs(&mut r.root_rx).into_iter();
    let home: Vec<_> = home.filter(|(_, m, _)| m == "inbox.list").collect();
    let [(_, _, asked)] = home.as_slice() else {
        panic!("expected one count: {home:?}")
    };
    assert_eq!(asked, &json!({"profile":"lab", "limit":1}));
    r.ops_vcx.run_until_parked();
    r.on_client(|c| c.refresh_mail());
    let page = drain_rpcs(&mut r.ops_rx)
        .into_iter()
        .find(|(_, method, p)| method == "inbox.list" && p["limit"] == 200)
        .unwrap();
    r.on_client(|c| slot_event(c, slot, Event::Result {
        id: page.0,
        result: Ok(json!({"items":[{"session_id":"nightly", "job_name":"Report",
            "preview":"Done", "delivered_at":1, "running":false, "unread":true}], "unread_count":1})),
    }));
    r.sync_ops();
    let counts = |r: &ForkRig| {
        [r.def_win, r.ops_win].map(|win| {
            win.read_with(&r.def_vcx, |ws, _| {
                assert!(ws.shell.show_inbox);
                ws.shell.inbox_unread
            })
            .unwrap()
        })
    };
    // All agents count. The other window follows with its next paint.
    assert_eq!(counts(&r), [6, 7]);
    let _ = drain_rpcs(&mut r.ops_rx);
    let _ = drain_rpcs(&mut r.root_rx);
    r.select(0);
    r.on_client(|c| {
        slot_event(
            c,
            slot,
            scoped_sessions_changed("ops", 17, &[], &["nightly"]),
        )
    });
    r.select(1);
    assert!(r.on_client(|c| c.has_sessions_dirty()));
    r.ops_win
        .update(&mut r.ops_vcx, |ws, w, cx| {
            rest::drain_network_dirty_at(ws, false, true, Instant::now(), None, w, cx);
        })
        .unwrap();
    assert!(!r.on_client(|c| c.has_sessions_dirty()));
    r.select(0);
    let calls = drain_rpcs(&mut r.ops_rx);
    let [(id, method, params)] = calls.as_slice() else {
        panic!("expected one count: {calls:?}")
    };
    assert_eq!(method, "inbox.list");
    assert_eq!(params, &json!({"profile":"ops", "limit":1}));
    // The reply matches the stored badge, but not the newer page displayed in ops.
    let before = wings_ui::work::so_far();
    r.on_client(|c| {
        slot_event(
            c,
            slot,
            Event::Result {
                id: *id,
                result: Ok(json!({"items":[], "unread_count":0})),
            },
        )
    });
    r.def_vcx.run_until_parked();
    let after = wings_ui::work::so_far();
    eprintln!(
        "page={} deletion={calls:?} counts={:?} sidebar builds={}",
        page.0,
        counts(&r),
        after.sidebar_builds - before.sidebar_builds
    );
    assert_eq!(counts(&r), [6, 6]);
    assert_eq!(after.sidebar_builds, before.sidebar_builds);
    assert_eq!(r.on_client(|c| c.selected), 0);
    assert!(drain_rpcs(&mut r.root_rx).is_empty());
    assert!(drain_rpcs(&mut r.ops_rx).is_empty());
    assert!(r.home.accept().is_err() && r.away.accept().is_err());
}
