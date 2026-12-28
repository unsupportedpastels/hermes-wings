//! `desktop.ssh_path` and the SSH timeouts of `config.yaml`, by Hermes
//! Desktop's rules. They are read for each new connection.

use super::target::ssh_binary;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

const MAX_FILE: u64 = 4 * 1024 * 1024;
const MAX_SECS: u64 = 120;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SshSettings {
    /// The program to run, or the failure kind when the set one is not usable.
    pub ssh: Result<PathBuf, &'static str>,
    pub connect: Option<Duration>,
    pub forward: Option<Duration>,
    /// Keys whose value is not a whole number of seconds; the default stays.
    pub ignored: Vec<&'static str>,
}

/// The last `  key: value` under a top-level `desktop:`, without its comment.
fn value<'a>(yaml: &'a str, key: &str) -> Option<&'a str> {
    let head = |l: &&str| {
        let rest = l.strip_prefix("desktop:").map(str::trim_start);
        rest.is_some_and(|r| r.is_empty() || r.starts_with('#'))
    };
    let block = yaml.lines().skip_while(|l| !head(l)).skip(1);
    let inside = |l: &&str| l.is_empty() || l.starts_with([' ', '\t', '#']);
    let raw = block
        .take_while(inside)
        .filter_map(|l| l.strip_prefix("  ")?.strip_prefix(key)?.strip_prefix(':'))
        .last()?;
    let note = raw
        .match_indices('#')
        .find(|(i, _)| raw[..*i].ends_with(char::is_whitespace));
    let text = note.map_or(raw, |(i, _)| &raw[..i]).trim();
    (!text.is_empty()).then_some(text)
}
fn unquote(text: &str) -> &str {
    let inner = |q: char| text.strip_prefix(q)?.strip_suffix(q);
    inner('"').or_else(|| inner('\'')).unwrap_or(text)
}

/// A real program at a full path. Windows runs `.bat` and `.cmd` files through
/// its command shell, so only an `.exe` will do there.
fn program(raw: &str, windows: bool) -> Result<PathBuf, &'static str> {
    let path = PathBuf::from(raw);
    let file = std::fs::metadata(&path).ok().filter(|m| m.is_file());
    let runs = if windows {
        let ext = path.extension().and_then(|e| e.to_str());
        ext.is_some_and(|e| e.eq_ignore_ascii_case("exe"))
    } else {
        true
    };
    let plain = path.is_absolute() && !raw.chars().any(char::is_control);
    if plain && runs && file.is_some_and(|m| executable(&m)) {
        Ok(path)
    } else {
        Err("bad-ssh-path")
    }
}
#[cfg(unix)]
fn executable(file: &std::fs::Metadata) -> bool {
    std::os::unix::fs::PermissionsExt::mode(&file.permissions()) & 0o111 != 0
}
#[cfg(not(unix))]
fn executable(_: &std::fs::Metadata) -> bool {
    true
}

impl SshSettings {
    /// Reads `config.yaml` in the Hermes home of this device.
    pub fn load(home: Option<&Path>) -> Self {
        let mut text = Vec::new();
        let file = home.and_then(|h| std::fs::File::open(h.join("config.yaml")).ok());
        if let Some(file) = file {
            let _ = file.take(MAX_FILE).read_to_end(&mut text);
        }
        Self::parse(&String::from_utf8_lossy(&text), cfg!(windows))
    }
    /// `ssh_path` counts on Windows only, as `config.yaml` documents it.
    fn parse(yaml: &str, windows: bool) -> Self {
        let set = value(yaml, "ssh_path").filter(|_| windows);
        let set = set.map(|raw| match raw.starts_with('"') {
            true => unquote(raw).replace("\\\\", "\\"),
            false => unquote(raw).to_owned(),
        });
        let set = set.map(|p| p.trim().to_owned()).filter(|p| !p.is_empty());
        let mut ignored = Vec::new();
        let mut secs = |key: &'static str| {
            let raw = unquote(value(yaml, key)?).trim();
            let digits = !raw.is_empty() && raw.bytes().all(|b| b.is_ascii_digit());
            let n = raw.parse::<u64>().ok().filter(|n| digits && *n > 0);
            if n.is_none() {
                ignored.push(key);
            }
            n.map(|n| Duration::from_secs(n.min(MAX_SECS)))
        };
        let (connect, forward) = (secs("ssh_connect_timeout"), secs("ssh_forward_timeout"));
        Self {
            ssh: set.map_or_else(|| Ok(ssh_binary()), |p| program(&p, windows)),
            connect,
            forward,
            ignored,
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn timeouts_are_whole_seconds_with_a_limit() {
        let read = |v: &str| {
            let yaml = format!(
                "a: 1\ndesktop: # mine\n  x: 2\n\n# note\n  ssh_connect_timeout: {v}\nz:\n  ssh_forward_timeout: 9\n"
            );
            let s = SshSettings::parse(&yaml, false);
            assert_eq!(s.forward, None, "another block");
            (s.connect.map(|d| d.as_secs()), s.ignored.len())
        };
        for (v, secs) in [
            ("45", 45),
            ("'45'  # slow", 45),
            ("\"7\"", 7),
            ("9999", 120),
        ] {
            assert_eq!(read(v), (Some(secs), 0), "{v}");
        }
        for v in ["45s", "1.5", "0", "-3", "+3", "yes", "[1]"] {
            assert_eq!(read(v), (None, 1), "{v}");
        }
        assert_eq!(read(""), (None, 0));
        assert_eq!(SshSettings::parse("", false).ssh, Ok(ssh_binary()));
    }

    #[test]
    fn the_ssh_path_must_be_a_real_program() {
        use std::os::unix::fs::PermissionsExt;
        let name = format!("wings-sshpath-{:08x}", rand::random::<u32>());
        let dir = std::env::temp_dir().join(name);
        std::fs::create_dir_all(dir.join("folder.exe")).unwrap();
        let file = |name: &str, mode: u32| {
            let path = dir.join(name);
            std::fs::write(&path, "").unwrap();
            std::fs::set_permissions(&path, PermissionsExt::from_mode(mode)).unwrap();
            path
        };
        let good = file("my ssh.exe", 0o755);
        file("plain.exe", 0o644);
        file("ssh.cmd", 0o755);
        let read = |path: &str, windows| {
            SshSettings::parse(&format!("desktop:\n  ssh_path: {path}\n"), windows).ssh
        };
        let at = |name: &str| dir.join(name).display().to_string();
        assert_eq!(read(&at("my ssh.exe"), true), Ok(good.clone()));
        assert_eq!(read(&format!("\"{}\"", at("my ssh.exe")), true), Ok(good));
        for bad in ["folder.exe", "plain.exe", "ssh.cmd", "gone.exe"] {
            assert_eq!(read(&at(bad), true), Err("bad-ssh-path"), "{bad}");
        }
        for bad in ["ssh.exe", "ssh.exe & calc", "'; id'"] {
            assert_eq!(read(bad, true), Err("bad-ssh-path"), "{bad}");
        }
        // Not a setting on this kind of device, and empty means automatic.
        assert_eq!(read(&at("gone.exe"), false), Ok(ssh_binary()));
        assert_eq!(read("''", true), Ok(ssh_binary()));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
