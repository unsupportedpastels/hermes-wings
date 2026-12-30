//! Gateway requests behind the Files panel. Every call runs on a worker thread against one
//! captured [`RestTarget`], so a path can only reach the gateway and profile it came from.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{Value, json};

use wings_protocol::http_proxy::{MAX_DOWNLOAD_BODY_BYTES, MAX_TEXT_BODY_BYTES, READ_TEXT_PATH};

use super::doc::Doc;
use super::ignore::{Rules, is_excluded_name};
use crate::inline_preview_fetch::{is_contained_path, path_key};
use crate::live_client::media_fetch as mf;
use crate::live_rest::percent_encode;
use crate::live_rest_ext::{
    FileFetchParams, MAX_MEDIA_PROXY_BODY_BYTES, MAX_SMALL_JSON_BYTES, RestError, RestTarget,
    download_fs_file, send_json,
};

/// Largest accepted folder listing or text preview response.
const MAX_LIST_BYTES: usize = 4 * 1024 * 1024;
/// Most entries kept for one folder.
const MAX_ENTRIES: usize = 10_000;
/// Text beyond this size is shown only when asked for, and beyond the second not at all.
pub(super) const LARGE_BYTES: u64 = 8 * 1024 * 1024;
const MAX_TEXT_BYTES: u64 = 64 * 1024 * 1024;
/// Bounds on one file search.
const MAX_SEARCH_DIRS: usize = 600;
pub(crate) const MAX_SEARCH_HITS: usize = 200;
/// Most ignored folders probed for being their own repository in one listing.
const MAX_NESTED_PROBES: usize = 32;

/// One file or folder in the tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Entry {
    pub(crate) name: String,
    pub(crate) path: String,
    pub(crate) is_dir: bool,
}

/// How a file differs from the last commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ChangeKind {
    Added,
    Modified,
    Conflicted,
}

/// What the preview shows for a file.
#[derive(Clone, Debug)]
pub(crate) enum Preview {
    Text {
        doc: Doc,
        /// The end of the file is missing.
        truncated: bool,
    },
    Image {
        mime: String,
        bytes: Vec<u8>,
    },
    /// Does not look like text.
    Binary,
    /// Larger than is read without asking. `readable` when it can be shown anyway.
    Large {
        size: Option<u64>,
        readable: bool,
    },
    /// There is no such file any more.
    Missing,
}

/// A preview, and what tells whether the file has changed since.
#[derive(Clone, Debug)]
pub(crate) struct Loaded {
    pub(crate) preview: Result<Preview, String>,
    pub(crate) stamp: Option<String>,
}

fn query(target: &RestTarget, pairs: &[(&str, &str)]) -> Option<String> {
    let mut parts: Vec<String> = pairs
        .iter()
        .map(|(k, v)| format!("{k}={}", percent_encode(v)))
        .collect();
    if let Some(profile) = target.profile.as_deref() {
        parts.push(format!("profile={}", percent_encode(profile)));
    }
    if let Some(sid) = target.session_id.as_deref() {
        parts.push(format!("session_id={}", percent_encode(sid)));
    }
    Some(parts.join("&"))
}

fn get(
    target: &RestTarget,
    path: &str,
    pairs: &[(&str, &str)],
    cap: usize,
) -> Result<Value, RestError> {
    send_json(target, "GET", path, query(target, pairs), None, cap)
}

/// Returns `path` relative to `base` with `/` separators, or `None` when it lies outside.
pub(crate) fn relative_to(base: &str, path: &str) -> Option<String> {
    if !is_contained_path(base, path) {
        return None;
    }
    let base = base.trim_end_matches(['/', '\\']);
    let rest = path.get(base.len()..)?;
    Some(rest.trim_matches(['/', '\\']).replace('\\', "/"))
}

fn clean(path: &str) -> &str {
    let trimmed = path.trim_end_matches(['/', '\\']);
    if trimmed.is_empty() { path } else { trimmed }
}

/// Rewrites `path` from under `from` to the matching path under `to`, keeping `to`'s separator.
pub(crate) fn rebase(from: &str, to: &str, path: &str) -> Option<String> {
    let rel = relative_to(from, path)?;
    if rel.is_empty() {
        return Some(clean(to).to_owned());
    }
    let sep = if to.contains('\\') && !to.contains('/') {
        "\\"
    } else {
        "/"
    };
    Some(join(to, &rel.replace('/', sep)))
}

/// Returns `true` when `name` is one path segment. Control characters such as `\r` (macOS
/// `Icon\r`) and `\n` stay allowed so linked folders match unlinked listings; without separators,
/// NUL, `.`, or `..` (and trimmed `.`/`..` rejected by `relative_to`), `join(dir, name)` stays in `dir`.
fn is_child_name(name: &str) -> bool {
    !name.is_empty() && !matches!(name, "." | "..") && !name.contains(['/', '\\', '\0'])
}

/// Returns the parent folder when `path` is a direct child named `name` with no `.`/`..` parts.
fn split_direct_child<'a>(path: &'a str, name: &str) -> Option<&'a str> {
    if !is_child_name(name) {
        return None;
    }
    let trimmed = path.trim_end_matches(['/', '\\']);
    let (parent, leaf) = trimmed.rsplit_once(['/', '\\'])?;
    let parent = if parent.is_empty() && trimmed.starts_with('/') && !trimmed.starts_with("//") {
        "/"
    } else {
        parent
    };
    (leaf == name && relative_to(parent, trimmed).as_deref() == Some(name)).then_some(parent)
}

/// Keeps only direct children of `dir`, so a listing can never introduce a foreign path.
///
/// When `dir` is a symlink or a Windows 8.3 short name, the gateway resolves it and returns
/// entries under the single real folder. Those are accepted only when no row already matches
/// `dir`, every valid row shares one normalized parent that is neither an ancestor nor a
/// descendant of `dir`, and every returned path is anchored back under `dir`.
fn parse_entries(dir: &str, value: &Value) -> (Vec<Entry>, Option<String>) {
    let rows = value["entries"].as_array().map_or(&[][..], Vec::as_slice);
    let mut direct = Vec::new();
    let mut resolved = Vec::new();
    for row in rows {
        let (Some(name), Some(path)) = (row["name"].as_str(), row["path"].as_str()) else {
            continue;
        };
        let is_dir = row["isDirectory"].as_bool() == Some(true);
        if !name.is_empty() && relative_to(dir, path).as_deref() == Some(name) {
            direct.push(Entry {
                name: name.to_owned(),
                path: path.to_owned(),
                is_dir,
            });
            if direct.len() == MAX_ENTRIES {
                break;
            }
        } else if direct.is_empty()
            && resolved.len() < MAX_ENTRIES
            && let Some(parent) = split_direct_child(path, name)
        {
            resolved.push((parent, name, is_dir));
        }
    }
    if !direct.is_empty() {
        return (direct, None);
    }
    let Some((first_parent, _, _)) = resolved.first().copied() else {
        return (Vec::new(), None);
    };
    if is_contained_path(dir, first_parent) || is_contained_path(first_parent, dir) {
        return (Vec::new(), None);
    }
    let want = path_key(first_parent);
    if !resolved
        .iter()
        .all(|(parent, _, _)| path_key(parent) == want)
    {
        return (Vec::new(), None);
    }
    let entries = resolved
        .into_iter()
        .map(|(_, name, is_dir)| Entry {
            name: name.to_owned(),
            path: join(dir, name),
            is_dir,
        })
        .collect();
    (entries, Some(clean(first_parent).to_owned()))
}

fn list_raw_resolved(
    target: &RestTarget,
    dir: &str,
) -> Result<(Vec<Entry>, Option<String>), String> {
    let value =
        get(target, "/api/fs/list", &[("path", dir)], MAX_LIST_BYTES).map_err(|e| e.to_string())?;
    match value["error"].as_str() {
        Some(code) => Err(code.to_owned()),
        None => Ok(parse_entries(dir, &value)),
    }
}

pub(crate) fn list_raw(target: &RestTarget, dir: &str) -> Result<Vec<Entry>, String> {
    list_raw_resolved(target, dir).map(|(rows, _)| rows)
}

/// Ignore rules and repository roots already read during one job.
#[derive(Clone, Default)]
pub(crate) struct IgnoreCache {
    roots: HashMap<String, Option<String>>,
    rules: HashMap<String, Option<Rules>>,
    /// Server-resolved paths learned for aliased folders (symlinks or short Windows names).
    real_dirs: HashMap<String, String>,
    /// Listings of the job in progress, so one folder is not listed twice for it.
    listed: HashMap<String, Vec<Entry>>,
}

impl IgnoreCache {
    /// Keeps what a finished job learned.
    pub(crate) fn absorb(&mut self, job: Self) {
        self.roots.extend(job.roots);
        self.rules.extend(job.rules);
        self.real_dirs.extend(job.real_dirs);
    }
    /// The server's real path for `root`, when its listing came back under another name.
    pub(crate) fn real_root(&self, root: &str) -> Option<&str> {
        self.real_dirs.get(clean(root)).map(String::as_str)
    }
    /// Looks the rules up again, and whether the workspace has become a repository.
    pub(crate) fn forget_rules(&mut self, root: &str) {
        self.rules.clear();
        if self.roots.get(root).is_some_and(Option::is_none) {
            self.roots.remove(root);
        }
    }
    pub(crate) fn forget_rule(&mut self, dir: &str) {
        let key = clean(dir);
        self.rules.remove(key);
        if let Some(real) = self.real_dirs.get(key) {
            self.rules.remove(real.as_str());
        }
    }
    fn git_root(&mut self, target: &RestTarget, dir: &str) -> Option<String> {
        if let Some(found) = self.roots.get(dir) {
            return found.clone();
        }
        let root = git_root(target, dir);
        self.roots.insert(dir.to_owned(), root.clone());
        root
    }

    fn rules_at(&mut self, target: &RestTarget, dir: &str, listed_key: &str) -> Option<Rules> {
        let key = clean(dir);
        if let Some(found) = self.rules.get(key) {
            return found.clone();
        }
        let rows = match self.listed.get(listed_key) {
            Some(rows) => rows.clone(),
            None => list_raw(target, dir).unwrap_or_default(),
        };
        let mut rows = rows.into_iter();
        let file = rows.find(|e| e.name == ".gitignore" && !e.is_dir);
        let rules = file.and_then(|e| {
            let pairs = [("path", e.path.as_str()), ("full", "true")];
            let value = get(target, "/api/fs/read-text", &pairs, MAX_LIST_BYTES).ok()?;
            value["text"].as_str().map(Rules::parse)
        });
        self.rules.insert(key.to_owned(), rules.clone());
        rules
    }

    /// Drops entries the repository ignores, keeping folders that are repositories themselves.
    fn filter(
        &mut self,
        target: &RestTarget,
        root: &str,
        dir: &str,
        real_dir: Option<&str>,
        rows: Vec<Entry>,
    ) -> Vec<Entry> {
        let repo = self
            .git_root(target, dir)
            .or_else(|| self.git_root(target, root));
        let Some(repo) = repo else { return rows };
        let resolved = real_dir.unwrap_or(dir);
        let asked_key = clean(dir);
        let resolved_key = path_key(resolved);
        let mut chain: Vec<(String, Rules)> = Vec::new();
        for folder in ancestors(&repo, resolved) {
            let listed_key = if real_dir.is_some() && path_key(&folder) == resolved_key {
                asked_key
            } else {
                clean(&folder)
            };
            if let Some(rules) = self.rules_at(target, &folder, listed_key) {
                chain.push((folder, rules));
            }
        }
        if chain.is_empty() {
            return rows;
        }
        let mut probes = 0;
        rows.into_iter()
            .filter(|row| {
                let real_path = real_dir.map(|r| join(r, &row.name));
                let check = real_path.as_deref().unwrap_or(&row.path);
                let ignored = chain.iter().any(|(base, rules)| {
                    relative_to(base, check).is_some_and(|rel| rules.ignores(&rel, row.is_dir))
                });
                if !ignored {
                    return true;
                }
                probes += usize::from(row.is_dir);
                row.is_dir
                    && probes <= MAX_NESTED_PROBES
                    && self
                        .git_root(target, &row.path)
                        .is_some_and(|r| relative_to(&r, check).as_deref() == Some(""))
            })
            .collect()
    }
}

/// Lists `repo`, then every folder below it on the way to `dir`.
fn ancestors(repo: &str, dir: &str) -> Vec<String> {
    let mut out = vec![clean(repo).to_owned()];
    let Some(rel) = relative_to(repo, dir) else {
        return out;
    };
    for part in rel.split('/').filter(|p| !p.is_empty()) {
        let next = join(out.last().map_or("", String::as_str), part);
        out.push(next);
    }
    out
}

/// Joins `name` onto `dir` using the separator the gateway's paths already use.
pub(crate) fn join(dir: &str, name: &str) -> String {
    let sep = if dir.contains('\\') && !dir.contains('/') {
        '\\'
    } else {
        '/'
    };
    format!("{}{sep}{name}", dir.trim_end_matches(['/', '\\']))
}

/// Lists one folder of the tree rooted at `root`, applying the hidden-file rules.
pub(crate) fn list_dir(
    target: &RestTarget,
    root: &str,
    dir: &str,
    show_ignored: bool,
    cache: &mut IgnoreCache,
) -> Result<Vec<Entry>, String> {
    if !is_contained_path(root, dir) {
        return Err("EACCES".to_owned());
    }
    let (mut rows, real_dir) = list_raw_resolved(target, dir)?;
    if let Some(real) = &real_dir {
        cache.real_dirs.insert(clean(dir).to_owned(), real.clone());
    }
    cache.listed.insert(clean(dir).to_owned(), rows.clone());
    rows.retain(|e| !is_excluded_name(&e.name, show_ignored));
    if show_ignored || rows.is_empty() {
        return Ok(rows);
    }
    Ok(cache.filter(target, root, dir, real_dir.as_deref(), rows))
}

/// Finds files whose relative path contains every word of `needle`, nearest folders first.
pub(crate) fn search(
    target: &RestTarget,
    root: &str,
    needle: &str,
    show_ignored: bool,
    cancelled: &AtomicBool,
) -> Vec<Entry> {
    let words: Vec<String> = needle.split_whitespace().map(str::to_lowercase).collect();
    let (mut hits, mut cache) = (Vec::new(), IgnoreCache::default());
    let mut seen = HashSet::from([root.to_owned()]);
    let mut queue = VecDeque::from([root.to_owned()]);
    let mut visited = 0;
    while let Some(dir) = queue.pop_front() {
        if words.is_empty() || visited == MAX_SEARCH_DIRS || cancelled.load(Ordering::Relaxed) {
            break;
        }
        visited += 1;
        for entry in list_dir(target, root, &dir, show_ignored, &mut cache).unwrap_or_default() {
            if entry.is_dir {
                if seen.insert(entry.path.clone()) {
                    queue.push_back(entry.path);
                }
                continue;
            }
            let rel = relative_to(root, &entry.path).unwrap_or_default();
            let rel = rel.to_lowercase();
            if words.iter().all(|w| rel.contains(w)) {
                hits.push(entry);
                if hits.len() == MAX_SEARCH_HITS {
                    return hits;
                }
            }
        }
    }
    hits
}

/// Returns the repository folder holding `dir`, when there is one.
pub(crate) fn git_root(target: &RestTarget, dir: &str) -> Option<String> {
    let value = get(
        target,
        "/api/fs/git-root",
        &[("path", dir)],
        MAX_SMALL_JSON_BYTES,
    );
    let root = value.ok()?["root"].as_str()?.to_owned();
    (!root.trim().is_empty()).then_some(root)
}

/// Maps changed files under `root` to how they changed.
pub(crate) fn changes(
    target: &RestTarget,
    root: &str,
    cache: &mut IgnoreCache,
) -> HashMap<String, ChangeKind> {
    let Some(repo) = cache.git_root(target, root) else {
        return HashMap::new();
    };
    let pairs = [("path", root)];
    let Ok(value) = get(target, "/api/git/status", &pairs, MAX_LIST_BYTES) else {
        return HashMap::new();
    };
    let status = if value["files"].is_array() {
        &value
    } else {
        &value["status"]
    };
    let real_root = cache.real_root(root).map(str::to_owned);
    let rows = status["files"].as_array().map_or(&[][..], Vec::as_slice);
    rows.iter()
        .filter_map(|row| {
            let kind = if row["conflicted"].as_bool() == Some(true) {
                ChangeKind::Conflicted
            } else if row["untracked"].as_bool() == Some(true) {
                ChangeKind::Added
            } else {
                ChangeKind::Modified
            };
            let raw = join(&repo, row["path"].as_str()?.trim_end_matches('/'));
            let path = real_root
                .as_deref()
                .and_then(|real| rebase(real, root, &raw))
                .unwrap_or(raw);
            Some((path, kind))
        })
        .collect()
}

/// Returns `true` when the gateway says it can rename files.
pub(crate) fn can_rename(target: &RestTarget) -> bool {
    let value = send_json(
        target,
        "GET",
        "/api/status",
        query(target, &[]),
        None,
        MAX_LIST_BYTES,
    );
    value.is_ok_and(|v| v["fs_rename"].as_bool() == Some(true))
}

fn is_raster(path: &str) -> bool {
    let ext = path.rsplit('.').next().unwrap_or_default();
    ["png", "jpg", "jpeg", "gif", "webp", "bmp"]
        .iter()
        .any(|k| ext.eq_ignore_ascii_case(k))
}

/// The file's size, and a value that differs whenever the file does, without reading it.
fn stat(target: &RestTarget, path: &str) -> Result<(Option<u64>, Option<String>), RestError> {
    let pairs = [("path", path)];
    let value = get(target, "/api/fs/stat", &pairs, MAX_SMALL_JSON_BYTES)?;
    let stamp = value["stamp"].as_str().map(str::to_owned);
    Ok((value["size"].as_u64(), stamp))
}

/// What tells whether the file has changed. `None` from a gateway that cannot tell.
pub(crate) fn stamp(target: &RestTarget, path: &str) -> Option<String> {
    stat(target, path).ok()?.1
}

/// Reads `path` for the preview. With `anyway`, a file that is large or does not look like text
/// is read as text.
pub(crate) fn preview(target: &RestTarget, path: &str, anyway: bool) -> Loaded {
    // Asked first, so that a change while the file is read is noticed the next time.
    let (size, stamp) = stat(target, path).unwrap_or_default();
    let preview = if is_raster(path) && !anyway {
        read_image(target, path, size)
    } else if size.is_some_and(|s| s > if anyway { MAX_TEXT_BYTES } else { LARGE_BYTES }) {
        Ok(large(size))
    } else {
        read_text(target, path, anyway)
    };
    Loaded { preview, stamp }
}

fn large(size: Option<u64>) -> Preview {
    let readable = size.is_some_and(|s| s <= MAX_TEXT_BYTES);
    Preview::Large { size, readable }
}

/// What a refusal to read means for the preview.
fn refused(error: &RestError, size: Option<u64>) -> Result<Preview, String> {
    match error.status() {
        Some(413) => Ok(large(size.filter(|s| *s > MAX_TEXT_BYTES))),
        Some(404) => Ok(Preview::Missing),
        _ => Err(error.to_string()),
    }
}

pub(super) fn read_image(
    target: &RestTarget,
    path: &str,
    size: Option<u64>,
) -> Result<Preview, String> {
    let (route, pairs) = ("/api/fs/read-data-url", [("path", path)]);
    let value = match get(target, route, &pairs, MAX_MEDIA_PROXY_BODY_BYTES) {
        Ok(value) => value,
        Err(e) if e.status() == Some(413) => {
            let readable = false;
            return Ok(Preview::Large { size, readable });
        }
        Err(e) => return refused(&e, size),
    };
    let image = value["dataUrl"].as_str().and_then(mf::decode_data_image);
    Ok(image.map_or(Preview::Binary, |t| Preview::Image {
        mime: t.mime,
        bytes: t.bytes.to_vec(),
    }))
}

/// Reads a text file, the whole of it with `anyway`.
pub(crate) fn read_text(target: &RestTarget, path: &str, anyway: bool) -> Result<Preview, String> {
    let (all, some) = ([("path", path), ("full", "true")], [("path", path)]);
    let (pairs, cap): (&[_], _) = if anyway {
        (&all, MAX_TEXT_BODY_BYTES)
    } else {
        (&some, MAX_DOWNLOAD_BODY_BYTES)
    };
    let value = match get(target, READ_TEXT_PATH, pairs, cap) {
        Ok(value) => value,
        Err(e) => return refused(&e, None),
    };
    let size = value["byteSize"].as_u64();
    if !anyway && value["binary"].as_bool() == Some(true) {
        return Ok(Preview::Binary);
    }
    if !anyway && size.is_some_and(|s| s > LARGE_BYTES) {
        // A gateway that does not tell sizes beforehand.
        return Ok(large(size));
    }
    Ok(Preview::Text {
        doc: Doc::new(value["text"].as_str().unwrap_or_default())
            .for_preview(path, value["language"].as_str().unwrap_or_default()),
        truncated: value["truncated"].as_bool() == Some(true),
    })
}

/// A file that is still only in the message being written.
pub(super) fn preview_bytes(name: &str, data: &[u8]) -> Preview {
    let text = std::str::from_utf8(data).ok();
    let text = text.filter(|text| !text.contains('\0'));
    text.map_or(Preview::Binary, |text| Preview::Text {
        doc: Doc::new(text).colored(name),
        truncated: false,
    })
}

/// Makes gateway text safe to lay out on one line.
pub(crate) fn display_text(raw: &str, max: usize) -> String {
    let mut out = String::with_capacity(raw.len().min(max));
    for c in raw.chars().take(max) {
        match c {
            '\t' => out.push_str("    "),
            c if c.is_control() => out.push('\u{fffd}'),
            c => out.push(c),
        }
    }
    out
}

/// Returns `true` when `path` stays below the folder it is relative to.
pub(crate) fn is_plain_relative(path: &str) -> bool {
    !path.contains('\0')
        && path
            .split('/')
            .all(|p| !matches!(p, "" | "." | ".." | ".git"))
}

/// Returns `true` when `name` is one plain file name.
pub(crate) fn is_valid_name(name: &str) -> bool {
    !name.is_empty()
        && !matches!(name, "." | "..")
        && !name
            .chars()
            .any(|c| c.is_control() || matches!(c, '/' | '\\'))
}

/// Renames `path` in place, returning its new path.
pub(crate) fn rename(target: &RestTarget, path: &str, name: &str) -> Result<String, String> {
    if !is_valid_name(name) {
        return Err("invalid entry name".to_owned());
    }
    let body = json!({ "path": path, "name": name });
    let value = send_json(
        target,
        "POST",
        "/api/fs/rename",
        query(target, &[]),
        Some(&body),
        MAX_SMALL_JSON_BYTES,
    );
    let value = value.map_err(|e| e.to_string())?;
    let renamed = value["path"].as_str().unwrap_or(path);
    Ok(renamed.to_owned())
}

/// Downloads `path` from the gateway.
pub(crate) fn download(target: &RestTarget, path: &str, max: usize) -> Result<Vec<u8>, String> {
    let params = FileFetchParams {
        path,
        session_id: target.session_id.as_deref(),
        ticket: None,
        range: None,
        max_bytes: max,
    };
    download_fs_file(target, &params)
        .map(|r| r.body)
        .map_err(|e| e.to_string())
}

/// Confirms that `path` on this computer is the entry the gateway lists, so a forwarded
/// gateway on another machine can never cause a local file to be moved to the Trash.
pub(crate) fn is_same_local_entry(target: &RestTarget, entry: &Entry) -> bool {
    let local = std::path::Path::new(&entry.path);
    let Ok(meta) = local.symlink_metadata() else {
        return false;
    };
    if entry.is_dir {
        let Ok(rows) = list_raw(target, &entry.path) else {
            return false;
        };
        return meta.is_dir()
            && rows
                .iter()
                .all(|e| local.join(&e.name).symlink_metadata().is_ok());
    }
    let pairs = [("path", entry.path.as_str())];
    let Ok(value) = get(target, "/api/fs/stat", &pairs, MAX_SMALL_JSON_BYTES) else {
        return false;
    };
    // The gateway describes the file behind a link, so compare that file.
    let Ok(real) = local.metadata() else {
        return false;
    };
    let modified = real
        .modified()
        .ok()
        .and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs_f64() * 1_000.0);
    let same_time = modified
        .zip(value["mtimeMs"].as_f64())
        .is_some_and(|(a, b)| (a - b).abs() < 2.0);
    value["size"].as_u64() == Some(real.len()) && same_time
}
