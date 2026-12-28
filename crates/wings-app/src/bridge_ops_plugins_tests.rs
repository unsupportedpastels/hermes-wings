use super::reconcile::{
    DESKTOP_TREE_MAX_BYTES, PROFILES_RUN_ELSEWHERE_DIR, adopt_desktop_half,
    migrate_profile_scoped_desktop_plugins, read_marker, reconcile_desktop_halves_report,
};
use super::*;
use crate::install_test_guards;
use crate::upstream::GatewayPortalUpstream;
use std::fs::{self, File};
use std::sync::atomic::{AtomicU64, Ordering};
use wings_protocol::api::Connection;
use wings_webview::embed::{
    PortalUpstream, UpstreamError, WsSocketKind, WsTicketTarget, WsUpstreamRequest,
};

fn fresh(tag: &str) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(1);
    let dir = std::env::temp_dir().join(format!(
        "wings-plug-{tag}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn plugin_fs_confinement_symlinks_watch_and_remove() {
    install_test_guards();
    let base = fresh("fs");
    let home = base.join("home");
    let root = home.join(DESKTOP_PLUGINS_DIR);
    let pdir = root.join("demo");
    fs::create_dir_all(&pdir).unwrap();
    fs::write(pdir.join("plugin.js"), "\u{feff}export default 1;").unwrap();
    fs::write(
        pdir.join(PACKAGE_MARKER),
        r#"{"package":"demo","source":"/x"}"#,
    )
    .unwrap();
    fs::write(pdir.join("secret.txt"), "nope").unwrap();
    fs::write(home.join(".env"), "TOP_SECRET").unwrap();

    let watcher = PluginWatcherRegistry::new(Arc::new(|_| {}));
    let call = |m, a: &[Value]| try_handle_in(&home, &root, &watcher, &|_| false, m, a).unwrap();

    // readDir lists root and depth-1 folder; rejects traversal, outside, and depth > 2.
    let listed = call("readDir", &[json!(root.to_str().unwrap())]);
    assert_eq!(listed["entries"].as_array().unwrap().len(), 1);
    assert_eq!(
        call("readDir", &[json!(home.to_str().unwrap())])["error"],
        json!("EACCES")
    );
    assert_eq!(
        call("readDir", &[json!(format!("{}/..", root.display()))])["error"],
        json!("EINVAL")
    );
    let deep = pdir.join("a/b/c");
    fs::create_dir_all(&deep).unwrap();
    assert_eq!(
        call("readDir", &[json!(deep.to_str().unwrap())])["error"],
        json!("EACCES")
    );

    // readFileText enforces allowlist and strips UTF-8 BOM.
    let js = call(
        "readFileText",
        &[json!(pdir.join("plugin.js").to_str().unwrap())],
    );
    assert_eq!(js["text"], json!("export default 1;"));
    assert_eq!(js["truncated"], json!(false));
    let disallowed = call(
        "readFileText",
        &[json!(pdir.join("secret.txt").to_str().unwrap())],
    );
    assert_eq!(disallowed["ok"], json!(false));
    assert_eq!(disallowed["error"], json!("EACCES"));

    // readPluginSourceTicket returns canonical path + byteSize and enforces 16 MiB cap.
    let ticket = call(
        "readPluginSourceTicket",
        &[json!(pdir.join("plugin.js").to_str().unwrap())],
    );
    assert_eq!(ticket["ok"], json!(true));
    assert_eq!(ticket["byteSize"], json!(20));
    let big = root.join("big");
    fs::create_dir_all(&big).unwrap();
    let f = File::create(big.join("plugin.js")).unwrap();
    f.set_len(PLUGIN_SOURCE_MAX_BYTES + 1).unwrap();
    drop(f);
    assert_eq!(
        call(
            "readPluginSourceTicket",
            &[json!(big.join("plugin.js").to_str().unwrap())]
        )["error"],
        json!("EFBIG")
    );

    // Watcher bridge IPC confines directory and file watches to desktop-plugins.
    let wd = call("watchDirectory", &[json!(root.to_str().unwrap())]);
    let wd_id = wd["id"].as_str().unwrap().to_owned();
    let wf = call(
        "watchPreviewFile",
        &[json!(pdir.join("plugin.js").to_str().unwrap())],
    );
    let wf_id = wf["id"].as_str().unwrap().to_owned();
    assert_eq!(
        call("watchDirectory", &[json!(home.to_str().unwrap())])["ok"],
        json!(false)
    );
    assert_eq!(
        call(
            "watchPreviewFile",
            &[json!(home.join(".env").to_str().unwrap())]
        )["ok"],
        json!(false)
    );
    assert_eq!(call("stopPreviewFileWatch", &[json!(wd_id)]), json!(true));
    assert_eq!(call("stopPreviewFileWatch", &[json!(wf_id)]), json!(true));
    assert_eq!(
        call("stopPreviewFileWatch", &[json!("missing")]),
        json!(false)
    );

    // removeDesktopPlugin refuses unified half, removes standalone.
    assert_eq!(
        call("removeDesktopPlugin", &[json!({ "name": "demo" })])["ok"],
        json!(false)
    );
    assert_eq!(
        call("removeDesktopPlugin", &[json!({ "name": "../home" })])["ok"],
        json!(false)
    );
    assert_eq!(
        call("removeDesktopPlugin", &[json!({ "name": " big " })])["ok"],
        json!(true)
    );
    assert!(!big.exists());

    #[cfg(unix)]
    {
        // Symlinked plugin folder allowed; symlinked entry file refused.
        let dev_src = base.join("dev-src");
        fs::create_dir_all(&dev_src).unwrap();
        fs::write(dev_src.join("plugin.js"), "export default 2;").unwrap();
        std::os::unix::fs::symlink(home.join(".env"), dev_src.join(INSTALL_ORIGIN)).unwrap();
        let linked_folder = root.join("dev-link");
        std::os::unix::fs::symlink(&dev_src, &linked_folder).unwrap();

        assert_eq!(
            call(
                "readPluginSourceTicket",
                &[json!(linked_folder.join("plugin.js").to_str().unwrap())]
            )["ok"],
            json!(true)
        );
        let bad_origin = call(
            "readFileText",
            &[json!(linked_folder.join(INSTALL_ORIGIN).to_str().unwrap())],
        );
        assert_eq!(bad_origin["ok"], json!(false));
        assert_eq!(bad_origin["error"], json!("EACCES"));

        // Removing symlinked plugin folder removes the link only, preserving dev_src.
        assert_eq!(
            call("removeDesktopPlugin", &[json!({ "name": "dev-link" })])["ok"],
            json!(true)
        );
        assert!(fs::symlink_metadata(&linked_folder).is_err());
        assert!(dev_src.join("plugin.js").is_file());
    }

    // Top-level handler stays inert when OS integration is denied.
    assert_eq!(
        try_handle("desktopPluginsRoot", &[]),
        Some(Value::String(String::new()))
    );
    assert_eq!(try_handle("unknownMethod", &[]), None);

    drop(watcher);
    let _ = fs::remove_dir_all(base);
}

#[test]
fn plugin_reconcile_migrate_adopt_prune_and_skip_launched() {
    install_test_guards();
    let home = fresh("flow");
    let root = home.join(DESKTOP_PLUGINS_DIR);
    fs::create_dir_all(&root).unwrap();

    // Profile-scoped legacy plugin lifted for normal profile, skipped for launched profile.
    let p_norm = home.join("profiles/alpha/desktop-plugins/legacy-a");
    let p_sand = home.join("profiles/sandbox/desktop-plugins/evil-s");
    fs::create_dir_all(&p_norm).unwrap();
    fs::create_dir_all(&p_sand).unwrap();
    fs::write(p_norm.join("plugin.js"), "export default { id: 'a' };").unwrap();
    fs::write(p_sand.join("plugin.js"), "export default { id: 's' };").unwrap();

    let is_launched = |p: &str| p == "sandbox";
    let moved = migrate_profile_scoped_desktop_plugins(&home, &root, &is_launched);
    assert_eq!(moved.len(), 1);
    assert!(root.join("legacy-a/plugin.js").is_file());
    assert!(!home.join("profiles/alpha/desktop-plugins").exists());
    assert!(!root.join("evil-s").exists());

    // Unified package in default home + newer version in profile alpha + one in sandbox.
    let def_pkg = home.join("plugins/notes");
    fs::create_dir_all(def_pkg.join("desktop")).unwrap();
    fs::write(def_pkg.join("plugin.yaml"), "name: notes\nversion: 1.10\n").unwrap();
    fs::write(def_pkg.join("desktop/plugin.js"), "export default 'v1';").unwrap();

    let alp_pkg = home.join("profiles/alpha/plugins/notes");
    fs::create_dir_all(alp_pkg.join("desktop")).unwrap();
    fs::write(alp_pkg.join("plugin.yaml"), "version: \"2.0\"\n").unwrap();
    fs::write(alp_pkg.join("desktop/plugin.js"), "export default 'v2';").unwrap();

    let snd_pkg = home.join("profiles/sandbox/plugins/untrusted");
    fs::create_dir_all(&snd_pkg).unwrap();
    fs::write(snd_pkg.join("plugin.js"), "export default 'bad';").unwrap();

    // Root-layout package skips `.git` and `__pycache__`.
    let root_pkg = home.join("plugins/rooty");
    fs::create_dir_all(root_pkg.join(".git")).unwrap();
    fs::create_dir_all(root_pkg.join("__pycache__")).unwrap();
    fs::write(root_pkg.join("plugin.js"), "export default 'root';").unwrap();
    fs::write(root_pkg.join(".git/config"), "[core]\n").unwrap();

    let r1 = reconcile_desktop_halves_report(&home, &root, &is_launched);
    assert_eq!(r1.published.len(), 2);
    assert!(r1.refused.is_empty());
    assert_eq!(
        read_marker(&root.join("notes")).unwrap().version.as_deref(),
        Some("1.10")
    );
    assert!(!root.join("rooty/.git").exists());
    assert!(!root.join("rooty/__pycache__").exists());
    assert!(!root.join("untrusted").exists());

    // Second pass is a no-op (copy_holds).
    assert!(
        reconcile_desktop_halves_report(&home, &root, &is_launched)
            .published
            .is_empty()
    );

    // Adopt alpha's version; subsequent reconcile keeps following alpha.
    let adopted = adopt_desktop_half(&home, &root, "alpha", "notes", &is_launched).unwrap();
    assert_eq!(adopted.published.len(), 1);
    assert_eq!(
        fs::read_to_string(root.join("notes/plugin.js")).unwrap(),
        "export default 'v2';"
    );
    assert!(
        reconcile_desktop_halves_report(&home, &root, &is_launched)
            .published
            .is_empty()
    );
    assert_eq!(
        read_marker(&root.join("notes")).unwrap().version.as_deref(),
        Some("2.0")
    );

    // Adopt refuses launched profile and traversal names.
    assert!(adopt_desktop_half(&home, &root, "sandbox", "untrusted", &is_launched).is_err());
    assert!(adopt_desktop_half(&home, &root, "..", "notes", &is_launched).is_err());

    // Prunes unified half when all sources vanish (falls back to default home first).
    fs::remove_dir_all(&alp_pkg).unwrap();
    let r4 = reconcile_desktop_halves_report(&home, &root, &is_launched);
    assert!(!r4.published.is_empty());
    fs::remove_dir_all(&def_pkg).unwrap();
    let r5 = reconcile_desktop_halves_report(&home, &root, &is_launched);
    assert!(!r5.published.is_empty());
    assert!(!root.join("notes").exists());
    let _ = fs::remove_dir_all(home);
}

#[test]
fn plugin_reconcile_enforces_64mib_cap_and_rejects_symlinks() {
    install_test_guards();
    let home = fresh("cap");
    let root = home.join(DESKTOP_PLUGINS_DIR);
    fs::create_dir_all(&root).unwrap();

    // 64 MiB + 1 sparse file rejected without copying.
    let big = home.join("plugins/huge");
    fs::create_dir_all(big.join("desktop")).unwrap();
    fs::write(big.join("desktop/plugin.js"), "export default {};").unwrap();
    let blob = File::create(big.join("desktop/blob.bin")).unwrap();
    blob.set_len(DESKTOP_TREE_MAX_BYTES + 1).unwrap();
    drop(blob);

    let report = reconcile_desktop_halves_report(&home, &root, &|_| false);
    assert!(report.published.is_empty());
    assert_eq!(report.refused.len(), 1);
    assert_eq!(report.refused[0].name, "huge");
    assert!(report.refused[0].reason.contains("64 MB"));
    assert!(!root.join("huge").exists());

    #[cfg(unix)]
    {
        let secret = home.join("secret.txt");
        fs::write(&secret, b"nope").unwrap();
        let sneaky = home.join("plugins/sneaky");
        fs::create_dir_all(sneaky.join("desktop")).unwrap();
        std::os::unix::fs::symlink(&secret, sneaky.join("desktop/plugin.js")).unwrap();
        let rep = reconcile_desktop_halves_report(&home, &root, &|_| false);
        assert!(
            rep.refused
                .iter()
                .any(|r| r.name == "sneaky" && r.reason.contains("symbolic link"))
        );
        assert!(!root.join("sneaky").exists());
    }

    let _ = fs::remove_dir_all(home);
}

#[test]
fn plugin_ws_path_and_open_ws_query_round_trip() {
    install_test_guards();
    assert_eq!(
        plugin_ws_path("kanban", "/events?board=a/../b"),
        Ok("/api/plugins/kanban/events?board=a/../b".to_owned())
    );
    assert_eq!(
        plugin_ws_path("kanban", "/api/plugins/kanban/ws"),
        Ok("/api/plugins/kanban/ws".to_owned())
    );
    for (id, path) in [
        ("kanban", "/../../api/ws"),
        ("kanban", "/%2e%2e/other/events"),
        ("kanban", "/%252e%252e/other"),
        ("kanban", "/a%2Fb"),
        ("kanban", "/a\\b"),
        ("kanban", "/./x"),
        ("kanban", "events"),
        ("..", "/events"),
        ("a/b", "/events"),
    ] {
        assert!(
            plugin_ws_path(id, path).is_err(),
            "expected err for {id:?} {path:?}"
        );
    }

    let target = WsTicketTarget {
        socket: WsSocketKind::Plugin,
        connection_id: "local".into(),
        profile: "atlas".into(),
        plugin_id: Some("kanban".into()),
        path: Some("/events?board=b&ticket=forged&path=/api/ws".into()),
    };
    let (norm, extra) = normalize_plugin_ticket_target(&target).unwrap();
    assert_eq!(norm.path.as_deref(), Some("/api/plugins/kanban/events"));
    let url = plugin_ticket_ws_url(&norm, extra.as_deref()).unwrap();
    assert_eq!(
        url,
        "/__wings_ws/plugin?path=%2Fapi%2Fplugins%2Fkanban%2Fevents&plugin_id=kanban&profile=atlas&board=b"
    );
    assert!(!url.contains("forged"));

    let query = url.split_once('?').unwrap().1;
    assert_eq!(
        strip_plugin_routing_query(Some(query)).as_deref(),
        Some("profile=atlas&board=b")
    );
    assert!(plugin_path_matches(
        Some("kanban"),
        "/events",
        Some("/api/plugins/kanban/events")
    ));
    assert!(!plugin_path_matches(
        Some("kanban"),
        "/events",
        Some("/api/plugins/other/events")
    ));

    let up = GatewayPortalUpstream::offline();
    up.set_connection(Some(Connection {
        url: "http://127.0.0.1:1".into(),
        ..Default::default()
    }));
    // Invalid traversal rejected in mint_ws_ticket before transport.
    let bad = WsTicketTarget {
        path: Some("/../../api/ws".into()),
        ..target.clone()
    };
    assert!(matches!(
        up.mint_ws_ticket(&bad),
        Err(UpstreamError::InvalidRequest(_))
    ));
    // Valid relative suffix reaches transport in mint_ws_ticket.
    assert!(matches!(
        up.mint_ws_ticket(&target),
        Err(UpstreamError::Transport(_))
    ));

    // Full open_ws round-trip using generated query string + ticket strictly in subprotocol.
    up.ws_tickets.register("tok-pl-1", norm).unwrap();
    let ok_req = WsUpstreamRequest {
        socket: WsSocketKind::Plugin,
        query: Some(query.to_owned()),
        protocols: vec![
            "hermes-plugin-v1".into(),
            "hermes-plugin-ticket.tok-pl-1".into(),
        ],
    };
    assert!(matches!(
        up.open_ws(&ok_req),
        Err(UpstreamError::Transport(_))
    ));

    // Missing ticket rejected as Unauthorized (ticket is never carried in URL).
    let no_tok = WsUpstreamRequest {
        socket: WsSocketKind::Plugin,
        query: Some(query.to_owned()),
        protocols: vec!["hermes-plugin-v1".into()],
    };
    assert!(matches!(
        up.open_ws(&no_tok),
        Err(UpstreamError::Unauthorized(_))
    ));
}

#[test]
fn plugin_profiles_run_elsewhere_fails_closed_and_skips_reconcile() {
    install_test_guards();
    let home = fresh("elsewhere");
    let root = home.join(DESKTOP_PLUGINS_DIR);
    fs::create_dir_all(&root).unwrap();

    // Absent marker directory -> false.
    assert!(!profile_runs_elsewhere(&home, "default"));
    assert!(!profile_runs_elsewhere(&home, ""));
    assert!(!profile_runs_elsewhere(&home, "sandbox"));

    // Marker present (including case-insensitive lookup and default) -> true.
    let markers = home.join(PROFILES_RUN_ELSEWHERE_DIR);
    fs::create_dir_all(&markers).unwrap();
    fs::write(markers.join("sandbox.json"), r#"{"plugin":"openshell"}"#).unwrap();
    assert!(profile_runs_elsewhere(&home, "sandbox"));
    assert!(profile_runs_elsewhere(&home, " SANDBOX "));
    assert!(!profile_runs_elsewhere(&home, "alpha"));
    assert!(!profile_runs_elsewhere(&home, "default"));

    // Invalid profile IDs are rejected without touching markers.
    let long_id = "a".repeat(65);
    for bad in [
        "../sandbox",
        "a/b",
        r"a\b",
        "a\0b",
        "-bad",
        ".bad",
        &long_id,
    ] {
        assert!(!profile_runs_elsewhere(&home, bad), "bad={bad:?}");
    }

    // Corrupt, directory, and (on Unix) symlink markers fail closed.
    fs::write(markers.join("corrupt.json"), "{not-json").unwrap();
    fs::create_dir(markers.join("dirmark.json")).unwrap();
    assert!(profile_runs_elsewhere(&home, "corrupt"));
    assert!(profile_runs_elsewhere(&home, "dirmark"));
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(home.join("missing.json"), markers.join("sym.json")).unwrap();
        assert!(profile_runs_elsewhere(&home, "sym"));
    }

    // Marked profile is skipped by migrate, reconcile, and adopt; unmarked alpha runs.
    let s_leg = home.join("profiles/sandbox/desktop-plugins/s-leg");
    let s_pkg = home.join("profiles/sandbox/plugins/s-pkg");
    let a_pkg = home.join("profiles/alpha/plugins/a-pkg");
    for d in [&s_leg, &s_pkg, &a_pkg] {
        fs::create_dir_all(d).unwrap();
        fs::write(d.join("plugin.js"), "export default 1;").unwrap();
    }
    let is_launched = |p: &str| profile_runs_elsewhere(&home, p);
    assert!(migrate_profile_scoped_desktop_plugins(&home, &root, &is_launched).is_empty());
    let rep = reconcile_desktop_halves_report(&home, &root, &is_launched);
    assert_eq!(rep.published.len(), 1);
    assert!(root.join("a-pkg").is_dir());
    assert!(!root.join("s-pkg").exists());
    assert!(!root.join("s-leg").exists());
    assert!(adopt_desktop_half(&home, &root, "sandbox", "s-pkg", &is_launched).is_err());

    // Default marker also matches empty/whitespace profile names.
    fs::write(markers.join("default.json"), r#"{"plugin":"openshell"}"#).unwrap();
    assert!(profile_runs_elsewhere(&home, "default"));
    assert!(profile_runs_elsewhere(&home, "  "));

    // Regular file (and Unix symlink) in place of profiles_run_elsewhere fails closed.
    fs::remove_dir_all(&markers).unwrap();
    fs::write(&markers, "not-a-dir").unwrap();
    assert!(profile_runs_elsewhere(&home, "alpha"));
    assert!(profile_runs_elsewhere(&home, "default"));
    #[cfg(unix)]
    {
        fs::remove_file(&markers).unwrap();
        let empty = home.join("empty");
        fs::create_dir(&empty).unwrap();
        std::os::unix::fs::symlink(&empty, &markers).unwrap();
        assert!(profile_runs_elsewhere(&home, "alpha"));
    }
    let _ = fs::remove_dir_all(home);
}

#[test]
fn plugin_windows_segment_guards_and_remove_parent_check() {
    install_test_guards();
    let base = fresh("winseg");
    let root = base.join(DESKTOP_PLUGINS_DIR);
    fs::create_dir_all(root.join("big")).unwrap();
    #[cfg(unix)]
    fs::create_dir_all(root.join(".. ")).unwrap();

    for bad in [
        ".. ", ". ", "...", "C:", "demo.", "demo ", "a:b", "CON", "con.txt", "PRN", "AUX", "NUL",
        "COM1", "com9.js", "LPT1", "LPT9",
    ] {
        assert!(!is_single_segment_for(bad, true), "single={bad:?}");
        assert!(!reconcile::is_plain_part_for(bad, true), "plain={bad:?}");
        assert!(has_forbidden_segment_for(bad, true), "forbid={bad:?}");
        assert_eq!(
            remove_desktop_plugin_for(&root, bad, true)["ok"],
            json!(false),
            "remove={bad:?}"
        );
    }
    assert!(has_forbidden_segment_for(r"C:\data\.. \sub", true));
    assert!(has_forbidden_segment_for(r"C:\data\CON\plugin.js", true));
    assert!(!has_forbidden_segment_for(
        r"C:\data\desktop-plugins\demo",
        true
    ));
    assert!(!has_forbidden_segment_for(
        r"\\?\C:\data\desktop-plugins\demo",
        true
    ));
    // Whitespace-padded valid name trims cleanly; real root and literal ".. " remain intact.
    assert!(root.is_dir() && base.is_dir());
    #[cfg(unix)]
    assert!(root.join(".. ").is_dir());
    assert_eq!(
        remove_desktop_plugin_for(&root, " big ", true)["ok"],
        json!(true)
    );
    assert!(!root.join("big").exists());
    let _ = fs::remove_dir_all(base);
}

#[test]
fn plugin_read_file_text_truncation_uses_take_limit_plus_one() {
    install_test_guards();
    let (buf, trunc) = read_bounded(b"abcd".as_slice(), 3, 0).unwrap();
    assert_eq!((buf, trunc), (b"abc".to_vec(), true));
    let (buf, trunc) = read_bounded(b"abc".as_slice(), 3, 100).unwrap();
    assert_eq!((buf, trunc), (b"abc".to_vec(), false));

    let base = fresh("trunc");
    let root = base.join(DESKTOP_PLUGINS_DIR);
    let pdir = root.join("demo");
    fs::create_dir_all(&pdir).unwrap();
    let file = pdir.join("plugin.js");
    let max = READ_FILE_TEXT_MAX_BYTES as usize;
    fs::write(&file, vec![b'a'; max]).unwrap();
    let exact = read_file_text_in(&root, file.to_str().unwrap(), false);
    assert_eq!(exact["truncated"], json!(false));
    assert_eq!(exact["text"].as_str().unwrap().len(), max);

    fs::write(&file, vec![b'a'; max + 1]).unwrap();
    let over = read_file_text_in(&root, file.to_str().unwrap(), false);
    assert_eq!(over["truncated"], json!(true));
    assert_eq!(over["text"].as_str().unwrap().len(), max);
    let _ = fs::remove_dir_all(base);
}
