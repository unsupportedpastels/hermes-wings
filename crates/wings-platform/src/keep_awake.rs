//! Keep computer awake (Hermes Desktop `power-save.ts` + `keep-awake-controller.ts`).
//!
//! One power blocker for the whole app, a persisted mode (`keep-awake.json`, `{ mode, offered }`),
//! and the merged "any turn in flight" picture across workspaces. Modes: `off` never holds the
//! blocker, `while-working` holds it only while a turn runs, `always` holds it around the clock.
//! Hermes Desktop's default is `while-working`.
//!
//! The platform effect sits behind [`PowerBlocker`]. Tests always get `RecordingBlocker`; the
//! real backends panic under `cfg(test)` so no test can take a real power assertion.
//!
//! When a timed sleep interrupts a turn while the mode is `off`, the next wake offers
//! `while-working` once per computer. That needs the OS idle clock ([`crate::idle`]), so Linux,
//! which shares none, never offers.
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::PathBuf;
#[cfg(test)]
use std::sync::{Arc, Mutex};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Off,
    WhileWorking,
    Always,
}

/// Hermes Desktop `DEFAULT_KEEP_AWAKE_MODE`.
pub const DEFAULT_MODE: Mode = Mode::WhileWorking;

impl Mode {
    pub const ALL: [Mode; 3] = [Mode::Off, Mode::WhileWorking, Mode::Always];

    pub fn id(self) -> &'static str {
        match self {
            Mode::Off => "off",
            Mode::WhileWorking => "while-working",
            Mode::Always => "always",
        }
    }

    /// Hermes Desktop `parseKeepAwakeMode`: the pre-mode boolean meant `always` / `off`.
    pub fn parse(v: &Value) -> Option<Mode> {
        match v {
            Value::Bool(true) => Some(Mode::Always),
            Value::Bool(false) => Some(Mode::Off),
            Value::String(s) => Mode::ALL.into_iter().find(|m| m.id() == s),
            _ => None,
        }
    }

    /// Hermes Desktop `readKeepAwakeMode`: `{ mode }`, or the legacy `{ on }`.
    pub fn read(persisted: &Value) -> Mode {
        Mode::parse(&persisted["mode"])
            .or_else(|| Mode::parse(&persisted["on"]))
            .unwrap_or(DEFAULT_MODE)
    }
}

/// Hermes Desktop `IDLE_SLEEP_MIN_SECONDS`: Windows' shortest sleep timeout is one minute, and
/// the idle reading can land just under it.
const IDLE_SLEEP_MIN_SECONDS: f64 = 55.0;

/// Hermes Desktop `keepAwakeWanted`.
pub fn wanted(mode: Mode, working: bool) -> bool {
    mode == Mode::Always || (mode == Mode::WhileWorking && working)
}

/// The platform power-save blocker (`prevent-app-suspension`).
pub trait PowerBlocker {
    /// Take the assertion. Returns whether it is now held.
    fn start(&mut self) -> bool;
    /// Release the assertion.
    fn stop(&mut self);
}

/// Inert blocker for tests: records every call, touches nothing.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct RecordingBlocker {
    pub(crate) events: Arc<Mutex<Vec<&'static str>>>,
}

#[cfg(test)]
impl PowerBlocker for RecordingBlocker {
    fn start(&mut self) -> bool {
        self.events.lock().unwrap().push("start");
        true
    }
    fn stop(&mut self) {
        self.events.lock().unwrap().push("stop");
    }
}

/// Maximum accepted byte length for `keep-awake.json`.
const MAX_STATE_BYTES: u64 = 16 * 1024;

fn read_saved_state(path: &std::path::Path) -> (Mode, bool) {
    let saved = crate::app_log::read_regular_limited(path, MAX_STATE_BYTES)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .unwrap_or(Value::Null);
    (Mode::read(&saved), saved["offered"] == true)
}

/// Whether this platform has a real blocker. Linux needs `systemd-inhibit`; without it the
/// Settings control is hidden rather than left without an effect.
pub fn available() -> bool {
    #[cfg(test)]
    {
        true
    }
    #[cfg(not(test))]
    {
        #[cfg(target_os = "linux")]
        let installed = linux::available;
        #[cfg(not(target_os = "linux"))]
        let installed = || cfg!(any(target_os = "macos", windows));
        !crate::real_web_view_denied() && installed()
    }
}

/// Construct the real platform power-save blocker when supported on this target.
pub fn platform_blocker() -> Option<Box<dyn PowerBlocker>> {
    #[cfg(not(test))]
    if crate::real_web_view_denied() {
        return None;
    }
    #[cfg(target_os = "linux")]
    {
        Some(Box::new(linux::Inhibitor::default()))
    }
    #[cfg(target_os = "macos")]
    {
        Some(Box::new(macos::Assertion::default()))
    }
    #[cfg(windows)]
    {
        Some(Box::new(windows::ExecutionState::default()))
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        None
    }
}

pub struct KeepAwake {
    mode: Mode,
    offered: bool,
    blocker: Option<Box<dyn PowerBlocker>>,
    held: bool,
    working: HashMap<u64, bool>,
    path: Option<PathBuf>,
    #[cfg(test)]
    pub(crate) events: Arc<Mutex<Vec<&'static str>>>,
}

impl KeepAwake {
    /// Load persisted state without applying the blocker yet.
    pub fn load() -> Self {
        #[cfg(test)]
        {
            let rec = RecordingBlocker::default();
            let events = rec.events.clone();
            Self {
                mode: DEFAULT_MODE,
                offered: false,
                blocker: Some(Box::new(rec)),
                held: false,
                working: HashMap::new(),
                path: None,
                events,
            }
        }
        #[cfg(not(test))]
        {
            if crate::real_web_view_denied() {
                return Self::with_blocker(DEFAULT_MODE, false, None, None);
            }
            let path = crate::app_log::config_dir().map(|p| p.join("keep-awake.json"));
            let (mode, offered) = path
                .as_deref()
                .map_or((DEFAULT_MODE, false), read_saved_state);
            Self {
                mode,
                offered,
                blocker: if available() {
                    platform_blocker()
                } else {
                    None
                },
                held: false,
                working: HashMap::new(),
                path,
            }
        }
    }

    /// Construct a controller with an explicit blocker and optional persistence path.
    pub fn with_blocker(
        mode: Mode,
        offered: bool,
        blocker: Option<Box<dyn PowerBlocker>>,
        path: Option<PathBuf>,
    ) -> Self {
        Self {
            mode,
            offered,
            blocker,
            held: false,
            working: HashMap::new(),
            path,
            #[cfg(test)]
            events: Arc::default(),
        }
    }

    /// Load persisted state and immediately reconcile the blocker (Hermes Desktop `restore()`).
    pub fn restore() -> Self {
        let mut k = Self::load();
        k.apply();
        k
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    pub fn held(&self) -> bool {
        self.held
    }

    fn working(&self) -> bool {
        self.working.values().any(|w| *w)
    }

    /// Hermes Desktop `apply()`: reconcile the blocker with the mode and the live turn picture.
    pub fn apply(&mut self) {
        let want = wanted(self.mode, self.working());
        let Some(blocker) = self.blocker.as_mut() else {
            return;
        };
        if want && !self.held {
            self.held = blocker.start();
        } else if !want && self.held {
            self.held = false;
            blocker.stop();
        }
    }

    /// Hermes Desktop `setMode()`: apply, then persist.
    pub fn set_mode(&mut self, mode: Mode) {
        self.mode = mode;
        self.apply();
        self.persist();
    }

    fn persist(&self) {
        if let Some(p) = &self.path {
            let text = serde_json::to_string_pretty(&json!({
                "mode": self.mode.id(),
                "offered": self.offered,
            }))
            .unwrap_or_default();
            let _ = crate::app_log::atomic_write_0600(p, text.as_bytes());
        }
    }

    /// Whether a sleep now could lead to the one-time offer.
    pub fn watches_sleep(&self) -> bool {
        self.mode == Mode::Off && !self.offered && self.working()
    }

    /// Hermes Desktop `noteSuspend` + `noteResume`: a sleep that started after `idle_seconds`
    /// without input was a timed one, the kind keep-awake prevents. Closing the lid is not.
    pub fn should_offer_after_sleep(&self, idle_seconds: Option<f64>) -> bool {
        self.watches_sleep() && idle_seconds.is_some_and(|s| s >= IDLE_SLEEP_MIN_SECONDS)
    }

    /// The offer is on screen: never make it again on this computer.
    pub fn mark_offered(&mut self) {
        self.offered = true;
        self.persist();
    }

    /// One workspace's active-work report (`hermes:active-work`), merged across windows.
    pub fn report(&mut self, source: u64, working: bool) {
        if working {
            self.working.insert(source, true);
        } else {
            self.working.remove(&source);
        }
        self.apply();
    }
}

impl Drop for KeepAwake {
    fn drop(&mut self) {
        if self.held {
            self.held = false;
            if let Some(b) = self.blocker.as_mut() {
                b.stop();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn events(k: &KeepAwake) -> Vec<&'static str> {
        k.events.lock().unwrap().clone()
    }

    #[test]
    fn modes_parse_like_desktop() {
        assert_eq!(Mode::parse(&json!(true)), Some(Mode::Always));
        assert_eq!(Mode::parse(&json!(false)), Some(Mode::Off));
        assert_eq!(
            Mode::parse(&json!("while-working")),
            Some(Mode::WhileWorking)
        );
        assert_eq!(Mode::parse(&json!("nope")), None);
        assert_eq!(Mode::read(&Value::Null), Mode::WhileWorking);
        assert_eq!(Mode::read(&json!({"on": true})), Mode::Always);
        assert_eq!(Mode::read(&json!({"mode": "off", "on": true})), Mode::Off);
    }

    /// While working: the assertion is taken while any turn runs and released after;
    /// Always holds it with no turn; Off never takes it.
    #[test]
    fn blocker_follows_mode_and_merged_turn_state() {
        let mut k = KeepAwake::restore();
        assert_eq!(k.mode(), Mode::WhileWorking);
        assert!(events(&k).is_empty(), "idle while-working must not hold");

        k.report(1, true);
        assert!(k.held());
        assert_eq!(events(&k), ["start"]);
        k.report(2, true);
        k.report(1, false);
        assert!(k.held(), "another workspace is still working");
        assert_eq!(events(&k), ["start"]);
        k.report(2, false);
        assert!(!k.held());
        assert_eq!(events(&k), ["start", "stop"]);

        k.set_mode(Mode::Always);
        assert!(k.held(), "always holds with no turn in flight");
        assert_eq!(events(&k), ["start", "stop", "start"]);
        k.report(1, true);
        k.report(1, false);
        assert!(k.held());
        assert_eq!(events(&k), ["start", "stop", "start"]);

        k.set_mode(Mode::Off);
        assert!(!k.held());
        k.report(1, true);
        assert!(!k.held(), "off never holds");
        assert_eq!(events(&k), ["start", "stop", "start", "stop"]);
    }

    #[cfg(unix)]
    #[test]
    fn set_mode_writes_owner_only_without_following_symlink() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("wings-ka-sec-{}", uuid::Uuid::new_v4()));
        let _guard = TempDir(dir.clone());
        std::fs::create_dir_all(&dir).unwrap();
        let dir_entries = || {
            let mut names: Vec<_> = std::fs::read_dir(&dir)
                .unwrap()
                .map(|e| e.unwrap().file_name())
                .collect();
            names.sort();
            names
        };
        let victim = dir.join("victim.txt");
        std::fs::write(&victim, "keep").unwrap();
        std::fs::set_permissions(&victim, std::fs::Permissions::from_mode(0o644)).unwrap();
        let path = dir.join("keep-awake.json");
        std::os::unix::fs::symlink(&victim, &path).unwrap();

        let mut k = KeepAwake::with_blocker(DEFAULT_MODE, true, None, Some(path.clone()));
        k.set_mode(Mode::Always);

        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep");
        assert_eq!(
            std::fs::symlink_metadata(&victim)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o644
        );
        let meta = std::fs::symlink_metadata(&path).unwrap();
        assert!(meta.file_type().is_symlink());
        assert_eq!(std::fs::read_link(&path).unwrap(), victim);
        assert!(crate::app_log::read_regular_limited(&path, MAX_STATE_BYTES).is_err());
        assert_eq!(read_saved_state(&path), (DEFAULT_MODE, false));
        assert_eq!(dir_entries(), ["keep-awake.json", "victim.txt"]);

        let regular = dir.join("fresh-keep-awake.json");
        let mut k_regular =
            KeepAwake::with_blocker(DEFAULT_MODE, true, None, Some(regular.clone()));
        k_regular.set_mode(Mode::Always);

        let regular_meta = std::fs::symlink_metadata(&regular).unwrap();
        assert!(regular_meta.file_type().is_file());
        assert_eq!(regular_meta.permissions().mode() & 0o777, 0o600);
        let saved: Value =
            serde_json::from_str(&std::fs::read_to_string(&regular).unwrap()).unwrap();
        assert_eq!(saved, json!({ "mode": "always", "offered": true }));
        assert_eq!(read_saved_state(&regular), (Mode::Always, true));
        assert_eq!(
            dir_entries(),
            ["fresh-keep-awake.json", "keep-awake.json", "victim.txt"]
        );
    }

    #[test]
    fn drop_releases_only_when_held_and_failed_start_stays_unheld() {
        struct FailBlocker(Arc<Mutex<Vec<&'static str>>>);
        impl PowerBlocker for FailBlocker {
            fn start(&mut self) -> bool {
                self.0.lock().unwrap().push("start");
                false
            }
            fn stop(&mut self) {
                self.0.lock().unwrap().push("stop");
            }
        }
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut failing = KeepAwake::with_blocker(
            Mode::Always,
            false,
            Some(Box::new(FailBlocker(log.clone()))),
            None,
        );
        failing.apply();
        assert!(!failing.held());
        drop(failing);
        assert_eq!(*log.lock().unwrap(), ["start"]);

        let rec = RecordingBlocker::default();
        let rec_events = rec.events.clone();
        let mut idle =
            KeepAwake::with_blocker(Mode::WhileWorking, false, Some(Box::new(rec)), None);
        idle.report(99, false); // releasing an unknown source is a no-op
        drop(idle);
        assert!(rec_events.lock().unwrap().is_empty());

        let rec2 = RecordingBlocker::default();
        let rec2_events = rec2.events.clone();
        let mut active = KeepAwake::with_blocker(Mode::Always, false, Some(Box::new(rec2)), None);
        active.apply();
        assert!(active.held());
        drop(active);
        assert_eq!(*rec2_events.lock().unwrap(), ["start", "stop"]);
    }

    #[test]
    fn read_saved_state_parses_valid_and_rejects_malformed_or_oversized() {
        let root = std::env::temp_dir().join(format!("wings-ka-state-{}", uuid::Uuid::new_v4()));
        let _guard = TempDir(root.clone());
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("keep-awake.json");
        assert_eq!(read_saved_state(&file), (DEFAULT_MODE, false));

        std::fs::write(&file, r#"{"mode":"always","offered":true}"#).unwrap();
        assert_eq!(read_saved_state(&file), (Mode::Always, true));

        std::fs::write(&file, b"{not json").unwrap();
        assert_eq!(read_saved_state(&file), (DEFAULT_MODE, false));

        let big = format!(
            "{{\"mode\":\"always\",\"offered\":true,\"pad\":\"{}\"}}",
            "x".repeat(MAX_STATE_BYTES as usize)
        );
        std::fs::write(&file, big).unwrap();
        assert_eq!(read_saved_state(&file), (DEFAULT_MODE, false));
    }

    #[cfg(unix)]
    #[test]
    fn read_saved_state_rejects_symlinks_and_fifo() {
        let root = std::env::temp_dir().join(format!("wings-ka-read-{}", uuid::Uuid::new_v4()));
        let _guard = TempDir(root.clone());
        std::fs::create_dir_all(&root).unwrap();
        let real = root.join("real.json");
        std::fs::write(&real, r#"{"mode":"always","offered":true}"#).unwrap();

        // Symlinked file is refused (falls back to default).
        let link = root.join("keep-awake.json");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert_eq!(read_saved_state(&link), (DEFAULT_MODE, false));
        std::fs::remove_file(&link).unwrap();

        // Symlinked parent directory is refused.
        let sym_dir = root.join("symdir");
        std::os::unix::fs::symlink(&root, &sym_dir).unwrap();
        assert_eq!(
            read_saved_state(&sym_dir.join("real.json")),
            (DEFAULT_MODE, false)
        );
        std::fs::remove_file(&sym_dir).unwrap();

        // FIFO is refused without blocking.
        let status = std::process::Command::new("mkfifo")
            .arg(&link)
            .status()
            .unwrap();
        assert!(status.success(), "mkfifo failed: {status}");
        assert_eq!(read_saved_state(&link), (DEFAULT_MODE, false));
    }

    #[test]
    fn a_timed_sleep_mid_turn_is_offered_once_and_only_while_off() {
        let mut k = KeepAwake::with_blocker(Mode::Off, false, None, None);
        assert!(
            !k.should_offer_after_sleep(Some(600.0)),
            "nothing was running"
        );
        k.report(1, true);
        assert!(!k.should_offer_after_sleep(Some(3.0)), "the lid was closed");
        assert!(!k.should_offer_after_sleep(None), "no idle clock");
        assert!(k.should_offer_after_sleep(Some(55.0)));
        k.set_mode(Mode::WhileWorking);
        assert!(!k.should_offer_after_sleep(Some(600.0)));
        k.set_mode(Mode::Off);
        k.mark_offered();
        assert!(!k.should_offer_after_sleep(Some(600.0)));
    }
}
