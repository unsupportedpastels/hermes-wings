//! Opt-in `hermes://` registration for a Linux desktop session.
//!
//! Writes a per-user `.desktop` file and makes it the default for the scheme with `xdg-mime`,
//! unless another application already handles it (`--force` replaces that).

use std::path::{Path, PathBuf};
use std::process::Command;

use super::{ProtocolRegError, ProtocolRegOutcome, ProtocolUnregOutcome};

const FILE: &str = "hermes-wings.desktop";
const MIME: &str = "x-scheme-handler/hermes";

/// The desktop session's scheme table; tests use their own.
pub(crate) trait Handlers {
    /// The `.desktop` id that handles `hermes://`, or empty.
    fn current(&self) -> Result<String, ProtocolRegError>;
    fn make_default(&mut self, desktop_id: &str) -> Result<(), ProtocolRegError>;
}

struct XdgMime;

fn xdg_mime(args: &[&str]) -> Result<String, ProtocolRegError> {
    let failed = |why: String| ProtocolRegError::Desktop(format!("xdg-mime: {why}"));
    let out = Command::new("xdg-mime")
        .args(args)
        .output()
        .map_err(|e| failed(e.to_string()))?;
    if !out.status.success() {
        return Err(failed(out.status.to_string()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

impl Handlers for XdgMime {
    fn current(&self) -> Result<String, ProtocolRegError> {
        xdg_mime(&["query", "default", MIME])
    }

    fn make_default(&mut self, desktop_id: &str) -> Result<(), ProtocolRegError> {
        xdg_mime(&["default", desktop_id, MIME]).map(drop)
    }
}

/// Refused in tests: they must not change how the user's desktop opens links.
fn applications_dir() -> Result<PathBuf, ProtocolRegError> {
    if crate::real_web_view_denied() {
        return Err(ProtocolRegError::Desktop("off in tests".into()));
    }
    dirs::data_dir()
        .map(|d| d.join("applications"))
        .ok_or_else(|| ProtocolRegError::Desktop("no home directory".into()))
}

/// The `Exec` line for `exe`. Characters that need escaping there are refused.
fn exec_line(exe: &Path) -> Result<String, ProtocolRegError> {
    let bad = |why: &str| ProtocolRegError::InvalidExePath(why.to_owned());
    let path = exe.to_str().ok_or_else(|| bad("invalid UTF-8"))?;
    if !exe.is_absolute() {
        return Err(bad("must be an absolute path"));
    }
    if path
        .chars()
        .any(|c| c.is_control() || matches!(c, '"' | '`' | '$' | '\\' | '%'))
    {
        return Err(bad("contains characters a desktop file cannot hold"));
    }
    Ok(format!("Exec=\"{path}\" %u"))
}

fn io_error(path: &Path, err: &std::io::Error) -> ProtocolRegError {
    ProtocolRegError::Desktop(format!("{}: {err}", path.display()))
}

pub(crate) fn register_in(
    dir: &Path,
    handlers: &mut impl Handlers,
    exe: &Path,
    force: bool,
) -> Result<ProtocolRegOutcome, ProtocolRegError> {
    let exec = exec_line(exe)?;
    let current = handlers.current()?;
    let other = !current.is_empty() && current != FILE;
    if other && !force {
        return Err(ProtocolRegError::OwnedByOther(Some(current)));
    }
    let entry = format!(
        "[Desktop Entry]\nType=Application\nName=Hermes Wings\n{exec}\nTerminal=false\nMimeType={MIME};\n"
    );
    let path = dir.join(FILE);
    std::fs::create_dir_all(dir).map_err(|e| io_error(dir, &e))?;
    std::fs::write(&path, entry).map_err(|e| io_error(&path, &e))?;
    handlers.make_default(FILE)?;
    let command = exec["Exec=".len()..].to_owned();
    Ok(if current.is_empty() {
        ProtocolRegOutcome::Registered { command }
    } else {
        ProtocolRegOutcome::Updated {
            command,
            forced: other,
        }
    })
}

pub(crate) fn unregister_in(
    dir: &Path,
    exe: &Path,
) -> Result<ProtocolUnregOutcome, ProtocolRegError> {
    let exec = exec_line(exe)?;
    let path = dir.join(FILE);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(ProtocolUnregOutcome::NotRegistered);
        }
        Err(e) => return Err(io_error(&path, &e)),
    };
    if !text.lines().any(|l| l == exec) {
        let owner = text.lines().find_map(|l| l.strip_prefix("Exec="));
        return Err(ProtocolRegError::OwnedByOther(owner.map(str::to_owned)));
    }
    std::fs::remove_file(&path).map_err(|e| io_error(&path, &e))?;
    Ok(ProtocolUnregOutcome::Unregistered)
}

pub(super) fn register(exe: &Path, force: bool) -> Result<ProtocolRegOutcome, ProtocolRegError> {
    register_in(&applications_dir()?, &mut XdgMime, exe, force)
}

pub(super) fn unregister(exe: &Path) -> Result<ProtocolUnregOutcome, ProtocolRegError> {
    unregister_in(&applications_dir()?, exe)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake(String);
    impl Handlers for Fake {
        fn current(&self) -> Result<String, ProtocolRegError> {
            Ok(self.0.clone())
        }
        fn make_default(&mut self, id: &str) -> Result<(), ProtocolRegError> {
            self.0 = id.to_owned();
            Ok(())
        }
    }

    #[test]
    fn registers_updates_and_removes_only_its_own_entry() {
        let dir = std::env::temp_dir().join(format!("wings-scheme-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (exe, moved) = (
            Path::new("/opt/My Apps/hermes-wings"),
            Path::new("/usr/bin/w"),
        );
        let mut h = Fake("hermes-desktop.desktop".into());
        let taken = register_in(&dir, &mut h, exe, false);
        assert!(matches!(
            taken,
            Err(ProtocolRegError::OwnedByOther(Some(_)))
        ));
        assert!(!dir.exists(), "a refusal must write nothing");
        let forced = register_in(&dir, &mut h, exe, true).unwrap();
        assert!(matches!(
            forced,
            ProtocolRegOutcome::Updated { forced: true, .. }
        ));
        let text = std::fs::read_to_string(dir.join(FILE)).unwrap();
        assert!(text.contains("Exec=\"/opt/My Apps/hermes-wings\" %u\n"));
        assert!(text.contains("MimeType=x-scheme-handler/hermes;\n"));
        assert_eq!(h.0, FILE);
        let again = register_in(&dir, &mut h, exe, false).unwrap();
        assert!(matches!(
            again,
            ProtocolRegOutcome::Updated { forced: false, .. }
        ));
        let foreign = unregister_in(&dir, moved);
        assert!(matches!(
            foreign,
            Err(ProtocolRegError::OwnedByOther(Some(_)))
        ));
        assert_eq!(
            unregister_in(&dir, exe),
            Ok(ProtocolUnregOutcome::Unregistered)
        );
        assert_eq!(
            unregister_in(&dir, exe),
            Ok(ProtocolUnregOutcome::NotRegistered)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tests_cannot_register_for_real() {
        let exe = Path::new("/opt/hermes-wings");
        assert!(register(exe, true).is_err() && unregister(exe).is_err());
    }

    #[test]
    fn unsafe_paths_are_refused() {
        for bad in [
            "relative",
            "/a\"b",
            "/a$b",
            "/a%b",
            "/a\nExec=evil",
            "/a\\b",
            "/a`b",
        ] {
            assert!(exec_line(Path::new(bad)).is_err(), "{bad}");
        }
    }
}
