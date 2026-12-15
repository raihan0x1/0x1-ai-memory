use crate::clock::Clock;
use crate::config::Settings;
use crate::db::{MemoryDb, UsageRecord, memory_to_hit};
use crate::embed::Embedder;
use crate::llm::{MemoryLlmClient, distill_events_block};
use crate::models::{
    MemoryHit, NewMemoryInput, RAW_EVENT_DEFER_BUDGET_EXHAUSTED, RAW_EVENT_DEFER_LOCAL_ONLY,
    RAW_EVENT_DEFER_NO_PROVIDER, RAW_EVENT_DEFER_PAUSED, RawEvent, SearchFilter, StreamEvent,
    normalize_memory_type, normalize_scope,
};
use crate::scrub::redact_secrets;
use chrono::Utc;
use serde_json::json;
use std::collections::HashSet;
use std::time::Duration;
use tokio::sync::{broadcast, mpsc, watch};

const SEMANTIC_DUPLICATE_MAX_DISTANCE: f64 = 0.14;

#[derive(Clone)]
pub struct DistillHandle {
    tx: mpsc::UnboundedSender<String>,
}

impl DistillHandle {
    pub fn queue_session(&self, session_id: String) {
        let _ = self.tx.send(session_id);
    }
}

pub fn spawn_distill_worker(
    db: MemoryDb,
    embedder: Embedder,
    llm: MemoryLlmClient,
    events_tx: broadcast::Sender<StreamEvent>,
) -> DistillHandle {
    let (_tx, rx) = watch::channel(false);
    spawn_distill_worker_with_shutdown(db, embedder, llm, events_tx, rx).0
}

pub fn spawn_distill_worker_with_shutdown(
    db: MemoryDb,
    embedder: Embedder,
    llm: MemoryLlmClient,
    events_tx: broadcast::Sender<StreamEvent>,
    shutdown_rx: watch::Receiver<bool>,
) -> (DistillHandle, tokio::task::JoinHandle<()>) {
    spawn_distill_worker_with_clock_and_shutdown(
        db,
        embedder,
        llm,
        events_tx,
        shutdown_rx,
        Clock::system(),
    )
}

/// The clock-injectable worker seam. Tests drive time-dependent behaviour through `Clock::manual`
/// without waiting in real time.
pub fn spawn_distill_worker_with_clock_and_shutdown(
    db: MemoryDb,
    embedder: Embedder,
    llm: MemoryLlmClient,
    events_tx: broadcast::Sender<StreamEvent>,
    mut shutdown_rx: watch::Receiver<bool>,
    clock: Clock,
) -> (DistillHandle, tokio::task::JoinHandle<()>) {
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();

    let handle = tokio::spawn(async move {
        let mut sweep_interval = tokio::time::interval(Duration::from_secs(30));
        loop {
            if *shutdown_rx.borrow() {
                break;
            }
            tokio::select! {
                biased;
                changed = shutdown_rx.changed() => {
                    if changed.is_err() || *shutdown_rx.borrow() {
                        break;
                    }
                }
                Some(session_id) = rx.recv() => {
                    distill_session_once(&db, &embedder, &llm, &events_tx, &session_id).await;
                }
                _ = sweep_interval.tick() => {
                    run_periodic_maintenance(&db, &embedder, &llm, &events_tx, &clock).await;
                }
            }
        }
    });

    (DistillHandle { tx }, handle)
}

pub async fn distill_session_once(
    db: &MemoryDb,
    embedder: &Embedder,
    llm: &MemoryLlmClient,
    events_tx: &broadcast::Sender<StreamEvent>,
    session_id: &str,
) {
    // Drain up to 4 bounded passes per turn when backlog exceeds one 7.5 KB prompt window.
    for _pass in 0..4 {
        if !distill_session_pass(db, embedder, llm, events_tx, session_id).await {
            break;
        }
    }
}

fn blocked_distillation_reason(privacy_mode: &str, settings: &Settings) -> Option<&'static str> {
    if privacy_mode == "paused" {
        Some(RAW_EVENT_DEFER_PAUSED)
    } else if settings.provider == "none" {
        // Zero-LLM safe mode: capture at 0 tokens; a provider can distil the Deferred events later.
        Some(RAW_EVENT_DEFER_NO_PROVIDER)
    } else if privacy_mode == "local_only" && settings.is_external_destination() {
        Some(RAW_EVENT_DEFER_LOCAL_ONLY)
    } else {
        None
    }
}

fn defer_blocked_events(
    db: &MemoryDb,
    events_tx: &broadcast::Sender<StreamEvent>,
    session_id: &str,
    settings: &Settings,
    reason: &str,
    project_name: &str,
) {
    let changed = db
        .mark_session_waiting_events_deferred(session_id, reason)
        .unwrap_or(0);
    if changed == 0 {
        return;
    }
    if reason == RAW_EVENT_DEFER_LOCAL_ONLY {
        tracing::info!(
            project = %project_name,
            provider = %settings.provider,
            "Deferring off-machine LLM distillation for local_only project"
        );
        return;
    }
    if reason != RAW_EVENT_DEFER_BUDGET_EXHAUSTED {
        return;
    }
    let _ = db.record_usage(&UsageRecord {
        provider: &settings.provider,
        model: &settings.model,
        operation: "distill",
        input_tokens: 0,
        output_tokens: 0,
        cache_read_tokens: 0,
        cache_creation_tokens: 0,
        estimated_cost_usd: 0.0,
        cost_known: true,
        session_id: Some(session_id),
        status: "budget_blocked",
        error_message: Some("Daily token or USD budget cap reached"),
    });
    let _ = events_tx.send(StreamEvent {
        kind: "usage_recorded".into(),
        timestamp: Utc::now().to_rfc3339(),
        payload: json!({ "status": "budget_blocked", "session_id": session_id }),
    });
}

fn prepare_distillation_batch(
    db: &MemoryDb,
    embedder: &Embedder,
    events_tx: &broadcast::Sender<StreamEvent>,
    session_id: &str,
    settings: &Settings,
    privacy_mode: &str,
    project_name: &str,
) -> bool {
    if let Some(reason) = blocked_distillation_reason(privacy_mode, settings) {
        defer_blocked_events(db, events_tx, session_id, settings, reason, project_name);
        return false;
    }
    let emb_status = embedder.status_label(settings);
    let Ok(summary) = db.usage_summary(settings, emb_status) else {
        tracing::warn!(
            session_id,
            "Distillation postponed because usage could not be read"
        );
        return false;
    };
    if summary.budget_exhausted {
        defer_blocked_events(
            db,
            events_tx,
            session_id,
            settings,
            RAW_EVENT_DEFER_BUDGET_EXHAUSTED,
            project_name,
        );
        return false;
    }
    // The blocking conditions are gone; Deferred events are eligible again.
    let _ = db.mark_session_deferred_events_pending(session_id);
    true
}

async fn distill_session_pass(
    db: &MemoryDb,
    embedder: &Embedder,
    llm: &MemoryLlmClient,
    events_tx: &broadcast::Sender<StreamEvent>,
    session_id: &str,
) -> bool {
    let Ok(events) = db.queue_events_for_session(session_id, 40) else {
        return false;
    };
    if events.is_empty() {
        return false;
    }

    let project_id = events[0].project_id.clone();
    let source_client = events[0].source_client.clone();
    let event_ids: Vec<String> = events.iter().map(|e| e.id.clone()).collect();

    let Ok(settings) = db.get_settings() else {
        return false;
    };

    // Respect per-project privacy mode before touching any external LLM API
    let Ok(Some(project)) = db.get_project(&project_id) else {
        tracing::warn!(
            session_id,
            "Distillation postponed because project privacy could not be read"
        );
        return false;
    };
    let privacy_mode = project.privacy_mode.as_str();

    if !prepare_distillation_batch(
        db,
        embedder,
        events_tx,
        session_id,
        &settings,
        privacy_mode,
        &project.name,
    ) {
        return false;
    }

    // Send only what fits one prompt; the rest stays pending for the next pass.
    let total_fetched = events.len();
    let sent = distill_events_block(&events).1;
    let (events, event_ids) = (&events[..sent], &event_ids[..sent]);

    let mut existing_recent = db
        .search_memories(
            &SearchFilter {
                project_id: Some(project_id.clone()),
                scope: Some("project".into()),
                limit: Some(12),
                ..Default::default()
            },
            None,
        )
        .unwrap_or_default();
    let global_recent = db
        .search_memories(
            &SearchFilter {
                scope: Some("global".into()),
                limit: Some(8),
                ..Default::default()
            },
            None,
        )
        .unwrap_or_default();
    let mut seen_ids: HashSet<String> = existing_recent.iter().map(|m| m.id.clone()).collect();
    for m in global_recent {
        if existing_recent.len() >= 20 {
            break;
        }
        if seen_ids.insert(m.id.clone()) {
            existing_recent.push(m);
        }
    }

    let call = match llm
        .distill_turn(
            &settings,
            &project.name,
            &source_client,
            events,
            &existing_recent,
        )
        .await
    {
        Ok(result) => result,
        Err(error) => crate::llm::LlmCallResult {
            memories: Err(redact_secrets(&error.to_string())),
            input_tokens: 0,
            output_tokens: 0,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            estimated_cost_usd: 0.0,
            cost_known: true,
        },
    };
    let crate::llm::LlmCallResult {
        memories,
        input_tokens,
        output_tokens,
        cache_read_tokens,
        cache_creation_tokens,
        estimated_cost_usd: cost_usd,
        cost_known,
    } = call;
    match memories {
        Ok(memories) => {
            let _ = db.record_usage(&UsageRecord {
                provider: &settings.provider,
                model: &settings.model,
                operation: "distill",
                input_tokens,
                output_tokens,
                cache_read_tokens,
                cache_creation_tokens,
                estimated_cost_usd: cost_usd,
                cost_known,
                session_id: Some(session_id),
                status: "ok",
                error_message: None,
            });
            let _ = db.mark_events_processed(event_ids);

            let mut created = 0;
            let mut accepted_in_turn: Vec<MemoryHit> = Vec::new();
            for item in memories.into_iter().take(2) {
                if item.title.trim().is_empty() || item.summary.trim().is_empty() {
                    continue;
                }
                let norm_type = normalize_memory_type(&item.memory_type);
                let eff_scope =
                    effective_distill_scope(item.scope.as_deref(), norm_type, &project_id);
                let no_supersede = item
                    .supersedes_id
                    .as_deref()
                    .is_none_or(|s| s.trim().is_empty());
                if no_supersede
                    && (is_near_duplicate_memory(
                        eff_scope,
                        &item.title,
                        &item.summary,
                        &existing_recent,
                    ) || is_near_duplicate_memory(
                        eff_scope,
                        &item.title,
                        &item.summary,
                        &accepted_in_turn,
                    ))
                {
                    continue;
                }
                let embed_input = crate::embed::memory_embed_text(
                    (eff_scope == "project").then_some(project.name.as_str()),
                    &item.title,
                    &item.summary,
                    &item.content,
                    &item.tags,
                    &item.files,
                );
                let vec = embedder
                    .embed_for_index(
                        &embed_input,
                        &settings,
                        Some(db),
                        privacy_mode != "local_only",
                    )
                    .await;
                if no_supersede
                    && let Some(ref ev) = vec
                    && db
                        .find_semantic_duplicate(
                            eff_scope,
                            (eff_scope == "project").then_some(project_id.as_str()),
                            ev,
                            SEMANTIC_DUPLICATE_MAX_DISTANCE,
                        )
                        .ok()
                        .flatten()
                        .is_some()
                {
                    continue;
                }
                let input = NewMemoryInput {
                    scope: Some(eff_scope.into()),
                    project_id: Some(project_id.clone()),
                    session_id: Some(session_id.to_string()),
                    source_client: Some(source_client.clone()),
                    memory_type: norm_type.into(),
                    title: item.title,
                    summary: item.summary,
                    content: item.content,
                    files: Some(item.files),
                    tags: Some(item.tags),
                    status: Some("active".into()),
                    supersedes_id: item.supersedes_id,
                };
                if let Ok(mem) = db.create_memory_with_vector(input, vec.as_ref()) {
                    created += 1;
                    accepted_in_turn.push(memory_to_hit(&mem, 1.0));
                    let _ = events_tx.send(StreamEvent {
                        kind: "memory_created".into(),
                        timestamp: Utc::now().to_rfc3339(),
                        payload: serde_json::to_value(&mem).unwrap_or_default(),
                    });
                }
            }
            record_distill_result(
                db,
                events_tx,
                events,
                json!({ "status": "ok", "memories_created": created, "events": events.len() }),
            );

            let _ = events_tx.send(StreamEvent {
                kind: "usage_recorded".into(),
                timestamp: Utc::now().to_rfc3339(),
                payload: json!({
                    "status": "ok",
                    "input_tokens": input_tokens,
                    "output_tokens": output_tokens,
                    "cost_usd": cost_usd,
                }),
            });
            sent < total_fetched || total_fetched == 40
        }
        Err(msg) => {
            // Strict zero-silent-fallback: record error and keep the existing no-spin behaviour.
            tracing::warn!(session_id, error = %msg, "Distillation failed (zero silent fallback)");
            let _ = db.record_usage(&UsageRecord {
                provider: &settings.provider,
                model: &settings.model,
                operation: "distill",
                input_tokens,
                output_tokens,
                cache_read_tokens,
                cache_creation_tokens,
                estimated_cost_usd: cost_usd,
                cost_known,
                session_id: Some(session_id),
                status: "error",
                error_message: Some(&msg),
            });
            let _ = db.mark_events_processed(event_ids);
            record_distill_result(
                db,
                events_tx,
                events,
                json!({ "status": "error", "error": msg, "events": events.len() }),
            );
            let _ = events_tx.send(StreamEvent {
                kind: "usage_recorded".into(),
                timestamp: Utc::now().to_rfc3339(),
                payload: json!({
                    "status": "error",
                    "session_id": session_id,
                    "provider": settings.provider,
                    "model": settings.model,
                    "error_message": msg,
                }),
            });
            false
        }
    }
}

/// Stores one Distillation pass as a `distill_result` event so the Stream tail keeps it.
fn record_distill_result(
    db: &MemoryDb,
    events_tx: &broadcast::Sender<StreamEvent>,
    events: &[RawEvent],
    payload: serde_json::Value,
) {
    let first = &events[0];
    if let Ok(ev) = db.insert_daemon_event(
        &first.session_id,
        &first.project_id,
        &first.source_client,
        "distill_result",
        &payload.to_string(),
    ) {
        let _ = events_tx.send(crate::db::raw_event_stream_event(&ev));
    }
}

async fn sweep_queued_sessions(
    db: &MemoryDb,
    embedder: &Embedder,
    llm: &MemoryLlmClient,
    events_tx: &broadcast::Sender<StreamEvent>,
    settings: &Settings,
) {
    // 1. Idle / crash-recovery sweep for sessions that didn't emit Stop.
    if let Ok(idle_sessions) = db.sessions_with_idle_pending_events(settings.distill_idle_seconds) {
        for sid in idle_sessions {
            distill_session_once(db, embedder, llm, events_tx, &sid).await;
        }
    }
    // Deferred events have no LLM work until their blocking condition clears; re-check them so
    // they become Pending again without requiring a new Turn End.
    if let Ok(deferred_sessions) = db.sessions_with_deferred_events() {
        for sid in deferred_sessions {
            distill_session_once(db, embedder, llm, events_tx, &sid).await;
        }
    }
}

pub async fn run_periodic_maintenance(
    db: &MemoryDb,
    embedder: &Embedder,
    llm: &MemoryLlmClient,
    events_tx: &broadcast::Sender<StreamEvent>,
    clock: &Clock,
) {
    let Ok(settings) = db.get_settings() else {
        return;
    };

    sweep_queued_sessions(db, embedder, llm, events_tx, &settings).await;

    // 2. Backfill missing vectors (skip local_only rows when external API is enabled, avoid retry storms).
    if settings.embedding_mode != "fts_only" {
        let exclude_local_only =
            settings.embedding_mode == "api" && !settings.is_local_embedding_base_url();
        let budget_blocked = settings.embedding_mode == "api"
            && db
                .usage_summary(&settings, embedder.status_label(&settings))
                .map(|s| s.budget_exhausted)
                .unwrap_or(false);
        if !budget_blocked
            && let Ok(missing) = db.memories_missing_embeddings(10, exclude_local_only)
        {
            for (mem_id, proj_id, text) in missing {
                let allow_ext = !db.is_project_local_only(proj_id.as_deref());
                if let Some(vec) = embedder
                    .embed_for_index(&text, &settings, Some(db), allow_ext)
                    .await
                {
                    let _ = db.set_memory_embedding_for_model(&mem_id, &vec);
                } else {
                    break;
                }
            }
        }
    }

    // 3. Retention pruning for old raw_events
    let _ = db.prune_old_raw_events(settings.raw_event_retention_days, clock.now());
}

fn effective_distill_scope(
    raw_scope: Option<&str>,
    memory_type: &str,
    project_id: &str,
) -> &'static str {
    let scope = normalize_scope(raw_scope, Some(project_id));
    if scope == "global" && normalize_memory_type(memory_type) != "preference" {
        "project"
    } else {
        scope
    }
}

fn token_set(text: &str) -> HashSet<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .map(|w| w.to_ascii_lowercase())
        .filter(|w| w.len() >= 3)
        .collect()
}

pub(crate) fn is_near_duplicate_memory(
    scope: &str,
    title: &str,
    summary: &str,
    existing: &[MemoryHit],
) -> bool {
    let norm_title = title.trim().to_ascii_lowercase();
    let candidate_tokens = token_set(&format!("{title} {summary}"));
    for m in existing {
        if m.scope != scope {
            continue;
        }
        if m.title.trim().to_ascii_lowercase() == norm_title {
            return true;
        }
        if candidate_tokens.len() >= 4 {
            let existing_tokens = token_set(&format!("{} {}", m.title, m.summary));
            if existing_tokens.len() >= 4 {
                let intersection = candidate_tokens.intersection(&existing_tokens).count();
                let union = candidate_tokens.len() + existing_tokens.len() - intersection;
                if union > 0 && (intersection as f64 / union as f64) >= 0.75 {
                    return true;
                }
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_hit(scope: &str, title: &str, summary: &str) -> MemoryHit {
        MemoryHit {
            id: "mem_existing".into(),
            scope: scope.into(),
            project_id: Some("proj_1".into()),
            project_name: Some("demo".into()),
            session_id: None,
            source_client: "antigravity".into(),
            memory_type: "decision".into(),
            title: title.into(),
            summary: summary.into(),
            status: "active".into(),
            files: Vec::new(),
            tags: Vec::new(),
            superseded_by: None,
            recall_count: 0,
            last_recalled_at: None,
            last_recalled_clients: Vec::new(),
            updated_at: "2026-11-28T00:00:00Z".into(),
            score: 1.0,
            explain: None,
        }
    }

    #[test]
    fn non_preference_global_memory_clamps_to_project() {
        assert_eq!(
            effective_distill_scope(Some("global"), "decision", "proj_1"),
            "project"
        );
        assert_eq!(
            effective_distill_scope(Some("global"), "pattern", "proj_1"),
            "project"
        );
        assert_eq!(
            effective_distill_scope(Some("global"), "preference", "proj_1"),
            "global"
        );
    }

    #[test]
    fn detects_exact_and_near_duplicates_in_same_scope_only() {
        let existing = vec![sample_hit(
            "project",
            "API_KEYS parse failure in Phase export",
            "Store API_KEYS as unquoted CSV name key pairs for Docker Compose",
        )];

        // Exact title match (case-insensitive)
        assert!(is_near_duplicate_memory(
            "project",
            "  api_keys parse failure in phase export ",
            "Different summary",
            &existing,
        ));

        // Near-duplicate token overlap (>= 0.75 Jaccard)
        assert!(is_near_duplicate_memory(
            "project",
            "API_KEYS parse failure Phase export",
            "Store API_KEYS unquoted CSV name key pairs Docker Compose",
            &existing,
        ));

        // Different scope is allowed
        assert!(!is_near_duplicate_memory(
            "global",
            "API_KEYS parse failure in Phase export",
            "Store API_KEYS as unquoted CSV name key pairs for Docker Compose",
            &existing,
        ));

        // Distinct topic in same scope is allowed
        assert!(!is_near_duplicate_memory(
            "project",
            "Qdrant collection uses org namespace",
            "Intelligence service isolates vectors per organization id",
            &existing,
        ));
    }
}
