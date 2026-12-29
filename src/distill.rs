use crate::clock::Clock;
use crate::config::Settings;
use crate::db::{DistilledMemoryWrite, MemoryDb, UsageRecord};
use crate::embed::Embedder;
use crate::llm::{LlmCallResult, LlmFailureClass, MemoryLlmClient, distill_events_block};
use crate::models::{
    MemoryHit, NewMemoryInput, RAW_EVENT_DEFER_BUDGET_EXHAUSTED, RAW_EVENT_DEFER_LOCAL_ONLY,
    RAW_EVENT_DEFER_NO_PROVIDER, RAW_EVENT_DEFER_PAUSED, RAW_EVENT_STATE_FAILED,
    RAW_EVENT_STATE_PENDING, RawEvent, SearchFilter, StreamEvent, normalize_memory_type,
    normalize_scope,
};
use crate::review::{changes_existing, review_events, review_memory};
use crate::scrub::redact_secrets;
use chrono::{DateTime, Utc};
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
                    distill_session_once_with_clock(
                        &db,
                        &embedder,
                        &llm,
                        &events_tx,
                        &session_id,
                        &clock,
                    )
                    .await;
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
    distill_session_once_with_clock(db, embedder, llm, events_tx, session_id, &Clock::system())
        .await;
}

pub async fn distill_session_once_with_clock(
    db: &MemoryDb,
    embedder: &Embedder,
    llm: &MemoryLlmClient,
    events_tx: &broadcast::Sender<StreamEvent>,
    session_id: &str,
    clock: &Clock,
) {
    // Drain up to 4 bounded passes per turn when backlog exceeds one 7.5 KB prompt window.
    for _pass in 0..4 {
        if !distill_session_pass(db, embedder, llm, events_tx, session_id, clock).await {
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

/// Checks run long after a pass started, so privacy and the provider are read again before each one.
pub(crate) fn still_sendable(
    db: &MemoryDb,
    settings: &Settings,
    project_id: &str,
) -> Result<(), String> {
    let current = db.get_settings().map_err(|error| error.to_string())?;
    let project = db
        .get_project(project_id)
        .map_err(|error| error.to_string())?
        .ok_or("The project is gone")?;
    if !current.same_destination(settings)
        || blocked_distillation_reason(&project.privacy_mode, &current).is_some()
    {
        return Err("Privacy or provider settings changed".into());
    }
    Ok(())
}

fn may_embed_externally(
    db: &MemoryDb,
    settings: &Settings,
    project_id: &str,
    privacy_mode: &str,
) -> bool {
    privacy_mode != "local_only" && still_sendable(db, settings, project_id).is_ok()
}

fn defer_blocked_events(
    db: &MemoryDb,
    events_tx: &broadcast::Sender<StreamEvent>,
    session_id: &str,
    settings: &Settings,
    reason: &str,
    project_name: &str,
    now: DateTime<Utc>,
) {
    let changed = db
        .mark_session_waiting_events_deferred(session_id, reason, now)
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
    project: &crate::models::Project,
    now: DateTime<Utc>,
) -> bool {
    if let Some(reason) = blocked_distillation_reason(&project.privacy_mode, settings) {
        defer_blocked_events(
            db,
            events_tx,
            session_id,
            settings,
            reason,
            &project.name,
            now,
        );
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
            &project.name,
            now,
        );
        return false;
    }
    // The blocking conditions are gone; Deferred events are eligible again.
    let _ = db.mark_session_deferred_events_pending(session_id);
    true
}

#[derive(Clone, Copy, Default)]
struct AttemptUsage {
    input_tokens: i64,
    output_tokens: i64,
    cache_read_tokens: i64,
    cache_creation_tokens: i64,
    cost_usd: f64,
    cost_known: bool,
}

impl From<&LlmCallResult> for AttemptUsage {
    fn from(call: &LlmCallResult) -> Self {
        Self {
            input_tokens: call.input_tokens,
            output_tokens: call.output_tokens,
            cache_read_tokens: call.cache_read_tokens,
            cache_creation_tokens: call.cache_creation_tokens,
            cost_usd: call.estimated_cost_usd,
            cost_known: call.cost_known,
        }
    }
}

fn retry_not_due(event: &RawEvent, now: DateTime<Utc>) -> bool {
    event.state == RAW_EVENT_STATE_PENDING
        && event
            .next_attempt_at
            .as_deref()
            .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
            .is_some_and(|next| next.with_timezone(&Utc) > now)
}

#[allow(clippy::too_many_arguments)]
fn record_failed_attempt(
    db: &MemoryDb,
    events_tx: &broadcast::Sender<StreamEvent>,
    settings: &Settings,
    session_id: &str,
    events: &[RawEvent],
    batch_id: &str,
    failure: String,
    retryable: bool,
    now: DateTime<Utc>,
    usage: AttemptUsage,
) {
    let failure = redact_secrets(&failure);
    tracing::warn!(
        session_id,
        error = %failure,
        retryable,
        "Distillation attempt failed (zero silent fallback)"
    );
    let _ = db.record_usage(&UsageRecord {
        provider: &settings.provider,
        model: &settings.model,
        operation: "distill",
        input_tokens: usage.input_tokens,
        output_tokens: usage.output_tokens,
        cache_read_tokens: usage.cache_read_tokens,
        cache_creation_tokens: usage.cache_creation_tokens,
        estimated_cost_usd: usage.cost_usd,
        cost_known: usage.cost_known,
        session_id: Some(session_id),
        status: "error",
        error_message: Some(&failure),
    });
    let outcome = match db.record_batch_failure(batch_id, &failure, retryable, now) {
        Ok(outcome) => Some(outcome),
        Err(error) => {
            tracing::error!(session_id, batch_id, error = %error, "Could not record Distillation failure");
            None
        }
    };
    let (outcome_state, attempts, next_attempt_at) = match &outcome {
        Some(outcome) => (
            Some(outcome.state.clone()),
            Some(outcome.attempts),
            outcome.next_attempt_at.clone(),
        ),
        None => (None, None, None),
    };
    record_distill_result(
        db,
        events_tx,
        events,
        json!({
            "status": "error",
            "outcome": outcome_state,
            "error": failure,
            "attempts": attempts,
            "next_attempt_at": next_attempt_at,
            "events": events.len(),
        }),
    );
    let _ = events_tx.send(StreamEvent {
        kind: "usage_recorded".into(),
        timestamp: Utc::now().to_rfc3339(),
        payload: json!({
            "status": "error",
            "session_id": session_id,
            "provider": settings.provider,
            "model": settings.model,
            "error_message": failure,
            "attempts": attempts,
            "next_attempt_at": next_attempt_at,
        }),
    });
}

fn load_or_claim_batch(
    db: &MemoryDb,
    session_id: &str,
    earliest: &RawEvent,
) -> Option<(Vec<RawEvent>, String)> {
    if let Some(batch_id) = earliest.batch_id.clone() {
        let events = db.batch_events(&batch_id).ok()?;
        return (!events.is_empty()).then_some((events, batch_id));
    }
    let pending = db.pending_events_for_session(session_id, 40).ok()?;
    let sent = distill_events_block(&pending).1;
    if sent == 0 {
        return None;
    }
    let events = pending[..sent].to_vec();
    let event_ids: Vec<String> = events.iter().map(|event| event.id.clone()).collect();
    let batch_id = db.claim_distillation_batch(session_id, &event_ids).ok()??;
    Some((events, batch_id))
}

fn load_existing_recent_memories(db: &MemoryDb, project_id: &str) -> Vec<MemoryHit> {
    let mut existing_recent = db
        .search_memories(
            &SearchFilter {
                project_id: Some(project_id.to_string()),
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
    existing_recent
}

struct PreparedWrites {
    writes: Vec<DistilledMemoryWrite>,
    skipped: Vec<serde_json::Value>,
    unchecked: usize,
}

fn skipped_item(title: &str, reason: &str) -> serde_json::Value {
    json!({ "title": title, "reason": reason })
}

#[allow(clippy::too_many_arguments)]
async fn prepare_extracted_writes(
    db: &MemoryDb,
    embedder: &Embedder,
    llm: &MemoryLlmClient,
    settings: &Settings,
    project_id: &str,
    project_name: &str,
    privacy_mode: &str,
    session_id: &str,
    source_client: &str,
    now: DateTime<Utc>,
    existing_recent: &[MemoryHit],
    events: &[RawEvent],
    envelope: crate::llm::ExtractionEnvelope,
) -> PreparedWrites {
    let mut writes = Vec::new();
    let mut unchecked = 0;
    let review_events = review_events(events);
    let mut skipped: Vec<serde_json::Value> = envelope
        .skipped
        .into_iter()
        .map(|item| skipped_item(&item.title, &item.reason))
        .collect();
    let mut accepted_in_turn: Vec<MemoryHit> = Vec::new();
    for item in envelope.memories {
        if writes.len() >= 2 {
            break;
        }
        let norm_type = normalize_memory_type(&item.memory_type);
        let eff_scope = effective_distill_scope(item.scope.as_deref(), norm_type, project_id);
        let no_supersede = item
            .supersedes_id
            .as_deref()
            .is_none_or(|s| s.trim().is_empty());
        let find_near = |memories: &[MemoryHit]| {
            near_duplicate(eff_scope, &item.title, &item.summary, memories)
                .filter(|_| no_supersede)
                .cloned()
        };
        if find_near(&accepted_in_turn).is_some() {
            continue;
        }
        let mut similar_id = find_near(existing_recent).map(|memory| memory.id);
        let embed_input = crate::embed::memory_embed_text(
            (eff_scope == "project").then_some(project_name),
            &item.title,
            &item.summary,
            &item.content,
            &item.tags,
            &item.files,
        );
        let vec = embedder
            .embed_for_index(
                &embed_input,
                settings,
                Some(db),
                may_embed_externally(db, settings, project_id, privacy_mode),
            )
            .await;
        if no_supersede
            && similar_id.is_none()
            && let Some(ref ev) = vec
        {
            similar_id = db
                .find_semantic_duplicate(
                    eff_scope,
                    (eff_scope == "project").then_some(project_id),
                    ev,
                    SEMANTIC_DUPLICATE_MAX_DISTANCE,
                )
                .ok()
                .flatten();
        }
        // Losing a real decision is worse than keeping an unchecked note, so after a failed check
        // the memory is stored and the Stream tail says so.
        let mut check_failed = false;
        if let Some(id) = &similar_id {
            match changes_existing(db, llm, settings, project_id, session_id, &item, id).await {
                Ok(true) => {}
                Ok(false) => continue,
                Err(_) => check_failed = true,
            }
        }
        let review = review_memory(
            db,
            llm,
            settings,
            project_id,
            session_id,
            &item,
            &review_events,
        );
        match review.await {
            Ok(Some(reason)) => {
                skipped.push(skipped_item(&item.title, &reason));
                continue;
            }
            Ok(None) => {}
            Err(_) => check_failed = true,
        }
        unchecked += usize::from(check_failed);
        let hit_title = item.title.clone();
        let hit_summary = item.summary.clone();
        writes.push(DistilledMemoryWrite {
            input: NewMemoryInput {
                scope: Some(eff_scope.into()),
                project_id: Some(project_id.to_string()),
                session_id: Some(session_id.to_string()),
                source_client: Some(source_client.to_string()),
                memory_type: norm_type.into(),
                title: item.title,
                summary: item.summary,
                content: item.content,
                files: Some(item.files),
                tags: Some(item.tags),
                status: Some("active".into()),
                supersedes_id: item.supersedes_id,
            },
            embedding: vec,
        });
        accepted_in_turn.push(MemoryHit {
            id: format!("pending_{}", accepted_in_turn.len()),
            scope: eff_scope.into(),
            project_id: Some(project_id.to_string()),
            project_name: Some(project_name.to_string()),
            session_id: Some(session_id.to_string()),
            source_client: source_client.to_string(),
            memory_type: norm_type.into(),
            title: hit_title,
            summary: hit_summary,
            status: "active".into(),
            files: Vec::new(),
            tags: Vec::new(),
            superseded_by: None,
            stale_at: None,
            stale_reason: None,
            corrections: Vec::new(),
            recall_count: 0,
            last_recalled_at: None,
            last_recalled_clients: Vec::new(),
            updated_at: now.to_rfc3339(),
            score: 1.0,
            explain: None,
        });
    }
    PreparedWrites {
        writes,
        skipped,
        unchecked,
    }
}

async fn distill_session_pass(
    db: &MemoryDb,
    embedder: &Embedder,
    llm: &MemoryLlmClient,
    events_tx: &broadcast::Sender<StreamEvent>,
    session_id: &str,
    clock: &Clock,
) -> bool {
    let now = clock.now();
    let Ok(Some(earliest)) = db.earliest_unresolved_event(session_id) else {
        return false;
    };
    if earliest.state == RAW_EVENT_STATE_FAILED || retry_not_due(&earliest, now) {
        return false;
    }

    let project_id = earliest.project_id.clone();
    let source_client = earliest.source_client.clone();
    let Ok(settings) = db.get_settings() else {
        return false;
    };

    // Respect per-project privacy mode before touching any external LLM API, and re-check every
    // retry. A blocked retry becomes Deferred without an LLM call or a consumed attempt.
    let Ok(Some(project)) = db.get_project(&project_id) else {
        tracing::warn!(
            session_id,
            "Distillation postponed because project privacy could not be read"
        );
        return false;
    };
    let privacy_mode = project.privacy_mode.as_str();
    if !prepare_distillation_batch(
        db, embedder, events_tx, session_id, &settings, &project, now,
    ) {
        return false;
    }

    // Deferred events may just have become Pending. Reload before choosing the one batch that is
    // allowed to call the model.
    let Ok(Some(earliest)) = db.earliest_unresolved_event(session_id) else {
        return false;
    };
    if earliest.state == RAW_EVENT_STATE_FAILED || retry_not_due(&earliest, now) {
        return false;
    }

    let Some((events, batch_id)) = load_or_claim_batch(db, session_id, &earliest) else {
        return false;
    };
    let event_ids: Vec<String> = events.iter().map(|event| event.id.clone()).collect();
    let existing_recent = load_existing_recent_memories(db, &project_id);

    let call = llm
        .distill_turn(
            &settings,
            &project.name,
            &source_client,
            &events,
            &existing_recent,
        )
        .await;
    let usage = AttemptUsage::from(&call);
    match call.memories {
        Ok(envelope) => {
            let PreparedWrites {
                writes,
                skipped,
                unchecked,
            } = prepare_extracted_writes(
                db,
                embedder,
                llm,
                &settings,
                &project_id,
                &project.name,
                privacy_mode,
                session_id,
                &source_client,
                now,
                &existing_recent,
                &events,
                envelope,
            )
            .await;
            let skipped_count = skipped.len();
            match db.commit_distilled_batch(&event_ids, writes) {
                Ok(memories) => {
                    let _ = db.record_usage(&UsageRecord {
                        provider: &settings.provider,
                        model: &settings.model,
                        operation: "distill",
                        input_tokens: usage.input_tokens,
                        output_tokens: usage.output_tokens,
                        cache_read_tokens: usage.cache_read_tokens,
                        cache_creation_tokens: usage.cache_creation_tokens,
                        estimated_cost_usd: usage.cost_usd,
                        cost_known: usage.cost_known,
                        session_id: Some(session_id),
                        status: "ok",
                        error_message: None,
                    });
                    for mem in &memories {
                        let _ = events_tx.send(StreamEvent {
                            kind: "memory_created".into(),
                            timestamp: Utc::now().to_rfc3339(),
                            payload: serde_json::to_value(mem).unwrap_or_default(),
                        });
                    }
                    record_distill_result(
                        db,
                        events_tx,
                        &events,
                        json!({
                            "status": "ok",
                            "memories_created": memories.len(),
                            "events": events.len(),
                            "skipped_count": skipped_count,
                            "skipped": skipped,
                            "unchecked": unchecked,
                        }),
                    );
                    let _ = events_tx.send(StreamEvent {
                        kind: "usage_recorded".into(),
                        timestamp: Utc::now().to_rfc3339(),
                        payload: json!({
                            "status": "ok",
                            "input_tokens": usage.input_tokens,
                            "output_tokens": usage.output_tokens,
                            "cost_usd": usage.cost_usd,
                        }),
                    });
                    true
                }
                Err(error) => {
                    record_failed_attempt(
                        db,
                        events_tx,
                        &settings,
                        session_id,
                        &events,
                        &batch_id,
                        format!("Storage write failed: {error}"),
                        true,
                        now,
                        usage,
                    );
                    false
                }
            }
        }
        Err(failure) => {
            record_failed_attempt(
                db,
                events_tx,
                &settings,
                session_id,
                &events,
                &batch_id,
                failure.message,
                failure.class == LlmFailureClass::Retryable,
                now,
                usage,
            );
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
    clock: &Clock,
) {
    // 1. Idle / crash-recovery sweep for sessions that didn't emit Stop.
    if let Ok(idle_sessions) =
        db.sessions_with_idle_pending_events(settings.distill_idle_seconds, clock.now())
    {
        for sid in idle_sessions {
            distill_session_once_with_clock(db, embedder, llm, events_tx, &sid, clock).await;
        }
    }
    // Retry delays are persisted per batch; only due retries are offered to the model.
    if let Ok(due_retries) = db.sessions_with_due_retries(clock.now()) {
        for sid in due_retries {
            distill_session_once_with_clock(db, embedder, llm, events_tx, &sid, clock).await;
        }
    }
    // Deferred events have no LLM work until their blocking condition clears; re-check them so
    // they become Pending again without requiring a new Turn End.
    if let Ok(deferred_sessions) = db.sessions_with_deferred_events() {
        for sid in deferred_sessions {
            distill_session_once_with_clock(db, embedder, llm, events_tx, &sid, clock).await;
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

    sweep_queued_sessions(db, embedder, llm, events_tx, &settings, clock).await;
    crate::replace::run_replacement_checks(db, embedder, llm, events_tx, &settings, clock).await;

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

fn near_duplicate<'a>(
    scope: &str,
    title: &str,
    summary: &str,
    existing: &'a [MemoryHit],
) -> Option<&'a MemoryHit> {
    let norm_title = title.trim().to_ascii_lowercase();
    let candidate_tokens = token_set(&format!("{title} {summary}"));
    for m in existing {
        if m.scope != scope {
            continue;
        }
        if m.title.trim().to_ascii_lowercase() == norm_title {
            return Some(m);
        }
        if candidate_tokens.len() >= 4 {
            let existing_tokens = token_set(&format!("{} {}", m.title, m.summary));
            if existing_tokens.len() >= 4 {
                let intersection = candidate_tokens.intersection(&existing_tokens).count();
                let union = candidate_tokens.len() + existing_tokens.len() - intersection;
                if union > 0 && (intersection as f64 / union as f64) >= 0.75 {
                    return Some(m);
                }
            }
        }
    }
    None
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
            stale_at: None,
            stale_reason: None,
            corrections: Vec::new(),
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
        assert!(
            near_duplicate(
                "project",
                "  api_keys parse failure in phase export ",
                "Different summary",
                &existing,
            )
            .is_some()
        );

        // Near-duplicate token overlap (>= 0.75 Jaccard)
        assert!(
            near_duplicate(
                "project",
                "API_KEYS parse failure Phase export",
                "Store API_KEYS unquoted CSV name key pairs Docker Compose",
                &existing,
            )
            .is_some()
        );

        // Different scope is allowed
        assert!(
            near_duplicate(
                "global",
                "API_KEYS parse failure in Phase export",
                "Store API_KEYS as unquoted CSV name key pairs for Docker Compose",
                &existing,
            )
            .is_none()
        );

        // Distinct topic in same scope is allowed
        assert!(
            near_duplicate(
                "project",
                "Qdrant collection uses org namespace",
                "Intelligence service isolates vectors per organization id",
                &existing,
            )
            .is_none()
        );
    }
}
