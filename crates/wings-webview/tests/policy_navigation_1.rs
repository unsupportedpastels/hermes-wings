//! Sensitive files and top-level navigation / preview-scheme mapping.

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

fn url_of(target: &str) -> String {
    if target.starts_with("file:") {
        target.to_string()
    } else {
        file_url(Path::new(target))
    }
}

fn load(
    gate: Option<&FileGate>,
    target: impl AsRef<Path>,
    resource: &str,
    ctx: &FileScopeContext,
) -> bool {
    let t = target.as_ref().to_string_lossy().into_owned();
    file_load_allowed(&url_of(&t), resource == "mainFrame", gate, ctx)
}

/// Desktop's `openedAt`: a gate whose committed document is `file`.
fn opened_at(file: impl AsRef<Path>, ctx: &FileScopeContext) -> FileGate {
    let mut gate = FileGate::default();
    assert!(
        load(Some(&gate), file.as_ref(), "mainFrame", ctx),
        "first page loads"
    );
    gate.did_navigate(&file_url(file.as_ref()), ctx);
    gate
}

// ---------------------------------------------------------------------------
// Wings rules with no single Desktop test file (sources cited in policy.rs)
// ---------------------------------------------------------------------------

/// `sensitiveFileBlockReason`, Hermes Desktop (`hardening.ts:431-478`), incl. relocated stores `:381-429`.
#[test]
fn sensitive_files_are_blocked_like_desktop() {
    let fx = fixture("sensitive-names");
    let mut ctx = fx.ctx();
    fs::create_dir_all(fx.at("hh/profiles/work")).unwrap();
    ctx.set_sensitive_hermes_home(&fx.at("hh"));
    let blocked = |p: &str| sensitive_file_block_reason(p, &ctx).is_some();
    for p in [
        "/u/.ssh/config",
        "/u/.gnupg/pubring.kbx",
        "/u/.aws/credentials",
        "/w/.env",
        "/w/.env.local",
        "/w/.env.production",
        "/u/id_rsa",
        "/u/id_ed25519.bak",
        "/c/cert.pem",
        "/c/store.P12",
        "/c/k.pfx",
        "/c/db.kdbx",
        "/u/.npmrc",
        "/u/.netrc",
        "/u/.pypirc",
        "C:\\Users\\me\\.ssh\\id_rsa",
    ] {
        assert!(blocked(p), "{p} should be blocked");
    }
    for p in [
        "/w/.env.example",
        "/w/.env.sample",
        "/u/id_rsa.pub",
        "/u/id_rsa.",
        "/u/id_rsax",
        "/w/index.html",
        "/w/env.txt",
        "/",
    ] {
        assert!(!blocked(p), "{p} should be allowed");
    }
    let hh = fx.at("hh");
    assert!(blocked(
        &hh.join("profiles/work/auth.json").to_string_lossy()
    ));
    assert!(blocked(&hh.join("vault/x.json").to_string_lossy()));
    assert!(blocked(&hh.join("mcp-tokens").to_string_lossy()));
    assert!(!blocked(
        &hh.join("profiles/work/report.html").to_string_lossy()
    ));
    // A relocated store: the vault symlinks outside every registered home.
    #[cfg(unix)]
    {
        fs::create_dir_all(fx.at("outside-vault")).unwrap();
        fx.write("outside-vault/secret.json");
        std::os::unix::fs::symlink(fx.at("outside-vault"), hh.join("vault")).unwrap();
        assert!(blocked(
            &fx.at("outside-vault/secret.json").to_string_lossy()
        ));
    }
}

/// `realLocalPath` (Hermes Desktop (`preview-file-scope.ts:53-61`)) plus the real-path
/// check of `previewFileVerdict` (`:28`): Wings resolves both in
/// `real_local_path`, which host loads (`load_file`) and pins use directly.
#[cfg(unix)]
#[test]
fn real_local_path_refuses_innocent_names_that_resolve_to_secrets() {
    let fx = fixture("realpath");
    let ctx = fx.ctx();
    fs::create_dir_all(fx.at("u/.ssh")).unwrap();
    fx.write("u/.ssh/id_ed25519");
    std::os::unix::fs::symlink(fx.at("u/.ssh/id_ed25519"), fx.at("A/readme.txt")).unwrap();
    assert_eq!(
        real_local_path(&file_url(&fx.at("A/readme.txt")), &ctx),
        None
    );
    assert_eq!(
        real_local_path(&file_url(&fx.at("A/settings.txt")), &ctx),
        None,
        "settings.txt -> .env"
    );
    assert_eq!(
        real_local_path(&file_url(&fx.at("A/style.css")), &ctx),
        Some(fx.at("A/style.css"))
    );
}

/// Navigation decisions the WebKit delegate makes (Wings composition of the
/// rules above). Parent decision D1: raw `file:` navigations are refused unless
/// they lie inside the committed pin, and then they go to the scheme URL.
#[test]
fn navigation_rules() {
    let fx = fixture("nav");
    let ctx = fx.ctx();
    let gate = opened_at(fx.at("A/index.html"), &ctx);
    let nav = |url: &str, main_frame, from_host| {
        decide_navigation(
            &NavRequest {
                url,
                main_frame,
                from_host,
                download: false,
            },
            &gate,
            &ctx,
        )
    };
    assert_eq!(nav("https://example.com/", true, false), NavDecision::Allow);
    assert_eq!(nav("about:blank", false, false), NavDecision::Allow);
    assert_eq!(
        nav("blob:https://example.com/1", false, false),
        NavDecision::Allow
    );
    for url in [
        "mailto:a@b.c",
        "tel:123",
        "example-app://open",
        "hermes://settings",
        "javascript:alert(1)",
    ] {
        assert_eq!(
            nav(url, true, false),
            NavDecision::Block(NavBlock::ExternalProtocol),
            "{url}"
        );
    }
    assert_eq!(
        nav("data:text/html,x", true, false),
        NavDecision::Block(NavBlock::TopLevelData)
    );
    assert_eq!(nav("data:text/html,x", false, false), NavDecision::Allow);
    assert_eq!(nav("data:text/html,x", true, true), NavDecision::Allow);
    let u = |rel: &str| file_url(&fx.at(rel));
    let load = |rel: &str, pin: &str| NavDecision::LoadFile {
        path: fx.at(rel),
        read_access: fx.at(pin),
        suffix: String::new(),
    };
    // Raw file: inside the pin goes to the scheme URL (its own pin's token).
    assert_eq!(
        nav(&u("A/index.html"), true, true),
        load("A/index.html", "A")
    );
    assert_eq!(
        nav(&u("A/style.css"), true, false),
        load("A/style.css", "A")
    );
    assert_eq!(
        nav(&u("A/sub/data.json"), true, false),
        load("A/sub/data.json", "A/sub")
    );
    // Raw file: frames, sensitive or missing files, and other folders are refused.
    assert_eq!(
        nav(&u("A/style.css"), false, false),
        NavDecision::Block(NavBlock::FileNotAllowed)
    );
    assert_eq!(
        nav(&u("B/page.html"), false, false),
        NavDecision::Block(NavBlock::FileNotAllowed)
    );
    assert_eq!(
        nav(&u("A/.env"), true, true),
        NavDecision::Block(NavBlock::FileNotAllowed)
    );
    assert_eq!(
        nav(&u("A/missing.html"), true, false),
        NavDecision::Block(NavBlock::FileNotAllowed)
    );
    // Round 3 parity (Desktop `previewFileVerdict` allows every non-sensitive
    // main-frame load, Hermes Desktop (`preview-file-scope.ts:32-34`)): a page link to
    // another folder re-pins there instead of being refused.
    assert_eq!(
        nav(&u("B/page.html"), true, false),
        load("B/page.html", "B")
    );
    // With no file document committed a page-started file: load is refused
    // (review LOW: it used to return LoadFile for /etc/hosts).
    let empty = FileGate::default();
    let req = NavRequest {
        url: "file:///etc/hosts",
        main_frame: true,
        from_host: false,
        download: false,
    };
    assert_eq!(
        decide_navigation(&req, &empty, &ctx),
        NavDecision::Block(NavBlock::FileNotAllowed)
    );
    let dl = NavRequest {
        url: "https://example.com/r.pdf",
        main_frame: true,
        from_host: false,
        download: true,
    };
    assert_eq!(decide_navigation(&dl, &gate, &ctx), NavDecision::Download);
}

/// Review F2: the download flag never skips the scheme or file rules.
#[test]
fn navigation_download_flag_never_bypasses_the_rules() {
    let fx = fixture("navdl");
    let ctx = fx.ctx();
    let gate = opened_at(fx.at("A/index.html"), &ctx);
    let dl = |url: &str| {
        decide_navigation(
            &NavRequest {
                url,
                main_frame: true,
                from_host: false,
                download: true,
            },
            &gate,
            &ctx,
        )
    };
    assert_eq!(
        dl("file:///home/nobody/.ssh/id_rsa"),
        NavDecision::Block(NavBlock::FileNotAllowed)
    );
    assert_eq!(
        dl(&file_url(&fx.at("A/.env"))),
        NavDecision::Block(NavBlock::FileNotAllowed)
    );
    assert_eq!(
        dl(&file_url(&fx.at("B/canary.txt"))),
        NavDecision::Block(NavBlock::FileNotAllowed)
    );
    assert_eq!(
        dl("example-app://open"),
        NavDecision::Block(NavBlock::ExternalProtocol)
    );
    assert_eq!(dl(&file_url(&fx.at("A/style.css"))), NavDecision::Download);
    assert_eq!(
        dl("data:text/plain;base64,SGk="),
        NavDecision::Download,
        "saving a data: URL renders nothing"
    );
    assert_eq!(dl("https://example.com/r.pdf"), NavDecision::Download);
}

/// D1: file path <-> scheme URL, one opaque token per pin, Desktop's file:/// in the chrome.
#[test]
fn preview_scheme_maps_files_to_per_pin_tokens_and_back() {
    let fx = fixture("scheme");
    let ctx = fx.ctx();
    fx.write("A/日本語 page.html");
    let mut gate = FileGate::default();
    let pin_a = file_pin_for(&file_url(&fx.at("A/index.html")), &ctx).unwrap();
    let pin_sub = file_pin_for(&file_url(&fx.at("A/sub/data.json")), &ctx).unwrap();
    let t = gate.token_for(&pin_a);
    assert_eq!(t.len(), 32);
    assert!(
        t.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
        "{t}"
    );
    assert_eq!(gate.token_for(&pin_a), t, "a pin keeps its token");
    let t_sub = gate.token_for(&pin_sub);
    assert_ne!(t_sub, t, "another pin gets another origin");
    // Round 3 parent decision: the origin is stable per install and pin key
    // (so `localStorage` persists like Desktop's `file://` pages), and the
    // per-view random value moved into the path secret.
    let mut other_view = FileGate::default();
    assert_eq!(
        other_view.token_for(&pin_a),
        t,
        "the origin token is derived from the pin key"
    );
    assert_eq!(t, origin_token_for_key(&fx.at("A")));
    let secret = gate.origin(&t).unwrap().secret.clone();
    assert_eq!(secret.len(), 32);
    assert_ne!(
        other_view.origin(&t).unwrap().secret,
        secret,
        "path secrets are per web view, not derived from the path"
    );
    let url = gate
        .preview_url(&fx.at("A/日本語 page.html"), &pin_a)
        .unwrap();
    let a_path = url::Url::from_directory_path(fx.at("A"))
        .unwrap()
        .path()
        .to_string();
    assert_eq!(
        url,
        format!("hermes-preview://{t}/{secret}{a_path}%E6%97%A5%E6%9C%AC%E8%AA%9E%20page.html")
    );
    let back = gate.file_url_for(&url).unwrap();
    let expected = fx.at("A/日本語 page.html");
    #[cfg(windows)]
    let expected = expected
        .to_str()
        .and_then(|s| s.strip_prefix(r"\\?\"))
        .map(PathBuf::from)
        .unwrap_or(expected);
    assert_eq!(requested_local_path(&back, &ctx), Some(expected));
    assert_eq!(back, file_url(&fx.at("A/日本語 page.html")));
    assert_eq!(
        gate.display_url(&format!("{url}?q=1#top")),
        format!("{back}?q=1#top")
    );
    assert_eq!(
        gate.display_url("https://example.com/a"),
        "https://example.com/a"
    );
    let sub = gate.preview_url(&fx.at("A/sub/data.json"), &pin_a).unwrap();
    assert_eq!(
        sub,
        format!("hermes-preview://{t}/{secret}{a_path}sub/data.json")
    );
    assert_eq!(
        gate.preview_url(&fx.at("B/page.html"), &pin_a),
        None,
        "outside the pin has no URL"
    );
    assert_eq!(
        gate.file_url_for("hermes-preview://0123456789abcdef0123456789abcdef/index.html"),
        None,
        "unknown token"
    );
    assert_eq!(
        gate.file_url_for(&format!(
            "hermes-preview://{t}/{secret}{a_path}sub%2Fdata.json"
        )),
        None,
        "encoded slash"
    );
    assert_eq!(
        gate.file_url_for(&format!(
            "hermes-preview://{t}/{secret}{a_path}sub%5cdata.json"
        )),
        None,
        "encoded backslash"
    );
    assert_eq!(
        gate.file_url_for(&format!("hermes-preview://{t}{a_path}index.html")),
        None,
        "no path secret"
    );
    assert_eq!(
        gate.file_url_for(&format!(
            "hermes-preview://{t}/{}{a_path}index.html",
            "0".repeat(32)
        )),
        None,
        "wrong path secret"
    );
    assert_eq!(gate.file_url_for(&format!("file:///{t}/x")), None);
    assert_eq!(preview_token(&url), Some(t.as_str()));
    assert_eq!(preview_token("https://x/"), None);
    // The committed document: its own token only when its pin is the token's pin.
    gate.did_navigate(&url, &ctx);
    assert_eq!(gate.committed_token(), Some(t.as_str()));
    assert_eq!(gate.pin().map(|p| p.root.clone()), Some(fx.at("A")));
    gate.did_navigate(&sub, &ctx);
    assert_eq!(
        gate.committed_token(),
        None,
        "a subfolder document under the folder's token gets no origin"
    );
    gate.did_navigate("https://example.com/", &ctx);
    assert_eq!((gate.pin(), gate.committed_token()), (None, None));
}
