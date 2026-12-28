use super::*;
use crate::live_project::short_host_label;
use crate::runtime::gateway_bridge_mode;
use crate::upstream::connection_store::{restore_at_launch, sync_online};
use std::sync::atomic::{AtomicU32, Ordering};
use wings_protocol::credentials::CredentialStore;

struct Dir(PathBuf);
fn unique_dir(tag: &str) -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("wings-{tag}-{}-{n}", std::process::id()))
}
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
fn store() -> (Dir, ConnectionStore) {
    crate::install_test_guards();
    let dir = Dir(unique_dir("ssh-machine"));
    std::fs::create_dir_all(&dir.0).unwrap();
    let mut store = ConnectionStore::with_dir(dir.0.clone());
    let row = |id: &str, kind: &str, url: &str| SavedConnection {
        id: id.into(),
        label: format!("My {id}"),
        kind: kind.into(),
        url: url.into(),
        auth_mode: "token".into(),
        ..Default::default()
    };
    let rows = vec![
        row("box", "ssh", "box.example.test"),
        row("web", "remote", "https://web.example.test"),
    ];
    store.save_all(rows).unwrap();
    (dir, store)
}
fn open_box(store: &mut ConnectionStore) -> Connection {
    let dir = store.dir().map(Path::to_path_buf);
    let (entry, ext) = (store.get("box").unwrap(), store.extras_for("box"));
    let e = dialable(dir.as_deref(), entry, &ext);
    assert_eq!((&*e.kind, &*e.id), ("remote", "box"));
    Connection {
        url: e.url,
        ..Default::default()
    }
}

#[test]
fn an_ssh_machine_is_remote_and_named_and_keeps_its_address() {
    let (_dir, mut store) = store();
    let conn = open_box(&mut store);
    assert!(conn.url.starts_with("http://127.0.0.1:"), "{}", conn.url);
    assert_eq!(open_box(&mut store).url, conn.url);
    assert_eq!(gateway_bridge_mode(Some(&conn.url)), "remote");
    assert_eq!(gateway_bridge_mode(Some("http://127.0.0.1:1")), "local");
    assert_eq!(shown(&conn.url), "");
    assert_eq!(address_book(&conn), None);
    let up = GatewayPortalUpstream::offline();
    assert_eq!(connection_id(&up, &conn), "box");
    let labels = crate::server_label::HostLabelMap::default();
    assert_eq!(labels.resolve_for_url(&conn.url, ""), "My box");
    assert!(short_host_label("http://127.0.0.1:1").starts_with("127."));
}

#[test]
fn startup_returns_to_an_ssh_machine_and_leaves_it_for_another() {
    let (dir, mut store) = store();
    let creds = CredentialStore::ephemeral();
    let opens = || {
        let (_, conn) = restore_at_launch(&creds, None, Some(&dir.0));
        conn.map(|c| c.url).unwrap_or_default()
    };
    assert_eq!(opens(), "");
    let ssh = open_box(&mut store);
    sync_online(&mut store, &ssh);
    // No made-up entry for the loopback address, and it is the last machine.
    assert_eq!(store.list().len(), 2);
    assert_eq!(store.primary_id(), "box");
    assert_eq!(opens(), ssh.url);
    let web = Connection {
        url: "https://web.example.test".into(),
        ..Default::default()
    };
    sync_online(&mut store, &web);
    assert_eq!(store.last_used_id(), Some("web"));
    assert_ne!(opens(), ssh.url);
    // Chosen as the machine to start on, it opens whatever was used last.
    let mut list = store.list().to_vec();
    list.iter_mut().for_each(|c| c.is_primary = c.id == "box");
    store.save_all(list).unwrap();
    store.set_launch_primary(true).unwrap();
    assert_eq!(opens(), ssh.url);
    sync_online(&mut store, &web);
    assert_eq!(store.primary_id(), "box");
}

#[test]
fn the_owner_mark_is_kept_and_differs_by_machine() {
    let (dir, _store) = store();
    let one = owner_id(Some(&dir.0), "box");
    assert_eq!(one.len(), 32);
    assert_eq!(owner_id(Some(&dir.0), "box"), one);
    assert_ne!(owner_id(Some(&dir.0), "other"), one);
    let elsewhere = Dir(unique_dir("ssh-owner"));
    std::fs::create_dir_all(&elsewhere.0).unwrap();
    assert_ne!(owner_id(Some(&elsewhere.0), "box"), one);
}

#[test]
fn files_on_an_ssh_machine_are_never_looked_for_here() {
    let (dir, mut store) = store();
    let up = GatewayPortalUpstream::offline();
    let file = dir.0.join("same-path.txt");
    std::fs::write(&file, "mine").unwrap();
    up.set_connection(Some(open_box(&mut store)));
    let path = file.display().to_string();
    let call = |method: &str, args: Vec<serde_json::Value>| {
        let out = up.handle_bridge_call(method, &args);
        out.unwrap()
    };
    for method in ["trashPath", "renamePath", "writeTextFile"] {
        let out = call(method, vec![path.clone().into(), "other".into()]);
        assert_eq!(out["error"], copy::SSH_FILE_IS_REMOTE, "{method}");
    }
    let out = call("sanitizeWorkspaceCwd", vec!["/srv/not/here".into()]);
    assert_eq!(out["cwd"], "/srv/not/here");
    let out = call("recycleBackend", vec![]);
    assert!(out.to_string().contains(copy::RESTART_REMOTE) || out["ok"] == false);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "mine");
}

#[test]
fn every_failure_has_words_that_survive_cleaning() {
    let target = SshTarget::new("box", "demo", None, "", "").unwrap();
    let text = |kind, detail| failure_text(&target, &Failure::new(kind, detail));
    let mut seen = std::collections::HashSet::new();
    for kind in [
        "host-key-changed",
        "auth-failed",
        "interactive-auth",
        "unreachable",
        "timeout",
        "port-in-use",
        "no-client",
        "hermes-not-found",
        "bad-hermes-path",
        "update-required",
        "unsupported-platform",
        "gateway-silent",
        "gateway-probe-indeterminate",
        "gateway-attach-retry",
        "gateway-attach-refused",
        "gateway-attach-protocol",
        "gateway-changed",
        "update-in-progress",
        "remote-lockfile-skew",
        "remote-profile-missing",
        "ready-timeout",
        "spawn-failed",
        "bad-profile",
        "bad-host",
        "bad-port",
        "bad-key-path",
        "bad-ssh-path",
    ] {
        let t = text(kind, "");
        assert_ne!(t, text("other", ""), "{kind}");
        assert!(!t.contains("<host>"), "{kind}");
        // The page shows it as it is: no wording that means something else.
        assert_eq!(crate::runtime::sanitize_error_message(&t, &[]), t, "{kind}");
        assert_eq!(
            wings_protocol::transport::gateway_failure_kind(&t),
            None,
            "{kind}"
        );
        assert!(!crate::connect_card::is_auth_failure_reason(&t), "{kind}");
        assert!(seen.insert(t), "{kind} says the same as another");
    }
    // Hermes Desktop's words first, then ours.
    use wings_i18n::generated::strings as main;
    for (kind, theirs) in [
        ("auth-failed", main::SETTINGS_GATEWAY_SSH_ERR_AUTH),
        ("unreachable", main::SETTINGS_GATEWAY_SSH_ERR_UNREACHABLE),
        ("timeout", main::SETTINGS_GATEWAY_SSH_ERR_TIMEOUT),
        (
            "hermes-not-found",
            main::SETTINGS_GATEWAY_SSH_ERR_NOT_INSTALLED,
        ),
        (
            "update-required",
            main::SETTINGS_GATEWAY_SSH_ERR_UPDATE_REQUIRED,
        ),
        ("other", main::SETTINGS_GATEWAY_SSH_ERR_UNKNOWN),
    ] {
        assert!(text(kind, "").starts_with(theirs), "{kind}");
    }
    assert!(text("interactive-auth", "").contains("run `ssh demo@box true`"));
    assert!(text("host-key-changed", "").starts_with("The host key has CHANGED"));
    assert!(text("host-key-changed", "").contains("ssh-keygen -R box and"));
    let odd = SshTarget::new("box", "", Some(2222), "", "").unwrap();
    let odd = failure_text(&odd, &Failure::new("host-key-changed", ""));
    assert!(odd.contains("ssh-keygen -R '[box]:2222' and"), "{odd}");
    // Desktop's text promises Windows hosts; ours must not.
    assert!(text("unsupported-platform", "").contains("cannot connect to Windows hosts"));
    assert!(text("auth-failed", "").contains("ssh-add"));
    assert!(text("gateway-attach-refused", "run hermes doctor").contains("run hermes doctor"));
}

#[test]
fn a_lost_connection_that_comes_back_uses_desktops_words() {
    crate::install_test_guards();
    let up = GatewayPortalUpstream::offline();
    let mut live = crate::live_client::LiveState::new(up.shared_client());
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let mut client = wings_protocol::core::Client::new(tx);
    client.phase = wings_protocol::core::Phase::Lost;
    client.recovery.retryable = true;
    let text =
        crate::live_project::live_project_glue::lost_connect_error(&mut live, &client, ["", ""]);
    assert_eq!(text.as_deref(), Some("Reconnecting to Hermes…"));
}
