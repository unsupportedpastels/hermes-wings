use super::fs_ops::{TempDirGuard, next_nonce, swap_staged_dir_with};
use super::*;
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, ErrorKind};

struct TestDir(PathBuf);

impl TestDir {
    fn new(label: &str) -> Self {
        let base = std::env::temp_dir();
        let dir = base.join(format!("wings-pi-{label}-{}", next_nonce()));
        fs::create_dir_all(&dir).expect("create test dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn write(&self, rel: &str, bytes: &[u8]) {
        let p = self.0.join(rel);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).expect("create parent");
        }
        fs::write(p, bytes).expect("write fixture");
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct FakeFetcher {
    result: Result<(String, HashMap<String, Vec<u8>>), FetchError>,
    symlinks: Vec<(String, String)>,
}

impl RepoFetcher for FakeFetcher {
    fn fetch_repo(
        &self,
        _spec: &PluginRepoSpec,
        _pin: Option<&str>,
        dest_dir: &Path,
    ) -> Result<FetchedRepo, FetchError> {
        let (sha, files) = match &self.result {
            Ok(v) => v,
            Err(e) => return Err(e.clone()),
        };
        for (rel, data) in files {
            let p = dest_dir.join(rel);
            if let Some(parent) = p.parent() {
                fs::create_dir_all(parent).expect("mkdir");
            }
            fs::write(p, data).expect("write");
        }
        #[cfg(unix)]
        for (link_rel, target) in &self.symlinks {
            let p = dest_dir.join(link_rel);
            if let Some(parent) = p.parent() {
                fs::create_dir_all(parent).expect("mkdir");
            }
            std::os::unix::fs::symlink(target, p).expect("symlink");
        }
        #[cfg(not(unix))]
        let _ = &self.symlinks;
        Ok(FetchedRepo {
            head_sha: sha.clone(),
        })
    }
}

fn sample_sha(ch: char) -> String {
    std::iter::repeat_n(ch, 40).collect()
}

fn sample_origin() -> PluginOriginRecord {
    PluginOriginRecord {
        catalog_name: "accent-picker".into(),
        repo: "https://github.com/example-org/accent-picker.git".into(),
        sha: sample_sha('a'),
        pin: None,
    }
}

#[test]
fn deep_link_parses_valid_hermes_and_dev_schemes() {
    let uri = "hermes://plugin/install?repo=example-org%2Fdemo-plugin&enable=0&force=1&ref=v1.2.3&subpath=plugins%2Fdemo&id=demo-ui";
    let action = parse_plugin_install_deep_link(uri).expect("valid");
    assert_eq!(
        action,
        DeepLinkAction::PluginInstall {
            scheme: DeepLinkScheme::Hermes,
            spec: PluginRepoSpec {
                owner: "example-org".into(),
                repo: "demo-plugin".into(),
                git_url: "https://github.com/example-org/demo-plugin.git".into(),
                git_ref: Some("v1.2.3".into()),
                subpath: Some("plugins/demo".into()),
            },
            plugin_id: Some("demo-ui".into()),
            enable: false,
            force: true,
            legacy_hint: None,
        }
    );
    let payload = action.to_bridge_payload().expect("payload");
    assert_eq!(payload["kind"], "plugin");
    assert_eq!(payload["name"], "install");
    assert_eq!(payload["params"]["enable"], "0");
    assert_eq!(payload["params"]["force"], "1");
    assert_eq!(payload["params"]["id"], "demo-ui");

    let dev = parse_plugin_install_deep_link("HERMES-DEV://plugin/install?identifier=o/r")
        .expect("dev scheme");
    assert_eq!(
        dev,
        DeepLinkAction::PluginInstall {
            scheme: DeepLinkScheme::HermesDev,
            spec: PluginRepoSpec {
                owner: "o".into(),
                repo: "r".into(),
                git_url: "https://github.com/o/r.git".into(),
                git_ref: None,
                subpath: None,
            },
            plugin_id: None,
            enable: true,
            force: false,
            legacy_hint: None,
        }
    );
}

#[test]
fn deep_link_catalog_claims_link_and_ignores_repo() {
    let uri = "hermes://plugin/install?catalog=%20web-search-plus%20&repo=file:///etc/passwd";
    assert_eq!(
        parse_plugin_install_deep_link(uri).expect("catalog"),
        DeepLinkAction::PluginCatalogInstall {
            scheme: DeepLinkScheme::Hermes,
            name: "web-search-plus".into(),
        }
    );
    // Empty or bogus catalog must fail instead of falling through to repo.
    assert!(parse_plugin_install_deep_link("hermes://plugin/install?catalog=&repo=o/r").is_err());
    assert!(
        parse_plugin_install_deep_link("hermes://plugin/install?catalog=../bad&repo=o/r").is_err()
    );
}

#[test]
fn deep_link_supports_legacy_hints_launch_and_ignore() {
    assert!(matches!(
        parse_plugin_install_deep_link("hermes://plugin-agent?repo=o/r").unwrap(),
        DeepLinkAction::PluginInstall {
            legacy_hint: Some(PluginInstallLegacyHint::Agent),
            ..
        }
    ));
    assert!(matches!(
        parse_plugin_install_deep_link("hermes://plugin-desktop/o/r").unwrap(),
        DeepLinkAction::PluginInstall {
            legacy_hint: Some(PluginInstallLegacyHint::Desktop),
            ..
        }
    ));
    assert_eq!(
        parse_plugin_install_deep_link("hermes://launch/chat?x=%").unwrap(),
        DeepLinkAction::Launch {
            scheme: DeepLinkScheme::Hermes
        }
    );
    assert_eq!(
        parse_plugin_install_deep_link("hermes://settings/plugins").unwrap(),
        DeepLinkAction::Ignore
    );
}

#[test]
fn deep_link_rejects_unsafe_schemes_credentials_traversal_and_oversized() {
    let cases = [
        "",
        "http://github.com/o/r",
        "https://github.com/o/r",
        "file:///etc/passwd",
        "javascript:alert(1)",
        "hermes:plugin/install?repo=o/r",
        "hermes://user@plugin/install?repo=o/r",
        "hermes://user:pw@plugin/install?repo=o/r",
        "hermes://plugin:80/install?repo=o/r",
        "hermes://plugin/install",
        "hermes://plugin/install?repo=http://github.com/o/r",
        "hermes://plugin/install?repo=file:///etc/passwd",
        "hermes://plugin/install?repo=javascript:alert(1)",
        "hermes://plugin/install?repo=https://user@github.com/o/r",
        "hermes://plugin/install?repo=https://user:pass@github.com/o/r",
        "hermes://plugin/install?repo=https://evil.example/o/r",
        "hermes://plugin/install?repo=git@github.com:o/r.git",
        "hermes://plugin/install?repo=ssh://github.com/o/r.git",
        "hermes://plugin/install?repo=o/r/../escape",
        "hermes://plugin/install?repo=o/r&subpath=../escape",
        "hermes://plugin/install?repo=o/r&subpath=%2e%2e/escape",
        "hermes://plugin/install?repo=o/r&ref=main..dev",
        "hermes://plugin/install?repo=o/r&ref=--upload-pack=sh",
        "hermes://plugin/install?repo=o/r&id=CON",
        "hermes://plugin/install?repo=o/r&id=../x",
        "hermes://plugin/install?repo=o/r%00",
        "hermes://plugin/install?repo=o/r%0a",
        "hermes://plugin/install?repo=o/r\x00",
        "hermes://plugin/install?repo=o/r\n",
        "hermes://plugin/install?repo=o/r ",
        "hermes://plugin/install?repo=o/r%zz",
        "hermes://plugin/install?repo=https://github.com/o/r/tree/a&ref=b",
        "hermes://plugin/install?repo=o/r/a&subpath=b",
    ];
    for uri in cases {
        assert!(
            parse_plugin_install_deep_link(uri).is_err(),
            "expected rejection for {uri:?}"
        );
    }
    let prefix = "hermes://plugin/install?repo=o/r&pad=";
    let exact = format!("{prefix}{}", "a".repeat(MAX_DEEP_LINK_BYTES - prefix.len()));
    assert_eq!(exact.len(), MAX_DEEP_LINK_BYTES);
    assert!(parse_plugin_install_deep_link(&exact).is_ok());

    let over = format!("{exact}a");
    assert_eq!(over.len(), MAX_DEEP_LINK_BYTES + 1);
    assert!(parse_plugin_install_deep_link(&over).is_err());
}

#[test]
fn repo_spec_parses_shorthand_and_github_urls() {
    let short = parse_and_validate_repo_spec("NousResearch/hermes-example-plugins").unwrap();
    assert_eq!(
        short.git_url,
        "https://github.com/NousResearch/hermes-example-plugins.git"
    );
    assert_eq!(short.subpath, None);
    assert_eq!(short.default_folder_name(), "hermes-example-plugins");

    let mono = parse_and_validate_repo_spec("o/r/plugins/alerts/desktop").unwrap();
    assert_eq!(mono.subpath.as_deref(), Some("plugins/alerts/desktop"));
    assert_eq!(mono.default_folder_name(), "alerts");

    let tree = parse_and_validate_repo_spec("https://github.com/o/r/tree/main/pkg/ui").unwrap();
    assert_eq!(tree.git_ref.as_deref(), Some("main"));
    assert_eq!(tree.subpath.as_deref(), Some("pkg/ui"));

    let hash = parse_and_validate_repo_spec("https://github.com/o/r.git#nested/plugin").unwrap();
    assert_eq!(hash.subpath.as_deref(), Some("nested/plugin"));

    let dotgit = parse_and_validate_repo_spec("https://github.com/o/r.git/sub/dir").unwrap();
    assert_eq!(dotgit.subpath.as_deref(), Some("sub/dir"));

    for bad in [
        "",
        "only-one",
        "-owner/repo",
        "owner/-repo",
        "owner/..",
        "owner/repo/../x",
        "http://github.com/o/r",
        "https://github.com.evil.example/o/r",
        "https://github.com/o/r/tree/",
        "https://github.com/o/r/issues/1",
        "https://github.com/o/r?x=1",
        "https://github.com/o/r#/abs",
        "o/r#a%2e%2e",
        "file:///tmp/repo",
    ] {
        assert!(
            parse_and_validate_repo_spec(bad).is_err(),
            "expected rejection for {bad:?}"
        );
    }
}

#[test]
fn plugin_id_rejects_traversal_and_windows_reserved_names() {
    for good in ["a", "accent-picker", "my_plugin.v2", "Plugin-9"] {
        assert!(validate_plugin_id(good).is_ok(), "expected ok for {good:?}");
    }
    let long = "x".repeat(MAX_PLUGIN_ID_CHARS + 1);
    for bad in [
        "",
        ".",
        "..",
        "a..b",
        ".hidden",
        "gizmo.",
        "a/b",
        "a\\b",
        "C:foo",
        "with space",
        "nul .js",
        "CON",
        "con.txt",
        "PRN",
        "AUX",
        "NUL",
        "nul.js",
        "COM0",
        "COM1",
        "com9.tar.gz",
        "COM¹",
        "LPT1",
        "lpt9",
        "LPT³",
        "CONIN$",
        "CLOCK$",
        "bad\x01id",
        &long,
    ] {
        assert!(
            validate_plugin_id(bad).is_err(),
            "expected rejection for {bad:?}"
        );
    }
}

#[test]
fn origin_record_round_trips_and_omits_matching_pin() {
    let mut rec = sample_origin();
    rec.pin = Some(sample_sha('a'));
    let json_text = rec.to_json_pretty().unwrap();
    assert!(json_text.ends_with('\n'));
    assert!(!json_text.contains("\"pin\""));
    let parsed = PluginOriginRecord::from_json_str(&json_text).unwrap();
    assert_eq!(parsed.catalog_name, "accent-picker");
    assert_eq!(parsed.pin, None);

    rec.pin = Some(sample_sha('b'));
    let tagged = rec.to_json_pretty().unwrap();
    assert!(tagged.contains("\"pin\""));
    let parsed_tagged = PluginOriginRecord::from_json_str(&tagged).unwrap();
    assert_eq!(parsed_tagged.pin.as_deref(), Some(sample_sha('b').as_str()));

    assert!(PluginOriginRecord::from_json_str("{\"catalogName\":\"x\"}").is_err());
    assert!(
        PluginOriginRecord::from_json_str(
            "{\"catalogName\":\"../x\",\"repo\":\"r\",\"sha\":\"a\"}"
        )
        .is_err()
    );
}

#[test]
fn install_from_staged_dir_happy_path_and_strips_forged_markers() {
    let root = TestDir::new("root-ok");
    let staged = TestDir::new("staged-ok");
    staged.write("plugin.js", b"export default { id: 'accent-picker' };\n");
    staged.write("assets/icon.txt", b"ok");
    staged.write(PACKAGE_MARKER, b"{\"package\":\"forged\"}");
    staged.write(INSTALL_ORIGIN, b"{\"catalogName\":\"forged\"}");

    let origin = sample_origin();
    let installed = install_from_staged_dir(root.path(), staged.path(), "accent-picker", &origin)
        .expect("install");
    assert_eq!(installed, root.path().join("accent-picker"));
    assert_eq!(
        fs::read_to_string(installed.join("plugin.js")).unwrap(),
        "export default { id: 'accent-picker' };\n"
    );
    assert_eq!(fs::read(installed.join("assets/icon.txt")).unwrap(), b"ok");
    assert!(!installed.join(PACKAGE_MARKER).exists());

    let saved_origin = PluginOriginRecord::from_json_str(
        &fs::read_to_string(installed.join(INSTALL_ORIGIN)).unwrap(),
    )
    .unwrap();
    assert_eq!(saved_origin, origin);
    // No leftover hidden staging or backup directories.
    let entries: Vec<_> = fs::read_dir(root.path()).unwrap().collect();
    assert_eq!(entries.len(), 1);
}

#[cfg(unix)]
#[test]
fn install_from_staged_dir_rejects_nested_and_root_symlinks() {
    let root = TestDir::new("root-sym");
    let staged = TestDir::new("staged-sym");
    staged.write("plugin.js", b"export default {};");
    fs::create_dir_all(staged.path().join("sub")).unwrap();
    std::os::unix::fs::symlink("/etc/hostname", staged.path().join("sub/leak.txt")).unwrap();

    let err = install_from_staged_dir(root.path(), staged.path(), "demo", &sample_origin())
        .expect_err("must reject nested symlink");
    assert!(matches!(err, PluginInstallError::SymlinkRejected(_)));
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
}

#[test]
fn install_from_staged_dir_rejects_oversized_plugin_js_and_missing_entry() {
    let root = TestDir::new("root-big");
    let staged = TestDir::new("staged-big");
    let f = File::create(staged.path().join("plugin.js")).unwrap();
    f.set_len(PLUGIN_SOURCE_MAX_BYTES + 1).unwrap();

    let err = install_from_staged_dir(root.path(), staged.path(), "demo", &sample_origin())
        .expect_err("must reject > 16 MiB plugin.js");
    assert!(matches!(err, PluginInstallError::EntryTooLarge { .. }));
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);

    let empty = TestDir::new("staged-empty");
    let missing = install_from_staged_dir(root.path(), empty.path(), "demo", &sample_origin())
        .expect_err("must reject missing plugin.js");
    assert!(matches!(missing, PluginInstallError::InvalidSource(_)));
}

#[test]
fn install_from_staged_dir_rejects_too_many_files_and_oversized_tree() {
    let root = TestDir::new("root-limits");
    let staged = TestDir::new("staged-tree");
    staged.write("plugin.js", b"export default {};");
    let blob = File::create(staged.path().join("blob.bin")).unwrap();
    blob.set_len(DESKTOP_TREE_MAX_BYTES).unwrap();
    let err = install_from_staged_dir(root.path(), staged.path(), "demo", &sample_origin())
        .expect_err("must reject > 64 MiB tree");
    assert!(matches!(err, PluginInstallError::TreeTooLarge { .. }));

    let many = TestDir::new("staged-many");
    many.write("plugin.js", b"export default {};");
    for i in 0..MAX_PLUGIN_FILES {
        many.write(&format!("f{i}.txt"), b"x");
    }
    let err = install_from_staged_dir(root.path(), many.path(), "demo", &sample_origin())
        .expect_err("must reject > 2000 files");
    assert!(matches!(err, PluginInstallError::TooManyFiles { .. }));
}

#[test]
fn install_from_staged_dir_refuses_unified_package_half_overwrite() {
    let root = TestDir::new("root-uni");
    root.write("demo/plugin.js", b"old-unified");
    root.write(
        "demo/.hermes-package.json",
        b"{\"package\":\"demo\",\"source\":\"/x\",\"sourceMtimeMs\":0}",
    );

    let staged = TestDir::new("staged-uni");
    staged.write("plugin.js", b"new-standalone");

    let err = install_from_staged_dir(root.path(), staged.path(), "demo", &sample_origin())
        .expect_err("must refuse overwriting unified half");
    assert!(matches!(err, PluginInstallError::UnifiedHalfProtected(_)));
    assert_eq!(
        fs::read_to_string(root.path().join("demo/plugin.js")).unwrap(),
        "old-unified"
    );
}

#[test]
fn install_update_in_place_replaces_and_rolls_back_on_rename_failure() {
    let root = TestDir::new("root-upd");
    let v1 = TestDir::new("v1");
    v1.write("plugin.js", b"v1");
    install_from_staged_dir(root.path(), v1.path(), "demo", &sample_origin()).unwrap();

    let v2 = TestDir::new("v2");
    v2.write("plugin.js", b"v2");
    install_from_staged_dir(root.path(), v2.path(), "demo", &sample_origin()).unwrap();
    assert_eq!(fs::read(root.path().join("demo/plugin.js")).unwrap(), b"v2");

    // Simulate rename(staging, target) failing after target -> backup succeeded.
    let target = root.path().join("demo");
    let staging = root.path().join(".demo.staging-test");
    let backup = root.path().join(".demo.backup-test");
    fs::create_dir(&staging).unwrap();
    fs::write(staging.join("plugin.js"), b"v3-broken").unwrap();
    let _guard = TempDirGuard(Some(staging.clone()));
    let mut calls = 0usize;
    let err = swap_staged_dir_with(&staging, &target, &backup, true, |from, to| {
        calls += 1;
        if calls == 2 {
            Err(io::Error::new(ErrorKind::PermissionDenied, "injected"))
        } else {
            fs::rename(from, to)
        }
    })
    .expect_err("second rename fails");
    assert!(err.to_string().contains("restored previous copy"));
    assert_eq!(fs::read(target.join("plugin.js")).unwrap(), b"v2");
    assert!(!backup.exists());
}

#[test]
fn probe_and_install_orchestration_offline_with_fake_fetcher() {
    let mut files = HashMap::new();
    files.insert(
        "plugin.yaml".into(),
        b"name: dual-pkg\ncapabilities:\n  - z.cap\n  - a.cap\n  - a.cap\n".to_vec(),
    );
    files.insert("dashboard/manifest.json".into(), b"{}".to_vec());
    files.insert("desktop/plugin.js".into(), b"export default {};".to_vec());
    let sha = sample_sha('c');
    let fetcher = FakeFetcher {
        result: Ok((sha.clone(), files)),
        symlinks: Vec::new(),
    };

    let probe = probe_plugin_repo(&fetcher, "example-org/repo", Some(&sha.to_uppercase()));
    assert!(probe.ok);
    assert!(probe.agent && probe.desktop);
    assert_eq!(probe.agent_name.as_deref(), Some("dual-pkg"));
    assert_eq!(probe.desktop_name.as_deref(), Some("repo"));
    assert_eq!(
        probe.declared_capabilities,
        Some(vec!["a.cap".into(), "z.cap".into()])
    );
    assert_eq!(probe.sha.as_deref(), Some(sha.as_str()));

    let root = TestDir::new("root-orch");
    let tag_sha = sample_sha('d');
    let res = install_desktop_plugin(
        &fetcher,
        "example-org/repo",
        root.path(),
        &DesktopPluginInstallOptions {
            force: false,
            sha: Some(tag_sha.clone()),
            catalog_name: Some("dual-pkg".into()),
        },
    );
    assert!(res.ok, "install failed: {:?}", res.error);
    assert_eq!(res.plugin_name.as_deref(), Some("dual-pkg"));
    assert!(root.path().join("dual-pkg").join(PACKAGE_MARKER).exists());
    assert!(!root.path().join("dual-pkg").join(INSTALL_ORIGIN).exists());

    // Without force, second install returns exists=true.
    let again = install_desktop_plugin(
        &fetcher,
        "example-org/repo",
        root.path(),
        &DesktopPluginInstallOptions::default(),
    );
    assert!(!again.ok && again.exists);

    // Moved commit sets source_moved=true.
    let moved_fetcher = FakeFetcher {
        result: Err(FetchError::CommitUnavailable("gone".into())),
        symlinks: Vec::new(),
    };
    let moved = install_desktop_plugin(
        &moved_fetcher,
        "example-org/repo",
        root.path(),
        &DesktopPluginInstallOptions {
            force: true,
            sha: Some(sample_sha('e')),
            catalog_name: None,
        },
    );
    assert!(!moved.ok && moved.source_moved);
}

#[test]
fn git_fetcher_hardened_env_and_isolated_guard() {
    crate::install_test_guards();
    let env: HashMap<_, _> = git_hardened_env().into_iter().collect();
    assert_eq!(env.get("GIT_TERMINAL_PROMPT"), Some(&"0"));
    assert_eq!(env.get("GIT_CONFIG_NOSYSTEM"), Some(&"1"));
    assert_eq!(env.get("GIT_CONFIG_GLOBAL"), Some(&NULL_DEVICE));
    assert_eq!(env.get("GIT_ALLOW_PROTOCOL"), Some(&"https"));
    let cfg: HashMap<_, _> = git_hardened_config_pairs().into_iter().collect();
    assert_eq!(cfg.get("core.symlinks"), Some(&"false"));
    assert_eq!(cfg.get("core.hooksPath"), Some(&NULL_DEVICE));
    assert_eq!(resolve_git_binary(), None);
    let fetcher = GitRepoFetcher {
        git_bin: PathBuf::from("git"),
        timeout: Duration::from_secs(GIT_TIMEOUT_SECS),
    };
    let cmd = fetcher.build_command(["status"], None);
    let args: Vec<_> = cmd
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert!(args.windows(2).any(|w| w == ["-c", "core.symlinks=false"]));
    assert!(
        args.windows(2)
            .any(|w| w[0] == "-c" && w[1].starts_with("core.hooksPath="))
    );
    let envs: HashMap<_, _> = cmd
        .get_envs()
        .filter_map(|(k, v)| {
            Some((
                k.to_string_lossy().into_owned(),
                v?.to_string_lossy().into_owned(),
            ))
        })
        .collect();
    assert_eq!(
        envs.get("GIT_TERMINAL_PROMPT").map(String::as_str),
        Some("0")
    );
    assert_eq!(
        envs.get("GIT_CONFIG_NOSYSTEM").map(String::as_str),
        Some("1")
    );
}

#[test]
fn standalone_catalog_adopts_in_place_and_records_tag_pin() {
    let mut files = HashMap::new();
    files.insert(
        "desktop/plugin.js".into(),
        b"export default { id: 'a' };\n".to_vec(),
    );
    files.insert("plugin.yaml".into(), b"name: metadata-only\n".to_vec());
    let commit = sample_sha('1');
    let tag = sample_sha('2');
    let fetcher = FakeFetcher {
        result: Ok((commit.clone(), files)),
        symlinks: Vec::new(),
    };
    let root = TestDir::new("root-adopt");

    // First install without catalog name (no origin file).
    let first = install_desktop_plugin(
        &fetcher,
        "o/accent",
        root.path(),
        &DesktopPluginInstallOptions::default(),
    );
    assert!(first.ok);
    let dir = root.path().join("accent");
    assert!(!dir.join(INSTALL_ORIGIN).exists());
    fs::write(dir.join("keep.txt"), b"stay").unwrap();

    // Second install from catalog with identical plugin.js adopts in place and records tag pin.
    let second = install_desktop_plugin(
        &fetcher,
        "o/accent",
        root.path(),
        &DesktopPluginInstallOptions {
            force: false,
            sha: Some(tag.clone()),
            catalog_name: Some("accent-picker".into()),
        },
    );
    assert!(second.ok);
    assert_eq!(fs::read(dir.join("keep.txt")).unwrap(), b"stay");
    let origin =
        PluginOriginRecord::from_json_str(&fs::read_to_string(dir.join(INSTALL_ORIGIN)).unwrap())
            .unwrap();
    assert_eq!(origin.catalog_name, "accent-picker");
    assert_eq!(origin.sha, commit);
    assert_eq!(origin.pin.as_deref(), Some(tag.as_str()));
}

#[test]
fn component_detection_covers_locales_portable_and_root_precedence() {
    let lp = TestDir::new("det-lang");
    lp.write(
        "plugin.yaml",
        b"name: lang-xx\nprovides_locales:\n  - id: xx\n",
    );
    lp.write("locales/xx.yaml", b"k: v\n");
    let d = detect_plugin_components(lp.path());
    assert!(d.agent && !d.desktop && d.agent_name.as_deref() == Some("lang-xx"));

    let empty_lp = TestDir::new("det-lang-empty");
    empty_lp.write("plugin.yaml", b"name: lang-xx\nprovides_locales: []\n");
    empty_lp.write("locales/xx.yaml", b"k: v\n");
    assert!(!detect_plugin_components(empty_lp.path()).agent);

    let both = TestDir::new("det-both");
    both.write("plugin.json", b"{\"name\":\"portable\"}");
    both.write("plugin.js", b"root");
    both.write("desktop/plugin.js", b"nested");
    let d = detect_plugin_components(both.path());
    assert!(d.agent && d.desktop);
    assert_eq!(d.agent_name.as_deref(), Some("portable"));
    assert_eq!(d.desktop_source_subdir.as_deref(), Some("."));
}

#[test]
fn bridge_entrypoints_validate_identifier_and_respect_isolation() {
    crate::install_test_guards();
    let p_err = handle_probe_bridge_call(&[json!({})]);
    assert_eq!(p_err["ok"], false);
    assert_eq!(p_err["error"], "identifier is required");
    let i_err = handle_install_bridge_call(&[json!({})], Path::new("/tmp"));
    assert_eq!(i_err["ok"], false);
    assert_eq!(i_err["error"], "identifier is required");
    let p_iso = handle_probe_bridge_call(&[json!({"repo":"o/r"})]);
    assert_eq!(p_iso["ok"], false);
    assert_eq!(p_iso["error"], "git is not available");
}
