use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};

use super::*;

pub(crate) struct Dir(pub(crate) PathBuf);

impl Dir {
    pub(crate) fn new(tag: &str) -> Self {
        crate::install_test_guards();
        let name = format!("wings-unsent-{tag}-{}", std::process::id());
        let dir = std::env::temp_dir().join(name);
        _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        _ = fs::remove_dir_all(&self.0);
    }
}

fn message(id: &str) -> SavedMessage {
    SavedMessage {
        id: id.into(),
        submission: id.into(),
        text: format!("words of {id}"),
        ..SavedMessage::default()
    }
}

/// Ends an app. A process that another test starts just then holds a copy of the lock for a moment.
fn end(journal: Journal) {
    let lock = journal.dir.join(LOCK);
    drop(journal);
    let lock = open_lock(&lock).unwrap();
    while lock.try_lock().is_err() {
        std::thread::yield_now();
    }
}

fn ids(messages: &[SavedMessage]) -> Vec<String> {
    let mut ids: Vec<String> = messages.iter().map(|m| m.id.clone()).collect();
    ids.sort();
    ids
}

#[test]
fn messages_come_back_once_and_only_after_their_app_is_gone() {
    let dir = Dir::new("once");
    let (first, left) = Journal::open(&dir.0).unwrap();
    assert!(left.is_empty());
    first.write(&message("a")).unwrap();
    first.write(&message("b")).unwrap();
    first.remove(&message("b")).unwrap();
    first.remove(&message("never written")).unwrap();
    // A second start at the same time leaves the messages of the first alone.
    let (second, left) = Journal::open(&dir.0).unwrap();
    assert!(left.is_empty());
    second.write(&message("c")).unwrap();
    end(first);
    let (third, left) = Journal::open(&dir.0).unwrap();
    assert_eq!(left, [message("a")]);
    end(second);
    end(third);
    let (_fourth, left) = Journal::open(&dir.0).unwrap();
    assert_eq!(ids(&left), ["a", "c"]);
}

#[test]
fn many_starts_at_once_share_the_messages_without_a_copy() {
    let dir = Dir::new("race");
    let (first, _) = Journal::open(&dir.0).unwrap();
    let all: Vec<String> = (0..20).map(|n| format!("m{n:02}")).collect();
    for id in &all {
        first.write(&message(id)).unwrap();
    }
    end(first);
    let start = std::sync::Barrier::new(8);
    let opened: Vec<_> = std::thread::scope(|s| {
        let one = || {
            start.wait();
            Journal::open(&dir.0).unwrap()
        };
        let threads: Vec<_> = (0..8).map(|_| s.spawn(one)).collect();
        threads.into_iter().map(|t| t.join().unwrap()).collect()
    });
    let got: Vec<SavedMessage> = opened.iter().flat_map(|(_, left)| left.clone()).collect();
    assert_eq!(ids(&got), all);
}

#[test]
fn a_damaged_message_is_kept_aside() {
    let dir = Dir::new("damaged");
    let (first, _) = Journal::open(&dir.0).unwrap();
    first.write(&message("a")).unwrap();
    first.write(&message("b")).unwrap();
    fs::write(first.path(&message("b")), "{\"text\": \"half a mes").unwrap();
    end(first);
    let (_second, left) = Journal::open(&dir.0).unwrap();
    assert_eq!(ids(&left), ["a"]);
    let aside = files_in(&dir.0).into_iter();
    let aside: Vec<_> = aside
        .filter(|f| f.to_str().unwrap().contains(".corrupt-"))
        .collect();
    assert_eq!(aside.len(), 1);
    assert_eq!(fs::read(&aside[0]).unwrap(), b"{\"text\": \"half a mes");
}

#[cfg(unix)]
#[test]
fn only_the_user_can_read_it() {
    use std::os::unix::fs::PermissionsExt;
    let dir = Dir::new("private");
    let root = dir.0.join("unsent");
    let (journal, _) = Journal::open(&root).unwrap();
    journal.write(&message("a")).unwrap();
    let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!((mode(&root), mode(&journal.dir)), (0o700, 0o700));
    for file in files_in(&journal.dir) {
        assert_eq!(mode(&file), 0o600, "{}", file.display());
    }
}

#[test]
fn writes_run_in_the_order_they_were_asked_for() {
    let (order, log) = (InOrder::default(), Arc::new(Mutex::new(Vec::new())));
    for n in 0..100 {
        let log = log.clone();
        order.push(move || log.lock().unwrap().push(n));
    }
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| order.run());
        }
    });
    order.run();
    assert!(log.lock().unwrap().iter().copied().eq(0..100));
}

const CHILD: &str = "WINGS_UNSENT_CHILD";

/// Runs only as the other process of the test below.
#[test]
fn child_that_writes_until_it_is_killed() {
    let Some(dir) = std::env::var_os(CHILD) else {
        return;
    };
    let (journal, _) = Journal::open(Path::new(&dir)).unwrap();
    for n in 0..u32::MAX {
        let id = format!("m{n:09}");
        journal.write(&message(&id)).unwrap();
        println!("wrote {id}");
    }
}

#[test]
fn a_killed_app_leaves_every_message_it_had_written() {
    let dir = Dir::new("killed");
    for round in 1..=3 {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "--nocapture"])
            .arg(format!("{}::child_that_writes_until_it_is_killed", {
                let path = module_path!();
                path.split_once("::").unwrap().1
            }))
            .env(CHILD, &dir.0)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let mut wrote = Vec::new();
        for line in lines.map_while(Result::ok) {
            if let Some((_, id)) = line.split_once("wrote ") {
                wrote.push(id.to_owned());
            }
            if wrote.len() == round * 7 {
                // Exactly this process, in the middle of its work.
                child.kill().unwrap();
                break;
            }
        }
        assert_eq!(wrote.len(), round * 7);
        child.wait().unwrap();
        let (journal, left) = Journal::open(&dir.0).unwrap();
        let left = ids(&left);
        assert!(wrote.iter().all(|id| left.contains(id)), "{left:?}");
        left.iter()
            .for_each(|id| journal.remove(&message(id)).unwrap());
    }
}

#[test]
fn in_order_requests_only_one_runner_while_queued_or_draining() {
    use std::sync::{Arc, Mutex, mpsc};

    let order = InOrder::default();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();

    let s0 = Arc::clone(&seen);
    assert!(order.push(move || {
        started_tx.send(()).unwrap();
        release_rx.recv().unwrap();
        s0.lock().unwrap().push(0);
    }));
    // Queuing while a runner is scheduled does not ask for extra tasks.
    for i in 1..10 {
        let s = Arc::clone(&seen);
        assert!(!order.push(move || s.lock().unwrap().push(i)));
    }

    let runner = order.clone();
    let thread = std::thread::spawn(move || runner.run());
    started_rx.recv().unwrap();
    // Queuing while the runner is executing job 0 still reuses that single runner.
    for i in 10..20 {
        let s = Arc::clone(&seen);
        assert!(!order.push(move || s.lock().unwrap().push(i)));
    }
    release_tx.send(()).unwrap();
    thread.join().unwrap();
    assert_eq!(*seen.lock().unwrap(), (0..20).collect::<Vec<_>>());

    // Once drained, the next push asks for a fresh runner.
    let s20 = Arc::clone(&seen);
    assert!(order.push(move || s20.lock().unwrap().push(20)));
    order.run();
    assert_eq!(seen.lock().unwrap().last().copied(), Some(20));
}
