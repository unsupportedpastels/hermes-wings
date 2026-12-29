//! Settings methods through the real bridge entry point. The restart test runs
//! a fake `hermes` script, never the real command.
use super::super::cloud::tests::unique_dir;
use super::*;
use crate::install_test_guards;
use crate::upstream::GatewayPortalUpstream;
use crate::upstream::connection_store::{SavedConnection, restore_at_launch, sync_online};
use wings_protocol::api::Connection;
use wings_protocol::credentials::{CredentialStore, RecordingKeychain};

struct Dir(PathBuf);
impl Dir {
    fn new() -> Self {
        install_test_guards();
        let p = unique_dir("set");
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
    }
}
impl Drop for Dir {
    fn drop(&mut self) {
        limit::set_max_mb(limit::DEFAULT_MB);
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
fn upstream(dir: &Dir) -> GatewayPortalUpstream {
    let up = GatewayPortalUpstream::offline();
    up.set_connection_store_dir(dir.0.clone());
    up
}
fn call(up: &Up, method: &str, args: Value) -> Value {
    up.handle_bridge_call(method, args.as_array().unwrap())
        .expect(method)
}

#[test]
fn attachment_size_is_bounded_saved_and_applied_after_a_restart() {
    let dir = Dir::new();
    let up = upstream(&dir);
    let want =
        |mb: u32| json!({ "maxMb": mb, "defaultMaxMb": 16, "maxBytes": u64::from(mb) << 20 });
    assert_eq!(call(&up, "dataUrlReadMax.get", json!([])), want(16));
    assert_eq!(call(&up, "dataUrlReadMax.set", json!([99_999])), want(4096));
    assert_eq!(call(&up, "dataUrlReadMax.set", json!([2.4])), want(2));
    for bad in [json!(["7"]), json!([null]), json!([])] {
        let out = call(&up, "dataUrlReadMax.set", bad);
        assert_eq!(out["bridgeError"], copy::BAD_READ_MAX);
    }
    assert_eq!(limit::max_mb(), 2);

    // A new process starts at the default until the saved value is loaded.
    limit::set_max_mb(limit::DEFAULT_MB);
    load_read_max(Some(&dir.0));
    assert_eq!(limit::max_bytes(), 2 << 20);
    assert_eq!(limit::image_bytes(25 << 20), 2 << 20);
    std::fs::write(dir.0.join(READ_MAX_FILE), "{broken").unwrap();
    limit::set_max_mb(limit::DEFAULT_MB);
    load_read_max(Some(&dir.0));
    assert_eq!(limit::max_mb(), 16);

    // Nowhere to save: refused, and the running value stays.
    let unsaved = set_read_max(None, &[json!(5)]);
    assert_eq!(unsaved["bridgeError"], copy::SAVE_FAILED);
    assert_eq!(limit::max_mb(), 16);
}

fn row(id: &str, primary: bool) -> SavedConnection {
    SavedConnection {
        id: id.into(),
        label: id.into(),
        kind: "remote".into(),
        url: format!("https://{id}.example.test"),
        auth_mode: "token".into(),
        is_primary: primary,
        ..Default::default()
    }
}
fn conn(id: &str) -> Connection {
    Connection {
        url: format!("https://{id}.example.test"),
        token: "t".into(),
        ..Default::default()
    }
}

#[test]
fn startup_choice_decides_which_machine_opens() {
    let dir = Dir::new();
    let up = upstream(&dir);
    let kc = Arc::new(RecordingKeychain::default());
    let mut creds = CredentialStore::with_keychain(dir.0.join("creds"), kc);
    for id in ["home", "work"] {
        creds.save_session_token(&conn(id).url, "t").unwrap();
    }
    up.with_store(|s| s.save_all(vec![row("home", true), row("work", false)]))
        .unwrap();
    let opens = |creds: &CredentialStore| {
        let (_, conn) = restore_at_launch(creds, None, Some(&dir.0));
        conn.map(|c| c.url).unwrap_or_default()
    };
    // Until the user chooses, Wings returns to the last machine.
    let listed = call(&up, "connections.list", json!([]));
    assert_eq!(listed["launchMode"], "last-used");

    // Off: start on the primary, and opening "work" does not replace it.
    let out = call(&up, "connections.setLaunchMode", json!(["primary"]));
    assert_eq!(out["ok"], true);
    assert_eq!(out["registry"]["launchMode"], "primary");
    up.with_store(|s| sync_online(s, &conn("work")));
    creds.set_active("work", &conn("work").url, false).unwrap();
    let listed = call(&up, "connections.list", json!([]));
    assert_eq!(listed["primary"], "home");
    assert_eq!(opens(&creds), "https://home.example.test");
    // The choice survives a reload and unrelated saves.
    let reloaded = call(&upstream(&dir), "connections.list", json!([]));
    assert_eq!(reloaded["launchMode"], "primary");

    // On: return to the last machine.
    call(&up, "connections.setLaunchMode", json!(["last-used"]));
    assert_eq!(opens(&creds), "https://work.example.test");

    let bad = call(&up, "connections.setLaunchMode", json!(["sometimes"]));
    assert_eq!(bad["ok"], false);
    assert_eq!(bad["registry"]["launchMode"], "last-used");

    // Primary is this device: open it, not the last remote machine.
    call(&up, "connections.setLaunchMode", json!(["primary"]));
    up.with_store(|s| s.save_all(vec![row("home", false), row("work", false)]))
        .unwrap();
    assert!(opens(&creds).starts_with("http://127.0.0.1"));
}

#[test]
fn source_check_identifies_installed_wings_and_never_uses_page_repository() {
    let dir = Dir::new();
    let up = upstream(&dir);
    let out = call(
        &up,
        "updates.check",
        json!([{"branch":"other","url":"https://example.test"}]),
    );
    assert_eq!(out["supported"], true);
    assert_eq!(out["branch"], "main");
    assert_eq!(
        out["mechanism"],
        if cfg!(windows) {
            "windows-handoff"
        } else {
            "posix-handoff"
        }
    );
    // Unpacked archives have no Git metadata and must never invent a commit.
    assert_eq!(
        out["currentSha"],
        option_env!("WINGS_SOURCE_COMMIT").unwrap_or_default()
    );
}

#[test]
fn updates_and_uninstall_never_claim_more_than_wings_can_do() {
    let dir = Dir::new();
    let up = upstream(&dir);
    let out = call(&up, "updates.check", json!([]));
    assert_eq!(out["supported"], true);
    assert_eq!(out["error"], "check-failed");
    assert!(out["message"].as_str().is_some_and(|m| !m.is_empty()));
    let version = call(&up, "getVersion", json!([]))["appVersion"].clone();
    assert_eq!(out["currentVersion"], version);
    // Either key would read as "up to date".
    assert!(out.get("behind").is_none() && out.get("updateAvailable").is_none());
    assert_eq!(call(&up, "updates.apply", json!([]))["ok"], false);

    let sum = call(&up, "uninstall.summary", json!([]));
    assert_eq!(sum["code_removal_allowed"], false);
    let steps = sum["native_removal_instructions"].as_str().unwrap();
    assert!(!steps.is_empty());
    assert_eq!(call(&up, "uninstall.run", json!(["full"]))["ok"], false);
    for (exe, want) in [
        (
            "/Applications/Hermes Wings.app/Contents/MacOS/hermes-wings",
            "drag Hermes Wings.app from /Applications to the Trash",
        ),
        ("/usr/bin/hermes-wings", "package manager"),
        (
            "/home/demo/apps/hermes-wings",
            "/home/demo/apps/hermes-wings",
        ),
    ] {
        assert!(removal_steps(Some(Path::new(exe))).contains(want), "{exe}");
    }
    assert_eq!(removal_steps(None), copy::REMOVE_UNKNOWN);
}

#[test]
fn restart_refuses_remote_machines_and_bad_profiles() {
    let dir = Dir::new();
    let up = upstream(&dir);
    let restart = |args| call(&up, "recycleBackend", args)["bridgeError"].clone();
    assert_eq!(restart(json!([null])), copy::RESTART_REMOTE);
    up.set_connection(Some(conn("work")));
    assert_eq!(restart(json!([null])), copy::RESTART_REMOTE);
    // Isolated mode never reaches the real command.
    up.set_connection(Some(Connection {
        url: "http://127.0.0.1:8788".into(),
        ..Default::default()
    }));
    assert_eq!(restart(json!([null])), copy::ISOLATED);
    let none = recycle_with(None, &[Value::Null], Duration::from_secs(1));
    assert_eq!(none["bridgeError"], copy::RESTART_NO_HERMES);
    let bad = recycle_with(None, &[json!("--help")], Duration::from_secs(1));
    assert_eq!(bad["bridgeError"], copy::BAD_PROFILE);
}

#[cfg(unix)]
#[test]
fn restart_reports_what_the_command_did() {
    use std::os::unix::fs::PermissionsExt;
    let dir = Dir::new();
    let fake = dir.0.join("hermes");
    let log = dir.0.join("log");
    let run = |tail: &str, args: Value, timeout: u64| {
        let body = format!("#!/bin/sh\necho \"$@\" > '{}'\n{tail}\n", log.display());
        std::fs::write(&fake, body).unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        recycle_with(Some(fake.clone()), &[args], Duration::from_millis(timeout))
    };
    assert_eq!(run("exit 0", json!("work"), 10_000), json!({ "ok": true }));
    let args = std::fs::read_to_string(&log).unwrap();
    assert_eq!(args.trim(), "--profile work gateway restart");
    // A child that keeps the pipes open does not hold the answer back.
    let begun = Instant::now();
    let held = run("sleep 15 & exit 0", Value::Null, 10_000);
    assert_eq!(held, json!({ "ok": true }));
    assert!(begun.elapsed() < Duration::from_secs(8));
    let failed = run("echo secret-token >&2; exit 3", Value::Null, 10_000);
    assert_eq!(failed, json!({ "bridgeError": copy::RESTART_FAILED }));
    let slow = run("exec sleep 30", Value::Null, 300);
    assert_eq!(slow["bridgeError"], copy::RESTART_TIMED_OUT);
}

#[test]
fn idle_time_and_link_titles_answer_honestly_in_isolation() {
    let dir = Dir::new();
    let up = upstream(&dir);
    if cfg!(target_os = "linux") {
        let idle = json!({ "idleSeconds": null });
        assert_eq!(call(&up, "presence.get", json!([])), idle);
    }
    let title = call(&up, "fetchLinkTitle", json!(["https://example.com/"]));
    assert_eq!(title, "");
}
