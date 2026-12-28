//! Desktop's friendly model name (`lib/model-status-label.ts:55-209`
//! `modelBaseId` / `splitTrailingTags` / `modelDisplayParts` / `displayModelName`)
//! plus `contextPickBase` (`lib/context-variant.ts:3,11-15`). Ported without
//! regexes; each step names the Desktop pattern it mirrors.

/// `CONTEXT_VARIANT_SUFFIX` (context-variant.ts:3).
const CONTEXT_VARIANT_SUFFIX: &str = "-900k";

/// `contextPickBase`: the base id of a `-900k` context pick, else `None`.
pub fn context_pick_base(model: &str) -> Option<&str> {
    let trimmed = model.trim();
    trimmed
        .to_ascii_lowercase()
        .ends_with(CONTEXT_VARIANT_SUFFIX)
        .then(|| &trimmed[..trimmed.len() - CONTEXT_VARIANT_SUFFIX.len()])
}

/// `modelBaseId`: strip the provider prefix.
fn model_base_id(model: &str) -> &str {
    let trimmed = model.trim();
    trimmed.rsplit_once('/').map_or(trimmed, |(_, tail)| tail)
}

fn strip_suffix_ci<'a>(s: &'a str, suffix: &str) -> Option<&'a str> {
    let n = s.len().checked_sub(suffix.len())?;
    (s.is_char_boundary(n) && s[n..].eq_ignore_ascii_case(suffix)).then(|| &s[..n])
}

/// `/(Q\d(?:_[A-Z0-9]+)*|IQ\d(?:_[A-Z0-9]+)*|F16|BF16)$/i` on one dash segment.
fn is_quant(seg: &str) -> bool {
    let up = seg.to_ascii_uppercase();
    if up == "F16" || up == "BF16" {
        return true;
    }
    let rest = up
        .strip_prefix("IQ")
        .or_else(|| up.strip_prefix('Q'))
        .unwrap_or("");
    let mut parts = rest.split('_');
    let head = parts.next().unwrap_or("");
    head.len() == 1
        && head.chars().all(|c| c.is_ascii_digit())
        && parts.all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric()))
}

/// `splitTrailingTags`: (base, variant, quant).
fn split_trailing_tags(mut base: &str) -> (&str, &'static str, String) {
    const VARIANTS: [(&str, &str); 5] = [
        ("-fast", "Fast"),
        ("-flash", "Flash"),
        ("-thinking", "Thinking"),
        ("-preview", "Preview"),
        ("-latest", "Latest"),
    ];
    let mut variant = "";
    let mut quant = String::new();
    loop {
        let mut progress = false;
        if variant.is_empty()
            && let Some((rest, label)) = VARIANTS
                .iter()
                .find_map(|(sfx, label)| strip_suffix_ci(base, sfx).map(|r| (r, *label)))
        {
            variant = label;
            base = rest;
            progress = true;
        }
        if quant.is_empty()
            && let Some((head, seg)) = base.rsplit_once('-')
            && is_quant(seg)
        {
            quant = seg.split('_').next().unwrap_or("").to_ascii_uppercase();
            base = strip_suffix_ci(head, "-UD").unwrap_or(head);
            // `-(?:Instruct|Chat)(?:-\d{4})?$`
            let mut b = base;
            if let Some((h, year)) = b.rsplit_once('-')
                && year.len() == 4
                && year.chars().all(|c| c.is_ascii_digit())
                && (strip_suffix_ci(h, "-instruct").is_some()
                    || strip_suffix_ci(h, "-chat").is_some())
            {
                b = h;
            }
            base = strip_suffix_ci(b, "-instruct")
                .or_else(|| strip_suffix_ci(b, "-chat"))
                .unwrap_or(base);
            progress = true;
        }
        if !progress {
            break;
        }
    }
    (base, variant, quant)
}

/// `titleCase`: `\b\w` upper-cased, then trimmed.
fn title_case(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut prev_word = false;
    for c in text.chars() {
        let word = c.is_ascii_alphanumeric() || c == '_';
        if word && !prev_word {
            out.extend(c.to_uppercase());
        } else {
            out.push(c);
        }
        prev_word = word;
    }
    out.trim().to_owned()
}

/// `applyVendorCasing`: `PARAMETER_COUNT` then `VENDOR_CASING`, whole words.
fn vendor_casing(text: &str) -> String {
    // Mirrors `6ecdb1f:apps/desktop/src/lib/model-status-label.ts` `VENDOR_CASING` 1:1.
    const VENDORS: [(&str, &str); 11] = [
        ("Deepseek", "DeepSeek"),
        ("Glm", "GLM"),
        ("Minimax", "MiniMax"),
        ("Openai", "OpenAI"),
        ("Ernie", "ERNIE"),
        ("Mimo", "MiMo"),
        ("Bge", "BGE"),
        ("Vl", "VL"),
        ("It", "IT"),
        ("Fp8", "FP8"),
        ("Ai", "AI"),
    ];
    let rewrite_word = |w: &str| -> String {
        // `/\b(a?)(\d+(?:\.\d+)?)b\b/gi` (`.` is a non-word boundary, so `0.5b`
        // and `a3.5b` still uppercase their trailing `b` and leading `A`).
        let lower = w.to_ascii_lowercase();
        if let Some(num) = lower.strip_suffix('b') {
            let (prefix, size) = num.strip_prefix('a').map_or(("", num), |s| ("A", s));
            if !size.is_empty() && size.bytes().all(|b| b.is_ascii_digit()) {
                return format!("{prefix}{size}B");
            }
        }
        VENDORS
            .iter()
            .find(|(from, _)| *from == w)
            .map_or_else(|| w.to_owned(), |(_, to)| (*to).to_owned())
    };
    let mut out = String::with_capacity(text.len());
    let mut word_start: Option<usize> = None;
    for (idx, c) in text.char_indices() {
        let is_word = c.is_ascii_alphanumeric() || c == '_';
        match (word_start, is_word) {
            (None, true) => word_start = Some(idx),
            (Some(start), false) => {
                out.push_str(&rewrite_word(&text[start..idx]));
                out.push(c);
                word_start = None;
            }
            (None, false) => out.push(c),
            (Some(_), true) => {}
        }
    }
    if let Some(start) = word_start {
        out.push_str(&rewrite_word(&text[start..]));
    }
    out
}

/// `prettifyBase`.
fn prettify_base(base: &str) -> String {
    if let Some(rest) = base
        .get(..7)
        .filter(|p| p.eq_ignore_ascii_case("claude-"))
        .map(|_| &base[7..])
    {
        // `(\d)-(?=\d)` → `$1.`, then `-` → space.
        let chars: Vec<char> = rest.chars().collect();
        let mut s = String::with_capacity(rest.len());
        for (i, &c) in chars.iter().enumerate() {
            if c == '-' {
                let dotted = i > 0
                    && chars[i - 1].is_ascii_digit()
                    && chars.get(i + 1).is_some_and(char::is_ascii_digit);
                s.push(if dotted { '.' } else { ' ' });
            } else {
                s.push(c);
            }
        }
        return vendor_casing(&title_case(&s));
    }
    if base
        .get(..4)
        .is_some_and(|p| p.eq_ignore_ascii_case("gpt-"))
    {
        return format!("GPT-{}", &base[4..]);
    }
    if base
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("gemini-"))
    {
        return vendor_casing(&title_case(
            &format!("Gemini {}", &base[7..]).replace('-', " "),
        ));
    }
    vendor_casing(&title_case(&base.replace('-', " ")))
}

/// `modelDisplayParts`: (name, tag).
pub fn model_display_parts(model: &str) -> (String, String) {
    let (base, variant, quant) = split_trailing_tags(model_base_id(model));
    let mut tags: Vec<String> = [variant.to_owned(), quant]
        .into_iter()
        .filter(|t| !t.is_empty())
        .collect();
    let mut base = base;
    // `/\[(\d+[mk])\]$/i`
    if let Some(inner) = base.strip_suffix(']')
        && let Some((head, win)) = inner.rsplit_once('[')
        && let Some((&unit, digits)) = win.as_bytes().split_last()
        && !digits.is_empty()
        && digits.iter().all(u8::is_ascii_digit)
        && matches!(unit, b'm' | b'M' | b'k' | b'K')
    {
        tags.push(win.to_ascii_uppercase());
        base = head;
    }
    // `-\d{8}$`
    if let Some((head, date)) = base.rsplit_once('-')
        && date.len() == 8
        && date.chars().all(|c| c.is_ascii_digit())
    {
        base = head;
    }
    let mut name = prettify_base(base);
    if name.is_empty() {
        name = model.trim().to_owned();
    }
    if name.is_empty() {
        name = "No model".to_owned();
    }
    (name, tags.join(" "))
}

/// `displayModelName`: the name with its tag.
pub fn display_model_name(model: &str) -> String {
    let (name, tag) = model_display_parts(model);
    if tag.is_empty() {
        name
    } else {
        format!("{name} {tag}")
    }
}

/// The effort menu's model name (reasoning-menu-panel.tsx:52):
/// `displayModelName(contextPickBase(liveModel) ?? liveModel)`.
pub fn effort_menu_model_name(live_model: &str) -> String {
    display_model_name(context_pick_base(live_model).unwrap_or(live_model))
}

/// `modelVariantTag` (lib/model-status-label.ts:218-220): trailing variant tag
/// (Fast, Flash, Thinking, Preview, Latest) split from the same base as
/// `modelDisplayParts`.
pub fn model_variant_tag(model: &str) -> &'static str {
    split_trailing_tags(model_base_id(model)).1
}

/// `formatModelPillLabel` (lib/model-status-label.ts:248-262) called by
/// `app/chat/composer/model-pill.tsx:285-298` with `contextPickBase(model) ?? model`.
/// Quant and context-window tags (`[1m]`, `Q4`, etc.) stay picker-row detail;
/// variant tags join with ` · `. Returns `""` when input is blank so an unloaded
/// composer pill stays empty instead of flashing `"No model"`.
pub fn format_model_pill_label(model: &str) -> String {
    let trimmed = model.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let shown = context_pick_base(trimmed).unwrap_or(trimmed);
    let (name, _) = model_display_parts(shown);
    let tag = model_variant_tag(shown);
    if tag.is_empty() {
        name
    } else {
        format!("{name} · {tag}")
    }
}

/// `providerDisplayName` from the model picker (`app/shell/model-picker/filter-state.ts:40-42`),
/// plus `google-ai-ultra` from `origin/main` `28e866ada7:apps/desktop/src/lib/model-status-label.ts`
/// (`PROVIDER_DISPLAY_NAMES`, commit `133bbeef80`). Displays bare lowercase `custom` as `Custom`
/// and `google-ai-ultra` (case-insensitively) as `Google AI Ultra plan` without altering other
/// deliberate provider casing.
pub fn picker_provider_display_name(name: &str) -> &str {
    let trimmed = name.trim();
    if trimmed == "custom" {
        "Custom"
    } else if trimmed.eq_ignore_ascii_case("google-ai-ultra") {
        "Google AI Ultra plan"
    } else {
        name
    }
}

/// Search-equivalence fold for model pickers.
///
/// Extends `519585b`'s `searchFold` (`apps/desktop/src/lib/text.ts:38-40`,
/// which replaces `-`, `_`, and `.` with `' '` 1:1 after lowercasing) by also
/// folding `/` and collapsing/trimming runs of separators and whitespace into
/// single ASCII spaces after Unicode lowercasing.
pub fn fold_model_search(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut pending_space = false;
    for c in s.chars() {
        if matches!(c, '.' | '-' | '_' | '/') || c.is_whitespace() {
            pending_space = !out.is_empty();
        } else {
            if pending_space {
                out.push(' ');
                pending_space = false;
            }
            out.extend(c.to_lowercase());
        }
    }
    out
}

/// Returns `true` when `query` matches a model row across `display_name`, `id`,
/// `provider`, and [`picker_provider_display_name`]`(provider)`.
///
/// Combines `519585b`'s separator-folded picker matching
/// (`apps/desktop/src/lib/text.ts:38-44`, `model-catalog-menu.tsx:1418-1422`)
/// with whitespace-separated multi-token matching
/// (`apps/desktop/src/app/agent-settings/overview-sheets.tsx:285-287`).
/// Each whitespace-delimited query token is folded with [`fold_model_search`]
/// so separator-joined fragments keep their order (for example, `5.4` matches
/// `GPT-5.4` without matching `GPT-4.5`), while separate words match in any
/// order across fields (for example, `nous sample` and `qwen3 8`).
pub fn model_matches_query(query: &str, display_name: &str, id: &str, provider: &str) -> bool {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return true;
    }
    let tokens: Vec<String> = trimmed
        .split_whitespace()
        .map(fold_model_search)
        .filter(|token| !token.is_empty())
        .collect();
    if tokens.is_empty() {
        return false;
    }
    let provider_display = picker_provider_display_name(provider);
    let fields = [
        fold_model_search(display_name),
        fold_model_search(id),
        fold_model_search(provider),
        if provider_display == provider {
            String::new()
        } else {
            fold_model_search(provider_display)
        },
    ];
    tokens
        .iter()
        .all(|token| fields.iter().any(|field| field.contains(token.as_str())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_label_matches_desktop_display_model_name() {
        for (id, want) in [
            ("claude-opus-5-5[1m]", "Opus 5.5 1M"),
            ("anthropic/claude-haiku-4-5", "Haiku 4.5"),
            ("claude-sonnet-4-5-20250929", "Sonnet 4.5"),
            ("openai/gpt-5.5-pro", "GPT-5.5-pro"),
            ("gemini-2.5-pro", "Gemini 2.5 Pro"),
            ("glm-5.2", "GLM 5.2"),
            ("deepseek-v4.1-flash", "DeepSeek V4.1 Flash"),
            (
                "qwen3-235b-a22b-instruct-2507-Q4_K_XL",
                "Qwen3 235B A22B Q4",
            ),
            ("hermes-4-70b", "Hermes 4 70B"),
            ("claude-opus-4-8-fast", "Opus 4.8 Fast"),
            ("", "No model"),
        ] {
            assert_eq!(display_model_name(id), want, "{id}");
        }
        assert_eq!(effort_menu_model_name("claude-opus-5-5-900k"), "Opus 5.5");
        assert_eq!(context_pick_base("claude-opus-5-5"), None);
    }

    #[test]
    fn pill_and_provider_labels_match_desktop() {
        assert_eq!(format_model_pill_label("claude-opus-5-5[1m]"), "Opus 5.5");
        assert_eq!(
            format_model_pill_label("claude-opus-4-8-fast"),
            "Opus 4.8 · Fast"
        );
        assert_eq!(format_model_pill_label("mock-model"), "Mock Model");
        assert_eq!(format_model_pill_label("claude-opus-5-5-900k"), "Opus 5.5");
        assert_eq!(
            format_model_pill_label("Desktop Qa Only"),
            "Desktop Qa Only"
        );
        assert_eq!(format_model_pill_label(""), "");
        assert_eq!(picker_provider_display_name("custom"), "Custom");
        assert_eq!(picker_provider_display_name("Mock"), "Mock");
        assert_eq!(picker_provider_display_name("mock"), "mock");
    }

    #[test]
    fn model_label_handles_utf8_brackets_and_colon_variants() {
        for (id, want) in [
            ("claude-opus-4-6", "Opus 4.6"),
            ("gemini-9-sample-m-dev", "Gemini 9 Sample M Dev"),
            ("google/gemini-9-sample-m-dev", "Gemini 9 Sample M Dev"),
            ("vendor/model-dev:free", "Model Dev:Free"),
            ("vendor/leap-2", "Leap 2"),
            ("gemma-4-26b-a4b-it", "Gemma 4 26B A4B IT"),
            ("llama-3.1-8b-instruct-fp8", "Llama 3.1 8B Instruct FP8"),
            ("nemotron-nano-12b-v2-vl", "Nemotron Nano 12B V2 VL"),
            ("minimax/minimax-01", "MiniMax 01"),
            ("xiaomi/mimo-v2.5", "MiMo V2.5"),
            ("ernie-5.1", "ERNIE 5.1"),
            ("baai/bge-m3", "BGE M3"),
            ("openai", "OpenAI"),
            ("meta-llama/llama-3.1-8b:free", "Llama 3.1 8B:Free"),
            ("z-ai/glm:free", "GLM:Free"),
            ("deepseek-ai/deepseek-r1:free", "DeepSeek R1:Free"),
            ("qwen/qwen2.5-0.5b:beta", "Qwen2.5 0.5B:Beta"),
            ("vendor/model-ai:extended", "Model AI:Extended"),
            ("model[é]", "Model[é]"),
            ("model[1🎉]", "Model[1🎉]"),
            ("model[]", "Model[]"),
            ("   ", "No model"),
        ] {
            assert_eq!(display_model_name(id), want, "{id}");
        }
    }

    #[test]
    fn model_label_matches_519585b_gpt_and_family_cases() {
        for (id, want_display) in [
            ("gpt-9.3-sample", "GPT-9.3-sample"),
            ("openai/gpt-9.3-sample", "GPT-9.3-sample"),
            ("GPT-9.3-SAMPLE", "GPT-9.3-SAMPLE"),
            ("gpt-9.2-sample-pro", "GPT-9.2-sample-pro"),
            ("openai/gpt-9.2-sample-pro", "GPT-9.2-sample-pro"),
            ("gpt-6.2-sol", "GPT-6.2-sol"),
            ("gpt-6.2-sol-fast", "GPT-6.2-sol Fast"),
            ("gpt-5.4", "GPT-5.4"),
            ("claude-opus-5-5", "Opus 5.5"),
            ("fable-5.2", "Fable 5.2"),
            ("claude-fable-5-2", "Fable 5.2"),
            ("qwen3.8-flash", "Qwen3.8 Flash"),
            ("gpt-5.1", "GPT-5.1"),
            ("deepseek-flash", "DeepSeek Flash"),
            ("qwen/qwen3.5-35b-a3.5b", "Qwen3.5 35B A3.5B"),
        ] {
            assert_eq!(display_model_name(id), want_display, "{id}");
        }
        assert_eq!(
            model_display_parts("gpt-9.3-sample"),
            ("GPT-9.3-sample".to_owned(), String::new())
        );
        assert_eq!(
            model_display_parts("gpt-9.2-sample-pro"),
            ("GPT-9.2-sample-pro".to_owned(), String::new())
        );
        assert_eq!(
            model_display_parts("gpt-6.2-sol-fast"),
            ("GPT-6.2-sol".to_owned(), "Fast".to_owned())
        );
        assert_eq!(
            format_model_pill_label("gpt-6.2-sol-fast"),
            "GPT-6.2-sol · Fast"
        );
        assert_eq!(format_model_pill_label("gpt-9.3-sample"), "GPT-9.3-sample");
        assert_eq!(
            model_display_parts("qwen3.8-flash"),
            ("Qwen3.8".to_owned(), "Flash".to_owned())
        );
        assert_eq!(format_model_pill_label("qwen3.8-flash"), "Qwen3.8 · Flash");
        for local in ["Qwen3.6-27B-flash-Q4_K_XL", "Qwen3.6-27B-Q4_K_XL-flash"] {
            assert_eq!(
                model_display_parts(local),
                ("Qwen3.6 27B".to_owned(), "Flash Q4".to_owned()),
                "{local}"
            );
            assert_eq!(format_model_pill_label(local), "Qwen3.6 27B · Flash");
        }
    }

    #[test]
    fn picker_provider_display_name_matches_filter_state_519585b() {
        for (raw, want) in [
            ("custom", "Custom"),
            ("  custom \t", "Custom"),
            ("google-ai-ultra", "Google AI Ultra plan"),
            ("  Google-AI-Ultra ", "Google AI Ultra plan"),
            ("Anthropic", "Anthropic"),
            ("anthropic", "anthropic"),
            ("Custom endpoint", "Custom endpoint"),
            ("xAI", "xAI"),
            ("xai", "xai"),
            ("nous", "nous"),
            ("Custom", "Custom"),
            ("CUSTOM", "CUSTOM"),
            ("  Anthropic ", "  Anthropic "),
            ("", ""),
            ("   ", "   "),
        ] {
            assert_eq!(picker_provider_display_name(raw), want, "{raw:?}");
        }
    }

    #[test]
    fn fold_model_search_normalizes_separators_whitespace_and_case() {
        for (input, want) in [
            ("qwen3.8-flash", "qwen3 8 flash"),
            ("Qwen3.8 Flash", "qwen3 8 flash"),
            ("qwen3 8_flash", "qwen3 8 flash"),
            ("qwen3 8", "qwen3 8"),
            ("openai/gpt-9.3-sample", "openai gpt 9 3 sample"),
            (
                "  openai // GPT-9.3_sample..pro\t\n",
                "openai gpt 9 3 sample pro",
            ),
            ("", ""),
            ("   \t\n  ", ""),
            ("---/._", ""),
            ("สวัสดี", "สวัสดี"),
            ("!!!", "!!!"),
            ("Café-Élite", "café élite"),
        ] {
            assert_eq!(fold_model_search(input), want, "{input:?}");
        }
    }

    #[test]
    fn model_matches_query_covers_search_fold_test_and_multi_token() {
        // Cases from `519585b:apps/desktop/src/app/shell/model-catalog-menu.search-fold.test.tsx`.
        // `-flash` moves into the row's tag chip so `display_name` is `"Qwen3.8"`.
        let qwen = ("Qwen3.8", "qwen3.8-flash", "OpenRouter");
        let gpt51 = ("GPT-5.1", "gpt-5.1", "OpenRouter");
        for query in ["qwen3.8-flash", "qwen3 8"] {
            assert!(
                model_matches_query(query, qwen.0, qwen.1, qwen.2),
                "{query:?}"
            );
            assert!(
                !model_matches_query(query, gpt51.0, gpt51.1, gpt51.2),
                "{query:?}"
            );
        }
        for unmatched in ["acme/model-x", "สวัสดี", "!!!"] {
            assert!(
                !model_matches_query(unmatched, qwen.0, qwen.1, qwen.2),
                "{unmatched:?}"
            );
            assert!(
                !model_matches_query(unmatched, gpt51.0, gpt51.1, gpt51.2),
                "{unmatched:?}"
            );
        }

        // Separator-equivalent variants from `model-picker.test.tsx` and
        // `highlight-matches-model.test.tsx`.
        assert!(model_matches_query("gpt.4o", "GPT-4o", "gpt-4o", "Nous"));
        assert!(model_matches_query(
            "claude_3",
            "3 Opus",
            "claude-3-opus",
            "Nous"
        ));
        assert!(model_matches_query("qwen3-8", qwen.0, qwen.1, qwen.2));
        for query in [
            "fixture-model",
            "fixture_model",
            "fixture.model",
            "fixture model",
        ] {
            assert!(
                model_matches_query(query, "Fixture Model", "other-id", "OpenRouter"),
                "{query:?}"
            );
            assert!(
                !model_matches_query(query, "Another model", "another-model", "OpenRouter"),
                "{query:?}"
            );
        }

        // Multi-token across provider + model id, order preserved inside separator-joined tokens.
        let sample = ("GPT-9.3-sample", "openai/gpt-9.3-sample", "Nous Portal");
        let opus = ("Opus 5.5", "anthropic/claude-opus-5-5", "Nous Portal");
        for query in [
            "nous sample",
            "sample nous",
            "openai gpt 9.3",
            "gpt - 9.3",
            "gpt-",
            "GPT-9.3-SAMPLE",
        ] {
            assert!(
                model_matches_query(query, sample.0, sample.1, sample.2),
                "{query:?}"
            );
        }
        assert!(!model_matches_query("nous sample", opus.0, opus.1, opus.2));
        assert!(model_matches_query("5.4", "GPT-5.4", "gpt-5.4", "OpenAI"));
        assert!(!model_matches_query("5.4", "GPT-4.5", "gpt-4.5", "OpenAI"));
        assert!(!model_matches_query(
            "qwen3.8",
            "Qwen3 235B A8B",
            "qwen3-235b-a8b",
            "OpenRouter"
        ));
        assert!(model_matches_query(
            "acme/model-x",
            "Model X",
            "acme/model-x",
            "OpenRouter"
        ));

        // Provider display name folding, blank queries, separator-only queries, and Unicode case.
        for provider in ["custom", " custom "] {
            assert!(model_matches_query("Custom", "Alpha", "alpha", provider));
            assert!(model_matches_query(
                "custom alpha",
                "Alpha",
                "alpha",
                provider
            ));
        }
        assert!(model_matches_query(
            "ultra plan",
            "Gemini 9 Sample M Dev",
            "gemini-9-sample-m-dev",
            "google-ai-ultra"
        ));
        assert!(model_matches_query(
            "google-ai-ultra",
            "Gemini 9 Sample M Dev",
            "gemini-9-sample-m-dev",
            "google-ai-ultra"
        ));
        for blank in ["", "   \t "] {
            assert!(model_matches_query(blank, qwen.0, qwen.1, qwen.2));
        }
        for sep_only in ["---", "///", "._.", " - / . "] {
            assert!(
                !model_matches_query(sep_only, qwen.0, qwen.1, qwen.2),
                "{sep_only:?}"
            );
        }
        assert!(model_matches_query(
            "café",
            "Café Model",
            "cafe-model",
            "Local"
        ));
    }
}
