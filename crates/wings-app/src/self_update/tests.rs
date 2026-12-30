//! Exercise the same Git transport, ancestry gate and installer subprocess as the app.
#![cfg(target_os = "linux")]
use super::*;
use std::{fs, path::PathBuf, process::Command, sync::atomic::AtomicBool};

struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn git(path: &std::path::Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(path)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.test",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "{args:?} {out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}
#[test]
fn build_only_a_verified_descendant_and_restore_the_previous_app() {
    crate::install_test_guards();
    let root = Temp(std::env::temp_dir().join(format!("Wings Ü {}", std::process::id())));
    fs::create_dir(&root.0).unwrap();
    let repo = root.0.join("upstream");
    fs::create_dir_all(repo.join("tools")).unwrap();
    git(&repo, &["init", "--template=", "-b", "main"]);
    let script = repo.join("tools/install-linux.sh");
    fs::write(&script, "exit 10").unwrap();
    let commit = || {
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-m", "change"]);
        git(&repo, &["rev-parse", "HEAD"])
    };
    let base = commit();
    let base_tree = git(&repo, &["rev-parse", "HEAD^{tree}"]);
    let working = r#"set -eu
[[ $1 == --stage-only && $2 == --dest && -z ${HERMES_HOME:-} && -z ${GIT_ASKPASS:-} ]]
[[ ${4:-} != --dry-run ]] || exit 0
mkdir -p "$3"
touch "$3/.wings-install"
printf '#!/bin/sh\nexit 0\n' > "$3/hermes-wings"
chmod +x "$3/hermes-wings"
"#;
    fs::write(&script, working).unwrap();
    let next = commit();
    let layout = install::Layout::at(root.0.join("cache"), root.0.join("old")).unwrap();
    fs::create_dir(&layout.app).unwrap();
    fs::write(layout.app.join("original"), "keep").unwrap();
    let cancel = AtomicBool::new(false);
    let public_base = Build {
        commit: Some(&base),
        tree: Some(&base_tree),
        public: true,
    };
    let build = |sha: &str| {
        stage::prepare(
            &layout,
            public_base,
            Some(&base),
            sha,
            &cancel,
            |_| {},
            &format!("file://{}", repo.display()),
        )
    };
    let held = layout.lock().unwrap();
    assert!(
        build(&next)
            .unwrap_err()
            .to_string()
            .contains("Another copy")
    );
    drop(held);
    cancel.store(true, std::sync::atomic::Ordering::Release);
    assert!(build(&next).unwrap_err().to_string().contains("canceled"));
    cancel.store(false, std::sync::atomic::Ordering::Release);
    let seal = build(&next).unwrap();
    assert_eq!(layout.ready(), Some((next.clone(), seal.clone())));
    fs::write(layout.staged().join("extra"), "change").unwrap();
    assert!(layout.swap(&seal, || Ok(())).is_err());
    fs::remove_file(layout.staged().join("extra")).unwrap();
    assert!(
        layout
            .swap(&seal, || Err(std::io::Error::other("Startup failed")))
            .is_err()
    );
    assert!(layout.app.join("original").exists());
    let seal = build(&next).unwrap();
    layout
        .swap(&seal, || {
            let path = layout.root.join("transaction.json");
            assert!(path.is_file(), "no recovery journal during startup check");
            let value: Value = serde_json::from_slice(&fs::read(path)?).unwrap();
            assert_eq!(value["seal"], seal);
            assert_eq!(value["app"], json!(layout.app));
            assert_eq!(value["stage"], json!(layout.staged()));
            assert_eq!(value["backup"], json!(layout.previous()));
            assert_eq!(value["phase"], "checking");
            Ok(())
        })
        .unwrap();
    assert!(!layout.root.join("transaction.json").exists());
    assert!(layout.previous().join("original").exists());
    fs::write(&script, "exit 10").unwrap();
    let broken = commit();
    assert!(build(&broken).is_err());
    git(&repo, &["checkout", "--orphan", "rewritten"]);
    fs::write(&script, working).unwrap();
    let forced = commit();
    git(&repo, &["branch", "-M", "main"]);
    let hist_err = build(&forced).unwrap_err().to_string();
    assert!(hist_err.contains("public update history"));
    assert!(hist_err.contains("Nothing was changed"));
    assert!(hist_err.contains("README"));
    stage::prepare(
        &layout,
        Build {
            commit: Some(&base),
            tree: None,
            public: false,
        },
        None,
        &forced,
        &cancel,
        |_| {},
        &format!("file://{}", repo.display()),
    )
    .unwrap();
    fs::rename(&repo, root.0.join("offline")).unwrap();
    assert!(build(&forced).is_err());
    assert!(layout.app.join("hermes-wings").exists());
}

#[test]
fn stage_prepare_enforces_public_and_private_build_identities() {
    crate::install_test_guards();
    let root = Temp(std::env::temp_dir().join(format!("wings-id-{}", std::process::id())));
    fs::create_dir(&root.0).unwrap();
    let marker = root.0.join("installer-ran");
    let repo = root.0.join("upstream");
    fs::create_dir_all(repo.join("tools")).unwrap();
    git(&repo, &["init", "--template=", "-b", "main"]);
    let script = repo.join("tools/install-linux.sh");
    let commit = || {
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-m", "change"]);
        (
            git(&repo, &["rev-parse", "HEAD"]),
            git(&repo, &["rev-parse", "HEAD^{tree}"]),
        )
    };
    fs::write(&script, "exit 10").unwrap();
    let (base, base_tree) = commit();
    let working = format!(
        "set -eu\nprintf ran >> '{}'\n[[ ${{4:-}} != --dry-run ]] || exit 0\nmkdir -p \"$3\"\ntouch \"$3/.wings-install\"\nprintf '#!/bin/sh\\nexit 0\\n' > \"$3/hermes-wings\"\nchmod +x \"$3/hermes-wings\"\n",
        marker.display()
    );
    fs::write(&script, &working).unwrap();
    let (next, next_tree) = commit();

    let unknown = "0123456789abcdef0123456789abcdef01234567";
    let other_tree = "fedcba9876543210fedcba9876543210fedcba98";
    let origin = format!("file://{}", repo.display());
    let cancel = AtomicBool::new(false);
    let fresh_layout = |name: &str| {
        let dir = root.0.join(name);
        fs::create_dir(&dir).unwrap();
        let layout = install::Layout::at(dir.join("cache"), dir.join("app")).unwrap();
        fs::create_dir(&layout.app).unwrap();
        fs::write(layout.app.join("original"), "keep").unwrap();
        layout
    };
    let assert_refused =
        |name: &str, installed: Build<'_>, req_base: Option<&str>, target: &str| {
            let _ = fs::remove_file(&marker);
            let layout = fresh_layout(name);
            let err = stage::prepare(
                &layout,
                installed,
                req_base,
                target,
                &cancel,
                |_| {},
                &origin,
            )
            .unwrap_err()
            .to_string();
            assert!(err.contains("public update history"), "{name}: {err}");
            assert!(err.contains("Nothing was changed"), "{name}: {err}");
            assert!(err.contains("README"), "{name}: {err}");
            assert!(!marker.exists(), "{name}: installer ran on refused build");
            assert!(layout.ready().is_none(), "{name}: ready.json created");
            assert_eq!(
                fs::read_to_string(layout.app.join("original")).unwrap(),
                "keep"
            );
        };

    // Public with unknown/missing commit is refused even when base and/or tree match.
    assert_refused(
        "pub-unknown-matching-base-and-tree",
        Build {
            commit: Some(unknown),
            tree: Some(&base_tree),
            public: true,
        },
        Some(&base),
        &next,
    );
    assert_refused(
        "pub-unknown-matching-next-tree-no-base",
        Build {
            commit: Some(unknown),
            tree: Some(&next_tree),
            public: true,
        },
        None,
        &next,
    );
    assert_refused(
        "pub-missing-commit-matching-base",
        Build {
            commit: None,
            tree: Some(&next_tree),
            public: true,
        },
        Some(&base),
        &next,
    );

    // Public with a real ancestor commit is accepted (even if base is omitted).
    let pub_ok = fresh_layout("pub-ancestor");
    let seal = stage::prepare(
        &pub_ok,
        Build {
            commit: Some(&base),
            tree: Some(other_tree),
            public: true,
        },
        None,
        &next,
        &cancel,
        |_| {},
        &origin,
    )
    .unwrap();
    assert_eq!(pub_ok.ready(), Some((next.clone(), seal)));

    // Private with matching base is accepted.
    let priv_base = fresh_layout("priv-base");
    let seal = stage::prepare(
        &priv_base,
        Build {
            commit: None,
            tree: None,
            public: false,
        },
        Some(&base),
        &next,
        &cancel,
        |_| {},
        &origin,
    )
    .unwrap();
    assert_eq!(priv_base.ready(), Some((next.clone(), seal)));

    // Private with matching tree is accepted even when base is not an ancestor; wrong tree fails.
    let priv_tree = fresh_layout("priv-tree");
    let seal = stage::prepare(
        &priv_tree,
        Build {
            commit: Some(unknown),
            tree: Some(&base_tree),
            public: false,
        },
        Some(unknown),
        &next,
        &cancel,
        |_| {},
        &origin,
    )
    .unwrap();
    assert_eq!(priv_tree.ready(), Some((next.clone(), seal)));
    assert_refused(
        "priv-wrong-tree-and-base",
        Build {
            commit: Some(unknown),
            tree: Some(other_tree),
            public: false,
        },
        Some(unknown),
        &next,
    );

    // Rewritten (orphan) branch: refused for public (even with base: None) and for private with
    // base, accepted only for private explicitly authorized without base.
    git(&repo, &["checkout", "--orphan", "rewritten"]);
    fs::write(&script, &working).unwrap();
    let (forced, forced_tree) = commit();
    git(&repo, &["branch", "-M", "main"]);
    assert_refused(
        "pub-forced-no-base",
        Build {
            commit: Some(&base),
            tree: Some(&forced_tree),
            public: true,
        },
        None,
        &forced,
    );
    assert_refused(
        "priv-forced-with-base",
        Build {
            commit: Some(&base),
            tree: Some(&base_tree),
            public: false,
        },
        Some(&base),
        &forced,
    );
    let priv_auth = fresh_layout("priv-authorized-no-base");
    let seal = stage::prepare(
        &priv_auth,
        Build {
            commit: Some(&base),
            tree: None,
            public: false,
        },
        None,
        &forced,
        &cancel,
        |_| {},
        &origin,
    )
    .unwrap();
    assert_eq!(priv_auth.ready(), Some((forced, seal)));
}
