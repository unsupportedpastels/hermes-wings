//! The helper is a copy of this executable, outside both bundles. It accepts no
//! URL, command or destination argument. Only a locally staged build can run.
use serde_json::{Value, json};
use std::{
    env,
    fs::{self, File},
    io::{self, Error, Write},
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::{Duration, Instant},
};
use wings_protocol::source_update::{bundle_digest, object_id};

const BUSY: &str = "Another copy of Wings is updating. Finish that update first.";
const MOVED: &str =
    "Cannot find the installed app. Reopen Hermes Wings from its installation folder.";
const CHANGED: &str = "The staged app changed. Build the update again.";
const HELPER: &str = if cfg!(windows) {
    "wings-swap.exe"
} else {
    "wings-swap"
};
const EXE: &str = if cfg!(windows) {
    "hermes-wings.exe"
} else if cfg!(target_os = "macos") {
    "Contents/MacOS/hermes-wings"
} else {
    "hermes-wings"
};

pub(super) fn private_dir(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use wings_platform::single_instance::{check_runtime_folder, effective_uid};
        check_runtime_folder(path, effective_uid(), true)
    }
    #[cfg(not(unix))]
    {
        if !path.try_exists()? {
            fs::create_dir(path)?;
        }
        if !path.symlink_metadata()?.is_dir() {
            return Err(Error::other("Expected a private folder"));
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if path.symlink_metadata()?.file_attributes() & 0x400 != 0 {
                return Err(Error::other("Unexpected reparse point"));
            }
        }
        Ok(())
    }
}
fn root() -> io::Result<PathBuf> {
    let home = env::var_os(if cfg!(windows) {
        "LOCALAPPDATA"
    } else {
        "HOME"
    })
    .map(PathBuf::from)
    .filter(|p| p.is_absolute())
    .ok_or_else(|| Error::other("Cannot locate your data folder."))?;
    let cache = if cfg!(windows) {
        home
    } else if cfg!(target_os = "macos") {
        home.join("Library/Caches")
    } else {
        home.join(".cache")
    };
    fs::create_dir_all(&cache)?;
    let resolved = cache.canonicalize()?;
    #[cfg(windows)]
    let resolved = PathBuf::from(
        resolved
            .to_str()
            .and_then(|p| p.strip_prefix(r"\\?\"))
            .filter(|p| p.as_bytes().get(1) == Some(&b':'))
            .ok_or_else(|| Error::other("Use a local cache folder."))?,
    );
    let root = resolved.join("hermes-wings-update");
    if root
        .components()
        .any(|p| p.as_os_str().eq_ignore_ascii_case(".hermes"))
    {
        return Err(Error::other("Use a cache outside Hermes."));
    }
    private_dir(&root)?;
    let owner = root.join("owner");
    if !owner.exists() && root.read_dir()?.next().is_none() {
        fs::write(&owner, b"Wings")?;
    }
    if fs::read(owner)? != b"Wings" {
        return Err(Error::other("Unexpected update folder."));
    }
    Ok(root)
}
fn lockfile(root: &Path, name: &str) -> io::Result<File> {
    File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(root.join(name))
}

/// Held for the complete lifetime of every GUI process, including extra instances.
pub fn reader() -> io::Result<File> {
    let lock = lockfile(&root()?, "running")?;
    lock.try_lock_shared().map_err(io::Error::from)?;
    Ok(lock)
}

#[derive(Clone)]
pub(super) struct Layout {
    pub root: PathBuf,
    pub app: PathBuf,
    side: PathBuf,
}
impl Layout {
    pub(super) fn at(root: PathBuf, app: PathBuf) -> io::Result<Self> {
        private_dir(&root)?;
        let name = app
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| Error::other(MOVED))?;
        let side = app.with_file_name(format!(".{name}.wings-update"));
        Ok(Self { root, app, side })
    }
    pub(super) fn current() -> io::Result<Self> {
        let path = env::current_exe()?;
        let app = path
            .ancestors()
            .nth(if cfg!(target_os = "macos") { 3 } else { 1 })
            .ok_or_else(|| Error::other(MOVED))?;
        if app.join(EXE) != path || !installed(app) {
            return Err(Error::other(MOVED));
        }
        Self::at(root()?, app.to_owned())
    }
    pub(super) fn check_destination(&self) -> io::Result<()> {
        private_dir(&self.side).map_err(|e| {
            Error::other(format!(
                "Cannot write beside the installed app. Move it to a writable folder. {e}"
            ))
        })?;
        let marker = self.side.join("owner");
        if !marker.exists() && self.side.read_dir()?.next().is_none() {
            fs::write(&marker, b"Wings")?;
        }
        if fs::read(marker)? != b"Wings" {
            return Err(Error::other(MOVED));
        }
        Ok(())
    }
    pub(super) fn lock(&self) -> io::Result<File> {
        let lock = lockfile(&self.root, "update.lock")?;
        lock.try_lock().map_err(|_| Error::other(BUSY))?;
        Ok(lock)
    }
    pub(super) fn log(&self) -> PathBuf {
        self.root.join("update.log")
    }
    pub(super) fn destination(&self) -> PathBuf {
        self.side.join("stage")
    }
    pub(super) fn staged(&self) -> PathBuf {
        let dir = self.destination();
        if cfg!(windows) {
            dir.join("Hermes Wings")
        } else if cfg!(target_os = "macos") {
            dir.join("Hermes Wings.app")
        } else {
            dir
        }
    }
    pub(super) fn previous(&self) -> PathBuf {
        self.side.join("previous")
    }
    pub(super) fn save_ready(&self, seal: &str, target: &str) -> io::Result<()> {
        let temp = self.root.join("building.json");
        let mut f = File::create(&temp)?;
        write!(
            f,
            "{}",
            json!({"app":self.app,"commit":super::COMMIT,"target":target,"seal":seal})
        )?;
        f.sync_all()?;
        drop(f);
        fs::rename(temp, self.root.join("ready.json"))
    }
    pub(super) fn ready(&self) -> Option<(String, String)> {
        let v = read_ready(&self.root).ok()?;
        if v["app"] != json!(self.app)
            || v["commit"] != json!(super::COMMIT)
            || !self.staged().join(EXE).is_file()
        {
            return None;
        }
        Some((
            v["target"].as_str()?.to_owned(),
            v["seal"].as_str()?.to_owned(),
        ))
    }
    pub(super) fn swap(
        &self,
        seal: &str,
        check: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<()> {
        self.check_destination()?;
        if bundle_digest(&self.staged())? != seal {
            return Err(Error::other(CHANGED));
        }
        let backup = self.previous();
        if backup.try_exists()? {
            fs::remove_dir_all(&backup)?;
        }
        let marker = self.side.join("swapping");
        File::create(&marker)?.sync_all()?;
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        let result = {
            // There is never an instant without a launchable app at the original path.
            use wings_platform::safe_save::swap;
            swap(&self.app, &self.staged())?;
            let checked = check().and_then(|()| fs::rename(self.staged(), &backup));
            if checked.is_err() {
                swap(&self.app, &self.staged())?;
            }
            checked
        };
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        let result = {
            fs::rename(&self.app, &backup)?;
            let result = fs::rename(self.staged(), &self.app).and_then(|()| check());
            if result.is_err() {
                if self.app.try_exists()? {
                    fs::rename(&self.app, self.staged())?;
                }
                fs::rename(&backup, &self.app)?;
            }
            result
        };
        let _ = fs::remove_file(marker);
        result
    }
    pub(super) fn restart(&self, seal: &str) -> io::Result<()> {
        let _lock = self.lock()?;
        if self.ready().is_none_or(|(_, s)| s != seal) {
            return Err(Error::other(CHANGED));
        }
        let helper = self.root.join(HELPER);
        if helper.try_exists()? {
            fs::remove_file(&helper)?;
        }
        fs::copy(env::current_exe()?, &helper)?;
        Command::new(helper)
            .current_dir(&self.root)
            .arg("--wings-swap")
            .spawn()?;
        Ok(())
    }
}
fn installed(app: &Path) -> bool {
    if !app.join(EXE).is_file() {
        return false;
    }
    if cfg!(windows) {
        app.join("win-uninstall-wings.ps1").is_file()
            && app.join("dist-webapp/index.html").is_file()
    } else if cfg!(target_os = "macos") {
        app.extension().is_some_and(|s| s == "app") && app.join("Contents/Info.plist").is_file()
    } else {
        app.join(".wings-install").is_file()
    }
}
fn read_ready(root: &Path) -> io::Result<Value> {
    let v: Value = serde_json::from_slice(&fs::read(root.join("ready.json"))?)?;
    if !v["target"].as_str().is_some_and(object_id) {
        return Err(Error::other(CHANGED));
    }
    Ok(v)
}
fn startup(app: &Path) -> io::Result<()> {
    let mut child = Command::new(app.join(EXE)).arg("--check-startup").spawn()?;
    let deadline = Instant::now() + Duration::from_secs(120);
    while Instant::now() < deadline {
        if let Some(status) = child.try_wait()? {
            if status.success() {
                return Ok(());
            }
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
    Err(Error::other("The new app failed its startup check."))
}
fn start(app: &Path) -> io::Result<()> {
    Command::new(app.join(EXE)).current_dir(app).spawn()?;
    Ok(())
}

pub(super) fn ordinary_user() -> io::Result<()> {
    #[cfg(unix)]
    let elevated = wings_platform::single_instance::effective_uid() == 0;
    #[cfg(windows)]
    let elevated = wings_platform::win_console::elevated();
    #[cfg(not(any(unix, windows)))]
    let elevated = true;
    if elevated {
        return Err(Error::other(
            "Restart Hermes Wings as your normal user to update.",
        ));
    }
    Ok(())
}
pub fn helper() -> io::Result<()> {
    ordinary_user()?;
    let root = root()?;
    let me = env::current_exe()?;
    if me.canonicalize()? != root.join(HELPER).canonicalize()? {
        return Err(Error::other(MOVED));
    }
    let v = read_ready(&root)?;
    let app = PathBuf::from(v["app"].as_str().ok_or_else(|| Error::other(MOVED))?);
    if !app.is_absolute()
        || !installed(&app)
        || bundle_digest(&app.join(EXE))? != bundle_digest(&me)?
    {
        return Err(Error::other(MOVED));
    }
    let layout = Layout::at(root, app)?;
    let lock = lockfile(&layout.root, "update.lock")?;
    lock.lock()?;
    let gate = lockfile(&layout.root, "running")?;
    gate.lock()?;
    let result = (|| {
        let (target, seal) = layout.ready().ok_or_else(|| Error::other(CHANGED))?;
        if target != v["target"] || seal != v["seal"] {
            return Err(Error::other(CHANGED));
        }
        layout.swap(&seal, || startup(&layout.app))
    })();
    let _ = fs::remove_file(layout.root.join("ready.json"));
    if let Err(e) = result {
        let _ = fs::write(layout.root.join("error.txt"), format!("Update failed. {e}"));
    }
    drop(gate);
    start(&layout.app)
}
