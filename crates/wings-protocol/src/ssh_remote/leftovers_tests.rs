//! A second process stands in for a Wings that is killed with its tunnel open.
use super::*;
use crate::ssh_remote::leftovers::sweep;
use std::os::unix::net::UnixListener;

const LAB: &str = "WINGS_SSH_CRASH_LAB";

/// Does nothing in a normal run; [`after_a_crash_only_our_own_login_is_ended`]
/// starts it as a process of its own.
#[test]
fn crash_helper() {
    let Some(dir) = std::env::var_os(LAB).map(PathBuf::from) else {
        return;
    };
    let url = open_with(machine_in(&dir, "m"), quick(), true).unwrap();
    block(ready(&url)).unwrap();
    std::fs::write(dir.join("ready"), "").unwrap();
    std::thread::sleep(Duration::from_secs(60));
}

fn folders(lab: &Lab) -> Vec<PathBuf> {
    let all = lab.dir.read_dir().unwrap().map(|e| e.unwrap().path());
    let named = |p: &PathBuf| {
        p.file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("hwssh-")
    };
    all.filter(named).collect()
}

#[test]
fn after_a_crash_only_our_own_login_is_ended() {
    let lab = Lab::new();
    // The fake replies to exit before unlinking its socket. A sweep must
    // leave a still-listening socket alone. For this single-sweep test the
    // forked master inherits a lock on the lab script, so the exit client
    // returns only once the master is gone.
    lab.script(
        "ssh",
        concat!(
            r#"#!/usr/bin/env python3
import atexit, fcntl, sys
if "-M" in sys.argv:
    lifetime = open(__file__)
    fcntl.flock(lifetime, fcntl.LOCK_SH)
elif "-O" in sys.argv and "exit" in sys.argv:
    atexit.register(fcntl.flock, open(__file__), fcntl.LOCK_EX)
"#,
            include_str!("testdata/fake_ssh.py")
        ),
    );
    let name = "ssh_remote::tests::left_behind::crash_helper";
    let mut other = Command::new(std::env::current_exe().unwrap());
    other.args(["--exact", name]).env(LAB, &lab.dir);
    other.env("XDG_RUNTIME_DIR", &lab.dir);
    other.stdout(std::process::Stdio::null());
    let mut other = other.spawn().unwrap();
    assert!(until(|| lab.dir.join("ready").exists()));
    let gateway = lab.gateway_pid();
    let mine = folders(&lab);
    assert_eq!(mine.len(), 1);
    let clean = || sweep(std::slice::from_ref(&lab.dir), &lab.dir.join("ssh"));

    clean();
    assert_eq!(folders(&lab), mine, "its Wings still runs");
    assert_eq!(lab.count("master ended"), 0);

    other.kill().unwrap();
    other.wait().unwrap();
    assert!(!lab.left().is_empty(), "a crash leaves the login");
    // The same name, but not made by Wings: no mark, or a link elsewhere.
    let strange = lab.dir.join("hwssh-0123456789abcdef");
    let far = lab.dir.join("far");
    for dir in [&strange, &far] {
        std::fs::create_dir(dir).unwrap();
        std::fs::set_permissions(dir, PermissionsExt::from_mode(0o700)).unwrap();
    }
    let _socket = UnixListener::bind(strange.join("c")).unwrap();
    std::fs::write(far.join("wings"), "hermes-wings ssh\n").unwrap();
    let link = lab.dir.join("hwssh-ffffffffffffffff");
    std::os::unix::fs::symlink(&far, &link).unwrap();

    clean();
    assert!(lab.settled(), "{:?}", lab.left());
    assert_eq!(lab.count("master ended"), 1);
    assert_eq!(lab.count("'-O', 'exit'"), 1);
    assert_eq!(lab.count("-O"), 1 + lab.count("'forward'"), "one exit");
    assert!(!mine[0].exists());
    assert!(strange.join("c").exists() && far.join("wings").exists() && link.exists());
    assert_eq!(lab.gateway_pid(), gateway, "the same gateway");
    assert!(alive(&lab.gateway_pid()), "the gateway there goes on");
}
