use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use ox1_memory::clock::Clock;
use ox1_memory::connectors::ConnectorManager;
use ox1_memory::db::{MemoryDb, Replacement};
use ox1_memory::distill::spawn_distill_worker_with_clock_and_shutdown;
use ox1_memory::embed::Embedder;
use ox1_memory::hooks::HookState;
use ox1_memory::llm::MemoryLlmClient;
use ox1_memory::models::{Memory, NewMemoryInput, StreamEvent};
use ox1_memory::project::resolve_project;
use ox1_memory::server::{AppState, build_router};
use ox1_memory::updater::UpdateManager;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tempfile::tempdir;
use tokio::sync::broadcast;
use tower::ServiceExt;

fn test_state(tmp: &Path) -> AppState {
    let db = MemoryDb::open(&tmp.join("memory.db")).unwrap();
    db.save_settings(&ox1_memory::config::Settings::for_testing())
        .unwrap();
    let embedder = Embedder::new(tmp.join("models"));
    let llm = MemoryLlmClient::new();
    let (events_tx, _) = broadcast::channel::<StreamEvent>(32);
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let (_distill, _handle) = spawn_distill_worker_with_clock_and_shutdown(
        db.clone(),
        embedder.clone(),
        llm.clone(),
        events_tx.clone(),
        shutdown_rx,
        Clock::system(),
    );
    let connectors = ConnectorManager::new(
        tmp.join("home"),
        tmp.join("backups"),
        PathBuf::from("/usr/local/bin/0x1-memory"),
        10101,
    );
    let autostart = ox1_memory::daemon::AutoStartManager::for_testing(
        tmp.join("home"),
        PathBuf::from("/usr/local/bin/0x1-memory"),
        tmp.join("daemon.log"),
        10101,
        ox1_memory::daemon::AutoStartPlatform::MacOs,
    );
    let updater = Arc::new(UpdateManager::new(
        db.clone(),
        PathBuf::from("/usr/local/bin/0x1-memory"),
        tmp.to_path_buf(),
        tmp.join("daemon.log"),
        10101,
        shutdown_tx.clone(),
        events_tx.clone(),
    ));
    AppState {
        db,
        embedder,
        llm,
        distill: _distill,
        connectors,
        autostart,
        updater,
        events_tx,
        shutdown_tx,
        hook_state: HookState::default(),
        balance_cache: Arc::new(tokio::sync::Mutex::new(None)),
        vault_sync: ox1_memory::sync::VaultSync::new(),
        port: 10101,
        data_dir: tmp.to_path_buf(),
        log_path: tmp.join("daemon.log"),
    }
}

async fn body_json(resp: axum::response::Response) -> Value {
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap()
}

fn note(db: &MemoryDb, project: Option<&str>, title: &str, text: &str, status: &str) -> Memory {
    db.create_memory(
        NewMemoryInput {
            scope: project.map(|_| "project".into()).or(Some("global".into())),
            project_id: project.map(str::to_string),
            session_id: None,
            source_client: None,
            memory_type: "preference".into(),
            title: title.into(),
            summary: text.into(),
            content: text.into(),
            files: None,
            tags: None,
            status: Some(status.into()),
            supersedes_id: None,
        },
        None,
    )
    .unwrap()
}

fn add_prompt(db: &MemoryDb, project_id: &str, client: &str, ext_session: &str, prompt: &str) {
    let session = db
        .upsert_session(project_id, client, ext_session, None)
        .unwrap();
    db.insert_raw_event(
        &session.id,
        project_id,
        client,
        "prompt",
        None,
        &json!({ "prompt": prompt }).to_string(),
    )
    .unwrap();
}

#[test]
fn mcp_tools_stay_clean_without_cli_retrospective_advertisement() {
    let tools = ox1_memory::mcp::tool_definitions();
    let tools = tools.as_array().unwrap();
    assert_eq!(tools.len(), 5);
    let search = tools.iter().find(|t| t["name"] == "memory_search").unwrap();
    let description = search["description"].as_str().unwrap();
    assert!(!description.contains("ruminate"), "{description}");
    assert!(!description.contains("meditate"), "{description}");
}

#[test]
fn review_report_finds_recurring_prompts_and_isolates_projects() {
    let tmp = tempdir().unwrap();
    let dir_a = tmp.path().join("alpha");
    let dir_b = tmp.path().join("beta");
    std::fs::create_dir_all(&dir_a).unwrap();
    std::fs::create_dir_all(&dir_b).unwrap();

    let db = MemoryDb::open(&tmp.path().join("memory.db")).unwrap();
    let proj_a = db.upsert_project(&resolve_project(&dir_a)).unwrap();
    let proj_b = db.upsert_project(&resolve_project(&dir_b)).unwrap();

    // Known exact memory should be skipped by recurring prompts
    let known = "Run visual checks\nbefore publishing";
    note(&db, Some(&proj_a.id), "UI", known, "pinned");
    let related = note(
        &db,
        Some(&proj_a.id),
        "Verify migrations before release",
        "Only on Linux",
        "active",
    );

    // Known prompt repeated in 2 sessions -> skipped
    add_prompt(
        &db,
        &proj_a.id,
        "codex",
        "s1",
        "Run visual checks before publishing",
    );
    add_prompt(
        &db,
        &proj_a.id,
        "claude-code",
        "s2",
        "Run visual checks before publishing",
    );

    // Same-session repetition should only count as 1 session (not recurring)
    add_prompt(
        &db,
        &proj_a.id,
        "codex",
        "s1",
        "Format SQL queries uppercase",
    );
    add_prompt(
        &db,
        &proj_a.id,
        "codex",
        "s1",
        "Format SQL queries uppercase",
    );

    // Recurring across 2 distinct sessions in project A
    add_prompt(
        &db,
        &proj_a.id,
        "codex",
        "s1",
        "Always verify migrations before release",
    );
    add_prompt(
        &db,
        &proj_a.id,
        "claude-code",
        "s2",
        "Please verify migrations before release",
    );

    // Indonesian feedback recurring across 2 sessions
    add_prompt(
        &db,
        &proj_a.id,
        "codex",
        "s1",
        "Jangan langsung push ke main",
    );
    add_prompt(
        &db,
        &proj_a.id,
        "antigravity",
        "s2",
        "Jangan langsung push ke main ya",
    );

    // Automated host message must be ignored
    add_prompt(
        &db,
        &proj_a.id,
        "codex",
        "s1",
        "<task-notification>finished check</task-notification>",
    );
    add_prompt(
        &db,
        &proj_a.id,
        "claude-code",
        "s2",
        "<task-notification>finished check</task-notification>",
    );

    // Single-session cue -> feedback, not recurring
    add_prompt(
        &db,
        &proj_a.id,
        "codex",
        "s3",
        "Never disable strict lint checks",
    );

    // Same prompt once in A and once in B must NOT merge across projects
    add_prompt(&db, &proj_a.id, "codex", "s1", "Keep bundle scripts small");
    add_prompt(&db, &proj_b.id, "codex", "s9", "Keep bundle scripts small");

    let report_a = db.review_report(Some(&proj_a.id)).unwrap();
    assert_eq!(report_a.counts.recurring_prompts, 2);
    assert_eq!(report_a.recurring_prompts.len(), 2);
    let mig = report_a
        .recurring_prompts
        .iter()
        .find(|p| p.examples.iter().any(|e| e.excerpt.contains("migrations")))
        .expect("migrations pattern");
    assert_eq!(mig.session_count, 2);
    assert_eq!(mig.related.len(), 1);
    assert_eq!(mig.related[0].id, related.id);
    assert!(
        report_a
            .recurring_prompts
            .iter()
            .any(|p| p.examples.iter().any(|e| e.excerpt.contains("Jangan")))
    );
    assert_eq!(report_a.feedback.len(), 1);
    assert!(report_a.feedback[0].excerpt.contains("strict lint"));

    // All-projects view must still isolate projects (Keep bundle scripts small stays 1 session per project)
    let report_all = db.review_report(None).unwrap();
    assert_eq!(report_all.counts.recurring_prompts, 2);
    assert!(!report_all.recurring_prompts.iter().any(|p| {
        p.examples
            .iter()
            .any(|e| e.excerpt.contains("bundle scripts"))
    }));
}

#[test]
fn review_report_surfaces_corrections_duplicates_and_local_only_projects() {
    let tmp = tempdir().unwrap();
    let dir_a = tmp.path().join("alpha");
    let dir_b = tmp.path().join("beta");
    std::fs::create_dir_all(&dir_a).unwrap();
    std::fs::create_dir_all(&dir_b).unwrap();

    let db = MemoryDb::open(&tmp.path().join("memory.db")).unwrap();
    let proj_a = db.upsert_project(&resolve_project(&dir_a)).unwrap();
    let proj_b = db.upsert_project(&resolve_project(&dir_b)).unwrap();
    db.set_project_privacy(&proj_a.id, "local_only").unwrap();

    let pinned_rule = note(
        &db,
        Some(&proj_a.id),
        "Runtime",
        "Use Node 20 for builds",
        "pinned",
    );
    let newer_rule = note(
        &db,
        Some(&proj_a.id),
        "Runtime upgrade",
        "Switched builds to Node 22",
        "active",
    );
    let normal_old = note(
        &db,
        Some(&proj_a.id),
        "Timeout",
        "HTTP timeout is 5 seconds",
        "active",
    );
    let normal_new = note(
        &db,
        Some(&proj_a.id),
        "Timeout raised",
        "HTTP timeout is 15 seconds",
        "active",
    );

    db.apply_replacements(
        &newer_rule,
        &[Replacement {
            old_id: pinned_rule.id.clone(),
            full: false,
            pinned: true,
            quote: "Use Node 20".into(),
            now: "Switched builds to Node 22".into(),
        }],
        chrono::DateTime::parse_from_rfc3339("2026-06-01T10:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc),
    )
    .unwrap();
    db.apply_replacements(
        &normal_new,
        &[Replacement {
            old_id: normal_old.id.clone(),
            full: false,
            pinned: false,
            quote: "5 seconds".into(),
            now: "15 seconds".into(),
        }],
        chrono::DateTime::parse_from_rfc3339("2026-06-02T10:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc),
    )
    .unwrap();

    // Exact duplicate text in project A
    note(
        &db,
        Some(&proj_a.id),
        "Deploy order A",
        "Build UI before cargo test",
        "active",
    );
    note(
        &db,
        Some(&proj_a.id),
        "Deploy order B",
        "Build UI before cargo test",
        "active",
    );

    // Same title in project A
    note(
        &db,
        Some(&proj_a.id),
        "Database policy",
        "Always use WAL mode",
        "active",
    );
    note(
        &db,
        Some(&proj_a.id),
        "database policy",
        "Keep busy_timeout at 5000ms",
        "active",
    );

    // Identical note in project B must NOT duplicate against project A
    note(
        &db,
        Some(&proj_b.id),
        "Deploy order A",
        "Build UI before cargo test",
        "active",
    );

    // Works even for local_only projects (strictly localhost UI)
    let report = db.review_report(Some(&proj_a.id)).unwrap();
    assert_eq!(report.counts.corrections, 2);
    // Pinned correction must sort first
    assert_eq!(report.corrections[0].memory.id, pinned_rule.id);
    assert_eq!(report.corrections[0].other.id, newer_rule.id);
    assert_eq!(report.corrections[0].quote, "Use Node 20");
    assert_eq!(report.corrections[0].now, "Switched builds to Node 22");

    assert_eq!(report.counts.duplicates, 2);
    assert_eq!(report.duplicates[0].reason, "matching_text");
    assert_eq!(report.duplicates[1].reason, "same_title");
}

#[tokio::test]
async fn review_http_api_supports_dismiss_restore_clear_and_correction_resolution() {
    let tmp = tempdir().unwrap();
    let state = test_state(tmp.path());
    let proj_dir = tmp.path().join("repo");
    tokio::fs::create_dir_all(&proj_dir).await.unwrap();
    let proj = state
        .db
        .upsert_project(&resolve_project(&proj_dir))
        .unwrap();

    // Seed 1 correction + 1 recurring prompt
    let old = note(&state.db, Some(&proj.id), "Node", "Use Node 18", "pinned");
    let newer = note(
        &state.db,
        Some(&proj.id),
        "Node update",
        "Use Node 22",
        "active",
    );
    state
        .db
        .apply_replacements(
            &newer,
            &[Replacement {
                old_id: old.id.clone(),
                full: false,
                pinned: true,
                quote: "Use Node 18".into(),
                now: "Use Node 22".into(),
            }],
            chrono::DateTime::parse_from_rfc3339("2026-06-05T12:00:00Z")
                .unwrap()
                .with_timezone(&chrono::Utc),
        )
        .unwrap();
    add_prompt(
        &state.db,
        &proj.id,
        "codex",
        "s1",
        "Always run clippy before pushing",
    );
    add_prompt(
        &state.db,
        &proj.id,
        "claude-code",
        "s2",
        "Always run clippy before pushing",
    );

    let app = build_router(state.clone());

    // 1. GET /api/review returns both items
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/review?project_id={}", proj.id))
                .header("host", "127.0.0.1:10101")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let initial = body_json(resp).await;
    assert_eq!(initial["counts"]["corrections"], 1);
    assert_eq!(initial["counts"]["recurring_prompts"], 1);
    assert_eq!(initial["counts"]["total_all"], 2);
    let fp = initial["recurring_prompts"][0]["fingerprint"]
        .as_str()
        .unwrap()
        .to_string();

    // 2. Reject invalid empty dismiss payload
    let bad = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/review/dismiss")
                .header("host", "127.0.0.1:10101")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"fingerprint": "", "project_id": proj.id}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST);

    // 3. POST /api/review/dismiss hides the recurring prompt
    let dismissed = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/review/dismiss")
                .header("host", "127.0.0.1:10101")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"fingerprint": fp, "project_id": proj.id}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(dismissed.status(), StatusCode::OK);

    let after_dismiss = body_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/review?project_id={}", proj.id))
                    .header("host", "127.0.0.1:10101")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(after_dismiss["counts"]["recurring_prompts"], 0);
    assert_eq!(after_dismiss["counts"]["dismissed_count"], 1);

    // 4. DELETE /api/review/dismiss/{fp} restores it (Undo)
    let undo = app
        .clone()
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri(format!("/api/review/dismiss/{fp}"))
                .header("host", "127.0.0.1:10101")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(undo.status(), StatusCode::OK);
    assert_eq!(body_json(undo).await["restored"], true);

    let after_undo = body_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/review?project_id={}", proj.id))
                    .header("host", "127.0.0.1:10101")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(after_undo["counts"]["recurring_prompts"], 1);
    assert_eq!(after_undo["counts"]["dismissed_count"], 0);

    // 5. PATCH /api/memories/{old.id} dismiss_correction_by resolves the correction in Review
    let resolve = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PATCH")
                .uri(format!("/api/memories/{}", old.id))
                .header("host", "127.0.0.1:10101")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"dismiss_correction_by": newer.id}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resolve.status(), StatusCode::OK);

    let after_resolve = body_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/review?project_id={}", proj.id))
                    .header("host", "127.0.0.1:10101")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(after_resolve["counts"]["corrections"], 0);

    // 6. Dismiss again, then DELETE /api/review/dismiss clears project dismissals
    let _ = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/review/dismiss")
                .header("host", "127.0.0.1:10101")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"fingerprint": fp, "project_id": proj.id}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();

    let cleared = app
        .clone()
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri(format!("/api/review/dismiss?project_id={}", proj.id))
                .header("host", "127.0.0.1:10101")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(cleared.status(), StatusCode::OK);
    assert_eq!(body_json(cleared).await["cleared"], 1);

    // 7. Embedded index.html serves cleanly on localhost
    let index = app
        .oneshot(
            Request::builder()
                .uri("/")
                .header("host", "127.0.0.1:10101")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(index.status(), StatusCode::OK);
}
