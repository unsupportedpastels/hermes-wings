use super::*;
#[test]
fn second_process_keeps_first_open() {
    crate::install_test_guards();
    let root = env::temp_dir().join(format!("reader {}", std::process::id()));
    private_dir(&root).unwrap();
    let other = lockfile(&root, "gui-0").unwrap();
    other.lock().unwrap();
    assert_eq!(alone(&root).unwrap_err().to_string(), OTHER);
    drop(other);
    alone(&root).unwrap();
    fs::remove_dir_all(root).unwrap();
}
#[cfg(unix)]
#[test]
fn failed_exec_or_early_exit_both_restore_old_app() {
    use std::os::unix::fs::PermissionsExt;
    crate::install_test_guards();
    for (i, body) in [
        "not executable",
        "#!/bin/sh\nexit 0\n",
        "#!/bin/sh\nexit 2\n",
    ]
    .iter()
    .enumerate()
    {
        let dir = env::temp_dir().join(format!("startup {} {i}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let layout = Layout::at(dir.join("cache"), dir.join("Installed")).unwrap();
        layout.check_destination().unwrap();
        fs::create_dir(&layout.app).unwrap();
        fs::write(layout.app.join("old"), "yes").unwrap();
        let exe = layout.staged().join(EXE);
        fs::create_dir_all(exe.parent().unwrap()).unwrap();
        fs::write(&exe, body).unwrap();
        if i > 0 {
            fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let seal = bundle_digest(&layout.staged()).unwrap();
        assert!(
            layout
                .swap(&seal, || observe(&layout.app, Duration::from_secs(2)))
                .is_err()
        );
        assert!(layout.app.join("old").is_file());
        fs::remove_dir_all(dir).unwrap();
    }
}
#[cfg(unix)]
#[test]
fn hung_startup_check_is_stopped_on_timeout() {
    use std::os::unix::fs::PermissionsExt;
    struct KillPid(Option<String>);
    impl Drop for KillPid {
        fn drop(&mut self) {
            if let Some(pid) = &self.0 {
                let _ = Command::new("/bin/kill").args(["-KILL", pid]).status();
            }
        }
    }
    crate::install_test_guards();
    let dir = env::temp_dir().join(format!("startup hang {}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let exe = dir.join(EXE);
    fs::create_dir_all(exe.parent().unwrap()).unwrap();
    let pid_file = dir.join("child.pid");
    fs::write(
        &exe,
        format!(
            "#!/bin/sh\necho $$ > \"{}\"\nexec sleep 30\n",
            pid_file.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(startup_within(&dir, Duration::from_millis(400)).is_err());
    let pid = fs::read_to_string(&pid_file).unwrap().trim().to_owned();
    let mut guard = KillPid(Some(pid.clone()));
    let alive = Command::new("/bin/kill")
        .args(["-0", &pid])
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !alive {
        guard.0 = None;
    }
    drop(guard);
    let _ = fs::remove_dir_all(&dir);
    assert!(!alive, "timed-out startup check PID {pid} was left running");
}
