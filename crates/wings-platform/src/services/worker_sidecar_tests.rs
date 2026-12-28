use super::*;
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, VecDeque};
use std::ffi::OsString;
use std::rc::Rc;

const TOKEN: &str = "enroll-demo-value-1";
const BINARY: &str = if cfg!(windows) {
    "hermes-worker.exe"
} else {
    "hermes-worker"
};
const RECEIPT: &str = r#"{"worker_id":"worker-1","installed":true}"#;

type Run = (Vec<String>, Option<String>);

#[derive(Default)]
struct Fake {
    kinds: RefCell<BTreeMap<String, RemoteKind>>,
    urls: RefCell<BTreeMap<String, String>>,
    posts: RefCell<Vec<(String, String, Option<Value>)>>,
    enroll: RefCell<Value>,
    revoke_fails: Cell<bool>,
    runs: RefCell<Vec<Run>>,
    /// Results for successive runs; an empty queue succeeds with [`RECEIPT`].
    outputs: RefCell<VecDeque<Result<CommandOutput, String>>>,
    /// Metadata file contents when `install-service` started.
    at_install: RefCell<String>,
    settings: PathBuf,
    logs: RefCell<Vec<String>>,
}

impl SidecarHost for Rc<Fake> {
    fn connection_kind(&self, id: &str) -> Option<RemoteKind> {
        self.kinds.borrow().get(id).copied()
    }
    fn connection_url(&self, id: &str) -> Option<String> {
        self.connection_kind(id).map(|_| {
            self.urls
                .borrow()
                .get(id)
                .cloned()
                .unwrap_or_else(|| "https://gw.example.test/base/".into())
        })
    }
    fn connection_removed(&self, id: &str) -> bool {
        !self.kinds.borrow().contains_key(id)
    }
    fn post_gateway(&self, id: &str, path: &str, body: Option<Value>) -> Result<Value, String> {
        self.posts.borrow_mut().push((id.into(), path.into(), body));
        if path == ENROLL_PATH {
            Ok(self.enroll.borrow().clone())
        } else if self.revoke_fails.get() {
            Err("offline".into())
        } else {
            Ok(Value::Null)
        }
    }
    fn run(
        &self,
        _binary: &Path,
        args: &[String],
        stdin: Option<&str>,
        _timeout: Duration,
    ) -> Result<CommandOutput, String> {
        if args[0] == "install-service" {
            *self.at_install.borrow_mut() = std::fs::read_to_string(&self.settings).unwrap();
        }
        self.runs
            .borrow_mut()
            .push((args.to_vec(), stdin.map(str::to_owned)));
        let next = self.outputs.borrow_mut().pop_front();
        next.unwrap_or_else(|| output(0, RECEIPT, ""))
    }
    fn log(&self, line: &str) {
        self.logs.borrow_mut().push(line.into());
    }
}

fn output(code: i32, stdout: &str, stderr: &str) -> Result<CommandOutput, String> {
    Ok(CommandOutput {
        code,
        stdout: stdout.into(),
        stderr: stderr.into(),
    })
}

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let name = format!("wings-sidecar-{}", uuid::Uuid::new_v4());
        let dir = std::env::temp_dir().join(name);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
    fn add_binary(&self, version: &str) -> PathBuf {
        let dir = self.0.join("tools/hermes-worker").join(version);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(BINARY);
        std::fs::write(&path, b"fake").unwrap();
        path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Fixture {
    dir: TempDir,
    fake: Rc<Fake>,
    sidecar: WorkerSidecar<Rc<Fake>>,
}

fn fixture() -> Fixture {
    let dir = TempDir::new();
    dir.add_binary("1.0.0");
    let settings = dir.0.join(WORKER_SIDECAR_SETTINGS_FILE);
    let fake = Rc::new(Fake {
        settings: settings.clone(),
        enroll: RefCell::new(json!({ "token": TOKEN, "hubKey": "hub-1", "workerId": "worker-1" })),
        kinds: RefCell::new(BTreeMap::from([
            ("a".into(), RemoteKind::Url),
            ("b".into(), RemoteKind::Cloud),
        ])),
        ..Fake::default()
    });
    let sidecar = WorkerSidecar::new(fake.clone(), Some(settings), Some(dir.0.clone()));
    Fixture { dir, fake, sidecar }
}

impl Fixture {
    fn enable(&self, id: &str) -> Result<Status, String> {
        self.sidecar.enable(id, &EnableOptions::default())
    }
    fn entry(&self, id: &str) -> Option<Entry> {
        self.sidecar.read().connections.get(id).cloned()
    }
    fn run_names(&self) -> Vec<String> {
        self.fake
            .runs
            .borrow()
            .iter()
            .map(|r| r.0[0].clone())
            .collect()
    }
    fn revoked(&self) -> Vec<String> {
        let posts = self.fake.posts.borrow();
        let paths = posts.iter().map(|p| p.1.as_str());
        paths
            .filter_map(|p| p.strip_suffix("/revoke")?.rsplit('/').next())
            .map(str::to_owned)
            .collect()
    }
}

#[test]
fn enable_passes_the_token_over_stdin_only() {
    let fx = fixture();
    let opts = EnableOptions {
        label: Some(" Desk ".into()),
        ..EnableOptions::default()
    };
    let status = fx.sidecar.enable(" a ", &opts).unwrap();
    assert!(status.enabled && status.owner && !status.pending && status.binary_installed);
    assert_eq!(status.owner_connection_id.as_deref(), Some("a"));
    let ws = "wss://gw.example.test/base/api/ws";
    assert_eq!(status.ws_url.as_deref(), Some(ws));

    let runs = fx.fake.runs.borrow();
    assert_eq!(runs.len(), 1);
    assert_eq!(
        runs[0].0,
        [
            "install-service",
            &format!("--url={ws}"),
            "--hub-key=hub-1",
            "--worker-id=worker-1",
            "--replace-credentials",
            "--json",
            "--token-stdin"
        ]
    );
    assert_eq!(runs[0].1.as_deref(), Some(format!("{TOKEN}\n").as_str()));
    // An interrupted install leaves a pending record, and no file ever holds the token.
    let during = fx.fake.at_install.borrow();
    assert!(during.contains("\"pending\": true") && !during.contains(TOKEN));
    let saved = std::fs::read_to_string(&fx.fake.settings).unwrap();
    assert!(!saved.contains(TOKEN) && !saved.contains("pending"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&fx.fake.settings).unwrap().permissions();
        assert_eq!(mode.mode() & 0o777, 0o600);
    }
    let posts = fx.fake.posts.borrow();
    let body = posts[0].2.as_ref().unwrap();
    assert_eq!(body["label"], "Desk");
    assert!(is_valid_worker_id(body["worker_id"].as_str().unwrap()));
    assert!(!fx.fake.logs.borrow().join("").contains(TOKEN));
    let wire = serde_json::to_value(&status).unwrap();
    assert_eq!(wire["remoteKind"], "url");
    assert_eq!(wire["ownedByOther"], false);
}

#[test]
fn enable_rejects_bad_targets_and_enrollment_responses() {
    let fx = fixture();
    for id in ["", " ", "local"] {
        assert!(fx.enable(id).unwrap_err().contains("remote gateway"));
    }
    for (reply, want) in [
        (json!({ "hubKey": "h" }), "worker token"),
        (json!({ "token": " ", "hubKey": "h" }), "worker token"),
        (json!({ "token": TOKEN }), "hub key"),
        (
            json!({ "token": TOKEN, "hubKey": "h", "wsUrl": "https://x.test" }),
            "WebSocket URL",
        ),
        (
            json!({ "token": TOKEN, "hubKey": "h", "wsUrl": format!("wss://x.test/?t={TOKEN}") }),
            "exposed",
        ),
    ] {
        *fx.fake.enroll.borrow_mut() = reply;
        let error = fx.enable("a").unwrap_err();
        assert!(error.contains(want) && !error.contains(TOKEN), "{error}");
    }
    assert!(fx.fake.runs.borrow().is_empty());
    assert!(!fx.fake.settings.exists());

    // An unusable worker id from the gateway falls back to the requested one.
    *fx.fake.enroll.borrow_mut() = json!({ "token": TOKEN, "hubKey": "h", "workerId": "../x" });
    fx.enable("a").unwrap();
    let requested = fx.fake.posts.borrow().last().unwrap().2.clone().unwrap();
    let arg = format!("--worker-id={}", requested["worker_id"].as_str().unwrap());
    assert!(fx.fake.runs.borrow()[0].0.contains(&arg));

    std::fs::remove_dir_all(fx.dir.0.join("tools")).unwrap();
    assert!(fx.enable("a").unwrap_err().contains("not installed"));
}

#[test]
fn ssh_requires_a_durable_url_and_gateway_urls_are_derived() {
    let ssh = |url: &str| resolve_ws_url(Some(RemoteKind::Ssh), Some(url.into()), None);
    for bad in [
        "ws://localhost/x",
        "ws://a.localhost./x",
        "ws://127.0.0.1:1/x",
        "ws://0.0.0.0/x",
        "ws://[::1]/x",
        "https://gw.example.test",
        "nope",
    ] {
        assert!(ssh(bad).unwrap_err().contains("temporary tunnel"), "{bad}");
    }
    assert!(ssh("wss://gw.example.test/api/ws").is_ok());
    let gateway = Some("https://gw.example.test".into());
    assert!(resolve_ws_url(Some(RemoteKind::Ssh), None, gateway).is_err());
    for (from, to) in [
        (
            "http://gw.example.test:8080/?a=1#b",
            Some("ws://gw.example.test:8080/api/ws"),
        ),
        (
            "wss://gw.example.test/p/api/ws/",
            Some("wss://gw.example.test/p/api/ws"),
        ),
        ("ssh.example.test", None),
        ("ftp://gw.example.test", None),
    ] {
        assert_eq!(ws_url_from_gateway_url(from).as_deref(), to, "{from}");
    }
}

#[test]
fn failed_install_is_unwound_and_redacted() {
    let fx = fixture();
    let leak = format!("noise\nbad token {TOKEN}\n");
    fx.fake.outputs.borrow_mut().push_back(output(3, "", &leak));
    let error = fx.enable("a").unwrap_err();
    assert!(
        error.contains("exit 3") && error.contains("[redacted]"),
        "{error}"
    );
    assert!(!error.contains(TOKEN));
    assert_eq!(fx.run_names(), ["install-service", "uninstall-service"]);
    assert_eq!(fx.revoked(), ["worker-1"]);
    assert_eq!(fx.entry("a"), None);

    for receipt in [
        "",
        "{",
        "[]",
        "{}",
        r#"{"worker_id":"a/b"}"#,
        r#"{"worker_id":"w","installed":false}"#,
    ] {
        fx.fake
            .outputs
            .borrow_mut()
            .push_back(output(0, receipt, ""));
        assert!(fx.enable("a").is_err(), "{receipt}");
        assert_eq!(fx.entry("a"), None);
    }

    // Uninstall also fails: ownership stays recorded so `disable` can finish the job.
    fx.fake.outputs.borrow_mut().extend([
        Err(format!("spawn failed {TOKEN}")),
        output(1, "", "access denied"),
    ]);
    fx.enable("a").unwrap_err();
    let entry = fx.entry("a").unwrap();
    assert!(entry.owner && entry.pending && !entry.enabled);
    assert_eq!(entry.last_error.as_deref(), Some("spawn failed [redacted]"));
    assert!(
        fx.enable("b")
            .unwrap_err()
            .contains("pending or incomplete")
    );
    assert!(fx.sidecar.disable("a").ok);
    assert_eq!(fx.entry("a"), None);

    // Uninstalled but not revoked: the id is kept, without ownership, for a later revoke.
    fx.fake.revoke_fails.set(true);
    fx.fake
        .outputs
        .borrow_mut()
        .push_back(output(1, "", "nope"));
    fx.enable("a").unwrap_err();
    let entry = fx.entry("a").unwrap();
    assert!(!entry.owner && !entry.pending && entry.last_error.is_none());
    assert_eq!(entry.worker_id, "worker-1");
}

#[test]
fn one_connection_owns_the_service() {
    let fx = fixture();
    fx.enable("a").unwrap();
    let blocked = fx.enable("b").unwrap_err();
    assert!(
        blocked.contains("currently owned by connection \"a\""),
        "{blocked}"
    );
    let status = fx.sidecar.status("b");
    assert!(status.owned_by_other && !status.owner);
    assert_eq!(status.owner_connection_id.as_deref(), Some("a"));

    // Removing the owner keeps its record until the service is reclaimed.
    fx.fake.kinds.borrow_mut().remove("a");
    assert!(fx.sidecar.status("a").evicted);
    assert!(
        fx.enable("b")
            .unwrap_err()
            .contains("removed connection \"a\"")
    );
    let force = EnableOptions {
        force_reclaim: true,
        ..EnableOptions::default()
    };
    fx.fake
        .outputs
        .borrow_mut()
        .push_back(output(1, "", "denied"));
    assert!(
        fx.sidecar
            .enable("b", &force)
            .unwrap_err()
            .contains("exit 1")
    );
    assert!(fx.entry("a").unwrap().owner);

    assert!(fx.sidecar.enable("b", &force).unwrap().owner);
    let names = fx.run_names();
    assert_eq!(
        names[names.len() - 2..],
        ["uninstall-service", "install-service"]
    );
    assert!(!fx.sidecar.status("a").owned_by_other || fx.entry("a").is_none());
    assert_eq!(fx.entry("a"), None);

    // A removed connection never forces its way past a live owner.
    fx.fake
        .kinds
        .borrow_mut()
        .insert("a".into(), RemoteKind::Url);
    assert!(
        fx.sidecar
            .enable("a", &force)
            .unwrap_err()
            .contains("currently owned")
    );
}

#[test]
fn disable_reports_each_half() {
    let fx = fixture();
    let idle = fx.sidecar.disable("a");
    assert!(idle.ok && !idle.uninstalled && idle.revoked && fx.run_names().is_empty());

    fx.enable("a").unwrap();
    fx.fake
        .outputs
        .borrow_mut()
        .push_back(output(5, "out", "line\nboom\n"));
    let result = fx.sidecar.disable("a");
    assert!(!result.ok && result.partial_failure && !result.uninstalled && result.revoked);
    assert_eq!(
        result.errors,
        ["Failed to uninstall hermes-worker service (exit 5): boom"]
    );
    assert!(result.status.enabled && result.status.owner);

    fx.fake.revoke_fails.set(true);
    fx.fake
        .outputs
        .borrow_mut()
        .push_back(output(1, "", "Service NOT INSTALLED"));
    let result = fx.sidecar.disable("a");
    assert!(result.partial_failure && result.uninstalled && !result.revoked);
    assert!(result.errors[0].contains("revoke worker on gateway: offline"));
    assert!(!result.status.enabled && !result.status.owner);
    assert_eq!(result.status.worker_id.as_deref(), Some("worker-1"));

    // Retrying only revokes, since the service is already gone.
    fx.fake.revoke_fails.set(false);
    let runs = fx.run_names().len();
    assert!(fx.sidecar.disable("a").ok);
    assert_eq!(fx.run_names().len(), runs);
    assert_eq!(fx.entry("a"), None);

    fx.enable("a").unwrap();
    std::fs::remove_dir_all(fx.dir.0.join("tools")).unwrap();
    assert!(fx.sidecar.disable("a").errors[0].contains("binary not found"));
}

#[test]
fn store_drops_malformed_entries_and_needs_a_directory() {
    let dir = TempDir::new();
    let file = dir.0.join(WORKER_SIDECAR_SETTINGS_FILE);
    let entry = |id: &str| json!({ "workerId": id, "hubKey": "h", "wsUrl": "wss://x.test", "enabled": 1, "owner": true });
    let long = "a".repeat(129);
    let raw = json!({ "connections": {
        "ok": entry("w_1-A"), "slash": entry("a/b"), "long": entry(&long), "none": {}, "": entry("w")
    } });
    std::fs::write(&file, raw.to_string()).unwrap();
    let store = Store::read(Some(&file));
    assert_eq!(store.connections.len(), 1);
    let kept = &store.connections["ok"];
    assert!(kept.owner && !kept.enabled);
    store.write(Some(&file)).unwrap();
    assert_eq!(Store::read(Some(&file)), store);
    for bad in ["[]", "{", r#"{"connections":[]}"#] {
        std::fs::write(&file, bad).unwrap();
        assert_eq!(Store::read(Some(&file)), Store::default());
    }
    assert!(store.write(None).is_err());
}

#[test]
fn newest_installed_version_wins() {
    let dir = TempDir::new();
    assert_eq!(find_worker_binary(&dir.0), None);
    dir.add_binary("0.9.0");
    let newest = dir.add_binary("0.10.0");
    std::fs::create_dir_all(dir.0.join("tools/hermes-worker/2.0.0")).unwrap();
    assert_eq!(find_worker_binary(&dir.0), Some(newest));
}

#[test]
fn downloads_are_pinned_and_verified() {
    let dir = TempDir::new();
    // SHA-256 of "abc".
    let sha = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    let spec = |url: &str, sha256: &str, version: &str| DownloadSpec {
        url: url.into(),
        sha256: sha256.into(),
        version: version.into(),
    };
    let url = "https://dl.example.test/w";
    let never = |_: &str| -> Result<Vec<u8>, String> { panic!("must not download") };
    let bad_hex = "g".repeat(64);
    for bad in [
        spec(url, sha, ".."),
        spec(url, sha, "../1"),
        spec(url, sha, " "),
        spec(url, &sha[1..], "1.0"),
        spec(url, &bad_hex, "1.0"),
        spec("http://dl.example.test/w", sha, "1.0"),
        spec("nope", sha, "1.0"),
    ] {
        assert!(
            install_worker_binary(&bad, &dir.0, never).is_err(),
            "{bad:?}"
        );
    }
    let good = spec(url, &sha.to_uppercase(), "1.0");
    let tampered = install_worker_binary(&good, &dir.0, |_| Ok(b"abd".to_vec()));
    assert!(tampered.unwrap_err().contains("SHA-256"));
    assert_eq!(find_worker_binary(&dir.0), None);
    let path = install_worker_binary(&good, &dir.0, |_| Ok(b"abc".to_vec())).unwrap();
    assert_eq!(find_worker_binary(&dir.0).as_ref(), Some(&path));
    assert_eq!(install_worker_binary(&good, &dir.0, never), Ok(path));
}

#[test]
fn child_environment_drops_credentials() {
    let names = |pairs: &[(&str, &str)]| -> Vec<String> {
        let vars = pairs
            .iter()
            .map(|(k, v)| (OsString::from(k), OsString::from(v)));
        binary::sanitized_env(vars)
            .into_iter()
            .map(|(k, _)| k.into_string().unwrap())
            .collect()
    };
    let kept = names(&[
        ("PATH", "p"),
        ("KEYBOARD", "us"),
        ("HERMES_HOME", "h"),
        ("GH_TOKEN", "x"),
        ("client_secret_id", "x"),
        ("DB_PASSWORD", "x"),
        ("LDAP_PASSWD", "x"),
        ("AWS_CREDENTIALS", "x"),
        ("api_key", "x"),
        ("HERMES_SESSION", "x"),
        ("ELECTRON_RUN_AS_NODE", "1"),
    ]);
    assert_eq!(kept, ["PATH", "KEYBOARD", "HERMES_HOME"]);
    assert!(names(&[("HERMES_HOME", " ")]).is_empty());
}

#[test]
fn real_worker_runs_are_refused_in_tests() {
    let run = run_worker_command(Path::new(BINARY), &[], None, Duration::ZERO);
    assert!(run.unwrap_err().contains("isolated mode"));
}

#[cfg(unix)]
#[test]
fn process_runner_pipes_stdin_caps_output_and_times_out() {
    let sh = |script: &str, stdin: Option<&str>, timeout: Duration| {
        let args = ["-c".to_owned(), script.to_owned()];
        binary::run_process(Path::new("/bin/sh"), &args, stdin, timeout)
    };
    let long = Duration::from_secs(20);
    let out = sh("cat; echo oops >&2; exit 7", Some("hello\n"), long).unwrap();
    assert_eq!(
        (out.code, out.stdout.as_str(), out.stderr.as_str()),
        (7, "hello\n", "oops\n")
    );
    let big = sh("head -c 200000 /dev/zero; echo done >&2", None, long).unwrap();
    assert_eq!(
        (big.stdout.len(), big.stderr.as_str()),
        (64 * 1024, "done\n")
    );

    let started = std::time::Instant::now();
    let slow = sh("exec sleep 30", None, Duration::from_millis(100));
    assert!(slow.unwrap_err().contains("timed out"));
    // A service left running with the pipes open does not hold up the result.
    let service = sh("sleep 8 & echo ready", None, long).unwrap();
    assert_eq!((service.code, service.stdout.as_str()), (0, "ready\n"));
    assert!(started.elapsed() < Duration::from_secs(7));
    let missing = Path::new("/nonexistent/hermes-worker");
    assert!(binary::run_process(missing, &[], None, long).is_err());
}

#[test]
fn gateway_url_change_blocks_revoke_to_replacement_and_allows_original() {
    let fx = fixture();
    fx.fake
        .urls
        .borrow_mut()
        .insert("a".into(), "https://one.test/".into());
    fx.fake.enroll.replace(json!({
        "token": TOKEN,
        "hubKey": "hub-1",
        "workerId": "worker-1",
        "wsUrl": "wss://ws.one.test/api/ws"
    }));
    fx.enable("a").unwrap();
    let entry = fx.entry("a").unwrap();
    assert_eq!(entry.gateway_url.as_deref(), Some("https://one.test"));
    assert_eq!(entry.ws_url, "wss://ws.one.test/api/ws");

    // Changing the saved URL to a replacement gateway must not redirect revoke there.
    fx.fake
        .urls
        .borrow_mut()
        .insert("a".into(), "https://two.test".into());
    let posts_before = fx.fake.posts.borrow().len();
    let res = fx.sidecar.disable("a");
    assert!(!res.ok && res.partial_failure && res.uninstalled && !res.revoked);
    assert_eq!(fx.fake.posts.borrow().len(), posts_before);
    assert!(fx.revoked().is_empty());
    assert!(
        res.errors[0].contains("https://one.test") && res.errors[0].contains("https://two.test")
    );
    let kept = fx.entry("a").unwrap();
    assert!(
        !kept.owner && !kept.enabled && kept.gateway_url.as_deref() == Some("https://one.test")
    );

    // Restoring the original gateway (different case/default port/slash) completes revoke.
    fx.fake
        .urls
        .borrow_mut()
        .insert("a".into(), "HTTPS://ONE.TEST:443/".into());
    assert!(fx.sidecar.disable("a").ok);
    assert_eq!(fx.revoked(), ["worker-1"]);
    assert_eq!(fx.entry("a"), None);

    // Stale evicted connection replaced by another gateway under the same ID also stays blocked.
    fx.fake
        .urls
        .borrow_mut()
        .insert("a".into(), "https://one.test".into());
    fx.enable("a").unwrap();
    fx.fake.kinds.borrow_mut().remove("a");
    assert!(fx.sidecar.status("a").evicted);
    fx.fake
        .kinds
        .borrow_mut()
        .insert("a".into(), RemoteKind::Url);
    fx.fake
        .urls
        .borrow_mut()
        .insert("a".into(), "https://two.test".into());
    let posts_before = fx.fake.posts.borrow().len();
    let stale = fx.sidecar.disable("a");
    assert!(!stale.ok && stale.uninstalled && !stale.revoked);
    assert_eq!(fx.fake.posts.borrow().len(), posts_before);

    // Legacy Entry JSON without `gatewayUrl` still deserializes via `#[serde(default)]`.
    let legacy: Entry = serde_json::from_str(
        r#"{"enabled":true,"hubKey":"h","owner":true,"workerId":"w1","wsUrl":"wss://one.test/api/ws"}"#,
    )
    .unwrap();
    assert_eq!(legacy.gateway_url, None);
}

#[test]
fn missing_service_manager_is_not_treated_as_uninstalled() {
    let fx = fixture();
    fx.enable("a").unwrap();
    fx.fake.outputs.borrow_mut().push_back(output(
        127,
        "",
        "/bin/sh: 1: missing-service-manager: not found\n",
    ));
    let res = fx.sidecar.disable("a");
    assert!(!res.ok && res.partial_failure && !res.uninstalled && res.revoked);
    assert!(
        res.errors[0].contains("exit 127") && res.errors[0].contains("missing-service-manager")
    );
    assert!(res.status.owner && res.status.enabled);
    assert!(fx.entry("a").unwrap().owner);

    for (code, stderr) in [
        (127, "Could not find service"),
        (126, "permission denied"),
        (137, "Unit hermes-worker.service not loaded."),
        (1, "missing-service-manager: not found"),
        (1, "exec: \"systemctl\": executable file not found in $PATH"),
        (1, "spawn systemctl ENOENT"),
        (1, "systemctl: command not found"),
        (
            1,
            "'sc.exe' is not recognized as an internal or external command",
        ),
        (1, "/usr/bin/launchctl: No such file or directory"),
        (1, "systemctl is not installed"),
        (
            1,
            "failed to spawn launchctl /tmp/x.plist: No such file or directory",
        ),
        (1, "Could not find service: permission denied"),
    ] {
        let out = output(code, "", stderr).unwrap();
        assert!(!service_missing(&out), "code={code} stderr={stderr}");
    }

    for (code, stderr) in [
        (1, "Service NOT INSTALLED"),
        (
            5,
            "Failed to stop hermes-worker.service: Unit hermes-worker.service not loaded.",
        ),
        (4, "Unit hermes-worker.service could not be found."),
        (
            1,
            "Failed to disable unit: Unit file hermes-worker.service does not exist.",
        ),
        (
            3,
            "Could not find service \"com.hermes.worker\" in domain for user gui: 501",
        ),
        (
            113,
            "Boot-out failed: 113: Could not find specified service",
        ),
        (
            1,
            "remove /Users/demo/Library/LaunchAgents/ai.hermes.worker.plist: No such file or directory",
        ),
        (1060, ""),
        (
            1,
            "[SC] DeleteService FAILED 1060:\nThe specified service does not exist as an installed service.",
        ),
    ] {
        let out = output(code, "", stderr).unwrap();
        assert!(service_missing(&out), "code={code} stderr={stderr}");
    }
}
