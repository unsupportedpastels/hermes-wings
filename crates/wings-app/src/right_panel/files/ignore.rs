//! Names hidden from the file tree, and a small `.gitignore` matcher.
//!
//! The matcher covers comments, negation, anchoring, directory-only patterns, `*`, `?`, `**`,
//! and character classes. Matching never backtracks exponentially, so a hostile
//! `.gitignore` cannot stall the worker thread.

/// Names never shown unless the project opted into ignored files.
const ALWAYS_EXCLUDED: &[&str] = &["env", "out", "vendor", "coverage"];

/// Names never shown at all.
const NEVER_SHOWN: &[&str] = &[
    ".git",
    ".hg",
    ".svn",
    "node_modules",
    "bower_components",
    ".venv",
    "venv",
    "__pycache__",
    ".mypy_cache",
    ".pytest_cache",
    ".ruff_cache",
    ".tox",
    ".gradle",
    ".idea",
    "dist",
    "build",
    "target",
    "Pods",
    ".next",
    ".nuxt",
    ".svelte-kit",
    ".output",
    ".turbo",
    ".parcel-cache",
    ".cache",
    ".terraform",
    ".expo",
    ".angular",
    ".DS_Store",
    "Thumbs.db",
];

/// Most rules read from one `.gitignore`.
const MAX_RULES: usize = 2_000;

/// Returns `true` when `name` is hidden whatever `.gitignore` says.
pub(crate) fn is_excluded_name(name: &str, show_ignored: bool) -> bool {
    NEVER_SHOWN.contains(&name) || (!show_ignored && ALWAYS_EXCLUDED.contains(&name))
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Rule {
    negated: bool,
    dir_only: bool,
    segments: Vec<Vec<char>>,
}

/// Parsed rules of one `.gitignore`, matched against paths relative to its folder.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Rules(Vec<Rule>);

impl Rules {
    pub(crate) fn parse(text: &str) -> Self {
        let rules = text.lines().filter_map(parse_rule).take(MAX_RULES);
        Self(rules.collect())
    }

    /// Returns `true` when `rel` (slash separated) or one of its parent folders is ignored.
    pub(crate) fn ignores(&self, rel: &str, is_dir: bool) -> bool {
        let parts: Vec<Vec<char>> = rel
            .split('/')
            .filter(|p| !p.is_empty())
            .map(|p| p.chars().collect())
            .collect();
        (1..=parts.len()).any(|n| self.verdict(&parts[..n], n < parts.len() || is_dir))
    }

    fn verdict(&self, path: &[Vec<char>], is_dir: bool) -> bool {
        self.0
            .iter()
            .rev()
            .find(|r| (is_dir || !r.dir_only) && path_matches(&r.segments, path))
            .is_some_and(|r| !r.negated)
    }
}

fn parse_rule(raw: &str) -> Option<Rule> {
    let line = raw.strip_suffix('\r').unwrap_or(raw);
    if line.starts_with('#') {
        return None;
    }
    let mut line = line;
    while line.ends_with(' ') && !line.ends_with("\\ ") {
        line = &line[..line.len() - 1];
    }
    let (negated, line) = line.strip_prefix('!').map_or((false, line), |l| (true, l));
    let (dir_only, line) = line.strip_suffix('/').map_or((false, line), |l| (true, l));
    if line.is_empty() {
        return None;
    }
    let anchored = line.contains('/');
    let mut segments: Vec<Vec<char>> = line
        .split('/')
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().collect())
        .collect();
    if segments.is_empty() {
        return None;
    }
    if !anchored {
        segments.insert(0, vec!['*', '*']);
    }
    Some(Rule {
        negated,
        dir_only,
        segments,
    })
}

/// Matches whole path segments, where a `**` segment spans any number of them.
fn path_matches(pattern: &[Vec<char>], path: &[Vec<char>]) -> bool {
    let (mut p, mut s, mut star) = (0, 0, None);
    while s < path.len() {
        if pattern.get(p).is_some_and(|seg| seg == &['*', '*']) {
            star = Some((p, s));
            p += 1;
            // A trailing `**` matches everything inside, but not the folder itself.
            if p == pattern.len() {
                return true;
            }
        } else if pattern.get(p).is_some_and(|seg| glob(seg, &path[s])) {
            p += 1;
            s += 1;
        } else if let Some((sp, ss)) = star {
            star = Some((sp, ss + 1));
            p = sp + 1;
            s = ss + 1;
        } else {
            return false;
        }
    }
    p == pattern.len()
}

/// Matches one path segment against a pattern with `*`, `?`, `[...]`, and `\` escapes.
fn glob(pattern: &[char], text: &[char]) -> bool {
    let (mut p, mut t, mut star) = (0, 0, None);
    while t < text.len() {
        if pattern.get(p) == Some(&'*') {
            star = Some((p, t));
            p += 1;
            continue;
        }
        if let Some(next) = match_one(pattern, p, text[t]) {
            p = next;
            t += 1;
        } else if let Some((sp, st)) = star {
            star = Some((sp, st + 1));
            p = sp + 1;
            t = st + 1;
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|&c| c == '*')
}

/// Matches `c` at `pattern[p]`, returning the index after the consumed pattern item.
fn match_one(pattern: &[char], p: usize, c: char) -> Option<usize> {
    match *pattern.get(p)? {
        '?' => Some(p + 1),
        '\\' => {
            let lit = pattern.get(p + 1).copied().unwrap_or('\\');
            (lit == c).then_some((p + 2).min(pattern.len()))
        }
        '[' => {
            let Some(end) = class_end(pattern, p) else {
                return (c == '[').then_some(p + 1);
            };
            let body = &pattern[p + 1..end];
            let (negated, body) = match body.first() {
                Some('!' | '^') => (true, &body[1..]),
                _ => (false, body),
            };
            (class_contains(body, c) != negated).then_some(end + 1)
        }
        lit => (lit == c).then_some(p + 1),
    }
}

fn class_end(pattern: &[char], open: usize) -> Option<usize> {
    let mut i = open + 1;
    if matches!(pattern.get(i), Some('!' | '^')) {
        i += 1;
    }
    // A `]` straight after the opening is a literal member.
    i += 1;
    while i < pattern.len() {
        if pattern[i] == ']' {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn class_contains(body: &[char], c: char) -> bool {
    let mut i = 0;
    while i < body.len() {
        if i + 2 < body.len() && body[i + 1] == '-' {
            if (body[i]..=body[i + 2]).contains(&c) {
                return true;
            }
            i += 3;
        } else {
            if body[i] == c {
                return true;
            }
            i += 1;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_gitignore_rules() {
        let r = Rules::parse("# note\n*.log\n!keep.log\n/top\nsecret/\na/**/z\n[ab]?.txt\n\\#x\n");
        for (path, dir, want) in [
            ("x.log", false, true),
            ("deep/x.log", false, true),
            ("keep.log", false, false),
            ("top", false, true),
            ("deep/top", false, false),
            ("secret", true, true),
            ("secret", false, false),
            ("secret/inner.txt", false, true),
            ("a/z", false, true),
            ("a/b/c/z", false, true),
            ("a1.txt", false, true),
            ("c1.txt", false, false),
            ("#x", false, true),
            ("plain", false, false),
        ] {
            assert_eq!(r.ignores(path, dir), want, "{path}");
        }
    }

    #[test]
    fn hostile_patterns_finish_quickly() {
        let started = std::time::Instant::now();
        let r = Rules::parse(&format!("{}b\n{}b", "*a".repeat(200), "**/a/".repeat(200)));
        assert!(!r.ignores(&"a".repeat(2_000), false));
        assert!(!r.ignores(&"a/".repeat(1_000), true));
        assert!(started.elapsed().as_secs() < 20);
    }

    #[test]
    fn excluded_names_follow_the_toggle() {
        assert!(is_excluded_name("vendor", false) && !is_excluded_name("vendor", true));
        assert!(is_excluded_name(".git", false) && is_excluded_name(".git", true));
        assert!(!is_excluded_name("src", false));
    }
}
