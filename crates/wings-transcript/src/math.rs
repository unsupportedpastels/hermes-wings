//! Inline (`$...$`) and display (`$$...$$`) LaTeX math typesetting for GPUI,
//! matching Hermes Desktop's single-dollar / double-dollar math support.

fn superscript_char(c: char) -> Option<char> {
    Some(match c {
        '0' => '⁰',
        '1' => '¹',
        '2' => '²',
        '3' => '³',
        '4' => '⁴',
        '5' => '⁵',
        '6' => '⁶',
        '7' => '⁷',
        '8' => '⁸',
        '9' => '⁹',
        '+' => '⁺',
        '-' | '\u{2212}' => '⁻',
        '=' => '⁼',
        '(' => '⁽',
        ')' => '⁾',
        'n' => 'ⁿ',
        'i' => 'ⁱ',
        'x' => 'ˣ',
        'y' => 'ʸ',
        _ => return None,
    })
}

fn subscript_char(c: char) -> Option<char> {
    Some(match c {
        '0' => '₀',
        '1' => '₁',
        '2' => '₂',
        '3' => '₃',
        '4' => '₄',
        '5' => '₅',
        '6' => '₆',
        '7' => '₇',
        '8' => '₈',
        '9' => '₉',
        '+' => '₊',
        '-' | '\u{2212}' => '₋',
        '=' => '₌',
        '(' => '₍',
        ')' => '₎',
        'a' => 'ₐ',
        'e' => 'ₑ',
        'i' => 'ᵢ',
        'j' => 'ⱼ',
        'k' => 'ₖ',
        'n' => 'ₙ',
        'x' => 'ₓ',
        _ => return None,
    })
}

fn latex_symbol(cmd: &str) -> Option<&'static str> {
    Some(match cmd {
        "alpha" => "α",
        "beta" => "β",
        "gamma" => "γ",
        "delta" => "δ",
        "epsilon" | "varepsilon" => "ε",
        "zeta" => "ζ",
        "eta" => "η",
        "theta" | "vartheta" => "θ",
        "iota" => "ι",
        "kappa" => "κ",
        "lambda" => "λ",
        "mu" => "μ",
        "nu" => "ν",
        "xi" => "ξ",
        "pi" => "π",
        "rho" => "ρ",
        "sigma" => "σ",
        "tau" => "τ",
        "upsilon" => "υ",
        "phi" | "varphi" => "φ",
        "chi" => "χ",
        "psi" => "ψ",
        "omega" => "ω",
        "Gamma" => "Γ",
        "Delta" => "Δ",
        "Theta" => "Θ",
        "Lambda" => "Λ",
        "Xi" => "Ξ",
        "Pi" => "Π",
        "Sigma" => "Σ",
        "Phi" => "Φ",
        "Psi" => "Ψ",
        "Omega" => "Ω",
        "times" => "×",
        "cdot" | "centerdot" => "·",
        "div" => "÷",
        "pm" => "±",
        "mp" => "∓",
        "leq" | "le" => "≤",
        "geq" | "ge" => "≥",
        "neq" | "ne" => "≠",
        "approx" => "≈",
        "equiv" => "≡",
        "sim" => "∼",
        "propto" => "∝",
        "infty" => "∞",
        "partial" => "∂",
        "nabla" => "∇",
        "sum" => "∑",
        "prod" => "∏",
        "int" => "∫",
        "oint" => "∮",
        "to" | "rightarrow" => "→",
        "leftarrow" => "←",
        "leftrightarrow" => "↔",
        "Rightarrow" | "implies" => "⇒",
        "Leftarrow" => "⇐",
        "Leftrightarrow" | "iff" => "⇔",
        "forall" => "∀",
        "exists" => "∃",
        "in" => "∈",
        "notin" => "∉",
        "subset" => "⊂",
        "subseteq" => "⊆",
        "supset" => "⊃",
        "supseteq" => "⊇",
        "cup" => "∪",
        "cap" => "∩",
        "emptyset" | "varnothing" => "∅",
        "neg" | "lnot" => "¬",
        "land" | "wedge" => "∧",
        "lor" | "vee" => "∨",
        "degree" => "°",
        "dots" | "ldots" => "…",
        "cdots" => "⋯",
        "vdots" => "⋮",
        "ddots" => "⋱",
        "cong" => "≅",
        "simeq" => "≃",
        "doteq" => "≐",
        "subsetneq" => "⊊",
        "supsetneq" => "⊋",
        "mapsto" => "↦",
        "uparrow" => "↑",
        "downarrow" => "↓",
        "Uparrow" => "⇑",
        "Downarrow" => "⇓",
        "langle" => "⟨",
        "rangle" => "⟩",
        "lfloor" => "⌊",
        "rfloor" => "⌋",
        "lceil" => "⌈",
        "rceil" => "⌉",
        "ell" => "ℓ",
        "hbar" => "ℏ",
        "Re" => "ℜ",
        "Im" => "ℑ",
        "aleph" => "ℵ",
        "wp" => "℘",
        "prime" => "′",
        "therefore" => "∴",
        "because" => "∵",
        "mid" => "∣",
        "parallel" => "∥",
        "perp" => "⊥",
        "angle" => "∠",
        "triangle" => "△",
        "square" => "□",
        "circ" => "∘",
        "bullet" => "∙",
        "star" => "⋆",
        "ast" => "∗",
        "oplus" => "⊕",
        "otimes" => "⊗",
        "ominus" => "⊖",
        "odot" => "⊙",
        "setminus" => "∖",
        "bigcup" => "⋃",
        "bigcap" => "⋂",
        "bigoplus" => "⨁",
        "bigotimes" => "⨂",
        "bigsqcup" => "⨆",
        "bigvee" => "⋁",
        "bigwedge" => "⋀",
        "coprod" => "∐",
        "iint" => "∬",
        "iiint" => "∭",
        "colon" => ":",
        "ll" => "≪",
        "gg" => "≫",
        "prec" => "≺",
        "succ" => "≻",
        "preceq" => "⪯",
        "succeq" => "⪰",
        "models" => "⊨",
        "vdash" => "⊢",
        "dashv" => "⊣",
        "top" => "⊤",
        "bot" => "⊥",
        "dagger" => "†",
        "ddagger" => "‡",
        "|" | "lVert" | "rVert" | "Vert" => "‖",
        "lvert" | "rvert" => "|",
        "textbackslash" => "\\",
        "quad" | "qquad" => "  ",
        "left" | "right" => "",
        "," | ";" | "!" => " ",
        _ => return None,
    })
}

fn cmd_arg_counts(cmd: &str) -> (usize, usize) {
    match cmd {
        "frac" | "dfrac" | "tfrac" | "cfrac" | "binom" | "dbinom" | "tbinom" | "overset"
        | "stackrel" | "underset" | "textcolor" => (0, 2),
        "sqrt" => (1, 1),
        "overline" | "bar" | "underline" | "hat" | "widehat" | "tilde" | "widetilde" | "vec"
        | "overrightarrow" | "dot" | "ddot" | "overbrace" | "underbrace" | "text" | "mathrm"
        | "operatorname" | "mathsf" | "mathbf" | "mathit" | "boldsymbol" | "bm" | "mathtt"
        | "texttt" | "mathbb" | "mathcal" | "color" => (0, 1),
        _ => (0, 0),
    }
}

fn is_delim_prefix_cmd(cmd: &str) -> bool {
    matches!(
        cmd,
        "big"
            | "Big"
            | "bigg"
            | "Bigg"
            | "bigl"
            | "bigr"
            | "Bigl"
            | "Bigr"
            | "biggl"
            | "biggr"
            | "Biggl"
            | "Biggr"
            | "middle"
            | "right"
    )
}

fn scan_cmd_name(rest: &str) -> (&str, &str) {
    let len = rest
        .char_indices()
        .take_while(|(_, c)| c.is_ascii_alphabetic())
        .last()
        .map(|(i, c)| i + c.len_utf8())
        .unwrap_or_else(|| rest.chars().next().map_or(0, char::len_utf8));
    (&rest[..len], &rest[len..])
}

fn skip_opt_bracket(s: &str) -> Option<(&str, &str)> {
    let rest = s.trim_start().strip_prefix('[')?;
    let (mut depth, mut escaped) = (0usize, false);
    for (idx, ch) in rest.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' => escaped = true,
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            ']' if depth == 0 => return Some((&rest[..idx], &rest[idx + 1..])),
            _ => {}
        }
    }
    None
}

fn skip_delim_token(s: &str) -> &str {
    let t = s.trim_start();
    if let Some(rest) = t.strip_prefix('\\') {
        scan_cmd_name(rest).1
    } else if let Some(ch) = t.chars().next() {
        &t[ch.len_utf8()..]
    } else {
        ""
    }
}

fn scan_left_right(mut s: &str) -> &str {
    s = skip_delim_token(s);
    let mut depth = 1usize;
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            let (cmd, after) = scan_cmd_name(&s[i + 1..]);
            if cmd == "left" {
                depth += 1;
                let next = skip_delim_token(after);
                i = s.len() - next.len();
                continue;
            }
            if cmd == "right" {
                let next = skip_delim_token(after);
                depth -= 1;
                if depth == 0 {
                    return next;
                }
                i = s.len() - next.len();
                continue;
            }
            i += 1 + cmd.len().max(1).min(bytes.len() - i - 1);
        } else {
            i += s[i..].chars().next().map_or(1, char::len_utf8);
        }
    }
    ""
}

fn read_group(s: &str) -> (&str, &str) {
    read_group_depth(s, 0)
}

fn read_group_depth(s: &str, depth: usize) -> (&str, &str) {
    let trimmed = s.trim_start();
    if let Some(rest) = trimmed.strip_prefix('{') {
        let mut brace = 1usize;
        let mut escaped = false;
        for (idx, ch) in rest.char_indices() {
            if escaped {
                escaped = false;
                continue;
            }
            match ch {
                '\\' => escaped = true,
                '{' => brace += 1,
                '}' => {
                    brace -= 1;
                    if brace == 0 {
                        return (&rest[..idx], &rest[idx + 1..]);
                    }
                }
                _ => {}
            }
        }
        return (rest, "");
    }
    if let Some(after_bs) = trimmed.strip_prefix('\\')
        && depth < MAX_MATH_DEPTH
    {
        let (cmd, mut tail) = scan_cmd_name(after_bs);
        if cmd == "left" {
            tail = scan_left_right(tail);
        } else if is_delim_prefix_cmd(cmd) {
            tail = skip_delim_token(tail);
        } else {
            let (opt_count, req_count) = cmd_arg_counts(cmd);
            for _ in 0..opt_count {
                if let Some((_, next)) = skip_opt_bracket(tail) {
                    tail = next;
                } else {
                    break;
                }
            }
            for _ in 0..req_count {
                let (_, next) = read_group_depth(tail, depth + 1);
                tail = next;
            }
        }
        let consumed = trimmed.len() - tail.len();
        return (&trimmed[..consumed], tail);
    }
    if let Some(ch) = trimmed.chars().next() {
        let len = ch.len_utf8();
        (&trimmed[..len], &trimmed[len..])
    } else {
        ("", "")
    }
}

const MAX_MATH_DEPTH: usize = 32;

pub fn render_latex_math(input: &str) -> String {
    render_latex_math_depth(input, 0)
}

fn render_latex_math_depth(input: &str, depth: usize) -> String {
    let mut s = input.trim();
    if depth >= MAX_MATH_DEPTH {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len());
    while let Some(ch) = s.chars().next() {
        match ch {
            '\\' => {
                let rest = &s[1..];
                let cmd_len = rest
                    .char_indices()
                    .take_while(|(_, c)| c.is_ascii_alphabetic())
                    .last()
                    .map(|(i, c)| i + c.len_utf8())
                    .unwrap_or_else(|| rest.chars().next().map_or(0, char::len_utf8));
                let cmd = &rest[..cmd_len];
                s = &rest[cmd_len..];
                match cmd {
                    "frac" | "dfrac" | "tfrac" | "cfrac" => {
                        let (num, after_num) = read_group(s);
                        let (den, after_den) = read_group(after_num);
                        s = after_den;
                        let n = render_latex_math_depth(num, depth + 1);
                        let d = render_latex_math_depth(den, depth + 1);
                        let wrap_n = n.contains([' ', '+', '-', '\u{2212}']);
                        let wrap_d = d.contains([' ', '+', '-', '\u{2212}']);
                        if wrap_n {
                            out.push('(');
                            out.push_str(&n);
                            out.push(')');
                        } else {
                            out.push_str(&n);
                        }
                        out.push('/');
                        if wrap_d {
                            out.push('(');
                            out.push_str(&d);
                            out.push(')');
                        } else {
                            out.push_str(&d);
                        }
                    }
                    "binom" | "dbinom" | "tbinom" => {
                        let (num, after_num) = read_group(s);
                        let (den, after_den) = read_group(after_num);
                        s = after_den;
                        let n = render_latex_math_depth(num, depth + 1);
                        let d = render_latex_math_depth(den, depth + 1);
                        out.push('(');
                        out.push_str(&n);
                        out.push_str(" choose ");
                        out.push_str(&d);
                        out.push(')');
                    }
                    "sqrt" => {
                        if let Some((idx, after_idx)) = skip_opt_bracket(s) {
                            s = after_idx;
                            let idx_text = render_latex_math_depth(idx, depth + 1);
                            if !idx_text.is_empty()
                                && idx_text.chars().all(|c| superscript_char(c).is_some())
                            {
                                for c in idx_text.chars() {
                                    out.push(superscript_char(c).unwrap());
                                }
                            } else if !idx_text.is_empty() {
                                out.push('(');
                                out.push_str(&idx_text);
                                out.push(')');
                            }
                        }
                        let (arg, after) = read_group(s);
                        s = after;
                        let inner = render_latex_math_depth(arg, depth + 1);
                        out.push('√');
                        if inner.chars().count() > 1 {
                            out.push('(');
                            out.push_str(&inner);
                            out.push(')');
                        } else {
                            out.push_str(&inner);
                        }
                    }
                    "mathbb" => {
                        let (arg, after) = read_group(s);
                        s = after;
                        for c in arg.chars() {
                            match c {
                                'R' => out.push('ℝ'),
                                'N' => out.push('ℕ'),
                                'Z' => out.push('ℤ'),
                                'Q' => out.push('ℚ'),
                                'C' => out.push('ℂ'),
                                'E' => out.push('𝔼'),
                                'P' => out.push('ℙ'),
                                'F' => out.push('𝔽'),
                                'H' => out.push('ℍ'),
                                'K' => out.push('𝕂'),
                                other => out.push(other),
                            }
                        }
                    }
                    "overline" | "bar" | "underline" | "hat" | "widehat" | "tilde"
                    | "widetilde" | "vec" | "overrightarrow" | "dot" | "ddot" | "overbrace"
                    | "underbrace" | "boldsymbol" | "bm" => {
                        let (arg, after) = read_group(s);
                        s = after;
                        out.push_str(&render_latex_math_depth(arg, depth + 1));
                    }
                    "overset" | "stackrel" | "underset" => {
                        let (lbl, after_lbl) = read_group(s);
                        let (base, after_base) = read_group(after_lbl);
                        s = after_base;
                        out.push_str(&render_latex_math_depth(base, depth + 1));
                        let _ = lbl;
                    }
                    "text" | "mathrm" | "mathbf" | "mathit" | "operatorname" | "mathsf"
                    | "mathtt" | "texttt" => {
                        let (arg, after) = read_group(s);
                        s = after;
                        out.push_str(arg);
                    }
                    "left" | "right" => {
                        if let Some(after_dot) = s.trim_start().strip_prefix('.') {
                            s = after_dot;
                        }
                    }
                    "mathcal" => {
                        let (arg, after) = read_group(s);
                        s = after;
                        out.push_str(&layout::parse::sym::map_mathcal(arg));
                    }
                    "color" => s = read_group(s).1,
                    "textcolor" => {
                        let (body, after) = read_group(read_group(s).1);
                        s = after;
                        out.push_str(&render_latex_math_depth(body, depth + 1));
                    }
                    ":" | ">" => out.push(' '),
                    c if is_delim_prefix_cmd(c) => {}
                    "limits" | "nolimits" | "displaystyle" | "textstyle" | "scriptstyle"
                    | "scriptscriptstyle" => {}
                    "" => out.push('\\'),
                    "\\" => out.push('\n'),
                    _ => {
                        if let Some(sym) = latex_symbol(cmd) {
                            out.push_str(sym);
                        } else if layout::parse::sym::is_upright_fn(cmd) {
                            out.push_str(cmd);
                        } else if cmd.bytes().all(|b| b.is_ascii_alphabetic()) {
                            out.push('\\');
                            out.push_str(cmd);
                        } else {
                            out.push_str(cmd);
                        }
                    }
                }
            }
            '^' => {
                let (arg, after) = read_group(&s[1..]);
                s = after;
                let rendered = render_latex_math_depth(arg, depth + 1);
                if rendered.chars().all(|c| superscript_char(c).is_some()) {
                    for c in rendered.chars() {
                        out.push(superscript_char(c).unwrap());
                    }
                } else {
                    out.push('^');
                    out.push('(');
                    out.push_str(&rendered);
                    out.push(')');
                }
            }
            '_' => {
                let (arg, after) = read_group(&s[1..]);
                s = after;
                let rendered = render_latex_math_depth(arg, depth + 1);
                if rendered.chars().all(|c| subscript_char(c).is_some()) {
                    for c in rendered.chars() {
                        out.push(subscript_char(c).unwrap());
                    }
                } else {
                    out.push('_');
                    out.push('(');
                    out.push_str(&rendered);
                    out.push(')');
                }
            }
            '{' | '}' => {
                s = &s[1..];
            }
            '-' => {
                out.push('−');
                s = &s[1..];
            }
            other => {
                out.push(other);
                s = &s[other.len_utf8()..];
            }
        }
    }
    out
}

/// Find closing single `$` for inline LaTeX math (excluding currency like `$100`).
pub fn split_inline_math(s: &str) -> Option<(&str, &str)> {
    let rest = s.strip_prefix('$')?;
    if rest.starts_with('$') || rest.starts_with(char::is_whitespace) || rest.is_empty() {
        return None;
    }
    let bytes = rest.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if bytes[i] == b'$' {
            if i == 0 {
                return None;
            }
            let inner = &rest[..i];
            if inner.ends_with(char::is_whitespace) {
                return None;
            }
            let tail = &rest[i + 1..];
            // Currency guard: "$5 and $10" should not parse "5 and " as math if inner starts with digit and next is digit.
            if tail.starts_with(|c: char| c.is_ascii_digit()) {
                return None;
            }
            return Some((inner, tail));
        }
        if bytes[i] == b'\n' {
            return None;
        }
        i += 1;
    }
    None
}

#[path = "math_layout.rs"]
mod layout;

pub(crate) use layout::{MATH_BLOCK_MARGINS, render_inline_math, render_math_block};
pub use layout::{MathNode, MathSpace, MathTextStyle, parse_latex_math};

#[cfg(test)]
mod tests {
    use super::{render_latex_math, split_inline_math};

    #[test]
    fn renders_symbols_scripts_and_structures() {
        assert_eq!(
            render_latex_math(r"\alpha + \beta \leq \infty"),
            "α + β ≤ ∞"
        );
        assert_eq!(
            render_latex_math("x^2 + x^{n+1} - a_i + a_{i+1}"),
            "x² + xⁿ⁺¹ − aᵢ + aᵢ₊₁"
        );
        assert_eq!(render_latex_math(r"x^{\alpha}_z"), "x^(α)_(z)");
        assert_eq!(
            render_latex_math(r"\frac{a+b}{c} = \frac{1}{2}"),
            "(a+b)/c = 1/2"
        );
        assert_eq!(render_latex_math(r"\sqrt{x} + \sqrt{x+1}"), "√x + √(x+1)");
        assert_eq!(render_latex_math(r"\mathbb{RNZQC}"), "ℝℕℤℚℂ");
        assert_eq!(
            render_latex_math(r"\text{hi}\\ \{ \% \$ \_ \# \}"),
            "hi\n { % $ _ # }"
        );
    }

    #[test]
    fn splits_inline_math_and_rejects_currency_or_invalid() {
        assert_eq!(split_inline_math("$x+1$ tail"), Some(("x+1", " tail")));
        assert_eq!(split_inline_math(r"$\$5$ ok"), Some((r"\$5", " ok")));
        assert_eq!(split_inline_math("$$x$$"), None);
        assert_eq!(split_inline_math("$ x$"), None);
        assert_eq!(split_inline_math("$x $"), None);
        assert_eq!(split_inline_math("$5 and $10"), None);
        assert_eq!(split_inline_math("$x\ny$"), None);
        assert_eq!(split_inline_math("$unclosed"), None);
        assert_eq!(split_inline_math("plain"), None);
    }

    #[test]
    fn wraps_fraction_operands_with_minus_and_unicode_minus() {
        assert_eq!(render_latex_math(r"\frac{a-b}{c}"), "(a\u{2212}b)/c");
        assert_eq!(render_latex_math(r"\frac{a}{b-c}"), "a/(b\u{2212}c)");
        assert_eq!(
            render_latex_math(r"\frac{a-b}{c-d}"),
            "(a\u{2212}b)/(c\u{2212}d)"
        );
        assert_eq!(render_latex_math("\\frac{a\u{2212}b}{c}"), "(a\u{2212}b)/c");
        assert_eq!(render_latex_math(r"\frac{\text{a-b}}{c}"), "(a-b)/c");
        assert_eq!(render_latex_math(r"\dfrac{a-b}{c}"), "(a\u{2212}b)/c");
        assert_eq!(render_latex_math(r"\tfrac{a}{b-c}"), "a/(b\u{2212}c)");
        assert_eq!(render_latex_math(r"\frac{a}{b}"), "a/b");
    }

    #[test]
    fn renders_minus_and_unicode_minus_in_super_and_subscripts() {
        assert_eq!(render_latex_math("x^{-1}"), "x\u{207b}\u{00b9}");
        assert_eq!(render_latex_math("a_{n-1}"), "a\u{2099}\u{208b}\u{2081}");
        assert_eq!(render_latex_math("x^{\u{2212}1}"), "x\u{207b}\u{00b9}");
        assert_eq!(
            render_latex_math("a_{n\u{2212}1}"),
            "a\u{2099}\u{208b}\u{2081}"
        );
        assert_eq!(render_latex_math(r"x^{\text{-1}}"), "x\u{207b}\u{00b9}");
        assert_eq!(render_latex_math("x^-"), "x\u{207b}");
        assert_eq!(render_latex_math("a_-"), "a\u{208b}");
        assert_eq!(render_latex_math("x^{-1} + a_{n-1}"), "x⁻¹ + aₙ₋₁");
    }

    #[test]
    fn read_group_ignores_escaped_braces_and_handles_escaped_backslashes_and_utf8() {
        assert_eq!(render_latex_math(r"\frac{a \} b}{c}"), "(a } b)/c");
        assert_eq!(render_latex_math(r"\frac{a \{ b}{c}"), "(a { b)/c");
        assert_eq!(render_latex_math(r"x^{a\}b}"), "x^(a}b)");
        assert_eq!(render_latex_math(r"\text{a \} b} + c"), r"a \} b + c");
        assert_eq!(render_latex_math(r"\frac{a\\}{b}"), "a\n/b");
        assert_eq!(render_latex_math(r"\frac{a\\\}}{b}"), "a\n}/b");
        assert_eq!(render_latex_math(r"\frac{\é}{2}"), "é/2");
        assert_eq!(render_latex_math(r"\frac{a\}"), "a}/");
        assert_eq!(split_inline_math(r"$\é$ tail"), Some((r"\é", " tail")));
    }

    #[test]
    fn unbraced_scripts_and_commands_read_full_command_and_arguments() {
        use super::{MathNode, MathTextStyle, parse_latex_math};

        assert_eq!(render_latex_math(r"\int_0^\infty e^{-t}"), "∫₀^(∞) e^(−t)");
        assert_eq!(render_latex_math(r"x^\alpha + x_\beta"), "x^(α) + x_(β)");
        assert_eq!(render_latex_math(r"x^\frac12"), "x^(1/2)");
        assert_eq!(render_latex_math(r"x^\mathbb R"), "x^(ℝ)");
        assert_eq!(render_latex_math(r"x^\sqrt x"), "x^(√x)");
        assert_eq!(render_latex_math(r"x^\text{hi}"), "x^(hi)");
        assert_eq!(render_latex_math(r"\frac12 + \sqrt2"), "1/2 + √2");
        assert_eq!(render_latex_math(r"\frac\alpha\beta"), "α/β");
        assert_eq!(render_latex_math(r"\sqrt\pi + \sqrt[3]{27}"), "√π + ³√(27)");
        assert_eq!(render_latex_math(r"\bar x + \bar\alpha"), "x + α");
        assert_eq!(render_latex_math(r"\left\{x\right\}"), "{x}");
        assert_eq!(render_latex_math(r"\left.x\right|_0^1"), "x|₀¹");
        assert_eq!(render_latex_math(r"\int\limits_0^\infty"), "∫₀^(∞)");
        assert_eq!(render_latex_math(r"\mathbb E"), "𝔼");
        assert_eq!(render_latex_math(r"\binom{n}{k}"), "(n choose k)");

        let ast = parse_latex_math(r"\int_0^\infty e^{-t}");
        let MathNode::Script { base, sub, sup, .. } = &ast[0] else {
            panic!("expected Script for integral, got {ast:?}");
        };
        assert_eq!(
            **base,
            MathNode::Text {
                text: "∫".into(),
                style: MathTextStyle::LargeOp
            }
        );
        assert_eq!(
            sup.as_deref(),
            Some(
                &[MathNode::Text {
                    text: "∞".into(),
                    style: MathTextStyle::Normal
                }][..]
            )
        );
        assert!(sub.is_some());
        assert_eq!(
            ast.len(),
            2,
            "must not leave trailing 'infty' letters: {ast:?}"
        );

        let frac_ast = parse_latex_math(r"x^\frac12");
        assert_eq!(frac_ast.len(), 1);
        let MathNode::Script { sup: Some(s), .. } = &frac_ast[0] else {
            panic!("expected Script: {frac_ast:?}");
        };
        assert!(matches!(s.as_slice(), [MathNode::Frac { .. }]), "{s:?}");

        let bb_ast = parse_latex_math(r"x^\mathbb R");
        assert_eq!(bb_ast.len(), 1);
        let MathNode::Script { sup: Some(s), .. } = &bb_ast[0] else {
            panic!("expected Script: {bb_ast:?}");
        };
        assert_eq!(
            s.as_slice(),
            [MathNode::Text {
                text: "ℝ".into(),
                style: MathTextStyle::Normal
            }]
        );

        let bar_ast = parse_latex_math(r"\bar\alpha");
        assert_eq!(bar_ast.len(), 1);
        let delim_ast = parse_latex_math(r"x^\left\{a\right\}");
        assert_eq!(delim_ast.len(), 1);
        let txt_ast = parse_latex_math(r"x^\text{hi}");
        assert_eq!(txt_ast.len(), 1);
        // Copy, search, and malformed unbraced/deep-recursion safety.
        assert!(render_latex_math(&r"\frac".repeat(64)).contains('/'));
        assert_eq!(render_latex_math(r"\frac\frac123"), "1/2/3");
        assert_eq!(render_latex_math(r"x^\"), r"x^(\)");
        assert_eq!(
            crate::selection_overlay::flatten_inline_plain(&crate::markdown::parse_inlines(
                r"$\int_0^\infty e^{-t}$"
            )),
            "∫₀^(∞) e^(−t)"
        );
    }
}
