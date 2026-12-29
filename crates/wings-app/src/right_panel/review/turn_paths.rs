//! Tool paths belong to the gateway, not the computer drawing the panel.
use super::{Change, api, join, parent};
use crate::live_rest_ext::RestTarget;

/// Most folders looked at above a deleted file.
const MAX_DELETED_FOLDERS: usize = 8;

fn windows(path: &str) -> bool {
    let bytes = path.as_bytes();
    (bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'/' | b'\\'))
        || path.starts_with("\\\\")
}

pub(super) fn absolute(cwd: &str, path: &str) -> Option<String> {
    if path.is_empty() || path.chars().any(char::is_control) {
        return None;
    }
    // Leave .. intact until the gateway has resolved any links in front of it.
    if windows(cwd) {
        if windows(path) {
            return Some(path.into());
        }
        if path.starts_with(['/', '\\']) || path.as_bytes().get(1) == Some(&b':') {
            return None;
        }
    } else if path.starts_with('/') {
        return Some(path.into());
    } else if windows(path) || !cwd.starts_with('/') {
        return None;
    }
    Some(join(cwd, path))
}

fn clean(raw: &str) -> String {
    let path = if windows(raw) {
        raw.replace('\\', "/")
    } else {
        raw.to_owned()
    };
    let mut parts = Vec::new();
    for s in path.split('/') {
        match s {
            "" | "." => (),
            ".." => {
                parts.pop();
            }
            _ => parts.push(s),
        }
    }
    let prefix = if path.starts_with("//") {
        "//"
    } else if path.starts_with('/') {
        "/"
    } else {
        ""
    };
    format!("{prefix}{}", parts.join("/"))
}

fn is_under(root: &str, path: &str) -> bool {
    let rest = clean(path);
    rest.strip_prefix(&clean(root))
        .is_some_and(|rest| rest.starts_with('/'))
}

/// `path` with its nearest folder that still holds something under the server's name for it: the
/// chat's folder can be a link or a short Windows name (`RUNNER~1`).
fn through_real_folder(t: &RestTarget, path: &str) -> Option<String> {
    let mut dir = parent(path);
    for _ in 0..MAX_DELETED_FOLDERS {
        if dir.is_empty() {
            return None;
        }
        if let Some(real) = api::real_folder(t, dir) {
            let rest = path[dir.len()..].trim_start_matches(['/', '\\']);
            return Some(join(&real, rest));
        }
        dir = parent(dir);
    }
    None
}

/// A canonical path and identity supplied by the file server. On case-insensitive
/// volumes stat can preserve the caller's spelling, while git uses the index's.
pub(super) struct Target {
    pub path: String,
    pub repo: Option<String>,
    stamp: Option<String>,
}

impl Target {
    pub fn resolve(t: &RestTarget, path: &str) -> Self {
        let info = api::identity(t, path);
        let resolved = info.as_ref().map_or(path, |(s, _)| s.as_str());
        let repo = api::repo(t, resolved);
        // The server cannot resolve a deleted file, but it did resolve the repository.
        let renamed = repo
            .as_deref()
            .filter(|root| info.is_none() && !is_under(root, path))
            .and_then(|_| through_real_folder(t, path));
        Self {
            path: renamed.unwrap_or_else(|| resolved.to_owned()),
            repo,
            stamp: info.and_then(|(_, stamp)| stamp),
        }
    }

    pub fn matches<'a>(&self, t: &RestTarget, files: &'a [Change]) -> Option<&'a Change> {
        let root = self.repo.as_deref()?;
        let target = clean(&self.path);
        let full = |f: &Change| clean(&join(root, &f.path));
        if let Some(hit) = files.iter().find(|f| full(f) == target) {
            return Some(hit);
        }
        // Never guess by basename or assume the client OS tells us anything
        // about the server's case rules. Require an unambiguous alias.
        let key = target.to_lowercase();
        let mut candidates = files.iter().filter(|f| full(f).to_lowercase() == key);
        let candidate = candidates.next()?;
        if candidates.next().is_some() {
            return None;
        }
        let stamp = self.stamp.as_ref()?;
        let (_, other) = api::identity(t, &join(root, &candidate.path))?;
        if other.as_ref() == Some(stamp) {
            return Some(candidate);
        }
        // Some gateway stamps include the supplied spelling. Only accept a
        // spelling difference when a successful lookup sees a single name
        // in the same parent; two case-sensitive siblings must stay distinct.
        let actual = full(candidate);
        let (parent, name) = actual.rsplit_once('/')?;
        if target.rsplit_once('/')?.0 != parent {
            return None;
        }
        let entries = super::files::api::list_raw(t, parent).ok()?;
        let mut same = entries
            .iter()
            .filter(|e| e.name.to_lowercase() == name.to_lowercase());
        (same.next()?.name == name && same.next().is_none()).then_some(candidate)
    }
}
