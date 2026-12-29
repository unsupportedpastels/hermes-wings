//! Gateway requests behind the Review tool.

use serde_json::{Value, json};

use super::super::files::api::{display_text, git_root, is_plain_relative, join};
use super::super::files::ignore::is_excluded_name;
use crate::live_rest::percent_encode;
use crate::live_rest_ext::{MAX_LARGE_JSON_BYTES, MAX_SMALL_JSON_BYTES, RestTarget, send_json};

const MAX_FILES: usize = 20_000;
pub(super) const MAX_DIFF_LINES: usize = 50_000;
const MAX_LINE_CHARS: usize = 2_000;

/// Which changes are listed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum DiffScope {
    #[default]
    Uncommitted,
    Branch,
    LastTurn,
}

impl DiffScope {
    pub(crate) const ALL: [Self; 3] = [Self::Uncommitted, Self::Branch, Self::LastTurn];

    pub(crate) const fn key(self) -> &'static str {
        match self {
            Self::Uncommitted => "uncommitted",
            Self::Branch => "branch",
            Self::LastTurn => "lastTurn",
        }
    }
    pub(crate) fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|v| v.key() == key)
    }
}

/// One changed file; `path` is relative to the repository.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Change {
    pub(crate) path: String,
    pub(crate) added: u64,
    pub(crate) removed: u64,
    pub(crate) status: char,
    pub(crate) staged: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LineKind {
    Hunk,
    Context,
    Added,
    Removed,
}

/// One line of a diff, with its line number in the old or new file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DiffLine {
    pub(crate) kind: LineKind,
    pub(crate) number: Option<u64>,
    pub(crate) text: String,
}

/// Whether pull requests can be opened, and the branch's existing one.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ShipInfo {
    pub(crate) ready: bool,
    pub(crate) url: Option<String>,
}

fn get(t: &RestTarget, path: &str, pairs: &[(&str, &str)], cap: usize) -> Result<Value, String> {
    let mut query: Vec<String> = pairs
        .iter()
        .map(|(k, v)| format!("{k}={}", percent_encode(v)))
        .collect();
    query.extend(
        t.profile
            .as_deref()
            .map(|p| format!("profile={}", percent_encode(p))),
    );
    send_json(t, "GET", path, Some(query.join("&")), None, cap).map_err(|e| e.to_string())
}

fn post(t: &RestTarget, path: &str, body: &Value) -> Result<Value, String> {
    let profile = t
        .profile
        .as_deref()
        .map(|p| format!("profile={}", percent_encode(p)));
    send_json(t, "POST", path, profile, Some(body), MAX_SMALL_JSON_BYTES).map_err(|e| e.to_string())
}

/// Canonical path on the same machine as Review, including for linked folders.
pub(super) fn identity(t: &RestTarget, path: &str) -> Option<(String, Option<String>)> {
    let info = get(t, "/api/fs/stat", &[("path", path)], MAX_SMALL_JSON_BYTES).ok()?;
    Some((
        info["path"].as_str()?.to_owned(),
        info["stamp"].as_str().map(str::to_owned),
    ))
}

/// The server's own name for a folder, seen in what it lists there. `None` for an empty folder.
pub(super) fn real_folder(t: &RestTarget, dir: &str) -> Option<String> {
    let listed = get(t, "/api/fs/list", &[("path", dir)], MAX_LARGE_JSON_BYTES).ok()?;
    let row = &listed["entries"][0];
    let folder = row["path"].as_str()?.strip_suffix(row["name"].as_str()?)?;
    Some(folder.to_owned())
}

/// The repository holding `cwd`; every other request is made from its top folder.
pub(crate) fn repo(t: &RestTarget, cwd: &str) -> Option<String> {
    git_root(t, cwd)
}

pub(crate) fn list(
    t: &RestTarget,
    repo: &str,
    scope: DiffScope,
    base: Option<&str>,
) -> Result<Vec<Change>, String> {
    if scope == DiffScope::LastTurn && base.is_none() {
        return Ok(Vec::new());
    }
    let mut pairs = vec![("path", repo), ("scope", scope.key())];
    pairs.extend(base.map(|b| ("base", b)));
    let value = get(t, "/api/git/review/list", &pairs, MAX_LARGE_JSON_BYTES)?;
    let rows = value["files"].as_array().map_or(&[][..], Vec::as_slice);
    let hidden = |p: &str| p.split('/').any(|part| is_excluded_name(part, false));
    Ok(rows
        .iter()
        .filter_map(|row| {
            let path = row["path"].as_str()?;
            (is_plain_relative(path) && !hidden(path)).then(|| Change {
                path: path.to_owned(),
                added: row["added"].as_u64().unwrap_or(0),
                removed: row["removed"].as_u64().unwrap_or(0),
                status: row["status"]
                    .as_str()
                    .and_then(|v| v.chars().next())
                    .unwrap_or('M'),
                staged: row["staged"].as_bool() == Some(true),
            })
        })
        .take(MAX_FILES)
        .collect())
}

pub(crate) fn diff(
    t: &RestTarget,
    repo: &str,
    change: &Change,
    scope: DiffScope,
    base: Option<&str>,
) -> Result<Vec<DiffLine>, String> {
    let file = join(repo, &change.path);
    let staged = if change.staged { "true" } else { "false" };
    let mut pairs = vec![
        ("path", repo),
        ("file", file.as_str()),
        ("scope", scope.key()),
        ("staged", staged),
    ];
    pairs.extend(base.map(|b| ("base", b)));
    let value = get(t, "/api/git/review/diff", &pairs, MAX_LARGE_JSON_BYTES)?;
    Ok(parse_diff(value["diff"].as_str().unwrap_or_default()))
}

/// Reads a unified diff, dropping the file header.
pub(crate) fn parse_diff(raw: &str) -> Vec<DiffLine> {
    let (mut old, mut new, mut in_hunk) = (0, 0, false);
    let mut out = Vec::new();
    for line in raw.lines() {
        if out.len() == MAX_DIFF_LINES {
            break;
        }
        if let Some(rest) = line.strip_prefix("@@ -") {
            let start = |text: &str| -> u64 {
                let digits: String = text.chars().take_while(char::is_ascii_digit).collect();
                digits.parse().unwrap_or(0)
            };
            old = start(rest);
            new = rest.split_once('+').map_or(0, |(_, tail)| start(tail));
            in_hunk = true;
            out.push(DiffLine {
                kind: LineKind::Hunk,
                number: None,
                text: display_text(line, MAX_LINE_CHARS),
            });
            continue;
        }
        if !in_hunk {
            if line.starts_with("Binary files ") {
                out.push(DiffLine {
                    kind: LineKind::Hunk,
                    number: None,
                    text: display_text(line, MAX_LINE_CHARS),
                });
            }
            continue;
        }
        let (kind, number) = match line.as_bytes().first() {
            Some(b'+') => {
                new += 1;
                (LineKind::Added, new - 1)
            }
            Some(b'-') => {
                old += 1;
                (LineKind::Removed, old - 1)
            }
            Some(b'\\') => continue,
            Some(b' ') | None => {
                old += 1;
                new += 1;
                (LineKind::Context, new - 1)
            }
            Some(_) => {
                in_hunk = false;
                continue;
            }
        };
        out.push(DiffLine {
            kind,
            number: Some(number),
            text: display_text(line.get(1..).unwrap_or_default(), MAX_LINE_CHARS),
        });
    }
    out
}

/// A change to the index or working tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mutation {
    Stage,
    Unstage,
    Revert,
}

/// Names exactly one file to git. A plain name could be read as a pattern, so reverting a file
/// called `*` would discard every file.
pub(crate) fn literal_pathspec(path: &str) -> String {
    let plain = !path.starts_with(':') && !path.contains(['*', '?', '[', '\\']);
    if plain {
        path.to_owned()
    } else {
        format!(":(literal){path}")
    }
}

/// Applies `mutation` to one file, or to every change when `file` is `None`.
pub(crate) fn mutate(
    t: &RestTarget,
    repo: &str,
    mutation: Mutation,
    file: Option<&str>,
) -> Result<(), String> {
    if file.is_some_and(|f| !is_plain_relative(f)) {
        return Err("invalid path".to_owned());
    }
    let route = match mutation {
        Mutation::Stage => "/api/git/review/stage",
        Mutation::Unstage => "/api/git/review/unstage",
        Mutation::Revert => "/api/git/review/revert",
    };
    let body = json!({ "path": repo, "file": file.map(literal_pathspec) });
    post(t, route, &body).map(drop)
}

/// The commit checked out in `cwd`.
pub(crate) fn head(t: &RestTarget, cwd: &str) -> Option<String> {
    let pairs = [("path", cwd), ("ref", "HEAD")];
    let value = get(t, "/api/git/review/rev-parse", &pairs, MAX_SMALL_JSON_BYTES).ok()?;
    let sha = value["sha"].as_str()?;
    let valid = (7..=64).contains(&sha.len()) && sha.bytes().all(|b| b.is_ascii_hexdigit());
    valid.then(|| sha.to_owned())
}

pub(crate) fn commit(t: &RestTarget, repo: &str, message: &str, push: bool) -> Result<(), String> {
    let body = json!({ "path": repo, "message": message, "push": push });
    post(t, "/api/git/review/commit", &body).map(drop)
}

pub(crate) fn ship_info(t: &RestTarget, repo: &str) -> ShipInfo {
    let pairs = [("path", repo)];
    let Ok(value) = get(t, "/api/git/review/ship-info", &pairs, MAX_SMALL_JSON_BYTES) else {
        return ShipInfo::default();
    };
    ShipInfo {
        ready: value["ghReady"].as_bool() == Some(true),
        url: value["pr"]["url"].as_str().map(str::to_owned),
    }
}

/// Opens a pull request for the branch, returning its address.
pub(crate) fn create_pr(t: &RestTarget, repo: &str) -> Result<Option<String>, String> {
    let value = post(t, "/api/git/review/create-pr", &json!({ "path": repo }))?;
    Ok(value["url"].as_str().map(str::to_owned))
}

/// The pending diff and recent commit subjects, for drafting a message.
pub(crate) fn commit_context(t: &RestTarget, repo: &str) -> Result<(String, String), String> {
    let pairs = [("path", repo)];
    let route = "/api/git/review/commit-context";
    let value = get(t, route, &pairs, MAX_LARGE_JSON_BYTES)?;
    let text = |k: &str| value[k].as_str().unwrap_or_default().to_owned();
    Ok((text("diff"), text("recent")))
}
