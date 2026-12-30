//! The GUI stays alive until an independent copy has accepted the receipt.
//! A closed control pipe means Cancel. No command or path arrives over it.
use super::*;
use std::{
    io::Read,
    process::{Child, Stdio},
};
#[cfg(test)]
#[path = "handoff_tests.rs"]
mod tests;
const NOT_READY: &str = "The update helper could not start. Hermes Wings is still open.";
const OTHER: &str = "Another copy of Hermes Wings is open. Close it and try Restart again.";
const WAIT: Duration = Duration::from_secs(60);
const TICK: Duration = Duration::from_millis(100);

pub(in crate::self_update) struct Handoff(Child);
impl Handoff {
    pub(in crate::self_update) fn proceed(mut self) -> io::Result<()> {
        if self.0.try_wait()?.is_some() {
            return Err(Error::other(NOT_READY));
        }
        self.0
            .stdin
            .take()
            .ok_or_else(|| Error::other(NOT_READY))?
            .write_all(b"Y")
    }
}
fn exclusive(file: &File, wait: Duration) -> io::Result<()> {
    let until = Instant::now() + wait;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(()),
            Err(fs::TryLockError::WouldBlock) if Instant::now() < until => thread::sleep(TICK),
            Err(_) => return Err(Error::other(OTHER)),
        }
    }
}
fn alone(root: &Path) -> io::Result<()> {
    let mine = format!("gui-{}", std::process::id());
    for entry in root.read_dir()? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name != mine
            && name
                .strip_prefix("gui-")
                .is_some_and(|s| s.parse::<u32>().is_ok())
        {
            let Ok(file) = File::options().read(true).write(true).open(entry.path()) else {
                continue;
            };
            exclusive(&file, Duration::ZERO)?;
            // Stale process markers are harmless. Never remove a lock that a new
            // instance with a recycled PID could already have open.
        }
    }
    Ok(())
}
impl Layout {
    pub(in crate::self_update) fn restart(&self, seal: &str) -> io::Result<Handoff> {
        ordinary_user()?;
        let lock = self.lock()?;
        if self.ready().is_none_or(|(_, s)| s != seal) {
            return Err(Error::other(CHANGED));
        }
        alone(&self.root)?;
        let helper = self.root.join(HELPER);
        if helper.try_exists()? {
            fs::remove_file(&helper)?;
        }
        fs::copy(env::current_exe()?, &helper)?;
        File::options().write(true).open(&helper)?.sync_all()?;
        let ack = self.root.join("listening");
        if ack.try_exists()? {
            fs::remove_file(&ack)?;
        }
        let mut child = Command::new(helper)
            .current_dir(&self.root)
            .arg("--wings-swap")
            .stdin(Stdio::piped())
            .spawn()?;
        drop(lock);
        let until = Instant::now() + WAIT;
        while Instant::now() < until && child.try_wait()?.is_none() {
            if fs::read_to_string(&ack).ok() == Some(child.id().to_string()) {
                fs::remove_file(ack)?;
                return Ok(Handoff(child));
            }
            thread::sleep(TICK);
        }
        Err(Error::other(NOT_READY))
    }
    fn relaunch(&self, gate: &File) -> io::Result<()> {
        startup(&self.app)?;
        gate.unlock()?;
        let result = observe(&self.app, Duration::from_secs(6));
        if result.is_err() {
            exclusive(gate, WAIT)?;
        }
        result
    }
    fn replace(&self, gate: &File, seal: &str, target: &str) -> io::Result<()> {
        exclusive(gate, WAIT)?;
        if self.ready().is_none_or(|(t, s)| s != seal || t != target) {
            return Err(Error::other(CHANGED));
        }
        if !installed(&self.app)
            || bundle_digest(&self.app.join(EXE))? != bundle_digest(&env::current_exe()?)?
        {
            return Err(Error::other(MOVED));
        }
        self.swap(seal, || self.relaunch(gate))
    }
}
fn observe(app: &Path, grace: Duration) -> io::Result<()> {
    let mut child = Command::new(app.join(EXE)).current_dir(app).spawn()?;
    let until = Instant::now() + grace;
    loop {
        if let Some(status) = child.try_wait()? {
            return Err(Error::other(format!(
                "The new app closed during startup ({status})."
            )));
        }
        if Instant::now() >= until {
            return Ok(());
        }
        thread::sleep(TICK);
    }
}

/// A normal launch finds any abandoned transaction before acquiring the GUI
/// lock. On Windows the running image must exit before the helper can rename it.
pub fn recover_at_start() -> io::Result<bool> {
    let root = root()?;
    if !root.join("transaction.json").try_exists()? {
        return Ok(false);
    }
    let lock = lockfile(&root, "update.lock")?;
    if lock.try_lock().is_err() {
        return Ok(false);
    }
    let (layout, receipt) = Layout::from_record(&root)?;
    if layout.app.join(EXE) != env::current_exe()? {
        return Ok(false);
    }
    ordinary_user()?;
    if !layout.needs_restore(&receipt)? {
        // A manual install invalidates a stale receipt on first launch, even
        // if the person removed the cached helper in the meantime.
        let _ = layout.recover(&receipt);
        return Ok(false);
    }
    let helper = root.join(HELPER);
    Command::new(helper)
        .arg("--wings-recover")
        .current_dir(root)
        .spawn()?;
    Ok(true)
}

pub(super) fn recover_and_launch(
    root: &Path,
    gate: File,
    launch: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<()> {
    if !root.join("transaction.json").try_exists()? {
        return Ok(());
    }
    let (layout, v) = Layout::from_record(root)?;
    exclusive(&gate, WAIT)?;
    let reopen = layout.recover(&v)?;
    drop(gate);
    if reopen {
        launch(&layout.app)?;
    }
    Ok(())
}

pub fn helper(recover: bool) -> io::Result<()> {
    ordinary_user()?;
    let root = root()?;
    let me = env::current_exe()?;
    if me.canonicalize()? != root.join(HELPER).canonicalize()? {
        return Err(Error::other(MOVED));
    }
    let lock = lockfile(&root, "update.lock")?;
    exclusive(&lock, WAIT)?;
    let gate = lockfile(&root, "running")?;
    if recover {
        return recover_and_launch(&root, gate, start);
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
    let (target, seal) = layout.ready().ok_or_else(|| Error::other(CHANGED))?;
    let mut input = [0];
    fs::write(
        layout.root.join("listening"),
        std::process::id().to_string(),
    )?;
    if io::stdin().read_exact(&mut input).is_err() || input != *b"Y" {
        return Ok(());
    }
    // No early return past the quit authorization: even a missing receipt,
    // changed executable or inaccessible destination must reopen the old app.
    let result = layout.replace(&gate, &seal, &target);
    drop(gate);
    if let Err(reason) = result {
        let _ = fs::remove_file(layout.root.join("ready.json"));
        layout.report(&format!("Update failed. {reason}"));
        start(&layout.app)?;
        return Err(reason);
    }
    Ok(())
}
