//! Each agent's "Execution on this computer" setting, keyed like Hermes Desktop's
//! `userDeviceAgentKey`: the JSON pair `[machine, profile]`. An agent with no
//! saved setting is `Unset` (not asked yet; fail closed until consented). Both
//! `on` and `off` are stored explicitly; legacy `ask` / `always` and unknown
//! values are dropped on load so they read as `Unset` (matching Hermes Desktop
//! `28e866ada7`). One small JSON file; a missing or malformed file reads as fresh.
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
};

/// Maximum accepted size for `user-device.json` (64 KiB, matching credential policy files).
const MAX_PREFS_BYTES: u64 = 64 * 1024;

/// Effective per-agent "This computer" setting (mirrors Hermes Desktop `UserDeviceSetting`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum UserDeviceMode {
    /// No saved answer yet; fail closed until the user explicitly consents.
    #[default]
    Unset,
    /// Explicitly allowed by the user.
    On,
    /// Explicitly denied by the user.
    Off,
}

#[cfg_attr(not(test), derive(Default))]
pub(crate) struct Prefs {
    path: Option<PathBuf>,
    /// This install's stable id, minted when it is first needed.
    device_id: String,
    agents: BTreeMap<String, String>,
    /// Tests only: keep settings in memory when there is no file.
    memory: bool,
}

#[cfg(test)]
impl Default for Prefs {
    fn default() -> Self {
        Self {
            path: None,
            device_id: String::new(),
            agents: BTreeMap::new(),
            memory: true,
        }
    }
}

pub(super) fn key(machine: &str, profile: &str) -> String {
    let profile = if profile.is_empty() {
        "default"
    } else {
        profile
    };
    json!([machine, profile]).to_string()
}

fn config_path(denied: bool) -> Option<PathBuf> {
    if denied {
        return None;
    }
    crate::app_log::config_dir().map(|p| p.join("user-device.json"))
}

/// Where the settings live, unless nothing may be saved.
pub(super) fn default_path() -> Option<PathBuf> {
    #[cfg(test)]
    {
        std::env::var_os("WINGS_TEST_USER_DEVICE").map(Into::into)
    }
    #[cfg(not(test))]
    {
        config_path(crate::real_web_view_denied())
    }
}

fn is_device_id(id: &str) -> bool {
    let plain = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-';
    (8..=64).contains(&id.len()) && id.bytes().all(plain)
}

fn parent_is_symlink_or_non_dir(path: &Path) -> bool {
    let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) else {
        return false;
    };
    let normalized = parent.components().as_path();
    fs::symlink_metadata(normalized).is_ok_and(|m| !m.file_type().is_dir())
}

fn read_regular_bytes(path: &Path) -> Option<Vec<u8>> {
    if crate::app_log::is_invalid_file_tail(path) || parent_is_symlink_or_non_dir(path) {
        return None;
    }
    let before = fs::symlink_metadata(path).ok()?;
    if !before.file_type().is_file() || before.len() > MAX_PREFS_BYTES {
        return None;
    }
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(crate::app_log::OPEN_NOFOLLOW_NONBLOCK);
    }
    let file = opts.open(path).ok()?;
    let opened = file.metadata().ok()?;
    if !opened.file_type().is_file() || opened.len() > MAX_PREFS_BYTES {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if opened.dev() != before.dev() || opened.ino() != before.ino() {
            return None;
        }
    }
    let cap = usize::try_from(opened.len()).unwrap_or(0);
    let mut buf = Vec::with_capacity(cap);
    file.take(MAX_PREFS_BYTES + 1).read_to_end(&mut buf).ok()?;
    (buf.len() as u64 <= MAX_PREFS_BYTES).then_some(buf)
}

fn rename_verified_parent(tmp: &Path, path: &Path, parent: Option<&Path>) -> std::io::Result<()> {
    let res = (|| {
        if let Some(parent) = parent {
            crate::app_log::verify_real_parent(parent)?;
        }
        fs::rename(tmp, path)
    })();
    if res.is_err() {
        let _ = fs::remove_file(tmp);
    }
    res
}

fn write_atomic_0600(path: &Path, data: &[u8]) -> Result<(), ()> {
    if data.len() as u64 > MAX_PREFS_BYTES || crate::app_log::is_invalid_file_tail(path) {
        return Err(());
    }
    if parent_is_symlink_or_non_dir(path) {
        return Err(());
    }
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty());
    if let Some(parent) = parent {
        crate::app_log::ensure_dir(parent).map_err(|_| ())?;
        crate::app_log::verify_real_parent(parent).map_err(|_| ())?;
    }
    let mut tmp = path.as_os_str().to_os_string();
    tmp.push(format!(".{}.tmp", uuid::Uuid::new_v4().simple()));
    let tmp = PathBuf::from(tmp);
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600)
            .custom_flags(crate::app_log::OPEN_NOFOLLOW_NONBLOCK);
    }
    let mut file = opts.open(&tmp).map_err(|_| ())?;
    let written = (|| -> std::io::Result<()> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
        }
        file.write_all(data)?;
        file.sync_all()
    })();
    drop(file);
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
        return Err(());
    }
    rename_verified_parent(&tmp, path, parent).map_err(|_| ())
}

impl Prefs {
    pub(crate) fn at(path: Option<PathBuf>) -> Self {
        let raw: Value = path
            .as_deref()
            .and_then(read_regular_bytes)
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or(Value::Null);
        let agents = raw["agents"]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(k, v)| {
                let pair: Option<Vec<String>> = serde_json::from_str(k).ok();
                let valid_key =
                    pair.is_some_and(|p| p.len() == 2 && p.iter().all(|s| !s.is_empty()));
                if !valid_key {
                    return None;
                }
                // Only explicit "on" and "off" are saved answers (Hermes Desktop
                // `savedUserDeviceMode`). Legacy "ask" / "always" and unknown
                // values are dropped so the agent reads as `Unset`.
                let mode = match v.as_str() {
                    Some("on") => "on",
                    Some("off") => "off",
                    _ => return None,
                };
                Some((k.clone(), mode.to_string()))
            })
            .collect();
        let device_id = raw["deviceId"].as_str().filter(|id| is_device_id(id));
        Self {
            path,
            device_id: device_id.unwrap_or_default().to_owned(),
            agents,
            ..Default::default()
        }
    }
    /// This install's id, or `None` where it cannot be saved.
    pub(crate) fn device_id(&mut self) -> Option<String> {
        if self.device_id.is_empty() {
            self.device_id = uuid::Uuid::new_v4().to_string();
            if self.save(&self.agents).is_err() {
                self.device_id.clear();
            }
        }
        Some(self.device_id.clone()).filter(|id| !id.is_empty())
    }
    /// The setting that judges a request. One that does not name its agent is judged by the
    /// strictest setting on that machine, and no saved Allow is known to be its own.
    pub(crate) fn mode_for(&self, machine: &str, profile: Option<&str>) -> UserDeviceMode {
        match profile {
            Some(profile) => self.mode(machine, profile),
            None if self.off_profiles(machine).is_empty() => UserDeviceMode::Unset,
            None => UserDeviceMode::Off,
        }
    }
    /// Every saved answer, by machine and agent.
    pub(crate) fn answers(&self) -> BTreeMap<(String, String), UserDeviceMode> {
        let pairs = self.agents.keys();
        let pairs = pairs.filter_map(|key| serde_json::from_str::<(String, String)>(key).ok());
        let mode = |(machine, profile): (String, String)| {
            let mode = self.mode(&machine, &profile);
            ((machine, profile), mode)
        };
        pairs.map(mode).collect()
    }
    /// Forgets one agent's answer, as [`Self::forget`] does a machine's.
    pub(crate) fn forget_agent(&mut self, machine: &str, profile: &str) {
        if self.agents.remove(&key(machine, profile)).is_some() {
            let _ = self.save(&self.agents);
        }
    }
    /// Turns an agent off for as long as the app runs, when saving that failed.
    pub(crate) fn off_until_restart(&mut self, machine: &str, profile: &str) {
        self.agents.insert(key(machine, profile), "off".into());
    }
    pub(crate) fn has_answers(&self) -> bool {
        !self.agents.is_empty()
    }
    /// Forgets the answers for `machine`, or all of them. They stop counting now even when that
    /// cannot be saved.
    pub(crate) fn forget(&mut self, machine: Option<&str>) {
        let before = self.agents.len();
        self.agents.retain(|key, _| {
            let pair = serde_json::from_str::<(String, String)>(key).ok();
            machine.is_some() && pair.is_some_and(|(m, _)| Some(m.as_str()) != machine)
        });
        if self.agents.len() != before {
            let _ = self.save(&self.agents);
        }
    }
    fn save(&self, agents: &BTreeMap<String, String>) -> Result<(), ()> {
        match &self.path {
            Some(path) => {
                let all = json!({"agents": agents, "deviceId": self.device_id});
                let body = serde_json::to_vec_pretty(&all).map_err(|_| ())?;
                write_atomic_0600(path, &body)
            }
            // Nowhere to save: an answer would silently be gone at the next start.
            None if !self.memory => Err(()),
            None => Ok(()),
        }
    }
    pub(crate) fn mode(&self, machine: &str, profile: &str) -> UserDeviceMode {
        match self.agents.get(&key(machine, profile)).map(String::as_str) {
            Some("on") => UserDeviceMode::On,
            Some("off") => UserDeviceMode::Off,
            _ => UserDeviceMode::Unset,
        }
    }
    /// Saved first: a failed save changes nothing (Hermes Desktop `ipc.ts` `save`).
    /// Both `on` and `off` are persisted explicitly because the default is `Unset`.
    pub(crate) fn set(&mut self, machine: &str, profile: &str, on: bool) -> Result<(), ()> {
        let mut next = self.agents.clone();
        next.insert(key(machine, profile), if on { "on" } else { "off" }.into());
        self.save(&next)?;
        self.agents = next;
        Ok(())
    }
    /// Agents on `machine` whose setting is explicitly Off, sorted (the declaration's `off_profiles`).
    pub(crate) fn off_profiles(&self, machine: &str) -> Vec<String> {
        let mut profiles: Vec<String> = self
            .agents
            .iter()
            .filter(|(_, v)| v.as_str() == "off")
            .filter_map(|(k, _)| serde_json::from_str::<(String, String)>(k).ok())
            .filter(|(m, _)| m == machine)
            .map(|(_, p)| p)
            .collect();
        profiles.sort();
        profiles
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_file_path_fails_closed_and_saves_are_atomic() {
        // Outside tests there is no in-memory fallback: neither On nor Off may
        // be reported saved when it would silently revert to Unset at restart.
        let mut prefs = Prefs {
            memory: false,
            ..Default::default()
        };
        assert_eq!(
            prefs.mode("wss://server.example", "work"),
            UserDeviceMode::Unset
        );
        assert_ne!(
            prefs.mode("wss://server.example", "work"),
            UserDeviceMode::On
        );
        assert!(prefs.set("wss://server.example", "work", false).is_err());
        assert_eq!(
            prefs.mode("wss://server.example", "work"),
            UserDeviceMode::Unset
        );
        assert!(prefs.set("wss://server.example", "work", true).is_err());
        assert_eq!(
            prefs.mode("wss://server.example", "work"),
            UserDeviceMode::Unset
        );
        assert_ne!(
            prefs.mode("wss://server.example", "work"),
            UserDeviceMode::On
        );
        let dir = std::env::temp_dir().join(format!("wings-prefs-atomic-{}", uuid::Uuid::new_v4()));
        let _ = std::fs::remove_dir_all(&dir);
        let file = dir.join("user-device.json");
        let mut prefs = Prefs::at(Some(file.clone()));
        prefs.set("wss://server.example", "work", false).unwrap();
        let names: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, vec![std::ffi::OsString::from("user-device.json")]);
        // The renamed file holds the full saved setting, never a torn write.
        let saved: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!(
            saved,
            json!({"agents": {(key("wss://server.example", "work")): "off"}, "deviceId": ""})
        );
        assert_eq!(
            Prefs::at(Some(file.clone())).mode("wss://server.example", "work"),
            UserDeviceMode::Off
        );
        // A failed save (the path is a directory) changes nothing.
        let mut blocked = Prefs::at(Some(dir.clone()));
        assert!(blocked.set("wss://server.example", "play", false).is_err());
        assert_eq!(
            blocked.mode("wss://server.example", "play"),
            UserDeviceMode::Unset
        );
        assert!(blocked.set("wss://server.example", "play", true).is_err());
        assert_eq!(
            blocked.mode("wss://server.example", "play"),
            UserDeviceMode::Unset
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn default_is_unset_and_persists_both_on_and_off() {
        let dir = std::env::temp_dir().join(format!("wings-prefs-modes-{}", uuid::Uuid::new_v4()));
        let file = dir.join("user-device.json");
        let machine = "wss://server.example";

        let mut prefs = Prefs::at(Some(file.clone()));
        assert_eq!(prefs.mode(machine, "work"), UserDeviceMode::Unset);
        assert_ne!(prefs.mode(machine, "work"), UserDeviceMode::On);
        assert!(prefs.off_profiles(machine).is_empty());

        prefs.set(machine, "work", true).unwrap();
        prefs.set(machine, "play", false).unwrap();
        prefs.set(machine, "alpha", false).unwrap();
        // Toggling Off -> On keeps an explicit "on" entry instead of dropping it.
        prefs.set(machine, "play", true).unwrap();
        // Empty profile normalizes to "default" and is also persisted explicitly.
        prefs.set(machine, "", true).unwrap();

        let saved: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!(
            json!({"agents": saved["agents"]}),
            json!({
                "agents": {
                    (key(machine, "alpha")): "off",
                    (key(machine, "default")): "on",
                    (key(machine, "play")): "on",
                    (key(machine, "work")): "on",
                }
            })
        );

        let reread = Prefs::at(Some(file.clone()));
        assert_eq!(reread.mode(machine, "work"), UserDeviceMode::On);
        assert_eq!(reread.mode(machine, "work"), UserDeviceMode::On);
        assert_eq!(reread.mode(machine, "play"), UserDeviceMode::On);
        assert_eq!(reread.mode(machine, ""), UserDeviceMode::On);
        assert_eq!(reread.mode(machine, "alpha"), UserDeviceMode::Off);
        assert_ne!(reread.mode(machine, "alpha"), UserDeviceMode::On);
        assert_eq!(reread.mode(machine, "fresh"), UserDeviceMode::Unset);
        assert_ne!(reread.mode(machine, "fresh"), UserDeviceMode::On);
        // Only explicitly Off agents appear in off_profiles (never On or Unset).
        assert_eq!(reread.off_profiles(machine), vec!["alpha".to_string()]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_ask_always_and_invalid_entries_load_as_unset() {
        let dir = std::env::temp_dir().join(format!("wings-prefs-legacy-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("user-device.json");
        let machine = "wss://server.example";

        let raw = json!({
            "mode": "on",
            "agents": {
                (key(machine, "asker")): "ask",
                (key(machine, "always")): "always",
                (key(machine, "allowed")): "on",
                (key(machine, "denied")): "off",
                (key(machine, "unknown")): "maybe",
                (key(machine, "upper")): "ON",
                (key(machine, "num")): 1,
                (key(machine, "nil")): Value::Null,
                "not-a-pair": "on",
                "[\"\",\"empty-machine\"]": "on",
                "[\"wss://server.example\",\"\"]": "on",
            }
        });
        std::fs::write(&file, serde_json::to_vec(&raw).unwrap()).unwrap();

        let mut prefs = Prefs::at(Some(file.clone()));
        assert_eq!(prefs.mode(machine, "asker"), UserDeviceMode::Unset);
        assert_ne!(prefs.mode(machine, "asker"), UserDeviceMode::On);
        assert_eq!(prefs.mode(machine, "always"), UserDeviceMode::Unset);
        assert_ne!(prefs.mode(machine, "always"), UserDeviceMode::On);
        assert_eq!(prefs.mode(machine, "allowed"), UserDeviceMode::On);
        assert_eq!(prefs.mode(machine, "allowed"), UserDeviceMode::On);
        assert_eq!(prefs.mode(machine, "denied"), UserDeviceMode::Off);
        assert_ne!(prefs.mode(machine, "denied"), UserDeviceMode::On);
        for dropped in ["unknown", "upper", "num", "nil", "missing"] {
            assert_eq!(
                prefs.mode(machine, dropped),
                UserDeviceMode::Unset,
                "{dropped}"
            );
            assert_ne!(prefs.mode(machine, dropped), UserDeviceMode::On);
        }
        assert_eq!(prefs.off_profiles(machine), vec!["denied".to_string()]);

        // Saving after load strips legacy and invalid entries rather than rewriting them.
        prefs.set(machine, "fresh", true).unwrap();
        let saved: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!(
            json!({"agents": saved["agents"]}),
            json!({
                "agents": {
                    (key(machine, "allowed")): "on",
                    (key(machine, "denied")): "off",
                    (key(machine, "fresh")): "on",
                }
            })
        );

        // Legacy machine-wide `mode: "off"` is also ignored (per-agent default is Unset).
        std::fs::write(
            &file,
            serde_json::to_vec(&json!({"deviceId": "device-aaaa-1111", "mode": "off"})).unwrap(),
        )
        .unwrap();
        assert_eq!(
            Prefs::at(Some(file.clone())).mode(machine, "work"),
            UserDeviceMode::Unset
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn save_is_owner_only_and_ignores_planted_symlinks() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("wings-prefs-sec-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let victim = dir.join("victim.txt");
        std::fs::write(&victim, "keep").unwrap();
        std::fs::set_permissions(&victim, std::fs::Permissions::from_mode(0o644)).unwrap();

        let file = dir.join("user-device.json");
        let fixed_tmp = dir.join("user-device.json.tmp");
        std::os::unix::fs::symlink(&victim, &fixed_tmp).unwrap();
        std::os::unix::fs::symlink(&victim, &file).unwrap();

        let mut prefs = Prefs::at(Some(file.clone()));
        prefs.set("wss://server.example", "work", false).unwrap();

        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep");
        assert_eq!(
            std::fs::symlink_metadata(&victim)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o644
        );
        let meta = std::fs::symlink_metadata(&file).unwrap();
        assert!(meta.file_type().is_file());
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_and_save_enforce_size_cap_and_denied_guard() {
        assert!(config_path(true).is_none());
        let dir = std::env::temp_dir().join(format!("wings-prefs-cap-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("user-device.json");
        let machine = "wss://server.example";
        let payload =
            serde_json::to_vec(&json!({"agents": {(key(machine, "work")): "on"}})).unwrap();
        let mut exact = payload.clone();
        exact.resize(MAX_PREFS_BYTES as usize, b' ');
        fs::write(&file, &exact).unwrap();
        assert_eq!(
            Prefs::at(Some(file.clone())).mode(machine, "work"),
            UserDeviceMode::On
        );

        let mut over = payload;
        over.resize(MAX_PREFS_BYTES as usize + 1, b' ');
        fs::write(&file, &over).unwrap();
        assert_eq!(
            Prefs::at(Some(file.clone())).mode(machine, "work"),
            UserDeviceMode::Unset
        );
        assert_eq!(
            Prefs::at(Some(dir.clone())).mode(machine, "work"),
            UserDeviceMode::Unset
        );

        let big_profile = "p".repeat(MAX_PREFS_BYTES as usize);
        let mut prefs = Prefs::at(Some(file.clone()));
        assert!(prefs.set(machine, &big_profile, true).is_err());
        assert_eq!(prefs.mode(machine, &big_profile), UserDeviceMode::Unset);
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn read_and_save_reject_symlinks_symlinked_parents_and_fifos() {
        use std::os::unix::fs::symlink;
        let root = std::env::temp_dir().join(format!("wings-prefs-sym-{}", uuid::Uuid::new_v4()));
        let real = root.join("real");
        let outside = root.join("outside");
        fs::create_dir_all(&real).unwrap();
        fs::create_dir_all(&outside).unwrap();
        let machine = "wss://server.example";
        let allow_json =
            serde_json::to_vec(&json!({"agents": {(key(machine, "work")): "on"}})).unwrap();
        let secret = outside.join("allow.json");
        fs::write(&secret, &allow_json).unwrap();

        let link = real.join("user-device.json");
        symlink(&secret, &link).unwrap();
        assert_eq!(
            Prefs::at(Some(link)).mode(machine, "work"),
            UserDeviceMode::Unset
        );

        let dangling = real.join("dangling.json");
        symlink(outside.join("missing.json"), &dangling).unwrap();
        assert_eq!(
            Prefs::at(Some(dangling)).mode(machine, "work"),
            UserDeviceMode::Unset
        );

        let link_dir = root.join("link-dir");
        symlink(&outside, &link_dir).unwrap();
        let via_link = link_dir.join("allow.json");
        assert_eq!(
            Prefs::at(Some(via_link.clone())).mode(machine, "work"),
            UserDeviceMode::Unset
        );
        let mut prefs = Prefs::at(Some(via_link));
        assert!(prefs.set(machine, "work", false).is_err());
        assert_eq!(fs::read(&secret).unwrap(), allow_json);

        let fifo = real.join("user-device.fifo");
        if std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .is_ok_and(|s| s.success())
        {
            assert_eq!(
                Prefs::at(Some(fifo)).mode(machine, "work"),
                UserDeviceMode::Unset
            );
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn write_and_read_reject_invalid_tails_and_recheck_parent_before_rename() {
        let root = std::env::temp_dir().join(format!("wings-prefs-tail-{}", uuid::Uuid::new_v4()));
        let outside = root.join("outside");
        fs::create_dir_all(&outside).unwrap();
        let body = b"{}";
        let missing = root.join("missing");
        for sfx in ["/", "\\", "/.", "\\."] {
            let p = PathBuf::from(format!("{}{sfx}", missing.join("sub").display()));
            assert!(write_atomic_0600(&p, body).is_err(), "{sfx:?}");
            assert!(read_regular_bytes(&p).is_none(), "{sfx:?}");
        }
        assert!(
            !missing.exists(),
            "invalid tail must not create missing parent directory"
        );
        for bad in ["", ".", "..", "/", "a\0b"] {
            assert!(write_atomic_0600(Path::new(bad), body).is_err(), "{bad:?}");
            assert!(read_regular_bytes(Path::new(bad)).is_none(), "{bad:?}");
        }

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let link_dir = root.join("link-dir");
            symlink(&outside, &link_dir).unwrap();
            for sfx in ["/", "/."] {
                let p = PathBuf::from(format!("{}{sfx}", link_dir.display()));
                assert!(write_atomic_0600(&p, body).is_err(), "link {sfx:?}");
            }
            assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);

            for sfx in ["", "/", "/."] {
                let parent_alias = PathBuf::from(format!("{}{sfx}", link_dir.display()));
                let staged = root.join("staged.tmp");
                fs::write(&staged, body).unwrap();
                let dst = link_dir.join("user-device.json");
                assert!(rename_verified_parent(&staged, &dst, Some(&parent_alias)).is_err());
                assert!(!staged.exists(), "staged temp must be removed on failure");
                assert!(!outside.join("user-device.json").exists());
            }
        }
        let _ = fs::remove_dir_all(&root);
    }
}
