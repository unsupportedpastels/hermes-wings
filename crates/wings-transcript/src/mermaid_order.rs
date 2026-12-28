//! Orders the slots inside each layer to keep crossings low.
//!
//! Containers keep one left-to-right order in every layer they share, and anything connected
//! alongside a container stays on one side of it, so no line has to cut through it.

use std::cmp::Ordering;

use super::graph::{Kind, Layered};
use super::model::{Deadline, DiagramError};

const SWEEPS: usize = 10;

struct Orderer<'a> {
    g: &'a mut Layered,
    /// Neighbors in the previous and next layer.
    prev: Vec<Vec<usize>>,
    next: Vec<Vec<usize>>,
    x: Vec<f32>,
    key: Vec<f32>,
    /// Position among sibling containers, valid in every layer.
    group_slot: Vec<f32>,
    /// Slot of each item among the containers of its own level.
    item_slot: Vec<f32>,
    /// Items that must stay together on one side of their sibling containers.
    clumps: Vec<Vec<usize>>,
}

/// Sorts every layer in place, keeping the arrangement with the fewest crossings.
pub(super) fn order(g: &mut Layered, deadline: &mut Deadline) -> Result<(), DiagramError> {
    let count = g.items.len();
    let mut prev = vec![Vec::new(); count];
    let mut next = vec![Vec::new(); count];
    for chain in &g.chains {
        for pair in chain.items.windows(2) {
            next[pair[0]].push(pair[1]);
            prev[pair[1]].push(pair[0]);
        }
    }
    let groups = g.paths.len();
    let clumps = find_clumps(g);
    let mut o = Orderer {
        g,
        prev,
        next,
        x: vec![0.0; count],
        key: vec![0.0; count],
        group_slot: vec![0.0; groups],
        item_slot: vec![0.0; count],
        clumps,
    };
    for layer in 0..o.g.layers.len() {
        o.pack(layer);
    }
    let mut best: Option<(u64, Vec<Vec<usize>>)> = None;
    for sweep in 0..SWEEPS {
        deadline.check_now()?;
        let down = sweep % 2 == 0;
        let layers = o.g.layers.len();
        o.place_groups(deadline)?;
        for step in 0..layers {
            let layer = if down { step } else { layers - 1 - step };
            for &i in &o.g.layers[layer].clone() {
                let near = if down { &o.prev[i] } else { &o.next[i] };
                o.key[i] = mean(near, &o.x).unwrap_or(o.x[i]);
            }
            o.sort_layer(layer);
            o.pack(layer);
        }
        let score = o.crossings();
        if best.as_ref().is_none_or(|(b, _)| score < *b) {
            best = Some((score, o.g.layers.clone()));
        }
        if score == 0 && sweep > 1 {
            break;
        }
    }
    if let Some((_, layers)) = best {
        o.g.layers = layers;
    }
    Ok(())
}

fn mean(of: &[usize], x: &[f32]) -> Option<f32> {
    (!of.is_empty()).then(|| of.iter().map(|&i| x[i]).sum::<f32>() / of.len() as f32)
}

fn root(parent: &mut [usize], mut i: usize) -> usize {
    while parent[i] != i {
        parent[i] = parent[parent[i]];
        i = parent[i];
    }
    i
}

/// Joins items of one level that are linked across two layers a sibling container also spans.
fn find_clumps(g: &Layered) -> Vec<Vec<usize>> {
    let mut parent: Vec<usize> = (0..g.items.len()).collect();
    for chain in &g.chains {
        for pair in chain.items.windows(2) {
            let (a, b) = (&g.items[pair[0]], &g.items[pair[1]]);
            if a.group != b.group {
                continue;
            }
            let depth = a.group.map_or(0, |p| g.paths[p].len());
            let beside = (0..g.paths.len()).any(|c| {
                g.paths[c].len() == depth + 1
                    && (depth == 0 || g.paths[c][depth - 1] == a.group.unwrap_or(0))
                    && g.spans[c].0 <= a.layer
                    && b.layer <= g.spans[c].1
            });
            if beside {
                let (ra, rb) = (root(&mut parent, pair[0]), root(&mut parent, pair[1]));
                parent[ra] = rb;
            }
        }
    }
    let mut sets: Vec<Vec<usize>> = vec![Vec::new(); g.items.len()];
    for i in 0..g.items.len() {
        let r = root(&mut parent, i);
        sets[r].push(i);
    }
    sets.retain(|s| !s.is_empty());
    sets
}

impl Orderer<'_> {
    /// Items inside container `c`, at any depth.
    fn is_inside(&self, item: usize, c: usize) -> bool {
        self.g.items[item]
            .group
            .is_some_and(|g| self.g.paths[g].contains(&c))
    }

    /// Sorts sibling containers by where they pull, then gives each clump a side.
    fn place_groups(&mut self, deadline: &Deadline) -> Result<(), DiagramError> {
        let groups = self.g.paths.len();
        if groups == 0 {
            return Ok(());
        }
        let mut pull = vec![(0.0f32, 0u32); groups];
        let mut own = vec![(0.0f32, 0u32); groups];
        for i in 0..self.g.items.len() {
            let Some(g) = self.g.items[i].group else {
                continue;
            };
            for d in 0..self.g.paths[g].len() {
                let c = self.g.paths[g][d];
                own[c].0 += self.x[i];
                own[c].1 += 1;
                for &o in self.prev[i].iter().chain(&self.next[i]) {
                    if !self.is_inside(o, c) {
                        pull[c].0 += self.x[o];
                        pull[c].1 += 1;
                    }
                }
            }
        }
        let center: Vec<f32> = (0..groups)
            .map(|c| {
                let (sum, n) = if pull[c].1 > 0 { pull[c] } else { own[c] };
                sum / n.max(1) as f32
            })
            .collect();
        let mut levels: Vec<Option<usize>> = vec![None];
        levels.extend((0..groups).map(Some));
        for level in levels {
            let mut kids: Vec<usize> = (0..groups)
                .filter(|&c| {
                    let p = &self.g.paths[c];
                    p.len().checked_sub(2).map(|d| p[d]) == level
                })
                .collect();
            if kids.is_empty() {
                continue;
            }
            kids.sort_by(|&a, &b| center[a].total_cmp(&center[b]).then(a.cmp(&b)));
            let mut best = self.settle(level, &kids, &center, deadline)?;
            // Swap neighbors while that frees a line from crossing a container.
            let mut tries = 0;
            while best > 0 && tries < 24 {
                let mut improved = false;
                for i in 0..kids.len().saturating_sub(1) {
                    kids.swap(i, i + 1);
                    let cost = self.settle(level, &kids, &center, deadline)?;
                    if cost < best {
                        best = cost;
                        improved = true;
                    } else {
                        kids.swap(i, i + 1);
                    }
                    tries += 1;
                }
                if !improved {
                    break;
                }
            }
            self.settle(level, &kids, &center, deadline)?;
        }
        Ok(())
    }

    /// Fixes container order `kids`, picks each clump's side, and counts forced crossings.
    fn settle(
        &mut self,
        level: Option<usize>,
        kids: &[usize],
        center: &[f32],
        deadline: &Deadline,
    ) -> Result<usize, DiagramError> {
        for (i, &c) in kids.iter().enumerate() {
            self.group_slot[c] = i as f32 + 0.5;
        }
        let depth = level.map_or(0, |g| self.g.paths[g].len());
        let mut total = 0;
        for clump in 0..self.clumps.len() {
            if self.g.items[self.clumps[clump][0]].group != level {
                continue;
            }
            let at = mean(&self.clumps[clump], &self.x).unwrap_or(0.0);
            let natural = kids.iter().filter(|&&c| center[c] < at).count();
            // Containers this clump links into, with the two layers the link joins.
            let mut links: Vec<(usize, usize, usize)> = Vec::new();
            for &i in &self.clumps[clump] {
                let layer = self.g.items[i].layer;
                let sides = [(&self.prev[i], layer), (&self.next[i], layer + 1)];
                for (near, upper) in sides {
                    for &o in near {
                        if let Some(g) = self.g.items[o].group
                            && let Some(&c) = self.g.paths[g].get(depth)
                            && kids.contains(&c)
                        {
                            links.push((c, upper.saturating_sub(1), upper));
                        }
                    }
                }
            }
            let (mut pick, mut low) = (natural, (usize::MAX, usize::MAX));
            for slot in 0..=kids.len() {
                deadline.check_now()?;
                let blocked: usize = links
                    .iter()
                    .map(|&(c, a, b)| {
                        let ends = (self.group_slot[c], slot as f32);
                        kids.iter()
                            .filter(|&&k| {
                                let s = self.group_slot[k];
                                k != c
                                    && s > ends.0.min(ends.1)
                                    && s < ends.0.max(ends.1)
                                    && self.g.spans[k].0 <= a
                                    && b <= self.g.spans[k].1
                            })
                            .count()
                    })
                    .sum();
                let cost = (blocked, slot.abs_diff(natural));
                if cost < low {
                    (pick, low) = (slot, cost);
                }
            }
            total += low.0;
            for i in 0..self.clumps[clump].len() {
                let item = self.clumps[clump][i];
                self.item_slot[item] = pick as f32;
            }
        }
        Ok(total)
    }

    /// Position of `item` at nesting `depth`: container slot, then its own pull.
    fn rank_at(&self, item: usize, depth: usize) -> (f32, f32) {
        let it = &self.g.items[item];
        let path: &[usize] = it.group.map_or(&[], |g| &self.g.paths[g]);
        match path.get(depth) {
            Some(&c) => (self.group_slot[c], 0.0),
            None if matches!(it.kind, Kind::Title(_)) => (-1.0, 0.0),
            None => (self.item_slot[item], self.key[item]),
        }
    }

    fn sort_layer(&mut self, layer: usize) {
        let mut row = std::mem::take(&mut self.g.layers[layer]);
        let deepest = self.g.paths.iter().map(Vec::len).max().unwrap_or(0);
        row.sort_by(|&a, &b| {
            for depth in 0..=deepest {
                let (ka, kb) = (self.rank_at(a, depth), self.rank_at(b, depth));
                let cmp = ka.0.total_cmp(&kb.0).then(ka.1.total_cmp(&kb.1));
                if cmp != Ordering::Equal {
                    return cmp;
                }
            }
            a.cmp(&b)
        });
        self.g.layers[layer] = row;
    }

    fn pack(&mut self, layer: usize) {
        let row = &self.g.layers[layer];
        let mut at = 0.0;
        for &i in row {
            let w = self.g.items[i].cross;
            self.x[i] = at + w * 0.5;
            at += w + 24.0;
        }
        let want = row.iter().map(|&i| self.key[i]).sum::<f32>() / row.len().max(1) as f32;
        let have = row.iter().map(|&i| self.x[i]).sum::<f32>() / row.len().max(1) as f32;
        for &i in row {
            self.x[i] += want - have;
        }
    }

    fn crossings(&self) -> u64 {
        let mut pos = vec![0usize; self.g.items.len()];
        for row in &self.g.layers {
            for (p, &i) in row.iter().enumerate() {
                pos[i] = p;
            }
        }
        let mut total = 0u64;
        for pair in self.g.layers.windows(2) {
            let mut seen = vec![0u64; pair[1].len() + 1];
            let mut count = 0u64;
            for &a in &pair[0] {
                let mut ends: Vec<usize> = self.next[a].iter().map(|&b| pos[b]).collect();
                ends.sort_unstable();
                for &e in &ends {
                    let (mut i, mut before) = (e + 1, 0);
                    while i > 0 {
                        before += seen[i];
                        i -= i.isolate_lowest_one();
                    }
                    total += count - before;
                }
                for &e in &ends {
                    let mut i = e + 1;
                    while i < seen.len() {
                        seen[i] += 1;
                        i += i.isolate_lowest_one();
                    }
                    count += 1;
                }
            }
        }
        total
    }
}
