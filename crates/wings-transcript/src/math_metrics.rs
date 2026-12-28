//! Exact KaTeX 0.19.1 `hmtx`/`glyf` layout metrics, symbol font routing, and
//! lightweight syntax validation backing `math_layout.rs`.

use super::parse::{MathNode, MathTextStyle};

pub(super) const KATEX_MAIN: &str = "KaTeX_Main";
pub(super) const KATEX_MATH: &str = "KaTeX_Math";
pub(super) const KATEX_AMS: &str = "KaTeX_AMS";
pub(super) const KATEX_SIZE1: &str = "KaTeX_Size1";
pub(super) const KATEX_SIZE2: &str = "KaTeX_Size2";
pub(super) const KATEX_SIZE3: &str = "KaTeX_Size3";
pub(super) const KATEX_SIZE4: &str = "KaTeX_Size4";

/// Exact `√` (`U+221A`) placement metrics in `em` from `hhea`/`glyf` of each KaTeX TTF:
/// `(font, line_h_em, top_gap_em, index_mr_em, index_mt_em)`.
/// `line_h_em = asc - desc` (zero half-leading); `top_gap_em = asc - yMax` so pulling the
/// glyph up by `top_gap_em` lands the top of the radical hook on `y = 0` beside `border_t_1`.
#[derive(Clone, Copy)]
pub(super) struct SqrtMetrics {
    pub(super) font: &'static str,
    pub(super) line_h_em: f32,
    pub(super) top_gap_em: f32,
    pub(super) index_mr_em: f32,
    pub(super) index_mt_em: f32,
}

pub(super) fn sqrt_metrics(tier: u8) -> SqrtMetrics {
    match tier {
        0 => SqrtMetrics {
            font: KATEX_MAIN,
            line_h_em: 1.175,
            top_gap_em: 0.103,
            index_mr_em: -0.44,
            index_mt_em: 0.18,
        },
        1 => SqrtMetrics {
            font: KATEX_SIZE1,
            line_h_em: 1.200,
            top_gap_em: 0.001,
            index_mr_em: -0.52,
            index_mt_em: 0.18,
        },
        2 => SqrtMetrics {
            font: KATEX_SIZE2,
            line_h_em: 2.222,
            top_gap_em: 0.210,
            index_mr_em: -0.52,
            index_mt_em: 0.56,
        },
        3 => SqrtMetrics {
            font: KATEX_SIZE3,
            line_h_em: 2.400,
            top_gap_em: 0.000,
            index_mr_em: -0.52,
            index_mt_em: 0.66,
        },
        _ => SqrtMetrics {
            font: KATEX_SIZE4,
            line_h_em: 3.000,
            top_gap_em: 0.000,
            index_mr_em: -0.52,
            index_mt_em: 0.96,
        },
    }
}

pub(super) fn katex_size_font(tier: u8) -> &'static str {
    match tier {
        0 => KATEX_MAIN,
        1 => KATEX_SIZE1,
        2 => KATEX_SIZE2,
        3 => KATEX_SIZE3,
        _ => KATEX_SIZE4,
    }
}

pub(super) fn is_integral_str(text: &str) -> bool {
    matches!(text, "∫" | "∬" | "∭" | "∮")
}

/// Symbols present in `KaTeX_AMS-Regular.ttf` but absent from `KaTeX_Main-Regular.ttf`.
pub(super) fn is_ams_symbol(text: &str) -> bool {
    matches!(text, "⊊" | "⊋" | "∴" | "∵" | "□")
}

/// Maps Unicode blackboard-bold capitals to ASCII letters for `KaTeX_AMS` rendering
/// (copy/search text still uses the Unicode symbol from `render_latex_math`).
pub(super) fn blackboard_ascii(text: &str) -> Option<&'static str> {
    match text {
        "ℂ" => Some("C"),
        "𝔼" => Some("E"),
        "𝔽" => Some("F"),
        "ℍ" => Some("H"),
        "𝕂" => Some("K"),
        "ℕ" => Some("N"),
        "ℙ" => Some("P"),
        "ℚ" => Some("Q"),
        "ℝ" => Some("R"),
        "ℤ" => Some("Z"),
        _ => None,
    }
}

pub(super) fn height_tier(nodes: &[MathNode], display: bool) -> u8 {
    nodes.iter().fold(0, |acc, n| {
        acc.max(match n {
            MathNode::Row(xs) | MathNode::Delim { body: xs, .. } => height_tier(xs, display),
            MathNode::Frac { .. } => 1,
            MathNode::Sqrt { radicand, .. } => height_tier(radicand, display).max(1),
            MathNode::Matrix { rows, .. } => u8::from(rows.len() >= 2) + 1,
            MathNode::Lines(ls) => u8::from(ls.len() >= 2) + 1,
            MathNode::Script {
                base,
                limits,
                sub,
                sup,
            } => {
                let stacked = display && *limits == Some(true) && (sub.is_some() || sup.is_some());
                height_tier(std::slice::from_ref(base), display).max(u8::from(stacked))
            }
            MathNode::OverUnder {
                base, over, under, ..
            } => height_tier(base, display).max(u8::from(over.is_some() || under.is_some())),
            MathNode::Text {
                style: MathTextStyle::LargeOp,
                ..
            } if display => 1,
            MathNode::Text { .. } | MathNode::Space(_) => 0,
        })
    })
}

pub(super) fn sqrt_tier(radicand: &[MathNode], base_tier: u8) -> u8 {
    let bump = radicand.iter().fold(0u8, |acc, n| {
        acc.max(match n {
            MathNode::Row(xs) | MathNode::Delim { body: xs, .. } => sqrt_tier(xs, 0),
            MathNode::Script { sup: Some(_), .. } => 1,
            MathNode::Frac { .. } => 2,
            _ => 0,
        })
    });
    base_tier.max(bump).min(4)
}

/// Detects structural TeX errors (unbalanced braces or unmatched `\begin`/`\end`) so callers can
/// mirror Desktop's `katex-memo.ts:147` muted-foreground raw-source fallback instead of silently
/// dropping braces or showing broken partial fractions while streaming.
pub(super) fn has_invalid_structure(input: &str) -> bool {
    let bytes = input.as_bytes();
    let (mut i, mut brace) = (0usize, 0i32);
    let mut envs: Vec<&str> = Vec::new();
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => {
                if i + 1 >= bytes.len() {
                    return true;
                }
                let rest = &input[i + 1..];
                let cmd_len = rest
                    .char_indices()
                    .take_while(|(_, c)| c.is_ascii_alphabetic())
                    .last()
                    .map(|(k, c)| k + c.len_utf8())
                    .unwrap_or_else(|| rest.chars().next().map_or(0, char::len_utf8));
                let cmd = &rest[..cmd_len];
                i += 1 + cmd_len;
                if matches!(cmd, "begin" | "end") {
                    let after = input[i..].trim_start();
                    let Some(inner) = after.strip_prefix('{') else {
                        return true;
                    };
                    let Some(close) = inner.find('}') else {
                        return true;
                    };
                    let name = inner[..close].trim();
                    if cmd == "begin" {
                        envs.push(name);
                    } else if envs.pop() != Some(name) {
                        return true;
                    }
                    i = input.len() - (inner.len() - close - 1);
                }
            }
            b'{' => {
                brace += 1;
                i += 1;
            }
            b'}' => {
                brace -= 1;
                if brace < 0 {
                    return true;
                }
                i += 1;
            }
            _ => i += input[i..].chars().next().map_or(1, char::len_utf8),
        }
    }
    brace != 0 || !envs.is_empty()
}
