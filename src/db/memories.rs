use super::MemoryDb;
use super::{fallback_embedding_signature_locked, read_active_embedding_signature_locked};
use crate::clock::{generated_at_line, memory_when};
use crate::config::EMBEDDING_DIM;
use crate::embed::EmbeddingVector;
use crate::models::*;
use crate::scrub::{redact_secrets, scrub_and_truncate};
use anyhow::Result;
use chrono::{Local, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

use super::sessions::{display_client_name, display_host_name};

impl MemoryDb {
    // --- Memories CRUD + Embeddings ---

    pub fn create_memory(
        &self,
        input: NewMemoryInput,
        embedding: Option<&[f32]>,
    ) -> Result<Memory> {
        self.create_memory_impl(input, embedding.map(|v| (v, None)))
    }

    pub fn create_memory_with_vector(
        &self,
        input: NewMemoryInput,
        embedding: Option<&EmbeddingVector>,
    ) -> Result<Memory> {
        self.create_memory_impl(
            input,
            embedding.map(|v| (v.values.as_slice(), Some(v.model_sig.as_str()))),
        )
    }

    fn create_memory_impl(
        &self,
        input: NewMemoryInput,
        embedding: Option<(&[f32], Option<&str>)>,
    ) -> Result<Memory> {
        let conn = self.conn.lock().unwrap();
        let id = format!("mem_{}", Uuid::now_v7().simple());
        let now = Utc::now().to_rfc3339();
        let project_id = input.project_id.clone().filter(|p| !p.trim().is_empty());
        let mut scope = normalize_scope(input.scope.as_deref(), project_id.as_deref()).to_string();
        let project_id = if scope == "global" || project_id.is_none() {
            scope = "global".into();
            None
        } else {
            project_id
        };
        let source_client = normalize_client(input.source_client.as_deref());
        let memory_type = normalize_memory_type(&input.memory_type).to_string();
        let status = normalize_status(input.status.as_deref()).to_string();
        let title = scrub_and_truncate(&input.title, 200);
        let summary = scrub_and_truncate(&input.summary, 500);
        let content = scrub_and_truncate(&input.content, 16_000);
        let files: Vec<String> = input
            .files
            .unwrap_or_default()
            .into_iter()
            .map(|f| redact_secrets(&f))
            .take(50)
            .collect();
        let tags: Vec<String> = input
            .tags
            .unwrap_or_default()
            .into_iter()
            .map(|t| redact_secrets(&t).to_ascii_lowercase())
            .take(30)
            .collect();
        let files_json = serde_json::to_string(&files)?;
        let tags_json = serde_json::to_string(&tags)?;

        let tx = conn.unchecked_transaction()?;
        tx.execute(
            "INSERT INTO memories(id, scope, project_id, session_id, source_client, memory_type, title, summary, content, files_json, tags_json, status, superseded_by, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, NULL, ?13, ?13)",
            params![
                id,
                scope,
                project_id,
                input.session_id,
                source_client,
                memory_type,
                title,
                summary,
                content,
                files_json,
                tags_json,
                status,
                now
            ],
        )?;
        let rowid = tx.last_insert_rowid();

        if let Some((vec, sig_opt)) = embedding
            && vec.len() == EMBEDDING_DIM
        {
            let sig = sig_opt
                .map(str::to_string)
                .unwrap_or_else(|| fallback_embedding_signature_locked(&tx));
            let bytes = vec_to_le_bytes(vec);
            tx.execute(
                "INSERT OR REPLACE INTO memories_vec(memory_rowid, embedding) VALUES (?1, ?2)",
                params![rowid, bytes],
            )?;
            tx.execute(
                "INSERT OR REPLACE INTO memory_embeddings_meta(memory_rowid, model_sig, embedded_at)
                 VALUES (?1, ?2, ?3)",
                params![rowid, sig, now],
            )?;
        }

        if let Some(old_id) = input.supersedes_id.as_deref()
            && !old_id.trim().is_empty()
        {
            // Only an active memory in the same scope and project can be replaced.
            tx.execute(
                "UPDATE memories SET status = 'superseded', superseded_by = ?2, updated_at = ?3
                 WHERE id = ?1 AND status = 'active' AND scope = ?4 AND project_id IS ?5",
                params![old_id, id, now, scope, project_id],
            )?;
        }

        tx.commit()?;

        let project_name = project_id.as_deref().and_then(|pid| {
            conn.query_row(
                "SELECT name FROM projects WHERE id = ?1",
                params![pid],
                |r| r.get::<_, String>(0),
            )
            .ok()
        });

        Ok(Memory {
            id,
            scope,
            project_id,
            project_name,
            session_id: input.session_id,
            source_client,
            memory_type,
            title,
            summary,
            content,
            files,
            tags,
            status,
            superseded_by: None,
            recall_count: 0,
            last_recalled_at: None,
            last_recalled_clients: Vec::new(),
            created_at: now.clone(),
            updated_at: now,
        })
    }

    pub fn set_memory_embedding(&self, memory_id: &str, embedding: &[f32]) -> Result<()> {
        self.set_memory_embedding_impl(memory_id, embedding, None)
    }

    pub fn set_memory_embedding_for_model(
        &self,
        memory_id: &str,
        embedding: &EmbeddingVector,
    ) -> Result<()> {
        self.set_memory_embedding_impl(memory_id, &embedding.values, Some(&embedding.model_sig))
    }

    fn set_memory_embedding_impl(
        &self,
        memory_id: &str,
        embedding: &[f32],
        model_sig: Option<&str>,
    ) -> Result<()> {
        if embedding.len() != EMBEDDING_DIM {
            return Ok(());
        }
        let conn = self.conn.lock().unwrap();
        if let Some(rowid) = conn
            .query_row(
                "SELECT rowid FROM memories WHERE id = ?1 AND status != 'deleted'",
                params![memory_id],
                |r| r.get::<_, i64>(0),
            )
            .optional()?
        {
            let sig = model_sig
                .map(str::to_string)
                .unwrap_or_else(|| fallback_embedding_signature_locked(&conn));
            let bytes = vec_to_le_bytes(embedding);
            let now = Utc::now().to_rfc3339();
            let tx = conn.unchecked_transaction()?;
            tx.execute(
                "DELETE FROM memories_vec WHERE memory_rowid = ?1",
                params![rowid],
            )?;
            tx.execute(
                "INSERT INTO memories_vec(memory_rowid, embedding) VALUES (?1, ?2)",
                params![rowid, bytes],
            )?;
            tx.execute(
                "INSERT OR REPLACE INTO memory_embeddings_meta(memory_rowid, model_sig, embedded_at)
                 VALUES (?1, ?2, ?3)",
                params![rowid, sig, now],
            )?;
            tx.commit()?;
        }
        Ok(())
    }

    pub fn get_memories_by_ids(&self, ids: &[String]) -> Result<Vec<Memory>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let conn = self.conn.lock().unwrap();
        let mut out = Vec::with_capacity(ids.len());
        let sql = format!("{MEMORY_SELECT} WHERE m.id = ?1 AND m.status != 'deleted'");
        let mut stmt = conn.prepare(&sql)?;
        for id in ids {
            if let Some(mem) = stmt.query_row(params![id], row_to_memory).optional()? {
                out.push(mem);
            }
        }
        Ok(out)
    }

    pub fn record_memory_recalls(&self, ids: &[String], client: &str) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let mut seen = HashSet::new();
        let unique_ids: Vec<&str> = ids
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty() && seen.insert(*s))
            .collect();
        if unique_ids.is_empty() {
            return Ok(());
        }
        let norm_client = normalize_client(Some(client));
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().unwrap();
        let tx = conn.unchecked_transaction()?;
        for id in unique_ids {
            let existing: Option<(i64, String)> = tx
                .query_row(
                    "SELECT recall_count, clients_json FROM memory_recall_stats WHERE memory_id = ?1",
                    params![id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            if let Some((count, clients_json)) = existing {
                let mut clients: Vec<String> =
                    serde_json::from_str(&clients_json).unwrap_or_default();
                clients.retain(|c| c != &norm_client);
                clients.insert(0, norm_client.clone());
                clients.truncate(8);
                let updated_clients = serde_json::to_string(&clients)?;
                tx.execute(
                    "UPDATE memory_recall_stats
                     SET recall_count = ?2, last_recalled_at = ?3, clients_json = ?4
                     WHERE memory_id = ?1",
                    params![id, count + 1, now, updated_clients],
                )?;
            } else {
                let clients_json = serde_json::to_string(&vec![norm_client.clone()])?;
                tx.execute(
                    "INSERT INTO memory_recall_stats(memory_id, recall_count, last_recalled_at, clients_json)
                     VALUES (?1, 1, ?2, ?3)",
                    params![id, now, clients_json],
                )?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn update_memory(&self, id: &str, patch: UpdateMemoryInput) -> Result<Option<Memory>> {
        let conn = self.conn.lock().unwrap();
        let tx = conn.unchecked_transaction()?;
        let mem_sql = format!("{MEMORY_SELECT} WHERE m.id = ?1 AND m.status != 'deleted'");
        let existing = tx
            .query_row(&mem_sql, params![id], row_to_memory)
            .optional()?;
        let Some(mut mem) = existing else {
            return Ok(None);
        };
        let text_changed =
            patch.title.is_some() || patch.summary.is_some() || patch.content.is_some();
        if let Some(st) = patch.status {
            mem.status = normalize_status(Some(&st)).to_string();
        }
        if let Some(t) = patch.title {
            mem.title = scrub_and_truncate(&t, 200);
        }
        if let Some(s) = patch.summary {
            mem.summary = scrub_and_truncate(&s, 500);
        }
        if let Some(c) = patch.content {
            mem.content = scrub_and_truncate(&c, 16_000);
        }
        if let Some(f) = patch.files {
            mem.files = f.into_iter().map(|x| redact_secrets(&x)).take(50).collect();
        }
        if let Some(t) = patch.tags {
            mem.tags = t
                .into_iter()
                .map(|x| redact_secrets(&x).to_ascii_lowercase())
                .take(30)
                .collect();
        }
        if let Some(sup) = patch.superseded_by {
            mem.superseded_by = if sup.trim().is_empty() {
                None
            } else {
                mem.status = "superseded".into();
                Some(sup)
            };
        }
        mem.updated_at = Utc::now().to_rfc3339();
        let deleted_at = if mem.status == "deleted" {
            mem.title.clear();
            mem.summary.clear();
            mem.content.clear();
            mem.files.clear();
            mem.tags.clear();
            mem.superseded_by = None;
            Some(mem.updated_at.clone())
        } else {
            None
        };

        let files_json = serde_json::to_string(&mem.files)?;
        let tags_json = serde_json::to_string(&mem.tags)?;
        tx.execute(
            "UPDATE memories
             SET title = ?2, summary = ?3, content = ?4, files_json = ?5, tags_json = ?6,
                 status = ?7, superseded_by = ?8, updated_at = ?9, deleted_at = ?10
             WHERE id = ?1",
            params![
                mem.id,
                mem.title,
                mem.summary,
                mem.content,
                files_json,
                tags_json,
                mem.status,
                mem.superseded_by,
                mem.updated_at,
                deleted_at
            ],
        )?;
        if text_changed || mem.status == "deleted" {
            // Drop stale vector immediately so FTS5 matches edited text until re-embedded.
            tx.execute(
                "DELETE FROM memories_vec WHERE memory_rowid = (SELECT rowid FROM memories WHERE id = ?1)",
                params![mem.id],
            )?;
            tx.execute(
                "DELETE FROM memory_embeddings_meta WHERE memory_rowid = (SELECT rowid FROM memories WHERE id = ?1)",
                params![mem.id],
            )?;
        }
        if mem.status == "deleted" {
            tx.execute(
                "DELETE FROM memory_recall_stats WHERE memory_id = ?1",
                params![mem.id],
            )?;
        }
        tx.commit()?;
        Ok(Some(mem))
    }

    pub fn delete_memory(&self, id: &str) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        let tx = conn.unchecked_transaction()?;
        if let Some((rowid, status)) = tx
            .query_row(
                "SELECT rowid, status FROM memories WHERE id = ?1",
                params![id],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?
            && status != "deleted"
        {
            let now = Utc::now().to_rfc3339();
            tx.execute(
                "DELETE FROM memories_vec WHERE memory_rowid = ?1",
                params![rowid],
            )?;
            tx.execute(
                "DELETE FROM memory_embeddings_meta WHERE memory_rowid = ?1",
                params![rowid],
            )?;
            tx.execute(
                "DELETE FROM memory_recall_stats WHERE memory_id = ?1",
                params![id],
            )?;
            tx.execute(
                "UPDATE memories
                 SET title = '', summary = '', content = '', files_json = '[]', tags_json = '[]',
                     status = 'deleted', superseded_by = NULL, updated_at = ?2, deleted_at = ?2
                 WHERE id = ?1",
                params![id, now],
            )?;
            tx.commit()?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Hybrid FTS5 (BM25) + sqlite-vec (cosine) search fused with Reciprocal Rank Fusion (RRF).
    pub fn search_memories(
        &self,
        filter: &SearchFilter,
        query_embedding: Option<&[f32]>,
    ) -> Result<Vec<MemoryHit>> {
        self.search_memories_paged(filter, query_embedding)
            .map(|(hits, _)| hits)
    }

    pub fn search_memories_with_vector(
        &self,
        filter: &SearchFilter,
        query_embedding: Option<&EmbeddingVector>,
    ) -> Result<Vec<MemoryHit>> {
        self.search_memories_paged_with_vector(filter, query_embedding)
            .map(|(hits, _)| hits)
    }

    pub fn search_memories_paged(
        &self,
        filter: &SearchFilter,
        query_embedding: Option<&[f32]>,
    ) -> Result<(Vec<MemoryHit>, usize)> {
        self.search_memories_paged_impl(filter, query_embedding.map(|v| (v, None)))
    }

    pub fn search_memories_paged_with_vector(
        &self,
        filter: &SearchFilter,
        query_embedding: Option<&EmbeddingVector>,
    ) -> Result<(Vec<MemoryHit>, usize)> {
        self.search_memories_paged_impl(
            filter,
            query_embedding.map(|v| (v.values.as_slice(), Some(v.model_sig.as_str()))),
        )
    }

    fn search_memories_paged_impl(
        &self,
        filter: &SearchFilter,
        query_embedding: Option<(&[f32], Option<&str>)>,
    ) -> Result<(Vec<MemoryHit>, usize)> {
        let limit = filter.limit.unwrap_or(20).clamp(1, 250);
        let offset = filter.offset.unwrap_or(0);
        let include_inactive = filter.include_inactive.unwrap_or(false);
        let query = filter.query.as_deref().unwrap_or("").trim();

        let conn = self.conn.lock().unwrap();
        if query.is_empty() {
            return list_recent_memories_locked(&conn, filter, include_inactive, limit, offset);
        }

        let matches = Self::ranked_memory_matches(&conn, filter, query, query_embedding)?;
        let total = matches.len();
        let page = matches
            .into_iter()
            .skip(offset)
            .take(limit)
            .map(|record| record.hit)
            .collect();
        Ok((page, total))
    }

    fn ranked_memory_matches(
        conn: &Connection,
        filter: &SearchFilter,
        query: &str,
        query_embedding: Option<(&[f32], Option<&str>)>,
    ) -> Result<Vec<GraphNodeRecord>> {
        const RRF_K: f64 = 20.0;
        let include_inactive = filter.include_inactive.unwrap_or(false);
        let mut rrf_scores: HashMap<i64, f64> = HashMap::new();

        // 1. FTS5 BM25 pass
        if let Some(fts_query) = sanitize_fts_query(query) {
            let mut stmt = conn.prepare(&format!(
                "SELECT m.rowid FROM memories_fts
                     JOIN memories m ON m.rowid = memories_fts.rowid
                     WHERE memories_fts MATCH ?1 AND {MEMORY_FILTER_PREDICATE}
                     ORDER BY bm25(memories_fts) LIMIT 60"
            ))?;
            let rows = stmt
                .query_map(
                    memory_filter_params(fts_query, filter, include_inactive),
                    |r| r.get::<_, i64>(0),
                )?
                .filter_map(Result::ok);
            for (rank, rowid) in rows.enumerate() {
                *rrf_scores.entry(rowid).or_insert(0.0) += 1.0 / (RRF_K + (rank as f64) + 1.0);
            }
        }

        // 2. sqlite-vec KNN pass (isolated to the same embedding model signature)
        if let Some((vec, sig_opt)) = query_embedding
            && vec.len() == EMBEDDING_DIM
        {
            let sig = sig_opt
                .map(str::to_string)
                .unwrap_or_else(|| fallback_embedding_signature_locked(conn));
            let bytes = vec_to_le_bytes(vec);
            let mut stmt = conn.prepare(&format!(
                "SELECT memory_rowid, distance FROM memories_vec
                     WHERE embedding MATCH ?1 AND k = 60
                       AND memory_rowid IN (
                           SELECT m.rowid FROM memories m
                           JOIN memory_embeddings_meta em ON em.memory_rowid = m.rowid
                           WHERE em.model_sig = ?10 AND {MEMORY_FILTER_PREDICATE}
                       )
                     ORDER BY distance ASC"
            ))?;
            if let Ok(rows) = stmt.query_map(
                memory_filter_params_with_sig(bytes, filter, include_inactive, &sig),
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, f64>(1)?)),
            ) {
                let knn_rows: Vec<(i64, f64)> = rows.filter_map(Result::ok).collect();
                if let Some(&(_, best_dist)) = knn_rows.first()
                    && best_dist < 0.85
                {
                    let max_dist = (best_dist + 0.22).min(0.85);
                    for (rank, (rowid, distance)) in knn_rows.into_iter().enumerate() {
                        if distance < 0.85 && distance <= max_dist {
                            *rrf_scores.entry(rowid).or_insert(0.0) +=
                                1.05 / (RRF_K + (rank as f64) + 1.0);
                        }
                    }
                }
            }
        }

        // 3. Substring LIKE fallback if FTS5 & vector found nothing (e.g. exact path/symbol substring)
        if rrf_scores.is_empty() {
            let escaped = query
                .replace('\\', "\\\\")
                .replace('%', "\\%")
                .replace('_', "\\_");
            let like = format!("%{escaped}%");
            let mut stmt = conn.prepare(&format!(
                "SELECT m.rowid FROM memories m
                     WHERE (m.title LIKE ?1 ESCAPE '\\' OR m.summary LIKE ?1 ESCAPE '\\'
                            OR m.content LIKE ?1 ESCAPE '\\' OR m.files_json LIKE ?1 ESCAPE '\\')
                       AND {MEMORY_FILTER_PREDICATE}
                     ORDER BY m.updated_at DESC LIMIT 40"
            ))?;
            let rows = stmt
                .query_map(memory_filter_params(like, filter, include_inactive), |r| {
                    r.get::<_, i64>(0)
                })?
                .filter_map(Result::ok);
            for (rank, rowid) in rows.enumerate() {
                *rrf_scores.entry(rowid).or_insert(0.0) += 0.5 / (RRF_K + (rank as f64) + 1.0);
            }
        }

        let mut matches = Vec::new();
        let sql = format!("{GRAPH_NODE_SELECT} WHERE m.rowid = ?1");
        let mut stmt = conn.prepare(&sql)?;

        for (rowid, base_score) in rrf_scores {
            let Some(mut record) = stmt
                .query_row(params![rowid], |r| row_to_graph_record(r, base_score))
                .optional()?
            else {
                continue;
            };
            let hit = &mut record.hit;

            if hit.status == "pinned" {
                hit.score += 0.015;
            }
            if let Ok(ts) = chrono::DateTime::parse_from_rfc3339(&hit.updated_at) {
                let age_days =
                    (Utc::now() - ts.with_timezone(&Utc)).num_hours().max(0) as f64 / 24.0;
                hit.score += 0.005 * (-age_days / 30.0).exp();
            }
            matches.push(record);
        }

        let sort_by_recall = filter.sort.as_deref() == Some("most_recalled");
        matches.sort_by(|a, b| {
            let (a, b) = (&a.hit, &b.hit);
            let recall_order = if sort_by_recall {
                b.recall_count.cmp(&a.recall_count)
            } else {
                std::cmp::Ordering::Equal
            };
            recall_order
                .then_with(|| b.score.total_cmp(&a.score))
                .then_with(|| b.updated_at.cmp(&a.updated_at))
                .then_with(|| a.id.cmp(&b.id))
        });
        Ok(matches)
    }

    pub fn memory_timeline(
        &self,
        anchor_id: &str,
        before: usize,
        after: usize,
    ) -> Result<Vec<MemoryHit>> {
        let before = before.clamp(0, 20);
        let after = after.clamp(0, 20);
        let conn = self.conn.lock().unwrap();
        memory_timeline_locked(&conn, anchor_id, before, after)
    }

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

    /// Builds an ultra-lean (~300-500 token) SessionStart briefing shared across all clients.
    pub fn build_session_briefing(
        &self,
        project_id: Option<&str>,
        token_budget: usize,
    ) -> Result<(String, usize)> {
        let (detail, _) = self.build_session_briefing_detailed(project_id, token_budget)?;
        Ok((detail.briefing, detail.memory_count))
    }

    pub fn build_session_briefing_detailed(
        &self,
        project_id: Option<&str>,
        token_budget: usize,
    ) -> Result<(ContextPreviewDetailed, Vec<String>)> {
        let conn = self.conn.lock().unwrap();
        let (detail, ids, _) = build_briefing_locked(&conn, project_id, token_budget, &[])?;
        Ok((detail, ids))
    }

    pub fn build_session_briefing_for_start(
        &self,
        project_id: &str,
        session_id: &str,
        token_budget: usize,
        include_handoff: bool,
    ) -> Result<(ContextPreviewDetailed, Vec<String>, Vec<HandoffSession>)> {
        let conn = self.conn.lock().unwrap();
        let handoffs = if include_handoff {
            query_handoff_sessions_locked(&conn, project_id, session_id)?
        } else {
            Vec::new()
        };
        build_briefing_locked(&conn, Some(project_id), token_budget, &handoffs)
    }

    pub fn memories_missing_embeddings(
        &self,
        limit: usize,
        exclude_local_only: bool,
    ) -> Result<Vec<(String, Option<String>, String)>> {
        let conn = self.conn.lock().unwrap();
        let Some(active_sig) = read_active_embedding_signature_locked(&conn) else {
            return Ok(Vec::new());
        };
        let mut stmt = conn.prepare(
            "SELECT m.id, m.project_id, m.title || '\n' || m.summary || '\n' || m.content
             FROM memories m
             LEFT JOIN memories_vec v ON v.memory_rowid = m.rowid
             LEFT JOIN memory_embeddings_meta em ON em.memory_rowid = m.rowid
             LEFT JOIN projects p ON p.id = m.project_id
             WHERE (v.memory_rowid IS NULL OR em.memory_rowid IS NULL OR em.model_sig != ?3)
               AND m.status IN ('active', 'pinned')
               AND (?2 = 0 OR COALESCE(p.privacy_mode, 'full') != 'local_only')
             ORDER BY m.updated_at DESC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(
            params![limit as i64, exclude_local_only as i64, active_sig],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, String>(2)?,
                ))
            },
        )?;
        Ok(rows.filter_map(Result::ok).collect())
    }

    pub fn count_missing_embeddings(&self, exclude_local_only: bool) -> Result<usize> {
        let conn = self.conn.lock().unwrap();
        let Some(active_sig) = read_active_embedding_signature_locked(&conn) else {
            return Ok(0);
        };
        let count: i64 = conn.query_row(
            "SELECT COUNT(*)
             FROM memories m
             LEFT JOIN memories_vec v ON v.memory_rowid = m.rowid
             LEFT JOIN memory_embeddings_meta em ON em.memory_rowid = m.rowid
             LEFT JOIN projects p ON p.id = m.project_id
             WHERE (v.memory_rowid IS NULL OR em.memory_rowid IS NULL OR em.model_sig != ?2)
               AND m.status IN ('active', 'pinned')
               AND (?1 = 0 OR COALESCE(p.privacy_mode, 'full') != 'local_only')",
            params![exclude_local_only as i64, active_sig],
            |r| r.get(0),
        )?;
        Ok(usize::try_from(count).unwrap_or(0))
    }
}

const MEMORY_SELECT: &str = "
    SELECT m.id, m.scope, m.project_id, p.name, m.session_id, m.source_client,
           m.memory_type, m.title, m.summary, m.content, m.files_json, m.tags_json,
           m.status, m.superseded_by, m.created_at, m.updated_at,
           COALESCE(rs.recall_count, 0), rs.last_recalled_at, COALESCE(rs.clients_json, '[]')
    FROM memories m
    LEFT JOIN projects p ON p.id = m.project_id
    LEFT JOIN memory_recall_stats rs ON rs.memory_id = m.id
";

const MEMORY_HIT_SELECT: &str = "
    SELECT m.id, m.scope, m.project_id, p.name, m.session_id, m.source_client,
           m.memory_type, m.title, m.summary, m.status, m.files_json, m.tags_json,
           m.superseded_by, m.updated_at,
           COALESCE(rs.recall_count, 0), rs.last_recalled_at, COALESCE(rs.clients_json, '[]')
    FROM memories m
    LEFT JOIN projects p ON p.id = m.project_id
    LEFT JOIN memory_recall_stats rs ON rs.memory_id = m.id
";

const GRAPH_NODE_SELECT: &str = "
    SELECT m.rowid, m.created_at,
           m.id, m.scope, m.project_id, p.name, m.session_id, m.source_client,
           m.memory_type, m.title, m.summary, m.status, m.files_json, m.tags_json,
           m.superseded_by, m.updated_at,
           COALESCE(rs.recall_count, 0), rs.last_recalled_at, COALESCE(rs.clients_json, '[]')
    FROM memories m
    LEFT JOIN projects p ON p.id = m.project_id
    LEFT JOIN memory_recall_stats rs ON rs.memory_id = m.id
";

struct GraphNodeRecord {
    rowid: i64,
    created_at: String,
    hit: MemoryHit,
}

pub(crate) fn memory_to_hit(m: &Memory, score: f64) -> MemoryHit {
    MemoryHit {
        id: m.id.clone(),
        scope: m.scope.clone(),
        project_id: m.project_id.clone(),
        project_name: m.project_name.clone(),
        session_id: m.session_id.clone(),
        source_client: m.source_client.clone(),
        memory_type: m.memory_type.clone(),
        title: m.title.clone(),
        summary: m.summary.clone(),
        status: m.status.clone(),
        files: m.files.clone(),
        tags: m.tags.clone(),
        superseded_by: m.superseded_by.clone(),
        recall_count: m.recall_count,
        last_recalled_at: m.last_recalled_at.clone(),
        last_recalled_clients: m.last_recalled_clients.clone(),
        updated_at: m.updated_at.clone(),
        score,
    }
}

fn row_to_memory_hit_offset(
    r: &rusqlite::Row<'_>,
    offset: usize,
    score: f64,
) -> rusqlite::Result<MemoryHit> {
    let files_json: String = r.get(offset + 10)?;
    let tags_json: String = r.get(offset + 11)?;
    let clients_json: String = r.get(offset + 16)?;
    Ok(MemoryHit {
        id: r.get(offset)?,
        scope: r.get(offset + 1)?,
        project_id: r.get(offset + 2)?,
        project_name: r.get(offset + 3)?,
        session_id: r.get(offset + 4)?,
        source_client: r.get(offset + 5)?,
        memory_type: r.get(offset + 6)?,
        title: r.get(offset + 7)?,
        summary: r.get(offset + 8)?,
        status: r.get(offset + 9)?,
        files: serde_json::from_str(&files_json).unwrap_or_default(),
        tags: serde_json::from_str(&tags_json).unwrap_or_default(),
        superseded_by: r.get(offset + 12)?,
        updated_at: r.get(offset + 13)?,
        recall_count: r.get(offset + 14)?,
        last_recalled_at: r.get(offset + 15)?,
        last_recalled_clients: serde_json::from_str(&clients_json).unwrap_or_default(),
        score,
    })
}

fn row_to_memory_hit(r: &rusqlite::Row<'_>, score: f64) -> rusqlite::Result<MemoryHit> {
    row_to_memory_hit_offset(r, 0, score)
}

fn row_to_graph_record(r: &rusqlite::Row<'_>, score: f64) -> rusqlite::Result<GraphNodeRecord> {
    Ok(GraphNodeRecord {
        rowid: r.get(0)?,
        created_at: r.get(1)?,
        hit: row_to_memory_hit_offset(r, 2, score)?,
    })
}

const HANDOFF_WINDOW_HOURS: i64 = 12;
const HANDOFF_MAX_SESSIONS: usize = 3;
const HANDOFF_MAX_PROMPTS: usize = 3;
const HANDOFF_PROMPT_MAX_CHARS: usize = 200;

#[derive(Debug, Clone)]
pub struct HandoffSession {
    pub session_id: String,
    pub source_client: String,
    pub host: Option<String>,
    pub last_turn_at: String,
    pub prompts: Vec<String>,
    pub memories: Vec<(String, String)>,
    pub undistilled_count: i64,
}

fn query_handoff_sessions_locked(
    conn: &Connection,
    project_id: &str,
    exclude_session_id: &str,
) -> Result<Vec<HandoffSession>> {
    let cutoff = (Utc::now() - chrono::Duration::hours(HANDOFF_WINDOW_HOURS)).to_rfc3339();
    let mut stmt = conn.prepare(
        "SELECT s.id, s.source_client, s.host, s.last_turn_at,
                (SELECT COUNT(*) FROM raw_events r WHERE r.session_id = s.id AND r.distilled = 0)
         FROM sessions s
         JOIN projects p ON p.id = s.project_id
         WHERE s.project_id = ?1
           AND s.id != ?2
           AND p.privacy_mode NOT IN ('paused', 'private')
           AND s.last_turn_at >= ?3
           AND (
             EXISTS (SELECT 1 FROM raw_events r WHERE r.session_id = s.id AND r.event_type NOT IN ('recall', 'distill_result'))
             OR EXISTS (SELECT 1 FROM memories m WHERE m.session_id = s.id AND m.status IN ('active', 'pinned'))
           )
         ORDER BY s.last_turn_at DESC, s.id DESC
         LIMIT ?4",
    )?;
    let bases: Vec<(String, String, Option<String>, String, i64)> = stmt
        .query_map(
            params![
                project_id,
                exclude_session_id,
                cutoff,
                HANDOFF_MAX_SESSIONS as i64
            ],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )?
        .filter_map(Result::ok)
        .collect();

    let mut prompt_stmt = conn.prepare(
        "SELECT payload_json FROM raw_events
         WHERE session_id = ?1 AND event_type = 'prompt'
         ORDER BY created_at DESC, id DESC LIMIT 10",
    )?;
    let mut mem_stmt = conn.prepare(
        "SELECT id, title FROM memories
         WHERE session_id = ?1 AND status IN ('active', 'pinned')
         ORDER BY updated_at DESC LIMIT 5",
    )?;

    let mut out = Vec::with_capacity(bases.len());
    for (session_id, source_client, host, last_turn_at, undistilled_count) in bases {
        let raw_prompts: Vec<String> = prompt_stmt
            .query_map(params![session_id], |r| r.get::<_, String>(0))?
            .filter_map(Result::ok)
            .collect();
        let mut prompts = Vec::new();
        for payload_json in raw_prompts {
            let Ok(v) = serde_json::from_str::<serde_json::Value>(&payload_json) else {
                continue;
            };
            let Some(raw) = v.get("prompt").and_then(|p| p.as_str()) else {
                continue;
            };
            let scrubbed = redact_secrets(raw).replace("[PRIVATE]", "");
            let collapsed: String = scrubbed.split_whitespace().collect::<Vec<_>>().join(" ");
            if collapsed.is_empty() {
                continue;
            }
            let snippet = if collapsed.chars().count() > HANDOFF_PROMPT_MAX_CHARS {
                let prefix: String = collapsed
                    .chars()
                    .take(HANDOFF_PROMPT_MAX_CHARS - 3)
                    .collect();
                format!("{prefix}...")
            } else {
                collapsed
            };
            prompts.push(snippet);
            if prompts.len() >= HANDOFF_MAX_PROMPTS {
                break;
            }
        }
        let memories: Vec<(String, String)> = mem_stmt
            .query_map(params![session_id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .filter_map(Result::ok)
            .collect();
        out.push(HandoffSession {
            session_id,
            source_client,
            host,
            last_turn_at,
            prompts,
            memories,
            undistilled_count,
        });
    }
    Ok(out)
}

fn build_briefing_locked(
    conn: &Connection,
    project_id: Option<&str>,
    token_budget: usize,
    handoffs: &[HandoffSession],
) -> Result<(ContextPreviewDetailed, Vec<String>, Vec<HandoffSession>)> {
    let max_chars = token_budget.clamp(100, 2_000) * 4;
    let mut seen = HashSet::new();
    let now = Local::now();
    let when = |updated_at: &str| memory_when(updated_at, &now, "this briefing");

    struct CandidateLine {
        item: BriefingItemBreakdown,
        line: String,
    }

    let mut pinned_items = Vec::new();
    let mut global_items = Vec::new();
    let mut project_items = Vec::new();

    // 1. Pinned memories (project + global)
    let mut stmt = conn.prepare(
        "SELECT id, source_client, memory_type, status, title, summary, updated_at
         FROM memories
         WHERE status = 'pinned' AND (scope = 'global' OR project_id = ?1)
         ORDER BY updated_at DESC LIMIT 5",
    )?;
    for row in stmt
        .query_map(params![project_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, String>(6)?,
            ))
        })?
        .filter_map(Result::ok)
    {
        if seen.insert(row.0.clone()) {
            let line = format!(
                "- [pinned|{}|{}] {} — {} ({}; id:{})",
                row.1,
                row.2,
                row.4,
                row.5,
                when(&row.6),
                row.0
            );
            pinned_items.push(CandidateLine {
                item: BriefingItemBreakdown {
                    id: row.0,
                    title: row.4,
                    source_client: row.1,
                    memory_type: row.2,
                    status: row.3,
                    approx_tokens: (line.len() + 1).div_ceil(4),
                    included: false,
                },
                line,
            });
        }
    }

    // 2. Global user preferences
    let mut stmt = conn.prepare(
        "SELECT id, source_client, memory_type, status, title, summary, updated_at
         FROM memories
         WHERE scope = 'global' AND status = 'active'
         ORDER BY updated_at DESC LIMIT 4",
    )?;
    for row in stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, String>(6)?,
            ))
        })?
        .filter_map(Result::ok)
    {
        if seen.insert(row.0.clone()) {
            let line = format!(
                "- [{}|{}] {} ({}; id:{})",
                row.1,
                row.2,
                row.4,
                when(&row.6),
                row.0
            );
            global_items.push(CandidateLine {
                item: BriefingItemBreakdown {
                    id: row.0,
                    title: row.4,
                    source_client: row.1,
                    memory_type: row.2,
                    status: row.3,
                    approx_tokens: (line.len() + 1).div_ceil(4),
                    included: false,
                },
                line,
            });
        }
    }

    // 3. Recent cross-client active project memories
    if let Some(pid) = project_id {
        let mut stmt = conn.prepare(
            "SELECT id, source_client, memory_type, status, title, summary, updated_at
             FROM memories
             WHERE project_id = ?1 AND status = 'active'
             ORDER BY updated_at DESC LIMIT 8",
        )?;
        for row in stmt
            .query_map(params![pid], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, String>(6)?,
                ))
            })?
            .filter_map(Result::ok)
        {
            if seen.insert(row.0.clone()) {
                let line = format!(
                    "- [{}|{}] {}: {} ({}; id:{})",
                    row.1,
                    row.2,
                    row.4,
                    row.5,
                    when(&row.6),
                    row.0
                );
                project_items.push(CandidateLine {
                    item: BriefingItemBreakdown {
                        id: row.0,
                        title: row.4,
                        source_client: row.1,
                        memory_type: row.2,
                        status: row.3,
                        approx_tokens: (line.len() + 1).div_ceil(4),
                        included: false,
                    },
                    line,
                });
            }
        }
    }

    let archive_approx_tokens: usize = conn
        .query_row(
            "SELECT COALESCE(SUM((LENGTH(title) + LENGTH(summary) + LENGTH(content) + 3) / 4), 0)
             FROM memories
             WHERE status IN ('active', 'pinned')
               AND (scope = 'global' OR project_id = ?1)",
            params![project_id],
            |r| r.get::<_, i64>(0),
        )
        .unwrap_or(0)
        .max(0) as usize;

    let count = pinned_items.len() + global_items.len() + project_items.len() + handoffs.len();
    if count == 0 {
        return Ok((
            ContextPreviewDetailed {
                briefing: String::new(),
                memory_count: 0,
                approx_tokens: 0,
                token_budget,
                archive_approx_tokens,
                sections: Vec::new(),
            },
            Vec::new(),
            Vec::new(),
        ));
    }

    let mut buf = format!(
        "# 0x1-ai-memory (Cross-Agent Briefing)\n{}\nUse `memory_get([id])` for full details or `memory_search(query)` for older context.\n",
        generated_at_line(&now)
    );
    let mut included_handoffs = Vec::new();
    if !handoffs.is_empty() {
        let heading = "\n## Handoff (Recent Other Sessions)\n";
        let mut wrote_heading = false;
        for h in handoffs {
            let via = h
                .host
                .as_deref()
                .map(|host| format!(" via {}", display_host_name(host)))
                .unwrap_or_default();
            let undistilled = format!(
                "{} undistilled {}",
                h.undistilled_count,
                if h.undistilled_count == 1 {
                    "event"
                } else {
                    "events"
                }
            );
            let header_line = format!(
                "- {}{} ({}; {undistilled}):\n",
                display_client_name(&h.source_client),
                via,
                memory_when(&h.last_turn_at, &now, "this briefing"),
            );
            let needed = header_line.len() + if wrote_heading { 0 } else { heading.len() };
            if buf.len() + needed > max_chars {
                break;
            }
            if !wrote_heading {
                buf.push_str(heading);
                wrote_heading = true;
            }
            buf.push_str(&header_line);
            included_handoffs.push(h.clone());
            for p in &h.prompts {
                let pline = format!("  - Prompt: \"{p}\"\n");
                if buf.len() + pline.len() > max_chars {
                    break;
                }
                buf.push_str(&pline);
            }
            if !h.memories.is_empty() {
                let mem_list = h
                    .memories
                    .iter()
                    .map(|(id, title)| format!("{title} (id:{id})"))
                    .collect::<Vec<_>>()
                    .join(", ");
                let mline = format!("  - Memories: {mem_list}\n");
                if buf.len() + mline.len() <= max_chars {
                    buf.push_str(&mline);
                }
            }
        }
    }

    let mut included_ids = Vec::new();
    let mut sections = Vec::new();

    for (kind, label, header, candidates) in [
        ("pinned", "Pinned", "\n## Pinned\n", &mut pinned_items),
        (
            "project",
            "Recent Project Memory",
            "\n## Recent Project Memory (All AI Clients)\n",
            &mut project_items,
        ),
        (
            "global",
            "Global Preferences",
            "\n## Global Preferences\n",
            &mut global_items,
        ),
    ] {
        if candidates.is_empty() {
            continue;
        }
        let mut wrote_header = false;
        let mut section_tokens = 0usize;
        for cand in candidates.iter_mut() {
            let needed = cand.line.len() + 2 + if wrote_header { 0 } else { header.len() };
            if buf.len() + needed > max_chars {
                break;
            }
            if !wrote_header {
                buf.push_str(header);
                wrote_header = true;
            }
            buf.push_str(&cand.line);
            buf.push('\n');
            cand.item.included = true;
            section_tokens += cand.item.approx_tokens;
            included_ids.push(cand.item.id.clone());
        }
        sections.push(BriefingSectionBreakdown {
            kind: kind.to_string(),
            label: label.to_string(),
            tokens: section_tokens,
            items: candidates.iter().map(|c| c.item.clone()).collect(),
        });
    }

    let (briefing, approx_tokens) = if included_ids.is_empty() && included_handoffs.is_empty() {
        (String::new(), 0)
    } else {
        let b = buf.trim().to_string();
        let t = b.len().div_ceil(4);
        (b, t)
    };
    Ok((
        ContextPreviewDetailed {
            briefing,
            memory_count: included_ids.len(),
            approx_tokens,
            token_budget,
            archive_approx_tokens,
            sections,
        },
        included_ids,
        included_handoffs,
    ))
}

fn recent_memory_order(filter: &SearchFilter) -> &'static str {
    if filter.sort.as_deref() == Some("most_recalled") {
        "ORDER BY COALESCE(rs.recall_count, 0) DESC, m.updated_at DESC, m.rowid"
    } else if filter.sort.as_deref() == Some("recent") {
        "ORDER BY m.updated_at DESC, m.rowid"
    } else {
        "ORDER BY (CASE WHEN m.status = 'pinned' THEN 0 ELSE 1 END), m.updated_at DESC, m.rowid"
    }
}

fn list_recent_memories_locked(
    conn: &Connection,
    filter: &SearchFilter,
    include_inactive: bool,
    limit: usize,
    offset: usize,
) -> Result<(Vec<MemoryHit>, usize)> {
    // Keep the page and count in one snapshot when another process writes to SQLite.
    let tx = conn.unchecked_transaction()?;
    let total = count_filtered_memories_locked(&tx, filter, include_inactive)?;
    if offset >= total {
        tx.commit()?;
        return Ok((Vec::new(), total));
    }

    let offset = i64::try_from(offset)?;
    let order = recent_memory_order(filter);
    let sql = format!(
        "{MEMORY_HIT_SELECT} WHERE {MEMORY_FILTER_PREDICATE} {order} LIMIT {limit} OFFSET ?1"
    );
    let hits = {
        let mut stmt = tx.prepare(&sql)?;
        stmt.query_map(
            memory_filter_params(offset, filter, include_inactive),
            |row| row_to_memory_hit(row, 1.0),
        )?
        .filter_map(Result::ok)
        .collect()
    };
    tx.commit()?;
    Ok((hits, total))
}

fn count_filtered_memories_locked(
    conn: &Connection,
    filter: &SearchFilter,
    include_inactive: bool,
) -> Result<usize> {
    let sql = format!("SELECT COUNT(*) FROM memories m WHERE {MEMORY_FILTER_PREDICATE}");
    let total: i64 = conn.query_row(
        &sql,
        memory_filter_params(rusqlite::types::Null, filter, include_inactive),
        |row| row.get(0),
    )?;
    Ok(usize::try_from(total)?)
}

// ?1 is reserved for the search input, row limit, or page offset.
const MEMORY_FILTER_PREDICATE: &str = "
    m.status != 'deleted'
    AND (?2 OR m.status IN ('active', 'pinned'))
    AND (?3 IS NULL OR m.project_id = ?3 OR m.scope = 'global')
    AND (?4 IS NULL OR m.scope = ?4)
    AND (?5 IS NULL OR m.memory_type = ?5)
    AND (?6 IS NULL OR m.source_client = ?6)
    AND (?7 IS NULL OR EXISTS (
        SELECT 1 FROM json_each(CASE WHEN json_valid(m.tags_json) THEN m.tags_json END)
        WHERE typeof(key) = 'integer' AND type = 'text' AND lower(value) = lower(?7)
    ))
    AND (?8 IS NULL OR EXISTS (
        SELECT 1 FROM json_each(CASE WHEN json_valid(m.files_json) THEN m.files_json END)
        WHERE typeof(key) = 'integer' AND type = 'text' AND instr(lower(value), lower(?8)) > 0
    ))
    AND (NOT ?9 OR NOT EXISTS (
        SELECT 1 FROM memory_recall_stats WHERE memory_id = m.id AND recall_count > 0
    ))
";

struct FilterFields<'a> {
    project: Option<&'a str>,
    scope: Option<&'a str>,
    mem_type: Option<&'a str>,
    client: Option<&'a str>,
    tag: Option<&'a str>,
    file: Option<&'a str>,
    never_recalled: bool,
}

fn normalized_filter_fields(filter: &SearchFilter) -> FilterFields<'_> {
    FilterFields {
        project: filter.project_id.as_deref().filter(|s| !s.is_empty()),
        scope: filter.scope.as_deref().filter(|s| !s.is_empty()),
        mem_type: filter.memory_type.as_deref().filter(|s| !s.is_empty()),
        client: filter
            .source_client
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(normalize_client_id),
        tag: filter
            .tag
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty()),
        file: filter
            .file
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty()),
        never_recalled: filter.sort.as_deref() == Some("never_recalled"),
    }
}

fn memory_filter_params<'a>(
    first: impl rusqlite::ToSql + 'a,
    filter: &'a SearchFilter,
    include_inactive: bool,
) -> impl rusqlite::Params + 'a {
    let f = normalized_filter_fields(filter);
    (
        first,
        include_inactive,
        f.project,
        f.scope,
        f.mem_type,
        f.client,
        f.tag,
        f.file,
        f.never_recalled,
    )
}

fn memory_filter_params_with_sig<'a>(
    first: impl rusqlite::ToSql + 'a,
    filter: &'a SearchFilter,
    include_inactive: bool,
    model_sig: &'a str,
) -> impl rusqlite::Params + 'a {
    let f = normalized_filter_fields(filter);
    (
        first,
        include_inactive,
        f.project,
        f.scope,
        f.mem_type,
        f.client,
        f.tag,
        f.file,
        f.never_recalled,
        model_sig,
    )
}

fn memory_timeline_locked(
    conn: &Connection,
    anchor_id: &str,
    before: usize,
    after: usize,
) -> Result<Vec<MemoryHit>> {
    let anchor: Option<(String, Option<String>)> = conn
        .query_row(
            "SELECT created_at, project_id FROM memories WHERE id = ?1 AND status != 'deleted'",
            params![anchor_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;

    let Some((anchor_time, project_id)) = anchor else {
        return Ok(Vec::new());
    };

    let mut older = query_timeline_side(conn, project_id.as_deref(), &anchor_time, true, before)?;
    older.reverse();
    let anchor_sql = format!("{MEMORY_SELECT} WHERE m.id = ?1 AND m.status != 'deleted'");
    let anchor_mem = conn
        .query_row(&anchor_sql, params![anchor_id], row_to_memory)
        .optional()?;
    let newer = query_timeline_side(conn, project_id.as_deref(), &anchor_time, false, after)?;

    let mut out = older;
    if let Some(m) = anchor_mem {
        out.push(memory_to_hit(&m, 1.0));
    }
    out.extend(newer);
    Ok(out)
}

fn memory_lineage_locked(conn: &Connection, anchor: &Memory) -> Result<Vec<MemoryHit>> {
    let mut visited = HashSet::new();
    visited.insert(anchor.id.clone());

    let mut prev_chain = Vec::new();
    let prev_sql = format!(
        "{MEMORY_HIT_SELECT} WHERE m.superseded_by = ?1 AND m.status != 'deleted' ORDER BY m.created_at DESC LIMIT 1"
    );
    let mut prev_stmt = conn.prepare(&prev_sql)?;
    let mut cursor = anchor.id.clone();
    for _ in 0..20 {
        let Some(prev) = prev_stmt
            .query_row(params![cursor], |r| row_to_memory_hit(r, 1.0))
            .optional()?
        else {
            break;
        };
        if !visited.insert(prev.id.clone()) {
            break;
        }
        cursor = prev.id.clone();
        prev_chain.push(prev);
    }
    prev_chain.reverse();

    let mut next_chain = Vec::new();
    let next_sql = format!("{MEMORY_HIT_SELECT} WHERE m.id = ?1 AND m.status != 'deleted'");
    let mut next_stmt = conn.prepare(&next_sql)?;
    let mut next_cursor = anchor.superseded_by.clone();
    for _ in 0..20 {
        let Some(next_id) = next_cursor else {
            break;
        };
        if !visited.insert(next_id.clone()) {
            break;
        }
        let Some(next) = next_stmt
            .query_row(params![next_id], |r| row_to_memory_hit(r, 1.0))
            .optional()?
        else {
            break;
        };
        next_cursor = next.superseded_by.clone();
        next_chain.push(next);
    }

    let mut lineage = prev_chain;
    lineage.push(memory_to_hit(anchor, 1.0));
    lineage.extend(next_chain);
    Ok(lineage)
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

fn cosine_similarity(a: &[f32], b: &[f32]) -> f64 {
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

fn query_timeline_side(
    conn: &Connection,
    project_id: Option<&str>,
    anchor_time: &str,
    older: bool,
    limit: usize,
) -> Result<Vec<MemoryHit>> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let sql = if older {
        format!(
            "{MEMORY_HIT_SELECT} WHERE m.status != 'deleted' AND (?1 IS NULL OR m.project_id = ?1) AND m.created_at < ?2 ORDER BY m.created_at DESC LIMIT ?3"
        )
    } else {
        format!(
            "{MEMORY_HIT_SELECT} WHERE m.status != 'deleted' AND (?1 IS NULL OR m.project_id = ?1) AND m.created_at > ?2 ORDER BY m.created_at ASC LIMIT ?3"
        )
    };
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params![project_id, anchor_time, limit as i64], |r| {
        row_to_memory_hit(r, 1.0)
    })?;
    Ok(rows.filter_map(Result::ok).collect())
}

const FTS_STOPWORDS: &[&str] = &[
    // English function words
    "a",
    "an",
    "the",
    "in",
    "on",
    "at",
    "to",
    "for",
    "of",
    "by",
    "as",
    "is",
    "be",
    "are",
    "was",
    "were",
    "or",
    "and",
    "not",
    "no",
    "if",
    "it",
    "its",
    "this",
    "that",
    "from",
    "with",
    "into",
    "onto",
    "about",
    "how",
    "what",
    "when",
    "where",
    "why",
    "who",
    "which",
    "can",
    "does",
    "do",
    "did",
    "should",
    "must",
    "vs",
    "via",
    "per",
    "all",
    "any",
    "some",
    "only",
    "just",
    "also",
    "then",
    "than",
    "still",
    "instead", // Indonesian function words
    "di",
    "ke",
    "dari",
    "yang",
    "dan",
    "atau",
    "ini",
    "itu",
    "untuk",
    "pada",
    "dengan",
    "tidak",
    "tak",
    "gak",
    "ga",
    "ngga",
    "nggak",
    "bisa",
    "jadi",
    "ada",
    "apa",
    "kenapa",
    "gimana",
    "bagaimana",
    "kapan",
    "dimana",
    "kalau",
    "kalo",
    "jika",
    "pas",
    "saat",
    "waktu",
    "mau",
    "maunya",
    "harus",
    "biar",
    "agar",
    "supaya",
    "nya",
    "kok",
    "sih",
    "aja",
    "saja",
    "lagi",
    "masih",
    "sudah",
    "udah",
    "belum",
    "akan",
    "terus",
    "sama",
    "buat",
    "lewat",
    "seperti",
    "lebih",
    "paling",
    "semua",
    "setiap",
    "tiap",
    "hanya",
    "cuma",
    "dulu",
    "sekarang",
    "tadi",
    "nanti",
    "ya",
    "yah",
    "kan",
    "dong",
    "deh",
];

pub(super) fn sanitize_fts_query(raw: &str) -> Option<String> {
    let mut seen_all = std::collections::HashSet::new();
    let mut deduped: Vec<&str> = Vec::new();
    for tok in raw
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|t| !t.is_empty())
    {
        if seen_all.insert(tok.to_ascii_lowercase()) {
            deduped.push(tok);
        }
    }
    if deduped.is_empty() {
        return None;
    }
    let filtered: Vec<&str> = deduped
        .iter()
        .copied()
        .filter(|t| {
            let low = t.to_ascii_lowercase();
            !FTS_STOPWORDS.contains(&low.as_str())
        })
        .collect();
    let selected = if filtered.is_empty() {
        deduped
    } else {
        filtered
    };
    let tokens: Vec<String> = selected
        .into_iter()
        .take(12)
        .map(|t| {
            if t.chars().count() >= 4 {
                format!("\"{t}\"*")
            } else {
                format!("\"{t}\"")
            }
        })
        .collect();
    Some(tokens.join(" OR "))
}

fn vec_to_le_bytes(vec: &[f32]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(vec.len() * 4);
    for &f in vec {
        bytes.extend_from_slice(&f.to_le_bytes());
    }
    bytes
}

fn row_to_memory(r: &rusqlite::Row<'_>) -> rusqlite::Result<Memory> {
    let files_json: String = r.get(10)?;
    let tags_json: String = r.get(11)?;
    let clients_json: String = r.get(18)?;
    Ok(Memory {
        id: r.get(0)?,
        scope: r.get(1)?,
        project_id: r.get(2)?,
        project_name: r.get(3)?,
        session_id: r.get(4)?,
        source_client: r.get(5)?,
        memory_type: r.get(6)?,
        title: r.get(7)?,
        summary: r.get(8)?,
        content: r.get(9)?,
        files: serde_json::from_str(&files_json).unwrap_or_default(),
        tags: serde_json::from_str(&tags_json).unwrap_or_default(),
        status: r.get(12)?,
        superseded_by: r.get(13)?,
        created_at: r.get(14)?,
        updated_at: r.get(15)?,
        recall_count: r.get(16)?,
        last_recalled_at: r.get(17)?,
        last_recalled_clients: serde_json::from_str(&clients_json).unwrap_or_default(),
    })
}
