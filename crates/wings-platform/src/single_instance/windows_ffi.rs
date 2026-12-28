//! Win32 FFI bindings, constants, and RAII wrappers for Windows single-instance locking.

use super::{encode_wide_nul, is_valid_sid_string, owner_only_sddl};
use std::{
    cell::RefCell,
    collections::HashSet,
    ffi::c_void,
    io,
    marker::PhantomData,
    ptr::{null, null_mut},
    time::Duration,
};

pub(super) type Handle = *mut c_void;

pub(super) const IO_TIMEOUT: Duration = Duration::from_secs(2);
pub(super) const SEND_TIMEOUT: Duration = Duration::from_secs(5);
pub(super) const RETRY_PAUSE: Duration = Duration::from_millis(50);
pub(super) const CONNECT_ATTEMPTS: u32 = 40;
pub(super) const PIPE_IN_BUFFER: u32 = (super::super::MAX_HANDOFF_BYTES + 1024) as u32;

/// `PIPE_ACCESS_INBOUND | FILE_FLAG_FIRST_PIPE_INSTANCE | FILE_FLAG_OVERLAPPED`.
pub(super) const PIPE_OPEN_MODE: u32 = 0x0000_0001 | 0x0008_0000 | 0x4000_0000;
/// `PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS`.
pub(super) const PIPE_MODE: u32 = 0x0000_0008;
/// Specific write access needed to send bytes without requesting `FILE_APPEND_DATA`.
pub(super) const FILE_WRITE_DATA: u32 = 0x0002;
/// Standard access right required to query owner SID via `GetSecurityInfo`.
pub(super) const READ_CONTROL: u32 = 0x0002_0000;
const SECURITY_SQOS_PRESENT: u32 = 0x0010_0000;
const SECURITY_ANONYMOUS: u32 = 0;
/// Client impersonation QoS passed to `OpenOptionsExt::security_qos_flags`.
pub(super) const CLIENT_SQOS: u32 = SECURITY_SQOS_PRESENT | SECURITY_ANONYMOUS;

pub(super) const SE_KERNEL_OBJECT: i32 = 6;
pub(super) const OWNER_SECURITY_INFORMATION: u32 = 1;
pub(super) const ERROR_SUCCESS: u32 = 0;

pub(super) const ERR_FILE_NOT_FOUND: u32 = 2;
pub(super) const ERR_BROKEN_PIPE: u32 = 109;
pub(super) const ERR_INSUFFICIENT_BUFFER: u32 = 122;
pub(super) const ERR_ALREADY_EXISTS: u32 = 183;
pub(super) const ERR_PIPE_BUSY: u32 = 231;

pub(super) const WAIT_OBJECT_0: u32 = 0;
pub(super) const WAIT_ABANDONED: u32 = 0x0000_0080;
pub(super) const INFINITE: u32 = 0xFFFF_FFFF;
pub(super) const INVALID_HANDLE: Handle = -1isize as Handle;

const TOKEN_QUERY: u32 = 0x0008;
const TOKEN_USER_CLASS: u32 = 1;
const SDDL_REVISION_1: u32 = 1;

#[repr(C)]
pub(super) struct SecurityAttributes {
    _n_length: u32,
    _sd: Handle,
    _inherit: i32,
}

#[repr(C)]
pub(super) struct Overlapped {
    _internal: usize,
    _internal_high: usize,
    _off: u32,
    _off_hi: u32,
    _h_event: Handle,
}

#[repr(C)]
struct TokenUser {
    sid: Handle,
    _attrs: u32,
}

#[link(name = "kernel32")]
// SAFETY: Declarations match standard Win32 kernel32 ABIs in `windows-sys`.
unsafe extern "system" {
    pub(super) fn GetLastError() -> u32;
    pub(super) fn GetCurrentProcess() -> Handle;
    pub(super) fn GetCurrentProcessId() -> u32;
    pub(super) fn ProcessIdToSessionId(process_id: u32, session_id: *mut u32) -> i32;
    pub(super) fn CloseHandle(h: Handle) -> i32;
    pub(super) fn LocalFree(p: Handle) -> Handle;
    pub(super) fn CreateMutexW(
        sa: *const SecurityAttributes,
        owner: i32,
        name: *const u16,
    ) -> Handle;
    pub(super) fn ReleaseMutex(h: Handle) -> i32;
    pub(super) fn CreateEventW(
        sa: *const c_void,
        manual: i32,
        init: i32,
        name: *const u16,
    ) -> Handle;
    pub(super) fn SetEvent(h: Handle) -> i32;
    pub(super) fn ResetEvent(h: Handle) -> i32;
    pub(super) fn WaitForSingleObject(h: Handle, ms: u32) -> u32;
    pub(super) fn WaitForMultipleObjects(n: u32, hs: *const Handle, all: i32, ms: u32) -> u32;
    pub(super) fn CreateNamedPipeW(
        name: *const u16,
        open: u32,
        mode: u32,
        max_inst: u32,
        out_sz: u32,
        in_sz: u32,
        timeout: u32,
        sa: *const SecurityAttributes,
    ) -> Handle;
    pub(super) fn ConnectNamedPipe(h: Handle, ov: *mut Overlapped) -> i32;
    pub(super) fn DisconnectNamedPipe(h: Handle) -> i32;
    pub(super) fn WaitNamedPipeW(name: *const u16, ms: u32) -> i32;
    pub(super) fn GetNamedPipeServerSessionId(pipe: Handle, server_session_id: *mut u32) -> i32;
    pub(super) fn ReadFile(
        h: Handle,
        buf: *mut c_void,
        len: u32,
        read: *mut u32,
        ov: *mut Overlapped,
    ) -> i32;
    pub(super) fn CancelIoEx(h: Handle, ov: *const Overlapped) -> i32;
    pub(super) fn GetOverlappedResult(
        h: Handle,
        ov: *const Overlapped,
        xfer: *mut u32,
        wait: i32,
    ) -> i32;
}

#[link(name = "advapi32")]
// SAFETY: Declarations match standard Win32 advapi32 security ABIs in `windows-sys`.
unsafe extern "system" {
    pub(super) fn OpenProcessToken(proc: Handle, access: u32, token: *mut Handle) -> i32;
    pub(super) fn GetTokenInformation(
        tok: Handle,
        cls: u32,
        info: *mut c_void,
        len: u32,
        ret: *mut u32,
    ) -> i32;
    pub(super) fn ConvertSidToStringSidW(sid: *const c_void, out: *mut *mut u16) -> i32;
    pub(super) fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
        s: *const u16,
        rev: u32,
        sd: *mut Handle,
        sz: *mut u32,
    ) -> i32;
    pub(super) fn EqualSid(sid1: *const c_void, sid2: *const c_void) -> i32;
    pub(super) fn GetSecurityInfo(
        handle: Handle,
        object_type: i32,
        security_info: u32,
        owner_sid: *mut Handle,
        group_sid: *mut Handle,
        dacl: *mut Handle,
        sacl: *mut Handle,
        security_descriptor: *mut Handle,
    ) -> u32;
}

pub(super) fn last_err() -> u32 {
    // SAFETY: Reads the calling thread's Win32 last-error slot.
    unsafe { GetLastError() }
}

pub(super) fn chk(ok: i32) -> io::Result<()> {
    (ok != 0).then_some(()).ok_or_else(io::Error::last_os_error)
}

pub(super) fn overlapped(h_event: Handle) -> Overlapped {
    Overlapped {
        _internal: 0,
        _internal_high: 0,
        _off: 0,
        _off_hi: 0,
        _h_event: h_event,
    }
}

pub(super) struct OwnedHandle(pub(super) Handle);

// SAFETY: Win32 pipe/event handles are process-wide tokens safely moved across threads.
unsafe impl Send for OwnedHandle {}
// SAFETY: Shared handles only receive thread-safe wait/signal calls; closed once in Drop.
unsafe impl Sync for OwnedHandle {}

impl OwnedHandle {
    pub(super) fn check(raw: Handle, reject_invalid: bool) -> io::Result<Self> {
        let bad = raw.is_null() || (reject_invalid && raw == INVALID_HANDLE);
        (!bad)
            .then_some(Self(raw))
            .ok_or_else(io::Error::last_os_error)
    }
}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        // SAFETY: `self.0` is an exclusively owned valid Win32 kernel handle.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

pub(super) struct LocalMem(pub(super) Handle);

impl LocalMem {
    pub(super) fn non_null(p: Handle) -> io::Result<Self> {
        (!p.is_null())
            .then_some(Self(p))
            .ok_or_else(io::Error::last_os_error)
    }
}

impl Drop for LocalMem {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` was allocated by a Win32 API requiring `LocalFree`.
            let _ = unsafe { LocalFree(self.0) };
        }
    }
}

thread_local! {
    static HELD_MUTEXES: RefCell<HashSet<String>> = RefCell::new(HashSet::new());
}

/// Thread-affine owner of a Win32 mutex; `!Send` and `!Sync` so `ReleaseMutex` runs on the
/// acquiring thread, with per-thread tracking to reject recursive re-acquisition.
pub(super) struct MutexHandle {
    handle: OwnedHandle,
    name: String,
    _not_send: PhantomData<*const ()>,
}

impl MutexHandle {
    pub(super) fn is_held_here(name: &str) -> bool {
        HELD_MUTEXES.with(|held| held.borrow().contains(name))
    }

    pub(super) fn new(handle: OwnedHandle, name: String) -> Self {
        HELD_MUTEXES.with(|held| {
            held.borrow_mut().insert(name.clone());
        });
        Self {
            handle,
            name,
            _not_send: PhantomData,
        }
    }
}

impl Drop for MutexHandle {
    fn drop(&mut self) {
        let _ = HELD_MUTEXES.try_with(|held| held.borrow_mut().remove(&self.name));
        // SAFETY: `MutexHandle` is `!Send`, so `ReleaseMutex` runs on the owning thread before
        // `OwnedHandle::drop` closes the handle.
        let _ = unsafe { ReleaseMutex(self.handle.0) };
    }
}

pub(super) fn manual_event() -> io::Result<OwnedHandle> {
    // SAFETY: Unnamed manual-reset initially non-signaled event with default security.
    let raw = unsafe { CreateEventW(null(), 1, 0, null()) };
    OwnedHandle::check(raw, false)
}

fn current_session_id() -> io::Result<u32> {
    let mut session_id = 0u32;
    let sp = &raw mut session_id;
    // SAFETY: `GetCurrentProcessId` always returns a valid PID; `sp` is writable.
    let ok = unsafe { ProcessIdToSessionId(GetCurrentProcessId(), sp) };
    chk(ok)?;
    Ok(session_id)
}

pub(super) struct OwnerSecurity {
    sd: LocalMem,
    token_buf: Vec<usize>,
    sid_offset: usize,
    sid_string: String,
    session_id: u32,
}

impl OwnerSecurity {
    pub(super) fn current_user() -> io::Result<Self> {
        let session_id = current_session_id()?;
        let mut raw_tok = null_mut();
        let tp = &raw mut raw_tok;
        // SAFETY: `GetCurrentProcess` returns a pseudo-handle; `tp` is writable.
        let opened = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, tp) };
        chk(opened)?;
        let tok = OwnedHandle::check(raw_tok, false)?;
        let mut needed = 0u32;
        let np = &raw mut needed;
        // SAFETY: Sizing query writes the required byte count into `needed`.
        let _ = unsafe { GetTokenInformation(tok.0, TOKEN_USER_CLASS, null_mut(), 0, np) };
        let err = last_err();
        if err != ERR_INSUFFICIENT_BUFFER || needed == 0 {
            return Err(io::Error::from_raw_os_error(err as i32));
        }
        let mut token_buf = vec![0usize; (needed as usize).div_ceil(size_of::<usize>()).max(1)];
        let cap = u32::try_from(token_buf.len() * size_of::<usize>())
            .map_err(|_| io::Error::other("token buffer size overflow"))?;
        let bp = token_buf.as_mut_ptr().cast();
        // SAFETY: `token_buf` is `usize`-aligned and writable for `cap` bytes.
        let fetched = unsafe { GetTokenInformation(tok.0, TOKEN_USER_CLASS, bp, cap, np) };
        chk(fetched)?;
        if (needed as usize) < size_of::<TokenUser>() || needed > cap {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "short token"));
        }
        // SAFETY: `token_buf` holds an initialized, `usize`-aligned `TokenUser`.
        let sid_ptr = unsafe { (*token_buf.as_ptr().cast::<TokenUser>()).sid };
        let base = token_buf.as_ptr() as usize;
        let valid_end = base
            .checked_add(needed as usize)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "token range overflow"))?;
        let addr = sid_ptr as usize;
        if sid_ptr.is_null() || addr < base || addr >= valid_end {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid SID"));
        }
        let sid_offset = addr - base;
        let mut wide_sid = null_mut();
        // SAFETY: `sid_ptr` points inside live `token_buf`; `wide_sid` gets a `LocalFree` buffer.
        let converted = unsafe { ConvertSidToStringSidW(sid_ptr.cast_const(), &raw mut wide_sid) };
        chk(converted)?;
        let _sid_mem = LocalMem::non_null(wide_sid.cast())?;
        let mut len = 0usize;
        // SAFETY: `ConvertSidToStringSidW` returns a NUL-terminated UTF-16 string.
        while unsafe { *wide_sid.add(len) } != 0 {
            len += 1;
        }
        // SAFETY: `wide_sid` is valid and immutable for `len` `u16` elements.
        let slice = unsafe { std::slice::from_raw_parts(wide_sid, len) };
        let sid_string = String::from_utf16_lossy(slice);
        if !is_valid_sid_string(&sid_string) {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid SID"));
        }
        // Stamp `TokenUser` explicitly as owner so elevated Administrator tokens do not default
        // to `BUILTIN\Administrators` (`S-1-5-32-544`) and fail `EqualSid` in `verify_pipe_peer`.
        let sddl = encode_wide_nul(&owner_only_sddl(&sid_string))?;
        let (mut sd, sp) = (null_mut(), sddl.as_ptr());
        let sdp = &raw mut sd;
        // SAFETY: `sp` is NUL-terminated UTF-16; `sdp` receives a `LocalFree` descriptor.
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sp,
                SDDL_REVISION_1,
                sdp,
                null_mut(),
            )
        };
        chk(ok)?;
        Ok(Self {
            sd: LocalMem::non_null(sd)?,
            token_buf,
            sid_offset,
            sid_string,
            session_id,
        })
    }

    pub(super) fn attrs(&self) -> SecurityAttributes {
        SecurityAttributes {
            _n_length: size_of::<SecurityAttributes>() as u32,
            _sd: self.sd.0,
            _inherit: 0,
        }
    }

    pub(super) fn sid_ptr(&self) -> *const c_void {
        // SAFETY: `sid_offset` was bounds-checked against `self.token_buf` during construction
        // and `self.token_buf` is never mutated or reallocated afterward.
        unsafe { self.token_buf.as_ptr().cast::<u8>().add(self.sid_offset) }.cast()
    }

    pub(super) fn session_id(&self) -> u32 {
        self.session_id
    }

    pub(super) fn user_scope(&self) -> String {
        format!("{}:{}", self.sid_string, self.session_id)
    }
}
