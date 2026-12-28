use std::path::{Path, PathBuf};

// ---------------------------------------------------------------------------
// Downloads
// ---------------------------------------------------------------------------

/// Where a page download is offered to go.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DownloadPlan {
    pub default_path: PathBuf,
    /// Offer "Images" before "All Files".
    pub image_filters: bool,
}

/// Desktop: `extensionForMimeType`, Hermes Desktop (`main.ts:5316-5346`).
pub fn extension_for_mime_type(mime: &str) -> &'static str {
    match mime
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "image/png" => ".png",
        "image/jpeg" => ".jpg",
        "image/gif" => ".gif",
        "image/webp" => ".webp",
        "image/bmp" => ".bmp",
        "image/svg+xml" => ".svg",
        _ => "",
    }
}

const MAX_DOWNLOAD_NAME_BYTES: usize = 255;

fn is_stripped_filename_char(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{061C}'
                | '\u{200B}'..='\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2066}'..='\u{2069}'
                | '\u{FEFF}'
        )
}

fn is_windows_reserved_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or("").trim_end();
    let b = stem.as_bytes();
    match b.len() {
        3 => {
            stem.eq_ignore_ascii_case("CON")
                || stem.eq_ignore_ascii_case("PRN")
                || stem.eq_ignore_ascii_case("AUX")
                || stem.eq_ignore_ascii_case("NUL")
        }
        4 => {
            (b[..3].eq_ignore_ascii_case(b"COM") || b[..3].eq_ignore_ascii_case(b"LPT"))
                && matches!(b[3], b'1'..=b'9')
        }
        _ => false,
    }
}

fn floor_utf8_boundary(s: &str, max_bytes: usize) -> usize {
    let mut end = max_bytes.min(s.len());
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    end
}

fn fallback_if_empty_or_dot(s: &str) -> String {
    let trimmed = s
        .trim()
        .trim_end_matches(|c: char| c == '.' || c.is_whitespace());
    if matches!(trimmed, "" | "." | "..") {
        "download".to_string()
    } else {
        trimmed.to_string()
    }
}

/// A page download asks where to save it: Downloads, named after the file
/// (base name only, sanitized against traversal, control/bidi characters,
/// reserved device names, and overlong names), with a MIME-derived extension
/// when it has none.
/// Desktop's preview jars have no `will-download` handler, so a guest gets
/// Hermes Desktop's save prompt; Wings uses the Save dialog shape of
/// `installDownloadHandling`, Hermes Desktop (`main.ts:6555-6583`).
pub fn download_plan(suggested: &str, mime: &str, downloads_dir: &Path) -> DownloadPlan {
    let leaf = suggested.rsplit(['/', '\\']).next().unwrap_or("");
    let cleaned: String = leaf
        .chars()
        .filter(|&c| !is_stripped_filename_char(c))
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '|' | '?' | '*' => '_',
            _ => c,
        })
        .collect();
    let mut base = fallback_if_empty_or_dot(&cleaned);
    if is_windows_reserved_name(&base) {
        base.insert(0, '_');
    }
    let has_ext = Path::new(&base).extension().is_some_and(|e| !e.is_empty());
    let ext = if has_ext {
        ""
    } else {
        extension_for_mime_type(mime)
    };
    let budget = MAX_DOWNLOAD_NAME_BYTES.saturating_sub(ext.len());
    if base.len() > budget {
        if let Some((stem, orig_ext)) = base.rsplit_once('.')
            && !stem.is_empty()
            && !orig_ext.is_empty()
            && orig_ext.len() + 1 < budget
        {
            let cut = floor_utf8_boundary(stem, budget - orig_ext.len() - 1);
            let kept = fallback_if_empty_or_dot(&stem[..cut]);
            base = format!("{kept}.{orig_ext}");
        } else {
            let cut = floor_utf8_boundary(&base, budget);
            base = fallback_if_empty_or_dot(&base[..cut]);
        }
        if is_windows_reserved_name(&base) {
            base.insert(0, '_');
        }
        if base.len() > budget {
            base = "download".to_string();
        }
    }
    let image = !ext.is_empty() || mime.trim().to_ascii_lowercase().starts_with("image/");
    DownloadPlan {
        default_path: downloads_dir.join(format!("{base}{ext}")),
        image_filters: image,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Component;

    #[test]
    fn download_plan_strips_controls_bidi_separators_reserved_names_and_caps_len() {
        let dl = Path::new("/Users/me/Downloads");
        let name = |s: &str, m: &str| {
            let plan = download_plan(s, m, dl);
            assert_eq!(plan.default_path.parent(), Some(dl), "{s:?}");
            let fname = plan.default_path.file_name().unwrap().to_str().unwrap();
            assert!(
                fname.len() <= MAX_DOWNLOAD_NAME_BYTES,
                "{s:?} -> len {}",
                fname.len()
            );
            assert_eq!(
                Path::new(fname).components().collect::<Vec<_>>(),
                vec![Component::Normal(fname.as_ref())],
                "{s:?}"
            );
            fname.to_string()
        };

        for dot in [
            "",
            ".",
            "..",
            "...",
            ".. ",
            ". ",
            ".\0.",
            "..\0",
            ".\u{202E}.",
            "\x00\x1f\x7f",
        ] {
            assert_eq!(name(dot, "text/plain"), "download", "{dot:?}");
        }
        assert_eq!(name("a\0b\r\n.txt", "text/plain"), "ab.txt");
        assert_eq!(
            name("invoice_\u{202E}fdp.exe", "text/plain"),
            "invoice_fdp.exe"
        );
        assert_eq!(
            name("a\u{061C}\u{2066}\u{200F}\u{FEFF}b.pdf", "text/plain"),
            "ab.pdf"
        );
        assert_eq!(name("C:evil.txt", "text/plain"), "C_evil.txt");
        assert_eq!(
            name("report.pdf:Zone.Identifier", "application/pdf"),
            "report.pdf_Zone.Identifier"
        );
        assert_eq!(
            name("a<b>c\"d|e?f*g.txt", "text/plain"),
            "a_b_c_d_e_f_g.txt"
        );
        assert_eq!(name("photo.", "image/png"), "photo.png");
        assert_eq!(name("photo. ", "image/jpeg"), "photo.jpg");

        for reserved in [
            "CON",
            "prn",
            "Aux",
            "nul",
            "CON.txt",
            "nul .png",
            "COM1",
            "lpt9.tar.gz",
        ] {
            assert_eq!(name(reserved, "text/plain"), format!("_{reserved}"));
        }
        assert_eq!(name("COM0", "text/plain"), "COM0");
        assert_eq!(name("console.log", "text/plain"), "console.log");

        let long_utf8 = format!("{}.pdf", "é".repeat(200));
        let got_pdf = name(&long_utf8, "application/pdf");
        assert!(got_pdf.ends_with(".pdf") && got_pdf.len() <= 255);
        let long_img = "é".repeat(200);
        let got_img = name(&long_img, "image/png");
        assert!(got_img.ends_with(".png") && got_img.len() <= 255);
        let con_padded = format!("CON{}x", " ".repeat(260));
        assert_eq!(name(&con_padded, "text/plain"), "_CON");
        let con_ext = format!("CON{}x.pdf", " ".repeat(250));
        assert_eq!(name(&con_ext, "application/pdf"), "_CON.pdf");
    }
}
