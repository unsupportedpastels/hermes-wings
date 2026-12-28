//! Folder notifications through `ReadDirectoryChangesW`.
//!
//! The simpler change notifications also report a folder when something changed *inside* one of its
//! subfolders, because that moves the subfolder's own date. Each `git status` would do that.
//!
//! Windows does not let anyone rename a folder while something inside it is open. So of folders
//! inside each other only the topmost is opened, and it also reports for those below.

use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ACTION_MODIFIED, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OVERLAPPED,
    FILE_LIST_DIRECTORY, FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME,
    FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE, FILE_NOTIFY_INFORMATION,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING, ReadDirectoryChangesW,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Threading::{CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects};
use windows::core::PCWSTR;

/// In `u32` steps, as the records are aligned.
const BUFFER: usize = 16 * 1024;
/// Where the name starts in a record.
const NAME: usize = std::mem::offset_of!(FILE_NOTIFY_INFORMATION, FileName);

struct Handle(HANDLE);

// SAFETY: Win32 handles may be used and closed from any thread.
unsafe impl Send for Handle {}
// SAFETY: the calls made through a shared reference are safe to make concurrently.
unsafe impl Sync for Handle {}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: the handle is owned here and closed once.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

fn event() -> Option<Handle> {
    // SAFETY: null attributes and name are allowed.
    let event = unsafe { CreateEventW(None, false, false, PCWSTR::null()) };
    event.ok().map(Handle)
}

/// The watched folders inside another: their place in it, in small letters, and their path.
type Below = Vec<(String, PathBuf)>;

/// One watched folder and the read that waits for its next change.
struct Folder {
    path: PathBuf,
    below: Below,
    dir: Handle,
    ready: Handle,
    /// Windows writes to both while a read waits, so they have a place of their own.
    state: Box<(OVERLAPPED, [u32; BUFFER])>,
    waits: bool,
}

impl Folder {
    fn open(path: &Path, below: Below) -> Option<Self> {
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        // Everything is shared, so that the folder can still be renamed and deleted.
        let share = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
        let flags = FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED;
        let access = FILE_LIST_DIRECTORY.0;
        // SAFETY: `wide` is NUL-terminated and lives through the call.
        let dir = unsafe {
            let name = PCWSTR(wide.as_ptr());
            CreateFileW(name, access, share, None, OPEN_EXISTING, flags, None)
        };
        let mut folder = Self {
            path: path.to_owned(),
            below,
            dir: Handle(dir.ok()?),
            ready: event()?,
            state: Box::new((OVERLAPPED::default(), [0; BUFFER])),
            waits: false,
        };
        folder.wait().then_some(folder)
    }

    /// Asks for the next change. `false` when the folder is gone.
    fn wait(&mut self) -> bool {
        let filter = FILE_NOTIFY_CHANGE_FILE_NAME
            | FILE_NOTIFY_CHANGE_DIR_NAME
            | FILE_NOTIFY_CHANGE_SIZE
            | FILE_NOTIFY_CHANGE_LAST_WRITE;
        let deep = !self.below.is_empty();
        let (overlapped, buffer) = &mut *self.state;
        *overlapped = OVERLAPPED {
            hEvent: self.ready.0,
            ..Default::default()
        };
        let size = size_of_val(buffer) as u32;
        let into = buffer.as_mut_ptr().cast();
        // SAFETY: both stay in their box until the read is over: `drop` waits for that.
        let asked = unsafe {
            let done = Some(std::ptr::from_mut(overlapped));
            ReadDirectoryChangesW(self.dir.0, into, size, deep, filter, None, done, None)
        };
        self.waits = asked.is_ok();
        self.waits
    }

    /// The watched folders that what was read is about. `None` when this one is gone.
    fn changed(&mut self) -> Option<Vec<&Path>> {
        let mut size = 0;
        // SAFETY: the read is over, as its event said.
        let read = unsafe {
            GetOverlappedResult(self.dir.0, &raw const self.state.0, &raw mut size, true)
        };
        self.waits = false;
        read.ok()?;
        let size = (size as usize).min(size_of_val(&self.state.1));
        // SAFETY: `size` bytes of the buffer were written.
        let bytes = unsafe { std::slice::from_raw_parts(self.state.1.as_ptr().cast(), size) };
        let mut changed: Vec<&Path> = Vec::new();
        for (action, name) in entries(bytes) {
            let own = match name.parent().filter(|dir| !dir.as_os_str().is_empty()) {
                None => Some(&self.path),
                Some(dir) => {
                    let place = dir.to_string_lossy().to_lowercase();
                    let mut below = self.below.iter();
                    below.find(|(own, _)| *own == place).map(|(_, path)| path)
                }
            };
            // A folder that was modified got another entry; that is its own news.
            if let Some(own) = own
                && !changed.contains(&own.as_path())
                && (action != FILE_ACTION_MODIFIED.0 || !self.path.join(&name).is_dir())
            {
                changed.push(own);
            }
        }
        // More happened than fits.
        if size == 0 {
            changed.push(&self.path);
            changed.extend(self.below.iter().map(|(_, path)| path.as_path()));
        }
        Some(changed)
    }
}

/// The topmost of `dirs`, each with those inside it.
fn grouped(dirs: &[PathBuf]) -> Vec<(&PathBuf, Below)> {
    let lower = |path: &Path| PathBuf::from(path.to_string_lossy().to_lowercase());
    let mut all: Vec<(PathBuf, &PathBuf)> = dirs.iter().map(|dir| (lower(dir), dir)).collect();
    all.sort_by_key(|(place, _)| place.components().count());
    let mut groups: Vec<(PathBuf, &PathBuf, Below)> = Vec::new();
    for (place, dir) in all {
        let inside = |top: &Path| {
            let rest: PathBuf = place.strip_prefix(top).ok()?.components().collect();
            Some(rest.to_string_lossy().into_owned())
        };
        let found = groups
            .iter_mut()
            .find_map(|(top, _, below)| Some((inside(top)?, below)));
        match found {
            Some((rest, below)) => below.push((rest, dir.clone())),
            None => groups.push((place, dir, Vec::new())),
        }
    }
    groups
        .into_iter()
        .map(|(_, dir, below)| (dir, below))
        .collect()
}

impl Drop for Folder {
    fn drop(&mut self) {
        if self.waits {
            let mut size = 0;
            // SAFETY: Windows may write to `state` until the cancelled read is over.
            unsafe {
                let _ = CancelIoEx(self.dir.0, Some(&raw const self.state.0));
                let _ =
                    GetOverlappedResult(self.dir.0, &raw const self.state.0, &raw mut size, true);
            }
        }
    }
}

/// Action and name of each record.
fn entries(bytes: &[u8]) -> impl Iterator<Item = (u32, PathBuf)> {
    let number = |at: usize| {
        let four = bytes.get(at..at + 4)?;
        Some(u32::from_ne_bytes(four.try_into().ok()?))
    };
    let mut next = Some(0_usize);
    std::iter::from_fn(move || {
        let at = next?;
        let (skip, action, length) = (number(at)?, number(at + 4)?, number(at + 8)?);
        next = (skip != 0).then(|| at + skip as usize);
        let name = bytes.get(at + NAME..at + NAME + length as usize)?;
        let units = name.as_chunks().0.iter().copied().map(u16::from_ne_bytes);
        Some((
            action,
            OsString::from_wide(&units.collect::<Vec<_>>()).into(),
        ))
    })
}

pub(super) struct Watch {
    stop: std::sync::Arc<Handle>,
}

impl Drop for Watch {
    fn drop(&mut self) {
        // SAFETY: the event stays open while `stop` is held.
        let _ = unsafe { SetEvent(self.stop.0) };
    }
}

impl Watch {
    pub(super) fn start(dirs: &[PathBuf], on_change: super::OnChange) -> Option<Self> {
        let stop = std::sync::Arc::new(event()?);
        let (shared, dirs) = (std::sync::Arc::clone(&stop), dirs.to_vec());
        let (tell, told) = std::sync::mpsc::channel();
        let body = move || {
            // Here, because Windows gives a read up when the thread that asked for it ends.
            let folders = dirs.iter().all(|dir| dir.is_dir()).then(|| {
                let folders = grouped(&dirs).into_iter();
                let folders = folders.map(|(dir, below)| Folder::open(dir, below));
                folders.collect::<Option<Vec<_>>>()
            });
            let folders = folders.flatten();
            let _ = tell.send(folders.is_some());
            let Some(mut folders) = folders else {
                return;
            };
            // The number of folders is capped well below the 64 handles one wait accepts.
            let mut all = vec![shared.0];
            all.extend(folders.iter().map(|folder| folder.ready.0));
            loop {
                // SAFETY: every handle is kept open by `shared` or `folders`.
                let ready = unsafe { WaitForMultipleObjects(&all, false, INFINITE) };
                let at = ready.0.wrapping_sub(WAIT_OBJECT_0.0) as usize;
                let Some(folder) = at.checked_sub(1).and_then(|at| folders.get_mut(at)) else {
                    return;
                };
                let changed = folder.changed();
                let paths: Option<Vec<PathBuf>> =
                    changed.map(|all| all.into_iter().map(Path::to_owned).collect());
                let gone = paths.is_none();
                let paths = paths.unwrap_or_else(|| vec![folder.path.clone()]);
                // Asked again first, so that nothing is missed while the change is handled.
                let goes_on = !gone && folder.wait();
                paths.iter().for_each(|path| on_change(path));
                if !goes_on {
                    // It is gone. The others are not.
                    folders.remove(at - 1);
                    all.remove(at);
                }
            }
        };
        let thread = std::thread::Builder::new().name("wings-dir-watch".into());
        thread.spawn(body).ok()?;
        told.recv()
            .is_ok_and(|works| works)
            .then_some(Self { stop })
    }
}
