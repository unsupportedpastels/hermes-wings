//! Read-only OpenSSH `ssh_config(5)` parser for `sshConfigHosts` and `sshResolveHost`.
//! Never invokes the `ssh` binary and never reads `~/.ssh/config` when `os_keychain_denied()`.

use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    ffi::OsStr,
    fs::{self, OpenOptions},
    io::Read,
    path::{Component, Path, PathBuf},
};

const MAX_CONFIG_BYTES: u64 = 512 * 1024;
const MAX_ALIAS_BYTES: usize = 255;
const MAX_WILDCARD_STEPS: usize = 2_000_000;
const FIELD_HOSTNAME: u8 = 1 << 0;
const FIELD_USER: u8 = 1 << 1;
const FIELD_PORT: u8 = 1 << 2;
const FIELD_IDENTITY: u8 = 1 << 3;
const ALL_FIELDS: u8 = FIELD_HOSTNAME | FIELD_USER | FIELD_PORT | FIELD_IDENTITY;

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SshHostEntry {
    pub alias: String,
    pub hostname: Option<String>,
    pub user: Option<String>,
    pub port: Option<u16>,
    pub identity_file: Option<String>,
}

impl SshHostEntry {
    fn empty(alias: &str) -> Self {
        Self {
            alias: alias.to_owned(),
            ..Self::default()
        }
    }
}

#[derive(Default)]
struct Section {
    patterns: Vec<String>,
    hostname: Option<String>,
    user: Option<String>,
    port: Option<u16>,
    identity_file: Option<String>,
}

impl Section {
    fn field_mask(&self) -> u8 {
        (u8::from(self.hostname.is_some()) * FIELD_HOSTNAME)
            | (u8::from(self.user.is_some()) * FIELD_USER)
            | (u8::from(self.port.is_some()) * FIELD_PORT)
            | (u8::from(self.identity_file.is_some()) * FIELD_IDENTITY)
    }

    fn apply_to(&self, entry: &mut SshHostEntry) {
        if entry.hostname.is_none() {
            entry.hostname = self.hostname.clone();
        }
        if entry.user.is_none() {
            entry.user = self.user.clone();
        }
        if entry.port.is_none() {
            entry.port = self.port;
        }
        if entry.identity_file.is_none() {
            entry.identity_file = self.identity_file.clone();
        }
    }
}

fn strip_inline_comment(line: &str) -> &str {
    let mut in_quotes = false;
    let mut prev_ws = true;
    for (idx, ch) in line.char_indices() {
        if ch == '"' {
            in_quotes = !in_quotes;
        } else if ch == '#' && !in_quotes && prev_ws {
            return &line[..idx];
        }
        prev_ws = ch.is_whitespace();
    }
    line
}

fn split_directive(trimmed: &str) -> Option<(&str, &str)> {
    if trimmed.is_empty() {
        return None;
    }
    let sep = trimmed.find(|c: char| c.is_whitespace() || c == '=')?;
    let key = trimmed[..sep].trim();
    let rest = trimmed[sep..].trim_start();
    let val = rest.strip_prefix('=').map_or(rest, str::trim_start).trim();
    (!key.is_empty() && !val.is_empty()).then_some((key, val))
}

fn unquote(val: &str) -> Option<String> {
    let trimmed = val.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return None;
    }
    let s = if let Some(inner) = trimmed.strip_prefix('"') {
        let body = inner.strip_suffix('"')?;
        if body.contains('"') {
            return None;
        }
        body.trim()
    } else if trimmed.contains('"') {
        return None;
    } else {
        trimmed
    };
    (!s.is_empty()).then(|| s.to_owned())
}

fn unquote_token(val: &str) -> Option<String> {
    let s = unquote(val)?;
    (!s.chars().any(char::is_whitespace)).then_some(s)
}

fn unquote_safe_token(val: &str) -> Option<String> {
    let s = unquote_token(val)?;
    (!s.starts_with('-') && !s.contains(['*', '?'])).then_some(s)
}

fn split_tokens(val: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    for ch in val.chars() {
        match ch {
            '"' => in_quotes = !in_quotes,
            c if c.is_whitespace() && !in_quotes => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            c if c.is_control() => return Vec::new(),
            c => cur.push(c),
        }
    }
    if in_quotes {
        return Vec::new();
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

#[derive(Clone, Eq, PartialEq, Hash)]
struct WildPat {
    pat: String,
    min_chars: usize,
}

impl WildPat {
    fn new(raw: &str) -> Self {
        let mut pat = String::with_capacity(raw.len());
        let mut min_chars = 0usize;
        let mut prev_star = false;
        for ch in raw.chars() {
            if ch == '*' {
                if !prev_star {
                    pat.push('*');
                    prev_star = true;
                }
            } else {
                pat.push(ch);
                min_chars += 1;
                prev_star = false;
            }
        }
        Self { pat, min_chars }
    }
}

fn has_wildcard(pat: &str) -> bool {
    pat.contains(['*', '?'])
}

fn consume_step(budget: &mut usize) -> bool {
    if *budget == 0 {
        return false;
    }
    *budget -= 1;
    true
}

fn wildcard_match_ascii(p: &[u8], t: &[u8], budget: &mut usize) -> Option<bool> {
    let (mut pi, mut ti, mut star, mut mark) = (0, 0, None, 0);
    while ti < t.len() {
        if !consume_step(budget) {
            return None;
        }
        if pi < p.len() && (p[pi] == b'?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == b'*' {
            star = Some(pi);
            pi += 1;
            mark = ti;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ti = mark;
        } else {
            return Some(false);
        }
    }
    Some(p[pi..].iter().all(|&b| b == b'*'))
}

fn wildcard_match_utf8(pattern: &str, text: &str, budget: &mut usize) -> Option<bool> {
    let (pb, tb) = (pattern.as_bytes(), text.as_bytes());
    let (mut pi, mut ti, mut star, mut mark) = (0, 0, None, 0);
    while ti < tb.len() {
        if !consume_step(budget) {
            return None;
        }
        if let (Some(pc), Some(tc)) = (pattern[pi..].chars().next(), text[ti..].chars().next())
            && pc != '*'
            && (pc == '?' || pc == tc)
        {
            pi += pc.len_utf8();
            ti += tc.len_utf8();
        } else if pb.get(pi) == Some(&b'*') {
            star = Some(pi);
            pi += 1;
            mark = ti;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += text[mark..].chars().next().map_or(1, char::len_utf8);
            ti = mark;
        } else {
            return Some(false);
        }
    }
    Some(pb[pi..].iter().all(|&b| b == b'*'))
}

fn wild_matches(wp: &WildPat, text: &str, budget: &mut usize) -> Option<bool> {
    if !consume_step(budget) {
        return None;
    }
    if wp.pat == "*" {
        return Some(true);
    }
    if wp.min_chars > text.len() {
        return Some(false);
    }
    if wp.pat.is_ascii() && text.is_ascii() {
        wildcard_match_ascii(wp.pat.as_bytes(), text.as_bytes(), budget)
    } else {
        wildcard_match_utf8(&wp.pat, text, budget)
    }
}

fn any_wild_matches(pats: &[WildPat], text: &str, budget: &mut usize, on_exhaust: bool) -> bool {
    for wp in pats {
        match wild_matches(wp, text, budget) {
            Some(true) => return true,
            Some(false) => {}
            None => return on_exhaust,
        }
    }
    false
}

struct WildSection<'a> {
    idx: usize,
    any_pos: bool,
    pos_wild: Vec<WildPat>,
    neg_exact: HashSet<&'a str>,
    neg_wild: Vec<WildPat>,
}

impl WildSection<'_> {
    fn is_negated_wild(&self, alias: &str, budget: &mut usize) -> bool {
        !self.neg_wild.is_empty() && any_wild_matches(&self.neg_wild, alias, budget, true)
    }

    fn matches(&self, alias: &str, budget: &mut usize) -> bool {
        if self.neg_exact.contains(alias) || self.is_negated_wild(alias, budget) {
            return false;
        }
        self.any_pos || any_wild_matches(&self.pos_wild, alias, budget, false)
    }
}

struct SectionIndex<'a> {
    sections: &'a [Section],
    exact_hits: HashMap<&'a str, Vec<usize>>,
    star_sections: Vec<usize>,
    wild_sections: Vec<WildSection<'a>>,
    exact_neg_wild: HashMap<usize, Vec<WildPat>>,
}

impl<'a> SectionIndex<'a> {
    fn build(sections: &'a [Section]) -> Self {
        let mut exact_hits: HashMap<&'a str, Vec<usize>> = HashMap::new();
        let mut star_sections = Vec::new();
        let mut wild_sections = Vec::new();
        let mut exact_neg_wild = HashMap::new();
        let mut covered_by_star = 0u8;

        for (idx, sec) in sections.iter().enumerate() {
            let mask = sec.field_mask();
            if mask == 0 || (mask & !covered_by_star) == 0 || sec.patterns.is_empty() {
                continue;
            }
            let mut neg_exact = HashSet::new();
            let mut neg_seen = HashSet::new();
            let mut neg_wild = Vec::new();
            let mut pos_exact = Vec::new();
            let mut pos_seen = HashSet::new();
            let mut pos_wild = Vec::new();
            let mut any_pos = false;
            let mut neg_star = false;

            for pat in &sec.patterns {
                if let Some(neg) = pat.strip_prefix('!') {
                    if neg.is_empty() {
                        continue;
                    }
                    if has_wildcard(neg) {
                        let wp = WildPat::new(neg);
                        if wp.pat == "*" {
                            neg_star = true;
                            break;
                        }
                        if neg_seen.insert(wp.clone()) {
                            neg_wild.push(wp);
                        }
                    } else {
                        neg_exact.insert(neg);
                    }
                } else if has_wildcard(pat) {
                    let wp = WildPat::new(pat);
                    if wp.pat == "*" {
                        any_pos = true;
                    } else if pos_seen.insert(wp.clone()) {
                        pos_wild.push(wp);
                    }
                } else {
                    pos_exact.push(pat.as_str());
                }
            }
            if neg_star {
                continue;
            }
            if any_pos && neg_exact.is_empty() && neg_wild.is_empty() {
                covered_by_star |= mask;
                star_sections.push(idx);
                continue;
            }
            let mut had_exact = false;
            for pat in pos_exact {
                if !neg_exact.contains(pat) {
                    let list = exact_hits.entry(pat).or_default();
                    if list.last() != Some(&idx) {
                        list.push(idx);
                    }
                    had_exact = true;
                }
            }
            if any_pos || !pos_wild.is_empty() {
                wild_sections.push(WildSection {
                    idx,
                    any_pos,
                    pos_wild,
                    neg_exact,
                    neg_wild,
                });
            } else if had_exact && !neg_wild.is_empty() {
                exact_neg_wild.insert(idx, neg_wild);
            }
        }
        Self {
            sections,
            exact_hits,
            star_sections,
            wild_sections,
            exact_neg_wild,
        }
    }

    fn resolve(&self, alias: &str, budget: &mut usize) -> SshHostEntry {
        let mut entry = SshHostEntry::empty(alias);
        if !is_valid_literal_alias(alias) {
            return entry;
        }
        let exact = self.exact_hits.get(alias).map_or(&[][..], Vec::as_slice);
        let stars = self.star_sections.as_slice();
        let wilds = self.wild_sections.as_slice();
        let (mut ei, mut si, mut wi) = (0, 0, 0);
        let mut filled = 0u8;

        while filled != ALL_FIELDS {
            if *budget == 0 {
                wi = wilds.len();
            }
            let next_e = exact.get(ei).copied();
            let next_s = stars.get(si).copied();
            let next_w = wilds.get(wi).map(|w| w.idx);
            let Some(cur) = [next_e, next_s, next_w].into_iter().flatten().min() else {
                break;
            };
            let hit_e = next_e == Some(cur);
            let hit_s = next_s == Some(cur);
            let hit_w = next_w == Some(cur);
            if hit_e {
                ei += 1;
            }
            if hit_s {
                si += 1;
            }
            if hit_w {
                wi += 1;
            }
            let sec = &self.sections[cur];
            let mask = sec.field_mask();
            if mask & !filled == 0 {
                continue;
            }
            let matched = if hit_s {
                true
            } else if hit_e && hit_w {
                !wilds[wi - 1].is_negated_wild(alias, budget)
            } else if hit_e {
                self.exact_neg_wild
                    .get(&cur)
                    .is_none_or(|nw| *budget > 0 && !any_wild_matches(nw, alias, budget, true))
            } else {
                wilds[wi - 1].matches(alias, budget)
            };
            if matched {
                sec.apply_to(&mut entry);
                filled |= mask;
            }
        }
        entry
    }
}

fn parse_sections(text: &str) -> Vec<Section> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut sections = vec![Section {
        patterns: vec!["*".into()],
        ..Section::default()
    }];
    for line in text.lines() {
        let bare = strip_inline_comment(line).trim();
        let Some((key, val)) = split_directive(bare) else {
            let head = bare.trim_end_matches(|c: char| c.is_whitespace() || c == '=');
            if head.eq_ignore_ascii_case("host") || head.eq_ignore_ascii_case("match") {
                sections.push(Section::default());
            }
            continue;
        };
        if key.eq_ignore_ascii_case("host") {
            sections.push(Section {
                patterns: split_tokens(val),
                ..Section::default()
            });
            continue;
        }
        if key.eq_ignore_ascii_case("match") {
            sections.push(Section::default());
            continue;
        }
        let Some(cur) = sections.last_mut() else {
            continue;
        };
        if key.eq_ignore_ascii_case("hostname") {
            cur.hostname = cur.hostname.take().or_else(|| unquote_safe_token(val));
        } else if key.eq_ignore_ascii_case("user") {
            cur.user = cur.user.take().or_else(|| unquote_safe_token(val));
        } else if key.eq_ignore_ascii_case("port") {
            cur.port = cur
                .port
                .or_else(|| unquote_token(val)?.parse::<u16>().ok().filter(|&p| p > 0));
        } else if key.eq_ignore_ascii_case("identityfile") {
            cur.identity_file = cur
                .identity_file
                .take()
                .or_else(|| unquote(val).filter(|s| !s.starts_with('-')));
        }
    }
    sections
}

fn is_valid_literal_alias(alias: &str) -> bool {
    !alias.is_empty()
        && alias.len() <= MAX_ALIAS_BYTES
        && !alias.starts_with('-')
        && !alias.contains(['*', '?', '!'])
        && !alias.chars().any(|c| c.is_control() || c.is_whitespace())
}

fn resolve_in(sections: &[Section], alias: &str) -> SshHostEntry {
    if !is_valid_literal_alias(alias) {
        return SshHostEntry::empty(alias);
    }
    let index = SectionIndex::build(sections);
    let mut budget = MAX_WILDCARD_STEPS;
    index.resolve(alias, &mut budget)
}

/// Parse literal `Host` aliases from `text`, skipping patterns containing `*`, `?`, or `!`,
/// deduplicated in first-seen order, and resolving each via OpenSSH first-match-wins rules.
pub fn parse_ssh_config(text: &str) -> Vec<SshHostEntry> {
    let sections = parse_sections(text);
    let index = SectionIndex::build(&sections);
    let mut budget = MAX_WILDCARD_STEPS;
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for pat in sections.iter().flat_map(|s| &s.patterns) {
        if is_valid_literal_alias(pat) && seen.insert(pat.as_str()) {
            out.push(index.resolve(pat, &mut budget));
        }
    }
    out
}

#[cfg(unix)]
fn open_nofollow_nonblock() -> i32 {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", _) => 0x0100 | 0x0004,
        ("linux", "aarch64" | "arm" | "powerpc" | "powerpc64") => 0o100000 | 0o4000,
        ("linux", "x86_64" | "x86" | "riscv64" | "loongarch64" | "s390x") => 0o400000 | 0o4000,
        _ => 0,
    }
}

fn has_parent_dir_component(path: &Path) -> bool {
    // On Windows verbatim (`\\?\`) paths, `Path::components()` yields `..` as
    // `Component::Normal("..")` and does not split on `/`.
    path.components().any(|c| match c {
        Component::ParentDir => true,
        Component::Normal(s) => s == "..",
        _ => false,
    }) || (cfg!(windows)
        && path
            .as_os_str()
            .as_encoded_bytes()
            .split(|&b| matches!(b, b'/' | b'\\'))
            .any(|seg| seg == b".."))
}

fn has_non_file_suffix(path: &Path) -> bool {
    let bytes = path.as_os_str().as_encoded_bytes();
    bytes.last().is_some_and(|b| matches!(b, b'/' | b'\\'))
        || bytes.ends_with(b"/.")
        || bytes.ends_with(b"\\.")
}

fn is_real_dir(dir: &Path) -> bool {
    let normalized = dir.components().as_path();
    normalized.is_absolute()
        && fs::symlink_metadata(normalized).is_ok_and(|meta| meta.file_type().is_dir())
}

/// Reads a regular, non-symlink file at `path` (up to `MAX_CONFIG_BYTES`, valid UTF-8)
/// using `O_NOFOLLOW | O_NONBLOCK` on Unix and verifying `dev`/`ino` parity.
/// Callers enforcing a real (non-symlink) parent directory should use `read_bounded_in`.
pub(super) fn read_bounded(path: &Path) -> Option<String> {
    if !path.is_absolute()
        || has_non_file_suffix(path)
        || path.file_name().is_none()
        || has_parent_dir_component(path)
    {
        return None;
    }
    let before = fs::symlink_metadata(path).ok()?;
    if !before.file_type().is_file() || before.len() > MAX_CONFIG_BYTES {
        return None;
    }
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(open_nofollow_nonblock());
    }
    let file = opts.open(path).ok()?;
    let opened = file.metadata().ok()?;
    if !opened.file_type().is_file() || opened.len() > MAX_CONFIG_BYTES {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if opened.dev() != before.dev() || opened.ino() != before.ino() {
            return None;
        }
    }
    let cap = usize::try_from(opened.len()).unwrap_or(0).min(64 * 1024);
    let mut buf = Vec::with_capacity(cap);
    file.take(MAX_CONFIG_BYTES + 1).read_to_end(&mut buf).ok()?;
    (buf.len() as u64 <= MAX_CONFIG_BYTES)
        .then(|| String::from_utf8(buf).ok())
        .flatten()
}

fn read_bounded_in(dir: &Path, name: &str) -> Option<String> {
    let dir = dir.components().as_path();
    if !is_real_dir(dir)
        || name.is_empty()
        || matches!(name, "." | "..")
        || name.contains(['/', '\\'])
    {
        return None;
    }
    read_bounded(&dir.join(name))
}

fn validate_home_dir(raw: Option<&OsStr>) -> Option<PathBuf> {
    let raw = raw.filter(|v| !v.is_empty())?;
    let path = PathBuf::from(raw);
    if !path.is_absolute() || has_parent_dir_component(&path) {
        return None;
    }
    Some(path)
}

fn default_home_dir() -> Option<PathBuf> {
    #[cfg(unix)]
    {
        // Do not fall back to `getpwuid_r` when `HOME` is unset or empty.
        let home = std::env::var_os("HOME");
        validate_home_dir(home.as_deref())
    }
    #[cfg(not(unix))]
    {
        let home = dirs::home_dir();
        validate_home_dir(home.as_deref().map(Path::as_os_str))
    }
}

fn read_default_config() -> Option<String> {
    if crate::credentials::os_keychain_denied() {
        return None;
    }
    read_bounded_in(&default_home_dir()?.join(".ssh"), "config")
}

/// Return literal host aliases from `~/.ssh/config` (empty when denied, missing, or > 512 KiB).
pub fn list_ssh_config_hosts() -> Vec<String> {
    read_default_config()
        .map(|text| {
            parse_ssh_config(&text)
                .into_iter()
                .map(|e| e.alias)
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
pub(super) fn resolve_ssh_host_in(text: &str, alias: &str) -> SshHostEntry {
    resolve_in(&parse_sections(text), alias)
}

/// Resolve `alias` against `~/.ssh/config` (empty fields when denied, missing, or not found).
pub fn resolve_ssh_host(alias: &str) -> SshHostEntry {
    if !is_valid_literal_alias(alias) {
        return SshHostEntry::empty(alias);
    }
    match read_default_config() {
        Some(text) => resolve_in(&parse_sections(&text), alias),
        None => SshHostEntry::empty(alias),
    }
}

#[cfg(test)]
#[path = "ssh_config_tests.rs"]
mod tests;
