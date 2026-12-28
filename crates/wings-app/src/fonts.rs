//! Optional font directory discovery and safe GPUI text-system registration.
//!
//! Reads `.ttf` and `.otf` payloads from a user-supplied directory, an app
//! bundle's `<exe_dir>/../Resources/fonts` directory, or a sibling
//! `<exe_dir>/fonts` directory beside the executable. Unsupported (such as
//! `.woff2`) or unreadable entries are skipped without panicking, and
//! `add_fonts` errors are logged via [`wings_platform::app_log`] and ignored.

#[path = "katex_cmap.rs"]
mod katex_cmap;

use std::borrow::Cow;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use gpui::App;
use wings_platform::app_log;
use wings_protocol::credentials::os_keychain_denied;
use wings_ui::WingsAssets;

use crate::bootstrap::bootstrap_paths::checkout_of;
use crate::upstream::bridge_ops::themes::open_regular_readonly;

const SUPPORTED_EXTENSIONS: [&str; 2] = ["ttf", "otf"];
const ASSET_FONT_PREFIX: &str = "fonts/";
const FONTS_DIR_NAME: &str = "fonts";
const REPOSITORY_FONTS_DIR: &str = "crates/wings-icons/assets/fonts";
const BUNDLED_RESOURCES_DIR_NAME: &str = "Resources";
const WINGS_SANS_PREFIX: &str = "WingsSans-";
const WINGS_SANS_SUFFIX: &str = ".ttf";
const REJECTED_FONT_NOTE: &str = "ignored font rejected by text system";
/// Maximum size of a single font file read from disk (16 MiB; largest bundled
/// `.ttf` is `JetBrainsMono-Italic.ttf` at 274,076 bytes).
const MAX_FONT_BYTES: u64 = 16 * 1024 * 1024;

/// Expected bundled outline font filenames copied from
/// `crates/wings-icons/assets/fonts/` into `Contents/Resources/fonts/` (or a
/// sibling `fonts/` directory).
///
/// Static `WingsSans-{Light,Regular,Medium,SemiBold,Bold}.ttf` instances are
/// instantiated from the upstream variable `MonaSans.ttf` (`wdth=100`, `wght`
/// 300..=700) and renamed offline to `"Wings Sans"` (see `WingsSans-OFL.txt`)
/// to satisfy OFL 1.1 Condition 3 without using the Reserved Font Name
/// `"Mona"`. Static faces are needed because GPUI `0.3.0`'s `AppleTextSystem`
/// loads only the single default descriptor via
/// `CTFontManagerCreateFontDescriptorFromData` (which for `MonaSans.ttf` is
/// `MonaSans-ExtraLight`, `wght=200`) and never applies
/// `kCTFontVariationAttribute`, while `CosmicTextSystem` likewise passes `&[]`
/// variation coordinates. The legacy variable `MonaSans.ttf` is retired from
/// `assets/fonts/` (retained only in `dist-webapp/assets/` for the webview).
pub const BUNDLED_FONT_FILES: [&str; 19] = [
    "JetBrainsMono-Bold.ttf",
    "JetBrainsMono-Italic.ttf",
    "JetBrainsMono-Regular.ttf",
    "KaTeX_AMS-Regular.ttf",
    "KaTeX_Main-Bold.ttf",
    "KaTeX_Main-Regular.ttf",
    "KaTeX_Math-BoldItalic.ttf",
    "KaTeX_Math-Italic.ttf",
    "KaTeX_Size1-Regular.ttf",
    "KaTeX_Size2-Regular.ttf",
    "KaTeX_Size3-Regular.ttf",
    "KaTeX_Size4-Regular.ttf",
    "NotoSansThai.ttf",
    "Oswald.ttf",
    "WingsSans-Bold.ttf",
    "WingsSans-Light.ttf",
    "WingsSans-Medium.ttf",
    "WingsSans-Regular.ttf",
    "WingsSans-SemiBold.ttf",
];

/// A single discovered font file ready for [`WingsAssets::with_font`] and
/// GPUI text-system registration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FontAsset {
    pub asset_path: String,
    pub bytes: Cow<'static, [u8]>,
}

fn is_wings_sans_ttf_name(name: &str) -> bool {
    name.strip_prefix(WINGS_SANS_PREFIX)
        .and_then(|stem| stem.strip_suffix(WINGS_SANS_SUFFIX))
        .is_some_and(|stem| !stem.is_empty())
}

fn has_bundled_fonts(dir: &Path) -> bool {
    if !fs::symlink_metadata(dir).is_ok_and(|meta| meta.file_type().is_dir()) {
        return false;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    entries.filter_map(Result::ok).any(|entry| {
        entry
            .file_name()
            .to_str()
            .is_some_and(is_wings_sans_ttf_name)
            && fs::symlink_metadata(entry.path()).is_ok_and(|meta| meta.file_type().is_file())
    })
}

fn resolve_fonts_dir_with(explicit: Option<&Path>, exe_dir: Option<&Path>) -> Option<PathBuf> {
    if let Some(dir) = explicit {
        return dir.is_dir().then(|| dir.to_path_buf());
    }
    let exe_dir = exe_dir?;
    if let Some(contents) = exe_dir.parent() {
        let bundled = contents
            .join(BUNDLED_RESOURCES_DIR_NAME)
            .join(FONTS_DIR_NAME);
        if has_bundled_fonts(&bundled) {
            return Some(bundled);
        }
    }
    let sibling = exe_dir.join(FONTS_DIR_NAME);
    if has_bundled_fonts(&sibling) {
        return Some(sibling);
    }
    let included = checkout_of(exe_dir)?.join(REPOSITORY_FONTS_DIR);
    has_bundled_fonts(&included).then_some(included)
}

/// Resolves the effective fonts directory in precedence order:
/// 1. Explicit `--fonts-dir` CLI path (when it is an existing directory).
/// 2. macOS `.app` bundle directory `<exe_dir>/../Resources/fonts` containing
///    at least one regular non-symlink `WingsSans-*.ttf` file.
/// 3. Sibling directory `<exe_dir>/fonts` containing at least one regular
///    non-symlink `WingsSans-*.ttf` file (Windows/portable layout).
/// 4. The fonts of the repository when the executable is still in its `target/` directory.
pub fn resolve_fonts_dir(explicit: Option<&Path>) -> Option<PathBuf> {
    if let Some(dir) = explicit {
        if let Some(resolved) = resolve_fonts_dir_with(Some(dir), None) {
            return Some(resolved);
        }
        log_font_note("explicit fonts directory not found");
        return None;
    }
    let exe = std::env::current_exe().ok()?;
    let resolved = resolve_fonts_dir_with(None, exe.parent());
    if resolved.is_none() {
        log_font_note("bundled fonts directory not found");
    }
    resolved
}

/// Returns any expected filenames from [`BUNDLED_FONT_FILES`] absent from `assets`.
pub fn missing_bundled_fonts(assets: &[FontAsset]) -> Vec<&'static str> {
    BUNDLED_FONT_FILES
        .into_iter()
        .filter(|name| {
            !assets
                .iter()
                .any(|asset| asset.asset_path.strip_prefix(ASSET_FONT_PREFIX) == Some(*name))
        })
        .collect()
}

/// Returns `true` when `path` ends with a supported outline font extension
/// (`.ttf` or `.otf`, case-insensitive).
fn is_supported_font(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            SUPPORTED_EXTENSIONS
                .iter()
                .any(|allowed| ext.eq_ignore_ascii_case(allowed))
        })
}

fn read_regular_font(path: &Path, max_bytes: u64) -> Option<Vec<u8>> {
    let Ok((file, len)) = open_regular_readonly(path) else {
        log_font_note("skipped unreadable or non-regular font file");
        return None;
    };
    if len == 0 || len > max_bytes {
        log_font_note("skipped empty or oversized font file");
        return None;
    }
    let mut bytes = Vec::with_capacity(usize::try_from(len).unwrap_or(0));
    if file
        .take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .is_err()
        || bytes.is_empty()
        || bytes.len() as u64 > max_bytes
    {
        log_font_note("skipped unreadable, empty, or oversized font file");
        return None;
    }
    Some(bytes)
}

/// Scans `dir` (non-recursively, sorted by filename) for regular `.ttf` and
/// `.otf` files up to `MAX_FONT_BYTES`, skipping unsupported extensions
/// (including `.woff2`), symlinks/non-regular entries, empty, oversized, and
/// unreadable files without panicking.
pub fn scan_font_assets(dir: &Path) -> Vec<FontAsset> {
    let Ok(entries) = fs::read_dir(dir) else {
        log_font_note("fonts directory unreadable");
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| is_supported_font(path))
        .collect();
    paths.sort();

    let mut out = Vec::with_capacity(paths.len());
    for path in paths {
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if let Some(bytes) = read_regular_font(&path, MAX_FONT_BYTES) {
            out.push(FontAsset {
                asset_path: format!("{ASSET_FONT_PREFIX}{name}"),
                bytes: katex_cmap::ensure_primary_loadable(name, bytes),
            });
        }
    }
    for missing in missing_bundled_fonts(&out) {
        log_font_note(&format!("missing bundled font: {missing}"));
    }
    out
}

/// Reads raw `.ttf`/`.otf` byte buffers from `dir`.
pub fn read_fonts_from_dir(dir: &Path) -> Vec<Cow<'static, [u8]>> {
    scan_font_assets(dir)
        .into_iter()
        .map(|asset| asset.bytes)
        .collect()
}

/// Attaches `fonts` onto `assets` under `fonts/<filename>`.
pub fn attach_fonts_to_assets(mut assets: WingsAssets, fonts: &[FontAsset]) -> WingsAssets {
    for font in fonts {
        assets = assets.with_font(font.asset_path.clone(), font.bytes.clone());
    }
    assets
}

/// Moves `fonts` into `assets` under `fonts/<filename>` without cloning font
/// byte buffers, returning the updated asset source and ordered asset paths.
pub fn attach_fonts_into_assets(
    mut assets: WingsAssets,
    fonts: Vec<FontAsset>,
) -> (WingsAssets, Vec<String>) {
    let mut paths = Vec::with_capacity(fonts.len());
    for font in fonts {
        paths.push(font.asset_path.clone());
        assets = assets.with_font(font.asset_path, font.bytes);
    }
    (assets, paths)
}

fn register_fonts_with<E>(
    fonts: Vec<Cow<'static, [u8]>>,
    mut add_fonts: impl FnMut(Vec<Cow<'static, [u8]>>) -> Result<(), E>,
    mut on_reject: impl FnMut(),
) -> usize {
    let count = fonts.len();
    if count == 0 {
        return 0;
    }
    if count == 1 {
        return usize::from(add_fonts(fonts).map_err(|_| on_reject()).is_ok());
    }
    if add_fonts(fonts.clone()).is_ok() {
        return count;
    }
    fonts
        .into_iter()
        .filter_map(|b| add_fonts(vec![b]).map_err(|_| on_reject()).ok())
        .count()
}

fn register_font_paths_with<E>(
    paths: &[String],
    mut load_font: impl FnMut(&str) -> Option<Cow<'static, [u8]>>,
    mut add_fonts: impl FnMut(Vec<Cow<'static, [u8]>>) -> Result<(), E>,
    mut on_reject: impl FnMut(),
) -> usize {
    let mut present = Vec::with_capacity(paths.len());
    let mut batch = Vec::with_capacity(paths.len());
    for path in paths {
        if let Some(bytes) = load_font(path) {
            present.push(path.as_str());
            batch.push(bytes);
        }
    }
    let count = batch.len();
    if count == 0 {
        return 0;
    }
    if add_fonts(batch).is_ok() {
        return count;
    }
    if count == 1 {
        on_reject();
        return 0;
    }
    let mut loaded = 0usize;
    for path in present {
        if let Some(bytes) = load_font(path)
            && add_fonts(vec![bytes]).is_ok()
        {
            loaded += 1;
        } else {
            on_reject();
        }
    }
    loaded
}

/// Registers `fonts` into GPUI's text system in one batched call, falling back
/// to per-font registration (logging and ignoring each failure) only on error.
pub fn load_fonts_into_app(cx: &App, fonts: Vec<Cow<'static, [u8]>>) -> usize {
    let text_system = cx.text_system();
    register_fonts_with(
        fonts,
        |batch| text_system.add_fonts(batch),
        || log_font_note(REJECTED_FONT_NOTE),
    )
}

/// Loads `paths` from `cx.asset_source()` and registers them in one batched
/// `add_fonts` call, reloading and registering individually only on error so
/// the happy path avoids retaining a second clone of every font buffer.
pub fn load_fonts_from_assets(cx: &App, paths: &[String]) -> usize {
    let assets = cx.asset_source();
    let text_system = cx.text_system();
    register_font_paths_with(
        paths,
        |path| assets.load(path).ok().flatten(),
        |batch| text_system.add_fonts(batch),
        || log_font_note(REJECTED_FONT_NOTE),
    )
}

fn log_font_note(message: &str) {
    if os_keychain_denied() {
        return;
    }
    if let Some(dir) = app_log::config_dir() {
        let _ = app_log::append_line_in(&dir, &format!("[fonts] {message}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn bundled_fonts_match_expected_list_and_load_cleanly(cx: &mut gpui::TestAppContext) {
        crate::install_test_guards();
        let bundled_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../wings-icons/assets/fonts");
        let assets = scan_font_assets(&bundled_dir);
        let names: Vec<&str> = assets
            .iter()
            .filter_map(|a| a.asset_path.strip_prefix(ASSET_FONT_PREFIX))
            .collect();
        assert_eq!(names, BUNDLED_FONT_FILES);
        assert!(missing_bundled_fonts(&assets).is_empty());
        for asset in &assets {
            assert!(
                asset.bytes.starts_with(b"\x00\x01\x00\x00")
                    || asset.bytes.starts_with(b"OTTO")
                    || asset.bytes.starts_with(b"true"),
                "unexpected font header for {}",
                asset.asset_path
            );
        }
        let bytes = read_fonts_from_dir(&bundled_dir);
        assert_eq!(bytes.len(), BUNDLED_FONT_FILES.len());
        let loaded = cx.read(|cx| load_fonts_into_app(cx, bytes));
        assert_eq!(loaded, BUNDLED_FONT_FILES.len());
        katex_cmap::assert_katex_families_load(&bundled_dir);
    }

    #[test]
    fn wings_sans_static_instances_have_valid_sfnt_weights_and_unique_names() {
        const EXPECTED_COPYRIGHT: &str = r#"Copyright 2022 The Mona Sans Project Authors (https://github.com/github/mona-sans), with Reserved Font Name "Mona""#;

        fn u32_csum(data: &[u8]) -> u32 {
            let mut sum = 0u32;
            for chunk in data.chunks(4) {
                let mut buf = [0u8; 4];
                buf[..chunk.len()].copy_from_slice(chunk);
                sum = sum.wrapping_add(u32::from_be_bytes(buf));
            }
            sum
        }

        fn be_u16(data: &[u8], off: usize) -> u16 {
            u16::from_be_bytes([data[off], data[off + 1]])
        }

        fn be_u32(data: &[u8], off: usize) -> u32 {
            u32::from_be_bytes([data[off], data[off + 1], data[off + 2], data[off + 3]])
        }

        fn win_name(table: &[u8], target_id: u16) -> Option<String> {
            let count = usize::from(be_u16(table, 2));
            let str_off = usize::from(be_u16(table, 4));
            for i in 0..count {
                let rec = 6 + i * 12;
                let pid = be_u16(table, rec);
                let eid = be_u16(table, rec + 2);
                let lid = be_u16(table, rec + 4);
                let nid = be_u16(table, rec + 6);
                let len = usize::from(be_u16(table, rec + 8));
                let off = usize::from(be_u16(table, rec + 10));
                if pid == 3 && (eid == 1 || eid == 10) && lid == 0x0409 && nid == target_id {
                    let units: Vec<u16> = (0..len / 2)
                        .map(|j| be_u16(table, str_off + off + j * 2))
                        .collect();
                    return String::from_utf16(&units).ok();
                }
            }
            None
        }

        fn assert_no_reserved_name_outside_copyright(file: &str, table: &[u8]) {
            let count = usize::from(be_u16(table, 2));
            let str_off = usize::from(be_u16(table, 4));
            for i in 0..count {
                let rec = 6 + i * 12;
                let pid = be_u16(table, rec);
                let nid = be_u16(table, rec + 6);
                if nid == 0 {
                    continue;
                }
                let len = usize::from(be_u16(table, rec + 8));
                let off = usize::from(be_u16(table, rec + 10));
                let raw = &table[str_off + off..str_off + off + len];
                let text = if pid == 0 || pid == 3 {
                    let units: Vec<u16> = (0..len / 2).map(|j| be_u16(raw, j * 2)).collect();
                    String::from_utf16(&units).expect("valid utf-16be name record")
                } else {
                    raw.iter().map(|&b| char::from(b)).collect()
                };
                assert!(
                    !text.to_ascii_lowercase().contains("mona"),
                    "{file} name id={nid} (pid={pid}) retains reserved name: {text:?}"
                );
            }
        }

        let bundled_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../wings-icons/assets/fonts");
        assert!(bundled_dir.join("WingsSans-OFL.txt").is_file());
        let mut seen_ps = std::collections::HashSet::new();
        for (file, expected_weight, expected_family, expected_ps) in [
            (
                "WingsSans-Light.ttf",
                300u16,
                "Wings Sans",
                "WingsSans-Light",
            ),
            (
                "WingsSans-Regular.ttf",
                400u16,
                "Wings Sans",
                "WingsSans-Regular",
            ),
            (
                "WingsSans-Medium.ttf",
                500u16,
                "Wings Sans",
                "WingsSans-Medium",
            ),
            (
                "WingsSans-SemiBold.ttf",
                600u16,
                "Wings Sans",
                "WingsSans-SemiBold",
            ),
            ("WingsSans-Bold.ttf", 700u16, "Wings Sans", "WingsSans-Bold"),
        ] {
            let bytes = fs::read(bundled_dir.join(file)).expect(file);
            assert!(
                bytes.len() > 12 && &bytes[..4] == b"\x00\x01\x00\x00",
                "{file}"
            );
            assert_eq!(u32_csum(&bytes), 0xB1B0_AFBA, "{file} checksum");
            let num_tables = usize::from(be_u16(&bytes, 4));
            let (mut saw_head, mut saw_os2, mut saw_name, mut saw_fvar, mut saw_gvar) =
                (false, false, false, false, false);
            for i in 0..num_tables {
                let rec = 12 + i * 16;
                let tag = &bytes[rec..rec + 4];
                let recorded_csum = be_u32(&bytes, rec + 4);
                let off = be_u32(&bytes, rec + 8) as usize;
                let len = be_u32(&bytes, rec + 12) as usize;
                let table = &bytes[off..off + len];
                if tag == b"head" {
                    let mut head_zero = table.to_vec();
                    head_zero[8..12].fill(0);
                    assert_eq!(u32_csum(&head_zero), recorded_csum, "{file} head csum");
                } else {
                    assert_eq!(u32_csum(table), recorded_csum, "{file} table {tag:?} csum");
                }
                match tag {
                    b"head" => {
                        assert_eq!(be_u32(table, 12), 0x5F0F_3CF5, "{file} head magic");
                        saw_head = true;
                    }
                    b"OS/2" => {
                        assert_eq!(be_u16(table, 4), expected_weight, "{file} usWeightClass");
                        assert_eq!(&table[58..62], b"WNGS", "{file} OS/2.achVendID");
                        saw_os2 = true;
                    }
                    b"DSIG" => panic!("{file} unexpected DSIG table"),
                    b"name" => {
                        let family = win_name(table, 16).or_else(|| win_name(table, 1));
                        assert_eq!(family.as_deref(), Some(expected_family), "{file} family");
                        let ps = win_name(table, 6).expect("postscript name");
                        assert_eq!(ps, expected_ps, "{file} postscript name");
                        assert!(seen_ps.insert(ps), "duplicate postscript name in {file}");
                        assert_eq!(
                            win_name(table, 0).as_deref(),
                            Some(EXPECTED_COPYRIGHT),
                            "{file} copyright"
                        );
                        assert_eq!(
                            win_name(table, 3).as_deref(),
                            Some(format!("2.000;WNGS;{expected_ps}")).as_deref(),
                            "{file} unique id"
                        );
                        assert_eq!(
                            win_name(table, 14).as_deref(),
                            Some("https://openfontlicense.org"),
                            "{file} license uri"
                        );
                        assert_eq!(
                            win_name(table, 25).as_deref(),
                            Some("WingsSans"),
                            "{file} variations ps prefix"
                        );
                        assert_no_reserved_name_outside_copyright(file, table);
                        saw_name = true;
                    }
                    b"fvar" => saw_fvar = true,
                    b"gvar" => saw_gvar = true,
                    _ => {}
                }
            }
            assert!(
                saw_head && saw_os2 && saw_name,
                "{file} missing required table"
            );
            assert!(!saw_fvar, "{file} unexpected fvar table");
            assert!(!saw_gvar, "{file} unexpected gvar table");
        }
    }

    #[test]
    fn missing_fonts_and_dirs_report_cleanly_without_panicking() {
        crate::install_test_guards();
        let missing = std::env::temp_dir().join(format!("wings-no-fonts-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&missing);
        assert!(resolve_fonts_dir(Some(&missing)).is_none());
        assert!(scan_font_assets(&missing).is_empty());
        assert_eq!(missing_bundled_fonts(&[]), BUNDLED_FONT_FILES);
    }

    #[test]
    fn scan_font_assets_rejects_non_regular_symlinks_empty_and_oversized() {
        crate::install_test_guards();
        let root = std::env::temp_dir().join(format!("wings-font-scan-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();

        let good_ttf = root.join("a-good.ttf");
        let good_otf = root.join("b-good.OTF");
        fs::write(&good_ttf, b"\x00\x01\x00\x00").unwrap();
        fs::write(&good_otf, b"OTTO").unwrap();
        fs::write(root.join("empty.ttf"), b"").unwrap();
        fs::write(root.join("skip.woff2"), b"wOF2").unwrap();
        fs::create_dir(root.join("dir.ttf")).unwrap();
        fs::File::create(root.join("oversized.ttf"))
            .unwrap()
            .set_len(MAX_FONT_BYTES + 1)
            .unwrap();

        assert!(read_regular_font(&good_ttf, 4).is_some());
        assert!(read_regular_font(&good_ttf, 3).is_none());

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&good_ttf, root.join("link.ttf")).unwrap();
            std::os::unix::fs::symlink(root.join("missing.ttf"), root.join("dangling.ttf"))
                .unwrap();
        }

        let names: Vec<String> = scan_font_assets(&root)
            .into_iter()
            .map(|a| a.asset_path)
            .collect();
        assert_eq!(names, vec!["fonts/a-good.ttf", "fonts/b-good.OTF"]);
        let _ = fs::remove_dir_all(&root);
    }

    struct TempFontsTree(PathBuf);

    impl TempFontsTree {
        fn new(label: &str) -> Self {
            use std::sync::atomic::{AtomicU64, Ordering};

            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "wings-fonts-resolve-{label}-{}-{seq}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("mkdir temp fonts tree");
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempFontsTree {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn write_wings_sans_bundle(dir: &Path, filename: &str) {
        fs::create_dir_all(dir).expect("mkdir fonts dir");
        fs::write(dir.join(filename), b"\x00\x01\x00\x00").expect("write font stub");
    }

    #[test]
    fn resolve_fonts_dir_prefers_explicit_over_bundle_and_sibling() {
        crate::install_test_guards();
        let tree = TempFontsTree::new("explicit");
        let exe_dir = tree.path().join("Contents").join("MacOS");
        let bundled = tree.path().join("Contents").join("Resources").join("fonts");
        let sibling = exe_dir.join("fonts");
        let explicit = tree.path().join("custom-fonts");
        let explicit_empty = tree.path().join("empty-explicit");
        let missing = tree.path().join("does-not-exist");
        write_wings_sans_bundle(&bundled, "WingsSans-Regular.ttf");
        write_wings_sans_bundle(&sibling, "WingsSans-Regular.ttf");
        write_wings_sans_bundle(&explicit, "WingsSans-Regular.ttf");
        fs::create_dir_all(&explicit_empty).expect("mkdir empty explicit");

        assert_eq!(
            resolve_fonts_dir_with(Some(&explicit), Some(&exe_dir)),
            Some(explicit.clone())
        );
        assert_eq!(resolve_fonts_dir(Some(&explicit)), Some(explicit));
        assert_eq!(
            resolve_fonts_dir_with(Some(&explicit_empty), Some(&exe_dir)),
            Some(explicit_empty)
        );
        assert_eq!(resolve_fonts_dir_with(Some(&missing), Some(&exe_dir)), None);
    }

    #[test]
    fn resolve_fonts_dir_prefers_bundle_over_sibling_and_falls_back_to_sibling() {
        crate::install_test_guards();
        let tree = TempFontsTree::new("precedence");
        let exe_dir = tree.path().join("Contents").join("MacOS");
        let bundled = tree.path().join("Contents").join("Resources").join("fonts");
        let sibling = exe_dir.join("fonts");
        write_wings_sans_bundle(&bundled, "WingsSans-Regular.ttf");
        write_wings_sans_bundle(&sibling, "WingsSans-Regular.ttf");

        assert_eq!(
            resolve_fonts_dir_with(None, Some(&exe_dir)),
            Some(bundled.clone())
        );

        // Bundle dir without WingsSans-*.ttf does not shadow a valid sibling dir.
        fs::remove_file(bundled.join("WingsSans-Regular.ttf")).expect("rm bundle font");
        fs::write(bundled.join("MonaSans.ttf"), b"\x00\x01\x00\x00").expect("write other font");
        assert_eq!(
            resolve_fonts_dir_with(None, Some(&exe_dir)),
            Some(sibling.clone())
        );

        // Sibling resolves when bundle dir is absent (Windows/portable layout).
        fs::remove_dir_all(&bundled).expect("rm bundle dir");
        assert_eq!(resolve_fonts_dir_with(None, Some(&exe_dir)), Some(sibling));
    }

    #[test]
    fn a_plain_cargo_build_uses_the_fonts_of_its_repository() {
        crate::install_test_guards();
        let tree = TempFontsTree::new("checkout");
        let exe_dir = tree.path().join("target").join("release");
        let included = tree.path().join(REPOSITORY_FONTS_DIR);
        write_wings_sans_bundle(&included, "WingsSans-Regular.ttf");
        // Without a manifest it is not a repository.
        assert_eq!(resolve_fonts_dir_with(None, Some(&exe_dir)), None);
        fs::write(tree.path().join("Cargo.toml"), b"[workspace]").expect("write manifest");
        assert_eq!(resolve_fonts_dir_with(None, Some(&exe_dir)), Some(included));
        // Fonts next to the program still come first.
        let sibling = exe_dir.join("fonts");
        write_wings_sans_bundle(&sibling, "WingsSans-Regular.ttf");
        assert_eq!(resolve_fonts_dir_with(None, Some(&exe_dir)), Some(sibling));
    }

    #[test]
    fn resolve_fonts_dir_skips_empty_or_incomplete_sibling_and_none_exe_dir() {
        crate::install_test_guards();
        let tree = TempFontsTree::new("missing");
        let exe_dir = tree.path().join("wings-win");
        let sibling = exe_dir.join("fonts");
        fs::create_dir_all(&sibling).expect("mkdir empty sibling");

        assert_eq!(resolve_fonts_dir_with(None, Some(&exe_dir)), None);

        fs::write(sibling.join("MonaSans.ttf"), b"\x00\x01\x00\x00").expect("write other font");
        fs::write(sibling.join("WingsSans-.ttf"), b"\x00\x01\x00\x00").expect("write empty stem");
        assert_eq!(resolve_fonts_dir_with(None, Some(&exe_dir)), None);

        fs::create_dir(sibling.join("WingsSans-Regular.ttf")).expect("mkdir font dir");
        assert_eq!(resolve_fonts_dir_with(None, Some(&exe_dir)), None);

        fs::remove_dir_all(&sibling).expect("rm sibling");
        assert_eq!(resolve_fonts_dir_with(None, Some(&exe_dir)), None);
        assert_eq!(resolve_fonts_dir_with(None, None), None);
    }

    #[cfg(unix)]
    #[test]
    fn resolve_fonts_dir_rejects_symlinked_dir_and_font_file() {
        use std::os::unix::fs::symlink;

        crate::install_test_guards();
        let tree = TempFontsTree::new("symlinks");
        let exe_dir = tree.path().join("Contents").join("MacOS");
        let bundled = tree.path().join("Contents").join("Resources").join("fonts");
        let sibling = exe_dir.join("fonts");
        let external = tree.path().join("external-fonts");
        write_wings_sans_bundle(&external, "WingsSans-Regular.ttf");
        write_wings_sans_bundle(&sibling, "WingsSans-Regular.ttf");
        fs::create_dir_all(&bundled).expect("mkdir bundled");

        // Symlinked bundled WingsSans-*.ttf is skipped and falls back to the real sibling.
        symlink(
            external.join("WingsSans-Regular.ttf"),
            bundled.join("WingsSans-Regular.ttf"),
        )
        .expect("symlink bundle font");
        assert_eq!(
            resolve_fonts_dir_with(None, Some(&exe_dir)),
            Some(sibling.clone())
        );

        // Symlinked bundled fonts dir is skipped and falls back to the real sibling.
        fs::remove_dir_all(&bundled).expect("rm bundled");
        symlink(&external, &bundled).expect("symlink bundle dir");
        assert_eq!(
            resolve_fonts_dir_with(None, Some(&exe_dir)),
            Some(sibling.clone())
        );

        // Symlinked sibling WingsSans-*.ttf alone returns None.
        fs::remove_file(&bundled).expect("rm bundled symlink");
        fs::remove_file(sibling.join("WingsSans-Regular.ttf")).expect("rm sibling font");
        symlink(
            external.join("WingsSans-Regular.ttf"),
            sibling.join("WingsSans-Regular.ttf"),
        )
        .expect("symlink sibling font");
        assert_eq!(resolve_fonts_dir_with(None, Some(&exe_dir)), None);

        // Adding a regular non-symlink WingsSans-*.ttf beside the symlink makes it valid.
        fs::write(sibling.join("WingsSans-Bold.ttf"), b"\x00\x01\x00\x00")
            .expect("write regular font");
        assert_eq!(
            resolve_fonts_dir_with(None, Some(&exe_dir)),
            Some(sibling.clone())
        );

        // Symlinked sibling fonts dir pointing to a valid external dir returns None.
        fs::remove_dir_all(&sibling).expect("rm sibling");
        symlink(&external, &sibling).expect("symlink sibling dir");
        assert_eq!(resolve_fonts_dir_with(None, Some(&exe_dir)), None);
    }
}

#[cfg(test)]
#[path = "fonts_batch_tests.rs"]
mod batch_tests;
