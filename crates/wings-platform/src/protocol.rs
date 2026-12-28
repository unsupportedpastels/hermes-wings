//! Opt-in, owner-guarded `hermes://` registration: Windows (`HKCU`) here, Linux in
//! `protocol_linux.rs`.
//!
//! Matches `packaging/windows/wings.iss` and `tools/win-build-wings.ps1`
//! (`HKCU\Software\Classes\hermes`, `URL Protocol`, `DefaultIcon`, and
//! `shell\open\command`) and adds `RegisteredBy = HermesWings` so runtime
//! registration does not hijack another application's `hermes://` handler (such
//! as Hermes Desktop) without `--force`. Never call on normal startup.

use std::fmt;
use std::path::Path;

#[cfg(target_os = "linux")]
#[path = "protocol_linux.rs"]
mod linux;

/// URL scheme registered by Hermes Wings (`hermes://`).
pub const PROTOCOL_SCHEME: &str = "hermes";
/// Per-user Windows registry subkey under `HKEY_CURRENT_USER`.
pub const PROTOCOL_REG_SUBKEY: &str = r"Software\Classes\hermes";
/// Where the registration lives, for messages.
const PLACE: &str = if cfg!(target_os = "linux") {
    "~/.local/share/applications/hermes-wings.desktop"
} else {
    r"HKCU\Software\Classes\hermes"
};
/// Default icon registry subkey under `HKEY_CURRENT_USER`.
pub const PROTOCOL_ICON_SUBKEY: &str = r"Software\Classes\hermes\DefaultIcon";
/// Open-command registry subkey under `HKEY_CURRENT_USER`.
pub const PROTOCOL_COMMAND_SUBKEY: &str = r"Software\Classes\hermes\shell\open\command";
/// Friendly description stored in the `(Default)` value of [`PROTOCOL_REG_SUBKEY`].
pub const PROTOCOL_DISPLAY_NAME: &str = "URL:Hermes Wings Protocol";
/// Named value flagging [`PROTOCOL_REG_SUBKEY`] as a Windows URL protocol.
pub const URL_PROTOCOL_VALUE: &str = "URL Protocol";
/// Named value identifying the application that registered [`PROTOCOL_REG_SUBKEY`].
pub const OWNER_MARKER_VALUE: &str = "RegisteredBy";
/// Value written to [`OWNER_MARKER_VALUE`] by Hermes Wings.
pub const OWNER_MARKER_DATA: &str = "HermesWings";
/// Expected Windows executable file name (matched ASCII case-insensitively).
pub const WINGS_EXE_NAME: &str = "hermes-wings.exe";

#[cfg(windows)]
const COMMAND_REL_SUBKEY: &str = r"shell\open\command";
#[cfg(any(windows, test))]
const MAX_EXE_PATH_UTF16: usize = 32_767;
#[cfg(windows)]
const MAX_REG_STRING_BYTES: usize = 128 * 1024;
#[cfg(windows)]
const MAX_QUERY_RETRIES: usize = 4;

/// Result of a successful `--register-protocol` operation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProtocolRegOutcome {
    /// Freshly created `HKCU\Software\Classes\hermes` for `command`.
    Registered {
        /// Formatted `shell\open\command` value written to the registry.
        command: String,
    },
    /// Updated an existing Hermes Wings handler (or replaced another with `--force`).
    Updated {
        /// Formatted `shell\open\command` value written to the registry.
        command: String,
        /// `true` when `--force` replaced a handler owned by another application.
        forced: bool,
    },
}

impl fmt::Display for ProtocolRegOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Registered { command } => {
                write!(f, "registered {PROTOCOL_SCHEME}:// -> {command} ({PLACE})")
            }
            Self::Updated { command, forced } => {
                let (verb, suffix) = if *forced {
                    ("replaced", ", --force")
                } else {
                    ("updated", "")
                };
                write!(
                    f,
                    "{verb} {PROTOCOL_SCHEME}:// -> {command} ({PLACE}{suffix})"
                )
            }
        }
    }
}

/// Result of a successful `--unregister-protocol` operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProtocolUnregOutcome {
    /// Removed `HKCU\Software\Classes\hermes` after confirming ownership.
    Unregistered,
    /// `HKCU\Software\Classes\hermes` was already absent.
    NotRegistered,
}

impl fmt::Display for ProtocolUnregOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unregistered => write!(f, "removed {PROTOCOL_SCHEME}:// handler ({PLACE})"),
            Self::NotRegistered => write!(f, "{PLACE} is not registered"),
        }
    }
}

/// Errors returned when registering or unregistering the `hermes://` URL scheme.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProtocolRegError {
    /// Runtime protocol registration is supported only on Windows and Linux.
    UnsupportedPlatform,
    /// Executable path is empty, relative, non-UTF-8, or contains disallowed characters
    /// or Windows verbatim/device path quirks.
    InvalidExePath(String),
    /// Could not determine the current executable path from the operating system.
    CurrentExeUnavailable(String),
    /// `HKCU\Software\Classes\hermes` exists and is owned by another handler.
    OwnedByOther(Option<String>),
    /// The Linux desktop entry could not be written or made the default.
    Desktop(String),
    /// A Win32 registry API call returned a non-success error code.
    Registry {
        /// Win32 API function name (for example `"RegOpenKeyExW"`).
        operation: &'static str,
        /// Registry subkey path operated on under `HKEY_CURRENT_USER`.
        subkey: String,
        /// Raw Win32 error code (`WIN32_ERROR.0`).
        code: u32,
    },
}

impl fmt::Display for ProtocolRegError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedPlatform => write!(
                f,
                "{PROTOCOL_SCHEME}:// runtime protocol registration is only supported on Windows and Linux"
            ),
            Self::InvalidExePath(reason) => write!(f, "invalid executable path: {reason}"),
            Self::CurrentExeUnavailable(reason) => {
                write!(f, "failed to resolve current executable path: {reason}")
            }
            Self::Desktop(reason) => {
                write!(f, "{PROTOCOL_SCHEME}:// registration failed: {reason}")
            }
            Self::OwnedByOther(Some(cmd)) => write!(
                f,
                "refusing to modify {PLACE}: owned by another handler ({cmd})"
            ),
            Self::OwnedByOther(None) => write!(
                f,
                "refusing to modify {PLACE}: existing key is not owned by this Hermes Wings executable"
            ),
            Self::Registry {
                operation,
                subkey,
                code,
            } => write!(
                f,
                "Windows registry {operation} failed for HKCU\\{subkey} (error {code})"
            ),
        }
    }
}

impl std::error::Error for ProtocolRegError {}

#[cfg(any(windows, test))]
fn invalid_path(reason: &str) -> ProtocolRegError {
    ProtocolRegError::InvalidExePath(reason.to_owned())
}

/// Registers `hermes://` under `HKCU\Software\Classes\hermes` pointing to `exe_path`.
///
/// Returns [`ProtocolRegError::OwnedByOther`] when the key belongs to another app
/// unless `force` is `true`, and [`ProtocolRegError::UnsupportedPlatform`] on macOS.
pub fn register_protocol(
    exe_path: &Path,
    force: bool,
) -> Result<ProtocolRegOutcome, ProtocolRegError> {
    #[cfg(windows)]
    {
        register_with(&mut win_reg::WindowsRegistry, exe_path, force)
    }
    #[cfg(target_os = "linux")]
    {
        linux::register(exe_path, force)
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = (exe_path, force);
        Err(ProtocolRegError::UnsupportedPlatform)
    }
}

/// Registers `hermes://` for [`std::env::current_exe`] via [`register_protocol`].
pub fn register_protocol_for_current_exe(
    force: bool,
) -> Result<ProtocolRegOutcome, ProtocolRegError> {
    #[cfg(any(windows, target_os = "linux"))]
    {
        let exe = std::env::current_exe()
            .map_err(|err| ProtocolRegError::CurrentExeUnavailable(err.to_string()))?;
        register_protocol(&exe, force)
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = force;
        Err(ProtocolRegError::UnsupportedPlatform)
    }
}

/// Removes `HKCU\Software\Classes\hermes` only when owned by `exe_path`.
///
/// Returns [`ProtocolUnregOutcome::NotRegistered`] if absent,
/// [`ProtocolRegError::OwnedByOther`] if owned by another handler or executable, and
/// [`ProtocolRegError::UnsupportedPlatform`] on macOS.
pub fn unregister_protocol(exe_path: &Path) -> Result<ProtocolUnregOutcome, ProtocolRegError> {
    #[cfg(windows)]
    {
        unregister_with(&mut win_reg::WindowsRegistry, exe_path)
    }
    #[cfg(target_os = "linux")]
    {
        linux::unregister(exe_path)
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = exe_path;
        Err(ProtocolRegError::UnsupportedPlatform)
    }
}

/// Removes `HKCU\Software\Classes\hermes` for [`std::env::current_exe`] via [`unregister_protocol`].
pub fn unregister_protocol_for_current_exe() -> Result<ProtocolUnregOutcome, ProtocolRegError> {
    #[cfg(any(windows, target_os = "linux"))]
    {
        let exe = std::env::current_exe()
            .map_err(|err| ProtocolRegError::CurrentExeUnavailable(err.to_string()))?;
        unregister_protocol(&exe)
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        Err(ProtocolRegError::UnsupportedPlatform)
    }
}

#[cfg(any(windows, test))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RegistryValue {
    Missing,
    String(String),
    Other,
}

#[cfg(any(windows, test))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ExistingHandler {
    pub(crate) registered_by: RegistryValue,
    pub(crate) command: RegistryValue,
}

#[cfg(any(windows, test))]
impl ExistingHandler {
    fn command_display(&self) -> Option<String> {
        match &self.command {
            RegistryValue::String(s) if !s.trim().is_empty() => Some(s.clone()),
            RegistryValue::String(_) | RegistryValue::Missing => None,
            RegistryValue::Other => Some("<non-string registry value>".to_owned()),
        }
    }
}

#[cfg(any(windows, test))]
pub(crate) trait RegistryBackend {
    fn read_existing(&self) -> Result<Option<ExistingHandler>, ProtocolRegError>;
    fn write_entries(&mut self, validated_exe: &str) -> Result<(), ProtocolRegError>;
    fn delete_tree(&mut self) -> Result<(), ProtocolRegError>;
}

#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HandlerOwnership {
    ThisExe,
    OtherWingsOrIncomplete,
    OtherApp,
}

#[cfg(any(windows, test))]
pub(crate) fn format_command_line(validated_exe: &str) -> String {
    format!("\"{validated_exe}\" \"%1\"")
}

#[cfg(any(windows, test))]
pub(crate) fn format_icon_location(validated_exe: &str) -> String {
    format!("\"{validated_exe}\",0")
}

/// Strips a strict Windows verbatim drive prefix (`\\?\<A-Za-z>:\`) to `<A-Za-z>:\...`.
#[cfg(any(windows, test))]
fn strip_verbatim_drive(path: &str) -> Option<&str> {
    let b = path.as_bytes();
    (b.len() >= 7
        && b.starts_with(br"\\?\")
        && b[4].is_ascii_alphabetic()
        && b[5] == b':'
        && b[6] == b'\\')
        .then(|| &path[4..])
}

#[cfg(any(windows, test))]
fn validate_segment_chars(segment: &str) -> Result<(), ProtocolRegError> {
    if segment.chars().any(|c| matches!(c, '?' | '*' | ':')) {
        return Err(invalid_path(
            "executable path contains disallowed characters",
        ));
    }
    Ok(())
}

/// Validates and normalizes a Windows executable path for registry storage.
#[cfg(any(windows, test))]
pub(crate) fn validate_exe_path(raw: &str) -> Result<String, ProtocolRegError> {
    if raw.trim().is_empty() {
        return Err(invalid_path("executable path is empty"));
    }
    if raw != raw.trim() {
        return Err(invalid_path("must not have leading or trailing whitespace"));
    }
    if raw.contains('"') {
        return Err(invalid_path("must not contain quotes"));
    }
    if raw.chars().any(|c| c == '\0' || c.is_control()) {
        return Err(invalid_path("must not contain control characters"));
    }

    let normalized = if raw.starts_with(r"\\?\") {
        let rest = strip_verbatim_drive(raw)
            .ok_or_else(|| invalid_path("unsupported Windows verbatim prefix"))?;
        if rest.len() <= 3 || rest.ends_with('\\') || rest.contains('/') {
            return Err(invalid_path("malformed Windows verbatim path"));
        }
        for seg in rest[3..].split('\\') {
            if seg.is_empty() || seg == "." || seg == ".." {
                return Err(invalid_path("verbatim path contains invalid segment"));
            }
            validate_segment_chars(seg)?;
        }
        rest.to_owned()
    } else {
        if [r"\\", "//", r"\/", r"/\"]
            .iter()
            .any(|p| raw.starts_with(p))
        {
            return Err(invalid_path("UNC and device paths are not supported"));
        }
        let b = raw.as_bytes();
        if !(b.len() >= 4
            && b[0].is_ascii_alphabetic()
            && b[1] == b':'
            && matches!(b[2], b'\\' | b'/'))
        {
            return Err(invalid_path("must be an absolute Windows drive path"));
        }
        if raw.ends_with(['\\', '/']) || raw.ends_with(r"\.") || raw.ends_with("/.") {
            return Err(invalid_path("must point to a file, not a directory"));
        }
        let mut out = String::with_capacity(raw.len());
        out.push_str(&raw[..2]);
        let mut parts = 0usize;
        for seg in raw[3..].split(['\\', '/']) {
            if seg.is_empty() || seg == "." {
                continue;
            }
            if seg == ".." {
                return Err(invalid_path("must not contain '..' segments"));
            }
            validate_segment_chars(seg)?;
            out.push('\\');
            out.push_str(seg);
            parts += 1;
        }
        if parts == 0 {
            return Err(invalid_path("must point to a file, not a drive root"));
        }
        out
    };

    if normalized.encode_utf16().count() > MAX_EXE_PATH_UTF16 {
        return Err(ProtocolRegError::InvalidExePath(format!(
            "exceeds {MAX_EXE_PATH_UTF16} UTF-16 code units"
        )));
    }
    Ok(normalized)
}

#[cfg(any(windows, test))]
fn path_to_validated_exe(path: &Path) -> Result<String, ProtocolRegError> {
    validate_exe_path(path.to_str().ok_or_else(|| invalid_path("invalid UTF-8"))?)
}

/// Extracts the leading executable token from a Windows `shell\open\command` string.
#[cfg(any(windows, test))]
pub(crate) fn extract_command_exe(command_line: &str) -> Option<&str> {
    let trimmed = command_line.trim();
    if let Some(rest) = trimmed.strip_prefix('"') {
        let end = rest.find('"')?;
        (end > 0).then_some(&rest[..end])
    } else {
        let end = trimmed.find([' ', '\t']).unwrap_or(trimmed.len());
        (end > 0).then_some(&trimmed[..end])
    }
}

#[cfg(any(windows, test))]
fn is_wings_exe_basename(normalized_exe: &str) -> bool {
    normalized_exe
        .rsplit('\\')
        .next()
        .is_some_and(|name| name.eq_ignore_ascii_case(WINGS_EXE_NAME))
}

/// Classifies whether an existing `HKCU\Software\Classes\hermes` key belongs to
/// `target_exe`, another marked Hermes Wings copy (or incomplete write), or another app.
///
/// Inspects `shell\open\command` even when `RegisteredBy == HermesWings` so a stale
/// marker left behind after another app overwrote the command never grants ownership.
#[cfg(any(windows, test))]
pub(crate) fn classify_existing(existing: &ExistingHandler, target_exe: &str) -> HandlerOwnership {
    let marker_is_wings =
        matches!(&existing.registered_by, RegistryValue::String(v) if v == OWNER_MARKER_DATA);
    if !marker_is_wings && !matches!(&existing.registered_by, RegistryValue::Missing) {
        return HandlerOwnership::OtherApp;
    }
    match &existing.command {
        RegistryValue::String(cmd) => {
            let Some(norm) = extract_command_exe(cmd).and_then(|p| validate_exe_path(p).ok())
            else {
                return HandlerOwnership::OtherApp;
            };
            if norm.eq_ignore_ascii_case(target_exe) {
                HandlerOwnership::ThisExe
            } else if marker_is_wings && is_wings_exe_basename(&norm) {
                HandlerOwnership::OtherWingsOrIncomplete
            } else {
                HandlerOwnership::OtherApp
            }
        }
        RegistryValue::Missing if marker_is_wings => HandlerOwnership::OtherWingsOrIncomplete,
        RegistryValue::Missing | RegistryValue::Other => HandlerOwnership::OtherApp,
    }
}

#[cfg(any(windows, test))]
pub(crate) fn register_with<B: RegistryBackend>(
    backend: &mut B,
    exe_path: &Path,
    force: bool,
) -> Result<ProtocolRegOutcome, ProtocolRegError> {
    let exe = path_to_validated_exe(exe_path)?;
    let command = format_command_line(&exe);
    let Some(existing) = backend.read_existing()? else {
        backend.write_entries(&exe)?;
        return Ok(ProtocolRegOutcome::Registered { command });
    };
    let forced = match classify_existing(&existing, &exe) {
        HandlerOwnership::ThisExe | HandlerOwnership::OtherWingsOrIncomplete => false,
        HandlerOwnership::OtherApp if force => true,
        HandlerOwnership::OtherApp => {
            return Err(ProtocolRegError::OwnedByOther(existing.command_display()));
        }
    };
    backend.write_entries(&exe)?;
    Ok(ProtocolRegOutcome::Updated { command, forced })
}

#[cfg(any(windows, test))]
pub(crate) fn unregister_with<B: RegistryBackend>(
    backend: &mut B,
    exe_path: &Path,
) -> Result<ProtocolUnregOutcome, ProtocolRegError> {
    let exe = path_to_validated_exe(exe_path)?;
    let Some(existing) = backend.read_existing()? else {
        return Ok(ProtocolUnregOutcome::NotRegistered);
    };
    if classify_existing(&existing, &exe) == HandlerOwnership::ThisExe {
        backend.delete_tree()?;
        Ok(ProtocolUnregOutcome::Unregistered)
    } else {
        Err(ProtocolRegError::OwnedByOther(existing.command_display()))
    }
}

/// Encodes UTF-16 code units as little-endian bytes (`wide.len() * 2`).
#[cfg(any(windows, test))]
pub(crate) fn encode_utf16le_bytes(wide: &[u16]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(wide.len().saturating_mul(2));
    for unit in wide {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    bytes
}

/// Decodes UTF-16LE registry bytes up to the first NUL unit (`None` on odd length or lone surrogate).
#[cfg(any(windows, test))]
pub(crate) fn decode_reg_utf16le(bytes: &[u8]) -> Option<String> {
    let (chunks, remainder) = bytes.as_chunks::<2>();
    if !remainder.is_empty() {
        return None;
    }
    let mut units = Vec::with_capacity(chunks.len());
    for &chunk in chunks {
        let unit = u16::from_le_bytes(chunk);
        if unit == 0 {
            break;
        }
        units.push(unit);
    }
    String::from_utf16(&units).ok()
}

#[cfg(windows)]
mod win_reg {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;

    use windows::Win32::Foundation::{
        ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_SUCCESS, WIN32_ERROR,
    };
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_EXPAND_SZ, REG_OPTION_NON_VOLATILE,
        REG_SZ, REG_VALUE_TYPE, RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegOpenKeyExW,
        RegQueryValueExW, RegSetValueExW,
    };
    use windows::core::PCWSTR;

    use super::{
        COMMAND_REL_SUBKEY, ExistingHandler, MAX_QUERY_RETRIES, MAX_REG_STRING_BYTES,
        OWNER_MARKER_DATA, OWNER_MARKER_VALUE, PROTOCOL_COMMAND_SUBKEY, PROTOCOL_DISPLAY_NAME,
        PROTOCOL_ICON_SUBKEY, PROTOCOL_REG_SUBKEY, ProtocolRegError, RegistryBackend,
        RegistryValue, URL_PROTOCOL_VALUE, decode_reg_utf16le, encode_utf16le_bytes,
        format_command_line, format_icon_location, invalid_path,
    };

    pub(super) struct WindowsRegistry;

    struct OwnedHKey(HKEY);

    impl Drop for OwnedHKey {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                // SAFETY: `self.0` came from a successful `RegOpenKeyExW`/`RegCreateKeyExW`
                // and is uniquely owned by `OwnedHKey`, so `RegCloseKey` runs once.
                let _ = unsafe { RegCloseKey(self.0) };
            }
        }
    }

    fn reg_err(operation: &'static str, subkey: &str, status: WIN32_ERROR) -> ProtocolRegError {
        ProtocolRegError::Registry {
            operation,
            subkey: subkey.to_owned(),
            code: status.0,
        }
    }

    fn encode_wide_nul_os(value: &OsStr) -> Result<Vec<u16>, ProtocolRegError> {
        let wide: Vec<u16> = value.encode_wide().chain(Some(0)).collect();
        if wide[..wide.len().saturating_sub(1)].contains(&0) {
            return Err(invalid_path("registry value contains interior NUL"));
        }
        Ok(wide)
    }

    fn optional_name_wide(name: &str) -> Result<Option<Vec<u16>>, ProtocolRegError> {
        if name.is_empty() {
            Ok(None)
        } else {
            Ok(Some(encode_wide_nul_os(OsStr::new(name))?))
        }
    }

    fn as_pcwstr(wide: Option<&[u16]>) -> PCWSTR {
        wide.map_or_else(PCWSTR::null, |buf| PCWSTR::from_raw(buf.as_ptr()))
    }

    fn open_read(
        parent: HKEY,
        subkey: &str,
        display_subkey: &str,
    ) -> Result<Option<OwnedHKey>, ProtocolRegError> {
        let wide = encode_wide_nul_os(OsStr::new(subkey))?;
        let mut raw = HKEY::default();
        // SAFETY: `parent` is predefined or live, `wide` is a live NUL-terminated UTF-16
        // buffer, and `&raw mut raw` is a valid aligned out-pointer.
        let status = unsafe {
            RegOpenKeyExW(
                parent,
                PCWSTR::from_raw(wide.as_ptr()),
                None,
                KEY_READ,
                &raw mut raw,
            )
        };
        if status == ERROR_FILE_NOT_FOUND {
            Ok(None)
        } else if status == ERROR_SUCCESS && !raw.is_invalid() {
            Ok(Some(OwnedHKey(raw)))
        } else {
            Err(reg_err("RegOpenKeyExW", display_subkey, status))
        }
    }

    fn create_write(subkey: &str) -> Result<OwnedHKey, ProtocolRegError> {
        let wide = encode_wide_nul_os(OsStr::new(subkey))?;
        let mut raw = HKEY::default();
        // SAFETY: `HKEY_CURRENT_USER` is predefined, `wide` is a live NUL-terminated
        // UTF-16 buffer, `PCWSTR::null()` omits `lpClass`, and `&raw mut raw` is valid.
        let status = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR::from_raw(wide.as_ptr()),
                None,
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_WRITE,
                None,
                &raw mut raw,
                None,
            )
        };
        if status == ERROR_SUCCESS && !raw.is_invalid() {
            Ok(OwnedHKey(raw))
        } else {
            Err(reg_err("RegCreateKeyExW", subkey, status))
        }
    }

    fn is_allowed_type(ty: REG_VALUE_TYPE, allow_expand_sz: bool) -> bool {
        ty == REG_SZ || (allow_expand_sz && ty == REG_EXPAND_SZ)
    }

    fn query_string(
        key: &OwnedHKey,
        display_subkey: &str,
        value_name: &str,
        allow_expand_sz: bool,
    ) -> Result<RegistryValue, ProtocolRegError> {
        let name_wide = optional_name_wide(value_name)?;
        let name_ptr = as_pcwstr(name_wide.as_deref());
        let (mut value_type, mut byte_len, mut buf) = (REG_VALUE_TYPE::default(), 0u32, Vec::new());

        for attempt in 0..=MAX_QUERY_RETRIES {
            let data_ptr = if attempt == 0 {
                None
            } else {
                let Ok(len) = usize::try_from(byte_len) else {
                    return Ok(RegistryValue::Other);
                };
                if len == 0 {
                    return Ok(RegistryValue::String(String::new()));
                }
                if len > MAX_REG_STRING_BYTES {
                    return Ok(RegistryValue::Other);
                }
                buf.resize(len, 0);
                Some(buf.as_mut_ptr())
            };
            // SAFETY: `key.0` is a live `KEY_READ` handle, `name_ptr` is null or backed by
            // `name_wide`, `data_ptr` is null (size probe) or points to `buf` of length
            // `byte_len`, and `value_type`/`byte_len` are valid aligned out-pointers.
            let status = unsafe {
                RegQueryValueExW(
                    key.0,
                    name_ptr,
                    None,
                    Some(&raw mut value_type),
                    data_ptr,
                    Some(&raw mut byte_len),
                )
            };
            if status == ERROR_FILE_NOT_FOUND {
                return Ok(RegistryValue::Missing);
            }
            if status == ERROR_MORE_DATA && attempt > 0 {
                continue;
            }
            if status != ERROR_SUCCESS {
                return Err(reg_err("RegQueryValueExW", display_subkey, status));
            }
            if !is_allowed_type(value_type, allow_expand_sz) {
                return Ok(RegistryValue::Other);
            }
            if attempt > 0 {
                let n = usize::try_from(byte_len)
                    .unwrap_or(buf.len())
                    .min(buf.len());
                return Ok(decode_reg_utf16le(&buf[..n])
                    .map_or(RegistryValue::Other, RegistryValue::String));
            }
        }
        Err(reg_err("RegQueryValueExW", display_subkey, ERROR_MORE_DATA))
    }

    fn set_reg_sz(
        key: &OwnedHKey,
        display_subkey: &str,
        value_name: &str,
        value: &str,
    ) -> Result<(), ProtocolRegError> {
        let name_wide = optional_name_wide(value_name)?;
        let name_ptr = as_pcwstr(name_wide.as_deref());
        let value_wide = encode_wide_nul_os(OsStr::new(value))?;
        let bytes = encode_utf16le_bytes(&value_wide);
        if u32::try_from(bytes.len()).is_err() {
            return Err(invalid_path("registry value exceeds Win32 byte limit"));
        }
        // SAFETY: `key.0` is a live `KEY_WRITE` handle, `name_ptr` is null or backed by
        // `name_wide`, and `bytes` holds `value_wide.len() * 2` NUL-terminated UTF-16LE
        // bytes alive for the duration of `RegSetValueExW`.
        let status = unsafe { RegSetValueExW(key.0, name_ptr, None, REG_SZ, Some(&bytes)) };
        if status == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(reg_err("RegSetValueExW", display_subkey, status))
        }
    }

    impl RegistryBackend for WindowsRegistry {
        fn read_existing(&self) -> Result<Option<ExistingHandler>, ProtocolRegError> {
            let Some(root) =
                open_read(HKEY_CURRENT_USER, PROTOCOL_REG_SUBKEY, PROTOCOL_REG_SUBKEY)?
            else {
                return Ok(None);
            };
            let registered_by =
                query_string(&root, PROTOCOL_REG_SUBKEY, OWNER_MARKER_VALUE, false)?;
            let command = match open_read(root.0, COMMAND_REL_SUBKEY, PROTOCOL_COMMAND_SUBKEY)? {
                Some(cmd_key) => query_string(&cmd_key, PROTOCOL_COMMAND_SUBKEY, "", true)?,
                None => RegistryValue::Missing,
            };
            Ok(Some(ExistingHandler {
                registered_by,
                command,
            }))
        }

        fn write_entries(&mut self, validated_exe: &str) -> Result<(), ProtocolRegError> {
            let root = create_write(PROTOCOL_REG_SUBKEY)?;
            set_reg_sz(&root, PROTOCOL_REG_SUBKEY, "", PROTOCOL_DISPLAY_NAME)?;
            set_reg_sz(&root, PROTOCOL_REG_SUBKEY, URL_PROTOCOL_VALUE, "")?;
            set_reg_sz(
                &root,
                PROTOCOL_REG_SUBKEY,
                OWNER_MARKER_VALUE,
                OWNER_MARKER_DATA,
            )?;
            let icon = create_write(PROTOCOL_ICON_SUBKEY)?;
            set_reg_sz(
                &icon,
                PROTOCOL_ICON_SUBKEY,
                "",
                &format_icon_location(validated_exe),
            )?;
            let cmd = create_write(PROTOCOL_COMMAND_SUBKEY)?;
            set_reg_sz(
                &cmd,
                PROTOCOL_COMMAND_SUBKEY,
                "",
                &format_command_line(validated_exe),
            )?;
            Ok(())
        }

        fn delete_tree(&mut self) -> Result<(), ProtocolRegError> {
            let wide = encode_wide_nul_os(OsStr::new(PROTOCOL_REG_SUBKEY))?;
            let subkey = PCWSTR::from_raw(wide.as_ptr());
            // SAFETY: `HKEY_CURRENT_USER` is predefined and `subkey` points to `wide`,
            // a live, non-empty, NUL-terminated UTF-16 buffer for `Software\Classes\hermes`.
            let status = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, subkey) };
            if status == ERROR_SUCCESS || status == ERROR_FILE_NOT_FOUND {
                Ok(())
            } else {
                Err(reg_err("RegDeleteTreeW", PROTOCOL_REG_SUBKEY, status))
            }
        }
    }
}

#[cfg(test)]
#[path = "protocol_tests.rs"]
mod tests;
