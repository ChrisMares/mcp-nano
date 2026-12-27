use std::collections::{HashMap, HashSet, VecDeque};

use eframe::egui::{Pos2, Rect, Vec2};

use crate::services::graph::EdgeKind;

pub const FLOW_NODE_W: f32 = 196.0;
pub const FLOW_NODE_H: f32 = 46.0;
pub const FLOW_LAYER_GAP: f32 = 88.0;
pub const FLOW_ROW_GAP: f32 = 18.0;
pub const FLOW_MAX_NODES: usize = 120;

#[derive(Debug, Clone)]
pub struct FlowNode {
    pub idx: usize,
    pub layer: i32,
    pub rect: Rect,
    pub is_root: bool,
}

#[derive(Debug, Clone)]
pub struct FlowEdge {
    pub edge_idx: usize,
    pub src: usize,
    pub dst: usize,
    pub kind: EdgeKind,
    pub is_back_edge: bool,
}

#[derive(Debug, Clone)]
pub struct FlowLayout {
    pub nodes: Vec<FlowNode>,
    pub node_pos: HashMap<usize, usize>,
    pub edges: Vec<FlowEdge>,
    pub bounds: Rect,
    pub root_idx: Option<usize>,
    pub total_visible: usize,
    pub truncated: bool,
    pub cycle_edge_count: usize,
    pub layer_count: usize,
    pub layer_x_centers: Vec<(i32, f32)>,
}

impl Default for FlowLayout {
    fn default() -> Self {
        Self {
            nodes: Vec::new(),
            node_pos: HashMap::new(),
            edges: Vec::new(),
            bounds: Rect::NOTHING,
            root_idx: None,
            total_visible: 0,
            truncated: false,
            cycle_edge_count: 0,
            layer_count: 0,
            layer_x_centers: Vec::new(),
        }
    }
}

pub fn build_flow_layout(
    node_count: usize,
    edges: &[(usize, usize, EdgeKind)],
    node_visible: &[bool],
    edge_visible: &[bool],
    node_scores: &[f32],
    root: Option<usize>,
    max_nodes: usize,
) -> FlowLayout {
    let cap = max_nodes.max(1);
    let visible_nodes: Vec<usize> = (0..node_count)
        .filter(|&i| node_visible.get(i).copied().unwrap_or(false))
        .collect();
    let total_visible = visible_nodes.len();

    if visible_nodes.is_empty() {
        return FlowLayout {
            total_visible,
            ..Default::default()
        };
    }

    let mut out_adj: HashMap<usize, Vec<(usize, usize, EdgeKind)>> = HashMap::new();
    let mut in_adj: HashMap<usize, Vec<(usize, usize, EdgeKind)>> = HashMap::new();
    for (ei, &(src, dst, kind)) in edges.iter().enumerate() {
        if src == dst
            || src >= node_count
            || dst >= node_count
            || !edge_visible.get(ei).copied().unwrap_or(false)
            || !node_visible.get(src).copied().unwrap_or(false)
            || !node_visible.get(dst).copied().unwrap_or(false)
        {
            continue;
        }
        out_adj.entry(src).or_default().push((dst, ei, kind));
        in_adj.entry(dst).or_default().push((src, ei, kind));
    }

    let valid_root = root.filter(|&r| r < node_count && node_visible.get(r).copied().unwrap_or(false));

    let (selected, mut layer_of, truncated) = if let Some(r) = valid_root {
        assign_rooted_layers(r, total_visible, &out_adj, &in_adj, node_scores, cap)
    } else {
        assign_overview_layers(&visible_nodes, &out_adj, &in_adj, node_scores, cap)
    };

    if selected.is_empty() {
        return FlowLayout {
            total_visible,
            ..Default::default()
        };
    }

    let selected_set: HashSet<usize> = selected.iter().copied().collect();

    let mut min_layer = i32::MAX;
    let mut max_layer = i32::MIN;
    for &idx in &selected {
        let l = *layer_of.get(&idx).unwrap_or(&0);
        min_layer = min_layer.min(l);
        max_layer = max_layer.max(l);
    }
    if min_layer != 0 && valid_root.is_none() {
        for val in layer_of.values_mut() {
            *val -= min_layer;
        }
        max_layer -= min_layer;
        min_layer = 0;
    }

    let mut layers: Vec<(i32, Vec<usize>)> = Vec::new();
    let mut by_layer: HashMap<i32, Vec<usize>> = HashMap::new();
    for &idx in &selected {
        let l = *layer_of.get(&idx).unwrap_or(&0);
        by_layer.entry(l).or_default().push(idx);
    }
    for l in min_layer..=max_layer {
        if let Some(mut bucket) = by_layer.remove(&l) {
            bucket.sort_by(|&a, &b| {
                let sa = node_scores.get(a).copied().unwrap_or(0.0);
                let sb = node_scores.get(b).copied().unwrap_or(0.0);
                sb.total_cmp(&sa).then_with(|| a.cmp(&b))
            });
            layers.push((l, bucket));
        }
    }

    let mut flow_edges = Vec::new();
    let mut cycle_edge_count = 0usize;
    let mut seen_pair: HashSet<(usize, usize, EdgeKind)> = HashSet::new();
    for (ei, &(src, dst, kind)) in edges.iter().enumerate() {
        if src == dst
            || !edge_visible.get(ei).copied().unwrap_or(false)
            || !selected_set.contains(&src)
            || !selected_set.contains(&dst)
        {
            continue;
        }
        if !seen_pair.insert((src, dst, kind)) {
            continue;
        }
        let ls = *layer_of.get(&src).unwrap_or(&0);
        let ld = *layer_of.get(&dst).unwrap_or(&0);
        let is_back_edge = ls >= ld;
        if is_back_edge {
            cycle_edge_count += 1;
        }
        flow_edges.push(FlowEdge {
            edge_idx: ei,
            src,
            dst,
            kind,
            is_back_edge,
        });
    }

    let mut pred_map: HashMap<usize, Vec<usize>> = HashMap::new();
    let mut succ_map: HashMap<usize, Vec<usize>> = HashMap::new();
    for e in &flow_edges {
        if !e.is_back_edge {
            succ_map.entry(e.src).or_default().push(e.dst);
            pred_map.entry(e.dst).or_default().push(e.src);
        }
    }

    reduce_crossings(&mut layers, &pred_map, &succ_map, node_scores, valid_root);

    let stride_x = FLOW_NODE_W + FLOW_LAYER_GAP;
    let stride_y = FLOW_NODE_H + FLOW_ROW_GAP;
    let layer_count = layers.len();
    let center_col = (layer_count.saturating_sub(1)) as f32 * 0.5;

    let mut flow_nodes = Vec::with_capacity(selected.len());
    let mut node_pos = HashMap::with_capacity(selected.len());
    let mut layer_x_centers = Vec::with_capacity(layer_count);
    let mut min_x = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_y = f32::NEG_INFINITY;

    for (col_idx, (layer_num, bucket)) in layers.iter().enumerate() {
        let cx = (col_idx as f32 - center_col) * stride_x;
        layer_x_centers.push((*layer_num, cx));

        let n = bucket.len();
        let total_h = (n as f32 - 1.0).max(0.0) * stride_y;
        let start_y = -total_h * 0.5;

        for (row_idx, &idx) in bucket.iter().enumerate() {
            let cy = start_y + row_idx as f32 * stride_y;
            let rect = Rect::from_center_size(Pos2::new(cx, cy), Vec2::new(FLOW_NODE_W, FLOW_NODE_H));
            min_x = min_x.min(rect.min.x);
            max_x = max_x.max(rect.max.x);
            min_y = min_y.min(rect.min.y);
            max_y = max_y.max(rect.max.y);

            let pos = flow_nodes.len();
            node_pos.insert(idx, pos);
            flow_nodes.push(FlowNode {
                idx,
                layer: *layer_num,
                rect,
                is_root: valid_root == Some(idx),
            });
        }
    }

    let bounds = if flow_nodes.is_empty() {
        Rect::NOTHING
    } else {
        Rect::from_min_max(Pos2::new(min_x, min_y), Pos2::new(max_x, max_y))
    };

    FlowLayout {
        nodes: flow_nodes,
        node_pos,
        edges: flow_edges,
        bounds,
        root_idx: valid_root,
        total_visible,
        truncated,
        cycle_edge_count,
        layer_count,
        layer_x_centers,
    }
}

fn assign_rooted_layers(
    root: usize,
    total_visible: usize,
    out_adj: &HashMap<usize, Vec<(usize, usize, EdgeKind)>>,
    in_adj: &HashMap<usize, Vec<(usize, usize, EdgeKind)>>,
    node_scores: &[f32],
    cap: usize,
) -> (Vec<usize>, HashMap<usize, i32>, bool) {
    let mut layer_of: HashMap<usize, i32> = HashMap::new();
    layer_of.insert(root, 0);
    let mut selected = vec![root];

    let mut q_out: VecDeque<(usize, i32)> = VecDeque::new();
    let mut q_in: VecDeque<(usize, i32)> = VecDeque::new();
    q_out.push_back((root, 0));
    q_in.push_back((root, 0));

    let mut hit_cap = false;

    while (!q_out.is_empty() || !q_in.is_empty()) && selected.len() < cap {
        if let Some((u, d)) = q_in.pop_front() {
            if let Some(nbrs) = in_adj.get(&u) {
                let mut sorted: Vec<usize> = nbrs.iter().map(|&(v, _, _)| v).collect();
                sorted.sort_by(|&a, &b| {
                    node_scores
                        .get(b)
                        .copied()
                        .unwrap_or(0.0)
                        .total_cmp(&node_scores.get(a).copied().unwrap_or(0.0))
                        .then_with(|| a.cmp(&b))
                });
                for v in sorted {
                    if layer_of.contains_key(&v) {
                        continue;
                    }
                    if selected.len() >= cap {
                        hit_cap = true;
                        break;
                    }
                    layer_of.insert(v, d - 1);
                    selected.push(v);
                    q_in.push_back((v, d - 1));
                }
            }
        }

        if selected.len() >= cap {
            break;
        }

        if let Some((u, d)) = q_out.pop_front() {
            if let Some(nbrs) = out_adj.get(&u) {
                let mut sorted: Vec<usize> = nbrs.iter().map(|&(v, _, _)| v).collect();
                sorted.sort_by(|&a, &b| {
                    node_scores
                        .get(b)
                        .copied()
                        .unwrap_or(0.0)
                        .total_cmp(&node_scores.get(a).copied().unwrap_or(0.0))
                        .then_with(|| a.cmp(&b))
                });
                for v in sorted {
                    if layer_of.contains_key(&v) {
                        continue;
                    }
                    if selected.len() >= cap {
                        hit_cap = true;
                        break;
                    }
                    layer_of.insert(v, d + 1);
                    selected.push(v);
                    q_out.push_back((v, d + 1));
                }
            }
        }
    }

    let truncated = hit_cap || (selected.len() >= cap && total_visible > selected.len());
    (selected, layer_of, truncated)
}

fn assign_overview_layers(
    visible_nodes: &[usize],
    out_adj: &HashMap<usize, Vec<(usize, usize, EdgeKind)>>,
    in_adj: &HashMap<usize, Vec<(usize, usize, EdgeKind)>>,
    node_scores: &[f32],
    cap: usize,
) -> (Vec<usize>, HashMap<usize, i32>, bool) {
    let mut ranked = visible_nodes.to_vec();
    ranked.sort_by(|&a, &b| {
        let deg_a = out_adj.get(&a).map_or(0, Vec::len) + in_adj.get(&a).map_or(0, Vec::len);
        let deg_b = out_adj.get(&b).map_or(0, Vec::len) + in_adj.get(&b).map_or(0, Vec::len);
        let sa = node_scores.get(a).copied().unwrap_or(0.0);
        let sb = node_scores.get(b).copied().unwrap_or(0.0);
        (deg_b > 0)
            .cmp(&(deg_a > 0))
            .then_with(|| sb.total_cmp(&sa))
            .then_with(|| deg_b.cmp(&deg_a))
            .then_with(|| a.cmp(&b))
    });

    let truncated = ranked.len() > cap;
    let selected: Vec<usize> = ranked.into_iter().take(cap).collect();
    let selected_set: HashSet<usize> = selected.iter().copied().collect();

    let mut in_deg: HashMap<usize, usize> = HashMap::new();
    let mut fwd_adj: HashMap<usize, Vec<usize>> = HashMap::new();
    for &u in &selected {
        in_deg.insert(u, 0);
    }
    for &u in &selected {
        if let Some(nbrs) = out_adj.get(&u) {
            let mut seen_dst = HashSet::new();
            for &(v, _, _) in nbrs {
                if selected_set.contains(&v) && seen_dst.insert(v) {
                    fwd_adj.entry(u).or_default().push(v);
                    *in_deg.entry(v).or_insert(0) += 1;
                }
            }
        }
    }

    let mut remaining: HashSet<usize> = selected.iter().copied().collect();
    let mut order = Vec::with_capacity(selected.len());
    let mut ready: VecDeque<usize> = VecDeque::new();

    let push_sorted_ready = |nodes: &mut Vec<usize>, q: &mut VecDeque<usize>| {
        nodes.sort_by(|&a, &b| {
            node_scores
                .get(b)
                .copied()
                .unwrap_or(0.0)
                .total_cmp(&node_scores.get(a).copied().unwrap_or(0.0))
                .then_with(|| a.cmp(&b))
        });
        for n in nodes.drain(..) {
            q.push_back(n);
        }
    };

    let mut initial_zero: Vec<usize> = selected
        .iter()
        .copied()
        .filter(|u| in_deg.get(u).copied().unwrap_or(0) == 0)
        .collect();
    push_sorted_ready(&mut initial_zero, &mut ready);

    while !remaining.is_empty() {
        let u = if let Some(next) = ready.pop_front() {
            if !remaining.remove(&next) {
                continue;
            }
            next
        } else {
            let pick = remaining
                .iter()
                .copied()
                .min_by(|&a, &b| {
                    let da = in_deg.get(&a).copied().unwrap_or(0);
                    let db = in_deg.get(&b).copied().unwrap_or(0);
                    let sa = node_scores.get(a).copied().unwrap_or(0.0);
                    let sb = node_scores.get(b).copied().unwrap_or(0.0);
                    da.cmp(&db)
                        .then_with(|| sb.total_cmp(&sa))
                        .then_with(|| a.cmp(&b))
                })
                .unwrap();
            remaining.remove(&pick);
            pick
        };

        order.push(u);
        if let Some(succs) = fwd_adj.get(&u) {
            let mut newly_ready = Vec::new();
            for &v in succs {
                if !remaining.contains(&v) {
                    continue;
                }
                let entry = in_deg.entry(v).or_insert(0);
                *entry = entry.saturating_sub(1);
                if *entry == 0 {
                    newly_ready.push(v);
                }
            }
            if !newly_ready.is_empty() {
                push_sorted_ready(&mut newly_ready, &mut ready);
            }
        }
    }

    let order_pos: HashMap<usize, usize> = order
        .iter()
        .enumerate()
        .map(|(i, &u)| (u, i))
        .collect();
    let mut layer_of: HashMap<usize, i32> = HashMap::new();
    for &u in &order {
        layer_of.insert(u, 0);
    }
    for &u in &order {
        let lu = *layer_of.get(&u).unwrap_or(&0);
        let pu = *order_pos.get(&u).unwrap_or(&0);
        if let Some(succs) = fwd_adj.get(&u) {
            for &v in succs {
                let pv = *order_pos.get(&v).unwrap_or(&0);
                if pv > pu {
                    let entry = layer_of.entry(v).or_insert(0);
                    if lu + 1 > *entry {
                        *entry = lu + 1;
                    }
                }
            }
        }
    }

    (selected, layer_of, truncated)
}

fn reduce_crossings(
    layers: &mut [(i32, Vec<usize>)],
    pred_map: &HashMap<usize, Vec<usize>>,
    succ_map: &HashMap<usize, Vec<usize>>,
    node_scores: &[f32],
    root: Option<usize>,
) {
    if layers.len() < 2 {
        return;
    }

    let mut pos_in_layer: HashMap<usize, usize> = HashMap::new();
    let sync_positions = |layers: &[(i32, Vec<usize>)], map: &mut HashMap<usize, usize>| {
        map.clear();
        for (_, bucket) in layers {
            for (r, &u) in bucket.iter().enumerate() {
                map.insert(u, r);
            }
        }
    };
    sync_positions(layers, &mut pos_in_layer);

    for _pass in 0..4 {
        for i in 1..layers.len() {
            let mut scored: Vec<(f32, f32, usize)> = layers[i]
                .1
                .iter()
                .enumerate()
                .map(|(cur_r, &u)| {
                    let bary = pred_map
                        .get(&u)
                        .and_then(|ps| {
                            let mut sum = 0.0f32;
                            let mut cnt = 0usize;
                            for p in ps {
                                if let Some(&rp) = pos_in_layer.get(p) {
                                    sum += rp as f32;
                                    cnt += 1;
                                }
                            }
                            (cnt > 0).then_some(sum / cnt as f32)
                        })
                        .unwrap_or(cur_r as f32);
                    let score = node_scores.get(u).copied().unwrap_or(0.0);
                    (bary, -score, u)
                })
                .collect();
            scored.sort_by(|a, b| {
                a.0.total_cmp(&b.0)
                    .then_with(|| a.1.total_cmp(&b.1))
                    .then_with(|| a.2.cmp(&b.2))
            });
            layers[i].1 = scored.into_iter().map(|(_, _, u)| u).collect();
            sync_positions(layers, &mut pos_in_layer);
        }

        for i in (0..layers.len() - 1).rev() {
            let mut scored: Vec<(f32, f32, usize)> = layers[i]
                .1
                .iter()
                .enumerate()
                .map(|(cur_r, &u)| {
                    let bary = succ_map
                        .get(&u)
                        .and_then(|ss| {
                            let mut sum = 0.0f32;
                            let mut cnt = 0usize;
                            for s in ss {
                                if let Some(&rs) = pos_in_layer.get(s) {
                                    sum += rs as f32;
                                    cnt += 1;
                                }
                            }
                            (cnt > 0).then_some(sum / cnt as f32)
                        })
                        .unwrap_or(cur_r as f32);
                    let score = node_scores.get(u).copied().unwrap_or(0.0);
                    (bary, -score, u)
                })
                .collect();
            scored.sort_by(|a, b| {
                a.0.total_cmp(&b.0)
                    .then_with(|| a.1.total_cmp(&b.1))
                    .then_with(|| a.2.cmp(&b.2))
            });
            layers[i].1 = scored.into_iter().map(|(_, _, u)| u).collect();
            sync_positions(layers, &mut pos_in_layer);
        }
    }

    if let Some(r) = root {
        for (_, bucket) in layers.iter_mut() {
            if let Some(idx) = bucket.iter().position(|&u| u == r) {
                let mid = bucket.len() / 2;
                bucket.swap(idx, mid);
                break;
            }
        }
    }
}

pub fn hit_test_flow_node(pos: Pos2, rect: Rect, camera: &super::layout::Camera, layout: &FlowLayout) -> Option<usize> {
    let world = camera.screen_to_world(pos, rect);
    let world_pos = Pos2::new(world.x, world.y);
    for fn_node in layout.nodes.iter().rev() {
        if fn_node.rect.contains(world_pos) {
            return Some(fn_node.idx);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rooted_flow_places_callers_left_and_callees_right() {
        let edges = vec![
            (0, 1, EdgeKind::Calls),
            (1, 2, EdgeKind::Calls),
            (2, 3, EdgeKind::Calls),
            (3, 4, EdgeKind::Calls),
        ];
        let nv = vec![true; 5];
        let ev = vec![true; 4];
        let scores = vec![1.0; 5];

        let layout = build_flow_layout(5, &edges, &nv, &ev, &scores, Some(2), FLOW_MAX_NODES);
        assert_eq!(layout.nodes.len(), 5);
        assert_eq!(layout.cycle_edge_count, 0);

        let layer = |idx: usize| layout.nodes[layout.node_pos[&idx]].layer;
        assert!(layer(0) < layer(1));
        assert!(layer(1) < layer(2));
        assert_eq!(layer(2), 0);
        assert!(layer(2) < layer(3));
        assert!(layer(3) < layer(4));

        let x = |idx: usize| layout.nodes[layout.node_pos[&idx]].rect.center().x;
        assert!(x(0) < x(2) && x(2) < x(4));
    }

    #[test]
    fn overview_flow_orders_dag_left_to_right() {
        let edges = vec![
            (0, 1, EdgeKind::Imports),
            (1, 2, EdgeKind::Imports),
            (0, 2, EdgeKind::Imports),
        ];
        let nv = vec![true; 3];
        let ev = vec![true; 3];
        let scores = vec![1.0, 1.0, 1.0];

        let layout = build_flow_layout(3, &edges, &nv, &ev, &scores, None, FLOW_MAX_NODES);
        assert_eq!(layout.nodes.len(), 3);
        let layer = |idx: usize| layout.nodes[layout.node_pos[&idx]].layer;
        assert_eq!(layer(0), 0);
        assert_eq!(layer(1), 1);
        assert_eq!(layer(2), 2);
        assert_eq!(layout.cycle_edge_count, 0);
    }

    #[test]
    fn cycle_creates_back_edge() {
        let edges = vec![
            (0, 1, EdgeKind::Calls),
            (1, 2, EdgeKind::Calls),
            (2, 0, EdgeKind::Calls),
        ];
        let nv = vec![true; 3];
        let ev = vec![true; 3];
        let scores = vec![1.0; 3];

        let layout = build_flow_layout(3, &edges, &nv, &ev, &scores, None, FLOW_MAX_NODES);
        assert!(layout.cycle_edge_count >= 1);
        assert!(layout.edges.iter().any(|e| e.is_back_edge));
    }

    #[test]
    fn truncation_preserves_root_and_flags_truncated() {
        let mut edges = Vec::new();
        for i in 1..20 {
            edges.push((0, i, EdgeKind::Calls));
        }
        let nv = vec![true; 20];
        let ev = vec![true; edges.len()];
        let scores = vec![1.0; 20];

        let layout = build_flow_layout(20, &edges, &nv, &ev, &scores, Some(0), 8);
        assert_eq!(layout.nodes.len(), 8);
        assert!(layout.truncated);
        assert!(layout.node_pos.contains_key(&0));
    }
}
