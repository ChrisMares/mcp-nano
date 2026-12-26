use std::collections::{HashMap, HashSet, VecDeque};

use rayon::prelude::*;

use super::types::{EdgeKind, GraphEdge, GraphNode, NodeKind, NodeMetrics};

const MAX_IMPACT_DEPTH: usize = 4;
const MAX_IMPACT_VISITED: usize = 2_000;
const PAGERANK_ITERS: usize = 20;
const PAGERANK_DAMPING: f64 = 0.85;

pub fn compute_repo_metrics(
    nodes: &[GraphNode],
    edges: &[GraphEdge],
) -> HashMap<String, NodeMetrics> {
    let n = nodes.len();
    if n == 0 {
        return HashMap::new();
    }

    let mut id_to_idx: HashMap<&str, usize> = HashMap::with_capacity(n);
    let mut file_to_idx: HashMap<&str, usize> = HashMap::new();
    let mut is_file = vec![false; n];
    for (i, node) in nodes.iter().enumerate() {
        id_to_idx.insert(node.id.as_str(), i);
        if node.kind == NodeKind::File {
            is_file[i] = true;
            file_to_idx.insert(node.file_path.as_str(), i);
        }
    }

    let mut metrics: Vec<NodeMetrics> = nodes
        .iter()
        .map(|node| {
            let mut m = node.metrics.clone();
            m.fan_in = 0;
            m.fan_out = 0;
            m.impact_count = 0;
            m.pagerank = 0.0;
            m.in_cycle = false;
            m.cycle_size = 0;
            m.hotspot_score = 0.0;
            if node.kind.is_callable() {
                m.symbol_count = 1;
                m.total_cyclomatic = m.cyclomatic;
                m.total_cognitive = m.cognitive;
            }
            m
        })
        .collect();

    let mut contains_children: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut file_edge_set: HashSet<(usize, usize)> = HashSet::new();
    let mut sym_edge_set: HashSet<(usize, usize)> = HashSet::new();

    for edge in edges {
        let (Some(&u), Some(&v)) = (
            id_to_idx.get(edge.source.as_str()),
            id_to_idx.get(edge.target.as_str()),
        ) else {
            continue;
        };
        if u == v {
            continue;
        }
        if edge.kind == EdgeKind::Contains {
            contains_children[u].push(v);
            continue;
        }

        if is_file[u] && is_file[v] {
            file_edge_set.insert((u, v));
        } else {
            sym_edge_set.insert((u, v));
            let u_fp = nodes[u].file_path.as_str();
            let v_fp = nodes[v].file_path.as_str();
            if u_fp != v_fp {
                if let (Some(&fu), Some(&fv)) = (file_to_idx.get(u_fp), file_to_idx.get(v_fp)) {
                    if fu != fv {
                        file_edge_set.insert((fu, fv));
                    }
                }
            }
        }
    }

    let mut container_callables: Vec<Vec<usize>> = vec![Vec::new(); n];
    for i in 0..n {
        if !nodes[i].kind.is_container() {
            continue;
        }
        let mut seen = HashSet::new();
        let mut queue = VecDeque::new();
        seen.insert(i);
        queue.push_back(i);
        let mut callables = Vec::new();
        while let Some(cur) = queue.pop_front() {
            for &ch in &contains_children[cur] {
                if seen.insert(ch) {
                    if nodes[ch].kind.is_callable() {
                        callables.push(ch);
                    }
                    if nodes[ch].kind.is_container() {
                        queue.push_back(ch);
                    }
                }
            }
        }
        if !callables.is_empty() {
            let mut max_cyc = 0i64;
            let mut max_cog = 0i64;
            let mut max_nest = 0i64;
            let mut max_params = 0i64;
            let mut sum_cyc = 0i64;
            let mut sum_cog = 0i64;
            for &c in &callables {
                let cm = &metrics[c];
                max_cyc = max_cyc.max(cm.cyclomatic);
                max_cog = max_cog.max(cm.cognitive);
                max_nest = max_nest.max(cm.max_nesting);
                max_params = max_params.max(cm.param_count);
                sum_cyc += cm.cyclomatic;
                sum_cog += cm.cognitive;
            }
            let m = &mut metrics[i];
            m.symbol_count = callables.len() as i64;
            m.cyclomatic = max_cyc;
            m.cognitive = max_cog;
            m.max_nesting = max_nest;
            m.param_count = max_params;
            m.total_cyclomatic = sum_cyc;
            m.total_cognitive = sum_cog;
        }
        container_callables[i] = callables;
    }

    let mut file_out: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut file_in: Vec<Vec<usize>> = vec![Vec::new(); n];
    for &(u, v) in &file_edge_set {
        file_out[u].push(v);
        file_in[v].push(u);
    }

    let mut sym_out: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut sym_in: Vec<Vec<usize>> = vec![Vec::new(); n];
    for &(u, v) in &sym_edge_set {
        sym_out[u].push(v);
        sym_in[v].push(u);
    }

    for i in 0..n {
        if is_file[i] {
            metrics[i].fan_in = file_in[i].len() as i64;
            metrics[i].fan_out = file_out[i].len() as i64;
        } else {
            metrics[i].fan_in = sym_in[i].len() as i64;
            metrics[i].fan_out = sym_out[i].len() as i64;
        }
    }

    let impact_counts: Vec<i64> = (0..n)
        .into_par_iter()
        .map(|i| {
            if is_file[i] {
                bounded_reverse_bfs(&[i], &file_in)
            } else if nodes[i].kind.is_container() && !container_callables[i].is_empty() {
                let mut seeds = Vec::with_capacity(1 + container_callables[i].len());
                seeds.push(i);
                seeds.extend_from_slice(&container_callables[i]);
                bounded_reverse_bfs(&seeds, &sym_in)
            } else {
                bounded_reverse_bfs(&[i], &sym_in)
            }
        })
        .collect();

    for (i, imp) in impact_counts.into_iter().enumerate() {
        metrics[i].impact_count = imp;
    }

    let file_indices: Vec<usize> = (0..n).filter(|&i| is_file[i]).collect();
    let sym_indices: Vec<usize> = (0..n).filter(|&i| !is_file[i]).collect();

    let file_pr = compute_pagerank(&file_indices, &file_out, &file_in, n);
    let sym_pr = compute_pagerank(&sym_indices, &sym_out, &sym_in, n);
    for &i in &file_indices {
        metrics[i].pagerank = file_pr[i];
    }
    for &i in &sym_indices {
        metrics[i].pagerank = sym_pr[i];
    }

    mark_cycles(&file_indices, &file_out, &mut metrics);
    mark_cycles(&sym_indices, &sym_out, &mut metrics);

    for i in 0..n {
        metrics[i].hotspot_score = compute_hotspot_score(nodes[i].kind, &metrics[i]);
    }

    let mut out = HashMap::with_capacity(n);
    for (node, m) in nodes.iter().zip(metrics) {
        out.insert(node.id.clone(), m);
    }
    out
}

fn bounded_reverse_bfs(seeds: &[usize], in_adj: &[Vec<usize>]) -> i64 {
    let mut visited: HashSet<usize> = HashSet::with_capacity(seeds.len() * 2);
    let mut queue: VecDeque<(usize, usize)> = VecDeque::new();
    for &s in seeds {
        if visited.insert(s) {
            queue.push_back((s, 0));
        }
    }
    let seed_count = visited.len();

    while let Some((cur, depth)) = queue.pop_front() {
        if depth >= MAX_IMPACT_DEPTH || visited.len() >= MAX_IMPACT_VISITED {
            continue;
        }
        for &caller in &in_adj[cur] {
            if visited.insert(caller) {
                if visited.len() >= MAX_IMPACT_VISITED {
                    break;
                }
                queue.push_back((caller, depth + 1));
            }
        }
    }

    visited.len().saturating_sub(seed_count) as i64
}

fn compute_pagerank(
    subset: &[usize],
    out_adj: &[Vec<usize>],
    in_adj: &[Vec<usize>],
    total_n: usize,
) -> Vec<f64> {
    let mut scores = vec![0.0_f64; total_n];
    let m = subset.len();
    if m == 0 {
        return scores;
    }

    let has_any_edge = subset.iter().any(|&u| !out_adj[u].is_empty());
    if !has_any_edge {
        return scores;
    }

    let init = 1.0 / (m as f64);
    for &u in subset {
        scores[u] = init;
    }

    let mut next = vec![0.0_f64; total_n];
    let base = (1.0 - PAGERANK_DAMPING) / (m as f64);

    for _ in 0..PAGERANK_ITERS {
        let mut dangling_sum = 0.0_f64;
        for &u in subset {
            if out_adj[u].is_empty() {
                dangling_sum += scores[u];
            }
        }
        let dangling_share = PAGERANK_DAMPING * dangling_sum / (m as f64);

        for &v in subset {
            let mut incoming = 0.0_f64;
            for &u in &in_adj[v] {
                let deg = out_adj[u].len();
                if deg > 0 {
                    incoming += scores[u] / (deg as f64);
                }
            }
            next[v] = base + dangling_share + PAGERANK_DAMPING * incoming;
        }
        for &u in subset {
            scores[u] = next[u];
        }
    }

    let max_pr = subset
        .iter()
        .map(|&u| scores[u])
        .fold(0.0_f64, f64::max);
    if max_pr > 0.0 {
        for &u in subset {
            scores[u] = ((scores[u] / max_pr) * 10000.0).round() / 100.0;
        }
    }
    scores
}

fn mark_cycles(subset: &[usize], out_adj: &[Vec<usize>], metrics: &mut [NodeMetrics]) {
    if subset.len() < 2 {
        return;
    }
    let n = metrics.len();
    let mut in_subset = vec![false; n];
    for &u in subset {
        in_subset[u] = true;
    }

    let mut index_counter = 0u32;
    let mut indices = vec![u32::MAX; n];
    let mut lowlink = vec![u32::MAX; n];
    let mut on_stack = vec![false; n];
    let mut scc_stack: Vec<usize> = Vec::new();
    let mut call_stack: Vec<(usize, usize)> = Vec::new();

    for &start in subset {
        if indices[start] != u32::MAX {
            continue;
        }
        indices[start] = index_counter;
        lowlink[start] = index_counter;
        index_counter += 1;
        scc_stack.push(start);
        on_stack[start] = true;
        call_stack.push((start, 0));

        while let Some((v, next_edge)) = call_stack.last_mut() {
            let v_node = *v;
            if *next_edge < out_adj[v_node].len() {
                let w = out_adj[v_node][*next_edge];
                *next_edge += 1;
                if !in_subset[w] {
                    continue;
                }
                if indices[w] == u32::MAX {
                    indices[w] = index_counter;
                    lowlink[w] = index_counter;
                    index_counter += 1;
                    scc_stack.push(w);
                    on_stack[w] = true;
                    call_stack.push((w, 0));
                } else if on_stack[w] {
                    lowlink[v_node] = lowlink[v_node].min(indices[w]);
                }
            } else {
                call_stack.pop();
                if let Some(&(parent, _)) = call_stack.last() {
                    lowlink[parent] = lowlink[parent].min(lowlink[v_node]);
                }
                if lowlink[v_node] == indices[v_node] {
                    let mut component = Vec::new();
                    while let Some(w) = scc_stack.pop() {
                        on_stack[w] = false;
                        component.push(w);
                        if w == v_node {
                            break;
                        }
                    }
                    if component.len() >= 2 {
                        let size = component.len() as i64;
                        for node_idx in component {
                            metrics[node_idx].in_cycle = true;
                            metrics[node_idx].cycle_size = size;
                        }
                    }
                }
            }
        }
    }
}

pub fn compute_hotspot_score(kind: NodeKind, m: &NodeMetrics) -> f64 {
    let mut complexity_raw = (m.cognitive as f64)
        + 0.5 * (m.cyclomatic.saturating_sub(1) as f64)
        + 1.5 * (m.max_nesting.saturating_sub(2) as f64)
        + 0.03 * (m.sloc as f64);

    if kind.is_container() {
        let extra_cog = m.total_cognitive.saturating_sub(m.cognitive) as f64;
        complexity_raw += 0.15 * extra_cog;
    }

    let hit_raw = (m.fan_in as f64)
        + 0.45 * (m.impact_count as f64)
        + 0.25 * (m.fan_out as f64)
        + 0.15 * m.pagerank;

    if complexity_raw <= 0.0 && hit_raw <= 0.0 && !m.in_cycle {
        return 0.0;
    }

    let complexity_norm = 1.0 - (-complexity_raw / 22.0).exp();
    let hit_factor = ((1.0 + hit_raw).ln() / (1.0 + 40.0_f64).ln()).clamp(0.18, 1.35);
    let cycle_mult = if m.in_cycle { 1.22 } else { 1.0 };

    let score = (complexity_norm * hit_factor * cycle_mult * 100.0).clamp(0.0, 100.0);
    (score * 10.0).round() / 10.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::graph::extract_file;
    use crate::services::graph::resolve::resolve_extractions_in_memory;
    use crate::services::ingestion::code_chunker::Language;
    use std::sync::Arc;

    #[tokio::test]
    async fn computes_rollups_blast_radius_cycles_and_hotspot_ranking() {
        let repo = "metrics-demo";
        let exts = vec![
            extract_file(
                repo,
                "src/core.ts",
                Language::TypeScript,
                r#"
import { cycleB } from "./cycle_b";

export function complexHub(a: number, b: number, c: boolean) {
    if (a > 0 && b > 0 || c) {
        for (let i = 0; i < a; i++) {
            if (i % 2 === 0) {
                for (let j = 0; j < b; j++) {
                    if (j === i) return cycleB(j);
                }
            }
        }
    }
    return 0;
}

export function simpleHelper(x: number) {
    return x + 1;
}

export function uncalledMonster(a: number, b: number) {
    if (a > 0) {
        for (let i = 0; i < b; i++) {
            if (i % 2 === 0) {
                while (a > 1) { a -= 1; }
            }
        }
    }
    return a;
}
"#,
            ),
            extract_file(
                repo,
                "src/cycle_b.ts",
                Language::TypeScript,
                r#"
import { complexHub } from "./core";
export function cycleB(x: number) {
    if (x > 0) return complexHub(x - 1, 1, false);
    return 0;
}
"#,
            ),
            extract_file(
                repo,
                "src/caller1.ts",
                Language::TypeScript,
                r#"
import { complexHub, simpleHelper } from "./core";
export function c1() { return complexHub(1, 2, true) + simpleHelper(1); }
"#,
            ),
            extract_file(
                repo,
                "src/caller2.ts",
                Language::TypeScript,
                r#"
import { complexHub, simpleHelper } from "./core";
export function c2() { return complexHub(2, 3, false) + simpleHelper(2); }
"#,
            ),
            extract_file(
                repo,
                "src/entry.ts",
                Language::TypeScript,
                r#"
import { c1 } from "./caller1";
import { c2 } from "./caller2";
export function main() { return c1() + c2(); }
"#,
            ),
        ];

        let exts_arc = Arc::new(exts);
        let (resolved_edges, _, _) = resolve_extractions_in_memory(Arc::clone(&exts_arc))
            .await
            .unwrap();
        let all_nodes: Vec<GraphNode> = exts_arc
            .iter()
            .flat_map(|e| e.nodes.iter().cloned())
            .collect();
        let all_edges: Vec<GraphEdge> = exts_arc
            .iter()
            .flat_map(|e| e.edges.iter().cloned())
            .chain(resolved_edges.into_iter())
            .collect();

        let metrics = compute_repo_metrics(&all_nodes, &all_edges);

        let find = |kind: NodeKind, name: &str| {
            let n = all_nodes
                .iter()
                .find(|n| n.kind == kind && n.name == name)
                .unwrap();
            metrics.get(&n.id).unwrap().clone()
        };

        let hub = find(NodeKind::Function, "complexHub");
        let helper = find(NodeKind::Function, "simpleHelper");
        let monster = find(NodeKind::Function, "uncalledMonster");
        let cyc_b = find(NodeKind::Function, "cycleB");
        let core_file = find(NodeKind::File, "core.ts");
        let cyc_b_file = find(NodeKind::File, "cycle_b.ts");

        assert!(hub.in_cycle, "complexHub <-> cycleB should form a call cycle");
        assert!(cyc_b.in_cycle);
        assert_eq!(hub.cycle_size, 2);
        assert!(core_file.in_cycle, "core.ts <-> cycle_b.ts should form a file cycle");
        assert!(cyc_b_file.in_cycle);

        assert!(hub.impact_count >= 4, "hub impact={}", hub.impact_count);
        assert!(hub.fan_in >= 3, "hub fan_in={}", hub.fan_in);
        assert!(
            hub.hotspot_score > helper.hotspot_score,
            "complex hub ({}) must outrank simple helper ({})",
            hub.hotspot_score,
            helper.hotspot_score
        );
        assert!(
            hub.hotspot_score > monster.hotspot_score,
            "complex hub ({}) must outrank uncalled leaf ({})",
            hub.hotspot_score,
            monster.hotspot_score
        );
        assert_eq!(core_file.symbol_count, 3);
        assert!(core_file.total_cognitive >= hub.cognitive + monster.cognitive);
        assert!(core_file.hotspot_score > 0.0);
    }
}
