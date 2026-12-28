//! Turns nodes, containers and edges into ordered layers of boxes and line slots.
//!
//! Every node, edge label, end label, container title and passing line gets a slot of its
//! own in each layer it crosses, so nothing drawn later can sit on top of something else.
//! Containers are ranked as whole units: an edge leaves one only through its last layer and
//! enters one only through its first.

use std::collections::VecDeque;

use super::layout::{LayoutInput, TITLE_H, estimate_text_width, measure_label};
use super::model::{Deadline, DiagramError, FlowEdge, LineStyle, NodeShape};
use super::shape::grow_for_ends;

/// Upper bound on layer slots, so a dense graph cannot exhaust the time budget.
const MAX_ITEMS: usize = 12_000;
/// Slot width of a line passing through a layer.
pub(super) const LINE_W: f32 = 10.0;
/// Room beside a node for a line that loops back to it.
pub(super) const LOOP_W: f32 = 44.0;
/// Height one looping line needs.
pub(super) const LOOP_H: f32 = 34.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Kind {
    Node(usize),
    Line,
    Label,
    /// Text beside an edge end; `true` for the end in the lower layer.
    EndLabel(bool),
    Title(usize),
    /// Where an edge meets the border of a container.
    Port,
    /// Keeps a container's column open in a layer where it has nothing.
    Hold,
}

/// One slot in one layer. `cross` runs along the layer, `main` across layers.
#[derive(Clone, Debug)]
pub(super) struct Item {
    pub(super) kind: Kind,
    pub(super) layer: usize,
    pub(super) group: Option<usize>,
    pub(super) cross: f32,
    pub(super) main: f32,
    /// Offset from the slot center to the drawn line or node center.
    pub(super) line: f32,
}

/// The slots an edge passes through, from its lower to its higher layer.
#[derive(Clone, Debug)]
pub(super) struct Chain {
    pub(super) edge: usize,
    pub(super) items: Vec<usize>,
}

#[derive(Clone, Debug, Default)]
pub(super) struct Layered {
    pub(super) items: Vec<Item>,
    pub(super) layers: Vec<Vec<usize>>,
    pub(super) chains: Vec<Chain>,
    pub(super) reversed: Vec<bool>,
    /// First and last layer of every container.
    pub(super) spans: Vec<(usize, usize)>,
    /// Containers from outermost to innermost, for each container (itself last).
    pub(super) paths: Vec<Vec<usize>>,
    pub(super) node_item: Vec<usize>,
}

/// Returns `true` for an edge from a node to itself.
pub(super) fn is_loop(e: &FlowEdge) -> bool {
    e.from == e.to && e.from_group.is_none() && e.to_group.is_none()
}

fn group_paths(input: &LayoutInput<'_>) -> Vec<Vec<usize>> {
    (0..input.groups.len())
        .map(|start| {
            let mut path = vec![start];
            let mut cur = input.groups[start].parent;
            while let Some(p) = cur.filter(|_| path.len() <= input.groups.len()) {
                path.push(p);
                cur = input.groups[p].parent;
            }
            path.reverse();
            path
        })
        .collect()
}

struct Ranker<'a, 'b> {
    input: &'a LayoutInput<'b>,
    paths: &'a [Vec<usize>],
    reversed: Vec<bool>,
    rank: Vec<usize>,
    group_rank: Vec<(usize, usize)>,
}

impl Ranker<'_, '_> {
    /// Containers around an edge end, ending with the container itself if it is the end.
    fn end_path(&self, node: usize, group: Option<usize>) -> &[usize] {
        group
            .or(self.input.node_group[node])
            .map_or(&[], |g| &self.paths[g])
    }

    /// Ranks everything directly inside `level` and returns how many ranks it spans.
    fn rank_level(
        &mut self,
        level: Option<usize>,
        deadline: &mut Deadline,
    ) -> Result<usize, DiagramError> {
        let depth = level.map_or(0, |g| self.paths[g].len());
        let n = self.input.sizes.len();
        let mut units: Vec<usize> = (0..n)
            .filter(|&i| self.input.node_group[i] == level)
            .collect();
        for (g, sg) in self.input.groups.iter().enumerate() {
            if sg.parent == level {
                units.push(n + g);
            }
        }
        let mut height = vec![1usize; units.len()];
        for (u, &id) in units.iter().enumerate() {
            if id >= n {
                height[u] = self.rank_level(Some(id - n), deadline)?.max(1);
            }
        }
        let mut slot = vec![usize::MAX; n + self.input.groups.len()];
        for (u, &id) in units.iter().enumerate() {
            slot[id] = u;
        }
        // Lift each edge to the two units it joins at this level, reversing it when it would
        // close a cycle with the edges written before it.
        let mut succ: Vec<Vec<usize>> = vec![Vec::new(); units.len()];
        let mut pred: Vec<Vec<usize>> = vec![Vec::new(); units.len()];
        for (ei, e) in self.input.edges.iter().enumerate() {
            deadline.check_now()?;
            if is_loop(e) {
                continue;
            }
            let unit_of = |path: &[usize], node: usize, group: Option<usize>| {
                let above = depth == 0 || path.get(depth - 1).copied() == level;
                if !above {
                    None
                } else if let Some(&g) = path.get(depth) {
                    Some(n + g)
                } else {
                    group.is_none().then_some(node)
                }
            };
            let a = unit_of(self.end_path(e.from, e.from_group), e.from, e.from_group);
            let b = unit_of(self.end_path(e.to, e.to_group), e.to, e.to_group);
            let (Some(a), Some(b)) = (a, b) else {
                continue;
            };
            if a == b {
                continue;
            }
            let (a, b) = (slot[a], slot[b]);
            let back = reaches(&succ, b, a);
            self.reversed[ei] = back;
            let (lo, hi) = if back { (b, a) } else { (a, b) };
            if !succ[lo].contains(&hi) {
                succ[lo].push(hi);
                pred[hi].push(lo);
            }
        }
        // Wrap long rows of unconnected units into a grid.
        let alone: Vec<usize> = (0..units.len())
            .filter(|&u| succ[u].is_empty() && pred[u].is_empty())
            .collect();
        if alone.len() > 4 {
            let per_row = ((alone.len() as f32).sqrt() * 1.3).ceil() as usize;
            for pair in 0..alone.len().saturating_sub(per_row) {
                succ[alone[pair]].push(alone[pair + per_row]);
                pred[alone[pair + per_row]].push(alone[pair]);
            }
        }
        let mut waiting: Vec<usize> = pred.iter().map(Vec::len).collect();
        let mut queue: VecDeque<usize> = (0..units.len()).filter(|&u| waiting[u] == 0).collect();
        let mut at = vec![0usize; units.len()];
        let mut order = Vec::with_capacity(units.len());
        while let Some(u) = queue.pop_front() {
            order.push(u);
            for &v in &succ[u] {
                at[v] = at[v].max(at[u] + height[u]);
                waiting[v] -= 1;
                if waiting[v] == 0 {
                    queue.push_back(v);
                }
            }
        }
        if order.len() != units.len() {
            return Err(DiagramError::Unsupported);
        }
        // A unit nothing points at sits right above what it points to.
        for &u in order.iter().rev() {
            if pred[u].is_empty()
                && let Some(next) = succ[u].iter().map(|&v| at[v]).min()
            {
                at[u] = next - height[u];
            }
        }
        let total = (0..units.len())
            .map(|u| at[u] + height[u])
            .max()
            .unwrap_or(0);
        for (u, &id) in units.iter().enumerate() {
            if id < n {
                self.rank[id] = at[u];
            } else {
                self.shift_group(id - n, at[u]);
                self.group_rank[id - n] = (at[u], at[u] + height[u] - 1);
            }
        }
        Ok(total)
    }

    fn shift_group(&mut self, group: usize, by: usize) {
        for (i, g) in self.input.node_group.iter().enumerate() {
            if g.is_some_and(|g| self.paths[g].contains(&group)) {
                self.rank[i] += by;
            }
        }
        for g in 0..self.paths.len() {
            if g != group && self.paths[g].contains(&group) {
                self.group_rank[g].0 += by;
                self.group_rank[g].1 += by;
            }
        }
    }
}

fn reaches(succ: &[Vec<usize>], from: usize, to: usize) -> bool {
    let mut seen = vec![false; succ.len()];
    let mut stack = vec![from];
    while let Some(u) = stack.pop() {
        if u == to {
            return true;
        }
        if !std::mem::replace(&mut seen[u], true) {
            stack.extend(&succ[u]);
        }
    }
    false
}

/// Layers that belong to the gap before one rank, then the rank itself.
#[derive(Clone, Copy, Default)]
struct RankLayers {
    low_end: Option<usize>,
    label: Option<usize>,
    high_end: Option<usize>,
    nodes: usize,
}

/// Ranks the graph and gives every node, label, title and line its slots. Also returns node
/// sizes, grown where many lines meet one node.
pub(super) fn build(
    input: &LayoutInput<'_>,
    deadline: &mut Deadline,
) -> Result<(Layered, Vec<(f32, f32)>), DiagramError> {
    let n = input.sizes.len();
    let groups = input.groups.len();
    let paths = group_paths(input);
    let mut ranker = Ranker {
        input,
        paths: &paths,
        reversed: vec![false; input.edges.len()],
        rank: vec![0; n],
        group_rank: vec![(0, 0); groups],
    };
    let total = ranker.rank_level(None, deadline)?.max(1);
    let (rank, group_rank) = (ranker.rank, ranker.group_rank);
    let mut out = Layered {
        reversed: ranker.reversed,
        paths,
        node_item: vec![usize::MAX; n],
        ..Default::default()
    };

    let horiz = input.direction.is_horizontal();
    let flipped = input.direction.is_reversed();
    // Rank range between the two ends of each drawn edge.
    let ends: Vec<Option<(usize, usize)>> = input
        .edges
        .iter()
        .enumerate()
        .map(|(ei, e)| {
            if is_loop(e) || e.style == LineStyle::Invisible {
                return None;
            }
            let low = |node: usize, g: Option<usize>| g.map_or(rank[node], |g| group_rank[g].1);
            let high = |node: usize, g: Option<usize>| g.map_or(rank[node], |g| group_rank[g].0);
            Some(if out.reversed[ei] {
                (low(e.to, e.to_group), high(e.from, e.from_group))
            } else {
                (low(e.from, e.from_group), high(e.to, e.to_group))
            })
        })
        .collect();
    let end_texts = |ei: usize| {
        let e = &input.edges[ei];
        if out.reversed[ei] {
            (e.to_card.as_deref(), e.from_card.as_deref())
        } else {
            (e.from_card.as_deref(), e.to_card.as_deref())
        }
    };
    let label_gap = |lo: usize, hi: usize| lo + 1 + (hi - lo - 1) / 2;

    let mut need = vec![(false, false, false); total + 1];
    for (ei, span) in ends.iter().enumerate() {
        let Some((lo, hi)) = *span else { continue };
        if lo >= hi {
            return Err(DiagramError::Unsupported);
        }
        let (low_text, high_text) = end_texts(ei);
        need[lo + 1].0 |= low_text.is_some();
        need[label_gap(lo, hi)].1 |= input.edges[ei].label.is_some();
        need[hi].2 |= high_text.is_some();
    }
    // Titles stack above the first rank (or below the last one when the drawing is flipped).
    let title_rank = |g: usize| {
        if flipped {
            group_rank[g].1
        } else {
            group_rank[g].0
        }
    };
    let mut title_level = vec![0usize; groups];
    if !horiz {
        let mut inner_first: Vec<usize> = (0..groups).collect();
        inner_first.sort_by_key(|&g| std::cmp::Reverse(out.paths[g].len()));
        for &g in &inner_first {
            let below = (0..groups)
                .filter(|&c| input.groups[c].parent == Some(g) && title_rank(c) == title_rank(g))
                .map(|c| title_level[c])
                .max();
            title_level[g] = below.unwrap_or(0) + 1;
        }
    }
    let mut table = vec![RankLayers::default(); total];
    let mut count = 0usize;
    let mut take = |wanted: bool| {
        wanted.then(|| {
            count += 1;
            count - 1
        })
    };
    for (r, row) in table.iter_mut().enumerate() {
        row.low_end = take(need[r].0);
        row.label = take(need[r].1);
        row.high_end = take(need[r].2);
        let titles = (0..groups)
            .filter(|&g| title_rank(g) == r)
            .map(|g| title_level[g])
            .max()
            .unwrap_or(0);
        if !flipped {
            (0..titles).for_each(|_| {
                take(true);
            });
        }
        row.nodes = take(true).unwrap_or(0);
        if flipped {
            (0..titles).for_each(|_| {
                take(true);
            });
        }
    }
    out.layers = vec![Vec::new(); count];
    out.spans = (0..groups)
        .map(|g| {
            let (first, last) = (table[group_rank[g].0].nodes, table[group_rank[g].1].nodes);
            if flipped {
                (first, last + title_level[g])
            } else {
                (first - title_level[g], last)
            }
        })
        .collect();

    // Nodes.
    let mut loops: Vec<(f32, f32)> = vec![(0.0, 0.0); n];
    let mut line_ends: Vec<(usize, usize)> = vec![(0, 0); n];
    for (ei, e) in input.edges.iter().enumerate() {
        if e.style == LineStyle::Invisible {
            continue;
        }
        if is_loop(e) {
            let text = e.label.as_deref().map_or((0.0, 0.0), edge_label_size);
            let (side, along) = if horiz { (text.1, text.0) } else { text };
            loops[e.from].0 += LOOP_H.max(along + 8.0);
            loops[e.from].1 = loops[e.from].1.max(LOOP_W + side);
            continue;
        }
        let (lo, hi) = if out.reversed[ei] {
            ((e.to, e.to_group), (e.from, e.from_group))
        } else {
            ((e.from, e.from_group), (e.to, e.to_group))
        };
        line_ends[lo.0].0 += usize::from(lo.1.is_none());
        line_ends[hi.0].1 += usize::from(hi.1.is_none());
    }
    let mut sizes = input.sizes.to_vec();
    for i in 0..n {
        let ends = line_ends[i].0.max(line_ends[i].1);
        let (mut w, mut h) = grow_for_ends(input.shapes[i], sizes[i], ends, horiz);
        if horiz {
            w = w.max(loops[i].0);
        } else {
            h = h.max(loops[i].0);
        }
        if matches!(input.shapes[i], NodeShape::Circle | NodeShape::DoubleCircle) {
            (w, h) = (w.max(h), w.max(h));
        }
        sizes[i] = (w, h);
        let (cross, main) = if horiz { (h, w) } else { (w, h) };
        let extra = loops[i].1;
        let item = Item {
            kind: Kind::Node(i),
            layer: table[rank[i]].nodes,
            group: input.node_group[i],
            cross: cross + extra,
            main,
            line: -extra * 0.5,
        };
        out.node_item[i] = push(&mut out, item)?;
    }
    if !horiz {
        for g in 0..groups {
            let layer = if flipped {
                out.spans[g].1
            } else {
                out.spans[g].0
            };
            let width = estimate_text_width(&input.groups[g].title, 12.0, false, true);
            push(
                &mut out,
                Item {
                    kind: Kind::Title(g),
                    layer,
                    group: Some(g),
                    cross: width + 4.0,
                    main: TITLE_H,
                    line: 0.0,
                },
            )?;
        }
    }

    // Edges.
    for (ei, span) in ends.iter().enumerate() {
        deadline.check_now()?;
        let Some((lo, hi)) = *span else { continue };
        let e = &input.edges[ei];
        let mut lo_end = (e.from, e.from_group);
        let mut hi_end = (e.to, e.to_group);
        if out.reversed[ei] {
            std::mem::swap(&mut lo_end, &mut hi_end);
        }
        let texts = end_texts_owned(e, out.reversed[ei]);
        let label_at = e
            .label
            .as_ref()
            .and_then(|_| table[label_gap(lo, hi)].label);
        let low_at = texts.0.as_ref().and_then(|_| table[lo + 1].low_end);
        let high_at = texts.1.as_ref().and_then(|_| table[hi].high_end);
        let lo_path = path_of(&out, input, lo_end);
        let hi_path = path_of(&out, input, hi_end);
        let mut items = Vec::new();
        let first = match lo_end.1 {
            Some(g) => {
                let layer = out.spans[g].1;
                items.push(push(&mut out, line_item(Kind::Port, layer, Some(g)))?);
                layer
            }
            None => {
                items.push(out.node_item[lo_end.0]);
                table[rank[lo_end.0]].nodes
            }
        };
        let last = hi_end
            .1
            .map_or_else(|| table[rank[hi_end.0]].nodes, |g| out.spans[g].0);
        for layer in first + 1..last {
            let inside = |path: &[usize]| {
                path.iter()
                    .rev()
                    .copied()
                    .find(|&g| out.spans[g].0 <= layer && layer <= out.spans[g].1)
            };
            let (a, b) = (inside(&lo_path), inside(&hi_path));
            let deep = |g: Option<usize>| g.map_or(0, |g| out.paths[g].len());
            let group = if deep(a) >= deep(b) { a } else { b };
            let mut item = line_item(Kind::Line, layer, group);
            if label_at == Some(layer) {
                let (w, h) = edge_label_size(e.label.as_deref().unwrap_or(""));
                item.kind = Kind::Label;
                (item.cross, item.main) = if horiz { (h, w) } else { (w, h) };
            } else if low_at == Some(layer) || high_at == Some(layer) {
                let low = low_at == Some(layer);
                let text = if low { &texts.0 } else { &texts.1 };
                let w = estimate_text_width(text.as_deref().unwrap_or(""), 10.5, true, false);
                item.kind = Kind::EndLabel(low);
                // The text sits beside the line: to its right, or above it when horizontal.
                (item.cross, item.main) = if horiz {
                    (LINE_W + 14.0, w)
                } else {
                    (LINE_W + 6.0 + w, 14.0)
                };
                item.line = if horiz {
                    (item.cross - LINE_W) * 0.5
                } else {
                    (LINE_W - item.cross) * 0.5
                };
            }
            items.push(push(&mut out, item)?);
        }
        items.push(match hi_end.1 {
            Some(g) => push(&mut out, line_item(Kind::Port, last, Some(g)))?,
            None => out.node_item[hi_end.0],
        });
        out.chains.push(Chain { edge: ei, items });
    }

    // Keep every container's column open through its whole span.
    for g in 0..groups {
        for layer in out.spans[g].0..=out.spans[g].1 {
            let held = out.layers[layer].iter().any(|&i| {
                out.items[i]
                    .group
                    .is_some_and(|other| out.paths[other].contains(&g))
            });
            if !held {
                push(&mut out, line_item(Kind::Hold, layer, Some(g)))?;
            }
        }
    }
    Ok((out, sizes))
}

fn path_of(out: &Layered, input: &LayoutInput<'_>, end: (usize, Option<usize>)) -> Vec<usize> {
    end.1
        .or(input.node_group[end.0])
        .map_or_else(Vec::new, |g| out.paths[g].clone())
}

fn end_texts_owned(e: &FlowEdge, reversed: bool) -> (Option<String>, Option<String>) {
    if reversed {
        (e.to_card.clone(), e.from_card.clone())
    } else {
        (e.from_card.clone(), e.to_card.clone())
    }
}

const fn line_item(kind: Kind, layer: usize, group: Option<usize>) -> Item {
    Item {
        kind,
        layer,
        group,
        cross: LINE_W,
        main: 0.0,
        line: 0.0,
    }
}

fn push(out: &mut Layered, item: Item) -> Result<usize, DiagramError> {
    if out.items.len() >= MAX_ITEMS {
        return Err(DiagramError::TooManyEdges);
    }
    let id = out.items.len();
    out.layers[item.layer].push(id);
    out.items.push(item);
    Ok(id)
}

/// Size of the pill drawn behind an edge label.
pub(super) fn edge_label_size(label: &str) -> (f32, f32) {
    let (w, h) = measure_label(label, 11.5, 15.0, false, false);
    (w + 12.0, h + 6.0)
}
