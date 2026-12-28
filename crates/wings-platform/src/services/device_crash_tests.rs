//! The app dies hard, and every kind of job a script can leave behind ends with it.
//!
//! The app is a copy of this test program, a process of its own, killed by its exact number.
use super::tests::{run, spec, written};
use super::*;
use crate::services::tests::{LEADER, Scratch, gone, signal};
use std::process::Child;

/// Set for the copy that stands for the app: its folder, and the script it runs.
const APP: &str = "WINGS_TEST_DEVICE_APP";
const SCRIPT: &str = "WINGS_TEST_DEVICE_SCRIPT";
/// Set for the copy that stands for a program that is not the system's. macOS shows its mark.
const JOB: &str = "WINGS_TEST_DEVICE_JOB";

fn copy_of(test: &str) -> [String; 3] {
    let name = format!("{}::{test}", module_path!());
    let name = name.split_once("::").expect("a crate").1.to_owned();
    [name, "--exact".into(), "--test-threads=1".into()]
}

/// Not a check of its own.
#[test]
fn stand_in_for_the_app() {
    let Some(dir) = std::env::var_os(APP) else {
        return;
    };
    let dir = std::mem::ManuallyDrop::new(Scratch(dir.into()));
    let script = std::env::var(SCRIPT).unwrap();
    let mut spec = spec(&dir, &script);
    spec.env.push((JOB.into(), "1".into()));
    let _run = run(spec);
    thread::sleep(Duration::from_secs(60));
}

/// Not a check of its own.
#[test]
fn stand_in_for_a_program() {
    if std::env::var_os(JOB).is_some() {
        thread::sleep(Duration::from_secs(60));
    }
}

struct App(Child);

impl Drop for App {
    fn drop(&mut self) {
        // No destructor of it runs: SIGKILL.
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Runs `script` in an app and kills that `after` the script wrote its jobs down. What still runs
/// after a while.
fn left_over(script: &str, jobs: &[&str], after: Duration) -> Vec<String> {
    let dir = Scratch::new();
    let app = Command::new(std::env::current_exe().unwrap())
        .args(copy_of("stand_in_for_the_app"))
        .env(APP, &dir.0)
        .env(SCRIPT, script)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    let app = App(app.unwrap());
    let mut jobs: Vec<String> = jobs.iter().map(|job| written(&dir.0.join(job))).collect();
    thread::sleep(after);
    assert!(jobs.iter().all(|pid| !gone(pid)), "never ran: {script}");
    drop(app);
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        jobs.retain(|pid| !gone(pid));
        if jobs.is_empty() || Instant::now() > end {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    for pid in &jobs {
        signal("KILL", pid.trim().parse().unwrap());
    }
    jobs
}

#[test]
fn a_crash_of_the_app_ends_every_kind_of_job() {
    const SLEEP: &str = "/bin/sleep 60";
    let exe = std::env::current_exe().unwrap();
    let copy = copy_of("stand_in_for_a_program").join(" ");
    let other = format!("'{}' {copy}", exe.display());
    let note = "& echo $! > a";
    let nested = format!(
        "(bash -c '{SLEEP} {note}; wait' &)
        nohup {SLEEP} >/dev/null 2>&1 & echo $! > b; wait"
    );
    let kinds = [
        ("shell busy", format!("{SLEEP} {note}; wait")),
        ("shell ended", format!("{SLEEP} {note}")),
        ("the script itself", format!("echo $$ > a; exec {SLEEP}")),
        ("nested, orphan and nohup", nested),
        ("own group", format!("set -m; {SLEEP} {note}; wait")),
        ("own group, shell ended", format!("set -m; {SLEEP} {note}")),
        (
            "own group, other program",
            format!("set -m; {other} {note}; wait"),
        ),
        ("own session", format!("{LEADER} {SLEEP} {note}; wait")),
        (
            "own session, shell ended",
            format!("{LEADER} {SLEEP} {note}"),
        ),
        (
            "own session, other program",
            format!("{LEADER} {other} {note}; wait"),
        ),
        // Its shell lives until a look: on Linux nothing else tells whose it is.
        (
            "own session, no environment",
            format!("env -i {LEADER} {SLEEP} {note}; sleep 0.7"),
        ),
        // Killed at once, long before the next look.
        (
            "own group, not seen yet",
            format!("sleep 1.2; set -m; {SLEEP} {note}; wait"),
        ),
    ];
    let failed: Vec<_> = thread::scope(|scope| {
        let runs = kinds.iter().map(|(name, script)| {
            let jobs: &[&str] = if script.contains("> b") {
                &["a", "b"]
            } else {
                &["a"]
            };
            // Longer than the longest pause between two looks.
            let after = Duration::from_secs(u64::from(!name.ends_with("not seen yet")));
            (*name, scope.spawn(move || left_over(script, jobs, after)))
        });
        let runs: Vec<_> = runs.collect();
        let ends = runs.into_iter().map(|(name, run)| (name, run.join().ok()));
        ends.filter(|(_, left)| !left.as_ref().is_some_and(Vec::is_empty))
            .collect()
    });
    assert!(failed.is_empty(), "still running: {failed:?}");
}
