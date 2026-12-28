//! A script and every process it started, on Windows: one job object. The shell is put into the
//! job before it runs its first instruction, everything it starts joins it, none may leave, and
//! Windows ends them all when the job closes, even if this app crashes.
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::process::{Child, ChildStdin, Command};
use std::sync::Mutex;

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectBasicAccountingInformation, JobObjectExtendedLimitInformation,
    QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
};
use windows::Win32::System::Threading::{
    CREATE_NO_WINDOW, CREATE_SUSPENDED, INFINITE, OpenThread, ResumeThread, THREAD_SUSPEND_RESUME,
    WaitForSingleObject,
};
use windows::core::PCWSTR;

/// How long the end of all processes is waited for at most: 2 s.
const ROUNDS: usize = 400;
const PAUSE: std::time::Duration = std::time::Duration::from_millis(5);

struct Job(HANDLE);

// SAFETY: A job handle may be used from any thread; Windows serializes the calls.
unsafe impl Send for Job {}
// SAFETY: See above; no call here changes the handle itself.
unsafe impl Sync for Job {}

impl Drop for Job {
    fn drop(&mut self) {
        // SAFETY: The handle is owned here and closed once. Closing it ends what is left.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

impl Job {
    fn new() -> windows::core::Result<Self> {
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let size = size_of_val(&limits) as u32;
        // SAFETY: The job has no name, and `limits` is of the class and size given.
        unsafe {
            let job = Self(CreateJobObjectW(None, PCWSTR::null())?);
            let limits = (&raw const limits).cast();
            SetInformationJobObject(job.0, JobObjectExtendedLimitInformation, limits, size)?;
            Ok(job)
        }
    }

    fn active(&self) -> u32 {
        let mut count = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
        let size = size_of_val(&count) as u32;
        // SAFETY: `count` is of the class and size given.
        let read = unsafe {
            let class = JobObjectBasicAccountingInformation;
            QueryInformationJobObject(Some(self.0), class, (&raw mut count).cast(), size, None)
        };
        // One that cannot be counted is kept, so that it can still be ended.
        read.map_or(1, |()| count.ActiveProcesses)
    }
}

pub(super) struct Tree {
    job: Job,
    child: Mutex<Child>,
    process: isize,
}

/// Starts the one thread of a process created suspended.
fn resume(pid: u32) -> windows::core::Result<()> {
    // SAFETY: The snapshot and the thread are closed once; `entry` has its size set.
    unsafe {
        let all = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0)?;
        let mut entry = THREADENTRY32 {
            dwSize: size_of::<THREADENTRY32>() as u32,
            ..Default::default()
        };
        let mut more = Thread32First(all, &raw mut entry);
        while more.is_ok() && entry.th32OwnerProcessID != pid {
            more = Thread32Next(all, &raw mut entry);
        }
        let _ = CloseHandle(all);
        more?;
        let thread = OpenThread(THREAD_SUSPEND_RESUME, false, entry.th32ThreadID)?;
        let before = ResumeThread(thread);
        let _ = CloseHandle(thread);
        if before == u32::MAX {
            return Err(windows::core::Error::from_thread());
        }
    }
    Ok(())
}

impl Tree {
    pub(super) fn spawn(cmd: &mut Command) -> std::io::Result<(Self, Option<ChildStdin>)> {
        let job = Job::new().map_err(std::io::Error::other)?;
        cmd.creation_flags(CREATE_NO_WINDOW.0 | CREATE_SUSPENDED.0);
        let mut child = cmd.spawn()?;
        let process = child.as_raw_handle();
        // SAFETY: Both handles are live.
        let joined = unsafe { AssignProcessToJobObject(job.0, HANDLE(process)) };
        if let Err(error) = joined.and_then(|()| resume(child.id())) {
            // It never ran: outside the job it could not be ended reliably.
            let _ = child.kill();
            let _ = child.wait();
            return Err(std::io::Error::other(error));
        }
        let input = child.stdin.take();
        let tree = Self {
            job,
            child: Mutex::new(child),
            process: process as isize,
        };
        Ok((tree, input))
    }

    pub(super) fn wait(&self) -> i32 {
        // SAFETY: The handle lives as long as `child`, which lives as long as `self`.
        unsafe { WaitForSingleObject(HANDLE(self.process as *mut _), INFINITE) };
        let mut child = self.child.lock().unwrap_or_else(|e| e.into_inner());
        let status = child.wait().ok();
        status.and_then(|status| status.code()).unwrap_or(1)
    }

    /// The job knows its processes by itself.
    pub(super) fn look(&self) -> bool {
        false
    }

    pub(super) fn alive(&self) -> bool {
        self.job.active() > 0
    }

    pub(super) fn kill(&self) {
        // SAFETY: The handle is live.
        let _ = unsafe { TerminateJobObject(self.job.0, 1) };
        // Windows only begins to end them there. The caller counts on them being gone.
        for _ in 0..ROUNDS {
            if self.job.active() == 0 {
                break;
            }
            std::thread::sleep(PAUSE);
        }
    }
}
