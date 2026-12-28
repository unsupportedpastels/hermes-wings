//! A shell on this Windows PC, in a pseudo console.
//!
//! A gateway on the same PC opens no terminal for a native app, so the app starts the shell
//! itself. Shell choice and environment follow `apps/desktop/electron/terminal-ipc.ts`.

use std::ffi::{OsStr, OsString, c_void};
use std::io::{PipeReader, PipeWriter, Write, pipe};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Console::{
    COORD, ClosePseudoConsole, CreatePseudoConsole, HPCON, ResizePseudoConsole,
};
use windows::Win32::System::Threading::{
    CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DeleteProcThreadAttributeList,
    EXTENDED_STARTUPINFO_PRESENT, INFINITE, InitializeProcThreadAttributeList,
    LPPROC_THREAD_ATTRIBUTE_LIST, PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, PROCESS_INFORMATION,
    STARTF_USESTDHANDLES, STARTUPINFOEXW, UpdateProcThreadAttribute, WaitForSingleObject,
};
use windows::core::{PCWSTR, PWSTR};

/// The user's own choice of shell: a path, or a name on `PATH`.
const CHOICE: &str = "HERMES_DESKTOP_SHELL";
/// Left behind by whatever started the app; they would switch colors off in the shell.
const REMOVED: [&str; 3] = ["NO_COLOR", "FORCE_COLOR", "COLORFGBG"];

/// The console, until it is closed. Closing it ends every program attached to it.
struct Console(Mutex<Option<HPCON>>);

// SAFETY: a pseudo console may be resized and closed from any thread; the lock orders the two.
unsafe impl Send for Console {}
// SAFETY: as above.
unsafe impl Sync for Console {}

impl Console {
    fn close(&self) {
        let console = self.0.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(console) = console {
            // SAFETY: taken out above, so it is closed once and not used again.
            unsafe { ClosePseudoConsole(console) };
        }
    }
}

/// A running shell. Dropping it ends the shell.
pub struct LocalTerminal {
    pub shell: String,
    pub cwd: String,
    console: Arc<Console>,
    input: PipeWriter,
}

impl Drop for LocalTerminal {
    fn drop(&mut self) {
        self.console.close();
    }
}

impl LocalTerminal {
    /// Starts the best shell there is, in `cwd` or the nearest place to it.
    pub fn open(cwd: &str, size: (usize, usize)) -> std::io::Result<(Self, PipeReader)> {
        Self::start(&shell(), cwd, size)
    }

    fn start(shell: &Path, cwd: &str, size: (usize, usize)) -> std::io::Result<(Self, PipeReader)> {
        let cwd = folder(cwd);
        let (typed, input) = pipe()?;
        let (output, printed) = pipe()?;
        // SAFETY: both pipe ends live through the call, which makes its own copies.
        let console = unsafe {
            let (typed, printed) = (handle(&typed), handle(&printed));
            CreatePseudoConsole(coord(size), typed, printed, 0)?
        };
        let console = Arc::new(Console(Mutex::new(Some(console))));
        let terminal = Self {
            shell: shell
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default(),
            cwd: cwd.to_string_lossy().into_owned(),
            console: Arc::clone(&console),
            input,
        };
        let process = spawn(&console, shell, &cwd)?;
        // The output stays open for as long as the console does, also after the shell is gone.
        std::thread::Builder::new()
            .name("wings-terminal-wait".into())
            .spawn(move || {
                // SAFETY: the process handle is owned by this thread.
                unsafe { WaitForSingleObject(handle(&process), INFINITE) };
                console.close();
            })?;
        Ok((terminal, output))
    }

    pub fn write(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        self.input.write_all(bytes)
    }

    pub fn resize(&self, size: (usize, usize)) {
        let console = self.console.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(console) = *console {
            // SAFETY: open for as long as the lock is held.
            let _ = unsafe { ResizePseudoConsole(console, coord(size)) };
        }
    }
}

fn handle(of: &impl AsRawHandle) -> HANDLE {
    HANDLE(of.as_raw_handle())
}

fn coord((cols, rows): (usize, usize)) -> COORD {
    let fit = |n: usize| i16::try_from(n.max(2)).unwrap_or(i16::MAX);
    COORD {
        X: fit(cols),
        Y: fit(rows),
    }
}

fn wide(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain([0]).collect()
}

fn spawn(console: &Console, shell: &Path, cwd: &Path) -> std::io::Result<OwnedHandle> {
    let console = console.0.lock().unwrap_or_else(|e| e.into_inner());
    let console = console.ok_or(std::io::ErrorKind::BrokenPipe)?;
    let program = wide(shell.as_os_str());
    let mut line = OsString::from("\"");
    line.push(shell);
    line.push("\"");
    let name = shell
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase());
    match name.as_deref() {
        Some(n) if n.starts_with("pwsh") || n.starts_with("powershell") => line.push(" -NoLogo"),
        Some(n) if n.starts_with("cmd") => {}
        Some(n) if n.contains("zsh") || n.contains("bash") => line.push(" -il"),
        _ => line.push(" -i"),
    }
    let mut line = wide(&line);
    let cwd = wide(cwd.as_os_str());
    let env = environment(std::env::vars_os());
    let mut size = 0;
    // SAFETY: only asks for the size, which it reports as an error.
    let _ = unsafe { InitializeProcThreadAttributeList(None, 1, None, &raw mut size) };
    let mut list = vec![0_usize; size.div_ceil(size_of::<usize>())];
    let list = LPPROC_THREAD_ATTRIBUTE_LIST(list.as_mut_ptr().cast());
    let mut info = PROCESS_INFORMATION::default();
    // SAFETY: every buffer lives to the end of this function, and the list is only used in it.
    let started = unsafe {
        InitializeProcThreadAttributeList(Some(list), 1, None, &raw mut size)?;
        let mut startup = STARTUPINFOEXW::default();
        startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        // Without this the shell would take the app's own output, when that goes to a file.
        startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        startup.lpAttributeList = list;
        let attribute = PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize;
        let value = Some(console.0 as *const c_void);
        let bytes = size_of::<HPCON>();
        let set = UpdateProcThreadAttribute(list, 0, attribute, value, bytes, None, None);
        let started = set.and_then(|()| {
            CreateProcessW(
                PCWSTR(program.as_ptr()),
                Some(PWSTR(line.as_mut_ptr())),
                None,
                None,
                false,
                EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT,
                Some(env.as_ptr().cast()),
                PCWSTR(cwd.as_ptr()),
                &raw const startup.StartupInfo,
                &raw mut info,
            )
        });
        DeleteProcThreadAttributeList(list);
        started
    };
    started?;
    // SAFETY: both handles are new and owned here.
    unsafe {
        drop(OwnedHandle::from_raw_handle(info.hThread.0));
        Ok(OwnedHandle::from_raw_handle(info.hProcess.0))
    }
}

/// The folder itself, the one a file is in, or the user's own.
fn folder(cwd: &str) -> PathBuf {
    let path = Path::new(cwd.trim());
    let found = [Some(path), path.parent()].into_iter().flatten();
    let mut found = found.filter(|p| p.is_absolute() && p.is_dir());
    let home = || std::env::var_os("USERPROFILE").map(PathBuf::from);
    let found = found.next().map(Path::to_owned).or_else(home);
    found.unwrap_or_else(std::env::temp_dir)
}

fn on_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let mut all = std::env::split_paths(&path).filter(|dir| dir.is_absolute());
    all.find_map(|dir| {
        let plain = dir.join(name);
        let mut found = [plain.with_added_extension("exe"), plain].into_iter();
        found.find(|p| p.extension().is_some() && p.is_file())
    })
}

/// The user's choice, then PowerShell 7, the PowerShell of Windows, and the command prompt.
fn shell() -> PathBuf {
    let chosen = std::env::var(CHOICE).unwrap_or_default();
    let chosen = chosen.trim();
    let own = Path::new(chosen);
    if own.is_absolute() && own.is_file() {
        return own.to_owned();
    }
    let by_name = (!chosen.is_empty()).then(|| on_path(chosen)).flatten();
    let root = std::env::var_os("SystemRoot").map_or_else(|| r"C:\Windows".into(), PathBuf::from);
    let system = root.join("System32");
    let builtin = system.join(r"WindowsPowerShell\v1.0\powershell.exe");
    by_name
        .or_else(|| on_path("pwsh"))
        .or_else(|| builtin.is_file().then_some(builtin))
        .or_else(|| std::env::var_os("COMSPEC").map(PathBuf::from))
        .unwrap_or_else(|| system.join("cmd.exe"))
}

/// The block Windows wants: `NAME=value`, each ended by a zero, sorted by name, and one zero more.
fn environment(own: impl Iterator<Item = (OsString, OsString)>) -> Vec<u16> {
    let upper = |name: &OsStr| name.to_string_lossy().to_uppercase();
    let mut all: Vec<(String, OsString, OsString)> = own
        .map(|(name, value)| (upper(&name), name, value))
        .filter(|(name, ..)| !REMOVED.contains(&name.as_str()))
        .collect();
    let has = |all: &[(String, OsString, OsString)], name: &str| all.iter().any(|v| v.0 == name);
    let mut set = |name: &str, value: &str, always: bool| {
        if always {
            all.retain(|v| v.0 != name);
        }
        if !has(&all, name) {
            all.push((name.into(), name.into(), value.into()));
        }
    };
    set("COLORTERM", "truecolor", true);
    set("TERM", "xterm-256color", true);
    set("TERM_PROGRAM", "Hermes", true);
    set("TERM_PROGRAM_VERSION", env!("CARGO_PKG_VERSION"), true);
    set("HERMES_DESKTOP_TERMINAL", "1", true);
    set("LC_CTYPE", "C.UTF-8", false);
    // Git Bash would otherwise turn `/FI` and the like into paths.
    set("MSYS_NO_PATHCONV", "1", false);
    set("MSYS2_ARG_CONV_EXCL", "*", false);
    all.sort_by(|a, b| a.0.cmp(&b.0));
    let mut block = Vec::new();
    for (_, name, value) in all {
        block.extend(name.encode_wide().chain([u16::from(b'=')]));
        block.extend(value.encode_wide().chain([0]));
    }
    block.push(0);
    block
}

#[cfg(test)]
#[path = "local_terminal_tests.rs"]
mod tests;
