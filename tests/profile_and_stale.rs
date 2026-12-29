use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use ox1_memory::backup::{
    ExportOptions, ImportOptions, export_portable_bundle, import_portable_bundle,
};
use ox1_memory::config::Settings;
use ox1_memory::connectors::ConnectorManager;
use ox1_memory::daemon::{AutoStartManager, AutoStartPlatform};
use ox1_memory::db::MemoryDb;
use ox1_memory::distill::spawn_distill_worker_with_shutdown;
use ox1_memory::embed::Embedder;
use ox1_memory::hooks::{HookState, handle_hook};
use ox1_memory::llm::MemoryLlmClient;
use ox1_memory::mcp::handle_rpc;
use ox1_memory::models::{NewMemoryInput, SearchFilter, StreamEvent, UpdateMemoryInput};
use ox1_memory::profile::{
    apply_profile_and_stale_rules, parse_stale_rules, plan_profile_apply_readonly,
    read_profile_readonly,
};
use ox1_memory::project::ProjectIdentity;
use ox1_memory::server::{AppState, build_router};
use ox1_memory::sync::VaultSync;
use ox1_memory::updater::UpdateManager;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use tempfile::tempdir;
use tokio::sync::broadcast;
use tower::ServiceExt;

const RAIHAN_PROFILE_PATH: &str =
    concat!(env!("CARGO_MANIFEST_DIR"), "/docs/drafts/raihan-profile.md");
const RAIHAN_STALE_PATH: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/docs/drafts/raihan-stale-rules.txt"
);

fn bin_path() -> &'static str {
    env!("CARGO_BIN_EXE_0x1-memory")
}

fn test_state(tmp: &Path) -> (AppState, tokio::task::JoinHandle<()>) {
    let db = MemoryDb::open(&tmp.join("memory.db")).unwrap();
    db.save_settings(&Settings::for_testing()).unwrap();
    let embedder = Embedder::new(tmp.join("models"));
    let llm = MemoryLlmClient::new();
    let (events_tx, _) = broadcast::channel::<StreamEvent>(32);
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let (distill, worker_handle) = spawn_distill_worker_with_shutdown(
        db.clone(),
        embedder.clone(),
        llm.clone(),
        events_tx.clone(),
        shutdown_rx,
    );
    let connectors = ConnectorManager::new(
        tmp.join("home"),
        tmp.join("backups"),
        PathBuf::from("/usr/local/bin/0x1-memory"),
        10101,
    );
    let autostart = AutoStartManager::for_testing(
        tmp.join("home"),
        PathBuf::from("/usr/local/bin/0x1-memory"),
        tmp.join("daemon.log"),
        10101,
        AutoStartPlatform::MacOs,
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
    (
        AppState {
            db,
            embedder,
            llm,
            distill,
            connectors,
            autostart,
            updater,
            events_tx,
            shutdown_tx,
            hook_state: HookState::default(),
            balance_cache: Arc::new(tokio::sync::Mutex::new(None)),
            vault_sync: VaultSync::new(),
            port: 10101,
            data_dir: tmp.to_path_buf(),
            log_path: tmp.join("daemon.log"),
        },
        worker_handle,
    )
}

async fn body_json(resp: axum::response::Response) -> Value {
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap()
}

fn dir_entries(dir: &Path) -> BTreeSet<String> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
        .collect()
}

fn add_global_memory(
    db: &MemoryDb,
    memory_type: &str,
    title: &str,
    summary: &str,
    content: &str,
) -> String {
    db.create_memory(
        NewMemoryInput {
            scope: Some("global".into()),
            project_id: None,
            session_id: None,
            source_client: Some("claude-code".into()),
            memory_type: memory_type.into(),
            title: title.into(),
            summary: summary.into(),
            content: content.into(),
            files: None,
            tags: None,
            status: Some("active".into()),
            supersedes_id: None,
        },
        None,
    )
    .unwrap()
    .id
}

fn seed_study_db(db: &MemoryDb) -> (String, Vec<String>) {
    let profile = std::fs::read_to_string(RAIHAN_PROFILE_PATH).unwrap();
    let stale_raw = std::fs::read_to_string(RAIHAN_STALE_PATH).unwrap();
    let rules = parse_stale_rules(&stale_raw).unwrap();

    // Seed 3 rules that will be marked stale by the draft stale rules file.
    let s1 = add_global_memory(
        db,
        "preference",
        "Always present weak options first",
        "Present weak options alongside strong ones for comparison",
        "Historical rule: present weak options during design reviews.",
    );
    let s2 = add_global_memory(
        db,
        "preference",
        "No quota-saving hacks on Claude or Codex",
        "Avoid no quota-saving hacks across sessions",
        "Old policy: no quota-saving hacks when scheduling model calls.",
    );
    let s3 = add_global_memory(
        db,
        "decision",
        "Owner push to main allowed directly",
        "Owner push to main without asking",
        "Legacy git rule: Owner push to main directly on solo repos.",
    );

    // Seed unrelated active memories to ensure search still behaves normally.
    add_global_memory(
        db,
        "architecture",
        "SQLite WAL mode for local daemon storage",
        "Daemon uses SQLite WAL with FTS5 and sqlite-vec",
        "Memory records are stored locally in memory.db.",
    );
    add_global_memory(
        db,
        "bugfix",
        "SSE shutdown stops hanging streams cleanly",
        "Broadcast channel checks shutdown watch before awaiting next event",
        "Prevents graceful shutdown hangs when browser tabs stay open.",
    );

    let report = apply_profile_and_stale_rules(db, Some(&profile), &rules).unwrap();
    assert!(report.profile_written);
    assert_eq!(report.marked_stale, 3);
    assert_eq!(report.skipped, 0);

    (profile.trim().to_string(), vec![s1, s2, s3])
}

#[test]
fn profile_store_read_and_briefing_rendering() {
    let tmp = tempdir().unwrap();
    let db_path = tmp.path().join("memory.db");
    let db = MemoryDb::open(&db_path).unwrap();

    // Unset profile yields empty briefing when no memories exist.
    assert_eq!(db.get_profile().unwrap(), None);
    let (empty_briefing, count) = db.build_session_briefing(None, 450).unwrap();
    assert!(empty_briefing.is_empty());
    assert_eq!(count, 0);

    // Setting profile makes even a memory-less briefing non-empty with ## Profile.
    let profile = "# Profil Raihan\n- Identitas: Raihan HD. Zona waktu Asia/Jakarta.";
    db.set_profile(profile).unwrap();
    assert_eq!(db.get_profile().unwrap().as_deref(), Some(profile));

    let (profile_only_briefing, count) = db.build_session_briefing(None, 450).unwrap();
    assert_eq!(count, 0);
    assert!(profile_only_briefing.contains("## Profile"));
    assert!(profile_only_briefing.contains("Raihan HD"));
    assert!(profile_only_briefing.contains("Asia/Jakarta"));

    // With pinned + active memories, ## Profile still appears BEFORE ## Pinned and other sections.
    db.create_memory(
        NewMemoryInput {
            scope: Some("global".into()),
            project_id: None,
            session_id: None,
            source_client: Some("codex".into()),
            memory_type: "preference".into(),
            title: "Pinned style note".into(),
            summary: "Keep diffs small".into(),
            content: "Always prefer minimal surgical diffs.".into(),
            files: None,
            tags: None,
            status: Some("pinned".into()),
            supersedes_id: None,
        },
        None,
    )
    .unwrap();
    let stale_id = add_global_memory(
        &db,
        "preference",
        "Obsolete rule to hide",
        "Should never appear in briefing once stale",
        "Old rule body",
    );
    assert!(
        db.mark_memory_stale(&stale_id, "2026-12-29", "no longer in force")
            .unwrap()
    );

    let (full_briefing, mem_count) = db.build_session_briefing(None, 600).unwrap();
    assert_eq!(mem_count, 1);
    let prof_pos = full_briefing.find("## Profile").unwrap();
    let pinned_pos = full_briefing.find("## Pinned").unwrap();
    assert!(prof_pos < pinned_pos, "Profile must render before Pinned");
    assert!(full_briefing.contains("Pinned style note"));
    assert!(!full_briefing.contains("Obsolete rule to hide"));
}

#[tokio::test]
async fn profile_present_in_mcp_http_and_prompt_recall_but_not_on_skipped_prompts() {
    let tmp = tempdir().unwrap();
    let repo_dir = tmp.path().join("demo-repo");
    tokio::fs::create_dir_all(&repo_dir).await.unwrap();
    let (state, _worker) = test_state(tmp.path());
    let app = build_router(state.clone());

    let profile_text = "# Profil Raihan\n- Identitas: Raihan HD. Zona waktu Asia/Jakarta.";
    state.db.set_profile(profile_text).unwrap();

    let proj = ox1_memory::project::resolve_project(&repo_dir);
    state.db.upsert_project(&proj).unwrap();
    let active_id = state
        .db
        .create_memory(
            NewMemoryInput {
                scope: Some("project".into()),
                project_id: Some(proj.id.clone()),
                session_id: None,
                source_client: Some("codex".into()),
                memory_type: "architecture".into(),
                title: "Auth middleware refresh cookie rotation".into(),
                summary: "Uses httpOnly refresh cookies for auth sessions".into(),
                content: "Refresh tokens rotate on every /auth/refresh call.".into(),
                files: None,
                tags: None,
                status: Some("active".into()),
                supersedes_id: None,
            },
            None,
        )
        .unwrap()
        .id;

    // 1. MCP memory_search includes top-level "profile".
    let search_resp = handle_rpc(
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "memory_search",
                "arguments": { "query": "refresh cookie" }
            }
        }),
        &state.db,
        &state.embedder,
        &state.events_tx,
        Some("codex"),
    )
    .await
    .unwrap();
    let search_payload: Value = serde_json::from_str(
        search_resp["result"]["content"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(search_payload["profile"].as_str(), Some(profile_text));
    assert_eq!(search_payload["count"], json!(1));

    // 2. MCP memory_get includes top-level "profile".
    let get_resp = handle_rpc(
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "memory_get",
                "arguments": { "ids": [active_id] }
            }
        }),
        &state.db,
        &state.embedder,
        &state.events_tx,
        Some("codex"),
    )
    .await
    .unwrap();
    let get_payload: Value =
        serde_json::from_str(get_resp["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(get_payload["profile"].as_str(), Some(profile_text));
    assert_eq!(get_payload["count"], json!(1));

    // 3. HTTP GET /api/memories includes "profile" and keeps "memories" intact.
    let http_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/memories?query=refresh+cookie")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(http_resp.status(), StatusCode::OK);
    let http_json = body_json(http_resp).await;
    assert_eq!(http_json["profile"].as_str(), Some(profile_text));
    assert_eq!(http_json["memories"].as_array().unwrap().len(), 1);

    // 4. Prompt recall prepends profile when recall injects context.
    let matched_hook = handle_hook(
        "claude",
        Some("UserPromptSubmit"),
        json!({
            "cwd": repo_dir.to_string_lossy(),
            "session_id": "sess-1",
            "prompt": "How does auth middleware refresh cookie rotation work?"
        }),
        &state.db,
        &state.embedder,
        &state.distill,
        &state.events_tx,
        &state.hook_state,
    )
    .await;
    let injected = matched_hook["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .expect("expected prompt recall injection");
    let profile_idx = injected
        .find("## Profile")
        .expect("profile missing in recall");
    let recall_idx = injected
        .find("Relevant cross-agent memories")
        .expect("recall header missing");
    assert!(profile_idx < recall_idx);
    assert!(injected.contains("Raihan HD"));

    // 5. Skipped trivial prompt must NOT inject profile or anything else.
    let skipped_hook = handle_hook(
        "claude",
        Some("UserPromptSubmit"),
        json!({
            "cwd": repo_dir.to_string_lossy(),
            "session_id": "sess-1",
            "prompt": "ok thanks"
        }),
        &state.db,
        &state.embedder,
        &state.distill,
        &state.events_tx,
        &state.hook_state,
    )
    .await;
    assert_eq!(skipped_hook, json!({}));

    let _ = state.shutdown_tx.send(true);
}

#[test]
fn stale_status_excluded_by_default_visible_with_include_inactive_and_survives_export_import() {
    let tmp_a = tempdir().unwrap();
    let tmp_b = tempdir().unwrap();
    let db_a = MemoryDb::open(&tmp_a.path().join("memory.db")).unwrap();
    let db_b = MemoryDb::open(&tmp_b.path().join("memory.db")).unwrap();

    db_a.upsert_project(&ProjectIdentity {
        id: "proj_sync".into(),
        name: "sync-repo".into(),
        remote_url: Some("github.com/raihan0x1/sync-repo".into()),
        root_path: "/tmp/sync-repo".into(),
        branch: Some("main".into()),
    })
    .unwrap();

    let id = add_global_memory(
        &db_a,
        "preference",
        "Owner push to main allowed",
        "Direct push to main without review",
        "Owner push to main is allowed in older workflow.",
    );
    assert!(
        db_a.mark_memory_stale(
            &id,
            "2026-12-29",
            "no longer in force (Raihan, 29 Dec 2026)"
        )
        .unwrap()
    );
    // Marking again is a no-op (skips already stale).
    assert!(
        !db_a
            .mark_memory_stale(&id, "2026-12-30", "duplicate")
            .unwrap()
    );

    // Excluded from normal search.
    let normal = db_a
        .search_memories(
            &SearchFilter {
                query: Some("Owner push to main".into()),
                ..Default::default()
            },
            None,
        )
        .unwrap();
    assert!(normal.is_empty());

    // Visible with include_inactive=true, carrying stale_at + stale_reason.
    let with_inactive = db_a
        .search_memories(
            &SearchFilter {
                query: Some("Owner push to main".into()),
                include_inactive: Some(true),
                ..Default::default()
            },
            None,
        )
        .unwrap();
    assert_eq!(with_inactive.len(), 1);
    assert_eq!(with_inactive[0].id, id);
    assert_eq!(with_inactive[0].status, "stale");
    assert_eq!(with_inactive[0].stale_at.as_deref(), Some("2026-12-29"));
    assert_eq!(
        with_inactive[0].stale_reason.as_deref(),
        Some("no longer in force (Raihan, 29 Dec 2026)")
    );

    // Export from DB A and import into DB B: stale status & metadata survive intact.
    let bundle = export_portable_bundle(&db_a, &ExportOptions::default()).unwrap();
    assert_eq!(bundle.memories.len(), 1);
    assert_eq!(bundle.memories[0].status, "stale");
    assert_eq!(bundle.memories[0].stale_at.as_deref(), Some("2026-12-29"));

    let report = import_portable_bundle(
        &db_b,
        &tmp_b.path().join("backups"),
        &bundle,
        &ImportOptions {
            create_safety_backup: false,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(report.memories_inserted, 1);

    let imported = db_b.get_memories_by_ids(std::slice::from_ref(&id)).unwrap();
    assert_eq!(imported.len(), 1);
    assert_eq!(imported[0].status, "stale");
    assert_eq!(imported[0].stale_at.as_deref(), Some("2026-12-29"));
    assert_eq!(
        imported[0].stale_reason.as_deref(),
        Some("no longer in force (Raihan, 29 Dec 2026)")
    );

    // Equal-timestamp tie-breaker: stale beats active.
    let mut active_bundle = bundle.clone();
    active_bundle.memories[0].status = "active".into();
    active_bundle.memories[0].stale_at = None;
    active_bundle.memories[0].stale_reason = None;
    let tie_report = import_portable_bundle(
        &db_b,
        &tmp_b.path().join("backups"),
        &active_bundle,
        &ImportOptions {
            create_safety_backup: false,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(tie_report.memories_skipped_older, 1);
    assert_eq!(db_b.get_memories_by_ids(&[id]).unwrap()[0].status, "stale");
}

#[tokio::test]
async fn raihan_study_question_set_surfaces_profile_and_hides_stale_rules() {
    let tmp = tempdir().unwrap();
    let (state, _worker) = test_state(tmp.path());
    let app = build_router(state.clone());

    let (expected_profile, stale_ids) = seed_study_db(&state.db);
    let stale_phrases = [
        "present weak options",
        "no quota-saving hacks",
        "Owner push to main",
    ];

    // 12 questions covering every fact in Raihan's profile.
    let questions: &[(&str, &str)] = &[
        ("who is Raihan", "Raihan HD"),
        ("what is Raihan timezone", "Asia/Jakarta"),
        ("what language does Raihan use", "Bahasa Indonesia"),
        (
            "what is Raihan answer style",
            "Gaya santai dan singkat, jawaban dulu",
        ),
        (
            "what are the push and deploy rules",
            "tidak push ke main atau deploy tanpa persetujuan Raihan",
        ),
        ("how is code work done", "Kerja kode lewat Orca"),
        (
            "which model is the main workhorse",
            "Neon jadi tenaga utama",
        ),
        (
            "how should Codex be used",
            "Codex untuk langkah berat, perhatikan limit 5 jam",
        ),
        ("what devices does Raihan have", "MacBook untuk dev"),
        (
            "which machine runs backtests",
            "Raihan-PC (WSL2) untuk backtest",
        ),
        (
            "what subscriptions does Raihan have",
            "Claude Code, Antigravity, Codex. OpenCode tidak dipakai",
        ),
        (
            "what are Raihan active projects",
            "hanster, crypto-trading-bot, 0x1-ai-memory",
        ),
    ];
    assert_eq!(questions.len(), 12);

    // SessionStart briefing carries the profile and omits all stale rules.
    let (briefing, _) = state.db.build_session_briefing(None, 600).unwrap();
    assert!(briefing.contains("## Profile"));
    for (_, expected_fact) in questions {
        assert!(
            briefing.contains(expected_fact),
            "briefing missing fact: {expected_fact}"
        );
    }
    for stale_phrase in stale_phrases {
        assert!(
            !briefing
                .to_lowercase()
                .contains(&stale_phrase.to_lowercase()),
            "briefing leaked stale rule: {stale_phrase}"
        );
    }

    for (idx, (question, expected_fact)) in questions.iter().enumerate() {
        // MCP memory_search
        let mcp_resp = handle_rpc(
            json!({
                "jsonrpc": "2.0",
                "id": idx + 1,
                "method": "tools/call",
                "params": {
                    "name": "memory_search",
                    "arguments": { "query": question }
                }
            }),
            &state.db,
            &state.embedder,
            &state.events_tx,
            Some("antigravity"),
        )
        .await
        .unwrap();
        let mcp_payload: Value =
            serde_json::from_str(mcp_resp["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(
            mcp_payload["profile"].as_str(),
            Some(expected_profile.as_str()),
            "MCP search missing profile for question: {question}"
        );
        assert!(
            mcp_payload["profile"]
                .as_str()
                .unwrap()
                .contains(expected_fact),
            "MCP profile missing fact '{expected_fact}' for question: {question}"
        );
        for row in mcp_payload["results"].as_array().unwrap() {
            let id = row["id"].as_str().unwrap_or("");
            assert!(
                !stale_ids.iter().any(|s| s == id),
                "MCP search returned stale rule {id} for question: {question}"
            );
            assert_ne!(row["status"].as_str(), Some("stale"));
        }

        // HTTP GET /api/memories
        let encoded_q = question.replace(' ', "+");
        let http_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/memories?query={encoded_q}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(http_resp.status(), StatusCode::OK);
        let http_json = body_json(http_resp).await;
        assert_eq!(
            http_json["profile"].as_str(),
            Some(expected_profile.as_str()),
            "HTTP search missing profile for question: {question}"
        );
        assert!(
            http_json["profile"]
                .as_str()
                .unwrap()
                .contains(expected_fact)
        );
        for row in http_json["memories"].as_array().unwrap() {
            let id = row["id"].as_str().unwrap_or("");
            assert!(
                !stale_ids.iter().any(|s| s == id),
                "HTTP search returned stale rule {id} for question: {question}"
            );
            assert_ne!(row["status"].as_str(), Some("stale"));
        }
    }

    // Explicit include_inactive=true surfaces all 3 stale rules with status "stale".
    let inactive_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/memories?include_inactive=true&limit=20")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(inactive_resp.status(), StatusCode::OK);
    let inactive_json = body_json(inactive_resp).await;
    let stale_rows: Vec<&Value> = inactive_json["memories"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["status"].as_str() == Some("stale"))
        .collect();
    assert_eq!(stale_rows.len(), 3);
    for row in stale_rows {
        assert!(row["stale_at"].as_str().is_some());
        assert!(
            row["stale_reason"]
                .as_str()
                .unwrap()
                .contains("no longer in force")
        );
    }

    let _ = state.shutdown_tx.send(true);
}

#[test]
fn cli_profile_is_strictly_readonly_and_tolerates_legacy_db() {
    let tmp = tempdir().unwrap();
    let db_path = tmp.path().join("memory.db");

    // Create a legacy v1 SQLite DB (older schema: has memories + memories_fts, but lacks
    // stale_at, stale_reason, deleted_at, corrections_json, corrected_at, and 'profile' setting).
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "
            CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
            CREATE TABLE memories (
                id TEXT PRIMARY KEY,
                scope TEXT NOT NULL,
                project_id TEXT,
                session_id TEXT,
                source_client TEXT NOT NULL,
                memory_type TEXT NOT NULL,
                title TEXT NOT NULL,
                summary TEXT NOT NULL,
                content TEXT NOT NULL,
                files_json TEXT NOT NULL DEFAULT '[]',
                tags_json TEXT NOT NULL DEFAULT '[]',
                status TEXT NOT NULL DEFAULT 'active',
                superseded_by TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE VIRTUAL TABLE memories_fts USING fts5(
                title, summary, content, tags_json, files_json,
                content='memories', content_rowid='rowid', tokenize='unicode61'
            );
            CREATE TRIGGER memories_ai AFTER INSERT ON memories BEGIN
                INSERT INTO memories_fts(rowid, title, summary, content, tags_json, files_json)
                VALUES (new.rowid, new.title, new.summary, new.content, new.tags_json, new.files_json);
            END;
            CREATE TRIGGER memories_ad AFTER DELETE ON memories BEGIN
                INSERT INTO memories_fts(memories_fts, rowid, title, summary, content, tags_json, files_json)
                VALUES ('delete', old.rowid, old.title, old.summary, old.content, old.tags_json, old.files_json);
            END;
            CREATE TRIGGER memories_au AFTER UPDATE ON memories BEGIN
                INSERT INTO memories_fts(memories_fts, rowid, title, summary, content, tags_json, files_json)
                VALUES ('delete', old.rowid, old.title, old.summary, old.content, old.tags_json, old.files_json);
                INSERT INTO memories_fts(rowid, title, summary, content, tags_json, files_json)
                VALUES (new.rowid, new.title, new.summary, new.content, new.tags_json, new.files_json);
            END;
            INSERT INTO memories(id, scope, source_client, memory_type, title, summary, content, status, created_at, updated_at)
            VALUES ('mem_legacy_1', 'global', 'claude-code', 'preference', 'Owner push to main', 'Legacy rule', 'Owner push to main directly', 'active', '2026-12-01T00:00:00Z', '2026-12-01T00:00:00Z');
            ",
        )
        .unwrap();
    }

    let bytes_before = std::fs::read(&db_path).unwrap();
    let mtime_before = std::fs::metadata(&db_path).unwrap().modified().unwrap();
    let entries_before = dir_entries(tmp.path());

    // 1. `0x1-memory profile` on legacy DB with unset profile succeeds strictly read-only.
    let out = Command::new(bin_path())
        .env("OX1_MEMORY_DATA_DIR", tmp.path())
        .env("OX1_MEMORY_DISABLE_ONNX", "1")
        .arg("profile")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("No profile set."), "stdout: {stdout}");
    assert_eq!(std::fs::read(&db_path).unwrap(), bytes_before);
    assert_eq!(
        std::fs::metadata(&db_path).unwrap().modified().unwrap(),
        mtime_before
    );
    assert_eq!(dir_entries(tmp.path()), entries_before);

    // 2. `0x1-memory profile apply` (default dry-run) on legacy DB prints preview and changes NOTHING.
    let dry = Command::new(bin_path())
        .env("OX1_MEMORY_DATA_DIR", tmp.path())
        .env("OX1_MEMORY_DISABLE_ONNX", "1")
        .args([
            "profile",
            "apply",
            "--profile-file",
            RAIHAN_PROFILE_PATH,
            "--stale-file",
            RAIHAN_STALE_PATH,
        ])
        .output()
        .unwrap();
    assert!(
        dry.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&dry.stderr)
    );
    let dry_out = String::from_utf8_lossy(&dry.stdout);
    assert!(dry_out.contains("[DRY-RUN]"));
    assert!(dry_out.contains("# Profil Raihan"));
    assert!(dry_out.contains("mem_legacy_1"));
    assert!(dry_out.contains("nothing was written"));
    assert_eq!(std::fs::read(&db_path).unwrap(), bytes_before);
    assert_eq!(
        std::fs::metadata(&db_path).unwrap().modified().unwrap(),
        mtime_before
    );
    assert_eq!(dir_entries(tmp.path()), entries_before);

    // 3. `0x1-memory profile apply --apply` runs migrations on legacy DB, stores profile, marks stale, keeps row.
    let applied = Command::new(bin_path())
        .env("OX1_MEMORY_DATA_DIR", tmp.path())
        .env("OX1_MEMORY_DISABLE_ONNX", "1")
        .args([
            "profile",
            "apply",
            "--profile-file",
            RAIHAN_PROFILE_PATH,
            "--stale-file",
            RAIHAN_STALE_PATH,
            "--apply",
        ])
        .output()
        .unwrap();
    assert!(
        applied.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&applied.stderr)
    );
    let applied_out = String::from_utf8_lossy(&applied.stdout);
    assert!(applied_out.contains("profile_written=true"));
    assert!(applied_out.contains("marked_stale=1"));

    // Snapshot DB after --apply, then verify `0x1-memory profile` reads it strictly read-only!
    let bytes_after_apply = std::fs::read(&db_path).unwrap();
    let mtime_after_apply = std::fs::metadata(&db_path).unwrap().modified().unwrap();
    let entries_after_apply = dir_entries(tmp.path());

    let read_out = Command::new(bin_path())
        .env("OX1_MEMORY_DATA_DIR", tmp.path())
        .env("OX1_MEMORY_DISABLE_ONNX", "1")
        .arg("profile")
        .output()
        .unwrap();
    assert!(read_out.status.success());
    let prof_stdout = String::from_utf8_lossy(&read_out.stdout);
    assert!(prof_stdout.contains("# Profil Raihan"));
    assert!(prof_stdout.contains("Asia/Jakarta"));
    assert_eq!(std::fs::read(&db_path).unwrap(), bytes_after_apply);
    assert_eq!(
        std::fs::metadata(&db_path).unwrap().modified().unwrap(),
        mtime_after_apply
    );
    assert_eq!(dir_entries(tmp.path()), entries_after_apply);

    // Row was NOT deleted, is now stale with date + reason, and re-running --apply skips it.
    assert_eq!(
        read_profile_readonly(&db_path).unwrap().as_deref(),
        Some(std::fs::read_to_string(RAIHAN_PROFILE_PATH).unwrap().trim())
    );
    let rules = parse_stale_rules(&std::fs::read_to_string(RAIHAN_STALE_PATH).unwrap()).unwrap();
    let plan_after = plan_profile_apply_readonly(&db_path, None, &rules).unwrap();
    assert_eq!(plan_after.matches.len(), 1);
    assert_eq!(plan_after.matches[0].memory_id, "mem_legacy_1");
    assert_eq!(plan_after.matches[0].status, "stale");
    assert!(plan_after.matches[0].would_skip);

    let reapplied = Command::new(bin_path())
        .env("OX1_MEMORY_DATA_DIR", tmp.path())
        .env("OX1_MEMORY_DISABLE_ONNX", "1")
        .args([
            "profile",
            "apply",
            "--stale-file",
            RAIHAN_STALE_PATH,
            "--apply",
        ])
        .output()
        .unwrap();
    assert!(reapplied.status.success());
    let reapplied_out = String::from_utf8_lossy(&reapplied.stdout);
    assert!(reapplied_out.contains("marked_stale=0"));
    assert!(reapplied_out.contains("skipped=1"));
}

#[tokio::test]
async fn cli_search_with_include_stale_via_ephemeral_server_and_direct_sqlite() {
    let tmp = tempdir().unwrap();
    let (mut state, _worker) = test_state(tmp.path());
    seed_study_db(&state.db);

    // Start an ephemeral test server bound to 127.0.0.1:0 (never touches port 10101).
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    state.port = port;
    let mut shutdown_rx = state.shutdown_tx.subscribe();
    let shutdown_tx = state.shutdown_tx.clone();
    let app = build_router(state);
    let server = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                while !*shutdown_rx.borrow() {
                    if shutdown_rx.changed().await.is_err() {
                        break;
                    }
                }
            })
            .await
            .unwrap();
    });

    // 1. CLI search via daemon HTTP (normal): shows profile, excludes stale rule.
    let tmp_path = tmp.path().to_path_buf();
    let normal_out = tokio::task::spawn_blocking(move || {
        Command::new(bin_path())
            .env("OX1_MEMORY_DATA_DIR", &tmp_path)
            .env("OX1_MEMORY_DISABLE_ONNX", "1")
            .args(["search", "Owner push to main", "--port", &port.to_string()])
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    assert!(normal_out.status.success());
    let normal_stdout = String::from_utf8_lossy(&normal_out.stdout);
    assert!(normal_stdout.contains("## Profile"));
    assert!(normal_stdout.contains("Raihan HD"));
    assert!(normal_stdout.contains("No matching memories."));
    assert!(!normal_stdout.contains("[STALE"));

    // 2. CLI search via daemon HTTP (--include-stale): shows stale row with date + reason label.
    let tmp_path = tmp.path().to_path_buf();
    let stale_out = tokio::task::spawn_blocking(move || {
        Command::new(bin_path())
            .env("OX1_MEMORY_DATA_DIR", &tmp_path)
            .env("OX1_MEMORY_DISABLE_ONNX", "1")
            .args([
                "search",
                "Owner push to main",
                "--include-stale",
                "--port",
                &port.to_string(),
            ])
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    assert!(stale_out.status.success());
    let stale_stdout = String::from_utf8_lossy(&stale_out.stdout);
    assert!(stale_stdout.contains("## Profile"));
    assert!(stale_stdout.contains("Owner push to main"));
    assert!(stale_stdout.contains("[STALE 2026-12-29: no longer in force (Raihan, 29 Dec 2026)]"));

    let _ = shutdown_tx.send(true);
    let _ = server.await;

    // 3. Direct SQLite fallback (server stopped, port closed) also respects --include-stale & label.
    let tmp_path = tmp.path().to_path_buf();
    let fallback_out = tokio::task::spawn_blocking(move || {
        Command::new(bin_path())
            .env("OX1_MEMORY_DATA_DIR", &tmp_path)
            .env("OX1_MEMORY_DISABLE_ONNX", "1")
            .args([
                "search",
                "present weak options",
                "--include-stale",
                "--port",
                &port.to_string(),
            ])
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    assert!(fallback_out.status.success());
    let fallback_stdout = String::from_utf8_lossy(&fallback_out.stdout);
    assert!(fallback_stdout.contains("## Profile"));
    assert!(
        fallback_stdout.contains("[STALE 2026-12-27: no longer in force (Raihan, 29 Dec 2026)]")
    );
}

#[test]
fn profile_apply_skips_archived_and_superseded_and_shows_per_rule_counts_in_dry_run() {
    let tmp = tempdir().unwrap();
    let db_path = tmp.path().join("memory.db");
    let db = MemoryDb::open(&db_path).unwrap();

    let active_id = add_global_memory(
        &db,
        "preference",
        "Legacy deploy workflow active",
        "Uses legacy deploy workflow on staging",
        "Run legacy deploy workflow manually.",
    );
    let archived_id = add_global_memory(
        &db,
        "preference",
        "Legacy deploy workflow archived",
        "Archived legacy deploy workflow note",
        "Old archived legacy deploy workflow.",
    );
    db.update_memory(
        &archived_id,
        UpdateMemoryInput {
            status: Some("archived".into()),
            ..Default::default()
        },
    )
    .unwrap();

    let superseded_id = add_global_memory(
        &db,
        "decision",
        "Legacy deploy workflow superseded",
        "Superseded legacy deploy workflow decision",
        "Replaced legacy deploy workflow decision.",
    );
    db.create_memory(
        NewMemoryInput {
            scope: Some("global".into()),
            project_id: None,
            session_id: None,
            source_client: Some("codex".into()),
            memory_type: "decision".into(),
            title: "Modern CI deploy pipeline".into(),
            summary: "Replaces the old workflow".into(),
            content: "Automated release pipeline.".into(),
            files: None,
            tags: None,
            status: Some("active".into()),
            supersedes_id: Some(superseded_id.clone()),
        },
        None,
    )
    .unwrap();

    let already_stale_id = add_global_memory(
        &db,
        "preference",
        "Legacy deploy workflow stale",
        "Already marked stale",
        "Previously retired legacy deploy workflow.",
    );
    assert!(
        db.mark_memory_stale(&already_stale_id, "2026-12-20", "earlier retirement")
            .unwrap()
    );

    let rules_path = tmp.path().join("rules.txt");
    std::fs::write(
        &rules_path,
        "legacy deploy workflow | 2026-12-29 | replaced by CI\n\
         nonexistent phrase xyz | 2026-12-29 | unused rule\n",
    )
    .unwrap();

    // Dry-run must report per-rule counts and mark archived/superseded/stale as SKIP.
    let dry = Command::new(bin_path())
        .env("OX1_MEMORY_DATA_DIR", tmp.path())
        .env("OX1_MEMORY_DISABLE_ONNX", "1")
        .args([
            "profile",
            "apply",
            "--db",
            db_path.to_str().unwrap(),
            "--stale-file",
            rules_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        dry.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&dry.stderr)
    );
    let dry_out = String::from_utf8_lossy(&dry.stdout);
    assert!(
        dry_out.contains("matches=4 (eligible=1, skipped=3)"),
        "stdout: {dry_out}"
    );
    assert!(
        dry_out.contains("matches=0 (eligible=0, skipped=0)"),
        "stdout: {dry_out}"
    );
    assert!(
        dry_out.contains(&format!("[WOULD MARK STALE] id={active_id} status=active")),
        "stdout: {dry_out}"
    );
    assert!(
        dry_out.contains(&format!("[SKIP] id={archived_id} status=archived")),
        "stdout: {dry_out}"
    );
    assert!(
        dry_out.contains(&format!("[SKIP] id={superseded_id} status=superseded")),
        "stdout: {dry_out}"
    );
    assert!(
        dry_out.contains(&format!("[SKIP] id={already_stale_id} status=stale")),
        "stdout: {dry_out}"
    );
    assert!(!dry_out.contains("[REFUSE]"), "stdout: {dry_out}");

    // --apply marks only the single eligible active row and leaves archived/superseded untouched.
    let applied = Command::new(bin_path())
        .env("OX1_MEMORY_DATA_DIR", tmp.path())
        .env("OX1_MEMORY_DISABLE_ONNX", "1")
        .args([
            "profile",
            "apply",
            "--db",
            db_path.to_str().unwrap(),
            "--stale-file",
            rules_path.to_str().unwrap(),
            "--apply",
        ])
        .output()
        .unwrap();
    assert!(
        applied.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&applied.stderr)
    );
    let applied_out = String::from_utf8_lossy(&applied.stdout);
    assert!(
        applied_out.contains("marked_stale=1"),
        "stdout: {applied_out}"
    );
    assert!(applied_out.contains("skipped=3"), "stdout: {applied_out}");

    let rows = db
        .get_memories_by_ids(&[
            active_id.clone(),
            archived_id.clone(),
            superseded_id.clone(),
        ])
        .unwrap();
    let status_of = |id: &str| rows.iter().find(|m| m.id == id).unwrap();
    assert_eq!(status_of(&active_id).status, "stale");
    assert_eq!(status_of(&archived_id).status, "archived");
    assert_eq!(status_of(&archived_id).stale_at, None);
    assert_eq!(status_of(&superseded_id).status, "superseded");
    assert_eq!(status_of(&superseded_id).stale_at, None);

    // Direct mark_memory_stale also skips archived and superseded rows.
    assert!(
        !db.mark_memory_stale(&archived_id, "2026-12-29", "should skip")
            .unwrap()
    );
    assert!(
        !db.mark_memory_stale(&superseded_id, "2026-12-29", "should skip")
            .unwrap()
    );
}

#[test]
fn profile_apply_refuses_ambiguous_rule_with_nothing_written_and_nonzero_exit() {
    let tmp = tempdir().unwrap();
    let db_path = tmp.path().join("memory.db");
    let db = MemoryDb::open(&db_path).unwrap();

    let amb_1 = add_global_memory(
        &db,
        "preference",
        "Shared pattern alpha",
        "Contains shared pattern in summary",
        "First eligible memory matching shared pattern.",
    );
    let amb_2 = add_global_memory(
        &db,
        "preference",
        "Shared pattern beta",
        "Also contains shared pattern",
        "Second eligible memory matching shared pattern.",
    );
    let unique_id = add_global_memory(
        &db,
        "decision",
        "Unique obsolete rule",
        "Only one row matches this rule",
        "Unique obsolete rule body.",
    );

    let profile_path = tmp.path().join("profile.md");
    std::fs::write(
        &profile_path,
        "# Candidate Profile\n- Must not be written.\n",
    )
    .unwrap();
    let rules_path = tmp.path().join("rules.txt");
    std::fs::write(
        &rules_path,
        "shared pattern | 2026-12-29 | ambiguous pattern\n\
         unique obsolete rule | 2026-12-29 | valid single match\n",
    )
    .unwrap();

    // Dry-run shows per-rule counts and clearly warns that --apply will be refused.
    let dry = Command::new(bin_path())
        .env("OX1_MEMORY_DATA_DIR", tmp.path())
        .env("OX1_MEMORY_DISABLE_ONNX", "1")
        .args([
            "profile",
            "apply",
            "--db",
            db_path.to_str().unwrap(),
            "--profile-file",
            profile_path.to_str().unwrap(),
            "--stale-file",
            rules_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        dry.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&dry.stderr)
    );
    let dry_out = String::from_utf8_lossy(&dry.stdout);
    assert!(
        dry_out.contains("matches=2 (eligible=2, skipped=0)"),
        "stdout: {dry_out}"
    );
    assert!(
        dry_out.contains("matches=1 (eligible=1, skipped=0)"),
        "stdout: {dry_out}"
    );
    assert!(dry_out.contains("[REFUSE]"), "stdout: {dry_out}");
    assert!(
        dry_out.contains("--apply will be refused"),
        "stdout: {dry_out}"
    );

    // --apply MUST exit non-zero and write NOTHING (neither profile nor any stale status).
    let applied = Command::new(bin_path())
        .env("OX1_MEMORY_DATA_DIR", tmp.path())
        .env("OX1_MEMORY_DISABLE_ONNX", "1")
        .args([
            "profile",
            "apply",
            "--db",
            db_path.to_str().unwrap(),
            "--profile-file",
            profile_path.to_str().unwrap(),
            "--stale-file",
            rules_path.to_str().unwrap(),
            "--apply",
        ])
        .output()
        .unwrap();
    assert!(
        !applied.status.success(),
        "ambiguous --apply must exit non-zero; stdout: {}",
        String::from_utf8_lossy(&applied.stdout)
    );
    let stderr = String::from_utf8_lossy(&applied.stderr);
    assert!(stderr.contains("Refusing to apply"), "stderr: {stderr}");
    assert!(stderr.contains("shared pattern"), "stderr: {stderr}");

    assert_eq!(read_profile_readonly(&db_path).unwrap(), None);
    let rows = db
        .get_memories_by_ids(&[amb_1.clone(), amb_2.clone(), unique_id.clone()])
        .unwrap();
    for id in [&amb_1, &amb_2, &unique_id] {
        let row = rows.iter().find(|m| &m.id == id).unwrap();
        assert_eq!(row.status, "active", "row {id} must stay active on refusal");
        assert_eq!(row.stale_at, None);
        assert_eq!(row.stale_reason, None);
    }
}

#[test]
fn profile_apply_rolls_back_profile_and_all_stale_marks_on_midway_failure() {
    let tmp = tempdir().unwrap();
    let db_path = tmp.path().join("memory.db");
    let db = MemoryDb::open(&db_path).unwrap();

    let first_id = add_global_memory(
        &db,
        "preference",
        "First stale target",
        "First rule target",
        "First stale target body.",
    );
    let second_id = add_global_memory(
        &db,
        "preference",
        "Second stale target",
        "Second rule target",
        "Second stale target body.",
    );

    // Force an error on the second stale update via a SQLite trigger on this temp DB.
    {
        let raw_conn = rusqlite::Connection::open(&db_path).unwrap();
        raw_conn
            .execute_batch(&format!(
                "CREATE TRIGGER fail_second_stale
                 BEFORE UPDATE ON memories
                 WHEN NEW.id = '{second_id}' AND NEW.status = 'stale'
                 BEGIN
                     SELECT RAISE(ABORT, 'simulated mid-apply failure');
                 END;"
            ))
            .unwrap();
    }

    let rules = parse_stale_rules(
        "first stale target | 2026-12-29 | first reason\n\
         second stale target | 2026-12-29 | second reason\n",
    )
    .unwrap();

    let err = apply_profile_and_stale_rules(&db, Some("# Atomic Profile"), &rules)
        .expect_err("mid-apply trigger failure must abort apply");
    assert!(
        err.to_string().contains("simulated mid-apply failure"),
        "unexpected err: {err:#}"
    );

    // Entire transaction rolled back: profile is still unset and both memories remain active.
    assert_eq!(db.get_profile().unwrap(), None);
    let rows = db
        .get_memories_by_ids(&[first_id.clone(), second_id.clone()])
        .unwrap();
    for id in [&first_id, &second_id] {
        let row = rows.iter().find(|m| &m.id == id).unwrap();
        assert_eq!(
            row.status, "active",
            "row {id} must be rolled back to active"
        );
        assert_eq!(row.stale_at, None);
        assert_eq!(row.stale_reason, None);
    }

    // Removing the fault lets the same apply succeed cleanly.
    {
        let raw_conn = rusqlite::Connection::open(&db_path).unwrap();
        raw_conn
            .execute_batch("DROP TRIGGER fail_second_stale;")
            .unwrap();
    }
    let report = apply_profile_and_stale_rules(&db, Some("# Atomic Profile"), &rules).unwrap();
    assert!(report.profile_written);
    assert_eq!(report.marked_stale, 2);
    assert_eq!(
        db.get_profile().unwrap().as_deref(),
        Some("# Atomic Profile")
    );
}
