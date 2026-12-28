//! Generated exact Hermes Desktop SVG icon assets.

pub mod artwork;
pub mod brands;
pub mod platforms;
#[rustfmt::skip]
pub mod generated;

/// Agent-card CRT texture (`sidebar-agent-crt.avif`, 612x1329 gray) as lossless WebP.
///
/// Written by `tools/convert_card_texture.py`; see `docs/architecture/codegen-spec.md`.
pub const AGENT_CARD_TEXTURE_WEBP: &[u8] =
    include_bytes!("../assets/texture/sidebar-agent-crt.webp");

/// The bar with round ends behind a reply that is being written.
pub const STREAMING_CURSOR_SVG: &[u8] = include_bytes!("../assets/texture/streaming-cursor.svg");

/// Solid 1x1 square mask for the animated text-input caret, scaled and clipped to the caret rect.
pub const CARET_BAR_SVG: &[u8] = include_bytes!("../assets/texture/caret-bar.svg");

/// Exact Hermes Desktop inline reference outline SVGs (`reference-kinds.ts`).
/// Folder, URL, and skill reuse `Icon::FolderOpen`, `Icon::LinkChain`, and `Icon::Bolt`.
pub const REF_FILE_SVG: &[u8] = include_bytes!("../assets/texture/ref-file.svg");
pub const REF_IMAGE_SVG: &[u8] = include_bytes!("../assets/texture/ref-image.svg");
pub const REF_TOOL_SVG: &[u8] = include_bytes!("../assets/texture/ref-tool.svg");
pub const REF_LINE_SVG: &[u8] = include_bytes!("../assets/texture/ref-line.svg");
pub const REF_TERMINAL_SVG: &[u8] = include_bytes!("../assets/texture/ref-terminal.svg");
pub const REF_SESSION_SVG: &[u8] = include_bytes!("../assets/texture/ref-session.svg");
pub const REF_GIT_SVG: &[u8] = include_bytes!("../assets/texture/ref-git.svg");
pub const REF_DIFF_SVG: &[u8] = include_bytes!("../assets/texture/ref-diff.svg");
pub const REF_THEME_SVG: &[u8] = include_bytes!("../assets/texture/ref-theme.svg");

/// The brand a server or app is known by (`brandFor`): letters and digits decide, so `unreal_engine`
/// and `Unreal Engine` are one name.
pub fn brand_for(name: &str) -> Option<&'static brands::Brand> {
    let squash = |raw: &str| -> String {
        let kept = raw.chars().filter(char::is_ascii_alphanumeric);
        kept.map(|c| c.to_ascii_lowercase()).collect()
    };
    let target = squash(name);
    if target.is_empty() {
        return None;
    }
    let mut all = brands::BRANDS.iter();
    let exact = all.clone().find(|b| squash(b.key) == target);
    exact.or_else(|| all.find(|b| target.contains(&squash(b.key))))
}

/// The messaging platform a chat came from, or `None` for one started in Hermes itself.
pub fn platform_for(source: &str) -> Option<&'static platforms::Platform> {
    let id = source.trim();
    let mut all = platforms::PLATFORMS.iter();
    all.find(|p| p.id.eq_ignore_ascii_case(id))
}

/// Crate identifier.
pub const CRATE_NAME: &str = "wings-icons";

#[cfg(test)]
mod tests {
    use super::{CRATE_NAME, generated};

    #[test]
    fn generated_stub_exists() {
        assert_eq!(CRATE_NAME, "wings-icons");
        assert!(!generated::GENERATED_VERSION.is_empty());
    }

    #[test]
    fn only_messaging_platforms_have_a_badge() {
        let name = |source: &str| super::platform_for(source).map(|p| p.name);
        assert_eq!(name(" WhatsApp_Cloud "), Some("WhatsApp"));
        assert_eq!(name("sms"), Some("SMS"));
        for own in ["", "desktop", "cli", "cron", "kanban", "acp"] {
            assert_eq!(name(own), None, "{own}");
        }
    }

    #[test]
    fn a_brand_is_found_under_every_spelling() {
        let key = |name: &str| super::brand_for(name).map(|b| b.key);
        assert_eq!(key("Unreal Engine"), Some("unreal-engine"));
        assert_eq!(key("google_calendar"), Some("googlecalendar"));
        assert_eq!(key("stripe_mcp"), Some("stripe"));
        assert_eq!(key("github"), Some("github"));
        for unknown in ["", "--", "outlook", "acme"] {
            assert_eq!(key(unknown), None, "{unknown}");
        }
        assert!(super::brand_for("notion").is_some_and(|b| b.monochrome));
        for brand in super::brands::BRANDS {
            let svg = std::str::from_utf8(brand.svg).unwrap();
            assert!(
                svg.starts_with("<svg ") && svg.contains("<path d="),
                "{}",
                brand.key
            );
        }
    }

    #[test]
    fn grid_2x2_2_icon_round_trips() {
        let icon = generated::Icon::Grid2x22;
        assert_eq!(icon.name(), "grid-2x2-2");
        assert_eq!(generated::Icon::from_name("grid-2x2-2"), Some(icon));
        let svg = std::str::from_utf8(icon.svg_bytes())
            .expect("valid utf-8 svg")
            .trim();
        assert!(svg.starts_with("<svg ") && svg.ends_with("</svg>"));
        assert!(svg.contains("viewBox=\"0 0 24 24\""));
    }

    #[test]
    fn hash_icon_round_trips() {
        let icon = generated::Icon::Hash;
        assert_eq!(icon.name(), "hash");
        assert_eq!(generated::Icon::from_name("hash"), Some(icon));
        let svg = std::str::from_utf8(icon.svg_bytes())
            .expect("valid utf-8 svg")
            .trim();
        assert!(svg.starts_with("<svg ") && svg.ends_with("</svg>"));
        assert!(svg.contains("viewBox=\"0 0 24 24\""));
    }

    #[test]
    fn project_and_picker_icons_round_trip() {
        for (icon, name, path) in [
            (
                generated::Icon::BookOpen,
                "book-open",
                "../assets/svg/book-open.svg",
            ),
            (
                generated::Icon::Layout,
                "layout",
                "../assets/svg/layout.svg",
            ),
            (
                generated::Icon::CircleOutline,
                "circle-outline",
                "../assets/svg/circle-outline.svg",
            ),
            (
                generated::Icon::Notebook,
                "notebook",
                "../assets/svg/notebook.svg",
            ),
            (
                generated::Icon::TestTube,
                "test-tube",
                "../assets/svg/test-tube.svg",
            ),
            (generated::Icon::Fire, "fire", "../assets/svg/fire.svg"),
            (generated::Icon::Heart, "heart", "../assets/svg/heart.svg"),
            (
                generated::Icon::Target,
                "target",
                "../assets/svg/target.svg",
            ),
            (
                generated::Icon::Smartphone,
                "smartphone",
                "../assets/svg/smartphone.svg",
            ),
            (generated::Icon::Radio, "radio", "../assets/svg/radio.svg"),
            (
                generated::Icon::Database,
                "database",
                "../assets/svg/database.svg",
            ),
            (
                generated::Icon::Package,
                "package",
                "../assets/svg/package.svg",
            ),
            (generated::Icon::Bug, "bug", "../assets/svg/bug.svg"),
            (generated::Icon::Key, "key", "../assets/svg/key.svg"),
            (generated::Icon::Gift, "gift", "../assets/svg/gift.svg"),
            (generated::Icon::Home, "home", "../assets/svg/home.svg"),
        ] {
            assert_eq!(icon.name(), name);
            assert_eq!(generated::Icon::from_name(name), Some(icon));
            assert_eq!(icon.svg_path(), path);
            let svg = std::str::from_utf8(icon.svg_bytes())
                .expect("valid utf-8 svg")
                .trim();
            assert!(
                svg.starts_with("<svg ") && svg.ends_with("</svg>"),
                "{name}"
            );
            assert!(svg.contains("viewBox=\"0 0 24 24\""), "{name}");
            assert!(svg.contains("fill=\"currentColor\""), "{name}");
        }
    }

    #[test]
    fn hermes_wing_mask_is_valid_monochrome_cutout() {
        let icon = generated::Icon::HermesWingMask;
        assert_eq!(icon.name(), "hermes-wing-mask");
        assert_eq!(generated::Icon::from_name("hermes-wing-mask"), Some(icon));
        assert_eq!(generated::Icon::ALL.len(), 189);

        let mask_bytes = icon.svg_bytes();
        let wing_bytes = generated::Icon::HermesWing.svg_bytes();
        assert!(mask_bytes.len() < wing_bytes.len());

        let svg = std::str::from_utf8(mask_bytes)
            .expect("valid utf-8 svg")
            .trim();
        let prefix = "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"78.1\" height=\"156.92\" viewBox=\"0 0 78.1 156.92\"><path fill=\"currentColor\" fill-rule=\"evenodd\" d=\"";
        let suffix = "\"/></svg>";
        let d = svg
            .strip_prefix(prefix)
            .and_then(|rest| rest.strip_suffix(suffix))
            .expect("expected single-path monochrome hermes-wing-mask SVG");
        assert!(d.starts_with("M10.92 146.43l.14.14"));
        assert!(!d.contains('"'));
        let subpath_count = d.bytes().filter(|&b| b == b'M' || b == b'm').count();
        assert_eq!(subpath_count, 1_839);
    }

    #[test]
    fn portal_status_spinner_and_orbit_icons_match_desktop_glyphs() {
        let spinner = generated::Icon::StatusSpinner;
        assert_eq!(spinner.name(), "status-spinner");
        assert_eq!(generated::Icon::from_name("status-spinner"), Some(spinner));
        assert_eq!(spinner.svg_path(), "../assets/svg/status-spinner.svg");
        let spinner_svg = std::str::from_utf8(spinner.svg_bytes())
            .expect("valid utf-8 status-spinner svg")
            .trim();
        assert_eq!(
            spinner_svg,
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"10\" height=\"10\" viewBox=\"0 0 10 10\"><circle cx=\"5\" cy=\"5\" fill=\"none\" r=\"4\" stroke=\"currentColor\" stroke-opacity=\"0.25\" stroke-width=\"1.6\"/><path d=\"M5 1a4 4 0 0 1 4 4\" fill=\"none\" stroke=\"currentColor\" stroke-linecap=\"round\" stroke-width=\"1.6\"/></svg>"
        );

        let orbit = generated::Icon::StatusOrbit;
        assert_eq!(orbit.name(), "status-orbit");
        assert_eq!(generated::Icon::from_name("status-orbit"), Some(orbit));
        assert_eq!(orbit.svg_path(), "../assets/svg/status-orbit.svg");
        let orbit_svg = std::str::from_utf8(orbit.svg_bytes())
            .expect("valid utf-8 status-orbit svg")
            .trim();
        assert_eq!(
            orbit_svg,
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"10\" height=\"10\" viewBox=\"0 0 10 10\"><circle cx=\"5\" cy=\"5\" fill=\"none\" r=\"3.8\" stroke=\"currentColor\" stroke-dasharray=\"1.6 2.4\" stroke-linecap=\"round\" stroke-width=\"1.6\"/></svg>"
        );

        assert_eq!(
            generated::Icon::from_name("loader"),
            Some(generated::Icon::Loader)
        );
    }

    #[test]
    fn composer_more_menu_icons_round_trip() {
        use generated::Icon as I;

        for (icon, name) in [
            (I::Cpu, "cpu"),
            (I::Headphone, "headphone"),
            (I::Lightbulb, "lightbulb"),
            (I::Volume2, "volume-2"),
            (I::VolumeX, "volume-x"),
        ] {
            assert_eq!(icon.name(), name);
            assert_eq!(I::from_name(name), Some(icon));
            assert_eq!(icon.svg_path(), format!("../assets/svg/{name}.svg"));
            let svg = std::str::from_utf8(icon.svg_bytes())
                .expect("valid utf-8 svg")
                .trim();
            assert!(
                svg.starts_with("<svg ") && svg.ends_with("</svg>"),
                "{name}"
            );
            assert!(svg.contains("viewBox=\"0 0 24 24\""), "{name}");
            assert!(svg.contains("fill=\"currentColor\""), "{name}");
        }
    }

    #[test]
    fn pr_linear_and_clarify_icons_round_trip() {
        use generated::Icon as I;

        for (icon, name) in [
            (I::GitMerge, "git-merge"),
            (I::GitPullRequest, "git-pull-request"),
            (I::GitPullRequestClosed, "git-pull-request-closed"),
            (I::GitPullRequestDraft, "git-pull-request-draft"),
            (I::CircleDashed, "circle-dashed"),
            (I::CircleX, "circle-x"),
            (I::CircleCheck, "circle-check"),
            (I::Progress, "progress"),
            (I::CircleDot, "circle-dot"),
            (I::Circle, "circle"),
            (I::AlertSquareRounded, "alert-square-rounded"),
            (I::AntennaBars5, "antenna-bars-5"),
            (I::AntennaBars4, "antenna-bars-4"),
            (I::AntennaBars3, "antenna-bars-3"),
        ] {
            assert_eq!(icon.name(), name);
            assert_eq!(I::from_name(name), Some(icon));
            assert_eq!(icon.svg_path(), format!("../assets/svg/{name}.svg"));
            let svg = std::str::from_utf8(icon.svg_bytes())
                .expect("valid utf-8 svg")
                .trim();
            assert!(
                svg.starts_with("<svg ") && svg.ends_with("</svg>"),
                "{name}"
            );
            assert!(svg.contains("viewBox=\"0 0 24 24\""), "{name}");
            assert!(svg.contains("stroke=\"currentColor\""), "{name}");
            assert!(svg.contains("stroke-width=\"2\""), "{name}");
        }

        let clarify = I::CircleQuestion;
        assert_eq!(clarify.name(), "circle-question");
        assert_eq!(I::from_name("circle-question"), Some(clarify));
        assert_eq!(clarify.svg_path(), "../assets/svg/circle-question.svg");
        let svg = std::str::from_utf8(clarify.svg_bytes())
            .expect("valid utf-8 svg")
            .trim();
        assert!(svg.starts_with("<svg ") && svg.ends_with("</svg>"));
        assert!(svg.contains("viewBox=\"0 0 24 24\""));
        assert!(svg.contains("fill=\"currentColor\""));
    }

    #[test]
    fn delegate_status_lucide_icons_round_trip() {
        use generated::Icon as I;

        for (icon, name) in [
            (I::RefreshCw, "refresh-cw"),
            (I::AlertCircle, "alert-circle"),
        ] {
            assert_eq!(icon.name(), name);
            assert_eq!(I::from_name(name), Some(icon));
            assert_eq!(icon.svg_path(), format!("../assets/svg/{name}.svg"));
            let svg = std::str::from_utf8(icon.svg_bytes())
                .expect("valid utf-8 svg")
                .trim();
            assert!(
                svg.starts_with("<svg ") && svg.ends_with("</svg>"),
                "{name}"
            );
            assert!(svg.contains("viewBox=\"0 0 24 24\""), "{name}");
            assert!(svg.contains("stroke=\"currentColor\""), "{name}");
            assert!(svg.contains("stroke-width=\"2\""), "{name}");
        }
    }

    #[test]
    fn corner_up_left_icon_round_trips() {
        let icon = generated::Icon::CornerUpLeft;
        assert_eq!(icon.name(), "corner-up-left");
        assert_eq!(generated::Icon::from_name("corner-up-left"), Some(icon));
        assert_eq!(icon.svg_path(), "../assets/svg/corner-up-left.svg");
        let svg = std::str::from_utf8(icon.svg_bytes())
            .expect("valid utf-8 svg")
            .trim();
        assert!(svg.starts_with("<svg ") && svg.ends_with("</svg>"));
        assert!(svg.contains("viewBox=\"0 0 24 24\""));
        assert!(svg.contains("fill=\"currentColor\""));
    }

    #[test]
    fn github_icon_round_trips() {
        let icon = generated::Icon::Github;
        assert_eq!(icon.name(), "github");
        assert_eq!(generated::Icon::from_name("github"), Some(icon));
        assert_eq!(icon.svg_path(), "../assets/svg/github.svg");
        let svg = std::str::from_utf8(icon.svg_bytes())
            .expect("valid utf-8 svg")
            .trim();
        assert!(svg.starts_with("<svg ") && svg.ends_with("</svg>"));
        assert!(svg.contains("viewBox=\"0 0 24 24\""));
        assert!(svg.contains("fill=\"currentColor\""));
    }

    #[test]
    fn qa2_statusbar_icons_round_trip_and_preserve_existing() {
        use generated::Icon as I;

        let activity = I::Activity;
        assert_eq!(activity.name(), "activity");
        assert_eq!(I::from_name("activity"), Some(activity));
        assert_eq!(activity.svg_path(), "../assets/svg/activity.svg");
        let activity_svg = std::str::from_utf8(activity.svg_bytes())
            .expect("valid utf-8 activity svg")
            .trim();
        assert!(activity_svg.starts_with("<svg ") && activity_svg.ends_with("</svg>"));
        assert!(activity_svg.contains("viewBox=\"0 0 24 24\""));
        assert!(activity_svg.contains("fill=\"currentColor\""));

        let snowflake = I::Snowflake;
        assert_eq!(snowflake.name(), "snowflake");
        assert_eq!(I::from_name("snowflake"), Some(snowflake));
        assert_eq!(snowflake.svg_path(), "../assets/svg/snowflake.svg");
        let snowflake_svg = std::str::from_utf8(snowflake.svg_bytes())
            .expect("valid utf-8 snowflake svg")
            .trim();
        assert!(snowflake_svg.starts_with("<svg ") && snowflake_svg.ends_with("</svg>"));
        assert!(snowflake_svg.contains("viewBox=\"0 0 24 24\""));
        assert!(snowflake_svg.contains("stroke=\"currentColor\""));
        assert!(snowflake_svg.contains("stroke-width=\"2\""));

        assert_ne!(activity.svg_bytes(), I::AudioWaveform.svg_bytes());
        assert_ne!(I::Skills.svg_bytes(), I::ZapFilled.svg_bytes());
        assert!(!I::Fire.svg_bytes().is_empty());
    }

    #[test]
    fn mono_ttfs_have_valid_sfnt_headers() {
        fn u32_csum(data: &[u8]) -> u32 {
            let mut sum = 0u32;
            for chunk in data.chunks(4) {
                let mut buf = [0u8; 4];
                buf[..chunk.len()].copy_from_slice(chunk);
                sum = sum.wrapping_add(u32::from_be_bytes(buf));
            }
            sum
        }

        let fonts_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/fonts");
        assert!(fonts_dir.join("JetBrainsMono-OFL.txt").is_file());
        for (file, expected_weight) in [
            ("JetBrainsMono-Regular.ttf", 400u16),
            ("JetBrainsMono-Bold.ttf", 700u16),
            ("JetBrainsMono-Italic.ttf", 400u16),
        ] {
            let bytes = std::fs::read(fonts_dir.join(file)).expect(file);
            assert!(
                bytes.len() > 12 && &bytes[..4] == b"\x00\x01\x00\x00",
                "{file}"
            );
            assert_eq!(u32_csum(&bytes), 0xB1B0_AFBA, "{file} whole-font checksum");
            let num_tables = usize::from(u16::from_be_bytes([bytes[4], bytes[5]]));
            let mut saw_head = false;
            let mut saw_os2 = false;
            for i in 0..num_tables {
                let rec = 12 + i * 16;
                let tag = &bytes[rec..rec + 4];
                let off = u32::from_be_bytes(bytes[rec + 8..rec + 12].try_into().unwrap()) as usize;
                let len =
                    u32::from_be_bytes(bytes[rec + 12..rec + 16].try_into().unwrap()) as usize;
                let table = &bytes[off..off + len];
                if tag == b"head" {
                    assert_eq!(&table[12..16], &0x5F0F_3CF5u32.to_be_bytes(), "{file}");
                    saw_head = true;
                } else if tag == b"OS/2" {
                    let weight = u16::from_be_bytes([table[4], table[5]]);
                    assert_eq!(weight, expected_weight, "{file} OS/2.usWeightClass");
                    saw_os2 = true;
                }
            }
            assert!(saw_head && saw_os2, "{file} missing head or OS/2");
        }
    }
}
