#[cfg(unix)]
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

use super::*;

fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("wings-ext-term-{label}-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&dir).expect("create temp test dir");
    dir
}

#[test]
fn validate_session_id_accepts_strict_ids_and_rejects_unsafe_values() {
    assert_eq!(
        validate_session_id("s_123-abc.1:2"),
        Ok("s_123-abc.1:2".to_owned())
    );
    assert_eq!(
        validate_session_id("  session-01  "),
        Ok("session-01".to_owned())
    );
    let max_ok = "a".repeat(MAX_SESSION_ID_BYTES);
    assert_eq!(validate_session_id(&max_ok), Ok(max_ok));

    let too_long = "a".repeat(MAX_SESSION_ID_BYTES + 1);
    for bad in [
        "",
        "   ",
        "-flag",
        "--help",
        "  -x",
        "a\0b",
        "a\nb",
        "a\rb",
        "a\tb",
        "a\x1bb",
        "a\x7fb",
        "a\u{0085}b",
        "a;rm -rf /",
        "a b",
        "a/b",
        "a\\b",
        "a'b",
        "a\"b",
        "a$(id)",
        &too_long,
    ] {
        assert_eq!(
            validate_session_id(bad),
            Err(OpenTerminalError::InvalidSessionId),
            "expected rejection for {bad:?}"
        );
    }
}

#[test]
fn backend_profile_arg_and_tui_resume_args_enforce_profile_regex() {
    assert_eq!(backend_profile_arg(None), None);
    assert_eq!(
        backend_profile_arg(Some(" Default ")),
        Some("default".into())
    );
    assert_eq!(backend_profile_arg(Some("work_1")), Some("work_1".into()));
    assert_eq!(
        backend_profile_arg(Some("Ops-Prod")),
        Some("ops-prod".into())
    );
    assert_eq!(backend_profile_arg(Some("0")), Some("0".into()));
    let max_prof = "p".repeat(MAX_PROFILE_ID_BYTES);
    assert_eq!(backend_profile_arg(Some(&max_prof)), Some(max_prof));

    let too_long = "x".repeat(MAX_PROFILE_ID_BYTES + 1);
    for bad in [
        "", "   ", "\0", "a b", "../x", "-p", "_lead", "a/b", "a;b", "work\n", "café", &too_long,
    ] {
        assert_eq!(backend_profile_arg(Some(bad)), None, "accepted {bad:?}");
    }

    assert_eq!(
        tui_resume_args("s-1", Some(" Work_2 ")),
        Ok(vec![
            "--profile".into(),
            "work_2".into(),
            "--tui".into(),
            "--resume".into(),
            "s-1".into(),
        ])
    );
    assert_eq!(
        tui_resume_args("s-1", Some("../evil")),
        Ok(vec!["--tui".into(), "--resume".into(), "s-1".into()])
    );
    assert_eq!(
        tui_resume_args("s-1", None),
        Ok(vec!["--tui".into(), "--resume".into(), "s-1".into()])
    );
}

#[test]
fn validate_terminal_cwd_rejects_bad_paths_and_uses_safe_home_fallback() {
    let root = temp_dir("cwd");
    let real_dir = root.join("project");
    let home_dir = root.join("home");
    fs::create_dir_all(&real_dir).unwrap();
    fs::create_dir_all(&home_dir).unwrap();
    let file_path = root.join("not-a-dir.txt");
    fs::write(&file_path, b"x").unwrap();
    let missing_path = root.join("missing");

    let canon_real = fs::canonicalize(&real_dir).unwrap();
    let canon_home = fs::canonicalize(&home_dir).unwrap();

    assert_eq!(
        validate_terminal_cwd_with_home(Some(real_dir.to_str().unwrap()), Some(home_dir.clone())),
        Ok(canon_real)
    );
    assert_eq!(
        validate_terminal_cwd_with_home(None, Some(home_dir.clone())),
        Ok(canon_home.clone())
    );
    assert_eq!(
        validate_terminal_cwd_with_home(Some("   "), Some(home_dir.clone())),
        Ok(canon_home)
    );

    for bad in [
        "relative/path",
        ".",
        "..",
        "/tmp/\0bad",
        "/tmp/bad\nline",
        "/tmp/bad\rline",
        "/tmp/bad\x7f",
        "/tmp/bad\u{0085}",
        file_path.to_str().unwrap(),
        missing_path.to_str().unwrap(),
    ] {
        assert_eq!(
            validate_terminal_cwd_with_home(Some(bad), Some(home_dir.clone())),
            Err(OpenTerminalError::InvalidCwd),
            "expected InvalidCwd for {bad:?}"
        );
    }

    assert_eq!(
        validate_terminal_cwd_with_home(None, None),
        Err(OpenTerminalError::InvalidCwd)
    );
    assert_eq!(
        validate_terminal_cwd_with_home(None, Some(PathBuf::from("relative-home"))),
        Err(OpenTerminalError::InvalidCwd)
    );
    assert_eq!(
        validate_terminal_cwd_with_home(None, Some(missing_path)),
        Err(OpenTerminalError::InvalidCwd)
    );

    let _ = fs::remove_dir_all(root);
}

#[cfg(unix)]
#[test]
fn resolve_binaries_skip_relative_dirs_directories_and_non_executables() {
    use std::os::unix::fs::PermissionsExt;

    let root = temp_dir("path");
    let dir_holder = root.join("dir_holder");
    let nonexec_dir = root.join("nonexec");
    let exec_dir = root.join("exec");
    fs::create_dir_all(dir_holder.join("hermes")).unwrap();
    fs::create_dir_all(dir_holder.join("xterm")).unwrap();
    fs::create_dir_all(&nonexec_dir).unwrap();
    fs::create_dir_all(&exec_dir).unwrap();

    for name in ["hermes", "kitty", "xterm"] {
        let nonexec = nonexec_dir.join(name);
        fs::write(&nonexec, b"nope").unwrap();
        fs::set_permissions(&nonexec, fs::Permissions::from_mode(0o644)).unwrap();
    }

    let hermes_exec = exec_dir.join("hermes");
    fs::write(&hermes_exec, b"#!/bin/sh\n").unwrap();
    fs::set_permissions(&hermes_exec, fs::Permissions::from_mode(0o755)).unwrap();

    let xterm_exec = exec_dir.join("xterm");
    fs::write(&xterm_exec, b"#!/bin/sh\n").unwrap();
    fs::set_permissions(&xterm_exec, fs::Permissions::from_mode(0o755)).unwrap();

    let kitty_exec = exec_dir.join("kitty");
    fs::write(&kitty_exec, b"#!/bin/sh\n").unwrap();
    fs::set_permissions(&kitty_exec, fs::Permissions::from_mode(0o755)).unwrap();

    let joined = std::env::join_paths([
        PathBuf::new(),
        PathBuf::from("."),
        PathBuf::from("relative/bin"),
        dir_holder.clone(),
        nonexec_dir.clone(),
        exec_dir,
    ])
    .unwrap();
    assert_eq!(resolve_hermes_binary(Some(&joined)), Some(hermes_exec));
    // `kitty` precedes `xterm` in the ordered ladder and takes no exec flag.
    assert_eq!(
        resolve_linux_terminal(Some(&joined)),
        Some((kitty_exec, None))
    );

    let missing = std::env::join_paths([PathBuf::from("."), dir_holder, nonexec_dir]).unwrap();
    assert_eq!(resolve_hermes_binary(Some(&missing)), None);
    assert_eq!(resolve_linux_terminal(Some(&missing)), None);
    assert_eq!(resolve_hermes_binary(Some(OsStr::new(""))), None);
    assert_eq!(resolve_hermes_binary(None), None);

    let _ = fs::remove_dir_all(root);
}

#[test]
fn command_and_script_builders_enforce_quoting_and_no_shell_on_linux() {
    let args = tui_resume_args("sess_1", Some("ops")).unwrap();
    let term = Path::new("/usr/bin/gnome-terminal");
    let hermes = Path::new("/usr/local/bin/hermes");
    let cwd = Path::new("/srv/work/it's here");

    let linux_cmd = build_linux_command(term, Some("--"), hermes, &args, cwd);
    assert_eq!(linux_cmd.get_program(), term);
    assert_eq!(linux_cmd.get_current_dir(), Some(cwd));
    assert_eq!(
        linux_cmd.get_args().collect::<Vec<_>>(),
        [
            "--",
            "/usr/local/bin/hermes",
            "--profile",
            "ops",
            "--tui",
            "--resume",
            "sess_1",
        ]
    );
    let linux_no_flag = build_linux_command(Path::new("/usr/bin/foot"), None, hermes, &args, cwd);
    assert_eq!(
        linux_no_flag.get_args().collect::<Vec<_>>(),
        [
            "/usr/local/bin/hermes",
            "--profile",
            "ops",
            "--tui",
            "--resume",
            "sess_1",
        ]
    );

    assert_eq!(posix_single_quote("a'b").as_deref(), Ok("'a'\\''b'"));
    assert!(posix_single_quote("a\0b").is_err());

    let mac_script = build_macos_command_script(hermes, &args, cwd).unwrap();
    assert!(mac_script.starts_with("#!/bin/sh\nset -e\n"));
    assert!(mac_script.contains("cd '/srv/work/it'\\''s here' || exit 1\n"));
    assert!(
        mac_script.contains(
            "exec '/usr/local/bin/hermes' '--profile' 'ops' '--tui' '--resume' 'sess_1'\n"
        )
    );
    assert!(!mac_script.contains("PATH"));
    assert!(!mac_script.contains("Authorization"));
    assert!(!mac_script.contains("export "));
    assert!(build_macos_command_script(hermes, &["bad\narg".into()], cwd).is_err());

    let mac_script_path = std::env::temp_dir().join("hermes-abcdef012345.command");
    assert!(mac_script_path.is_absolute());
    let mac_open = build_macos_open_command(&mac_script_path).unwrap();
    assert_eq!(mac_open.get_program(), "/usr/bin/open");
    assert_eq!(
        mac_open.get_args().collect::<Vec<_>>(),
        [mac_script_path.as_os_str()]
    );
    assert!(build_macos_open_command(Path::new("relative.command")).is_err());
    assert!(build_macos_open_command(&std::env::temp_dir().join("bad\0.command")).is_err());

    assert_eq!(
        escape_windows_cmd_quoted("C:\\a\"b%PATH%!x!").as_deref(),
        Ok("C:\\a\"\"b%%PATH%%!x!")
    );
    assert!(escape_windows_cmd_quoted("bad\nline").is_err());
    let win_script = build_windows_cmd_script(
        Path::new("C:\\Program Files\\Hermes\\hermes.exe"),
        &args,
        Path::new("C:\\Users\\demo\\100% \"work\""),
    )
    .unwrap();
    assert!(win_script.starts_with("@echo off\r\nsetlocal DisableDelayedExpansion\r\n"));
    assert!(win_script.contains("cd /d \"C:\\Users\\demo\\100%% \"\"work\"\"\" || exit /b 1\r\n"));
    assert!(win_script.contains(
        "\"C:\\Program Files\\Hermes\\hermes.exe\" \"--profile\" \"ops\" \"--tui\" \"--resume\" \"sess_1\"\r\n"
    ));
}

#[cfg(unix)]
#[test]
fn macos_script_writer_enforces_0700_refuses_symlinks_and_prunes_stale_files() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let root = temp_dir("mac-script");
    let script_dir = root.join(SCRIPT_SUBDIR);
    let content = "#!/bin/sh\nset -e\n";

    let first = write_macos_command_script_in(&script_dir, content, SCRIPT_TTL).unwrap();
    assert_eq!(
        fs::symlink_metadata(&script_dir)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    assert_eq!(
        fs::symlink_metadata(&first).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(fs::read_to_string(&first).unwrap(), content);
    let name = first.file_name().unwrap().to_str().unwrap();
    assert!(name.starts_with("hermes-") && name.ends_with(".command"));
    assert_eq!(name.len(), "hermes-".len() + 12 + ".command".len());

    // Zero TTL prunes existing `hermes-*.command` regular files but preserves unrelated files and symlinks.
    let keep_other = script_dir.join("other.txt");
    fs::write(&keep_other, b"keep").unwrap();
    let keep_link = script_dir.join("hermes-000000000000.command");
    symlink(&keep_other, &keep_link).unwrap();
    std::thread::sleep(Duration::from_millis(5));
    let second = write_macos_command_script_in(&script_dir, content, Duration::ZERO).unwrap();
    assert!(!first.exists(), "expired script should be pruned");
    assert!(keep_other.exists(), "unrelated file must not be pruned");
    assert!(
        fs::symlink_metadata(&keep_link).is_ok(),
        "symlink entry must not be removed"
    );
    assert!(second.exists());

    // Symlinked directory is refused.
    let target = root.join("real-target");
    fs::create_dir_all(&target).unwrap();
    let link_dir = root.join("link-dir");
    symlink(&target, &link_dir).unwrap();
    assert!(matches!(
        write_macos_command_script_in(&link_dir, content, SCRIPT_TTL),
        Err(OpenTerminalError::ScriptWrite(_))
    ));
    assert!(write_macos_command_script_in(Path::new("relative-dir"), content, SCRIPT_TTL).is_err());

    let _ = fs::remove_dir_all(root);
}

#[test]
fn open_session_in_terminal_validates_before_denied_guard() {
    crate::deny_real_web_view();
    assert!(crate::real_web_view_denied());

    let root = temp_dir("guard");
    let cwd = Some(root.to_str().unwrap().to_owned());

    let bad_sid = OpenInTerminalRequest {
        session_id: "-bad".into(),
        profile: Some("default".into()),
        cwd: cwd.clone(),
    };
    assert_eq!(
        open_session_in_terminal(&bad_sid),
        Err(OpenTerminalError::InvalidSessionId)
    );

    let bad_cwd = OpenInTerminalRequest {
        session_id: "sess_1".into(),
        profile: Some("default".into()),
        cwd: Some("relative/dir".into()),
    };
    assert_eq!(
        open_session_in_terminal(&bad_cwd),
        Err(OpenTerminalError::InvalidCwd)
    );

    let valid = OpenInTerminalRequest {
        session_id: "sess_1".into(),
        profile: Some("default".into()),
        cwd,
    };
    assert_eq!(
        open_session_in_terminal(&valid),
        Err(OpenTerminalError::Denied)
    );
    assert_eq!(
        OpenTerminalError::HermesNotFound.to_string(),
        "Hermes is not installed yet"
    );

    let _ = fs::remove_dir_all(root);
}

#[test]
fn is_local_gateway_url_accepts_only_loopback_origins() {
    for good in [
        "http://127.0.0.1:8080",
        "ws://127.0.0.1:8080/api/ws",
        "https://localhost:8443",
        "http://LOCALHOST.:8080/",
        "wss://[::1]:8443/api/ws",
    ] {
        assert!(is_local_gateway_url(good), "expected local for {good:?}");
    }
    for bad in [
        "",
        "   ",
        "https://example.com",
        "http://192.0.2.10:8080",
        "http://0.0.0.0:8080",
        "http://user@127.0.0.1:8080",
        "http://:pass@localhost:8080",
        "file:///etc/passwd",
        "ftp://127.0.0.1",
        "http://127.0.0.1:8080\\path",
        "http://127.0.0.1:8080\n",
    ] {
        assert!(
            !is_local_gateway_url(bad),
            "expected remote/invalid for {bad:?}"
        );
    }
}

#[cfg(any(unix, windows))]
#[test]
fn spawn_reaped_returns_error_immediately_for_missing_executable() {
    let root = temp_dir("missing-exec");
    let missing = root.join("wings-missing-terminal");
    let result = spawn_reaped(Command::new(&missing));
    assert!(
        matches!(result, Err(OpenTerminalError::Spawn(_))),
        "expected Spawn error, got {result:?}"
    );
    let _ = fs::remove_dir_all(root);
}

#[cfg(unix)]
#[test]
fn spawn_reaped_returns_before_child_exits_and_reaps_asynchronously() {
    let root = temp_dir("reap-async");
    let pid_file = root.join("child.pid");
    let (reader, writer) = std::io::pipe().unwrap();
    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", "echo $$ > \"$1\"; read _", "sh"])
        .arg(&pid_file)
        .stdin(Stdio::from(reader))
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    // Keep `writer` open so the child remains blocked on `read _` across `spawn_reaped`.
    let res = spawn_reaped(cmd);
    assert_eq!(res, Ok(()));

    let mut pid: Option<u32> = None;
    for _ in 0..3_000 {
        if let Ok(text) = fs::read_to_string(&pid_file)
            && let Ok(parsed) = text.trim().parse::<u32>()
        {
            pid = Some(parsed);
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    drop(writer);
    let pid = pid.expect("child process should start and write its pid");

    #[cfg(target_os = "linux")]
    {
        let proc_dir = PathBuf::from(format!("/proc/{pid}"));
        let mut reaped = false;
        for _ in 0..3_000 {
            if !proc_dir.exists() {
                reaped = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(reaped, "child process {pid} was not reaped after exit");
    }

    #[cfg(not(target_os = "linux"))]
    let _ = pid;

    let _ = fs::remove_dir_all(root);
}
