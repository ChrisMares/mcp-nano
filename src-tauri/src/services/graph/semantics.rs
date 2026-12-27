use std::collections::HashMap;

use anyhow::{Context, Result};
use sqlx::{QueryBuilder, Row, Sqlite, SqlitePool};

const SEMANTIC_MIN_COSINE: f32 = 0.82;
const SEMANTIC_NEIGHBORS_PER_NODE: usize = 5;
const SEMANTIC_MAX_NODES: usize = 2000;

struct SemanticsComputation {
    kept_ids: Vec<String>,
    assignments: Vec<usize>,
    coords: Vec<(f32, f32)>,
    mean_x: f32,
    mean_y: f32,
    std_x: f32,
    std_y: f32,
    labels: HashMap<usize, String>,
    edges: Vec<(String, String, f32)>,
}

fn normalize(mut v: Vec<f32>) -> Option<Vec<f32>> {
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if !norm.is_finite() || norm <= 0.0 {
        return None;
    }
    for x in &mut v {
        *x /= norm;
    }
    Some(v)
}

fn dot(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

fn projection_axes(dim: usize) -> (Vec<f32>, Vec<f32>) {
    let mut a = Vec::with_capacity(dim);
    let mut b = Vec::with_capacity(dim);
    for i in 0..dim {
        let t = i as f32 + 1.0;
        a.push(((t * 12.9898).sin() * 43758.5453).fract());
        b.push(((t * 78.233).cos() * 15485.1234).fract());
    }
    (a, b)
}

fn label_cluster<'a>(
    members: &[&str],
    node_names: &HashMap<&'a str, &'a str>,
    node_paths: &HashMap<&'a str, &'a str>,
) -> String {
    let mut counts: HashMap<String, usize> = HashMap::new();
    for id in members {
        let mut add_words = |text: &str| {
            for word in text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')) {
                let lower = word.to_ascii_lowercase();
                if lower.len() < 3 || lower.chars().all(|c| c.is_ascii_digit()) {
                    continue;
                }
                *counts.entry(lower).or_insert(0) += 1;
            }
        };
        if let Some(name) = node_names.get(id) {
            add_words(name);
        }
        if let Some(path) = node_paths.get(id) {
            if let Some(stem) = path.rsplit('/').next() {
                let stem = stem.split('.').next().unwrap_or(stem);
                add_words(stem);
            }
        }
    }
    let mut pairs: Vec<(String, usize)> = counts.into_iter().collect();
    pairs.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let label = pairs
        .into_iter()
        .take(3)
        .map(|(w, _)| w)
        .collect::<Vec<_>>()
        .join(" · ");
    if label.is_empty() {
        "cluster".to_string()
    } else {
        label
    }
}

/// Compute semantic similarity edges, clusters, and 2D semantic coordinates
/// for a repository from per-node pooled dense embeddings and persist them.
pub async fn index_repo_semantics(
    pool: &SqlitePool,
    repo_name: &str,
    raw_embeddings: &HashMap<String, Vec<f32>>,
) -> Result<()> {
    if raw_embeddings.is_empty() {
        return Ok(());
    }
    let meta_rows = sqlx::query(
        "SELECT id, name, file_path FROM graph_nodes WHERE repo_name = ? ORDER BY id ASC",
    )
    .bind(repo_name)
    .fetch_all(pool)
    .await
    .context("semantics: loading nodes")?;
    let mut name_owned: HashMap<String, String> = HashMap::new();
    let mut path_owned: HashMap<String, String> = HashMap::new();
    let mut ordered_ids: Vec<String> = Vec::new();
    for row in meta_rows {
        let id: String = row.try_get("id")?;
        if raw_embeddings.contains_key(&id) {
            name_owned.insert(id.clone(), row.try_get::<String, _>("name")?);
            path_owned.insert(id.clone(), row.try_get::<String, _>("file_path")?);
            ordered_ids.push(id);
        }
    }
    if ordered_ids.is_empty() {
        return Ok(());
    }
    ordered_ids.truncate(SEMANTIC_MAX_NODES);

    let dim = raw_embeddings
        .get(&ordered_ids[0])
        .map(Vec::len)
        .unwrap_or(0);
    if dim == 0 {
        return Ok(());
    }
    let mut vectors: Vec<Vec<f32>> = Vec::with_capacity(ordered_ids.len());
    let mut kept_ids: Vec<String> = Vec::with_capacity(ordered_ids.len());
    for id in ordered_ids {
        if let Some(v) = raw_embeddings.get(&id) {
            if v.len() == dim {
                if let Some(n) = normalize(v.clone()) {
                    kept_ids.push(id);
                    vectors.push(n);
                }
            }
        }
    }
    let n = kept_ids.len();
    if n == 0 {
        return Ok(());
    }

    // K-means and the O(n²) cosine neighbor pass are CPU-heavy: run them off
    // the Tokio runtime so ingestion IPC and Qdrant tasks stay responsive.
    let computed = tokio::task::spawn_blocking(move || -> Result<SemanticsComputation> {
        let n = kept_ids.len();
        // Cluster with deterministic k-means on cosine similarity.
        let k = ((n as f64).sqrt() / 1.5).round().clamp(2.0, 24.0) as usize;
        let k = k.min(n);
        let mut centroids: Vec<Vec<f32>> = (0..k)
            .map(|c| vectors[(c * n) / k].clone())
            .collect();
        let mut assignments = vec![0usize; n];
        for _ in 0..12 {
            let mut changed = false;
            for (i, v) in vectors.iter().enumerate() {
                let mut best = 0usize;
                let mut best_sim = f32::NEG_INFINITY;
                for (c, centroid) in centroids.iter().enumerate() {
                    let sim = dot(v, centroid);
                    if sim > best_sim {
                        best_sim = sim;
                        best = c;
                    }
                }
                if assignments[i] != best {
                    assignments[i] = best;
                    changed = true;
                }
            }
            let mut sums = vec![vec![0.0f32; dim]; k];
            let mut counts = vec![0usize; k];
            for (i, v) in vectors.iter().enumerate() {
                let c = assignments[i];
                counts[c] += 1;
                for d in 0..dim {
                    sums[c][d] += v[d];
                }
            }
            for c in 0..k {
                if counts[c] > 0 {
                    if let Some(centroid) = normalize(sums[c].clone()) {
                        centroids[c] = centroid;
                    }
                }
            }
            if !changed {
                break;
            }
        }

        let (axis_x, axis_y) = projection_axes(dim);
        let mut coords: Vec<(f32, f32)> = Vec::with_capacity(n);
        for v in &vectors {
            let x = dot(v, &axis_x);
            let y = dot(v, &axis_y);
            coords.push((x, y));
        }
        let mean_x = coords.iter().map(|(x, _)| *x).sum::<f32>() / n as f32;
        let mean_y = coords.iter().map(|(_, y)| *y).sum::<f32>() / n as f32;
        let std_x = (coords
            .iter()
            .map(|(x, _)| (*x - mean_x).powi(2))
            .sum::<f32>()
            / n as f32)
            .sqrt()
            .max(1e-6);
        let std_y = (coords
            .iter()
            .map(|(_, y)| (*y - mean_y).powi(2))
            .sum::<f32>()
            / n as f32)
            .sqrt()
            .max(1e-6);

        let labels = {
            let mut cluster_members: HashMap<usize, Vec<&str>> = HashMap::new();
            for (i, id) in kept_ids.iter().enumerate() {
                cluster_members
                    .entry(assignments[i])
                    .or_default()
                    .push(id.as_str());
            }
            let name_refs: HashMap<&str, &str> = name_owned
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect();
            let path_refs: HashMap<&str, &str> = path_owned
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect();
            let mut labels: HashMap<usize, String> = HashMap::new();
            for (cid, members) in &cluster_members {
                labels.insert(*cid, label_cluster(members, &name_refs, &path_refs));
            }
            labels
        };

        // Top-k semantic similarity edges.
        let mut pair_scores: HashMap<(usize, usize), f32> = HashMap::new();
        for i in 0..n {
            let mut scored: Vec<(f32, usize)> = Vec::with_capacity(n.saturating_sub(1));
            for j in 0..n {
                if i == j {
                    continue;
                }
                let sim = dot(&vectors[i], &vectors[j]);
                if sim >= SEMANTIC_MIN_COSINE {
                    scored.push((sim, j));
                }
            }
            scored.sort_by(|a, b| {
                b.0.total_cmp(&a.0)
                    .then_with(|| kept_ids[a.1].cmp(&kept_ids[b.1]))
            });
            for &(sim, j) in scored.iter().take(SEMANTIC_NEIGHBORS_PER_NODE) {
                let (a, b) = if i < j { (i, j) } else { (j, i) };
                pair_scores
                    .entry((a, b))
                    .and_modify(|s| *s = s.max(sim))
                    .or_insert(sim);
            }
        }
        let mut edges: Vec<(String, String, f32)> = pair_scores
            .into_iter()
            .map(|((a, b), score)| {
                (
                    kept_ids[a].clone(),
                    kept_ids[b].clone(),
                    score,
                )
            })
            .collect();
        edges.sort_by(|a, b| b.2.total_cmp(&a.2).then_with(|| a.0.cmp(&b.0)));
        edges.truncate(20_000);

        Ok(SemanticsComputation {
            kept_ids,
            assignments,
            coords,
            mean_x,
            mean_y,
            std_x,
            std_y,
            labels,
            edges,
        })
    })
    .await
    .map_err(|e| anyhow::anyhow!("semantics computation task failed: {e}"))??;

    let SemanticsComputation {
        kept_ids,
        assignments,
        coords,
        mean_x,
        mean_y,
        std_x,
        std_y,
        labels,
        edges,
    } = computed;

    let mut tx = pool
        .begin()
        .await
        .context("semantics: begin transaction")?;
    sqlx::query("DELETE FROM graph_node_semantics WHERE repo_name = ?")
        .bind(repo_name)
        .execute(&mut *tx)
        .await
        .context("semantics: clearing old node semantics")?;
    sqlx::query("DELETE FROM graph_semantic_edges WHERE repo_name = ?")
        .bind(repo_name)
        .execute(&mut *tx)
        .await
        .context("semantics: clearing old semantic edges")?;

    for chunk in kept_ids.chunks(200).enumerate() {
        let start = chunk.0 * 200;
        let rows: Vec<(String, usize, String, f32, f32)> = chunk
            .1
            .iter()
            .enumerate()
            .map(|(offset, id)| {
                let i = start + offset;
                let c = assignments[i];
                let (x, y) = coords[i];
                (
                    id.clone(),
                    c as usize,
                    labels.get(&c).cloned().unwrap_or_else(|| "cluster".into()),
                    ((x - mean_x) / std_x).clamp(-4.0, 4.0),
                    ((y - mean_y) / std_y).clamp(-4.0, 4.0),
                )
            })
            .collect();
        let mut qb = QueryBuilder::<Sqlite>::new(
            "INSERT INTO graph_node_semantics (node_id, repo_name, cluster_id, cluster_label, sem_x, sem_y) ",
        );
        qb.push_values(rows, |mut b, (id, cid, label, x, y)| {
            b.push_bind(id)
                .push_bind(repo_name)
                .push_bind(cid as i64)
                .push_bind(label)
                .push_bind(f64::from(x))
                .push_bind(f64::from(y));
        });
        qb.build()
            .execute(&mut *tx)
            .await
            .context("semantics: inserting node semantics")?;
    }

    for chunk in edges.chunks(200) {
        let mut qb = QueryBuilder::<Sqlite>::new(
            "INSERT OR REPLACE INTO graph_semantic_edges (repo_name, source, target, score) ",
        );
        qb.push_values(
            chunk
                .iter()
                .map(|(source, target, score)| (source.as_str(), target.as_str(), *score)),
            |mut b, (source, target, score)| {
                b.push_bind(repo_name)
                    .push_bind(source)
                    .push_bind(target)
                    .push_bind(f64::from(score));
            },
        );
        qb.build()
            .execute(&mut *tx)
            .await
            .context("semantics: inserting semantic edges")?;
    }
    tx.commit()
        .await
        .context("semantics: commit transaction")?;
    tracing::info!(
        "graph semantics indexed repo={repo_name} nodes={n} edges={} clusters={}",
        edges.len(),
        labels.len()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::graph::extract::extract_file;
    use crate::services::ingestion::code_chunker::Language;
    use crate::services::graph::GraphService;

    #[test]
    fn projection_axes_are_fractional_and_varied() {
        let (x, y) = projection_axes(8);
        assert!(x.iter().all(|v| v.abs() < 1.0));
        assert!(y.iter().all(|v| v.abs() < 1.0));
        assert!(x.windows(2).any(|w| w[0] != w[1]));
        assert!(y.windows(2).any(|w| w[0] != w[1]));
    }

    #[tokio::test]
    async fn index_repo_semantics_persists_clusters_and_edges() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let pool = crate::controllers::debug::open_sqlite_pool(dir.path()).await;
        let svc = GraphService::new(pool.clone());
        let ext = extract_file(
            "sem-repo",
            "src/lib.rs",
            Language::Rust,
            "pub fn alpha() {}\npub fn beta() {}\npub fn gamma() {}\n",
        );
        svc.index_repo_extractions("sem-repo", &[ext]).await?;
        let alpha = svc.store().get_nodes_by_name("sem-repo", "alpha").await?[0]
            .id
            .clone();
        let beta = svc.store().get_nodes_by_name("sem-repo", "beta").await?[0]
            .id
            .clone();
        let gamma = svc.store().get_nodes_by_name("sem-repo", "gamma").await?[0]
            .id
            .clone();
        let mut embeddings = HashMap::new();
        embeddings.insert(alpha.clone(), vec![1.0, 0.0, 0.0]);
        embeddings.insert(beta.clone(), vec![0.99, 0.05, 0.0]);
        embeddings.insert(gamma, vec![0.0, 0.0, 1.0]);
        index_repo_semantics(&pool, "sem-repo", &embeddings).await?;
        let semantics_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM graph_node_semantics WHERE repo_name = ?")
                .bind("sem-repo")
                .fetch_one(&pool)
                .await?;
        assert_eq!(semantics_count, 3);
        let edges_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM graph_semantic_edges WHERE repo_name = ?")
                .bind("sem-repo")
                .fetch_one(&pool)
                .await?;
        assert!(edges_count >= 1, "similar pair should create an edge");
        let alpha_neighbors = svc
            .store()
            .get_semantic_neighbors("sem-repo", &alpha, 5)
            .await?;
        let beta_neighbors = svc
            .store()
            .get_semantic_neighbors("sem-repo", &beta, 5)
            .await?;
        assert!(
            alpha_neighbors.iter().any(|(id, _)| id == &beta),
            "neighbors should include the similar node from either edge direction"
        );
        assert!(
            beta_neighbors.iter().any(|(id, _)| id == &alpha),
            "neighbors should be visible to the stored target node too"
        );
        let rows = sqlx::query(
            "SELECT cluster_id, cluster_label, sem_x, sem_y FROM graph_node_semantics WHERE repo_name = ?",
        )
        .bind("sem-repo")
        .fetch_all(&pool)
        .await?;
        assert!(rows.iter().all(|r| r.try_get::<f64, _>("sem_x").is_ok()));
        svc.delete_repo("sem-repo").await?;
        let remaining: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM graph_semantic_edges WHERE repo_name = ?",
        )
        .bind("sem-repo")
        .fetch_one(&pool)
        .await?;
        assert_eq!(remaining, 0);
        Ok(())
    }
}

