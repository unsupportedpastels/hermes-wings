//! Bounded background job dispatch for desktop plugin repo probe/install calls
//! and `pluginFiles.{grants,revoke,op}` wiring for [`super`].

use super::bridge_ops_oauth::{oauth_denied, ready_rx};
use crate::bridge_ops_plugin_files::{self as plugin_files, PluginFileGrantsStore};
use crate::bridge_ops_plugin_install::{handle_install_bridge_call, handle_probe_bridge_call};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use wings_platform::hermes_home::desktop_plugins_root;

type Rx = async_channel::Receiver<Value>;

/// Maximum concurrent `probePluginRepo` / `installDesktopPlugin` worker jobs.
pub(super) const MAX_PLUGIN_JOBS: usize = 4;

static ACTIVE_PLUGIN_JOBS: AtomicUsize = AtomicUsize::new(0);

/// RAII lease guarding one concurrent desktop plugin job slot.
pub(super) struct PluginJobSlot;

impl PluginJobSlot {
    pub(super) fn try_acquire() -> Option<Self> {
        let bump = |n| (n < MAX_PLUGIN_JOBS).then_some(n + 1);
        ACTIVE_PLUGIN_JOBS
            .try_update(Ordering::AcqRel, Ordering::Acquire, bump)
            .ok()
            .map(|_| Self)
    }
}

impl Drop for PluginJobSlot {
    fn drop(&mut self) {
        ACTIVE_PLUGIN_JOBS.fetch_sub(1, Ordering::AcqRel);
    }
}

fn unavailable() -> Value {
    json!({ "ok": false, "error": "unavailable" })
}

fn spawn_with_work(name: &'static str, work: impl FnOnce() -> Value + Send + 'static) -> Rx {
    let Some(slot) = PluginJobSlot::try_acquire() else {
        return ready_rx(unavailable());
    };
    let (tx, rx) = async_channel::bounded(1);
    let tx_err = tx.clone();
    let builder = std::thread::Builder::new().name(name.into());
    let spawned = builder.spawn(move || {
        let val = work();
        drop(slot);
        let _ = tx.send_blocking(val);
    });
    if spawned.is_err() {
        let _ = tx_err.try_send(unavailable());
    }
    rx
}

/// Spawns `probePluginRepo` or `installDesktopPlugin` on a bounded OS thread,
/// failing closed with `{ "ok": false, "error": "unavailable" }` when denied,
/// saturated, or when `desktop_plugins_root()` is unavailable.
pub(super) fn spawn(method: &str, args: &[Value]) -> Rx {
    if oauth_denied() {
        return ready_rx(unavailable());
    }
    let args = args.to_vec();
    match method {
        "probePluginRepo" => {
            spawn_with_work("plugin-probe", move || handle_probe_bridge_call(&args))
        }
        "installDesktopPlugin" => {
            let Some(root) = desktop_plugins_root() else {
                return ready_rx(unavailable());
            };
            spawn_with_work("plugin-install", move || {
                handle_install_bridge_call(&args, &root)
            })
        }
        _ => ready_rx(unavailable()),
    }
}

/// Synchronous fallback for `probePluginRepo` and `installDesktopPlugin`.
pub(super) fn handle_sync(method: &str, args: &[Value]) -> Value {
    if oauth_denied() {
        return unavailable();
    }
    let Some(_slot) = PluginJobSlot::try_acquire() else {
        return unavailable();
    };
    match method {
        "probePluginRepo" => handle_probe_bridge_call(args),
        "installDesktopPlugin" => match desktop_plugins_root() {
            Some(root) => handle_install_bridge_call(args, &root),
            None => unavailable(),
        },
        _ => unavailable(),
    }
}

/// Dispatches `pluginFiles.{grants,revoke,op}` against the store in `dir`.
pub(super) fn handle_plugin_files(dir: Option<PathBuf>, method: &str, args: &[Value]) -> Value {
    PluginFileGrantsStore::open_or_default(dir)
        .and_then(|store| plugin_files::try_handle(&store, method, args))
        .unwrap_or_else(unavailable)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bridge_ops_plugin_files::{PluginFileAccess, add_grant};
    use crate::bridge_ops_plugin_install::{PluginOriginRecord, install_from_staged_dir};
    use crate::install_test_guards;
    use crate::upstream::GatewayPortalUpstream;
    use crate::upstream::bridge_ops::{
        handle_bridge_call, plugins::with_root_lock, try_spawn_blocking_bridge_call,
    };
    use std::fs;
    use std::sync::{Arc, atomic::AtomicU64, mpsc};
    use std::time::Duration;

    fn fresh_dir(tag: &str) -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(1);
        let dir = std::env::temp_dir().join(format!(
            "wings-pjobs-{tag}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn plugin_job_slot_caps_at_four_fails_closed_and_releases_on_drop() {
        install_test_guards();
        assert_eq!(ACTIVE_PLUGIN_JOBS.load(Ordering::Acquire), 0);
        let mut slots = Vec::new();
        for _ in 0..MAX_PLUGIN_JOBS {
            slots.push(PluginJobSlot::try_acquire().expect("slot under cap"));
        }
        assert!(PluginJobSlot::try_acquire().is_none());
        let overflow = spawn_with_work("plugin-overflow", || json!({ "ok": true }));
        assert_eq!(overflow.try_recv().unwrap(), unavailable());

        drop(slots.pop());
        assert_eq!(ACTIVE_PLUGIN_JOBS.load(Ordering::Acquire), 3);
        let rx = spawn_with_work("plugin-ok", || json!({ "ok": true, "ran": true }));
        assert_eq!(
            rx.recv_blocking().unwrap(),
            json!({ "ok": true, "ran": true })
        );
        drop(slots);
        assert_eq!(ACTIVE_PLUGIN_JOBS.load(Ordering::Acquire), 0);
    }

    #[test]
    fn plugin_job_sync_and_async_fail_closed_under_test_guards() {
        install_test_guards();
        let up = Arc::new(GatewayPortalUpstream::offline());
        for method in ["probePluginRepo", "installDesktopPlugin"] {
            let rx = try_spawn_blocking_bridge_call(&up, method, &[]).expect("spawned rx");
            assert_eq!(rx.try_recv().unwrap(), unavailable(), "async {method}");
            assert_eq!(
                handle_bridge_call(&up, method, &[]),
                Some(unavailable()),
                "sync {method}"
            );
        }
    }

    #[test]
    fn plugin_files_bridge_dispatch_grants_revoke_op_and_fail_closed() {
        install_test_guards();
        let base = fresh_dir("pfiles");
        let cfg = base.join("cfg");
        let granted = base.join("workspace");
        fs::create_dir_all(&cfg).unwrap();
        fs::create_dir_all(&granted).unwrap();
        fs::write(granted.join("note.txt"), "hello").unwrap();

        let offline = GatewayPortalUpstream::offline();
        assert_eq!(
            handle_bridge_call(&offline, "pluginFiles.grants", &[json!("demo")]),
            Some(unavailable())
        );

        let up = GatewayPortalUpstream::offline();
        up.set_connection_store_dir(cfg.clone());
        let store = PluginFileGrantsStore::new(cfg);
        let grant = add_grant(&store, "demo", &granted, PluginFileAccess::ReadWrite).unwrap();

        let listed = handle_bridge_call(&up, "pluginFiles.grants", &[json!("demo")]).unwrap();
        assert_eq!(listed.as_array().unwrap().len(), 1);
        assert_eq!(listed[0]["id"], json!(grant.id));

        let read = handle_bridge_call(
            &up,
            "pluginFiles.op",
            &[
                json!("demo"),
                json!({ "op": "readText", "folder": grant.id, "path": "note.txt" }),
            ],
        )
        .unwrap();
        assert_eq!(read["ok"], json!(true));
        assert_eq!(read["text"], json!("hello"));

        let revoked =
            handle_bridge_call(&up, "pluginFiles.revoke", &[json!("demo"), json!(grant.id)])
                .unwrap();
        assert_eq!(revoked, json!({ "ok": true, "removed": 1 }));
        assert_eq!(
            handle_bridge_call(&up, "pluginFiles.grants", &[json!("demo")]).unwrap(),
            json!([])
        );
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn plugin_install_and_plugins_share_unified_root_lock() {
        install_test_guards();
        let base = fresh_dir("lock");
        let root = base.join("desktop-plugins");
        let staged = base.join("staged");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&staged).unwrap();
        fs::write(staged.join("plugin.js"), "export default 1;").unwrap();
        let origin = PluginOriginRecord {
            catalog_name: "demo".into(),
            repo: "https://github.com/nousresearch/demo.git".into(),
            sha: "a".repeat(40),
            pin: None,
        };
        let (started_tx, started_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        let (root_t, staged_t) = (root.clone(), staged.clone());
        let handle = with_root_lock(&root, || {
            let h = std::thread::spawn(move || {
                let _ = started_tx.send(());
                let res = install_from_staged_dir(&root_t, &staged_t, "demo", &origin);
                let _ = done_tx.send(res.map_err(|e| e.to_string()));
            });
            started_rx.recv_timeout(Duration::from_secs(15)).unwrap();
            assert!(done_rx.recv_timeout(Duration::from_millis(80)).is_err());
            h
        });
        assert!(
            done_rx
                .recv_timeout(Duration::from_secs(15))
                .unwrap()
                .is_ok()
        );
        handle.join().unwrap();
        assert!(root.join("demo/plugin.js").is_file());
        let _ = fs::remove_dir_all(base);
    }
}
