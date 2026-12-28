//! Upstream GPUI [`AssetSource`] backed by `wings_icons::generated::Icon`
//! plus optional embedded font payloads.
//!
//! Register once on application startup:
//! `gpui_platform::application().with_assets(WingsAssets::new())`.

use std::borrow::Cow;
use std::sync::OnceLock;

use gpui::{AssetSource, Result, SharedString};
use wings_icons::brands::BRANDS;
use wings_icons::generated::Icon;
use wings_icons::platforms::{Mark, PLATFORMS};

/// Logical path prefix for all generated Portal icon assets.
pub const ICON_PATH_PREFIX: &str = "icons/";
const ICON_PATH_SUFFIX: &str = ".svg";

/// Returns the canonical [`AssetSource`] lookup path for `icon`
/// (for example `"icons/files.svg"`).
pub fn icon_path(icon: Icon) -> SharedString {
    static PATHS: OnceLock<Box<[&'static str]>> = OnceLock::new();
    let paths = PATHS.get_or_init(|| {
        let len = Icon::ALL
            .iter()
            .map(|&entry| (entry as usize) + 1)
            .max()
            .unwrap_or(0);
        let mut out = vec![""; len];
        for &entry in Icon::ALL {
            let path = format!("{ICON_PATH_PREFIX}{}{ICON_PATH_SUFFIX}", entry.name());
            out[entry as usize] = Box::leak(path.into_boxed_str());
        }
        out.into_boxed_slice()
    });
    SharedString::new_static(paths[icon as usize])
}

/// Embedded GPUI asset source serving all generated Portal icons and optional
/// font files registered via [`WingsAssets::with_font`].
#[derive(Clone, Debug, Default)]
pub struct WingsAssets {
    fonts: Vec<(SharedString, Cow<'static, [u8]>)>,
}

impl WingsAssets {
    /// Creates an asset source serving all generated Portal icons.
    pub const fn new() -> Self {
        Self { fonts: Vec::new() }
    }

    /// Registers an optional font asset (for example `"fonts/mona-sans.woff2"`).
    pub fn with_font(
        mut self,
        path: impl Into<SharedString>,
        bytes: impl Into<Cow<'static, [u8]>>,
    ) -> Self {
        self.fonts.push((path.into(), bytes.into()));
        self
    }

    /// Returns cloned byte buffers for all registered fonts so callers can pass
    /// them to GPUI's text system (`cx.text_system().add_fonts(...)`).
    pub fn font_data(&self) -> Vec<Cow<'static, [u8]>> {
        self.fonts.iter().map(|(_, bytes)| bytes.clone()).collect()
    }
}

fn matches_prefix(candidate: &str, normalized_prefix: &str) -> bool {
    if normalized_prefix.is_empty() {
        return true;
    }
    candidate == normalized_prefix
        || candidate
            .strip_prefix(normalized_prefix)
            .is_some_and(|rest| rest.starts_with('/'))
}

impl AssetSource for WingsAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Some(name) = path
            .strip_prefix(ICON_PATH_PREFIX)
            .and_then(|rest| rest.strip_suffix(ICON_PATH_SUFFIX))
        {
            return Ok(Icon::from_name(name).map(|icon| Cow::Borrowed(icon.svg_bytes())));
        }

        if let Some(brand) = BRANDS.iter().find(|b| b.path == path) {
            return Ok(Some(Cow::Borrowed(brand.svg)));
        }

        let mut marks = PLATFORMS.iter().filter_map(|p| match p.mark {
            Mark::Svg { path, svg } => Some((path, svg)),
            _ => None,
        });
        if let Some((_, svg)) = marks.find(|(known, _)| *known == path) {
            return Ok(Some(Cow::Borrowed(svg)));
        }

        if let Some((_, bytes)) = self.fonts.iter().find(|(entry, _)| entry.as_ref() == path) {
            return Ok(Some(bytes.clone()));
        }

        Ok(None)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let prefix = path.trim_end_matches('/');
        let mut out = Vec::new();

        for &icon in Icon::ALL {
            let entry = icon_path(icon);
            if matches_prefix(entry.as_ref(), prefix) {
                out.push(entry);
            }
        }

        for (entry, _) in &self.fonts {
            if matches_prefix(entry.as_ref(), prefix) {
                out.push(entry.clone());
            }
        }

        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_generated_icon_loads_and_matches_bytes() {
        let assets = WingsAssets::new();
        assert!(!Icon::ALL.is_empty());

        for &icon in Icon::ALL {
            let path = icon_path(icon);
            assert!(path.starts_with(ICON_PATH_PREFIX));
            assert!(path.ends_with(ICON_PATH_SUFFIX));
            let loaded = assets
                .load(path.as_ref())
                .expect("asset load succeeds")
                .expect("icon asset resolves");
            assert!(
                matches!(loaded, Cow::Borrowed(_)),
                "expected borrowed static bytes for {path}"
            );
            assert_eq!(loaded.as_ref(), icon.svg_bytes());
            assert!(!loaded.is_empty());
            let text = std::str::from_utf8(loaded.as_ref()).expect("valid UTF-8 SVG");
            assert!(text.contains("<svg"), "expected SVG payload for {path}");
        }

        assert_eq!(icon_path(Icon::Files).as_ref(), "icons/files.svg");
        assert!(assets.load("icons/does-not-exist.svg").unwrap().is_none());
        assert!(assets.load("../assets/svg/files.svg").unwrap().is_none());
        assert!(assets.load("icons/files.png").unwrap().is_none());
        for brand in BRANDS {
            assert_eq!(assets.load(brand.path).unwrap().as_deref(), Some(brand.svg));
        }
    }

    #[test]
    fn list_filters_icons_and_optional_fonts() {
        let assets = WingsAssets::new().with_font("fonts/test.ttf", b"font-bytes".as_slice());

        let icons_no_slash = assets.list("icons").unwrap();
        let icons_slash = assets.list("icons/").unwrap();
        assert_eq!(icons_no_slash.len(), Icon::ALL.len());
        assert_eq!(icons_slash, icons_no_slash);

        let fonts = assets.list("fonts").unwrap();
        assert_eq!(fonts, vec![SharedString::from("fonts/test.ttf")]);
        assert_eq!(
            assets.load("fonts/test.ttf").unwrap().as_deref(),
            Some(b"font-bytes".as_slice())
        );
        assert_eq!(assets.font_data().len(), 1);

        let all = assets.list("").unwrap();
        assert_eq!(all.len(), Icon::ALL.len() + 1);
        assert!(assets.list("unknown").unwrap().is_empty());
        assert!(assets.list("icon").unwrap().is_empty());
    }

    #[test]
    fn icon_path_returns_stable_static_strings_without_reallocating() {
        for &icon in Icon::ALL {
            let expected = format!("{ICON_PATH_PREFIX}{}{ICON_PATH_SUFFIX}", icon.name());
            let first = icon_path(icon);
            let second = icon_path(icon);
            assert_eq!(first.as_ref(), expected);
            assert_eq!(second, first);
            assert!(
                std::ptr::eq(first.as_ptr(), second.as_ptr()),
                "expected identical static backing pointer for {}",
                icon.name()
            );
        }
    }
}
