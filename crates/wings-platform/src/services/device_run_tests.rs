use super::*;
use crate::services::tests::{LEADER, Scratch, gone};
use std::sync::mpsc::Receiver;

pub(super) fn spec(dir: &Scratch, command: &str) -> Spec {
    Spec {
        shell: "/bin/bash".into(),
        command: command.into(),
        login: false,
        cwd: None,
        stdin: None,
        limit: Duration::from_secs(20),
        env: vec![("PATH".into(), "/usr/bin:/bin".into())],
        home: dir.0.clone(),
    }
}

pub(super) fn run(spec: Spec) -> (Running, Receiver<Outcome>) {
    let (tx, rx) = channel();
    let running = start(spec, move |outcome| {
        let _ = tx.send(outcome);
    });
    (running.expect("started"), rx)
}

fn result(rx: &Receiver<Outcome>) -> Outcome {
    let outcome = rx.recv_timeout(Duration::from_secs(15));
    outcome.expect("a result")
}

/// Waits for a file a script writes, and reads it.
pub(super) fn written(path: &std::path::Path) -> String {
    for _ in 0..3_000 {
        match std::fs::read_to_string(path) {
            Ok(text) if text.ends_with('\n') => return text,
            _ => thread::sleep(Duration::from_millis(10)),
        }
    }
    panic!("nothing was written");
}

#[test]
fn input_folder_output_and_exit_code_reach_the_script_and_come_back() {
    let dir = Scratch::new();
    // A folder whose name would run something if it were ever put into shell text.
    let odd = "a'; touch hit; echo '$(touch hit)";
    std::fs::create_dir(dir.0.join(odd)).unwrap();
    let (_run, rx) = run(Spec {
        cwd: Some(dir.0.join(odd).to_str().unwrap().into()),
        stdin: Some("one\ntwo".into()),
        ..spec(&dir, "cat; echo; basename \"$PWD\"; echo err >&2; exit 7")
    });
    let got = result(&rx);
    assert_eq!(got.output, format!("one\ntwo\n{odd}\nerr\n"));
    assert_eq!((got.exit_code, got.truncated), (7, false));
    assert!(!dir.0.join("hit").exists() && !dir.0.join(odd).join("hit").exists());

    let (_run, rx) = run(Spec {
        cwd: Some("/no/such/folder".into()),
        ..spec(&dir, "touch ran")
    });
    assert_eq!(result(&rx).exit_code, 126);
    assert!(!dir.0.join("ran").exists(), "never runs somewhere else");
}

#[test]
fn only_the_end_of_a_long_output_is_kept_and_a_cut_character_is_dropped() {
    let mut tail = Tail::default();
    tail.push("é".repeat(OUTPUT_CAP / 2).as_bytes());
    tail.push(b"end");
    assert!(tail.truncated);
    let text = tail.text();
    assert!(text.starts_with('é') && text.ends_with("end"));

    let dir = Scratch::new();
    let (_run, rx) = run(spec(
        &dir,
        "head -c 3000000 /dev/zero | tr '\\0' x; echo last",
    ));
    let got = result(&rx);
    assert_eq!(got.output.len(), OUTPUT_CAP);
    assert!(got.truncated && got.output.ends_with("xlast\n"));
}

#[test]
fn the_time_limit_and_a_cancel_end_the_whole_tree() {
    let dir = Scratch::new();
    let script = "(bash -c 'sleep 60' & echo $! > child; wait) & wait";
    let (_run, rx) = run(Spec {
        limit: Duration::from_secs(1),
        ..spec(&dir, script)
    });
    let child = written(&dir.0.join("child"));
    let got = result(&rx);
    assert_eq!(got.exit_code, 124);
    assert!(got.output.ends_with("[Command timed out after 1s]"));
    assert!(gone(&child));

    std::fs::remove_file(dir.0.join("child")).unwrap();
    let (running, rx) = run(spec(&dir, script));
    let child = written(&dir.0.join("child"));
    running.cancel();
    assert!(gone(&child), "ended when cancel returns");
    assert_eq!(result(&rx).exit_code, 130);
}

#[test]
fn a_background_job_outlives_its_shell_but_not_the_run() {
    let dir = Scratch::new();
    // In the same session, in one of its own, and a grandchild whose parent is gone.
    let script = format!(
        "sleep 60 & echo $! > a
        {LEADER} /bin/sleep 60 & echo $! > b
        ({LEADER} /bin/bash -c 'sleep 60 & echo $! > c; sleep 1'; true) &
        echo started"
    );
    let (running, rx) = run(spec(&dir, &script));
    let got = result(&rx);
    assert_eq!((got.output.as_str(), got.exit_code), ("started\n", 0));
    let jobs = ["a", "b", "c"].map(|name| written(&dir.0.join(name)));
    // Until the parent of the last one is gone.
    thread::sleep(Duration::from_millis(1200));
    assert!(running.alive() && jobs.iter().all(|pid| !gone(pid)));
    drop(running);
    assert!(jobs.iter().all(|pid| gone(pid)), "{jobs:?}");
}

#[test]
fn a_process_seen_once_is_found_after_it_let_go_of_everything() {
    let dir = Scratch::new();
    // A session of its own, an empty environment and, once the shell is gone, no parent.
    let script = format!("env -i {LEADER} /bin/sleep 60 & echo $! > a; sleep 0.4");
    let (running, rx) = run(spec(&dir, &script));
    result(&rx);
    let pid = written(&dir.0.join("a"));
    assert!(!gone(&pid));
    drop(running);
    assert!(gone(&pid));
}

#[test]
fn a_job_whose_parent_ends_between_two_looks_is_still_found() {
    let dir = Scratch::new();
    // The looks are half a second apart by then, and the shell itself stays.
    let script = format!(
        "(sleep 1.2; {LEADER} /bin/sleep 60 & echo $! > a; sleep 0.1) &
        sleep 20"
    );
    let (running, _rx) = run(spec(&dir, &script));
    let pid = written(&dir.0.join("a"));
    thread::sleep(Duration::from_millis(700));
    assert!(!gone(&pid));
    drop(running);
    assert!(gone(&pid));
}
