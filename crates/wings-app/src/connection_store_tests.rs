use super::*;
use crate::connect_card::sync_connection_store;
use crate::install_test_guards;
use crate::upstream::GatewayPortalUpstream;
use serde_json::json;
use std::sync::atomic::{AtomicU64, Ordering};
use wings_protocol::api::Connection;

static SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!("wings-cs-{tag}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        Self(p)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn sample_conn(id: &str) -> SavedConnection {
    SavedConnection {
        id: id.into(),
        label: id.into(),
        kind: "remote".into(),
        url: format!("https://{id}.example.test"),
        auth_mode: "token".into(),
        oauth_connected: false,
        profile: String::new(),
        is_primary: true,
    }
}

#[test]
fn corrupt_connections_file_is_not_overwritten_by_save_or_upsert() {
    install_test_guards();
    let dir = TempDir::new("corrupt");
    let path = dir.0.join(CONNECTIONS_FILE_NAME);
    let raw = b"{not valid json";
    fs::write(&path, raw).unwrap();

    let mut store = ConnectionStore::with_dir(dir.0.clone());
    assert!(store.list().is_empty());
    assert!(store.load_error().is_some());
    assert!(store.save_all(vec![sample_conn("a")]).is_err());
    assert!(
        store
            .save_all_with_extras(
                vec![sample_conn("a")],
                BTreeMap::new(),
                Some("local".into())
            )
            .is_err()
    );
    assert!(store.set_last_used("local", 1_700_000_000_000).is_err());
    let missing_err = store.set_last_used("a", 1_700_000_000_000).unwrap_err();
    assert!(missing_err.contains("refusing to overwrite"));
    assert_eq!(fs::read(&path).unwrap(), raw);

    // Direct save_all without a preceding list() also refuses to clobber corrupt data.
    let mut fresh = ConnectionStore::with_dir(dir.0.clone());
    assert!(fresh.save_all(vec![sample_conn("b")]).is_err());
    assert!(fresh.load_error().is_some());
    assert_eq!(fs::read(&path).unwrap(), raw);

    // Bridge upsert / setPrimary / setLastUsed and sync_connection_store leave the file intact.
    let up = GatewayPortalUpstream::offline();
    up.set_connection_store_dir(dir.0.clone());
    let save_res = up
        .handle_bridge_call(
            "connections.save",
            &[json!({ "id": "c", "kind": "remote", "url": "https://c.example.test" })],
        )
        .unwrap();
    assert_eq!(save_res["ok"], false);
    let pri_res = up
        .handle_bridge_call("connections.setPrimary", &[json!(LOCAL_CONNECTION_ID)])
        .unwrap();
    assert_eq!(pri_res["ok"], false);
    let lu_res = up
        .handle_bridge_call("connections.setLastUsed", &[json!(LOCAL_CONNECTION_ID)])
        .unwrap();
    assert_eq!(lu_res["ok"], false);
    let conn = Connection {
        url: "https://d.example.test".into(),
        ..Connection::default()
    };
    sync_connection_store(&mut store, &conn);
    assert_eq!(fs::read(&path).unwrap(), raw);

    // Unsupported newer schema version and oversized files are also preserved.
    let future = br#"{"version":3,"connections":[{"id":"future"}]}"#;
    fs::write(&path, future).unwrap();
    let mut v3 = ConnectionStore::with_dir(dir.0.clone());
    assert!(v3.list().is_empty() && v3.load_error().is_some());
    assert!(v3.save_all(vec![sample_conn("e")]).is_err());
    assert!(v3.set_last_used(LOCAL_CONNECTION_ID, 42).is_err());
    assert_eq!(fs::read(&path).unwrap(), future);

    let big = vec![b' '; usize::try_from(MAX_CONNECTIONS_BYTES + 1).unwrap()];
    fs::write(&path, &big).unwrap();
    let mut oversize = ConnectionStore::with_dir(dir.0.clone());
    assert!(oversize.list().is_empty() && oversize.save_all(Vec::new()).is_err());
    assert_eq!(fs::read(&path).unwrap(), big);
}

#[test]
fn connection_store_guards_post_load_corruption_and_allows_recovery_and_missing_startup() {
    install_test_guards();
    let root = TempDir::new("recover");
    let absent_dir = root.0.join("nested-missing");
    let mut store = ConnectionStore::with_dir(absent_dir.clone());
    assert!(store.list().is_empty() && store.load_error().is_none());
    store.save_all(vec![sample_conn("keep")]).unwrap();
    assert_eq!(store.list().len(), 1);

    let path = absent_dir.join(CONNECTIONS_FILE_NAME);
    let corrupt = b"{corrupt-after-load";
    fs::write(&path, corrupt).unwrap();

    // Without reloading first, save_all still checks disk and refuses to overwrite.
    assert!(store.save_all(vec![sample_conn("new")]).is_err());
    assert!(store.load_error().is_some());
    assert_eq!(fs::read(&path).unwrap(), corrupt);

    // Reloading while corrupt keeps the cached entry read-only and blocks writes.
    assert_eq!(store.list().len(), 1);
    assert!(store.load_error().is_some());
    assert!(store.save_all(vec![sample_conn("keep")]).is_err());
    assert!(store.set_last_used("keep", 99).is_err());
    assert_eq!(fs::read(&path).unwrap(), corrupt);

    // Removing the corrupt file without reloading still blocks stale overwrites until list().
    fs::remove_file(&path).unwrap();
    assert!(store.save_all(vec![sample_conn("stale")]).is_err());
    assert!(!path.exists());
    assert!(store.list().is_empty() && store.load_error().is_none());
    store.save_all(vec![sample_conn("fresh")]).unwrap();
    assert_eq!(load_from(&path).unwrap().len(), 1);
}
