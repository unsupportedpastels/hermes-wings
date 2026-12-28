use super::*;

#[test]
fn containment_normalizes_separators_and_rejects_dot_segments() {
    for (cwd, path) in [
        ("/work/app", "/work/app"),
        ("/work/app/", "/work/app/out/a.html"),
        ("/", "/a.html"),
        ("C:\\Work", "c:/work/A.html"),
        ("\\\\Srv\\Share", "//srv/share/a.html"),
    ] {
        assert!(is_contained_path(cwd, path), "{cwd} {path}");
    }
    for (cwd, path) in [
        ("/work/app", "/work/application/a.html"),
        ("/work/app", "/work/App/a.html"),
        ("/work/app", "/work/app/../secret.html"),
        ("/work/app", "/work/app/./a.html"),
        ("/work/app", "/work/app\\..\\a.html"),
        ("/work/app", "/etc/a.html"),
        ("/", "//srv/share/a.html"),
        ("", "/a.html"),
        ("  ", "/a.html"),
        ("/work/app", ""),
    ] {
        assert!(!is_contained_path(cwd, path), "{cwd} {path}");
    }
}

#[test]
fn preview_paths_resolve_only_html_inside_the_working_directory() {
    let resolve = |cwd, file| resolve_preview_path(Some(cwd), file);
    assert_eq!(
        resolve("/work/app/", "out/a b.html").as_deref(),
        Some("/work/app/out/a b.html")
    );
    assert_eq!(resolve("/", "a.htm").as_deref(), Some("/a.htm"));
    assert_eq!(
        resolve("/work", "/work/a.xhtml").as_deref(),
        Some("/work/a.xhtml")
    );
    assert_eq!(
        resolve("C:\\Work", "a.html").as_deref(),
        Some("C:\\Work\\a.html")
    );
    for file in [
        "../a.html",
        "/etc/a.html",
        "a.txt",
        "file:///work/a.html",
        "https://example.com/a.html",
        "~/a.html",
        "a\n.html",
        "",
    ] {
        assert_eq!(resolve("/work", file), None, "{file}");
    }
    assert_eq!(resolve_preview_path(None, "a.html"), None);
    assert_eq!(resolve_preview_path(Some("relative"), "a.html"), None);
}

#[test]
fn queries_encode_values_and_omit_blank_scope() {
    assert_eq!(
        build_query("/w/a b&c.html", Some(" p1 "), Some("s/1")),
        "path=%2Fw%2Fa%20b%26c.html&full_html=true&profile=p1&session_id=s%2F1"
    );
    assert_eq!(
        build_query("/a.html", Some(" "), Some("x\ny")),
        "path=%2Fa.html&full_html=true"
    );
}

#[test]
fn responses_accept_only_complete_text_documents() {
    let ok = br#"{"binary":false,"text":"<p>hi</p>","truncated":false}"#;
    assert_eq!(parse_response(200, ok).as_deref(), Ok("<p>hi</p>"));
    assert_eq!(parse_response(404, ok), Err(PreviewFetchError::Unavailable));
    let big = format!("{{\"text\":\"{}\"}}", "a".repeat(MAX_PREVIEW_DOC_BYTES + 1));
    for body in [
        &br#"{"binary":true,"text":"x"}"#[..],
        br#"{"truncated":true,"text":"x"}"#,
        br#"{"text":"  "}"#,
        br#"{"detail":"no"}"#,
        b"not json",
        b"",
        big.as_bytes(),
    ] {
        assert_eq!(
            parse_response(200, body),
            Err(PreviewFetchError::InvalidDocument)
        );
    }
}

fn key(path: usize, generation: u64) -> PreviewDocKey {
    PreviewDocKey {
        generation,
        profile: "p".into(),
        session_id: "s".into(),
        path: format!("/{path}.html"),
    }
}

#[test]
fn cache_is_scoped_and_bounded_by_entries_and_bytes() {
    let mut cache = PreviewDocCache::default();
    for i in 0..MAX_PREVIEW_DOCS + 2 {
        cache.insert(key(i, 1), Arc::from("doc"));
    }
    assert_eq!(cache.entries.len(), MAX_PREVIEW_DOCS);
    assert!(cache.get(&key(1, 1)).is_none() && cache.get(&key(2, 1)).is_some());
    assert!(cache.get(&key(2, 2)).is_none());
    cache.insert(key(2, 1), Arc::from("newer"));
    assert_eq!(cache.get(&key(2, 1)).as_deref(), Some("newer"));
    assert_eq!(cache.total_bytes, 3 * (MAX_PREVIEW_DOCS - 1) + 5);

    let full: Arc<str> = Arc::from("a".repeat(MAX_PREVIEW_DOC_BYTES));
    for i in 20..23 {
        cache.insert(key(i, 1), Arc::clone(&full));
    }
    assert_eq!(cache.entries.len(), 2);
    assert_eq!(cache.total_bytes, MAX_PREVIEW_TOTAL_BYTES);
    let too_big: Arc<str> = Arc::from("a".repeat(MAX_PREVIEW_DOC_BYTES + 1));
    cache.insert(key(22, 1), too_big);
    assert!(cache.get(&key(22, 1)).is_none());
    cache.clear();
    assert_eq!((cache.entries.len(), cache.total_bytes), (0, 0));
}
