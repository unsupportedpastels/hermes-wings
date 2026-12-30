//! Rectangular grid model, templates, split/merge, and shared-edge resizers (0..=10_000 space).

use std::collections::{BTreeSet, HashMap, HashSet};

pub(crate) use super::grid_tree::{
    GridNode, from_saved_splits, grid_to_tree, is_tree_expressible, node_boxes,
    tree_to_split_layout,
};

pub(crate) const MULTIPLIER: i32 = 10_000;
pub(crate) const MIN_ZONE_SIZE: i32 = 500;
pub(crate) const SPLIT_SNAP: i32 = 50;
pub(crate) const MAX_ZONES: usize = 12;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Orientation {
    Horizontal,
    Vertical,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GridZone {
    pub(crate) index: usize,
    pub(crate) left: i32,
    pub(crate) top: i32,
    pub(crate) right: i32,
    pub(crate) bottom: i32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GridResizer {
    pub(crate) orientation: Orientation,
    pub(crate) negative: Vec<usize>,
    pub(crate) positive: Vec<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ResizerGeo {
    pub(crate) at: i32,
    pub(crate) from: i32,
    pub(crate) to: i32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GridLayout {
    pub(crate) rows: usize,
    pub(crate) columns: usize,
    pub(crate) row_percents: Vec<i32>,
    pub(crate) column_percents: Vec<i32>,
    pub(crate) cell_child_map: Vec<Vec<usize>>,
}

fn equal_parts(count: usize) -> Vec<i32> {
    let n = count.max(1) as i32;
    let base = MULTIPLIER / n;
    let rem = MULTIPLIER - base * n;
    (0..n).map(|i| base + i32::from(i == n / 2) * rem).collect()
}

pub(crate) fn init_columns(count: usize) -> GridLayout {
    let n = count.clamp(1, 8);
    GridLayout {
        rows: 1,
        columns: n,
        row_percents: vec![MULTIPLIER],
        column_percents: equal_parts(n),
        cell_child_map: vec![(0..n).collect()],
    }
}

pub(crate) fn init_rows(count: usize) -> GridLayout {
    let n = count.clamp(1, 8);
    GridLayout {
        rows: n,
        columns: 1,
        row_percents: equal_parts(n),
        column_percents: vec![MULTIPLIER],
        cell_child_map: (0..n).map(|r| vec![r]).collect(),
    }
}

pub(crate) fn init_grid(count: usize) -> GridLayout {
    let n = count.clamp(1, 8);
    if n <= 2 {
        return init_columns(n);
    }
    let cols = (n as f64).sqrt().ceil() as usize;
    let rows = n.div_ceil(cols);
    let mut map = vec![vec![0; cols]; rows];
    let mut next = 0;
    for (r, row) in map.iter_mut().enumerate() {
        for cell in row.iter_mut() {
            if r + 1 == rows && next >= n {
                *cell = n - 1;
            } else {
                *cell = next;
                next += 1;
            }
        }
    }
    let model = GridLayout {
        rows,
        columns: cols,
        row_percents: equal_parts(rows),
        column_percents: equal_parts(cols),
        cell_child_map: map,
    };
    normalize_zones(&model)
}

pub(crate) fn init_priority(count: usize) -> GridLayout {
    let n = count.clamp(1, 8);
    let weights = match n {
        1 => vec![MULTIPLIER],
        2 => vec![3500, 6500],
        3 => vec![2500, 5000, 2500],
        4 => vec![2000, 4000, 2000, 2000],
        _ => {
            let mut out = vec![1500; n];
            let rest: i32 = out.iter().sum();
            out[n / 2] += MULTIPLIER - rest;
            out
        }
    };
    GridLayout {
        rows: 1,
        columns: n,
        row_percents: vec![MULTIPLIER],
        column_percents: weights,
        cell_child_map: vec![(0..n).collect()],
    }
}

fn prefix(parts: &[i32]) -> Vec<i32> {
    let mut out = Vec::with_capacity(parts.len() + 1);
    let mut acc = 0;
    out.push(0);
    for &p in parts {
        acc += p;
        out.push(acc);
    }
    out
}

pub(crate) fn model_to_zones(model: &GridLayout) -> Option<Vec<GridZone>> {
    if model.rows == 0
        || model.columns == 0
        || model.row_percents.len() != model.rows
        || model.column_percents.len() != model.columns
        || model.cell_child_map.len() != model.rows
        || model.row_percents.iter().any(|&p| p <= 0)
        || model.column_percents.iter().any(|&p| p <= 0)
        || model.row_percents.iter().sum::<i32>() != MULTIPLIER
        || model.column_percents.iter().sum::<i32>() != MULTIPLIER
    {
        return None;
    }
    let ys = prefix(&model.row_percents);
    let xs = prefix(&model.column_percents);
    let mut bounds: HashMap<usize, (usize, usize, usize, usize, usize)> = HashMap::new();
    for (r, row) in model.cell_child_map.iter().enumerate() {
        if row.len() != model.columns {
            return None;
        }
        for (c, &z) in row.iter().enumerate() {
            bounds
                .entry(z)
                .and_modify(|b| {
                    b.0 = b.0.min(r);
                    b.1 = b.1.min(c);
                    b.2 = b.2.max(r);
                    b.3 = b.3.max(c);
                    b.4 += 1;
                })
                .or_insert((r, c, r, c, 1));
        }
    }
    let mut out = Vec::with_capacity(bounds.len());
    for (index, (r0, c0, r1, c1, area)) in bounds {
        if area != (r1 - r0 + 1) * (c1 - c0 + 1) {
            return None;
        }
        out.push(GridZone {
            index,
            left: xs[c0],
            top: ys[r0],
            right: xs[c1 + 1],
            bottom: ys[r1 + 1],
        });
    }
    out.sort_by_key(|z| (z.top, z.left));
    for (i, z) in out.iter_mut().enumerate() {
        z.index = i;
    }
    Some(out)
}

pub(crate) fn zones_to_model(zones: &[GridZone]) -> Option<GridLayout> {
    if zones.is_empty() || zones.len() > MAX_ZONES {
        return None;
    }
    let xs: Vec<i32> = zones
        .iter()
        .flat_map(|z| [z.left, z.right])
        .chain([0, MULTIPLIER])
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let ys: Vec<i32> = zones
        .iter()
        .flat_map(|z| [z.top, z.bottom])
        .chain([0, MULTIPLIER])
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    if *xs.first()? != 0
        || *xs.last()? != MULTIPLIER
        || *ys.first()? != 0
        || *ys.last()? != MULTIPLIER
    {
        return None;
    }
    let (rows, columns) = (ys.len() - 1, xs.len() - 1);
    let mut ordered = zones.to_vec();
    ordered.sort_by_key(|z| (z.top, z.left));
    let mut map = vec![vec![usize::MAX; columns]; rows];
    for (zi, z) in ordered.iter().enumerate() {
        let c0 = xs.binary_search(&z.left).ok()?;
        let c1 = xs.binary_search(&z.right).ok()?;
        let r0 = ys.binary_search(&z.top).ok()?;
        let r1 = ys.binary_search(&z.bottom).ok()?;
        if r0 >= r1 || c0 >= c1 {
            return None;
        }
        for row in &mut map[r0..r1] {
            for cell in &mut row[c0..c1] {
                if *cell != usize::MAX {
                    return None;
                }
                *cell = zi;
            }
        }
    }
    if map.iter().flatten().any(|&v| v == usize::MAX) {
        return None;
    }
    Some(GridLayout {
        rows,
        columns,
        row_percents: ys.windows(2).map(|w| w[1] - w[0]).collect(),
        column_percents: xs.windows(2).map(|w| w[1] - w[0]).collect(),
        cell_child_map: map,
    })
}

fn normalize_zones(model: &GridLayout) -> GridLayout {
    model_to_zones(model)
        .and_then(|z| zones_to_model(&z))
        .unwrap_or_else(|| model.clone())
}

pub(crate) fn snap(pos: i32) -> i32 {
    ((pos + SPLIT_SNAP / 2) / SPLIT_SNAP * SPLIT_SNAP).clamp(0, MULTIPLIER)
}

pub(crate) fn split_zone(
    model: &GridLayout,
    zone: usize,
    pos: i32,
    orientation: Orientation,
) -> GridLayout {
    let Some(mut zones) = model_to_zones(model) else {
        return model.clone();
    };
    if zones.len() >= MAX_ZONES || zone >= zones.len() {
        return model.clone();
    }
    let target = zones[zone].clone();
    let (a, b) = match orientation {
        Orientation::Vertical => {
            if pos - target.left < MIN_ZONE_SIZE || target.right - pos < MIN_ZONE_SIZE {
                return model.clone();
            }
            (
                GridZone {
                    right: pos,
                    ..target.clone()
                },
                GridZone {
                    left: pos,
                    ..target
                },
            )
        }
        Orientation::Horizontal => {
            if pos - target.top < MIN_ZONE_SIZE || target.bottom - pos < MIN_ZONE_SIZE {
                return model.clone();
            }
            (
                GridZone {
                    bottom: pos,
                    ..target.clone()
                },
                GridZone { top: pos, ..target },
            )
        }
    };
    zones[zone] = a;
    zones.push(b);
    zones_to_model(&zones).unwrap_or_else(|| model.clone())
}

pub(crate) fn merge_closure(model: &GridLayout, indices: &[usize]) -> Vec<usize> {
    let Some(zones) = model_to_zones(model) else {
        return Vec::new();
    };
    let mut selected: BTreeSet<usize> = indices
        .iter()
        .copied()
        .filter(|&i| i < zones.len())
        .collect();
    if selected.is_empty() {
        return Vec::new();
    }
    loop {
        let (mut l, mut t, mut r, mut b) = (MULTIPLIER, MULTIPLIER, 0, 0);
        for &i in &selected {
            let z = &zones[i];
            l = l.min(z.left);
            t = t.min(z.top);
            r = r.max(z.right);
            b = b.max(z.bottom);
        }
        let before = selected.len();
        for z in &zones {
            if z.left < r && z.right > l && z.top < b && z.bottom > t {
                selected.insert(z.index);
            }
        }
        if selected.len() == before {
            break;
        }
    }
    selected.into_iter().collect()
}

pub(crate) fn merge_zones(model: &GridLayout, indices: &[usize]) -> GridLayout {
    let Some(zones) = model_to_zones(model) else {
        return model.clone();
    };
    let closure = merge_closure(model, indices);
    if closure.len() < 2 {
        return model.clone();
    }
    let set: HashSet<usize> = closure.iter().copied().collect();
    let (mut l, mut t, mut r, mut b) = (MULTIPLIER, MULTIPLIER, 0, 0);
    for &i in &closure {
        let z = &zones[i];
        l = l.min(z.left);
        t = t.min(z.top);
        r = r.max(z.right);
        b = b.max(z.bottom);
    }
    let mut next: Vec<GridZone> = zones
        .into_iter()
        .filter(|z| !set.contains(&z.index))
        .collect();
    next.push(GridZone {
        index: 0,
        left: l,
        top: t,
        right: r,
        bottom: b,
    });
    zones_to_model(&next).unwrap_or_else(|| model.clone())
}

pub(crate) fn model_to_resizers(model: &GridLayout) -> Vec<GridResizer> {
    let Some(zones) = model_to_zones(model) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let collect = |zones: &[GridZone], orient: Orientation, out: &mut Vec<GridResizer>| {
        let coords: BTreeSet<i32> = zones
            .iter()
            .flat_map(|z| match orient {
                Orientation::Vertical => [z.left, z.right],
                Orientation::Horizontal => [z.top, z.bottom],
            })
            .filter(|&c| c > 0 && c < MULTIPLIER)
            .collect();
        for c in coords {
            let (neg, pos): (Vec<usize>, Vec<usize>) = match orient {
                Orientation::Vertical => (
                    zones
                        .iter()
                        .filter(|z| z.right == c)
                        .map(|z| z.index)
                        .collect(),
                    zones
                        .iter()
                        .filter(|z| z.left == c)
                        .map(|z| z.index)
                        .collect(),
                ),
                Orientation::Horizontal => (
                    zones
                        .iter()
                        .filter(|z| z.bottom == c)
                        .map(|z| z.index)
                        .collect(),
                    zones
                        .iter()
                        .filter(|z| z.top == c)
                        .map(|z| z.index)
                        .collect(),
                ),
            };
            if !neg.is_empty() && !pos.is_empty() {
                out.push(GridResizer {
                    orientation: orient,
                    negative: neg,
                    positive: pos,
                });
            }
        }
    };
    collect(&zones, Orientation::Vertical, &mut out);
    collect(&zones, Orientation::Horizontal, &mut out);
    out
}

pub(crate) fn resizer_geometry(resizer: &GridResizer, zones: &[GridZone]) -> Option<ResizerGeo> {
    let first = zones.get(*resizer.negative.first()?)?;
    let all = resizer.negative.iter().chain(&resizer.positive);
    match resizer.orientation {
        Orientation::Vertical => Some(ResizerGeo {
            at: first.right,
            from: all.clone().map(|&i| zones[i].top).min()?,
            to: all.map(|&i| zones[i].bottom).max()?,
        }),
        Orientation::Horizontal => Some(ResizerGeo {
            at: first.bottom,
            from: all.clone().map(|&i| zones[i].left).min()?,
            to: all.map(|&i| zones[i].right).max()?,
        }),
    }
}

pub(crate) fn drag_resizer(model: &GridLayout, index: usize, delta: i32) -> GridLayout {
    if delta == 0 {
        return model.clone();
    }
    let Some(mut zones) = model_to_zones(model) else {
        return model.clone();
    };
    let resizers = model_to_resizers(model);
    let Some(r) = resizers.get(index) else {
        return model.clone();
    };
    match r.orientation {
        Orientation::Vertical => {
            if r.negative
                .iter()
                .any(|&i| zones[i].right + delta - zones[i].left < MIN_ZONE_SIZE)
                || r.positive
                    .iter()
                    .any(|&i| zones[i].right - (zones[i].left + delta) < MIN_ZONE_SIZE)
            {
                return model.clone();
            }
            for &i in &r.negative {
                zones[i].right += delta;
            }
            for &i in &r.positive {
                zones[i].left += delta;
            }
        }
        Orientation::Horizontal => {
            if r.negative
                .iter()
                .any(|&i| zones[i].bottom + delta - zones[i].top < MIN_ZONE_SIZE)
                || r.positive
                    .iter()
                    .any(|&i| zones[i].bottom - (zones[i].top + delta) < MIN_ZONE_SIZE)
            {
                return model.clone();
            }
            for &i in &r.negative {
                zones[i].bottom += delta;
            }
            for &i in &r.positive {
                zones[i].top += delta;
            }
        }
    }
    zones_to_model(&zones).unwrap_or_else(|| model.clone())
}
