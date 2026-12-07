use super::MemoryDb;
use super::memories::{
    GRAPH_NODE_SELECT, GraphNodeRecord, MEMORY_SELECT, memory_lineage_locked,
    memory_timeline_locked, row_to_graph_record, row_to_memory,
};
use super::read_active_embedding_signature_locked;
use super::search::{
    MEMORY_FILTER_PREDICATE, count_filtered_memories_locked, memory_filter_params,
    recent_memory_order,
};
use crate::config::EMBEDDING_DIM;
use crate::embed::EmbeddingVector;
use crate::models::*;
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::{HashMap, HashSet};

impl MemoryDb {
    pub fn memory_context(&self, memory_id: &str) -> Result<Option<MemoryContextResponse>> {
        let conn = self.conn.lock().unwrap();
        let mem_sql = format!("{MEMORY_SELECT} WHERE m.id = ?1 AND m.status != 'deleted'");
        let Some(memory) = conn
            .query_row(&mem_sql, params![memory_id], row_to_memory)
            .optional()?
        else {
            return Ok(None);
        };

        let timeline = memory_timeline_locked(&conn, memory_id, 5, 5)?;
        let lineage = memory_lineage_locked(&conn, &memory)?;

        let candidate_filter = SearchFilter {
            project_id: memory.project_id.clone(),
            ..Default::default()
        };
        let mut records = load_graph_records_locked(&conn, &candidate_filter, true, 160)?;
        let mut seen_ids: HashSet<String> = records.iter().map(|r| r.hit.id.clone()).collect();
        let extra_ids: Vec<String> = std::iter::once(memory.id.clone())
            .chain(lineage.iter().map(|h| h.id.clone()))
            .filter(|id| seen_ids.insert(id.clone()))
            .collect();
        if !extra_ids.is_empty() {
            let extra_sql =
                format!("{GRAPH_NODE_SELECT} WHERE m.id = ?1 AND m.status != 'deleted'");
            let mut stmt = conn.prepare(&extra_sql)?;
            for id in extra_ids {
                if let Some(rec) = stmt
                    .query_row(params![id], |row| row_to_graph_record(row, 1.0))
                    .optional()?
                {
                    records.push(rec);
                }
            }
        }

        let by_id: HashMap<String, MemoryHit> = records
            .iter()
            .map(|r| (r.hit.id.clone(), r.hit.clone()))
            .collect();
        let anchor_idx = records
            .iter()
            .position(|r| r.hit.id == memory_id)
            .unwrap_or(0);
        let active_sig = read_active_embedding_signature_locked(&conn);
        let edges =
            compute_edges_for_focal_locked(&conn, &records, anchor_idx, active_sig.as_deref());
        let mut neighbors = Vec::new();
        for edge in edges {
            if edge.source != memory_id && edge.target != memory_id {
                continue;
            }
            let (other_id, direction) = if edge.source == memory_id {
                let dir = if edge.kind == "supersedes" {
                    "outgoing"
                } else {
                    "undirected"
                };
                (&edge.target, dir)
            } else {
                let dir = if edge.kind == "supersedes" {
                    "incoming"
                } else {
                    "undirected"
                };
                (&edge.source, dir)
            };
            if let Some(other) = by_id.get(other_id) {
                neighbors.push(NeighborLink {
                    memory: other.clone(),
                    edge_kind: edge.kind,
                    weight: edge.weight,
                    label: edge.label,
                    direction: direction.to_string(),
                });
            }
        }
        neighbors.sort_by(|a, b| {
            b.weight
                .partial_cmp(&a.weight)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.memory.updated_at.cmp(&a.memory.updated_at))
        });
        neighbors.truncate(24);

        Ok(Some(MemoryContextResponse {
            memory,
            timeline,
            lineage,
            neighbors,
        }))
    }

    pub fn build_memory_graph(
        &self,
        filter: &SearchFilter,
        limit: usize,
        query_embedding: Option<&[f32]>,
    ) -> Result<MemoryGraphResponse> {
        self.build_memory_graph_impl(filter, limit, query_embedding.map(|v| (v, None)))
    }

    pub fn build_memory_graph_with_vector(
        &self,
        filter: &SearchFilter,
        limit: usize,
        query_embedding: Option<&EmbeddingVector>,
    ) -> Result<MemoryGraphResponse> {
        self.build_memory_graph_impl(
            filter,
            limit,
            query_embedding.map(|v| (v.values.as_slice(), Some(v.model_sig.as_str()))),
        )
    }

    fn build_memory_graph_impl(
        &self,
        filter: &SearchFilter,
        limit: usize,
        query_embedding: Option<(&[f32], Option<&str>)>,
    ) -> Result<MemoryGraphResponse> {
        let limit = limit.clamp(1, 250);
        let query = filter.query.as_deref().unwrap_or("").trim();
        let conn = self.conn.lock().unwrap();
        let active_sig = query_embedding
            .and_then(|(_, sig)| sig)
            .map(str::to_string)
            .or_else(|| read_active_embedding_signature_locked(&conn));
        let (records, total) = if query.is_empty() {
            let include_inactive = filter.include_inactive.unwrap_or(false);
            let records = load_graph_records_locked(&conn, filter, include_inactive, limit)?;
            let total = if records.len() == limit {
                count_filtered_memories_locked(&conn, filter, include_inactive)?
            } else {
                records.len()
            };
            (records, total)
        } else {
            let mut records = Self::ranked_memory_matches(&conn, filter, query, query_embedding)?;
            let total = records.len();
            records.truncate(limit);
            (records, total)
        };
        let edges = compute_edges_for_nodes_locked(&conn, &records, active_sig.as_deref());

        let mut degrees: HashMap<&str, usize> = HashMap::new();
        for edge in &edges {
            *degrees.entry(edge.source.as_str()).or_insert(0) += 1;
            *degrees.entry(edge.target.as_str()).or_insert(0) += 1;
        }

        let nodes = records
            .into_iter()
            .map(|r| {
                let h = r.hit;
                let degree = degrees.get(h.id.as_str()).copied().unwrap_or(0);
                GraphNode {
                    id: h.id,
                    title: h.title,
                    summary: h.summary,
                    scope: h.scope,
                    project_id: h.project_id,
                    project_name: h.project_name,
                    source_client: h.source_client,
                    memory_type: h.memory_type,
                    status: h.status,
                    files: h.files,
                    tags: h.tags,
                    session_id: h.session_id,
                    superseded_by: h.superseded_by,
                    recall_count: h.recall_count,
                    updated_at: h.updated_at,
                    degree,
                }
            })
            .collect();

        Ok(MemoryGraphResponse {
            nodes,
            edges,
            total,
        })
    }
}

fn load_graph_records_locked(
    conn: &Connection,
    filter: &SearchFilter,
    include_inactive: bool,
    limit: usize,
) -> Result<Vec<GraphNodeRecord>> {
    let order = recent_memory_order(filter);
    let sql = format!("{GRAPH_NODE_SELECT} WHERE {MEMORY_FILTER_PREDICATE} {order} LIMIT ?1");
    let mut stmt = conn.prepare(&sql)?;
    let records = stmt
        .query_map(
            memory_filter_params(limit as i64, filter, include_inactive),
            |row| row_to_graph_record(row, 1.0),
        )?
        .collect::<rusqlite::Result<_>>()?;
    Ok(records)
}

fn compute_edges_for_nodes_locked(
    conn: &Connection,
    records: &[GraphNodeRecord],
    active_model_sig: Option<&str>,
) -> Vec<GraphEdge> {
    if records.len() < 2 {
        return Vec::new();
    }
    let idx_by_id: HashMap<&str, usize> = records
        .iter()
        .enumerate()
        .map(|(i, r)| (r.hit.id.as_str(), i))
        .collect();
    let mut edges = Vec::new();
    let mut seen_undirected: HashSet<(usize, usize, &'static str)> = HashSet::new();

    // 1. Directed supersession edges (older memory -> superseding memory)
    for r in records {
        if let Some(target_id) = r.hit.superseded_by.as_deref()
            && idx_by_id.contains_key(target_id)
            && target_id != r.hit.id
        {
            edges.push(GraphEdge {
                source: r.hit.id.clone(),
                target: target_id.to_string(),
                kind: "supersedes".into(),
                weight: 1.0,
                label: "superseded by".into(),
            });
        }
    }

    // 2. Shared files (hub-damped)
    let mut by_file: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, r) in records.iter().enumerate() {
        let mut unique_files = HashSet::new();
        for f in &r.hit.files {
            let norm = f
                .trim()
                .to_ascii_lowercase()
                .trim_start_matches("./")
                .to_string();
            if !norm.is_empty() && unique_files.insert(norm.clone()) {
                by_file.entry(norm).or_default().push(i);
            }
        }
    }
    let mut shared_files_by_pair: HashMap<(usize, usize), Vec<String>> = HashMap::new();
    for (path, mut idxs) in by_file {
        if idxs.len() < 2 {
            continue;
        }
        if (records.len() >= 8 && idxs.len() * 10 > records.len() * 3) || idxs.len() > 12 {
            continue;
        }
        idxs.truncate(6);
        let base = path.rsplit(['/', '\\']).next().unwrap_or(&path).to_string();
        for a in 0..idxs.len() {
            for b in (a + 1)..idxs.len() {
                let (u, v) = if idxs[a] < idxs[b] {
                    (idxs[a], idxs[b])
                } else {
                    (idxs[b], idxs[a])
                };
                shared_files_by_pair
                    .entry((u, v))
                    .or_default()
                    .push(base.clone());
            }
        }
    }
    for ((u, v), files) in shared_files_by_pair {
        if seen_undirected.insert((u, v, "same_file")) {
            let count = files.len();
            let label = if count == 1 {
                files[0].clone()
            } else {
                format!("{count} shared files")
            };
            edges.push(GraphEdge {
                source: records[u].hit.id.clone(),
                target: records[v].hit.id.clone(),
                kind: "same_file".into(),
                weight: 0.85 + 0.04 * (count.min(3) as f64),
                label,
            });
        }
    }

    // 3. Same session chronological chain
    let mut by_session: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, r) in records.iter().enumerate() {
        if let Some(sid) = r.hit.session_id.as_deref().filter(|s| !s.is_empty()) {
            by_session.entry(sid).or_default().push(i);
        }
    }
    for (_, mut idxs) in by_session {
        if idxs.len() < 2 {
            continue;
        }
        idxs.sort_by(|&a, &b| {
            records[a]
                .created_at
                .cmp(&records[b].created_at)
                .then_with(|| records[a].hit.id.cmp(&records[b].hit.id))
        });
        for pair in idxs.windows(2) {
            let (u, v) = if pair[0] < pair[1] {
                (pair[0], pair[1])
            } else {
                (pair[1], pair[0])
            };
            if seen_undirected.insert((u, v, "same_session")) {
                edges.push(GraphEdge {
                    source: records[u].hit.id.clone(),
                    target: records[v].hit.id.clone(),
                    kind: "same_session".into(),
                    weight: 0.75,
                    label: "same session".into(),
                });
            }
        }
    }

    // 4. Shared tags (hub-damped)
    {
        let mut by_tag: HashMap<String, Vec<usize>> = HashMap::new();
        for (i, r) in records.iter().enumerate() {
            let mut unique_tags = HashSet::new();
            for t in &r.hit.tags {
                let norm = t.trim().to_ascii_lowercase();
                if !norm.is_empty() && unique_tags.insert(norm.clone()) {
                    by_tag.entry(norm).or_default().push(i);
                }
            }
        }
        let mut shared_tags_by_pair: HashMap<(usize, usize), Vec<String>> = HashMap::new();
        for (tag, mut idxs) in by_tag {
            if idxs.len() < 2 {
                continue;
            }
            if (records.len() >= 8 && idxs.len() * 100 > records.len() * 35) || idxs.len() > 15 {
                continue;
            }
            idxs.truncate(8);
            for a in 0..idxs.len() {
                for b in (a + 1)..idxs.len() {
                    let (u, v) = if idxs[a] < idxs[b] {
                        (idxs[a], idxs[b])
                    } else {
                        (idxs[b], idxs[a])
                    };
                    shared_tags_by_pair
                        .entry((u, v))
                        .or_default()
                        .push(tag.clone());
                }
            }
        }
        let min_shared = if records.len() > 30 { 2 } else { 1 };
        for ((u, v), tags) in shared_tags_by_pair {
            if tags.len() < min_shared {
                continue;
            }
            if seen_undirected.insert((u, v, "shared_tag")) {
                let label = tags.iter().take(2).cloned().collect::<Vec<_>>().join(", ");
                edges.push(GraphEdge {
                    source: records[u].hit.id.clone(),
                    target: records[v].hit.id.clone(),
                    kind: "shared_tag".into(),
                    weight: 0.5 + 0.05 * (tags.len().min(4) as f64),
                    label,
                });
            }
        }
    }

    // 5. Top-3 cosine semantic neighbors from memories_vec (batch loaded + upper-triangle pass)
    let vecs = load_node_vectors_locked(conn, records, active_model_sig);
    let mut cands_per_node: Vec<Vec<(usize, f64)>> = vec![Vec::new(); records.len()];
    for i in 0..records.len() {
        let Some(ref va) = vecs[i] else {
            continue;
        };
        for j in (i + 1)..records.len() {
            let Some(ref vb) = vecs[j] else {
                continue;
            };
            let same_context = records[i].hit.project_id == records[j].hit.project_id
                || records[i].hit.scope == "global"
                || records[j].hit.scope == "global";
            let min_sim = if same_context { 0.72 } else { 0.80 };
            let sim = cosine_similarity(va, vb);
            if sim >= min_sim {
                cands_per_node[i].push((j, sim));
                cands_per_node[j].push((i, sim));
            }
        }
    }
    let mut semantic_best: HashMap<(usize, usize), f64> = HashMap::new();
    for (i, cands) in cands_per_node.iter_mut().enumerate() {
        cands.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        for &(j, sim) in cands.iter().take(3) {
            let pair = if i < j { (i, j) } else { (j, i) };
            let entry = semantic_best.entry(pair).or_insert(0.0);
            if sim > *entry {
                *entry = sim;
            }
        }
    }
    for ((u, v), sim) in semantic_best {
        if seen_undirected.insert((u, v, "semantic_similar")) {
            let pct = (sim * 100.0).round() as i32;
            edges.push(GraphEdge {
                source: records[u].hit.id.clone(),
                target: records[v].hit.id.clone(),
                kind: "semantic_similar".into(),
                weight: sim,
                label: format!("{pct}% semantic"),
            });
        }
    }

    edges
}

/// Computes edges touching a single focal node in O(N) instead of O(N^2) all-pairs.
fn compute_edges_for_focal_locked(
    conn: &Connection,
    records: &[GraphNodeRecord],
    anchor_idx: usize,
    active_model_sig: Option<&str>,
) -> Vec<GraphEdge> {
    let Some(anchor) = records.get(anchor_idx) else {
        return Vec::new();
    };
    if records.len() < 2 {
        return Vec::new();
    }
    let anchor_id = anchor.hit.id.as_str();
    let idx_by_id: HashMap<&str, usize> = records
        .iter()
        .enumerate()
        .map(|(i, r)| (r.hit.id.as_str(), i))
        .collect();
    let mut edges = Vec::new();

    // 1. Supersession links touching anchor
    if let Some(target_id) = anchor.hit.superseded_by.as_deref()
        && idx_by_id.contains_key(target_id)
        && target_id != anchor_id
    {
        edges.push(GraphEdge {
            source: anchor_id.to_string(),
            target: target_id.to_string(),
            kind: "supersedes".into(),
            weight: 1.0,
            label: "superseded by".into(),
        });
    }
    for r in records {
        if r.hit.superseded_by.as_deref() == Some(anchor_id) && r.hit.id != anchor_id {
            edges.push(GraphEdge {
                source: r.hit.id.clone(),
                target: anchor_id.to_string(),
                kind: "supersedes".into(),
                weight: 1.0,
                label: "superseded by".into(),
            });
        }
    }

    // 2 & 4. Shared files and shared tags vs anchor
    let anchor_files: HashSet<String> = anchor
        .hit
        .files
        .iter()
        .map(|f| {
            f.trim()
                .to_ascii_lowercase()
                .trim_start_matches("./")
                .to_string()
        })
        .filter(|f| !f.is_empty())
        .collect();
    let anchor_tags: HashSet<String> = anchor
        .hit
        .tags
        .iter()
        .map(|t| t.trim().to_ascii_lowercase())
        .filter(|t| !t.is_empty())
        .collect();

    for (i, other) in records.iter().enumerate() {
        if i == anchor_idx {
            continue;
        }
        if !anchor_files.is_empty() {
            let shared_f: Vec<String> = other
                .hit
                .files
                .iter()
                .map(|f| {
                    f.trim()
                        .to_ascii_lowercase()
                        .trim_start_matches("./")
                        .to_string()
                })
                .filter(|f| anchor_files.contains(f))
                .collect::<HashSet<_>>()
                .into_iter()
                .map(|p| p.rsplit(['/', '\\']).next().unwrap_or(&p).to_string())
                .collect();
            if !shared_f.is_empty() {
                let count = shared_f.len();
                let label = if count == 1 {
                    shared_f[0].clone()
                } else {
                    format!("{count} shared files")
                };
                edges.push(GraphEdge {
                    source: anchor_id.to_string(),
                    target: other.hit.id.clone(),
                    kind: "same_file".into(),
                    weight: 0.85 + 0.04 * (count.min(3) as f64),
                    label,
                });
            }
        }
        if !anchor_tags.is_empty() {
            let shared_t: Vec<String> = other
                .hit
                .tags
                .iter()
                .map(|t| t.trim().to_ascii_lowercase())
                .filter(|t| anchor_tags.contains(t))
                .collect::<HashSet<_>>()
                .into_iter()
                .collect();
            if !shared_t.is_empty() {
                let label = shared_t
                    .iter()
                    .take(2)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ");
                edges.push(GraphEdge {
                    source: anchor_id.to_string(),
                    target: other.hit.id.clone(),
                    kind: "shared_tag".into(),
                    weight: 0.5 + 0.05 * (shared_t.len().min(4) as f64),
                    label,
                });
            }
        }
    }

    // 3. Same session adjacent neighbors
    if let Some(sid) = anchor.hit.session_id.as_deref().filter(|s| !s.is_empty()) {
        let mut session_idxs: Vec<usize> = records
            .iter()
            .enumerate()
            .filter(|(_, r)| r.hit.session_id.as_deref() == Some(sid))
            .map(|(i, _)| i)
            .collect();
        session_idxs.sort_by(|&a, &b| {
            records[a]
                .created_at
                .cmp(&records[b].created_at)
                .then_with(|| records[a].hit.id.cmp(&records[b].hit.id))
        });
        if let Some(pos) = session_idxs.iter().position(|&idx| idx == anchor_idx) {
            if pos > 0 {
                let prev = session_idxs[pos - 1];
                edges.push(GraphEdge {
                    source: anchor_id.to_string(),
                    target: records[prev].hit.id.clone(),
                    kind: "same_session".into(),
                    weight: 0.75,
                    label: "same session".into(),
                });
            }
            if pos + 1 < session_idxs.len() {
                let next = session_idxs[pos + 1];
                edges.push(GraphEdge {
                    source: anchor_id.to_string(),
                    target: records[next].hit.id.clone(),
                    kind: "same_session".into(),
                    weight: 0.75,
                    label: "same session".into(),
                });
            }
        }
    }

    // 5. Semantic cosine similarity vs anchor (up to 6 nearest matches)
    let vecs = load_node_vectors_locked(conn, records, active_model_sig);
    if let Some(ref va) = vecs[anchor_idx] {
        let mut cands = Vec::new();
        for (j, vb_opt) in vecs.iter().enumerate() {
            if j == anchor_idx {
                continue;
            }
            let Some(vb) = vb_opt else {
                continue;
            };
            let same_context = anchor.hit.project_id == records[j].hit.project_id
                || anchor.hit.scope == "global"
                || records[j].hit.scope == "global";
            let min_sim = if same_context { 0.72 } else { 0.80 };
            let sim = cosine_similarity(va, vb);
            if sim >= min_sim {
                cands.push((j, sim));
            }
        }
        cands.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        for (j, sim) in cands.into_iter().take(6) {
            let pct = (sim * 100.0).round() as i32;
            edges.push(GraphEdge {
                source: anchor_id.to_string(),
                target: records[j].hit.id.clone(),
                kind: "semantic_similar".into(),
                weight: sim,
                label: format!("{pct}% semantic"),
            });
        }
    }

    edges
}

fn load_node_vectors_locked(
    conn: &Connection,
    records: &[GraphNodeRecord],
    model_sig: Option<&str>,
) -> Vec<Option<Vec<f32>>> {
    let mut vecs: Vec<Option<Vec<f32>>> = vec![None; records.len()];
    let Some(sig) = model_sig else {
        return vecs;
    };
    if records.is_empty() {
        return vecs;
    }
    let idx_by_rowid: HashMap<i64, usize> = records
        .iter()
        .enumerate()
        .map(|(i, r)| (r.rowid, i))
        .collect();
    for chunk in records.chunks(100) {
        let placeholders = std::iter::repeat_n("?", chunk.len())
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "SELECT v.memory_rowid, v.embedding
             FROM memories_vec v
             JOIN memory_embeddings_meta em ON em.memory_rowid = v.memory_rowid
             WHERE em.model_sig = ?1 AND v.memory_rowid IN ({placeholders})"
        );
        let params_iter = std::iter::once(rusqlite::types::Value::from(sig.to_string()))
            .chain(chunk.iter().map(|r| rusqlite::types::Value::from(r.rowid)));
        if let Ok(mut stmt) = conn.prepare(&sql)
            && let Ok(rows) = stmt.query_map(rusqlite::params_from_iter(params_iter), |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?))
            })
        {
            for (rowid, bytes) in rows.filter_map(Result::ok) {
                if bytes.len() == EMBEDDING_DIM * 4
                    && let Some(&idx) = idx_by_rowid.get(&rowid)
                {
                    let floats: Vec<f32> = bytes
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .map(|c| f32::from_le_bytes(*c))
                        .collect();
                    vecs[idx] = Some(floats);
                }
            }
        }
    }
    vecs
}

pub(super) fn cosine_similarity(a: &[f32], b: &[f32]) -> f64 {
    let mut dot = 0.0f64;
    let mut na = 0.0f64;
    let mut nb = 0.0f64;
    for (x, y) in a.iter().zip(b.iter()) {
        let xf = *x as f64;
        let yf = *y as f64;
        dot += xf * yf;
        na += xf * xf;
        nb += yf * yf;
    }
    if na <= 0.0 || nb <= 0.0 {
        0.0
    } else {
        dot / (na.sqrt() * nb.sqrt())
    }
}
