use std::collections::HashMap;
use std::str::FromStr;
use std::sync::Arc;

use anyhow::{Context, Result};
use sqlx::{QueryBuilder, Row, Sqlite, SqlitePool, Transaction};
use tokio::sync::OnceCell;
use tokio_util::sync::CancellationToken;

use super::types::{
    reference_name_tail, CrossFileIncomingEdge, EdgeKind, EdgeProvenance, FileExtraction,
    GraphEdge, GraphFile, GraphImport, GraphNode, NodeDegreeSummary, NodeKind, NodeMetrics,
    NodeSortBy, RefStatus, RepoGraphStats, TraversalDirection, UnresolvedRef,
};
use crate::worker::cancel::JobCancelled;

const SQLITE_PARAM_CHUNK_SIZE: usize = 500;
const TX_BATCH_ROWS: usize = 4_000;
const NODES_PER_STMT: usize = 40;
const METRICS_PER_STMT: usize = 40;
const EDGES_PER_STMT: usize = 100;
const IMPORTS_PER_STMT: usize = 100;
const REFS_PER_STMT: usize = 80;

pub fn file_extension_label(file_path: &str) -> String {
    let file_name = file_path
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(file_path);
    match std::path::Path::new(file_name)
        .extension()
        .and_then(|e| e.to_str())
    {
        Some(ext) if !ext.is_empty() => format!(".{}", ext.to_ascii_lowercase()),
        _ => "(no ext)".to_string(),
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NodeRichMetadata {
    pub docstring: Option<String>,
    pub signature: Option<String>,
    pub visibility: Option<String>,
    pub is_exported: bool,
    pub is_default_export: bool,
    pub is_async: bool,
    pub is_static: bool,
    pub is_abstract: bool,
    pub decorators: Vec<String>,
    pub type_parameters: Vec<String>,
    pub return_type: Option<String>,
}

impl NodeRichMetadata {
    pub fn apply_to(&self, node: &mut GraphNode) {
        node.docstring = self.docstring.clone();
        node.signature = self.signature.clone();
        node.visibility = self.visibility.clone();
        node.is_exported = self.is_exported;
        node.is_default_export = self.is_default_export;
        node.is_async = self.is_async;
        node.is_static = self.is_static;
        node.is_abstract = self.is_abstract;
        node.decorators = self.decorators.clone();
        node.type_parameters = self.type_parameters.clone();
        node.return_type = self.return_type.clone();
    }
}

pub type FastNodeDetailsResult = (
    NodeDegreeSummary,
    Option<GraphFile>,
    Vec<GraphNode>,
    Vec<String>,
    Option<NodeRichMetadata>,
);

pub type RepoSnapshotRaw = (
    Vec<GraphNode>,
    HashMap<String, usize>,
    Vec<(u32, u32, EdgeKind)>,
);

#[derive(Clone)]
pub struct GraphStore {
    pool: SqlitePool,
    has_metrics_table: Arc<OnceCell<bool>>,
}

impl GraphStore {
    pub fn new(pool: SqlitePool) -> Self {
        Self {
            pool,
            has_metrics_table: Arc::new(OnceCell::new()),
        }
    }

    pub async fn has_metrics_table(&self) -> bool {
        *self
            .has_metrics_table
            .get_or_init(|| async {
                sqlx::query_scalar::<_, i64>(
                    "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'graph_node_metrics' LIMIT 1",
                )
                .fetch_optional(&self.pool)
                .await
                .ok()
                .flatten()
                .is_some()
            })
            .await
    }

    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    pub async fn upsert_nodes(&self, nodes: &[GraphNode]) -> Result<()> {
        for batch in nodes.chunks(TX_BATCH_ROWS) {
            let mut tx = self.pool.begin().await.context("begin upsert_nodes tx")?;
            upsert_nodes_tx(&mut tx, batch).await?;
            tx.commit().await.context("commit upsert_nodes tx")?;
            tokio::task::yield_now().await;
        }
        Ok(())
    }

    pub async fn insert_edges(&self, edges: &[GraphEdge]) -> Result<()> {
        for batch in edges.chunks(TX_BATCH_ROWS) {
            let mut tx = self.pool.begin().await.context("begin insert_edges tx")?;
            insert_edges_tx(&mut tx, batch).await?;
            tx.commit().await.context("commit insert_edges tx")?;
            tokio::task::yield_now().await;
        }
        Ok(())
    }

    pub async fn upsert_file(&self, file: &GraphFile) -> Result<()> {
        let mut tx = self.pool.begin().await.context("begin upsert_file tx")?;
        upsert_file_tx(&mut tx, file).await?;
        tx.commit().await.context("commit upsert_file tx")
    }

    pub async fn insert_imports(&self, imports: &[GraphImport]) -> Result<()> {
        for batch in imports.chunks(TX_BATCH_ROWS) {
            let mut tx = self.pool.begin().await.context("begin insert_imports tx")?;
            insert_imports_tx(&mut tx, batch).await?;
            tx.commit().await.context("commit insert_imports tx")?;
            tokio::task::yield_now().await;
        }
        Ok(())
    }

    pub async fn insert_unresolved_refs(&self, refs: &[UnresolvedRef]) -> Result<()> {
        for batch in refs.chunks(TX_BATCH_ROWS) {
            let mut tx = self
                .pool
                .begin()
                .await
                .context("begin insert_unresolved_refs tx")?;
            insert_unresolved_refs_tx(&mut tx, batch).await?;
            tx.commit()
                .await
                .context("commit insert_unresolved_refs tx")?;
            tokio::task::yield_now().await;
        }
        Ok(())
    }

    pub async fn replace_repo_extraction(
        &self,
        repo_name: &str,
        extractions: &[FileExtraction],
    ) -> Result<()> {
        let unresolved: Vec<UnresolvedRef> = extractions
            .iter()
            .flat_map(|e| e.unresolved_refs.iter().cloned())
            .collect();
        self.replace_repo_resolved(
            repo_name,
            extractions,
            &[],
            &unresolved,
            &CancellationToken::new(),
        )
        .await
    }

    pub async fn replace_repo_resolved(
        &self,
        repo_name: &str,
        extractions: &[FileExtraction],
        resolved_edges: &[GraphEdge],
        unresolved_refs: &[UnresolvedRef],
        cancel: &CancellationToken,
    ) -> Result<()> {
        self.replace_repo_resolved_with_metrics(
            repo_name,
            extractions,
            resolved_edges,
            unresolved_refs,
            None,
            cancel,
        )
        .await
    }

    pub async fn replace_repo_resolved_with_metrics(
        &self,
        repo_name: &str,
        extractions: &[FileExtraction],
        resolved_edges: &[GraphEdge],
        unresolved_refs: &[UnresolvedRef],
        metrics: Option<&HashMap<String, NodeMetrics>>,
        cancel: &CancellationToken,
    ) -> Result<()> {
        if cancel.is_cancelled() {
            return Err(JobCancelled.into());
        }
        let has_metrics = self.has_metrics_table().await;
        let mut tx = self
            .pool
            .begin()
            .await
            .context("begin replace_repo_resolved tx")?;
        delete_repo_tx(&mut tx, repo_name, has_metrics).await?;

        let mut file_buf: Vec<&GraphFile> = Vec::new();
        let mut node_buf: Vec<&GraphNode> = Vec::new();
        for ext in extractions {
            if let Some(file) = &ext.file {
                file_buf.push(file);
            }
            node_buf.extend(ext.nodes.iter());
            if node_buf.len() >= TX_BATCH_ROWS {
                if cancel.is_cancelled() {
                    return Err(JobCancelled.into());
                }
                let files = std::mem::take(&mut file_buf);
                upsert_files_tx(&mut tx, &files).await?;
                upsert_node_refs_tx(&mut tx, &node_buf).await?;
                node_buf.clear();
            }
        }
        if !file_buf.is_empty() || !node_buf.is_empty() {
            if cancel.is_cancelled() {
                return Err(JobCancelled.into());
            }
            let files = std::mem::take(&mut file_buf);
            upsert_files_tx(&mut tx, &files).await?;
            upsert_node_refs_tx(&mut tx, &node_buf).await?;
        }

        let mut edge_buf: Vec<&GraphEdge> = Vec::with_capacity(TX_BATCH_ROWS);
        for edge in extractions
            .iter()
            .flat_map(|e| e.edges.iter())
            .chain(resolved_edges.iter())
        {
            edge_buf.push(edge);
            if edge_buf.len() >= TX_BATCH_ROWS {
                if cancel.is_cancelled() {
                    return Err(JobCancelled.into());
                }
                insert_edge_refs_tx(&mut tx, &edge_buf).await?;
                edge_buf.clear();
            }
        }
        if !edge_buf.is_empty() {
            if cancel.is_cancelled() {
                return Err(JobCancelled.into());
            }
            insert_edge_refs_tx(&mut tx, &edge_buf).await?;
        }

        let mut import_buf: Vec<&GraphImport> = Vec::with_capacity(TX_BATCH_ROWS);
        for imp in extractions.iter().flat_map(|e| e.imports.iter()) {
            import_buf.push(imp);
            if import_buf.len() >= TX_BATCH_ROWS {
                if cancel.is_cancelled() {
                    return Err(JobCancelled.into());
                }
                insert_import_refs_tx(&mut tx, &import_buf).await?;
                import_buf.clear();
            }
        }
        if !import_buf.is_empty() {
            if cancel.is_cancelled() {
                return Err(JobCancelled.into());
            }
            insert_import_refs_tx(&mut tx, &import_buf).await?;
        }

        for batch in unresolved_refs.chunks(TX_BATCH_ROWS) {
            if cancel.is_cancelled() {
                return Err(JobCancelled.into());
            }
            insert_unresolved_refs_tx(&mut tx, batch).await?;
        }

        if has_metrics {
            if let Some(metrics_map) = metrics {
                let pairs: Vec<(&str, &NodeMetrics)> = metrics_map
                    .iter()
                    .map(|(k, v)| (k.as_str(), v))
                    .collect();
                for batch in pairs.chunks(TX_BATCH_ROWS) {
                    if cancel.is_cancelled() {
                        return Err(JobCancelled.into());
                    }
                    upsert_metrics_tx(&mut tx, repo_name, batch).await?;
                }
            }
        }

        if cancel.is_cancelled() {
            return Err(JobCancelled.into());
        }
        tx.commit()
            .await
            .context("commit replace_repo_resolved tx")?;

        Ok(())
    }

    pub async fn replace_repo_metrics(
        &self,
        repo_name: &str,
        metrics: &HashMap<String, NodeMetrics>,
    ) -> Result<()> {
        if !self.has_metrics_table().await {
            return Ok(());
        }
        let mut tx = self
            .pool
            .begin()
            .await
            .context("begin replace_repo_metrics tx")?;
        sqlx::query("DELETE FROM graph_node_metrics WHERE repo_name = ?")
            .bind(repo_name)
            .execute(&mut *tx)
            .await
            .context("clearing graph_node_metrics for repo")?;
        let pairs: Vec<(&str, &NodeMetrics)> = metrics
            .iter()
            .map(|(k, v)| (k.as_str(), v))
            .collect();
        for batch in pairs.chunks(TX_BATCH_ROWS) {
            upsert_metrics_tx(&mut tx, repo_name, batch).await?;
        }
        tx.commit()
            .await
            .context("commit replace_repo_metrics tx")?;
        Ok(())
    }

    pub async fn replace_file_extraction(
        &self,
        repo_name: &str,
        file_path: &str,
        extraction: &FileExtraction,
    ) -> Result<Vec<CrossFileIncomingEdge>> {
        let has_metrics = self.has_metrics_table().await;
        let mut tx = self
            .pool
            .begin()
            .await
            .context("begin replace_file_extraction tx")?;

        let incoming_snapshot =
            get_cross_file_incoming_edges_tx(&mut tx, repo_name, file_path).await?;

        delete_file_tx(&mut tx, repo_name, file_path).await?;

        if let Some(file) = &extraction.file {
            upsert_file_tx(&mut tx, file).await?;
        }
        upsert_nodes_tx(&mut tx, &extraction.nodes).await?;
        if has_metrics && !extraction.nodes.is_empty() {
            let pairs: Vec<(&str, &NodeMetrics)> = extraction
                .nodes
                .iter()
                .map(|n| (n.id.as_str(), &n.metrics))
                .collect();
            upsert_metrics_tx(&mut tx, repo_name, &pairs).await?;
        }
        insert_edges_tx(&mut tx, &extraction.edges).await?;
        insert_imports_tx(&mut tx, &extraction.imports).await?;
        insert_unresolved_refs_tx(&mut tx, &extraction.unresolved_refs).await?;

        tx.commit()
            .await
            .context("commit replace_file_extraction tx")?;

        Ok(incoming_snapshot)
    }

    pub async fn mark_unresolved_resolved(&self, row_ids: &[i64]) -> Result<()> {
        for batch in row_ids.chunks(TX_BATCH_ROWS) {
            let mut tx = self
                .pool
                .begin()
                .await
                .context("begin mark_unresolved_resolved tx")?;
            for chunk in batch.chunks(SQLITE_PARAM_CHUNK_SIZE) {
                let mut qb =
                    QueryBuilder::<Sqlite>::new("DELETE FROM graph_unresolved_refs WHERE id IN (");
                let mut separated = qb.separated(", ");
                for id in chunk {
                    separated.push_bind(*id);
                }
                separated.push_unseparated(")");
                qb.build()
                    .execute(&mut *tx)
                    .await
                    .context("deleting resolved unresolved_refs")?;
            }
            tx.commit()
                .await
                .context("commit mark_unresolved_resolved tx")?;
            tokio::task::yield_now().await;
        }
        Ok(())
    }

    pub async fn mark_unresolved_failed(&self, row_ids: &[i64]) -> Result<()> {
        for batch in row_ids.chunks(TX_BATCH_ROWS) {
            let mut tx = self
                .pool
                .begin()
                .await
                .context("begin mark_unresolved_failed tx")?;
            for chunk in batch.chunks(SQLITE_PARAM_CHUNK_SIZE) {
                let mut qb = QueryBuilder::<Sqlite>::new(
                    "UPDATE graph_unresolved_refs SET status = 'failed' WHERE id IN (",
                );
                let mut separated = qb.separated(", ");
                for id in chunk {
                    separated.push_bind(*id);
                }
                separated.push_unseparated(")");
                qb.build()
                    .execute(&mut *tx)
                    .await
                    .context("marking unresolved_refs failed")?;
            }
            tx.commit()
                .await
                .context("commit mark_unresolved_failed tx")?;
            tokio::task::yield_now().await;
        }
        Ok(())
    }

    pub async fn delete_repo(&self, repo_name: &str) -> Result<()> {
        let has_metrics = self.has_metrics_table().await;
        let mut tx = self.pool.begin().await.context("begin delete_repo tx")?;
        delete_repo_tx(&mut tx, repo_name, has_metrics).await?;
        tx.commit().await.context("commit delete_repo tx")
    }

    pub async fn delete_file(&self, repo_name: &str, file_path: &str) -> Result<()> {
        let mut tx = self.pool.begin().await.context("begin delete_file tx")?;
        let incoming = get_cross_file_incoming_edges_tx(&mut tx, repo_name, file_path).await?;
        delete_file_tx(&mut tx, repo_name, file_path).await?;
        if !incoming.is_empty() {
            let resurrected: Vec<UnresolvedRef> = incoming
                .into_iter()
                .map(|snap| resurrected_ref_from_snapshot(repo_name, snap))
                .collect();
            insert_unresolved_refs_tx(&mut tx, &resurrected).await?;
        }
        tx.commit().await.context("commit delete_file tx")
    }

    pub async fn clear_all(&self) -> Result<()> {
        let has_metrics = self.has_metrics_table().await;
        let mut tx = self.pool.begin().await.context("begin clear_all tx")?;
        if has_metrics {
            sqlx::query("DELETE FROM graph_node_metrics")
                .execute(&mut *tx)
                .await
                .context("clearing graph_node_metrics")?;
        }
        sqlx::query("DELETE FROM graph_semantic_edges")
            .execute(&mut *tx)
            .await
            .context("clearing graph_semantic_edges")?;
        sqlx::query("DELETE FROM graph_node_semantics")
            .execute(&mut *tx)
            .await
            .context("clearing graph_node_semantics")?;
        sqlx::query("DELETE FROM graph_edges")
            .execute(&mut *tx)
            .await
            .context("clearing graph_edges")?;
        sqlx::query("DELETE FROM graph_unresolved_refs")
            .execute(&mut *tx)
            .await
            .context("clearing graph_unresolved_refs")?;
        sqlx::query("DELETE FROM graph_imports")
            .execute(&mut *tx)
            .await
            .context("clearing graph_imports")?;
        sqlx::query("DELETE FROM graph_files")
            .execute(&mut *tx)
            .await
            .context("clearing graph_files")?;
        sqlx::query("DELETE FROM graph_nodes")
            .execute(&mut *tx)
            .await
            .context("clearing graph_nodes")?;
        tx.commit().await.context("commit clear_all tx")
    }

    pub async fn get_repo_metrics_map_for_kinds(
        &self,
        repo_name: &str,
        kinds: &[NodeKind],
    ) -> Result<HashMap<String, NodeMetrics>> {
        if kinds.is_empty() || !self.has_metrics_table().await {
            return Ok(HashMap::new());
        }
        let mut qb = QueryBuilder::<Sqlite>::new(
            "SELECT m.node_id, m.sloc, m.cyclomatic, m.cognitive, m.max_nesting, m.param_count, \
                    m.symbol_count, m.total_cyclomatic, m.total_cognitive, m.fan_in, m.fan_out, \
                    m.impact_count, m.pagerank, m.in_cycle, m.cycle_size, m.hotspot_score \
             FROM graph_nodes n \
             CROSS JOIN graph_node_metrics m ON m.node_id = n.id \
             WHERE n.repo_name = ",
        );
        qb.push_bind(repo_name);
        qb.push(" AND n.kind IN (");
        {
            let mut sep = qb.separated(", ");
            for kind in kinds {
                sep.push_bind(kind.as_str());
            }
        }
        qb.push(")");
        let rows = qb
            .build()
            .fetch_all(&self.pool)
            .await
            .context("get_repo_metrics_map_for_kinds")?;
        let mut out = HashMap::with_capacity(rows.len());
        for row in rows {
            let id: String = row.try_get(0)?;
            out.insert(
                id,
                NodeMetrics {
                    sloc: row.try_get(1)?,
                    cyclomatic: row.try_get(2)?,
                    cognitive: row.try_get(3)?,
                    max_nesting: row.try_get(4)?,
                    param_count: row.try_get(5)?,
                    symbol_count: row.try_get(6)?,
                    total_cyclomatic: row.try_get(7)?,
                    total_cognitive: row.try_get(8)?,
                    fan_in: row.try_get(9)?,
                    fan_out: row.try_get(10)?,
                    impact_count: row.try_get(11)?,
                    pagerank: row.try_get(12)?,
                    in_cycle: row.try_get::<i64, _>(13)? != 0,
                    cycle_size: row.try_get(14)?,
                    hotspot_score: row.try_get(15)?,
                },
            );
        }
        Ok(out)
    }

    pub async fn get_repo_metrics_map(
        &self,
        repo_name: &str,
    ) -> Result<HashMap<String, NodeMetrics>> {
        if !self.has_metrics_table().await {
            return Ok(HashMap::new());
        }
        let rows = sqlx::query(
            "SELECT node_id, sloc, cyclomatic, cognitive, max_nesting, param_count, \
                    symbol_count, total_cyclomatic, total_cognitive, fan_in, fan_out, \
                    impact_count, pagerank, in_cycle, cycle_size, hotspot_score \
             FROM graph_node_metrics WHERE repo_name = ?",
        )
        .bind(repo_name)
        .fetch_all(&self.pool)
        .await
        .context("get_repo_metrics_map")?;
        let mut out = HashMap::with_capacity(rows.len());
        for row in rows {
            let id: String = row.try_get(0)?;
            out.insert(
                id,
                NodeMetrics {
                    sloc: row.try_get(1)?,
                    cyclomatic: row.try_get(2)?,
                    cognitive: row.try_get(3)?,
                    max_nesting: row.try_get(4)?,
                    param_count: row.try_get(5)?,
                    symbol_count: row.try_get(6)?,
                    total_cyclomatic: row.try_get(7)?,
                    total_cognitive: row.try_get(8)?,
                    fan_in: row.try_get(9)?,
                    fan_out: row.try_get(10)?,
                    impact_count: row.try_get(11)?,
                    pagerank: row.try_get(12)?,
                    in_cycle: row.try_get::<i64, _>(13)? != 0,
                    cycle_size: row.try_get(14)?,
                    hotspot_score: row.try_get(15)?,
                },
            );
        }
        Ok(out)
    }

    async fn attach_metrics_to_vec(&self, nodes: &mut [GraphNode]) -> Result<()> {
        if nodes.is_empty() || !self.has_metrics_table().await {
            return Ok(());
        }
        let ids: Vec<&str> = nodes.iter().map(|n| n.id.as_str()).collect();
        let map = self.fetch_metrics_for_ids(&ids).await?;
        for node in nodes.iter_mut() {
            if let Some(m) = map.get(&node.id) {
                node.metrics = m.clone();
            }
        }
        Ok(())
    }

    async fn attach_metrics_to_map(&self, nodes: &mut HashMap<String, GraphNode>) -> Result<()> {
        if nodes.is_empty() || !self.has_metrics_table().await {
            return Ok(());
        }
        let ids: Vec<&str> = nodes.keys().map(String::as_str).collect();
        let map = self.fetch_metrics_for_ids(&ids).await?;
        for (id, node) in nodes.iter_mut() {
            if let Some(m) = map.get(id) {
                node.metrics = m.clone();
            }
        }
        Ok(())
    }

    pub async fn attach_repo_semantics_to_map(
        &self,
        repo_name: &str,
        nodes: &mut HashMap<String, GraphNode>,
    ) -> Result<()> {
        if nodes.is_empty() {
            return Ok(());
        }
        let rows = sqlx::query(
            "SELECT node_id, cluster_id, cluster_label, sem_x, sem_y \
             FROM graph_node_semantics \
             WHERE repo_name = ?",
        )
        .bind(repo_name)
        .fetch_all(&self.pool)
        .await
        .context("attach_repo_semantics_to_map")?;
        for row in rows {
            let id: String = row.try_get(0)?;
            if let Some(node) = nodes.get_mut(&id) {
                node.semantic_cluster = Some(row.try_get(1)?);
                node.semantic_label = Some(row.try_get(2)?);
                node.semantic_x = Some(row.try_get::<f64, _>(3)? as f32);
                node.semantic_y = Some(row.try_get::<f64, _>(4)? as f32);
            }
        }
        Ok(())
    }

    pub async fn attach_semantics_to_map(
        &self,
        nodes: &mut HashMap<String, GraphNode>,
    ) -> Result<()> {
        if nodes.is_empty() {
            return Ok(());
        }
        let ids: Vec<String> = nodes.keys().cloned().collect();
        for chunk in ids.chunks(SQLITE_PARAM_CHUNK_SIZE) {
            let ids_json = serde_json::to_string(chunk).context("serialize semantic node_ids")?;
            let rows = sqlx::query(
                "SELECT node_id, cluster_id, cluster_label, sem_x, sem_y \
                 FROM graph_node_semantics \
                 WHERE node_id IN (SELECT value FROM json_each(?))",
            )
            .bind(&ids_json)
            .fetch_all(&self.pool)
            .await
            .context("attach_semantics_to_map")?;
            for row in rows {
                let id: String = row.try_get("node_id")?;
                if let Some(node) = nodes.get_mut(&id) {
                    node.semantic_cluster = Some(row.try_get("cluster_id")?);
                    node.semantic_label = Some(row.try_get("cluster_label")?);
                    node.semantic_x = Some(row.try_get::<f64, _>("sem_x")? as f32);
                    node.semantic_y = Some(row.try_get::<f64, _>("sem_y")? as f32);
                }
            }
        }
        Ok(())
    }

    pub async fn attach_semantics_to_vec(&self, nodes: &mut [GraphNode]) -> Result<()> {
        if nodes.is_empty() {
            return Ok(());
        }
        let ids: Vec<&str> = nodes.iter().map(|n| n.id.as_str()).collect();
        let mut map = HashMap::with_capacity(ids.len());
        for chunk in ids.chunks(SQLITE_PARAM_CHUNK_SIZE) {
            let ids_json = serde_json::to_string(chunk).context("serialize semantic node_ids")?;
            let rows = sqlx::query(
                "SELECT node_id, cluster_id, cluster_label, sem_x, sem_y \
                 FROM graph_node_semantics \
                 WHERE node_id IN (SELECT value FROM json_each(?))",
            )
            .bind(&ids_json)
            .fetch_all(&self.pool)
            .await
            .context("attach_semantics_to_vec")?;
            for row in rows {
                map.insert(
                    row.try_get::<String, _>("node_id")?,
                    (
                        row.try_get::<i64, _>("cluster_id")?,
                        row.try_get::<String, _>("cluster_label")?,
                        row.try_get::<f64, _>("sem_x")? as f32,
                        row.try_get::<f64, _>("sem_y")? as f32,
                    ),
                );
            }
        }
        for node in nodes.iter_mut() {
            if let Some((cid, label, x, y)) = map.get(&node.id) {
                node.semantic_cluster = Some(*cid);
                node.semantic_label = Some(label.clone());
                node.semantic_x = Some(*x);
                node.semantic_y = Some(*y);
            }
        }
        Ok(())
    }

    pub async fn get_semantic_neighbors(
        &self,
        repo_name: &str,
        node_id: &str,
        limit: usize,
    ) -> Result<Vec<(String, f64)>> {
        let rows = sqlx::query(
            "SELECT neighbor, score FROM ( \
                 SELECT target AS neighbor, score FROM graph_semantic_edges \
                 WHERE repo_name = ? AND source = ? \
                 UNION \
                 SELECT source AS neighbor, score FROM graph_semantic_edges \
                 WHERE repo_name = ? AND target = ? \
             ) ORDER BY score DESC LIMIT ?",
        )
        .bind(repo_name)
        .bind(node_id)
        .bind(repo_name)
        .bind(node_id)
        .bind(limit.max(1) as i64)
        .fetch_all(&self.pool)
        .await
        .context("get_semantic_neighbors")?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            out.push((row.try_get("neighbor")?, row.try_get("score")?));
        }
        Ok(out)
    }

    pub async fn get_semantic_edges(&self, repo_name: &str) -> Result<Vec<(String, String, f64)>> {
        let rows = sqlx::query(
            "SELECT source, target, score FROM graph_semantic_edges \
             WHERE repo_name = ? ORDER BY score DESC",
        )
        .bind(repo_name)
        .fetch_all(&self.pool)
        .await
        .context("get_semantic_edges")?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            out.push((
                row.try_get("source")?,
                row.try_get("target")?,
                row.try_get("score")?,
            ));
        }
        Ok(out)
    }

    async fn fetch_metrics_for_ids(&self, ids: &[&str]) -> Result<HashMap<String, NodeMetrics>> {
        let mut out = HashMap::with_capacity(ids.len());
        for chunk in ids.chunks(SQLITE_PARAM_CHUNK_SIZE) {
            let ids_json = serde_json::to_string(chunk).context("serialize metric node_ids")?;
            let rows = sqlx::query(
                "SELECT * FROM graph_node_metrics WHERE node_id IN (SELECT value FROM json_each(?))",
            )
            .bind(&ids_json)
            .fetch_all(&self.pool)
            .await
            .context("fetch_metrics_for_ids")?;
            for row in rows {
                let id: String = row.try_get("node_id")?;
                out.insert(id, row_to_metrics(&row)?);
            }
        }
        Ok(out)
    }

    pub async fn get_node_by_id(&self, id: &str) -> Result<Option<GraphNode>> {
        let row = sqlx::query("SELECT * FROM graph_nodes WHERE id = ?")
            .bind(id)
            .fetch_optional(&self.pool)
            .await
            .context("get_node_by_id")?;
        let Some(mut node) = row.map(row_to_node).transpose()? else {
            return Ok(None);
        };
        if self.has_metrics_table().await {
            if let Some(mrow) =
                sqlx::query("SELECT * FROM graph_node_metrics WHERE node_id = ?")
                    .bind(&node.id)
                    .fetch_optional(&self.pool)
                    .await
                    .context("get_node_by_id metrics")?
            {
                node.metrics = row_to_metrics(&mrow)?;
            }
        }
        Ok(Some(node))
    }

    async fn get_nodes_by_ids_raw(&self, ids: &[String]) -> Result<HashMap<String, GraphNode>> {
        let mut out = HashMap::new();
        if ids.is_empty() {
            return Ok(out);
        }
        for chunk in ids.chunks(SQLITE_PARAM_CHUNK_SIZE) {
            let mut qb = QueryBuilder::<Sqlite>::new("SELECT * FROM graph_nodes WHERE id IN (");
            let mut separated = qb.separated(", ");
            for id in chunk {
                separated.push_bind(id);
            }
            separated.push_unseparated(")");
            let rows = qb
                .build()
                .fetch_all(&self.pool)
                .await
                .context("get_nodes_by_ids")?;
            for row in rows {
                let node = row_to_node(row)?;
                out.insert(node.id.clone(), node);
            }
        }
        Ok(out)
    }

    pub async fn get_nodes_by_ids(&self, ids: &[String]) -> Result<HashMap<String, GraphNode>> {
        let mut out = self.get_nodes_by_ids_raw(ids).await?;
        self.attach_metrics_to_map(&mut out).await?;
        Ok(out)
    }

    pub async fn get_nodes_by_file(
        &self,
        repo_name: &str,
        file_path: &str,
    ) -> Result<Vec<GraphNode>> {
        let rows = sqlx::query(
            "SELECT * FROM graph_nodes WHERE repo_name = ? AND file_path = ? ORDER BY start_line ASC, start_column ASC",
        )
        .bind(repo_name)
        .bind(file_path)
        .fetch_all(&self.pool)
        .await
        .context("get_nodes_by_file")?;
        rows.into_iter().map(row_to_node).collect()
    }

    pub async fn get_nodes_by_kind(
        &self,
        repo_name: &str,
        kind: NodeKind,
    ) -> Result<Vec<GraphNode>> {
        let rows = sqlx::query(
            "SELECT * FROM graph_nodes WHERE repo_name = ? AND kind = ? ORDER BY file_path ASC, start_line ASC",
        )
        .bind(repo_name)
        .bind(kind.as_str())
        .fetch_all(&self.pool)
        .await
        .context("get_nodes_by_kind")?;
        rows.into_iter().map(row_to_node).collect()
    }

    pub async fn get_nodes_by_name(&self, repo_name: &str, name: &str) -> Result<Vec<GraphNode>> {
        let rows = sqlx::query(
            "SELECT * FROM graph_nodes WHERE repo_name = ? AND name = ? ORDER BY file_path ASC, start_line ASC",
        )
        .bind(repo_name)
        .bind(name)
        .fetch_all(&self.pool)
        .await
        .context("get_nodes_by_name")?;
        rows.into_iter().map(row_to_node).collect()
    }

    pub async fn get_nodes_by_lower_name(
        &self,
        repo_name: &str,
        name: &str,
    ) -> Result<Vec<GraphNode>> {
        let lower = name.to_lowercase();
        let rows = sqlx::query(
            "SELECT * FROM graph_nodes WHERE repo_name = ? AND lower(name) = ? ORDER BY file_path ASC, start_line ASC",
        )
        .bind(repo_name)
        .bind(lower)
        .fetch_all(&self.pool)
        .await
        .context("get_nodes_by_lower_name")?;
        rows.into_iter().map(row_to_node).collect()
    }

    pub async fn get_nodes_by_qualified_name(
        &self,
        repo_name: &str,
        qualified_name: &str,
    ) -> Result<Vec<GraphNode>> {
        let rows = sqlx::query(
            "SELECT * FROM graph_nodes WHERE repo_name = ? AND qualified_name = ? ORDER BY file_path ASC, start_line ASC",
        )
        .bind(repo_name)
        .bind(qualified_name)
        .fetch_all(&self.pool)
        .await
        .context("get_nodes_by_qualified_name")?;
        rows.into_iter().map(row_to_node).collect()
    }

    pub async fn find_nodes_by_target(
        &self,
        allowed_repos: &[String],
        target: &str,
    ) -> Result<Vec<GraphNode>> {
        if let Some(node) = self.get_node_by_id(target).await? {
            if allowed_repos.is_empty() || allowed_repos.iter().any(|r| r == &node.repo_name) {
                return Ok(vec![node]);
            }
            return Ok(Vec::new());
        }

        let by_qname = self
            .query_nodes_across_repos(allowed_repos, "qualified_name = ", target)
            .await?;
        if !by_qname.is_empty() {
            return Ok(by_qname);
        }

        let by_file = self
            .query_nodes_across_repos(allowed_repos, "kind = 'file' AND file_path = ", target)
            .await?;
        if !by_file.is_empty() {
            return Ok(by_file);
        }

        let by_name = self
            .query_nodes_across_repos(allowed_repos, "name = ", target)
            .await?;
        if !by_name.is_empty() {
            return Ok(by_name);
        }

        let lower = target.to_lowercase();
        self.query_nodes_across_repos(allowed_repos, "lower(name) = ", &lower)
            .await
    }

    async fn query_nodes_across_repos(
        &self,
        allowed_repos: &[String],
        predicate: &str,
        value: &str,
    ) -> Result<Vec<GraphNode>> {
        let mut qb = QueryBuilder::<Sqlite>::new("SELECT * FROM graph_nodes WHERE ");
        qb.push(predicate);
        qb.push_bind(value);
        if !allowed_repos.is_empty() {
            qb.push(" AND repo_name IN (");
            let mut separated = qb.separated(", ");
            for repo in allowed_repos {
                separated.push_bind(repo);
            }
            separated.push_unseparated(")");
        }
        qb.push(" ORDER BY repo_name ASC, file_path ASC, start_line ASC");
        let rows = qb
            .build()
            .fetch_all(&self.pool)
            .await
            .context("query_nodes_across_repos")?;
        rows.into_iter().map(row_to_node).collect()
    }

    pub async fn get_outgoing_edges(
        &self,
        source_id: &str,
        kinds: &[EdgeKind],
    ) -> Result<Vec<GraphEdge>> {
        let mut qb = QueryBuilder::<Sqlite>::new("SELECT * FROM graph_edges WHERE source = ");
        qb.push_bind(source_id);
        push_edge_kind_filter(&mut qb, kinds);
        qb.push(" ORDER BY kind, target, line, col");
        let rows = qb
            .build()
            .fetch_all(&self.pool)
            .await
            .context("get_outgoing_edges")?;
        rows.into_iter().map(row_to_edge).collect()
    }

    pub async fn get_incoming_edges(
        &self,
        target_id: &str,
        kinds: &[EdgeKind],
    ) -> Result<Vec<GraphEdge>> {
        let mut qb = QueryBuilder::<Sqlite>::new("SELECT * FROM graph_edges WHERE target = ");
        qb.push_bind(target_id);
        push_edge_kind_filter(&mut qb, kinds);
        qb.push(" ORDER BY kind, source, line, col");
        let rows = qb
            .build()
            .fetch_all(&self.pool)
            .await
            .context("get_incoming_edges")?;
        rows.into_iter().map(row_to_edge).collect()
    }

    pub async fn get_edges_for_nodes(
        &self,
        node_ids: &[String],
        direction: TraversalDirection,
        kinds: &[EdgeKind],
    ) -> Result<Vec<GraphEdge>> {
        if node_ids.is_empty() {
            return Ok(Vec::new());
        }
        let single_id = (node_ids.len() == 1).then(|| node_ids[0].as_str());
        let ids_json = if single_id.is_none() {
            Some(serde_json::to_string(node_ids).context("serialize node_ids json")?)
        } else {
            None
        };

        let want_out = matches!(
            direction,
            TraversalDirection::Outgoing | TraversalDirection::Both
        );
        let want_in = matches!(
            direction,
            TraversalDirection::Incoming | TraversalDirection::Both
        );

        let out_fut = async {
            if !want_out {
                return Ok(Vec::new());
            }
            let mut qb = if let Some(id) = single_id {
                let mut qb = QueryBuilder::<Sqlite>::new("SELECT * FROM graph_edges WHERE source = ");
                qb.push_bind(id);
                qb
            } else {
                let mut qb = QueryBuilder::<Sqlite>::new(
                    "SELECT * FROM graph_edges WHERE source IN (SELECT value FROM json_each(",
                );
                qb.push_bind(ids_json.as_deref().unwrap_or("[]"));
                qb.push("))");
                qb
            };
            push_edge_kind_filter(&mut qb, kinds);
            qb.push(" ORDER BY source, kind, target, line, col");
            qb.build()
                .fetch_all(&self.pool)
                .await
                .context("get_edges_for_nodes outgoing")
        };

        let in_fut = async {
            if !want_in {
                return Ok(Vec::new());
            }
            let mut qb = if let Some(id) = single_id {
                let mut qb = QueryBuilder::<Sqlite>::new("SELECT * FROM graph_edges WHERE target = ");
                qb.push_bind(id);
                qb
            } else {
                let mut qb = QueryBuilder::<Sqlite>::new(
                    "SELECT * FROM graph_edges WHERE target IN (SELECT value FROM json_each(",
                );
                qb.push_bind(ids_json.as_deref().unwrap_or("[]"));
                qb.push("))");
                qb
            };
            push_edge_kind_filter(&mut qb, kinds);
            qb.push(" ORDER BY target, kind, source, line, col");
            qb.build()
                .fetch_all(&self.pool)
                .await
                .context("get_edges_for_nodes incoming")
        };

        let (out_rows, in_rows) = tokio::try_join!(out_fut, in_fut)?;

        let mut out = Vec::with_capacity(out_rows.len() + in_rows.len());
        let mut seen = if direction == TraversalDirection::Both {
            Some(std::collections::HashSet::with_capacity(
                out_rows.len() + in_rows.len(),
            ))
        } else {
            None
        };

        for row in out_rows.into_iter().chain(in_rows) {
            let edge = row_to_edge(row)?;
            if let Some(s) = seen.as_mut() {
                if !s.insert(edge.identity_key()) {
                    continue;
                }
            }
            out.push(edge);
        }

        Ok(out)
    }

    pub async fn find_edges_between_nodes(
        &self,
        node_ids: &[String],
        kinds: &[EdgeKind],
    ) -> Result<Vec<GraphEdge>> {
        if node_ids.is_empty() {
            return Ok(Vec::new());
        }
        let ids_json = serde_json::to_string(node_ids).context("serialize node_ids json")?;
        let mut qb = QueryBuilder::<Sqlite>::new(
            "SELECT * FROM graph_edges WHERE source IN (SELECT value FROM json_each(",
        );
        qb.push_bind(&ids_json);
        qb.push(")) AND target IN (SELECT value FROM json_each(");
        qb.push_bind(&ids_json);
        qb.push("))");
        push_edge_kind_filter(&mut qb, kinds);
        qb.push(" ORDER BY source, kind, target, line, col");
        let rows = qb
            .build()
            .fetch_all(&self.pool)
            .await
            .context("find_edges_between_nodes")?;
        rows.into_iter().map(row_to_edge).collect()
    }

    pub async fn get_dependent_file_paths(
        &self,
        repo_name: &str,
        file_path: &str,
    ) -> Result<Vec<String>> {
        let rows = sqlx::query_scalar::<_, String>(
            "SELECT DISTINCT src.file_path \
             FROM graph_nodes tgt \
             CROSS JOIN graph_edges e ON e.target = tgt.id \
             CROSS JOIN graph_nodes src ON src.id = e.source \
             WHERE tgt.repo_name = ? \
               AND tgt.file_path = ? \
               AND e.kind != 'contains' \
               AND src.file_path != ? \
             ORDER BY src.file_path ASC",
        )
        .bind(repo_name)
        .bind(file_path)
        .bind(file_path)
        .fetch_all(&self.pool)
        .await
        .context("get_dependent_file_paths")?;
        Ok(rows)
    }

    pub async fn get_dependency_file_paths(
        &self,
        repo_name: &str,
        file_path: &str,
    ) -> Result<Vec<String>> {
        let rows = sqlx::query_scalar::<_, String>(
            "SELECT DISTINCT tgt.file_path \
             FROM graph_nodes src \
             CROSS JOIN graph_edges e ON e.source = src.id \
             CROSS JOIN graph_nodes tgt ON tgt.id = e.target \
             WHERE src.repo_name = ? \
               AND src.file_path = ? \
               AND e.kind != 'contains' \
               AND tgt.file_path != ? \
             ORDER BY tgt.file_path ASC",
        )
        .bind(repo_name)
        .bind(file_path)
        .bind(file_path)
        .fetch_all(&self.pool)
        .await
        .context("get_dependency_file_paths")?;
        Ok(rows)
    }

    pub async fn get_cross_file_incoming_edges_with_target(
        &self,
        repo_name: &str,
        file_path: &str,
    ) -> Result<Vec<CrossFileIncomingEdge>> {
        let mut tx = self.pool.begin().await?;
        let res = get_cross_file_incoming_edges_tx(&mut tx, repo_name, file_path).await?;
        tx.commit().await?;
        Ok(res)
    }

    pub async fn get_pending_unresolved_refs(
        &self,
        repo_name: &str,
        file_path: Option<&str>,
    ) -> Result<Vec<UnresolvedRef>> {
        let rows = match file_path {
            Some(fp) => {
                sqlx::query(
                    "SELECT * FROM graph_unresolved_refs \
                     WHERE repo_name = ? AND file_path = ? AND status = 'pending' \
                     ORDER BY id ASC",
                )
                .bind(repo_name)
                .bind(fp)
                .fetch_all(&self.pool)
                .await
                .context("get_pending_unresolved_refs by file")?
            }
            None => {
                sqlx::query(
                    "SELECT * FROM graph_unresolved_refs \
                     WHERE repo_name = ? AND status = 'pending' \
                     ORDER BY id ASC",
                )
                .bind(repo_name)
                .fetch_all(&self.pool)
                .await
                .context("get_pending_unresolved_refs by repo")?
            }
        };
        rows.into_iter().map(row_to_unresolved_ref).collect()
    }

    pub async fn get_retryable_failed_refs(
        &self,
        repo_name: &str,
        names: &[String],
        per_name_ceiling: i64,
    ) -> Result<Vec<UnresolvedRef>> {
        if names.is_empty() {
            return Ok(Vec::new());
        }

        let mut retry_names: Vec<String> = Vec::new();
        for chunk in names.chunks(SQLITE_PARAM_CHUNK_SIZE) {
            let mut qb = QueryBuilder::<Sqlite>::new(
                "SELECT name_tail, COUNT(*) AS cnt FROM graph_unresolved_refs WHERE repo_name = ",
            );
            qb.push_bind(repo_name);
            qb.push(" AND status = 'failed' AND name_tail IN (");
            let mut separated = qb.separated(", ");
            for name in chunk {
                separated.push_bind(name);
            }
            separated.push_unseparated(") GROUP BY name_tail");
            let rows = qb
                .build()
                .fetch_all(&self.pool)
                .await
                .context("get_retryable_failed_refs counts")?;
            for row in rows {
                let tail: String = row.try_get("name_tail")?;
                let count: i64 = row.try_get("cnt")?;
                if count <= per_name_ceiling {
                    retry_names.push(tail);
                }
            }
        }

        if retry_names.is_empty() {
            return Ok(Vec::new());
        }

        let mut out = Vec::new();
        for chunk in retry_names.chunks(SQLITE_PARAM_CHUNK_SIZE) {
            let mut qb = QueryBuilder::<Sqlite>::new(
                "SELECT * FROM graph_unresolved_refs WHERE repo_name = ",
            );
            qb.push_bind(repo_name);
            qb.push(" AND status = 'failed' AND name_tail IN (");
            let mut separated = qb.separated(", ");
            for name in chunk {
                separated.push_bind(name);
            }
            separated.push_unseparated(") ORDER BY id ASC");
            let rows = qb
                .build()
                .fetch_all(&self.pool)
                .await
                .context("get_retryable_failed_refs load")?;
            for row in rows {
                out.push(row_to_unresolved_ref(row)?);
            }
        }

        Ok(out)
    }

    pub async fn get_failed_import_refs(&self, repo_name: &str) -> Result<Vec<UnresolvedRef>> {
        let rows = sqlx::query(
            "SELECT * FROM graph_unresolved_refs \
             WHERE repo_name = ? AND status = 'failed' AND reference_kind = 'imports' \
             ORDER BY id ASC",
        )
        .bind(repo_name)
        .fetch_all(&self.pool)
        .await
        .context("get_failed_import_refs")?;
        rows.into_iter().map(row_to_unresolved_ref).collect()
    }

    pub async fn get_failed_refs_by_files(
        &self,
        repo_name: &str,
        file_paths: &[String],
    ) -> Result<Vec<UnresolvedRef>> {
        if file_paths.is_empty() {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        for chunk in file_paths.chunks(SQLITE_PARAM_CHUNK_SIZE) {
            let mut qb = QueryBuilder::<Sqlite>::new(
                "SELECT * FROM graph_unresolved_refs WHERE repo_name = ",
            );
            qb.push_bind(repo_name);
            qb.push(" AND status = 'failed' AND reference_kind != 'imports' AND file_path IN (");
            let mut separated = qb.separated(", ");
            for fp in chunk {
                separated.push_bind(fp);
            }
            separated.push_unseparated(") ORDER BY id ASC");
            let rows = qb
                .build()
                .fetch_all(&self.pool)
                .await
                .context("get_failed_refs_by_files")?;
            for row in rows {
                out.push(row_to_unresolved_ref(row)?);
            }
        }
        Ok(out)
    }

    pub async fn get_existing_file_import_pairs(
        &self,
        repo_name: &str,
    ) -> Result<std::collections::HashSet<(String, String)>> {
        let rows = sqlx::query(
            "SELECT source, target FROM graph_edges \
             WHERE repo_name = ? AND kind = 'imports'",
        )
        .bind(repo_name)
        .fetch_all(&self.pool)
        .await
        .context("get_existing_file_import_pairs")?;
        let mut out = std::collections::HashSet::with_capacity(rows.len());
        for row in rows {
            let src: String = row.try_get("source")?;
            let tgt: String = row.try_get("target")?;
            out.insert((src, tgt));
        }
        Ok(out)
    }

    pub async fn get_imports_by_file(
        &self,
        repo_name: &str,
        file_path: &str,
    ) -> Result<Vec<GraphImport>> {
        let rows = sqlx::query(
            "SELECT * FROM graph_imports WHERE repo_name = ? AND file_path = ? ORDER BY line ASC, id ASC",
        )
        .bind(repo_name)
        .bind(file_path)
        .fetch_all(&self.pool)
        .await
        .context("get_imports_by_file")?;
        rows.into_iter().map(row_to_import).collect()
    }

    pub async fn get_file_record(
        &self,
        repo_name: &str,
        file_path: &str,
    ) -> Result<Option<GraphFile>> {
        let row = sqlx::query("SELECT * FROM graph_files WHERE repo_name = ? AND path = ?")
            .bind(repo_name)
            .bind(file_path)
            .fetch_optional(&self.pool)
            .await
            .context("get_file_record")?;
        let Some(row) = row else {
            return Ok(None);
        };
        let errors_json: Option<String> = row.try_get("errors")?;
        let errors = errors_json
            .and_then(|s| serde_json::from_str::<Vec<String>>(&s).ok())
            .unwrap_or_default();
        Ok(Some(GraphFile {
            repo_name: row.try_get("repo_name")?,
            path: row.try_get("path")?,
            content_hash: row.try_get("content_hash")?,
            language: row.try_get("language")?,
            size: row.try_get("size")?,
            modified_at: row.try_get("modified_at")?,
            indexed_at: row.try_get("indexed_at")?,
            node_count: row.try_get("node_count")?,
            errors,
        }))
    }

    pub async fn get_all_file_paths(&self, repo_name: &str) -> Result<Vec<String>> {
        let rows = sqlx::query_scalar::<_, String>(
            "SELECT path FROM graph_files WHERE repo_name = ? ORDER BY path ASC",
        )
        .bind(repo_name)
        .fetch_all(&self.pool)
        .await
        .context("get_all_file_paths")?;
        Ok(rows)
    }

    pub async fn get_all_nodes_by_repo(&self, repo_name: &str) -> Result<Vec<GraphNode>> {
        let rows = sqlx::query(
            "SELECT * FROM graph_nodes WHERE repo_name = ? ORDER BY file_path ASC, start_line ASC",
        )
        .bind(repo_name)
        .fetch_all(&self.pool)
        .await
        .context("get_all_nodes_by_repo")?;
        let mut nodes: Vec<GraphNode> = rows
            .into_iter()
            .map(row_to_node)
            .collect::<Result<Vec<_>>>()?;
        let metrics_map = self.get_repo_metrics_map(repo_name).await?;
        for node in &mut nodes {
            if let Some(m) = metrics_map.get(&node.id) {
                node.metrics = m.clone();
            }
        }
        Ok(nodes)
    }

    /// Lean projection of repo nodes for resolution indexes: omits metrics,
    /// line/column spans, signatures, and JSON columns that resolution never
    /// reads.
    pub async fn get_resolution_nodes_by_repo(&self, repo_name: &str) -> Result<Vec<GraphNode>> {
        let rows = sqlx::query(
            "SELECT id, repo_name, kind, name, qualified_name, file_path, language, is_exported, is_default_export \
             FROM graph_nodes WHERE repo_name = ? ORDER BY file_path ASC, start_line ASC",
        )
        .bind(repo_name)
        .fetch_all(&self.pool)
        .await
        .context("get_resolution_nodes_by_repo")?;
        let mut nodes = Vec::with_capacity(rows.len());
        for row in rows {
            let kind_str: String = row.try_get("kind")?;
            let kind = NodeKind::from_str(&kind_str).map_err(anyhow::Error::msg)?;
            nodes.push(GraphNode {
                id: row.try_get("id")?,
                repo_name: row.try_get("repo_name")?,
                kind,
                name: row.try_get("name")?,
                qualified_name: row.try_get("qualified_name")?,
                file_path: row.try_get("file_path")?,
                language: row.try_get("language")?,
                start_line: 0,
                end_line: 0,
                start_column: 0,
                end_column: 0,
                docstring: None,
                signature: None,
                visibility: None,
                is_exported: row.try_get::<i64, _>("is_exported")? != 0,
                is_default_export: row.try_get::<i64, _>("is_default_export").unwrap_or(0) != 0,
                is_async: false,
                is_static: false,
                is_abstract: false,
                decorators: Vec::new(),
                type_parameters: Vec::new(),
                return_type: None,
                updated_at: 0,
                metrics: NodeMetrics::default(),
                semantic_cluster: None,
                semantic_label: None,
                semantic_x: None,
                semantic_y: None,
            });
        }
        Ok(nodes)
    }

    pub async fn get_all_edges_by_repo(&self, repo_name: &str) -> Result<Vec<GraphEdge>> {
        let rows = sqlx::query("SELECT * FROM graph_edges WHERE repo_name = ?")
            .bind(repo_name)
            .fetch_all(&self.pool)
            .await
            .context("get_all_edges_by_repo")?;
        rows.into_iter().map(row_to_edge).collect()
    }

    pub async fn get_all_imports_by_repo(&self, repo_name: &str) -> Result<Vec<GraphImport>> {
        let rows = sqlx::query(
            "SELECT * FROM graph_imports WHERE repo_name = ? ORDER BY file_path ASC, line ASC, id ASC",
        )
        .bind(repo_name)
        .fetch_all(&self.pool)
        .await
        .context("get_all_imports_by_repo")?;
        rows.into_iter().map(row_to_import).collect()
    }

    pub async fn get_node_degree_summary(&self, node_id: &str) -> Result<NodeDegreeSummary> {
        let Some(node) = self.get_node_by_id(node_id).await? else {
            return Ok(NodeDegreeSummary::default());
        };

        let callers_fut = async {
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(DISTINCT source) FROM graph_edges \
                 WHERE target = ? AND kind IN ('calls', 'references', 'imports', 'instantiates')",
            )
            .bind(node_id)
            .fetch_one(&self.pool)
            .await
            .context("degree callers")
        };

        let callees_fut = async {
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(DISTINCT target) FROM graph_edges \
                 WHERE source = ? AND kind IN ('calls', 'references', 'imports', 'instantiates')",
            )
            .bind(node_id)
            .fetch_one(&self.pool)
            .await
            .context("degree callees")
        };

        let importers_fut = async {
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(DISTINCT src.file_path) \
                 FROM graph_nodes tgt \
                 CROSS JOIN graph_edges e ON e.target = tgt.id \
                 CROSS JOIN graph_nodes src ON src.id = e.source \
                 WHERE tgt.repo_name = ? AND tgt.file_path = ? \
                   AND e.kind != 'contains' AND src.file_path != ?",
            )
            .bind(&node.repo_name)
            .bind(&node.file_path)
            .bind(&node.file_path)
            .fetch_one(&self.pool)
            .await
            .context("degree importers")
        };

        let imports_fut = async {
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(DISTINCT tgt.file_path) \
                 FROM graph_nodes src \
                 CROSS JOIN graph_edges e ON e.source = src.id \
                 CROSS JOIN graph_nodes tgt ON tgt.id = e.target \
                 WHERE src.repo_name = ? AND src.file_path = ? \
                   AND e.kind != 'contains' AND tgt.file_path != ?",
            )
            .bind(&node.repo_name)
            .bind(&node.file_path)
            .bind(&node.file_path)
            .fetch_one(&self.pool)
            .await
            .context("degree imports")
        };

        let (callers, callees, importers, imports) =
            tokio::try_join!(callers_fut, callees_fut, importers_fut, imports_fut)?;

        Ok(NodeDegreeSummary {
            callers,
            callees,
            importers,
            imports,
        })
    }

    pub async fn get_node_details_fast(
        &self,
        node_id: &str,
        repo_name: &str,
        file_path: &str,
        kind: NodeKind,
        max_children: usize,
        max_imports: usize,
    ) -> Result<FastNodeDetailsResult> {
        let want_deps = matches!(
            kind,
            NodeKind::File
                | NodeKind::Class
                | NodeKind::Struct
                | NodeKind::Interface
                | NodeKind::Trait
                | NodeKind::Enum
                | NodeKind::TypeAlias
                | NodeKind::Module
        );

        let callers_fut = async {
            if kind == NodeKind::File {
                return Ok::<i64, anyhow::Error>(0);
            }
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(DISTINCT source) FROM graph_edges \
                 WHERE target = ? AND kind IN ('calls', 'references', 'imports', 'instantiates')",
            )
            .bind(node_id)
            .fetch_one(&self.pool)
            .await
            .context("details callers")
        };

        let callees_fut = async {
            if kind == NodeKind::File {
                return Ok::<i64, anyhow::Error>(0);
            }
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(DISTINCT target) FROM graph_edges \
                 WHERE source = ? AND kind IN ('calls', 'references', 'imports', 'instantiates')",
            )
            .bind(node_id)
            .fetch_one(&self.pool)
            .await
            .context("details callees")
        };

        let importers_fut = async {
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(DISTINCT src.file_path) \
                 FROM graph_nodes tgt \
                 CROSS JOIN graph_edges e ON e.target = tgt.id \
                 CROSS JOIN graph_nodes src ON src.id = e.source \
                 WHERE tgt.repo_name = ? AND tgt.file_path = ? \
                   AND e.kind != 'contains' AND src.file_path != ?",
            )
            .bind(repo_name)
            .bind(file_path)
            .bind(file_path)
            .fetch_one(&self.pool)
            .await
            .context("details importers")
        };

        let deps_fut = async {
            if want_deps {
                let deps = self.get_dependency_file_paths(repo_name, file_path).await?;
                let count = deps.len() as i64;
                let truncated: Vec<String> = deps.into_iter().take(max_imports).collect();
                Ok::<(i64, Vec<String>), anyhow::Error>((count, truncated))
            } else {
                let count = sqlx::query_scalar::<_, i64>(
                    "SELECT COUNT(DISTINCT tgt.file_path) \
                     FROM graph_nodes src \
                     CROSS JOIN graph_edges e ON e.source = src.id \
                     CROSS JOIN graph_nodes tgt ON tgt.id = e.target \
                     WHERE src.repo_name = ? AND src.file_path = ? \
                       AND e.kind != 'contains' AND tgt.file_path != ?",
                )
                .bind(repo_name)
                .bind(file_path)
                .bind(file_path)
                .fetch_one(&self.pool)
                .await
                .context("details imports count")?;
                Ok((count, Vec::new()))
            }
        };

        let file_rec_fut = self.get_file_record(repo_name, file_path);

        let children_fut = async {
            let rows = sqlx::query(
                "SELECT n.id, n.repo_name, n.kind, n.name, n.qualified_name, n.file_path, n.language, \
                        n.start_line, n.end_line, n.start_column, n.end_column, n.docstring, n.signature, \
                        n.visibility, n.is_exported, n.is_default_export, n.is_async, n.is_static, \
                        n.is_abstract, n.decorators, n.type_parameters, n.return_type, n.updated_at \
                 FROM graph_edges e \
                 CROSS JOIN graph_nodes n ON n.id = e.target \
                 WHERE e.source = ? AND e.kind = 'contains' \
                 ORDER BY n.start_line ASC, n.name ASC, n.id ASC \
                 LIMIT ?",
            )
            .bind(node_id)
            .bind(max_children as i64)
            .fetch_all(&self.pool)
            .await
            .context("details children")?;
            rows.into_iter()
                .map(row_to_node_positional)
                .collect::<Result<Vec<_>>>()
        };

        let rich_meta_fut = async {
            let row_opt = sqlx::query(
                "SELECT docstring, signature, visibility, is_exported, is_default_export, \
                        is_async, is_static, is_abstract, decorators, type_parameters, return_type \
                 FROM graph_nodes WHERE id = ?",
            )
            .bind(node_id)
            .fetch_optional(&self.pool)
            .await
            .context("details rich_meta")?;

            let Some(row) = row_opt else {
                return Ok::<Option<NodeRichMetadata>, anyhow::Error>(None);
            };
            let decorators = parse_json_str_vec(row.try_get(8)?);
            let type_parameters = parse_json_str_vec(row.try_get(9)?);
            Ok(Some(NodeRichMetadata {
                docstring: row.try_get(0)?,
                signature: row.try_get(1)?,
                visibility: row.try_get(2)?,
                is_exported: row.try_get::<i64, _>(3)? != 0,
                is_default_export: row.try_get::<i64, _>(4).unwrap_or(0) != 0,
                is_async: row.try_get::<i64, _>(5)? != 0,
                is_static: row.try_get::<i64, _>(6)? != 0,
                is_abstract: row.try_get::<i64, _>(7)? != 0,
                decorators,
                type_parameters,
                return_type: row.try_get(10)?,
            }))
        };

        let (callers, callees, importers, (imports, file_imports), file_rec, children, rich_meta) =
            tokio::try_join!(
                callers_fut,
                callees_fut,
                importers_fut,
                deps_fut,
                file_rec_fut,
                children_fut,
                rich_meta_fut,
            )?;

        Ok((
            NodeDegreeSummary {
                callers,
                callees,
                importers,
                imports,
            },
            file_rec,
            children,
            file_imports,
            rich_meta,
        ))
    }

    pub async fn get_node_degree_summaries(
        &self,
        node_ids: &[String],
    ) -> Result<HashMap<String, NodeDegreeSummary>> {
        let mut out: HashMap<String, NodeDegreeSummary> = node_ids
            .iter()
            .cloned()
            .map(|id| (id, NodeDegreeSummary::default()))
            .collect();
        if node_ids.is_empty() {
            return Ok(out);
        }
        let ids_json = serde_json::to_string(node_ids).context("serialize node_ids json")?;

        let row = sqlx::query(
            "SELECT target, COUNT(DISTINCT source) AS cnt FROM graph_edges \
             WHERE target IN (SELECT value FROM json_each(?)) \
               AND kind IN ('calls', 'references', 'imports', 'instantiates') \
             GROUP BY target",
        )
        .bind(&ids_json)
        .fetch_all(&self.pool)
        .await
        .context("degree callers batch")?;
        let mut callers: HashMap<String, i64> = HashMap::new();
        for r in row {
            callers.insert(r.try_get("target")?, r.try_get("cnt")?);
        }

        let row = sqlx::query(
            "SELECT source, COUNT(DISTINCT target) AS cnt FROM graph_edges \
             WHERE source IN (SELECT value FROM json_each(?)) \
               AND kind IN ('calls', 'references', 'imports', 'instantiates') \
             GROUP BY source",
        )
        .bind(&ids_json)
        .fetch_all(&self.pool)
        .await
        .context("degree callees batch")?;
        let mut callees: HashMap<String, i64> = HashMap::new();
        for r in row {
            callees.insert(r.try_get("source")?, r.try_get("cnt")?);
        }

        let row = sqlx::query(
            "WITH req(id, repo_name, file_path) AS ( \
                 SELECT id, repo_name, file_path FROM graph_nodes \
                 WHERE id IN (SELECT value FROM json_each(?)) \
             ) \
             SELECT r.id AS id, COUNT(DISTINCT src.file_path) AS cnt \
             FROM req r \
             CROSS JOIN graph_nodes tgt ON tgt.repo_name = r.repo_name AND tgt.file_path = r.file_path \
             CROSS JOIN graph_edges e ON e.target = tgt.id \
             CROSS JOIN graph_nodes src ON src.id = e.source \
             WHERE e.kind != 'contains' AND src.file_path != r.file_path \
             GROUP BY r.id",
        )
        .bind(&ids_json)
        .fetch_all(&self.pool)
        .await
        .context("degree importers batch")?;
        let mut importers: HashMap<String, i64> = HashMap::new();
        for r in row {
            importers.insert(r.try_get("id")?, r.try_get("cnt")?);
        }

        let row = sqlx::query(
            "WITH req(id, repo_name, file_path) AS ( \
                 SELECT id, repo_name, file_path FROM graph_nodes \
                 WHERE id IN (SELECT value FROM json_each(?)) \
             ) \
             SELECT r.id AS id, COUNT(DISTINCT tgt.file_path) AS cnt \
             FROM req r \
             CROSS JOIN graph_nodes src ON src.repo_name = r.repo_name AND src.file_path = r.file_path \
             CROSS JOIN graph_edges e ON e.source = src.id \
             CROSS JOIN graph_nodes tgt ON tgt.id = e.target \
             WHERE e.kind != 'contains' AND tgt.file_path != r.file_path \
             GROUP BY r.id",
        )
        .bind(&ids_json)
        .fetch_all(&self.pool)
        .await
        .context("degree imports batch")?;
        let mut imports: HashMap<String, i64> = HashMap::new();
        for r in row {
            imports.insert(r.try_get("id")?, r.try_get("cnt")?);
        }

        for (id, summary) in out.iter_mut() {
            summary.callers = callers.get(id).copied().unwrap_or(0);
            summary.callees = callees.get(id).copied().unwrap_or(0);
            summary.importers = importers.get(id).copied().unwrap_or(0);
            summary.imports = imports.get(id).copied().unwrap_or(0);
        }
        Ok(out)
    }

    pub async fn get_repo_stats(&self, repo_name: &str) -> Result<RepoGraphStats> {
        let files: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM graph_files WHERE repo_name = ?")
                .bind(repo_name)
                .fetch_one(&self.pool)
                .await?;
        let nodes: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM graph_nodes WHERE repo_name = ?")
                .bind(repo_name)
                .fetch_one(&self.pool)
                .await?;
        let edges: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM graph_edges WHERE repo_name = ?")
                .bind(repo_name)
                .fetch_one(&self.pool)
                .await?;
        let unresolved_pending: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM graph_unresolved_refs WHERE repo_name = ? AND status = 'pending'",
        )
        .bind(repo_name)
        .fetch_one(&self.pool)
        .await?;
        let unresolved_failed: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM graph_unresolved_refs WHERE repo_name = ? AND status = 'failed'",
        )
        .bind(repo_name)
        .fetch_one(&self.pool)
        .await?;

        Ok(RepoGraphStats {
            repo_name: repo_name.to_string(),
            files,
            nodes,
            edges,
            unresolved_pending,
            unresolved_failed,
        })
    }

    pub async fn has_repo_graph(&self, repo_name: &str) -> Result<bool> {
        let exists: Option<i64> =
            sqlx::query_scalar("SELECT 1 FROM graph_nodes WHERE repo_name = ? LIMIT 1")
                .bind(repo_name)
                .fetch_optional(&self.pool)
                .await
                .context("has_repo_graph")?;
        Ok(exists.is_some())
    }

    pub async fn list_repos(&self) -> Result<Vec<RepoGraphStats>> {
        let rows = sqlx::query(
            "WITH repos AS ( \
                SELECT DISTINCT repo_name FROM graph_nodes \
                UNION \
                SELECT DISTINCT repo_name FROM graph_files \
             ), \
             f AS (SELECT repo_name, COUNT(*) AS cnt FROM graph_files GROUP BY repo_name), \
             n AS (SELECT repo_name, COUNT(*) AS cnt FROM graph_nodes GROUP BY repo_name), \
             e AS (SELECT repo_name, COUNT(*) AS cnt FROM graph_edges GROUP BY repo_name), \
             u AS ( \
                SELECT repo_name, \
                       SUM(CASE WHEN status = 'pending' THEN 1 ELSE 0 END) AS pending_cnt, \
                       SUM(CASE WHEN status = 'failed' THEN 1 ELSE 0 END) AS failed_cnt \
                FROM graph_unresolved_refs GROUP BY repo_name \
             ) \
             SELECT r.repo_name, \
                    COALESCE(f.cnt, 0) AS files, \
                    COALESCE(n.cnt, 0) AS nodes, \
                    COALESCE(e.cnt, 0) AS edges, \
                    COALESCE(u.pending_cnt, 0) AS unresolved_pending, \
                    COALESCE(u.failed_cnt, 0) AS unresolved_failed \
             FROM repos r \
             LEFT JOIN f ON f.repo_name = r.repo_name \
             LEFT JOIN n ON n.repo_name = r.repo_name \
             LEFT JOIN e ON e.repo_name = r.repo_name \
             LEFT JOIN u ON u.repo_name = r.repo_name \
             ORDER BY r.repo_name ASC",
        )
        .fetch_all(&self.pool)
        .await
        .context("list_repos")?;

        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            out.push(RepoGraphStats {
                repo_name: row.try_get("repo_name")?,
                files: row.try_get("files")?,
                nodes: row.try_get("nodes")?,
                edges: row.try_get("edges")?,
                unresolved_pending: row.try_get("unresolved_pending")?,
                unresolved_failed: row.try_get("unresolved_failed")?,
            });
        }
        Ok(out)
    }

    pub async fn load_file_graph(
        &self,
        repo_name: &str,
        max_nodes: usize,
    ) -> Result<super::types::Subgraph> {
        let limit = max_nodes.max(1) as i64;
        let rows = sqlx::query(
            "WITH deg AS ( \
                SELECT source AS id, COUNT(*) AS c FROM graph_edges \
                WHERE repo_name = ?1 AND kind = 'imports' GROUP BY source \
                UNION ALL \
                SELECT target AS id, COUNT(*) AS c FROM graph_edges \
                WHERE repo_name = ?1 AND kind = 'imports' GROUP BY target \
             ), \
             ranked AS (SELECT id, SUM(c) AS total_deg FROM deg GROUP BY id) \
             SELECT n.* FROM graph_nodes n \
             LEFT JOIN ranked r ON r.id = n.id \
             WHERE n.repo_name = ?1 AND n.kind = 'file' \
             ORDER BY COALESCE(r.total_deg, 0) DESC, n.file_path ASC \
             LIMIT ?2",
        )
        .bind(repo_name)
        .bind(limit)
        .fetch_all(&self.pool)
        .await
        .context("load_file_graph nodes")?;

        let mut nodes = HashMap::with_capacity(rows.len());
        let mut node_ids = Vec::with_capacity(rows.len());
        for row in rows {
            let node = row_to_node(row)?;
            node_ids.push(node.id.clone());
            nodes.insert(node.id.clone(), node);
        }
        self.attach_metrics_to_map(&mut nodes).await?;
        let edges = self
            .find_edges_between_nodes(&node_ids, &[EdgeKind::Imports])
            .await?;
        Ok(super::types::Subgraph {
            nodes,
            edges,
            roots: Vec::new(),
        })
    }

    pub async fn load_symbol_graph(
        &self,
        repo_name: &str,
        max_nodes: usize,
    ) -> Result<super::types::Subgraph> {
        let limit = max_nodes.max(1) as i64;
        let rows = sqlx::query(
            "WITH deg AS ( \
                SELECT source AS id, COUNT(*) AS c FROM graph_edges \
                WHERE repo_name = ?1 AND kind IN ('calls', 'extends', 'implements', 'instantiates', 'references') \
                GROUP BY source \
                UNION ALL \
                SELECT target AS id, COUNT(*) AS c FROM graph_edges \
                WHERE repo_name = ?1 AND kind IN ('calls', 'extends', 'implements', 'instantiates', 'references') \
                GROUP BY target \
             ), \
             ranked AS (SELECT id, SUM(c) AS total_deg FROM deg GROUP BY id) \
             SELECT n.* FROM graph_nodes n \
             LEFT JOIN ranked r ON r.id = n.id \
             WHERE n.repo_name = ?1 AND n.kind != 'file' \
             ORDER BY COALESCE(r.total_deg, 0) DESC, n.name ASC \
             LIMIT ?2",
        )
        .bind(repo_name)
        .bind(limit)
        .fetch_all(&self.pool)
        .await
        .context("load_symbol_graph nodes")?;

        let mut nodes = HashMap::with_capacity(rows.len());
        let mut node_ids = Vec::with_capacity(rows.len());
        for row in rows {
            let node = row_to_node(row)?;
            node_ids.push(node.id.clone());
            nodes.insert(node.id.clone(), node);
        }
        self.attach_metrics_to_map(&mut nodes).await?;
        let edges = self
            .find_edges_between_nodes(
                &node_ids,
                &[
                    EdgeKind::Calls,
                    EdgeKind::Extends,
                    EdgeKind::Implements,
                    EdgeKind::Instantiates,
                    EdgeKind::References,
                ],
            )
            .await?;
        Ok(super::types::Subgraph {
            nodes,
            edges,
            roots: Vec::new(),
        })
    }

    pub async fn search_nodes(
        &self,
        repo_name: &str,
        query: &str,
        limit: usize,
    ) -> Result<Vec<GraphNode>> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return Ok(Vec::new());
        }
        let lower = trimmed.to_lowercase();
        let prefix = format!("{lower}%");
        let contains = format!("%{lower}%");
        let rows = sqlx::query(
            "SELECT * FROM graph_nodes \
             WHERE repo_name = ?1 \
               AND (LOWER(name) LIKE ?3 OR LOWER(qualified_name) LIKE ?3 OR LOWER(file_path) LIKE ?3) \
             ORDER BY \
               CASE \
                 WHEN LOWER(name) = ?2 THEN 0 \
                 WHEN LOWER(qualified_name) = ?2 THEN 1 \
                 WHEN LOWER(name) LIKE ?4 THEN 2 \
                 WHEN LOWER(qualified_name) LIKE ?4 THEN 3 \
                 ELSE 4 \
               END, \
               LENGTH(name) ASC, \
               file_path ASC \
             LIMIT ?5",
        )
        .bind(repo_name)
        .bind(&lower)
        .bind(&contains)
        .bind(&prefix)
        .bind(limit.max(1) as i64)
        .fetch_all(&self.pool)
        .await
        .context("search_nodes")?;
        rows.into_iter().map(row_to_node).collect()
    }

    pub async fn get_repo_kind_counts(
        &self,
        repo_name: &str,
    ) -> Result<(HashMap<NodeKind, i64>, HashMap<EdgeKind, i64>)> {
        self.get_repo_kind_counts_filtered(repo_name, &std::collections::HashSet::new())
            .await
    }

    pub async fn get_repo_kind_counts_filtered(
        &self,
        repo_name: &str,
        excluded_extensions: &std::collections::HashSet<String>,
    ) -> Result<(HashMap<NodeKind, i64>, HashMap<EdgeKind, i64>)> {
        if excluded_extensions.is_empty() {
            let node_fut = async {
                sqlx::query(
                    "SELECT kind, COUNT(*) AS cnt FROM graph_nodes WHERE repo_name = ? GROUP BY kind",
                )
                .bind(repo_name)
                .fetch_all(&self.pool)
                .await
                .context("get_repo_kind_counts nodes")
            };
            let edge_fut = async {
                sqlx::query(
                    "SELECT kind, COUNT(*) AS cnt FROM ( \
                        SELECT DISTINCT source, target, kind \
                        FROM graph_edges \
                        WHERE repo_name = ? AND source != target \
                     ) GROUP BY kind",
                )
                .bind(repo_name)
                .fetch_all(&self.pool)
                .await
                .context("get_repo_kind_counts edges")
            };
            let (node_rows, edge_rows) = tokio::try_join!(node_fut, edge_fut)?;

            let mut node_counts = HashMap::new();
            for row in node_rows {
                let kind_str: &str = row.try_get(0)?;
                let cnt: i64 = row.try_get(1)?;
                if let Ok(kind) = kind_str.parse::<NodeKind>() {
                    node_counts.insert(kind, cnt);
                }
            }

            let mut edge_counts = HashMap::new();
            for row in edge_rows {
                let kind_str: &str = row.try_get(0)?;
                let cnt: i64 = row.try_get(1)?;
                if let Ok(kind) = kind_str.parse::<EdgeKind>() {
                    edge_counts.insert(kind, cnt);
                }
            }

            return Ok((node_counts, edge_counts));
        }

        let node_rows =
            sqlx::query("SELECT id, kind, file_path FROM graph_nodes WHERE repo_name = ?")
                .bind(repo_name)
                .fetch_all(&self.pool)
                .await
                .context("get_repo_kind_counts_filtered nodes")?;

        let mut node_counts: HashMap<NodeKind, i64> = HashMap::new();
        let mut allowed_ids: std::collections::HashSet<String> =
            std::collections::HashSet::with_capacity(node_rows.len());
        for row in node_rows {
            let file_path: &str = row.try_get(2)?;
            if excluded_extensions.contains(&file_extension_label(file_path)) {
                continue;
            }
            let id: String = row.try_get(0)?;
            let kind_str: &str = row.try_get(1)?;
            allowed_ids.insert(id);
            if let Ok(kind) = kind_str.parse::<NodeKind>() {
                *node_counts.entry(kind).or_insert(0) += 1;
            }
        }

        let mut edge_counts: HashMap<EdgeKind, i64> = HashMap::new();
        if !allowed_ids.is_empty() {
            let edge_rows = sqlx::query(
                "SELECT DISTINCT source, target, kind \
                 FROM graph_edges \
                 WHERE repo_name = ? AND source != target",
            )
            .bind(repo_name)
            .fetch_all(&self.pool)
            .await
            .context("get_repo_kind_counts_filtered edges")?;

            for row in edge_rows {
                let source: &str = row.try_get(0)?;
                let target: &str = row.try_get(1)?;
                if !allowed_ids.contains(source) || !allowed_ids.contains(target) {
                    continue;
                }
                let kind_str: &str = row.try_get(2)?;
                if let Ok(kind) = kind_str.parse::<EdgeKind>() {
                    *edge_counts.entry(kind).or_insert(0) += 1;
                }
            }
        }

        Ok((node_counts, edge_counts))
    }

    pub async fn find_edges_in_repo_between(
        &self,
        repo_name: &str,
        node_ids: &std::collections::HashSet<String>,
        kinds: &[EdgeKind],
    ) -> Result<Vec<GraphEdge>> {
        if node_ids.is_empty() || kinds.is_empty() {
            return Ok(Vec::new());
        }
        let id_vec: Vec<&String> = node_ids.iter().collect();
        let ids_json = serde_json::to_string(&id_vec).context("serialize node_ids json")?;
        let mut qb = QueryBuilder::<Sqlite>::new(
            "WITH ids(id) AS (SELECT value FROM json_each(",
        );
        qb.push_bind(&ids_json);
        qb.push(")) SELECT * FROM graph_edges WHERE repo_name = ");
        qb.push_bind(repo_name.to_string());
        qb.push(" AND source != target AND source IN (SELECT id FROM ids) AND target IN (SELECT id FROM ids)");
        push_edge_kind_filter(&mut qb, kinds);
        let rows = qb
            .build()
            .fetch_all(&self.pool)
            .await
            .context("find_edges_in_repo_between")?;
        rows.into_iter().map(row_to_edge).collect()
    }

    pub async fn load_direct_connections(
        &self,
        node_id: &str,
        allowed_node_kinds: &[NodeKind],
        allowed_edge_kinds: &[EdgeKind],
        depth: usize,
    ) -> Result<(Vec<GraphNode>, Vec<GraphEdge>)> {
        if allowed_edge_kinds.is_empty() {
            return Ok((Vec::new(), Vec::new()));
        }

        let max_hops = depth.clamp(1, 4);
        let max_extra_nodes = 260usize;
        let allowed_kind_set: std::collections::HashSet<NodeKind> =
            allowed_node_kinds.iter().copied().collect();

        let mut visited: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut checked: std::collections::HashSet<String> = std::collections::HashSet::new();
        visited.insert(node_id.to_string());
        checked.insert(node_id.to_string());
        let mut frontier: Vec<String> = vec![node_id.to_string()];
        let mut collected_nodes: HashMap<String, GraphNode> = HashMap::new();
        let mut collected_edges: Vec<GraphEdge> = Vec::new();
        let mut seen_edges: std::collections::HashSet<(String, String, EdgeKind)> =
            std::collections::HashSet::new();

        for _hop in 0..max_hops {
            if frontier.is_empty() || collected_nodes.len() >= max_extra_nodes {
                break;
            }
            let hop_edges = self
                .get_edges_for_nodes(&frontier, TraversalDirection::Both, allowed_edge_kinds)
                .await?;

            let mut candidate_ids: Vec<String> = Vec::new();
            let mut candidate_set: std::collections::HashSet<String> =
                std::collections::HashSet::new();
            for edge in &hop_edges {
                if edge.source == edge.target {
                    continue;
                }
                for endpoint in [&edge.source, &edge.target] {
                    if !checked.contains(endpoint) && candidate_set.insert(endpoint.clone()) {
                        candidate_ids.push(endpoint.clone());
                    }
                }
            }

            let fetched = if candidate_ids.is_empty() {
                HashMap::new()
            } else {
                self.get_nodes_by_ids_raw(&candidate_ids).await?
            };

            let mut next_frontier: Vec<String> = Vec::new();
            for id in candidate_ids {
                if collected_nodes.len() >= max_extra_nodes {
                    break;
                }
                checked.insert(id.clone());
                if let Some(node) = fetched.get(&id) {
                    if allowed_kind_set.is_empty() || allowed_kind_set.contains(&node.kind) {
                        visited.insert(id.clone());
                        collected_nodes.insert(id.clone(), node.clone());
                        next_frontier.push(id);
                    }
                }
            }

            for edge in hop_edges {
                if edge.source != edge.target
                    && visited.contains(&edge.source)
                    && visited.contains(&edge.target)
                    && seen_edges.insert((edge.source.clone(), edge.target.clone(), edge.kind))
                {
                    collected_edges.push(edge);
                }
            }

            frontier = next_frontier;
        }

        if !collected_nodes.is_empty() {
            self.attach_metrics_to_map(&mut collected_nodes).await?;
        }

        Ok((collected_nodes.into_values().collect(), collected_edges))
    }

    pub async fn load_filtered_graph(
        &self,
        repo_name: &str,
        node_kind_groups: &[Vec<NodeKind>],
        edge_kinds: &[EdgeKind],
        max_nodes: usize,
    ) -> Result<super::types::Subgraph> {
        self.load_filtered_graph_sorted(
            repo_name,
            node_kind_groups,
            edge_kinds,
            max_nodes,
            NodeSortBy::Degree,
        )
        .await
    }

    pub async fn load_filtered_graph_sorted(
        &self,
        repo_name: &str,
        node_kind_groups: &[Vec<NodeKind>],
        edge_kinds: &[EdgeKind],
        max_nodes: usize,
        sort_by: NodeSortBy,
    ) -> Result<super::types::Subgraph> {
        self.load_filtered_graph_with_extensions(
            repo_name,
            node_kind_groups,
            edge_kinds,
            &std::collections::HashSet::new(),
            max_nodes,
            sort_by,
        )
        .await
    }

    pub async fn load_viewer_graph(
        &self,
        repo_name: &str,
        node_kind_groups: &[Vec<NodeKind>],
        edge_kinds: &[EdgeKind],
        excluded_extensions: &std::collections::HashSet<String>,
        max_nodes: usize,
        sort_by: NodeSortBy,
    ) -> Result<(
        Vec<GraphNode>,
        HashMap<String, usize>,
        Vec<(usize, usize, EdgeKind)>,
        bool,
    )> {
        let active_groups: Vec<&[NodeKind]> = node_kind_groups
            .iter()
            .filter(|g| !g.is_empty())
            .map(Vec::as_slice)
            .collect();
        if active_groups.is_empty() || max_nodes == 0 {
            return Ok((Vec::new(), HashMap::new(), Vec::new(), false));
        }

        let mut kind_to_group: HashMap<NodeKind, usize> = HashMap::new();
        let mut all_kinds: Vec<NodeKind> = Vec::new();
        for (gi, group) in active_groups.iter().enumerate() {
            for &kind in *group {
                if kind_to_group.insert(kind, gi).is_none() {
                    all_kinds.push(kind);
                }
            }
        }

        let files_only = all_kinds.len() == 1 && all_kinds[0] == NodeKind::File;
        let use_filtered_metrics = !all_kinds.contains(&NodeKind::Function)
            && !all_kinds.contains(&NodeKind::Method);
        let has_metrics = self.has_metrics_table().await;

        let nodes_fut = async {
            let mut nqb = QueryBuilder::<Sqlite>::new(
                "SELECT id, kind, name, qualified_name, file_path, language, start_line, end_line \
                 FROM graph_nodes WHERE repo_name = ",
            );
            nqb.push_bind(repo_name);
            nqb.push(" AND kind IN (");
            {
                let mut sep = nqb.separated(", ");
                for kind in &all_kinds {
                    sep.push_bind(kind.as_str());
                }
            }
            nqb.push(")");
            nqb.build()
                .fetch_all(&self.pool)
                .await
                .context("load_viewer_graph nodes")
        };

        let metrics_fut = async {
            if !has_metrics {
                return Ok::<Vec<sqlx::sqlite::SqliteRow>, anyhow::Error>(Vec::new());
            }
            if use_filtered_metrics {
                let mut mqb = QueryBuilder::<Sqlite>::new(
                    "SELECT m.node_id, m.sloc, m.cyclomatic, m.cognitive, m.max_nesting, m.param_count, \
                            m.symbol_count, m.total_cyclomatic, m.total_cognitive, m.fan_in, m.fan_out, \
                            m.impact_count, m.pagerank, m.in_cycle, m.cycle_size, m.hotspot_score \
                     FROM graph_nodes n \
                     CROSS JOIN graph_node_metrics m ON m.node_id = n.id \
                     WHERE n.repo_name = ",
                );
                mqb.push_bind(repo_name);
                mqb.push(" AND n.kind IN (");
                {
                    let mut sep = mqb.separated(", ");
                    for kind in &all_kinds {
                        sep.push_bind(kind.as_str());
                    }
                }
                mqb.push(")");
                mqb.build()
                    .fetch_all(&self.pool)
                    .await
                    .context("load_viewer_graph filtered metrics")
            } else {
                sqlx::query(
                    "SELECT node_id, sloc, cyclomatic, cognitive, max_nesting, param_count, \
                            symbol_count, total_cyclomatic, total_cognitive, fan_in, fan_out, \
                            impact_count, pagerank, in_cycle, cycle_size, hotspot_score \
                     FROM graph_node_metrics WHERE repo_name = ?",
                )
                .bind(repo_name)
                .fetch_all(&self.pool)
                .await
                .context("load_viewer_graph metrics")
            }
        };

        let edges_fut = async {
            if edge_kinds.is_empty() {
                return Ok(Vec::new());
            }
            if files_only {
                let mut eqb = QueryBuilder::<Sqlite>::new(
                    "SELECT e.source, e.target, e.kind \
                     FROM graph_nodes s \
                     CROSS JOIN graph_edges e ON e.source = s.id \
                     WHERE s.repo_name = ",
                );
                eqb.push_bind(repo_name);
                eqb.push(" AND s.kind = 'file' AND e.source != e.target AND e.kind != 'contains'");
                if !edge_kinds.is_empty() {
                    eqb.push(" AND e.kind IN (");
                    let mut sep = eqb.separated(", ");
                    for kind in edge_kinds {
                        sep.push_bind(kind.as_str());
                    }
                    eqb.push(")");
                }
                eqb.build()
                    .fetch_all(&self.pool)
                    .await
                    .context("load_viewer_graph file edges")
            } else {
                let mut eqb = QueryBuilder::<Sqlite>::new(
                    "SELECT source, target, kind \
                     FROM graph_edges WHERE repo_name = ",
                );
                eqb.push_bind(repo_name);
                eqb.push(" AND source != target");
                push_edge_kind_filter(&mut eqb, edge_kinds);
                eqb.build()
                    .fetch_all(&self.pool)
                    .await
                    .context("load_viewer_graph edges")
            }
        };

        let semantics_fut = async {
            let rows = sqlx::query(
                "SELECT node_id, cluster_id, cluster_label, sem_x, sem_y \
                 FROM graph_node_semantics WHERE repo_name = ?",
            )
            .bind(repo_name)
            .fetch_all(&self.pool)
            .await;
            Ok::<_, anyhow::Error>(rows.unwrap_or_default())
        };

        let (node_rows, metrics_rows, edge_rows, sem_rows) =
            tokio::try_join!(nodes_fut, metrics_fut, edges_fut, semantics_fut)?;

        let mut all_nodes = Vec::with_capacity(node_rows.len());
        for row in node_rows {
            if !excluded_extensions.is_empty() {
                let fp: &str = row.try_get(4)?;
                if excluded_extensions.contains(&file_extension_label(fp)) {
                    continue;
                }
            }
            all_nodes.push(row_to_viewer_node_positional(row, repo_name)?);
        }

        if all_nodes.is_empty() {
            return Ok((Vec::new(), HashMap::new(), Vec::new(), false));
        }

        all_nodes.sort_unstable_by(|a, b| a.id.cmp(&b.id));

        let mut id_to_idx: HashMap<String, usize> = HashMap::with_capacity(all_nodes.len());
        for (idx, node) in all_nodes.iter().enumerate() {
            id_to_idx.insert(node.id.clone(), idx);
        }

        for row in metrics_rows {
            let id: &str = row.try_get(0)?;
            if let Some(&idx) = id_to_idx.get(id) {
                all_nodes[idx].metrics = NodeMetrics {
                    sloc: row.try_get(1)?,
                    cyclomatic: row.try_get(2)?,
                    cognitive: row.try_get(3)?,
                    max_nesting: row.try_get(4)?,
                    param_count: row.try_get(5)?,
                    symbol_count: row.try_get(6)?,
                    total_cyclomatic: row.try_get(7)?,
                    total_cognitive: row.try_get(8)?,
                    fan_in: row.try_get(9)?,
                    fan_out: row.try_get(10)?,
                    impact_count: row.try_get(11)?,
                    pagerank: row.try_get(12)?,
                    in_cycle: row.try_get::<i64, _>(13)? != 0,
                    cycle_size: row.try_get(14)?,
                    hotspot_score: row.try_get(15)?,
                };
            }
        }

        for row in sem_rows {
            let id: &str = row.try_get(0)?;
            if let Some(&idx) = id_to_idx.get(id) {
                let node = &mut all_nodes[idx];
                node.semantic_cluster = Some(row.try_get(1)?);
                node.semantic_label = Some(row.try_get(2)?);
                node.semantic_x = Some(row.try_get::<f64, _>(3)? as f32);
                node.semantic_y = Some(row.try_get::<f64, _>(4)? as f32);
            }
        }

        let mut raw_edges: Vec<u64> = Vec::with_capacity(edge_rows.len());
        for row in edge_rows {
            let source: &str = row.try_get(0)?;
            let target: &str = row.try_get(1)?;
            let (Some(&si), Some(&ti)) = (id_to_idx.get(source), id_to_idx.get(target)) else {
                continue;
            };
            if si == ti {
                continue;
            }
            let kind_str: &str = row.try_get(2)?;
            let Ok(kind) = EdgeKind::from_str(kind_str) else {
                continue;
            };
            raw_edges.push(((si as u64) << 36) | ((ti as u64) << 8) | (edge_kind_to_u8(kind) as u64));
        }
        raw_edges.sort_unstable();
        raw_edges.dedup();

        let keep_all = all_nodes.len() <= max_nodes;
        if keep_all {
            let edges: Vec<(usize, usize, EdgeKind)> = raw_edges
                .into_iter()
                .map(|p| {
                    let s = (p >> 36) as usize;
                    let t = ((p >> 8) & 0x0FFF_FFFF) as usize;
                    let k = (p & 0xFF) as u8;
                    (s, t, u8_to_edge_kind(k))
                })
                .collect();
            return Ok((all_nodes, id_to_idx, edges, false));
        }

        let mut degrees = vec![0usize; all_nodes.len()];
        for &p in &raw_edges {
            let s = (p >> 36) as usize;
            let t = ((p >> 8) & 0x0FFF_FFFF) as usize;
            degrees[s] += 1;
            degrees[t] += 1;
        }

        let mut grouped: Vec<Vec<usize>> = vec![Vec::new(); active_groups.len()];
        for (idx, node) in all_nodes.iter().enumerate() {
            if let Some(&gi) = kind_to_group.get(&node.kind) {
                grouped[gi].push(idx);
            }
        }

        let mut taken = vec![0usize; grouped.len()];
        let mut remaining = max_nodes;
        while remaining > 0 {
            let open: Vec<usize> = (0..grouped.len())
                .filter(|&gi| taken[gi] < grouped[gi].len())
                .collect();
            if open.is_empty() {
                break;
            }
            let share = (remaining / open.len()).max(1);
            let mut progressed = false;
            for gi in open {
                if remaining == 0 {
                    break;
                }
                let avail = grouped[gi].len() - taken[gi];
                let add = avail.min(share).min(remaining);
                if add > 0 {
                    taken[gi] += add;
                    remaining -= add;
                    progressed = true;
                }
            }
            if !progressed {
                break;
            }
        }

        for (gi, bucket) in grouped.iter_mut().enumerate() {
            let count = taken[gi];
            if count > 0 && count < bucket.len() {
                bucket.select_nth_unstable_by(count - 1, |&a, &b| {
                    compare_nodes_for_sort(
                        &all_nodes[a],
                        &all_nodes[b],
                        degrees[a],
                        degrees[b],
                        sort_by,
                    )
                });
            }
        }

        let mut remap = vec![usize::MAX; all_nodes.len()];
        for (gi, count) in taken.into_iter().enumerate() {
            for &idx in &grouped[gi][..count] {
                remap[idx] = 1;
            }
        }

        let mut kept_nodes = Vec::with_capacity(max_nodes);
        let mut kept_index = HashMap::with_capacity(max_nodes);
        for (idx, node) in all_nodes.into_iter().enumerate() {
            if remap[idx] != usize::MAX {
                let new_idx = kept_nodes.len();
                remap[idx] = new_idx;
                kept_index.insert(node.id.clone(), new_idx);
                kept_nodes.push(node);
            }
        }

        let mut kept_edges = Vec::new();
        for p in raw_edges {
            let s = (p >> 36) as usize;
            let t = ((p >> 8) & 0x0FFF_FFFF) as usize;
            let ns = remap[s];
            let nt = remap[t];
            if ns != usize::MAX && nt != usize::MAX {
                kept_edges.push((ns, nt, u8_to_edge_kind((p & 0xFF) as u8)));
            }
        }

        Ok((kept_nodes, kept_index, kept_edges, true))
    }

    pub async fn load_repo_snapshot_raw(
        &self,
        repo_name: &str,
        max_nodes_cap: usize,
    ) -> Result<Option<RepoSnapshotRaw>> {
        let total_nodes: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM graph_nodes WHERE repo_name = ?")
                .bind(repo_name)
                .fetch_one(&self.pool)
                .await
                .context("load_repo_snapshot_raw count")?;

        if total_nodes <= 0 {
            return Ok(Some((Vec::new(), HashMap::new(), Vec::new())));
        }
        if total_nodes as usize > max_nodes_cap {
            return Ok(None);
        }

        let has_metrics = self.has_metrics_table().await;

        let nodes_fut = async {
            sqlx::query(
                "SELECT id, kind, name, qualified_name, file_path, language, start_line, end_line \
                 FROM graph_nodes WHERE repo_name = ?",
            )
            .bind(repo_name)
            .fetch_all(&self.pool)
            .await
            .context("load_repo_snapshot_raw nodes")
        };

        let metrics_fut = async {
            if !has_metrics {
                return Ok::<Vec<sqlx::sqlite::SqliteRow>, anyhow::Error>(Vec::new());
            }
            sqlx::query(
                "SELECT node_id, sloc, cyclomatic, cognitive, max_nesting, param_count, \
                        symbol_count, total_cyclomatic, total_cognitive, fan_in, fan_out, \
                        impact_count, pagerank, in_cycle, cycle_size, hotspot_score \
                 FROM graph_node_metrics WHERE repo_name = ?",
            )
            .bind(repo_name)
            .fetch_all(&self.pool)
            .await
            .context("load_repo_snapshot_raw metrics")
        };

        let edges_fut = async {
            sqlx::query(
                "SELECT source, target, kind \
                 FROM graph_edges WHERE repo_name = ? AND source != target",
            )
            .bind(repo_name)
            .fetch_all(&self.pool)
            .await
            .context("load_repo_snapshot_raw edges")
        };

        let semantics_fut = async {
            let rows = sqlx::query(
                "SELECT node_id, cluster_id, cluster_label, sem_x, sem_y \
                 FROM graph_node_semantics WHERE repo_name = ?",
            )
            .bind(repo_name)
            .fetch_all(&self.pool)
            .await;
            Ok::<_, anyhow::Error>(rows.unwrap_or_default())
        };

        let (node_rows, metrics_rows, edge_rows, sem_rows) =
            tokio::try_join!(nodes_fut, metrics_fut, edges_fut, semantics_fut)?;

        let mut all_nodes = Vec::with_capacity(node_rows.len());
        for row in node_rows {
            all_nodes.push(row_to_viewer_node_positional(row, repo_name)?);
        }
        if all_nodes.is_empty() {
            return Ok(Some((Vec::new(), HashMap::new(), Vec::new())));
        }

        all_nodes.sort_unstable_by(|a, b| a.id.cmp(&b.id));

        let mut id_to_idx: HashMap<String, usize> = HashMap::with_capacity(all_nodes.len());
        for (idx, node) in all_nodes.iter().enumerate() {
            id_to_idx.insert(node.id.clone(), idx);
        }

        for row in metrics_rows {
            let id: &str = row.try_get(0)?;
            if let Some(&idx) = id_to_idx.get(id) {
                all_nodes[idx].metrics = NodeMetrics {
                    sloc: row.try_get(1)?,
                    cyclomatic: row.try_get(2)?,
                    cognitive: row.try_get(3)?,
                    max_nesting: row.try_get(4)?,
                    param_count: row.try_get(5)?,
                    symbol_count: row.try_get(6)?,
                    total_cyclomatic: row.try_get(7)?,
                    total_cognitive: row.try_get(8)?,
                    fan_in: row.try_get(9)?,
                    fan_out: row.try_get(10)?,
                    impact_count: row.try_get(11)?,
                    pagerank: row.try_get(12)?,
                    in_cycle: row.try_get::<i64, _>(13)? != 0,
                    cycle_size: row.try_get(14)?,
                    hotspot_score: row.try_get(15)?,
                };
            }
        }

        for row in sem_rows {
            let id: &str = row.try_get(0)?;
            if let Some(&idx) = id_to_idx.get(id) {
                let node = &mut all_nodes[idx];
                node.semantic_cluster = Some(row.try_get(1)?);
                node.semantic_label = Some(row.try_get(2)?);
                node.semantic_x = Some(row.try_get::<f64, _>(3)? as f32);
                node.semantic_y = Some(row.try_get::<f64, _>(4)? as f32);
            }
        }

        let mut raw_edges: Vec<u64> = Vec::with_capacity(edge_rows.len());
        for row in edge_rows {
            let source: &str = row.try_get(0)?;
            let target: &str = row.try_get(1)?;
            let (Some(&si), Some(&ti)) = (id_to_idx.get(source), id_to_idx.get(target)) else {
                continue;
            };
            if si == ti {
                continue;
            }
            let kind_str: &str = row.try_get(2)?;
            let Ok(kind) = EdgeKind::from_str(kind_str) else {
                continue;
            };
            raw_edges.push(((si as u64) << 36) | ((ti as u64) << 8) | (edge_kind_to_u8(kind) as u64));
        }
        raw_edges.sort_unstable();
        raw_edges.dedup();

        let edges: Vec<(u32, u32, EdgeKind)> = raw_edges
            .into_iter()
            .map(|p| {
                let s = (p >> 36) as u32;
                let t = ((p >> 8) & 0x0FFF_FFFF) as u32;
                let k = (p & 0xFF) as u8;
                (s, t, u8_to_edge_kind(k))
            })
            .collect();

        Ok(Some((all_nodes, id_to_idx, edges)))
    }

    pub async fn load_filtered_graph_with_extensions(
        &self,
        repo_name: &str,
        node_kind_groups: &[Vec<NodeKind>],
        edge_kinds: &[EdgeKind],
        excluded_extensions: &std::collections::HashSet<String>,
        max_nodes: usize,
        sort_by: NodeSortBy,
    ) -> Result<super::types::Subgraph> {
        let (kept_nodes, _idx, kept_edges, _) = self
            .load_viewer_graph(
                repo_name,
                node_kind_groups,
                edge_kinds,
                excluded_extensions,
                max_nodes,
                sort_by,
            )
            .await?;

        let mut edges = Vec::with_capacity(kept_edges.len());
        for (si, ti, kind) in kept_edges {
            edges.push(GraphEdge {
                repo_name: repo_name.to_string(),
                source: kept_nodes[si].id.clone(),
                target: kept_nodes[ti].id.clone(),
                kind,
                metadata: None,
                line: None,
                column: None,
                provenance: None,
            });
        }

        let mut nodes = HashMap::with_capacity(kept_nodes.len());
        for node in kept_nodes {
            nodes.insert(node.id.clone(), node);
        }

        Ok(super::types::Subgraph {
            nodes,
            edges,
            roots: Vec::new(),
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn get_repo_hotspots(
        &self,
        allowed_repos: &[String],
        repo_filter: Option<&str>,
        kinds: &[NodeKind],
        sort_by: NodeSortBy,
        min_cognitive: Option<i64>,
        min_cyclomatic: Option<i64>,
        min_fan_in: Option<i64>,
        cycles_only: bool,
        limit: usize,
    ) -> Result<(Vec<GraphNode>, usize, usize)> {
        fn push_scope(
            qb: &mut QueryBuilder<Sqlite>,
            repo_filter: Option<&str>,
            allowed_repos: &[String],
            kinds: &[NodeKind],
        ) {
            if let Some(repo) = repo_filter {
                qb.push(" AND n.repo_name = ").push_bind(repo.to_string());
            } else if !allowed_repos.is_empty() {
                qb.push(" AND n.repo_name IN (");
                let mut sep = qb.separated(", ");
                for r in allowed_repos {
                    sep.push_bind(r.clone());
                }
                sep.push_unseparated(")");
            }
            if !kinds.is_empty() {
                qb.push(" AND n.kind IN (");
                let mut sep = qb.separated(", ");
                for k in kinds {
                    sep.push_bind(k.as_str());
                }
                sep.push_unseparated(")");
            }
        }

        if !self.has_metrics_table().await {
            let mut count_qb = QueryBuilder::<Sqlite>::new(
                "SELECT COUNT(*) AS total FROM graph_nodes n WHERE 1 = 1",
            );
            push_scope(&mut count_qb, repo_filter, allowed_repos, kinds);
            let count_row = count_qb
                .build()
                .fetch_one(&self.pool)
                .await
                .context("get_repo_hotspots totals")?;
            let total_scanned: i64 = count_row.try_get("total")?;
            let filtered_out = cycles_only
                || min_cognitive.unwrap_or(0) > 0
                || min_cyclomatic.unwrap_or(0) > 0
                || min_fan_in.unwrap_or(0) > 0;
            if total_scanned == 0 || filtered_out {
                return Ok((Vec::new(), total_scanned.max(0) as usize, 0));
            }
            let mut qb =
                QueryBuilder::<Sqlite>::new("SELECT n.* FROM graph_nodes n WHERE 1 = 1");
            push_scope(&mut qb, repo_filter, allowed_repos, kinds);
            qb.push(" ORDER BY n.name ASC, n.file_path ASC LIMIT ");
            qb.push_bind(limit.max(1) as i64);
            let rows = qb
                .build()
                .fetch_all(&self.pool)
                .await
                .context("get_repo_hotspots nodes")?;
            let nodes = rows
                .into_iter()
                .map(row_to_node)
                .collect::<Result<Vec<_>>>()?;
            return Ok((nodes, total_scanned.max(0) as usize, 0));
        }

        let mut count_qb = QueryBuilder::<Sqlite>::new(
            "SELECT COUNT(*) AS total, \
             COALESCE(SUM(CASE WHEN m.in_cycle = 1 THEN 1 ELSE 0 END), 0) AS cycles \
             FROM graph_nodes n \
             LEFT JOIN graph_node_metrics m ON m.node_id = n.id \
             WHERE 1 = 1",
        );
        push_scope(&mut count_qb, repo_filter, allowed_repos, kinds);
        let count_row = count_qb
            .build()
            .fetch_one(&self.pool)
            .await
            .context("get_repo_hotspots totals")?;
        let total_scanned: i64 = count_row.try_get("total")?;
        let total_in_cycles: i64 = count_row.try_get("cycles")?;
        if total_scanned == 0 {
            return Ok((Vec::new(), 0, 0));
        }

        let mut qb = QueryBuilder::<Sqlite>::new(
            "SELECT n.*, \
             COALESCE(m.sloc, 0) AS sloc, \
             COALESCE(m.cyclomatic, 0) AS cyclomatic, \
             COALESCE(m.cognitive, 0) AS cognitive, \
             COALESCE(m.max_nesting, 0) AS max_nesting, \
             COALESCE(m.param_count, 0) AS param_count, \
             COALESCE(m.symbol_count, 0) AS symbol_count, \
             COALESCE(m.total_cyclomatic, 0) AS total_cyclomatic, \
             COALESCE(m.total_cognitive, 0) AS total_cognitive, \
             COALESCE(m.fan_in, 0) AS fan_in, \
             COALESCE(m.fan_out, 0) AS fan_out, \
             COALESCE(m.impact_count, 0) AS impact_count, \
             COALESCE(m.pagerank, 0.0) AS pagerank, \
             COALESCE(m.in_cycle, 0) AS in_cycle, \
             COALESCE(m.cycle_size, 0) AS cycle_size, \
             COALESCE(m.hotspot_score, 0.0) AS hotspot_score \
             FROM graph_nodes n \
             LEFT JOIN graph_node_metrics m ON m.node_id = n.id \
             WHERE 1 = 1",
        );
        push_scope(&mut qb, repo_filter, allowed_repos, kinds);
        // Filter and sort directly on the metrics columns (not COALESCE
        // expressions) so SQLite can use the 0006 metrics indexes.
        if let Some(min_cog) = min_cognitive.filter(|v| *v > 0) {
            qb.push(" AND m.cognitive >= ").push_bind(min_cog);
        }
        if let Some(min_cyc) = min_cyclomatic.filter(|v| *v > 0) {
            qb.push(" AND m.cyclomatic >= ").push_bind(min_cyc);
        }
        if let Some(min_fi) = min_fan_in.filter(|v| *v > 0) {
            qb.push(" AND m.fan_in >= ").push_bind(min_fi);
        }
        if cycles_only {
            qb.push(" AND m.in_cycle = 1");
        }
        let order = match sort_by {
            NodeSortBy::Degree => "m.fan_in + m.fan_out DESC",
            NodeSortBy::Hotspot => {
                "m.hotspot_score DESC, m.cognitive DESC, m.impact_count DESC"
            }
            NodeSortBy::Cognitive => {
                "m.cognitive DESC, m.cyclomatic DESC, m.max_nesting DESC"
            }
            NodeSortBy::Cyclomatic => "m.cyclomatic DESC, m.cognitive DESC",
            NodeSortBy::Nesting => "m.max_nesting DESC, m.cognitive DESC",
            NodeSortBy::Impact => "m.impact_count DESC, m.fan_in DESC, m.pagerank DESC",
            NodeSortBy::FanIn => "m.fan_in DESC, m.impact_count DESC",
            NodeSortBy::Pagerank => "m.pagerank DESC, m.impact_count DESC",
            NodeSortBy::Cycles => {
                "m.in_cycle DESC, m.cycle_size DESC, m.hotspot_score DESC"
            }
        };
        qb.push(" ORDER BY ");
        qb.push(order);
        qb.push(" , m.fan_in + m.fan_out DESC, n.name ASC, n.file_path ASC LIMIT ");
        qb.push_bind(limit.max(1) as i64);
        let rows = qb
            .build()
            .fetch_all(&self.pool)
            .await
            .context("get_repo_hotspots nodes")?;

        let mut nodes = Vec::with_capacity(rows.len());
        for row in rows {
            let metrics = row_to_metrics(&row)?;
            let mut node = row_to_node(row)?;
            node.metrics = metrics;
            nodes.push(node);
        }
        Ok((
            nodes,
            total_scanned.max(0) as usize,
            total_in_cycles.max(0) as usize,
        ))
    }

    pub async fn search_nodes_by_kinds(
        &self,
        repo_name: &str,
        node_kinds: &[NodeKind],
        tokens: &[String],
        limit: usize,
    ) -> Result<Vec<GraphNode>> {
        if node_kinds.is_empty() || tokens.is_empty() {
            return Ok(Vec::new());
        }

        let mut qb = QueryBuilder::<Sqlite>::new("SELECT * FROM graph_nodes WHERE repo_name = ");
        qb.push_bind(repo_name);
        qb.push(" AND kind IN (");
        {
            let mut sep = qb.separated(", ");
            for kind in node_kinds {
                sep.push_bind(kind.as_str());
            }
        }
        qb.push(")");

        for token in tokens {
            let fuzzy = build_fuzzy_like_pattern(token);
            qb.push(" AND (LOWER(name) LIKE ");
            qb.push_bind(fuzzy.clone());
            qb.push(" ESCAPE '\\' OR LOWER(qualified_name) LIKE ");
            qb.push_bind(fuzzy.clone());
            qb.push(" ESCAPE '\\' OR LOWER(file_path) LIKE ");
            qb.push_bind(fuzzy);
            qb.push(" ESCAPE '\\')");
        }

        let first = &tokens[0];
        let first_sub = build_substring_like_pattern(first);
        let first_fuzzy = build_fuzzy_like_pattern(first);

        qb.push(" ORDER BY CASE WHEN LOWER(name) LIKE ");
        qb.push_bind(first_sub.clone());
        qb.push(" ESCAPE '\\' THEN 0 WHEN LOWER(qualified_name) LIKE ");
        qb.push_bind(first_sub.clone());
        qb.push(" ESCAPE '\\' THEN 1 WHEN LOWER(name) LIKE ");
        qb.push_bind(first_fuzzy.clone());
        qb.push(" ESCAPE '\\' THEN 2 WHEN LOWER(qualified_name) LIKE ");
        qb.push_bind(first_fuzzy);
        qb.push(" ESCAPE '\\' THEN 3 WHEN LOWER(file_path) LIKE ");
        qb.push_bind(first_sub);
        qb.push(" ESCAPE '\\' THEN 4 ELSE 5 END, LENGTH(name) ASC, file_path ASC LIMIT ");
        qb.push_bind(limit.max(1) as i64);

        let rows = qb
            .build()
            .fetch_all(&self.pool)
            .await
            .context("search_nodes_by_kinds")?;
        let mut out: Vec<GraphNode> = rows
            .into_iter()
            .map(row_to_node)
            .collect::<Result<Vec<_>>>()?;
        self.attach_metrics_to_vec(&mut out).await?;
        Ok(out)
    }
}

pub(crate) fn compare_nodes_for_sort(
    a: &GraphNode,
    b: &GraphNode,
    deg_a: usize,
    deg_b: usize,
    sort_by: NodeSortBy,
) -> std::cmp::Ordering {
    let primary = match sort_by {
        NodeSortBy::Degree => deg_b.cmp(&deg_a),
        NodeSortBy::Hotspot => b
            .metrics
            .hotspot_score
            .total_cmp(&a.metrics.hotspot_score)
            .then_with(|| b.metrics.cognitive.cmp(&a.metrics.cognitive))
            .then_with(|| b.metrics.impact_count.cmp(&a.metrics.impact_count)),
        NodeSortBy::Cognitive => b
            .metrics
            .cognitive
            .cmp(&a.metrics.cognitive)
            .then_with(|| b.metrics.cyclomatic.cmp(&a.metrics.cyclomatic))
            .then_with(|| b.metrics.max_nesting.cmp(&a.metrics.max_nesting)),
        NodeSortBy::Cyclomatic => b
            .metrics
            .cyclomatic
            .cmp(&a.metrics.cyclomatic)
            .then_with(|| b.metrics.cognitive.cmp(&a.metrics.cognitive)),
        NodeSortBy::Nesting => b
            .metrics
            .max_nesting
            .cmp(&a.metrics.max_nesting)
            .then_with(|| b.metrics.cognitive.cmp(&a.metrics.cognitive)),
        NodeSortBy::Impact => b
            .metrics
            .impact_count
            .cmp(&a.metrics.impact_count)
            .then_with(|| b.metrics.fan_in.cmp(&a.metrics.fan_in))
            .then_with(|| b.metrics.pagerank.total_cmp(&a.metrics.pagerank)),
        NodeSortBy::FanIn => b
            .metrics
            .fan_in
            .cmp(&a.metrics.fan_in)
            .then_with(|| b.metrics.impact_count.cmp(&a.metrics.impact_count)),
        NodeSortBy::Pagerank => b
            .metrics
            .pagerank
            .total_cmp(&a.metrics.pagerank)
            .then_with(|| b.metrics.impact_count.cmp(&a.metrics.impact_count)),
        NodeSortBy::Cycles => b
            .metrics
            .in_cycle
            .cmp(&a.metrics.in_cycle)
            .then_with(|| b.metrics.cycle_size.cmp(&a.metrics.cycle_size))
            .then_with(|| b.metrics.hotspot_score.total_cmp(&a.metrics.hotspot_score)),
    };
    primary
        .then_with(|| deg_b.cmp(&deg_a))
        .then_with(|| a.name.cmp(&b.name))
        .then_with(|| a.file_path.cmp(&b.file_path))
        .then_with(|| a.id.cmp(&b.id))
}

pub(crate) fn resurrected_ref_from_snapshot(
    repo_name: &str,
    snap: CrossFileIncomingEdge,
) -> UnresolvedRef {
    let is_jsx = snap
        .edge
        .metadata
        .as_ref()
        .and_then(|m| m.get("synthesizedBy"))
        .and_then(|v| v.as_str())
        == Some("jsx-render");
    let jsx_via = if is_jsx {
        snap.edge
            .metadata
            .as_ref()
            .and_then(|m| m.get("via"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    } else {
        None
    };

    let ref_name = if let Some(via) = jsx_via {
        via
    } else if snap.edge.kind == EdgeKind::Imports {
        if !snap.target_qualified_name.is_empty() {
            snap.target_qualified_name
        } else {
            snap.target_name
        }
    } else if !snap.target_qualified_name.is_empty() && snap.target_kind != NodeKind::File {
        snap.target_qualified_name
    } else {
        snap.target_name
    };
    let tail = reference_name_tail(&ref_name).to_string();
    let candidates = if is_jsx {
        vec![super::extract::JSX_RENDER_MARKER.to_string()]
    } else {
        Vec::new()
    };
    UnresolvedRef {
        id: None,
        repo_name: repo_name.to_string(),
        from_node_id: snap.edge.source,
        reference_name: ref_name,
        reference_kind: snap.edge.kind,
        line: snap.edge.line.unwrap_or(1),
        column: snap.edge.column.unwrap_or(0),
        candidates,
        file_path: snap.source_file_path,
        language: snap.source_language,
        status: RefStatus::Failed,
        name_tail: tail,
    }
}

fn escape_like_char(c: char, out: &mut String) {
    if matches!(c, '%' | '_' | '\\') {
        out.push('\\');
    }
    out.push(c);
}

fn build_substring_like_pattern(token: &str) -> String {
    let mut out = String::with_capacity(token.len() + 4);
    out.push('%');
    for c in token.chars() {
        escape_like_char(c, &mut out);
    }
    out.push('%');
    out
}

fn build_fuzzy_like_pattern(token: &str) -> String {
    let mut out = String::with_capacity(token.len() * 2 + 2);
    out.push('%');
    for c in token.chars().take(24) {
        escape_like_char(c, &mut out);
        out.push('%');
    }
    out
}

fn push_edge_kind_filter(qb: &mut QueryBuilder<Sqlite>, kinds: &[EdgeKind]) {
    if kinds.is_empty() {
        return;
    }
    qb.push(" AND kind IN (");
    let mut separated = qb.separated(", ");
    for kind in kinds {
        separated.push_bind(kind.as_str());
    }
    separated.push_unseparated(")");
}

async fn delete_repo_tx(
    tx: &mut Transaction<'_, Sqlite>,
    repo_name: &str,
    has_metrics: bool,
) -> Result<()> {
    if has_metrics {
        sqlx::query("DELETE FROM graph_node_metrics WHERE repo_name = ?")
            .bind(repo_name)
            .execute(&mut **tx)
            .await
            .context("deleting graph_node_metrics for repo")?;
    }
    sqlx::query("DELETE FROM graph_semantic_edges WHERE repo_name = ?")
        .bind(repo_name)
        .execute(&mut **tx)
        .await
        .context("deleting graph_semantic_edges for repo")?;
    sqlx::query("DELETE FROM graph_node_semantics WHERE repo_name = ?")
        .bind(repo_name)
        .execute(&mut **tx)
        .await
        .context("deleting graph_node_semantics for repo")?;
    sqlx::query("DELETE FROM graph_edges WHERE repo_name = ?")
        .bind(repo_name)
        .execute(&mut **tx)
        .await
        .context("deleting graph_edges for repo")?;
    sqlx::query("DELETE FROM graph_unresolved_refs WHERE repo_name = ?")
        .bind(repo_name)
        .execute(&mut **tx)
        .await
        .context("deleting graph_unresolved_refs for repo")?;
    sqlx::query("DELETE FROM graph_imports WHERE repo_name = ?")
        .bind(repo_name)
        .execute(&mut **tx)
        .await
        .context("deleting graph_imports for repo")?;
    sqlx::query("DELETE FROM graph_files WHERE repo_name = ?")
        .bind(repo_name)
        .execute(&mut **tx)
        .await
        .context("deleting graph_files for repo")?;
    sqlx::query("DELETE FROM graph_nodes WHERE repo_name = ?")
        .bind(repo_name)
        .execute(&mut **tx)
        .await
        .context("deleting graph_nodes for repo")?;
    Ok(())
}

async fn delete_file_tx(
    tx: &mut Transaction<'_, Sqlite>,
    repo_name: &str,
    file_path: &str,
) -> Result<()> {
    sqlx::query(
        "DELETE FROM graph_semantic_edges WHERE repo_name = ? AND \
         (source IN (SELECT id FROM graph_nodes WHERE repo_name = ? AND file_path = ?) \
          OR target IN (SELECT id FROM graph_nodes WHERE repo_name = ? AND file_path = ?))",
    )
    .bind(repo_name)
    .bind(repo_name)
    .bind(file_path)
    .bind(repo_name)
    .bind(file_path)
    .execute(&mut **tx)
    .await
    .context("deleting graph_semantic_edges for file")?;
    sqlx::query(
        "DELETE FROM graph_node_semantics WHERE node_id IN \
         (SELECT id FROM graph_nodes WHERE repo_name = ? AND file_path = ?)",
    )
    .bind(repo_name)
    .bind(file_path)
    .execute(&mut **tx)
    .await
    .context("deleting graph_node_semantics for file")?;
    sqlx::query("DELETE FROM graph_nodes WHERE repo_name = ? AND file_path = ?")
        .bind(repo_name)
        .bind(file_path)
        .execute(&mut **tx)
        .await
        .context("deleting graph_nodes for file")?;
    sqlx::query("DELETE FROM graph_files WHERE repo_name = ? AND path = ?")
        .bind(repo_name)
        .bind(file_path)
        .execute(&mut **tx)
        .await
        .context("deleting graph_files for file")?;
    sqlx::query("DELETE FROM graph_imports WHERE repo_name = ? AND file_path = ?")
        .bind(repo_name)
        .bind(file_path)
        .execute(&mut **tx)
        .await
        .context("deleting graph_imports for file")?;
    Ok(())
}

async fn upsert_file_tx(tx: &mut Transaction<'_, Sqlite>, file: &GraphFile) -> Result<()> {
    upsert_files_tx(tx, &[file]).await
}

async fn upsert_files_tx(tx: &mut Transaction<'_, Sqlite>, files: &[&GraphFile]) -> Result<()> {
    for chunk in files.chunks(100) {
        let mut rows: Vec<(&GraphFile, Option<String>)> = Vec::with_capacity(chunk.len());
        for &file in chunk {
            let errors_json = if file.errors.is_empty() {
                None
            } else {
                Some(serde_json::to_string(&file.errors)?)
            };
            rows.push((file, errors_json));
        }
        let mut qb = QueryBuilder::<Sqlite>::new(
            "INSERT INTO graph_files \
             (repo_name, path, content_hash, language, size, modified_at, indexed_at, node_count, errors) ",
        );
        qb.push_values(rows, |mut b, (file, errors_json)| {
            b.push_bind(&file.repo_name)
                .push_bind(&file.path)
                .push_bind(&file.content_hash)
                .push_bind(&file.language)
                .push_bind(file.size)
                .push_bind(file.modified_at)
                .push_bind(file.indexed_at)
                .push_bind(file.node_count)
                .push_bind(errors_json);
        });
        qb.push(
            " ON CONFLICT(repo_name, path) DO UPDATE SET \
               content_hash = excluded.content_hash, \
               language = excluded.language, \
               size = excluded.size, \
               modified_at = excluded.modified_at, \
               indexed_at = excluded.indexed_at, \
               node_count = excluded.node_count, \
               errors = excluded.errors",
        );
        qb.build()
            .execute(&mut **tx)
            .await
            .context("upsert graph_files")?;
    }
    Ok(())
}

async fn upsert_nodes_tx(tx: &mut Transaction<'_, Sqlite>, nodes: &[GraphNode]) -> Result<()> {
    let refs: Vec<&GraphNode> = nodes.iter().collect();
    upsert_node_refs_tx(tx, &refs).await
}

async fn upsert_node_refs_tx(tx: &mut Transaction<'_, Sqlite>, nodes: &[&GraphNode]) -> Result<()> {
    for chunk in nodes.chunks(NODES_PER_STMT) {
        let mut qb = QueryBuilder::<Sqlite>::new(
            "INSERT INTO graph_nodes ( \
               id, repo_name, kind, name, qualified_name, file_path, language, \
               start_line, end_line, start_column, end_column, \
               docstring, signature, visibility, \
               is_exported, is_default_export, is_async, is_static, is_abstract, \
               decorators, type_parameters, return_type, updated_at \
             ) ",
        );
        let mut rows: Vec<(&GraphNode, Option<String>, Option<String>)> =
            Vec::with_capacity(chunk.len());
        for &node in chunk {
            let decorators_json = if node.decorators.is_empty() {
                None
            } else {
                Some(serde_json::to_string(&node.decorators)?)
            };
            let type_params_json = if node.type_parameters.is_empty() {
                None
            } else {
                Some(serde_json::to_string(&node.type_parameters)?)
            };
            rows.push((node, decorators_json, type_params_json));
        }
        qb.push_values(rows, |mut b, (node, decorators_json, type_params_json)| {
            b.push_bind(&node.id)
                .push_bind(&node.repo_name)
                .push_bind(node.kind.as_str())
                .push_bind(&node.name)
                .push_bind(&node.qualified_name)
                .push_bind(&node.file_path)
                .push_bind(&node.language)
                .push_bind(node.start_line)
                .push_bind(node.end_line)
                .push_bind(node.start_column)
                .push_bind(node.end_column)
                .push_bind(&node.docstring)
                .push_bind(&node.signature)
                .push_bind(&node.visibility)
                .push_bind(i64::from(node.is_exported))
                .push_bind(i64::from(node.is_default_export))
                .push_bind(i64::from(node.is_async))
                .push_bind(i64::from(node.is_static))
                .push_bind(i64::from(node.is_abstract))
                .push_bind(decorators_json)
                .push_bind(type_params_json)
                .push_bind(&node.return_type)
                .push_bind(node.updated_at);
        });
        qb.push(
            " ON CONFLICT(id) DO UPDATE SET \
               repo_name = excluded.repo_name, \
               kind = excluded.kind, \
               name = excluded.name, \
               qualified_name = excluded.qualified_name, \
               file_path = excluded.file_path, \
               language = excluded.language, \
               start_line = excluded.start_line, \
               end_line = excluded.end_line, \
               start_column = excluded.start_column, \
               end_column = excluded.end_column, \
               docstring = excluded.docstring, \
               signature = excluded.signature, \
               visibility = excluded.visibility, \
               is_exported = excluded.is_exported, \
               is_default_export = excluded.is_default_export, \
               is_async = excluded.is_async, \
               is_static = excluded.is_static, \
               is_abstract = excluded.is_abstract, \
               decorators = excluded.decorators, \
               type_parameters = excluded.type_parameters, \
               return_type = excluded.return_type, \
               updated_at = excluded.updated_at",
        );
        qb.build()
            .execute(&mut **tx)
            .await
            .context("insert graph_nodes")?;
    }
    Ok(())
}

async fn insert_edges_tx(tx: &mut Transaction<'_, Sqlite>, edges: &[GraphEdge]) -> Result<()> {
    let refs: Vec<&GraphEdge> = edges.iter().collect();
    insert_edge_refs_tx(tx, &refs).await
}

async fn insert_edge_refs_tx(tx: &mut Transaction<'_, Sqlite>, edges: &[&GraphEdge]) -> Result<()> {
    for chunk in edges.chunks(EDGES_PER_STMT) {
        let mut qb = QueryBuilder::<Sqlite>::new(
            "INSERT OR IGNORE INTO graph_edges \
             (repo_name, source, target, kind, metadata, line, col, provenance) ",
        );
        let mut rows: Vec<(&GraphEdge, Option<String>)> = Vec::with_capacity(chunk.len());
        for &edge in chunk {
            let metadata_json = edge
                .metadata
                .as_ref()
                .map(serde_json::to_string)
                .transpose()?;
            rows.push((edge, metadata_json));
        }
        qb.push_values(rows, |mut b, (edge, metadata_json)| {
            b.push_bind(&edge.repo_name)
                .push_bind(&edge.source)
                .push_bind(&edge.target)
                .push_bind(edge.kind.as_str())
                .push_bind(metadata_json)
                .push_bind(edge.line)
                .push_bind(edge.column)
                .push_bind(edge.provenance.map(EdgeProvenance::as_str));
        });
        qb.build()
            .execute(&mut **tx)
            .await
            .context("insert graph_edges")?;
    }
    Ok(())
}

async fn insert_imports_tx(
    tx: &mut Transaction<'_, Sqlite>,
    imports: &[GraphImport],
) -> Result<()> {
    let refs: Vec<&GraphImport> = imports.iter().collect();
    insert_import_refs_tx(tx, &refs).await
}

async fn insert_import_refs_tx(
    tx: &mut Transaction<'_, Sqlite>,
    imports: &[&GraphImport],
) -> Result<()> {
    for chunk in imports.chunks(IMPORTS_PER_STMT) {
        let mut qb = QueryBuilder::<Sqlite>::new(
            "INSERT INTO graph_imports \
             (repo_name, file_path, source_specifier, imported_name, local_name, is_default, is_namespace, is_reexport, line) ",
        );
        qb.push_values(chunk, |mut b, imp| {
            b.push_bind(&imp.repo_name)
                .push_bind(&imp.file_path)
                .push_bind(&imp.source_specifier)
                .push_bind(&imp.imported_name)
                .push_bind(&imp.local_name)
                .push_bind(i64::from(imp.is_default))
                .push_bind(i64::from(imp.is_namespace))
                .push_bind(i64::from(imp.is_reexport))
                .push_bind(imp.line);
        });
        qb.build()
            .execute(&mut **tx)
            .await
            .context("insert graph_imports")?;
    }
    Ok(())
}

async fn insert_unresolved_refs_tx(
    tx: &mut Transaction<'_, Sqlite>,
    refs: &[UnresolvedRef],
) -> Result<()> {
    for chunk in refs.chunks(REFS_PER_STMT) {
        let mut qb = QueryBuilder::<Sqlite>::new(
            "INSERT INTO graph_unresolved_refs \
             (repo_name, from_node_id, reference_name, reference_kind, line, col, candidates, file_path, language, status, name_tail) ",
        );
        let mut rows: Vec<(&UnresolvedRef, Option<String>, String)> =
            Vec::with_capacity(chunk.len());
        for r in chunk {
            let candidates_json = if r.candidates.is_empty() {
                None
            } else {
                Some(serde_json::to_string(&r.candidates)?)
            };
            let tail = if r.name_tail.is_empty() {
                reference_name_tail(&r.reference_name).to_string()
            } else {
                r.name_tail.clone()
            };
            rows.push((r, candidates_json, tail));
        }
        qb.push_values(rows, |mut b, (r, candidates_json, tail)| {
            b.push_bind(&r.repo_name)
                .push_bind(&r.from_node_id)
                .push_bind(&r.reference_name)
                .push_bind(r.reference_kind.as_str())
                .push_bind(r.line)
                .push_bind(r.column)
                .push_bind(candidates_json)
                .push_bind(&r.file_path)
                .push_bind(&r.language)
                .push_bind(r.status.as_str())
                .push_bind(tail);
        });
        qb.build()
            .execute(&mut **tx)
            .await
            .context("insert graph_unresolved_refs")?;
    }
    Ok(())
}

async fn get_cross_file_incoming_edges_tx(
    tx: &mut Transaction<'_, Sqlite>,
    repo_name: &str,
    file_path: &str,
) -> Result<Vec<CrossFileIncomingEdge>> {
    let rows = sqlx::query(
        "SELECT e.repo_name, e.source, e.target, e.kind, e.metadata, e.line, e.col, e.provenance, \
                tgt.name AS target_name, tgt.qualified_name AS target_qualified_name, tgt.kind AS target_kind, \
                src.file_path AS source_file_path, src.language AS source_language \
         FROM graph_nodes tgt \
         CROSS JOIN graph_edges e ON e.target = tgt.id \
         CROSS JOIN graph_nodes src ON src.id = e.source \
         WHERE tgt.repo_name = ? \
           AND tgt.file_path = ? \
           AND e.kind != 'contains' \
           AND (e.provenance IS NULL OR e.provenance != 'scip') \
           AND src.file_path != ?",
    )
    .bind(repo_name)
    .bind(file_path)
    .bind(file_path)
    .fetch_all(&mut **tx)
    .await
    .context("get_cross_file_incoming_edges_with_target")?;

    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let target_kind_str: String = row.try_get("target_kind")?;
        let target_kind = NodeKind::from_str(&target_kind_str).map_err(anyhow::Error::msg)?;
        let target_name: String = row.try_get("target_name")?;
        let target_qualified_name: String = row.try_get("target_qualified_name")?;
        let source_file_path: String = row.try_get("source_file_path")?;
        let source_language: String = row.try_get("source_language")?;
        let edge = row_to_edge(row)?;
        out.push(CrossFileIncomingEdge {
            edge,
            target_name,
            target_qualified_name,
            target_kind,
            source_file_path,
            source_language,
        });
    }
    Ok(out)
}

fn edge_kind_to_u8(kind: EdgeKind) -> u8 {
    match kind {
        EdgeKind::Contains => 0,
        EdgeKind::Calls => 1,
        EdgeKind::Imports => 2,
        EdgeKind::Exports => 3,
        EdgeKind::Extends => 4,
        EdgeKind::Implements => 5,
        EdgeKind::References => 6,
        EdgeKind::TypeOf => 7,
        EdgeKind::Returns => 8,
        EdgeKind::Instantiates => 9,
        EdgeKind::Overrides => 10,
        EdgeKind::Decorates => 11,
    }
}

fn u8_to_edge_kind(code: u8) -> EdgeKind {
    match code {
        0 => EdgeKind::Contains,
        1 => EdgeKind::Calls,
        2 => EdgeKind::Imports,
        3 => EdgeKind::Exports,
        4 => EdgeKind::Extends,
        5 => EdgeKind::Implements,
        6 => EdgeKind::References,
        7 => EdgeKind::TypeOf,
        8 => EdgeKind::Returns,
        9 => EdgeKind::Instantiates,
        10 => EdgeKind::Overrides,
        _ => EdgeKind::Decorates,
    }
}

fn parse_json_str_vec(raw: Option<&str>) -> Vec<String> {
    match raw {
        None | Some("") | Some("[]") => Vec::new(),
        Some(s) => serde_json::from_str::<Vec<String>>(s).unwrap_or_default(),
    }
}

fn row_to_viewer_node_positional(
    row: sqlx::sqlite::SqliteRow,
    repo_name: &str,
) -> Result<GraphNode> {
    let kind_str: &str = row.try_get(1)?;
    let kind = NodeKind::from_str(kind_str).map_err(anyhow::Error::msg)?;

    Ok(GraphNode {
        id: row.try_get(0)?,
        repo_name: repo_name.to_string(),
        kind,
        name: row.try_get(2)?,
        qualified_name: row.try_get(3)?,
        file_path: row.try_get(4)?,
        language: row.try_get(5)?,
        start_line: row.try_get(6)?,
        end_line: row.try_get(7)?,
        start_column: 0,
        end_column: 0,
        docstring: None,
        signature: None,
        visibility: None,
        is_exported: false,
        is_default_export: false,
        is_async: false,
        is_static: false,
        is_abstract: false,
        decorators: Vec::new(),
        type_parameters: Vec::new(),
        return_type: None,
        updated_at: 0,
        metrics: NodeMetrics::default(),
        semantic_cluster: None,
        semantic_label: None,
        semantic_x: None,
        semantic_y: None,
    })
}

fn row_to_node_positional(row: sqlx::sqlite::SqliteRow) -> Result<GraphNode> {
    let kind_str: &str = row.try_get(2)?;
    let kind = NodeKind::from_str(kind_str).map_err(anyhow::Error::msg)?;
    let decorators = parse_json_str_vec(row.try_get(19)?);
    let type_parameters = parse_json_str_vec(row.try_get(20)?);

    Ok(GraphNode {
        id: row.try_get(0)?,
        repo_name: row.try_get(1)?,
        kind,
        name: row.try_get(3)?,
        qualified_name: row.try_get(4)?,
        file_path: row.try_get(5)?,
        language: row.try_get(6)?,
        start_line: row.try_get(7)?,
        end_line: row.try_get(8)?,
        start_column: row.try_get(9)?,
        end_column: row.try_get(10)?,
        docstring: row.try_get(11)?,
        signature: row.try_get(12)?,
        visibility: row.try_get(13)?,
        is_exported: row.try_get::<i64, _>(14)? != 0,
        is_default_export: row.try_get::<i64, _>(15).unwrap_or(0) != 0,
        is_async: row.try_get::<i64, _>(16)? != 0,
        is_static: row.try_get::<i64, _>(17)? != 0,
        is_abstract: row.try_get::<i64, _>(18)? != 0,
        decorators,
        type_parameters,
        return_type: row.try_get(21)?,
        updated_at: row.try_get(22)?,
        metrics: NodeMetrics::default(),
        semantic_cluster: None,
        semantic_label: None,
        semantic_x: None,
        semantic_y: None,
    })
}

fn row_to_node(row: sqlx::sqlite::SqliteRow) -> Result<GraphNode> {
    let kind_str: &str = row.try_get("kind")?;
    let kind = NodeKind::from_str(kind_str).map_err(anyhow::Error::msg)?;
    let decorators = parse_json_str_vec(row.try_get("decorators")?);
    let type_parameters = parse_json_str_vec(row.try_get("type_parameters")?);

    Ok(GraphNode {
        id: row.try_get("id")?,
        repo_name: row.try_get("repo_name")?,
        kind,
        name: row.try_get("name")?,
        qualified_name: row.try_get("qualified_name")?,
        file_path: row.try_get("file_path")?,
        language: row.try_get("language")?,
        start_line: row.try_get("start_line")?,
        end_line: row.try_get("end_line")?,
        start_column: row.try_get("start_column")?,
        end_column: row.try_get("end_column")?,
        docstring: row.try_get("docstring")?,
        signature: row.try_get("signature")?,
        visibility: row.try_get("visibility")?,
        is_exported: row.try_get::<i64, _>("is_exported")? != 0,
        is_default_export: row
            .try_get::<i64, _>("is_default_export")
            .unwrap_or(0)
            != 0,
        is_async: row.try_get::<i64, _>("is_async")? != 0,
        is_static: row.try_get::<i64, _>("is_static")? != 0,
        is_abstract: row.try_get::<i64, _>("is_abstract")? != 0,
        decorators,
        type_parameters,
        return_type: row.try_get("return_type")?,
        updated_at: row.try_get("updated_at")?,
        metrics: NodeMetrics::default(),
        semantic_cluster: None,
        semantic_label: None,
        semantic_x: None,
        semantic_y: None,
    })
}

fn row_to_metrics(row: &sqlx::sqlite::SqliteRow) -> Result<NodeMetrics> {
    Ok(NodeMetrics {
        sloc: row.try_get("sloc")?,
        cyclomatic: row.try_get("cyclomatic")?,
        cognitive: row.try_get("cognitive")?,
        max_nesting: row.try_get("max_nesting")?,
        param_count: row.try_get("param_count")?,
        symbol_count: row.try_get("symbol_count")?,
        total_cyclomatic: row.try_get("total_cyclomatic")?,
        total_cognitive: row.try_get("total_cognitive")?,
        fan_in: row.try_get("fan_in")?,
        fan_out: row.try_get("fan_out")?,
        impact_count: row.try_get("impact_count")?,
        pagerank: row.try_get("pagerank")?,
        in_cycle: row.try_get::<i64, _>("in_cycle")? != 0,
        cycle_size: row.try_get("cycle_size")?,
        hotspot_score: row.try_get("hotspot_score")?,
    })
}

async fn upsert_metrics_tx(
    tx: &mut Transaction<'_, Sqlite>,
    repo_name: &str,
    entries: &[(&str, &NodeMetrics)],
) -> Result<()> {
    for chunk in entries.chunks(METRICS_PER_STMT) {
        let mut qb = QueryBuilder::<Sqlite>::new(
            "INSERT OR REPLACE INTO graph_node_metrics \
             (node_id, repo_name, sloc, cyclomatic, cognitive, max_nesting, param_count, \
              symbol_count, total_cyclomatic, total_cognitive, fan_in, fan_out, \
              impact_count, pagerank, in_cycle, cycle_size, hotspot_score) ",
        );
        qb.push_values(chunk, |mut b, &(node_id, m)| {
            b.push_bind(node_id)
                .push_bind(repo_name)
                .push_bind(m.sloc)
                .push_bind(m.cyclomatic)
                .push_bind(m.cognitive)
                .push_bind(m.max_nesting)
                .push_bind(m.param_count)
                .push_bind(m.symbol_count)
                .push_bind(m.total_cyclomatic)
                .push_bind(m.total_cognitive)
                .push_bind(m.fan_in)
                .push_bind(m.fan_out)
                .push_bind(m.impact_count)
                .push_bind(m.pagerank)
                .push_bind(if m.in_cycle { 1i64 } else { 0i64 })
                .push_bind(m.cycle_size)
                .push_bind(m.hotspot_score);
        });
        qb.build()
            .execute(&mut **tx)
            .await
            .context("upserting graph_node_metrics")?;
    }
    Ok(())
}

fn row_to_edge(row: sqlx::sqlite::SqliteRow) -> Result<GraphEdge> {
    let kind_str: String = row.try_get("kind")?;
    let kind = EdgeKind::from_str(&kind_str).map_err(anyhow::Error::msg)?;
    let metadata_raw: Option<String> = row.try_get("metadata")?;
    let metadata = match metadata_raw.as_deref() {
        None | Some("") | Some("{}") => None,
        Some(s) => serde_json::from_str(s).ok(),
    };
    let prov_raw: Option<String> = row.try_get("provenance")?;
    let provenance = prov_raw
        .as_deref()
        .and_then(|s| EdgeProvenance::from_str(s).ok());

    Ok(GraphEdge {
        repo_name: row.try_get("repo_name")?,
        source: row.try_get("source")?,
        target: row.try_get("target")?,
        kind,
        metadata,
        line: row.try_get("line")?,
        column: row.try_get("col")?,
        provenance,
    })
}

fn row_to_unresolved_ref(row: sqlx::sqlite::SqliteRow) -> Result<UnresolvedRef> {
    let kind_str: String = row.try_get("reference_kind")?;
    let reference_kind = EdgeKind::from_str(&kind_str).map_err(anyhow::Error::msg)?;
    let status_str: String = row.try_get("status")?;
    let status = RefStatus::from_str(&status_str).unwrap_or(RefStatus::Pending);
    let candidates_raw: Option<String> = row.try_get("candidates")?;
    let candidates = candidates_raw
        .as_deref()
        .and_then(|s| serde_json::from_str::<Vec<String>>(s).ok())
        .unwrap_or_default();

    Ok(UnresolvedRef {
        id: Some(row.try_get("id")?),
        repo_name: row.try_get("repo_name")?,
        from_node_id: row.try_get("from_node_id")?,
        reference_name: row.try_get("reference_name")?,
        reference_kind,
        line: row.try_get("line")?,
        column: row.try_get("col")?,
        candidates,
        file_path: row.try_get("file_path")?,
        language: row.try_get("language")?,
        status,
        name_tail: row.try_get("name_tail")?,
    })
}

fn row_to_import(row: sqlx::sqlite::SqliteRow) -> Result<GraphImport> {
    Ok(GraphImport {
        repo_name: row.try_get("repo_name")?,
        file_path: row.try_get("file_path")?,
        source_specifier: row.try_get("source_specifier")?,
        imported_name: row.try_get("imported_name")?,
        local_name: row.try_get("local_name")?,
        is_default: row.try_get::<i64, _>("is_default")? != 0,
        is_namespace: row.try_get::<i64, _>("is_namespace")? != 0,
        is_reexport: row.try_get::<i64, _>("is_reexport").unwrap_or(0) != 0,
        line: row.try_get("line")?,
    })
}
