//! Symbol classification and Unicode alphabet helpers for the native LaTeX math parser.

use super::super::super::read_group;

const LIMIT_OPS: &[&str] = &[
    "sum",
    "prod",
    "coprod",
    "bigcup",
    "bigcap",
    "bigoplus",
    "bigotimes",
    "bigsqcup",
    "bigvee",
    "bigwedge",
    "lim",
    "limsup",
    "liminf",
    "max",
    "min",
    "sup",
    "inf",
];

const INTEGRAL_OPS: &[&str] = &["int", "iint", "iiint", "oint"];

const UPRIGHT_FNS: &[&str] = &[
    "sin", "cos", "tan", "cot", "sec", "csc", "arcsin", "arccos", "arctan", "sinh", "cosh", "tanh",
    "coth", "exp", "log", "ln", "lg", "det", "dim", "gcd", "hom", "ker", "deg", "arg", "Pr", "mod",
    "bmod", "pmod", "sgn", "rank", "tr", "lim", "limsup", "liminf", "max", "min", "sup", "inf",
];

const BINARY_OR_REL: &[&str] = &[
    "+", "−", "=", "<", ">", "≤", "≥", "≠", "≈", "≡", "∼", "≃", "≅", "∝", "≐", "∈", "∉", "⊂", "⊆",
    "⊃", "⊇", "⊊", "⊋", "→", "←", "↔", "⇒", "⇐", "⇔", "↦", "±", "∓", "×", "·", "÷", "∪", "∩", "∧",
    "∨", "⊕", "⊗", "⊖", "⊙", "∘", "∖", "∣", "∥", "⊥", "≪", "≫", "≺", "≻", "⪯", "⪰", "⊨", "⊢", "⊣",
];

const STYLE_NOOPS: &[&str] = &[
    "displaystyle",
    "textstyle",
    "scriptstyle",
    "scriptscriptstyle",
    "limits",
    "nolimits",
];

const SIZED_DELIMS: &[&str] = &[
    "big", "Big", "bigg", "Bigg", "bigl", "bigr", "Bigl", "Bigr", "biggl", "biggr", "Biggl",
    "Biggr", "middle", "right",
];

pub(super) fn is_limit_op(cmd: &str) -> bool {
    LIMIT_OPS.contains(&cmd)
}

pub(super) fn is_integral_op(cmd: &str) -> bool {
    INTEGRAL_OPS.contains(&cmd)
}

pub(in crate::math) fn is_upright_fn(cmd: &str) -> bool {
    UPRIGHT_FNS.contains(&cmd)
}

pub(super) fn is_binary_or_rel(sym: &str) -> bool {
    BINARY_OR_REL.contains(&sym)
}

pub(super) fn is_style_noop(cmd: &str) -> bool {
    STYLE_NOOPS.contains(&cmd)
}

pub(super) fn is_sized_delim(cmd: &str) -> bool {
    SIZED_DELIMS.contains(&cmd)
}

pub(super) fn map_mathbb(arg: &str) -> String {
    arg.chars()
        .map(|c| match c {
            'R' => 'ℝ',
            'N' => 'ℕ',
            'Z' => 'ℤ',
            'Q' => 'ℚ',
            'C' => 'ℂ',
            'E' => '𝔼',
            'P' => 'ℙ',
            'F' => '𝔽',
            'H' => 'ℍ',
            'K' => '𝕂',
            other => other,
        })
        .collect()
}

pub(in crate::math) fn map_mathcal(arg: &str) -> String {
    arg.chars()
        .map(|c| match c {
            'B' => 'ℬ',
            'E' => 'ℰ',
            'F' => 'ℱ',
            'H' => 'ℋ',
            'I' => 'ℐ',
            'L' => 'ℒ',
            'M' => 'ℳ',
            'R' => 'ℛ',
            'A'..='Z' => char::from_u32(0x1D49C + (c as u32 - 'A' as u32)).unwrap_or(c),
            other => other,
        })
        .collect()
}

pub(super) fn read_cmd(rest: &str) -> (&str, &str) {
    let len = rest
        .char_indices()
        .take_while(|(_, c)| c.is_ascii_alphabetic())
        .last()
        .map(|(i, c)| i + c.len_utf8())
        .unwrap_or_else(|| rest.chars().next().map_or(0, char::len_utf8));
    (&rest[..len], &rest[len..])
}

pub(super) fn read_opt_bracket(s: &str) -> Option<(&str, &str)> {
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

pub(super) fn read_delim(s: &str, lookup: fn(&str) -> Option<&'static str>) -> (String, &str) {
    let trimmed = s.trim_start();
    if let Some(rest) = trimmed.strip_prefix('\\') {
        let (cmd, after) = read_cmd(rest);
        let sym = match cmd {
            "." | "" => "",
            "{" => "{",
            "}" => "}",
            "|" => "‖",
            "backslash" => "\\",
            other => lookup(other).unwrap_or(other),
        };
        return (sym.to_owned(), after);
    }
    let Some(ch) = trimmed.chars().next() else {
        return (String::new(), "");
    };
    let after = &trimmed[ch.len_utf8()..];
    if ch == '.' {
        (String::new(), after)
    } else {
        (ch.to_string(), after)
    }
}

pub(super) fn skip_line_break_opt(s: &str) -> &str {
    let t = s.trim_start();
    read_opt_bracket(t).map_or(t, |(_, after)| after)
}

pub(super) fn read_env_body<'a>(s: &'a str, name: &str) -> (&'a str, &'a str) {
    let (mut i, mut depth) = (0usize, 1usize);
    let bytes = s.as_bytes();
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            let (cmd, after) = read_cmd(&s[i + 1..]);
            if matches!(cmd, "begin" | "end") {
                let (arg, tail) = read_group(after);
                if cmd == "begin" && arg.trim() == name {
                    depth += 1;
                } else if cmd == "end" && arg.trim() == name {
                    depth -= 1;
                    if depth == 0 {
                        return (&s[..i], tail);
                    }
                }
                i = s.len() - tail.len();
                continue;
            }
            i += 1 + cmd.len().max(1).min(bytes.len() - i - 1);
        } else {
            i += s[i..].chars().next().map_or(1, char::len_utf8);
        }
    }
    (s, "")
}

pub(super) fn split_top_level(body: &str, split_amp: bool) -> Vec<Vec<&str>> {
    let (mut rows, mut cur_row) = (Vec::new(), Vec::new());
    let (mut start, mut i, mut brace, mut env) = (0usize, 0usize, 0usize, 0usize);
    let bytes = body.as_bytes();
    while i < bytes.len() {
        match bytes[i] {
            b'{' => {
                brace += 1;
                i += 1;
            }
            b'}' => {
                brace = brace.saturating_sub(1);
                i += 1;
            }
            b'&' if split_amp && brace == 0 && env == 0 => {
                cur_row.push(body[start..i].trim());
                i += 1;
                start = i;
            }
            b'\\' => {
                let (cmd, after) = read_cmd(&body[i + 1..]);
                if cmd == "begin" {
                    let (_, tail) = read_group(after);
                    env += 1;
                    i = body.len() - tail.len();
                } else if cmd == "end" {
                    let (_, tail) = read_group(after);
                    env = env.saturating_sub(1);
                    i = body.len() - tail.len();
                } else if cmd == "\\" && brace == 0 && env == 0 {
                    cur_row.push(body[start..i].trim());
                    rows.push(cur_row);
                    cur_row = Vec::new();
                    let next = skip_line_break_opt(after);
                    start = body.len() - next.len();
                    i = start;
                } else {
                    i += 1 + cmd.len().max(1).min(bytes.len() - i - 1);
                }
            }
            _ => i += body[i..].chars().next().map_or(1, char::len_utf8),
        }
    }
    let tail = body[start..].trim();
    if !tail.is_empty() || !cur_row.is_empty() {
        cur_row.push(tail);
        rows.push(cur_row);
    }
    rows
}

pub(super) fn env_delims(name: &str) -> (&'static str, &'static str, bool, bool) {
    match name {
        "pmatrix" => ("(", ")", false, false),
        "bmatrix" => ("[", "]", false, false),
        "Bmatrix" => ("{", "}", false, false),
        "vmatrix" => ("|", "|", false, false),
        "Vmatrix" => ("‖", "‖", false, false),
        "cases" | "dcases" => ("{", "", true, false),
        "aligned" | "align" | "align*" | "gathered" | "gather" | "gather*" | "split" => {
            ("", "", true, false)
        }
        "array" => ("", "", false, true),
        _ => ("", "", false, false),
    }
}
