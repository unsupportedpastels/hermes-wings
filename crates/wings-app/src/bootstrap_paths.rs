//! Discovery helpers for the bundled Portal `dist-webapp` directory.

use std::path::{Path, PathBuf};

const WEBAPP_DIR_NAME: &str = "dist-webapp";
const WEBAPP_INDEX_FILE: &str = "index.html";

fn has_webapp_index(dir: &Path) -> bool {
    std::fs::symlink_metadata(dir).is_ok_and(|meta| meta.file_type().is_dir())
        && std::fs::symlink_metadata(dir.join(WEBAPP_INDEX_FILE))
            .is_ok_and(|meta| meta.file_type().is_file())
}

pub(super) fn resolve_webapp_dir_in(
    explicit: Option<&Path>,
    exe_dir: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(dir) = explicit {
        return dir.is_dir().then(|| dir.to_path_buf());
    }
    let exe_dir = exe_dir?;
    if let Some(contents) = exe_dir.parent() {
        let bundled = contents.join("Resources").join(WEBAPP_DIR_NAME);
        if has_webapp_index(&bundled) {
            return Some(bundled);
        }
    }
    let sibling = exe_dir.join(WEBAPP_DIR_NAME);
    if has_webapp_index(&sibling) {
        return Some(sibling);
    }
    in_checkout(exe_dir)
}

fn in_checkout(exe_dir: &Path) -> Option<PathBuf> {
    let dir = checkout_of(exe_dir)?.join("webapp").join(WEBAPP_DIR_NAME);
    has_webapp_index(&dir).then_some(dir)
}

/// The repository a plain `cargo build` ran in: `<repo>/target[/<triple>]/<profile>`.
pub(crate) fn checkout_of(exe_dir: &Path) -> Option<&Path> {
    if !["debug", "release"].iter().any(|p| exe_dir.ends_with(p)) {
        return None;
    }
    let mut above = exe_dir.ancestors().skip(2).take(2);
    above.find(|repo| repo.join("Cargo.toml").is_file())
}

/// Resolves the Portal `dist-webapp` directory in precedence order:
/// 1. Explicit `--webapp-dir` CLI path (when it is an existing directory).
/// 2. macOS `.app` bundle directory `<exe_dir>/../Resources/dist-webapp` containing `index.html`.
/// 3. Sibling directory `<exe_dir>/dist-webapp` containing `index.html` (Windows/portable layout).
/// 4. `webapp/dist-webapp` of the repository when the executable is still in its `target/` directory.
pub fn resolve_webapp_dir(explicit: Option<&Path>) -> Option<PathBuf> {
    if let Some(dir) = explicit {
        return resolve_webapp_dir_in(Some(dir), None);
    }
    let exe = std::env::current_exe().ok()?;
    resolve_webapp_dir_in(None, exe.parent())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_pages(dir: &Path) {
        std::fs::create_dir_all(dir).expect("mkdir pages");
        std::fs::write(dir.join(WEBAPP_INDEX_FILE), b"<!doctype html>").expect("write index");
    }

    #[test]
    fn a_plain_cargo_build_uses_the_pages_of_its_repository() {
        let name = format!("wings-checkout-pages-{}", std::process::id());
        let repo = std::env::temp_dir().join(name);
        let _ = std::fs::remove_dir_all(&repo);
        let pages = repo.join("webapp").join(WEBAPP_DIR_NAME);
        write_pages(&pages);
        let plain = repo.join("target").join("release");
        let triple = repo.join("target").join("some-triple").join("debug");
        let found = |dir: &Path| resolve_webapp_dir_in(None, Some(dir));

        // Without a manifest it is not a repository.
        assert_eq!(found(&plain), None);
        std::fs::write(repo.join("Cargo.toml"), b"[workspace]").expect("write Cargo.toml");
        assert_eq!(found(&plain), Some(pages.clone()));
        assert_eq!(found(&triple), Some(pages));
        // An installed copy and test programs never look there.
        assert_eq!(found(&repo.join("app").join("bin")), None);
        assert_eq!(found(&plain.join("deps")), None);

        // Pages next to the program and `--webapp-dir` still come first.
        let sibling = plain.join(WEBAPP_DIR_NAME);
        write_pages(&sibling);
        assert_eq!(found(&plain), Some(sibling));
        let explicit = repo.join("custom");
        write_pages(&explicit);
        assert_eq!(
            resolve_webapp_dir_in(Some(&explicit), Some(&plain)),
            Some(explicit)
        );
        let _ = std::fs::remove_dir_all(&repo);
    }
}
