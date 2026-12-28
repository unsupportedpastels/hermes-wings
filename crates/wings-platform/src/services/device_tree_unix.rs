//! A script and every process it started, on Linux and macOS.
//!
//! The shell leads a session of its own. A process belongs to the script when it is in that
//! session, carries the script's mark in its environment, was seen to belong to it earlier, or
//! descends from one that does. The ended shell is not collected while others live: its number,
//! and so the session's, cannot be given to a stranger meanwhile.
//!
//! macOS hides the environment, and so the mark, of Apple's own programs. But there a process keeps
//! the identity of its parent when that one ends, until it starts another program itself.
//!
//! What gets away on Linux: a process that left the session, lost its parent *and* dropped its
//! environment, all between two looks. On macOS: one that left the session, is Apple's or dropped
//! its environment, and either was born to a parent that itself came and went between two looks or
//! started another program after its parent ended. The end of the shell is always a look. On both:
//! anything a system service starts for the script, or that runs as another user.
//!
//! If this app dies without ending the script, its [`Guard`] does. That one reaches the script's
//! process group, the living descendants, whom the app named and who carries the mark. What the app
//! did not see yet gets away if it also lost its parent and hides its mark.
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::os::unix::process::CommandExt;
use std::process::{Child, ChildStdin, Command};
use std::sync::Mutex;
use std::time::Duration;

#[path = "device_guard_unix.rs"]
mod guard;
use guard::Guard;

const MARK: &str = "WINGS_DEVICE_RUN";
const SIGKILL: i32 = 9;
const P_PID: i32 = 1;
const WEXITED: i32 = 4;
#[cfg(target_os = "macos")]
const WNOWAIT: i32 = 0x20;
#[cfg(not(target_os = "macos"))]
const WNOWAIT: i32 = 0x0100_0000;
/// Where `siginfo_t` keeps `si_code` and `si_status`, in `i32` steps.
const SI_CODE: usize = 2;
#[cfg(target_os = "macos")]
const SI_STATUS: usize = 5;
#[cfg(not(target_os = "macos"))]
const SI_STATUS: usize = 6;
const CLD_EXITED: i32 = 1;
const EINTR: i32 = 4;
/// A process can start another while the list is read, so it is read again until it is empty.
const ROUNDS: usize = 40;

// SAFETY: Declarations match POSIX; `siginfo` is written, never read, and at most 128 bytes long.
unsafe extern "C" {
    fn setsid() -> i32;
    fn kill(pid: i32, signal: i32) -> i32;
    fn waitid(kind: i32, id: u32, siginfo: *mut [u64; 32], options: i32) -> i32;
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Process {
    pid: i32,
    parent: i32,
    session: i32,
    /// On Linux its session, which holds the whole group.
    group: i32,
    ended: bool,
    /// With the number it names one process for good.
    started: u64,
    /// On macOS its identity, never used twice, and that of its parent.
    birth: Option<(u64, u64)>,
}

impl Process {
    /// The start as the guard can see it: on macOS in whole seconds.
    fn told_start(&self) -> u64 {
        self.started / imp::STARTS_PER_TOLD
    }
}

pub(super) struct Tree {
    pid: i32,
    mark: String,
    /// `None` once it was collected; from then on its number means nothing.
    child: Mutex<Option<Child>>,
    /// The living processes of the script at the last look, and when each started.
    known: Mutex<HashMap<i32, u64>>,
    /// The shell's identity, where there is one.
    birth: Option<u64>,
    /// The identities of the shell and of those at the last look.
    family: Mutex<HashSet<u64>>,
    /// The Bash the script runs in, for a new guard.
    shell: OsString,
    guard: Mutex<Option<Guard>>,
}

/// Makes the process a session of its own.
fn lead(cmd: &mut Command) {
    // SAFETY: `setsid` is async-signal-safe and touches no memory of the parent.
    unsafe {
        cmd.pre_exec(|| match setsid() {
            -1 => Err(std::io::Error::last_os_error()),
            _ => Ok(()),
        });
    }
}

impl Tree {
    pub(super) fn spawn(cmd: &mut Command) -> std::io::Result<(Self, Option<ChildStdin>)> {
        let mark = uuid::Uuid::new_v4().simple().to_string();
        cmd.env(MARK, &mark);
        lead(cmd);
        // First, so that no script ever runs without one.
        let shell = cmd.get_program().to_owned();
        let mut guard = Guard::start(&shell)?;
        let mut child = cmd.spawn()?;
        let input = child.stdin.take();
        let pid = i32::try_from(child.id()).unwrap_or(-1);
        let mark = format!("{MARK}={mark}");
        guard.watch(pid, &mark);
        let birth = imp::birth(pid).map(|(own, _)| own);
        let tree = Self {
            pid,
            mark,
            child: Mutex::new(Some(child)),
            known: Mutex::default(),
            birth,
            family: Mutex::new(birth.into_iter().collect()),
            shell,
            guard: Mutex::new(Some(guard)),
        };
        Ok((tree, input))
    }

    /// Waits until the shell ends, without collecting it. A shell ended by a signal counts as 1.
    pub(super) fn wait(&self) -> i32 {
        let mut info = [0_u64; 32];
        loop {
            // SAFETY: `info` is larger than `siginfo_t` and aligned for it; the child is ours.
            let ended = unsafe {
                waitid(
                    P_PID,
                    self.pid.unsigned_abs(),
                    &raw mut info,
                    WEXITED | WNOWAIT,
                )
            };
            if ended == 0 {
                break;
            }
            if std::io::Error::last_os_error().raw_os_error() != Some(EINTR) {
                return 1;
            }
        }
        let field = |at: usize| {
            let word = info[at / 2].to_ne_bytes();
            let half = if at.is_multiple_of(2) {
                &word[..4]
            } else {
                &word[4..]
            };
            half.try_into().map_or(0, i32::from_ne_bytes)
        };
        if field(SI_CODE) == CLD_EXITED {
            field(SI_STATUS)
        } else {
            1
        }
    }

    /// The living processes of the script, and remembers them. `marks` also looks for its mark in
    /// every other process, which takes longer.
    fn members(&self, marks: bool) -> Vec<Process> {
        let mut all = imp::processes();
        // A mark is only a word in an environment: it must never point at this app.
        let app = i32::try_from(std::process::id()).unwrap_or(-1);
        all.retain(|p| p.pid > 1 && p.pid != app);
        let mut known = self.known.lock().unwrap_or_else(|e| e.into_inner());
        let mut family = self.family.lock().unwrap_or_else(|e| e.into_inner());
        let own = |p: &&Process| {
            p.session == self.pid
                || p.pid == self.pid
                || known.get(&p.pid) == Some(&p.started)
                || p.birth.is_some_and(|(_, parent)| family.contains(&parent))
        };
        let mut mine: HashSet<i32> = all.iter().filter(own).map(|p| p.pid).collect();
        if marks {
            let others = all.iter().filter(|p| !p.ended && !mine.contains(&p.pid));
            let marked = imp::marked(others.map(|p| p.pid), self.mark.as_bytes());
            mine.extend(marked);
        }
        loop {
            let count = mine.len();
            let children = all.iter().filter(|p| mine.contains(&p.parent));
            let children: Vec<i32> = children.map(|p| p.pid).collect();
            mine.extend(children);
            if mine.len() == count {
                break;
            }
        }
        all.retain(|p| !p.ended && mine.contains(&p.pid));
        *known = all.iter().map(|p| (p.pid, p.started)).collect();
        // One that ended since the last look has no more children to come. The shell stays: it can
        // end before the first look.
        *family = all.iter().filter_map(|p| Some(p.birth?.0)).collect();
        family.extend(self.birth);
        all
    }

    /// Remembers who belongs to the script now. `false` when nobody is left.
    pub(super) fn look(&self) -> bool {
        let child = self.child.lock().unwrap_or_else(|e| e.into_inner());
        if child.is_none() {
            return false;
        }
        let mut members = self.members(false);
        if members.is_empty() {
            members = self.members(true);
        }
        self.tell(&members);
        !members.is_empty()
    }

    /// Lets the guard know who left the group. One that somebody ended is replaced.
    fn tell(&self, members: &[Process]) {
        let mut guard = self.guard.lock().unwrap_or_else(|e| e.into_inner());
        let Some(guard) = &mut *guard else {
            return;
        };
        if guard.has_ended()
            && let Ok(new) = Guard::start(&self.shell)
        {
            *guard = new;
            guard.watch(self.pid, &self.mark);
        }
        let left = members.iter().filter(|p| p.group != self.pid);
        guard.tell(left.map(|p| (p.pid, p.told_start())));
    }

    fn end_guard(&self) {
        let mut guard = self.guard.lock().unwrap_or_else(|e| e.into_inner());
        drop(guard.take());
    }

    /// Whether any of them still runs. Collects the shell when none does.
    pub(super) fn alive(&self) -> bool {
        let mut child = self.child.lock().unwrap_or_else(|e| e.into_inner());
        if child.is_none() {
            return false;
        }
        if !self.members(true).is_empty() {
            return true;
        }
        // Before the shell's number can be given to somebody else.
        self.end_guard();
        if let Some(mut shell) = child.take() {
            let _ = shell.wait();
        }
        false
    }

    pub(super) fn kill(&self) {
        let child = self.child.lock().unwrap_or_else(|e| e.into_inner());
        if child.is_none() || self.pid <= 1 {
            return;
        }
        for _ in 0..ROUNDS {
            let members = self.members(true);
            if members.is_empty() {
                break;
            }
            for Process { pid, .. } in members {
                // SAFETY: Sends a signal to a process that belongs to this script.
                unsafe { kill(pid, SIGKILL) };
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        self.kill();
        if self.alive() {
            return self.end_guard();
        }
        let child = self.child.get_mut().unwrap_or_else(|e| e.into_inner());
        if let Some(mut shell) = child.take() {
            let _ = shell.try_wait();
        }
    }
}

/// `true` when the NUL-separated `block` has `mark` as a whole entry.
fn has_entry(block: &[u8], mark: &[u8]) -> bool {
    block.split(|b| *b == 0).any(|entry| entry == mark)
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use super::Process;

    pub(super) const STARTS_PER_TOLD: u64 = 1;

    /// Linux gives a process no identity of its own. There the mark can always be read.
    pub(super) fn birth(_: i32) -> Option<(u64, u64)> {
        None
    }

    /// `pid (name) state parent group session …`; the name can hold anything.
    pub(super) fn parse(stat: &str) -> Option<Process> {
        let (head, tail) = stat.rsplit_once(')')?;
        let pid = head.split_once(' ')?.0.parse().ok()?;
        let mut fields = tail.split_ascii_whitespace();
        let state = fields.next()?;
        let parent = fields.next()?.parse().ok()?;
        let session = fields.nth(1)?.parse().ok()?;
        let started = fields.nth(15)?.parse().ok()?;
        Some(Process {
            pid,
            parent,
            session,
            group: session,
            ended: matches!(state, "Z" | "X" | "x"),
            started,
            birth: None,
        })
    }

    pub(super) fn processes() -> Vec<Process> {
        let entries = std::fs::read_dir("/proc").into_iter().flatten().flatten();
        entries
            .filter_map(|entry| {
                let name = entry.file_name();
                name.to_str()?.parse::<i32>().ok()?;
                let stat = std::fs::read(entry.path().join("stat")).ok()?;
                parse(&String::from_utf8_lossy(&stat))
            })
            .collect()
    }

    pub(super) fn marked(pids: impl Iterator<Item = i32>, mark: &[u8]) -> Vec<i32> {
        let carries = |pid: &i32| {
            let block = std::fs::read(format!("/proc/{pid}/environ"));
            block.is_ok_and(|block| super::has_entry(&block, mark))
        };
        pids.filter(carries).collect()
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use super::Process;
    use std::ffi::c_void;

    const PROC_PIDTBSDINFO: i32 = 3;
    /// `sizeof(struct proc_bsdinfo)`, and `pbi_status` and `pbi_ppid` in `u32` steps.
    const BSDINFO: usize = 136;
    const STATUS: usize = 1;
    const PARENT: usize = 4;
    /// `pbi_pgid`.
    const GROUP: usize = 25;
    /// The low halves of `pbi_start_tvsec` and, two steps on, `pbi_start_tvusec`.
    const STARTED: usize = 30;
    const SZOMB: u32 = 5;
    /// Microseconds here, seconds in `ps`.
    pub(super) const STARTS_PER_TOLD: u64 = 1_000_000;
    const PROC_PIDUNIQIDENTIFIERINFO: i32 = 17;
    /// `sizeof(struct proc_uniqidentifierinfo)`, and `p_uniqueid` and `p_puniqueid` in `u64` steps.
    const UNIQUE: usize = 56;
    const OWN_ID: usize = 2;
    const PARENT_ID: usize = 3;
    const CTL_KERN: i32 = 1;
    const KERN_PROCARGS2: i32 = 49;
    const MAX_ARGS: usize = 1024 * 1024;

    // SAFETY: Declarations match `libproc.h`, `unistd.h` and `sys/sysctl.h`.
    unsafe extern "C" {
        fn proc_listallpids(buffer: *mut c_void, size: i32) -> i32;
        fn proc_pidinfo(pid: i32, flavor: i32, arg: u64, buffer: *mut c_void, size: i32) -> i32;
        fn getsid(pid: i32) -> i32;
        fn sysctl(
            name: *mut i32,
            len: u32,
            old: *mut c_void,
            old_len: *mut usize,
            new: *mut c_void,
            new_len: usize,
        ) -> i32;
    }

    /// The identity of a process and of the one that started it.
    pub(super) fn birth(pid: i32) -> Option<(u64, u64)> {
        let mut info = [0_u64; UNIQUE / 8];
        let size = UNIQUE as i32;
        let into = info.as_mut_ptr().cast();
        // SAFETY: `into` has the size and alignment of `proc_uniqidentifierinfo`.
        let read = unsafe { proc_pidinfo(pid, PROC_PIDUNIQIDENTIFIERINFO, 0, into, size) };
        (read == size && info[OWN_ID] != 0).then_some((info[OWN_ID], info[PARENT_ID]))
    }

    pub(super) fn processes() -> Vec<Process> {
        // SAFETY: A null buffer asks for the count.
        let count = unsafe { proc_listallpids(std::ptr::null_mut(), 0) };
        let room = usize::try_from(count).unwrap_or(0) + 64;
        let mut pids = vec![0_i32; room];
        let size = i32::try_from(room * size_of::<i32>()).unwrap_or(0);
        // SAFETY: The buffer holds `size` bytes.
        let count = unsafe { proc_listallpids(pids.as_mut_ptr().cast(), size) };
        pids.truncate(usize::try_from(count).unwrap_or(0));
        let describe = |pid: i32| {
            let mut info = [0_u32; BSDINFO / 4];
            let size = BSDINFO as i32;
            let into = info.as_mut_ptr().cast();
            // SAFETY: `into` has the size and alignment of `proc_bsdinfo`.
            let read = unsafe { proc_pidinfo(pid, PROC_PIDTBSDINFO, 0, into, size) };
            // SAFETY: Reads a number; an unknown process gives -1.
            let session = unsafe { getsid(pid) };
            (pid > 0 && read == size).then(|| Process {
                pid,
                parent: i32::try_from(info[PARENT]).unwrap_or(0),
                session,
                group: i32::try_from(info[GROUP]).unwrap_or(0),
                ended: info[STATUS] == SZOMB,
                started: u64::from(info[STARTED]) * 1_000_000 + u64::from(info[STARTED + 2]),
                birth: birth(pid),
            })
        };
        pids.into_iter().filter_map(describe).collect()
    }

    pub(super) fn marked(pids: impl Iterator<Item = i32>, mark: &[u8]) -> Vec<i32> {
        let mut block = vec![0_u8; MAX_ARGS];
        let carries = |pid: &i32| {
            let (mut name, mut len) = ([CTL_KERN, KERN_PROCARGS2, *pid], block.len());
            // SAFETY: `block` holds `len` bytes, and nothing is set.
            let read = unsafe {
                sysctl(
                    name.as_mut_ptr(),
                    3,
                    block.as_mut_ptr().cast(),
                    &raw mut len,
                    std::ptr::null_mut(),
                    0,
                )
            };
            // The count of arguments comes first. An argument with the mark's text would match
            // too, but the mark is random and only this script was told it.
            read == 0 && super::has_entry(block.get(4..len).unwrap_or_default(), mark)
        };
        pids.filter(carries).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::tests::signal;

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn a_process_name_cannot_shift_the_fields() {
        let found =
            imp::parse("42 (a) R 1 (x) S 7 42 9 0 -1 0 1 2 3 4 5 6 7 8 20 0 1 0 777 5").unwrap();
        let expected = Process {
            pid: 42,
            parent: 7,
            session: 9,
            group: 9,
            ended: false,
            started: 777,
            birth: None,
        };
        assert_eq!(found, expected);
        assert!(
            imp::parse("5 (x) Z 1 5 5 0 -1 0 0 0 0 0 0 0 0 0 0 0 0 0 9")
                .unwrap()
                .ended
        );
    }

    #[test]
    fn a_mark_counts_only_as_a_whole_entry() {
        assert!(has_entry(b"A=1\0M=2\0", b"M=2") && !has_entry(b"XM=2\0", b"M=2"));
    }

    #[test]
    fn a_guard_that_somebody_ends_is_replaced_at_the_next_look() {
        let mut cmd = Command::new("/bin/bash");
        cmd.args(["-c", "sleep 60"]);
        let (tree, _) = Tree::spawn(&mut cmd).unwrap();
        let guard = || tree.guard.lock().unwrap().as_ref().unwrap().pid();
        let first = guard();
        assert!(tree.look());
        assert_eq!(guard(), first);
        signal("KILL", first);
        while !tree.guard.lock().unwrap().as_mut().unwrap().has_ended() {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(tree.look());
        assert_ne!(guard(), first);
    }
}
