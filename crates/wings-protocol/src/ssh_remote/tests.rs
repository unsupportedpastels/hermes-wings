//! The whole path against a fake `ssh` and the mock gateway. No real machine,
//! `~/.ssh` or `~/.hermes` is involved.
use super::*;
use crate::api::{Command as Cmd, Connection, Event, Rx, Tx};
use crate::http_proxy::{HttpProxyClient, ProxyRequest};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The machines are global, so these tests take turns.
static TURN: Mutex<()> = Mutex::new(());

pub(super) struct Lab {
    pub dir: PathBuf,
    _turn: MutexGuard<'static, ()>,
}
impl Drop for Lab {
    fn drop(&mut self) {
        shutdown();
        for pid in self.read("pids").lines() {
            let _ = Command::new("kill").args(["-9", pid]).status();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}
/// The settings in the lab's `config.yaml`, with `ssh` for the program.
pub(super) fn uses(dir: &Path, ssh: PathBuf) -> Arc<dyn Fn() -> SshSettings + Send + Sync> {
    let dir = dir.to_owned();
    Arc::new(move || SshSettings {
        ssh: Ok(ssh.clone()),
        ..SshSettings::load(Some(&dir))
    })
}
fn machine_in(dir: &Path, id: &str) -> Machine {
    let hermes = "~/.local/bin/hermes";
    Machine {
        id: id.into(),
        label: "Lab".into(),
        target: SshTarget::new("box", "demo", None, "", hermes).unwrap(),
        refused: None,
        profile: String::new(),
        owner: "0123456789abcdef0123456789abcdef".into(),
        text,
        settings: uses(dir, dir.join("ssh")),
    }
}
fn text(target: &SshTarget, f: &Failure) -> String {
    format!("{} at {}: {}", f.kind, target.display(), f.detail)
}
fn quick() -> Limits {
    let s = Duration::from_secs;
    Limits {
        connect: s(5),
        exec: s(10),
        forward: s(5),
        probe: s(10),
        attach: s(20),
        ticket: s(5),
        health: s(1),
        ready: s(15),
        total: s(60),
        fresh: Duration::ZERO,
    }
}
pub(super) fn block<T>(work: impl Future<Output = T>) -> T {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build();
    rt.unwrap().block_on(work)
}
impl Lab {
    pub fn new() -> Self {
        let turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
        let name = format!("wssh{:08x}", rand::random::<u32>());
        let dir = std::env::temp_dir().join(name);
        std::fs::create_dir_all(dir.join("home/.local/bin")).unwrap();
        let lab = Self { dir, _turn: turn };
        lab.script("ssh", include_str!("testdata/fake_ssh.py"));
        let hermes = include_str!("testdata/fake_hermes.py");
        lab.script("home/.local/bin/hermes", hermes);
        let mock = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tools/mock_gateway.mjs");
        lab.put("mock", mock);
        let node = Command::new("sh").args(["-c", "command -v node"]).output();
        let node = String::from_utf8(node.unwrap().stdout).unwrap();
        lab.put("node", node.trim());
        lab
    }
    fn script(&self, name: &str, body: &str) {
        self.put(name, body);
        let mode = std::fs::Permissions::from_mode(0o755);
        std::fs::set_permissions(self.dir.join(name), mode).unwrap();
    }
    pub fn put(&self, name: &str, body: &str) {
        std::fs::write(self.dir.join(name), body).unwrap();
    }
    pub fn remove(&self, name: &str) {
        std::fs::remove_file(self.dir.join(name)).unwrap();
    }
    pub fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.dir.join(name)).unwrap_or_default()
    }
    fn count(&self, line: &str) -> usize {
        self.read("log")
            .lines()
            .filter(|l| l.contains(line))
            .count()
    }
    pub fn machine(&self, id: &str) -> Machine {
        machine_in(&self.dir, id)
    }
    fn open(&self) -> String {
        open_with(self.machine("m"), quick(), true).unwrap()
    }
    /// Programs still running for this lab, the gateways aside. Not `ps`: the
    /// macOS test sandbox runs no setuid program.
    pub fn left(&self) -> Vec<String> {
        let list = ["-fa", "-fl"][usize::from(cfg!(target_os = "macos"))];
        let dir = self.dir.display().to_string();
        let out = Command::new("pgrep").args([list, &dir]).output().unwrap();
        // 1 is "none found"; anything else means it could not look.
        assert!(matches!(out.status.code(), Some(0 | 1)), "{out:?}");
        let out = String::from_utf8_lossy(&out.stdout).into_owned();
        let ours = |l: &&str| !l.contains("mock_gateway.mjs");
        out.lines().filter(ours).map(str::to_owned).collect()
    }
    pub fn settled(&self) -> bool {
        until(|| self.left().is_empty())
    }
    fn gateway_pid(&self) -> String {
        let v: serde_json::Value = serde_json::from_str(&self.read("gateway.json")).unwrap();
        v["pid"].to_string()
    }
}
pub(super) fn until(check: impl Fn() -> bool) -> bool {
    let end = std::time::Instant::now() + Duration::from_secs(10);
    while std::time::Instant::now() < end {
        if check() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}
fn alive(pid: &str) -> bool {
    let out = Command::new("kill").args(["-0", pid]).output();
    out.unwrap().status.success()
}
pub(super) fn conn(url: &str) -> Connection {
    Connection {
        url: url.into(),
        ..Default::default()
    }
}
pub(super) fn get(url: &str, path: &str) -> Result<u16, String> {
    let request = ProxyRequest {
        method: "GET".into(),
        path: path.into(),
        ..Default::default()
    };
    let client = HttpProxyClient::new(conn(url)).unwrap();
    let answer = client.forward(&request);
    answer.map(|r| r.status).map_err(|e| e.to_string())
}
/// Dials the way the app does and returns the open socket or the reason.
pub(super) fn dial(url: &str) -> Result<(Tx, Rx), String> {
    let (tx, rx) = crate::transport::start(|| {});
    assert!(tx.send(Cmd::Connect(conn(url))).is_ok());
    loop {
        match rx.recv_timeout(Duration::from_secs(60)) {
            Ok(Event::Connected) => return Ok((tx, rx)),
            Ok(Event::Disconnected(why)) => return Err(why),
            Ok(_) => {}
            Err(_) => return Err("no answer".into()),
        }
    }
}
fn lost(rx: &Rx) -> String {
    loop {
        if let Event::Disconnected(why) = rx.recv_timeout(Duration::from_secs(20)).unwrap() {
            return why;
        }
    }
}
/// No secret may show up in any command line `ssh` was given.
fn no_secret_in_arguments(lab: &Lab) {
    let log = lab.read("log");
    for line in log.lines().filter(|l| l.starts_with("run ")) {
        for bad in ["hermes-gateway-ticket", "\"token\"", "main(json"] {
            assert!(!line.contains(bad), "{line}");
        }
    }
}

#[test]
fn opens_signs_requests_and_two_windows_share_one_tunnel() {
    let lab = Lab::new();
    let url = lab.open();
    assert_eq!(machine_at(&url), Some(("m".into(), "Lab".into())));
    assert!(is_ssh(&url) && !is_ssh("http://127.0.0.1:1") && !is_ssh("https://x.test"));
    // Nothing connects before the machine is dialed.
    assert!(get(&url, "/api/sessions").is_err());
    assert_eq!(lab.read("log"), "");
    let other = url.clone();
    let second = std::thread::spawn(move || dial(&other).map(|_keep| ()));
    let first = dial(&url).unwrap();
    second.join().unwrap().unwrap();
    assert_eq!(get(&url, "/api/sessions"), Ok(200));
    assert_eq!(lab.count("login demo@box"), 1, "one login for both");
    assert_eq!(lab.count("gateway started"), 1);
    assert_eq!(
        lab.count("--serve"),
        2,
        "one ticket command: ssh and hermes"
    );
    assert_eq!(lab.count("ticket interactive None"), 2);
    // A second machine entry for the same id keeps its address.
    assert_eq!(lab.open(), url);
    no_secret_in_arguments(&lab);
    drop(first);
}

#[test]
fn requests_name_their_profile_and_a_refusal_is_not_sent_unsigned() {
    let lab = Lab::new();
    let url = lab.open();
    block(ready(&url)).unwrap();
    let ask = |method: &str, path: &str, profile: Option<&str>| {
        let target = Url::parse(&format!("{url}{path}")).unwrap();
        block(auth::http_auth(&conn(&url), method, &target, profile)).unwrap()
    };
    assert!(ask("GET", "/api/x?profile=work", None).is_ok());
    assert!(ask("POST", "/api/profiles", None).is_ok());
    assert!(ask("DELETE", "/api/profiles/work", Some("work")).is_ok());
    assert!(ask("GET", "/api/x", Some("ghost")).is_err());
    for line in [
        "ticket native-http work",
        "ticket native-profile-create None",
        "ticket native-profile-registry work",
    ] {
        assert_eq!(lab.count(line), 1, "{line}");
    }
    // Another account's address is none of our business.
    let cloud = Connection {
        oauth: true,
        ..conn(&url)
    };
    assert!(!auth::signs(&cloud));
}

/// Every way Wings asks a gateway for something signs itself on an SSH machine. The mock refuses
/// a request without a fresh ticket, and each request must have asked for its own.
#[test]
fn files_git_plugins_terminal_voice_and_history_are_all_signed() {
    use crate::http_proxy::{ScopedWsTicket, ScopedWsTicketRequest};
    let lab = Lab::new();
    let url = lab.open();
    block(ready(&url)).unwrap();
    let c = conn(&url);
    let client = HttpProxyClient::new(c.clone()).unwrap();
    let signed = |what: &str, ask: &dyn Fn()| {
        let before = lab.count("ticket native-http");
        ask();
        assert_eq!(lab.count("ticket native-http"), before + 1, "{what}");
    };
    for (method, path) in [
        ("GET", "/api/fs/list"),
        ("GET", "/api/fs/stat"),
        ("GET", "/api/fs/read-text"),
        ("POST", "/api/fs/rename"),
        ("GET", "/api/git/status"),
        ("GET", "/api/git/worktrees"),
        ("POST", "/api/git/review/pr-list"),
        ("POST", "/api/git/review/commit"),
        ("GET", "/api/plugins/demo/data"),
        ("GET", "/api/sessions/s1/messages"),
    ] {
        signed(path, &|| {
            let request = ProxyRequest {
                method: method.into(),
                path: path.into(),
                ..Default::default()
            };
            let status = client.forward(&request).unwrap().status;
            assert!(!matches!(status, 401 | 403), "{path}: {status}");
        });
    }
    for (socket, plugin) in [("host-terminal", None), ("plugin", Some("demo"))] {
        signed(socket, &|| {
            let request = ScopedWsTicketRequest {
                socket: socket.into(),
                plugin: plugin.map(str::to_owned),
                ..Default::default()
            };
            let ticket = client.mint_scoped_ws_ticket_outcome(&request).unwrap();
            assert!(matches!(ticket, ScopedWsTicket::Issued(_)), "{socket}");
        });
    }
    signed("voice settings", &|| {
        assert!(crate::voice::check_voice_ready(&c).is_ok());
    });
    signed("transcription", &|| {
        let heard = crate::voice::transcribe_wav(&c, b"RIFF0000WAVEfmt ", None);
        assert!(heard.is_ok(), "{heard:?}");
    });
    signed("link preview", &|| {
        use crate::link_previews::{LinkPreviewClient, LinkPreviewError, parse_github_pr_url};
        let pr = parse_github_pr_url("https://github.com/o/r/pull/1").unwrap();
        let shown = block(LinkPreviewClient::new().unwrap().fetch_github_pr(&c, &pr));
        assert!(!matches!(shown, Err(LinkPreviewError::Unauthorized)));
    });
    // A socket gets the other kind of ticket.
    let socket = crate::ws_tunnel::open_upstream_ws_async(&c, "/api/ws", None, &[]);
    assert!(block(socket).is_ok());
    assert_eq!(lab.count("ticket interactive None"), 1);
    no_secret_in_arguments(&lab);
}

#[test]
fn a_repeated_read_is_conditional_although_its_ticket_is_new() {
    let lab = Lab::new();
    let url = lab.open();
    block(ready(&url)).unwrap();
    let client = HttpProxyClient::new(conn(&url)).unwrap();
    let request = ProxyRequest {
        method: "GET".into(),
        path: "/api/sessions".into(),
        ..Default::default()
    };
    let first = client.forward_conditional(&request).unwrap();
    let again = client.forward_conditional(&request).unwrap();
    assert!(!first.not_modified && again.not_modified);
    assert!(
        first.reply.is_some() && first.reply == again.reply,
        "one stored reply"
    );
    assert_eq!(first.response.body, again.response.body);
    assert_eq!(lab.count("ticket native-http"), 2);
}

#[test]
fn another_machines_chats_open_the_tunnel_once_and_are_signed() {
    let lab = Lab::new();
    let url = lab.open();
    assert!(lab.left().is_empty(), "listing the machine runs nothing");
    for reads in 1..=2 {
        ready_blocking(&url).unwrap();
        assert_eq!(get(&url, "/api/sessions"), Ok(200));
        assert_eq!(lab.count("ticket native-http"), reads);
    }
    assert_eq!(ready_blocking("http://127.0.0.1:9"), Ok(()), "not over SSH");
}

#[test]
fn leaving_ends_ssh_and_keeps_the_gateway() {
    let lab = Lab::new();
    let url = lab.open();
    let (_tx, rx) = dial(&url).unwrap();
    assert!(!lab.left().is_empty());
    keep_only(Some(&url));
    assert_eq!(get(&url, "/api/sessions"), Ok(200), "still ours");
    keep_only(None);
    lost(&rx);
    assert!(lab.settled(), "{:?}", lab.left());
    assert!(alive(&lab.gateway_pid()));
    assert!(get(&url, "/api/sessions").is_err());
    let log = lab.read("log");
    let at = log.find("ControlPath=").unwrap() + "ControlPath=".len();
    let socket = Path::new(log[at..].split('\'').next().unwrap());
    assert!(until(|| !socket.parent().unwrap().exists()));
}

#[test]
fn quitting_ends_everything_even_while_connecting() {
    let lab = Lab::new();
    let url = lab.open();
    let _open = dial(&url).unwrap();
    shutdown();
    assert!(lab.left().is_empty(), "{:?}", lab.left());
    assert!(alive(&lab.gateway_pid()));
    let url = lab.open();
    lab.put("hang", "");
    let job = std::thread::spawn(move || block(ready(&url)));
    assert!(until(|| !lab.left().is_empty()));
    let began = std::time::Instant::now();
    shutdown();
    assert!(began.elapsed() < Duration::from_secs(4));
    assert!(lab.settled(), "{:?}", lab.left());
    assert!(job.join().unwrap().is_err());
}

#[test]
fn cancelling_stops_a_login_at_once() {
    let lab = Lab::new();
    let url = lab.open();
    lab.put("hang", "");
    let (tx, rx) = crate::transport::start(|| {});
    assert!(tx.send(Cmd::Connect(conn(&url))).is_ok());
    assert!(until(|| !lab.left().is_empty()));
    assert!(tx.send(Cmd::Disconnect).is_ok());
    lost(&rx);
    assert!(lab.settled(), "{:?}", lab.left());
}

#[test]
fn every_failure_gives_its_own_reason() {
    let lab = Lab::new();
    let url = lab.open();
    let why = |file: &str, body: &str| {
        lab.put(file, body);
        let e = dial(&url).map(|_| ()).unwrap_err();
        lab.remove(file);
        assert!(lab.settled(), "{file}: {:?}", lab.left());
        (crate::transport::retryable_disconnect(&e), e)
    };
    let changed =
        "@ WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED! @\nHost key verification failed.";
    for (text, kind, again) in [
        (changed, "host-key-changed", false),
        (
            "demo@box: Permission denied (publickey).",
            "auth-failed",
            false,
        ),
        (
            "# Tailscale SSH requires an additional check.",
            "interactive-auth",
            false,
        ),
        (
            "ssh: connect to host box port 22: No route to host",
            "unreachable",
            true,
        ),
    ] {
        let (retry, e) = why("fail", text);
        assert!(e.starts_with(&format!("{kind} at demo@box")), "{e}");
        assert_eq!(retry, again, "{kind}");
    }
    let (_, e) = why("fail", "ssh: Could not resolve demo@box:hunter2");
    assert!(!e.contains("hunter2"), "{e}");
    let (retry, e) = why("refuse", "gateway blocked: another install owns it");
    assert!(e.contains("gateway-attach-refused") && e.contains("another install"));
    assert!(!retry);
    let (retry, e) = why("absent", "still starting");
    assert!(e.contains("gateway-attach-retry") && retry);
    let (_, e) = why("noport", "9");
    assert!(e.contains("port-in-use"), "{e}");
    // Hermes missing, then too old for either way of connecting.
    let mut gone = lab.machine("m");
    gone.target.hermes_path = "/nope/hermes".into();
    open_with(gone, quick(), true).unwrap();
    let e = dial(&url).map(|_| ()).unwrap_err();
    assert!(e.contains("bad-hermes-path"), "{e}");
    lab.open();
    lab.put("older", "");
    let (retry, e) = why("old", "");
    assert!(e.contains("update-required") && !retry, "{e}");
    let none = Machine {
        settings: uses(&lab.dir, lab.dir.join("none")),
        ..lab.machine("m")
    };
    open_with(none, quick(), true).unwrap();
    assert!(dial(&url).map(|_| ()).unwrap_err().contains("no-client"));
}

#[test]
fn a_slow_machine_times_out_and_never_gets_a_second_hermes() {
    let lab = Lab::new();
    let s = Duration::from_millis;
    let limits = Limits {
        connect: s(1),
        probe: s(500),
        ..quick()
    };
    let url = open_with(lab.machine("m"), limits, true).unwrap();
    lab.put("hang", "");
    assert!(block(ready(&url)).unwrap_err().starts_with("timeout"));
    lab.remove("hang");
    assert!(retryable(&block(async {
        lab.put("hang", "");
        let e = ready(&url).await.unwrap_err();
        lab.remove("hang");
        e
    })));
}

#[test]
fn a_hermes_that_hangs_is_not_taken_for_an_old_one() {
    let lab = Lab::new();
    lab.put("slow", "");
    let limits = Limits {
        probe: Duration::from_millis(500),
        ..quick()
    };
    let url = open_with(lab.machine("m"), limits, true).unwrap();
    let e = block(ready(&url)).unwrap_err();
    assert!(e.starts_with("gateway-probe-indeterminate"), "{e}");
    assert!(retryable(&e));
    assert_eq!(lab.count("--isolated") + lab.count("gateway started"), 0);
    // The hung command is stopped there too, not only its ssh.
    assert!(lab.settled(), "{:?}", lab.left());
}

#[test]
fn a_taken_port_is_tried_again() {
    let lab = Lab::new();
    lab.put("noport", "2");
    dial(&lab.open()).unwrap();
}

#[test]
fn after_sleep_a_half_open_tunnel_is_replaced() {
    let lab = Lab::new();
    let url = lab.open();
    dial(&url).unwrap();
    assert_eq!(lab.count("login demo@box"), 1);
    // Keep the old forward and command frozen through both probes. The fake
    // logs a new login before its commands need the tunnel to thaw.
    lab.put("frozen", "");
    std::thread::scope(|scope| {
        let wake = scope.spawn(|| dial(&url).map(drop));
        let started = until(|| lab.count("login demo@box") == 2);
        // Release even on timeout, but never let that turn a late login green.
        lab.remove("frozen");
        wake.join().unwrap().unwrap();
        assert!(started, "no replacement login while frozen");
    });
    assert_eq!(lab.count("login demo@box"), 2);
    assert_eq!(lab.count("gateway started"), 1, "the same gateway");
    assert!(
        until(|| lab.count("master ended") == 1),
        "no old login stays"
    );
    assert_eq!(get(&url, "/api/sessions"), Ok(200));
}

#[test]
fn a_restarted_gateway_is_found_without_a_new_login() {
    let lab = Lab::new();
    let url = lab.open();
    let (_tx, rx) = dial(&url).unwrap();
    let pid = lab.gateway_pid();
    Command::new("kill").args(["-9", &pid]).status().unwrap();
    assert!(crate::transport::retryable_disconnect(&lost(&rx)));
    assert!(until(|| !alive(&pid)));
    dial(&url).unwrap();
    assert_eq!(lab.count("login demo@box"), 1);
    assert_eq!(lab.count("gateway started"), 2);
}

#[test]
fn an_older_hermes_gets_a_private_server_that_ends_with_us() {
    let lab = Lab::new();
    lab.put("old", "");
    let url = lab.open();
    let (_tx, rx) = dial(&url).unwrap();
    assert_eq!(get(&url, "/api/sessions"), Ok(200));
    let folder = lab
        .dir
        .join("home/.hermes/desktop-ssh/0123456789abcdef0123456789abcdef");
    let record = std::fs::read_to_string(folder.join("backend.lock.json")).unwrap();
    let record: serde_json::Value = serde_json::from_str(&record).unwrap();
    let token = folder.join(format!("{}.token", record["spawnNonce"].as_str().unwrap()));
    let token = std::fs::read_to_string(token).unwrap();
    assert_eq!(token.len(), 64);
    assert!(!lab.read("log").contains(&token), "never an argument");
    assert!(!record.to_string().contains(&token));
    // Losing the login does not start a second one.
    let entry = find(&url).unwrap();
    lock(&entry.tunnel).take();
    lost(&rx);
    dial(&url).unwrap();
    assert_eq!(lab.count("private started"), 1);
    keep_only(None);
    assert!(until(|| lab.count("private ended") == 1));
    assert!(lab.settled(), "{:?}", lab.left());
    assert!(until(|| !folder.join("backend.lock.json").exists()));
}

#[test]
fn a_private_server_respects_other_owners_and_updates() {
    let lab = Lab::new();
    lab.put("old", "");
    let url = lab.open();
    let folder = "home/.hermes/desktop-ssh/0123456789abcdef0123456789abcdef";
    std::fs::create_dir_all(lab.dir.join(folder)).unwrap();
    let record = format!("{folder}/backend.lock.json");
    lab.put(&record, "{\"schemaVersion\": 9}");
    let e = block(ready(&url)).unwrap_err();
    assert!(e.starts_with("remote-lockfile-skew"), "{e}");
    assert_eq!(lab.read(&record), "{\"schemaVersion\": 9}");
    lab.remove(&record);
    // A record that points at a process of someone else never gets it killed.
    let mut victim = Command::new("sleep").arg("60").spawn().unwrap();
    lab.put(&record, &format!(
        "{{\"schemaVersion\":2,\"ownershipId\":\"0123456789abcdef0123456789abcdef\",\"pid\":{},\"port\":1,\"spawnNonce\":\"0123456789abcdef\"}}",
        victim.id()
    ));
    block(ready(&url)).unwrap();
    assert!(victim.try_wait().unwrap().is_none());
    victim.kill().unwrap();
    victim.wait().unwrap();
    keep_only(None);
    assert!(lab.settled(), "{:?}", lab.left());
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    let marker = format!("{}\n{}\n", std::process::id(), now.unwrap().as_secs());
    lab.put("home/.hermes/.hermes-update-in-progress", &marker);
    let e = block(ready(&url)).unwrap_err();
    assert!(e.starts_with("update-in-progress"), "{e}");
    lab.put("home/.hermes/.hermes-update-in-progress", "999999999\n1\n");
    block(ready(&url)).unwrap();
}

#[test]
fn a_missing_profile_and_a_cancel_leave_no_private_server() {
    let lab = Lab::new();
    lab.put("old", "");
    let ghost = Machine {
        profile: "ghost".into(),
        ..lab.machine("m")
    };
    let url = open_with(ghost, quick(), true).unwrap();
    let e = block(ready(&url)).unwrap_err();
    assert!(e.starts_with("remote-profile-missing"), "{e}");
    assert!(lab.settled(), "{:?}", lab.left());
    // Cancelled before the server said it is ready.
    lab.put("stuck", "");
    let url = lab.open();
    let job = std::thread::spawn(move || block(ready(&url)));
    assert!(until(|| lab.count("private started") == 1));
    keep_only(None);
    assert!(job.join().unwrap().is_err());
    assert!(until(|| lab.count("private ended") == 1));
    assert!(lab.settled(), "{:?}", lab.left());
}

/// The server has said that it is ready, so nothing over there watches the
/// connection any more: ending it is up to this side.
#[test]
fn a_cancel_after_the_private_server_is_ready_ends_only_that_server() {
    for quit in [false, true] {
        let lab = Lab::new();
        lab.put("old", "");
        lab.put("slowport", "");
        let url = lab.open();
        let job = std::thread::spawn(move || block(ready(&url)));
        assert!(until(|| lab.count("'-O', 'forward'") == 1));
        assert_eq!(lab.count("private started"), 1);
        if quit {
            shutdown()
        } else {
            keep_only(None)
        }
        assert!(job.join().unwrap().is_err());
        assert!(until(|| lab.count("private ended") == 1), "quit: {quit}");
        assert!(lab.settled(), "{:?}", lab.left());
    }
}

/// The sidebar reads another machine from a worker thread. Connecting to a different one, or
/// quitting, ends that attempt and what it started.
#[test]
fn a_sidebar_read_that_is_cancelled_leaves_no_private_server() {
    for quit in [false, true] {
        let lab = Lab::new();
        lab.put("old", "");
        lab.put("slowport", "");
        let url = lab.open();
        let other = open_with(lab.machine("other"), quick(), true).unwrap();
        let job = std::thread::spawn(move || ready_blocking(&url));
        assert!(until(|| lab.count("'-O', 'forward'") == 1));
        if quit {
            shutdown()
        } else {
            keep_only(Some(&other))
        }
        assert!(job.join().unwrap().is_err());
        assert!(until(|| lab.count("private ended") == 1), "quit: {quit}");
        assert!(lab.settled(), "{:?}", lab.left());
    }
}

#[test]
fn a_cancel_before_the_private_server_starts_leaves_none() {
    let lab = Lab::new();
    lab.put("old", "");
    lab.put("slowhelp", "");
    lab.put("stuck", "");
    let url = lab.open();
    let job = std::thread::spawn(move || block(ready(&url)));
    assert!(until(|| lab.count("hermes serve --help") == 1));
    keep_only(None);
    assert!(job.join().unwrap().is_err());
    // Over there the command goes on for a moment, and then sees it.
    std::thread::sleep(Duration::from_secs(3));
    assert!(lab.settled(), "{:?}", lab.left());
}

#[test]
fn a_cancelled_reconnect_ends_the_private_server_it_had() {
    let lab = Lab::new();
    lab.put("old", "");
    let limits = Limits {
        probe: Duration::from_millis(500),
        ..quick()
    };
    let url = open_with(lab.machine("m"), limits, true).unwrap();
    block(ready(&url)).unwrap();
    lock(&find(&url).unwrap().tunnel).take();
    lab.put("slow", "");
    let job = std::thread::spawn(move || block(ready(&url)));
    assert!(until(|| lab.count("hermes gateway tickets --probe") == 2));
    assert_eq!(lab.count("private ended"), 0, "kept for a reconnect");
    keep_only(None);
    assert!(job.join().unwrap().is_err());
    assert!(until(|| lab.count("private ended") == 1));
    assert!(lab.settled(), "{:?}", lab.left());
}

#[test]
fn stopping_an_old_server_leaves_a_newer_one_alone() {
    let lab = Lab::new();
    lab.put("old", "");
    let url = lab.open();
    block(ready(&url)).unwrap();
    let tunnel = lock(&find(&url).unwrap().tunnel).clone().unwrap();
    let owner = lab.machine("m").owner;
    block(serve::stop(&tunnel.link, &owner, "an earlier token"));
    assert_eq!(lab.count("private ended"), 0);
    let Login::Token(token) = &tunnel.login else {
        panic!("a private server has a token");
    };
    block(serve::stop(&tunnel.link, &owner, token));
    assert_eq!(lab.count("private ended"), 1);
}

#[test]
fn without_a_shared_login_the_tunnel_is_its_own_program() {
    let lab = Lab::new();
    let url = open_with(lab.machine("m"), quick(), false).unwrap();
    dial(&url).unwrap();
    assert_eq!(get(&url, "/api/sessions"), Ok(200));
    assert_eq!(lab.count("ControlPath"), 0);
    keep_only(None);
    assert!(lab.settled(), "{:?}", lab.left());
    lab.put("noport", "1");
    dial(&url).unwrap();
}

#[path = "config_tests.rs"]
mod config;
#[path = "leftovers_tests.rs"]
mod left_behind;
#[path = "sshd_tests.rs"]
mod sshd;
