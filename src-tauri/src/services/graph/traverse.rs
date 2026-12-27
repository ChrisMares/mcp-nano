use std::collections::{HashMap, HashSet, VecDeque};

use anyhow::Result;

use super::store::GraphStore;
use super::types::{
    EdgeKind, GraphEdge, GraphNode, NodeKind, PathStep, RelatedNode, Subgraph, TraversalDirection,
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
        if options.limit == 0 {
            return Ok(Subgraph::default());
        }
        let Some(start_node) = self.store.get_node_by_id(start_id).await? else {
            return Ok(Subgraph::default());
        };

        let mut nodes: HashMap<String, GraphNode> = HashMap::new();
        let mut edges: Vec<GraphEdge> = Vec::new();
        let mut visited: HashSet<String> = HashSet::new();
        let mut expanded: HashSet<String> = HashSet::new();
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
                expanded.insert(node.id.clone());

                let mut adjacent_edges: Vec<&GraphEdge> = adjacency
                    .get(&node.id)
                    .map(|list| list.iter().collect())
                    .unwrap_or_default();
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

                    if nodes.contains_key(&adj_edge.source)
                        && nodes.contains_key(&adj_edge.target)
                        && seen_edges.insert(adj_edge.identity_key())
                    {
                        edges.push(adj_edge.clone());
                    }
                }
            }

            for item in next_wave {
                queue.push_back(item);
            }
        }

        // Collect induced edges among included nodes that were not expanded (e.g.
        // frontier nodes at max_depth or when hitting the node limit).
        let unexpanded_ids: Vec<String> = nodes
            .keys()
            .filter(|id| !expanded.contains(*id))
            .cloned()
            .collect();
        if !unexpanded_ids.is_empty() {
            let frontier_adj = self
                .fetch_adjacency(&unexpanded_ids, options.direction, &options.edge_kinds)
                .await?;
            for id in &unexpanded_ids {
                if let Some(list) = frontier_adj.get(id) {
                    for adj_edge in list {
                        if nodes.contains_key(&adj_edge.source)
                            && nodes.contains_key(&adj_edge.target)
                            && seen_edges.insert(adj_edge.identity_key())
                        {
                            edges.push(adj_edge.clone());
                        }
                    }
                }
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

            let mut paired_edges: Vec<(&str, &GraphEdge)> = Vec::new();
            for id in &frontier {
                if let Some(list) = adjacency.get(id) {
                    for edge in list {
                        let neighbor_id = match direction {
                            TraversalDirection::Incoming => edge.source.as_str(),
                            TraversalDirection::Outgoing => edge.target.as_str(),
                            TraversalDirection::Both => {
                                if edge.source == *id {
                                    edge.target.as_str()
                                } else {
                                    edge.source.as_str()
                                }
                            }
                        };
                        paired_edges.push((neighbor_id, edge));
                    }
                }
            }
            if paired_edges.is_empty() {
                break;
            }

            let neighbor_ids: Vec<String> = paired_edges
                .iter()
                .map(|(nid, _)| (*nid).to_string())
                .collect();
            let neighbor_nodes = self.store.get_nodes_by_ids(&neighbor_ids).await?;

            let mut next_frontier: Vec<String> = Vec::new();
            for (neighbor_id, edge) in paired_edges {
                if let Some(neighbor_node) = neighbor_nodes.get(neighbor_id) {
                    if seen.insert(neighbor_id.to_string()) {
                        next_frontier.push(neighbor_id.to_string());
                        result.push(RelatedNode {
                            node: neighbor_node.clone(),
                            edge: edge.clone(),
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
                            nodes.entry(n.id.clone()).or_insert_with(|| n.clone());
                        }
                        if nodes.contains_key(other) {
                            if !visited.contains(other) {
                                next_frontier.push(other.clone());
                            }
                            if seen_edges.insert(edge.identity_key()) {
                                edges.push(edge.clone());
                            }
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
        let mut seen_edges: HashSet<(String, String, EdgeKind, i64, i64)> = HashSet::new();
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

            let container_ids: Vec<String> = expand_ids
                .iter()
                .filter(|id| {
                    nodes
                        .get(*id)
                        .is_some_and(|n| n.kind.is_container() || n.kind == NodeKind::File)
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
                            if !nodes.contains_key(&edge.target)
                                && child_set.insert(edge.target.clone())
                            {
                                child_ids.push(edge.target.clone());
                            }
                        }
                    }
                }
                let children = if child_ids.is_empty() {
                    HashMap::new()
                } else {
                    self.store.get_nodes_by_ids(&child_ids).await?
                };
                for id in &container_ids {
                    let d = depth_of[id];
                    if let Some(list) = contains_adj.get(id) {
                        for edge in list {
                            let child_present = if let Some(child_node) = children.get(&edge.target)
                            {
                                nodes
                                    .entry(child_node.id.clone())
                                    .or_insert_with(|| child_node.clone());
                                true
                            } else {
                                nodes.contains_key(&edge.target)
                            };
                            if child_present {
                                if seen_edges.insert(edge.identity_key()) {
                                    edges.push(edge.clone());
                                }
                                if !visited.contains(&edge.target) {
                                    next_wave.push((edge.target.clone(), d));
                                }
                            }
                        }
                    }
                }
            }

            const IMPACT_INCOMING_KINDS: &[EdgeKind] = &[
                EdgeKind::Calls,
                EdgeKind::Imports,
                EdgeKind::Exports,
                EdgeKind::Extends,
                EdgeKind::Implements,
                EdgeKind::References,
                EdgeKind::Instantiates,
                EdgeKind::TypeOf,
                EdgeKind::Returns,
                EdgeKind::Overrides,
                EdgeKind::Decorates,
            ];
            let incoming_adj = self
                .fetch_adjacency(
                    &expand_ids,
                    TraversalDirection::Incoming,
                    IMPACT_INCOMING_KINDS,
                )
                .await?;
            let mut source_ids: Vec<String> = Vec::new();
            let mut source_set: HashSet<String> = HashSet::new();
            for id in &expand_ids {
                if let Some(list) = incoming_adj.get(id) {
                    for edge in list {
                        if !nodes.contains_key(&edge.source)
                            && source_set.insert(edge.source.clone())
                        {
                            source_ids.push(edge.source.clone());
                        }
                    }
                }
            }
            let sources = if source_ids.is_empty() {
                HashMap::new()
            } else {
                self.store.get_nodes_by_ids(&source_ids).await?
            };

            for id in &expand_ids {
                let d = depth_of[id];
                if let Some(list) = incoming_adj.get(id) {
                    for edge in list {
                        let source_present = if let Some(source_node) = sources.get(&edge.source) {
                            if !nodes.contains_key(&source_node.id) {
                                nodes.insert(source_node.id.clone(), source_node.clone());
                                if !visited.contains(&source_node.id) {
                                    next_wave.push((source_node.id.clone(), d + 1));
                                }
                            }
                            true
                        } else {
                            nodes.contains_key(&edge.source)
                        };
                        if source_present && seen_edges.insert(edge.identity_key()) {
                            edges.push(edge.clone());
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

        if from_id == to_id {
            return Ok(Some(vec![PathStep {
                node: from_node,
                edge: None,
            }]));
        }

        let mut visited: HashSet<String> = HashSet::new();
        visited.insert(from_id.to_string());
        let mut parent_of: HashMap<String, (String, GraphEdge)> = HashMap::new();
        let mut level: Vec<String> = vec![from_id.to_string()];

        let mut found = false;
        for _depth in 0..max_depth {
            if level.is_empty() {
                break;
            }
            let adjacency = self
                .fetch_adjacency(&level, TraversalDirection::Outgoing, edge_kinds)
                .await?;
            let mut next_level: Vec<String> = Vec::new();
            for nid in &level {
                if let Some(list) = adjacency.get(nid) {
                    for edge in list {
                        if visited.insert(edge.target.clone()) {
                            parent_of.insert(edge.target.clone(), (nid.clone(), edge.clone()));
                            if edge.target == to_id {
                                found = true;
                                break;
                            }
                            next_level.push(edge.target.clone());
                        }
                    }
                }
                if found {
                    break;
                }
            }
            if found {
                break;
            }
            level = next_level;
        }

        if !found {
            return Ok(None);
        }

        let mut chain: Vec<(String, Option<GraphEdge>)> = Vec::new();
        let mut cur = to_id.to_string();
        while cur != from_id {
            let Some((prev, edge)) = parent_of.remove(&cur) else {
                return Ok(None);
            };
            chain.push((cur, Some(edge)));
            cur = prev;
        }
        chain.push((from_id.to_string(), None));
        chain.reverse();

        let need_ids: Vec<String> = chain
            .iter()
            .skip(1)
            .map(|(id, _)| id.clone())
            .collect();
        let mut loaded = self.store.get_nodes_by_ids(&need_ids).await?;
        loaded.insert(from_id.to_string(), from_node);

        let mut steps = Vec::with_capacity(chain.len());
        for (nid, edge) in chain {
            let Some(node) = loaded.remove(&nid) else {
                return Ok(None);
            };
            steps.push(PathStep { node, edge });
        }
        Ok(Some(steps))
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
        children.sort_by(|a, b| {
            a.start_line
                .cmp(&b.start_line)
                .then_with(|| a.name.cmp(&b.name))
                .then_with(|| a.id.cmp(&b.id))
        });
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
                let same_endpoints = edge.source == edge.target;
                let has_source = map.contains_key(&edge.source);
                let has_target = !same_endpoints && map.contains_key(&edge.target);
                if has_source && has_target {
                    if let Some(list) = map.get_mut(&edge.source) {
                        list.push(edge.clone());
                    }
                    if let Some(list) = map.get_mut(&edge.target) {
                        list.push(edge);
                    }
                } else if let Some(list) = map.get_mut(&edge.source) {
                    list.push(edge);
                } else if let Some(list) = map.get_mut(&edge.target) {
                    list.push(edge);
                }
            }
        }
    }
    map
}
