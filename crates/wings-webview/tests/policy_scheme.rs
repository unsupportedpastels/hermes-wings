//! Preview streaming, path-secret gating, approvals, and parity matrix.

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
#[cfg(unix)]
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

// ---------------------------------------------------------------------------
// Round 3 security review (N1, N2, L1, L2, logs) and the Desktop parity table
// ---------------------------------------------------------------------------

/// Review N1 / L7: every request shape streams in chunks of at most
/// `OPEN_RANGE_CHUNK`; a 1 GiB file never sits in memory (whole file, closed
/// range, open range). Proved with deterministic chunk/byte/struct-size
/// counters instead of load-sensitive process-wide `VmHWM`. `Content-Length`
/// stays the range length.
#[test]
fn preview_responses_stream_large_files_in_bounded_chunks() {
    let fx = fixture("big");
    let ctx = fx.ctx();
    let len: u64 = 1 << 30;
    let big = fx.at("A/big.bin");
    fs::File::create(&big).unwrap().set_len(len).unwrap(); // sparse
    let (gate, url) = preview_gate(&fx.at("A/index.html"), &ctx);
    let o = origin_of(&url);
    assert!(
        std::mem::size_of::<FileStream>() <= 128,
        "FileStream must hold no file buffer (size={})",
        std::mem::size_of::<FileStream>()
    );
    let closed = format!("bytes=0-{}", len - 1);
    let shifted = format!("bytes=1-{}", len - 1);
    for (range, status, expect) in [
        (None, 200, len),
        (Some(closed.as_str()), 206, len),
        (Some(shifted.as_str()), 206, len - 1),
        (Some("bytes=0-"), 206, OPEN_RANGE_CHUNK),
    ] {
        let response =
            open_preview_response(&format!("{o}/big.bin"), false, range, &gate, &ctx).unwrap();
        assert_eq!(response.status, status, "{range:?}");
        let length = response
            .headers
            .iter()
            .find(|(k, _)| k == "Content-Length")
            .map(|(_, v)| v.clone());
        assert_eq!(length, Some(expect.to_string()), "{range:?}");
        let PreviewBody::File(mut stream) = response.body else {
            panic!("{range:?}: a file body streams")
        };
        assert_eq!(stream.remaining(), expect);
        let (mut total, mut largest, mut chunks) = (0u64, 0usize, 0u64);
        let mut expected_remaining = expect;
        while let Some(chunk) = stream.next_chunk().unwrap() {
            assert!(!chunk.is_empty(), "{range:?}: empty chunk");
            largest = largest.max(chunk.len());
            total += chunk.len() as u64;
            expected_remaining -= chunk.len() as u64;
            assert_eq!(
                stream.remaining(),
                expected_remaining,
                "{range:?}: remaining counter drift"
            );
            chunks += 1;
        }
        assert_eq!(total, expect, "{range:?}");
        assert!(
            largest as u64 <= OPEN_RANGE_CHUNK,
            "{range:?}: largest buffer {largest} bytes"
        );
        assert_eq!(
            chunks,
            expect.div_ceil(OPEN_RANGE_CHUNK),
            "{range:?}: unexpected chunk count"
        );
    }
    let _ = fs::remove_file(&big);
    // A file that shrinks under its response is an error, never a short body.
    fs::write(fx.at("A/shrink.bin"), b"0123456789").unwrap();
    let response =
        open_preview_response(&format!("{o}/shrink.bin"), false, None, &gate, &ctx).unwrap();
    let PreviewBody::File(mut stream) = response.body else {
        panic!("file body")
    };
    fs::File::create(fx.at("A/shrink.bin"))
        .unwrap()
        .set_len(5)
        .unwrap();
    assert!(stream.next_chunk().is_err());
}

/// Review N2: the token is the page's origin, which WebKit hands to every
/// frame the page embeds; without the pin's path secret it names nothing, for
/// documents, subresources and navigations alike.
#[cfg(unix)]
#[test]
fn preview_origin_without_its_path_secret_names_nothing() {
    let fx = fixture("secret");
    let ctx = fx.ctx();
    let (gate, url) = preview_gate(&fx.at("A/index.html"), &ctx);
    let o = origin_of(&url);
    let t = preview_token(&url).unwrap().to_string();
    let a_path = url::Url::from_directory_path(fx.at("A"))
        .unwrap()
        .path()
        .to_string();
    assert_eq!(
        preview_request_path(&format!("{o}/style.css"), false, &gate, &ctx),
        Some(fx.at("A/style.css"))
    );
    let wrong = "0".repeat(32);
    for guess in [
        format!("hermes-preview://{t}/style.css"),
        format!("hermes-preview://{t}{a_path}style.css"),
        format!("hermes-preview://{t}/{wrong}{a_path}style.css"),
        format!("hermes-preview://{t}/{wrong}/style.css"),
        format!("hermes-preview://{t}//style.css"),
    ] {
        for main in [false, true] {
            assert_eq!(
                preview_request_path(&guess, main, &gate, &ctx),
                None,
                "{guess} main={main}"
            );
        }
        for (main_frame, from_host) in [(true, false), (false, false), (true, true)] {
            let req = NavRequest {
                url: &guess,
                main_frame,
                from_host,
                download: false,
            };
            assert_eq!(
                decide_navigation(&req, &gate, &ctx),
                NavDecision::Block(NavBlock::FileNotAllowed),
                "{guess}"
            );
        }
    }
    // Root-relative URLs drop the secret, as they leave the pin on Desktop.
    let root_relative = url::Url::parse(&url)
        .unwrap()
        .join("/style.css")
        .unwrap()
        .to_string();
    assert_eq!(
        preview_request_path(&root_relative, false, &gate, &ctx),
        None
    );
}

/// Review L1: a page-started top-level `hermes-preview:` load must come from
/// the committed document's origin; host loads (back/forward, reload, the
/// deferred re-pin) are unaffected.
#[cfg(unix)]
#[test]
fn page_started_top_level_preview_loads_need_the_committed_origin() {
    let fx = fixture("l1");
    let ctx = fx.ctx();
    let (mut gate, url) = preview_gate(&fx.at("A/index.html"), &ctx);
    let block = NavDecision::Block(NavBlock::FileNotAllowed);
    let nav = |gate: &FileGate, url: &str, main_frame, from_host, download| {
        decide_navigation(
            &NavRequest {
                url,
                main_frame,
                from_host,
                download,
            },
            gate,
            &ctx,
        )
    };
    let pin_b = file_pin_for(&file_url(&fx.at("B/page.html")), &ctx).unwrap();
    let b_url = gate.preview_url(&fx.at("B/page.html"), &pin_b).unwrap();
    gate.did_navigate(&b_url, &ctx);
    assert_eq!(
        nav(&gate, &url, true, false, false),
        block,
        "after re-pin to B: page-started main nav to A"
    );
    assert_eq!(
        nav(&gate, &url, true, true, false),
        NavDecision::Allow,
        "history and reload are host loads"
    );
    gate.did_navigate("https://example.com/", &ctx);
    assert_eq!(
        nav(&gate, &url, true, false, false),
        block,
        "on an http page: page-started main nav"
    );
    assert_eq!(
        nav(&gate, &url, true, false, true),
        block,
        "on an http page: with download"
    );
    assert_eq!(
        nav(&gate, &url, false, false, false),
        block,
        "on an http page: subframe nav"
    );
    assert_eq!(
        preview_request_path(
            &format!("{}/style.css", origin_of(&url)),
            false,
            &gate,
            &ctx
        ),
        None
    );
    assert_eq!(
        nav(&gate, &file_url(&fx.at("A/index.html")), true, false, false),
        block,
        "on an http page: raw file nav"
    );
}

/// Review L2: one pending approval, replaced by each approval, never recorded
/// for a fragment link, cleared when its navigation fails or is cancelled.
#[test]
fn document_approvals_never_outlive_their_navigation() {
    let doc = "hermes-preview://t/s/a/index.html";
    let mut a = DocumentApproval::default();
    a.approve(doc, "hermes-preview://t/s/a/other.html");
    assert!(a.take(doc));
    assert!(!a.take(doc), "an approval is used once");
    a.approve(&format!("{doc}#top"), doc);
    assert_eq!(a.pending(), None, "a fragment link starts no request");
    assert!(!a.take(doc));
    a.approve(doc, "");
    a.approve("hermes-preview://t/s/a/next.html", doc);
    assert!(!a.take(doc), "the newest approval replaces the older one");
    assert!(a.take("hermes-preview://t/s/a/next.html"));
    a.approve(doc, "https://example.com/");
    a.clear(); // didFailProvisionalNavigation / didFailNavigation / commit
    assert!(!a.take(doc));
    a.approve(&format!("{doc}#x"), "https://example.com/");
    assert!(a.take(doc), "the document request carries no fragment");
    assert!(is_fragment_navigation("https://x/a", "https://x/a#b"));
    assert!(!is_fragment_navigation("https://x/a", "https://x/b#b"));
    assert!(!is_fragment_navigation("https://x/a#b", "https://x/a"));
}

/// Review INFO: no origin token or path secret reaches events or logs.
#[test]
fn preview_urls_are_redacted_in_events_and_logs() {
    let fx = fixture("redact");
    let ctx = fx.ctx();
    let (gate, url) = preview_gate(&fx.at("A/index.html"), &ctx);
    let t = preview_token(&url).unwrap().to_string();
    let secret = gate.origin(&t).unwrap().secret.clone();
    assert_eq!(gate.display_url(&url), file_url(&fx.at("A/index.html")));
    for unmapped in [
        format!("hermes-preview://{t}/x.html"),
        format!("hermes-preview://{t}/{}/x.html", "0".repeat(32)),
        "hermes-preview://nope/".to_string(),
    ] {
        let shown = gate.display_url(&unmapped);
        assert_eq!(shown, REDACTED_PREVIEW_URL, "{unmapped}");
    }
    assert!(
        !gate
            .display_url(&format!("hermes-preview://{t}/{secret}/no/such"))
            .contains(&secret)
    );
    let denied = describe_denied_url(&url);
    assert!(
        !denied.contains(&t) && !denied.contains(&secret),
        "{denied}"
    );
}

/// Desktop shows a directory listing for a folder URL (`previewFilePinFor`
/// pins a folder with `file: null`, Hermes Desktop (`preview-file-scope.ts:110-111`)).
#[cfg(unix)]
#[test]
fn folder_urls_show_a_listing_like_desktop() {
    let fx = fixture("listing");
    let ctx = fx.ctx();
    fx.write("A/sub/two words&<b>.txt");
    let mut gate = FileGate::default();
    let pin = file_pin_for(&file_url(&fx.at("A/sub")), &ctx).unwrap();
    assert_eq!(
        pin,
        FilePin {
            file: None,
            file_only: false,
            root: fx.at("A/sub")
        }
    );
    let url = gate.preview_url(&fx.at("A/sub"), &pin).unwrap();
    assert!(url.ends_with("/A/sub/"), "{url}");
    let served = serve_preview_request(&url, true, None, &gate, &ctx).unwrap();
    assert_eq!(served.status, 200);
    let html = String::from_utf8(served.body).unwrap();
    assert!(
        html.contains(&format!("<h1>Index of {}/</h1>", fx.at("A/sub").display())),
        "{html}"
    );
    assert!(html.contains("<a href=\"../\">[parent directory]</a>"));
    assert!(html.contains("<a href=\"data.json\">data.json</a>"));
    assert!(
        html.contains("<a href=\"two%20words%26%3Cb%3E.txt\">two words&amp;&lt;b&gt;.txt</a>"),
        "{html}"
    );
    assert!(html.contains("<th>Name</th><th>Size</th><th>Date Modified</th>"));
    assert_eq!(
        serve_preview_request(&url, false, None, &gate, &ctx),
        None,
        "a folder is never a subresource"
    );
    gate.did_navigate(&url, &ctx);
    assert_eq!(gate.pin(), Some(&pin));
    // Its entries open as top-level pages under the folder's own origin.
    let entry = format!("{url}data.json");
    let req = NavRequest {
        url: &entry,
        main_frame: true,
        from_host: false,
        download: false,
    };
    assert_eq!(decide_navigation(&req, &gate, &ctx), NavDecision::Allow);
}

/// Round 3 parent decision: the per-request check's ALLOW set equals
/// Desktop's. One row per rule of Hermes Desktop (`preview-file-scope.ts`), run
/// against `preview_request_path` (subresources and documents) and
/// `decide_navigation` (page-started top-level loads and frames).
#[cfg(unix)]
#[test]
fn file_scope_allow_set_equals_desktop() {
    let fx = fixture("parity");
    for rel in [
        "A/sub/page.html",
        "A-other/leaf.txt",
        "home/a.html",
        "home/b.html",
        "home/.hermes/cache/documents/x.html",
        "home/.hermes/cache/documents/y.html",
    ] {
        fx.write(rel);
    }
    let mut ctx = fx.ctx();
    ctx.home_dir = Some(fx.at("home"));
    ctx.set_sensitive_hermes_home(&fx.at("home/.hermes"));
    let (ga, ua) = preview_gate(&fx.at("A/index.html"), &ctx);
    let oa = origin_of(&ua);
    let (gsub, usub) = preview_gate(&fx.at("A/sub/page.html"), &ctx);
    let osub = origin_of(&usub);
    let (gc, uc) = preview_gate(&fx.at("C/index.html"), &ctx);
    let oc = origin_of(&uc);
    let (gh, uh) = preview_gate(&fx.at("home/a.html"), &ctx);
    let oh = origin_of(&uh);
    let (gx, ux) = preview_gate(&fx.at("home/.hermes/cache/documents/x.html"), &ctx);
    let ox = origin_of(&ux);
    let mut gweb = ga.clone();
    gweb.did_navigate("https://example.com/", &ctx);

    let top = |g: &FileGate, url: String| {
        let d = decide_navigation(
            &NavRequest {
                url: &url,
                main_frame: true,
                from_host: false,
                download: false,
            },
            g,
            &ctx,
        );
        let allowed = matches!(d, NavDecision::Allow | NavDecision::LoadFile { .. });
        // A re-pinned page is then served as its own pin's document.
        if let NavDecision::LoadFile { path, .. } = &d {
            let mut g = g.clone();
            let pin = file_pin_for(&file_url(path), &ctx).unwrap();
            let doc = g.preview_url(path, &pin).unwrap();
            assert_eq!(
                preview_request_path(&doc, true, &g, &ctx).as_ref(),
                Some(path),
                "{url}"
            );
        }
        allowed
    };
    let frame = |g: &FileGate, url: String| {
        decide_navigation(
            &NavRequest {
                url: &url,
                main_frame: false,
                from_host: false,
                download: false,
            },
            g,
            &ctx,
        ) == NavDecision::Allow
    };
    let sub = |g: &FileGate, url: String| preview_request_path(&url, false, g, &ctx).is_some();
    let pin_of = |rel: &str| file_pin_for(&file_url(&fx.at(rel)), &ctx).unwrap();

    let rows: Vec<(&str, bool, bool)> = vec![
        (
            ":28 missing target, top-level",
            top(&ga, format!("{oa}/missing.html")),
            false,
        ),
        (
            ":28 missing target, subresource",
            sub(&ga, format!("{oa}/missing.js")),
            false,
        ),
        (
            ":28 sensitive real name, top-level",
            top(&ga, format!("{oa}/.env")),
            false,
        ),
        (
            ":28 sensitive real name, subresource",
            sub(&ga, format!("{oa}/.env")),
            false,
        ),
        (
            ":28 innocent name resolving to a sensitive one, top-level",
            top(&ga, format!("{oa}/settings.txt")),
            false,
        ),
        (
            ":57 sensitive requested name, top-level",
            top(&gc, format!("{oc}/.env")),
            false,
        ),
        (
            ":57 sensitive requested name, subresource",
            sub(&gc, format!("{oc}/.env")),
            false,
        ),
        (
            ":57 innocent target of that name, subresource",
            sub(&gc, format!("{oc}/config/local-secrets")),
            true,
        ),
        (
            ":32-34 top-level, same folder",
            top(&ga, format!("{oa}/style.css")),
            true,
        ),
        (
            ":32-34 top-level, subfolder",
            top(&ga, format!("{oa}/sub/data.json")),
            true,
        ),
        (
            ":32-34 top-level, sibling folder",
            top(&ga, format!("{oa}/../B/page.html")),
            true,
        ),
        (
            ":32-34 top-level, parent folder after a subfolder re-pin",
            top(&gsub, format!("{osub}/../index.html")),
            true,
        ),
        (
            ":32-34 top-level, a folder (listing)",
            top(&ga, format!("{oa}/sub/")),
            true,
        ),
        (
            ":32-34 top-level, home folder neighbour",
            top(&gh, format!("{oh}/b.html")),
            true,
        ),
        (
            ":32-34 top-level, Hermes home neighbour",
            top(&gx, format!("{ox}/y.html")),
            true,
        ),
        (
            ":32-34 top-level, folder of a shared folder",
            top(&gh, format!("{oh}/.hermes/cache/documents/")),
            true,
        ),
        (
            ":36-38 no file document: subresource",
            sub(&gweb, format!("{oa}/style.css")),
            false,
        ),
        (
            ":40 folder pin: inside",
            sub(&ga, format!("{oa}/style.css")),
            true,
        ),
        (
            ":40 folder pin: subfolder",
            sub(&ga, format!("{oa}/sub/data.json")),
            true,
        ),
        (
            ":40 folder pin: sibling folder",
            sub(&ga, format!("{oa}/../B/canary.txt")),
            false,
        ),
        (
            ":45-49 folder pin: a sibling sharing the root's prefix",
            sub(&ga, format!("{oa}/../A-other/leaf.txt")),
            false,
        ),
        (
            ":40 folder pin: a symlink pointing out",
            sub(&ga, format!("{oa}/link.txt")),
            false,
        ),
        (
            ":40 folder pin: frame inside",
            frame(&ga, format!("{oa}/style.css")),
            true,
        ),
        (
            ":40 folder pin: frame outside",
            frame(&ga, format!("{oa}/../B/page.html")),
            false,
        ),
        (
            ":40 shared folder: the document itself",
            sub(&gh, uh.clone()),
            true,
        ),
        (
            ":40 shared folder: a neighbour",
            sub(&gh, format!("{oh}/b.html")),
            false,
        ),
        (
            ":40 Hermes home: a neighbour",
            sub(&gx, format!("{ox}/y.html")),
            false,
        ),
        (
            ":67-85 home folder is shared",
            pin_of("home/a.html").file_only,
            true,
        ),
        (
            ":67-85 anything inside a Hermes home is shared",
            pin_of("home/.hermes/cache/documents/x.html").file_only,
            true,
        ),
        (
            ":112 a project folder is not shared",
            pin_of("A/index.html").file_only,
            false,
        ),
        (
            ":110-111 a folder pins itself with no file",
            pin_of("A/sub")
                == FilePin {
                    file: None,
                    file_only: false,
                    root: fx.at("A/sub"),
                },
            true,
        ),
        (
            ":112 the filesystem root is shared",
            file_pin_for("file:///", &ctx).unwrap().file_only,
            true,
        ),
    ];
    let wrong: Vec<_> = rows
        .iter()
        .filter(|(_, got, want)| got != want)
        .map(|(rule, got, _)| format!("{rule}: got {got}"))
        .collect();
    assert!(
        wrong.is_empty(),
        "rows that differ from Desktop:\n{}",
        wrong.join("\n")
    );
    assert_eq!(rows.len(), 32);
}
