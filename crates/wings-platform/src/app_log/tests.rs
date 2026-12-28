use super::*;

fn fresh_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("wings-app-log-{tag}-{}", uuid::Uuid::new_v4()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

#[cfg(unix)]
fn mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::symlink_metadata(path)
        .unwrap()
        .permissions()
        .mode()
        & 0o777
}

// Synthetic secrets shaped like the ones Wings handles: a Portal OAuth bearer (JWT), a
// gateway session token in a query string, a one-time WebSocket ticket, a session cookie.
const BEARER: &str = "eyJhbG...ubHk";
const SESSION_TOKEN: &str = "hst_live_9f3c2a7d41be4e0c8a1f6b2d5e7c9a03";
const TICKET: &str = "tkt_6Yq2vP8sLm4XwZ1rN0bC7dE3";
const HOST: &str = "agent-7f3a.nousresearch.com";

fn secret_lines() -> Vec<String> {
    vec![
        format!("[gateway] connecting: wss://{HOST}/api/ws?token={SESSION_TOKEN}"),
        format!("[gateway] connecting: https://{HOST}/api/ws?ticket={TICKET}"),
        format!("[gateway] disconnected: Authorization: Bearer {BEARER}"),
        format!(
            "[gateway] disconnected: Sec-WebSocket-Protocol: hermes.v1, hermes-gateway-ticket.{TICKET}"
        ),
        format!("[gateway] disconnected: HTTP 401 for https://{HOST}/api/ws/ticket (cookie: ***"),
        format!(
            "[gateway] disconnected: Gateway closed the connection (code 4401: bad token {SESSION_TOKEN})"
        ),
        format!("[gateway] GET https://{HOST}/api/hermes/update/check?token={SESSION_TOKEN}"),
        format!("[gateway] connected {HOST}"),
    ]
}

fn assert_no_secret(contents: &str) {
    for needle in [
        BEARER,
        SESSION_TOKEN,
        TICKET,
        HOST,
        "nousresearch",
        "://",
        "?",
        "token=",
        "ticket=",
        "Authorization",
        "Bearer",
        "cookie",
        "Sec-WebSocket",
        "/api/",
    ] {
        assert!(
            !contents.contains(needle),
            "desktop.log must not contain {needle:?}: {contents:?}"
        );
    }
}

/// Set in the child run of the creation test, which runs under a permissive umask.
#[cfg(unix)]
const UMASK_CHILD_DIR: &str = "WINGS_APP_LOG_UMASK_CHILD_DIR";

#[cfg(unix)]
#[test]
fn app_log_startup_creates_desktop_log_owner_only() {
    if let Some(dir) = std::env::var_os(UMASK_CHILD_DIR) {
        // Child: create the folder and log under umask 002, plus a control file that shows
        // what a plain create gets under that umask.
        let dir = PathBuf::from(dir);
        record_startup_in(&dir).unwrap();
        std::fs::write(dir.join("control"), "").unwrap();
        return;
    }
    // The test wrapper may run with umask 077, which would hide a missing mode. Re-run this
    // test in a child process under umask 002 (a common desktop default).
    let root = fresh_dir("mode");
    std::fs::create_dir_all(&root).unwrap();
    let dir = root.join(CONFIG_FOLDER_NAME);
    let status = std::process::Command::new("sh")
        .arg("-c")
        .arg("umask 002 && exec \"$0\" \"$@\"")
        .arg(std::env::current_exe().unwrap())
        .args([
            "app_log::tests::app_log_startup_creates_desktop_log_owner_only",
            "--exact",
            "--test-threads=1",
        ])
        .env(UMASK_CHILD_DIR, &dir)
        .status()
        .unwrap();
    assert!(status.success(), "child run failed: {status}");
    assert_eq!(
        mode(&dir.join("control")),
        0o664,
        "the child ran under umask 002"
    );
    assert_eq!(
        mode(&log_path_in(&dir)),
        0o600,
        "desktop.log is created owner-only"
    );
    assert_eq!(mode(&dir), 0o700, "a folder Wings creates is owner-only");
    let _ = std::fs::remove_dir_all(root);
}

#[cfg(unix)]
#[test]
fn app_log_narrows_an_existing_world_readable_log_and_keeps_its_content() {
    use std::os::unix::fs::PermissionsExt;
    let dir = fresh_dir("narrow");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = log_path_in(&dir);
    std::fs::write(&path, "[hermes] desktop started (v0.0.1, linux)\n").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    append_line_in(&dir, "[gateway] connected").unwrap();
    assert_eq!(mode(&path), 0o600);
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "[hermes] desktop started (v0.0.1, linux)\n[gateway] connected\n"
    );
    assert_eq!(
        mode(&dir),
        0o755,
        "an existing folder keeps its permissions"
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[cfg(unix)]
#[test]
fn app_log_refuses_symlinks_and_non_regular_files() {
    use std::os::unix::fs::PermissionsExt;
    let dir = fresh_dir("symlink");
    std::fs::create_dir_all(&dir).unwrap();
    let log = log_path_in(&dir);

    // Live symlink: neither appended nor narrowed.
    let victim = dir.join("victim.txt");
    std::fs::write(&victim, "keep").unwrap();
    std::fs::set_permissions(&victim, std::fs::Permissions::from_mode(0o644)).unwrap();
    std::os::unix::fs::symlink(&victim, &log).unwrap();
    assert!(append_line_in(&dir, "boom").is_err());
    assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep");
    assert_eq!(mode(&victim), 0o644, "symlink target mode must stay 0644");
    std::fs::remove_file(&log).unwrap();

    // Dangling symlink: target must never be created.
    let missing = dir.join("missing.txt");
    std::os::unix::fs::symlink(&missing, &log).unwrap();
    assert!(append_line_in(&dir, "boom").is_err());
    assert!(
        std::fs::symlink_metadata(&missing).is_err(),
        "dangling symlink target must not be created"
    );
    std::fs::remove_file(&log).unwrap();

    // set_owner_only also refuses a symlink without narrowing its target.
    std::os::unix::fs::symlink(&victim, &log).unwrap();
    set_owner_only(&log);
    assert_eq!(mode(&victim), 0o644);
    std::fs::remove_file(&log).unwrap();

    // FIFO (named pipe) with no reader: refused immediately without blocking.
    let status = std::process::Command::new("mkfifo")
        .arg(&log)
        .status()
        .unwrap();
    assert!(status.success(), "mkfifo failed: {status}");
    assert!(append_line_in(&dir, "boom").is_err());
    std::fs::remove_file(&log).unwrap();

    // Directory at desktop.log: refused cleanly.
    std::fs::create_dir(&log).unwrap();
    assert!(append_line_in(&dir, "boom").is_err());
    assert!(
        std::fs::symlink_metadata(&log)
            .unwrap()
            .file_type()
            .is_dir()
    );

    let _ = std::fs::remove_dir_all(dir);
}

#[cfg(unix)]
#[test]
fn app_log_rotation_never_follows_or_wipes_via_oversized_symlink() {
    use std::os::unix::fs::PermissionsExt;
    for (tag, size) in [
        ("rot-sym", MAX_LOG_BYTES + 1),
        ("disc-sym", DISCARD_LOG_BYTES + 1),
    ] {
        let dir = fresh_dir(tag);
        std::fs::create_dir_all(&dir).unwrap();
        let backup = rotated_log_path_in(&dir, 1);
        std::fs::write(&backup, "keep-backup\n").unwrap();
        let target = dir.join("big-target.bin");
        let f = std::fs::File::create(&target).unwrap();
        f.set_len(size).unwrap();
        drop(f);
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o644)).unwrap();

        let log = log_path_in(&dir);
        std::os::unix::fs::symlink(&target, &log).unwrap();
        assert!(append_line_in(&dir, "x").is_err());
        assert!(
            std::fs::symlink_metadata(&log)
                .unwrap()
                .file_type()
                .is_symlink(),
            "{tag}: symlink must not be rotated or removed"
        );
        assert_eq!(
            std::fs::symlink_metadata(&target).unwrap().len(),
            size,
            "{tag}: target size untouched"
        );
        assert_eq!(mode(&target), 0o644, "{tag}: target mode untouched");
        assert_eq!(
            std::fs::read_to_string(&backup).unwrap(),
            "keep-backup\n",
            "{tag}: existing backups preserved"
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[cfg(unix)]
#[test]
fn app_log_open_flags_refuse_symlink_directly() {
    use std::os::unix::fs::OpenOptionsExt;
    let dir = fresh_dir("nofollow");
    std::fs::create_dir_all(&dir).unwrap();
    let victim = dir.join("victim.txt");
    std::fs::write(&victim, "keep").unwrap();
    let link = dir.join("link");
    std::os::unix::fs::symlink(&victim, &link).unwrap();
    if OPEN_NOFOLLOW_NONBLOCK != 0 {
        let opened = OpenOptions::new()
            .append(true)
            .custom_flags(OPEN_NOFOLLOW_NONBLOCK)
            .open(&link);
        assert!(opened.is_err(), "O_NOFOLLOW must refuse symlink at open(2)");
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn atomic_write_0600_rejects_nameless_paths_and_sets_modes() {
    assert!(atomic_write_0600(Path::new(""), b"x").is_err());
    assert!(atomic_write_0600(Path::new("/"), b"x").is_err());

    let root = fresh_dir("atomic");
    let nested = root.join("sub");
    let target = nested.join("state.json");
    atomic_write_0600(&target, b"{\"ok\":true}").unwrap();
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "{\"ok\":true}");
    #[cfg(unix)]
    {
        assert_eq!(mode(&nested), 0o700);
        assert_eq!(mode(&target), 0o600);
    }
    let _ = std::fs::remove_dir_all(root);
}

#[cfg(unix)]
#[test]
fn config_dir_with_honors_xdg_and_home_and_rejects_empty_or_relative() {
    let lookup = |xdg: Option<&str>, home: Option<&str>, hermes: Option<&str>| {
        let xdg = xdg.map(std::ffi::OsString::from);
        let home = home.map(std::ffi::OsString::from);
        let hermes = hermes.map(std::ffi::OsString::from);
        move |name: &str| match name {
            "XDG_CONFIG_HOME" => xdg.clone(),
            "HOME" => home.clone(),
            "HERMES_HOME" => hermes.clone(),
            _ => None,
        }
    };

    // Linux / BSD (macos = false).
    assert_eq!(
        config_dir_with(false, lookup(Some("/tmp/xdg"), Some("/tmp/home"), None)),
        Some(PathBuf::from("/tmp/xdg/hermes-wings"))
    );
    assert_eq!(
        config_dir_with(false, lookup(Some("/tmp/xdg"), Some(""), None)),
        Some(PathBuf::from("/tmp/xdg/hermes-wings"))
    );
    assert_eq!(
        config_dir_with(false, lookup(Some(""), Some("/tmp/home"), None)),
        Some(PathBuf::from("/tmp/home/.config/hermes-wings"))
    );
    assert_eq!(
        config_dir_with(false, lookup(Some("rel/xdg"), Some("/tmp/home"), None)),
        Some(PathBuf::from("/tmp/home/.config/hermes-wings"))
    );
    assert_eq!(
        config_dir_with(false, lookup(Some(""), Some(""), Some("/tmp/hermes"))),
        None
    );
    assert_eq!(config_dir_with(false, lookup(None, Some(""), None)), None);
    assert_eq!(
        config_dir_with(false, lookup(None, Some("rel"), None)),
        None
    );
    assert_eq!(config_dir_with(false, lookup(None, None, None)), None);
    // HERMES_HOME is the CLI/agent home and does not redirect Wings's OS config dir.
    assert_eq!(
        config_dir_with(false, lookup(None, Some("/tmp/home"), Some("/tmp/hermes"))),
        Some(PathBuf::from("/tmp/home/.config/hermes-wings"))
    );

    // macOS (macos = true): uses HOME/Library/Application Support and ignores XDG.
    assert_eq!(
        config_dir_with(true, lookup(Some("/tmp/xdg"), Some("/tmp/home"), None)),
        Some(PathBuf::from(
            "/tmp/home/Library/Application Support/hermes-wings"
        ))
    );
    assert_eq!(
        config_dir_with(true, lookup(Some("/tmp/xdg"), Some(""), None)),
        None
    );
    assert_eq!(config_dir_with(true, lookup(None, Some("rel"), None)), None);
    assert_eq!(config_dir_with(true, lookup(None, None, None)), None);
}

#[cfg(unix)]
const CONFIG_DIR_CHILD: &str = "WINGS_APP_LOG_CONFIG_DIR_CHILD";

#[cfg(unix)]
#[test]
fn config_dir_process_env_never_falls_back_to_real_home_on_empty_or_unset() {
    if std::env::var_os(CONFIG_DIR_CHILD).is_some() {
        let cfg = config_dir();
        assert_eq!(cfg, log_dir());
        match cfg {
            Some(p) => println!("\nSOME:{}", p.display()),
            None => println!("\nNONE"),
        }
        return;
    }

    let run = |xdg: Option<&str>, home: Option<&str>, hermes: Option<&str>| -> String {
        let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
        cmd.args([
            "app_log::tests::config_dir_process_env_never_falls_back_to_real_home_on_empty_or_unset",
            "--exact",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(CONFIG_DIR_CHILD, "1")
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("HOME")
        .env_remove("HERMES_HOME");
        if let Some(v) = xdg {
            cmd.env("XDG_CONFIG_HOME", v);
        }
        if let Some(v) = home {
            cmd.env("HOME", v);
        }
        if let Some(v) = hermes {
            cmd.env("HERMES_HOME", v);
        }
        let out = cmd.output().unwrap();
        assert!(out.status.success(), "child failed: {:?}", out);
        String::from_utf8(out.stdout)
            .unwrap()
            .lines()
            .find(|l| l.starts_with("SOME:") || *l == "NONE")
            .unwrap()
            .to_owned()
    };

    let root = fresh_dir("env");
    let xdg = root.join("xdg");
    let home = root.join("home");
    let hermes = root.join("hermes");
    let xdg_s = xdg.to_str().unwrap();
    let home_s = home.to_str().unwrap();
    let hermes_s = hermes.to_str().unwrap();

    assert_eq!(run(Some(""), Some(""), None), "NONE");
    assert_eq!(run(None, Some(""), None), "NONE");
    assert_eq!(run(None, Some("relative/home"), None), "NONE");
    assert_eq!(run(None, None, Some(hermes_s)), "NONE");

    if cfg!(target_os = "macos") {
        let expected = format!(
            "SOME:{}",
            home.join("Library/Application Support/hermes-wings")
                .display()
        );
        assert_eq!(run(Some(xdg_s), Some(home_s), Some(hermes_s)), expected);
        assert_eq!(run(Some(xdg_s), Some(""), None), "NONE");
    } else {
        assert_eq!(
            run(Some(xdg_s), Some(home_s), Some(hermes_s)),
            format!("SOME:{}", xdg.join(CONFIG_FOLDER_NAME).display())
        );
        assert_eq!(
            run(Some(xdg_s), Some(""), None),
            format!("SOME:{}", xdg.join(CONFIG_FOLDER_NAME).display())
        );
        assert_eq!(
            run(Some(""), Some(home_s), Some(hermes_s)),
            format!(
                "SOME:{}",
                home.join(".config").join(CONFIG_FOLDER_NAME).display()
            )
        );
        assert_eq!(
            run(Some("relative/xdg"), Some(home_s), None),
            format!(
                "SOME:{}",
                home.join(".config").join(CONFIG_FOLDER_NAME).display()
            )
        );
    }
}

#[test]
fn app_log_cap_constants_match_desktop() {
    assert_eq!(CONFIG_FOLDER_NAME, "hermes-wings");
    assert_eq!(KEYCHAIN_SERVICE_NAME, "hermes-wings");
    assert_eq!(MAX_LOG_BYTES, 10 * 1024 * 1024);
    assert_eq!(LOG_BACKUP_COUNT, 3);
    assert_eq!(DISCARD_LOG_BYTES, MAX_LOG_BYTES * 4);
}

#[test]
fn app_log_rotates_past_the_cap_into_desktop_log_1() {
    let dir = fresh_dir("cap");
    std::fs::create_dir_all(&dir).unwrap();
    let path = log_path_in(&dir);
    for n in 1..=LOG_BACKUP_COUNT {
        std::fs::write(rotated_log_path_in(&dir, n), format!("backup {n}\n")).unwrap();
    }
    std::fs::write(&path, vec![b'a'; (MAX_LOG_BYTES + 1) as usize]).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    }
    append_line_in(&dir, "x").unwrap();
    let backup = rotated_log_path_in(&dir, 1);
    assert_eq!(
        std::fs::metadata(&backup).unwrap().len(),
        MAX_LOG_BYTES + 1,
        "live -> .1"
    );
    assert_eq!(
        std::fs::read_to_string(rotated_log_path_in(&dir, 2)).unwrap(),
        "backup 1\n",
        ".1 -> .2"
    );
    assert_eq!(
        std::fs::read_to_string(rotated_log_path_in(&dir, 3)).unwrap(),
        "backup 2\n",
        ".2 -> .3; the old .3 is dropped"
    );
    assert!(!rotated_log_path_in(&dir, LOG_BACKUP_COUNT + 1).exists());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "x\n");
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 4);
    #[cfg(unix)]
    {
        for p in [&path, &backup] {
            assert_eq!(mode(p), 0o600, "{p:?}");
        }
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn app_log_cap_holds_across_many_appends() {
    let dir = fresh_dir("cap-holds");
    let line = "[gateway] disconnected: Gateway connection reset by peer";
    let path = log_path_in(&dir);
    let rounds = LOG_BACKUP_COUNT as usize + 2;
    for round in 0..rounds {
        append_line_in(&dir, line).unwrap();
        let f = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        f.set_len(MAX_LOG_BYTES - 1).unwrap();
        drop(f);
        for _ in 0..3 {
            append_line_in(&dir, line).unwrap();
        }
        assert!(
            rotated_log_path_in(&dir, 1).exists(),
            "round {round} rotated the live file"
        );
    }
    let limit = MAX_LOG_BYTES + line.len() as u64 + 1;
    let live = std::fs::metadata(&path).unwrap().len();
    assert!(live < limit, "live {live}");
    for n in 1..=LOG_BACKUP_COUNT {
        let size = std::fs::metadata(rotated_log_path_in(&dir, n))
            .unwrap()
            .len();
        assert!(size < limit, "backup {n}: {size}");
        assert!(
            size >= MAX_LOG_BYTES,
            "backup {n} is a rotated full log: {size}"
        );
    }
    assert_eq!(
        std::fs::read_dir(&dir).unwrap().count(),
        1 + LOG_BACKUP_COUNT as usize,
        "only desktop.log and desktop.log.1 .. desktop.log.3"
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn app_log_discards_a_runaway_log_like_desktop() {
    let dir = fresh_dir("discard");
    std::fs::create_dir_all(&dir).unwrap();
    let path = log_path_in(&dir);
    for n in 1..=LOG_BACKUP_COUNT {
        std::fs::write(rotated_log_path_in(&dir, n), format!("backup {n}\n")).unwrap();
    }
    let f = std::fs::File::create(&path).unwrap();
    f.set_len(DISCARD_LOG_BYTES + 1).unwrap();
    drop(f);
    append_line_in(&dir, "x").unwrap();
    for n in 1..=LOG_BACKUP_COUNT {
        assert!(
            !rotated_log_path_in(&dir, n).exists(),
            "desktop.log.{n} discarded"
        );
    }
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "x\n");
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn app_log_keeps_static_transport_reasons_and_close_codes() {
    for (input, expected) in [
        (
            "[gateway] connecting: Connecting to Hermes gateway",
            "[gateway] connecting: Connecting to Hermes gateway",
        ),
        ("[gateway] connected", "[gateway] connected"),
        (
            "[gateway] disconnected: Gateway TLS error",
            "[gateway] disconnected: Gateway TLS error",
        ),
        (
            "[gateway] disconnected: Gateway closed the connection (code 1011)",
            "[gateway] disconnected: Gateway closed the connection (code 1011)",
        ),
        ("[gateway] connecting: ", "[gateway] connecting"),
    ] {
        assert_eq!(connection_line_for_disk(input).as_deref(), Some(expected));
    }
}

#[test]
fn app_log_never_writes_urls_tokens_headers_or_query_strings() {
    let dir = fresh_dir("secrets");
    for line in secret_lines() {
        append_connection_line_in(&dir, &line).unwrap();
    }
    let contents = std::fs::read_to_string(log_path_in(&dir)).unwrap();
    assert_no_secret(&contents);
    assert_eq!(
        contents,
        format!(
            "[gateway] connecting: {WITHHELD_REASON}\n\
             [gateway] connecting: {WITHHELD_REASON}\n\
             [gateway] disconnected: {WITHHELD_REASON}\n\
             [gateway] disconnected: {WITHHELD_REASON}\n\
             [gateway] disconnected: {WITHHELD_REASON}\n\
             [gateway] disconnected: {WITHHELD_REASON}\n"
        ),
        "secret-bearing lines keep only the event kind; non-event lines are dropped"
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn app_log_keeps_static_connect_probe_and_signin_reasons_and_withholds_arbitrary_text() {
    let mut seen = std::collections::HashSet::new();
    for &reason in STATIC_REASONS {
        assert!(
            seen.insert(reason),
            "duplicate STATIC_REASONS entry: {reason}"
        );
        assert!(!reason.is_empty() && reason.trim() == reason, "{reason:?}");
        assert!(!reason.contains(['\n', '\r']), "{reason:?}");
        assert_no_secret(reason);
        let line = format!("[gateway] disconnected: {reason}");
        assert_eq!(
            connection_line_for_disk(&line).as_deref(),
            Some(line.as_str())
        );
    }

    for reason in [
        "Gateway did not negotiate hermes-gateway-v1",
        "Transport unavailable. Restart Hermes.",
        "The connection closed before your response was sent.",
        "Reconnecting to Hermes…",
        "Disconnected from gateway.",
        "Could not reach the gateway.",
        "This server requires an access token.",
        "Gateway probe did not complete.",
        "Could not start gateway probe worker.",
        "Could not start browser sign-in worker.",
        "Request timed out.",
        "Sign-in canceled.",
        "Browser sign-in was canceled.",
        "Browser sign-in timed out. Start sign-in again.",
        "Could not open the system browser for sign-in.",
        "This gateway does not advertise native_pkce. Cookie-only sign-in is not supported.",
        "Connection cancelled.",
        "This server requires sign-in, not a session token.",
    ] {
        let line = format!("[gateway] disconnected: {reason}");
        assert_eq!(
            connection_line_for_disk(&line).as_deref(),
            Some(line.as_str())
        );
    }

    for leaky in [
        format!("[gateway] disconnected: Could not reach the gateway. https://{HOST}"),
        format!("[gateway] disconnected: Sign-in canceled. token={SESSION_TOKEN}"),
        format!("[gateway] disconnected: {HOST}"),
        "[gateway] disconnected: 198.51.100.42".to_owned(),
        "[gateway] disconnected: /etc/passwd".to_owned(),
        "[gateway] disconnected: HTTP 502".to_owned(),
        "[gateway] disconnected: Sign-in failed: custom server text".to_owned(),
    ] {
        assert_eq!(
            connection_line_for_disk(&leaky).as_deref(),
            Some("[gateway] disconnected: reason not recorded"),
            "must withhold {leaky:?}"
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn app_log_open_sets_cloexec_on_created_and_existing_file() {
    use std::os::fd::AsRawFd;
    const O_CLOEXEC: u32 = 0o2_000_000;
    let has_cloexec = |file: &std::fs::File| -> bool {
        let info = std::fs::read_to_string(format!("/proc/self/fdinfo/{}", file.as_raw_fd()))
            .expect("read fdinfo");
        let flags = info
            .lines()
            .find_map(|line| line.strip_prefix("flags:"))
            .and_then(|rest| u32::from_str_radix(rest.trim(), 8).ok())
            .expect("parse fdinfo flags");
        flags & O_CLOEXEC != 0
    };
    let dir = fresh_dir("cloexec");
    std::fs::create_dir_all(&dir).unwrap();
    let path = log_path_in(&dir);
    let created = open_log_file(&path).unwrap();
    assert!(has_cloexec(&created), "newly created log fd needs CLOEXEC");
    drop(created);
    let reopened = open_log_file(&path).unwrap();
    assert!(has_cloexec(&reopened), "reopened log fd needs CLOEXEC");
    drop(reopened);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn app_log_sanitizes_control_chars_and_bounds_single_line_at_utf8_boundary() {
    let dir = fresh_dir("sanitize");
    let path = append_line_in(
        &dir,
        "ok\n[gateway] connected\r\0\x1b[31m\x7f\u{0085}\u{2028}end",
    )
    .unwrap();
    let written = std::fs::read_to_string(&path).unwrap();
    assert_eq!(written.lines().count(), 1, "must write exactly one line");
    assert!(written.ends_with('\n'));
    let body = written.strip_suffix('\n').unwrap();
    assert!(
        !body
            .chars()
            .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}')),
        "control chars must not reach disk: {body:?}"
    );
    assert!(body.starts_with("ok ") && body.ends_with(" end"));

    // Multi-byte UTF-8 line far past MAX_LOG_LINE_BYTES is truncated without splitting a char.
    let dir2 = fresh_dir("line-cap");
    let long = "é".repeat(MAX_LOG_LINE_BYTES);
    let path2 = append_line_in(&dir2, &long).unwrap();
    let written2 = std::fs::read_to_string(&path2).unwrap();
    let body2 = written2.strip_suffix('\n').unwrap();
    assert!(body2.len() <= MAX_LOG_LINE_BYTES);
    assert_eq!(body2.len(), MAX_LOG_LINE_BYTES - (MAX_LOG_LINE_BYTES % 2));
    let _ = std::fs::remove_dir_all(dir);
    let _ = std::fs::remove_dir_all(dir2);
}

#[cfg(unix)]
#[test]
fn app_log_refuses_symlinked_dir_and_narrows_shifted_backups() {
    use std::os::unix::fs::PermissionsExt;
    let root = fresh_dir("symdir");
    let real_target = root.join("target");
    let sym_dir = root.join("link");
    std::fs::create_dir_all(&real_target).unwrap();
    std::os::unix::fs::symlink(&real_target, &sym_dir).unwrap();

    // Both direct and trailing-slash symlinked directories are refused.
    assert!(append_line_in(&sym_dir, "nope").is_err());
    let mut with_slash = sym_dir.as_os_str().to_os_string();
    with_slash.push("/");
    assert!(append_line_in(Path::new(&with_slash), "nope").is_err());
    assert!(atomic_write_0600(&sym_dir.join("state.json"), b"nope").is_err());
    assert!(!log_path_in(&real_target).exists());
    assert!(!real_target.join("state.json").exists());

    // Rotation narrows pre-existing wide-mode .1 and .2 backups as well as the new .1.
    let dir = fresh_dir("rot-mode");
    std::fs::create_dir_all(&dir).unwrap();
    for n in 1..=2 {
        let p = rotated_log_path_in(&dir, n);
        std::fs::write(&p, format!("old {n}\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o644)).unwrap();
    }
    let live = log_path_in(&dir);
    let f = std::fs::File::create(&live).unwrap();
    f.set_len(MAX_LOG_BYTES).unwrap();
    drop(f);
    std::fs::set_permissions(&live, std::fs::Permissions::from_mode(0o644)).unwrap();
    append_line_in(&dir, "fresh").unwrap();
    assert_eq!(mode(&live), 0o600);
    for n in 1..=3 {
        assert_eq!(mode(&rotated_log_path_in(&dir, n)), 0o600, "backup .{n}");
    }
    let _ = std::fs::remove_dir_all(root);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn atomic_write_and_read_reject_trailing_dot_and_slash_tails() {
    let root = fresh_dir("tail");
    std::fs::create_dir_all(&root).unwrap();
    let reg = root.join("state.json");
    std::fs::write(&reg, b"ok").unwrap();
    let is_inv = |k| assert_eq!(k, std::io::ErrorKind::InvalidInput);
    for bad in [
        "",
        ".",
        "..",
        "/",
        "/tmp/a/",
        "/tmp/a\\",
        "/tmp/a/.",
        "/tmp/a\\.",
        "a/.",
    ] {
        is_inv(atomic_write_0600(Path::new(bad), b"x").unwrap_err().kind());
        is_inv(read_regular_limited(Path::new(bad), 64).unwrap_err().kind());
    }
    let missing = root.join("missing");
    for sfx in ["/", "/."] {
        let p = PathBuf::from(format!("{}{sfx}", missing.join("sub").display()));
        is_inv(atomic_write_0600(&p, b"x").unwrap_err().kind());
        let r = PathBuf::from(format!("{}{sfx}", reg.display()));
        is_inv(read_regular_limited(&r, 64).unwrap_err().kind());
    }
    assert!(
        !missing.exists(),
        "must not create missing parent on invalid tail"
    );
    #[cfg(unix)]
    {
        use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
        for raw in [b"x_\xff/.".as_slice(), b"x_\xff\\."] {
            let p = root.join(OsStr::from_bytes(raw));
            is_inv(atomic_write_0600(&p, b"x").unwrap_err().kind());
            is_inv(read_regular_limited(&p, 64).unwrap_err().kind());
        }
    }
    let _ = std::fs::remove_dir_all(root);
}
