//! Safe path resolution, local symlink checks, and inline-image rewriting for Markdown previews.

use std::collections::HashMap;
use std::path::Path;

use wings_transcript::file_markdown::{is_file_href, is_http_url};
use wings_transcript::markdown::{Block, Inline};
use wings_webview::policy::{FileScopeContext, sensitive_file_block_reason};

use crate::inline_preview_fetch::is_contained_path;

/// Cap on distinct relative images fetched per Markdown preview.
pub(super) const MAX_PREVIEW_IMAGES: usize = 32;

/// Rewrites safe relative/file raster images in `blocks` to `preview-img:{n}` keys and clears
/// disallowed ones. Returns deduplicated `(key, resolved_path)` fetch pairs.
pub(super) fn rewrite_images(
    blocks: &mut [Block],
    file_path: &str,
    root: &str,
) -> Vec<(String, String)> {
    let mut by_path = HashMap::new();
    let mut list = Vec::new();
    visit_blocks(blocks, file_path, root, &mut by_path, &mut list);
    list
}

fn visit_blocks(
    blocks: &mut [Block],
    file_path: &str,
    root: &str,
    by_path: &mut HashMap<String, String>,
    list: &mut Vec<(String, String)>,
) {
    for block in blocks {
        match block {
            Block::Heading { inlines, .. }
            | Block::Paragraph(inlines)
            | Block::Footnote { inlines, .. } => {
                visit_inlines(inlines, file_path, root, by_path, list);
            }
            Block::BulletList(items) | Block::OrderedList { items, .. } => {
                for item in items {
                    visit_inlines(&mut item.inlines, file_path, root, by_path, list);
                    visit_blocks(&mut item.children, file_path, root, by_path, list);
                }
            }
            Block::Blockquote(inner) | Block::Callout { blocks: inner, .. } => {
                visit_blocks(inner, file_path, root, by_path, list);
            }
            Block::Table { headers, rows } => {
                for cell in headers {
                    visit_inlines(cell, file_path, root, by_path, list);
                }
                for row in rows {
                    for cell in row {
                        visit_inlines(cell, file_path, root, by_path, list);
                    }
                }
            }
            Block::CodeBlock { .. } | Block::MathBlock(_) | Block::Rule => {}
        }
    }
}

fn visit_inlines(
    inlines: &mut [Inline],
    file_path: &str,
    root: &str,
    by_path: &mut HashMap<String, String>,
    list: &mut Vec<(String, String)>,
) {
    for inline in inlines {
        match inline {
            Inline::Bold(xs) | Inline::Italic(xs) | Inline::Strikethrough(xs) => {
                visit_inlines(xs, file_path, root, by_path, list);
            }
            Inline::Image { url, .. } => {
                if url.is_empty()
                    || is_http_url(url)
                    || url
                        .get(..11)
                        .is_some_and(|p| p.eq_ignore_ascii_case("data:image/"))
                {
                    continue;
                }
                let allowed = is_file_href(url)
                    .then(|| resolve_contained_path(file_path, root, url))
                    .flatten()
                    .filter(|(p, _)| is_inline_raster(p));
                let Some((resolved, _)) = allowed else {
                    url.clear();
                    continue;
                };
                if let Some(key) = by_path.get(&resolved) {
                    *url = key.clone();
                } else if list.len() < MAX_PREVIEW_IMAGES {
                    let key = format!("preview-img:{}", list.len());
                    by_path.insert(resolved.clone(), key.clone());
                    list.push((key.clone(), resolved));
                    *url = key;
                } else {
                    url.clear();
                }
            }
            _ => {}
        }
    }
}

fn is_inline_raster(path: &str) -> bool {
    let ext = path.rsplit('.').next().unwrap_or_default();
    ["png", "jpg", "jpeg", "gif", "webp"]
        .iter()
        .any(|k| ext.eq_ignore_ascii_case(k))
}

fn is_windows_drive(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'/' | b'\\')
}

fn note_directory(file_path: &str) -> Option<&str> {
    let cut = file_path.rfind(['/', '\\'])?;
    if cut == 0 {
        return Some("/");
    }
    let bytes = file_path.as_bytes();
    if cut == 2 && bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Some(&file_path[..=cut]);
    }
    Some(&file_path[..cut])
}

/// Unwraps `#preview/...` or `#preview:...` hashes (`preview-targets.ts:31-41`).
pub(super) fn unwrap_preview_hash(raw: &str) -> Option<String> {
    let rest = raw
        .strip_prefix("#preview/")
        .map(|s| format!("/{s}"))
        .or_else(|| raw.strip_prefix("#preview:").map(str::to_owned))?;
    (!rest.trim().is_empty()).then(|| decode_hash_fragment(&rest))
}

/// Resolves a file link or image path relative to `file_path`, ensuring it stays inside `root`
/// and is not a sensitive file. Returns `(normalized_path, optional_fragment)`.
pub(super) fn resolve_contained_path(
    file_path: &str,
    root: &str,
    raw_target: &str,
) -> Option<(String, Option<String>)> {
    let raw = raw_target.trim();
    if raw.is_empty()
        || root.trim().is_empty()
        || raw.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return None;
    }
    let (before_hash, fragment) = match raw.split_once('#') {
        Some((p, f)) => (p, (!f.is_empty()).then(|| f.to_owned())),
        None => (raw, None),
    };
    let before_query = before_hash.split_once('?').map_or(before_hash, |(p, _)| p);
    let stripped = strip_local_file_url(before_query)?;
    if stripped.is_empty() || stripped.starts_with("//") || stripped.starts_with("\\\\") {
        return None;
    }
    let decoded = percent_decode_strict(stripped)?;
    if decoded.is_empty()
        || decoded.starts_with('~')
        || decoded.starts_with("//")
        || decoded.starts_with("\\\\")
        || decoded.chars().any(char::is_control)
    {
        return None;
    }
    let normalized = normalize_path(file_path, &decoded)?;
    if !is_contained_path(root, &normalized) {
        return None;
    }
    if sensitive_file_block_reason(&normalized, &FileScopeContext::default()).is_some() {
        return None;
    }
    Some((normalized, fragment))
}

pub(in super::super) fn strip_local_file_url(raw: &str) -> Option<&str> {
    if !raw
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case("file:"))
    {
        return Some(raw);
    }
    let head = raw.get(..8)?;
    let tail = &raw.as_bytes()[8..];
    if !head.eq_ignore_ascii_case("file:///") || tail.starts_with(b"/") || tail.starts_with(b"\\") {
        return None;
    }
    let path_part = &raw[7..];
    Some(if is_windows_drive(&path_part[1..]) {
        &path_part[1..]
    } else {
        path_part
    })
}

fn normalize_path(file_path: &str, decoded: &str) -> Option<String> {
    let (drive, mut parts): (Option<&str>, Vec<&str>) = if is_windows_drive(decoded) {
        (Some(&decoded[..2]), Vec::new())
    } else if decoded.starts_with(['/', '\\']) {
        (None, Vec::new())
    } else {
        let base = note_directory(file_path)?;
        if is_windows_drive(base) {
            (
                Some(&base[..2]),
                base[2..]
                    .split(['/', '\\'])
                    .filter(|s| !s.is_empty())
                    .collect(),
            )
        } else {
            (
                None,
                base.split(['/', '\\']).filter(|s| !s.is_empty()).collect(),
            )
        }
    };
    let tail = if is_windows_drive(decoded) {
        &decoded[2..]
    } else {
        decoded
    };
    for seg in tail.split(['/', '\\']) {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    let joined = parts.join("/");
    Some(match drive {
        Some(d) if joined.is_empty() => format!("{d}/"),
        Some(d) => format!("{d}/{joined}"),
        None => format!("/{joined}"),
    })
}

/// On the local machine, ensures an existing target (including symlinks) resolves inside `root`
/// and is not a sensitive file. Missing targets are left to the gateway's missing-file notice.
pub(super) fn is_local_safe(root: &str, path: &str) -> bool {
    let target = Path::new(path);
    if target.symlink_metadata().is_err() {
        return true;
    }
    let (Ok(real_root), Ok(real_target)) =
        (std::fs::canonicalize(root), std::fs::canonicalize(target))
    else {
        return false;
    };
    if !real_target.starts_with(&real_root) {
        return false;
    }
    let real_str = real_target.to_string_lossy();
    sensitive_file_block_reason(&real_str, &FileScopeContext::default()).is_none()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub(in super::super) fn percent_decode_strict(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hi = hex_val(*bytes.get(i + 1)?)?;
            let lo = hex_val(*bytes.get(i + 2)?)?;
            let byte = (hi << 4) | lo;
            if byte == 0 {
                return None;
            }
            out.push(byte);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Decodes a `#fragment`, preserving raw text on malformed `%` escapes.
pub(super) fn decode_hash_fragment(raw: &str) -> String {
    percent_decode_strict(raw).unwrap_or_else(|| raw.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_contained_path_handles_relative_and_blocks_escapes() {
        let file = "/work/notes/a.md";
        let root = "/work";
        assert_eq!(
            resolve_contained_path(file, root, "b.md"),
            Some(("/work/notes/b.md".to_owned(), None))
        );
        assert_eq!(
            resolve_contained_path(file, root, "../other.md#Part%201"),
            Some(("/work/other.md".to_owned(), Some("Part%201".to_owned())))
        );
        assert_eq!(
            resolve_contained_path(file, root, "my%20note.md?x=1"),
            Some(("/work/notes/my note.md".to_owned(), None))
        );
        assert_eq!(
            resolve_contained_path(file, root, "file:///work/sub/c.md"),
            Some(("/work/sub/c.md".to_owned(), None))
        );
        assert_eq!(
            resolve_contained_path("C:\\work\\notes\\a.md", "C:\\work", "..\\b.md"),
            Some(("C:/work/b.md".to_owned(), None))
        );
        assert_eq!(
            resolve_contained_path("C:\\work\\notes\\a.md", "C:\\work", "file:///C:/work/b.md"),
            Some(("C:/work/b.md".to_owned(), None))
        );
        for bad in [
            "../../etc/passwd",
            "..%2f..%2fetc%2fpasswd",
            "..%5c..%5cetc%5cpasswd",
            "/etc/passwd",
            "/work-other/a.md",
            "file:///etc/passwd",
            "file://evil.example/work/a.md",
            "file://localhost/work/a.md",
            "file:////unc/share/a.md",
            "~/secret.md",
            "//evil.example/a.md",
            "\\\\server\\share\\a.md",
            "../.env",
            "a%00.md",
            "",
        ] {
            assert_eq!(
                resolve_contained_path(file, root, bad),
                None,
                "expected refusal for {bad}"
            );
        }
        assert_eq!(
            resolve_contained_path("C:\\work\\a.md", "C:\\work", "C:\\other\\b.md"),
            None
        );
        assert_eq!(resolve_contained_path(file, "", "b.md"), None);
    }
}
