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
    let build = |sha: &str| {
        stage::prepare(
            &layout,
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
    if option_env!("WINGS_PUBLIC_BUILD").is_none() {
        stage::prepare(
            &layout,
            None,
            &forced,
            &cancel,
            |_| {},
            &format!("file://{}", repo.display()),
        )
        .unwrap();
    }
    fs::rename(&repo, root.0.join("offline")).unwrap();
    assert!(build(&forced).is_err());
    assert!(layout.app.join("hermes-wings").exists());
}
