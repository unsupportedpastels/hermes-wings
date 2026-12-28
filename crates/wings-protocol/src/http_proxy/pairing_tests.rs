//! An `ETag` is only ever kept with the body it came with, whatever order replies arrive in.
use super::*;

fn headers(etag: &str) -> HeaderMap {
    let mut h = HeaderMap::new();
    h.insert(ETAG, HeaderValue::from_str(etag).unwrap());
    h
}

/// A gateway whose state changes, also back to what it was.
fn tag(state: u64) -> String {
    format!("\"v{state}\"")
}

fn body(state: u64) -> Vec<u8> {
    format!("{{\"state\":{state}}}").into_bytes()
}

struct Flight {
    lookup: CacheLookup,
    /// `Err(state)` for a `304`.
    reply: Option<Result<u64, u64>>,
}

fn serve(lookup: &CacheLookup, state: u64) -> Result<u64, u64> {
    if lookup.etag() == Some(tag(state).as_str()) {
        Err(state)
    } else {
        Ok(state)
    }
}

/// Delivers one reply; returns what the caller is given, or the read to send again.
fn deliver(mut f: Flight) -> Result<ConditionalResponse, Box<Flight>> {
    match f.reply.take().unwrap() {
        Ok(state) => {
            let resp = ProxyResponse {
                status: 200,
                content_type: "application/json".into(),
                extra_headers: vec![("etag".into(), tag(state))],
                body: body(state),
            };
            Ok(f.lookup.on_response(&headers(&tag(state)), resp))
        }
        Err(state) => {
            let extra = [("etag".to_owned(), tag(state))];
            match f.lookup.on_not_modified(&headers(&tag(state)), &extra) {
                NotModifiedAction::Hit(hit) => Ok(hit),
                NotModifiedAction::Refetch => {
                    assert!(f.lookup.retry_without_validator());
                    Err(Box::new(f))
                }
                NotModifiedAction::Raw => panic!("nothing cleared the cache"),
            }
        }
    }
}

fn start(url: &Url) -> CacheLookup {
    CacheLookup::start(url, None, &[], None, None, &[])
}

fn stored(url: &Url) -> Option<(String, Vec<u8>)> {
    let key = build_key(url, None, &[], None, None, &[]);
    with_cache(|c| {
        let e = c.entries.get(&key)?;
        Some((e.etag.clone(), (*e.body).clone()))
    })
}

fn flight(url: &Url, state: u64) -> Flight {
    let lookup = start(url);
    let reply = Some(serve(&lookup, state));
    Flight { lookup, reply }
}

#[test]
fn unchanged_reply_never_vouches_for_the_body_of_another_read() {
    let url = Url::parse("http://127.0.0.1:1/api/pairing/back").unwrap();
    assert!(deliver(flight(&url, 1)).is_ok());
    // Both ask with v1. The state is v2 for the first and v1 again for the second.
    let (first, second) = (start(&url), start(&url));
    let first = Flight {
        reply: Some(serve(&first, 2)),
        lookup: first,
    };
    let second = Flight {
        reply: Some(serve(&second, 1)),
        lookup: second,
    };
    assert_eq!(deliver(first).ok().unwrap().response.body, body(2));
    let Err(mut again) = deliver(second) else {
        panic!("a 304 for v1 says nothing about the stored v2");
    };
    assert_eq!(stored(&url), Some((tag(2), body(2))));
    again.reply = Some(serve(&again.lookup, 1));
    assert_eq!(deliver(*again).ok().unwrap().response.body, body(1));
    let last = deliver(flight(&url, 1)).ok().unwrap();
    assert!(last.not_modified && last.response.body == body(1));
}

#[test]
fn late_reply_of_an_earlier_read_is_ignored() {
    let url = Url::parse("http://127.0.0.1:1/api/pairing/late").unwrap();
    assert!(deliver(flight(&url, 1)).is_ok());
    for late_state in [0, 1] {
        let old = flight(&url, late_state);
        let new = deliver(flight(&url, 2)).ok().unwrap();
        let got = deliver(old).ok().unwrap();
        assert_eq!(
            got.response.body,
            body(2),
            "the caller gets the newer answer"
        );
        assert_eq!(got.reply, new.reply);
        assert!(!got.not_modified, "its own copy is not known to be current");
        assert_eq!(stored(&url), Some((tag(2), body(2))));
        assert!(deliver(flight(&url, 1)).is_ok());
    }
}

#[test]
fn any_order_of_replies_ends_with_the_current_state() {
    let mut rng = 0x9e37_79b9_7f4a_7c15_u64;
    let mut pick = |n: usize| {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        (rng % n as u64) as usize
    };
    for round in 0..3_000 {
        let url = Url::parse(&format!("http://127.0.0.1:1/api/pairing/{}", round % 4)).unwrap();
        let mut state = 0;
        let mut flights: Vec<Flight> = Vec::new();
        for _ in 0..12 {
            match pick(4) {
                0 => state = pick(3) as u64,
                1 => flights.push(Flight {
                    lookup: start(&url),
                    reply: None,
                }),
                2 if !flights.is_empty() => {
                    let i = pick(flights.len());
                    let f = &mut flights[i];
                    if f.reply.is_none() {
                        f.reply = Some(serve(&f.lookup, state));
                    }
                }
                _ => {
                    let ready: Vec<usize> = (0..flights.len())
                        .filter(|&i| flights[i].reply.is_some())
                        .collect();
                    if !ready.is_empty() {
                        let f = flights.swap_remove(ready[pick(ready.len())]);
                        flights.extend(deliver(f).err().map(|f| *f));
                    }
                }
            }
            if let Some((etag, body_now)) = stored(&url) {
                let n: u64 = etag.trim_matches(['"', 'v']).parse().unwrap();
                assert_eq!(body_now, body(n), "round {round}");
            }
        }
        while let Some(mut f) = flights.pop() {
            f.reply = f.reply.or_else(|| Some(serve(&f.lookup, state)));
            flights.extend(deliver(f).err().map(|f| *f));
        }
        let seen = deliver(flight(&url, state)).ok().expect("nothing overlaps");
        assert_eq!(seen.response.body, body(state), "round {round}");
    }
}
