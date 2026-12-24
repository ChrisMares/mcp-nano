CREATE TABLE IF NOT EXISTS graph_nodes (
    id TEXT PRIMARY KEY,
    repo_name TEXT NOT NULL,
    kind TEXT NOT NULL,
    name TEXT NOT NULL,
    qualified_name TEXT NOT NULL,
    file_path TEXT NOT NULL,
    language TEXT NOT NULL,
    start_line INTEGER NOT NULL,
    end_line INTEGER NOT NULL,
    start_column INTEGER NOT NULL DEFAULT 0,
    end_column INTEGER NOT NULL DEFAULT 0,
    docstring TEXT,
    signature TEXT,
    visibility TEXT,
    is_exported INTEGER NOT NULL DEFAULT 0,
    is_async INTEGER NOT NULL DEFAULT 0,
    is_static INTEGER NOT NULL DEFAULT 0,
    is_abstract INTEGER NOT NULL DEFAULT 0,
    decorators TEXT,
    type_parameters TEXT,
    return_type TEXT,
    updated_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS graph_edges (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    repo_name TEXT NOT NULL,
    source TEXT NOT NULL,
    target TEXT NOT NULL,
    kind TEXT NOT NULL,
    metadata TEXT,
    line INTEGER,
    col INTEGER,
    provenance TEXT,
    FOREIGN KEY (source) REFERENCES graph_nodes(id) ON DELETE CASCADE,
    FOREIGN KEY (target) REFERENCES graph_nodes(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS graph_files (
    repo_name TEXT NOT NULL,
    path TEXT NOT NULL,
    content_hash TEXT NOT NULL,
    language TEXT NOT NULL,
    size INTEGER NOT NULL DEFAULT 0,
    modified_at INTEGER NOT NULL DEFAULT 0,
    indexed_at INTEGER NOT NULL,
    node_count INTEGER NOT NULL DEFAULT 0,
    errors TEXT,
    PRIMARY KEY (repo_name, path)
);

CREATE TABLE IF NOT EXISTS graph_unresolved_refs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    repo_name TEXT NOT NULL,
    from_node_id TEXT NOT NULL,
    reference_name TEXT NOT NULL,
    reference_kind TEXT NOT NULL,
    line INTEGER NOT NULL,
    col INTEGER NOT NULL DEFAULT 0,
    candidates TEXT,
    file_path TEXT NOT NULL DEFAULT '',
    language TEXT NOT NULL DEFAULT 'unknown',
    status TEXT NOT NULL DEFAULT 'pending',
    name_tail TEXT NOT NULL DEFAULT '',
    FOREIGN KEY (from_node_id) REFERENCES graph_nodes(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS graph_imports (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    repo_name TEXT NOT NULL,
    file_path TEXT NOT NULL,
    source_specifier TEXT NOT NULL,
    imported_name TEXT NOT NULL,
    local_name TEXT NOT NULL,
    is_default INTEGER NOT NULL DEFAULT 0,
    is_namespace INTEGER NOT NULL DEFAULT 0,
    line INTEGER NOT NULL DEFAULT 0
);

CREATE INDEX IF NOT EXISTS idx_graph_nodes_repo_kind ON graph_nodes(repo_name, kind);
CREATE INDEX IF NOT EXISTS idx_graph_nodes_repo_name ON graph_nodes(repo_name, name);
CREATE INDEX IF NOT EXISTS idx_graph_nodes_repo_lower_name ON graph_nodes(repo_name, lower(name));
CREATE INDEX IF NOT EXISTS idx_graph_nodes_repo_qualified_name ON graph_nodes(repo_name, qualified_name);
CREATE INDEX IF NOT EXISTS idx_graph_nodes_repo_file_line ON graph_nodes(repo_name, file_path, start_line);

CREATE INDEX IF NOT EXISTS idx_graph_edges_repo_kind ON graph_edges(repo_name, kind);
CREATE INDEX IF NOT EXISTS idx_graph_edges_source_kind ON graph_edges(source, kind);
CREATE INDEX IF NOT EXISTS idx_graph_edges_target_kind ON graph_edges(target, kind);
CREATE INDEX IF NOT EXISTS idx_graph_edges_provenance ON graph_edges(provenance);
CREATE UNIQUE INDEX IF NOT EXISTS ux_graph_edges_identity
    ON graph_edges(source, target, kind, IFNULL(line, -1), IFNULL(col, -1));

CREATE INDEX IF NOT EXISTS idx_graph_files_repo_language ON graph_files(repo_name, language);

CREATE INDEX IF NOT EXISTS idx_graph_unresolved_from_node ON graph_unresolved_refs(from_node_id);
CREATE INDEX IF NOT EXISTS idx_graph_unresolved_repo_file ON graph_unresolved_refs(repo_name, file_path);
CREATE INDEX IF NOT EXISTS idx_graph_unresolved_repo_status ON graph_unresolved_refs(repo_name, status);
CREATE INDEX IF NOT EXISTS idx_graph_unresolved_failed_tail
    ON graph_unresolved_refs(repo_name, name_tail) WHERE status = 'failed';

CREATE INDEX IF NOT EXISTS idx_graph_imports_repo_file ON graph_imports(repo_name, file_path);
