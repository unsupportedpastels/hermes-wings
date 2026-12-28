//! Commands on Windows: Git Bash's own reading of arguments, and a job object no process leaves.
use super::*;
use crate::services::tests::{Scratch, git_bash, gone};
use std::os::windows::process::CommandExt;
use std::sync::mpsc::Receiver;

/// Set for the copy of this test program that stands for the app: its folder.
const APP: &str = "WINGS_TEST_DEVICE_APP";
/// Set for the copy that stands for a program a command starts: where it notes its number.
const JOB: &str = "WINGS_TEST_DEVICE_JOB";
/// How that copy starts another one of itself instead.
const FLAGS: &str = "WINGS_TEST_DEVICE_FLAGS";

/// `C:\a b` or `\\?\C:\a b` as Git Bash writes it.
fn unix(path: &std::path::Path) -> String {
    let path = path.to_str().unwrap();
    let path = path.replace('\\', "/");
    format!("/{}{}", path[..1].to_ascii_lowercase(), &path[2..])
}

fn spec(dir: &Scratch, command: &str) -> Spec {
    let home = dir.0.to_str().unwrap();
    let env = std::env::vars_os().filter(|(name, _)| !name.eq_ignore_ascii_case(APP));
    Spec {
        shell: git_bash(),
        command: command.into(),
        login: false,
        cwd: None,
        stdin: None,
        limit: Duration::from_secs(60),
        env: env
            .chain([("MSYS_NO_PATHCONV".into(), "1".into())])
            .collect(),
        home: home.into(),
    }
}

fn run(spec: Spec) -> (Running, Receiver<Outcome>) {
    let (tx, rx) = channel();
    let running = start(spec, move |outcome| {
        let _ = tx.send(outcome);
    });
    (running.expect("started"), rx)
}

fn output(spec: Spec) -> (String, i32) {
    let (_run, rx) = run(spec);
    let outcome = rx.recv_timeout(Duration::from_secs(60)).expect("a result");
    (outcome.output, outcome.exit_code)
}

/// Waits for a file a script writes, and reads it.
fn written(path: &std::path::Path) -> String {
    for _ in 0..3000 {
        match std::fs::read_to_string(path) {
            Ok(text) if text.ends_with('\n') => return text,
            _ => thread::sleep(Duration::from_millis(10)),
        }
    }
    panic!("nothing was written");
}

fn copy_of(test: &str) -> [String; 3] {
    let name = format!("{}::{test}", module_path!());
    let name = name.split_once("::").expect("a crate").1.to_owned();
    [name, "--exact".into(), "--test-threads=1".into()]
}

/// Not a check of its own.
#[test]
fn stand_in_for_a_program() {
    let Some(note) = std::env::var_os(JOB) else {
        return;
    };
    if let Ok(flags) = std::env::var(FLAGS) {
        let mut next = Command::new(std::env::current_exe().unwrap());
        next.args(copy_of("stand_in_for_a_program"))
            .env_remove(FLAGS)
            .creation_flags(flags.parse().unwrap())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        std::process::exit(i32::from(next.spawn().is_err()));
    }
    std::fs::write(note, format!("{}\n", std::process::id())).unwrap();
    thread::sleep(Duration::from_secs(120));
}

/// Every way a script can leave a program behind, each noting its number in a file `name`.
fn ways() -> Vec<(&'static str, String)> {
    let exe = std::env::current_exe().unwrap();
    let args = copy_of("stand_in_for_a_program");
    let (own, all) = (unix(&exe), args.join(" "));
    let native = exe.to_str().unwrap();
    let job = |name: &str| format!("{JOB}={name} '{own}' {all} >/dev/null 2>&1");
    let list = args.join(",");
    // DETACHED_PROCESS, CREATE_NEW_CONSOLE and CREATE_NEW_PROCESS_GROUP.
    let (detached, console) = (0x8 | 0x200, 0x10 | 0x200);
    vec![
        ("plain", format!("{} &", job("plain"))),
        ("group", format!("set -m; {} &", job("group"))),
        ("orphan", format!("(bash -c \"{} &\" &)", job("orphan"))),
        (
            "start",
            format!("{JOB}=start cmd /c start /b '' '{native}' {all}"),
        ),
        (
            "shell",
            format!(
                "{JOB}=shell powershell -NoProfile -Command \"Start-Process -WindowStyle Hidden '{native}' -ArgumentList {list}\""
            ),
        ),
        (
            "detached",
            format!("{FLAGS}={detached} {}", job("detached")),
        ),
        ("console", format!("{FLAGS}={console} {}", job("console"))),
    ]
}

fn script() -> String {
    ways().into_iter().map(|(_, way)| way + "\n").collect()
}

fn jobs(dir: &Scratch) -> Vec<(&'static str, String)> {
    let note = |(name, _)| (name, written(&dir.0.join(name)));
    ways().into_iter().map(note).collect()
}

fn left(jobs: &[(&'static str, String)]) -> Vec<&'static str> {
    let left = jobs.iter().filter(|(_, pid)| !gone(pid));
    left.map(|(name, _)| *name).collect()
}

/// Not a check of its own: the app that the test below kills.
#[test]
fn stand_in_for_the_app() {
    let Some(dir) = std::env::var_os(APP) else {
        return;
    };
    let dir = std::mem::ManuallyDrop::new(Scratch(dir.into()));
    let _run = run(spec(&dir, &script()));
    thread::sleep(Duration::from_secs(120));
}

#[test]
fn a_crash_of_the_app_ends_whatever_its_commands_left_behind() {
    let dir = Scratch::new();
    let mut app = Command::new(std::env::current_exe().unwrap())
        .args(copy_of("stand_in_for_the_app"))
        .env(APP, &dir.0)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let jobs = jobs(&dir);
    let before = left(&jobs).len();
    // TerminateProcess: no destructor runs.
    app.kill().unwrap();
    app.wait().unwrap();
    assert_eq!(before, jobs.len());
    let end = Instant::now() + Duration::from_secs(10);
    while !left(&jobs).is_empty() {
        assert!(Instant::now() < end, "still running: {:?}", left(&jobs));
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn what_a_command_left_behind_outlives_its_shell_but_not_the_run() {
    let dir = Scratch::new();
    let (running, rx) = run(spec(&dir, &script()));
    let jobs = jobs(&dir);
    let outcome = rx.recv_timeout(Duration::from_secs(60)).expect("a result");
    assert_eq!(outcome.exit_code, 0, "{}", outcome.output);
    assert_eq!(left(&jobs).len(), jobs.len());
    assert!(running.alive());
    running.cancel();
    let end = Instant::now() + Duration::from_secs(10);
    while !left(&jobs).is_empty() || running.alive() {
        assert!(Instant::now() < end, "still running: {:?}", left(&jobs));
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn nothing_a_command_starts_may_leave_its_job() {
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
    let dir = Scratch::new();
    let exe = unix(&std::env::current_exe().unwrap());
    let args = copy_of("stand_in_for_a_program").join(" ");
    let script = format!("{JOB}=a {FLAGS}={CREATE_BREAKAWAY_FROM_JOB} '{exe}' {args}");
    assert_eq!(output(spec(&dir, &script)).1, 1, "Windows refuses it");
    assert!(!dir.0.join("a").exists());
}

#[test]
fn a_folder_reaches_the_script_whatever_its_name() {
    let dir = Scratch::new();
    // Git Bash reads quotes, brackets and braces in arguments itself, unless they are quoted.
    let names = [
        "plain",
        "it's",
        "a'b'c",
        "x[1]",
        "x1",
        "{a,b}",
        "~",
        "two words",
        "$(touch hit)",
        "`touch hit`",
        "tail'",
        "né 日本",
        "a;b&c",
        "%TEMP%",
        "!x!",
        "#1",
    ];
    for name in names {
        std::fs::create_dir(dir.0.join(name)).unwrap();
        let (output, code) = output(Spec {
            cwd: Some(format!("{}/{name}", unix(&dir.0))),
            ..spec(&dir, "basename \"$PWD\"; touch here")
        });
        assert_eq!((output, code), (format!("{name}\n"), 0));
        assert!(dir.0.join(name).join("here").exists(), "{name}");
        assert!(!dir.0.join("hit").exists() && !dir.0.join(name).join("hit").exists());
    }
    let (_, code) = output(Spec {
        cwd: Some("/c/no/such/folder".into()),
        ..spec(&dir, "touch ran")
    });
    assert_eq!(code, 126);
    assert!(!dir.0.join("ran").exists(), "never runs somewhere else");
}

#[test]
fn a_script_arrives_letter_for_letter() {
    let dir = Scratch::new();
    std::fs::write(dir.0.join("x1"), "").unwrap();
    for (script, wanted) in [
        ("echo", "\n"),
        ("echo$IFS'a'", "a\n"),
        ("echo$IFS\"b\"", "b\n"),
        ("{echo,a}", "a\n"),
        ("C:/Windows/System32/cmd.exe /c \"echo a\\\\b\"", "a\\b\r\n"),
        (
            "echo 'C:\\Users\\me\\' \"C:\\dir\\\\\"",
            "C:\\Users\\me\\ C:\\dir\\\n",
        ),
        (
            "printf '%s|' \"a\\\"b\" 'c\"d' \\\\ \\\\\\\\",
            "a\"b|c\"d|\\|\\\\|",
        ),
        ("echo 'né 日本 🎈'", "né 日本 🎈\n"),
        (
            "# note\n\nif true; then\n\techo \"two  spaces\"\nfi\n",
            "two  spaces\n",
        ),
        ("echo x*", "x1\n"),
        ("echo 'x*' '%PATH%' '^&|<>'", "x* %PATH% ^&|<>\n"),
        ("cat <<'E'\n$x `y` \\z\nE\n", "$x `y` \\z\n"),
        // The same line in the other two shells, as a script would call them.
        ("cmd /c \"echo a b& echo %OS%\"", "a b\r\nWindows_NT\r\n"),
        (
            "env | grep -c ^WINGS_DEVICE_ || true; echo $# \"$OLDPWD\"",
            "0\n0 \n",
        ),
        (
            "powershell -NoProfile -Command 'Write-Output (\"{0}-{1}\" -f 1,$PSVersionTable.PSEdition)'",
            "",
        ),
        (
            "powershell -NoProfile -Command \"\\$x=1; Write-Output \\$x\"",
            "1\r\n",
        ),
        (
            "tasklist /FI \"IMAGENAME eq none.exe\" /NH | tr -d '\\r'",
            "",
        ),
    ] {
        for login in [false, true] {
            let (got, code) = output(Spec {
                login,
                ..spec(&dir, script)
            });
            assert_eq!(code, 0, "{script}: {got}");
            assert!(
                wanted.is_empty() || got == wanted,
                "{script}: {got:?}, not {wanted:?}"
            );
        }
    }
}

#[test]
fn a_long_script_arrives_whole() {
    let dir = Scratch::new();
    for length in [4_000, 9_000, 40_000, 300_000] {
        let script = format!(": '{}'; echo whole", "é".repeat(length));
        assert_eq!(
            output(spec(&dir, &script)),
            ("whole\n".into(), 0),
            "{length}"
        );
    }
}

#[test]
fn input_exit_code_and_time_limit_work_as_elsewhere() {
    let dir = Scratch::new();
    let (got, code) = output(Spec {
        stdin: Some("one\ntwo é\r\n".into()),
        ..spec(&dir, "cat; echo err >&2; exit 7")
    });
    assert_eq!((got.as_str(), code), ("one\ntwo é\r\nerr\n", 7));
    let (got, code) = output(Spec {
        limit: Duration::from_secs(2),
        ..spec(&dir, "sleep 60")
    });
    assert_eq!(code, 124);
    assert!(got.ends_with("[Command timed out after 2s]"));
}
