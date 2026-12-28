//! Bounded pure-Rust LaTeX math AST parser backing native GPUI layout in `math_layout.rs`.

#[path = "math_symbols.rs"]
pub(in crate::math) mod sym;

use super::super::{MAX_MATH_DEPTH, latex_symbol, read_group, render_latex_math};

/// Upper bound on AST nodes emitted for one math expression.
pub const MAX_MATH_NODES: usize = 2048;
/// Upper bound on raw LaTeX bytes parsed into a structured AST.
pub const MAX_MATH_INPUT_BYTES: usize = 16 * 1024;

/// Typographic style for a leaf math text run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MathTextStyle {
    Normal,
    Italic,
    Bold,
    BoldItalic,
    Mono,
    LargeOp,
    Error,
}

/// Explicit horizontal math spacing token.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MathSpace {
    Thin,
    Medium,
    Thick,
    Quad,
    Qquad,
    NegThin,
}

/// Structured math layout node produced by [`parse_latex_math`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MathNode {
    Row(Vec<MathNode>),
    Text {
        text: String,
        style: MathTextStyle,
    },
    Space(MathSpace),
    Frac {
        num: Vec<MathNode>,
        den: Vec<MathNode>,
        display: Option<bool>,
        has_bar: bool,
    },
    Sqrt {
        index: Option<Vec<MathNode>>,
        radicand: Vec<MathNode>,
    },
    Script {
        base: Box<MathNode>,
        sub: Option<Vec<MathNode>>,
        sup: Option<Vec<MathNode>>,
        limits: Option<bool>,
    },
    OverUnder {
        base: Vec<MathNode>,
        over: Option<Vec<MathNode>>,
        under: Option<Vec<MathNode>>,
        over_bar: bool,
        under_bar: bool,
    },
    Delim {
        open: String,
        body: Vec<MathNode>,
        close: String,
    },
    Matrix {
        open: String,
        close: String,
        rows: Vec<Vec<Vec<MathNode>>>,
        align_left: bool,
    },
    Lines(Vec<Vec<MathNode>>),
}

fn plain(text: impl Into<String>) -> MathNode {
    MathNode::Text {
        text: text.into(),
        style: MathTextStyle::Normal,
    }
}

fn styled(text: impl Into<String>, style: MathTextStyle) -> MathNode {
    MathNode::Text {
        text: text.into(),
        style,
    }
}

/// Parses a LaTeX math string into a bounded [`MathNode`] tree for native GPUI layout.
pub fn parse_latex_math(input: &str) -> Vec<MathNode> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    if trimmed.len() > MAX_MATH_INPUT_BYTES {
        let mut end = MAX_MATH_INPUT_BYTES;
        while end > 0 && !trimmed.is_char_boundary(end) {
            end -= 1;
        }
        return vec![plain(render_latex_math(&trimmed[..end]))];
    }
    let mut parser = Parser {
        budget: MAX_MATH_NODES,
        exhausted: false,
        script_depth: 0,
    };
    let nodes = parser.parse_multiline(trimmed, 0);
    if parser.exhausted {
        return vec![plain(render_latex_math(trimmed))];
    }
    nodes
}

struct Parser {
    budget: usize,
    exhausted: bool,
    script_depth: usize,
}

impl Parser {
    fn parse_script_group(&mut self, input: &str, depth: usize) -> Vec<MathNode> {
        self.script_depth += 1;
        let nodes = self.parse_group(input, depth);
        self.script_depth -= 1;
        nodes
    }
    fn take(&mut self) -> bool {
        if self.exhausted || self.budget == 0 {
            self.exhausted = true;
            return false;
        }
        self.budget -= 1;
        true
    }

    fn consume(&mut self, n: usize) {
        if n > self.budget {
            self.budget = 0;
            self.exhausted = true;
        } else {
            self.budget -= n;
        }
    }

    fn push_binary_op(&mut self, out: &mut Vec<MathNode>, tok: String) {
        if self.script_depth > 0 {
            self.consume(1);
            out.push(plain(tok));
            return;
        }
        self.consume(2);
        out.push(MathNode::Space(MathSpace::Thin));
        out.push(plain(tok));
        out.push(MathNode::Space(MathSpace::Thin));
    }

    fn parse_multiline(&mut self, input: &str, depth: usize) -> Vec<MathNode> {
        let rows = sym::split_top_level(input, false);
        if rows.len() <= 1 {
            let line = rows.first().and_then(|r| r.first()).copied().unwrap_or("");
            return self.parse_seq(line, depth, false).0;
        }
        let mut lines = Vec::with_capacity(rows.len());
        for row in rows {
            if !self.take() {
                break;
            }
            let src = row.first().copied().unwrap_or("");
            lines.push(self.parse_seq(src, depth + 1, false).0);
            if self.exhausted {
                break;
            }
        }
        vec![MathNode::Lines(lines)]
    }

    fn parse_group(&mut self, input: &str, depth: usize) -> Vec<MathNode> {
        self.parse_seq(input.trim(), depth, false).0
    }

    fn push_atom<'a>(
        &mut self,
        out: &mut Vec<MathNode>,
        atom: MathNode,
        rest: &'a str,
        depth: usize,
        default_limits: bool,
    ) -> &'a str {
        let (wrapped, next) = self.attach_scripts(atom, rest, depth, default_limits);
        out.push(wrapped);
        next
    }

    fn parse_seq<'a>(
        &mut self,
        mut s: &'a str,
        depth: usize,
        stop_right: bool,
    ) -> (Vec<MathNode>, &'a str) {
        if self.exhausted {
            return (Vec::new(), "");
        }
        if depth >= MAX_MATH_DEPTH {
            let trimmed = s.trim();
            if trimmed.is_empty() || !self.take() {
                return (Vec::new(), "");
            }
            return (vec![plain(trimmed)], "");
        }
        let (mut out, mut prev_operand) = (Vec::new(), false);
        while let Some(ch) = s.chars().next() {
            if self.exhausted {
                return (Vec::new(), "");
            }
            if ch.is_whitespace() {
                s = &s[ch.len_utf8()..];
                continue;
            }
            if !self.take() {
                return (Vec::new(), "");
            }
            match ch {
                '\\' => {
                    let (cmd, after) = sym::read_cmd(&s[1..]);
                    if stop_right && cmd == "right" {
                        return (out, after);
                    }
                    s = self.handle_cmd(cmd, after, depth, &mut out, &mut prev_operand);
                }
                '^' | '_' | '\'' => {
                    s = self.push_atom(&mut out, plain(""), s, depth, false);
                    prev_operand = true;
                }
                '{' => {
                    let (inner, rest) = read_group(s);
                    let atom = MathNode::Row(self.parse_group(inner, depth + 1));
                    s = self.push_atom(&mut out, atom, rest, depth, false);
                    prev_operand = true;
                }
                '}' => s = &s[1..],
                '+' | '-' | '\u{2212}' | '=' | '<' | '>' => {
                    let tok = if ch == '-' {
                        "−".to_owned()
                    } else {
                        ch.to_string()
                    };
                    s = &s[ch.len_utf8()..];
                    if prev_operand {
                        self.push_binary_op(&mut out, tok);
                    } else {
                        out.push(plain(tok));
                    }
                    prev_operand = false;
                }
                ',' | ';' => {
                    s = &s[1..];
                    self.consume(1);
                    out.push(plain(ch.to_string()));
                    out.push(MathNode::Space(MathSpace::Thin));
                    prev_operand = false;
                }
                _ if ch.is_ascii_digit() || ch == '.' => {
                    let end = s
                        .char_indices()
                        .take_while(|(_, c)| c.is_ascii_digit() || *c == '.')
                        .last()
                        .map_or(ch.len_utf8(), |(i, c)| i + c.len_utf8());
                    s = self.push_atom(&mut out, plain(&s[..end]), &s[end..], depth, false);
                    prev_operand = true;
                }
                _ if ch.is_ascii_alphabetic() => {
                    let atom = styled(ch.to_string(), MathTextStyle::Italic);
                    s = self.push_atom(&mut out, atom, &s[1..], depth, false);
                    prev_operand = true;
                }
                _ => {
                    let closes = !matches!(ch, '(' | '[' | ':' | '!');
                    let atom = plain(ch.to_string());
                    s = self.push_atom(&mut out, atom, &s[ch.len_utf8()..], depth, false);
                    prev_operand = closes;
                }
            }
        }
        (out, "")
    }

    fn handle_cmd<'a>(
        &mut self,
        cmd: &str,
        s: &'a str,
        depth: usize,
        out: &mut Vec<MathNode>,
        prev_operand: &mut bool,
    ) -> &'a str {
        if let Some(sp) = match cmd {
            "," => Some(MathSpace::Thin),
            ":" | ">" => Some(MathSpace::Medium),
            ";" => Some(MathSpace::Thick),
            "quad" => Some(MathSpace::Quad),
            "qquad" => Some(MathSpace::Qquad),
            "!" => Some(MathSpace::NegThin),
            _ => None,
        } {
            out.push(MathNode::Space(sp));
            return s;
        }
        if sym::is_style_noop(cmd) {
            return s;
        }
        if cmd == "color" {
            return read_group(s).1;
        }
        if cmd == "textcolor" {
            let (body, rest) = read_group(read_group(s).1);
            out.extend(self.parse_group(body, depth + 1));
            *prev_operand = true;
            return rest;
        }
        if sym::is_sized_delim(cmd) {
            let (tok, rest) = sym::read_delim(s, latex_symbol);
            if !tok.is_empty() {
                *prev_operand = matches!(tok.as_str(), ")" | "]" | "}" | "⟩" | "⌋" | "⌉");
                out.push(plain(tok));
            }
            return rest;
        }
        if cmd == "\\" {
            out.push(MathNode::Space(MathSpace::Quad));
            *prev_operand = false;
            return sym::skip_line_break_opt(s);
        }
        if let Some((node, rest, is_lim, ends_op)) = self.parse_cmd_atom(cmd, s, depth) {
            *prev_operand = ends_op;
            return self.push_atom(out, node, rest, depth, is_lim);
        }
        let glyph = match cmd {
            "" => "\\",
            " " => " ",
            other => match latex_symbol(other) {
                Some(sym) => sym,
                None if !other.is_empty() && other.bytes().all(|b| b.is_ascii_alphabetic()) => {
                    *prev_operand = true;
                    return self.push_atom(
                        out,
                        styled(format!("\\{other}"), MathTextStyle::Error),
                        s,
                        depth,
                        false,
                    );
                }
                None => other,
            },
        };
        if sym::is_binary_or_rel(glyph) && *prev_operand {
            self.push_binary_op(out, glyph.to_owned());
            *prev_operand = false;
            return s;
        }
        *prev_operand = !sym::is_binary_or_rel(glyph) && !matches!(glyph, "{" | "⟨" | "⌊" | "⌈");
        // Lowercase Greek letters are italic in TeX/KaTeX (`KaTeX_Math-Italic`); uppercase stays upright.
        let is_lower_greek = glyph.chars().count() == 1
            && glyph.chars().next().is_some_and(|c| {
                matches!(
                    c,
                    '\u{03B1}'
                        ..='\u{03C9}'
                            | '\u{03D1}'
                            | '\u{03D5}'
                            | '\u{03D6}'
                            | '\u{03F0}'
                            | '\u{03F1}'
                            | '\u{03F5}'
                )
            });
        let node = if is_lower_greek {
            styled(glyph, MathTextStyle::Italic)
        } else {
            plain(glyph)
        };
        self.push_atom(out, node, s, depth, false)
    }

    fn parse_cmd_atom<'a>(
        &mut self,
        cmd: &str,
        s: &'a str,
        depth: usize,
    ) -> Option<(MathNode, &'a str, bool, bool)> {
        let next = depth + 1;
        let node = match cmd {
            "frac" | "dfrac" | "tfrac" | "cfrac" => {
                let (num, a) = read_group(s);
                let (den, b) = read_group(a);
                let display = match cmd {
                    "dfrac" | "cfrac" => Some(true),
                    "tfrac" => Some(false),
                    _ => None,
                };
                return Some((
                    MathNode::Frac {
                        num: self.parse_group(num, next),
                        den: self.parse_group(den, next),
                        display,
                        has_bar: true,
                    },
                    b,
                    false,
                    true,
                ));
            }
            "binom" | "dbinom" | "tbinom" => {
                let (num, a) = read_group(s);
                let (den, b) = read_group(a);
                let display = match cmd {
                    "dbinom" => Some(true),
                    "tbinom" => Some(false),
                    _ => None,
                };
                let frac = MathNode::Frac {
                    num: self.parse_group(num, next),
                    den: self.parse_group(den, next),
                    display,
                    has_bar: false,
                };
                return Some((
                    MathNode::Delim {
                        open: "(".into(),
                        body: vec![frac],
                        close: ")".into(),
                    },
                    b,
                    false,
                    true,
                ));
            }
            "sqrt" => {
                let (index, after_opt) = match sym::read_opt_bracket(s) {
                    Some((idx, rest)) => (Some(self.parse_script_group(idx, next)), rest),
                    None => (None, s),
                };
                let (arg, rest) = read_group(after_opt);
                return Some((
                    MathNode::Sqrt {
                        index,
                        radicand: self.parse_group(arg, next),
                    },
                    rest,
                    false,
                    true,
                ));
            }
            "left" => {
                let (open, after_open) = sym::read_delim(s, latex_symbol);
                let (body, after_right) = self.parse_seq(after_open, next, true);
                let (close, rest) = if after_right.is_empty() {
                    (String::new(), "")
                } else {
                    sym::read_delim(after_right, latex_symbol)
                };
                return Some((MathNode::Delim { open, body, close }, rest, false, true));
            }
            "begin" => {
                let (env_name, after_name) = read_group(s);
                let (body, rest) = sym::read_env_body(after_name, env_name.trim());
                let (open, close, align_left, has_colspec) = sym::env_delims(env_name.trim());
                let inner = if has_colspec {
                    read_group(body).1
                } else {
                    body
                };
                let mut rows = Vec::new();
                for r in sym::split_top_level(inner, true) {
                    if !self.take() {
                        break;
                    }
                    let mut cells = Vec::with_capacity(r.len());
                    for c in r {
                        if !self.take() {
                            break;
                        }
                        cells.push(self.parse_group(c, next));
                        if self.exhausted {
                            break;
                        }
                    }
                    if self.exhausted {
                        break;
                    }
                    rows.push(cells);
                }
                return Some((
                    MathNode::Matrix {
                        open: open.into(),
                        close: close.into(),
                        rows,
                        align_left,
                    },
                    rest,
                    false,
                    true,
                ));
            }
            "overline" | "bar" | "underline" => {
                let (arg, rest) = read_group(s);
                let over_bar = cmd != "underline";
                return Some((
                    MathNode::OverUnder {
                        base: self.parse_group(arg, next),
                        over: None,
                        under: None,
                        over_bar,
                        under_bar: !over_bar,
                    },
                    rest,
                    false,
                    true,
                ));
            }
            "hat" | "widehat" | "tilde" | "widetilde" | "vec" | "overrightarrow" | "dot"
            | "ddot" => {
                let mark = match cmd {
                    "hat" | "widehat" => "ˆ",
                    "tilde" | "widetilde" => "˜",
                    "vec" | "overrightarrow" => "→",
                    "dot" => "˙",
                    _ => "¨",
                };
                let (arg, rest) = read_group(s);
                return Some((
                    MathNode::OverUnder {
                        base: self.parse_group(arg, next),
                        over: Some(vec![plain(mark)]),
                        under: None,
                        over_bar: false,
                        under_bar: false,
                    },
                    rest,
                    false,
                    true,
                ));
            }
            "overset" | "stackrel" | "underset" => {
                let (lbl, a) = read_group(s);
                let (base, b) = read_group(a);
                let label = Some(self.parse_group(lbl, next));
                let is_over = cmd != "underset";
                return Some((
                    MathNode::OverUnder {
                        base: self.parse_group(base, next),
                        over: is_over.then(|| label.clone()).flatten(),
                        under: (!is_over).then_some(label).flatten(),
                        over_bar: false,
                        under_bar: false,
                    },
                    b,
                    false,
                    true,
                ));
            }
            "overbrace" | "underbrace" => {
                let (arg, rest) = read_group(s);
                let is_over = cmd == "overbrace";
                return Some((
                    MathNode::OverUnder {
                        base: self.parse_group(arg, next),
                        over: is_over.then(|| vec![plain("⏞")]),
                        under: (!is_over).then(|| vec![plain("⏟")]),
                        over_bar: false,
                        under_bar: false,
                    },
                    rest,
                    true,
                    true,
                ));
            }
            "text" | "mathrm" | "operatorname" | "mathsf" => plain(read_group(s).0),
            "mathbf" => styled(read_group(s).0, MathTextStyle::Bold),
            "mathit" => styled(read_group(s).0, MathTextStyle::Italic),
            "boldsymbol" | "bm" => styled(
                render_latex_math(read_group(s).0),
                MathTextStyle::BoldItalic,
            ),
            "mathtt" | "texttt" => styled(read_group(s).0, MathTextStyle::Mono),
            "mathbb" => plain(sym::map_mathbb(read_group(s).0)),
            "mathcal" => plain(sym::map_mathcal(read_group(s).0)),
            _ if sym::is_limit_op(cmd) || sym::is_integral_op(cmd) => {
                let glyph = latex_symbol(cmd).unwrap_or(cmd);
                let style = if sym::is_upright_fn(cmd) {
                    MathTextStyle::Normal
                } else {
                    MathTextStyle::LargeOp
                };
                return Some((styled(glyph, style), s, sym::is_limit_op(cmd), false));
            }
            _ if sym::is_upright_fn(cmd) => return Some((plain(cmd), s, false, false)),
            _ => return None,
        };
        Some((node, read_group(s).1, false, true))
    }

    fn attach_scripts<'a>(
        &mut self,
        base: MathNode,
        mut s: &'a str,
        depth: usize,
        default_limits: bool,
    ) -> (MathNode, &'a str) {
        let (mut sub, mut sup, mut limits) = (None, None, None);
        loop {
            if self.exhausted {
                break;
            }
            let trimmed = s.trim_start();
            if let Some(after) = trimmed.strip_prefix("\\limits")
                && !after.starts_with(|c: char| c.is_ascii_alphabetic())
            {
                limits = Some(true);
                s = after;
            } else if let Some(after) = trimmed.strip_prefix("\\nolimits")
                && !after.starts_with(|c: char| c.is_ascii_alphabetic())
            {
                limits = Some(false);
                s = after;
            } else if let Some(after) = trimmed.strip_prefix('\'') {
                if !self.take() {
                    break;
                }
                sup.get_or_insert_with(Vec::new).push(plain("′"));
                s = after;
            } else if let Some(after) = trimmed.strip_prefix('^') {
                if !self.take() {
                    break;
                }
                let (arg, rest) = read_group(after);
                let nodes = self.parse_script_group(arg, depth + 1);
                sup.get_or_insert_with(Vec::new).extend(nodes);
                s = rest;
            } else if let Some(after) = trimmed.strip_prefix('_') {
                if !self.take() {
                    break;
                }
                let (arg, rest) = read_group(after);
                let nodes = self.parse_script_group(arg, depth + 1);
                sub.get_or_insert_with(Vec::new).extend(nodes);
                s = rest;
            } else {
                break;
            }
        }
        if sub.is_none() && sup.is_none() {
            (base, s)
        } else {
            (
                MathNode::Script {
                    base: Box::new(base),
                    sub,
                    sup,
                    limits: limits.or(default_limits.then_some(true)),
                },
                s,
            )
        }
    }
}
