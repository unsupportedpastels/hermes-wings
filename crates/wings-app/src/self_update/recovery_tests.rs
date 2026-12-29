//! Exercise on-disk crash recovery with the writing process actually gone.
use super::*;

#[test]
fn hard_stop() {
    crate::install_test_guards();
    if let Some(home) = env::var_os("WINGS_TEST_CRASH_HOME") {
        let home = PathBuf::from(home);
        assert!(home.starts_with(env::temp_dir()) && home.join("test-only").is_file());
        let layout = Layout::at(home.join("cache"), home.join("Wings Ü")).unwrap();
        let seal = bundle_digest(&layout.staged()).unwrap();
        let _ = layout.swap(&seal, || {
            if env::var("WINGS_TEST_PAUSE_PHASE").unwrap() == "restoring" {
                return Err(Error::other("failed startup"));
            }
            Ok(())
        });
        panic!("checkpoint not reached");
    }
    let mut phases = vec!["prepared", "installed", "checking", "committed"];
    if cfg!(windows) {
        phases.extend(["renamed", "backed-up", "restoring"]);
    } else {
        phases.push("exchanged");
    }
    for phase in phases {
        let home = env::temp_dir().join(format!("recover {} {phase}", std::process::id()));
        fs::create_dir(&home).unwrap();
        fs::write(home.join("test-only"), b"").unwrap();
        let layout = Layout::at(home.join("cache"), home.join("Wings Ü")).unwrap();
        layout.check_destination().unwrap();
        for (path, word) in [(&layout.app, "old"), (&layout.staged(), "new")] {
            fs::create_dir_all(path).unwrap();
            fs::write(path.join("item"), word).unwrap();
        }
        let signal = home.join("signal");
        let mut child = Command::new(env::current_exe().unwrap())
            .args(["--exact", "self_update::install::recovery_tests::hard_stop"])
            .env("WINGS_TEST_PAUSED", &signal)
            .env("WINGS_TEST_PAUSE_PHASE", phase)
            .env("WINGS_TEST_CRASH_HOME", &home)
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(60);
        while !signal.is_file() && Instant::now() < deadline && child.try_wait().unwrap().is_none()
        {
            thread::sleep(Duration::from_millis(20));
        }
        let _ = child.kill();
        child.wait().unwrap();
        assert!(signal.is_file(), "{phase}");
        let (found, v) = Layout::from_record(&layout.root).unwrap();
        found.recover(&v).unwrap();
        let committed = phase == "committed";
        assert_eq!(
            fs::read_to_string(found.app.join("item")).unwrap(),
            if committed { "new" } else { "old" },
            "{phase}"
        );
        assert_eq!(found.root.join("error.txt").exists(), !committed);
        assert!(!found.pending());
        fs::remove_dir_all(home).unwrap();
    }
}
