CREATE TABLE IF NOT EXISTS graph_node_metrics (
    node_id TEXT PRIMARY KEY,
    repo_name TEXT NOT NULL,
    sloc INTEGER NOT NULL DEFAULT 0,
    cyclomatic INTEGER NOT NULL DEFAULT 0,
    cognitive INTEGER NOT NULL DEFAULT 0,
    max_nesting INTEGER NOT NULL DEFAULT 0,
    param_count INTEGER NOT NULL DEFAULT 0,
    symbol_count INTEGER NOT NULL DEFAULT 0,
    total_cyclomatic INTEGER NOT NULL DEFAULT 0,
    total_cognitive INTEGER NOT NULL DEFAULT 0,
    fan_in INTEGER NOT NULL DEFAULT 0,
    fan_out INTEGER NOT NULL DEFAULT 0,
    impact_count INTEGER NOT NULL DEFAULT 0,
    pagerank REAL NOT NULL DEFAULT 0.0,
    in_cycle INTEGER NOT NULL DEFAULT 0,
    cycle_size INTEGER NOT NULL DEFAULT 0,
    hotspot_score REAL NOT NULL DEFAULT 0.0,
    FOREIGN KEY (node_id) REFERENCES graph_nodes(id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_graph_node_metrics_repo_hotspot
    ON graph_node_metrics(repo_name, hotspot_score DESC);
CREATE INDEX IF NOT EXISTS idx_graph_node_metrics_repo_cognitive
    ON graph_node_metrics(repo_name, cognitive DESC);
CREATE INDEX IF NOT EXISTS idx_graph_node_metrics_repo_impact
    ON graph_node_metrics(repo_name, impact_count DESC);
CREATE INDEX IF NOT EXISTS idx_graph_node_metrics_repo_cycle
    ON graph_node_metrics(repo_name, in_cycle) WHERE in_cycle = 1;
