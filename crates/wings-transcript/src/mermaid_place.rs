//! Gives every slot a coordinate and turns each edge into a drawable route.
//!
//! Lines run straight through a layer inside their own slot and only move sideways in the
//! empty zone between two layers, so a route never touches a box or label it does not own.

use super::graph::{Item, Kind, LOOP_W, Layered, edge_label_size, is_loop};
use super::layout::{
    EdgeRoute, GraphLayout, LayoutInput, LayoutRect, PathStep, estimate_text_width,
};
use super::model::{Deadline, DiagramError};
use super::shape::{END_PITCH, Side, attach_range, outline_point};

const MARGIN: f32 = 28.0;
const TITLE_SPACE: f32 = 36.0;
const GROUP_PAD: f32 = 16.0;
/// Strip above a container's content that holds its title when layers run sideways.
const TITLE_STRIP: f32 = 30.0;

struct Solver {
    x: Vec<f32>,
    /// `(from, to, distance)`: `x[to] >= x[from] + distance`.
    after: Vec<Vec<(usize, f32)>>,
    before: Vec<Vec<(usize, f32)>>,
    order: Vec<usize>,
    /// `(other, delta, weight)`: the slot would like to sit at `x[other] + delta`.
    pulls: Vec<Vec<(usize, f32, f32)>>,
    items: usize,
}

fn gap_between(a: &Item, b: &Item) -> f32 {
    let node = |i: &Item| matches!(i.kind, Kind::Node(_));
    match (a.kind, b.kind) {
        _ if node(a) && node(b) => 34.0,
        _ if node(a) || node(b) => 20.0,
        (Kind::Line | Kind::Port | Kind::Hold, Kind::Line | Kind::Port | Kind::Hold) => 8.0,
        _ => 12.0,
    }
}

impl Solver {
    fn new(
        g: &Layered,
        input: &LayoutInput<'_>,
        ends: &[(f32, f32)],
    ) -> Result<Self, DiagramError> {
        let items = g.items.len();
        let vars = items + g.paths.len() * 2;
        let (left, right) = (|c: usize| items + c * 2, |c: usize| items + c * 2 + 1);
        let lead = if input.direction.is_horizontal() {
            TITLE_STRIP
        } else {
            GROUP_PAD
        };
        let mut s = Self {
            x: vec![0.0; vars],
            after: vec![Vec::new(); vars],
            before: vec![Vec::new(); vars],
            order: Vec::with_capacity(vars),
            pulls: vec![Vec::new(); vars],
            items,
        };
        for c in 0..g.paths.len() {
            s.link(left(c), right(c), 40.0);
        }
        for row in &g.layers {
            let mut last: Option<usize> = None;
            for &i in row {
                let path: &[usize] = g.items[i].group.map_or(&[], |p| &g.paths[p]);
                let half = g.items[i].cross * 0.5;
                let open_from = last.map_or(0, |p| {
                    let other: &[usize] = g.items[p].group.map_or(&[], |p| &g.paths[p]);
                    path.iter().zip(other).take_while(|(a, b)| a == b).count()
                });
                // Close what the previous slot was inside of.
                let mut tail = last.map(|p| (p, g.items[p].cross * 0.5));
                if let Some(p) = last {
                    let other: &[usize] = g.items[p].group.map_or(&[], |p| &g.paths[p]);
                    for &c in other[open_from..].iter().rev() {
                        if let Some((v, d)) = tail {
                            s.link(v, right(c), d + GROUP_PAD);
                        }
                        tail = Some((right(c), 0.0));
                    }
                }
                // Open what this slot is inside of.
                let mut gap = last.map_or(0.0, |p| gap_between(&g.items[p], &g.items[i]));
                if last.is_some_and(|p| g.items[p].group != g.items[i].group) {
                    gap = 22.0;
                }
                for &c in &path[open_from..] {
                    if let Some((v, d)) = tail {
                        s.link(v, left(c), d + gap);
                    }
                    (tail, gap) = (Some((left(c), 0.0)), lead);
                }
                if let Some((v, d)) = tail {
                    s.link(v, i, d + gap + half);
                }
                last = Some(i);
            }
            if let Some(p) = last {
                let mut tail = (p, g.items[p].cross * 0.5);
                for &c in g.items[p]
                    .group
                    .map_or(&[][..], |p| &g.paths[p][..])
                    .iter()
                    .rev()
                {
                    s.link(tail.0, right(c), tail.1 + GROUP_PAD);
                    tail = (right(c), 0.0);
                }
            }
        }
        let mut waiting: Vec<usize> = s.before.iter().map(Vec::len).collect();
        let mut ready: Vec<usize> = (0..vars).filter(|&v| waiting[v] == 0).collect();
        while let Some(v) = ready.pop() {
            s.order.push(v);
            for &(t, _) in &s.after[v] {
                waiting[t] -= 1;
                if waiting[t] == 0 {
                    ready.push(t);
                }
            }
        }
        if s.order.len() != vars {
            return Err(DiagramError::Unsupported);
        }
        for (ci, chain) in g.chains.iter().enumerate() {
            let top = chain.items.len() - 1;
            for k in 0..top {
                let (a, b) = (chain.items[k], chain.items[k + 1]);
                let at = |i: usize, k: usize| {
                    g.items[i].line
                        + match k {
                            0 => ends[ci].0,
                            k if k == top => ends[ci].1,
                            _ => 0.0,
                        }
                };
                let (la, lb) = (at(a, k), at(b, k + 1));
                let node = |i: usize| matches!(g.items[i].kind, Kind::Node(_));
                let weight = match (node(a), node(b)) {
                    (true, true) => 1.0,
                    (false, false) => 6.0,
                    _ => 2.0,
                };
                s.pulls[a].push((b, lb - la, weight));
                s.pulls[b].push((a, la - lb, weight));
            }
        }
        Ok(s)
    }

    fn link(&mut self, a: usize, b: usize, d: f32) {
        self.after[a].push((b, d));
        self.before[b].push((a, d));
    }

    fn low(&self, v: usize, x: &[f32]) -> f32 {
        let floor = f32::NEG_INFINITY;
        self.before[v]
            .iter()
            .fold(floor, |m, &(o, d)| m.max(x[o] + d))
    }

    fn high(&self, v: usize, x: &[f32]) -> f32 {
        self.after[v]
            .iter()
            .fold(f32::INFINITY, |m, &(o, d)| m.min(x[o] - d))
    }

    /// Places everything as far left as it can go.
    fn seed(&mut self) {
        for k in 0..self.order.len() {
            let v = self.order[k];
            self.x[v] = self.low(v, &self.x).max(0.0);
        }
    }

    /// Moves every slot toward its neighbors, then back inside the spacing rules. The middle
    /// of a left-pushed and a right-pushed solution always satisfies them too.
    fn relax(&mut self) {
        let mut want = self.x.clone();
        for v in 0..self.x.len() {
            if v >= self.items {
                let leading = (v - self.items).is_multiple_of(2);
                let tight = if leading {
                    self.high(v, &self.x)
                } else {
                    self.low(v, &self.x)
                };
                if tight.is_finite() {
                    want[v] = tight;
                }
            } else if !self.pulls[v].is_empty() {
                let (mut sum, mut total) = (0.0, 0.0);
                for &(o, d, w) in &self.pulls[v] {
                    sum += (self.x[o] + d) * w;
                    total += w;
                }
                want[v] = sum / total;
            }
        }
        let mut a = want.clone();
        for &v in &self.order {
            a[v] = want[v].max(self.low(v, &a));
        }
        let mut b = want;
        for &v in self.order.iter().rev() {
            b[v] = b[v].min(self.high(v, &b));
        }
        for v in 0..self.x.len() {
            self.x[v] = (a[v] + b[v]) * 0.5;
        }
    }

    fn move_to(&mut self, v: usize, target: f32) {
        let (lo, hi) = (self.low(v, &self.x), self.high(v, &self.x));
        if lo <= hi {
            self.x[v] = target.max(lo).min(hi);
        }
    }

    /// Lets containers grow into free space, or shrinks them around their content.
    fn size_groups(&mut self, grow: bool) {
        for k in 0..self.order.len() {
            let v = if grow {
                self.order[k]
            } else {
                self.order[self.order.len() - 1 - k]
            };
            if v >= self.items && (v - self.items).is_multiple_of(2) {
                let to = if grow {
                    self.low(v, &self.x)
                } else {
                    self.high(v, &self.x)
                };
                self.x[v] = if to.is_finite() {
                    to
                } else {
                    self.x[v] - 240.0
                };
            }
        }
        for k in 0..self.order.len() {
            let v = if grow {
                self.order[self.order.len() - 1 - k]
            } else {
                self.order[k]
            };
            if v >= self.items && !(v - self.items).is_multiple_of(2) {
                let to = if grow {
                    self.high(v, &self.x)
                } else {
                    self.low(v, &self.x)
                };
                self.x[v] = if to.is_finite() {
                    to
                } else {
                    self.x[v] + 240.0
                };
            }
        }
    }

    /// Straightens lines: whole runs move to one column, nodes to their neighbors' median.
    fn straighten(&mut self, g: &Layered, ends: &[(f32, f32)]) {
        for v in 0..self.items {
            if !matches!(g.items[v].kind, Kind::Node(_)) || self.pulls[v].is_empty() {
                continue;
            }
            let mut spots: Vec<(f32, f32)> = self.pulls[v]
                .iter()
                .map(|&(o, d, w)| (self.x[o] + d, w))
                .collect();
            spots.sort_by(|a, b| a.0.total_cmp(&b.0));
            let half = spots.iter().map(|s| s.1).sum::<f32>() * 0.5;
            let mut seen = 0.0;
            for (at, w) in spots {
                seen += w;
                if seen >= half {
                    self.move_to(v, at);
                    break;
                }
            }
        }
        for (ci, chain) in g.chains.iter().enumerate() {
            let last = chain.items.len() - 1;
            let is_node = |i: usize| matches!(g.items[i].kind, Kind::Node(_));
            let from = usize::from(is_node(chain.items[0]));
            let to = if is_node(chain.items[last]) {
                last
            } else {
                last + 1
            };
            if from >= to {
                continue;
            }
            let run = &chain.items[from..to];
            let end = |i: usize, off: f32| self.x[i] + g.items[i].line + off;
            let a = end(chain.items[0], ends[ci].0);
            let b = end(chain.items[last], ends[ci].1);
            // Split the run only where no single column fits, so a line bends as rarely as
            // it can.
            let (mut from, mut column) = (0, a);
            while from < run.len() {
                let (mut lo, mut hi, mut to) = (f32::NEG_INFINITY, f32::INFINITY, from);
                while let Some(&i) = run.get(to) {
                    let l = lo.max(self.low(i, &self.x) + g.items[i].line);
                    let h = hi.min(self.high(i, &self.x) + g.items[i].line);
                    if l > h {
                        break;
                    }
                    (lo, hi, to) = (l, h, to + 1);
                }
                if to == from {
                    // Rounding left this slot no room of its own; it stays where it is.
                    from += 1;
                    continue;
                }
                let fits = |x: f32| (lo..=hi).contains(&x);
                column = if fits(column) {
                    column
                } else if to == run.len() && fits(b) {
                    b
                } else if from == 0 && to == run.len() {
                    ((a + b) * 0.5).max(lo).min(hi)
                } else {
                    column.max(lo).min(hi)
                };
                for &i in &run[from..to] {
                    self.x[i] = column - g.items[i].line;
                }
                from = to;
            }
        }
    }
}

/// Offsets from the node center where each chain leaves its first and enters its last node.
fn end_offsets(g: &Layered, input: &LayoutInput<'_>, sizes: &[(f32, f32)]) -> Vec<(f32, f32)> {
    let mut place = vec![0usize; g.items.len()];
    for row in &g.layers {
        for (p, &i) in row.iter().enumerate() {
            place[i] = p;
        }
    }
    let mut low: Vec<Vec<(usize, usize)>> = vec![Vec::new(); g.items.len()];
    let mut high = low.clone();
    for (ci, chain) in g.chains.iter().enumerate() {
        let last = chain.items.len() - 1;
        low[chain.items[0]].push((place[chain.items[1]], ci));
        high[chain.items[last]].push((place[chain.items[last - 1]], ci));
    }
    let mut out = vec![(0.0, 0.0); g.chains.len()];
    let horiz = input.direction.is_horizontal();
    for (i, item) in g.items.iter().enumerate() {
        let Kind::Node(n) = item.kind else { continue };
        let range = attach_range(input.shapes[n], sizes[n].0, sizes[n].1, horiz);
        for (list, is_low) in [(&mut low[i], true), (&mut high[i], false)] {
            list.sort_unstable();
            let count = list.len();
            if count < 2 {
                continue;
            }
            let pitch = END_PITCH.min(range * 2.0 / (count - 1) as f32);
            for (k, &(_, ci)) in list.iter().enumerate() {
                let off = (k as f32 - (count - 1) as f32 * 0.5) * pitch;
                if is_low {
                    out[ci].0 = off;
                } else {
                    out[ci].1 = off;
                }
            }
        }
    }
    out
}

/// Positions across layers: `(start, end)` of each layer, the zone after it where lines may
/// move sideways, and the extent of each container.
struct Bands {
    layer: Vec<(f32, f32)>,
    zone: Vec<(f32, f32)>,
    group: Vec<(f32, f32)>,
    total: f32,
}

fn bands(g: &Layered, input: &LayoutInput<'_>, lines: &dyn Fn(usize, usize) -> f32) -> Bands {
    let count = g.layers.len();
    let groups = g.paths.len();
    let horiz = input.direction.is_horizontal();
    let mut shift = vec![0.0f32; count];
    for (ci, chain) in g.chains.iter().enumerate() {
        for k in 0..chain.items.len() - 1 {
            let layer = g.items[chain.items[k]].layer;
            shift[layer] = shift[layer].max((lines(ci, k + 1) - lines(ci, k)).abs());
        }
    }
    let stub = |layer: usize| {
        let busy = g.layers[layer]
            .iter()
            .any(|&i| matches!(g.items[i].kind, Kind::Node(_) | Kind::Port));
        if busy { input.stub } else { 5.0 }
    };
    let mut inner_first: Vec<usize> = (0..groups).collect();
    inner_first.sort_by_key(|&c| std::cmp::Reverse(g.paths[c].len()));
    let mut lead = vec![0.0f32; groups];
    for &c in &inner_first {
        let inner = (0..groups)
            .filter(|&k| input.groups[k].parent == Some(c) && g.spans[k].0 == g.spans[c].0)
            .map(|k| lead[k])
            .fold(0.0, f32::max);
        lead[c] = inner + if horiz { GROUP_PAD } else { 8.0 };
    }
    let mut out = Bands {
        layer: Vec::with_capacity(count),
        zone: Vec::with_capacity(count),
        group: vec![(0.0, 0.0); groups],
        total: 0.0,
    };
    let mut at = 0.0f32;
    for layer in 0..count {
        let opening = (0..groups).filter(|&c| g.spans[c].0 == layer);
        let pad = opening.map(|c| lead[c]).fold(0.0, f32::max);
        if layer > 0 {
            at += stub(layer);
        }
        at += pad;
        for c in 0..groups {
            if g.spans[c].0 == layer {
                out.group[c].0 = at - lead[c];
            }
        }
        let depth = g.layers[layer]
            .iter()
            .map(|&i| g.items[i].main)
            .fold(0.0, f32::max);
        out.layer.push((at, at + depth));
        at += depth;
        let mut end = at;
        for &c in &inner_first {
            if g.spans[c].1 != layer {
                continue;
            }
            let inner = (0..groups)
                .filter(|&k| input.groups[k].parent == Some(c) && g.spans[k].1 == layer)
                .map(|k| out.group[k].1)
                .fold(at, f32::max);
            let title = estimate_text_width(&input.groups[c].title, 12.0, false, true) + 24.0;
            let room = if horiz { out.group[c].0 + title } else { 0.0 };
            out.group[c].1 = (inner + GROUP_PAD).max(room);
            end = end.max(out.group[c].1);
        }
        at = end;
        out.total = at;
        if layer + 1 < count {
            at += stub(layer);
            let zone = (20.0 + shift[layer] * 0.12).min(72.0);
            out.zone.push((at, at + zone));
            at += zone;
        }
    }
    out
}

/// Assigns coordinates and routes for an ordered graph.
pub(super) fn place(
    g: &Layered,
    input: &LayoutInput<'_>,
    sizes: &[(f32, f32)],
    deadline: &mut Deadline,
) -> Result<GraphLayout, DiagramError> {
    let ends = end_offsets(g, input, sizes);
    let mut s = Solver::new(g, input, &ends)?;
    s.seed();
    for _ in 0..48 {
        deadline.check_now()?;
        s.relax();
    }
    for round in 0..8 {
        deadline.check_now()?;
        s.size_groups(round % 2 == 0);
        s.straighten(g, &ends);
    }
    s.size_groups(false);

    let line_at = |ci: usize, k: usize| {
        let chain = &g.chains[ci].items;
        let off = match k {
            0 => ends[ci].0,
            k if k == chain.len() - 1 => ends[ci].1,
            _ => 0.0,
        };
        s.x[chain[k]] + g.items[chain[k]].line + off
    };
    let bands = bands(g, input, &line_at);

    let group_cross = |c: usize| (s.x[s.items + c * 2], s.x[s.items + c * 2 + 1]);
    let (mut lo, mut hi) = (f32::INFINITY, f32::NEG_INFINITY);
    for (i, item) in g.items.iter().enumerate() {
        lo = lo.min(s.x[i] - item.cross * 0.5);
        hi = hi.max(s.x[i] + item.cross * 0.5);
    }
    for c in 0..g.paths.len() {
        lo = lo.min(group_cross(c).0);
        hi = hi.max(group_cross(c).1);
    }
    let head = if input.title.is_some() {
        TITLE_SPACE
    } else {
        0.0
    };
    let horiz = input.direction.is_horizontal();
    let flipped = input.direction.is_reversed();
    let (inner_w, inner_h) = if horiz {
        (bands.total, hi - lo)
    } else {
        (hi - lo, bands.total)
    };
    let title_w = input
        .title
        .map_or(0.0, |t| estimate_text_width(t, 15.0, false, true));
    let width = (inner_w.max(title_w) + MARGIN * 2.0).max(180.0);
    let height = (inner_h + MARGIN * 2.0 + head).max(100.0);
    let left = (width - inner_w) * 0.5;
    let top = head + (height - head - inner_h) * 0.5;
    let map = |cross: f32, main: f32| {
        let main = if flipped { bands.total - main } else { main };
        if horiz {
            (left + main, top + cross - lo)
        } else {
            (left + cross - lo, top + main)
        }
    };
    let boxed = |cross: (f32, f32), main: (f32, f32)| {
        let (a, b) = (map(cross.0, main.0), map(cross.1, main.1));
        LayoutRect::new(
            a.0.min(b.0),
            a.1.min(b.1),
            (a.0 - b.0).abs(),
            (a.1 - b.1).abs(),
        )
    };
    let around = |cross: f32, main: f32, size: (f32, f32)| {
        let c = map(cross, main);
        LayoutRect::new(c.0 - size.0 * 0.5, c.1 - size.1 * 0.5, size.0, size.1)
    };
    let middle = |layer: usize| (bands.layer[layer].0 + bands.layer[layer].1) * 0.5;

    let nodes: Vec<LayoutRect> = g
        .node_item
        .iter()
        .enumerate()
        .map(|(n, &i)| {
            let item = &g.items[i];
            around(s.x[i] + item.line, middle(item.layer), sizes[n])
        })
        .collect();
    let groups: Vec<LayoutRect> = (0..g.paths.len())
        .map(|c| boxed(group_cross(c), bands.group[c]))
        .collect();
    let mut titles: Vec<LayoutRect> = groups
        .iter()
        .enumerate()
        .map(|(c, r)| {
            let w = estimate_text_width(&input.groups[c].title, 12.0, false, true);
            LayoutRect::new(r.x + 12.0, r.y + 7.0, w, 14.0)
        })
        .collect();
    for (i, item) in g.items.iter().enumerate() {
        if let Kind::Title(c) = item.kind {
            titles[c] = around(s.x[i], middle(item.layer), (item.cross - 4.0, 14.0));
        }
    }

    // Side of a node that faces the next layer, or the previous one.
    let side = |next: bool| match (horiz, next != flipped) {
        (false, true) => Side::Bottom,
        (false, false) => Side::Top,
        (true, true) => Side::Right,
        (true, false) => Side::Left,
    };
    let mut routes: Vec<Option<EdgeRoute>> = vec![None; input.edges.len()];
    for (ci, chain) in g.chains.iter().enumerate() {
        deadline.check()?;
        let last = chain.items.len() - 1;
        let tip = |k: usize| {
            let item = &g.items[chain.items[k]];
            let next = k == 0;
            match item.kind {
                Kind::Node(n) => {
                    let off = if next { ends[ci].0 } else { ends[ci].1 };
                    outline_point(nodes[n], input.shapes[n], side(next), off)
                }
                _ => {
                    let c = item.group.unwrap_or(0);
                    let span = bands.group[c];
                    map(line_at(ci, k), if next { span.1 } else { span.0 })
                }
            }
        };
        let mut steps = Vec::with_capacity(last * 2 + 1);
        let (mut label, mut low_text, mut high_text) = (None, None, None);
        for k in 0..last {
            let layer = g.items[chain.items[k]].layer;
            let (a, b) = (line_at(ci, k), line_at(ci, k + 1));
            let (from, to) = bands.zone[layer];
            if (a - b).abs() > 0.4 {
                steps.push(PathStep::Line(map(a, from)));
                let mid = (from + to) * 0.5;
                steps.push(PathStep::Curve(map(a, mid), map(b, mid), map(b, to)));
            }
            let item = &g.items[chain.items[k + 1]];
            let center = (s.x[chain.items[k + 1]], middle(item.layer));
            let real = if horiz {
                (item.main, item.cross)
            } else {
                (item.cross, item.main)
            };
            match item.kind {
                Kind::Label => label = Some(around(center.0, center.1, real)),
                Kind::EndLabel(low) => {
                    let r = around(center.0, center.1, real);
                    let text = if horiz {
                        LayoutRect::new(r.x, r.y, r.w, 14.0)
                    } else {
                        LayoutRect::new(r.x + 12.0, r.y, r.w - 16.0, r.h)
                    };
                    *(if low { &mut low_text } else { &mut high_text }) = Some(text);
                }
                _ => {}
            }
        }
        let finish = tip(last);
        steps.push(PathStep::Line(finish));
        let mut route = EdgeRoute {
            start: tip(0),
            steps,
            label,
            from_text: low_text,
            to_text: high_text,
        };
        if g.reversed[chain.edge] {
            route = route.reversed();
        }
        routes[chain.edge] = Some(route);
    }

    // Lines from a node back to itself share the free slot beside it.
    let mut total = vec![0usize; nodes.len()];
    let loops = || {
        input
            .edges
            .iter()
            .enumerate()
            .filter(|(_, e)| is_loop(e) && e.style != super::model::LineStyle::Invisible)
    };
    for (_, e) in loops() {
        total[e.from] += 1;
    }
    let mut used = vec![0usize; nodes.len()];
    for (ei, e) in loops() {
        let r = nodes[e.from];
        let (extent, at) = (if horiz { r.w } else { r.h }, used[e.from] as f32 + 0.5);
        used[e.from] += 1;
        let mid = extent * (at / total[e.from] as f32 - 0.5);
        let half = 7.0;
        let on = if horiz { Side::Bottom } else { Side::Right };
        let start = outline_point(r, input.shapes[e.from], on, mid - half);
        let end = outline_point(r, input.shapes[e.from], on, mid + half);
        let out = LOOP_W - 6.0;
        let bend = |p: (f32, f32), by: f32| {
            if horiz {
                (p.0 + by, r.bottom() + out)
            } else {
                (r.right() + out, p.1 + by)
            }
        };
        let label = e.label.as_deref().map(|l| {
            let (w, h) = edge_label_size(l);
            let away = out * 0.75 + 4.0;
            if horiz {
                LayoutRect::new(r.cx() + mid - w * 0.5, r.bottom() + away, w, h)
            } else {
                LayoutRect::new(r.right() + away, r.cy() + mid - h * 0.5, w, h)
            }
        });
        routes[ei] = Some(EdgeRoute {
            start,
            steps: vec![PathStep::Curve(bend(start, -10.0), bend(end, 10.0), end)],
            label,
            from_text: None,
            to_text: None,
        });
    }
    Ok(GraphLayout {
        width,
        height,
        nodes,
        subgraphs: groups,
        titles,
        routes,
    })
}
