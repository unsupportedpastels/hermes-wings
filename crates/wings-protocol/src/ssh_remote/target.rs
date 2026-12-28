//! What to connect to: strict checks on every value the user typed, and the
//! `ssh` options every run shares. No value ever reaches a local shell.

use std::path::PathBuf;

/// Why a run failed, by Hermes Desktop's error kind. `detail` is `ssh`'s own
/// output or the remote gateway's own words, with secrets removed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    pub kind: &'static str,
    pub detail: String,
}
impl Failure {
    pub fn new(kind: &'static str, detail: &str) -> Self {
        // Also hides a password typed as `user@host:password`.
        let clean = crate::core::Client::redact_credential_shapes(detail.trim());
        let detail = clean.chars().take(600).collect();
        Self { kind, detail }
    }
    /// Worth trying again by itself. The user must act on every other kind.
    pub fn retryable(&self) -> bool {
        matches!(
            self.kind,
            "unreachable"
                | "timeout"
                | "unknown"
                | "gateway-probe-indeterminate"
                | "gateway-attach-retry"
                | "gateway-changed"
                | "gateway-silent"
                | "update-in-progress"
        )
    }
}

/// Sorts `ssh`'s error output. Order matters, as in Hermes Desktop.
pub fn classify(stderr: &str) -> &'static str {
    let t = stderr.to_ascii_lowercase();
    let any = |list: &[&str]| list.iter().any(|s| t.contains(s));
    if any(&[
        "remote host identification has changed",
        "host key verification failed",
        "offending ",
    ]) {
        "host-key-changed"
    } else if any(&["requires an additional check", "to authenticate, visit:"]) {
        "interactive-auth"
    } else if any(&[
        "permission denied (",
        "permission denied,",
        "too many authentication failures",
    ]) {
        "auth-failed"
    } else if any(&[
        "connect to host ",
        "could not resolve hostname",
        "connection refused",
        "connection timed out",
        "no route to host",
        "network is unreachable",
        "operation timed out",
    ]) {
        "unreachable"
    } else if any(&["permission denied", "no matching host key", "publickey"]) {
        "auth-failed"
    } else {
        "unknown"
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SshTarget {
    pub host: String,
    pub user: String,
    pub port: Option<u16>,
    pub key_path: String,
    pub hermes_path: String,
}
impl SshTarget {
    /// Understands a pasted `ssh user@host:port`. Errors are failure kinds.
    pub fn new(
        raw_host: &str,
        user: &str,
        port: Option<u64>,
        key_path: &str,
        hermes_path: &str,
    ) -> Result<Self, &'static str> {
        let mut host = raw_host.trim();
        if host
            .get(..4)
            .is_some_and(|p| p.eq_ignore_ascii_case("ssh "))
        {
            host = host[4..].trim();
        }
        let (mut user, mut port) = (user.trim(), port);
        if let Some((u, h)) = host.rsplit_once('@') {
            user = if user.is_empty() { u } else { user };
            host = h;
        }
        let mut inline = None;
        if let Some((h, rest)) = host.strip_prefix('[').and_then(|h| h.split_once(']')) {
            (host, inline) = (h, rest.strip_prefix(':'));
        } else if host.matches(':').count() == 1
            && let Some((h, p)) = host.split_once(':')
        {
            (host, inline) = (h, Some(p));
        }
        if let Some(p) = inline {
            port = port.or(Some(p.parse().unwrap_or(0)));
        }
        if host.is_empty() {
            return Err("host-required");
        }
        let ok = |s: &str, extra: &str| {
            let good = |c: char| c.is_ascii_alphanumeric() || extra.contains(c);
            s.len() <= 255 && !s.starts_with('-') && s.chars().all(good)
        };
        if !ok(host, "._:-") || !ok(user, "._+@\\-") {
            return Err("bad-host");
        }
        let port = match port.map(u16::try_from) {
            None => None,
            Some(Ok(p)) if p > 0 => Some(p),
            Some(_) => return Err("bad-port"),
        };
        let bad = |s: &str| s.len() > 1024 || s.starts_with('-') || s.chars().any(char::is_control);
        let (key_path, hermes_path) = (key_path.trim(), hermes_path.trim());
        if bad(key_path) {
            return Err("bad-key-path");
        }
        let rooted = hermes_path.starts_with('/') || hermes_path.starts_with("~/");
        if bad(hermes_path) || !(hermes_path.is_empty() || rooted) {
            return Err("bad-hermes-path");
        }
        Ok(Self {
            host: host.into(),
            user: user.into(),
            port,
            key_path: key_path.into(),
            hermes_path: hermes_path.into(),
        })
    }
    pub fn display(&self) -> String {
        if self.user.is_empty() {
            self.host.clone()
        } else {
            format!("{}@{}", self.user, self.host)
        }
    }
    /// The name `known_hosts` has for it, ready for `ssh-keygen -R`.
    pub fn known_host(&self) -> String {
        match self.port {
            None | Some(22) => self.host.clone(),
            Some(port) => format!("'[{}]:{port}'", self.host),
        }
    }
    /// Port, key, then `--` so nothing after it can be read as an option.
    pub fn destination(&self) -> Vec<String> {
        let mut args: Vec<String> = Vec::new();
        if let Some(p) = self.port.filter(|p| *p != 22) {
            args.extend(["-p".into(), p.to_string()]);
        }
        if !self.key_path.is_empty() {
            args.extend(["-i".into(), self.key_path.clone()]);
        }
        args.extend(["--".into(), self.display()]);
        args
    }
}

/// Options for every run. `BatchMode` means `ssh` never asks: a key that needs
/// a passphrase fails at once. A new host key is stored; a changed one refuses.
pub fn base_options(connect_secs: u64) -> Vec<String> {
    let connect = format!("ConnectTimeout={}", connect_secs.max(1));
    [
        "BatchMode=yes",
        "StrictHostKeyChecking=accept-new",
        &connect,
        "ServerAliveInterval=15",
        "ServerAliveCountMax=3",
        "TCPKeepAlive=yes",
    ]
    .into_iter()
    .flat_map(|o| ["-o".to_owned(), o.to_owned()])
    .collect()
}

/// Quotes for the login shell on the remote side; fish and POSIX shells agree.
pub fn quote(value: &str) -> String {
    let mut out = String::from("'");
    for c in value.chars() {
        match c {
            '\'' => out.push_str("'\\''"),
            '\\' => out.push_str("'\\\\'"),
            c => out.push(c),
        }
    }
    out.push('\'');
    out
}

/// The system `ssh`. On Windows the one that ships with it, when present.
pub fn ssh_binary() -> PathBuf {
    let root = std::env::var_os("SystemRoot").filter(|_| cfg!(windows));
    let inbox = root.map(|r| PathBuf::from(r).join("System32/OpenSSH/ssh.exe"));
    inbox
        .filter(|p| p.is_file())
        .unwrap_or_else(|| "ssh".into())
}
