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
use std::collections::HashSet;
use uuid::Uuid;

use super::replacements::{
    correction_note, drop_resolved_corrections, forget_corrections_by_locked,
    forget_corrections_locked, parse_corrections, pinned_question,
};
use super::sessions::{display_client_name, display_host_name};

#[derive(Debug, Clone)]
pub(crate) struct MemoryMatchRow {
    pub id: String,
    pub status: String,
    pub title: String,
    pub summary: String,
    pub content: String,
}

#[derive(Debug, Clone)]
pub struct DistilledMemoryWrite {
    pub input: NewMemoryInput,
    pub embedding: Option<EmbeddingVector>,
}

struct NormalizedNewMemory {
    id: String,
    scope: String,
    project_id: Option<String>,
    session_id: Option<String>,
    source_client: String,
    memory_type: String,
    title: String,
    summary: String,
    content: String,
    files: Vec<String>,
    tags: Vec<String>,
    status: String,
    supersedes_id: Option<String>,
    files_json: String,
    tags_json: String,
    created_at: String,
}

fn normalize_new_memory(
    input: NewMemoryInput,
    id: String,
    now: String,
) -> Result<NormalizedNewMemory> {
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
    Ok(NormalizedNewMemory {
        id,
        scope,
        project_id,
        session_id: input.session_id,
        source_client,
        memory_type,
        title,
        summary,
        content,
        files,
        tags,
        status,
        supersedes_id: input.supersedes_id,
        files_json,
        tags_json,
        created_at: now,
    })
}

fn write_normalized_memory(
    tx: &Connection,
    mem: &NormalizedNewMemory,
    embedding: Option<(&[f32], Option<&str>)>,
) -> Result<()> {
    tx.execute(
        "INSERT INTO memories(id, scope, project_id, session_id, source_client, memory_type, title, summary, content, files_json, tags_json, status, superseded_by, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, NULL, ?13, ?13)",
        params![
            mem.id,
            mem.scope,
            mem.project_id,
            mem.session_id,
            mem.source_client,
            mem.memory_type,
            mem.title,
            mem.summary,
            mem.content,
            mem.files_json,
            mem.tags_json,
            mem.status,
            mem.created_at
        ],
    )?;
    let rowid = tx.last_insert_rowid();
    if let Some((vec, sig_opt)) = embedding
        && vec.len() == EMBEDDING_DIM
    {
        let sig = sig_opt
            .map(str::to_string)
            .unwrap_or_else(|| fallback_embedding_signature_locked(tx));
        let bytes = vec_to_le_bytes(vec);
        tx.execute(
            "INSERT OR REPLACE INTO memories_vec(memory_rowid, embedding) VALUES (?1, ?2)",
            params![rowid, bytes],
        )?;
        tx.execute(
            "INSERT OR REPLACE INTO memory_embeddings_meta(memory_rowid, model_sig, embedded_at)
             VALUES (?1, ?2, ?3)",
            params![rowid, sig, mem.created_at],
        )?;
    }
    if let Some(old_id) = mem.supersedes_id.as_deref()
        && !old_id.trim().is_empty()
    {
        // Only an active memory in the same scope and project can be replaced.
        tx.execute(
            "UPDATE memories SET status = 'superseded', superseded_by = ?2, updated_at = ?3
             WHERE id = ?1 AND status = 'active' AND scope = ?4 AND project_id IS ?5",
            params![old_id, mem.id, mem.created_at, mem.scope, mem.project_id],
        )?;
    }
    if matches!(mem.status.as_str(), "active" | "pinned") {
        tx.execute(
            "INSERT OR IGNORE INTO replacement_checks(memory_id, created_at) VALUES (?1, ?2)",
            params![mem.id, mem.created_at],
        )?;
    }
    Ok(())
}

fn normalized_to_memory(mem: NormalizedNewMemory, project_name: Option<String>) -> Memory {
    Memory {
        id: mem.id,
        scope: mem.scope,
        project_id: mem.project_id,
        project_name,
        session_id: mem.session_id,
        source_client: mem.source_client,
        memory_type: mem.memory_type,
        title: mem.title,
        summary: mem.summary,
        content: mem.content,
        files: mem.files,
        tags: mem.tags,
        status: mem.status,
        superseded_by: None,
        stale_at: None,
        stale_reason: None,
        corrections: Vec::new(),
        recall_count: 0,
        last_recalled_at: None,
        last_recalled_clients: Vec::new(),
        created_at: mem.created_at.clone(),
        updated_at: mem.created_at,
    }
}

/// Blanks a deleted memory and drops the corrections a retired memory left on others.
/// Returns the deletion time, or `None` when the memory is not deleted.
fn retire_memory_locked(
    conn: &Connection,
    mem: &mut Memory,
    was_retired: bool,
) -> Result<Option<String>> {
    if mem.status == "deleted" {
        mem.title.clear();
        mem.summary.clear();
        mem.content.clear();
        mem.files.clear();
        mem.tags.clear();
        mem.superseded_by = None;
        mem.stale_at = None;
        mem.stale_reason = None;
        mem.corrections.clear();
        forget_corrections_locked(conn, &mem.id, &mem.updated_at)?;
        return Ok(Some(mem.updated_at.clone()));
    }
    if matches!(mem.status.as_str(), "archived" | "stale") && !was_retired {
        // An archived or stale memory is no longer recalled, so it must not keep warning others.
        forget_corrections_by_locked(conn, &mem.id, &mem.updated_at)?;
    }
    Ok(None)
}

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
        let normalized = normalize_new_memory(input, id, now)?;

        let tx = conn.unchecked_transaction()?;
        write_normalized_memory(&tx, &normalized, embedding)?;
        tx.commit()?;

        let project_name = normalized.project_id.as_deref().and_then(|pid| {
            conn.query_row(
                "SELECT name FROM projects WHERE id = ?1",
                params![pid],
                |r| r.get::<_, String>(0),
            )
            .ok()
        });
        Ok(normalized_to_memory(normalized, project_name))
    }

    /// Stores every memory produced by one Distillation result and marks its Raw Events
    /// Processed in the same SQLite transaction. Any write failure rolls the whole batch back.
    pub fn commit_distilled_batch(
        &self,
        event_ids: &[String],
        writes: Vec<DistilledMemoryWrite>,
    ) -> Result<Vec<Memory>> {
        if event_ids.is_empty() {
            anyhow::bail!("A Distillation Batch needs at least one Raw Event");
        }
        let conn = self.conn.lock().unwrap();
        let now = Utc::now().to_rfc3339();
        let normalized: Vec<(NormalizedNewMemory, Option<EmbeddingVector>)> = writes
            .into_iter()
            .map(|write| {
                let id = format!("mem_{}", Uuid::now_v7().simple());
                Ok((
                    normalize_new_memory(write.input, id, now.clone())?,
                    write.embedding,
                ))
            })
            .collect::<Result<Vec<_>>>()?;
        let tx = conn.unchecked_transaction()?;
        for (mem, embedding) in &normalized {
            write_normalized_memory(
                &tx,
                mem,
                embedding
                    .as_ref()
                    .map(|vector| (vector.values.as_slice(), Some(vector.model_sig.as_str()))),
            )?;
        }
        for event_id in event_ids {
            let changed = tx.execute(
                "UPDATE raw_events
                 SET state = 'processed', deferred_reason = NULL, deferred_at = NULL,
                     next_attempt_at = NULL, failure_reason = NULL, failed_at = NULL
                 WHERE id = ?1 AND state = 'pending'",
                params![event_id],
            )?;
            if changed != 1 {
                anyhow::bail!("Raw Event {event_id} is no longer eligible to become Processed");
            }
        }
        tx.commit()?;

        let mut memories = Vec::with_capacity(normalized.len());
        for (mem, _) in normalized {
            let project_name = mem.project_id.as_deref().and_then(|pid| {
                conn.query_row(
                    "SELECT name FROM projects WHERE id = ?1",
                    params![pid],
                    |r| r.get::<_, String>(0),
                )
                .ok()
            });
            memories.push(normalized_to_memory(mem, project_name));
        }
        Ok(memories)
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
        let was_retired = matches!(mem.status.as_str(), "archived" | "stale");
        let text_changed = patch.title.is_some()
            || patch.summary.is_some()
            || patch.content.is_some()
            || patch.files.is_some()
            || patch.tags.is_some();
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
        let corrections_changed = drop_resolved_corrections(
            &mut mem,
            patch.dismiss_correction_by.as_deref(),
            text_changed,
        );
        let deleted_at = retire_memory_locked(&tx, &mut mem, was_retired)?;

        let files_json = serde_json::to_string(&mem.files)?;
        let tags_json = serde_json::to_string(&mem.tags)?;
        tx.execute(
            "UPDATE memories
             SET title = ?2, summary = ?3, content = ?4, files_json = ?5, tags_json = ?6,
                 status = ?7, superseded_by = ?8, updated_at = ?9, deleted_at = ?10,
                 corrections_json = ?11,
                 corrected_at = CASE WHEN ?12 THEN ?9 ELSE corrected_at END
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
                deleted_at,
                serde_json::to_string(&mem.corrections)?,
                corrections_changed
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
                     status = 'deleted', superseded_by = NULL, stale_at = NULL, stale_reason = NULL,
                     updated_at = ?2, deleted_at = ?2, corrections_json = '[]'
                 WHERE id = ?1",
                params![id, now],
            )?;
            forget_corrections_locked(&tx, id, &now)?;
            tx.commit()?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Marks an existing active/pinned memory as `stale` with date and reason,
    /// without deleting the row. Skips rows already `stale`, `deleted`, `archived`,
    /// or `superseded`. Returns `true` if the row was updated.
    pub fn mark_memory_stale(&self, id: &str, stale_at: &str, stale_reason: &str) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        let tx = conn.unchecked_transaction()?;
        let updated = mark_memory_stale_locked(&tx, id, stale_at, stale_reason)?;
        tx.commit()?;
        Ok(updated)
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
            "SELECT m.id, m.project_id, m.scope, p.name, m.title, m.summary, m.content, m.tags_json, m.files_json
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
                let id: String = r.get(0)?;
                let project_id: Option<String> = r.get(1)?;
                let scope: String = r.get(2)?;
                let project_name: Option<String> = r.get(3)?;
                let title: String = r.get(4)?;
                let summary: String = r.get(5)?;
                let content: String = r.get(6)?;
                let tags_json: String = r.get(7)?;
                let files_json: String = r.get(8)?;
                let tags: Vec<String> = serde_json::from_str(&tags_json).unwrap_or_default();
                let files: Vec<String> = serde_json::from_str(&files_json).unwrap_or_default();
                let text = crate::embed::memory_embed_text(
                    (scope != "global")
                        .then_some(project_name.as_deref())
                        .flatten(),
                    &title,
                    &summary,
                    &content,
                    &tags,
                    &files,
                );
                Ok((id, project_id, text))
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

pub(super) const MEMORY_SELECT: &str = "
    SELECT m.id, m.scope, m.project_id, p.name, m.session_id, m.source_client,
           m.memory_type, m.title, m.summary, m.content, m.files_json, m.tags_json,
           m.status, m.superseded_by, m.created_at, m.updated_at,
           COALESCE(rs.recall_count, 0), rs.last_recalled_at, COALESCE(rs.clients_json, '[]'),
           m.corrections_json, m.stale_at, m.stale_reason
    FROM memories m
    LEFT JOIN projects p ON p.id = m.project_id
    LEFT JOIN memory_recall_stats rs ON rs.memory_id = m.id
";

pub(super) const MEMORY_HIT_SELECT: &str = "
    SELECT m.id, m.scope, m.project_id, p.name, m.session_id, m.source_client,
           m.memory_type, m.title, m.summary, m.status, m.files_json, m.tags_json,
           m.superseded_by, m.updated_at,
           COALESCE(rs.recall_count, 0), rs.last_recalled_at, COALESCE(rs.clients_json, '[]'),
           m.corrections_json, m.stale_at, m.stale_reason
    FROM memories m
    LEFT JOIN projects p ON p.id = m.project_id
    LEFT JOIN memory_recall_stats rs ON rs.memory_id = m.id
";

pub(super) const GRAPH_NODE_SELECT: &str = "
    SELECT m.rowid, m.created_at,
           m.id, m.scope, m.project_id, p.name, m.session_id, m.source_client,
           m.memory_type, m.title, m.summary, m.status, m.files_json, m.tags_json,
           m.superseded_by, m.updated_at,
           COALESCE(rs.recall_count, 0), rs.last_recalled_at, COALESCE(rs.clients_json, '[]'),
           m.corrections_json, m.stale_at, m.stale_reason
    FROM memories m
    LEFT JOIN projects p ON p.id = m.project_id
    LEFT JOIN memory_recall_stats rs ON rs.memory_id = m.id
";

pub(super) struct GraphNodeRecord {
    pub(super) rowid: i64,
    pub(super) created_at: String,
    pub(super) hit: MemoryHit,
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
        stale_at: m.stale_at.clone(),
        stale_reason: m.stale_reason.clone(),
        corrections: m.corrections.clone(),
        recall_count: m.recall_count,
        last_recalled_at: m.last_recalled_at.clone(),
        last_recalled_clients: m.last_recalled_clients.clone(),
        updated_at: m.updated_at.clone(),
        score,
        explain: None,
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
        stale_at: r.get(offset + 18)?,
        stale_reason: r.get(offset + 19)?,
        updated_at: r.get(offset + 13)?,
        recall_count: r.get(offset + 14)?,
        last_recalled_at: r.get(offset + 15)?,
        last_recalled_clients: serde_json::from_str(&clients_json).unwrap_or_default(),
        corrections: parse_corrections(&r.get::<_, String>(offset + 17)?),
        score,
        explain: None,
    })
}

pub(super) fn row_to_memory_hit(r: &rusqlite::Row<'_>, score: f64) -> rusqlite::Result<MemoryHit> {
    row_to_memory_hit_offset(r, 0, score)
}

pub(super) fn row_to_graph_record(
    r: &rusqlite::Row<'_>,
    score: f64,
) -> rusqlite::Result<GraphNodeRecord> {
    Ok(GraphNodeRecord {
        rowid: r.get(0)?,
        created_at: r.get(1)?,
        hit: row_to_memory_hit_offset(r, 2, score)?,
    })
}

const HANDOFF_WINDOW_HOURS: i64 = 12;
const HANDOFF_MAX_SESSIONS: usize = 3;
/// Sessions looked at, since those that say nothing are skipped.
const HANDOFF_SCANNED_SESSIONS: i64 = 12;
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

/// Words that only answer the agent, in the languages of our users so far.
const FILLER_WORDS: &[&str] = &[
    "yes",
    "yep",
    "yeah",
    "no",
    "ok",
    "okay",
    "sure",
    "go",
    "ahead",
    "continue",
    "proceed",
    "next",
    "please",
    "thanks",
    "do",
    "it",
    "ya",
    "iya",
    "yaudah",
    "udah",
    "oke",
    "gas",
    "lanjut",
    "lanjutkan",
    "boleh",
    "sip",
    "siap",
    "tidak",
    "gak",
    "nggak",
];

/// The prompt without image placeholders, or `None` when nothing in it tells another session
/// what this one was about.
pub(super) fn meaningful_prompt(prompt: &str) -> Option<String> {
    let mut text = String::new();
    let mut rest = prompt;
    while let Some((before, after)) = rest.split_once("[Image") {
        text.push_str(before);
        rest = after.split_once(']').map_or("", |(_, tail)| tail);
    }
    text.push_str(rest);
    let says_something = text.split(|c: char| !c.is_alphanumeric()).any(|w| {
        w.contains(char::is_alphabetic) && !FILLER_WORDS.contains(&w.to_lowercase().as_str())
    });
    says_something.then(|| text.split_whitespace().collect::<Vec<_>>().join(" "))
}

/// One stored prompt as a Handoff shows it: redacted, on one line and shortened.
fn handoff_prompt(payload_json: &str) -> Option<String> {
    let payload: serde_json::Value = serde_json::from_str(payload_json).ok()?;
    let scrubbed = redact_secrets(payload.get("prompt")?.as_str()?).replace("[PRIVATE]", "");
    let prompt = meaningful_prompt(&scrubbed)?;
    if prompt.chars().count() <= HANDOFF_PROMPT_MAX_CHARS {
        return Some(prompt);
    }
    let start: String = prompt.chars().take(HANDOFF_PROMPT_MAX_CHARS - 3).collect();
    Some(format!("{start}..."))
}

fn query_handoff_sessions_locked(
    conn: &Connection,
    project_id: &str,
    exclude_session_id: &str,
) -> Result<Vec<HandoffSession>> {
    let cutoff = (Utc::now() - chrono::Duration::hours(HANDOFF_WINDOW_HOURS)).to_rfc3339();
    let mut stmt = conn.prepare(
        "SELECT s.id, s.source_client, s.host, s.last_turn_at,
                (SELECT COUNT(*) FROM raw_events r
                 WHERE r.session_id = s.id AND r.state NOT IN ('processed', 'discarded'))
         FROM sessions s
         JOIN projects p ON p.id = s.project_id
         WHERE s.project_id = ?1
           AND s.id != ?2
           AND p.privacy_mode NOT IN ('paused', 'private')
           AND s.last_turn_at >= ?3
           AND (
             EXISTS (SELECT 1 FROM raw_events r WHERE r.session_id = s.id AND r.event_type NOT IN ('recall', 'distill_result', 'cache_drop', 'model_switch'))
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
                HANDOFF_SCANNED_SESSIONS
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
        "SELECT id, title || CASE WHEN corrections_json != '[]' THEN ' (possibly outdated)' ELSE '' END
         FROM memories
         WHERE session_id = ?1 AND status IN ('active', 'pinned')
         ORDER BY updated_at DESC LIMIT 5",
    )?;

    let mut out = Vec::with_capacity(HANDOFF_MAX_SESSIONS);
    for (session_id, source_client, host, last_turn_at, undistilled_count) in bases {
        let raw_prompts: Vec<String> = prompt_stmt
            .query_map(params![session_id], |r| r.get::<_, String>(0))?
            .filter_map(Result::ok)
            .collect();
        let prompts: Vec<String> = raw_prompts
            .iter()
            .filter_map(|payload| handoff_prompt(payload))
            .take(HANDOFF_MAX_PROMPTS)
            .collect();
        let memories: Vec<(String, String)> = mem_stmt
            .query_map(params![session_id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .filter_map(Result::ok)
            .collect();
        if prompts.is_empty() && memories.is_empty() {
            continue;
        }
        out.push(HandoffSession {
            session_id,
            source_client,
            host,
            last_turn_at,
            prompts,
            memories,
            undistilled_count,
        });
        if out.len() >= HANDOFF_MAX_SESSIONS {
            break;
        }
    }
    Ok(out)
}

struct CandidateLine {
    item: BriefingItemBreakdown,
    line: String,
}

fn append_briefing_section(
    buf: &mut String,
    max_chars: usize,
    spec: (&str, &str, &str),
    candidates: &mut [CandidateLine],
    included_ids: &mut Vec<String>,
) -> Option<BriefingSectionBreakdown> {
    if candidates.is_empty() {
        return None;
    }
    let (kind, label, header) = spec;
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
    Some(BriefingSectionBreakdown {
        kind: kind.to_string(),
        label: label.to_string(),
        tokens: section_tokens,
        items: candidates.iter().map(|c| c.item.clone()).collect(),
    })
}

fn append_handoff_section(
    buf: &mut String,
    handoff_max: usize,
    handoffs: &[HandoffSession],
    now: &chrono::DateTime<Local>,
) -> Vec<HandoffSession> {
    let mut included_handoffs = Vec::new();
    if handoffs.is_empty() {
        return included_handoffs;
    }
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
            memory_when(&h.last_turn_at, now, "this briefing"),
        );
        let needed = header_line.len() + if wrote_heading { 0 } else { heading.len() };
        if buf.len() + needed > handoff_max {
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
            if buf.len() + pline.len() > handoff_max {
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
            if buf.len() + mline.len() <= handoff_max {
                buf.push_str(&mline);
            }
        }
    }
    included_handoffs
}

fn append_profile_section(
    buf: &mut String,
    profile: Option<&str>,
) -> Option<BriefingSectionBreakdown> {
    let text = profile?;
    let block = format!("\n## Profile\n{text}\n");
    buf.push_str(&block);
    Some(BriefingSectionBreakdown {
        kind: "profile".to_string(),
        label: "Profile".to_string(),
        tokens: block.len().div_ceil(4),
        items: Vec::new(),
    })
}

fn build_briefing_locked(
    conn: &Connection,
    project_id: Option<&str>,
    token_budget: usize,
    handoffs: &[HandoffSession],
) -> Result<(ContextPreviewDetailed, Vec<String>, Vec<HandoffSession>)> {
    let max_chars = token_budget.clamp(100, 2_000) * 4;
    let profile = super::get_profile_locked(conn)?;
    let mut seen = HashSet::new();
    let now = Local::now();
    let when = |updated_at: &str| memory_when(updated_at, &now, "this briefing");

    let mut pinned_items = Vec::new();
    let mut global_items = Vec::new();
    let mut project_items = Vec::new();

    // 1. Pinned memories (project + global)
    let mut stmt = conn.prepare(
        "SELECT id, source_client, memory_type, status, title, summary, updated_at, corrections_json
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
                r.get::<_, String>(7)?,
            ))
        })?
        .filter_map(Result::ok)
    {
        if seen.insert(row.0.clone()) {
            let corrections = parse_corrections(&row.7);
            let line = format!(
                "- [pinned|{}|{}] {} — {} ({}; id:{}){}{}",
                row.1,
                row.2,
                row.4,
                row.5,
                when(&row.6),
                row.0,
                correction_note(&corrections),
                pinned_question(&corrections)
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
        "SELECT id, source_client, memory_type, status, title, summary, updated_at, corrections_json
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
                r.get::<_, String>(7)?,
            ))
        })?
        .filter_map(Result::ok)
    {
        if seen.insert(row.0.clone()) {
            let line = format!(
                "- [{}|{}] {} ({}; id:{}){}",
                row.1,
                row.2,
                row.4,
                when(&row.6),
                row.0,
                correction_note(&parse_corrections(&row.7))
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
            "SELECT id, source_client, memory_type, status, title, summary, updated_at, corrections_json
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
                    r.get::<_, String>(7)?,
                ))
            })?
            .filter_map(Result::ok)
        {
            if seen.insert(row.0.clone()) {
                let line = format!(
                    "- [{}|{}] {}: {} ({}; id:{}){}",
                    row.1,
                    row.2,
                    row.4,
                    row.5,
                    when(&row.6),
                    row.0,
                    correction_note(&parse_corrections(&row.7))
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

    let has_profile = profile.is_some();
    let count = pinned_items.len()
        + global_items.len()
        + project_items.len()
        + handoffs.len()
        + usize::from(has_profile);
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
        "# 0x1-ai-memory (Cross-Agent Briefing)\n{}\nUse `memory_get([id])` for full details or `memory_search(query)` for older context. Memories are secondary sources: verify against current code before acting on them.\n",
        generated_at_line(&now)
    );
    let mut included_ids = Vec::new();
    let mut sections = Vec::new();

    // Always render the global profile first so every session starts with it.
    sections.extend(append_profile_section(&mut buf, profile.as_deref()));

    // Render Pinned first so recent Handoff sessions never crowd out pinned preferences/decisions.
    if let Some(sec) = append_briefing_section(
        &mut buf,
        max_chars,
        ("pinned", "Pinned", "\n## Pinned\n"),
        &mut pinned_items,
        &mut included_ids,
    ) {
        sections.push(sec);
    }

    let has_other_memories = !project_items.is_empty() || !global_items.is_empty();
    let handoff_max = if has_other_memories {
        let remaining = max_chars.saturating_sub(buf.len());
        buf.len() + remaining / 2
    } else {
        max_chars
    };
    let included_handoffs = append_handoff_section(&mut buf, handoff_max, handoffs, &now);

    for (spec, candidates) in [
        (
            (
                "project",
                "Recent Project Memory",
                "\n## Recent Project Memory (All AI Clients)\n",
            ),
            &mut project_items,
        ),
        (
            ("global", "Global Preferences", "\n## Global Preferences\n"),
            &mut global_items,
        ),
    ] {
        if let Some(sec) =
            append_briefing_section(&mut buf, max_chars, spec, candidates, &mut included_ids)
        {
            sections.push(sec);
        }
    }

    let (briefing, approx_tokens) =
        if !has_profile && included_ids.is_empty() && included_handoffs.is_empty() {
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

pub(super) fn memory_timeline_locked(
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

pub(super) fn memory_lineage_locked(conn: &Connection, anchor: &Memory) -> Result<Vec<MemoryHit>> {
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

pub(super) fn vec_to_le_bytes(vec: &[f32]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(vec.len() * 4);
    for &f in vec {
        bytes.extend_from_slice(&f.to_le_bytes());
    }
    bytes
}

pub(super) fn row_to_memory(r: &rusqlite::Row<'_>) -> rusqlite::Result<Memory> {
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
        stale_at: r.get(20)?,
        stale_reason: r.get(21)?,
        created_at: r.get(14)?,
        updated_at: r.get(15)?,
        recall_count: r.get(16)?,
        last_recalled_at: r.get(17)?,
        last_recalled_clients: serde_json::from_str(&clients_json).unwrap_or_default(),
        corrections: parse_corrections(&r.get::<_, String>(19)?),
    })
}

pub(crate) fn is_stale_skip_status(status: &str) -> bool {
    matches!(status, "stale" | "deleted" | "archived" | "superseded")
}

pub(crate) fn mark_memory_stale_locked(
    conn: &Connection,
    id: &str,
    stale_at: &str,
    stale_reason: &str,
) -> Result<bool> {
    let row: Option<(i64, String)> = conn
        .query_row(
            "SELECT rowid, status FROM memories WHERE id = ?1",
            params![id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((rowid, status)) = row else {
        return Ok(false);
    };
    if is_stale_skip_status(&status) {
        return Ok(false);
    }
    let now = Utc::now().to_rfc3339();
    let clean_at = scrub_and_truncate(stale_at.trim(), 100);
    let clean_reason = scrub_and_truncate(stale_reason.trim(), 500);
    conn.execute(
        "UPDATE memories
         SET status = 'stale', stale_at = ?2, stale_reason = ?3, updated_at = ?4
         WHERE id = ?1",
        params![id, clean_at, clean_reason, now],
    )?;
    conn.execute(
        "DELETE FROM memories_vec WHERE memory_rowid = ?1",
        params![rowid],
    )?;
    conn.execute(
        "DELETE FROM memory_embeddings_meta WHERE memory_rowid = ?1",
        params![rowid],
    )?;
    forget_corrections_by_locked(conn, id, &now)?;
    Ok(true)
}

pub(crate) fn list_memory_texts_for_matching_locked(
    conn: &Connection,
) -> Result<Vec<MemoryMatchRow>> {
    let mut stmt = conn.prepare(
        "SELECT id, status, title, summary, content FROM memories ORDER BY updated_at DESC, id ASC",
    )?;
    let rows = stmt
        .query_map([], |r| {
            Ok(MemoryMatchRow {
                id: r.get(0)?,
                status: r.get(1)?,
                title: r.get(2)?,
                summary: r.get(3)?,
                content: r.get(4)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}
