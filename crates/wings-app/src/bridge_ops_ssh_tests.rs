//! The SSH test against a fake `ssh` program. No real host is contacted.
use super::*;
use crate::install_test_guards;
use crate::upstream::GatewayPortalUpstream;

fn target(host: &str, user: &str) -> Result<SshTarget, &'static str> {
    SshTarget::new(host, user, None, "", "")
}

#[test]
fn hostile_names_are_refused_before_ssh_starts() {
    for host in [
        "-oProxyCommand=touch /tmp/x",
        "box;id",
        "box$(id)",
        "box`id`",
        "box|id",
        "box id",
        "box\nid",
        "a@-oProxyCommand=x",
        "box%h",
    ] {
        assert_eq!(target(host, ""), Err("bad-host"), "{host}");
    }
    for user in ["-l", "root;id", "ro ot", "$(id)", "a\nb"] {
        assert_eq!(target("box", user), Err("bad-host"), "{user}");
    }
    assert_eq!(target("  ", ""), Err("host-required"));
    for port in [0, 65_536, 1 << 40] {
        let got = SshTarget::new("box", "", Some(port), "", "");
        assert_eq!(got, Err("bad-port"));
    }
    assert_eq!(target("box:notaport", ""), Err("bad-port"));
    let key = SshTarget::new("box", "", None, "-oProxyCommand=x", "");
    assert_eq!(key, Err("bad-key-path"));
    for path in ["a\nb", "-x", "hermes; id", "$(id)"] {
        let path = SshTarget::new("box", "", None, "", path);
        assert_eq!(path, Err("bad-hermes-path"));
    }
}

#[test]
fn pasted_forms_parse_and_ssh_runs_without_prompts() {
    let full = target("ssh demo@box.example.test:2222", "").unwrap();
    assert_eq!((&*full.host, &*full.user), ("box.example.test", "demo"));
    assert_eq!(full.port, Some(2222));
    let v6 = target("[fe80::1]:22", "demo").unwrap();
    assert_eq!((&*v6.host, v6.port), ("fe80::1", Some(22)));
    let args = args(
        &SshTarget::new("box", "demo", Some(2222), "~/.ssh/id_demo", "").unwrap(),
        CONNECT,
    );
    for opt in [
        "BatchMode=yes",
        "StrictHostKeyChecking=accept-new",
        "ConnectTimeout=15",
    ] {
        assert!(args.iter().any(|a| a == opt), "{opt}");
    }
    let end = args.iter().position(|a| a == "--").unwrap();
    assert_eq!(args[end + 1], "demo@box");
    assert_eq!(args.len(), end + 3, "one remote command, nothing after it");
}

#[test]
fn the_page_gets_the_reason_through_the_bridge() {
    install_test_guards();
    let up = GatewayPortalUpstream::offline();
    let test = |form: Value| {
        up.handle_bridge_call("testConnectionConfig", &[form])
            .unwrap()
    };
    let out = test(json!({ "mode": "ssh", "sshHost": "box;id" }));
    assert_eq!(out["reachable"], false);
    assert_eq!(out["error"], copy::SSH_BAD_HOST);
    let out = test(json!({ "mode": "ssh", "sshHost": "box" }));
    assert_eq!(out["error"], copy::ISOLATED);
}

#[test]
fn ssh_errors_map_to_hermes_desktop_kinds() {
    for (stderr, kind) in [
        (
            "@@@ WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED! @@@",
            "host-key-changed",
        ),
        ("Host key verification failed.", "host-key-changed"),
        ("demo@box: Permission denied (publickey).", "auth-failed"),
        (
            "connect to host box port 22: Permission denied",
            "unreachable",
        ),
        (
            "connect to host box port 22: Connection refused",
            "unreachable",
        ),
        (
            "ssh: Could not resolve hostname box: Name or service not known",
            "unreachable",
        ),
        (
            "# Tailscale SSH requires an additional check.",
            "interactive-auth",
        ),
        ("something else", "unknown"),
    ] {
        assert_eq!(classify(stderr), kind, "{stderr}");
    }
}

#[cfg(unix)]
mod fake {
    use super::*;
    use crate::upstream::bridge_ops::cloud::tests::unique_dir;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;

    struct Lab(PathBuf);
    impl Drop for Lab {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    impl Lab {
        fn new() -> Self {
            let dir = unique_dir("ssh");
            std::fs::create_dir_all(dir.join("home/.local/bin")).unwrap();
            Self(dir)
        }
        fn script(&self, name: &str, body: &str) -> PathBuf {
            let path = self.0.join(name);
            std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            path
        }
        /// An `ssh` that runs the remote command here, in a fake home folder.
        fn remote(&self) -> PathBuf {
            let home = self.0.join("home").display().to_string();
            let body = format!(
                "for a; do last=$a; done\ncd '{home}' || exit 9\nHOME='{home}' PATH=/usr/bin:/bin exec sh -c \"$last\""
            );
            self.script("ssh", &body)
        }
        fn test(&self, ssh: &Path, hermes_path: &str) -> Value {
            let t = SshTarget::new("box", "demo", None, "", hermes_path).unwrap();
            run_with(ssh, &t, CONNECT, PROBE_TIME)
        }
    }
    const HERMES: &str = "case \"$1\" in --version) echo 'Hermes Agent v1.2.3'; echo more ;;\nserve) echo '--ssh-session-token-file --ssh-owner-nonce' ;; esac";

    #[test]
    fn finds_hermes_checks_support_and_survives_odd_paths() {
        let lab = Lab::new();
        let ssh = lab.remote();
        lab.script("home/.local/bin/hermes", HERMES);
        let ok = lab.test(&ssh, "~/.local/bin/hermes");
        assert_eq!(ok["reachable"], true, "{ok}");
        assert_eq!(ok["remoteHermesVersion"], "Hermes Agent v1.2.3");
        assert_eq!(ok["host"], "demo@box");
        // Quotes, spaces, backslashes and shell syntax in the path stay one word.
        let odd = "it's $(touch pwned) \\ `id`";
        lab.script(&format!("home/{odd}"), HERMES);
        let out = lab.test(&ssh, &format!("~/{odd}"));
        assert_eq!(out["reachable"], true, "{out}");
        assert!(!lab.0.join("home/pwned").exists());
        let gone = lab.test(&ssh, "/nope/hermes");
        assert_eq!(gone["error"], copy::SSH_BAD_HERMES_PATH);
        lab.script("home/.local/bin/hermes", "echo old");
        let old = lab.test(&ssh, "~/.local/bin/hermes");
        assert_eq!(old["sshError"], "update-required");
    }

    #[test]
    fn failures_and_timeouts_are_never_reported_as_reachable() {
        let lab = Lab::new();
        let denied = lab.script(
            "ssh",
            "echo 'demo@box: Permission denied (publickey).' >&2; exit 255",
        );
        let out = lab.test(&denied, "");
        assert_eq!(out["reachable"], false);
        assert_eq!(out["sshError"], "auth-failed");
        let other = lab.script("ssh", "echo \"'sh' is not recognized\" >&2; exit 1");
        let out = lab.test(&other, "");
        assert_eq!(out["sshError"], "unsupported-platform");
        let out = lab.test(&lab.0.join("none"), "");
        assert_eq!(out["error"], copy::SSH_NO_CLIENT);
        let count = lab.0.join("count");
        let body = format!("echo x >> '{}'\nexec sleep 30", count.display());
        let hang = lab.script("ssh", &body);
        let t = target("box", "").unwrap();
        let out = run_with(&hang, &t, Duration::ZERO, Duration::from_millis(300));
        assert_eq!(out["sshError"], "timeout");
        assert_eq!(std::fs::read_to_string(count).unwrap().lines().count(), 2);
    }
}
