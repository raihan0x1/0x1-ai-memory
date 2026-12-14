use super::MemoryDb;
use super::fallback_embedding_signature_locked;
use super::memories::{
    GRAPH_NODE_SELECT, GraphNodeRecord, MEMORY_HIT_SELECT, row_to_graph_record, row_to_memory_hit,
    vec_to_le_bytes,
};
use crate::config::EMBEDDING_DIM;
use crate::embed::EmbeddingVector;
use crate::models::*;
use anyhow::Result;
use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::{HashMap, HashSet};

impl MemoryDb {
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

    pub(super) fn ranked_memory_matches(
        conn: &Connection,
        filter: &SearchFilter,
        query: &str,
        query_embedding: Option<(&[f32], Option<&str>)>,
    ) -> Result<Vec<GraphNodeRecord>> {
        const FTS_RRF_K: f64 = 10.0;
        const KNN_RRF_K: f64 = 12.0;
        const KNN_WEIGHT: f64 = 1.35;
        const KNN_CANDIDATE_K: usize = 120;
        let include_inactive = filter.include_inactive.unwrap_or(false);
        let want_explain = filter.explain.unwrap_or(false);
        let mut rrf_scores: HashMap<i64, f64> = HashMap::new();
        let mut explain_map: HashMap<i64, SearchExplain> = HashMap::new();
        let mut fts_rowids: Vec<i64> = Vec::new();

        // 1. FTS5 BM25 pass (weighted across title, summary, content, tags_json, files_json)
        if let Some(fts_query) = sanitize_fts_query(query) {
            let mut stmt = conn.prepare(&format!(
                "SELECT m.rowid FROM memories_fts
                     JOIN memories m ON m.rowid = memories_fts.rowid
                     WHERE memories_fts MATCH ?1 AND {MEMORY_FILTER_PREDICATE}
                     ORDER BY bm25(memories_fts, 6.0, 3.0, 1.0, 3.0, 2.0) LIMIT 60"
            ))?;
            let rows = stmt
                .query_map(
                    memory_filter_params(fts_query, filter, include_inactive),
                    |r| r.get::<_, i64>(0),
                )?
                .filter_map(Result::ok);
            for (rank, rowid) in rows.enumerate() {
                *rrf_scores.entry(rowid).or_insert(0.0) += 1.0 / (FTS_RRF_K + (rank as f64) + 1.0);
                fts_rowids.push(rowid);
                if want_explain {
                    explain_map.entry(rowid).or_default().fts_rank = Some(rank + 1);
                }
            }
        }

        // 1b. FTS5 trigram pass for substring paths, filenames, and camelCase/snake_case symbols
        run_trigram_fts_pass(
            conn,
            filter,
            query,
            include_inactive,
            want_explain,
            &mut rrf_scores,
            &mut explain_map,
            &mut fts_rowids,
        )?;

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
                     WHERE embedding MATCH ?1 AND k = {KNN_CANDIDATE_K}
                       AND memory_rowid IN (
                           SELECT m.rowid FROM memories m
                           JOIN memory_embeddings_meta em ON em.memory_rowid = m.rowid
                           WHERE em.model_sig = ?11 AND {MEMORY_FILTER_PREDICATE}
                       )
                     ORDER BY distance ASC"
            ))?;
            let mut knn_seen: HashSet<i64> = HashSet::new();
            let mut knn_len = 0usize;
            let mut best_dist_opt: Option<f64> = None;
            if let Ok(rows) = stmt.query_map(
                memory_filter_params_with_sig(bytes, filter, include_inactive, &sig),
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, f64>(1)?)),
            ) {
                let knn_rows: Vec<(i64, f64)> = rows.filter_map(Result::ok).collect();
                knn_len = knn_rows.len();
                best_dist_opt = knn_rows.first().map(|&(_, d)| d);
                if let Some(best_dist) = best_dist_opt
                    && best_dist < 0.85
                {
                    let max_dist = (best_dist + 0.22).min(0.85);
                    for (rank, (rowid, distance)) in knn_rows.into_iter().enumerate() {
                        if distance < 0.85 && distance <= max_dist {
                            knn_seen.insert(rowid);
                            let sim_mult = (1.0 - 0.5 * distance).clamp(0.2, 1.0);
                            *rrf_scores.entry(rowid).or_insert(0.0) +=
                                (KNN_WEIGHT * sim_mult) / (KNN_RRF_K + (rank as f64) + 1.0);
                            if want_explain {
                                let exp = explain_map.entry(rowid).or_default();
                                exp.knn_rank = Some(rank + 1);
                                exp.knn_distance = Some(distance);
                                exp.model_sig = Some(sig.clone());
                            }
                        }
                    }
                }
            }

            // Rescore FTS candidates that fell outside KNN top-K so strong lexical hits
            // keep their true cosine distance and avoid the top-K cliff.
            let missing_fts: Vec<i64> = fts_rowids
                .iter()
                .copied()
                .filter(|rw| !knn_seen.contains(rw))
                .collect();
            if !missing_fts.is_empty() {
                let placeholders = std::iter::repeat_n("?", missing_fts.len())
                    .collect::<Vec<_>>()
                    .join(", ");
                let sql = format!(
                    "SELECT v.memory_rowid, v.embedding
                     FROM memories_vec v
                     JOIN memory_embeddings_meta em ON em.memory_rowid = v.memory_rowid
                     WHERE em.model_sig = ?1 AND v.memory_rowid IN ({placeholders})"
                );
                let params_iter = std::iter::once(rusqlite::types::Value::from(sig.clone()))
                    .chain(missing_fts.into_iter().map(rusqlite::types::Value::from));
                if let Ok(mut rescore_stmt) = conn.prepare(&sql)
                    && let Ok(rows) = rescore_stmt
                        .query_map(rusqlite::params_from_iter(params_iter), |row| {
                            Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?))
                        })
                {
                    for (rowid, bytes) in rows.filter_map(Result::ok) {
                        if bytes.len() != EMBEDDING_DIM * 4 {
                            continue;
                        }
                        let stored: Vec<f32> = bytes
                            .as_chunks::<4>()
                            .0
                            .iter()
                            .map(|c| f32::from_le_bytes(*c))
                            .collect();
                        let distance =
                            (1.0 - super::graph::cosine_similarity(vec, &stored)).clamp(0.0, 2.0);
                        if want_explain {
                            let exp = explain_map.entry(rowid).or_default();
                            exp.knn_distance = Some(distance);
                            exp.model_sig = Some(sig.clone());
                        }
                        if let Some(best_dist) = best_dist_opt
                            && best_dist < 0.85
                            && distance < 0.85
                            && distance <= (best_dist + 0.22).min(0.85)
                        {
                            let sim_mult = (1.0 - 0.5 * distance).clamp(0.2, 1.0);
                            *rrf_scores.entry(rowid).or_insert(0.0) +=
                                (KNN_WEIGHT * sim_mult) / (KNN_RRF_K + (knn_len as f64) + 1.0);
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
                *rrf_scores.entry(rowid).or_insert(0.0) += 0.5 / (FTS_RRF_K + (rank as f64) + 1.0);
                if want_explain {
                    explain_map.entry(rowid).or_default().like_rank = Some(rank + 1);
                }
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

            let pin_boost = if hit.status == "pinned" { 0.015 } else { 0.0 };
            hit.score += pin_boost;
            let recency_boost =
                if let Ok(ts) = chrono::DateTime::parse_from_rfc3339(&hit.updated_at) {
                    let age_days =
                        (Utc::now() - ts.with_timezone(&Utc)).num_hours().max(0) as f64 / 24.0;
                    0.005 * (-age_days / 30.0).exp()
                } else {
                    0.0
                };
            hit.score += recency_boost;
            if want_explain {
                let mut exp = explain_map.remove(&rowid).unwrap_or_default();
                exp.pin_boost = pin_boost;
                exp.recency_boost = recency_boost;
                hit.explain = Some(exp);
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

    /// Returns the ID of an active/pinned memory in the same scope (and project for `project` scope)
    /// whose vector cosine distance to `query_embedding` is `<= max_distance` under the same `model_sig`.
    pub fn find_semantic_duplicate(
        &self,
        scope: &str,
        project_id: Option<&str>,
        query_embedding: &EmbeddingVector,
        max_distance: f64,
    ) -> Result<Option<String>> {
        if query_embedding.values.len() != EMBEDDING_DIM
            || (scope != "global" && project_id.is_none())
        {
            return Ok(None);
        }
        let bytes = vec_to_le_bytes(&query_embedding.values);
        let conn = self.conn.lock().unwrap();
        let hit: Option<(i64, f64)> = conn
            .query_row(
                "SELECT memory_rowid, distance FROM memories_vec
                 WHERE embedding MATCH ?1 AND k = 1
                   AND memory_rowid IN (
                       SELECT m.rowid FROM memories m
                       JOIN memory_embeddings_meta em ON em.memory_rowid = m.rowid
                       WHERE em.model_sig = ?2
                         AND m.status IN ('active', 'pinned')
                         AND m.scope = ?3
                         AND (?3 = 'global' OR m.project_id = ?4)
                   )
                 ORDER BY distance ASC",
                params![bytes, &query_embedding.model_sig, scope, project_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((rowid, distance)) = hit else {
            return Ok(None);
        };
        if distance > max_distance {
            return Ok(None);
        }
        let id = conn
            .query_row(
                "SELECT id FROM memories WHERE rowid = ?1",
                params![rowid],
                |r| r.get::<_, String>(0),
            )
            .optional()?;
        Ok(id)
    }
}

pub(super) fn recent_memory_order(filter: &SearchFilter) -> &'static str {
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

pub(super) fn count_filtered_memories_locked(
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
pub(super) const MEMORY_FILTER_PREDICATE: &str = "
    m.status != 'deleted'
    AND (?2 OR m.status IN ('active', 'pinned'))
    AND (
        ?3 IS NULL
        OR m.project_id = ?3
        OR m.scope = 'global'
        OR (?10 IS NOT NULL AND EXISTS (
            SELECT 1 FROM json_each(?10) WHERE value = m.project_id
        ))
    )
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
    extra_projects_json: Option<String>,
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
        extra_projects_json: (!filter.extra_project_ids.is_empty())
            .then(|| serde_json::to_string(&filter.extra_project_ids).ok())
            .flatten(),
    }
}

pub(super) fn memory_filter_params<'a>(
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
        f.extra_projects_json,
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
        f.extra_projects_json,
        model_sig,
    )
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
    "instead",
    "ok",
    "okay",
    "yes",
    "yeah",
    "yep",
    "nope",
    "please",
    "pls",
    "thanks",
    "thank",
    "hi",
    "hello",
    "hey",
    "sure",
    "nice",
    "great",
    "good",
    "fine",
    "cleanly",
    "let",
    "lets",
    "go",
    "now",
    "here",
    "there",
    // Indonesian function words & conversational fillers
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
    "oke",
    "siap",
    "gas",
    "halo",
    "hai",
    "tolong",
    "makasih",
    "terima",
    "kasih",
    "banyak",
    "lanjut",
    "lanjutkan",
    "langsung",
    "berarti",
    "sekalian",
    "buatkan",
    "bikin",
    "bikinin",
    "lah",
    "nih",
    "tuh",
    "banget",
    "semuanya",
    "bantu",
    "coba",
    "cek",
    "lihat",
    "hari",
    "kabar",
];

fn is_fts_stopword(tok: &str) -> bool {
    let low = tok.to_ascii_lowercase();
    FTS_STOPWORDS.contains(&low.as_str())
}

/// Returns `true` when `raw` contains at least one non-stopword alphanumeric/underscore token.
pub(crate) fn has_meaningful_fts_tokens(raw: &str) -> bool {
    raw.split(|c: char| !c.is_alphanumeric() && c != '_')
        .any(|t| !t.is_empty() && !is_fts_stopword(t))
}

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
        .filter(|t| !is_fts_stopword(t))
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

#[allow(clippy::too_many_arguments)]
fn run_trigram_fts_pass(
    conn: &Connection,
    filter: &SearchFilter,
    query: &str,
    include_inactive: bool,
    want_explain: bool,
    rrf_scores: &mut HashMap<i64, f64>,
    explain_map: &mut HashMap<i64, SearchExplain>,
    fts_rowids: &mut Vec<i64>,
) -> Result<()> {
    const TRIGRAM_RRF_K: f64 = 15.0;
    const TRIGRAM_WEIGHT: f64 = 0.75;
    // When word-level FTS already matched, restrict trigram to path/code-shaped tokens so plain
    // words like "port" or "log" do not pull in unrelated substrings ("import", "catalog").
    let code_tokens_only = !fts_rowids.is_empty();
    let Some(trigram_query) = sanitize_trigram_query(query, code_tokens_only) else {
        return Ok(());
    };
    let mut stmt = conn.prepare(&format!(
        "SELECT m.rowid FROM memories_fts_trigram
             JOIN memories m ON m.rowid = memories_fts_trigram.rowid
             WHERE memories_fts_trigram MATCH ?1 AND {MEMORY_FILTER_PREDICATE}
             ORDER BY bm25(memories_fts_trigram, 4.0, 2.5, 3.0) LIMIT 40"
    ))?;
    let rows = stmt
        .query_map(
            memory_filter_params(trigram_query, filter, include_inactive),
            |r| r.get::<_, i64>(0),
        )?
        .filter_map(Result::ok);
    for (rank, rowid) in rows.enumerate() {
        if !fts_rowids.contains(&rowid) {
            *rrf_scores.entry(rowid).or_insert(0.0) +=
                TRIGRAM_WEIGHT / (TRIGRAM_RRF_K + (rank as f64) + 1.0);
            fts_rowids.push(rowid);
        }
        if want_explain {
            explain_map.entry(rowid).or_default().trigram_rank = Some(rank + 1);
        }
    }
    Ok(())
}

fn is_code_or_path_token(tok: &str) -> bool {
    let has_delimiter = tok
        .chars()
        .any(|c| matches!(c, '/' | '\\' | '.' | '_' | '-' | ':'));
    let has_inner_camel =
        tok.chars().skip(1).any(char::is_uppercase) && tok.chars().any(char::is_lowercase);
    has_delimiter || has_inner_camel
}

pub(super) fn sanitize_trigram_query(raw: &str, code_tokens_only: bool) -> Option<String> {
    let mut seen = HashSet::new();
    let mut terms: Vec<String> = Vec::new();
    for piece in raw.split_whitespace() {
        let trimmed = piece.trim_matches(|c: char| {
            matches!(
                c,
                '"' | '\'' | '`' | ',' | ';' | '(' | ')' | '[' | ']' | '{' | '}' | '?' | '!'
            )
        });
        if trimmed.chars().count() < 3 || is_fts_stopword(trimmed) {
            continue;
        }
        if code_tokens_only && !is_code_or_path_token(trimmed) {
            continue;
        }
        if seen.insert(trimmed.to_ascii_lowercase()) {
            let escaped = trimmed.replace('"', "\"\"");
            terms.push(format!("\"{escaped}\""));
            if terms.len() >= 8 {
                break;
            }
        }
    }
    (!terms.is_empty()).then(|| terms.join(" OR "))
}
