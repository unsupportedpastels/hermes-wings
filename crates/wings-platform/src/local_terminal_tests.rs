use super::*;
use std::io::Read;
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

struct Seen {
    parts: Receiver<Vec<u8>>,
    text: String,
}

impl Seen {
    fn new(mut output: PipeReader) -> Self {
        let (tx, parts) = channel();
        std::thread::spawn(move || {
            let mut buf = [0; 4096];
            while let Ok(n @ 1..) = output.read(&mut buf) {
                let _ = tx.send(buf[..n].to_vec());
            }
        });
        let text = String::new();
        Self { parts, text }
    }
    /// Reads on until `mark` was printed.
    fn until(&mut self, terminal: &mut LocalTerminal, mark: &str) {
        while !self.text.contains(mark) {
            let part = self.parts.recv_timeout(Duration::from_secs(60));
            let part = part.unwrap_or_else(|e| panic!("{mark}: {e}: {:?}", self.text));
            // A new console asks who it is talking to and waits for the answer.
            if part.windows(3).any(|w| w == b"\x1b[c") {
                terminal.write(b"\x1b[?1;2c").unwrap();
            }
            self.text += &String::from_utf8_lossy(&part);
        }
    }
    fn ended(&self) -> bool {
        loop {
            match self.parts.recv_timeout(Duration::from_secs(60)) {
                Ok(_) => {}
                Err(e) => return e == std::sync::mpsc::RecvTimeoutError::Disconnected,
            }
        }
    }
}

fn system(name: &str) -> PathBuf {
    Path::new(&std::env::var_os("SystemRoot").unwrap()).join(name)
}

#[test]
fn both_shells_of_windows_run_resize_and_end() {
    let dir = std::env::temp_dir().join(format!("wings pty é 日本 {}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let power = r"System32\WindowsPowerShell\v1.0\powershell.exe";
    for (shell, own) in [
        (
            r"System32\cmd.exe",
            "echo [%TERM%] & mode con | findstr Col",
        ),
        (power, "\"[$env:TERM]\"; mode con | findstr Col"),
    ] {
        let place = dir.to_str().unwrap();
        let (mut terminal, output) =
            LocalTerminal::start(&system(shell), place, (100, 30)).unwrap();
        assert_eq!(terminal.cwd, place);
        assert_eq!(Some(terminal.shell.as_str()), shell.rsplit('\\').next());
        let mut seen = Seen::new(output);
        // The prompt names the folder, letters of other scripts included.
        seen.until(&mut terminal, "日本");
        terminal.resize((71, 20));
        terminal.write(format!("{own}\r").as_bytes()).unwrap();
        seen.until(&mut terminal, "[xterm-256color]");
        seen.until(&mut terminal, "71");
        terminal.write(b"exit\r").unwrap();
        assert!(seen.ended(), "{shell}");
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn closing_ends_the_shell_and_what_runs_in_it() {
    let (mut terminal, output) =
        LocalTerminal::start(&system(r"System32\cmd.exe"), "", (80, 24)).unwrap();
    let mut seen = Seen::new(output);
    seen.until(&mut terminal, ">");
    terminal.write(b"ping -n 100 127.0.0.1\r").unwrap();
    seen.until(&mut terminal, "TTL");
    drop(terminal);
    assert!(seen.ended());
}

#[test]
fn a_file_or_a_missing_folder_still_gives_a_place_to_start() {
    let here = std::env::temp_dir();
    let file = here.join(format!("wings-pty-{}.txt", std::process::id()));
    std::fs::write(&file, "").unwrap();
    let plain = |p: PathBuf| p.components().collect::<PathBuf>();
    assert_eq!(plain(folder(file.to_str().unwrap())), plain(here));
    std::fs::remove_file(file).unwrap();
    let home = PathBuf::from(std::env::var_os("USERPROFILE").unwrap());
    for gone in ["", r"Z:\not\there", "relative"] {
        assert_eq!(folder(gone), home);
    }
}

#[test]
fn the_shell_gets_the_users_environment_in_order_and_with_colors() {
    let own = [
        ("Path", "x"),
        ("no_color", "1"),
        ("LC_CTYPE", "de"),
        ("a", "=b"),
    ];
    let own = own.map(|(k, v)| (OsString::from(k), OsString::from(v)));
    let block = String::from_utf16(&environment(own.into_iter())).unwrap();
    assert!(block.ends_with("\0\0"));
    let all: Vec<&str> = block.trim_end_matches('\0').split('\0').collect();
    assert!(all.contains(&"Path=x") && all.contains(&"LC_CTYPE=de") && all.contains(&"a==b"));
    assert!(all.contains(&"COLORTERM=truecolor"));
    assert!(!all.iter().any(|v| v.starts_with("no_color")));
    let names: Vec<String> = all
        .iter()
        .map(|v| v.split('=').next().unwrap().to_uppercase())
        .collect();
    assert!(names.is_sorted());
}
