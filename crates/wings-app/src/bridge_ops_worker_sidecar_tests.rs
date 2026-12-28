use super::*;
use crate::install_test_guards;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Mutex;
use std::thread::{self, JoinHandle};

const TOKEN: &str = "enroll-demo-value-1";
const BINARY: &str = if cfg!(windows) {
    "hermes-worker.exe"
} else {
    "hermes-worker"
};

/// Every `(args, stdin)` the fake worker received; tests in this module run one at a time.
static RUNS: Mutex<Vec<(Vec<String>, Option<String>)>> = Mutex::new(Vec::new());
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

fn fake_run(
    _: &Path,
    args: &[String],
    stdin: Option<&str>,
    _: Duration,
) -> Result<CommandOutput, String> {
    let call = (args.to_vec(), stdin.map(str::to_owned));
    RUNS.lock().unwrap().push(call);
    Ok(CommandOutput {
        stdout: r#"{"worker_id":"worker-1","installed":true}"#.into(),
        ..CommandOutput::default()
    })
}

struct Fixture {
    dir: PathBuf,
    up: Arc<GatewayPortalUpstream>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn fixture(tag: &str, url: &str) -> Fixture {
    install_test_guards();
    let name = format!("wings-worker-sidecar-{tag}-{}", std::process::id());
    let dir = std::env::temp_dir().join(name);
    let _ = fs::remove_dir_all(&dir);
    let tools = dir.join("home/tools/hermes-worker/1.0.0");
    fs::create_dir_all(&tools).unwrap();
    fs::write(tools.join(BINARY), b"fake").unwrap();
    let up = Arc::new(GatewayPortalUpstream::offline());
    up.set_connection_store_dir(dir.clone());
    let row = |id: &str, kind: &str, url: &str| SavedConnection {
        id: id.into(),
        label: id.into(),
        kind: kind.into(),
        url: url.into(),
        auth_mode: "token".into(),
        ..SavedConnection::default()
    };
    let rows = vec![
        row("work", "remote", url),
        row("tunnel", "ssh", "ssh.example.test"),
    ];
    up.with_store(|store| store.save_all(rows)).unwrap();
    up.set_connection(Some(Connection {
        url: url.into(),
        token: "session-demo".into(),
        ..Connection::default()
    }));
    Fixture { dir, up }
}

impl Fixture {
    fn call(&self, method: Method, args: &[Value]) -> Value {
        dispatch(
            &self.up,
            method,
            args,
            Some(self.dir.join("home")),
            fake_run,
        )
    }
}

/// Answers one request per `(status, body)` and returns the raw requests.
fn serve(replies: Vec<(u16, Value)>) -> (String, JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        let answer = |(status, body): (u16, Value)| {
            let (mut sock, _) = listener.accept().unwrap();
            let mut seen = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                let n = sock.read(&mut chunk).unwrap();
                seen.extend_from_slice(&chunk[..n]);
                let text = String::from_utf8_lossy(&seen).into_owned();
                let done = text.split_once("\r\n\r\n").is_some_and(|(head, body)| {
                    let head = head.to_ascii_lowercase();
                    let length = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length: ")?.parse().ok());
                    body.len() >= length.unwrap_or(0)
                });
                if n == 0 || done {
                    let body = body.to_string();
                    let len = body.len();
                    write!(sock, "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n{body}").unwrap();
                    return text;
                }
            }
        };
        replies.into_iter().map(answer).collect()
    });
    (base, server)
}

#[test]
fn enable_then_disable_keeps_the_enrollment_token_in_the_host() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let (base, server) = serve(vec![
        (
            200,
            json!({ "token": TOKEN, "hub_key": "hub-1", "worker_id": "worker-1" }),
        ),
        (200, json!({ "ok": true })),
    ]);
    let fx = fixture("flow", &base);
    RUNS.lock().unwrap().clear();

    let opts = json!({ "label": "  Desk  ", "remoteKind": "url", "extra": 1 });
    let enabled = fx.call(Method::Enable, &[json!(" work "), opts]);
    assert_eq!(enabled["enabled"], true, "{enabled}");
    assert_eq!(enabled["connectionId"], "work");
    assert_eq!(enabled["remoteKind"], "url");
    assert_eq!(enabled["workerId"], "worker-1");
    let ws = format!("{}/api/ws", base.replace("http://", "ws://"));
    assert_eq!(enabled["wsUrl"], ws);
    let saved = fs::read_to_string(fx.dir.join(WORKER_SIDECAR_SETTINGS_FILE)).unwrap();
    assert!(!enabled.to_string().contains(TOKEN) && !saved.contains(TOKEN));
    {
        let runs = RUNS.lock().unwrap();
        assert_eq!(runs.len(), 1);
        assert!(!runs[0].0.iter().any(|arg| arg.contains(TOKEN)));
        assert_eq!(runs[0].1.as_deref(), Some(format!("{TOKEN}\n").as_str()));
    }

    let disabled = fx.call(Method::Disable, &[json!("work")]);
    assert_eq!(disabled["ok"], true, "{disabled}");
    assert_eq!(disabled["uninstalled"], true);
    assert_eq!(disabled["status"]["workerId"], Value::Null);

    let seen = server.join().unwrap();
    assert!(seen[0].starts_with("POST /api/plugins/remote-workers/enroll "));
    assert!(seen[0].contains("session-demo") && seen[0].contains(r#""label":"Desk""#));
    assert!(seen[1].starts_with("POST /api/plugins/remote-workers/machines/worker-1/revoke "));
}

#[test]
fn failures_are_structured_and_removed_connections_are_evicted() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let (base, server) = serve(vec![
        (403, json!({ "detail": "Plugin disabled for session-demo" })),
        (
            200,
            json!({ "token": TOKEN, "hub_key": "hub-1", "worker_id": "worker-1" }),
        ),
    ]);
    let fx = fixture("errors", &base);
    let fail = |args: &[Value]| {
        let out = fx.call(Method::Enable, args);
        assert_eq!(out["ok"], false, "{out}");
        out["error"].as_str().unwrap().to_owned()
    };
    let denied = fail(&[json!("work")]);
    assert!(
        denied.contains("403") && denied.contains("Plugin disabled"),
        "{denied}"
    );
    assert!(!denied.contains("session-demo"), "{denied}");
    assert!(fail(&[json!("local")]).contains("remote gateway"));
    assert!(fail(&[json!("missing")]).contains("not found"));
    assert!(fail(&[json!("tunnel")]).contains("not available"));
    assert!(fail(&[json!("a\nb")]).contains("invalid characters"));
    assert!(fail(&[]).contains("remote gateway"));

    assert_eq!(fx.call(Method::Enable, &[json!("work")])["owner"], true);
    server.join().unwrap();
    fx.up
        .with_store(|store| store.save_all(Vec::new()))
        .unwrap();
    let status = fx.call(Method::Status, &[json!("work")]);
    assert_eq!(status["evicted"], true, "{status}");
    assert_eq!(status["remoteKind"], Value::Null);

    // The gateway is gone with the connection, but the local service is still removed.
    let disabled = fx.call(Method::Disable, &[json!("work")]);
    assert_eq!(disabled["partialFailure"], true, "{disabled}");
    assert_eq!(disabled["uninstalled"], true);
    assert_eq!(disabled["revoked"], false);
    let status = fx.call(Method::Status, &[json!("work")]);
    assert_eq!(status["workerId"], Value::Null, "{status}");
}

#[test]
fn enable_options_drop_malformed_values() {
    let parse = |v: Value| enable_options(Some(&v));
    assert_eq!(enable_options(None), EnableOptions::default());
    for bad in [
        json!("x"),
        json!({ "label": 3, "remoteKind": "remote", "forceReclaim": "true" }),
        json!({ "label": "  ", "remoteKind": "ftp", "forceReclaim": 1 }),
    ] {
        assert_eq!(parse(bad), EnableOptions::default());
    }
    let good = parse(json!({ "label": " Desk ", "remoteKind": "ssh", "forceReclaim": true }));
    assert_eq!(good.label.as_deref(), Some("Desk"));
    assert_eq!(good.remote_kind, Some(RemoteKind::Ssh));
    assert!(good.force_reclaim);
}

#[test]
fn try_spawn_only_claims_its_methods_and_never_runs_a_worker_in_tests() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let fx = fixture("spawn", "http://127.0.0.1:9");
    assert!(try_spawn(&fx.up, "workerSidecar.other", &[]).is_none());
    assert!(try_spawn(&fx.up, "getVersion", &[]).is_none());
    let call = |method: &str| {
        let rx = try_spawn(&fx.up, method, &[json!("work")]).unwrap();
        rx.recv_blocking().unwrap()
    };
    // Isolation hides the real Hermes home, so no installed binary is ever found.
    let status = call("workerSidecar.status");
    assert_eq!(status["binaryInstalled"], false, "{status}");
    assert_eq!(status["canDownload"], false);
    let enabled = call("workerSidecar.enable");
    assert!(enabled["error"].as_str().unwrap().contains("not installed"));
    assert_eq!(call("workerSidecar.disable")["ok"], true);

    let slots: Vec<Slot> = std::iter::from_fn(Slot::acquire).collect();
    assert_eq!(slots.len(), MAX_PENDING);
    assert!(
        call("workerSidecar.status")["error"]
            .as_str()
            .unwrap()
            .contains("Too many")
    );
}

#[test]
fn changing_gateway_url_does_not_post_revoke_to_replacement_gateway() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let (one, server_one) = serve(vec![(
        200,
        json!({ "token": TOKEN, "hub_key": "hub-1", "worker_id": "worker-1" }),
    )]);
    let listener_two = TcpListener::bind("127.0.0.1:0").unwrap();
    let two = format!("http://{}", listener_two.local_addr().unwrap());
    listener_two.set_nonblocking(true).unwrap();

    let fx = fixture("url-change", &one);
    assert_eq!(fx.call(Method::Enable, &[json!("work")])["enabled"], true);
    let seen_one = server_one.join().unwrap();
    assert_eq!(seen_one.len(), 1);

    let saved = fs::read_to_string(fx.dir.join(WORKER_SIDECAR_SETTINGS_FILE)).unwrap();
    let parsed: Value = serde_json::from_str(&saved).unwrap();
    assert_eq!(parsed["connections"]["work"]["gatewayUrl"], one);

    // Retarget the saved connection and active client to the replacement gateway.
    fx.up
        .with_store(|store| {
            store.save_all(vec![SavedConnection {
                id: "work".into(),
                label: "work".into(),
                kind: "remote".into(),
                url: two.clone(),
                auth_mode: "token".into(),
                ..SavedConnection::default()
            }])
        })
        .unwrap();
    fx.up.set_connection(Some(Connection {
        url: two.clone(),
        token: "session-demo".into(),
        ..Connection::default()
    }));

    let disabled = fx.call(Method::Disable, &[json!("work")]);
    assert_eq!(disabled["ok"], false, "{disabled}");
    assert_eq!(disabled["partialFailure"], true, "{disabled}");
    assert_eq!(disabled["uninstalled"], true, "{disabled}");
    assert_eq!(disabled["revoked"], false, "{disabled}");
    let msg = disabled["errors"][0].as_str().unwrap();
    assert!(msg.contains(&one) && msg.contains(&two), "{msg}");
    assert!(!msg.contains("session-demo"), "{msg}");
    assert_eq!(
        listener_two.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );

    // Direct checked host call also refuses on the single snapshot.
    let host = Host {
        up: &fx.up,
        run: fake_run,
    };
    assert!(
        host.post_gateway_checked(
            "work",
            &one,
            "/api/plugins/remote-workers/machines/w/revoke",
            None
        )
        .is_err()
    );
    assert_eq!(
        listener_two.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}
