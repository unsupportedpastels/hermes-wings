//! Work done only after the native Update click. Never run Git in the user's checkout.
use super::install::{Layout, private_dir};
use super::step::{self, BuildStep, DEFAULT_STEP, StepTracker};
use std::{
    env,
    fs::{self, File},
    io::{self, Error, Read, Seek, SeekFrom, Write},
    path::Path,
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::Duration,
};
use wings_protocol::source_update::{bundle_digest, object_id};

pub(super) const ORIGIN: &str = "https://github.com/unsupportedpastels/hermes-wings.git";
const AGAIN: &str = "A newer version was published. Check again before updating.";
const STOP: &str = "Update canceled. Your installed app is unchanged.";
const HISTORY: &str = "This installed version does not belong to the public update history. Nothing was changed. To update, follow the install instructions in the README.";

fn clean(cmd: &mut Command, root: &Path) {
    cmd.env_clear().stdin(Stdio::null());
    for name in [
        "PATH",
        "SystemRoot",
        "SystemDrive",
        "WINDIR",
        "ProgramFiles",
        "ProgramFiles(x86)",
        "ProgramW6432",
        "ComSpec",
        "PATHEXT",
        "PROCESSOR_ARCHITECTURE",
        "NUMBER_OF_PROCESSORS",
        "ProgramData",
    ] {
        if let Some(value) = env::var_os(name) {
            cmd.env(name, value);
        }
    }
    let home = root.join("home");
    let real = env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .map(std::path::PathBuf::from)
        .unwrap_or_default();
    cmd.env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("APPDATA", home.join("roaming"))
        .env("LOCALAPPDATA", home.join("local"))
        .env(
            "RUSTUP_HOME",
            env::var_os("RUSTUP_HOME")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| real.join(".rustup")),
        )
        .env("TMPDIR", &home)
        .env("TMP", &home)
        .env("TEMP", &home)
        .env("LANG", "en_US.UTF-8")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GCM_INTERACTIVE", "never")
        .env("GIT_ALLOW_PROTOCOL", "https")
        .env("GIT_CONFIG_COUNT", "5")
        .env("GIT_CONFIG_KEY_0", "http.sslVerify")
        .env("GIT_CONFIG_VALUE_0", "true")
        .env("GIT_CONFIG_KEY_1", "http.followRedirects")
        .env("GIT_CONFIG_VALUE_1", "false")
        .env("GIT_CONFIG_KEY_2", "core.hooksPath")
        .env("GIT_CONFIG_VALUE_2", home.join("empty-hooks"))
        .env("GIT_CONFIG_KEY_3", "submodule.recurse")
        .env("GIT_CONFIG_VALUE_3", "false")
        .env("GIT_CONFIG_KEY_4", "credential.helper")
        .env("GIT_CONFIG_VALUE_4", "")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("CARGO_BUILD_JOBS", "2")
        .env("WINGS_BUILD_JOBS", "2");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000 | 0x00000040); // CREATE_NO_WINDOW | IDLE_PRIORITY_CLASS
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
}

#[cfg(all(test, windows))]
#[test]
fn the_build_process_yields_to_interactive_work() {
    crate::install_test_guards();
    let mut child = Command::new("powershell.exe");
    let dir = env::temp_dir().join(format!("idle build {}", std::process::id()));
    fs::create_dir_all(dir.join("home")).unwrap();
    clean(&mut child, &dir);
    let out = child
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "[Console]::Out.Write([Diagnostics.Process]::GetCurrentProcess().PriorityClass)",
        ])
        .output()
        .unwrap();
    fs::remove_dir_all(dir).unwrap();
    assert!(out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stdout), "Idle");
}

fn git(layout: &Layout, args: &[&str]) -> Command {
    let mut command = Command::new("git");
    clean(&mut command, &layout.root);
    command.current_dir(layout.root.join("source")).args(args);
    command
}

fn notice(
    log: &mut File,
    tracker: &mut StepTracker,
    show: &mut impl FnMut(BuildStep),
) -> io::Result<()> {
    step::read_new_step(log, tracker, show)
}

fn read_log_since(file: &Path, start: u64) -> String {
    let Ok(mut f) = File::open(file) else {
        return String::new();
    };
    if f.seek(SeekFrom::Start(start)).is_err() {
        return String::new();
    }
    let mut buf = Vec::new();
    let _ = f.take(65_536).read_to_end(&mut buf);
    String::from_utf8_lossy(&buf).into_owned()
}

fn fmt_disk_kb(kb: u64, unit: &str) -> String {
    let tenths = kb.saturating_mul(10) / 1_048_576;
    if tenths.is_multiple_of(10) {
        format!("{} {unit}", tenths / 10)
    } else {
        format!("{}.{} {unit}", tenths / 10, tenths % 10)
    }
}

fn disk_space_message(line: &str) -> Option<String> {
    let rest = line
        .trim_end_matches('\r')
        .strip_prefix("install: DISK_SPACE ")?;
    let (free_tok, rest) = rest.split_once(' ')?;
    let (reuse_tok, rest) = rest.split_once(' ')?;
    let (need_tok, path_tok) = rest.split_once(' ')?;
    let free_kb: u64 = free_tok.strip_prefix("free_kb=")?.parse().ok()?;
    let reuse_kb: u64 = reuse_tok.strip_prefix("reusable_kb=")?.parse().ok()?;
    let need_kb: u64 = need_tok.strip_prefix("needed_kb=")?.parse().ok()?;
    let raw_path = path_tok.strip_prefix("path=")?.trim();
    let stripped = raw_path
        .strip_suffix("/source")
        .or_else(|| raw_path.strip_suffix("\\source"))
        .unwrap_or(raw_path);
    let place: String = stripped
        .chars()
        .filter(|c| !c.is_control())
        .take(240)
        .collect();
    if place.is_empty() {
        return None;
    }
    let unit = if cfg!(target_os = "linux") {
        "GiB"
    } else {
        "GB"
    };
    let free = fmt_disk_kb(free_kb, unit);
    if reuse_kb > 0 && need_kb > reuse_kb {
        let need_now = fmt_disk_kb(need_kb - reuse_kb, unit);
        let reuse = fmt_disk_kb(reuse_kb, unit);
        Some(format!(
            "Not enough free disk space in {place}: {free} free, {need_now} needed ({reuse} already cached for reuse); your installed Hermes Wings was not changed."
        ))
    } else {
        let need = fmt_disk_kb(need_kb, unit);
        Some(format!(
            "Not enough free disk space in {place}: {free} free, {need} needed; your installed Hermes Wings was not changed."
        ))
    }
}

fn log_disk_space_error(file: &Path, start: u64) -> Option<String> {
    let slice = read_log_since(file, start);
    slice.lines().rev().find_map(disk_space_message)
}

fn log_requests_clear(file: &Path, start: u64) -> bool {
    read_log_since(file, start)
        .lines()
        .any(|line| line.trim_end_matches('\r') == "install: DISK_SPACE_CLEAR")
}

fn run(
    mut command: Command,
    file: &Path,
    cancel: &AtomicBool,
    show: &mut impl FnMut(BuildStep),
) -> io::Result<()> {
    if cancel.load(Ordering::Acquire) {
        return Err(Error::other(STOP));
    }
    let dest = File::options().append(true).open(file)?;
    let start = dest.metadata().map(|m| m.len()).unwrap_or(0);
    let mut reader = File::open(file)?;
    let _ = reader.seek(SeekFrom::Start(start));
    let mut tracker = StepTracker::default();
    let mut child = command.stdout(dest.try_clone()?).stderr(dest).spawn()?;
    let mut canceled = false;
    loop {
        let _ = notice(&mut reader, &mut tracker, show);
        if let Some(status) = child.try_wait()? {
            let _ = notice(&mut reader, &mut tracker, show);
            if let Some(step) = tracker.flush() {
                show(step);
            }
            if canceled || cancel.load(Ordering::Acquire) {
                return Err(Error::other(STOP));
            }
            if status.success() {
                return Ok(());
            }
            if let Ok(mut log) = File::options().append(true).open(file) {
                let _ = writeln!(log, "install: command exited with {status}");
            }
            if let Some(message) = log_disk_space_error(file, start) {
                return Err(Error::other(message));
            }
            return Err(Error::other(
                "The update could not finish. Your installed Hermes Wings was not changed. Choose Open log for the full details.",
            ));
        }
        if !canceled && cancel.load(Ordering::Acquire) {
            canceled = true;
            // Only the build subprocess tree, never a running copy of Wings.
            #[cfg(unix)]
            let _ = Command::new("/bin/kill")
                .args(["-TERM", "--", &format!("-{}", child.id())])
                .status();
            #[cfg(windows)]
            let _ = Command::new("taskkill.exe")
                .args(["/T", "/PID", &child.id().to_string(), "/F"])
                .status();
        }
        thread::sleep(Duration::from_millis(160));
    }
}

fn installer(layout: &Layout, sha: &str, dry: bool) -> Command {
    let mut cmd = if cfg!(windows) {
        let mut c = Command::new("powershell.exe");
        c.args([
            "-NoLogo",
            "-NonInteractive",
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
            "tools/install.ps1",
            "-StageOnly",
            "-Dest",
        ]);
        c
    } else {
        let mut c = Command::new("/usr/bin/nice");
        c.args([
            "-n",
            "10",
            "/bin/bash",
            if cfg!(target_os = "macos") {
                "tools/install.sh"
            } else {
                "tools/install-linux.sh"
            },
            "--stage-only",
            "--dest",
        ]);
        c
    };
    clean(&mut cmd, &layout.root);
    cmd.current_dir(layout.root.join("source"))
        .env("WINGS_VERIFIED_SOURCE", sha)
        .arg(layout.destination());
    if dry {
        cmd.arg(if cfg!(windows) {
            "-DryRun"
        } else {
            "--dry-run"
        });
    }
    cmd
}

fn remove(path: &Path) -> io::Result<()> {
    if path.try_exists()? {
        fs::remove_dir_all(path)?;
    }
    Ok(())
}

fn over_limit(path: &Path, left: &mut u64) -> io::Result<bool> {
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            if over_limit(&entry.path(), left)? {
                return Ok(true);
            }
        } else {
            *left = left.saturating_sub(entry.metadata()?.len());
            if *left == 0 {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Tests can supply a disposable repository and build identity; product builds
/// always use the compile-time identity and the single public repository.
pub(super) fn prepare(
    layout: &Layout,
    installed: super::Build<'_>,
    base: Option<&str>,
    target: &str,
    cancel: &AtomicBool,
    mut show: impl FnMut(BuildStep),
    origin: &str,
) -> io::Result<String> {
    if (!cfg!(test) && origin != ORIGIN) || !object_id(target) {
        return Err(Error::other(AGAIN));
    }
    super::install::ordinary_user()?;
    let _lock = layout.lock()?;
    layout.check_destination()?;
    let log = layout.log();
    writeln!(File::create(&log)?, "Hermes Wings update to {target}")?;
    show(BuildStep::plain("Checking Git and the installation folder"));
    private_dir(&layout.root.join("home"))?;
    let src = layout.root.join("source");
    let cache = layout.root.join("build");
    if src.join("target").is_dir() && !cache.exists() {
        fs::rename(src.join("target"), &cache)?;
    }
    remove(&src)?;
    private_dir(&src)?;
    let git = |args: &[&str]| git(layout, args);
    if !git(&["--version"])
        .output()
        .is_ok_and(|o| o.status.success())
    {
        return Err(Error::other(if cfg!(windows) {
            "Install Git: winget install Git.Git"
        } else if cfg!(target_os = "macos") {
            "Install Git: xcode-select --install"
        } else {
            "Install Git with your package manager, for example: sudo apt install git"
        }));
    }
    show(BuildStep::plain("Downloading Hermes Wings"));
    run(
        git(&["init", "--quiet", "--template="]),
        &log,
        cancel,
        &mut show,
    )?;
    let mut fetch = git(&[
        "fetch",
        "--no-tags",
        "--no-recurse-submodules",
        "--",
        origin,
        "refs/heads/main",
    ]);
    if cfg!(test) && origin.starts_with("file://") {
        fetch.env("GIT_ALLOW_PROTOCOL", "file");
    }
    run(fetch, &log, cancel, &mut show)?;
    let head = git(&["rev-parse", "FETCH_HEAD"]).output()?;
    if !head.status.success() || String::from_utf8_lossy(&head.stdout).trim() != target {
        return Err(Error::other(AGAIN));
    }
    show(BuildStep::plain("Verifying the update history"));
    let is_ancestor = |id: &str| {
        object_id(id)
            && git(&["merge-base", "--is-ancestor", id, target])
                .output()
                .is_ok_and(|o| o.status.success())
    };
    let installed = if cfg!(test) {
        installed
    } else {
        super::Build::current()
    };
    let verified = if installed.public {
        is_ancestor(installed.commit.unwrap_or_default())
    } else if base.is_none_or(is_ancestor) {
        // Only the native prompt for an unpublished build can authorize a
        // replacement. An installed public build always requires ancestry.
        true
    } else {
        let trees = git(&["log", "--format=%T", target]).output()?;
        trees.status.success()
            && String::from_utf8_lossy(&trees.stdout)
                .lines()
                .any(|t| Some(t) == installed.tree)
    };
    if !verified {
        return Err(Error::other(HISTORY));
    }
    run(
        git(&[
            "checkout",
            "--quiet",
            "--detach",
            "--no-recurse-submodules",
            target,
        ]),
        &log,
        cancel,
        &mut show,
    )?;
    if cache.is_dir() {
        fs::rename(cache, src.join("target"))?;
    }
    remove(&layout.destination())?;
    show(BuildStep::plain("Checking tools and free disk space"));
    let dry_start = fs::metadata(&log).map(|m| m.len()).unwrap_or(0);
    run(installer(layout, target, true), &log, cancel, &mut show)?;
    if log_requests_clear(&log, dry_start) {
        show(BuildStep::plain(
            "Clearing the cached build folder to free disk space",
        ));
        remove(&src.join("target"))?;
    }
    show(BuildStep::plain(DEFAULT_STEP));
    run(installer(layout, target, false), &log, cancel, &mut show)?;
    show(BuildStep::plain("Checking the new version"));
    let seal = bundle_digest(&layout.staged())?;
    let mut budget = 8_u64 << 30;
    let target_dir = src.join("target");
    if target_dir.exists() && over_limit(&target_dir, &mut budget)? {
        remove(&target_dir)?;
    }
    if cancel.load(Ordering::Acquire) {
        return Err(Error::other(STOP));
    }
    layout.save_ready(&seal, target)?;
    Ok(seal)
}

#[cfg(test)]
#[test]
fn notice_coalesces_a_burst_to_the_latest_step() {
    crate::install_test_guards();
    let path = env::temp_dir().join(format!("notice-burst-{}.log", std::process::id()));
    let mut writer = File::create(&path).unwrap();
    for i in 1..=50 {
        writeln!(writer, "install: [{i}/50] working").unwrap();
    }
    drop(writer);
    let mut reader = File::open(&path).unwrap();
    let mut tracker = StepTracker::default();
    let mut seen = Vec::new();
    notice(&mut reader, &mut tracker, &mut |step| {
        seen.push(step.plain_text())
    })
    .unwrap();
    let _ = fs::remove_file(&path);
    assert_eq!(seen, vec!["Building the update · Step 50 of 50"]);
}

#[cfg(test)]
#[test]
fn failed_command_returns_plain_sentence_while_keeping_raw_output_in_log() {
    crate::install_test_guards();
    let path = env::temp_dir().join(format!("stage-fail-{}.log", std::process::id()));
    File::create(&path).unwrap();
    let cmd = if cfg!(windows) {
        let mut c = Command::new("cmd.exe");
        c.args(["/C", "echo RAW_COMPILER_TAIL_TOKEN 1>&2 & exit /B 7"]);
        c
    } else {
        let mut c = Command::new("/bin/sh");
        c.args(["-c", "echo RAW_COMPILER_TAIL_TOKEN >&2; exit 7"]);
        c
    };
    let cancel = AtomicBool::new(false);
    let err = run(cmd, &path, &cancel, &mut |_| {})
        .unwrap_err()
        .to_string();
    let log = fs::read_to_string(&path).unwrap();
    let _ = fs::remove_file(&path);
    assert!(
        err.contains("not changed"),
        "missing unchanged reassurance: {err}"
    );
    assert!(err.contains("Open log"), "missing Open log hint: {err}");
    assert!(
        !err.contains("RAW_COMPILER_TAIL_TOKEN"),
        "raw command tail leaked into UI error: {err}"
    );
    assert!(
        log.contains("RAW_COMPILER_TAIL_TOKEN"),
        "raw output missing from log: {log}"
    );
}

#[cfg(test)]
#[test]
fn disk_space_failure_returns_one_sentence_with_free_needed_and_where() {
    crate::install_test_guards();
    let path = env::temp_dir().join(format!("stage-disk-{}.log", std::process::id()));
    File::create(&path).unwrap();
    let marker = format!(
        "install: DISK_SPACE free_kb={} reusable_kb={} needed_kb={} path=/tmp/wings-upd/source",
        2 * 1048576,
        3 * 1048576,
        6 * 1048576
    );
    let cmd = if cfg!(windows) {
        let mut c = Command::new("cmd.exe");
        c.args(["/C", &format!("echo {marker} 1>&2 & exit /B 1")]);
        c
    } else {
        let mut c = Command::new("/bin/sh");
        c.args(["-c", &format!("echo '{marker}' >&2; exit 1")]);
        c
    };
    let cancel = AtomicBool::new(false);
    let err = run(cmd, &path, &cancel, &mut |_| {})
        .unwrap_err()
        .to_string();
    let _ = fs::remove_file(&path);
    assert!(err.contains("2 "), "missing free amount: {err}");
    assert!(err.contains("3 "), "missing effective needed amount: {err}");
    assert!(err.contains("/tmp/wings-upd"), "missing path: {err}");
    assert!(err.contains("not changed"), "missing unchanged note: {err}");
    let sentences = err.matches(". ").count() + usize::from(err.ends_with('.'));
    assert_eq!(sentences, 1, "must be one sentence: {err}");

    let fractional = disk_space_message(&format!(
        "install: DISK_SPACE free_kb={} reusable_kb=0 needed_kb={} path=C:\\upd\\source\r",
        5 * 1_048_576 + 1_040_000,
        6 * 1_048_576
    ))
    .unwrap();
    assert!(fractional.contains("5.9 "), "{fractional}");
    assert!(fractional.contains("6 "), "{fractional}");
    assert!(fractional.contains("C:\\upd"), "{fractional}");
    assert!(!fractional.contains("cached for reuse"), "{fractional}");
}

#[cfg(test)]
#[test]
fn notice_reads_plain_steps_from_macos_windows_and_linux_lines() {
    crate::install_test_guards();
    let trace = |lines: &[&str]| {
        let mut tracker = StepTracker::default();
        let mut seen = Vec::new();
        for line in lines {
            if let Some(step) = tracker.push_bytes(line.as_bytes()) {
                seen.push(step.plain_text());
            }
        }
        seen
    };
    // Exact line shapes from tools/install.sh (macOS).
    let mac = trace(&[
        "install: macOS 15.0, darwin-arm64, Rust 1.85.0: everything needed is there.\n",
        "install: [1/5] downloading hermes-agent at 584faaea58 (one commit, no sign-in)\n",
        "install: output: /tmp/upd/source/target/install/download.log\n",
        "install: [2/5] downloading Node.js 22.14.0 and pnpm 10.6.0 into the build folder\n",
        "install: [3/5] building the pages (several minutes)\n",
        "install: output: /tmp/upd/source/target/install/pages.log\n",
        "install: [4/5] building the app (several minutes)\n",
        "install: output: /tmp/upd/source/target/install/app.log\n",
        "install: [5/5] installing to /tmp/upd/staged/Hermes Wings.app\n",
        "install: Staged: /tmp/upd/staged/Hermes Wings.app\n",
    ]);
    assert_eq!(
        mac,
        vec![
            "Downloading · Step 1 of 5",
            "Downloading build tools · Step 2 of 5",
            "Building the pages · Step 3 of 5",
            "Building the app · Step 4 of 5",
            "Checking the new version · Step 5 of 5",
        ]
    );
    // Exact line shapes from tools/install.ps1 (Windows, CRLF + backslashes).
    let win = trace(&[
        "install: [1/5] pages: already built for hermes-agent 584faaea58\r\n",
        "install: [3/5] building the pages (several minutes)\r\n",
        "install: output: C:\\upd\\source\\target\\install\\patch.log\r\n",
        "install: output: C:\\upd\\source\\target\\install\\pages.log\r\n",
        "install: [4/5] building the app (several minutes)\r\n",
        "install: output: C:\\upd\\source\\target\\install\\app.log\r\n",
        "install: [5/5] installing to C:\\upd\\staged\\Hermes Wings\r\n",
        "install: Staged: C:\\upd\\staged\\Hermes Wings\r\n",
    ]);
    assert_eq!(
        win,
        vec![
            "Pages already built · Step 1 of 5",
            "Building the pages · Step 3 of 5",
            "Building the app · Step 4 of 5",
            "Checking the new version · Step 5 of 5",
        ]
    );
    // Exact line shapes from tools/install-linux.sh (no [N/5] steps emitted).
    let linux = trace(&[
        "install: Build folder: /tmp/upd/source/target/install-linux\n",
        "install: Dry run: nothing changed.\n",
        "install: Output: /tmp/upd/source/target/install-linux/download.log\n",
        "install: Output: /tmp/upd/source/target/install-linux/pages.log\n",
        "install: Output: /tmp/upd/source/target/install-linux/app.log\n",
        "install: Staged: /tmp/upd/staged\n",
    ]);
    assert_eq!(
        linux,
        vec![
            "Downloading",
            "Building the pages",
            "Building the app",
            "Checking the new version",
        ]
    );
    // Unknown output and invalid step markers stay at the plain fallback without Step N of M.
    assert!(
        trace(&[
            "Compiling foo v0.1.0\n",
            "install: [0/5] bad\n",
            "install: [6/5] bad\n",
            "install: [a/b] bad\n",
            "install: outpütä: /tmp/app.log\n",
            "install: DISK_SPACE free_kb=1 reusable_kb=0 needed_kb=2 path=/tmp\n",
        ])
        .is_empty()
    );
    assert_eq!(BuildStep::default().display_label(), "Building the update");
    // A line split across two reads still parses cleanly.
    let mut split = StepTracker::default();
    assert_eq!(split.push_bytes(b"install: [4/5] build"), None);
    let done = split
        .push_bytes(b"ing the app (several minutes)\n")
        .expect("complete line");
    assert_eq!(done.plain_text(), "Building the app · Step 4 of 5");
}
