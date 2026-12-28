//! Preview request filtering, range headers, and downloads.

use std::fs;
use std::path::Path;
use std::path::PathBuf;
use wings_webview::policy::*;

fn file_url(p: &Path) -> String {
    url::Url::from_file_path(p).unwrap().to_string()
}

struct Fx {
    root: PathBuf,
}

impl Drop for Fx {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl Fx {
    fn at(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }
    fn write(&self, rel: &str) {
        let p = self.at(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, "x").unwrap();
    }
    /// Desktop's default process state: a home that is not the fixture, the
    /// system temp folder, no registered Hermes home.
    fn ctx(&self) -> FileScopeContext {
        FileScopeContext {
            hermes_homes: vec![],
            home_dir: Some(self.at("not-home")),
            temp_dirs: vec![std::env::temp_dir()],
            cwd: self.root.clone(),
        }
    }
}

/// Desktop's `beforeAll` fixture.
fn fixture(name: &str) -> Fx {
    let base = std::env::temp_dir().join(format!("wings-file-scope-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    fs::create_dir_all(&base).unwrap();
    let fx = Fx {
        root: fs::canonicalize(&base).unwrap(),
    };
    for rel in [
        "A/index.html",
        "A/style.css",
        "A/sub/data.json",
        "A/.env",
        "B/canary.txt",
        "B/page.html",
    ] {
        fx.write(rel);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        symlink(fx.at("B/canary.txt"), fx.at("A/link.txt")).unwrap();
        fx.write("C/index.html");
        fx.write("C/config/local-secrets");
        symlink("config/local-secrets", fx.at("C/.env")).unwrap();
        symlink(".env", fx.at("A/settings.txt")).unwrap();
        symlink("sub", fx.at("A/.ssh")).unwrap();
    }
    fx
}

/// A gate whose committed document is `file`, served through `hermes-preview:`.
fn preview_gate(file: &Path, ctx: &FileScopeContext) -> (FileGate, String) {
    let mut gate = FileGate::default();
    let pin = file_pin_for(&file_url(file), ctx).expect("pin");
    let url = gate.preview_url(file, &pin).expect("scheme url");
    gate.did_navigate(&url, ctx);
    (gate, url)
}

/// The folder URL of a `hermes-preview:` document: origin, path secret and
/// the folder's absolute path, so `{base}/{rel}` names a file next to it.
fn origin_of(url: &str) -> String {
    url.rsplit_once('/').unwrap().0.to_string()
}

/// A whole response, collected chunk by chunk as the macOS handler delivers it.
fn serve_preview_request(
    url: &str,
    main_frame: bool,
    range: Option<&str>,
    gate: &FileGate,
    ctx: &FileScopeContext,
) -> Option<PreviewServed> {
    let response = open_preview_response(url, main_frame, range, gate, ctx)?;
    let body = match response.body {
        PreviewBody::Bytes(b) => b,
        PreviewBody::File(mut stream) => {
            let mut body = Vec::new();
            while let Some(chunk) = stream.next_chunk().unwrap() {
                assert!(chunk.len() as u64 <= OPEN_RANGE_CHUNK);
                body.extend_from_slice(&chunk);
            }
            body
        }
    };
    Some(PreviewServed {
        status: response.status,
        headers: response.headers,
        body,
    })
}

/// D1: the per-request verdict (`previewFileVerdict`, Hermes Desktop (`preview-file-scope.ts:22-41`)).
#[cfg(unix)]
#[test]
fn preview_requests_are_judged_one_by_one() {
    let fx = fixture("verdict");
    let ctx = fx.ctx();
    let (mut gate, url) = preview_gate(&fx.at("A/index.html"), &ctx);
    let o = origin_of(&url);
    let req = |gate: &FileGate, rel: &str, main: bool| {
        preview_request_path(&format!("{o}/{rel}"), main, gate, &ctx)
    };
    assert_eq!(
        preview_request_path(&url, true, &gate, &ctx),
        Some(fx.at("A/index.html"))
    );
    assert_eq!(req(&gate, "style.css", false), Some(fx.at("A/style.css")));
    assert_eq!(
        req(&gate, "sub/data.json", false),
        Some(fx.at("A/sub/data.json"))
    );
    // Sensitive names, by requested or real path, for every request.
    for main in [false, true] {
        assert_eq!(req(&gate, ".env", main), None);
        assert_eq!(
            req(&gate, "settings.txt", main),
            None,
            "settings.txt -> .env"
        );
        assert_eq!(
            req(&gate, ".ssh/data.json", main),
            None,
            "a folder alias named .ssh"
        );
        assert_eq!(
            req(&gate, "link.txt", main),
            None,
            "a symlink out of the folder"
        );
        assert_eq!(req(&gate, "missing.js", main), None);
        assert_eq!(req(&gate, "sub%2Fdata.json", main), None, "encoded slash");
    }
    // A folder is never a subresource; as a document it is the directory listing
    // under its own pin (Hermes Desktop (`preview-file-scope.ts:110-111`)).
    assert_eq!(req(&gate, "", false), None, "a folder is not a file");
    assert_eq!(
        req(&gate, "", true),
        Some(fx.at("A")),
        "the pin's own folder lists as a document"
    );
    assert_eq!(
        req(&gate, "../B/canary.txt", false),
        None,
        "`..` stops at the origin's folder"
    );
    assert_eq!(
        req(&gate, "sub/data.json", true),
        None,
        "a document must belong to its token's pin"
    );
    // After a re-pin into the subfolder, the folder's older origin is dead even
    // for files inside the new pin (a leftover worker or frame of that origin).
    let pin_sub = file_pin_for(&file_url(&fx.at("A/sub/data.json")), &ctx).unwrap();
    let sub_url = gate
        .preview_url(&fx.at("A/sub/data.json"), &pin_sub)
        .unwrap();
    let mut in_sub = gate.clone();
    in_sub.did_navigate(&sub_url, &ctx);
    assert_eq!(
        preview_request_path(&sub_url, false, &in_sub, &ctx),
        Some(fx.at("A/sub/data.json"))
    );
    assert_eq!(
        req(&in_sub, "sub/data.json", false),
        None,
        "same file, previous pin's origin"
    );
    // Another pin's token serves documents of that pin only, and no subresource
    // while it is not the committed origin.
    let pin_b = file_pin_for(&file_url(&fx.at("B/page.html")), &ctx).unwrap();
    let b_url = gate.preview_url(&fx.at("B/page.html"), &pin_b).unwrap();
    let ob = origin_of(&b_url);
    assert_eq!(
        preview_request_path(&b_url, true, &gate, &ctx),
        Some(fx.at("B/page.html"))
    );
    assert_eq!(
        preview_request_path(&format!("{ob}/canary.txt"), false, &gate, &ctx),
        None
    );
    gate.did_navigate(&b_url, &ctx);
    assert_eq!(
        preview_request_path(&format!("{ob}/canary.txt"), false, &gate, &ctx),
        Some(fx.at("B/canary.txt"))
    );
    assert_eq!(
        req(&gate, "style.css", false),
        None,
        "the previous pin's origin is dead after a re-pin"
    );
    // No committed document: nothing but approved documents.
    let mut fresh = FileGate::default();
    let pin_a = file_pin_for(&file_url(&fx.at("A/index.html")), &ctx).unwrap();
    let a2 = fresh.preview_url(&fx.at("A/index.html"), &pin_a).unwrap();
    assert_eq!(
        preview_request_path(
            &format!("{}/style.css", origin_of(&a2)),
            false,
            &fresh,
            &ctx
        ),
        None
    );
}

/// Shared folders: the document may load only itself (Hermes Desktop (`preview-file-scope.ts:30-33`)).
#[test]
fn preview_requests_in_a_shared_folder_load_only_the_document() {
    let fx = fixture("schemeshared");
    let mut ctx = fx.ctx();
    fx.write("S/doc.html");
    fx.write("S/other.html");
    ctx.temp_dirs = vec![fx.at("S")];
    let (gate, url) = preview_gate(&fx.at("S/doc.html"), &ctx);
    assert!(gate.pin().unwrap().file_only);
    let o = origin_of(&url);
    assert_eq!(
        preview_request_path(&url, true, &gate, &ctx),
        Some(fx.at("S/doc.html"))
    );
    assert_eq!(
        preview_request_path(&url, false, &gate, &ctx),
        Some(fx.at("S/doc.html"))
    );
    assert_eq!(
        preview_request_path(&format!("{o}/other.html"), false, &gate, &ctx),
        None
    );
    assert_eq!(
        preview_request_path(&format!("{o}/other.html"), true, &gate, &ctx),
        None,
        "its own pin is another file"
    );
}

/// D1: scheme navigations (documents, frames, re-pins).
#[cfg(unix)]
#[test]
fn preview_navigation_rules() {
    let fx = fixture("schemenav");
    let ctx = fx.ctx();
    let (mut gate, url) = preview_gate(&fx.at("A/index.html"), &ctx);
    let o = origin_of(&url);
    let nav = |gate: &FileGate, url: &str, main_frame, from_host| {
        decide_navigation(
            &NavRequest {
                url,
                main_frame,
                from_host,
                download: false,
            },
            gate,
            &ctx,
        )
    };
    let block = NavDecision::Block(NavBlock::FileNotAllowed);
    assert_eq!(
        nav(&gate, &url, true, true),
        NavDecision::Allow,
        "host load, back/forward, reload"
    );
    assert_eq!(
        nav(&gate, &format!("{o}/style.css"), true, false),
        NavDecision::Allow,
        "same-folder link"
    );
    assert_eq!(
        nav(&gate, &format!("{o}/style.css"), false, false),
        NavDecision::Allow,
        "frame inside"
    );
    assert_eq!(
        nav(&gate, &format!("{o}/sub/data.json"), true, false),
        NavDecision::LoadFile {
            path: fx.at("A/sub/data.json"),
            read_access: fx.at("A/sub"),
            suffix: String::new()
        },
        "a subfolder link re-pins under its own token"
    );
    assert_eq!(
        nav(&gate, &format!("{o}/sub/data.json"), true, true),
        block,
        "never across pins under one token"
    );
    for rel in [".env", "settings.txt", "missing.html", "sub%2Fdata.json"] {
        assert_eq!(
            nav(&gate, &format!("{o}/{rel}"), true, false),
            block,
            "{rel}"
        );
        assert_eq!(
            nav(&gate, &format!("{o}/{rel}"), false, false),
            block,
            "{rel}"
        );
    }
    // A symlink out of the folder is judged by where it points: refused as a
    // frame, and as a top-level page it opens its (non-sensitive) target
    // under the target's own pin, as Desktop's `realLocalPath` + mainFrame
    // rule does (Hermes Desktop (`preview-file-scope.ts:32-34,53-61`)).
    assert_eq!(
        nav(&gate, &format!("{o}/link.txt"), false, false),
        block,
        "link.txt"
    );
    assert_eq!(
        nav(&gate, &format!("{o}/link.txt"), true, false),
        NavDecision::LoadFile {
            path: fx.at("B/canary.txt"),
            read_access: fx.at("B"),
            suffix: String::new()
        },
        "link.txt"
    );
    assert_eq!(
        nav(
            &gate,
            "hermes-preview://0123456789abcdef0123456789abcdef/index.html",
            true,
            true
        ),
        block
    );
    let env_url = format!("{o}/.env");
    let dl = NavRequest {
        url: &env_url,
        main_frame: true,
        from_host: false,
        download: true,
    };
    assert_eq!(decide_navigation(&dl, &gate, &ctx), block);
    // After a re-pin to B, a frame from A's origin is refused; A's document may still be
    // reached by history (it is A's own pin) and then A is the committed origin again.
    let pin_b = file_pin_for(&file_url(&fx.at("B/page.html")), &ctx).unwrap();
    let b_url = gate.preview_url(&fx.at("B/page.html"), &pin_b).unwrap();
    gate.did_navigate(&b_url, &ctx);
    assert_eq!(nav(&gate, &format!("{o}/style.css"), false, false), block);
    assert_eq!(nav(&gate, &url, true, true), NavDecision::Allow);
}

/// Range requests for media seeks (RFC 9110 §14).
#[test]
fn range_headers_parse_like_rfc_9110() {
    use ByteRange::*;
    let r = |h: &str, len| parse_range(Some(h), len);
    assert_eq!(parse_range(None, 10), Full);
    assert_eq!(r("bytes=0-3", 10), Partial { start: 0, end: 3 });
    assert_eq!(r("bytes=2-5", 10), Partial { start: 2, end: 5 });
    assert_eq!(
        r(" bytes=4-100", 10),
        Partial { start: 4, end: 9 },
        "end clamps to the file"
    );
    assert_eq!(r("bytes=7-", 10), Partial { start: 7, end: 9 });
    assert_eq!(
        r("bytes=0-", 3 * OPEN_RANGE_CHUNK),
        Partial {
            start: 0,
            end: OPEN_RANGE_CHUNK - 1
        },
        "open ranges come in chunks"
    );
    assert_eq!(r("bytes=-3", 10), Partial { start: 7, end: 9 });
    assert_eq!(r("bytes=-30", 10), Partial { start: 0, end: 9 });
    assert_eq!(r("bytes=10-", 10), Unsatisfiable);
    assert_eq!(r("bytes=10-12", 10), Unsatisfiable);
    assert_eq!(r("bytes=-0", 10), Unsatisfiable);
    assert_eq!(r("bytes=0-0", 0), Unsatisfiable);
    assert_eq!(r("bytes=-5", 0), Unsatisfiable);
    for ignored in [
        "bytes=5-2",
        "bytes=0-1,4-5",
        "items=0-1",
        "bytes=a-b",
        "bytes=-",
        "bytes=+1-2",
        "bytes=1",
    ] {
        assert_eq!(r(ignored, 10), Full, "{ignored}");
    }
}

#[test]
fn preview_responses_carry_type_length_and_ranges() {
    let fx = fixture("serve");
    let ctx = fx.ctx();
    fs::write(fx.at("A/clip.mp4"), b"0123456789").unwrap();
    let (gate, url) = preview_gate(&fx.at("A/index.html"), &ctx);
    let o = origin_of(&url);
    let get = |rel: &str, range: Option<&str>| {
        serve_preview_request(&format!("{o}/{rel}"), false, range, &gate, &ctx)
    };
    let header = |s: &PreviewServed, k: &str| {
        s.headers
            .iter()
            .find(|(n, _)| n == k)
            .map(|(_, v)| v.clone())
    };
    let full = get("clip.mp4", None).unwrap();
    assert_eq!(
        (full.status, full.body.as_slice()),
        (200, &b"0123456789"[..])
    );
    assert_eq!(header(&full, "Content-Type").as_deref(), Some("video/mp4"));
    assert_eq!(header(&full, "Content-Length").as_deref(), Some("10"));
    assert_eq!(header(&full, "Accept-Ranges").as_deref(), Some("bytes"));
    let part = get("clip.mp4", Some("bytes=2-5")).unwrap();
    assert_eq!((part.status, part.body.as_slice()), (206, &b"2345"[..]));
    assert_eq!(
        header(&part, "Content-Range").as_deref(),
        Some("bytes 2-5/10")
    );
    assert_eq!(header(&part, "Content-Length").as_deref(), Some("4"));
    let tail = get("clip.mp4", Some("bytes=-2")).unwrap();
    assert_eq!((tail.status, tail.body.as_slice()), (206, &b"89"[..]));
    let past = get("clip.mp4", Some("bytes=10-")).unwrap();
    assert_eq!((past.status, past.body.len()), (416, 0));
    assert_eq!(
        header(&past, "Content-Range").as_deref(),
        Some("bytes */10")
    );
    assert_eq!(
        header(&get("index.html", None).unwrap(), "Content-Type").as_deref(),
        Some("text/html")
    );
    assert_eq!(
        get(".env", Some("bytes=0-1")),
        None,
        "the verdict comes before any byte"
    );
    assert_eq!(mime_for_path(Path::new("a/B.CSS")), "text/css");
    assert_eq!(mime_for_path(Path::new("a/app.mjs")), "text/javascript");
    assert_eq!(
        mime_for_path(Path::new("a/noext")),
        "application/octet-stream"
    );
}

/// Review F1: non-ASCII names never panic (Desktop: `/^file:/i.test(raw)`,
/// Hermes Desktop (`hardening.ts:597`)).
#[test]
fn requested_local_path_handles_non_ascii_names() {
    let ctx = FileScopeContext {
        cwd: PathBuf::from("/srv/work"),
        ..Default::default()
    };
    assert_eq!(
        requested_local_path("日本語.html", &ctx),
        Some(PathBuf::from("/srv/work/日本語.html"))
    );
    assert_eq!(
        requested_local_path("/été/a.html", &ctx),
        Some(PathBuf::from("/été/a.html"))
    );
    assert_eq!(
        requested_local_path("résumé.html", &ctx),
        Some(PathBuf::from("/srv/work/résumé.html"))
    );
    #[cfg(not(windows))]
    assert_eq!(
        requested_local_path("FILE:///srv/x%20y.html", &ctx),
        Some(PathBuf::from("/srv/x y.html"))
    );
    #[cfg(windows)]
    assert_eq!(
        requested_local_path("FILE:///C:/srv/x%20y.html", &ctx),
        Some(PathBuf::from(r"C:\srv\x y.html"))
    );
    assert_eq!(
        requested_local_path("fil", &ctx),
        Some(PathBuf::from("/srv/work/fil"))
    );
    // `/^file:/i` does not trim (Hermes Desktop (`preview-file-scope.ts:104`)).
    assert_eq!(file_pin_for(" file:///", &ctx), None);
}

/// Review LOW + D3: the handoff runs in the main frame only; the inspector starts off.
#[test]
fn handoff_is_main_frame_only_and_the_inspector_starts_off() {
    const { assert!(HANDOFF_MAIN_FRAME_ONLY) };
    const { assert!(!INSPECTABLE_BY_DEFAULT) };
}

/// Save-dialog defaults (Hermes Desktop (`main.ts:5316-5346,6555-6583`)).
#[test]
fn downloads_are_offered_in_downloads_with_a_mime_extension() {
    let dl = Path::new("/Users/me/Downloads");
    assert_eq!(
        download_plan("report.pdf", "application/pdf", dl),
        DownloadPlan {
            default_path: dl.join("report.pdf"),
            image_filters: false
        }
    );
    assert_eq!(
        download_plan("chart", "image/png; charset=binary", dl),
        DownloadPlan {
            default_path: dl.join("chart.png"),
            image_filters: true
        }
    );
    assert_eq!(
        download_plan("", "text/plain", dl).default_path,
        dl.join("download")
    );
    assert_eq!(
        download_plan("../../.ssh/authorized_keys", "text/plain", dl).default_path,
        dl.join("authorized_keys")
    );
    assert_eq!(
        download_plan("..", "image/svg+xml", dl).default_path,
        dl.join("download.svg")
    );
    assert_eq!(extension_for_mime_type("IMAGE/WEBP"), ".webp");
    assert_eq!(extension_for_mime_type("application/zip"), "");
}

/// Print is a no-op (`src/app/chat/right-rail/preview-pane.tsx:250-262`).
#[test]
fn print_guard_stubs_window_print() {
    assert!(PRINT_GUARD_SCRIPT.contains("window.print=function(){console.warn("));
    assert!(PRINT_GUARD_SCRIPT.contains("Printing is disabled in the in-app preview"));
}
