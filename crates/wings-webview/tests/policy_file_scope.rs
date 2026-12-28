//! File-scope pinning, symlinks, shared folders, and Windows path rules.

use std::fs;
use std::path::Path;
use std::path::PathBuf;
use wings_webview::policy::*;

fn file_url(p: &Path) -> String {
    url::Url::from_file_path(p).unwrap().to_string()
}

// ---------------------------------------------------------------------------
// desktop main-process preview-file-scope.test.ts
// ---------------------------------------------------------------------------

struct Fx {
    root: PathBuf,
    linked: bool,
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
        linked: cfg!(unix),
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

fn load_url(gate: Option<&FileGate>, url: &str, resource: &str, ctx: &FileScopeContext) -> bool {
    file_load_allowed(url, resource == "mainFrame", gate, ctx)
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

/// preview file:// gate › lets a page load files from its own folder and subfolders only
#[test]
fn file_gate_lets_a_page_load_its_own_folder_and_subfolders_only() {
    let fx = fixture("own");
    let ctx = fx.ctx();
    let g = opened_at(fx.at("A/index.html"), &ctx);
    assert!(load(Some(&g), fx.at("A/style.css"), "stylesheet", &ctx));
    assert!(load(Some(&g), fx.at("A/sub/data.json"), "xhr", &ctx));
    assert!(!load_url(
        Some(&g),
        &format!("{}/../B/canary.txt", file_url(&fx.at("A"))),
        "xhr",
        &ctx
    ));
    assert!(!load(Some(&g), fx.at("B/canary.txt"), "script", &ctx));
    assert!(!load(Some(&g), fx.at("B/page.html"), "subFrame", &ctx));
    assert!(!load_url(
        Some(&g),
        &format!("{}/", file_url(&fx.at("B"))),
        "xhr",
        &ctx
    ));
}

/// preview file:// gate › judges a symlink by where it points
#[test]
fn file_gate_judges_a_symlink_by_where_it_points() {
    let fx = fixture("symlink");
    if !fx.linked {
        return;
    }
    let ctx = fx.ctx();
    let g = opened_at(fx.at("A/index.html"), &ctx);
    assert!(!load(Some(&g), fx.at("A/link.txt"), "xhr", &ctx));
    assert!(!load(Some(&g), fx.at("A/settings.txt"), "xhr", &ctx));
}

/// preview file:// gate › refuses a credential name linked to an innocuous one (xhr, mainFrame)
#[test]
fn file_gate_refuses_a_credential_name_linked_to_an_innocuous_one() {
    let fx = fixture("credlink");
    if !fx.linked {
        return;
    }
    let ctx = fx.ctx();
    for resource in ["xhr", "mainFrame"] {
        let g = opened_at(fx.at("C/index.html"), &ctx);
        assert!(
            load(Some(&g), fx.at("C/config/local-secrets"), resource, &ctx),
            "{resource}"
        );
        assert!(
            !load(Some(&g), fx.at("C/.env"), resource, &ctx),
            "{resource}"
        );
    }
}

/// preview file:// gate › refuses a folder alias named like a credential folder
#[test]
fn file_gate_refuses_a_folder_alias_named_like_a_credential_folder() {
    let fx = fixture("ssh-alias");
    if !fx.linked {
        return;
    }
    let ctx = fx.ctx();
    let g = opened_at(fx.at("A/index.html"), &ctx);
    assert!(load(Some(&g), fx.at("A/sub/data.json"), "xhr", &ctx));
    assert!(!load(Some(&g), fx.at("A/.ssh/data.json"), "xhr", &ctx));
    assert!(!load(
        Some(&g),
        fx.at("A/.ssh/data.json"),
        "mainFrame",
        &ctx
    ));
}

/// preview file:// gate › decodes a URL-encoded request name once before judging it
#[test]
fn file_gate_decodes_a_url_encoded_request_name_once() {
    let fx = fixture("decode");
    fx.write("A/100%.txt");
    fx.write("A/two words.txt");
    let ctx = fx.ctx();
    let g = opened_at(fx.at("A/index.html"), &ctx);
    let folder = file_url(&fx.at("A"));
    assert!(load_url(
        Some(&g),
        &format!("{folder}/100%25.txt"),
        "xhr",
        &ctx
    ));
    assert!(load_url(
        Some(&g),
        &format!("{folder}/two%20words.txt"),
        "xhr",
        &ctx
    ));
    assert!(!load_url(
        Some(&g),
        &format!("{folder}/sub%2Fdata.json"),
        "xhr",
        &ctx
    ));
    assert!(!load_url(
        Some(&g),
        &format!("{folder}/sub%2fdata.json"),
        "mainFrame",
        &ctx
    ));
    for name in ["%2eenv", "%2e%65nv", "%2E%45NV"] {
        assert!(
            !load_url(Some(&g), &format!("{folder}/{name}"), "xhr", &ctx),
            "{name}"
        );
        assert!(
            !load_url(Some(&g), &format!("{folder}/{name}"), "mainFrame", &ctx),
            "{name}"
        );
    }
}

/// preview file:// gate › refuses sensitive names and missing files inside the folder
#[test]
fn file_gate_refuses_sensitive_names_and_missing_files_inside_the_folder() {
    let fx = fixture("sensitive");
    let ctx = fx.ctx();
    let g = opened_at(fx.at("A/index.html"), &ctx);
    assert!(!load(Some(&g), fx.at("A/.env"), "xhr", &ctx));
    assert!(!load(Some(&g), fx.at("A/missing.txt"), "image", &ctx));
}

/// preview file:// gate › opens any non-sensitive file as the top-level page, but never a sensitive one
#[test]
fn file_gate_opens_any_non_sensitive_top_level_file_but_never_a_sensitive_one() {
    let fx = fixture("top");
    let ctx = fx.ctx();
    let g = opened_at(fx.at("A/index.html"), &ctx);
    assert!(load(Some(&g), fx.at("B/page.html"), "mainFrame", &ctx));
    assert!(!load(Some(&g), fx.at("A/.env"), "mainFrame", &ctx));
}

/// preview file:// gate › moves the folder with a real navigation but not with history.pushState
/// (WebKit reports no `didCommitNavigation` for pushState, so the gate never sees it.)
#[test]
fn file_gate_moves_the_folder_with_a_real_navigation_only() {
    let fx = fixture("move");
    let ctx = fx.ctx();
    let mut g = opened_at(fx.at("A/index.html"), &ctx);
    // history.pushState to B/fake.html: no commit, the gate is unchanged.
    assert!(!load(Some(&g), fx.at("B/canary.txt"), "xhr", &ctx));
    assert!(load(Some(&g), fx.at("A/style.css"), "xhr", &ctx));

    g.did_navigate(&file_url(&fx.at("B/page.html")), &ctx);
    assert!(load(Some(&g), fx.at("B/canary.txt"), "xhr", &ctx));
    assert!(!load(Some(&g), fx.at("A/style.css"), "xhr", &ctx));

    g.did_navigate("https://example.test/", &ctx);
    assert!(!load(Some(&g), fx.at("B/canary.txt"), "xhr", &ctx));
}

/// preview file:// gate › keeps a separate folder per tab on one session
#[test]
fn file_gate_keeps_a_separate_folder_per_tab() {
    let fx = fixture("tabs");
    let ctx = fx.ctx();
    let tab_a = opened_at(fx.at("A/index.html"), &ctx);
    let mut tab_b = FileGate::default();
    assert!(load(Some(&tab_b), fx.at("B/page.html"), "mainFrame", &ctx));
    tab_b.did_navigate(&file_url(&fx.at("B/page.html")), &ctx);
    assert!(load(Some(&tab_b), fx.at("B/canary.txt"), "xhr", &ctx));
    assert!(!load(Some(&tab_b), fx.at("A/style.css"), "xhr", &ctx));
    assert!(load(Some(&tab_a), fx.at("A/style.css"), "xhr", &ctx));
    assert!(!load(Some(&tab_a), fx.at("B/canary.txt"), "xhr", &ctx));
}

/// preview file:// gate › refuses loads with no committed document or no tab
#[test]
fn file_gate_refuses_loads_with_no_committed_document_or_no_tab() {
    let fx = fixture("nodoc");
    let ctx = fx.ctx();
    let fresh = FileGate::default();
    assert!(!load(Some(&fresh), fx.at("A/style.css"), "xhr", &ctx));
    assert!(!load(None, fx.at("A/style.css"), "script", &ctx));
}

/// preview file:// gate › refuses a top-level load no tab owns, but not a tab opening its first page
#[test]
fn file_gate_refuses_an_unowned_top_level_load_but_not_a_first_page() {
    let fx = fixture("unowned");
    let ctx = fx.ctx();
    assert!(!load(None, fx.at("A/index.html"), "mainFrame", &ctx));
    assert!(load(
        Some(&FileGate::default()),
        fx.at("A/index.html"),
        "mainFrame",
        &ctx
    ));
}

// "tells every local document it may not start workers, whose loads skip this gate":
// Hermes Desktop needed `worker-src 'none'` because worker loads bypass onBeforeRequest.
// WebKit confines every read of the WebContent process (workers included) to the
// `allowingReadAccessToURL:` grant; the Mac harness checks a worker's read outside
// the folder is blocked (`examples/browser_backend_check.rs`, "worker").

/// preview file:// gate › keeps folder names exactly as they are on disk
#[cfg(unix)]
#[test]
fn file_gate_keeps_folder_names_exactly_as_they_are_on_disk() {
    let fx = fixture("trailing");
    for rel in ["site /index.html", "site /leaf.txt", "site/leaf.txt"] {
        fx.write(rel);
    }
    let ctx = fx.ctx();
    let g = opened_at(fx.at("site /index.html"), &ctx);
    assert!(load(Some(&g), fx.at("site /leaf.txt"), "xhr", &ctx));
    assert!(!load(Some(&g), fx.at("site/leaf.txt"), "xhr", &ctx));
}

/// preview file:// gate › forgets a tab when it is destroyed
#[test]
fn file_gate_forgets_a_tab_when_it_is_destroyed() {
    let fx = fixture("destroyed");
    let ctx = fx.ctx();
    let mut tab = Some(opened_at(fx.at("A/index.html"), &ctx));
    assert!(load(tab.as_ref(), fx.at("A/style.css"), "xhr", &ctx));
    tab.take(); // the web view and its gate are dropped together
    assert!(!load(tab.as_ref(), fx.at("A/style.css"), "xhr", &ctx));
}

fn shared_fixture(name: &str) -> (Fx, PathBuf, PathBuf) {
    let fx = fixture(name);
    let home = fx.at("home");
    let hermes = fx.at("home/.hermes");
    for rel in [
        "home/report.html",
        "home/notes.txt",
        "home/docs/a.txt",
        "home/.hermes/cache/documents/mail.html",
        "home/.hermes/cache/documents/other-chat.pdf",
        "home/.hermes/profiles/work/cache/documents/mail.html",
        "home/.hermes/profiles/work/cache/documents/other.txt",
        "home/.hermes/cache/scratch/page.html",
        "home/.hermes/cache/scratch/other.txt",
        "home/.hermes/attachments/uploaded.html",
        "home/.hermes/attachments/other-chat.pdf",
        "home/.hermes/profiles/work/attachments/uploaded.html",
        "home/.hermes/profiles/work/attachments/other-chat.txt",
        "home/.hermes/uploads/web-page.html",
        "home/.hermes/uploads/web-other.txt",
        "home/.hermes/cache/images/page.html",
        "home/.hermes/cache/images/other.png",
        "elsewhere/work/attachments/uploaded.html",
        "elsewhere/work/attachments/other-chat.txt",
    ] {
        fx.write(rel);
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(
        fx.at("elsewhere/work"),
        fx.at("home/.hermes/profiles/linked"),
    )
    .unwrap();
    (fx, home, hermes)
}

/// pages opened from a shared folder load only themselves › home folder / attachment cache /
/// profile attachment cache / scratch folder / chat attachments / profile chat attachments /
/// browser uploads / gateway image cache
#[test]
fn shared_folders_load_only_themselves() {
    let (fx, home, hermes) = shared_fixture("shared-table");
    let rows = [
        ("home folder", "home", "report.html", "notes.txt"),
        (
            "attachment cache",
            "home/.hermes/cache/documents",
            "mail.html",
            "other-chat.pdf",
        ),
        (
            "profile attachment cache",
            "home/.hermes/profiles/work/cache/documents",
            "mail.html",
            "other.txt",
        ),
        (
            "scratch folder",
            "home/.hermes/cache/scratch",
            "page.html",
            "other.txt",
        ),
        (
            "chat attachments",
            "home/.hermes/attachments",
            "uploaded.html",
            "other-chat.pdf",
        ),
        (
            "profile chat attachments",
            "home/.hermes/profiles/work/attachments",
            "uploaded.html",
            "other-chat.txt",
        ),
        (
            "browser uploads",
            "home/.hermes/uploads",
            "web-page.html",
            "web-other.txt",
        ),
        (
            "gateway image cache",
            "home/.hermes/cache/images",
            "page.html",
            "other.png",
        ),
    ];
    for (label, dir, page, neighbour) in rows {
        let mut ctx = fx.ctx();
        ctx.home_dir = Some(home.clone());
        ctx.set_sensitive_hermes_home(&hermes);
        let g = opened_at(fx.at(dir).join(page), &ctx);
        assert!(
            load(Some(&g), fx.at(dir).join(page), "subFrame", &ctx),
            "{label}: itself"
        );
        assert!(
            !load(Some(&g), fx.at(dir).join(neighbour), "xhr", &ctx),
            "{label}: neighbour"
        );
    }
}

/// pages opened from a shared folder load only themselves › a registered Hermes home whose name ends in a space
#[cfg(unix)]
#[test]
fn shared_folder_hermes_home_whose_name_ends_in_a_space() {
    let fx = fixture("spaced");
    for rel in [
        "spaced/hermes /attachments/uploaded.html",
        "spaced/hermes /attachments/other-chat.txt",
    ] {
        fx.write(rel);
    }
    let mut ctx = fx.ctx();
    ctx.set_sensitive_hermes_home(&fx.at("spaced/hermes "));
    let g = opened_at(fx.at("spaced/hermes /attachments/uploaded.html"), &ctx);
    assert!(load(
        Some(&g),
        fx.at("spaced/hermes /attachments/uploaded.html"),
        "subFrame",
        &ctx
    ));
    assert!(!load(
        Some(&g),
        fx.at("spaced/hermes /attachments/other-chat.txt"),
        "xhr",
        &ctx
    ));
}

/// pages opened from a shared folder load only themselves › an empty HOME names no shared folder, so a page in the working directory keeps its siblings
#[test]
fn shared_folder_empty_home_names_no_shared_folder() {
    let fx = fixture("emptyhome");
    fx.write("cwd-project/index.html");
    fx.write("cwd-project/style.css");
    let mut ctx = fx.ctx();
    ctx.home_dir = Some(PathBuf::new());
    ctx.cwd = fx.at("cwd-project");
    let g = opened_at(fx.at("cwd-project/index.html"), &ctx);
    assert!(load(
        Some(&g),
        fx.at("cwd-project/style.css"),
        "stylesheet",
        &ctx
    ));
}

/// pages opened from a shared folder load only themselves › a temp folder given as a relative path is still shared
#[cfg(unix)]
#[test]
fn shared_folder_relative_temp_folder_is_still_shared() {
    let fx = fixture("reltmp");
    fx.write("cwd-root/rel-tmp/page.html");
    fx.write("cwd-root/rel-tmp/other.txt");
    let mut ctx = fx.ctx();
    ctx.cwd = fx.at("cwd-root");
    ctx.temp_dirs = vec![PathBuf::from("rel-tmp")];
    let g = opened_at(fx.at("cwd-root/rel-tmp/page.html"), &ctx);
    assert!(!load(
        Some(&g),
        fx.at("cwd-root/rel-tmp/other.txt"),
        "xhr",
        &ctx
    ));
}

/// pages opened from a shared folder load only themselves › a profile linked in after the gate was installed
#[cfg(unix)]
#[test]
fn shared_folder_profile_linked_in_after_the_gate_was_installed() {
    let (fx, _home, hermes) = shared_fixture("later");
    fx.write("later/attachments/uploaded.html");
    fx.write("later/attachments/other-chat.txt");
    let mut ctx = fx.ctx();
    ctx.set_sensitive_hermes_home(&hermes);
    let outside = fx.at("later/attachments/uploaded.html");
    let before = opened_at(&outside, &ctx);
    assert!(load(
        Some(&before),
        fx.at("later/attachments/other-chat.txt"),
        "xhr",
        &ctx
    ));

    std::os::unix::fs::symlink(fx.at("later"), fx.at("home/.hermes/profiles/later")).unwrap();
    let page = fx.at("home/.hermes/profiles/later/attachments/uploaded.html");
    let g = opened_at(&page, &ctx);
    assert!(!load(
        Some(&g),
        fx.at("later/attachments/other-chat.txt"),
        "xhr",
        &ctx
    ));
}

/// pages opened from a shared folder load only themselves › a profile home linked from outside the Hermes home
#[cfg(unix)]
#[test]
fn shared_folder_profile_home_linked_from_outside() {
    let (fx, _home, hermes) = shared_fixture("linked");
    let mut ctx = fx.ctx();
    ctx.set_sensitive_hermes_home(&hermes);
    let g = opened_at(
        fx.at("home/.hermes/profiles/linked/attachments/uploaded.html"),
        &ctx,
    );
    assert!(!load(
        Some(&g),
        fx.at("elsewhere/work/attachments/other-chat.txt"),
        "xhr",
        &ctx
    ));
}

/// pages opened from a shared folder load only themselves › home subfolders and the temp folder
#[test]
fn shared_folder_home_subfolders_and_the_temp_folder() {
    let (fx, home, _hermes) = shared_fixture("hometmp");
    let mut ctx = fx.ctx();
    ctx.home_dir = Some(home.clone());
    let from_home = opened_at(fx.at("home/report.html"), &ctx);
    assert!(!load(
        Some(&from_home),
        fx.at("home/docs/a.txt"),
        "xhr",
        &ctx
    ));

    struct TempFile(PathBuf);
    impl Drop for TempFile {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }
    let tmp_page =
        std::env::temp_dir().join(format!("preview-file-scope-{}.html", std::process::id()));
    let _tmp_guard = TempFile(tmp_page.clone());
    fs::write(&tmp_page, "x").unwrap();
    let tmp_page = fs::canonicalize(&tmp_page).unwrap();
    let from_tmp = opened_at(&tmp_page, &ctx);
    assert!(!load(Some(&from_tmp), fx.at("A/style.css"), "xhr", &ctx));
    assert!(load(Some(&from_tmp), &tmp_page, "subFrame", &ctx));
}

/// pages opened from a shared folder load only themselves › a listing of the filesystem root
#[cfg(unix)]
#[test]
fn shared_folder_a_listing_of_the_filesystem_root() {
    let fx = fixture("fsroot");
    let ctx = fx.ctx();
    let g = opened_at("/", &ctx);
    assert!(!load(Some(&g), fx.at("A/style.css"), "xhr", &ctx));
}

fn pin(root: &str, file_only: bool, file: Option<&str>) -> FilePin {
    let file = file
        .map(str::to_string)
        .unwrap_or_else(|| format!("{root}/index.html"));
    FilePin {
        file: Some(PathBuf::from(file)),
        file_only,
        root: PathBuf::from(root),
    }
}

/// previewFileVerdict compares resolved paths exactly (8 rows)
#[test]
fn file_verdict_compares_resolved_paths_exactly() {
    let ctx = FileScopeContext::default();
    let rows = [
        ("/f/site /leaf.txt", pin("/f/site ", false, None), true),
        ("/f/site/leaf.txt", pin("/f/site ", false, None), false),
        ("/f/Site/leaf.txt", pin("/f/site", false, None), false),
        ("/f/site-other/leaf.txt", pin("/f/site", false, None), false),
        ("/f/other/leaf.txt", pin("/f/site", false, None), false),
        (
            "/f/shared/page.html",
            pin("/f/shared", true, Some("/f/shared/page.html")),
            true,
        ),
        (
            "/f/shared/page.html ",
            pin("/f/shared", true, Some("/f/shared/page.html")),
            false,
        ),
        (
            "/f/shared/Page.html",
            pin("/f/shared", true, Some("/f/shared/page.html")),
            false,
        ),
    ];
    for (target, scope, allowed) in rows {
        assert_eq!(
            file_verdict(Some(target), false, Some(&scope), PathStyle::Posix, &ctx),
            allowed,
            "{target}"
        );
    }
}

fn win_pin(root: &str, file_only: bool) -> FilePin {
    FilePin {
        file: Some(PathBuf::from(format!("{root}\\index.html"))),
        file_only,
        root: PathBuf::from(root),
    }
}

/// previewFileVerdict on Windows paths (11 rows)
#[test]
fn file_verdict_on_windows_paths() {
    let ctx = FileScopeContext::default();
    let rows = [
        (
            "C:\\Users\\Ana\\Site\\css\\app.css",
            win_pin("C:\\Users\\Ana\\Site", false),
            true,
        ),
        (
            "C:\\Fixture\\Site\\leaf.txt",
            win_pin("C:\\Fixture\\site", false),
            false,
        ),
        (
            "C:\\Users\\Ana\\Other\\x.txt",
            win_pin("C:\\Users\\Ana\\Site", false),
            false,
        ),
        (
            "D:\\Users\\Ana\\Site\\x.txt",
            win_pin("C:\\Users\\Ana\\Site", false),
            false,
        ),
        (
            "\\\\server\\share\\site\\app.js",
            win_pin("\\\\server\\share\\site", false),
            true,
        ),
        (
            "\\\\server\\share\\other\\app.js",
            win_pin("\\\\server\\share\\site", false),
            false,
        ),
        (
            "\\\\wsl.localhost\\Ubuntu\\home\\u\\site\\a.css",
            win_pin("\\\\wsl.localhost\\Ubuntu\\home\\u\\site", false),
            true,
        ),
        (
            "C:\\Users\\Ana\\Site\\.env",
            win_pin("C:\\Users\\Ana\\Site", false),
            false,
        ),
        (
            "C:\\Users\\Ana\\notes.txt",
            win_pin("C:\\Users\\Ana", true),
            false,
        ),
        (
            "C:\\Users\\Ana\\index.html",
            win_pin("C:\\Users\\Ana", true),
            true,
        ),
        ("C:\\Site\\a.css", win_pin("C:\\", false), true),
    ];
    for (target, scope, allowed) in rows {
        assert_eq!(
            file_verdict(Some(target), false, Some(&scope), PathStyle::Windows, &ctx),
            allowed,
            "{target}"
        );
    }
}

/// installPreviewFileScope wiring › gates file:// once per preview session, and never a non-preview partition
/// (Wings makes only preview-family partitions, and every web view owns a
/// gate; the RecordingWebView side is `browser::tests::every_profile_web_view_is_gated`.)
#[test]
fn every_wings_partition_is_a_gated_preview_partition() {
    for profile in [None, Some("work"), Some("a:b c")] {
        assert!(
            is_preview_partition(Some(&partition_for_profile(profile))),
            "{profile:?}"
        );
    }
    assert!(!is_preview_partition(Some("persist:other")));
}

fn ctx_at(cwd: &str) -> FileScopeContext {
    FileScopeContext {
        cwd: PathBuf::from(cwd),
        ..Default::default()
    }
}

#[test]
fn sensitive_blocks_bare_dirs_trailing_markers_and_unnormalized_home() {
    let mut ctx = ctx_at("/srv/work");
    ctx.set_sensitive_hermes_home(Path::new("/srv/absent/../hh/."));
    let blocked = concat!(
        r"/u/.ssh /u/.ssh/ /u/.ssh/. /u/.gnupg /u/.gnupg/ ",
        r"C:\Users\me\.ssh C:\Users\me\.gnupg\ ",
        r"/u/.aws/credentials/ /u/.aws/credentials/. .aws/credentials ",
        r"/u/.env/. /srv/hh/auth.json /srv/hh/auth.json/ /srv/hh/auth.json/.",
    );
    for path in blocked.split_whitespace() {
        assert!(sensitive_file_block_reason(path, &ctx).is_some(), "{path}");
    }
    assert!(sensitive_file_block_reason("/u/.ssh-backup/a.txt", &ctx).is_none());
    assert!(sensitive_file_block_reason("/u/.gnupg2/a.txt", &ctx).is_none());
    let mut empty = FileScopeContext::default();
    empty.hermes_homes.push(PathBuf::new());
    assert!(sensitive_file_block_reason("/auth.json", &empty).is_none());
}

#[test]
fn requested_local_path_rejects_file_url_controls_userinfo_and_port() {
    let ctx = ctx_at("/srv/work");
    let bad = concat!(
        "file:///tmp/in\tdex.html|file:///tmp/a\r\nb|",
        "file://user:pass@localhost/tmp/a|file://@localhost/tmp/a|",
        "file://localhost:80/tmp/a|file://localhost:/tmp/a|file:///tmp/a%00b",
    );
    for case in bad.split('|') {
        assert_eq!(requested_local_path(case, &ctx), None, "{case:?}");
    }
}

#[test]
fn file_verdict_rejects_empty_pin_root_and_nul() {
    let ctx = FileScopeContext::default();
    let empty = FilePin {
        file: None,
        file_only: false,
        root: PathBuf::new(),
    };
    let fv = |t, m, p| file_verdict(Some(t), m, p, PathStyle::Posix, &ctx);
    assert!(!fv("/etc/passwd", false, Some(&empty)));
    assert!(!fv("/tmp/a/x\0.txt", true, None));
}

#[cfg(windows)]
#[test]
fn verbatim_cwd_normalizes_relative_inputs_and_rejects_unsafe() {
    let mut ctx = ctx_at(r"\\?\C:\work");
    let req = |v| requested_local_path(v, &ctx);
    assert_eq!(req("a/./b/../c"), Some(PathBuf::from(r"\\?\C:\work\a\c")));
    assert_eq!(req("../../../x"), Some(PathBuf::from(r"\\?\C:\x")));
    for bad in [r"\\?\UNC\s\sh\a", r"\\.\COM1", r"\\?\C:\a\..\b"] {
        assert_eq!(req(bad), None, "{bad:?}");
    }
    ctx.set_sensitive_hermes_home(Path::new("a/../../hh/."));
    assert_eq!(ctx.hermes_homes[0], Path::new(r"\\?\C:\hh"));
}
