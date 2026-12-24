use std::collections::{HashMap, HashSet, VecDeque};

use anyhow::Result;

use super::store::GraphStore;
use super::types::{
    EdgeKind, GraphEdge, GraphNode, PathStep, RelatedNode, Subgraph, TraversalDirection,
    TraversalOptions,
};

const CALL_CHAIN_KINDS: [EdgeKind; 4] = [
    EdgeKind::Calls,
    EdgeKind::References,
    EdgeKind::Imports,
    EdgeKind::Instantiates,
];

const TYPE_HIERARCHY_KINDS: [EdgeKind; 2] = [EdgeKind::Extends, EdgeKind::Implements];

#[derive(Clone)]
pub struct GraphTraverser {
    store: GraphStore,
}

impl GraphTraverser {
    pub fn new(store: GraphStore) -> Self {
        Self { store }
    }

    async fn fetch_adjacency(
        &self,
        node_ids: &[String],
        direction: TraversalDirection,
        edge_kinds: &[EdgeKind],
    ) -> Result<HashMap<String, Vec<GraphEdge>>> {
        if node_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let edges = self
            .store
            .get_edges_for_nodes(node_ids, direction, edge_kinds)
            .await?;
        Ok(group_adjacency(node_ids, direction, edges))
    }

    pub async fn traverse_bfs(
        &self,
        start_id: &str,
        options: &TraversalOptions,
    ) -> Result<Subgraph> {
        let Some(start_node) = self.store.get_node_by_id(start_id).await? else {
            return Ok(Subgraph::default());
        };

        let mut nodes: HashMap<String, GraphNode> = HashMap::new();
        let mut edges: Vec<GraphEdge> = Vec::new();
        let mut visited: HashSet<String> = HashSet::new();
        let mut enqueued: HashSet<String> = HashSet::new();
        let mut seen_edges: HashSet<(String, String, EdgeKind, i64, i64)> = HashSet::new();

        enqueued.insert(start_node.id.clone());
        if options.include_start {
            nodes.insert(start_node.id.clone(), start_node.clone());
        }

        let mut queue: VecDeque<(GraphNode, usize)> = VecDeque::new();
        queue.push_back((start_node, 0));

        while let Some(&(_, depth)) = queue.front() {
            if nodes.len() >= options.limit {
                break;
            }
            let mut wave: Vec<(GraphNode, usize)> = Vec::new();
            while let Some(&(_, d)) = queue.front() {
                if d != depth {
                    break;
                }
                if let Some(item) = queue.pop_front() {
                    wave.push(item);
                }
            }

            let expand_ids: Vec<String> = wave
                .iter()
                .filter(|(n, _)| !visited.contains(&n.id) && depth < options.max_depth)
                .map(|(n, _)| n.id.clone())
                .collect();

            let adjacency = self
                .fetch_adjacency(&expand_ids, options.direction, &options.edge_kinds)
                .await?;

            let mut want_ids: Vec<String> = Vec::new();
            let mut want_set: HashSet<String> = HashSet::new();
            for (node, _) in &wave {
                if let Some(adj) = adjacency.get(&node.id) {
                    for edge in adj {
                        let next_id = if edge.source == node.id {
                            &edge.target
                        } else {
                            &edge.source
                        };
                        if !visited.contains(next_id)
                            && !enqueued.contains(next_id)
                            && want_set.insert(next_id.clone())
                        {
                            want_ids.push(next_id.clone());
                        }
                    }
                }
            }

            let neighbor_nodes = if want_ids.is_empty() {
                HashMap::new()
            } else {
                self.store.get_nodes_by_ids(&want_ids).await?
            };

            let mut next_wave: Vec<(GraphNode, usize)> = Vec::new();
            for (node, _) in wave {
                if nodes.len() >= options.limit {
                    break;
                }
                if !visited.insert(node.id.clone()) {
                    continue;
                }
                if depth >= options.max_depth {
                    continue;
                }

                let mut adjacent_edges = adjacency.get(&node.id).cloned().unwrap_or_default();
                adjacent_edges.sort_by_key(|e| e.kind.bfs_priority());

                for adj_edge in adjacent_edges {
                    let next_id = if adj_edge.source == node.id {
                        &adj_edge.target
                    } else {
                        &adj_edge.source
                    };
                    let next_node = match neighbor_nodes.get(next_id).or_else(|| nodes.get(next_id))
                    {
                        Some(n) => n.clone(),
                        None => continue,
                    };

                    if !options.node_kinds.is_empty() && !options.node_kinds.contains(&next_node.kind)
                    {
                        continue;
                    }

                    if !visited.contains(next_id) && !enqueued.contains(next_id) {
                        if nodes.len() >= options.limit {
                            continue;
                        }
                        enqueued.insert(next_node.id.clone());
                        nodes.insert(next_node.id.clone(), next_node.clone());
                        next_wave.push((next_node, depth + 1));
                    }

                    if nodes.contains_key(next_id) && seen_edges.insert(adj_edge.identity_key()) {
                        edges.push(adj_edge);
                    }
                }
            }

            for item in next_wave {
                queue.push_back(item);
            }
        }

        Ok(Subgraph {
            nodes,
            edges,
            roots: vec![start_id.to_string()],
        })
    }

    pub async fn get_callers(&self, node_id: &str, max_depth: usize) -> Result<Vec<RelatedNode>> {
        self.expand_call_chain(node_id, max_depth, TraversalDirection::Incoming, &CALL_CHAIN_KINDS)
            .await
    }

    pub async fn get_callees(&self, node_id: &str, max_depth: usize) -> Result<Vec<RelatedNode>> {
        self.expand_call_chain(node_id, max_depth, TraversalDirection::Outgoing, &CALL_CHAIN_KINDS)
            .await
    }

    pub async fn expand_chain_with_kinds(
        &self,
        node_id: &str,
        max_depth: usize,
        direction: TraversalDirection,
        edge_kinds: &[EdgeKind],
    ) -> Result<Vec<RelatedNode>> {
        let kinds = if edge_kinds.is_empty() {
            &CALL_CHAIN_KINDS[..]
        } else {
            edge_kinds
        };
        self.expand_call_chain(node_id, max_depth, direction, kinds)
            .await
    }

    async fn expand_call_chain(
        &self,
        node_id: &str,
        max_depth: usize,
        direction: TraversalDirection,
        edge_kinds: &[EdgeKind],
    ) -> Result<Vec<RelatedNode>> {
        let mut result: Vec<RelatedNode> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        seen.insert(node_id.to_string());
        let mut frontier: Vec<String> = vec![node_id.to_string()];

        for depth in 0..max_depth {
            if frontier.is_empty() {
                break;
            }
            let adjacency = self
                .fetch_adjacency(&frontier, direction, edge_kinds)
                .await?;

            let mut all_edges: Vec<GraphEdge> = Vec::new();
            for id in &frontier {
                if let Some(list) = adjacency.get(id) {
                    all_edges.extend(list.iter().cloned());
                }
            }
            if all_edges.is_empty() {
                break;
            }

            let neighbor_ids: Vec<String> = all_edges
                .iter()
                .map(|e| match direction {
                    TraversalDirection::Incoming => e.source.clone(),
                    _ => e.target.clone(),
                })
                .collect();
            let neighbor_nodes = self.store.get_nodes_by_ids(&neighbor_ids).await?;

            let mut next_frontier: Vec<String> = Vec::new();
            for edge in all_edges {
                let neighbor_id = match direction {
                    TraversalDirection::Incoming => &edge.source,
                    _ => &edge.target,
                };
                if let Some(neighbor_node) = neighbor_nodes.get(neighbor_id) {
                    if seen.insert(neighbor_id.clone()) {
                        next_frontier.push(neighbor_id.clone());
                        result.push(RelatedNode {
                            node: neighbor_node.clone(),
                            edge,
                            depth: depth + 1,
                        });
                    }
                }
            }
            frontier = next_frontier;
        }

        Ok(result)
    }

    pub async fn get_call_graph(&self, node_id: &str, depth: usize) -> Result<Subgraph> {
        let Some(focal_node) = self.store.get_node_by_id(node_id).await? else {
            return Ok(Subgraph::default());
        };

        let mut nodes: HashMap<String, GraphNode> = HashMap::new();
        let mut edges: Vec<GraphEdge> = Vec::new();
        let mut seen_edges: HashSet<(String, String, EdgeKind, i64, i64)> = HashSet::new();
        nodes.insert(focal_node.id.clone(), focal_node);

        let (callers, callees) = tokio::try_join!(
            self.get_callers(node_id, depth),
            self.get_callees(node_id, depth),
        )?;

        for item in callers.into_iter().chain(callees) {
            nodes.insert(item.node.id.clone(), item.node);
            if seen_edges.insert(item.edge.identity_key()) {
                edges.push(item.edge);
            }
        }

        Ok(Subgraph {
            nodes,
            edges,
            roots: vec![node_id.to_string()],
        })
    }

    pub async fn get_type_hierarchy(&self, node_id: &str) -> Result<Subgraph> {
        let Some(focal_node) = self.store.get_node_by_id(node_id).await? else {
            return Ok(Subgraph::default());
        };

        let mut nodes: HashMap<String, GraphNode> = HashMap::new();
        let mut edges: Vec<GraphEdge> = Vec::new();
        let mut seen_edges: HashSet<(String, String, EdgeKind, i64, i64)> = HashSet::new();
        nodes.insert(focal_node.id.clone(), focal_node);

        self.expand_type_direction(
            node_id,
            TraversalDirection::Outgoing,
            &mut nodes,
            &mut edges,
            &mut seen_edges,
        )
        .await?;
        self.expand_type_direction(
            node_id,
            TraversalDirection::Incoming,
            &mut nodes,
            &mut edges,
            &mut seen_edges,
        )
        .await?;

        Ok(Subgraph {
            nodes,
            edges,
            roots: vec![node_id.to_string()],
        })
    }

    async fn expand_type_direction(
        &self,
        start_id: &str,
        direction: TraversalDirection,
        nodes: &mut HashMap<String, GraphNode>,
        edges: &mut Vec<GraphEdge>,
        seen_edges: &mut HashSet<(String, String, EdgeKind, i64, i64)>,
    ) -> Result<()> {
        let mut visited: HashSet<String> = HashSet::new();
        let mut frontier: Vec<String> = vec![start_id.to_string()];

        while !frontier.is_empty() {
            let expand: Vec<String> = frontier
                .into_iter()
                .filter(|id| visited.insert(id.clone()))
                .collect();
            if expand.is_empty() {
                break;
            }
            let adjacency = self
                .fetch_adjacency(&expand, direction, &TYPE_HIERARCHY_KINDS)
                .await?;
            let mut next_ids: Vec<String> = Vec::new();
            for id in &expand {
                if let Some(list) = adjacency.get(id) {
                    for edge in list {
                        let other = match direction {
                            TraversalDirection::Outgoing => &edge.target,
                            _ => &edge.source,
                        };
                        if !nodes.contains_key(other) {
                            next_ids.push(other.clone());
                        }
                    }
                }
            }
            let fetched = self.store.get_nodes_by_ids(&next_ids).await?;
            let mut next_frontier = Vec::new();
            for id in &expand {
                if let Some(list) = adjacency.get(id) {
                    for edge in list {
                        let other = match direction {
                            TraversalDirection::Outgoing => &edge.target,
                            _ => &edge.source,
                        };
                        if let Some(n) = fetched.get(other) {
                            if !nodes.contains_key(&n.id) {
                                nodes.insert(n.id.clone(), n.clone());
                                next_frontier.push(n.id.clone());
                            }
                        }
                        if nodes.contains_key(other) && seen_edges.insert(edge.identity_key()) {
                            edges.push(edge.clone());
                        }
                    }
                }
            }
            frontier = next_frontier;
        }
        Ok(())
    }

    pub async fn find_usages(&self, node_id: &str) -> Result<Vec<RelatedNode>> {
        let incoming = self.store.get_incoming_edges(node_id, &[]).await?;
        if incoming.is_empty() {
            return Ok(Vec::new());
        }
        let source_ids: Vec<String> = incoming.iter().map(|e| e.source.clone()).collect();
        let sources = self.store.get_nodes_by_ids(&source_ids).await?;
        let mut result = Vec::with_capacity(incoming.len());
        for edge in incoming {
            if let Some(node) = sources.get(&edge.source) {
                result.push(RelatedNode {
                    node: node.clone(),
                    edge,
                    depth: 1,
                });
            }
        }
        Ok(result)
    }

    pub async fn get_impact_radius(&self, node_id: &str, max_depth: usize) -> Result<Subgraph> {
        let Some(focal_node) = self.store.get_node_by_id(node_id).await? else {
            return Ok(Subgraph::default());
        };

        let mut nodes: HashMap<String, GraphNode> = HashMap::new();
        let mut edges: Vec<GraphEdge> = Vec::new();
        let mut visited: HashSet<String> = HashSet::new();
        nodes.insert(focal_node.id.clone(), focal_node);

        let mut wave: Vec<(String, usize)> = vec![(node_id.to_string(), 0)];

        while !wave.is_empty() {
            let mut expand: Vec<(String, usize)> = Vec::new();
            for (id, depth) in wave {
                if !visited.insert(id.clone()) {
                    continue;
                }
                if depth >= max_depth {
                    continue;
                }
                expand.push((id, depth));
            }
            if expand.is_empty() {
                break;
            }

            let expand_ids: Vec<String> = expand.iter().map(|(id, _)| id.clone()).collect();
            let depth_of: HashMap<String, usize> = expand.into_iter().collect();

            let wave_nodes = self.store.get_nodes_by_ids(&expand_ids).await?;
            let container_ids: Vec<String> = expand_ids
                .iter()
                .filter(|id| {
                    wave_nodes
                        .get(*id)
                        .is_some_and(|n| n.kind.is_container())
                })
                .cloned()
                .collect();

            let mut next_wave: Vec<(String, usize)> = Vec::new();

            if !container_ids.is_empty() {
                let contains_adj = self
                    .fetch_adjacency(
                        &container_ids,
                        TraversalDirection::Outgoing,
                        &[EdgeKind::Contains],
                    )
                    .await?;
                let mut child_ids: Vec<String> = Vec::new();
                let mut child_set: HashSet<String> = HashSet::new();
                for id in &container_ids {
                    if let Some(list) = contains_adj.get(id) {
                        for edge in list {
                            if !visited.contains(&edge.target)
                                && child_set.insert(edge.target.clone())
                            {
                                child_ids.push(edge.target.clone());
                            }
                        }
                    }
                }
                let children = self.store.get_nodes_by_ids(&child_ids).await?;
                for id in &container_ids {
                    let d = depth_of[id];
                    if let Some(list) = contains_adj.get(id) {
                        for edge in list {
                            if let Some(child_node) = children.get(&edge.target) {
                                if !visited.contains(&child_node.id) {
                                    nodes.insert(child_node.id.clone(), child_node.clone());
                                    edges.push(edge.clone());
                                    next_wave.push((child_node.id.clone(), d));
                                }
                            }
                        }
                    }
                }
            }

            let incoming_adj = self
                .fetch_adjacency(&expand_ids, TraversalDirection::Incoming, &[])
                .await?;
            let mut source_ids: Vec<String> = Vec::new();
            let mut source_set: HashSet<String> = HashSet::new();
            for id in &expand_ids {
                if let Some(list) = incoming_adj.get(id) {
                    for edge in list {
                        if edge.kind != EdgeKind::Contains && source_set.insert(edge.source.clone())
                        {
                            source_ids.push(edge.source.clone());
                        }
                    }
                }
            }
            let sources = self.store.get_nodes_by_ids(&source_ids).await?;

            for id in &expand_ids {
                let d = depth_of[id];
                if let Some(list) = incoming_adj.get(id) {
                    for edge in list {
                        if edge.kind == EdgeKind::Contains {
                            continue;
                        }
                        let Some(source_node) = sources.get(&edge.source) else {
                            continue;
                        };
                        edges.push(edge.clone());
                        if !visited.contains(&source_node.id) && !nodes.contains_key(&source_node.id)
                        {
                            nodes.insert(source_node.id.clone(), source_node.clone());
                            next_wave.push((source_node.id.clone(), d + 1));
                        }
                    }
                }
            }

            wave = next_wave;
        }

        Ok(Subgraph {
            nodes,
            edges,
            roots: vec![node_id.to_string()],
        })
    }

    pub async fn find_path(
        &self,
        from_id: &str,
        to_id: &str,
        edge_kinds: &[EdgeKind],
        max_depth: usize,
    ) -> Result<Option<Vec<PathStep>>> {
        let (from_node, to_node) = tokio::try_join!(
            self.store.get_node_by_id(from_id),
            self.store.get_node_by_id(to_id),
        )?;

        let (Some(from_node), Some(_to_node)) = (from_node, to_node) else {
            return Ok(None);
        };

        let mut visited: HashSet<String> = HashSet::new();
        let mut level: Vec<(String, Vec<PathStep>)> = vec![(
            from_id.to_string(),
            vec![PathStep {
                node: from_node,
                edge: None,
            }],
        )];

        for depth in 0..=max_depth {
            if level.is_empty() {
                break;
            }
            let mut expand: Vec<(String, Vec<PathStep>)> = Vec::new();
            for (nid, path) in level {
                if nid == to_id {
                    return Ok(Some(path));
                }
                if !visited.insert(nid.clone()) {
                    continue;
                }
                expand.push((nid, path));
            }
            if expand.is_empty() || depth == max_depth {
                break;
            }

            let expand_ids: Vec<String> = expand.iter().map(|(id, _)| id.clone()).collect();
            let adjacency = self
                .fetch_adjacency(&expand_ids, TraversalDirection::Outgoing, edge_kinds)
                .await?;

            let mut want_ids: Vec<String> = Vec::new();
            let mut want_set: HashSet<String> = HashSet::new();
            for (nid, _) in &expand {
                if let Some(list) = adjacency.get(nid) {
                    for edge in list {
                        if !visited.contains(&edge.target) && want_set.insert(edge.target.clone()) {
                            want_ids.push(edge.target.clone());
                        }
                    }
                }
            }
            let next_nodes = if want_ids.is_empty() {
                HashMap::new()
            } else {
                self.store.get_nodes_by_ids(&want_ids).await?
            };

            let mut next_level: Vec<(String, Vec<PathStep>)> = Vec::new();
            for (nid, path) in expand {
                if let Some(list) = adjacency.get(&nid) {
                    for edge in list {
                        if visited.contains(&edge.target) {
                            continue;
                        }
                        let Some(next_node) = next_nodes.get(&edge.target) else {
                            continue;
                        };
                        let mut next_path = path.clone();
                        next_path.push(PathStep {
                            node: next_node.clone(),
                            edge: Some(edge.clone()),
                        });
                        next_level.push((edge.target.clone(), next_path));
                    }
                }
            }
            level = next_level;
        }

        Ok(None)
    }

    pub async fn get_ancestors(&self, node_id: &str) -> Result<Vec<GraphNode>> {
        let mut ancestors = Vec::new();
        let mut visited: HashSet<String> = HashSet::new();
        let mut current_id = node_id.to_string();

        while visited.insert(current_id.clone()) {
            let containing = self
                .store
                .get_incoming_edges(&current_id, &[EdgeKind::Contains])
                .await?;
            let Some(first) = containing.first() else {
                break;
            };
            match self.store.get_node_by_id(&first.source).await? {
                Some(parent) => {
                    current_id = parent.id.clone();
                    ancestors.push(parent);
                }
                None => break,
            }
        }

        Ok(ancestors)
    }

    pub async fn get_children(&self, node_id: &str) -> Result<Vec<GraphNode>> {
        let contains = self
            .store
            .get_outgoing_edges(node_id, &[EdgeKind::Contains])
            .await?;
        if contains.is_empty() {
            return Ok(Vec::new());
        }
        let child_ids: Vec<String> = contains.iter().map(|e| e.target.clone()).collect();
        let child_nodes = self.store.get_nodes_by_ids(&child_ids).await?;
        let mut children = Vec::with_capacity(contains.len());
        for edge in contains {
            if let Some(node) = child_nodes.get(&edge.target) {
                children.push(node.clone());
            }
        }
        Ok(children)
    }

    pub async fn get_file_dependencies(
        &self,
        repo_name: &str,
        file_path: &str,
    ) -> Result<Vec<String>> {
        self.store
            .get_dependency_file_paths(repo_name, file_path)
            .await
    }

    pub async fn get_file_dependents(
        &self,
        repo_name: &str,
        file_path: &str,
    ) -> Result<Vec<String>> {
        self.store
            .get_dependent_file_paths(repo_name, file_path)
            .await
    }
}

fn group_adjacency(
    node_ids: &[String],
    direction: TraversalDirection,
    edges: Vec<GraphEdge>,
) -> HashMap<String, Vec<GraphEdge>> {
    let mut map: HashMap<String, Vec<GraphEdge>> = HashMap::with_capacity(node_ids.len());
    for id in node_ids {
        map.entry(id.clone()).or_default();
    }
    for edge in edges {
        match direction {
            TraversalDirection::Outgoing => {
                if let Some(list) = map.get_mut(&edge.source) {
                    list.push(edge);
                }
            }
            TraversalDirection::Incoming => {
                if let Some(list) = map.get_mut(&edge.target) {
                    list.push(edge);
                }
            }
            TraversalDirection::Both => {
                if let Some(list) = map.get_mut(&edge.source) {
                    list.push(edge);
                } else if let Some(list) = map.get_mut(&edge.target) {
                    list.push(edge);
                }
            }
        }
    }
    map
}
