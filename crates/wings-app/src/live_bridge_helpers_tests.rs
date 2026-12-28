use super::*;
use crate::install_test_guards;
use std::sync::atomic::{AtomicU64, Ordering};

fn fresh_dir(tag: &str) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(1);
    let dir = std::env::temp_dir().join(format!(
        "wings-lbh-{tag}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn live_bridge_open_dir_carves_out_plugins_root_and_blocks_secrets() {
    install_test_guards();
    let base = fresh_dir("carve");
    let hermes = base.join("hermes-home");
    let plugins_root = hermes.join("desktop-plugins");
    let env_file = hermes.join(".env");
    let cfg_file = hermes.join("config.yaml");
    let sessions = hermes.join("sessions");
    let sibling = hermes.join("desktop-plugins-evil");
    std::fs::create_dir_all(&sessions).unwrap();
    std::fs::create_dir_all(&sibling).unwrap();
    std::fs::write(&env_file, b"SECRET=1").unwrap();
    std::fs::write(&cfg_file, b"key: val").unwrap();

    let blocked = [hermes.clone()];
    let allowed = [plugins_root.clone()];
    let s = |p: &Path| p.to_str().unwrap().to_owned();

    // `revealPath` does not auto-create missing desktop-plugins root.
    assert_eq!(
        validate_host_open_path_with_allow(&s(&plugins_root), false, &blocked, &allowed, false),
        Err("not_found")
    );

    // `openDir` auto-creates missing desktop-plugins root and returns its canonical path.
    assert!(!plugins_root.exists());
    let opened =
        validate_host_open_path_with_allow(&s(&plugins_root), true, &blocked, &allowed, true)
            .unwrap();
    assert_eq!(opened, std::fs::canonicalize(&plugins_root).unwrap());
    assert!(plugins_root.is_dir());

    // Descendant file inside desktop-plugins is allowed for revealPath, rejected for openDir.
    let pdir = plugins_root.join("demo");
    let pfile = pdir.join("plugin.js");
    std::fs::create_dir_all(&pdir).unwrap();
    std::fs::write(&pfile, b"export default {};").unwrap();
    assert!(
        validate_host_open_path_with_allow(&s(&pfile), false, &blocked, &allowed, false).is_ok()
    );
    assert_eq!(
        validate_host_open_path_with_allow(&s(&pfile), true, &blocked, &allowed, true),
        Err("not_a_directory")
    );

    // Non-root missing subdirectory inside desktop-plugins is NOT auto-created.
    assert_eq!(
        validate_host_open_path_with_allow(
            &s(&plugins_root.join("missing-sub")),
            true,
            &blocked,
            &allowed,
            true,
        ),
        Err("not_found")
    );

    // Secrets, config, sessions, and prefix-colliding sibling remain strictly forbidden.
    for bad in [&hermes, &env_file, &cfg_file, &sessions, &sibling] {
        assert_eq!(
            validate_host_open_path_with_allow(&s(bad), false, &blocked, &allowed, false),
            Err("forbidden"),
            "expected forbidden for {}",
            bad.display()
        );
    }

    // `..` traversal out of desktop-plugins stays forbidden.
    let trav = format!("{}/../.env", plugins_root.display());
    assert_eq!(
        validate_host_open_path_with_allow(&trav, false, &blocked, &allowed, false),
        Err("forbidden")
    );

    // Symlink inside desktop-plugins targeting `.env` stays forbidden.
    #[cfg(unix)]
    {
        let link = pdir.join("leak.env");
        std::os::unix::fs::symlink(&env_file, &link).unwrap();
        assert_eq!(
            validate_host_open_path_with_allow(&s(&link), false, &blocked, &allowed, false),
            Err("forbidden")
        );
    }

    let _ = std::fs::remove_dir_all(base);
}

fn test_host_msgs(rec: &wings_webview::RecordingWebView) -> Vec<Value> {
    const PFX: &str = "evaluate_script window.__wingsRecv&&window.__wingsRecv(";
    rec.calls()
        .into_iter()
        .filter_map(|c| serde_json::from_str(c.strip_prefix(PFX)?.strip_suffix(')')?).ok())
        .collect()
}

fn mount_test_view(
    ws: &mut crate::workspace::WingsWorkspace,
    cx: &mut App,
) -> wings_webview::RecordingWebView {
    let bh = wings_webview::BrowserHost::recording(Default::default(), Default::default(), None);
    let rec = wings_webview::RecordingWebView::new(&wings_webview::WebViewConfig::default(), bh);
    let cl = rec.clone();
    ws.secondary.slot_handle = Some(
        cx.update_global::<WebViewHostGlobal, _>(|g, _| {
            g.test_host_mut()
                .ensure_surface_with(SecondarySurface::Plugins, || Ok((Box::new(cl), None)))
        })
        .unwrap(),
    );
    rec
}

#[gpui::test]
fn live_bridge_plugin_files_deep_link_and_watcher_wiring(cx: &mut gpui::TestAppContext) {
    use crate::RuntimeOptions;
    use crate::bridge_ops_plugin_files::{
        PluginFileAccess, PluginFileGrantsStore, add_grant, finish_plugin_files_request,
    };
    use crate::globals::{deep_link::ConfirmedDeepLinks, register_globals};
    use crate::workspace::WingsWorkspace;

    install_test_guards();
    let base = fresh_dir("wire3");
    let cfg = base.join("cfg");
    let folder = base.join("docs");
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::create_dir_all(&folder).unwrap();

    let opts = RuntimeOptions {
        fixture_mode: true,
        ..RuntimeOptions::default()
    };
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        assert!(!post_bridge_if_mounted(
            cx,
            PortalBridgeToWeb::PluginFilesChanged {
                plugin_id: "demo".into(),
            },
        ));
        cx.default_global::<ConfirmedDeepLinks>()
            .push(json!({ "kind": "plugin", "name": "install", "params": { "catalog": "a" } }));
        cx.default_global::<ConfirmedDeepLinks>()
            .push(json!({ "kind": "plugin", "name": "install", "params": { "catalog": "b" } }));
    });
    let win = cx.add_window(|w, cx| WingsWorkspace::new_for_options(opts, w, cx));
    let rec = win
        .update(cx, |ws, w, cx| {
            // Unmounted signalDeepLinkReady must not drain confirmed payloads.
            let sig = json!({
                "type": "guest.bridge",
                "payload": { "id": "dl0", "method": "signalDeepLinkReady", "args": [] }
            });
            ws.process_bridge_message(PORTAL_BRIDGE_HANDLER, &sig.to_string(), w, cx);
            assert_eq!(cx.global::<ConfirmedDeepLinks>().len(), 2);

            let rec = mount_test_view(ws, cx);
            cx.update_global::<WebViewHostGlobal, _>(|g, _| g.test_host_mut().mark_ready());
            let (wtx, wrx) = async_channel::bounded(MAX_WATCH_EVENTS);
            spawn_watch_event_pump(wrx, cx).detach();
            let _ = wtx.try_send(WatchChangeEvent {
                id: "w1".into(),
                path: "a".into(),
                url: "file:///a".into(),
            });
            let _ = wtx.try_send(WatchChangeEvent {
                id: "w1".into(),
                path: "b".into(),
                url: "file:///b".into(),
            });

            // Mounted signalDeepLinkReady replies ok and drains FIFO.
            let sig_ok = json!({
                "type": "guest.bridge",
                "payload": { "id": "dl1", "method": "signalDeepLinkReady", "args": [] }
            });
            ws.process_bridge_message(PORTAL_BRIDGE_HANDLER, &sig_ok.to_string(), w, cx);
            assert!(cx.global::<ConfirmedDeepLinks>().is_empty());

            // pluginFiles.request rejects invalid id and fails closed when OS-denied.
            let bad = json!({
                "type": "guest.bridge",
                "payload": { "id": "pf1", "method": "pluginFiles.request", "args": ["bad/id"] }
            });
            ws.process_bridge_message(PORTAL_BRIDGE_HANDLER, &bad.to_string(), w, cx);
            let denied = json!({
                "type": "guest.bridge",
                "payload": { "id": "pf2", "method": "pluginFiles.request", "args": ["demo"] }
            });
            ws.process_bridge_message(PORTAL_BRIDGE_HANDLER, &denied.to_string(), w, cx);

            // deliver_plugin_files_reply emits PluginFilesChanged only when folder is non-null.
            let target = current_host_op_target(&ws.secondary, cx);
            let store = PluginFileGrantsStore::new(cfg.clone());
            let ok_reply = finish_plugin_files_request(&store, "demo", Some(&folder));
            assert!(deliver_plugin_files_reply(
                &ws.secondary,
                target,
                "pf3",
                "demo".into(),
                ok_reply,
                cx,
            ));
            let cancel_reply = finish_plugin_files_request(&store, "demo", None);
            assert!(deliver_plugin_files_reply(
                &ws.secondary,
                target,
                "pf4",
                "demo".into(),
                cancel_reply,
                cx,
            ));

            // Deferred pluginFiles.revoke emits PluginFilesChanged only when removed > 0.
            ws.secondary.upstream().set_connection_store_dir(cfg.clone());
            let grant = add_grant(&store, "rev", &folder, PluginFileAccess::ReadWrite).unwrap();
            let rev1 = json!({
                "type": "guest.bridge",
                "payload": { "id": "rv1", "method": "pluginFiles.revoke", "args": ["rev", grant.id] }
            });
            ws.process_bridge_message(PORTAL_BRIDGE_HANDLER, &rev1.to_string(), w, cx);
            rec
        })
        .unwrap();
    cx.run_until_parked();
    let rev2 = json!({
        "type": "guest.bridge",
        "payload": { "id": "rv2", "method": "pluginFiles.revoke", "args": ["rev", "missing"] }
    });
    win.update(cx, |ws, w, cx| {
        ws.process_bridge_message(PORTAL_BRIDGE_HANDLER, &rev2.to_string(), w, cx);
    })
    .unwrap();
    cx.run_until_parked();

    let msgs = test_host_msgs(&rec);
    let reply_for = |id: &str| {
        msgs.iter()
            .find(|m| m["type"] == "host.bridgeResponse" && m["payload"]["id"] == id)
            .map(|m| m["payload"]["payload"].clone())
    };
    assert_eq!(reply_for("dl1"), Some(json!({ "ok": true })));
    assert_eq!(reply_for("pf1").unwrap()["error"], json!("invalid-plugin"));
    assert_eq!(
        reply_for("pf2"),
        Some(json!({ "ok": false, "error": "unavailable" }))
    );
    assert!(reply_for("pf3").unwrap()["folder"].is_object());
    assert!(reply_for("pf4").unwrap()["folder"].is_null());
    assert_eq!(reply_for("rv1"), Some(json!({ "ok": true, "removed": 1 })));
    assert_eq!(reply_for("rv2"), Some(json!({ "ok": true, "removed": 0 })));

    let changed: Vec<_> = msgs
        .iter()
        .filter(|m| m["type"] == "host.pluginFilesChanged")
        .map(|m| m["payload"]["pluginId"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(changed, vec!["demo".to_owned(), "rev".to_owned()]);

    let deep: Vec<_> = msgs
        .iter()
        .filter(|m| m["type"] == "host.deepLink")
        .map(|m| {
            m["payload"]["params"]["catalog"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    assert_eq!(deep, vec!["a".to_owned(), "b".to_owned()]);

    let watch: Vec<_> = msgs
        .iter()
        .filter(|m| m["type"] == "host.previewFileChanged")
        .collect();
    assert_eq!(watch.len(), 1);
    assert_eq!(watch[0]["payload"]["path"], json!("b"));
    let _ = std::fs::remove_dir_all(base);
}

#[gpui::test]
fn live_bridge_rejects_unowned_or_stale_slot_for_host_ops_and_plugin_files(
    cx: &mut gpui::TestAppContext,
) {
    use crate::RuntimeOptions;
    use crate::bridge_ops_plugin_files::list_grants;
    use crate::globals::{SecondaryHostMeta, register_globals, set_secondary_host_meta};

    install_test_guards();
    let base = fresh_dir("l3-slot");
    let cfg = base.join("cfg");
    let folder = base.join("docs");
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::create_dir_all(&folder).unwrap();

    let opts = RuntimeOptions {
        fixture_mode: true,
        ..RuntimeOptions::default()
    };
    cx.update(|cx| register_globals(cx, opts.clone(), None));
    let win1 = cx.add_window(|w, cx| WingsWorkspace::new_for_options(opts.clone(), w, cx));
    let win2 = cx.add_window(|w, cx| WingsWorkspace::new_for_options(opts, w, cx));
    let id2 = win2.read_with(cx, |ws, _| ws.secondary.host_id).unwrap();

    let pf_bad = json!({
        "type": "guest.bridge",
        "payload": { "id": "pf-stale", "method": "pluginFiles.request", "args": ["bad/id"] }
    })
    .to_string();
    let notify = json!({
        "type": "guest.notify",
        "payload": { "id": "n-stale", "title": "Stale" }
    })
    .to_string();
    let dlg = json!({
        "type": "guest.dialog",
        "payload": { "id": "d-stale", "op": "selectPaths", "options": {} }
    })
    .to_string();

    // 1. Different owner_host rejects even when slot_handle == current_handle().
    let (rec1, id1, t1) = win1
        .update(cx, |ws, w, cx| {
            let rec = mount_test_view(ws, cx);
            cx.update_global::<WebViewHostGlobal, _>(|g, _| g.test_host_mut().mark_ready());
            let id1 = ws.secondary.host_id;
            let t1 = owned_host_op_target(&ws.secondary, cx).unwrap();
            set_secondary_host_meta(
                SecondaryHostMeta {
                    owner_host: Some(id2),
                    ..Default::default()
                },
                cx,
            );
            assert_eq!(owned_host_op_target(&ws.secondary, cx), None);
            assert!(
                ws.process_bridge_message(PORTAL_BRIDGE_HANDLER, &pf_bad, w, cx)
                    .is_none()
            );
            assert!(
                ws.process_bridge_message(PORTAL_BRIDGE_HANDLER, &notify, w, cx)
                    .is_none()
            );
            assert!(
                ws.process_bridge_message(PORTAL_BRIDGE_HANDLER, &dlg, w, cx)
                    .is_none()
            );
            spawn_plugin_files_request(ws, "pf-direct", &[json!("bad/id")], Some(t1), w, cx);
            assert!(ws.shell.toasts.is_empty() && test_host_msgs(&rec).is_empty());
            (rec, id1, t1)
        })
        .unwrap();

    // 2. Stale slot_handle after eviction/re-mount rejects even when owner_host is None.
    let (rec2, t2) = win2
        .update(cx, |ws, _, cx| {
            set_secondary_host_meta(SecondaryHostMeta::default(), cx);
            cx.update_global::<WebViewHostGlobal, _>(|g, _| g.test_host_mut().force_evict());
            let rec = mount_test_view(ws, cx);
            cx.update_global::<WebViewHostGlobal, _>(|g, _| g.test_host_mut().mark_ready());
            let t2 = owned_host_op_target(&ws.secondary, cx).unwrap();
            assert_ne!(t1, t2);
            (rec, t2)
        })
        .unwrap();
    win1.update(cx, |ws, w, cx| {
        assert_eq!(owned_host_op_target(&ws.secondary, cx), None);
        assert!(
            ws.process_bridge_message(PORTAL_BRIDGE_HANDLER, &pf_bad, w, cx)
                .is_none()
        );
        assert!(
            ws.process_bridge_message(PORTAL_BRIDGE_HANDLER, &notify, w, cx)
                .is_none()
        );
        assert!(ws.shell.toasts.is_empty());
        assert!(test_host_msgs(&rec1).is_empty() && test_host_msgs(&rec2).is_empty());
    })
    .unwrap();

    // 3. Post-picker eviction skips finish_plugin_files_request (no grant persisted).
    let (tx1, rx1) = async_channel::bounded::<Option<PathBuf>>(1);
    let cfg1 = cfg.clone();
    win2.update(cx, |ws, w, cx| {
        set_secondary_host_meta(
            SecondaryHostMeta {
                owner_host: Some(id2),
                ..Default::default()
            },
            cx,
        );
        // Also check slot_handle == None is rejected.
        let saved = ws.secondary.slot_handle.take();
        assert_eq!(owned_host_op_target(&ws.secondary, cx), None);
        assert!(
            ws.process_bridge_message(PORTAL_BRIDGE_HANDLER, &pf_bad, w, cx)
                .is_none()
        );
        ws.secondary.slot_handle = saved;
        spawn_plugin_files_finish(
            "pf-evicted".into(),
            "demo".into(),
            t2,
            PluginFileGrantsStore::new(cfg1),
            async move { rx1.recv().await.ok().flatten() },
            w,
            cx,
        );
    })
    .unwrap();
    let (rec3, t3) = win1
        .update(cx, |ws, _, cx| {
            cx.update_global::<WebViewHostGlobal, _>(|g, _| g.test_host_mut().force_evict());
            let rec = mount_test_view(ws, cx);
            cx.update_global::<WebViewHostGlobal, _>(|g, _| g.test_host_mut().mark_ready());
            set_secondary_host_meta(
                SecondaryHostMeta {
                    owner_host: Some(id1),
                    ..Default::default()
                },
                cx,
            );
            let t3 = owned_host_op_target(&ws.secondary, cx).unwrap();
            (rec, t3)
        })
        .unwrap();
    tx1.send_blocking(Some(folder.clone())).unwrap();
    cx.run_until_parked();
    let store = PluginFileGrantsStore::new(cfg.clone());
    assert!(list_grants(&store, "demo").unwrap().is_empty());
    assert!(test_host_msgs(&rec2).is_empty() && test_host_msgs(&rec3).is_empty());

    // 4. Mid-picker surface switch skips finish_plugin_files_request; live slot persists.
    let (tx2, rx2) = async_channel::bounded::<Option<PathBuf>>(1);
    let (tx3, rx3) = async_channel::bounded::<Option<PathBuf>>(1);
    let (cfg2, cfg3) = (cfg.clone(), cfg.clone());
    win1.update(cx, |ws, w, cx| {
        spawn_plugin_files_finish(
            "pf-nav".into(),
            "demo".into(),
            t3,
            PluginFileGrantsStore::new(cfg2),
            async move { rx2.recv().await.ok().flatten() },
            w,
            cx,
        );
        let h4 = cx
            .update_global::<WebViewHostGlobal, _>(|g, _| {
                g.test_host_mut()
                    .ensure_surface_with(SecondarySurface::Settings, || {
                        let bh = wings_webview::BrowserHost::recording(
                            Default::default(),
                            Default::default(),
                            None,
                        );
                        Ok((
                            Box::new(wings_webview::RecordingWebView::new(
                                &wings_webview::WebViewConfig::default(),
                                bh,
                            )),
                            None,
                        ))
                    })
            })
            .unwrap();
        ws.secondary.slot_handle = Some(h4);
        let t4 = owned_host_op_target(&ws.secondary, cx).unwrap();
        spawn_plugin_files_finish(
            "pf-ok".into(),
            "demo".into(),
            t4,
            PluginFileGrantsStore::new(cfg3),
            async move { rx3.recv().await.ok().flatten() },
            w,
            cx,
        );
    })
    .unwrap();
    tx2.send_blocking(Some(folder.clone())).unwrap();
    cx.run_until_parked();
    assert!(list_grants(&store, "demo").unwrap().is_empty());
    tx3.send_blocking(Some(folder)).unwrap();
    cx.run_until_parked();
    assert_eq!(list_grants(&store, "demo").unwrap().len(), 1);
    let msgs = test_host_msgs(&rec3);
    assert!(
        msgs.iter()
            .any(|m| m["type"] == "host.bridgeResponse" && m["payload"]["id"] == "pf-ok")
    );
    assert!(msgs.iter().any(|m| m["type"] == "host.pluginFilesChanged"));
    let _ = std::fs::remove_dir_all(base);
}

#[test]
fn launchable_extensions_match_upstream_and_route_to_reveal() {
    assert_eq!(LAUNCHABLE_EXTENSIONS.len(), 99);
    let added = [
        ".website",
        ".library-ms",
        ".search-ms",
        ".searchconnector-ms",
        ".diagcab",
        ".inetloc",
        ".fileloc",
        ".afploc",
        ".ftploc",
        ".vncloc",
        ".mailloc",
        ".mobileconfig",
        ".provisionprofile",
        ".mobileprovision",
    ];
    for ext in added {
        let lower = format!("/tmp/sample{ext}");
        let upper = format!("/tmp/sample{}", ext.to_ascii_uppercase());
        assert!(is_launchable_extension(Path::new(&lower)), "lower {ext}");
        assert!(is_launchable_extension(Path::new(&upper)), "upper {ext}");
        assert!(should_reveal_host_path(
            "openPath",
            Path::new(&lower),
            Path::new(&lower)
        ));
    }
    for extra in [
        r"C:\Users\sample\Downloads\find.searchConnector-ms",
        "/tmp/setup.exe.",
        "/tmp/setup.EXE ",
        "/tmp/Tool.APP/",
        "/tmp/run.SH",
        "/tmp/launch.desktop",
    ] {
        assert!(is_launchable_extension(Path::new(extra)), "extra {extra}");
    }
    for safe in [
        "/tmp/notes.txt",
        "/tmp/photo.PNG",
        "/tmp/report.pdf",
        "/tmp/Documents",
        "/tmp/.exe",
        r"C:\dir.exe\readme",
        "/tmp/archive.tar.gz",
    ] {
        assert!(!is_launchable_extension(Path::new(safe)), "safe {safe}");
        assert!(!should_reveal_host_path(
            "openPath",
            Path::new(safe),
            Path::new(safe)
        ));
        assert!(should_reveal_host_path(
            "revealPath",
            Path::new(safe),
            Path::new(safe)
        ));
    }
    assert!(should_reveal_host_path(
        "openPath",
        Path::new("/tmp/notes.pdf"),
        Path::new("/tmp/Tool.app")
    ));
    assert!(should_reveal_host_path(
        "openDir",
        Path::new("/tmp/docs-link"),
        Path::new("/tmp/Tool.app")
    ));
    assert!(!should_reveal_host_path(
        "openDir",
        Path::new("/tmp/docs"),
        Path::new("/tmp/docs")
    ));
}
