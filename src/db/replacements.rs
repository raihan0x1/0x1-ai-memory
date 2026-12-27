//! Finding, applying and showing what a new memory makes outdated in older ones.

use super::MemoryDb;
use super::memories::{MEMORY_SELECT, row_to_memory};
use crate::models::{Memory, MemoryCorrection};
use crate::scrub::scrub_and_truncate;
use anyhow::Result;
use chrono::{DateTime, Duration, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::{HashMap, HashSet};

const MAX_CORRECTIONS: usize = 5;
const MAX_CORRECTION_CHARS: usize = 300;
const NEARBY_CANDIDATES: usize = 10;
const OTHER_PROJECT_CANDIDATES: usize = 16;
const MAX_CHECK_ATTEMPTS: i64 = 8;

/// A new memory whose effect on older memories has not been judged yet.
#[derive(Debug, Clone)]
pub struct ReplacementCheck {
    pub memory: Memory,
    pub attempts: i64,
}

/// An accepted verdict about one older memory.
#[derive(Debug, Clone)]
pub struct Replacement {
    pub old_id: String,
    /// The whole memory is replaced; otherwise only `quote` is.
    pub full: bool,
    pub quote: String,
    pub now: String,
}

fn normalized(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Whether `needle` appears in `haystack`, ignoring case and whitespace differences.
pub(crate) fn contains_normalized(haystack: &str, needle: &str) -> bool {
    let needle = normalized(needle);
    !needle.is_empty() && normalized(haystack).contains(&needle)
}

pub(super) fn parse_corrections(raw: &str) -> Vec<MemoryCorrection> {
    serde_json::from_str(raw).unwrap_or_default()
}

/// Redacts and bounds corrections before they are stored or exported. The newest are kept.
pub(super) fn clean_corrections(corrections: Vec<MemoryCorrection>) -> Vec<MemoryCorrection> {
    let excess = corrections.len().saturating_sub(MAX_CORRECTIONS);
    corrections
        .into_iter()
        .skip(excess)
        .map(|c| MemoryCorrection {
            quote: scrub_and_truncate(&c.quote, MAX_CORRECTION_CHARS),
            now: scrub_and_truncate(&c.now, MAX_CORRECTION_CHARS),
            ..c
        })
        .collect()
}

/// One-line warning appended wherever a corrected memory is recalled. Empty when there is none.
pub(crate) fn correction_note(corrections: &[MemoryCorrection]) -> String {
    let Some(latest) = corrections.last() else {
        return String::new();
    };
    let more = match corrections.len() - 1 {
        0 => String::new(),
        n => format!("; +{n} more in memory_get"),
    };
    let one_line = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
    format!(
        " ⚠ Possibly outdated: \"{}\". Newer: {} (id:{}{more})",
        one_line(&latest.quote),
        one_line(&latest.now),
        latest.by_memory_id
    )
}

/// Drops the corrections a user dismissed, and those whose outdated phrase was edited away.
pub(super) fn drop_resolved_corrections(
    mem: &mut Memory,
    dismissed_by: Option<&str>,
    text_changed: bool,
) -> bool {
    let before = mem.corrections.len();
    let text = format!("{} {} {}", mem.title, mem.summary, mem.content);
    mem.corrections.retain(|c| {
        Some(c.by_memory_id.as_str()) != dismissed_by
            && (!text_changed || contains_normalized(&text, &c.quote))
    });
    mem.corrections.len() != before
}

/// Clears a deleted memory's corrections and every correction that quoted it.
pub(super) fn forget_corrections_locked(conn: &Connection, id: &str, now: &str) -> Result<()> {
    conn.execute(
        "UPDATE memories SET corrections_json = '[]' WHERE id = ?1 AND corrections_json != '[]'",
        params![id],
    )?;
    forget_corrections_by_locked(conn, id, now)
}

/// Clears every correction that came from this memory.
pub(super) fn forget_corrections_by_locked(conn: &Connection, id: &str, now: &str) -> Result<()> {
    let quoting: Vec<(String, String)> = conn
        .prepare(
            "SELECT id, corrections_json FROM memories
             WHERE corrections_json != '[]' AND instr(corrections_json, ?1) > 0",
        )?
        .query_map(params![id], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (memory_id, raw) in quoting {
        let mut kept = parse_corrections(&raw);
        kept.retain(|c| c.by_memory_id != id);
        conn.execute(
            "UPDATE memories SET corrections_json = ?2, corrected_at = ?3 WHERE id = ?1",
            params![memory_id, serde_json::to_string(&kept)?, now],
        )?;
    }
    Ok(())
}

// Older active memories a new one may replace. Pinned memories are never touched.
// ?2 = new memory id, ?3 = its created_at, ?4 = its project, ?5 = its project is private.
const NEARBY: &str = "
    m.id != ?2 AND m.status = 'active' AND m.created_at < ?3
    AND ((m.scope = 'global' AND NOT ?5) OR (?4 IS NOT NULL AND m.project_id = ?4))
";
// A private project's text must not be copied into another project's correction, nor read from it.
const OTHER_PROJECTS: &str = "
    m.id != ?2 AND m.status = 'active' AND m.created_at < ?3 AND NOT ?5
    AND m.scope != 'global' AND m.project_id IS NOT ?4
    AND EXISTS (SELECT 1 FROM projects p WHERE p.id = m.project_id AND p.privacy_mode = 'full')
";

fn any_word_query(text: &str) -> Option<String> {
    let mut seen = HashSet::new();
    let words: Vec<String> = text
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|w| w.chars().count() >= 3)
        .map(str::to_lowercase)
        .filter(|w| seen.insert(w.clone()))
        .take(40)
        .map(|w| format!("\"{w}\""))
        .collect();
    (!words.is_empty()).then(|| words.join(" OR "))
}

fn ranked_candidates_locked(
    conn: &Connection,
    memory: &Memory,
    private: bool,
    eligible: &str,
    limit: usize,
) -> Result<Vec<String>> {
    const RRF_K: f64 = 10.0;
    let mut scores: HashMap<i64, f64> = HashMap::new();
    let mut add = |rows: Vec<i64>| {
        for (rank, rowid) in rows.into_iter().enumerate() {
            *scores.entry(rowid).or_default() += 1.0 / (RRF_K + rank as f64 + 1.0);
        }
    };
    let mut fts = conn.prepare(&format!(
        "SELECT m.rowid FROM memories_fts JOIN memories m ON m.rowid = memories_fts.rowid
         WHERE memories_fts MATCH ?1 AND {eligible}
         ORDER BY bm25(memories_fts, 6.0, 3.0, 1.0, 3.0, 2.0) LIMIT 120"
    ))?;
    for text in [
        memory.tags.join(" "),
        format!("{} {}", memory.title, memory.summary),
    ] {
        if let Some(query) = any_word_query(&text) {
            let rows = fts
                .query_map(
                    params![
                        query,
                        memory.id,
                        memory.created_at,
                        memory.project_id,
                        private
                    ],
                    |r| r.get(0),
                )?
                .collect::<rusqlite::Result<_>>()?;
            add(rows);
        }
    }
    let vector: Option<(Vec<u8>, String)> = conn
        .query_row(
            "SELECT v.embedding, em.model_sig FROM memories m
             JOIN memories_vec v ON v.memory_rowid = m.rowid
             JOIN memory_embeddings_meta em ON em.memory_rowid = m.rowid
             WHERE m.id = ?1",
            params![memory.id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    if let Some((embedding, model_sig)) = vector {
        let rows = conn
            .prepare(&format!(
                "SELECT memory_rowid FROM memories_vec
                 WHERE embedding MATCH ?1 AND k = 120 AND memory_rowid IN (
                     SELECT m.rowid FROM memories m
                     JOIN memory_embeddings_meta em ON em.memory_rowid = m.rowid
                     WHERE em.model_sig = ?6 AND {eligible}
                 )
                 ORDER BY distance ASC"
            ))?
            .query_map(
                params![
                    embedding,
                    memory.id,
                    memory.created_at,
                    memory.project_id,
                    private,
                    model_sig
                ],
                |r| r.get(0),
            )?
            .collect::<rusqlite::Result<_>>()?;
        add(rows);
    }
    let mut ranked: Vec<(i64, f64)> = scores.into_iter().collect();
    ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| b.0.cmp(&a.0)));
    let mut by_rowid = conn.prepare("SELECT id FROM memories WHERE rowid = ?1")?;
    ranked
        .into_iter()
        .take(limit)
        .map(|(rowid, _)| Ok(by_rowid.query_row(params![rowid], |r| r.get(0))?))
        .collect()
}

impl MemoryDb {
    /// Oldest due checks first. Skips memories whose project may not be sent to the provider;
    /// they stay queued until that changes.
    pub fn due_replacement_checks(
        &self,
        external_provider: bool,
        now: DateTime<Utc>,
        limit: usize,
    ) -> Result<Vec<ReplacementCheck>> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "DELETE FROM replacement_checks WHERE NOT EXISTS (
                 SELECT 1 FROM memories m
                 WHERE m.id = memory_id AND m.status IN ('active', 'pinned'))",
            [],
        )?;
        let due: Vec<(String, i64)> = conn
            .prepare(
                "SELECT c.memory_id, c.attempts FROM replacement_checks c
                 JOIN memories m ON m.id = c.memory_id
                 LEFT JOIN projects p ON p.id = m.project_id
                 WHERE (c.next_attempt_at IS NULL OR c.next_attempt_at <= ?1)
                   AND (m.project_id IS NULL OR p.privacy_mode = 'full'
                        OR (NOT ?2 AND p.privacy_mode = 'local_only'))
                 ORDER BY c.created_at, c.memory_id LIMIT ?3",
            )?
            .query_map(
                params![now.to_rfc3339(), external_provider, limit as i64],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?
            .collect::<rusqlite::Result<_>>()?;
        let mut stmt = conn.prepare(&format!("{MEMORY_SELECT} WHERE m.id = ?1"))?;
        due.into_iter()
            .map(|(id, attempts)| {
                Ok(ReplacementCheck {
                    memory: stmt.query_row(params![id], row_to_memory)?,
                    attempts,
                })
            })
            .collect()
    }

    /// Older memories similar enough to `memory` to be judged: its own project and global ones
    /// first, then other projects.
    pub fn replacement_candidates(&self, memory: &Memory) -> Result<Vec<Memory>> {
        let conn = self.conn.lock().unwrap();
        let private = match memory.project_id.as_deref() {
            None => false,
            Some(pid) => conn
                .query_row(
                    "SELECT privacy_mode FROM projects WHERE id = ?1",
                    params![pid],
                    |r| r.get::<_, String>(0),
                )
                .optional()?
                .is_none_or(|mode| mode != "full"),
        };
        let mut ids = ranked_candidates_locked(&conn, memory, private, NEARBY, NEARBY_CANDIDATES)?;
        ids.extend(ranked_candidates_locked(
            &conn,
            memory,
            private,
            OTHER_PROJECTS,
            OTHER_PROJECT_CANDIDATES,
        )?);
        let mut stmt = conn.prepare(&format!("{MEMORY_SELECT} WHERE m.id = ?1"))?;
        ids.iter()
            .map(|id| Ok(stmt.query_row(params![id], row_to_memory)?))
            .collect()
    }

    /// Applies the verdicts and closes the check in one transaction. Returns the older memories
    /// that changed. Anything pinned, already replaced or newer in the meantime is left alone.
    pub fn apply_replacements(
        &self,
        new_id: &str,
        replacements: &[Replacement],
        now: DateTime<Utc>,
    ) -> Result<Vec<Memory>> {
        let conn = self.conn.lock().unwrap();
        let tx = conn.unchecked_transaction()?;
        let now = now.to_rfc3339();
        let mut changed = Vec::new();
        for item in replacements {
            const GUARD: &str = "id = ?1 AND status = 'active' AND EXISTS (
                SELECT 1 FROM memories n WHERE n.id = ?2 AND n.status IN ('active', 'pinned')
                  AND n.created_at > memories.created_at)";
            if item.full {
                let updated = tx.execute(
                    &format!(
                        "UPDATE memories
                         SET status = 'superseded', superseded_by = ?2, updated_at = ?3
                         WHERE {GUARD}"
                    ),
                    params![item.old_id, new_id, now],
                )?;
                if updated == 1 {
                    changed.push(item.old_id.clone());
                }
                continue;
            }
            let Some(raw) = tx
                .query_row(
                    &format!("SELECT corrections_json FROM memories WHERE {GUARD}"),
                    params![item.old_id, new_id],
                    |r| r.get::<_, String>(0),
                )
                .optional()?
            else {
                continue;
            };
            let mut corrections = parse_corrections(&raw);
            // The newest fact wins: a second change to the same phrase replaces the first.
            corrections.retain(|c| {
                c.by_memory_id != new_id && normalized(&c.quote) != normalized(&item.quote)
            });
            corrections.push(MemoryCorrection {
                quote: item.quote.clone(),
                now: item.now.clone(),
                by_memory_id: new_id.to_string(),
                created_at: now.clone(),
            });
            // `updated_at` stays: an outdated memory must not start ranking as a recent one.
            tx.execute(
                "UPDATE memories SET corrections_json = ?2, corrected_at = ?3 WHERE id = ?1",
                params![
                    item.old_id,
                    serde_json::to_string(&clean_corrections(corrections))?,
                    now
                ],
            )?;
            changed.push(item.old_id.clone());
        }
        tx.execute(
            "DELETE FROM replacement_checks WHERE memory_id = ?1",
            params![new_id],
        )?;
        tx.commit()?;
        let mut stmt = conn.prepare(&format!("{MEMORY_SELECT} WHERE m.id = ?1"))?;
        changed
            .iter()
            .map(|id| Ok(stmt.query_row(params![id], row_to_memory)?))
            .collect()
    }

    /// Schedules a retry (5 minutes, doubling, about 11 hours in total). Returns `false` once the
    /// attempts ran out and the check was dropped; the new memory itself is unaffected.
    pub fn retry_replacement_check(
        &self,
        check: &ReplacementCheck,
        now: DateTime<Utc>,
    ) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        let attempts = check.attempts + 1;
        if attempts >= MAX_CHECK_ATTEMPTS {
            conn.execute(
                "DELETE FROM replacement_checks WHERE memory_id = ?1",
                params![check.memory.id],
            )?;
            return Ok(false);
        }
        let next = now + Duration::minutes(5 << check.attempts);
        conn.execute(
            "UPDATE replacement_checks SET attempts = ?2, next_attempt_at = ?3 WHERE memory_id = ?1",
            params![check.memory.id, attempts, next.to_rfc3339()],
        )?;
        Ok(true)
    }
}
