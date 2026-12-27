CREATE TABLE IF NOT EXISTS graph_node_semantics (
    node_id TEXT PRIMARY KEY,
    repo_name TEXT NOT NULL,
    cluster_id INTEGER NOT NULL DEFAULT 0,
    cluster_label TEXT NOT NULL DEFAULT '',
    sem_x REAL NOT NULL DEFAULT 0.0,
    sem_y REAL NOT NULL DEFAULT 0.0,
    FOREIGN KEY (node_id) REFERENCES graph_nodes(id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_graph_node_semantics_repo_cluster
    ON graph_node_semantics (repo_name, cluster_id);

CREATE TABLE IF NOT EXISTS graph_semantic_edges (
    repo_name TEXT NOT NULL,
    source TEXT NOT NULL,
    target TEXT NOT NULL,
    score REAL NOT NULL,
    PRIMARY KEY (repo_name, source, target)
);

CREATE INDEX IF NOT EXISTS idx_graph_semantic_edges_repo_source
    ON graph_semantic_edges (repo_name, source, score DESC);
