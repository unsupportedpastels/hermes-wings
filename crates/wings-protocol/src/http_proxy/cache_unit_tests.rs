//! Bounds and header rules of the conditional-GET cache.
use super::*;

fn mk_key(url: &str, auth: &str) -> CacheKey {
    let u = Url::parse(url).unwrap();
    let hv = HeaderValue::from_str(auth).unwrap();
    build_key(&u, Some(("authorization", &hv)), &[], None, None, &[])
}

fn mk_headers(pairs: &[(&str, &str)]) -> HeaderMap {
    let mut m = HeaderMap::new();
    for (k, v) in pairs {
        m.append(
            HeaderName::from_bytes(k.as_bytes()).unwrap(),
            HeaderValue::from_str(v).unwrap(),
        );
    }
    m
}

#[test]
fn lru_bounds_evict_oldest_entries_and_bytes() {
    let mut cache = ConditionalCache {
        max_entries_override: Some(2),
        max_bytes_override: Some(20),
        ..Default::default()
    };
    let k1 = mk_key("http://127.0.0.1:1/api/a", "tok");
    let k2 = mk_key("http://127.0.0.1:1/api/b", "tok");
    let k3 = mk_key("http://127.0.0.1:1/api/c", "tok");
    for (i, k) in [(1, k1.clone()), (2, k2.clone())] {
        cache.evict_for(8);
        cache.next_lru += 1;
        cache.entries.insert(
            k,
            CacheEntry {
                etag: format!("\"v{i}\""),
                content_type: "application/json".into(),
                extra_headers: vec![],
                body: Arc::new(vec![b'x'; 8]),
                seq: i,
                reply: i,
                last_used: cache.next_lru,
            },
        );
        cache.total_bytes += 8;
    }
    // Touch k1 so k2 becomes LRU.
    cache.next_lru += 1;
    cache.entries.get_mut(&k1).unwrap().last_used = cache.next_lru;
    cache.evict_for(10);
    assert!(cache.entries.contains_key(&k1));
    assert!(!cache.entries.contains_key(&k2));
    cache.next_lru += 1;
    cache.entries.insert(
        k3.clone(),
        CacheEntry {
            etag: "\"v3\"".into(),
            content_type: "application/json".into(),
            extra_headers: vec![],
            body: Arc::new(vec![b'y'; 10]),
            seq: 3,
            reply: 3,
            last_used: cache.next_lru,
        },
    );
    cache.total_bytes += 10;
    assert_eq!((cache.entries.len(), cache.total_bytes), (2, 18));
    // Inserting an 18-byte entry evicts both k1 (8) and k3 (10).
    cache.evict_for(18);
    assert_eq!((cache.entries.len(), cache.total_bytes), (0, 0));
}

#[test]
fn debug_never_leaks_secret_and_cache_control_rejects_private_no_store() {
    let secret = "synthetic-super-secret-token-999";
    let k = mk_key("https://gw.example/api/sessions", secret);
    assert!(!format!("{k:?}").contains(secret));
    let h_priv = mk_headers(&[("cache-control", "private, max-age=60")]);
    let h_ns = mk_headers(&[("cache-control", "no-store")]);
    let h_nc = mk_headers(&[("cache-control", "no-cache")]);
    assert!(response_has_cc_directive(&h_priv, "private"));
    assert!(response_has_cc_directive(&h_ns, "no-store"));
    assert!(!response_has_cc_directive(&h_nc, "private"));
    assert!(!response_has_cc_directive(&h_nc, "no-store"));
}

#[test]
fn single_chats_never_push_out_the_lists() {
    let mut cache = ConditionalCache::default();
    let list = mk_key("http://127.0.0.1:1/api/sessions?limit=100", "tok");
    let mut put = |key: CacheKey, seq: u64, len: usize| {
        if is_single_chat(&key) {
            cache.evict_chats_for(len);
        }
        cache.evict_for(len);
        let entry = CacheEntry {
            etag: format!("\"{seq}\""),
            content_type: "application/json".into(),
            extra_headers: vec![],
            body: Arc::new(vec![b'x'; len]),
            seq,
            reply: seq,
            last_used: seq,
        };
        cache.entries.insert(key, entry);
        cache.total_bytes += len;
    };
    put(list.clone(), 1, 100_000);
    for n in 2..300 {
        let url = format!("http://127.0.0.1:1/api/sessions/c{n}/messages");
        put(
            mk_key(&url, "tok"),
            n,
            if n < 150 { 900_000 } else { 1_000 },
        );
    }
    assert!(cache.entries.contains_key(&list), "the oldest entry of all");
    assert!(cache.entries.len() > 10 && cache.entries.len() <= MAX_CHAT_ENTRIES + 1);
    assert!(cache.total_bytes <= MAX_CHAT_BYTES + 100_000);
}

#[test]
fn images_sent_as_text_are_asked_for_compressed() {
    let raw = |path: &str| is_raw_transfer_request(path, &[], 6 * 1024 * 1024);
    assert!(!raw("/api/fs/read-data-url"));
    assert!(raw("/api/fs/download"));
}

#[test]
fn oversized_history_reads_keep_gzip_and_skip_conditional_cache() {
    let cap = crate::http_proxy::MAX_DOWNLOAD_BODY_BYTES;
    for path in [
        "/api/sessions/s1/messages",
        "/api/sessions/s1/messages/around",
        "/api/sessions/s1/messages/42",
        "/api/relay/conn-1/api/sessions/s1/messages",
        "/api/relay/conn-1/api/sessions/s1/messages/42",
    ] {
        assert!(
            !is_raw_transfer_request(path, &[], cap),
            "expected gzip for {path}"
        );
        assert!(
            !is_eligible_request(&Method::GET, path, &[], cap, false),
            "expected conditional cache skip for {path}"
        );
    }
    for path in [
        "/api/sessions/s1/messages/42/attachments/blob",
        "/api/sessions/s1/messages/export",
        "/api/sessions//messages",
        "/api/fs/download",
    ] {
        assert!(
            is_raw_transfer_request(path, &[], cap),
            "expected raw for {path}"
        );
    }
}
