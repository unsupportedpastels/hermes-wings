//! Unit tests for `parse_cache`, `syntax` token caching/keyword tables.

use std::sync::Arc;

use wings_tokens::code_colors;
use wings_ui::Theme;

use super::{
    KEYWORD_TABLES, MAX_MARKDOWN_BYTES, MAX_MARKDOWN_ENTRIES, MAX_MARKDOWN_ENTRY_BYTES,
    MAX_SYNTAX_BYTES, MAX_SYNTAX_ENTRIES, MAX_SYNTAX_ENTRY_BYTES, clear_caches,
    markdown_cache_contains, markdown_cache_stats, parse_markdown_cached,
    parse_markdown_for_message, syntax_cache_contains, syntax_cache_stats, with_syntax_cache,
};
use crate::markdown::parse_markdown;
use crate::syntax::{Lang, highlight_code, highlight_lines, style_for, tokenize_code};

#[test]
fn markdown_cache_hit_returns_identical_arc_and_checks_exact_equality() {
    clear_caches();
    let src = "# Heading\n\nHello **world** with `code`.\n";
    let first = parse_markdown_cached(src);
    let second = parse_markdown_cached(src);
    assert!(Arc::ptr_eq(&first, &second));
    assert_eq!(first.as_ref(), parse_markdown(src).as_slice());
    assert_eq!(markdown_cache_stats().0, 1);

    let same_len_a = "alpha message 01";
    let same_len_b = "alpha message 02";
    assert_eq!(same_len_a.len(), same_len_b.len());
    let a = parse_markdown_cached(same_len_a);
    let b = parse_markdown_cached(same_len_b);
    assert!(!Arc::ptr_eq(&a, &b));
    assert_ne!(a.as_ref(), b.as_ref());

    let e1 = parse_markdown_cached("");
    let e2 = parse_markdown_cached("");
    assert!(e1.is_empty() && Arc::ptr_eq(&e1, &e2));
    assert_eq!(markdown_cache_stats().0, 3);
    clear_caches();
}

#[test]
fn markdown_cache_enforces_entry_cap_byte_cap_and_oversize_bypass() {
    clear_caches();
    let mut keys = Vec::with_capacity(MAX_MARKDOWN_ENTRIES + 1);
    let mut first_arc = None;
    let mut second_arc = None;
    for i in 0..=MAX_MARKDOWN_ENTRIES {
        let key = format!("entry-{i:04}");
        let parsed = parse_markdown_cached(&key);
        if i == 0 {
            first_arc = Some(parsed);
        } else if i == 1 {
            second_arc = Some(parsed);
        }
        keys.push(key);
    }
    assert_eq!(markdown_cache_stats().0, MAX_MARKDOWN_ENTRIES);
    assert!(!markdown_cache_contains(&keys[0]));
    assert!(markdown_cache_contains(&keys[1]));
    assert!(Arc::ptr_eq(
        second_arc.as_ref().expect("second"),
        &parse_markdown_cached(&keys[1])
    ));
    let reparsed_first = parse_markdown_cached(&keys[0]);
    assert!(!Arc::ptr_eq(
        first_arc.as_ref().expect("first"),
        &reparsed_first
    ));

    // Byte-cap eviction: each ~200 KiB plain paragraph stays well below the 256 KiB source cap
    // and 1 MiB retained cap, so 16 distinct entries exceed the 4 MiB byte cap before hitting 256.
    clear_caches();
    let chunk = "x".repeat(200 * 1024);
    let mut big_keys = Vec::new();
    let mut last_arc = None;
    for i in 0..16usize {
        let key = format!("{i:02}:{chunk}");
        last_arc = Some(parse_markdown_cached(&key));
        let (len, bytes) = markdown_cache_stats();
        assert!(len <= MAX_MARKDOWN_ENTRIES);
        assert!(bytes <= MAX_MARKDOWN_BYTES);
        big_keys.push(key);
    }
    let (len, bytes) = markdown_cache_stats();
    assert!(
        (4..16).contains(&len),
        "expected byte-cap eviction, got len={len}"
    );
    assert!(bytes <= MAX_MARKDOWN_BYTES);
    assert!(!markdown_cache_contains(&big_keys[0]));
    assert!(Arc::ptr_eq(
        last_arc.as_ref().expect("last"),
        &parse_markdown_cached(big_keys.last().expect("last key"))
    ));

    // Oversize source (> 256 KiB) is kept beside the cache without evicting settled entries.
    clear_caches();
    let sentinel = "settled sentinel";
    let sentinel_arc = parse_markdown_cached(sentinel);
    let before = markdown_cache_stats();
    let huge = "a".repeat(MAX_MARKDOWN_ENTRY_BYTES + 1);
    let h1 = parse_markdown_cached(&huge);
    let h2 = parse_markdown_cached(&huge);
    assert!(!h1.is_empty());
    assert!(Arc::ptr_eq(&h1, &h2));
    assert_eq!(markdown_cache_stats(), before);
    assert!(Arc::ptr_eq(&sentinel_arc, &parse_markdown_cached(sentinel)));

    // Pathological retained AST expansion (> 1 MiB from <= 256 KiB source) is too.
    let dense = "a\n\n".repeat(40_000);
    assert!(dense.len() <= MAX_MARKDOWN_ENTRY_BYTES);
    let d1 = parse_markdown_cached(&dense);
    let d2 = parse_markdown_cached(&dense);
    assert_eq!(d1.len(), 40_000);
    assert!(Arc::ptr_eq(&d1, &d2));
    assert_eq!(markdown_cache_stats(), before);
    assert!(Arc::ptr_eq(&sentinel_arc, &parse_markdown_cached(sentinel)));
    clear_caches();
}

#[test]
fn streaming_bypass_does_not_evict_settled_markdown_or_syntax_entries() {
    clear_caches();
    let mut settled_first = None;
    for i in 0..MAX_MARKDOWN_ENTRIES {
        let key = format!("settled-{i:04}");
        let parsed = parse_markdown_for_message(&key, false);
        if i == 0 {
            settled_first = Some(parsed);
        }
    }
    let before_md = markdown_cache_stats();
    assert_eq!(before_md.0, MAX_MARKDOWN_ENTRIES);

    for i in 0..(MAX_MARKDOWN_ENTRIES + 64) {
        let delta = format!("streaming delta {i}");
        let parsed = parse_markdown_for_message(&delta, true);
        assert_eq!(parsed.as_ref(), parse_markdown(&delta).as_slice());
        assert!(!markdown_cache_contains(&delta));
    }
    let s1 = parse_markdown_for_message("live-stream", true);
    let s2 = parse_markdown_for_message("live-stream", true);
    assert!(!Arc::ptr_eq(&s1, &s2));
    assert_eq!(markdown_cache_stats(), before_md);
    assert!(Arc::ptr_eq(
        settled_first.as_ref().expect("settled 0"),
        &parse_markdown_for_message("settled-0000", false)
    ));

    // Streaming bypass also protects the syntax-token cache and restores on panic unwind.
    let mut first_tok = None;
    for i in 0..MAX_SYNTAX_ENTRIES {
        let code = format!("let v{i} = {i};");
        let tok = tokenize_code(&code, "rust");
        if i == 0 {
            first_tok = Some(tok);
        }
    }
    let before_syn = syntax_cache_stats();
    assert_eq!(before_syn.0, MAX_SYNTAX_ENTRIES);
    with_syntax_cache(false, || {
        for i in 0..(MAX_SYNTAX_ENTRIES + 16) {
            let code = format!("let stream_{i} = {i};");
            let t = tokenize_code(&code, "rust");
            assert!(!t.is_empty());
            assert!(!syntax_cache_contains(Lang::Rust, &code));
        }
    });
    assert_eq!(syntax_cache_stats(), before_syn);
    assert!(Arc::ptr_eq(
        first_tok.as_ref().expect("tok 0"),
        &tokenize_code("let v0 = 0;", "rust")
    ));

    clear_caches();
    let panicked = std::panic::catch_unwind(|| {
        with_syntax_cache(false, || panic!("unwind check"));
    });
    assert!(panicked.is_err());
    let after = tokenize_code("let restored = 1;", "rust");
    assert!(Arc::ptr_eq(
        &after,
        &tokenize_code("let restored = 1;", "rust")
    ));
    assert_eq!(syntax_cache_stats().0, 1);
    clear_caches();
}

#[test]
fn syntax_cache_is_theme_independent_and_bounded() {
    clear_caches();
    let code = "// note\npub fn run(n: usize) -> String { \"ok\".into() }";
    let tok_rust = tokenize_code(code, "rust");
    let tok_rs = tokenize_code(code, "rs");
    let tok_mod = tokenize_code(code, "RS,no_run");
    assert!(Arc::ptr_eq(&tok_rust, &tok_rs));
    assert!(Arc::ptr_eq(&tok_rust, &tok_mod));
    assert_eq!(syntax_cache_stats().0, 1);

    let themes = [
        ("dark", Theme::dark()),
        ("light", Theme::light()),
        ("noir_dark", Theme::noir_dark()),
        ("mono_dark", Theme::mono_dark()),
        ("mono_light", Theme::mono_light()),
    ];
    let rendered: Vec<_> = themes
        .iter()
        .map(|(name, theme)| {
            let spans = highlight_code(code, "rust", theme);
            let expected: Vec<_> = tok_rust
                .iter()
                .map(|(r, k)| (r.clone(), style_for(*k, theme)))
                .collect();
            assert_eq!(spans, expected, "stale theme style for {name}");
            assert_eq!(highlight_lines(code, Some("rust"), theme).len(), 2);
            spans
        })
        .collect();
    assert_eq!(syntax_cache_stats().0, 1);
    assert_ne!(rendered[0], rendered[1], "dark vs light");
    // One light and one dark palette in every theme, as on Desktop.
    assert_eq!(rendered[0], rendered[2], "dark vs noir_dark");
    assert_eq!(rendered[0], rendered[3], "dark vs mono_dark");
    assert_eq!(rendered[1], rendered[4], "light vs mono_light");
    assert!(Theme::noir_dark().skin().is_custom_skin());
    assert!(Theme::mono_dark().skin().is_custom_skin());

    // Same source text under distinct languages must not collide.
    let shared = "if true { return 1 }";
    let r_tok = tokenize_code(shared, "rust");
    let p_tok = tokenize_code(shared, "python");
    assert!(!Arc::ptr_eq(&r_tok, &p_tok));
    assert!(syntax_cache_contains(Lang::Rust, shared));
    assert!(syntax_cache_contains(Lang::Python, shared));

    // Unknown languages share the empty slice without entering the cache.
    let count_before = syntax_cache_stats().0;
    let u1 = tokenize_code("fn f() {}", "unknown");
    let u2 = tokenize_code("fn g() {}", "plain");
    assert!(u1.is_empty() && Arc::ptr_eq(&u1, &u2));
    assert_eq!(syntax_cache_stats().0, count_before);

    // Byte-cap eviction (2 MiB). Giant code has no colors to keep.
    clear_caches();
    let pad = "a".repeat(100 * 1024);
    for i in 0..40usize {
        let big = format!("let x{i} = 1; // {pad}");
        let _ = tokenize_code(&big, "rust");
        let (len, bytes) = syntax_cache_stats();
        assert!(len <= MAX_SYNTAX_ENTRIES);
        assert!(bytes <= MAX_SYNTAX_BYTES);
    }
    let (len, bytes) = syntax_cache_stats();
    assert!(
        (4..40).contains(&len),
        "expected syntax byte-cap eviction, got {len}"
    );
    assert!(bytes <= MAX_SYNTAX_BYTES);

    clear_caches();
    let keep = tokenize_code("let keep = 1;", "rust");
    let before = syntax_cache_stats();
    let huge = "x".repeat(MAX_SYNTAX_ENTRY_BYTES + 1);
    assert!(tokenize_code(&huge, "rust").is_empty());
    assert_eq!(syntax_cache_stats(), before);
    assert!(Arc::ptr_eq(&keep, &tokenize_code("let keep = 1;", "rust")));
    clear_caches();
}

#[test]
fn syntax_keyword_tables_are_strictly_sorted_and_deduplicated() {
    for &(name, slice, require_lower) in KEYWORD_TABLES {
        assert!(!slice.is_empty(), "{name} must not be empty");
        for &word in slice {
            assert!(!word.is_empty() && word.trim() == word, "{name}: {word:?}");
            assert!(word.is_ascii(), "{name}: non-ascii {word:?}");
            if require_lower {
                assert_eq!(word, word.to_ascii_lowercase(), "{name}: {word:?}");
            }
        }
        for pair in slice.windows(2) {
            assert!(
                pair[0] < pair[1],
                "{name} not strictly sorted/deduplicated: {:?} >= {:?}",
                pair[0],
                pair[1]
            );
        }
    }
    let theme = Theme::dark();
    assert_eq!(
        highlight_code("Self", "rust", &theme)[0].1.color,
        Some(theme.color(code_colors::KEYWORD))
    );
    assert_eq!(
        highlight_code("self", "rust", &theme)[0].1.color,
        Some(theme.color(code_colors::CONSTANT))
    );
    for kw in ["select", "SELECT", "Select", "SeLeCt"] {
        assert_eq!(
            highlight_code(kw, "sql", &theme)[0].1.color,
            Some(theme.color(code_colors::KEYWORD)),
            "{kw}"
        );
    }
    assert_eq!(
        highlight_code("VarChar", "sql", &theme)[0].1.color,
        Some(theme.color(code_colors::CONSTANT))
    );
    assert!(highlight_code("self_ select2 varchar2", "sql", &theme).is_empty());
}

#[test]
fn giant_code_is_drawn_without_colors() {
    let line = "let a = 1;\n";
    assert!(!tokenize_code(&line.repeat(3_000), "rust").is_empty());
    assert!(tokenize_code(&line.repeat(3_001), "rust").is_empty());
    let long = format!("let a = \"{}\";", "x".repeat(150_000));
    assert!(tokenize_code(&long, "rust").is_empty());
}
