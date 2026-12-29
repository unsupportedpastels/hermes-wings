//! Durability for a per-user app replacement. Never register a download or an
//! installer; the single-use recovery target is the running app's own copy.
use std::{io, path::Path};
use windows::{
    Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS},
        Storage::FileSystem::{MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW},
        System::Registry::{
            HKEY, HKEY_CURRENT_USER, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey,
            RegCreateKeyExW, RegDeleteValueW, RegFlushKey, RegSetValueExW,
        },
    },
    core::{HSTRING, PCWSTR, w},
};

pub fn move_update(from: &Path, to: &Path) -> io::Result<()> {
    let from = HSTRING::from(from.as_os_str());
    let to = HSTRING::from(to.as_os_str());
    // SAFETY: both terminated UTF-16 paths remain valid throughout the call.
    unsafe {
        MoveFileExW(
            &from,
            &to,
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    }
    // MoveFileEx reports HRESULT_FROM_WIN32(GetLastError()). Wrapping this
    // as ErrorKind::Other hides sharing violations from the retry loop.
    .map_err(|err| io::Error::from_raw_os_error(err.code().0 & 0xffff))
}

pub fn update_recovery(helper: &Path, arm: bool) -> io::Result<()> {
    let path = helper
        .to_str()
        .filter(|p| helper.is_absolute() && helper.ends_with("wings-swap.exe") && !p.contains('"'))
        .ok_or_else(|| io::Error::other("Invalid recovery path"))?;
    let command = format!("\"{path}\" --wings-recover\0");
    if arm && command.encode_utf16().count() > 260 {
        return Err(io::Error::other(
            "The path to the recovery helper is too long.",
        ));
    }
    let bytes: Vec<u8> = command.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let mut key = HKEY::default();
    let name = w!("!HermesWingsUpdateRecovery");
    // SAFETY: the registry strings are static and terminated, key is an out
    // parameter, and the value bytes live until the synchronous write returns.
    unsafe {
        let err = RegCreateKeyExW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\RunOnce"),
            None,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &raw mut key,
            None,
        );
        if err != ERROR_SUCCESS {
            return Err(io::Error::from_raw_os_error(err.0 as i32));
        }
        let mut rc = if arm {
            RegSetValueExW(key, name, None, REG_SZ, Some(&bytes))
        } else {
            RegDeleteValueW(key, name)
        };
        if rc == ERROR_SUCCESS || (!arm && rc == ERROR_FILE_NOT_FOUND) {
            rc = RegFlushKey(key);
        }
        let _ = RegCloseKey(key);
        if rc != ERROR_SUCCESS {
            return Err(io::Error::from_raw_os_error(rc.0 as i32));
        }
    }
    Ok(())
}
