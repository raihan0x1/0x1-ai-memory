//! Finding, applying and showing what a new memory makes outdated in older ones.

use super::memories::{MEMORY_SELECT, row_to_memory};
use super::{MemoryDb, get_settings_locked};
use crate::config::Settings;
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
const TRUNCATION_MARK: &str = "\n... [truncated ";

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
    /// The older memory was pinned when it was judged. The user decided on it, so it only ever
    /// gets a Correction to answer.
    pub pinned: bool,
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

/// Appended to a pinned memory's warning at session start: only the user can settle it.
pub(crate) fn pinned_question(corrections: &[MemoryCorrection]) -> &'static str {
    if corrections.is_empty() {
        return "";
    }
    " Ask the user whether it still applies, then memory_update: dismiss_correction_by = that id if yes, status archived if no."
}

/// Whether the outdated phrase is still in the memory. A long quote is stored with its middle cut
/// out, so then only its start is compared.
fn quote_present(text: &str, quote: &str) -> bool {
    let start = quote.split(TRUNCATION_MARK).next().unwrap_or(quote);
    contains_normalized(text, start)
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
            && (!text_changed || quote_present(&text, &c.quote))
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

/// Drops corrections an import brought in or left behind whose source is deleted or archived here,
/// or whose outdated phrase is no longer in the memory.
pub(super) fn drop_stale_corrections_locked(conn: &Connection, now: &str) -> Result<()> {
    let retired: HashSet<String> = conn
        .prepare("SELECT id FROM memories WHERE status IN ('deleted', 'archived', 'stale')")?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let corrected: Vec<(String, String, String)> = conn
        .prepare(
            "SELECT id, title || ' ' || summary || ' ' || content, corrections_json
             FROM memories WHERE corrections_json != '[]'",
        )?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (id, text, raw) in corrected {
        let mut kept = parse_corrections(&raw);
        let before = kept.len();
        kept.retain(|c| !retired.contains(&c.by_memory_id) && quote_present(&text, &c.quote));
        if kept.len() != before {
            conn.execute(
                "UPDATE memories SET corrections_json = ?2, corrected_at = ?3 WHERE id = ?1",
                params![id, serde_json::to_string(&kept)?, now],
            )?;
        }
    }
    Ok(())
}

/// When the source of a correction was created. Unknown sources count as oldest.
fn source_created_at(conn: &Connection, id: &str) -> Result<String> {
    Ok(conn
        .query_row(
            "SELECT created_at FROM memories WHERE id = ?1",
            params![id],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or_default())
}

/// The older memory's corrections with this one added, or `None` when a newer memory already
/// corrected the same phrase. Order follows when each fact was saved, not when its check finished.
fn with_correction(
    conn: &Connection,
    raw: &str,
    new: &Memory,
    item: &Replacement,
    now: &str,
) -> Result<Option<Vec<MemoryCorrection>>> {
    let mut corrections = Vec::new();
    for c in parse_corrections(raw) {
        let created_at = source_created_at(conn, &c.by_memory_id)?;
        let same_phrase = normalized(&c.quote) == normalized(&item.quote);
        if same_phrase && created_at > new.created_at {
            return Ok(None);
        }
        if !same_phrase && c.by_memory_id != new.id {
            corrections.push((created_at, c));
        }
    }
    let correction = MemoryCorrection {
        quote: item.quote.clone(),
        now: item.now.clone(),
        by_memory_id: new.id.clone(),
        created_at: now.to_string(),
    };
    corrections.push((new.created_at.clone(), correction));
    // Recall shows the last one.
    corrections.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(Some(corrections.into_iter().map(|(_, c)| c).collect()))
}

// Older memories a new one may replace, or question when they are pinned. Memories edited after
// the new one was saved are never touched: the edit is the newer fact.
// ?2 = new memory id, ?3 = its created_at, ?4 = its project, ?5 = its project is private.
const NEARBY: &str = "
    m.id != ?2 AND m.status IN ('active', 'pinned') AND m.created_at < ?3 AND m.updated_at <= ?3
    AND ((m.scope = 'global' AND NOT ?5) OR (?4 IS NOT NULL AND m.project_id = ?4))
";
// A private project's text must not be copied into another project's correction, nor read from it.
const OTHER_PROJECTS: &str = "
    m.id != ?2 AND m.status = 'active' AND m.created_at < ?3 AND m.updated_at <= ?3 AND NOT ?5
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

    /// Whether these memories may still be sent as they were read: same provider, unchanged text,
    /// still in use, and allowed by their projects' current privacy.
    pub fn replacement_inputs_current(
        &self,
        settings: &Settings,
        new: &Memory,
        older: &[&Memory],
    ) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        let current = get_settings_locked(&conn)?;
        if !current.same_destination(settings) {
            return Ok(false);
        }
        let external = current.is_external_destination();
        let mut stmt = conn.prepare(
            "SELECT m.status, CASE WHEN m.project_id IS NULL THEN 'full'
                                   ELSE COALESCE(p.privacy_mode, 'paused') END
             FROM memories m LEFT JOIN projects p ON p.id = m.project_id
             WHERE m.id = ?1 AND m.title = ?2 AND m.summary = ?3 AND m.content = ?4
               AND m.project_id IS ?5",
        )?;
        let mut read = |m: &Memory| {
            stmt.query_row(
                params![m.id, m.title, m.summary, m.content, m.project_id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()
        };
        let Some((status, new_privacy)) = read(new)? else {
            return Ok(false);
        };
        let sendable = new_privacy == "full" || (new_privacy == "local_only" && !external);
        if !sendable || !matches!(status.as_str(), "active" | "pinned") {
            return Ok(false);
        }
        for old in older {
            let Some((status, privacy)) = read(old)? else {
                return Ok(false);
            };
            // Private text is only ever compared inside its own project.
            let allowed =
                old.project_id == new.project_id || (new_privacy == "full" && privacy == "full");
            if status != old.status || !allowed {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Applies the verdicts and closes the check in one transaction. Returns the older memories
    /// that changed. Anything pinned, unpinned, replaced, edited or made private in the meantime is
    /// left alone. If the new memory itself changed, nothing is applied and the check stays queued.
    pub fn apply_replacements(
        &self,
        new: &Memory,
        replacements: &[Replacement],
        now: DateTime<Utc>,
    ) -> Result<Vec<Memory>> {
        let conn = self.conn.lock().unwrap();
        let tx = conn.unchecked_transaction()?;
        let now = now.to_rfc3339();
        let new_id = new.id.as_str();
        let unchanged: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM memories
                 WHERE id = ?1 AND title = ?2 AND summary = ?3 AND content = ?4)",
            params![new_id, new.title, new.summary, new.content],
            |r| r.get(0),
        )?;
        if !unchanged {
            return Ok(Vec::new());
        }
        let mut changed = Vec::new();
        for item in replacements {
            const GUARD: &str = "id = ?1 AND status = ?3 AND EXISTS (
                SELECT 1 FROM memories n WHERE n.id = ?2 AND n.status IN ('active', 'pinned')
                  AND n.created_at > memories.created_at
                  AND n.created_at >= memories.updated_at
                  AND (n.project_id IS memories.project_id OR NOT EXISTS (
                      SELECT 1 FROM projects p WHERE p.id IN (n.project_id, memories.project_id)
                        AND p.privacy_mode != 'full')))";
            let Some((text, raw)) = tx
                .query_row(
                    &format!(
                        "SELECT title || ' ' || summary || ' ' || content, corrections_json
                         FROM memories WHERE {GUARD}"
                    ),
                    params![
                        item.old_id,
                        new_id,
                        if item.pinned { "pinned" } else { "active" }
                    ],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
                )
                .optional()?
            else {
                continue;
            };
            if !contains_normalized(&text, &item.quote) {
                continue;
            }
            if item.full && !item.pinned {
                tx.execute(
                    "UPDATE memories
                     SET status = 'superseded', superseded_by = ?2, updated_at = ?3
                     WHERE id = ?1",
                    params![item.old_id, new_id, now],
                )?;
                changed.push(item.old_id.clone());
                continue;
            }
            let Some(corrections) = with_correction(&tx, &raw, new, item, &now)? else {
                continue;
            };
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
