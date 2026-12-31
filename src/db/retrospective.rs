//! Native Memory Review report for the local Web UI (`GET /api/review`).
//! Zero external provider calls, zero Recall recording, strictly local SQLite reads.

use super::MemoryDb;
use super::memories::{MEMORY_SELECT, meaningful_prompt, row_to_memory};
use crate::hooks::strip_system_reminders;
use crate::models::Memory;
use crate::recall_gate::{PromptGateDecision, evaluate_prompt_query, extract_substantive_tokens};
use crate::scrub::{redact_secrets, scrub_and_truncate, truncate_head_tail};
use anyhow::Result;
use chrono::Utc;
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};

const MAX_PROMPTS: i64 = 500;
const MAX_CORRECTIONS: usize = 100;
const MAX_DUPLICATES: usize = 50;
const MAX_PATTERNS: usize = 20;
const MAX_FEEDBACK: usize = 10;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewMemorySummary {
    pub id: String,
    pub scope: String,
    pub project_id: Option<String>,
    pub project_name: Option<String>,
    pub source_client: String,
    pub memory_type: String,
    pub status: String,
    pub title: String,
    pub summary: String,
    pub recall_count: i64,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewCorrectionItem {
    pub memory: ReviewMemorySummary,
    pub other: ReviewMemorySummary,
    pub quote: String,
    pub now: String,
    pub corrected_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewDuplicateItem {
    pub reason: String,
    pub project_id: Option<String>,
    pub project_name: Option<String>,
    pub memory: ReviewMemorySummary,
    pub other: ReviewMemorySummary,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewPromptExample {
    pub session_id: String,
    pub event_id: String,
    pub at: String,
    pub client: String,
    pub excerpt: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewPromptPattern {
    pub fingerprint: String,
    pub project_id: String,
    pub project_name: Option<String>,
    pub session_count: usize,
    pub suggested_title: String,
    pub examples: Vec<ReviewPromptExample>,
    pub related: Vec<ReviewMemorySummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewFeedbackItem {
    pub fingerprint: String,
    pub project_id: String,
    pub project_name: Option<String>,
    pub session_id: String,
    pub event_id: String,
    pub at: String,
    pub client: String,
    pub excerpt: String,
    pub suggested_title: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewCounts {
    pub corrections: usize,
    pub duplicates: usize,
    pub recurring_prompts: usize,
    pub feedback: usize,
    pub total_attention: usize,
    pub total_all: usize,
    pub dismissed_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewReport {
    pub project_id: Option<String>,
    pub scanned_memories: usize,
    pub scanned_prompts: usize,
    pub more_prompts: bool,
    pub counts: ReviewCounts,
    pub corrections: Vec<ReviewCorrectionItem>,
    pub duplicates: Vec<ReviewDuplicateItem>,
    pub recurring_prompts: Vec<ReviewPromptPattern>,
    pub feedback: Vec<ReviewFeedbackItem>,
}

struct Topic {
    terms: HashSet<String>,
    sessions: HashSet<String>,
    examples: Vec<ReviewPromptExample>,
}

impl Topic {
    // Compare against the newest example. Chaining weak matches can join unrelated topics.
    fn relates_to(&self, terms: &HashSet<String>) -> bool {
        let shared = self.terms.intersection(terms).count();
        shared >= 2 && 3 * shared >= 2 * self.terms.len().max(terms.len())
    }

    fn possible_feedback(&self) -> bool {
        self.sessions.len() == 1 && has_feedback_cue(&self.terms)
    }

    fn fingerprint(&self, project_id: &str) -> String {
        let mut sorted: Vec<&str> = self.terms.iter().map(String::as_str).collect();
        sorted.sort_unstable();
        sha256_prefix("pat", project_id, &sorted.join(" "))
    }
}

fn sha256_prefix(prefix: &str, project_id: &str, key: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(prefix.as_bytes());
    hasher.update(b"\0");
    hasher.update(project_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(key.as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(prefix.len() + 1 + 20);
    hex.push_str(prefix);
    hex.push('_');
    for byte in digest.iter().take(10) {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

fn terms_of(text: &str) -> HashSet<String> {
    let mut terms: HashSet<_> = extract_substantive_tokens(text).into_iter().collect();
    // Recall ignores bare git acknowledgements. In "never push" the verb is the point.
    if has_feedback_cue(&terms) {
        for word in text.split(|c: char| !c.is_alphanumeric()) {
            if word.eq_ignore_ascii_case("push") || word.eq_ignore_ascii_case("commit") {
                terms.insert(word.to_ascii_lowercase());
            }
        }
    }
    terms
}

fn has_feedback_cue(terms: &HashSet<String>) -> bool {
    [
        "always",
        "never",
        "prefer",
        "instead",
        "jangan",
        "selalu",
        "seharusnya",
        "harusnya",
        "biasakan",
    ]
    .iter()
    .any(|word| terms.contains(*word))
}

fn memory_summary(m: &Memory) -> ReviewMemorySummary {
    ReviewMemorySummary {
        id: m.id.clone(),
        scope: m.scope.clone(),
        project_id: m.project_id.clone(),
        project_name: m.project_name.clone(),
        source_client: m.source_client.clone(),
        memory_type: m.memory_type.clone(),
        status: m.status.clone(),
        title: scrub_and_truncate(&m.title, 120),
        summary: scrub_and_truncate(&m.summary, 200),
        recall_count: m.recall_count,
        updated_at: m.updated_at.clone(),
    }
}

fn suggested_title(text: &str) -> String {
    let single_line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out = String::new();
    for (count, ch) in single_line.chars().enumerate() {
        if count >= 68 {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

fn user_prompt(payload: &str) -> Option<String> {
    let raw: Value = serde_json::from_str(payload).ok()?;
    let text = redact_secrets(raw.get("prompt")?.as_str()?);
    let clean = meaningful_prompt(&strip_system_reminders(&text).replace("[PRIVATE]", ""))?;
    let lower = clean.to_ascii_lowercase();
    if lower.starts_with("<task-notification>")
        || lower.starts_with("do not call any tools and do not continue the task")
        || lower.starts_with("read the task brief at ")
        || (lower.starts_with("you are working ") && lower.contains("orca session id"))
    {
        return None;
    }
    match evaluate_prompt_query(&clean) {
        PromptGateDecision::Allow(_) => Some(clean),
        _ => None,
    }
}

fn load_active_memories_locked(conn: &Connection) -> Result<Vec<Memory>> {
    let mut stmt = conn.prepare(&format!(
        "{MEMORY_SELECT} WHERE m.status IN ('active', 'pinned')
         ORDER BY m.status = 'pinned' DESC, m.updated_at DESC, m.id DESC"
    ))?;
    let rows = stmt
        .query_map([], row_to_memory)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

fn load_project_names_locked(conn: &Connection) -> Result<HashMap<String, String>> {
    let mut stmt = conn.prepare("SELECT id, name FROM projects")?;
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .collect::<rusqlite::Result<HashMap<_, _>>>()?;
    Ok(rows)
}

fn load_dismissals_locked(conn: &Connection, project_id: Option<&str>) -> Result<HashSet<String>> {
    let mut out = HashSet::new();
    if let Some(pid) = project_id {
        let mut stmt =
            conn.prepare("SELECT fingerprint FROM review_dismissals WHERE project_id = ?1")?;
        for fp in stmt.query_map([pid], |r| r.get::<_, String>(0))? {
            out.insert(fp?);
        }
    } else {
        let mut stmt = conn.prepare("SELECT fingerprint FROM review_dismissals")?;
        for fp in stmt.query_map([], |r| r.get::<_, String>(0))? {
            out.insert(fp?);
        }
    }
    Ok(out)
}

fn correction_in_scope(m: &Memory, other: &Memory, project_id: Option<&str>) -> bool {
    let Some(pid) = project_id else {
        return true;
    };
    if m.project_id.as_deref() == Some(pid) {
        return true;
    }
    m.scope == "global" && other.project_id.as_deref() == Some(pid)
}

fn collect_corrections(
    notes: &[Memory],
    project_id: Option<&str>,
) -> (Vec<ReviewCorrectionItem>, usize) {
    let by_id: HashMap<&str, &Memory> = notes.iter().map(|m| (m.id.as_str(), m)).collect();
    let mut seen: HashSet<(&str, &str)> = HashSet::new();
    let mut items = Vec::new();
    for m in notes {
        for c in m.corrections.iter().rev() {
            let Some(&other) = by_id.get(c.by_memory_id.as_str()) else {
                continue;
            };
            if !correction_in_scope(m, other, project_id)
                || !seen.insert((m.id.as_str(), other.id.as_str()))
            {
                continue;
            }
            items.push(ReviewCorrectionItem {
                memory: memory_summary(m),
                other: memory_summary(other),
                quote: scrub_and_truncate(&c.quote, 200),
                now: scrub_and_truncate(&c.now, 200),
                corrected_at: c.created_at.clone(),
            });
        }
    }
    items.sort_by(|a, b| {
        (b.memory.status == "pinned")
            .cmp(&(a.memory.status == "pinned"))
            .then_with(|| b.corrected_at.cmp(&a.corrected_at))
    });
    let total = items.len();
    items.truncate(MAX_CORRECTIONS);
    (items, total)
}

fn collect_duplicates(
    notes: &[Memory],
    project_id: Option<&str>,
) -> (Vec<ReviewDuplicateItem>, usize) {
    let mut texts: HashMap<(&str, Option<&str>, &str, &str), &Memory> = HashMap::new();
    let mut titles: HashMap<(&str, Option<&str>, String), &Memory> = HashMap::new();
    let mut seen: HashSet<(&str, &str)> = HashSet::new();
    let mut items = Vec::new();

    for m in notes {
        if let Some(pid) = project_id
            && m.project_id.as_deref() != Some(pid)
        {
            continue;
        }
        let bucket = (m.scope.as_str(), m.project_id.as_deref());
        let body_key = (bucket.0, bucket.1, m.summary.trim(), m.content.trim());
        let anchor_text = *texts.entry(body_key).or_insert(m);
        if !body_key.3.is_empty() && anchor_text.id != m.id {
            push_dup(&mut items, &mut seen, "matching_text", anchor_text, m);
        }
        let title_norm = m.title.trim().to_lowercase();
        if !title_norm.is_empty() {
            let anchor_title = *titles.entry((bucket.0, bucket.1, title_norm)).or_insert(m);
            if anchor_title.id != m.id {
                push_dup(&mut items, &mut seen, "same_title", anchor_title, m);
            }
        }
    }
    items.sort_by(|a, b| {
        (b.reason == "matching_text")
            .cmp(&(a.reason == "matching_text"))
            .then_with(|| b.memory.updated_at.cmp(&a.memory.updated_at))
    });
    let total = items.len();
    items.truncate(MAX_DUPLICATES);
    (items, total)
}

fn push_dup<'a>(
    items: &mut Vec<ReviewDuplicateItem>,
    seen: &mut HashSet<(&'a str, &'a str)>,
    reason: &str,
    anchor: &'a Memory,
    other: &'a Memory,
) {
    let pair = if anchor.id <= other.id {
        (anchor.id.as_str(), other.id.as_str())
    } else {
        (other.id.as_str(), anchor.id.as_str())
    };
    if !seen.insert(pair) {
        return;
    }
    items.push(ReviewDuplicateItem {
        reason: reason.into(),
        project_id: anchor.project_id.clone(),
        project_name: anchor.project_name.clone(),
        memory: memory_summary(anchor),
        other: memory_summary(other),
    });
}

fn build_known_texts(notes: &[Memory]) -> HashMap<String, HashSet<String>> {
    let mut map: HashMap<String, HashSet<String>> = HashMap::new();
    for m in notes {
        if !m.corrections.is_empty() {
            continue;
        }
        let Some(pid) = m.project_id.as_deref() else {
            continue;
        };
        let entry = map.entry(pid.to_string()).or_default();
        for text in [m.title.trim(), m.summary.trim(), m.content.trim()] {
            if !text.is_empty() {
                entry.insert(text.split_whitespace().collect::<Vec<_>>().join(" "));
            }
        }
    }
    map
}

struct PromptRow {
    event_id: String,
    session_id: String,
    project_id: String,
    created_at: String,
    client: String,
    payload: String,
}

fn fetch_prompt_rows_locked(
    conn: &Connection,
    project_id: Option<&str>,
) -> Result<(Vec<PromptRow>, bool)> {
    let map_row = |r: &rusqlite::Row<'_>| -> rusqlite::Result<PromptRow> {
        Ok(PromptRow {
            event_id: r.get(0)?,
            session_id: r.get(1)?,
            project_id: r.get(2)?,
            created_at: r.get(3)?,
            client: r.get(4)?,
            payload: r.get(5)?,
        })
    };
    let mut rows = if let Some(pid) = project_id {
        let mut stmt = conn.prepare(
            "SELECT r.id, r.session_id, r.project_id, r.created_at, r.source_client, r.payload_json
             FROM raw_events r JOIN sessions s ON s.id = r.session_id
             WHERE r.project_id = ?1 AND s.project_id = ?1
               AND r.event_type = 'prompt' AND r.state != 'discarded'
             ORDER BY r.created_at DESC, r.id DESC LIMIT ?2",
        )?;
        stmt.query_map(params![pid, MAX_PROMPTS + 1], map_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?
    } else {
        let mut stmt = conn.prepare(
            "SELECT r.id, r.session_id, r.project_id, r.created_at, r.source_client, r.payload_json
             FROM raw_events r JOIN sessions s ON s.id = r.session_id
             WHERE r.project_id = s.project_id
               AND r.event_type = 'prompt' AND r.state != 'discarded'
             ORDER BY r.created_at DESC, r.id DESC LIMIT ?1",
        )?;
        stmt.query_map(params![MAX_PROMPTS + 1], map_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    let more = rows.len() as i64 > MAX_PROMPTS;
    rows.truncate(MAX_PROMPTS as usize);
    Ok((rows, more))
}

fn cluster_prompts(
    rows: Vec<PromptRow>,
    known: &HashMap<String, HashSet<String>>,
) -> HashMap<String, Vec<Topic>> {
    let mut by_project: HashMap<String, Vec<Topic>> = HashMap::new();
    for row in rows {
        let Some(prompt) = user_prompt(&row.payload) else {
            continue;
        };
        if known
            .get(&row.project_id)
            .is_some_and(|set| set.contains(prompt.as_str()))
        {
            continue;
        }
        let terms = terms_of(&prompt);
        if terms.len() < 2 {
            continue;
        }
        let topics = by_project.entry(row.project_id).or_default();
        let idx = match topics.iter().position(|t| t.relates_to(&terms)) {
            Some(i) => i,
            None => {
                topics.push(Topic {
                    terms,
                    sessions: HashSet::new(),
                    examples: Vec::new(),
                });
                topics.len() - 1
            }
        };
        let topic = &mut topics[idx];
        if topic.sessions.insert(row.session_id.clone()) && topic.examples.len() < 3 {
            topic.examples.push(ReviewPromptExample {
                session_id: row.session_id,
                event_id: row.event_id,
                at: row.created_at,
                client: row.client,
                excerpt: truncate_head_tail(&prompt, 220),
            });
        }
    }
    by_project
}

fn related_memories(topic: &Topic, project_id: &str, notes: &[Memory]) -> Vec<ReviewMemorySummary> {
    notes
        .iter()
        .filter(|m| m.project_id.as_deref() == Some(project_id))
        .filter(|m| {
            topic.relates_to(&terms_of(&m.title)) || topic.relates_to(&terms_of(&m.summary))
        })
        .take(2)
        .map(memory_summary)
        .collect()
}

struct PromptSections {
    patterns: Vec<ReviewPromptPattern>,
    patterns_total: usize,
    feedback: Vec<ReviewFeedbackItem>,
}

fn topic_to_pattern(
    topic: Topic,
    pid: &str,
    pname: Option<String>,
    notes: &[Memory],
    dismissed: &HashSet<String>,
) -> Option<ReviewPromptPattern> {
    let fp = topic.fingerprint(pid);
    if dismissed.contains(&fp) {
        return None;
    }
    let title = topic
        .examples
        .first()
        .map(|e| suggested_title(&e.excerpt))
        .unwrap_or_default();
    let related = related_memories(&topic, pid, notes);
    Some(ReviewPromptPattern {
        fingerprint: fp,
        project_id: pid.to_string(),
        project_name: pname,
        session_count: topic.sessions.len(),
        suggested_title: title,
        examples: topic.examples,
        related,
    })
}

fn topic_to_feedback(
    topic: Topic,
    pid: &str,
    pname: Option<String>,
    dismissed: &HashSet<String>,
    seen_fb_sessions: &mut HashSet<(String, String)>,
) -> Option<ReviewFeedbackItem> {
    let ex = topic.examples.into_iter().next()?;
    let fp = sha256_prefix("fb", pid, &ex.event_id);
    if dismissed.contains(&fp) || !seen_fb_sessions.insert((pid.to_string(), ex.session_id.clone()))
    {
        return None;
    }
    let title = suggested_title(&ex.excerpt);
    Some(ReviewFeedbackItem {
        fingerprint: fp,
        project_id: pid.to_string(),
        project_name: pname,
        session_id: ex.session_id,
        event_id: ex.event_id,
        at: ex.at,
        client: ex.client,
        excerpt: ex.excerpt,
        suggested_title: title,
    })
}

fn build_prompt_sections(
    by_project: HashMap<String, Vec<Topic>>,
    notes: &[Memory],
    project_names: &HashMap<String, String>,
    dismissed: &HashSet<String>,
) -> PromptSections {
    let mut patterns = Vec::new();
    let mut feedback = Vec::new();
    let mut seen_fb_sessions: HashSet<(String, String)> = HashSet::new();

    for (pid, topics) in by_project {
        let pname = project_names.get(&pid).cloned();
        for topic in topics {
            if topic.sessions.len() >= 2 {
                if let Some(p) = topic_to_pattern(topic, &pid, pname.clone(), notes, dismissed) {
                    patterns.push(p);
                }
            } else if topic.possible_feedback()
                && let Some(fb) =
                    topic_to_feedback(topic, &pid, pname.clone(), dismissed, &mut seen_fb_sessions)
            {
                feedback.push(fb);
            }
        }
    }

    patterns.sort_by_key(|p| Reverse((p.session_count, p.examples.first().map(|e| e.at.clone()))));
    feedback.sort_by(|a, b| b.at.cmp(&a.at));
    let patterns_total = patterns.len();
    patterns.truncate(MAX_PATTERNS);
    feedback.truncate(MAX_FEEDBACK);

    PromptSections {
        patterns,
        patterns_total,
        feedback,
    }
}

impl MemoryDb {
    /// Build the local Memory Review report (corrections, duplicates, recurring prompts, one-off feedback).
    pub fn review_report(&self, project_id: Option<&str>) -> Result<ReviewReport> {
        let project_filter = project_id.map(str::trim).filter(|s| !s.is_empty());
        let conn = self.conn.lock().unwrap();
        let notes = load_active_memories_locked(&conn)?;
        let project_names = load_project_names_locked(&conn)?;
        let dismissed = load_dismissals_locked(&conn, project_filter)?;
        let (prompt_rows, more_prompts) = fetch_prompt_rows_locked(&conn, project_filter)?;
        drop(conn);

        let scanned_prompts = prompt_rows.len();
        let scanned_memories = match project_filter {
            None => notes.len(),
            Some(pid) => notes
                .iter()
                .filter(|m| m.project_id.as_deref() == Some(pid))
                .count(),
        };

        let (corrections, corrections_total) = collect_corrections(&notes, project_filter);
        let (duplicates, duplicates_total) = collect_duplicates(&notes, project_filter);
        let known = build_known_texts(&notes);
        let clusters = cluster_prompts(prompt_rows, &known);
        let prompt_sections = build_prompt_sections(clusters, &notes, &project_names, &dismissed);

        let total_attention = corrections_total + duplicates_total;
        let total_all = total_attention + prompt_sections.patterns_total;
        let counts = ReviewCounts {
            corrections: corrections_total,
            duplicates: duplicates_total,
            recurring_prompts: prompt_sections.patterns_total,
            feedback: prompt_sections.feedback.len(),
            total_attention,
            total_all,
            dismissed_count: dismissed.len(),
        };

        Ok(ReviewReport {
            project_id: project_filter.map(str::to_string),
            scanned_memories,
            scanned_prompts,
            more_prompts,
            counts,
            corrections,
            duplicates,
            recurring_prompts: prompt_sections.patterns,
            feedback: prompt_sections.feedback,
        })
    }

    pub fn dismiss_review_item(&self, fingerprint: &str, project_id: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO review_dismissals(fingerprint, project_id, dismissed_at)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(fingerprint) DO UPDATE SET dismissed_at = excluded.dismissed_at",
            params![fingerprint, project_id, Utc::now().to_rfc3339()],
        )?;
        Ok(())
    }

    pub fn restore_review_item(&self, fingerprint: &str) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        let n = conn.execute(
            "DELETE FROM review_dismissals WHERE fingerprint = ?1",
            [fingerprint],
        )?;
        Ok(n > 0)
    }

    pub fn clear_review_dismissals(&self, project_id: Option<&str>) -> Result<usize> {
        let conn = self.conn.lock().unwrap();
        let n = if let Some(pid) = project_id.map(str::trim).filter(|s| !s.is_empty()) {
            conn.execute("DELETE FROM review_dismissals WHERE project_id = ?1", [pid])?
        } else {
            conn.execute("DELETE FROM review_dismissals", [])?
        };
        Ok(n)
    }
}
