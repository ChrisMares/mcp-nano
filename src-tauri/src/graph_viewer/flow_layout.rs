use std::collections::{HashSet, VecDeque};

use eframe::egui::{Pos2, Rect, Vec2};

use crate::services::graph::EdgeKind;

pub const FLOW_NODE_W: f32 = 196.0;
pub const FLOW_NODE_H: f32 = 46.0;
pub const FLOW_LAYER_GAP: f32 = 88.0;
pub const FLOW_ROW_GAP: f32 = 18.0;
pub const FLOW_MAX_NODES: usize = 120;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlowEdgeClass {
    Forward,
    /// Non-cycle edge that does not go strictly left-to-right (same layer or
    /// a DAG shortcut back to an earlier BFS depth).
    SameLayer,
    /// A true cycle back-edge found by DFS on the selected subgraph.
    BackEdge,
}

#[derive(Debug, Clone)]
pub struct FlowNode {
    pub idx: usize,
    pub layer: i32,
    pub rect: Rect,
    pub is_root: bool,
}

#[derive(Debug, Clone)]
pub struct FlowEdge {
    pub src: usize,
    pub dst: usize,
    pub kind: EdgeKind,
    pub class: FlowEdgeClass,
    pub is_back_edge: bool,
}

#[derive(Debug, Clone)]
pub struct FlowLayout {
    pub nodes: Vec<FlowNode>,
    pub node_pos: std::collections::HashMap<usize, usize>,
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
            node_pos: std::collections::HashMap::new(),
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

const UNSET_LAYER: i32 = i32::MIN;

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

    let mut out_adj: Vec<Vec<usize>> = vec![Vec::new(); node_count];
    let mut in_adj: Vec<Vec<usize>> = vec![Vec::new(); node_count];
    for (ei, &(src, dst, _)) in edges.iter().enumerate() {
        if src == dst
            || src >= node_count
            || dst >= node_count
            || !edge_visible.get(ei).copied().unwrap_or(false)
            || !node_visible.get(src).copied().unwrap_or(false)
            || !node_visible.get(dst).copied().unwrap_or(false)
        {
            continue;
        }
        out_adj[src].push(dst);
        in_adj[dst].push(src);
    }

    let valid_root =
        root.filter(|&r| r < node_count && node_visible.get(r).copied().unwrap_or(false));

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

    let mut selected_set = vec![false; node_count];
    for &idx in &selected {
        selected_set[idx] = true;
    }

    let mut min_layer = i32::MAX;
    let mut max_layer = i32::MIN;
    for &idx in &selected {
        let l = layer_of[idx];
        min_layer = min_layer.min(l);
        max_layer = max_layer.max(l);
    }
    if min_layer != 0 && valid_root.is_none() {
        for &idx in &selected {
            layer_of[idx] -= min_layer;
        }
        max_layer -= min_layer;
        min_layer = 0;
    }

    let mut layers: Vec<(i32, Vec<usize>)> = Vec::new();
    let layer_span = (max_layer - min_layer + 1).max(1) as usize;
    let mut by_layer: Vec<Vec<usize>> = vec![Vec::new(); layer_span];
    for &idx in &selected {
        let l = (layer_of[idx] - min_layer) as usize;
        by_layer[l].push(idx);
    }
    for (offset, mut bucket) in by_layer.into_iter().enumerate() {
        if bucket.is_empty() {
            continue;
        }
        bucket.sort_by(|&a, &b| {
            let sa = node_scores.get(a).copied().unwrap_or(0.0);
            let sb = node_scores.get(b).copied().unwrap_or(0.0);
            sb.total_cmp(&sa).then_with(|| a.cmp(&b))
        });
        layers.push((min_layer + offset as i32, bucket));
    }

    let back_pairs = find_back_edges(node_count, &selected, &selected_set, &out_adj);

    let mut flow_edges = Vec::new();
    let mut cycle_edge_count = 0usize;
    let mut seen_pair: HashSet<(usize, usize, EdgeKind)> = HashSet::new();
    for (ei, &(src, dst, kind)) in edges.iter().enumerate() {
        if src == dst
            || src >= node_count
            || dst >= node_count
            || !edge_visible.get(ei).copied().unwrap_or(false)
            || !selected_set[src]
            || !selected_set[dst]
            || !seen_pair.insert((src, dst, kind))
        {
            continue;
        }
        let ls = layer_of[src];
        let ld = layer_of[dst];
        let is_true_back = back_pairs.contains(&(src, dst));
        let class = if is_true_back {
            cycle_edge_count += 1;
            FlowEdgeClass::BackEdge
        } else if ls >= ld {
            FlowEdgeClass::SameLayer
        } else {
            FlowEdgeClass::Forward
        };
        flow_edges.push(FlowEdge {
            src,
            dst,
            kind,
            class,
            is_back_edge: is_true_back,
        });
    }

    let mut pred_map: Vec<Vec<usize>> = vec![Vec::new(); node_count];
    let mut succ_map: Vec<Vec<usize>> = vec![Vec::new(); node_count];
    for e in &flow_edges {
        if e.class != FlowEdgeClass::BackEdge {
            succ_map[e.src].push(e.dst);
            pred_map[e.dst].push(e.src);
        }
    }

    reduce_crossings(
        node_count,
        &mut layers,
        &pred_map,
        &succ_map,
        node_scores,
    );

    let stride_x = FLOW_NODE_W + FLOW_LAYER_GAP;
    let stride_y = FLOW_NODE_H + FLOW_ROW_GAP;
    let layer_count = layers.len();
    let center_col = (layer_count.saturating_sub(1)) as f32 * 0.5;

    let mut flow_nodes = Vec::with_capacity(selected.len());
    let mut node_pos = std::collections::HashMap::with_capacity(selected.len());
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

fn find_back_edges(
    node_count: usize,
    selected: &[usize],
    selected_set: &[bool],
    out_adj: &[Vec<usize>],
) -> HashSet<(usize, usize)> {
    fn visit(
        u: usize,
        out_adj: &[Vec<usize>],
        selected_set: &[bool],
        color: &mut [u8],
        back_edges: &mut HashSet<(usize, usize)>,
    ) {
        color[u] = 1;
        for &v in &out_adj[u] {
            if !selected_set[v] {
                continue;
            }
            match color[v] {
                1 => {
                    back_edges.insert((u, v));
                }
                0 => visit(v, out_adj, selected_set, color, back_edges),
                _ => {}
            }
        }
        color[u] = 2;
    }

    let mut color = vec![0u8; node_count];
    let mut back_edges = HashSet::new();
    for &u in selected {
        if color[u] == 0 {
            visit(u, out_adj, selected_set, &mut color, &mut back_edges);
        }
    }
    back_edges
}

fn sort_by_score(nodes: &mut [usize], node_scores: &[f32]) {
    nodes.sort_by(|&a, &b| {
        let sa = node_scores.get(a).copied().unwrap_or(0.0);
        let sb = node_scores.get(b).copied().unwrap_or(0.0);
        sb.total_cmp(&sa).then_with(|| a.cmp(&b))
    });
}

fn assign_rooted_layers(
    root: usize,
    total_visible: usize,
    out_adj: &[Vec<usize>],
    in_adj: &[Vec<usize>],
    node_scores: &[f32],
    cap: usize,
) -> (Vec<usize>, Vec<i32>, bool) {
    let mut layer_of = vec![UNSET_LAYER; out_adj.len()];
    layer_of[root] = 0;
    let mut selected = vec![root];

    let mut frontier_in = vec![root];
    let mut frontier_out = vec![root];
    let mut depth = 0i32;
    let mut hit_cap = false;

    while (selected.len() < cap) && (!frontier_in.is_empty() || !frontier_out.is_empty()) {
        depth += 1;

        let mut candidates_in: Vec<usize> = Vec::new();
        for &u in &frontier_in {
            for &v in &in_adj[u] {
                if layer_of[v] == UNSET_LAYER {
                    candidates_in.push(v);
                }
            }
        }
        sort_by_score(&mut candidates_in, node_scores);
        let mut next_in = Vec::new();
        for v in candidates_in {
            if layer_of[v] != UNSET_LAYER {
                continue;
            }
            if selected.len() >= cap {
                hit_cap = true;
                break;
            }
            layer_of[v] = -depth;
            selected.push(v);
            next_in.push(v);
        }

        if selected.len() >= cap {
            break;
        }

        let mut candidates_out: Vec<usize> = Vec::new();
        for &u in &frontier_out {
            for &v in &out_adj[u] {
                if layer_of[v] == UNSET_LAYER {
                    candidates_out.push(v);
                }
            }
        }
        sort_by_score(&mut candidates_out, node_scores);
        let mut next_out = Vec::new();
        for v in candidates_out {
            if layer_of[v] != UNSET_LAYER {
                continue;
            }
            if selected.len() >= cap {
                hit_cap = true;
                break;
            }
            layer_of[v] = depth;
            selected.push(v);
            next_out.push(v);
        }

        frontier_in = next_in;
        frontier_out = next_out;
    }

    let truncated = hit_cap || (selected.len() >= cap && total_visible > selected.len());
    (selected, layer_of, truncated)
}

fn assign_overview_layers(
    visible_nodes: &[usize],
    out_adj: &[Vec<usize>],
    in_adj: &[Vec<usize>],
    node_scores: &[f32],
    cap: usize,
) -> (Vec<usize>, Vec<i32>, bool) {
    let mut ranked = visible_nodes.to_vec();
    ranked.sort_by(|&a, &b| {
        let deg_a = out_adj[a].len() + in_adj[a].len();
        let deg_b = out_adj[b].len() + in_adj[b].len();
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
    let n = out_adj.len();
    let mut selected_set = vec![false; n];
    for &u in &selected {
        selected_set[u] = true;
    }

    let mut in_deg: Vec<usize> = vec![0; n];
    let mut fwd_adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    for &u in &selected {
        let mut seen_dst: HashSet<usize> = HashSet::new();
        for &v in &out_adj[u] {
            if selected_set[v] && seen_dst.insert(v) {
                fwd_adj[u].push(v);
                in_deg[v] += 1;
            }
        }
    }

    let mut remaining = selected_set.clone();
    let mut order = Vec::with_capacity(selected.len());
    let mut ready: VecDeque<usize> = VecDeque::new();

    let mut initial_zero: Vec<usize> = selected
        .iter()
        .copied()
        .filter(|&u| in_deg[u] == 0)
        .collect();
    sort_by_score(&mut initial_zero, node_scores);
    ready.extend(initial_zero);

    let remaining_count = selected.len();
    while order.len() < remaining_count {
        let u = if let Some(next) = ready.pop_front() {
            if !remaining[next] {
                continue;
            }
            remaining[next] = false;
            next
        } else {
            let pick = selected
                .iter()
                .copied()
                .filter(|&u| remaining[u])
                .min_by(|&a, &b| {
                    let sa = node_scores.get(a).copied().unwrap_or(0.0);
                    let sb = node_scores.get(b).copied().unwrap_or(0.0);
                    in_deg[a]
                        .cmp(&in_deg[b])
                        .then_with(|| sb.total_cmp(&sa))
                        .then_with(|| a.cmp(&b))
                })
                .unwrap();
            remaining[pick] = false;
            pick
        };

        order.push(u);
        let mut newly_ready = Vec::new();
        for &v in &fwd_adj[u] {
            if !remaining[v] {
                continue;
            }
            in_deg[v] = in_deg[v].saturating_sub(1);
            if in_deg[v] == 0 {
                newly_ready.push(v);
            }
        }
        if !newly_ready.is_empty() {
            sort_by_score(&mut newly_ready, node_scores);
            ready.extend(newly_ready);
        }
    }

    let mut order_pos = vec![0usize; n];
    for (i, &u) in order.iter().enumerate() {
        order_pos[u] = i;
    }
    let mut layer_of = vec![UNSET_LAYER; n];
    for &u in &order {
        layer_of[u] = 0;
    }
    for &u in &order {
        let lu = layer_of[u];
        let pu = order_pos[u];
        for &v in &fwd_adj[u] {
            if order_pos[v] > pu && lu + 1 > layer_of[v] {
                layer_of[v] = lu + 1;
            }
        }
    }

    (selected, layer_of, truncated)
}

fn reduce_crossings(
    node_count: usize,
    layers: &mut [(i32, Vec<usize>)],
    pred_map: &[Vec<usize>],
    succ_map: &[Vec<usize>],
    node_scores: &[f32],
) {
    if layers.len() < 2 {
        return;
    }

    let mut pos_norm: Vec<Option<f32>> = vec![None; node_count];
    let sync_layer = |bucket: &[usize], pos: &mut [Option<f32>]| {
        let mid = (bucket.len() as f32 - 1.0) * 0.5;
        for (r, &u) in bucket.iter().enumerate() {
            pos[u] = Some(r as f32 - mid);
        }
    };
    for (_, bucket) in layers.iter() {
        sync_layer(bucket, &mut pos_norm);
    }

    for _pass in 0..4 {
        for i in 1..layers.len() {
            let mid = (layers[i].1.len() as f32 - 1.0) * 0.5;
            let mut scored: Vec<(f32, f32, usize)> = layers[i]
                .1
                .iter()
                .enumerate()
                .map(|(cur_r, &u)| {
                    let bary = pred_map[u]
                        .iter()
                        .filter_map(|&p| pos_norm[p])
                        .collect::<Vec<_>>();
                    let bary = if bary.is_empty() {
                        cur_r as f32 - mid
                    } else {
                        bary.iter().sum::<f32>() / bary.len() as f32
                    };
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
            sync_layer(&layers[i].1, &mut pos_norm);
        }

        for i in (0..layers.len() - 1).rev() {
            let mid = (layers[i].1.len() as f32 - 1.0) * 0.5;
            let mut scored: Vec<(f32, f32, usize)> = layers[i]
                .1
                .iter()
                .enumerate()
                .map(|(cur_r, &u)| {
                    let bary = succ_map[u]
                        .iter()
                        .filter_map(|&s| pos_norm[s])
                        .collect::<Vec<_>>();
                    let bary = if bary.is_empty() {
                        cur_r as f32 - mid
                    } else {
                        bary.iter().sum::<f32>() / bary.len() as f32
                    };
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
            sync_layer(&layers[i].1, &mut pos_norm);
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
        assert_eq!(
            layout
                .edges
                .iter()
                .filter(|e| e.class == FlowEdgeClass::BackEdge)
                .count(),
            1
        );
    }

    #[test]
    fn dag_diamond_has_no_cycle_back_edges() {
        let edges = vec![
            (0, 1, EdgeKind::Calls),
            (1, 2, EdgeKind::Calls),
            (0, 2, EdgeKind::Calls),
        ];
        let nv = vec![true; 3];
        let ev = vec![true; 3];
        let scores = vec![1.0; 3];

        for root in [Some(0), Some(2), None] {
            let layout = build_flow_layout(3, &edges, &nv, &ev, &scores, root, FLOW_MAX_NODES);
            assert_eq!(layout.cycle_edge_count, 0, "root={root:?}");
            assert!(
                layout.edges.iter().all(|e| e.class != FlowEdgeClass::BackEdge),
                "root={root:?}"
            );
            // The shortcut edge is never counted as a cycle.
            let shortcut = layout
                .edges
                .iter()
                .find(|e| e.src == 0 && e.dst == 2)
                .expect("shortcut edge");
            assert_ne!(shortcut.class, FlowEdgeClass::BackEdge);
        }
    }

    #[test]
    fn same_layer_caller_edge_is_not_a_cycle() {
        // X -> Y, both call root.
        let edges = vec![
            (0, 2, EdgeKind::Calls),
            (1, 2, EdgeKind::Calls),
            (0, 1, EdgeKind::Calls),
        ];
        let nv = vec![true; 3];
        let ev = vec![true; 3];
        let scores = vec![1.0; 3];
        let layout = build_flow_layout(3, &edges, &nv, &ev, &scores, Some(2), FLOW_MAX_NODES);
        assert_eq!(layout.cycle_edge_count, 0);
        assert!(layout.edges.iter().all(|e| !e.is_back_edge));
        let layer = |idx: usize| layout.nodes[layout.node_pos[&idx]].layer;
        assert!(layer(0) < layer(2));
        assert!(layer(1) < layer(2));
    }

    #[test]
    fn two_node_cycle_marks_one_back_edge() {
        let edges = vec![
            (0, 1, EdgeKind::Calls),
            (1, 0, EdgeKind::Calls),
        ];
        let nv = vec![true; 2];
        let ev = vec![true; 2];
        let scores = vec![1.0; 2];
        let layout = build_flow_layout(2, &edges, &nv, &ev, &scores, None, FLOW_MAX_NODES);
        assert_eq!(layout.cycle_edge_count, 1);
        assert_eq!(layout.edges.iter().filter(|e| e.is_back_edge).count(), 1);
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
