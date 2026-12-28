//! Cross-platform file identity queries for detecting atomic file replacement
//! when byte length and modification timestamp remain unchanged.

use std::path::Path;

/// Stable filesystem identity for a single file or directory within its volume.
///
/// On Unix, `volume` is `st_dev` and `index` is `st_ino`. On Windows, `volume`
/// is `dwVolumeSerialNumber` and `index` is the 64-bit concatenation of
/// `nFileIndexHigh` and `nFileIndexLow`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FileIdentity {
    /// Device identifier on Unix (`st_dev`) or volume serial number on Windows.
    pub volume: u64,
    /// Inode number on Unix (`st_ino`) or 64-bit file index on Windows.
    pub index: u64,
}

impl FileIdentity {
    /// Packs the 32-bit fields of Win32 `BY_HANDLE_FILE_INFORMATION`
    /// (`dwVolumeSerialNumber`, `nFileIndexHigh`, `nFileIndexLow`) into a
    /// [`FileIdentity`].
    #[must_use]
    pub const fn from_windows_parts(volume_serial: u32, high: u32, low: u32) -> Self {
        Self {
            volume: volume_serial as u64,
            index: ((high as u64) << 32) | (low as u64),
        }
    }
}

/// Returns the [`FileIdentity`] of `path`, following symbolic links to match
/// [`std::fs::metadata`].
///
/// On Windows, the path is opened only with `FILE_READ_ATTRIBUTES` and full
/// read/write/delete sharing so callers never read file data or block
/// concurrent writers from renaming or deleting the file. Returns `None` if the
/// path cannot be opened or queried, or on unsupported platforms.
#[must_use]
pub fn file_identity(path: &Path) -> Option<FileIdentity> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = std::fs::metadata(path).ok()?;
        Some(FileIdentity {
            volume: meta.dev(),
            index: meta.ino(),
        })
    }
    #[cfg(windows)]
    {
        use std::fs::OpenOptions;
        use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, FILE_READ_ATTRIBUTES,
            FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, GetFileInformationByHandle,
        };

        let file = OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES.0)
            .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0 | FILE_SHARE_DELETE.0)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0)
            .open(path)
            .ok()?;
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: `file` owns a live Win32 handle valid for the duration of this
        // call, and `info` is a properly aligned, initialized, writable
        // `BY_HANDLE_FILE_INFORMATION` stack struct.
        unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }.ok()?;
        Some(FileIdentity::from_windows_parts(
            info.dwVolumeSerialNumber,
            info.nFileIndexHigh,
            info.nFileIndexLow,
        ))
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = path;
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_windows_parts_packs_high_low_and_volume() {
        let id = FileIdentity::from_windows_parts(0x89ab_cdef, 0x0123_4567, 0xfedc_ba98);
        assert_eq!(id.volume, 0x0000_0000_89ab_cdef);
        assert_eq!(id.index, 0x0123_4567_fedc_ba98);

        let diff_vol = FileIdentity::from_windows_parts(0x89ab_cdee, 0x0123_4567, 0xfedc_ba98);
        let diff_high = FileIdentity::from_windows_parts(0x89ab_cdef, 0x0123_4568, 0xfedc_ba98);
        let diff_low = FileIdentity::from_windows_parts(0x89ab_cdef, 0x0123_4567, 0xfedc_ba99);
        assert_ne!(id, diff_vol);
        assert_ne!(id, diff_high);
        assert_ne!(id, diff_low);

        assert_eq!(
            FileIdentity::from_windows_parts(0, u32::MAX, u32::MAX),
            FileIdentity {
                volume: 0,
                index: u64::MAX,
            }
        );
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn file_identity_changes_on_same_size_same_mtime_atomic_rename() {
        use std::fs::{self, File};
        use std::io::Write;
        use std::sync::atomic::{AtomicU64, Ordering};
        use std::time::{Duration, SystemTime};

        static SEQ: AtomicU64 = AtomicU64::new(1);
        let dir = std::env::temp_dir().join(format!(
            "wings-file-id-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let target = dir.join("plugin.js");
        let tmp = dir.join("plugin.js.tmp");
        let stamp = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);

        let write_stamped = |path: &Path, body: &[u8]| {
            let mut f = File::create(path).unwrap();
            f.write_all(body).unwrap();
            f.set_modified(stamp).unwrap();
        };

        write_stamped(&target, b"export default { id: 'a' };\n");
        let before_meta = fs::metadata(&target).unwrap();
        let before_id = file_identity(&target).expect("existing file must have identity");
        assert_eq!(file_identity(&target), Some(before_id));

        write_stamped(&tmp, b"export default { id: 'b' };\n");
        fs::rename(&tmp, &target).unwrap();

        let after_meta = fs::metadata(&target).unwrap();
        let after_id = file_identity(&target).expect("replaced file must have identity");
        assert_eq!(before_meta.len(), after_meta.len());
        assert_eq!(before_meta.modified().ok(), after_meta.modified().ok());
        assert_ne!(before_id, after_id);
        assert_eq!(file_identity(&dir.join("missing.js")), None);

        let _ = fs::remove_dir_all(dir);
    }
}
