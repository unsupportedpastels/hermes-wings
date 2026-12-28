//! What this computer is to a remote agent, and what a command gets to see of it (Desktop
//! `electron/user-device/descriptor.ts` and `ipc.ts`).
use serde_json::{Value, json};
use std::cmp::Ordering;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use super::Facts;

pub(super) struct Host {
    /// What the offer says, without the parts that depend on the connection.
    pub(super) descriptor: Value,
    /// The Bash commands run with.
    pub(super) shell: Option<PathBuf>,
    pub(super) home: PathBuf,
    /// The computer use helper. It is only ever found, never installed.
    cua_driver: Option<PathBuf>,
}

/// Parts of a variable's name that keep it from a command: Desktop's list, then this app's own.
const SECRET_PARTS: [&str; 9] = [
    "TOKEN",
    "SECRET",
    "PASSWORD",
    "PASSWD",
    "CREDENTIAL",
    "TICKET",
    "COOKIE",
    "PASSPHRASE",
    "APIKEY",
];
const SECRET_STARTS: [&str; 6] = [
    "HERMES_",
    "NPM_CONFIG_",
    "NPM_PACKAGE_",
    "PNPM_CONFIG_",
    "ELECTRON_",
    "WINGS_",
];
/// A value this short can turn up anywhere by chance.
const MIN_SECRET: usize = 8;

fn is_private(name: &str) -> bool {
    let name = name.to_ascii_uppercase();
    let name = name.trim_start_matches('_');
    name.ends_with("_KEY")
        || SECRET_PARTS.iter().any(|part| name.contains(part))
        || SECRET_STARTS.iter().any(|start| name.starts_with(start))
}

/// `base` without anything secret: by name, and any variable that holds one of `secrets`.
fn clean(
    base: impl Iterator<Item = (OsString, OsString)>,
    secrets: &[String],
    cua_driver: Option<&Path>,
    windows: bool,
) -> Vec<(OsString, OsString)> {
    let holds = |value: &OsString| {
        let value = value.to_string_lossy();
        let mut real = secrets.iter().filter(|s| s.len() >= MIN_SECRET);
        real.any(|secret| value.contains(secret.as_str()))
    };
    let mut env: Vec<_> = base
        .filter(|(name, value)| !is_private(&name.to_string_lossy()) && !holds(value))
        .collect();
    let named = |env: &[(OsString, OsString)], name: &str| {
        env.iter()
            .position(|(key, _)| key.to_string_lossy().eq_ignore_ascii_case(name))
    };
    // The chosen helper goes first, so that its name does not find another copy.
    if let Some(dir) = cua_driver.and_then(Path::parent) {
        let at = named(&env, "PATH");
        let old = at.map(|at| env[at].1.clone()).unwrap_or_default();
        let parts = std::iter::once(dir.to_path_buf()).chain(std::env::split_paths(&old));
        if let Ok(path) = std::env::join_paths(parts) {
            match at {
                Some(at) => env[at].1 = path,
                None => env.push(("PATH".into(), path)),
            }
        }
    }
    if windows {
        // Git Bash would rewrite arguments such as `/FI` into paths.
        for (name, value) in [("MSYS_NO_PATHCONV", "1"), ("MSYS2_ARG_CONV_EXCL", "*")] {
            if named(&env, name).is_none() {
                env.push((name.into(), value.into()));
            }
        }
    }
    env
}

/// Compares names with their numbers read as numbers: `git-2.9` comes before `git-2.56`.
fn by_version(a: &str, b: &str) -> Ordering {
    let split = |name: &str| -> Vec<(u64, String)> {
        let mut parts = vec![(0_u64, String::new())];
        for c in name.chars() {
            let last = parts.len() - 1;
            match c.to_digit(10) {
                Some(d) if parts[last].1.is_empty() => {
                    let number = parts[last].0;
                    parts[last].0 = number.saturating_mul(10).saturating_add(d.into());
                }
                Some(d) => parts.push((d.into(), String::new())),
                None => parts[last].1.push(c),
            }
        }
        parts
    };
    split(a).cmp(&split(b))
}

/// The folders in `root` whose names start with `prefix`, the newest version first.
fn versions(root: &Path, prefix: &str) -> Vec<PathBuf> {
    let entries = std::fs::read_dir(root).into_iter().flatten().flatten();
    let names = entries.filter_map(|entry| entry.file_name().into_string().ok());
    let mut names: Vec<String> = names.filter(|name| name.starts_with(prefix)).collect();
    names.sort_by(|a, b| by_version(b, a));
    names.into_iter().map(|name| root.join(name)).collect()
}

fn on_path(program: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let dirs = std::env::split_paths(&path).filter(|dir| dir.is_absolute());
    dirs.map(|dir| dir.join(program))
        .find(|file| file.is_file())
}

/// Bash, never a plain `sh`: the gateway's scripts use what only Bash has.
#[cfg(not(windows))]
fn find_shell() -> Option<PathBuf> {
    let usual = ["/bin/bash", "/usr/bin/bash"].map(PathBuf::from);
    let mut usual = usual.into_iter();
    usual
        .find(|bash| bash.is_file())
        .or_else(|| on_path("bash"))
}

/// Git Bash, found through Git. A `bash.exe` on the search path is never taken: the one in
/// System32 is another Linux system, not this computer.
#[cfg(windows)]
pub(super) fn find_shell() -> Option<PathBuf> {
    let var = |name: &str| std::env::var_os(name).map(PathBuf::from);
    let mut gits = Vec::new();
    let local = var("LOCALAPPDATA").filter(|dir| dir.is_absolute());
    if let Some(local) = &local {
        for tool in versions(&local.join("hermes/tools"), "git-") {
            gits.push(tool.join("cmd/git.exe"));
        }
        gits.push(local.join("hermes/git/cmd/git.exe"));
        gits.push(local.join("hermes/git/bin/git.exe"));
        for app in versions(&local.join("UGit"), "app-") {
            gits.push(app.join("resources/app/git/cmd/git.exe"));
        }
    }
    let files = var("ProgramFiles").unwrap_or_else(|| "C:/Program Files".into());
    let files86 = var("ProgramFiles(x86)").unwrap_or_else(|| "C:/Program Files (x86)".into());
    gits.push(files.join("Git/cmd/git.exe"));
    gits.push(files86.join("Git/cmd/git.exe"));
    gits.extend(local.map(|local| local.join("Programs/Git/cmd/git.exe")));
    gits.extend(on_path("git.exe"));
    let bash = |git: PathBuf| Some(git.parent()?.parent()?.join("bin/bash.exe"));
    gits.into_iter()
        .filter_map(bash)
        .find(|bash| bash.is_file())
}

/// The newest copy among Hermes' own tools, else the one on the search path.
fn find_cua_driver(tools: &[PathBuf]) -> Option<PathBuf> {
    let names = ["cua-driver", "cua-driver.exe"];
    let own = tools.iter().flat_map(|root| versions(root, "cua-driver-"));
    let mut own = own.flat_map(|dir| names.map(|name| dir.join(name)));
    own.find(|file| file.is_file())
        .or_else(|| names.into_iter().find_map(on_path))
}

/// `C:\Users\me` as Git Bash writes it, `/c/Users/me`. Other paths stay as they are.
fn shell_path(path: &Path, windows: bool) -> String {
    let path = path.to_string_lossy();
    if !windows {
        return path.into_owned();
    }
    let path = path.replace('\\', "/");
    match path.split_once(':') {
        Some((drive, rest)) if drive.len() == 1 => {
            let rest = rest.trim_matches('/');
            let slash = if rest.is_empty() { "" } else { "/" };
            format!("/{}{slash}{rest}", drive.to_ascii_lowercase())
        }
        _ => path,
    }
}

#[cfg(target_os = "macos")]
fn first_line(program: &str, args: &[&str]) -> Option<String> {
    let mut cmd = std::process::Command::new(program);
    cmd.args(args)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let out = cmd.output().ok().filter(|out| out.status.success())?;
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text.lines().map(str::trim).find(|line| !line.is_empty())?;
    Some(line.to_owned())
}

#[cfg(target_os = "macos")]
fn version(release: &str) -> String {
    match first_line("/usr/bin/sw_vers", &["-productVersion"]) {
        Some(version) => format!("macOS {version}"),
        None => format!("macOS (Darwin {release})"),
    }
}

#[cfg(windows)]
fn version(release: &str) -> String {
    const WINDOWS_11: u32 = 22_000;
    let build = release.split('.').nth(2).and_then(|b| b.parse().ok());
    let name = if build.unwrap_or(0) >= WINDOWS_11 {
        "Windows 11"
    } else {
        "Windows 10"
    };
    format!("{name} (build {release})")
}

#[cfg(not(any(target_os = "macos", windows)))]
fn version(release: &str) -> String {
    let text = std::fs::read_to_string("/etc/os-release").unwrap_or_default();
    let pretty = text.lines().find_map(|l| l.strip_prefix("PRETTY_NAME="));
    let pretty = pretty.map(|name| name.trim_matches(['"', '\'']).trim());
    match pretty.filter(|name| !name.is_empty()) {
        Some(name) => name.to_owned(),
        None => format!("Linux {release}"),
    }
}

fn hostname() -> String {
    #[cfg(windows)]
    let name = std::env::var("COMPUTERNAME").ok();
    #[cfg(target_os = "macos")]
    let name = first_line("/bin/hostname", &[]);
    #[cfg(not(any(target_os = "macos", windows)))]
    let name = std::fs::read_to_string("/proc/sys/kernel/hostname").ok();
    name.unwrap_or_default().trim().to_owned()
}

impl Host {
    /// Looks this computer up. Starts short system commands on macOS, so keep it off
    /// threads that must not wait.
    pub(super) fn detect() -> Option<Self> {
        let home = dirs::home_dir().filter(|dir| dir.is_absolute())?;
        let profile = crate::machine_profile::read();
        let release = profile["release"].as_str().unwrap_or_default();
        let hermes = crate::hermes_home::resolve_desktop_hermes_home();
        let mut tools: Vec<PathBuf> = hermes.map(|dir| dir.join("tools")).into_iter().collect();
        if cfg!(windows) {
            let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
            tools.extend(local.map(|dir| dir.join("hermes/tools")));
        }
        let shell = find_shell();
        let cua_driver = find_cua_driver(&tools);
        let missing = if cfg!(windows) {
            "Git Bash (not installed)"
        } else {
            "bash (not installed)"
        };
        let shown = shell.as_ref().map(|shell| shell.to_string_lossy());
        let descriptor = json!({
            "app_version": env!("CARGO_PKG_VERSION"),
            "arch": profile["arch"],
            "computer_use": cua_driver.is_some(),
            "cwd": shell_path(&home, cfg!(windows)),
            "home": home.to_string_lossy(),
            "hostname": hostname(),
            "os": std::env::consts::OS,
            "os_version": version(release),
            "shell": shown.as_deref().unwrap_or(missing),
            "shell_available": shell.is_some(),
            "temp_dir": shell_path(&std::env::temp_dir(), cfg!(windows)),
            "username": profile["username"],
        });
        Some(Self {
            descriptor,
            shell,
            home,
            cua_driver,
        })
    }

    /// The variables a command starts with, leaving `secrets` out wherever they are.
    pub(super) fn environment(&self, secrets: &[String]) -> Vec<(OsString, OsString)> {
        let driver = self.cua_driver.as_deref();
        clean(std::env::vars_os(), secrets, driver, cfg!(windows))
    }

    pub(super) fn facts(&self) -> Facts {
        let text = |key: &str| self.descriptor[key].as_str().unwrap_or_default().to_owned();
        Facts {
            os: text("os"),
            os_version: text("os_version"),
            shell: text("shell"),
            shell_available: self.shell.is_some(),
            computer_use: self.cua_driver.is_some(),
        }
    }

    #[cfg(test)]
    pub(super) fn fixture(home: &Path, shell: Option<&str>) -> Self {
        Self {
            descriptor: json!({"os": "linux", "hostname": "test", "shell_available": shell.is_some()}),
            shell: shell.map(PathBuf::from),
            home: home.to_path_buf(),
            cua_driver: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_sees_no_secret_and_finds_the_chosen_helper_first() {
        let vars = [
            ("Path", "/usr/bin"),
            ("HOME", "/home/me"),
            ("LANG", "C"),
            ("SSH_AUTH_SOCK", "/run/agent"),
            ("GH_TOKEN", "x"),
            ("aws_secret_access_key", "x"),
            ("OPENAI_API_KEY", "x"),
            ("DB_PASSWORD", "x"),
            ("HERMES_HOME", "x"),
            ("WINGS_ANYTHING", "x"),
            ("_HERMES_PASSED_ON", "x"),
            ("npm_config_registry", "x"),
            ("GW", "synthetic-gateway-key"),
            ("URL", "https://h/?t=synthetic-gateway-key"),
        ];
        let vars = vars.iter().map(|(k, v)| (k.into(), v.into()));
        let secrets = ["synthetic-gateway-key".to_owned(), "C".to_owned()];
        let driver = Path::new("/tools/cua-driver-2/cua-driver");
        let env = clean(vars, &secrets, Some(driver), true);
        let got: Vec<(String, String)> = env
            .into_iter()
            .map(|(k, v)| (k.into_string().unwrap(), v.into_string().unwrap()))
            .collect();
        let path = std::env::join_paths(["/tools/cua-driver-2", "/usr/bin"]).unwrap();
        let want = [
            ("Path", path.to_str().unwrap()),
            ("HOME", "/home/me"),
            ("LANG", "C"),
            ("SSH_AUTH_SOCK", "/run/agent"),
            ("MSYS_NO_PATHCONV", "1"),
            ("MSYS2_ARG_CONV_EXCL", "*"),
        ];
        let want = want.map(|(k, v)| (k.to_owned(), v.to_owned()));
        assert_eq!(got, want);
    }

    #[test]
    fn paths_and_versions_read_as_the_shell_and_people_do() {
        let git = |path: &str| shell_path(Path::new(path), true);
        assert_eq!(git("C:\\Users\\me"), "/c/Users/me");
        assert_eq!(git("D:\\"), "/d");
        assert_eq!(shell_path(Path::new("/home/me"), false), "/home/me");
        assert_eq!(by_version("git-2.9.1", "git-2.56"), Ordering::Less);
    }

    #[test]
    fn the_newest_helper_is_found_and_none_is_reported_as_none() {
        let dir = super::super::tests::Scratch::new();
        for version in ["cua-driver-0.9", "cua-driver-0.10"] {
            std::fs::create_dir_all(dir.0.join(version)).unwrap();
            std::fs::write(dir.0.join(version).join("cua-driver"), "").unwrap();
        }
        let found = find_cua_driver(std::slice::from_ref(&dir.0)).unwrap();
        assert!(found.ends_with("cua-driver-0.10/cua-driver"));
        assert!(!Host::fixture(&dir.0, None).facts().computer_use);
    }
}
