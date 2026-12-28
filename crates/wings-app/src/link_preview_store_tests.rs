use std::collections::{HashSet, VecDeque};
use std::time::{Duration, Instant};

use wings_protocol::api::Connection;
use wings_protocol::link_previews::{GitHubPrPreview, LinearIssuePreview};
use wings_transcript::{LinkKey, LinkKind, VisibleLink};

use super::{
    Dispatch, EndpointSupport, FetchOutcome, LinkPreviewStore, PreviewData, PreviewOwner,
    RequestKey, SCROLL_SETTLE_DELAY,
};

fn mk_conn(url: &str, token: &str, profile: &str) -> Connection {
    Connection {
        url: url.into(),
        token: token.into(),
        oauth: false,
        profile: profile.into(),
    }
}

fn pr_link(n: u32) -> VisibleLink {
    VisibleLink {
        kind: LinkKind::GitHubPr,
        canonical: format!("acme/repo#{n}"),
        url: format!("https://github.com/acme/repo/pull/{n}"),
        row_index: Some(n as usize),
    }
}

fn linear_link(id: &str) -> VisibleLink {
    VisibleLink {
        kind: LinkKind::LinearIssue,
        canonical: format!("acme/{id}"),
        url: format!("https://linear.app/acme/issue/{id}/sample"),
        row_index: Some(0),
    }
}

fn pr_data(n: u32, state: &str) -> PreviewData {
    let raw = format!(
        r#"{{"owner":"acme","repo":"repo","number":{n},"state":"{state}","title":"PR {n}","updatedAt":"2026-12-23T12:00:00Z"}}"#
    );
    PreviewData::GitHubPr(serde_json::from_str::<GitHubPrPreview>(&raw).expect("pr"))
}

fn linear_data(id: &str, state_type: &str) -> PreviewData {
    let raw = format!(
        r#"{{"workspace":"acme","identifier":"{id}","title":"Issue {id}","stateName":"Active","stateType":"{state_type}","updatedAt":"2026-12-23T12:00:00Z"}}"#
    );
    PreviewData::LinearIssue(serde_json::from_str::<LinearIssuePreview>(&raw).expect("linear"))
}

fn dedup_links(links: Vec<VisibleLink>) -> Vec<VisibleLink> {
    let mut seen = HashSet::new();
    links
        .into_iter()
        .filter(|l| seen.insert((l.kind, l.canonical.clone())))
        .collect()
}

fn drain_all(
    store: &mut LinkPreviewStore,
    initial: Vec<Dispatch>,
    now: Instant,
    mut respond: impl FnMut(&RequestKey) -> FetchOutcome,
) -> Vec<String> {
    let mut sent = Vec::new();
    let mut queue = VecDeque::from(initial);
    while let Some(d) = queue.pop_front() {
        sent.push(d.key.link.canonical.clone());
        let outcome = respond(&d.key);
        let res = store.complete(d.epoch, d.key, outcome, now);
        assert!(res.accepted);
        queue.extend(res.next);
    }
    sent
}

#[test]
fn forty_links_twelve_prs_five_visible_request_counts_and_idle() {
    let mut store = LinkPreviewStore::default();
    let owner =
        PreviewOwner::from_connection("local", &mk_conn("http://127.0.0.1:9000", "t1", "a"));
    let t0 = Instant::now();

    // 40 links pointing to 12 unique PRs (5 visible = 18 links, 7 off-screen = 22 links).
    let all_40: Vec<VisibleLink> = (0..40u32)
        .map(|i| {
            pr_link(if i < 18 {
                (i % 5) + 1
            } else {
                6 + ((i - 18) % 7)
            })
        })
        .collect();
    let visible_5 = dedup_links(all_40[..18].to_vec());
    let all_12 = dedup_links(all_40);
    assert_eq!((visible_5.len(), all_12.len()), (5, 12));

    // Open: 1 probe first while Unknown, then remaining 4 (peak concurrency <= 4, reading order).
    let p0 = store.update_window(1, owner.clone(), "s1".into(), visible_5.clone(), false, t0);
    assert_eq!(p0.dispatch.len(), 1);
    let opened = drain_all(&mut store, p0.dispatch, t0, |k| {
        let n: u32 = k.link.canonical.split('#').nth(1).unwrap().parse().unwrap();
        let st = match n {
            1 | 2 => "open",
            3 => "draft",
            4 => "merged",
            _ => "closed",
        };
        FetchOutcome::Ready(Box::new(pr_data(n, st)))
    });
    assert_eq!(
        opened,
        vec![
            "acme/repo#1",
            "acme/repo#2",
            "acme/repo#3",
            "acme/repo#4",
            "acme/repo#5"
        ]
    );
    assert!(store.peak_in_flight() <= 4);

    // Scroll through to reveal all 12 unique PRs: waits for settle, then fetches only the 7 unseen.
    let t1 = t0 + Duration::from_secs(2);
    assert!(
        store
            .update_window(1, owner.clone(), "s1".into(), all_12, true, t1)
            .dispatch
            .is_empty()
    );
    let settled = store.flush_settled(t1 + SCROLL_SETTLE_DELAY);
    assert_eq!(settled.dispatch.len(), 4);
    let scrolled = drain_all(
        &mut store,
        settled.dispatch,
        t1 + SCROLL_SETTLE_DELAY,
        |k| {
            let n: u32 = k.link.canonical.split('#').nth(1).unwrap().parse().unwrap();
            FetchOutcome::Ready(Box::new(pr_data(n, "open")))
        },
    );
    assert_eq!(scrolled.len(), 7);
    assert_eq!(store.peak_in_flight(), 4);
    assert_eq!(store.in_flight_len(), 0);

    // Switch away and back within TTL: 0 requests.
    let t2 = t0 + Duration::from_secs(30);
    assert!(
        store
            .update_window(1, owner.clone(), "s2".into(), vec![], false, t2)
            .dispatch
            .is_empty()
    );
    assert!(
        store
            .update_window(1, owner.clone(), "s1".into(), visible_5.clone(), false, t2)
            .dispatch
            .is_empty()
    );

    // After 5 idle minutes (301s): 0 timer requests, and same-surface repaint sends 0 requests.
    let t_idle = t0 + Duration::from_secs(301);
    assert!(store.flush_settled(t_idle).next_settle_at.is_none());
    assert!(
        store
            .update_window(
                1,
                owner.clone(),
                "s1".into(),
                visible_5.clone(),
                false,
                t_idle
            )
            .dispatch
            .is_empty()
    );

    // Switch away and back at 301s: open/draft (#1..#3) refresh; merged/closed (#4..#5) stay fresh.
    let _ = store.update_window(1, owner.clone(), "s2".into(), vec![], false, t_idle);
    let pb = store.update_window(
        1,
        owner.clone(),
        "s1".into(),
        visible_5.clone(),
        false,
        t_idle,
    );
    let refreshed = drain_all(&mut store, pb.dispatch, t_idle, |k| {
        let n: u32 = k.link.canonical.split('#').nth(1).unwrap().parse().unwrap();
        FetchOutcome::Ready(Box::new(pr_data(n, "open")))
    });
    assert_eq!(refreshed, vec!["acme/repo#1", "acme/repo#2", "acme/repo#3"]);

    // After 30 minutes (1801s), switching away and back refreshes settled #4 and #5 too.
    let t_old = t0 + Duration::from_secs(1801);
    let _ = store.update_window(1, owner.clone(), "s2".into(), vec![], false, t_old);
    let po = store.update_window(1, owner, "s1".into(), visible_5, false, t_old);
    assert_eq!(po.dispatch.len(), 4);
    let all_refreshed = drain_all(&mut store, po.dispatch, t_old, |k| {
        let n: u32 = k.link.canonical.split('#').nth(1).unwrap().parse().unwrap();
        FetchOutcome::Ready(Box::new(pr_data(n, "closed")))
    });
    assert_eq!(all_refreshed.len(), 5);
}

#[test]
fn fast_scroll_drops_passed_links_from_queue() {
    let mut store = LinkPreviewStore::default();
    let owner =
        PreviewOwner::from_connection("local", &mk_conn("http://127.0.0.1:9000", "t1", "a"));
    let t0 = Instant::now();
    let p0 = store.update_window(1, owner.clone(), "s1".into(), vec![pr_link(1)], false, t0);
    let _ = drain_all(&mut store, p0.dispatch, t0, |_| {
        FetchOutcome::Ready(Box::new(pr_data(1, "open")))
    });

    let batch = |ns: &[u32]| ns.iter().copied().map(pr_link).collect();
    assert!(
        store
            .update_window(
                1,
                owner.clone(),
                "s1".into(),
                batch(&[2, 3, 4, 5]),
                true,
                t0 + Duration::from_millis(20)
            )
            .dispatch
            .is_empty()
    );
    assert!(
        store
            .update_window(
                1,
                owner.clone(),
                "s1".into(),
                batch(&[6, 7, 8, 9]),
                true,
                t0 + Duration::from_millis(60)
            )
            .dispatch
            .is_empty()
    );
    assert!(
        store
            .update_window(
                1,
                owner,
                "s1".into(),
                batch(&[10, 11, 12]),
                true,
                t0 + Duration::from_millis(100)
            )
            .dispatch
            .is_empty()
    );
    assert_eq!(store.waiting_len(), 0);

    assert!(
        store
            .flush_settled(t0 + Duration::from_millis(219))
            .dispatch
            .is_empty()
    );
    let settled = store.flush_settled(t0 + Duration::from_millis(220));
    let keys: Vec<String> = settled
        .dispatch
        .iter()
        .map(|d| d.key.link.canonical.clone())
        .collect();
    assert_eq!(keys, vec!["acme/repo#10", "acme/repo#11", "acme/repo#12"]);
}

#[test]
fn private_repo_retryable_error_and_old_gateway_probe() {
    let mut store = LinkPreviewStore::default();
    let owner =
        PreviewOwner::from_connection("local", &mk_conn("http://127.0.0.1:9000", "t1", "a"));
    let t0 = Instant::now();
    let links = vec![
        pr_link(1),
        pr_link(2),
        pr_link(3),
        linear_link("ENG-1"),
        linear_link("ENG-2"),
    ];
    let p = store.update_window(1, owner.clone(), "s1".into(), links, false, t0);
    assert_eq!(p.dispatch.len(), 2);
    let sent = drain_all(&mut store, p.dispatch, t0, |k| match k.link.kind {
        LinkKind::GitHubPr => FetchOutcome::Unsupported,
        LinkKind::LinearIssue => FetchOutcome::Ready(Box::new(linear_data("ENG-1", "started"))),
    });
    assert_eq!(sent, vec!["acme/repo#1", "acme/ENG-1", "acme/ENG-2"]);
    assert_eq!(
        store.support_for(&owner.gateway, LinkKind::GitHubPr),
        EndpointSupport::Unsupported
    );
    let pr2 = LinkKey {
        kind: LinkKind::GitHubPr,
        canonical: "acme/repo#2".into(),
    };
    assert!(
        store
            .request_hover(
                owner,
                pr2,
                "https://github.com/acme/repo/pull/2".into(),
                true,
                t0
            )
            .is_empty()
    );

    let owner2 =
        PreviewOwner::from_connection("local", &mk_conn("http://127.0.0.1:9001", "t1", "a"));
    let p2 = store.update_window(
        1,
        owner2.clone(),
        "s1".into(),
        vec![pr_link(1), pr_link(2)],
        false,
        t0,
    );
    let _ = drain_all(&mut store, p2.dispatch, t0, |k| {
        if k.link.canonical == "acme/repo#1" {
            FetchOutcome::DefinitiveError {
                confirms_route: true,
            }
        } else {
            FetchOutcome::RetryableError
        }
    });
    let k1 = LinkKey {
        kind: LinkKind::GitHubPr,
        canonical: "acme/repo#1".into(),
    };
    let k2 = LinkKey {
        kind: LinkKind::GitHubPr,
        canonical: "acme/repo#2".into(),
    };
    assert!(
        store
            .request_hover(
                owner2.clone(),
                k1.clone(),
                "https://github.com/acme/repo/pull/1".into(),
                true,
                t0 + Duration::from_secs(60)
            )
            .is_empty()
    );
    assert!(
        store
            .request_hover(
                owner2.clone(),
                k2.clone(),
                "https://github.com/acme/repo/pull/2".into(),
                false,
                t0 + Duration::from_secs(1)
            )
            .is_empty()
    );
    assert_eq!(
        store
            .request_hover(
                owner2.clone(),
                k2,
                "https://github.com/acme/repo/pull/2".into(),
                true,
                t0 + Duration::from_secs(1)
            )
            .len(),
        1
    );
    assert_eq!(
        store
            .request_hover(
                owner2,
                k1,
                "https://github.com/acme/repo/pull/1".into(),
                true,
                t0 + Duration::from_secs(121)
            )
            .len(),
        1
    );
}

#[test]
fn owner_isolation_two_windows_and_clear_on_sign_out() {
    let mut store = LinkPreviewStore::default();
    let alpha =
        PreviewOwner::from_connection("local", &mk_conn("http://127.0.0.1:9000", "tok-1", "alpha"));
    let beta =
        PreviewOwner::from_connection("local", &mk_conn("http://127.0.0.1:9000", "tok-1", "beta"));
    let t0 = Instant::now();
    let p1 = store.update_window(1, alpha.clone(), "s1".into(), vec![pr_link(1)], false, t0);
    let p2 = store.update_window(2, alpha, "s1".into(), vec![pr_link(1)], false, t0);
    assert_eq!((p1.dispatch.len(), p2.dispatch.len()), (1, 0));
    let rk_a = p1.dispatch[0].key.clone();
    let _ = store.complete(
        p1.dispatch[0].epoch,
        rk_a.clone(),
        FetchOutcome::Ready(Box::new(pr_data(1, "open"))),
        t0,
    );
    assert!(!store.is_in_flight(&rk_a));

    let pb = store.update_window(3, beta, "s1".into(), vec![pr_link(1)], false, t0);
    assert_eq!(pb.dispatch.len(), 1);
    let rk_b = pb.dispatch[0].key.clone();
    assert!(store.get(&rk_b).is_none());

    store.clear_all();
    assert!(store.get(&rk_a).is_none());
    let late = store.complete(
        pb.dispatch[0].epoch,
        rk_b.clone(),
        FetchOutcome::Ready(Box::new(pr_data(1, "open"))),
        t0,
    );
    assert!(!late.accepted && store.get(&rk_b).is_none());
}

#[test]
fn clear_owner_wants_stops_cancelled_dispatch_from_looping() {
    let mut store = LinkPreviewStore::default();
    let beta =
        PreviewOwner::from_connection("local", &mk_conn("http://127.0.0.1:9000", "tok-1", "beta"));
    let t0 = Instant::now();
    let plan = store.update_window(1, beta.clone(), "s1".into(), vec![pr_link(1)], false, t0);
    assert_eq!(plan.dispatch.len(), 1);
    let item = plan.dispatch[0].clone();
    store.clear_owner_wants(&beta);
    let res = store.complete(item.epoch, item.key, FetchOutcome::Cancelled, t0);
    assert!(res.next.is_empty());
}
