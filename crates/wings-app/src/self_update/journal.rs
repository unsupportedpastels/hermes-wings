//! Write-ahead record. A rename may have landed even when the *next* record did
//! not. Locate the original by its digest; never guess from a phase number.
use super::*;
const JOURNAL: &str = "transaction.json";

fn sync(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    File::open(dir)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}
fn retry(mut f: impl FnMut() -> io::Result<()>) -> io::Result<()> {
    for attempt in 1..=20 {
        match f() {
            Err(e) if cfg!(windows) && matches!(e.raw_os_error(), Some(5 | 32 | 33)) => {
                thread::sleep(Duration::from_millis(25 * attempt))
            }
            result => return result,
        }
    }
    f()
}
fn rename(a: &Path, b: &Path) -> io::Result<()> {
    retry(|| {
        #[cfg(windows)]
        {
            wings_platform::update_windows::move_update(a, b)
        }
        #[cfg(not(windows))]
        {
            fs::rename(a, b)
        }
    })?;
    sync(a.parent().ok_or_else(|| Error::other(MOVED))?)?;
    sync(b.parent().ok_or_else(|| Error::other(MOVED))?)
}
fn login(root: &Path, arm: bool) -> io::Result<()> {
    #[cfg(all(windows, not(test)))]
    return wings_platform::update_windows::update_recovery(&root.join(HELPER), arm);
    #[cfg(any(not(windows), test))]
    {
        let _ = (root, arm);
        Ok(())
    }
}
fn checkpoint(phase: &str) {
    #[cfg(test)]
    if env::var("WINGS_TEST_PAUSE_PHASE").as_deref() == Ok(phase) {
        fs::write(env::var_os("WINGS_TEST_PAUSED").unwrap(), phase).unwrap();
        loop {
            thread::park();
        }
    }
    let _ = phase;
}
impl Layout {
    fn record(&self, old: &str, seal: &str, phase: &str) -> io::Result<()> {
        let temp = self.root.join("transaction.next");
        let mut f = File::create(&temp)?;
        serde_json::to_writer(
            &mut f,
            &json!({"app":self.app,"backup":self.previous(),"stage":self.staged(),"old":old,"seal":seal,"phase":phase}),
        )?;
        f.sync_all()?;
        drop(f);
        rename(&temp, &self.root.join(JOURNAL))?;
        checkpoint(phase);
        Ok(())
    }
    fn finish(&self) -> io::Result<()> {
        let _ = fs::remove_file(self.root.join("ready.json"));
        retry(|| fs::remove_file(self.root.join(JOURNAL)))?;
        sync(&self.root)?;
        login(&self.root, false)
    }
    pub(super) fn pending(&self) -> bool {
        self.root.join(JOURNAL).exists()
    }
    pub(in crate::self_update) fn swap(
        &self,
        seal: &str,
        check: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<()> {
        self.check_destination()?;
        if self.pending() {
            return Err(Error::other(BUSY));
        }
        let old = bundle_digest(&self.app)?;
        let backup = self.previous();
        let stage = self.staged();
        if bundle_digest(&stage)? != seal {
            return Err(Error::other(CHANGED));
        }
        if backup.try_exists()? {
            retry(|| fs::remove_dir_all(&backup))?;
        }
        self.record(&old, seal, "prepared")?;
        let update = (|| {
            login(&self.root, true)?;
            if bundle_digest(&stage)? != seal {
                return Err(Error::other(CHANGED));
            }
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            {
                wings_platform::safe_save::swap(&self.app, &stage)?;
                checkpoint("exchanged");
                sync(self.app.parent().ok_or_else(|| Error::other(MOVED))?)?;
                rename(&stage, &backup)?;
            }
            #[cfg(not(any(target_os = "linux", target_os = "macos")))]
            {
                rename(&self.app, &backup)?;
                checkpoint("renamed");
                self.record(&old, seal, "backed-up")?;
                rename(&stage, &self.app)?;
            }
            checkpoint("installed");
            self.record(&old, seal, "checking")?;
            check()
        })();
        if let Err(e) = update {
            self.restore(&old)?;
            self.finish()?;
            return Err(e);
        }
        // After a successful launch, leave the new app running even if cleanup
        // fails. The next startup will resolve a surviving receipt.
        self.record(&old, seal, "committed")?;
        self.finish()
    }
    fn restore(&self, old: &str) -> io::Result<()> {
        let matches = |dir: &Path| bundle_digest(dir).is_ok_and(|d| d == old);
        if matches(&self.app) {
            return Ok(());
        }
        let original = [self.previous(), self.staged()]
            .into_iter()
            .find(|p| matches(p))
            .ok_or_else(|| {
                Error::other("Cannot verify the previous Hermes Wings. Kept both copies.")
            })?;
        if !self.app.try_exists()? {
            return rename(&original, &self.app);
        }
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            wings_platform::safe_save::swap(&original, &self.app)?;
            sync(self.app.parent().ok_or_else(|| Error::other(MOVED))?)?;
            sync(original.parent().ok_or_else(|| Error::other(MOVED))?)?;
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            rename(&self.app, &self.staged())?;
            checkpoint("restoring");
            rename(&original, &self.app)?;
        }
        Ok(())
    }
    pub(super) fn from_record(root: &Path) -> io::Result<(Self, Value)> {
        let v: Value = serde_json::from_slice(&fs::read(root.join(JOURNAL))?)?;
        let app = PathBuf::from(v["app"].as_str().ok_or_else(|| Error::other(MOVED))?);
        if !app.is_absolute() {
            return Err(Error::other(MOVED));
        }
        let layout = Self::at(root.to_owned(), app)?;
        if v["stage"] != json!(layout.staged()) || v["backup"] != json!(layout.previous()) {
            return Err(Error::other(MOVED));
        }
        layout.check_destination()?;
        Ok((layout, v))
    }
    pub(super) fn recover(&self, v: &Value) -> io::Result<()> {
        if v["phase"] != "committed" || v["seal"] != json!(bundle_digest(&self.app)?) {
            self.restore(v["old"].as_str().ok_or_else(|| Error::other(MOVED))?)?;
            self.report("The update was interrupted. Restored your previous Hermes Wings.");
        }
        self.finish()
    }
}
