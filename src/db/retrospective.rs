//! Read-only evidence for a project retrospective. No Recall, Distillation or provider calls.
use super::memories::{MEMORY_SELECT, meaningful_prompt, row_to_memory};
use crate::hooks::strip_system_reminders;
use crate::models::Memory;
use crate::project::{is_degenerate_workspace_path, resolve_project};
use crate::recall_gate::{PromptGateDecision, evaluate_prompt_query, extract_substantive_tokens};
use crate::scrub::{redact_secrets, scrub_and_truncate, truncate_head_tail};
use anyhow::{Result, bail, ensure};
use rusqlite::{Connection, Transaction, params};
use serde::Serialize;
use serde_json::{Value, json};
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};

const MAX_PROMPTS: i64 = 500;
const MAX_FINDINGS: usize = 10;

pub struct Retrospective<'a> {
    snapshot: Transaction<'a>,
    project_id: String,
}

struct Topic {
    terms: HashSet<String>,
    sessions: HashSet<String>,
    examples: Vec<Example>,
}

#[derive(Serialize)]
struct Example {
    session_id: String,
    event_id: String,
    at: String,
    client: String,
    excerpt: String,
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

fn evidence(m: &Memory) -> Value {
    json!({
        "id": m.id, "status": m.status, "updated_at": m.updated_at, "recalls": m.recall_count,
        "possibly_outdated": !m.corrections.is_empty(),
        "title": scrub_and_truncate(&m.title, 100), "summary": scrub_and_truncate(&m.summary, 160)
    })
}

fn pair_evidence(reason: &str, memory: &Memory, other: &Memory) -> Value {
    let mut pair = json!({"reason": reason, "memory": evidence(memory), "other": evidence(other)});
    if reason == "correction"
        && let Some(c) = memory
            .corrections
            .iter()
            .rev()
            .find(|c| c.by_memory_id == other.id)
    {
        pair["quote"] = json!(scrub_and_truncate(&c.quote, 160));
        pair["now"] = json!(scrub_and_truncate(&c.now, 160));
    }
    pair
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

    fn pattern(&self, notes: &[Memory]) -> Value {
        let related: Vec<_> = notes
            .iter()
            .filter(|m| {
                self.relates_to(&terms_of(&m.title)) || self.relates_to(&terms_of(&m.summary))
            })
            .take(2)
            .map(evidence)
            .collect();
        json!({"session_count": self.sessions.len(), "examples": self.examples, "related": related})
    }
}

fn user_prompt(payload: &str) -> Option<String> {
    let raw: Value = serde_json::from_str(payload).ok()?;
    let text = redact_secrets(raw.get("prompt")?.as_str()?);
    let clean = meaningful_prompt(&strip_system_reminders(&text).replace("[PRIVATE]", ""))?;
    // Clients also record automatic summaries, worker briefs and task notifications as prompts.
    let lower = clean.to_ascii_lowercase();
    let mut words = lower.split_whitespace();
    if matches!(
        (words.next(), words.next()),
        (
            Some("$evolve" | "/evolve" | "/hanster-skills:evolve" | "0x1-memory"),
            Some("ruminate" | "meditate")
        )
    ) {
        return None;
    }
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

impl<'a> Retrospective<'a> {
    pub fn current(conn: &'a mut Connection) -> Result<Self> {
        let cwd = std::env::current_dir()?;
        ensure!(!is_degenerate_workspace_path(&cwd), "Run inside a project");
        let project = resolve_project(&cwd);
        let snapshot = conn.transaction()?;
        // upsert_project preserves the old ID after an origin change. Require a registered
        // root too, so an unrelated checkout cannot claim the project by copying its remote.
        let matches = snapshot.prepare(
            "SELECT id, privacy_mode FROM projects WHERE remote_url IS ?1 AND EXISTS (
                SELECT 1 FROM json_each(CASE WHEN json_valid(root_paths_json) THEN root_paths_json END)
                WHERE type = 'text' AND value = ?2
             ) LIMIT 2",
        )?.query_map(params![project.remote_url, project.root_path],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let [(project_id, mode)] = matches.as_slice() else {
            bail!("No recorded project uniquely matches this directory and remote");
        };
        // The calling agent may run off-device. Never export local-only evidence to it.
        ensure!(
            mode == "full",
            "Project privacy blocks retrospective reports"
        );
        Ok(Self {
            snapshot,
            project_id: project_id.clone(),
        })
    }

    fn memories(&self) -> Result<Vec<Memory>> {
        let mut stmt = self.snapshot.prepare(&format!(
            "{MEMORY_SELECT} WHERE m.project_id = ?1 AND m.scope = 'project'
             AND m.status IN ('active', 'pinned')
             ORDER BY m.status = 'pinned' DESC, m.updated_at DESC, m.id DESC"
        ))?;
        Ok(stmt
            .query_map([&self.project_id], row_to_memory)?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn ruminate(&self) -> Result<Value> {
        let notes = self.memories()?;
        let known: HashSet<_> = notes
            .iter()
            .filter(|m| m.corrections.is_empty())
            .flat_map(|m| [m.title.trim(), m.summary.trim(), m.content.trim()])
            .map(|text| text.split_whitespace().collect::<Vec<_>>().join(" "))
            .collect();
        let mut covered = 0;
        let mut stmt = self.snapshot.prepare(
            "SELECT r.id, r.session_id, r.created_at, r.source_client, r.payload_json
             FROM raw_events r JOIN sessions s ON s.id = r.session_id
             WHERE r.project_id = ?1 AND s.project_id = ?1
               AND r.event_type = 'prompt' AND r.state != 'discarded'
             ORDER BY r.created_at DESC, r.id DESC LIMIT ?2",
        )?;
        let mut rows = stmt.query(params![self.project_id, MAX_PROMPTS + 1])?;
        let mut topics: Vec<Topic> = Vec::new();
        let mut scanned = 0;
        while let Some(row) = rows.next()? {
            scanned += 1;
            if scanned > MAX_PROMPTS {
                break;
            }
            let Some(prompt) = user_prompt(&row.get::<_, String>(4)?) else {
                continue;
            };
            if known.contains(prompt.as_str()) {
                covered += 1;
                continue;
            }
            let terms = terms_of(&prompt);
            if terms.len() < 2 {
                continue;
            }
            let topic = match topics.iter().position(|t| t.relates_to(&terms)) {
                Some(i) => &mut topics[i],
                None => topics.push_mut(Topic {
                    terms,
                    sessions: HashSet::new(),
                    examples: Vec::new(),
                }),
            };
            let session: String = row.get(1)?;
            if topic.sessions.insert(session.clone()) && topic.examples.len() < 3 {
                topic.examples.push(Example {
                    session_id: session,
                    event_id: row.get(0)?,
                    at: row.get(2)?,
                    client: row.get(3)?,
                    excerpt: truncate_head_tail(&prompt, 200),
                });
            }
        }
        let mut seen = HashSet::new();
        let feedback: Vec<_> = topics
            .iter()
            .filter(|t| t.possible_feedback())
            .filter_map(|t| t.examples.first())
            .filter(|example| seen.insert(&example.session_id))
            .take(5)
            .collect();
        let feedback = json!(feedback);
        topics.retain(|t| t.sessions.len() >= 2);
        topics.sort_by_key(|t| Reverse(t.sessions.len()));
        let patterns: Vec<_> = topics
            .iter()
            .take(MAX_FINDINGS)
            .map(|t| t.pattern(&notes))
            .collect();
        Ok(json!({
            "project_id": self.project_id, "scanned_prompts": scanned.min(MAX_PROMPTS),
            "covered_prompts": covered, "feedback": feedback,
            "more_prompts": scanned > MAX_PROMPTS, "patterns": patterns,
            "omitted": topics.len().saturating_sub(MAX_FINDINGS)
        }))
    }

    pub fn meditate(&self) -> Result<Value> {
        let notes = self.memories()?;
        let candidates = comparisons(&notes);
        let pairs: Vec<_> = candidates
            .iter()
            .take(MAX_FINDINGS)
            .map(|(reason, a, b)| pair_evidence(reason, a, b))
            .collect();

        // Give the reviewer a few rules to compare with the repo even without a flagged pair.
        let paired: HashSet<_> = candidates
            .iter()
            .flat_map(|(_, a, b)| [&a.id, &b.id])
            .collect();
        let mut review: Vec<_> = notes.iter().filter(|m| !paired.contains(&m.id)).collect();
        review.sort_by_key(|m| Reverse((m.status == "pinned", m.recall_count)));
        let review: Vec<_> = review.into_iter().take(5).map(evidence).collect();
        Ok(json!({
            "project_id": self.project_id, "scanned_memories": notes.len(),
            "pairs": pairs, "omitted": candidates.len().saturating_sub(MAX_FINDINGS), "review": review
        }))
    }
}

fn correction_pairs(notes: &[Memory]) -> Vec<(&'static str, &Memory, &Memory)> {
    let mut pairs = Vec::new();
    let by_id: HashMap<_, _> = notes.iter().map(|m| (&m.id, m)).collect();
    for m in notes {
        for correction in m.corrections.iter().rev() {
            // A Correction can come from another project. Only cite live, in-scope sources.
            if let Some(&other) = by_id.get(&correction.by_memory_id) {
                pairs.push(("correction", m, other));
            }
        }
    }

    pairs
}

fn comparisons(notes: &[Memory]) -> Vec<(&'static str, &Memory, &Memory)> {
    let mut pairs = correction_pairs(notes);
    // The first record per key is pinned or newest. Compare to it once instead of all pairs.
    let mut texts = HashMap::new();
    let mut titles = HashMap::new();
    for m in notes {
        let body = (m.summary.trim(), m.content.trim());
        let title = m.title.trim().to_lowercase();
        let same_text = *texts.entry(body).or_insert(m);
        let same_title = *titles.entry(title).or_insert(m);
        if !body.1.is_empty() && same_text.id != m.id {
            pairs.push(("matching_text", same_text, m));
        }
        if !m.title.trim().is_empty() && same_title.id != m.id {
            pairs.push(("same_title", same_title, m));
        }
    }
    let mut seen = HashSet::new();
    pairs.retain(|(_, a, b)| {
        let mut ids = [&a.id, &b.id];
        ids.sort();
        a.id != b.id && seen.insert(ids)
    });
    // Keep the most important example of each kind visible in the bounded report.
    for reason in ["same_title", "matching_text", "correction"] {
        if let Some(i) = pairs.iter().position(|p| p.0 == reason) {
            pairs[..=i].rotate_right(1);
        }
    }
    pairs
}
