use super::super::tests::{cli, spawn_json};
use super::*;

const OK: &str = "200 OK";

fn ask(method: &str, path: &str, query: Option<&str>, profile: Option<&str>) -> ProxyRequest {
    ProxyRequest {
        method: method.into(),
        path: path.into(),
        query: query.map(str::to_owned),
        profile: profile.map(str::to_owned),
        ..Default::default()
    }
}

/// The address each request goes out with.
fn sent(requests: &[ProxyRequest]) -> Vec<String> {
    let (base, seen) = spawn_json(&vec![(OK, "{}"); requests.len()]);
    let client = cli(&base, "synthetic", false);
    for request in requests {
        client.forward_passthrough(request).unwrap();
    }
    let line = |head: &str| head.lines().next().unwrap_or_default().to_owned();
    let seen = seen.lock().unwrap();
    seen.iter().map(|got| line(&got.head)).collect()
}

/// The gateway reads the agent from the address or the body and from no header.
#[test]
fn every_request_names_its_agent_in_the_address() {
    let requests = [
        ask("PUT", "/api/config", None, Some("ops")),
        ask(
            "PUT",
            "/api/config",
            Some("preserve_language=true"),
            Some("ops"),
        ),
        ask("DELETE", "/api/env", None, Some("ops")),
        ask("POST", "/api/memory/reset", None, Some(" ops ")),
        ask("PUT", "/api/tools/terminal/backend", None, Some("ops")),
        ask("GET", "/api/config", None, Some("default")),
        ask("DELETE", "/api/plugins/board/tasks/1", None, Some("a b&c")),
        ask("GET", "/api/config", None, None),
        ask("GET", "/api/config", None, Some("  ")),
    ];
    assert_eq!(
        sent(&requests),
        [
            "PUT /api/config?profile=ops HTTP/1.1",
            "PUT /api/config?preserve_language=true&profile=ops HTTP/1.1",
            "DELETE /api/env?profile=ops HTTP/1.1",
            "POST /api/memory/reset?profile=ops HTTP/1.1",
            "PUT /api/tools/terminal/backend?profile=ops HTTP/1.1",
            "GET /api/config?profile=default HTTP/1.1",
            "DELETE /api/plugins/board/tasks/1?profile=a+b%26c HTTP/1.1",
            "GET /api/config HTTP/1.1",
            "GET /api/config HTTP/1.1",
        ]
    );
}

/// An address that names its agent never also gets the one the page is on (Desktop
/// `connection-config.ts` `pathWithProfileScope`).
#[test]
fn an_address_that_names_its_agent_stays_as_it_is() {
    let ops = Some("ops");
    let requests = [
        ask("GET", "/api/cron/jobs", Some("profile=all"), ops),
        ask("GET", "/api/cron/jobs", Some("a=1&profile=work"), ops),
        ask("GET", "/api/cron/jobs", Some("%70rofile=work"), ops),
        ask("PUT", "/api/profiles/work/soul", None, ops),
        ask("DELETE", "/api/profiles/work", None, ops),
        // An agent may be called like a list.
        ask("PATCH", "/api/profiles/sessions", None, ops),
        ask("DELETE", "/api/profiles/active/", None, ops),
        ask("GET", "/api/profiles/sessions", None, ops),
        ask("post", "/api/profiles/active", None, ops),
        ask("GET", "/api/profiles", Some("x=profile"), ops),
    ];
    assert_eq!(
        sent(&requests),
        [
            "GET /api/cron/jobs?profile=all HTTP/1.1",
            "GET /api/cron/jobs?a=1&profile=work HTTP/1.1",
            "GET /api/cron/jobs?%70rofile=work HTTP/1.1",
            "PUT /api/profiles/work/soul HTTP/1.1",
            "DELETE /api/profiles/work HTTP/1.1",
            "PATCH /api/profiles/sessions HTTP/1.1",
            "DELETE /api/profiles/active/ HTTP/1.1",
            "GET /api/profiles/sessions?profile=ops HTTP/1.1",
            "POST /api/profiles/active?profile=ops HTTP/1.1",
            "GET /api/profiles?x=profile&profile=ops HTTP/1.1",
        ]
    );
}

#[test]
fn an_agent_that_cannot_be_named_is_refused_and_nothing_is_sent() {
    let (base, seen) = spawn_json(&[(OK, "{}")]);
    let client = cli(&base, "synthetic", false);
    let long = "a".repeat(257);
    for request in [
        // The gateway takes an empty name for its own agent.
        ask("PUT", "/api/config", Some("profile="), Some("ops")),
        ask("PUT", "/api/config", Some("a=1&profile=%20"), Some("ops")),
        ask("PUT", "/api/config", None, Some("ops\u{1}")),
        ask("PUT", "/api/config", None, Some(&long)),
    ] {
        let refused = client.forward_passthrough(&request);
        assert!(matches!(refused, Err(ProxyError::InvalidRequest(_))));
    }
    assert!(seen.lock().unwrap().is_empty());
}

/// Two agents asked in turn never get each other's kept answer.
#[test]
fn kept_answers_belong_to_one_agent() {
    use super::super::tests::{J, spawn_mock_seq};
    let tag = "ETag: \"same\"\r\n";
    let (base, seen) = spawn_mock_seq(vec![
        (OK, J, tag, r#"{"of":"default"}"#),
        (OK, J, tag, r#"{"of":"ops"}"#),
        ("304 Not Modified", J, tag, ""),
        ("304 Not Modified", J, tag, ""),
    ]);
    let client = cli(&base, "synthetic", false);
    let read = |agent| {
        let request = ask("GET", "/api/config", None, Some(agent));
        String::from_utf8(client.forward(&request).unwrap().body).unwrap()
    };
    let (default, ops) = (r#"{"of":"default"}"#, r#"{"of":"ops"}"#);
    assert_eq!([read("default"), read("ops")], [default, ops]);
    assert_eq!([read("default"), read("ops")], [default, ops]);
    let asked = |at: usize, want: &str| seen.lock().unwrap()[at].head.contains(want);
    assert!(!asked(1, "if-none-match") && asked(3, "?profile=ops ") && asked(3, "if-none-match"));
}
