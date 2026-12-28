//! Linux spelling backend: `libenchant-2` loaded at run time, else `hunspell` / `aspell`.

use std::ffi::{CStr, CString, OsStr, c_char, c_int, c_void};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::ptr::NonNull;
use std::sync::{OnceLock, mpsc};
use std::time::Duration;

const FALLBACK_LANG: &str = "en_US";
const TOOL_TIMEOUT: Duration = Duration::from_millis(200);
const MAX_TOOL_OUTPUT: u64 = 64 * 1024;
const RTLD_NOW: c_int = 2;

// SAFETY: Declarations match the POSIX `dlfcn.h` prototypes provided by the C library.
unsafe extern "C" {
    fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
}

type Ptr = *mut c_void;

// SAFETY: C ABI of `enchant_broker_init`.
type Init = unsafe extern "C" fn() -> Ptr;
// SAFETY: C ABI of `enchant_broker_free`.
type Free = unsafe extern "C" fn(Ptr);
// SAFETY: C ABI of `enchant_broker_request_dict`.
type Request = unsafe extern "C" fn(Ptr, *const c_char) -> Ptr;
// SAFETY: C ABI of `enchant_broker_free_dict`.
type FreeDict = unsafe extern "C" fn(Ptr, Ptr);
// SAFETY: C ABI of `enchant_dict_check`.
type Check = unsafe extern "C" fn(Ptr, *const c_char, isize) -> c_int;
// SAFETY: C ABI of `enchant_dict_suggest`.
type Suggest = unsafe extern "C" fn(Ptr, *const c_char, isize, *mut usize) -> *mut *mut c_char;
// SAFETY: C ABI of `enchant_dict_free_string_list`.
type FreeList = unsafe extern "C" fn(Ptr, *mut *mut c_char);

/// Entry points of `libenchant-2`, whose handle stays open for the process lifetime.
struct Enchant {
    init: Init,
    free: Free,
    request: Request,
    free_dict: FreeDict,
    check: Check,
    suggest: Suggest,
    free_list: FreeList,
}

fn load_enchant() -> Option<Enchant> {
    // SAFETY: The library name is a NUL-terminated literal and `RTLD_NOW` is a valid mode.
    let lib = NonNull::new(unsafe { dlopen(c"libenchant-2.so.2".as_ptr(), RTLD_NOW) })?;
    let sym = |name: &CStr| {
        // SAFETY: `lib` is a live handle from `dlopen` that is never closed.
        NonNull::new(unsafe { dlsym(lib.as_ptr(), name.as_ptr()) }).map(NonNull::as_ptr)
    };
    let (init, free) = (sym(c"enchant_broker_init")?, sym(c"enchant_broker_free")?);
    let request = sym(c"enchant_broker_request_dict")?;
    let free_dict = sym(c"enchant_broker_free_dict")?;
    let (check, suggest) = (sym(c"enchant_dict_check")?, sym(c"enchant_dict_suggest")?);
    let free_list = sym(c"enchant_dict_free_string_list")?;
    // SAFETY: Each non-null symbol is a function in the enchant 2 ABI, and every field type
    // matches the prototype of that name in `enchant.h`.
    unsafe {
        use std::mem::transmute;
        Some(Enchant {
            init: transmute::<Ptr, Init>(init),
            free: transmute::<Ptr, Free>(free),
            request: transmute::<Ptr, Request>(request),
            free_dict: transmute::<Ptr, FreeDict>(free_dict),
            check: transmute::<Ptr, Check>(check),
            suggest: transmute::<Ptr, Suggest>(suggest),
            free_list: transmute::<Ptr, FreeList>(free_list),
        })
    }
}

/// One broker and dictionary, used and released on a single thread.
struct EnchantDict<'a> {
    api: &'a Enchant,
    broker: NonNull<c_void>,
    dict: NonNull<c_void>,
}

impl<'a> EnchantDict<'a> {
    fn open(api: &'a Enchant, langs: &[String]) -> Option<Self> {
        // SAFETY: `enchant_broker_init` takes no arguments and returns an owned broker or null.
        let broker = NonNull::new(unsafe { (api.init)() })?;
        let dict = langs.iter().find_map(|lang| {
            let tag = CString::new(lang.as_str()).ok()?;
            // SAFETY: `broker` is live and `tag` is NUL-terminated for the whole call.
            NonNull::new(unsafe { (api.request)(broker.as_ptr(), tag.as_ptr()) })
        });
        let Some(dict) = dict else {
            // SAFETY: `broker` is live, has no open dictionaries, and is not used again.
            unsafe { (api.free)(broker.as_ptr()) };
            return None;
        };
        Some(Self { api, broker, dict })
    }

    fn check(&self, word: &str) -> Option<Vec<String>> {
        let len = isize::try_from(word.len()).ok()?;
        let text = word.as_ptr().cast::<c_char>();
        // SAFETY: `dict` is live and `text` points at `len` readable UTF-8 bytes.
        if unsafe { (self.api.check)(self.dict.as_ptr(), text, len) } <= 0 {
            return None;
        }
        let mut count = 0usize;
        // SAFETY: As above; `count` is a valid out-pointer for the returned list length.
        let list = unsafe { (self.api.suggest)(self.dict.as_ptr(), text, len, &mut count) };
        if list.is_null() {
            return Some(Vec::new());
        }
        let words = (0..count)
            .filter_map(|i| {
                // SAFETY: enchant returned `count` NUL-terminated strings at `list`.
                let raw = NonNull::new(unsafe { *list.add(i) })?;
                // SAFETY: `raw` stays valid until the list is freed below.
                let s = unsafe { CStr::from_ptr(raw.as_ptr()) };
                Some(s.to_string_lossy().into_owned())
            })
            .collect();
        // SAFETY: `list` came from this dictionary and is freed exactly once.
        unsafe { (self.api.free_list)(self.dict.as_ptr(), list) };
        Some(words)
    }
}

impl Drop for EnchantDict<'_> {
    fn drop(&mut self) {
        // SAFETY: Both handles are live and owned here; the dictionary goes before its broker.
        unsafe {
            (self.api.free_dict)(self.broker.as_ptr(), self.dict.as_ptr());
            (self.api.free)(self.broker.as_ptr());
        }
    }
}

/// Turns a POSIX locale such as `de_DE.UTF-8@euro` into a dictionary tag such as `de_DE`.
pub(super) fn lang_from_locale(raw: &str) -> Option<String> {
    let tag = raw.split(['.', '@']).next()?;
    let ok = (2..=16).contains(&tag.len())
        && tag.starts_with(|c: char| c.is_ascii_alphabetic())
        && tag.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    (ok && tag != "POSIX").then(|| tag.to_owned())
}

fn languages() -> Vec<String> {
    let mut langs: Vec<String> = ["LC_ALL", "LC_MESSAGES", "LANG"]
        .into_iter()
        .filter_map(|k| std::env::var(k).ok())
        .find(|v| !v.is_empty())
        .and_then(|v| lang_from_locale(&v))
        .into_iter()
        .collect();
    if langs.first().is_none_or(|l| l != FALLBACK_LANG) {
        langs.push(FALLBACK_LANG.to_owned());
    }
    langs
}

pub(super) fn find_tool_in(path: &OsStr) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let runnable = |p: &PathBuf| {
        p.metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    };
    ["hunspell", "aspell"].into_iter().find_map(|name| {
        std::env::split_paths(path)
            .filter(|d| d.is_absolute())
            .map(|d| d.join(name))
            .find(runnable)
    })
}

/// Reads the pipe-mode reply for one word. `None` means correct or unrecognized.
pub(super) fn parse_tool_reply(out: &str) -> Option<Vec<String>> {
    let line = out
        .lines()
        .find(|l| !l.is_empty() && !l.starts_with("@(#)"))?;
    match line.as_bytes()[0] {
        b'&' | b'?' => {
            let (_, list) = line.split_once(": ")?;
            Some(list.split(", ").map(|s| s.trim().to_owned()).collect())
        }
        b'#' => Some(Vec::new()),
        _ => None,
    }
}

/// Runs `bin` in pipe mode for one word, killing it once `timeout` passes.
pub(super) fn run_tool(bin: &Path, lang: &str, word: &str, timeout: Duration) -> Option<String> {
    let mut child = Command::new(bin)
        .args(["-a", "-d", lang])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let (stdin, stdout) = (child.stdin.take(), child.stdout.take());
    let (tx, rx) = mpsc::sync_channel(1);
    let line = format!("^{word}\n");
    let worker = std::thread::Builder::new()
        .name("wings-spellcheck".into())
        .spawn(move || {
            let sent = stdin.is_some_and(|mut s| s.write_all(line.as_bytes()).is_ok());
            let mut out = Vec::new();
            let read =
                stdout.is_some_and(|s| s.take(MAX_TOOL_OUTPUT).read_to_end(&mut out).is_ok());
            let _ = tx.send((sent && read).then_some(out));
        });
    let out = worker
        .ok()
        .and_then(|_| rx.recv_timeout(timeout).ok())
        .flatten();
    let _ = child.kill();
    let _ = child.wait();
    out.map(|b| String::from_utf8_lossy(&b).into_owned())
}

enum Engine {
    Enchant(Enchant),
    Tool(PathBuf),
}

/// Picks a working engine once per process.
fn engine() -> Option<&'static Engine> {
    static ENGINE: OnceLock<Option<Engine>> = OnceLock::new();
    ENGINE
        .get_or_init(|| {
            if let Some(api) = load_enchant()
                && EnchantDict::open(&api, &languages()).is_some()
            {
                return Some(Engine::Enchant(api));
            }
            let bin = std::env::var_os("PATH").and_then(|p| find_tool_in(&p))?;
            languages()
                .iter()
                .any(|l| run_tool(&bin, l, "a", TOOL_TIMEOUT).is_some_and(|o| o.contains("@(#)")))
                .then_some(Engine::Tool(bin))
        })
        .as_ref()
}

pub(super) fn available() -> bool {
    engine().is_some()
}

pub(super) fn check(word: &str) -> Option<Vec<String>> {
    match engine()? {
        Engine::Enchant(api) => EnchantDict::open(api, &languages())?.check(word),
        Engine::Tool(bin) => languages()
            .iter()
            .filter_map(|l| run_tool(bin, l, word, TOOL_TIMEOUT))
            .find(|o| o.contains("@(#)"))
            .and_then(|o| parse_tool_reply(&o)),
    }
}
