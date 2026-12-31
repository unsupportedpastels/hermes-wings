//! Operators and built-in values, colored as Desktop's highlighter colors them
//! (`components/chat/shiki-config.ts`: `github-dark-dimmed`, `github-light-default`).

use super::Lang;

/// Values the language itself defines.
pub(super) fn is_constant(lang: Lang, word: &str) -> bool {
    match lang {
        Lang::Rust => matches!(word, "true" | "false" | "self"),
        Lang::Js => matches!(word, "true" | "false" | "null" | "undefined"),
        Lang::Python => matches!(word, "True" | "False" | "None" | "self" | "cls"),
        Lang::Json | Lang::Toml | Lang::Yaml => lang.is_keyword(word),
        Lang::Shell | Lang::Sql | Lang::Diff | Lang::Markup | Lang::Markdown => false,
    }
}

fn is_operator(lang: Lang, b: u8) -> bool {
    match lang {
        Lang::Rust => b"=+-*/%!&|^<>".contains(&b),
        Lang::Js => b"=+-*/%!&|^<>?~".contains(&b),
        Lang::Python => b"=+-*/%&|^~!<>".contains(&b),
        Lang::Shell => b"=|<>;&".contains(&b),
        Lang::Sql => b"=+-*/%<>!".contains(&b),
        Lang::Toml => b == b'=',
        Lang::Json | Lang::Yaml | Lang::Diff | Lang::Markup | Lang::Markdown => false,
    }
}

/// End of the operator that starts at `i`, or `None` when none does.
pub(super) fn operator_end(bytes: &[u8], i: usize, lang: Lang) -> Option<usize> {
    let run = |hit: &dyn Fn(u8) -> bool| i + bytes[i..].iter().take_while(|b| hit(**b)).count();
    if is_operator(lang, bytes[i]) {
        return Some(run(&|b| is_operator(lang, b)));
    }
    // A range or a spread; a single dot is punctuation.
    let end = run(&|b| b == b'.');
    (matches!(lang, Lang::Rust | Lang::Js) && end >= i + 2).then_some(end)
}
