//! Windows Recycle Bin implementation backed by Win32 `IFileOperation`.
//!
//! Guards against silent permanent deletion by:
//! 1. Requiring `GetDriveTypeW(root) == DRIVE_FIXED` before initializing COM.
//! 2. Passing `FOFX_ADDUNDORECORD | FOFX_RECYCLEONDELETE | FOF_NO_UI | FOF_NOCONFIRMATION | FOFX_EARLYFAILURE`
//!    (plus `FOF_NORECURSEREPARSE | FOF_NO_CONNECTED_ELEMENTS`) to `IFileOperation::SetOperationFlags`
//!    (`FOFX_RECYCLEONDELETE` requires Windows 8+).
//! 3. Advising an `IFileOperationProgressSink` that aborts in `PreDeleteItem` unless
//!    `TSF_DELETE_RECYCLE_IF_POSSIBLE` is set and in `PostDeleteItem` if a successful delete
//!    produced no Recycle Bin item.
//! 4. Checking both `PerformOperations` and `GetAnyOperationsAborted`.

use core::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use windows::Win32::Foundation::{
    E_ABORT, E_INVALIDARG, E_NOINTERFACE, E_POINTER, RPC_E_CHANGED_MODE, S_FALSE, S_OK,
};
use windows::Win32::Storage::FileSystem::GetDriveTypeW;
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance, CoInitializeEx,
    CoUninitialize,
};
use windows::Win32::UI::Shell::{
    FOF_NO_CONNECTED_ELEMENTS, FOF_NO_UI, FOF_NOCONFIRMATION, FOF_NORECURSEREPARSE,
    FOFX_ADDUNDORECORD, FOFX_EARLYFAILURE, FOFX_RECYCLEONDELETE, FileOperation, IFileOperation,
    IFileOperationProgressSink, IFileOperationProgressSink_Vtbl, IShellItem,
    SHCreateItemFromParsingName, TSF_DELETE_RECYCLE_IF_POSSIBLE,
};
use windows::core::{BOOL, Error, GUID, HRESULT, IUnknown, IUnknown_Vtbl, Interface, PCWSTR};

use super::{TrashError, drive_root_for_path, encode_windows_trash_path};

/// Win32 `DRIVE_FIXED` (`3`) from `GetDriveTypeW` (matches
/// `windows::Win32::System::WindowsProgramming::DRIVE_FIXED` without enabling that extra feature).
const DRIVE_FIXED: u32 = 3;

const _: () = assert!(TSF_DELETE_RECYCLE_IF_POSSIBLE.0 >= 0);
const RECYCLE_IF_POSSIBLE: u32 = TSF_DELETE_RECYCLE_IF_POSSIBLE.0 as u32;

/// Immutable, stateless COM sink enforcing that `IFileOperation` only recycles items.
#[repr(C)]
struct RecycleOnlySink {
    vtable: *const IFileOperationProgressSink_Vtbl,
}

// SAFETY: `RecycleOnlySink` holds only a pointer to an immutable static COM vtable and contains
// no mutable or thread-affine state; `AddRef` and `Release` are stateless no-ops.
unsafe impl Sync for RecycleOnlySink {}

static RECYCLE_ONLY_SINK_VTABLE: IFileOperationProgressSink_Vtbl =
    IFileOperationProgressSink_Vtbl {
        base__: IUnknown_Vtbl {
            QueryInterface: sink_query_interface,
            AddRef: sink_add_ref_or_release,
            Release: sink_add_ref_or_release,
        },
        StartOperations: sink_ok_0,
        FinishOperations: sink_ok_hr,
        PreRenameItem: sink_ok_item_str,
        PostRenameItem: sink_ok_post_rename,
        PreMoveItem: sink_ok_pre_move_copy,
        PostMoveItem: sink_ok_post_move_copy,
        PreCopyItem: sink_ok_pre_move_copy,
        PostCopyItem: sink_ok_post_move_copy,
        PreDeleteItem: sink_pre_delete,
        PostDeleteItem: sink_post_delete,
        PreNewItem: sink_ok_item_str,
        PostNewItem: sink_ok_post_new,
        UpdateProgress: sink_ok_progress,
        ResetTimer: sink_ok_0,
        PauseTimer: sink_ok_0,
        ResumeTimer: sink_ok_0,
    };

static RECYCLE_ONLY_SINK: RecycleOnlySink = RecycleOnlySink {
    vtable: &raw const RECYCLE_ONLY_SINK_VTABLE,
};

// SAFETY: COM `IUnknown::QueryInterface` ABI; `iid` and `out` are checked for null before access.
unsafe extern "system" fn sink_query_interface(
    this: *mut c_void,
    iid: *const GUID,
    out: *mut *mut c_void,
) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    // SAFETY: `out` is a non-null writable out-pointer per COM `QueryInterface` contract.
    unsafe { *out = core::ptr::null_mut() };
    if iid.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: `iid` is a non-null pointer to a valid `GUID` per COM `QueryInterface` contract.
    let requested = unsafe { *iid };
    if requested == IUnknown::IID || requested == IFileOperationProgressSink::IID {
        // SAFETY: `out` is valid and `this` points to the immortal static `RECYCLE_ONLY_SINK`.
        unsafe { *out = this };
        S_OK
    } else {
        E_NOINTERFACE
    }
}

// SAFETY: COM `IUnknown::AddRef`/`Release` ABI for an immortal static object with no refcount.
unsafe extern "system" fn sink_add_ref_or_release(_this: *mut c_void) -> u32 {
    1
}

// SAFETY: COM `IFileOperationProgressSink` no-op callback ABI; `this` is unused.
unsafe extern "system" fn sink_ok_0(_this: *mut c_void) -> HRESULT {
    S_OK
}

// SAFETY: COM `IFileOperationProgressSink::FinishOperations` no-op ABI; `this` is unused.
unsafe extern "system" fn sink_ok_hr(_this: *mut c_void, _hr: HRESULT) -> HRESULT {
    S_OK
}

// SAFETY: COM `IFileOperationProgressSink` no-op callback ABI; pointer arguments are unused.
unsafe extern "system" fn sink_ok_item_str(
    _this: *mut c_void,
    _flags: u32,
    _item: *mut c_void,
    _name: PCWSTR,
) -> HRESULT {
    S_OK
}

// SAFETY: COM `IFileOperationProgressSink::PostRenameItem` no-op ABI; pointers are unused.
unsafe extern "system" fn sink_ok_post_rename(
    _this: *mut c_void,
    _flags: u32,
    _item: *mut c_void,
    _name: PCWSTR,
    _hr: HRESULT,
    _created: *mut c_void,
) -> HRESULT {
    S_OK
}

// SAFETY: COM `IFileOperationProgressSink` no-op callback ABI; pointer arguments are unused.
unsafe extern "system" fn sink_ok_pre_move_copy(
    _this: *mut c_void,
    _flags: u32,
    _item: *mut c_void,
    _dest: *mut c_void,
    _name: PCWSTR,
) -> HRESULT {
    S_OK
}

// SAFETY: COM `IFileOperationProgressSink` no-op callback ABI; pointer arguments are unused.
unsafe extern "system" fn sink_ok_post_move_copy(
    _this: *mut c_void,
    _flags: u32,
    _item: *mut c_void,
    _dest: *mut c_void,
    _name: PCWSTR,
    _hr: HRESULT,
    _created: *mut c_void,
) -> HRESULT {
    S_OK
}

// SAFETY: COM `IFileOperationProgressSink::PreDeleteItem` ABI; pointer arguments are unused.
unsafe extern "system" fn sink_pre_delete(
    _this: *mut c_void,
    flags: u32,
    _item: *mut c_void,
) -> HRESULT {
    if (flags & RECYCLE_IF_POSSIBLE) == 0 {
        E_ABORT
    } else {
        S_OK
    }
}

// SAFETY: COM `IFileOperationProgressSink::PostDeleteItem` ABI; pointers are not dereferenced.
unsafe extern "system" fn sink_post_delete(
    _this: *mut c_void,
    _flags: u32,
    _item: *mut c_void,
    hr_delete: HRESULT,
    newly_created: *mut c_void,
) -> HRESULT {
    if hr_delete.is_ok() && newly_created.is_null() {
        E_ABORT
    } else {
        S_OK
    }
}

// SAFETY: COM `IFileOperationProgressSink::PostNewItem` no-op ABI; pointers are unused.
unsafe extern "system" fn sink_ok_post_new(
    _this: *mut c_void,
    _flags: u32,
    _dest: *mut c_void,
    _name: PCWSTR,
    _template: PCWSTR,
    _attrs: u32,
    _hr: HRESULT,
    _created: *mut c_void,
) -> HRESULT {
    S_OK
}

// SAFETY: COM `IFileOperationProgressSink::UpdateProgress` no-op ABI; `this` is unused.
unsafe extern "system" fn sink_ok_progress(_this: *mut c_void, _total: u32, _done: u32) -> HRESULT {
    S_OK
}

fn recycle_only_sink() -> IFileOperationProgressSink {
    let raw = (&raw const RECYCLE_ONLY_SINK).cast_mut().cast::<c_void>();
    // SAFETY: `RECYCLE_ONLY_SINK` is a `#[repr(C)]` static whose first field points to a valid
    // `IFileOperationProgressSink_Vtbl` starting with `IUnknown_Vtbl`; `AddRef` and `Release`
    // are no-ops, so the interface remains valid for `'static` across any drops.
    unsafe { IFileOperationProgressSink::from_raw(raw) }
}

/// RAII guard for a `CoInitializeEx` call that returned `S_OK` or `S_FALSE`.
///
/// Both `S_OK` (fresh STA) and `S_FALSE` (already STA on this thread) increment COM's per-thread
/// initialization count and must be paired with `CoUninitialize`.
struct ComGuard;

/// Outcome of requesting an STA COM apartment on the current thread.
enum ComInit {
    /// Current thread is an STA (`S_OK` or `S_FALSE`); dropping the guard calls `CoUninitialize`.
    Initialized(ComGuard),
    /// Current thread already owns a non-STA apartment (`RPC_E_CHANGED_MODE`); `CoUninitialize`
    /// must not be called and STA-only `IFileOperation` must not run on this thread.
    WrongApartment,
}

impl ComGuard {
    fn init() -> Result<ComInit, TrashError> {
        let mode = COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE;
        // SAFETY: Initializes COM as STA on the current thread; reserved parameter is null.
        let hr = unsafe { CoInitializeEx(None, mode) };
        if hr == S_OK || hr == S_FALSE {
            Ok(ComInit::Initialized(Self))
        } else if hr == RPC_E_CHANGED_MODE {
            Ok(ComInit::WrongApartment)
        } else {
            Err(TrashError::Platform {
                operation: "CoInitializeEx",
                code: Some(hr.0),
                message: format!("failed to initialize COM (0x{:08X})", hr.0 as u32),
            })
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        // SAFETY: Balances the matching `S_OK`/`S_FALSE` `CoInitializeEx` on this thread;
        // all COM interfaces created in `run_file_operation` have already dropped.
        unsafe { CoUninitialize() };
    }
}

struct AdviseGuard<'a> {
    op: &'a IFileOperation,
    cookie: u32,
}

impl Drop for AdviseGuard<'_> {
    fn drop(&mut self) {
        // SAFETY: `self.cookie` was returned by `self.op.Advise` and has not been unadvised.
        let _ = unsafe { self.op.Unadvise(self.cookie) };
    }
}

fn platform_err(operation: &'static str, err: &Error) -> TrashError {
    let raw_message = err.message();
    let message = if raw_message.is_empty() {
        format!("HRESULT 0x{:08X}", err.code().0 as u32)
    } else {
        raw_message
    };
    TrashError::Platform {
        operation,
        code: Some(err.code().0),
        message,
    }
}

fn run_file_operation(wide: &[u16]) -> Result<(), TrashError> {
    // SAFETY: COM is initialized as STA on this thread; `FileOperation` is a valid system CLSID.
    let op: IFileOperation = unsafe { CoCreateInstance(&FileOperation, None, CLSCTX_ALL) }
        .map_err(|err| platform_err("CoCreateInstance", &err))?;

    let sink = recycle_only_sink();
    // SAFETY: `op` and `sink` are valid COM interface pointers for the current apartment.
    let advise = unsafe { op.Advise(&sink) };
    let cookie = advise.map_err(|err| platform_err("IFileOperation::Advise", &err))?;
    let _advise = AdviseGuard { op: &op, cookie };

    let flags = FOFX_ADDUNDORECORD
        | FOFX_RECYCLEONDELETE
        | FOF_NO_UI
        | FOF_NOCONFIRMATION
        | FOFX_EARLYFAILURE
        | FOF_NORECURSEREPARSE
        | FOF_NO_CONNECTED_ELEMENTS;
    // SAFETY: `op` is a live `IFileOperation` configured before queuing or performing work.
    unsafe { op.SetOperationFlags(flags) }
        .map_err(|err| platform_err("IFileOperation::SetOperationFlags", &err))?;

    let path_ptr = PCWSTR::from_raw(wide.as_ptr());
    // SAFETY: `wide` is a live, single-NUL-terminated UTF-16 path with no interior NULs.
    let item: IShellItem = unsafe { SHCreateItemFromParsingName(path_ptr, None) }
        .map_err(|err| platform_err("SHCreateItemFromParsingName", &err))?;

    // SAFETY: `op` and `item` are live COM interfaces; the operation-wide `sink` is advised.
    unsafe { op.DeleteItem(&item, None) }
        .map_err(|err| platform_err("IFileOperation::DeleteItem", &err))?;

    // SAFETY: `op` is fully configured with `FOFX_RECYCLEONDELETE` and the recycle-only sink.
    unsafe { op.PerformOperations() }
        .map_err(|err| platform_err("IFileOperation::PerformOperations", &err))?;

    // SAFETY: `op` is live and `PerformOperations` has returned.
    let aborted: BOOL = unsafe { op.GetAnyOperationsAborted() }
        .map_err(|err| platform_err("IFileOperation::GetAnyOperationsAborted", &err))?;
    if aborted.as_bool() {
        return Err(TrashError::Platform {
            operation: "IFileOperation::GetAnyOperationsAborted",
            code: None,
            message: "Recycle Bin operation was aborted before completing".into(),
        });
    }
    Ok(())
}

fn recycle_on_sta(wide_path: &[u16]) -> Result<(), TrashError> {
    match ComGuard::init()? {
        ComInit::Initialized(_com) => run_file_operation(wide_path),
        ComInit::WrongApartment => Err(TrashError::Platform {
            operation: "CoInitializeEx",
            code: Some(RPC_E_CHANGED_MODE.0),
            message: format!(
                "dedicated STA thread reported incompatible COM apartment (0x{:08X})",
                RPC_E_CHANGED_MODE.0 as u32
            ),
        }),
    }
}

pub(super) fn move_to_recycle_bin(target: &Path) -> Result<(), TrashError> {
    let raw: Vec<u16> = target.as_os_str().encode_wide().collect();
    let wide = encode_windows_trash_path(&raw)?;
    let root = drive_root_for_path(&wide[..wide.len() - 1]).ok_or(TrashError::InvalidPath(
        "must be an absolute Windows drive path",
    ))?;

    let root_ptr = PCWSTR::from_raw(root.as_ptr());
    // SAFETY: `root` is a stack-allocated, NUL-terminated `[X, ':', '\\', 0]` UTF-16 buffer.
    let drive_type = unsafe { GetDriveTypeW(root_ptr) };
    if drive_type != DRIVE_FIXED {
        return Err(TrashError::Unavailable(format!(
            "Recycle Bin is only supported on fixed local drives (drive type {drive_type})"
        )));
    }

    match ComGuard::init()? {
        ComInit::Initialized(_com) => run_file_operation(&wide),
        ComInit::WrongApartment => {
            let handle = std::thread::Builder::new()
                .name("wings-trash-sta".into())
                .spawn(move || recycle_on_sta(&wide))
                .map_err(|err| TrashError::Platform {
                    operation: "std::thread::Builder::spawn",
                    code: err.raw_os_error(),
                    message: format!("failed to spawn STA helper thread: {err}"),
                })?;
            handle.join().map_err(|_| TrashError::Platform {
                operation: "std::thread::JoinHandle::join",
                code: None,
                message: "STA Recycle Bin helper thread panicked".into(),
            })?
        }
    }
}
