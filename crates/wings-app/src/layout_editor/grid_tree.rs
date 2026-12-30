//! Guillotine split-tree conversion and `SplitLayout` round-tripping for `GridLayout`.

use std::collections::{BTreeSet, HashSet};
use std::fmt::Write as _;

use serde_json::{Value, json};
use wings_shell::split_layout::SplitLayout;

use super::grid::{GridLayout, GridZone, MAX_ZONES, MULTIPLIER, model_to_zones};

const MAX_DEPTH: usize = 16;
const WEIGHT_MIN: f64 = 1e-6;
const WEIGHT_MAX: f64 = 1e6;

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum GridNode {
    Leaf,
    Row {
        weights: Vec<f64>,
        children: Vec<GridNode>,
    },
    Column {
        weights: Vec<f64>,
        children: Vec<GridNode>,
    },
}

impl GridNode {
    pub(crate) fn leaf_count(&self) -> usize {
        match self {
            Self::Leaf => 1,
            Self::Row { children, .. } | Self::Column { children, .. } => {
                children.iter().map(Self::leaf_count).sum()
            }
        }
    }

    pub(crate) fn to_json(&self) -> Value {
        match self {
            Self::Leaf => json!({ "kind": "leaf" }),
            Self::Row { weights, children } => json!({
                "kind": "row",
                "weights": weights,
                "children": children.iter().map(Self::to_json).collect::<Vec<_>>(),
            }),
            Self::Column { weights, children } => json!({
                "kind": "column",
                "weights": weights,
                "children": children.iter().map(Self::to_json).collect::<Vec<_>>(),
            }),
        }
    }

    pub(crate) fn from_json(value: &Value, depth: usize) -> Option<Self> {
        if depth > MAX_DEPTH {
            return None;
        }
        let obj = value.as_object()?;
        match obj.get("kind")?.as_str()? {
            "leaf" => Some(Self::Leaf),
            kind @ ("row" | "column") => {
                let raw_w = obj.get("weights")?.as_array()?;
                let raw_c = obj.get("children")?.as_array()?;
                if raw_w.is_empty() || raw_w.len() != raw_c.len() || raw_w.len() > MAX_ZONES {
                    return None;
                }
                let mut weights = Vec::with_capacity(raw_w.len());
                for item in raw_w {
                    let w = item.as_f64()?;
                    if !w.is_finite() || !(WEIGHT_MIN..=WEIGHT_MAX).contains(&w) {
                        return None;
                    }
                    weights.push(w);
                }
                let mut children = Vec::with_capacity(raw_c.len());
                for item in raw_c {
                    children.push(Self::from_json(item, depth + 1)?);
                }
                if children.len() == 1 {
                    return children.into_iter().next();
                }
                Some(if kind == "row" {
                    Self::Row { weights, children }
                } else {
                    Self::Column { weights, children }
                })
            }
            _ => None,
        }
    }
}

fn guillotine(zones: &[GridZone], l: i32, t: i32, r: i32, b: i32) -> Option<GridNode> {
    if zones.len() == 1 {
        return Some(GridNode::Leaf);
    }
    let mut xs: Vec<i32> = zones
        .iter()
        .map(|z| z.right)
        .filter(|&x| x > l && x < r)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    xs.retain(|&x| zones.iter().all(|z| z.right <= x || z.left >= x));
    if !xs.is_empty() {
        let mut cuts = vec![l];
        cuts.extend(xs);
        cuts.push(r);
        let span = f64::from(r - l);
        let mut weights = Vec::with_capacity(cuts.len() - 1);
        let mut children = Vec::with_capacity(cuts.len() - 1);
        for seg in cuts.windows(2) {
            let sub: Vec<GridZone> = zones
                .iter()
                .filter(|z| z.left >= seg[0] && z.right <= seg[1])
                .cloned()
                .collect();
            weights.push(f64::from(seg[1] - seg[0]) / span);
            children.push(guillotine(&sub, seg[0], t, seg[1], b)?);
        }
        return Some(GridNode::Row { weights, children });
    }
    let mut ys: Vec<i32> = zones
        .iter()
        .map(|z| z.bottom)
        .filter(|&y| y > t && y < b)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    ys.retain(|&y| zones.iter().all(|z| z.bottom <= y || z.top >= y));
    if !ys.is_empty() {
        let mut cuts = vec![t];
        cuts.extend(ys);
        cuts.push(b);
        let span = f64::from(b - t);
        let mut weights = Vec::with_capacity(cuts.len() - 1);
        let mut children = Vec::with_capacity(cuts.len() - 1);
        for seg in cuts.windows(2) {
            let sub: Vec<GridZone> = zones
                .iter()
                .filter(|z| z.top >= seg[0] && z.bottom <= seg[1])
                .cloned()
                .collect();
            weights.push(f64::from(seg[1] - seg[0]) / span);
            children.push(guillotine(&sub, l, seg[0], r, seg[1])?);
        }
        return Some(GridNode::Column { weights, children });
    }
    None
}

pub(crate) fn grid_to_tree(model: &GridLayout) -> Option<GridNode> {
    let zones = model_to_zones(model)?;
    (!zones.is_empty()).then(|| guillotine(&zones, 0, 0, MULTIPLIER, MULTIPLIER))?
}

pub(crate) fn is_tree_expressible(model: &GridLayout) -> bool {
    grid_to_tree(model).is_some()
}

fn id_text(id: &str) -> String {
    let mut out = String::from("=");
    for byte in id.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':') {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02x}");
        }
    }
    out
}

fn prune_node(node: &GridNode, remaining: &mut usize) -> Option<GridNode> {
    match node {
        GridNode::Leaf => {
            if *remaining == 0 {
                None
            } else {
                *remaining -= 1;
                Some(GridNode::Leaf)
            }
        }
        GridNode::Row { weights, children } | GridNode::Column { weights, children } => {
            let is_row = matches!(node, GridNode::Row { .. });
            let mut next_w = Vec::new();
            let mut next_c = Vec::new();
            for (&w, c) in weights.iter().zip(children) {
                if let Some(kept) = prune_node(c, remaining) {
                    next_w.push(w);
                    next_c.push(kept);
                }
            }
            match next_c.len() {
                0 => None,
                1 => next_c.into_iter().next(),
                _ => {
                    let sum: f64 = next_w.iter().sum();
                    if sum > 0.0 {
                        for w in &mut next_w {
                            *w /= sum;
                        }
                    }
                    Some(if is_row {
                        GridNode::Row {
                            weights: next_w,
                            children: next_c,
                        }
                    } else {
                        GridNode::Column {
                            weights: next_w,
                            children: next_c,
                        }
                    })
                }
            }
        }
    }
}

fn emit_saved_node(node: &GridNode, buckets: &[Vec<String>], leaf: &mut usize, out: &mut String) {
    match node {
        GridNode::Leaf => {
            let idx = *leaf;
            *leaf += 1;
            let _ = write!(out, "tabs 0");
            for token in &buckets[idx] {
                let _ = write!(out, " {token}");
            }
            out.push('\n');
        }
        GridNode::Row { weights, children } | GridNode::Column { weights, children } => {
            let tag = if matches!(node, GridNode::Row { .. }) {
                "row"
            } else {
                "column"
            };
            let _ = write!(out, "{tag} {}", children.len());
            for w in weights {
                let _ = write!(out, " {w:.6}");
            }
            out.push('\n');
            for c in children {
                emit_saved_node(c, buckets, leaf, out);
            }
        }
    }
}

/// Converts a geometry-only grid tree into a valid [`SplitLayout`] holding every entry in `views`.
/// When there are fewer views than leaves, extra leaves are pruned; extra views stack in pane 0.
pub(crate) fn tree_to_split_layout(node: &GridNode, views: &[String]) -> Option<SplitLayout> {
    if views.is_empty() {
        return None;
    }
    let mut rem = views.len();
    let pruned = prune_node(node, &mut rem)?;
    let leaves = pruned.leaf_count();
    let mut buckets: Vec<Vec<String>> = vec![Vec::new(); leaves];
    buckets[0].push("*".into());
    for (i, v) in views.iter().enumerate().skip(1) {
        let tok = id_text(v);
        if i < leaves {
            buckets[i].push(tok);
        } else {
            buckets[0].push(tok);
        }
    }
    let mut text = format!("wings-splits 1\nmain {}\n", id_text(&views[0]));
    let mut leaf = 0;
    emit_saved_node(&pruned, &buckets, &mut leaf, &mut text);
    for v in views.iter().skip(1) {
        let _ = writeln!(text, "chat {} * end", id_text(v));
    }
    text.push_str("end\n");
    let live: HashSet<&str> = views.iter().map(String::as_str).collect();
    SplitLayout::restore(&text, |id| live.contains(id))
}

fn parse_saved_node(lines: &mut std::str::Lines<'_>, depth: usize) -> Option<GridNode> {
    if depth > MAX_DEPTH {
        return None;
    }
    let mut parts = lines.next()?.split_ascii_whitespace();
    match parts.next()? {
        "tabs" => Some(GridNode::Leaf),
        tag @ ("row" | "column") => {
            let count: usize = parts.next()?.parse().ok()?;
            if count == 0 || count > MAX_ZONES {
                return None;
            }
            let mut weights = Vec::with_capacity(count);
            for _ in 0..count {
                let w: f64 = parts.next()?.parse().ok()?;
                if !w.is_finite() || !(WEIGHT_MIN..=WEIGHT_MAX).contains(&w) {
                    return None;
                }
                weights.push(w);
            }
            let mut children = Vec::with_capacity(count);
            for _ in 0..count {
                children.push(parse_saved_node(lines, depth + 1)?);
            }
            Some(if tag == "row" {
                GridNode::Row { weights, children }
            } else {
                GridNode::Column { weights, children }
            })
        }
        _ => None,
    }
}

/// Extracts only split geometry from `SplitLayout::save()`, stripping all live chat IDs.
pub(crate) fn from_saved_splits(saved: &str) -> Option<GridNode> {
    let mut lines = saved.lines();
    if lines.next()?.trim() != "wings-splits 1" {
        return None;
    }
    if !lines.next()?.starts_with("main ") {
        return None;
    }
    let node = parse_saved_node(&mut lines, 0)?;
    (node.leaf_count() > 1).then_some(node)
}

/// Flattens a `GridNode` into normalized `(left, top, right, bottom)` boxes in `0.0..=1.0`.
pub(crate) fn node_boxes(node: Option<&GridNode>) -> Vec<(f32, f32, f32, f32)> {
    fn walk(n: &GridNode, l: f32, t: f32, w: f32, h: f32, out: &mut Vec<(f32, f32, f32, f32)>) {
        match n {
            GridNode::Leaf => out.push((l, t, l + w, t + h)),
            GridNode::Row { weights, children } => {
                let sum: f64 = weights.iter().sum::<f64>().max(1e-6);
                let mut x = l;
                for (&wt, c) in weights.iter().zip(children) {
                    let cw = w * (wt / sum) as f32;
                    walk(c, x, t, cw, h, out);
                    x += cw;
                }
            }
            GridNode::Column { weights, children } => {
                let sum: f64 = weights.iter().sum::<f64>().max(1e-6);
                let mut y = t;
                for (&wt, c) in weights.iter().zip(children) {
                    let ch = h * (wt / sum) as f32;
                    walk(c, l, y, w, ch, out);
                    y += ch;
                }
            }
        }
    }
    let mut out = Vec::new();
    match node {
        Some(n) => walk(n, 0.0, 0.0, 1.0, 1.0, &mut out),
        None => out.push((0.0, 0.0, 1.0, 1.0)),
    }
    out
}
