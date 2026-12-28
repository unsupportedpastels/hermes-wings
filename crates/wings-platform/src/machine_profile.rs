//! What the first-run guide and the language default read about this computer
//! (`electron/machine-profile.ts`): account age, architecture, language, OS and user name.

use serde_json::{Value, json};

/// Node's names for this build's OS and architecture, as the page expects them.
fn platform() -> &'static str {
    match std::env::consts::OS {
        "macos" => "darwin",
        "windows" => "win32",
        other => other,
    }
}

fn arch() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        "x86" => "ia32",
        other => other,
    }
}

/// `de_DE.UTF-8@euro` as `de-DE`; `C` and `POSIX` name no language.
fn language_tag(raw: &str) -> Option<String> {
    let tag = raw.split(['.', '@']).next()?.trim().replace('_', "-");
    let real = !tag.is_empty() && tag != "C" && tag != "POSIX";
    (real && tag.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')).then_some(tag)
}

#[cfg(any(target_os = "macos", windows))]
fn first_line(program: &str, args: &[&str]) -> Option<String> {
    let mut cmd = std::process::Command::new(program);
    cmd.args(args)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let out = cmd.output().ok().filter(|out| out.status.success())?;
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text.lines().map(str::trim).find(|line| !line.is_empty())?;
    Some(line.to_owned())
}

fn locale() -> String {
    let env = || {
        ["LC_ALL", "LC_MESSAGES", "LANG"]
            .iter()
            .filter_map(|name| std::env::var(name).ok())
            .find_map(|raw| language_tag(&raw))
    };
    #[cfg(target_os = "macos")]
    let native = first_line("/usr/bin/defaults", &["read", "-g", "AppleLocale"]);
    #[cfg(windows)]
    let native = first_line(
        "powershell",
        &["-NoProfile", "-Command", "(Get-Culture).Name"],
    );
    #[cfg(not(any(target_os = "macos", windows)))]
    let native: Option<String> = None;
    native
        .and_then(|raw| language_tag(&raw))
        .or_else(env)
        .unwrap_or_default()
}

fn release() -> String {
    #[cfg(target_os = "linux")]
    let found = std::fs::read_to_string("/proc/sys/kernel/osrelease").ok();
    #[cfg(target_os = "macos")]
    let found = first_line("/usr/bin/uname", &["-r"]);
    #[cfg(windows)]
    let found = first_line("cmd", &["/d", "/c", "ver"]).and_then(|line| {
        let version = line.rsplit_once("Version ")?.1;
        Some(version.trim_end_matches(']').to_owned())
    });
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    let found: Option<String> = None;
    found.unwrap_or_default().trim().to_owned()
}

/// Days since the home folder was created, or `None` where the filesystem does not say.
fn age_days() -> Option<u64> {
    let created = std::fs::metadata(dirs::home_dir()?).ok()?.created().ok()?;
    Some(created.elapsed().map_or(0, |age| age.as_secs() / 86_400))
}

/// The page's `MachineProfile`. Reads this computer only; may start a short system command.
pub fn read() -> Value {
    let username = std::env::var("USER").or_else(|_| std::env::var("USERNAME"));
    json!({
        "ageDays": age_days(),
        "arch": arch(),
        "locale": locale(),
        "platform": platform(),
        "release": release(),
        "username": username.unwrap_or_default(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn language_names_become_tags_and_the_c_locale_names_none() {
        assert_eq!(language_tag("de_DE.UTF-8@euro").as_deref(), Some("de-DE"));
        assert_eq!(language_tag("fr").as_deref(), Some("fr"));
        for none in ["C.UTF-8", "POSIX", "", "x y"] {
            assert_eq!(language_tag(none), None, "{none:?}");
        }
    }

    #[test]
    fn profile_has_the_fields_and_names_the_page_expects() {
        let profile = read();
        assert!(["darwin", "win32", "linux"].contains(&profile["platform"].as_str().unwrap()));
        assert!(!profile["release"].as_str().unwrap().is_empty());
        assert!(profile["ageDays"].is_u64() || profile["ageDays"].is_null());
    }
}
