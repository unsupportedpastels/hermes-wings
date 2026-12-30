//! Work done only after the native Update click. Never run Git in the user's checkout.
use super::install::{Layout, private_dir};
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

fn notice(log: &mut File, show: &mut impl FnMut(String)) -> io::Result<()> {
    let mut text = String::new();
    log.take(16384).read_to_string(&mut text)?;
    let mut latest = None;
    for line in text.lines().filter(|l| l.starts_with("install: ")) {
        let title = if line.ends_with("/app.log") {
            "Building Hermes Wings"
        } else if line.ends_with("/pages.log") {
            "Building the settings pages"
        } else if line.ends_with("/download.log") {
            "Downloading the settings pages"
        } else if line.starts_with("install: [") {
            line.trim_start_matches("install: ")
        } else {
            continue;
        };
        latest = Some(title);
    }
    if let Some(title) = latest {
        show(title.to_owned());
    }
    Ok(())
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
    show: &mut impl FnMut(String),
) -> io::Result<()> {
    if cancel.load(Ordering::Acquire) {
        return Err(Error::other(STOP));
    }
    let dest = File::options().append(true).open(file)?;
    let start = dest.metadata().map(|m| m.len()).unwrap_or(0);
    let mut reader = File::open(file)?;
    let mut child = command.stdout(dest.try_clone()?).stderr(dest).spawn()?;
    let mut canceled = false;
    loop {
        let _ = notice(&mut reader, show);
        if let Some(status) = child.try_wait()? {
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
    mut show: impl FnMut(String),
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
    show("Checking Git and the installation folder".into());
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
    show("Downloading Hermes Wings".into());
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
    show("Verifying the update history".into());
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
    show("Checking tools and free disk space".into());
    let dry_start = fs::metadata(&log).map(|m| m.len()).unwrap_or(0);
    run(installer(layout, target, true), &log, cancel, &mut show)?;
    if log_requests_clear(&log, dry_start) {
        show("Clearing the cached build folder to free disk space".into());
        remove(&src.join("target"))?;
    }
    show("Preparing the settings pages".into());
    run(installer(layout, target, false), &log, cancel, &mut show)?;
    show("Verifying the new app".into());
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
    let mut seen = Vec::new();
    notice(&mut reader, &mut |step| seen.push(step)).unwrap();
    let _ = fs::remove_file(&path);
    assert_eq!(seen, vec!["[50/50] working"]);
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
