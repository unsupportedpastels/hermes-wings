use super::*;

const DIR: &str = "WINGS_CRASH_TEST_DIR";
const END: &str = "WINGS_CRASH_TEST_END";
const SECRET: &str = "what the user typed";

fn folder() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("wings-crash-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// The app that dies. It runs only as a child of the test below.
#[test]
fn child() {
    let (Some(dir), Ok(end)) = (std::env::var_os(DIR), std::env::var(END)) else {
        return;
    };
    assert_eq!(begin_in(PathBuf::from(dir), "1.0"), None);
    match end.as_str() {
        "panic" => panic!("{SECRET}"),
        "abort" => std::process::abort(),
        "background" => {
            let _ = std::thread::spawn(|| panic!("{SECRET}")).join();
            kill("-KILL");
        }
        "cannot unwind" => {
            extern "C" fn callback() {
                panic!("{SECRET}");
            }
            callback();
        }
        "clean" => mark_clean(),
        signal => kill(signal),
    }
}

/// Sends this process a signal and waits for it to land.
fn kill(signal: &str) {
    let me = std::process::id().to_string();
    let _ = std::process::Command::new("kill")
        .args([signal, &me])
        .status();
    loop {
        std::thread::park();
    }
}

/// Runs the app until it ends in the given way and starts the next version of it.
#[cfg(unix)]
fn after(end: &str, next: &str) -> (Option<Crash>, String) {
    let dir = folder();
    let run = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "crash_record::tests::child", "--test-threads=1"])
        .env(DIR, &dir)
        .env(END, end)
        .output()
        .unwrap();
    assert_eq!(run.status.success(), end == "clean", "{end}");
    let crash = last_crash(&dir, next);
    let mut left = String::new();
    for file in std::fs::read_dir(&dir).unwrap() {
        left += &std::fs::read_to_string(file.unwrap().path()).unwrap();
    }
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(!left.contains(SECRET), "{left}");
    (crash, left)
}

#[cfg(unix)]
#[test]
fn a_crash_names_its_reason_and_place() {
    for end in ["panic", "cannot unwind"] {
        let (crash, log) = after(end, "1.0");
        let crash = crash.expect(end);
        assert_eq!(
            (crash.reason.as_str(), crash.version.as_str()),
            ("panic", "1.0")
        );
        let place = crash.place.unwrap();
        assert!(
            place.starts_with("wings-platform/src/crash_record_tests.rs:"),
            "{place}"
        );
        assert!(crash.at > 1_700_000_000_000);
        assert!(log.contains("[crash] panic at wings-platform/"), "{log}");
    }
    for (end, name) in [
        ("abort", "SIGABRT"),
        ("-SEGV", "SIGSEGV"),
        ("-BUS", "SIGBUS"),
    ] {
        let (crash, _) = after(end, "1.0");
        let crash = crash.expect(end);
        assert_eq!((crash.reason.as_str(), crash.place), (name, None));
    }
}

#[cfg(unix)]
#[test]
fn a_quit_a_kill_and_an_update_are_no_crash() {
    for end in ["clean", "-KILL", "-TERM", "-HUP"] {
        assert_eq!(after(end, "1.0").0, None, "{end}");
    }
    // A task that failed did not end the app; the system did.
    assert_eq!(after("background", "1.0").0, None);
    // The file of the running app was replaced.
    assert_eq!(after("-BUS", "1.1").0, None);
    assert!(after("-KILL", "1.0").1.contains("ended from outside"));
    assert!(!after("clean", "1.0").1.contains("[crash]"));
}

#[test]
fn a_crash_is_told_once_and_nothing_is_no_crash() {
    let dir = folder();
    assert_eq!(turn_over(&dir, "1.0"), None, "the first start ever");
    std::fs::write(dir.join(SIGNAL_FILE), "SIGSEGV").unwrap();
    assert_eq!(turn_over(&dir, "1.0").unwrap().reason, "SIGSEGV");
    assert_eq!(turn_over(&dir, "1.0"), None, "told once");
    let kept = read(&dir, CRASH_FILE);
    assert_eq!(
        (&kept["reason"], &kept["version"]),
        (&json!("SIGSEGV"), &json!("1.0"))
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_place_never_names_the_folders_of_the_computer() {
    for (file, short) in [
        ("crates/wings-app/src/a.rs", "wings-app/src/a.rs"),
        (
            "/home/me/wings/crates/wings-app/src/a.rs",
            "wings-app/src/a.rs",
        ),
        ("C:\\me\\crates\\wings-app\\src\\a.rs", "wings-app/src/a.rs"),
        (
            "/me/.cargo/registry/src/index-1/gpui-0.3.0/src/app.rs",
            "gpui-0.3.0/src/app.rs",
        ),
        (
            "/rustc/abc/library/core/src/panicking.rs",
            "library/core/src/panicking.rs",
        ),
        ("/home/me/secret/a.rs", "a.rs"),
    ] {
        assert_eq!(short_place(file), short);
    }
}
