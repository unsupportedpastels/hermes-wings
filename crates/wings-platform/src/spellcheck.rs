//! OS-backed spellcheck lookups plus a small per-user custom dictionary.
//!
//! Lookups use the system spelling service: `NSSpellChecker` on macOS, `ISpellChecker` on
//! Windows, and `libenchant-2` (or a `hunspell` / `aspell` executable) on Linux. When no
//! service is present every lookup reports "nothing to suggest" and callers omit their
//! spellcheck rows. Words the user adds live in `custom-dictionary.txt` inside the app config
//! directory, never in the operating system's own dictionary.
//!
//! Neither the OS service nor the dictionary file is touched while
//! [`real_spellcheck_denied`] is `true`.

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::ops::Range;
use std::path::Path;
use std::sync::{Mutex, PoisonError};

#[cfg(target_os = "linux")]
#[path = "spellcheck_linux.rs"]
mod backend;
#[cfg(target_os = "macos")]
#[path = "spellcheck_macos.rs"]
mod backend;
#[cfg(windows)]
#[path = "spellcheck_windows.rs"]
mod backend;
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
mod backend {
    pub(super) const fn available() -> bool {
        false
    }
    pub(super) const fn check(_word: &str) -> Option<Vec<String>> {
        None
    }
}

/// Longest accepted dictionary word, in UTF-16 code units.
pub const MAX_DICTIONARY_WORD_LEN: usize = 64;
/// Most suggestions offered for one misspelled word.
pub const MAX_SPELL_SUGGESTIONS: usize = 5;
/// File name of the custom dictionary inside the app config directory.
pub const CUSTOM_DICTIONARY_FILE: &str = "custom-dictionary.txt";

const MAX_CUSTOM_WORDS: usize = 10_000;
const MAX_DICTIONARY_BYTES: u64 = 1024 * 1024;
const DENIED: &str = "spellcheck is disabled in test";
const BAD_WORD: &str = "not a single dictionary word";
const TOO_LARGE: &str = "dictionary is too large";

static DICTIONARY_LOCK: Mutex<()> = Mutex::new(());

/// A misspelled word located inside a larger text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Misspelling {
    /// Byte range of the word within the checked text.
    pub byte_range: Range<usize>,
    /// The word as written.
    pub word: String,
    /// Up to [`MAX_SPELL_SUGGESTIONS`] replacements, best first; may be empty.
    pub suggestions: Vec<String>,
}

/// Returns `true` when the OS spelling service and the custom dictionary are off limits
/// (under `cfg(test)` or either shared isolation guard).
pub fn real_spellcheck_denied() -> bool {
    cfg!(test) || crate::real_web_view_denied()
}

const fn is_joiner(c: char) -> bool {
    matches!(c, '\'' | '\u{2019}' | '-')
}

/// Combining marks that `char::is_alphabetic` leaves out: generic diacritics, Hebrew and
/// Arabic points, Indic nuktas and viramas, Thai and Myanmar signs, and kana voicing marks.
const fn is_combining_mark(c: char) -> bool {
    matches!(
        c,
        '\u{0300}'..='\u{036f}'
            | '\u{0483}'..='\u{0487}'
            | '\u{0591}'..='\u{05bd}'
            | '\u{064b}'..='\u{065f}'
            | '\u{093c}'
            | '\u{094d}'
            | '\u{09bc}'
            | '\u{09cd}'
            | '\u{0a3c}'
            | '\u{0a4d}'
            | '\u{0abc}'
            | '\u{0acd}'
            | '\u{0b3c}'
            | '\u{0b4d}'
            | '\u{0bcd}'
            | '\u{0c4d}'
            | '\u{0cbc}'
            | '\u{0ccd}'
            | '\u{0d4d}'
            | '\u{0dca}'
            | '\u{0e3a}'
            | '\u{0e47}'..='\u{0e4e}'
            | '\u{1037}'
            | '\u{1039}'..='\u{103a}'
            | '\u{17d2}'
            | '\u{1ab0}'..='\u{1aff}'
            | '\u{1dc0}'..='\u{1dff}'
            | '\u{20d0}'..='\u{20ff}'
            | '\u{3099}'..='\u{309a}'
            | '\u{fe20}'..='\u{fe2f}'
    )
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || is_combining_mark(c)
}

/// Trims `raw` and accepts it only as one bounded word: letters, marks, and digits, with
/// apostrophes and hyphens allowed inside, and at least one letter.
///
/// The text is not Unicode-normalized, so callers holding decomposed input should compose
/// it first; decomposed and composed spellings are stored as different words.
pub fn normalize_dictionary_word(raw: &str) -> Option<String> {
    let word = raw.trim();
    let edges_ok = word.chars().next().is_some_and(is_word_char)
        && word.chars().next_back().is_some_and(is_word_char);
    (edges_ok
        && word.encode_utf16().count() <= MAX_DICTIONARY_WORD_LEN
        && word.chars().all(|c| is_word_char(c) || is_joiner(c))
        && word.chars().any(char::is_alphabetic))
    .then(|| word.to_owned())
}

/// Finds the word touching byte `offset`, including a caret resting just after its last
/// letter. Offsets past the end or inside a multi-byte character return `None`.
pub fn word_at_byte_offset(text: &str, offset: usize) -> Option<(Range<usize>, &str)> {
    let (before, after) = text.split_at_checked(offset)?;
    let part = |c: &char| is_word_char(*c) || is_joiner(*c);
    let left: usize = before
        .chars()
        .rev()
        .take_while(part)
        .map(char::len_utf8)
        .sum();
    let right: usize = after.chars().take_while(part).map(char::len_utf8).sum();
    let span = &text[offset - left..offset + right];
    let word = span.trim_matches(is_joiner);
    let start = offset - left + (span.len() - span.trim_start_matches(is_joiner).len());
    let range = start..start + word.len();
    (!word.is_empty() && range.start <= offset && offset <= range.end).then_some((range, word))
}

fn in_custom_words(word: &str, custom: &HashSet<String>) -> bool {
    custom.contains(word) || custom.contains(&word.to_lowercase())
}

fn check_word_with(
    word: &str,
    custom: &HashSet<String>,
    lookup: impl FnOnce(&str) -> Option<Vec<String>>,
) -> Option<Vec<String>> {
    let word = normalize_dictionary_word(word)?;
    if in_custom_words(&word, custom) {
        return None;
    }
    let mut out: Vec<String> = Vec::new();
    for s in lookup(&word)? {
        let usable = !s.trim().is_empty() && !s.chars().any(char::is_control) && s != word;
        if usable && !out.contains(&s) {
            out.push(s);
        }
        if out.len() == MAX_SPELL_SUGGESTIONS {
            break;
        }
    }
    Some(out)
}

/// Returns `true` when this machine has a usable spelling service.
pub fn spellcheck_available() -> bool {
    !real_spellcheck_denied() && backend::available()
}

/// Checks one word. `None` means there is nothing to flag: the word is correct, was added to
/// `custom_words`, is not a checkable word, or no spelling service is available.
/// `Some(suggestions)` means it is misspelled, possibly with no suggestions.
///
/// Call this from the main thread on macOS; other threads always get `None` there.
pub fn check_word(word: &str, custom_words: &HashSet<String>) -> Option<Vec<String>> {
    if real_spellcheck_denied() {
        return None;
    }
    check_word_with(word, custom_words, backend::check)
}

/// Checks the word touching byte `offset` of `text`; see [`check_word`].
pub fn misspelling_at(
    text: &str,
    offset: usize,
    custom_words: &HashSet<String>,
) -> Option<Misspelling> {
    let (byte_range, word) = word_at_byte_offset(text, offset)?;
    Some(Misspelling {
        suggestions: check_word(word, custom_words)?,
        word: word.to_owned(),
        byte_range,
    })
}

fn not_regular() -> io::Error {
    io::Error::new(ErrorKind::InvalidInput, "dictionary is not a regular file")
}

/// Returns `true` when `path` still names the exact file that `file` has open.
#[cfg(unix)]
fn same_file(path: &Path, file: &File) -> io::Result<bool> {
    use std::os::unix::fs::MetadataExt;
    let (link, open) = (fs::symlink_metadata(path)?, file.metadata()?);
    Ok(link.is_file() && link.dev() == open.dev() && link.ino() == open.ino())
}

#[cfg(not(unix))]
fn same_file(path: &Path, file: &File) -> io::Result<bool> {
    Ok(fs::symlink_metadata(path)?.is_file() && file.metadata()?.is_file())
}

/// Reads the dictionary in file order, refusing symlinks, special files, and oversized files.
fn read_words_in(dir: &Path) -> io::Result<Vec<String>> {
    let path = dir.join(CUSTOM_DICTIONARY_FILE);
    match fs::symlink_metadata(&path) {
        Ok(m) if m.is_file() => {}
        Ok(_) => return Err(not_regular()),
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    }
    let file = File::open(&path)?;
    if !same_file(&path, &file)? {
        return Err(not_regular());
    }
    let mut body = Vec::new();
    file.take(MAX_DICTIONARY_BYTES + 1).read_to_end(&mut body)?;
    if body.len() as u64 > MAX_DICTIONARY_BYTES {
        return Err(io::Error::new(ErrorKind::InvalidData, TOO_LARGE));
    }
    let mut seen = HashSet::new();
    Ok(String::from_utf8_lossy(&body)
        .lines()
        .filter_map(normalize_dictionary_word)
        .filter(|w| seen.insert(w.clone()))
        .collect())
}

fn write_words_in(dir: &Path, words: &[String]) -> io::Result<()> {
    let mut body = words.join("\n");
    if !body.is_empty() {
        body.push('\n');
    }
    if body.len() as u64 > MAX_DICTIONARY_BYTES {
        return Err(io::Error::new(ErrorKind::InvalidData, TOO_LARGE));
    }
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
        builder.mode(0o700);
        opts.mode(0o600);
    }
    builder.create(dir)?;
    let tmp = dir.join(format!(".custom-dictionary-{}.part", uuid::Uuid::new_v4()));
    let mut file = opts.open(&tmp)?;
    let res = file
        .write_all(body.as_bytes())
        .and_then(|()| file.sync_all());
    drop(file);
    let res = res.and_then(|()| fs::rename(&tmp, dir.join(CUSTOM_DICTIONARY_FILE)));
    if res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    res
}

/// Applies one add or remove. Returns whether the dictionary now matches the request for an
/// add, and whether the word was present for a remove.
fn update_word_in(dir: &Path, raw: &str, add: bool) -> Result<bool, String> {
    let word = normalize_dictionary_word(raw).ok_or(BAD_WORD)?;
    let _guard = DICTIONARY_LOCK
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let mut words = read_words_in(dir).map_err(|e| e.to_string())?;
    let present = words.contains(&word);
    if add == present {
        return Ok(add);
    }
    if add {
        if words.len() >= MAX_CUSTOM_WORDS {
            return Err("custom dictionary is full".into());
        }
        words.push(word);
    } else {
        words.retain(|w| *w != word);
    }
    write_words_in(dir, &words).map_err(|e| e.to_string())?;
    Ok(true)
}

/// Loads the custom words stored in `dir`; empty when missing, unreadable, or denied.
pub fn load_custom_dictionary(dir: &Path) -> HashSet<String> {
    if real_spellcheck_denied() {
        return HashSet::new();
    }
    read_words_in(dir).unwrap_or_default().into_iter().collect()
}

/// Adds one word to the dictionary in `dir`; `Ok(true)` once the word is stored, including
/// when it already was.
pub fn add_custom_word(dir: &Path, raw: &str) -> Result<bool, String> {
    if real_spellcheck_denied() {
        return Err(DENIED.into());
    }
    update_word_in(dir, raw, true)
}

/// Removes one word from the dictionary in `dir`; `Ok(false)` when it was not stored.
pub fn remove_custom_word(dir: &Path, raw: &str) -> Result<bool, String> {
    if real_spellcheck_denied() {
        return Err(DENIED.into());
    }
    update_word_in(dir, raw, false)
}

#[cfg(test)]
#[path = "spellcheck_tests.rs"]
mod tests;
