use super::*;

fn run_all_single_byte(seg: &str, needle: u8) -> (usize, usize, usize) {
    WORK_BYTES.with(|c| c.set(0));
    let mut f = HiddenMdFilter::new(true);
    let mut shown = 0usize;
    let mut hidden = 0usize;
    for (i, &c) in seg.as_bytes().iter().enumerate() {
        if c == needle {
            if f.is_hidden(seg, i, i + 1) {
                hidden += 1;
            } else {
                shown += 1;
            }
        }
    }
    let work = WORK_BYTES.with(std::cell::Cell::get);
    (shown, hidden, work)
}

fn has_closing_ticks_naive(b: &[u8], mut i: usize, count: usize) -> bool {
    while i < b.len() {
        if b[i] == b'`' {
            let start = i;
            while i < b.len() && b[i] == b'`' {
                i += 1;
            }
            if i - start == count {
                return true;
            }
        } else {
            i += 1;
        }
    }
    false
}

fn ref_hidden_ranges(b: &[u8]) -> Vec<Range<usize>> {
    let (mut i, mut line_start, mut code_ticks) = (0usize, true, 0usize);
    let (mut fence, mut open_bracket) = (None::<(u8, usize)>, None::<usize>);
    let mut out = Vec::new();
    while i < b.len() {
        if line_start && code_ticks == 0 {
            let mut j = i;
            while j < b.len() && b[j] == b' ' && j - i < 3 {
                j += 1;
            }
            if j == b.len() || b[j] == b'\n' || b[j] == b'\r' {
                open_bracket = None;
            } else if b[j] == b'`' || b[j] == b'~' {
                let marker = b[j];
                let start = j;
                while j < b.len() && b[j] == marker {
                    j += 1;
                }
                let count = j - start;
                if count >= 3 {
                    let eol = b[j..]
                        .iter()
                        .position(|&c| c == b'\n')
                        .map_or(b.len(), |p| j + p);
                    if let Some((fm, fc)) = fence {
                        if fm == marker
                            && count >= fc
                            && b[j..eol].iter().all(u8::is_ascii_whitespace)
                        {
                            fence = None;
                        }
                    } else if marker == b'~' || !b[j..eol].contains(&b'`') {
                        fence = Some((marker, count));
                        open_bracket = None;
                        if j < eol {
                            out.push(j..eol);
                        }
                    }
                    i = (eol + 1).min(b.len());
                    line_start = true;
                    continue;
                }
            }
        }
        let ch = b[i];
        line_start = ch == b'\n';
        if fence.is_some() {
            i += 1;
            continue;
        }
        if ch == b'\\' && code_ticks == 0 {
            i = (i + 2).min(b.len());
            continue;
        }
        if ch == b'`' {
            let start = i;
            while i < b.len() && b[i] == b'`' {
                i += 1;
            }
            let count = i - start;
            if code_ticks == 0 && has_closing_ticks_naive(b, i, count) {
                code_ticks = count;
            } else if code_ticks == count {
                code_ticks = 0;
            }
            continue;
        }
        if code_ticks == 0 {
            if ch == b'[' {
                open_bracket = Some(i);
            } else if ch == b']'
                && i + 1 < b.len()
                && b[i + 1] == b'('
                && open_bracket.take().is_some_and(|ob| ob + 1 < i)
                && let Some((range, next)) = scan_link_dest(b, i + 1)
            {
                out.push(range);
                i = next;
                continue;
            }
        }
        i += 1;
    }
    out
}

#[test]
fn hidden_md_filter_work_is_linear_on_pathological_single_lines() {
    let n = 100_000usize;
    let plain_a = "a".repeat(n);
    let (s, h, w) = run_all_single_byte(&plain_a, b'a');
    assert_eq!((s, h), (n, 0));
    assert!(w <= 4 * n + 64, "plain_a work={w} n={n}");

    let open_link = "](a".repeat(n / 3);
    let (s, h, w) = run_all_single_byte(&open_link, b'a');
    assert_eq!((s, h), (n / 3, 0));
    assert!(w <= 6 * open_link.len() + 64, "open_link work={w}");

    let unclosed_md = "[x](a".repeat(n / 5);
    let (s, h, w) = run_all_single_byte(&unclosed_md, b'a');
    assert_eq!((s, h), (n / 5, 0));
    assert!(w <= 8 * unclosed_md.len() + 64, "unclosed_md work={w}");

    let hidden_urls = "[x](http://a.b) ".repeat(n / 16);
    let (s, h, w) = run_all_single_byte(&hidden_urls, b'a');
    assert_eq!((s, h), (0, n / 16));
    assert!(w <= 8 * hidden_urls.len() + 64, "hidden_urls work={w}");

    let mut huge = String::with_capacity(n);
    huge.push_str("[x](");
    huge.push_str(&"a".repeat(n - 5));
    huge.push(')');
    let (s, h, w) = run_all_single_byte(&huge, b'a');
    assert_eq!((s, h), (0, n - 5));
    assert!(w <= 4 * huge.len() + 64, "huge work={w}");

    let mut ticks = String::with_capacity(n + 16);
    let mut k = 1usize;
    while ticks.len() + k + 8 < n {
        ticks.push_str("[y](a)");
        ticks.extend(std::iter::repeat_n('`', k));
        ticks.push('x');
        k += 1;
    }
    let (s, h, w) = run_all_single_byte(&ticks, b'a');
    assert_eq!(s, 0);
    assert!(h > 100);
    assert!(
        w <= 10 * ticks.len() + 64,
        "ticks work={w} len={}",
        ticks.len()
    );

    // Many unclosed '[' '(' pairs with one trailing closed link: `[x]([y](a)`.
    let mut nested_unclosed = "[x](".repeat(n / 4);
    nested_unclosed.push_str("[y](a)");
    let (s, h, w) = run_all_single_byte(&nested_unclosed, b'a');
    assert_eq!((s, h), (0, 1));
    assert!(
        w <= 10 * nested_unclosed.len() + 64,
        "nested_unclosed work={w}"
    );
}

#[test]
fn hidden_md_filter_matches_scanner_on_edge_cases() {
    let cases = [
        "[a](a) and a",
        "[x](http://a/b(c)d) a",
        "[x](http://a/b\\)c) a",
        "[](a) visible empty label",
        "`[x](a)` inside inline code",
        "``[x](a)`` double ticks",
        "``[x](a)` unclosed double tick",
        "```rust\n[x](a)\n```\n[y](a)",
        "~~~python\n[x](a)\n~~~\n[y](a)",
        "\\[x](a) escaped open",
        "[x\\](a) escaped close",
        "[a](b)\n[c](d)\nplain a",
        "[a]([b](a) unclosed outer closed inner",
        "ab](a) no open bracket",
        "[a] (a) space before paren",
        "[a]\n\n(a) blank line resets",
        "line 0\n\nline 2 [x](a) and a",
        "   ```a\nbody a\n```",
        "    ```not-fence\n[x](a)",
        "a [x](a) [y](a) a",
        "```a`inline\n[x](a)",
        "\\`[x](a)` escaped tick",
        "\\\\`[x](a)` escaped backslash then tick",
    ];
    for seg in cases {
        let expected = ref_hidden_ranges(seg.as_bytes());
        let mut f = HiddenMdFilter::new(true);
        for i in 0..seg.len() {
            if !seg.is_char_boundary(i) || !seg.is_char_boundary(i + 1) {
                continue;
            }
            let got = f.is_hidden(seg, i, i + 1);
            let want = expected.iter().any(|r| i < r.end && i + 1 > r.start);
            assert_eq!(got, want, "mismatch at {i} in {seg:?}");
        }
        // Also test multi-byte match straddling a `](` boundary.
        let mut f2 = HiddenMdFilter::new(true);
        if let Some(pos) = seg.find("](") {
            let got1 = f2.is_hidden(seg, pos.saturating_sub(1), pos + 1);
            let want1 = expected
                .iter()
                .any(|r| pos.saturating_sub(1) < r.end && pos + 1 > r.start);
            assert_eq!(got1, want1, "straddle1 in {seg:?}");
            if pos + 3 <= seg.len() {
                let got2 = f2.is_hidden(seg, pos + 2, pos + 3);
                let want2 = expected
                    .iter()
                    .any(|r| pos + 2 < r.end && pos + 3 > r.start);
                assert_eq!(got2, want2, "straddle2 in {seg:?}");
            }
        }
    }
}
