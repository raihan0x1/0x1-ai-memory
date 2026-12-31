use crate::backup::{
    ExportFormat, ExportOptions, ImportOptions, create_backup, export_portable_bundle,
    import_portable_bundle, list_backups, parse_portable_payload, serialize_bundle,
};
use crate::config::{AppPaths, SettingsPatch, is_allowed_localhost_origin, is_localhost_url};
use crate::connectors::ConnectorManager;
use crate::daemon::AutoStartManager;
use crate::db::{MemoryDb, UsageRecord};
use crate::distill::DistillHandle;
use crate::embed::Embedder;
use crate::hooks::{HookState, handle_hook};
use crate::llm::{ConnectionTestResult, MemoryLlmClient};
use crate::mcp::handle_rpc;
use crate::models::{
    NewMemoryInput, ProviderBalanceView, SearchFilter, StreamEvent, UpdateMemoryInput,
};
use crate::sync::{SyncConfigPatch, SyncRunOptions, VaultSync};
use crate::updater::UpdateManager;
use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path as AxumPath, Query, Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header},
    middleware::{self, Next},
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
    routing::{delete, get, patch, post},
};
use chrono::Utc;
use futures_util::Stream;
use rust_embed::Embed;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::convert::Infallible;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, watch};
use tower_http::cors::{AllowOrigin, CorsLayer};

pub type BalanceCache = Arc<tokio::sync::Mutex<Option<(u64, Instant, ProviderBalanceView)>>>;

#[derive(Embed)]
#[folder = "ui/dist/"]
struct UiAssets;

#[derive(Clone)]
pub struct AppState {
    pub db: MemoryDb,
    pub embedder: Embedder,
    pub llm: MemoryLlmClient,
    pub distill: DistillHandle,
    pub connectors: ConnectorManager,
    pub autostart: AutoStartManager,
    pub updater: Arc<UpdateManager>,
    pub events_tx: broadcast::Sender<StreamEvent>,
    pub shutdown_tx: watch::Sender<bool>,
    pub hook_state: HookState,
    pub balance_cache: BalanceCache,
    pub vault_sync: VaultSync,
    pub port: u16,
    pub data_dir: PathBuf,
    pub log_path: PathBuf,
}

pub fn build_router(state: AppState) -> Router {
    let cors_port = state.port;
    let cors = CorsLayer::new()
        .allow_origin(AllowOrigin::predicate(move |origin, _req_parts| {
            origin
                .to_str()
                .map(|o| is_allowed_localhost_origin(o, cors_port))
                .unwrap_or(false)
        }))
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PATCH,
            Method::DELETE,
            Method::OPTIONS,
        ])
        .allow_headers([
            header::CONTENT_TYPE,
            header::AUTHORIZATION,
            header::HeaderName::from_static("mcp-session-id"),
            header::HeaderName::from_static("x-ox1-client"),
        ]);

    Router::new()
        // Health & MCP Streamable HTTP
        .route("/health", get(health))
        .route("/mcp", post(mcp_http_post).delete(mcp_http_delete))
        // Ultra-fast client hook endpoints
        .route("/v1/hooks/{client}", post(hook_endpoint))
        // REST API for Web UI & CLI
        .route("/api/stream", get(sse_stream))
        .route("/api/summary", get(api_summary))
        .route("/api/sessions", get(api_list_sessions))
        .route("/api/sessions/{id}/distill", post(api_distill_session))
        .route("/api/sessions/{id}/retry", post(api_retry_failed_batch))
        .route("/api/sessions/{id}/discard", post(api_discard_failed_batch))
        .route("/api/raw-events", get(api_list_raw_events))
        .route("/api/distill/flush", post(api_distill_flush))
        .route("/api/projects", get(api_list_projects))
        .route("/api/projects/{id}/privacy", patch(api_project_privacy))
        .route(
            "/api/memories",
            get(api_search_memories).post(api_create_memory),
        )
        .route(
            "/api/memories/{id}",
            get(api_get_memory)
                .patch(api_update_memory)
                .delete(api_delete_memory),
        )
        .route("/api/memories/{id}/timeline", get(api_memory_timeline))
        .route("/api/memories/{id}/context", get(api_memory_context))
        .route("/api/graph", get(api_memory_graph))
        .route("/api/review", get(api_get_review))
        .route(
            "/api/review/dismiss",
            post(api_dismiss_review).delete(api_clear_review_dismissals),
        )
        .route(
            "/api/review/dismiss/{fingerprint}",
            delete(api_restore_review_dismissal),
        )
        .route("/api/context-preview", get(api_context_preview))
        .route("/api/usage", get(api_usage_history))
        .route("/api/usage/provider-balance", get(api_provider_balance))
        .route(
            "/api/settings",
            get(api_get_settings).patch(api_patch_settings),
        )
        .route("/api/engine/test", post(api_test_engine))
        .route("/api/connections", get(api_list_connections))
        .route("/api/connections/universal", get(api_universal_snippets))
        .route(
            "/api/connections/{client}/preview",
            get(api_preview_connect),
        )
        .route(
            "/api/connections/{client}/connect",
            post(api_connect_client),
        )
        .route(
            "/api/connections/{client}/disconnect",
            post(api_disconnect_client),
        )
        .route("/api/connections/{client}/ping", post(api_ping_client))
        // Daemon status, opt-in Auto-Start, and clean stop (all localhost-guarded)
        .route("/api/daemon", get(api_daemon_info))
        .route("/api/daemon/stop", post(api_daemon_stop))
        .route("/api/daemon/autostart", post(api_daemon_autostart))
        // Daemon self-update and post-update "What's new" (all localhost-guarded)
        .route("/api/updates/status", get(api_updates_status))
        .route("/api/updates/check", post(api_updates_check))
        .route("/api/updates/apply", post(api_updates_apply))
        .route("/api/updates/dismiss", post(api_updates_dismiss))
        .route(
            "/api/updates/ack-whats-new",
            post(api_updates_ack_whats_new),
        )
        .route(
            "/api/updates/fetch-whats-new",
            post(api_updates_fetch_whats_new),
        )
        // Local backups, portable export/import, and cross-device sync (localhost-guarded)
        .route(
            "/api/backups",
            get(api_list_backups).post(api_create_backup),
        )
        .route("/api/export", get(api_export_bundle))
        .route(
            "/api/import",
            post(api_import_bundle).layer(DefaultBodyLimit::max(25 * 1024 * 1024)),
        )
        .route("/api/sync/status", get(api_sync_status))
        .route("/api/sync/config", post(api_sync_config))
        .route("/api/sync/run", post(api_sync_run))
        .route("/api/sync/verify", post(api_sync_verify))
        .route("/api/sync/key/generate", post(api_sync_key_generate))
        .route("/api/sync/key/import", post(api_sync_key_import))
        // Embedded React SPA fallback
        .fallback(static_ui_handler)
        .layer(middleware::from_fn_with_state(
            state.clone(),
            localhost_guard,
        ))
        .layer(cors)
        .with_state(state)
}

/// Blocks cross-origin browser requests and DNS-rebinding Host headers on this localhost-only daemon.
async fn localhost_guard(State(st): State<AppState>, req: Request, next: Next) -> Response {
    if let Some(raw_host) = req.headers().get(header::HOST) {
        let Ok(host) = raw_host.to_str() else {
            return (StatusCode::FORBIDDEN, "Non-localhost Host header rejected").into_response();
        };
        if !is_localhost_url(host) {
            return (StatusCode::FORBIDDEN, "Non-localhost Host header rejected").into_response();
        }
    }
    if let Some(raw_origin) = req.headers().get(header::ORIGIN) {
        let Ok(origin) = raw_origin.to_str() else {
            return (
                StatusCode::FORBIDDEN,
                "Cross-origin request rejected (localhost only)",
            )
                .into_response();
        };
        if !is_allowed_localhost_origin(origin, st.port) {
            return (
                StatusCode::FORBIDDEN,
                "Cross-origin request rejected (localhost only)",
            )
                .into_response();
        }
    }
    next.run(req).await
}

async fn health(State(st): State<AppState>) -> Json<Value> {
    Json(json!({
        "ok": true,
        "service": "0x1-ai-memory",
        "version": env!("CARGO_PKG_VERSION"),
        "port": st.port,
        "pid": std::process::id(),
        "supervisor": crate::daemon::current_service_supervisor(),
    }))
}

async fn mcp_http_post(
    State(st): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let client_hint = headers
        .get("x-ox1-client")
        .and_then(|v| v.to_str().ok())
        .or_else(|| {
            headers
                .get(header::USER_AGENT)
                .and_then(|v| v.to_str().ok())
        });

    match handle_rpc(body, &st.db, &st.embedder, &st.events_tx, client_hint).await {
        Some(resp_json) => {
            let mut resp = Json(resp_json).into_response();
            resp.headers_mut().insert(
                header::HeaderName::from_static("mcp-session-id"),
                HeaderValue::from_static("ox1-local-session"),
            );
            resp
        }
        None => StatusCode::ACCEPTED.into_response(),
    }
}

async fn mcp_http_delete() -> StatusCode {
    StatusCode::OK
}

#[derive(Deserialize)]
struct HookQuery {
    event: Option<String>,
}

async fn hook_endpoint(
    State(st): State<AppState>,
    AxumPath(client): AxumPath<String>,
    Query(q): Query<HookQuery>,
    Json(payload): Json<Value>,
) -> Json<Value> {
    let out = handle_hook(
        &client,
        q.event.as_deref(),
        payload,
        &st.db,
        &st.embedder,
        &st.distill,
        &st.events_tx,
        &st.hook_state,
    )
    .await;
    Json(out)
}

async fn sse_stream(
    State(st): State<AppState>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let rx = st.events_tx.subscribe();
    let shutdown_rx = st.shutdown_tx.subscribe();
    // Terminate SSE immediately on shutdown so graceful server exit never hangs with open browser tabs.
    let stream = futures_util::stream::unfold((rx, shutdown_rx), |(mut rx, mut stop)| async move {
        if *stop.borrow() {
            return None;
        }
        loop {
            tokio::select! {
                biased;
                changed = stop.changed() => {
                    if changed.is_err() || *stop.borrow() {
                        return None;
                    }
                }
                msg = rx.recv() => {
                    match msg {
                        Ok(ev) => {
                            let data = serde_json::to_string(&ev).unwrap_or_else(|_| "{}".into());
                            return Some((Ok(Event::default().event(ev.kind).data(data)), (rx, stop)));
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(broadcast::error::RecvError::Closed) => return None,
                    }
                }
            }
        }
    });
    Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
}

async fn api_summary(State(st): State<AppState>) -> Result<Json<Value>, (StatusCode, String)> {
    let settings = st.db.get_settings().map_err(internal_err)?;
    let emb_status = st.embedder.status_label(&settings);
    let summary = st
        .db
        .usage_summary(&settings, emb_status)
        .map_err(internal_err)?;
    Ok(Json(serde_json::to_value(summary).unwrap_or_default()))
}

async fn api_list_projects(
    State(st): State<AppState>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let projects = st.db.list_projects().map_err(internal_err)?;
    Ok(Json(json!({ "projects": projects })))
}

#[derive(Deserialize)]
struct PrivacyBody {
    privacy_mode: String,
}

async fn api_project_privacy(
    State(st): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(body): Json<PrivacyBody>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let updated = st
        .db
        .set_project_privacy(&id, &body.privacy_mode)
        .map_err(internal_err)?;
    Ok(Json(json!({ "updated": updated })))
}

async fn api_search_memories(
    State(st): State<AppState>,
    Query(filter): Query<SearchFilter>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let q_vec = memory_query_embedding(&st, &filter).await?;
    let limit = filter.limit.unwrap_or(20).clamp(1, 250);
    let offset = filter.offset.unwrap_or(0);
    let (hits, total) = st
        .db
        .search_memories_paged_with_vector(&filter, q_vec.as_ref())
        .map_err(internal_err)?;
    let profile = st.db.get_profile().map_err(internal_err)?;
    let mut payload = json!({
        "count": hits.len(),
        "total": total,
        "limit": limit,
        "offset": offset,
        "memories": hits,
    });
    if let Some(p) = profile {
        payload["profile"] = json!(p);
    }
    Ok(Json(payload))
}

async fn memory_query_embedding(
    st: &AppState,
    filter: &SearchFilter,
) -> Result<Option<crate::embed::EmbeddingVector>, (StatusCode, String)> {
    let Some(query) = filter.query.as_deref().filter(|q| !q.trim().is_empty()) else {
        return Ok(None);
    };
    let settings = st.db.get_settings().map_err(internal_err)?;
    let allow_ext = !st.db.is_project_local_only(filter.project_id.as_deref());
    Ok(st
        .embedder
        .embed_query(query, &settings, Some(&st.db), allow_ext)
        .await)
}

async fn api_create_memory(
    State(st): State<AppState>,
    Json(mut input): Json<NewMemoryInput>,
) -> Result<Json<Value>, (StatusCode, String)> {
    if input.source_client.is_none() {
        input.source_client = Some("ui".into());
    }
    let settings = st.db.get_settings().map_err(internal_err)?;
    let allow_ext = !st.db.is_project_local_only(input.project_id.as_deref());
    let project_name = if input.scope.as_deref() != Some("global") {
        input
            .project_id
            .as_deref()
            .and_then(|pid| st.db.get_project(pid).ok().flatten())
            .map(|p| p.name)
    } else {
        None
    };
    let embed_text = crate::embed::memory_embed_text(
        project_name.as_deref(),
        &input.title,
        &input.summary,
        &input.content,
        input.tags.as_deref().unwrap_or(&[]),
        input.files.as_deref().unwrap_or(&[]),
    );
    let vec = st
        .embedder
        .embed_for_index(&embed_text, &settings, Some(&st.db), allow_ext)
        .await;
    let mem = st
        .db
        .create_memory_with_vector(input, vec.as_ref())
        .map_err(internal_err)?;
    let _ = st.events_tx.send(StreamEvent {
        kind: "memory_created".into(),
        timestamp: Utc::now().to_rfc3339(),
        payload: serde_json::to_value(&mem).unwrap_or_default(),
    });
    Ok(Json(json!({ "memory": mem })))
}

async fn api_get_memory(
    State(st): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let mem = st
        .db
        .get_memories_by_ids(&[id])
        .map_err(internal_err)?
        .pop();
    match mem {
        Some(m) => Ok(Json(json!({ "memory": m }))),
        None => Err((StatusCode::NOT_FOUND, "Memory not found".into())),
    }
}

async fn api_update_memory(
    State(st): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(patch): Json<UpdateMemoryInput>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let settings = st.db.get_settings().map_err(internal_err)?;
    let needs_reembed = patch.title.is_some()
        || patch.summary.is_some()
        || patch.content.is_some()
        || patch.files.is_some()
        || patch.tags.is_some();
    let updated = st.db.update_memory(&id, patch).map_err(internal_err)?;
    match updated {
        Some(m) => {
            if needs_reembed {
                let allow_ext = !st.db.is_project_local_only(m.project_id.as_deref());
                let text = crate::embed::memory_embed_text(
                    (m.scope != "global")
                        .then_some(m.project_name.as_deref())
                        .flatten(),
                    &m.title,
                    &m.summary,
                    &m.content,
                    &m.tags,
                    &m.files,
                );
                if let Some(vec) = st
                    .embedder
                    .embed_for_index(&text, &settings, Some(&st.db), allow_ext)
                    .await
                {
                    let _ = st.db.set_memory_embedding_for_model(&m.id, &vec);
                }
            }
            let _ = st.events_tx.send(StreamEvent {
                kind: "memory_updated".into(),
                timestamp: Utc::now().to_rfc3339(),
                payload: serde_json::to_value(&m).unwrap_or_default(),
            });
            Ok(Json(json!({ "memory": m })))
        }
        None => Err((StatusCode::NOT_FOUND, "Memory not found".into())),
    }
}

async fn api_delete_memory(
    State(st): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let deleted = st.db.delete_memory(&id).map_err(internal_err)?;
    if deleted {
        let _ = st.events_tx.send(StreamEvent {
            kind: "memory_deleted".into(),
            timestamp: Utc::now().to_rfc3339(),
            payload: json!({ "id": id }),
        });
    }
    Ok(Json(json!({ "deleted": deleted })))
}

async fn api_memory_timeline(
    State(st): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let items = st.db.memory_timeline(&id, 5, 5).map_err(internal_err)?;
    Ok(Json(json!({ "timeline": items })))
}

async fn api_memory_context(
    State(st): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Value>, (StatusCode, String)> {
    match st.db.memory_context(&id).map_err(internal_err)? {
        Some(ctx) => Ok(Json(serde_json::to_value(ctx).unwrap_or_default())),
        None => Err((StatusCode::NOT_FOUND, "Memory not found".into())),
    }
}

async fn api_memory_graph(
    State(st): State<AppState>,
    Query(filter): Query<SearchFilter>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let q_vec = memory_query_embedding(&st, &filter).await?;
    let limit = filter.limit.unwrap_or(180);
    let graph = st
        .db
        .build_memory_graph_with_vector(&filter, limit, q_vec.as_ref())
        .map_err(internal_err)?;
    Ok(Json(serde_json::to_value(graph).unwrap_or_default()))
}

#[derive(Deserialize, Default)]
struct ReviewQuery {
    project_id: Option<String>,
}

#[derive(Deserialize)]
struct DismissReviewBody {
    fingerprint: String,
    project_id: String,
}

async fn api_get_review(
    State(st): State<AppState>,
    Query(q): Query<ReviewQuery>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let report = st
        .db
        .review_report(q.project_id.as_deref())
        .map_err(internal_err)?;
    Ok(Json(serde_json::to_value(report).unwrap_or_default()))
}

async fn api_dismiss_review(
    State(st): State<AppState>,
    Json(body): Json<DismissReviewBody>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let fp = body.fingerprint.trim();
    let pid = body.project_id.trim();
    if fp.is_empty() || pid.is_empty() || fp.len() > 128 || pid.len() > 128 {
        return Err(bad_request("Valid fingerprint and project_id are required"));
    }
    st.db.dismiss_review_item(fp, pid).map_err(internal_err)?;
    Ok(Json(json!({ "dismissed": true, "fingerprint": fp })))
}

async fn api_restore_review_dismissal(
    State(st): State<AppState>,
    AxumPath(fingerprint): AxumPath<String>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let fp = fingerprint.trim();
    if fp.is_empty() || fp.len() > 128 {
        return Err(bad_request("Valid fingerprint is required"));
    }
    let restored = st.db.restore_review_item(fp).map_err(internal_err)?;
    Ok(Json(json!({ "restored": restored, "fingerprint": fp })))
}

async fn api_clear_review_dismissals(
    State(st): State<AppState>,
    Query(q): Query<ReviewQuery>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let cleared = st
        .db
        .clear_review_dismissals(q.project_id.as_deref())
        .map_err(internal_err)?;
    Ok(Json(json!({ "cleared": cleared })))
}

#[derive(Deserialize)]
struct SessionsQuery {
    project_id: Option<String>,
    client: Option<String>,
    hide_empty: Option<bool>,
    limit: Option<usize>,
    offset: Option<usize>,
}

async fn api_list_sessions(
    State(st): State<AppState>,
    Query(q): Query<SessionsQuery>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let limit = q.limit.unwrap_or(12).clamp(1, 100);
    let offset = q.offset.unwrap_or(0);
    let (sessions, total) = st
        .db
        .list_sessions_paged(
            q.project_id.as_deref().filter(|s| !s.is_empty()),
            q.client.as_deref().filter(|s| !s.is_empty()),
            q.hide_empty.unwrap_or(false),
            limit,
            offset,
        )
        .map_err(internal_err)?;
    Ok(Json(json!({
        "sessions": sessions,
        "total": total,
        "limit": limit,
        "offset": offset,
    })))
}

#[derive(Deserialize)]
struct RawEventsQuery {
    project_id: Option<String>,
    client: Option<String>,
    kind: Option<String>,
    limit: Option<usize>,
    before: Option<String>,
}

async fn api_list_raw_events(
    State(st): State<AppState>,
    Query(q): Query<RawEventsQuery>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let limit = q.limit.unwrap_or(50).clamp(1, 200);
    let (events, total, next_cursor) = st
        .db
        .recent_raw_events_paged(
            q.project_id.as_deref().filter(|s| !s.is_empty()),
            q.client.as_deref().filter(|s| !s.is_empty()),
            q.kind.as_deref().filter(|s| !s.is_empty()),
            limit,
            q.before.as_deref().filter(|s| !s.is_empty()),
        )
        .map_err(internal_err)?;
    Ok(Json(json!({
        "events": events,
        "total": total,
        "limit": limit,
        "next_cursor": next_cursor,
    })))
}

async fn api_distill_session(
    State(st): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Json<Value> {
    st.distill.queue_session(id.clone());
    Json(json!({ "queued": true, "session_id": id }))
}

async fn api_retry_failed_batch(
    State(st): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let reset = st
        .db
        .retry_blocking_failed_batch(&id)
        .map_err(internal_err)?;
    if reset == 0 {
        return Ok(Json(json!({
            "retried": false,
            "session_id": id,
            "events": 0,
            "reason": "no_failed_batch",
        })));
    }
    st.distill.queue_session(id.clone());
    Ok(Json(json!({
        "retried": true,
        "session_id": id,
        "events": reset,
    })))
}

async fn api_discard_failed_batch(
    State(st): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let discarded = st
        .db
        .discard_blocking_failed_batch(&id)
        .map_err(internal_err)?;
    if discarded == 0 {
        return Ok(Json(json!({
            "discarded": false,
            "session_id": id,
            "events": 0,
            "reason": "no_failed_batch",
        })));
    }
    st.distill.queue_session(id.clone());
    Ok(Json(json!({
        "discarded": true,
        "session_id": id,
        "events": discarded,
    })))
}

async fn api_distill_flush(
    State(st): State<AppState>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let session_ids = st
        .db
        .sessions_with_any_pending_events(25)
        .map_err(internal_err)?;
    for sid in &session_ids {
        st.distill.queue_session(sid.clone());
    }
    Ok(Json(json!({
        "queued_sessions": session_ids.len(),
        "session_ids": session_ids
    })))
}

#[derive(Deserialize)]
struct ContextPreviewQuery {
    project_id: Option<String>,
}

async fn api_context_preview(
    State(st): State<AppState>,
    Query(q): Query<ContextPreviewQuery>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let settings = st.db.get_settings().map_err(internal_err)?;
    let (detail, _) = st
        .db
        .build_session_briefing_detailed(
            q.project_id.as_deref().filter(|s| !s.is_empty()),
            settings.session_start_token_budget,
        )
        .map_err(internal_err)?;
    Ok(Json(serde_json::to_value(detail).unwrap_or_default()))
}

#[derive(Deserialize)]
struct UsageQuery {
    limit: Option<usize>,
    offset: Option<usize>,
}

async fn api_usage_history(
    State(st): State<AppState>,
    Query(q): Query<UsageQuery>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let limit = q.limit.unwrap_or(50).clamp(1, 200);
    let offset = q.offset.unwrap_or(0);
    let (entries, total) = st
        .db
        .recent_usage_paged(limit, offset)
        .map_err(internal_err)?;
    Ok(Json(json!({
        "usage": entries,
        "total": total,
        "limit": limit,
        "offset": offset,
    })))
}

#[derive(Deserialize, Default)]
struct ProviderBalanceQuery {
    #[serde(default)]
    refresh: bool,
}

async fn api_provider_balance(
    State(st): State<AppState>,
    Query(q): Query<ProviderBalanceQuery>,
) -> Result<Json<ProviderBalanceView>, (StatusCode, String)> {
    let settings = st.db.get_settings().map_err(internal_err)?;
    let mut hasher = DefaultHasher::new();
    settings.provider.hash(&mut hasher);
    settings.effective_base_url().hash(&mut hasher);
    settings.api_key.hash(&mut hasher);
    let fp = hasher.finish();

    if !q.refresh {
        let guard = st.balance_cache.lock().await;
        if let Some((cached_fp, fetched_at, cached_view)) = guard.as_ref()
            && *cached_fp == fp
            && fetched_at.elapsed() < Duration::from_secs(60)
        {
            return Ok(Json(cached_view.clone()));
        }
    }

    let view = st.llm.fetch_provider_balance(&settings).await;
    *st.balance_cache.lock().await = Some((fp, Instant::now(), view.clone()));
    Ok(Json(view))
}

async fn api_get_settings(State(st): State<AppState>) -> Result<Json<Value>, (StatusCode, String)> {
    let settings = st.db.get_settings().map_err(internal_err)?;
    Ok(Json(
        serde_json::to_value(settings.redacted()).unwrap_or_default(),
    ))
}

async fn api_patch_settings(
    State(st): State<AppState>,
    Json(patch): Json<SettingsPatch>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let mut settings = st.db.get_settings().map_err(internal_err)?;
    settings.apply_patch(patch);
    st.db.save_settings(&settings).map_err(internal_err)?;
    *st.balance_cache.lock().await = None;
    if settings.embedding_mode == "local_onnx" {
        st.embedder.warm_local_async();
    }
    Ok(Json(
        serde_json::to_value(settings.redacted()).unwrap_or_default(),
    ))
}

async fn api_test_engine(
    State(st): State<AppState>,
    body: Bytes,
) -> Result<Json<ConnectionTestResult>, (StatusCode, String)> {
    let saved = st.db.get_settings().map_err(internal_err)?;
    let mut settings = saved.clone();
    if !body.iter().all(|b| b.is_ascii_whitespace()) {
        let patch: SettingsPatch = serde_json::from_slice(&body).map_err(|e| {
            (
                StatusCode::BAD_REQUEST,
                format!("Invalid test settings payload: {e}"),
            )
        })?;
        settings.apply_patch(patch);
    }
    let result = if settings.provider != "none"
        && st
            .db
            .usage_summary(&saved, st.embedder.status_label(&saved))
            .map_err(internal_err)?
            .budget_exhausted
    {
        ConnectionTestResult {
            ok: false,
            status: "budget_blocked",
            provider: settings.provider,
            model: settings.model,
            latency_ms: 0,
            input_tokens: 0,
            output_tokens: 0,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            estimated_cost_usd: 0.0,
            cost_known: true,
            message: "Today's saved token or USD limit was reached. Wait for the UTC reset or update the limit.".into(),
        }
    } else {
        st.llm.test_connection(&settings).await
    };
    if result.provider != "none" {
        st.db
            .record_usage(&UsageRecord {
                provider: &result.provider,
                model: &result.model,
                operation: "test",
                input_tokens: result.input_tokens,
                output_tokens: result.output_tokens,
                cache_read_tokens: result.cache_read_tokens,
                cache_creation_tokens: result.cache_creation_tokens,
                estimated_cost_usd: result.estimated_cost_usd,
                cost_known: result.cost_known,
                session_id: None,
                status: result.status,
                error_message: (!result.ok).then_some(result.message.as_str()),
            })
            .map_err(internal_err)?;
    }
    Ok(Json(result))
}

async fn api_list_connections(
    State(st): State<AppState>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let conns = st.connectors.inspect_all(&st.db).map_err(internal_err)?;
    Ok(Json(json!({ "connections": conns })))
}

async fn api_universal_snippets(State(st): State<AppState>) -> Json<Value> {
    Json(serde_json::to_value(st.connectors.universal_snippets()).unwrap_or_default())
}

async fn api_preview_connect(
    State(st): State<AppState>,
    AxumPath(client): AxumPath<String>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let preview = st
        .connectors
        .preview_connect(&client)
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    Ok(Json(serde_json::to_value(preview).unwrap_or_default()))
}

async fn api_connect_client(
    State(st): State<AppState>,
    AxumPath(client): AxumPath<String>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let conn = st
        .connectors
        .connect(&client, &st.db)
        .map_err(internal_err)?;
    let _ = st.events_tx.send(StreamEvent {
        kind: "connection_changed".into(),
        timestamp: Utc::now().to_rfc3339(),
        payload: serde_json::to_value(&conn).unwrap_or_default(),
    });
    Ok(Json(json!({ "connection": conn })))
}

async fn api_disconnect_client(
    State(st): State<AppState>,
    AxumPath(client): AxumPath<String>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let conn = st
        .connectors
        .disconnect(&client, &st.db)
        .map_err(internal_err)?;
    let _ = st.events_tx.send(StreamEvent {
        kind: "connection_changed".into(),
        timestamp: Utc::now().to_rfc3339(),
        payload: serde_json::to_value(&conn).unwrap_or_default(),
    });
    Ok(Json(json!({ "connection": conn })))
}

async fn api_ping_client(
    State(st): State<AppState>,
    AxumPath(client): AxumPath<String>,
) -> Result<Json<Value>, (StatusCode, String)> {
    // Run an actual MCP ping RPC probe + inspect client config without faking client heartbeats.
    let rpc = handle_rpc(
        json!({ "jsonrpc": "2.0", "id": "ping", "method": "ping" }),
        &st.db,
        &st.embedder,
        &st.events_tx,
        None,
    )
    .await;
    let mcp_ok = rpc.as_ref().and_then(|v| v.get("result")).is_some();
    let conns = st.connectors.inspect_all(&st.db).map_err(internal_err)?;
    let found = conns.into_iter().find(|c| c.client_id == client);
    let config_connected = found.as_ref().map(|c| c.connected).unwrap_or(false);
    Ok(Json(json!({
        "ok": mcp_ok && config_connected,
        "mcp_ok": mcp_ok,
        "config_connected": config_connected,
        "mcp_url": st.connectors.mcp_url(),
        "connection": found
    })))
}

async fn api_daemon_info(State(st): State<AppState>) -> Json<Value> {
    let autostart = st.autostart.status();
    let supervisor = crate::daemon::current_service_supervisor();
    Json(json!({
        "running": true,
        "pid": std::process::id(),
        "port": st.port,
        "version": env!("CARGO_PKG_VERSION"),
        "supervised": supervisor.is_some(),
        "supervisor": supervisor,
        "mcp_url": st.connectors.mcp_url(),
        "data_dir": st.data_dir.display().to_string(),
        "log_path": st.log_path.display().to_string(),
        "autostart": autostart,
    }))
}

async fn api_daemon_stop(State(st): State<AppState>) -> Json<Value> {
    tracing::info!(target: "ox1_memory::daemon", "Received /api/daemon/stop request");
    let tx = st.shutdown_tx.clone();
    tokio::spawn(async move {
        // Brief delay lets the HTTP 200 JSON response flush before tearing down listeners and SSE.
        tokio::time::sleep(Duration::from_millis(50)).await;
        let _ = tx.send(true);
    });
    Json(json!({ "stopping": true }))
}

#[derive(Deserialize)]
struct AutoStartBody {
    enabled: bool,
}

async fn api_daemon_autostart(
    State(st): State<AppState>,
    Json(body): Json<AutoStartBody>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let status = st
        .autostart
        .set_enabled(body.enabled)
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    Ok(Json(serde_json::to_value(status).unwrap_or_default()))
}

async fn api_updates_status(State(st): State<AppState>) -> Json<Value> {
    let status = st.updater.status().await;
    Json(serde_json::to_value(status).unwrap_or_default())
}

async fn api_updates_check(State(st): State<AppState>) -> Json<Value> {
    let status = st.updater.check_for_updates(true).await;
    Json(serde_json::to_value(status).unwrap_or_default())
}

async fn api_updates_apply(
    State(st): State<AppState>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let status = st.updater.start_self_update().await?;
    Ok(Json(serde_json::to_value(status).unwrap_or_default()))
}

#[derive(Deserialize)]
struct DismissUpdateBody {
    version: String,
}

async fn api_updates_dismiss(
    State(st): State<AppState>,
    Json(body): Json<DismissUpdateBody>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let status = st
        .updater
        .dismiss_version(&body.version)
        .await
        .map_err(internal_err)?;
    Ok(Json(serde_json::to_value(status).unwrap_or_default()))
}

async fn api_updates_ack_whats_new(
    State(st): State<AppState>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let status = st.updater.ack_whats_new().await.map_err(internal_err)?;
    Ok(Json(serde_json::to_value(status).unwrap_or_default()))
}

async fn api_updates_fetch_whats_new(
    State(st): State<AppState>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let status = st
        .updater
        .fetch_whats_new_for_current()
        .await
        .map_err(|e| (StatusCode::BAD_GATEWAY, e.to_string()))?;
    Ok(Json(serde_json::to_value(status).unwrap_or_default()))
}

async fn static_ui_handler(method: Method, uri: Uri) -> Response {
    if method != Method::GET && method != Method::HEAD {
        return StatusCode::NOT_FOUND.into_response();
    }

    let raw_path = uri.path().trim_start_matches('/');
    let path = if raw_path.is_empty() {
        "index.html"
    } else {
        raw_path
    };

    if let Some(file) = UiAssets::get(path) {
        let mime = mime_guess::from_path(path).first_or_octet_stream();
        let cache_control = if path.starts_with("assets/") {
            "public, max-age=31536000, immutable"
        } else {
            "no-cache"
        };
        return (
            [
                (header::CONTENT_TYPE, mime.as_ref().to_string()),
                (header::CACHE_CONTROL, cache_control.to_string()),
            ],
            file.data.into_owned(),
        )
            .into_response();
    }

    // Only fall back to index.html for known UI routes so OAuth discovery
    // (/.well-known/*, /register) and unknown API/asset paths return 404 instead of HTML.
    // Keep in sync with `Tab` in ui/src/App.tsx, or refreshing a new tab 404s.
    let route = raw_path.trim_end_matches('/');
    if !matches!(
        route,
        "stream" | "memories" | "connections" | "engine" | "onboarding"
    ) {
        return (StatusCode::NOT_FOUND, "Not found").into_response();
    }

    if let Some(index) = UiAssets::get("index.html") {
        return (
            [
                (header::CONTENT_TYPE, "text/html; charset=utf-8".to_string()),
                (header::CACHE_CONTROL, "no-cache".to_string()),
            ],
            index.data.into_owned(),
        )
            .into_response();
    }

    (StatusCode::NOT_FOUND, "UI assets not built").into_response()
}

fn bad_request(e: impl std::fmt::Display) -> (StatusCode, String) {
    (StatusCode::BAD_REQUEST, e.to_string())
}

fn internal_err(e: anyhow::Error) -> (StatusCode, String) {
    (StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
}

#[derive(Deserialize, Default)]
struct CreateBackupBody {
    keep: Option<usize>,
    kind: Option<String>,
}

async fn api_list_backups(State(st): State<AppState>) -> Result<Json<Value>, (StatusCode, String)> {
    let backups_dir = AppPaths::from_dir(st.data_dir.clone()).backups_dir;
    let backups_dir_c = backups_dir.clone();
    let backups = tokio::task::spawn_blocking(move || list_backups(&backups_dir_c))
        .await
        .map_err(|e| internal_err(e.into()))?
        .map_err(internal_err)?;
    Ok(Json(json!({
        "backups_dir": backups_dir.display().to_string(),
        "backups": backups
    })))
}

async fn api_create_backup(
    State(st): State<AppState>,
    body: Bytes,
) -> Result<Json<Value>, (StatusCode, String)> {
    let req_body: CreateBackupBody = if body.iter().all(|b| b.is_ascii_whitespace()) {
        CreateBackupBody::default()
    } else {
        serde_json::from_slice(&body)
            .map_err(|e| bad_request(format!("Invalid backup request JSON: {e}")))?
    };
    let keep = req_body.keep.unwrap_or(10).clamp(1, 100);
    let kind = req_body.kind.unwrap_or_else(|| "manual".into());
    let paths = AppPaths::from_dir(st.data_dir.clone());
    let db = st.db.clone();
    let res = tokio::task::spawn_blocking(move || {
        create_backup(&db, &paths.backups_dir, None, &kind, keep)
    })
    .await
    .map_err(|e| internal_err(e.into()))?
    .map_err(internal_err)?;
    Ok(Json(serde_json::to_value(res).unwrap_or_default()))
}

#[derive(Deserialize, Default)]
struct ExportQuery {
    project_id: Option<String>,
    format: Option<String>,
    include_recall_stats: Option<bool>,
    include_tombstones: Option<bool>,
    include_local_only: Option<bool>,
}

async fn api_export_bundle(
    State(st): State<AppState>,
    Query(q): Query<ExportQuery>,
) -> Result<Response, (StatusCode, String)> {
    let fmt = ExportFormat::parse(q.format.as_deref(), None).map_err(bad_request)?;
    let opts = ExportOptions {
        project_id: q.project_id.filter(|s| !s.trim().is_empty()),
        include_recall_stats: q.include_recall_stats.unwrap_or(true),
        include_tombstones: q.include_tombstones.unwrap_or(false),
        include_local_only: q.include_local_only.unwrap_or(false),
    };
    let db = st.db.clone();
    let payload = tokio::task::spawn_blocking(move || -> anyhow::Result<String> {
        let bundle = export_portable_bundle(&db, &opts)?;
        serialize_bundle(&bundle, fmt)
    })
    .await
    .map_err(|e| internal_err(e.into()))?
    .map_err(bad_request)?;

    let (content_type, filename) = match fmt {
        ExportFormat::Json => ("application/json; charset=utf-8", "0x1-memory-export.json"),
        ExportFormat::Jsonl => (
            "application/x-ndjson; charset=utf-8",
            "0x1-memory-export.jsonl",
        ),
    };
    Ok((
        [
            (header::CONTENT_TYPE, content_type.to_string()),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{filename}\""),
            ),
            (header::CACHE_CONTROL, "no-store".to_string()),
        ],
        payload,
    )
        .into_response())
}

#[derive(Deserialize, Default)]
struct ImportQuery {
    dry_run: Option<bool>,
    no_backup: Option<bool>,
}

#[derive(Deserialize)]
struct ImportRequestWrapper {
    payload: String,
    dry_run: Option<bool>,
    no_backup: Option<bool>,
    remap_projects: Option<HashMap<String, String>>,
}

async fn api_import_bundle(
    State(st): State<AppState>,
    Query(q): Query<ImportQuery>,
    body: Bytes,
) -> Result<Json<Value>, (StatusCode, String)> {
    let raw = String::from_utf8(body.to_vec())
        .map_err(|e| bad_request(format!("Import payload must be valid UTF-8: {e}")))?;

    let (payload_text, dry_run, no_backup, remap_projects) =
        if let Ok(wrapper) = serde_json::from_str::<ImportRequestWrapper>(&raw) {
            (
                wrapper.payload,
                wrapper.dry_run.or(q.dry_run).unwrap_or(false),
                wrapper.no_backup.or(q.no_backup).unwrap_or(false),
                wrapper.remap_projects.unwrap_or_default(),
            )
        } else {
            (
                raw,
                q.dry_run.unwrap_or(false),
                q.no_backup.unwrap_or(false),
                HashMap::new(),
            )
        };

    let bundle = parse_portable_payload(&payload_text).map_err(bad_request)?;
    let paths = AppPaths::from_dir(st.data_dir.clone());
    let db = st.db.clone();
    let report = tokio::task::spawn_blocking(move || {
        import_portable_bundle(
            &db,
            &paths.backups_dir,
            &bundle,
            &ImportOptions {
                dry_run,
                remap_projects,
                create_safety_backup: !no_backup,
                backup_kind: "pre-import".into(),
            },
        )
    })
    .await
    .map_err(|e| internal_err(e.into()))?
    .map_err(bad_request)?;

    if !report.dry_run
        && (report.memories_inserted + report.memories_updated + report.memories_tombstoned > 0)
    {
        let _ = st.events_tx.send(StreamEvent {
            kind: "memory_updated".into(),
            timestamp: Utc::now().to_rfc3339(),
            payload: json!({
                "source": "import",
                "inserted": report.memories_inserted,
                "updated": report.memories_updated,
                "tombstoned": report.memories_tombstoned,
            }),
        });
    }

    Ok(Json(serde_json::to_value(report).unwrap_or_default()))
}

async fn api_sync_status(State(st): State<AppState>) -> Result<Json<Value>, (StatusCode, String)> {
    let paths = AppPaths::from_dir(st.data_dir.clone());
    let status = st
        .vault_sync
        .status(&st.db, &paths)
        .await
        .map_err(internal_err)?;
    Ok(Json(serde_json::to_value(status).unwrap_or_default()))
}

async fn api_sync_config(
    State(st): State<AppState>,
    Json(patch): Json<SyncConfigPatch>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let paths = AppPaths::from_dir(st.data_dir.clone());
    let status = st
        .vault_sync
        .update_config(&st.db, &paths, patch)
        .await
        .map_err(bad_request)?;
    Ok(Json(serde_json::to_value(status).unwrap_or_default()))
}

#[derive(Deserialize, Default)]
struct SyncRunBody {
    pull: Option<bool>,
    push: Option<bool>,
    dry_run: Option<bool>,
    remap_projects: Option<HashMap<String, String>>,
}

async fn api_sync_run(
    State(st): State<AppState>,
    body: Bytes,
) -> Result<Json<Value>, (StatusCode, String)> {
    let req_body: SyncRunBody = if body.iter().all(|b| b.is_ascii_whitespace()) {
        SyncRunBody::default()
    } else {
        serde_json::from_slice(&body)
            .map_err(|e| bad_request(format!("Invalid sync run JSON: {e}")))?
    };
    let pull = req_body.pull.unwrap_or(true);
    let push = req_body.push.unwrap_or(true);
    let dry_run = req_body.dry_run.unwrap_or(false);
    let remap_projects = req_body.remap_projects.unwrap_or_default();

    let paths = AppPaths::from_dir(st.data_dir.clone());
    let report = st
        .vault_sync
        .run(
            &st.db,
            &paths,
            SyncRunOptions {
                pull,
                push,
                dry_run,
                remap_projects,
            },
        )
        .await
        .map_err(bad_request)?;

    if !report.dry_run
        && let Some(ref imp) = report.import_report
        && (imp.memories_inserted + imp.memories_updated + imp.memories_tombstoned > 0)
    {
        let _ = st.events_tx.send(StreamEvent {
            kind: "memory_updated".into(),
            timestamp: Utc::now().to_rfc3339(),
            payload: json!({
                "source": "sync",
                "inserted": imp.memories_inserted,
                "updated": imp.memories_updated,
                "tombstoned": imp.memories_tombstoned,
            }),
        });
    }

    Ok(Json(serde_json::to_value(report).unwrap_or_default()))
}

async fn api_sync_verify(State(st): State<AppState>) -> Result<Json<Value>, (StatusCode, String)> {
    let paths = AppPaths::from_dir(st.data_dir.clone());
    let report = st
        .vault_sync
        .verify(&st.db, &paths)
        .await
        .map_err(internal_err)?;
    Ok(Json(serde_json::to_value(report).unwrap_or_default()))
}

#[derive(Deserialize, Default)]
struct GenerateKeyBody {
    force: Option<bool>,
    key_path: Option<String>,
}

async fn api_sync_key_generate(
    State(st): State<AppState>,
    body: Bytes,
) -> Result<Json<Value>, (StatusCode, String)> {
    let req_body: GenerateKeyBody = if body.iter().all(|b| b.is_ascii_whitespace()) {
        GenerateKeyBody::default()
    } else {
        serde_json::from_slice(&body)
            .map_err(|e| bad_request(format!("Invalid keygen JSON: {e}")))?
    };
    let paths = AppPaths::from_dir(st.data_dir.clone());
    let generated = st
        .vault_sync
        .generate_key_and_save(
            &st.db,
            &paths,
            req_body.key_path,
            req_body.force.unwrap_or(false),
        )
        .await
        .map_err(bad_request)?;

    Ok(Json(serde_json::to_value(generated).unwrap_or_default()))
}

#[derive(Deserialize)]
struct ImportKeyBody {
    secret_key: String,
    key_path: Option<String>,
}

async fn api_sync_key_import(
    State(st): State<AppState>,
    Json(body): Json<ImportKeyBody>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let paths = AppPaths::from_dir(st.data_dir.clone());
    let (key_path, public_key) = st
        .vault_sync
        .import_key_and_save(&st.db, &paths, body.secret_key, body.key_path)
        .await
        .map_err(bad_request)?;

    Ok(Json(json!({
        "key_path": key_path,
        "public_key": public_key,
    })))
}
