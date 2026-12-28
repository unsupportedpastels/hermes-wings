use super::super::fs_ops::{declared_capabilities, next_nonce};
use super::super::*;
use super::fetch_commit_args;
use std::collections::HashMap;

struct TmpDir(PathBuf);

impl TmpDir {
    fn new(label: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("wings-pih-{label}-{}", next_nonce()));
        fs::create_dir_all(&dir).expect("create tmp dir");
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

impl Drop for TmpDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct StubFetcher {
    sha: String,
    files: HashMap<String, Vec<u8>>,
}

impl RepoFetcher for StubFetcher {
    fn fetch_repo(
        &self,
        _spec: &PluginRepoSpec,
        _pin: Option<&str>,
        dest_dir: &Path,
    ) -> Result<FetchedRepo, FetchError> {
        for (rel, data) in &self.files {
            let p = dest_dir.join(rel);
            if let Some(parent) = p.parent() {
                fs::create_dir_all(parent).expect("mkdir");
            }
            fs::write(p, data).expect("write");
        }
        Ok(FetchedRepo {
            head_sha: self.sha.clone(),
        })
    }
}

#[test]
fn subpath_rejects_leading_dash_and_dash_segments() {
    for bad in ["-evil", "a/-evil", "--upload-pack=sh"] {
        assert!(validate_subpath(bad).is_err(), "subpath {bad:?}");
    }
    for bad in [
        "o/r/-evil",
        "o/r/pkg/-evil",
        "o/r#--upload-pack=sh",
        "https://github.com/o/r/tree/main/-evil",
    ] {
        assert!(parse_and_validate_repo_spec(bad).is_err(), "spec {bad:?}");
    }
    for uri in [
        "hermes://plugin/install?repo=o/r&subpath=--evil",
        "hermes://plugin/install?repo=o/r&subpath=a/-evil",
        "hermes://plugin-desktop/o/r/-evil",
    ] {
        assert!(parse_plugin_install_deep_link(uri).is_err(), "uri {uri:?}");
    }
    assert_eq!(validate_subpath("pkg/my-plugin").unwrap(), "pkg/my-plugin");
}

#[test]
fn fetch_repo_sink_rejects_non_sha_pin_and_non_https_url() {
    crate::install_test_guards();
    let fetcher = GitRepoFetcher {
        git_bin: PathBuf::from("git"),
        timeout: Duration::from_secs(1),
    };
    let good = parse_and_validate_repo_spec("o/r").unwrap();
    let dest = TmpDir::new("sink-dest");
    for pin in ["--upload-pack=/tmp/pwn", "--recurse-submodules=yes", "abc"] {
        let err = fetcher
            .fetch_repo(&good, Some(pin), dest.path())
            .unwrap_err();
        assert!(matches!(err, FetchError::Failed(_)), "pin {pin:?}: {err:?}");
    }
    for url in [
        "http://github.com/o/r.git",
        "file:///tmp/repo",
        "https://evil.example/o/r.git",
        "https://github.com/o/r.git#frag",
        "--upload-pack=/tmp/pwn",
    ] {
        let bad = PluginRepoSpec {
            git_url: url.into(),
            ..good.clone()
        };
        let err = fetcher.fetch_repo(&bad, None, dest.path()).unwrap_err();
        assert!(matches!(err, FetchError::Failed(_)), "url {url:?}: {err:?}");
    }
    for bad in [
        PluginRepoSpec {
            owner: "-evil".into(),
            ..good.clone()
        },
        PluginRepoSpec {
            repo: "-evil".into(),
            ..good.clone()
        },
        PluginRepoSpec {
            git_ref: Some("--upload-pack=sh".into()),
            ..good.clone()
        },
        PluginRepoSpec {
            subpath: Some("-evil".into()),
            ..good.clone()
        },
    ] {
        let err = fetcher.fetch_repo(&bad, None, dest.path()).unwrap_err();
        assert!(matches!(err, FetchError::Failed(_)), "{bad:?}: {err:?}");
    }
    let sha: String = std::iter::repeat_n('f', 40).collect();
    assert_eq!(
        fetch_commit_args(&sha),
        ["fetch", "--depth=1", "origin", "--", &sha]
    );
    let err = fetcher
        .fetch_repo(&good, Some(&sha), dest.path())
        .unwrap_err();
    assert!(matches!(err, FetchError::Unavailable(_)), "{err:?}");
}

#[test]
fn yaml_zero_indent_sequences_and_fail_closed_capabilities() {
    let ok = TmpDir::new("yaml-zero");
    ok.write(
        "plugin.yaml",
        b"name: z\ncapabilities:\n- llm.session_fork\nprovides_locales:\n- id: xx\n",
    );
    ok.write("locales/xx.yaml", b"k: v\n");
    assert_eq!(
        declared_capabilities(ok.path()),
        Some(vec!["llm.session_fork".into()])
    );
    assert!(detect_plugin_components(ok.path()).agent);

    let flow = TmpDir::new("yaml-flow");
    flow.write(
        "plugin.yaml",
        b"---\nname: f\ncapabilities: [b, \"a\"] # ok\n",
    );
    assert_eq!(
        declared_capabilities(flow.path()),
        Some(vec!["a".into(), "b".into()])
    );

    let empty = TmpDir::new("yaml-empty");
    empty.write("plugin.yaml", b"name: e\ncapabilities: []\n");
    assert_eq!(declared_capabilities(empty.path()), Some(Vec::new()));

    let sep = TmpDir::new("yaml-sep");
    sep.write("plugin.yaml", b"name: s\nprovides_locales:\n---\n");
    sep.write("locales/xx.yaml", b"k: v\n");
    assert!(!detect_plugin_components(sep.path()).agent);

    let bad_cases = [
        "capabilities: [\n  llm.session_fork\n]\n",
        "\"capabilities\": [llm.session_fork]\n",
        "'capabilities': [llm.session_fork]\n",
        "capabilities : [llm.session_fork]\n",
        "capabilities: &c [llm.session_fork]\n",
        "capabilities: !seq [llm.session_fork]\n",
        "capabilities: [unclosed\n",
        "capabilities: [a, \"unclosed]\n",
        "capabilities: {llm.session_fork: true}\n",
        "capabilities: llm.session_fork\n",
        "capabilities: []\ncapabilities: [x]\n",
        "{\"capabilities\": [\"x\"]}\n",
        "<<: *defaults\n",
        "capabilities:\n  - &a llm.session_fork\n",
        "capabilities:\n  - id: llm.session_fork\n",
    ];
    for (i, body) in bad_cases.iter().enumerate() {
        let d = TmpDir::new(&format!("yaml-bad-{i}"));
        d.write("plugin.yaml", body.as_bytes());
        assert_eq!(declared_capabilities(d.path()), None, "case {body:?}");
    }

    let mut files = HashMap::new();
    files.insert("plugin.yaml".into(), b"capabilities: &c [x]\n".to_vec());
    files.insert("__init__.py".into(), Vec::new());
    let fetcher = StubFetcher {
        sha: std::iter::repeat_n('9', 40).collect(),
        files,
    };
    let payload = probe_plugin_repo(&fetcher, "o/r", None).to_json();
    assert_eq!(payload["ok"], true);
    assert!(payload.get("declaredCapabilities").is_none());
}

#[cfg(unix)]
#[test]
fn git_run_timeout_kills_process_tree_holding_pipe() {
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;
    use std::thread;
    use std::time::Instant;

    let dir = TmpDir::new("git-timeout");
    let pid_file = dir.path().join("child.pid");
    let script = dir.path().join("fake-git");
    let quoted = pid_file.to_string_lossy().replace('\'', "'\\''");
    let body = format!("#!/bin/sh\nsleep 30 &\necho $! > '{quoted}'\nexec sleep 30\n");
    fs::write(&script, body).unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

    let fetcher = GitRepoFetcher {
        git_bin: script,
        timeout: Duration::from_millis(300),
    };
    let start = Instant::now();
    let err = fetcher.run(&["fetch"], None).unwrap_err();
    let elapsed = start.elapsed();
    assert!(
        matches!(err, FetchError::Failed(ref m) if m.contains("timed out")),
        "{err:?}"
    );
    assert!(
        elapsed < Duration::from_secs(2),
        "timeout stalled: {elapsed:?}"
    );

    let gpid: u32 = fs::read_to_string(&pid_file)
        .expect("grandchild pid file written")
        .trim()
        .parse()
        .expect("valid grandchild pid");
    let gpid_s = gpid.to_string();
    let mut alive = true;
    for _ in 0..10 {
        alive = Command::new("/bin/kill")
            .args(["-0", &gpid_s])
            .status()
            .is_ok_and(|s| s.success());
        if !alive {
            break;
        }
        thread::sleep(Duration::from_millis(25));
    }
    if alive {
        let _ = Command::new("/bin/kill").args(["-9", &gpid_s]).status();
    }
    assert!(!alive, "grandchild {gpid} survived timeout");
}
