//! The gateway's settings defaults, read once per connection.
//!
//! `/api/config/defaults` is a constant of the running gateway: it changes only when the gateway
//! starts again, which drops the connection and with it what is kept here. The settings *schema* is
//! not kept: the gateway builds it for each request from the plugins it finds on disk, so an old one
//! could show settings the gateway no longer has.

use std::collections::HashMap;
use std::sync::Mutex;

use wings_protocol::http_proxy::ProxyRequest;
use wings_webview::embed::UpstreamResponse;

const PATH: &str = "/api/config/defaults";
/// One per agent looked at; a page asks for one or two.
const MAX_KEPT: usize = 32;

#[derive(Default)]
pub(super) struct KeptDefaults(Mutex<Kept>);

#[derive(Default)]
struct Kept {
    /// Counts reconnects, so an answer from before one is not kept after it.
    connection: u64,
    /// The id pages use for the gateway this app is connected to; empty means `local`.
    own_id: String,
    replies: HashMap<Key, UpstreamResponse>,
}

impl Kept {
    fn own_id(&self) -> &str {
        match self.own_id.trim() {
            "" => "local",
            id => id,
        }
    }
}

type Key = (Option<String>, Option<String>);

/// Where the answer to a request belongs; `None` for every other request.
pub(super) struct Slot(u64, Key);

impl KeptDefaults {
    /// The kept answer to `request`, or the place to keep the one it is about to get.
    pub(super) fn find(&self, request: &ProxyRequest) -> (Option<UpstreamResponse>, Option<Slot>) {
        if request.method != "GET" || request.path != PATH {
            return (None, None);
        }
        let kept = super::lock_or(&self.0);
        let own = kept.own_id();
        // Another gateway can restart without this app noticing.
        if request.connection_id.as_deref().is_some_and(|id| id != own) {
            return (None, None);
        }
        let key = (request.profile.clone(), request.query.clone());
        let found = kept.replies.get(&key).cloned();
        (found, Some(Slot(kept.connection, key)))
    }

    pub(super) fn keep(&self, slot: Option<Slot>, reply: &UpstreamResponse) {
        let Some(Slot(connection, key)) = slot.filter(|_| reply.status == 200) else {
            return;
        };
        let mut kept = super::lock_or(&self.0);
        if kept.connection == connection && kept.replies.len() < MAX_KEPT {
            kept.replies.insert(key, reply.clone());
        }
    }

    pub(super) fn is_own_id(&self, id: &str) -> bool {
        super::lock_or(&self.0).own_id() == id
    }

    pub(super) fn set_own_id(&self, id: &str) {
        let mut kept = super::lock_or(&self.0);
        if kept.own_id != id {
            id.clone_into(&mut kept.own_id);
            kept.connection += 1;
            kept.replies.clear();
        }
    }

    pub(super) fn forget(&self) {
        let mut kept = super::lock_or(&self.0);
        kept.connection += 1;
        kept.replies.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(path: &str, profile: &str, connection: Option<&str>) -> ProxyRequest {
        ProxyRequest {
            method: "GET".into(),
            path: path.into(),
            profile: Some(profile.into()),
            connection_id: connection.map(str::to_owned),
            ..Default::default()
        }
    }

    #[test]
    fn defaults_are_kept_per_agent_until_the_connection_drops() {
        let (kept, a) = (KeptDefaults::default(), ask(PATH, "a", None));
        let reply = UpstreamResponse {
            status: 200,
            headers: Vec::new(),
            body: b"{}".to_vec(),
        };
        let failed = UpstreamResponse {
            status: 503,
            ..reply.clone()
        };
        kept.keep(kept.find(&a).1, &failed);
        assert!(kept.find(&a).0.is_none());
        kept.keep(kept.find(&a).1, &reply);
        assert!(kept.find(&a).0.is_some());
        assert!(kept.find(&ask(PATH, "b", None)).0.is_none());
        for other in [
            ask("/api/config/schema", "a", None),
            ask("/api/config", "a", None),
            ask(PATH, "a", Some("remote-1")),
        ] {
            assert!(kept.find(&other).1.is_none(), "{}", other.path);
        }
        kept.set_own_id("remote-1");
        let own = ask(PATH, "a", Some("remote-1"));
        assert!(kept.find(&own).0.is_none(), "another gateway's answer");
        kept.keep(kept.find(&own).1, &reply);
        assert!(
            kept.find(&own).0.is_some(),
            "a remote gateway's is kept too"
        );
        assert!(kept.find(&ask(PATH, "a", Some("local"))).1.is_none());
        let before = kept.find(&a).1;
        kept.forget();
        kept.keep(before, &reply);
        assert!(kept.find(&a).0.is_none(), "an answer from before the drop");
    }

    /// Counts what reaches the gateway: visits share one read of the defaults, a reconnect or another
    /// gateway reads them again, and values and schema are read every time.
    #[test]
    fn visits_share_one_read_until_the_gateway_comes_back() {
        use std::io::{Read as _, Write as _};
        use wings_webview::embed::PortalUpstream as _;

        crate::install_test_guards();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap(); // wings:loopback-only
        let url = format!("http://{}", listener.local_addr().unwrap());
        let (asked, seen) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let (mut stream, mut head) = (stream.unwrap(), Vec::new());
                let mut piece = [0; 2048];
                while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                    let n = stream.read(&mut piece).unwrap();
                    head.extend_from_slice(&piece[..n]);
                }
                let head = String::from_utf8(head).unwrap();
                asked
                    .send(head.split(' ').nth(1).unwrap().to_owned())
                    .unwrap();
                let reply = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
                stream.write_all(reply.as_bytes()).unwrap();
            }
        });
        let up = super::super::GatewayPortalUpstream::offline();
        let connect = || {
            up.set_connection(Some(wings_protocol::api::Connection {
                url: url.clone(),
                ..Default::default()
            }));
        };
        let visit = || {
            for path in [PATH, "/api/config/schema", "/api/config"] {
                let reply = up.api_request("GET", path, None, &[], &[]).unwrap();
                assert_eq!(reply.body, b"{}");
            }
            let all: Vec<String> = seen.try_iter().collect();
            (all.iter().filter(|p| *p == PATH).count(), all.len())
        };
        connect();
        assert_eq!((visit(), visit(), visit()), ((1, 3), (0, 2), (0, 2)));
        up.forget_defaults();
        assert_eq!((visit(), visit()), ((1, 3), (0, 2)));
        connect();
        assert_eq!(visit(), (1, 3));
    }
}
