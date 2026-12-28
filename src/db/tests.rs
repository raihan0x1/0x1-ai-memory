use super::*;
use crate::embed::EmbeddingVector;
use crate::project::ProjectIdentity;

fn unit_vec(idx: usize) -> Vec<f32> {
    let mut v = vec![0.0f32; EMBEDDING_DIM];
    v[idx % EMBEDDING_DIM] = 1.0;
    v
}

#[test]
fn hybrid_fts_and_vector_rrf_plus_supersede() {
    let db = MemoryDb::open_in_memory().unwrap();
    let proj = ProjectIdentity {
        id: "proj_demo".into(),
        name: "demo".into(),
        remote_url: Some("github.com/u/demo".into()),
        root_path: "/tmp/demo".into(),
        branch: Some("main".into()),
    };
    db.upsert_project(&proj).unwrap();

    let m1 = db
        .create_memory(
            NewMemoryInput {
                scope: Some("project".into()),
                project_id: Some("proj_demo".into()),
                session_id: None,
                source_client: Some("claude-code".into()),
                memory_type: "decision".into(),
                title: "Store auth tokens in localStorage".into(),
                summary: "Initial JWT auth decision".into(),
                content: "Stored JWT in localStorage temporarily".into(),
                files: Some(vec!["src/auth.ts".into()]),
                tags: Some(vec!["auth".into()]),
                status: None,
                supersedes_id: None,
            },
            Some(&unit_vec(1)),
        )
        .unwrap();

    let m2 = db
        .create_memory(
            NewMemoryInput {
                scope: Some("project".into()),
                project_id: Some("proj_demo".into()),
                session_id: None,
                source_client: Some("codex".into()),
                memory_type: "decision".into(),
                title: "Migrated session auth to httpOnly cookies".into(),
                summary: "Replaced localStorage JWT with secure httpOnly cookies".into(),
                content: "Switched login persistence to httpOnly cookies to prevent XSS".into(),
                files: Some(vec!["src/auth.ts".into()]),
                tags: Some(vec!["auth".into(), "security".into()]),
                status: Some("pinned".into()),
                supersedes_id: Some(m1.id.clone()),
            },
            Some(&unit_vec(2)),
        )
        .unwrap();

    // Superseded memory excluded by default; vector match finds m2 even with different wording
    let hits = db
        .search_memories(
            &SearchFilter {
                query: Some("login persistence".into()),
                project_id: Some("proj_demo".into()),
                ..Default::default()
            },
            Some(&unit_vec(2)),
        )
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].id, m2.id);
    assert_eq!(hits[0].source_client, "codex");

    // Briefing respects compact budget and shows cross-client pinned entry
    let (briefing, count) = db.build_session_briefing(Some("proj_demo"), 400).unwrap();
    assert_eq!(count, 1);
    assert!(briefing.contains("httpOnly cookies"));
    assert!(briefing.contains(&m2.id));

    // Regression test: memory_timeline must not deadlock on self.conn Mutex
    let timeline = db.memory_timeline(&m2.id, 3, 3).unwrap();
    assert!(timeline.iter().any(|h| h.id == m2.id));
}

#[test]
fn onboarding_seed_auto_skips_upgrading_users_without_overwriting_explicit_false() {
    // Fresh user stays incomplete
    let fresh = MemoryDb::open_in_memory().unwrap();
    assert!(!fresh.seed_onboarding_if_existing(false).unwrap());
    assert!(!fresh.get_settings().unwrap().onboarding_completed);

    // Upgrading user with detected client config (even on mismatched port) auto-skips
    let upgraded_client = MemoryDb::open_in_memory().unwrap();
    assert!(upgraded_client.seed_onboarding_if_existing(true).unwrap());
    assert!(upgraded_client.get_settings().unwrap().onboarding_completed);

    // Upgrading user with existing memory auto-skips
    let upgraded_mem = MemoryDb::open_in_memory().unwrap();
    upgraded_mem
        .create_memory(
            NewMemoryInput {
                scope: Some("global".into()),
                project_id: None,
                session_id: None,
                source_client: Some("ui".into()),
                memory_type: "pattern".into(),
                title: "Existing".into(),
                summary: "Prior v0.1.2 memory".into(),
                content: "Stored before onboarding existed".into(),
                files: None,
                tags: None,
                status: None,
                supersedes_id: None,
            },
            None,
        )
        .unwrap();
    assert!(upgraded_mem.seed_onboarding_if_existing(false).unwrap());
    assert!(upgraded_mem.get_settings().unwrap().onboarding_completed);

    // Explicit onboarding_completed=false is preserved
    let mut s = upgraded_mem.get_settings().unwrap();
    s.onboarding_completed = false;
    upgraded_mem.save_settings(&s).unwrap();
    assert!(!upgraded_mem.seed_onboarding_if_existing(true).unwrap());
    assert!(!upgraded_mem.get_settings().unwrap().onboarding_completed);
}

#[test]
fn graph_edges_lineage_recalls_and_briefing_breakdown() {
    let db = MemoryDb::open_in_memory().unwrap();
    let proj = ProjectIdentity {
        id: "proj_g".into(),
        name: "graph-proj".into(),
        remote_url: None,
        root_path: "/tmp/graph-proj".into(),
        branch: Some("main".into()),
    };
    db.upsert_project(&proj).unwrap();
    let sess = db
        .upsert_session("proj_g", "codex", "ext-sess-1", Some("main"))
        .unwrap();

    let m1 = db
        .create_memory(
            NewMemoryInput {
                scope: Some("project".into()),
                project_id: Some("proj_g".into()),
                session_id: Some(sess.id.clone()),
                source_client: Some("codex".into()),
                memory_type: "decision".into(),
                title: "Initial auth".into(),
                summary: "Use cookies".into(),
                content: "Longer detail body for archive token estimation check".into(),
                files: Some(vec!["src/auth.rs".into()]),
                tags: Some(vec!["auth".into(), "security".into()]),
                status: None,
                supersedes_id: None,
            },
            Some(&unit_vec(10)),
        )
        .unwrap();

    let m2 = db
            .create_memory(
                NewMemoryInput {
                    scope: Some("project".into()),
                    project_id: Some("proj_g".into()),
                    session_id: Some(sess.id.clone()),
                    source_client: Some("claude-code".into()),
                    memory_type: "decision".into(),
                    title: "Rotated refresh tokens".into(),
                    summary: "Added rotation to auth cookies".into(),
                    content: "Updated src/auth.rs to rotate refresh tokens on every refresh exchange, revoking reused tokens immediately to mitigate replay attacks and token theft across sessions.".repeat(3),
                    files: Some(vec!["src/auth.rs".into()]),
                    tags: Some(vec!["auth".into()]),
                    status: Some("pinned".into()),
                    supersedes_id: Some(m1.id.clone()),
                },
                Some(&unit_vec(10)),
            )
            .unwrap();

    // Record recalls and check sort filters
    db.record_memory_recalls(std::slice::from_ref(&m2.id), "antigravity")
        .unwrap();
    let most_recalled = db
        .search_memories(
            &SearchFilter {
                project_id: Some("proj_g".into()),
                sort: Some("most_recalled".into()),
                ..Default::default()
            },
            None,
        )
        .unwrap();
    assert_eq!(most_recalled[0].id, m2.id);
    assert_eq!(most_recalled[0].recall_count, 1);
    assert_eq!(most_recalled[0].last_recalled_clients, vec!["antigravity"]);

    // Graph includes supersedes, same_file, same_session, semantic_similar, shared_tag
    let graph = db
        .build_memory_graph(
            &SearchFilter {
                project_id: Some("proj_g".into()),
                include_inactive: Some(true),
                ..Default::default()
            },
            50,
            None,
        )
        .unwrap();
    assert_eq!(graph.nodes.len(), 2);
    let kinds: HashSet<&str> = graph.edges.iter().map(|e| e.kind.as_str()).collect();
    assert!(kinds.contains("supersedes"));
    assert!(kinds.contains("same_file"));
    assert!(kinds.contains("same_session"));
    assert!(kinds.contains("semantic_similar"));
    assert!(kinds.contains("shared_tag"));

    // Context returns lineage + neighbors + timeline without Mutex deadlock
    let ctx = db.memory_context(&m2.id).unwrap().unwrap();
    assert_eq!(ctx.lineage.len(), 2);
    assert_eq!(ctx.lineage[0].id, m1.id);
    assert_eq!(ctx.lineage[1].id, m2.id);
    assert!(!ctx.neighbors.is_empty());

    // Detailed briefing breakdown
    let (preview, included) = db
        .build_session_briefing_detailed(Some("proj_g"), 450)
        .unwrap();
    assert_eq!(included, vec![m2.id.clone()]);
    assert!(!preview.sections.is_empty());
    assert!(preview.archive_approx_tokens > preview.approx_tokens);
}

#[test]
fn upsert_project_reuses_existing_id_when_remote_url_changes() {
    let db = MemoryDb::open_in_memory().unwrap();
    let p1 = db
        .upsert_project(&ProjectIdentity {
            id: "proj_old_remote".into(),
            name: "legacy-log".into(),
            remote_url: Some("github.com/example/legacy-log".into()),
            root_path: "/tmp/0x1log".into(),
            branch: Some("main".into()),
        })
        .unwrap();
    let p2 = db
        .upsert_project(&ProjectIdentity {
            id: "proj_new_remote".into(),
            name: "0x1-log".into(),
            remote_url: Some("github.com/raihan0x1/0x1-log".into()),
            root_path: "/tmp/0x1log".into(),
            branch: Some("main".into()),
        })
        .unwrap();

    assert_eq!(p2.id, p1.id);
    assert_eq!(p2.name, "0x1-log");
    assert_eq!(
        p2.remote_url.as_deref(),
        Some("github.com/raihan0x1/0x1-log")
    );
    assert_eq!(db.list_projects().unwrap().len(), 1);
}

#[test]
fn normalize_legacy_clients_cleans_memory_recall_stats() {
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("legacy_recall.db");
    let mem_id = {
        let db = MemoryDb::open(&db_path).unwrap();
        let m = db
            .create_memory(
                NewMemoryInput {
                    scope: Some("global".into()),
                    project_id: None,
                    session_id: None,
                    source_client: Some("antigravity".into()),
                    memory_type: "preference".into(),
                    title: "Legacy recall test".into(),
                    summary: "Checks recall client cleanup".into(),
                    content: "Detail".into(),
                    files: None,
                    tags: None,
                    status: None,
                    supersedes_id: None,
                },
                None,
            )
            .unwrap();
        let raw = Connection::open(&db_path).unwrap();
        raw.execute(
                "INSERT INTO memory_recall_stats(memory_id, recall_count, last_recalled_at, clients_json)
                 VALUES (?1, 3, '2026-11-28T00:00:00Z', '[\"go-http-client/1.1\", \"antigravity\", \"Go-http-client/1.1\"]')",
                params![m.id],
            )
            .unwrap();
        raw.execute(
            "DELETE FROM settings WHERE key = '_meta:clients_normalized_v2'",
            [],
        )
        .unwrap();
        m.id
    };

    let reopened = MemoryDb::open(&db_path).unwrap();
    let loaded = reopened.get_memories_by_ids(&[mem_id]).unwrap();
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].recall_count, 3);
    assert_eq!(loaded[0].last_recalled_clients, vec!["mcp", "antigravity"]);
}

#[test]
fn update_memory_invalidates_stale_vector_and_marks_unembedded() {
    let db = MemoryDb::open_in_memory().unwrap();
    let mut vec = vec![0.0f32; crate::db::EMBEDDING_DIM];
    vec[0] = 1.0;
    let created = db
        .create_memory(
            NewMemoryInput {
                scope: Some("global".into()),
                project_id: None,
                session_id: None,
                source_client: Some("opencode".into()),
                memory_type: "decision".into(),
                title: "Original heading".into(),
                summary: "Original summary".into(),
                content: "Original body".into(),
                files: None,
                tags: None,
                status: None,
                supersedes_id: None,
            },
            Some(&vec),
        )
        .unwrap();
    assert!(
        db.memories_missing_embeddings(10, false)
            .unwrap()
            .is_empty()
    );

    db.update_memory(
        &created.id,
        UpdateMemoryInput {
            status: None,
            title: Some("Rewritten heading".into()),
            summary: None,
            content: None,
            files: None,
            tags: None,
            superseded_by: None,
            dismiss_correction_by: None,
        },
    )
    .unwrap();

    let missing = db.memories_missing_embeddings(10, false).unwrap();
    assert_eq!(missing.len(), 1);
    assert_eq!(missing[0].0, created.id);
}

#[test]
fn delete_memory_creates_tombstone_and_hides_from_all_queries() {
    let db = MemoryDb::open_in_memory().unwrap();
    let proj = ProjectIdentity {
        id: "proj_tomb".into(),
        name: "tomb".into(),
        remote_url: Some("github.com/u/tomb".into()),
        root_path: "/tmp/tomb".into(),
        branch: Some("main".into()),
    };
    db.upsert_project(&proj).unwrap();

    let vec = unit_vec(2);
    let mem = db
        .create_memory(
            NewMemoryInput {
                scope: Some("project".into()),
                project_id: Some("proj_tomb".into()),
                session_id: None,
                source_client: Some("claude-code".into()),
                memory_type: "decision".into(),
                title: "Tombstone vanish sentinel".into(),
                summary: "Sentinel summary".into(),
                content: "Sentinel detailed content".into(),
                files: Some(vec!["src/lib.rs".into()]),
                tags: Some(vec!["tombstone".into()]),
                status: Some("pinned".into()),
                supersedes_id: None,
            },
            Some(&vec),
        )
        .unwrap();
    db.record_memory_recalls(std::slice::from_ref(&mem.id), "claude-code")
        .unwrap();

    assert!(db.delete_memory(&mem.id).unwrap());
    // Deleting a second time returns false (already a tombstone).
    assert!(!db.delete_memory(&mem.id).unwrap());

    assert!(
        db.get_memories_by_ids(std::slice::from_ref(&mem.id))
            .unwrap()
            .is_empty()
    );
    assert!(
        db.search_memories(
            &SearchFilter {
                query: Some("Sentinel".into()),
                include_inactive: Some(true),
                ..Default::default()
            },
            Some(&vec)
        )
        .unwrap()
        .is_empty()
    );
    assert!(
        db.search_memories(
            &SearchFilter {
                include_inactive: Some(true),
                ..Default::default()
            },
            None
        )
        .unwrap()
        .is_empty()
    );
    assert!(
        db.build_memory_graph(
            &SearchFilter {
                include_inactive: Some(true),
                ..Default::default()
            },
            50,
            None
        )
        .unwrap()
        .nodes
        .is_empty()
    );
    assert!(db.memory_context(&mem.id).unwrap().is_none());
    assert!(db.memory_timeline(&mem.id, 5, 5).unwrap().is_empty());

    let summary = db
        .usage_summary(&Settings::for_testing(), "fts_only".into())
        .unwrap();
    assert_eq!(summary.total_memories, 0);
    let (briefing, count) = db.build_session_briefing(Some("proj_tomb"), 450).unwrap();
    assert_eq!(count, 0);
    assert!(briefing.is_empty());

    db.with_conn(|conn| {
        let (status, title, summary, content, deleted_at): (
            String,
            String,
            String,
            String,
            Option<String>,
        ) = conn.query_row(
            "SELECT status, title, summary, content, deleted_at FROM memories WHERE id = ?1",
            params![mem.id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )?;
        assert_eq!(status, "deleted");
        assert!(title.is_empty());
        assert!(summary.is_empty());
        assert!(content.is_empty());
        assert!(deleted_at.is_some());
        Ok(())
    })
    .unwrap();
}

#[test]
fn list_sessions_paged_hide_empty_excludes_zero_memory_and_zero_pending_sessions() {
    let db = MemoryDb::open_in_memory().unwrap();
    let proj = ProjectIdentity {
        id: "proj_s".into(),
        name: "sess-proj".into(),
        remote_url: None,
        root_path: "/tmp/sess-proj".into(),
        branch: Some("main".into()),
    };
    db.upsert_project(&proj).unwrap();

    let empty_sess = db
        .upsert_session(&proj.id, "claude-code", "scratch-empty", Some("main"))
        .unwrap();
    let mem_sess = db
        .upsert_session(&proj.id, "codex", "with-memory", Some("main"))
        .unwrap();
    let queued_sess = db
        .upsert_session(&proj.id, "antigravity", "with-pending", Some("main"))
        .unwrap();

    db.create_memory(
        NewMemoryInput {
            scope: Some("project".into()),
            project_id: Some(proj.id.clone()),
            session_id: Some(mem_sess.id.clone()),
            source_client: Some("codex".into()),
            memory_type: "decision".into(),
            title: "Session has memory".into(),
            summary: "Kept when hiding empty".into(),
            content: "Details".into(),
            files: None,
            tags: None,
            status: None,
            supersedes_id: None,
        },
        None,
    )
    .unwrap();
    db.insert_raw_event(
        &queued_sess.id,
        &proj.id,
        "antigravity",
        "tool_use",
        Some("run_command"),
        "{}",
    )
    .unwrap();

    let (all_rows, all_total) = db
        .list_sessions_paged(Some(&proj.id), None, false, 10, 0)
        .unwrap();
    assert_eq!(all_total, 3);
    assert!(all_rows.iter().any(|s| s.id == empty_sess.id));

    let (filtered_rows, filtered_total) = db
        .list_sessions_paged(Some(&proj.id), None, true, 10, 0)
        .unwrap();
    assert_eq!(filtered_total, 2);
    assert!(!filtered_rows.iter().any(|s| s.id == empty_sess.id));
    assert!(filtered_rows.iter().any(|s| s.id == mem_sess.id));
    assert!(filtered_rows.iter().any(|s| s.id == queued_sess.id));
}

#[test]
fn model_sig_isolates_vector_search_and_graph_and_triggers_reembed() {
    use crate::config::Settings;
    use crate::embed::EmbeddingVector;

    let db = MemoryDb::open_in_memory().unwrap();
    let v_local_a = EmbeddingVector {
        values: unit_vec(0),
        model_sig: "local_onnx:all-MiniLM-L6-v2:384".into(),
    };
    let v_local_b = EmbeddingVector {
        values: unit_vec(0),
        model_sig: "local_onnx:all-MiniLM-L6-v2:384".into(),
    };

    let m1 = db
        .create_memory_with_vector(
            NewMemoryInput {
                scope: Some("global".into()),
                project_id: None,
                session_id: None,
                source_client: Some("codex".into()),
                memory_type: "decision".into(),
                title: "Alpha vector note".into(),
                summary: "Stored under local model".into(),
                content: "Alpha body without overlap".into(),
                files: None,
                tags: None,
                status: None,
                supersedes_id: None,
            },
            Some(&v_local_a),
        )
        .unwrap();
    let m2 = db
        .create_memory_with_vector(
            NewMemoryInput {
                scope: Some("global".into()),
                project_id: None,
                session_id: None,
                source_client: Some("claude-code".into()),
                memory_type: "decision".into(),
                title: "Beta vector note".into(),
                summary: "Stored under local model".into(),
                content: "Beta body without overlap".into(),
                files: None,
                tags: None,
                status: None,
                supersedes_id: None,
            },
            Some(&v_local_b),
        )
        .unwrap();

    // Same model: pure semantic query (non-matching text) finds hits + graph connects semantic pair.
    let same_hits = db
        .search_memories_with_vector(
            &SearchFilter {
                query: Some("unmatchedkeywordxyz".into()),
                ..Default::default()
            },
            Some(&v_local_a),
        )
        .unwrap();
    assert_eq!(same_hits.len(), 2);
    let local_graph = db
        .build_memory_graph_with_vector(&SearchFilter::default(), 20, Some(&v_local_a))
        .unwrap();
    assert!(
        local_graph
            .edges
            .iter()
            .any(|e| e.kind == "semantic_similar")
    );
    assert_eq!(db.count_missing_embeddings(false).unwrap(), 0);

    // Switch settings to Gemini API embedding -> model_sig mismatch triggers re-embed & isolates KNN/graph.
    let gemini = Settings {
        embedding_mode: "api".into(),
        provider: "gemini".into(),
        embedding_model: "gemini-embedding-2".into(),
        ..Settings::default()
    };
    db.save_settings(&gemini).unwrap();

    assert_eq!(db.count_missing_embeddings(false).unwrap(), 2);
    let q_gemini = EmbeddingVector {
        values: unit_vec(0),
        model_sig: "api:gemini-embedding-2:384".into(),
    };
    let cross_hits = db
        .search_memories_with_vector(
            &SearchFilter {
                query: Some("unmatchedkeywordxyz".into()),
                ..Default::default()
            },
            Some(&q_gemini),
        )
        .unwrap();
    assert!(cross_hits.is_empty());

    let mismatched_graph = db
        .build_memory_graph_with_vector(&SearchFilter::default(), 20, Some(&q_gemini))
        .unwrap();
    assert!(
        mismatched_graph
            .edges
            .iter()
            .all(|e| e.kind != "semantic_similar")
    );

    // Re-embed under the new model -> restores KNN search and semantic graph edges.
    db.set_memory_embedding_for_model(&m1.id, &q_gemini)
        .unwrap();
    db.set_memory_embedding_for_model(&m2.id, &q_gemini)
        .unwrap();
    assert_eq!(db.count_missing_embeddings(false).unwrap(), 0);
    let reembedded_hits = db
        .search_memories_with_vector(
            &SearchFilter {
                query: Some("unmatchedkeywordxyz".into()),
                ..Default::default()
            },
            Some(&q_gemini),
        )
        .unwrap();
    assert_eq!(reembedded_hits.len(), 2);
    let reembedded_graph = db
        .build_memory_graph_with_vector(&SearchFilter::default(), 20, Some(&q_gemini))
        .unwrap();
    assert!(
        reembedded_graph
            .edges
            .iter()
            .any(|e| e.kind == "semantic_similar")
    );
}

#[test]
fn sanitize_fts_query_drops_stopwords_and_short_wildcards() {
    assert_eq!(search::sanitize_fts_query("   !!!  "), None);
    assert_eq!(
        search::sanitize_fts_query("aturan urutan di portofolio dan API api k8s s3 portofolio")
            .as_deref(),
        Some("\"aturan\"* OR \"urutan\"* OR \"portofolio\"* OR \"API\" OR \"k8s\" OR \"s3\"")
    );
    // All-stopword queries fall back cleanly to deduplicated tokens rather than returning None.
    assert_eq!(
        search::sanitize_fts_query("di ke dan atau").as_deref(),
        Some("\"di\" OR \"ke\" OR \"dan\" OR \"atau\"*")
    );
    assert!(!search::has_meaningful_fts_tokens("berarti harus apa ini?"));
    assert!(!search::has_meaningful_fts_tokens(
        "halo apa kabar hari ini"
    ));
    assert!(!search::has_meaningful_fts_tokens(
        "ok lanjutkan saja sekarang"
    ));
    assert!(search::has_meaningful_fts_tokens(
        "sqlite-vec cosine distance threshold"
    ));
}

#[test]
fn hybrid_search_adaptive_knn_cutoff_filters_distant_noise() {
    let db = MemoryDb::open_in_memory().unwrap();
    let q_sig = "api:test-qwen:384";

    let mut target_vec = vec![0.0f32; EMBEDDING_DIM];
    target_vec[0] = 0.96;
    target_vec[1] = (1.0f32 - 0.96 * 0.96).sqrt();

    // High-baseline unrelated vector (~0.50 cosine similarity => distance ~0.50 < 0.85,
    // which used to pass static <0.85 and stack with weak FTS noise).
    let mut noise_vec = vec![0.0f32; EMBEDDING_DIM];
    noise_vec[0] = 0.50;
    noise_vec[2] = (1.0f32 - 0.25f32).sqrt();

    let target = db
        .create_memory_with_vector(
            NewMemoryInput {
                scope: Some("global".into()),
                project_id: None,
                session_id: None,
                source_client: Some("codex".into()),
                memory_type: "decision".into(),
                title: "Career timeline chronological ordering".into(),
                summary: "Display experience chronologically from start".into(),
                content: "Start career timeline from the earliest role forward".into(),
                files: None,
                tags: None,
                status: Some("active".into()),
                supersedes_id: None,
            },
            Some(&EmbeddingVector {
                values: target_vec,
                model_sig: q_sig.into(),
            }),
        )
        .unwrap();

    let _noise = db
        .create_memory_with_vector(
            NewMemoryInput {
                scope: Some("global".into()),
                project_id: None,
                session_id: None,
                source_client: Some("codex".into()),
                memory_type: "pattern".into(),
                title: "Display dashboard metrics endpoint".into(),
                summary: "Queue analytics job".into(),
                content: " unrelated filler without matching intent ".into(),
                files: None,
                tags: None,
                status: Some("active".into()),
                supersedes_id: None,
            },
            Some(&EmbeddingVector {
                values: noise_vec,
                model_sig: q_sig.into(),
            }),
        )
        .unwrap();

    // Query contains Indonesian stopword "di" (formerly wildcard `"di"*` matching "display" / "dashboard").
    let q_vec = EmbeddingVector {
        values: unit_vec(0),
        model_sig: q_sig.into(),
    };
    let hits = db
        .search_memories_with_vector(
            &SearchFilter {
                query: Some("aturan urutan pengalaman di awal karir".into()),
                ..Default::default()
            },
            Some(&q_vec),
        )
        .unwrap();

    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].id, target.id);
    // explain omitted unless requested
    assert!(hits[0].explain.is_none());
    assert!(
        !serde_json::to_string(&hits[0])
            .unwrap()
            .contains("\"explain\"")
    );

    // explain=true returns rank breakdown without changing score or ranking
    let explained = db
        .search_memories_with_vector(
            &SearchFilter {
                query: Some("aturan urutan pengalaman di awal karir".into()),
                explain: Some(true),
                ..Default::default()
            },
            Some(&q_vec),
        )
        .unwrap();
    let exp = explained[0].explain.as_ref().expect("explain breakdown");
    assert_eq!(exp.knn_rank, Some(1));
    assert_eq!(exp.model_sig.as_deref(), Some(q_sig));
    assert!(exp.knn_distance.is_some_and(|d| d < 0.30));
    assert!(exp.recency_boost > 0.0);
    assert_eq!(exp.fts_rank, None);
    assert_eq!(exp.like_rank, None);
}

#[test]
fn usage_summary_reports_embedding_sigs_today_ops_and_local_only_projects() {
    let db = MemoryDb::open_in_memory().unwrap();
    let p_full = ProjectIdentity {
        id: "proj_full".into(),
        name: "full".into(),
        remote_url: None,
        root_path: "/tmp/full".into(),
        branch: None,
    };
    let p_local = ProjectIdentity {
        id: "proj_local".into(),
        name: "local".into(),
        remote_url: None,
        root_path: "/tmp/local".into(),
        branch: None,
    };
    db.upsert_project(&p_full).unwrap();
    db.upsert_project(&p_local).unwrap();
    db.set_project_privacy(&p_local.id, "local_only").unwrap();

    let _m1 = db
        .create_memory_with_vector(
            NewMemoryInput {
                scope: Some("project".into()),
                project_id: Some(p_full.id.clone()),
                session_id: None,
                source_client: Some("codex".into()),
                memory_type: "decision".into(),
                title: "Embedded memory".into(),
                summary: "Has vector".into(),
                content: "Vector content".into(),
                files: None,
                tags: None,
                status: Some("active".into()),
                supersedes_id: None,
            },
            Some(&EmbeddingVector {
                values: unit_vec(0),
                model_sig: "api:ads-embedding:384".into(),
            }),
        )
        .unwrap();
    let _m2 = db
        .create_memory_with_vector(
            NewMemoryInput {
                scope: Some("project".into()),
                project_id: Some(p_local.id.clone()),
                session_id: None,
                source_client: Some("claude-code".into()),
                memory_type: "pattern".into(),
                title: "Unembedded local memory".into(),
                summary: "No vector".into(),
                content: "Local only".into(),
                files: None,
                tags: None,
                status: Some("pinned".into()),
                supersedes_id: None,
            },
            None,
        )
        .unwrap();

    db.record_usage(&UsageRecord {
        provider: "openrouter",
        model: "deepseek",
        operation: "distill",
        input_tokens: 100,
        output_tokens: 20,
        cache_read_tokens: 40,
        cache_creation_tokens: 10,
        estimated_cost_usd: 0.01,
        cost_known: true,
        session_id: None,
        status: "ok",
        error_message: None,
    })
    .unwrap();
    db.record_usage(&UsageRecord {
        provider: "openai_compatible",
        model: "ads-embedding",
        operation: "embed",
        input_tokens: 50,
        output_tokens: 0,
        cache_read_tokens: 0,
        cache_creation_tokens: 0,
        estimated_cost_usd: 0.0,
        cost_known: false,
        session_id: None,
        status: "ok",
        error_message: None,
    })
    .unwrap();

    let summary = db
        .usage_summary(&Settings::for_testing(), "fts_only".into())
        .unwrap();
    assert_eq!(summary.local_only_projects, 1);
    assert!(summary.embeddings_by_sig.iter().any(|e| {
        e.model_sig == "api:ads-embedding:384" && e.status == "active" && e.count == 1
    }));
    assert!(
        summary
            .embeddings_by_sig
            .iter()
            .any(|e| { e.model_sig == "unembedded" && e.status == "pinned" && e.count == 1 })
    );
    assert!(
        summary
            .today_usage_by_op
            .iter()
            .any(|op| op.operation == "distill" && op.status == "ok" && op.calls == 1)
    );
    assert!(
        summary
            .today_usage_by_op
            .iter()
            .any(|op| op.operation == "embed" && op.status == "ok" && op.calls == 1)
    );
}

#[test]
fn handoff_cannot_starve_pinned_or_project_memories_in_briefing() {
    let db = MemoryDb::open_in_memory().unwrap();
    db.upsert_project(&ProjectIdentity {
        id: "proj_a".into(),
        name: "demo".into(),
        remote_url: None,
        root_path: "/tmp/demo".into(),
        branch: None,
    })
    .unwrap();

    let pinned = db
        .create_memory(
            NewMemoryInput {
                scope: Some("global".into()),
                project_id: None,
                session_id: None,
                source_client: Some("mcp".into()),
                memory_type: "preference".into(),
                title: "Keep issue specs concise and concrete".into(),
                summary: "Issue specs in this repository are written for contributors: explain user-facing behavior first, add a Mermaid flow diagram for multi-step flows, and avoid linking local-only notes.".into(),
                content: "Full rationale".into(),
                files: None,
                tags: None,
                status: Some("pinned".into()),
                supersedes_id: None,
            },
            None,
        )
        .unwrap();

    let project_mem = db
        .create_memory(
            NewMemoryInput {
                scope: Some("project".into()),
                project_id: Some("proj_a".into()),
                session_id: None,
                source_client: Some("claude-code".into()),
                memory_type: "decision".into(),
                title: "Sync target repo before drafting issue specs".into(),
                summary: "Always pull fast-forward and check open PRs in the target repo before writing a new issue spec.".into(),
                content: "Details".into(),
                files: None,
                tags: None,
                status: Some("active".into()),
                supersedes_id: None,
            },
            None,
        )
        .unwrap();

    for (client, ext_id) in [("claude-code", "cl-1"), ("antigravity", "agy-prev")] {
        let sess = db.upsert_session("proj_a", client, ext_id, None).unwrap();
        for idx in 1..=3 {
            let prompt = format!(
                "Session {ext_id} turn {idx}: investigate dashboard summary endpoint flow and ranking score discrepancies across search and timeline channels"
            );
            db.insert_raw_event(
                &sess.id,
                "proj_a",
                client,
                "prompt",
                None,
                &serde_json::json!({ "prompt": prompt }).to_string(),
            )
            .unwrap();
        }
    }

    let (detail, _, _) = db
        .build_session_briefing_for_start("proj_a", "current-sess", 400, true)
        .unwrap();
    assert!(
        detail.briefing.contains("## Pinned") && detail.briefing.contains(&pinned.id),
        "Expected Pinned section and {} in briefing:\n{}",
        pinned.id,
        detail.briefing
    );
    assert!(
        detail.briefing.contains("## Handoff"),
        "Expected Handoff section in briefing:\n{}",
        detail.briefing
    );
    assert!(
        detail.briefing.contains("## Recent Project Memory")
            && detail.briefing.contains(&project_mem.id),
        "Expected Recent Project Memory section and {} in briefing:\n{}",
        project_mem.id,
        detail.briefing
    );
}

#[test]
fn find_semantic_duplicate_matches_same_scope_project_and_sig_only() {
    let db = MemoryDb::open_in_memory().unwrap();
    for (id, name, path) in [
        ("proj_a", "alpha", "/tmp/alpha"),
        ("proj_b", "beta", "/tmp/beta"),
    ] {
        db.upsert_project(&ProjectIdentity {
            id: id.into(),
            name: name.into(),
            remote_url: None,
            root_path: path.into(),
            branch: None,
        })
        .unwrap();
    }

    let v_base = unit_vec(0);
    let mut v_near = vec![0.0f32; EMBEDDING_DIM];
    v_near[0] = 0.90;
    v_near[1] = (1.0f32 - 0.81).sqrt(); // distance = 0.10 <= 0.14
    let mut v_far = vec![0.0f32; EMBEDDING_DIM];
    v_far[0] = 0.80;
    v_far[2] = (1.0f32 - 0.64).sqrt(); // distance = 0.20 > 0.14

    let add =
        |scope: &str, pid: Option<&str>, status: &str, title: &str, vec: Vec<f32>, sig: &str| {
            db.create_memory_with_vector(
                NewMemoryInput {
                    scope: Some(scope.into()),
                    project_id: pid.map(str::to_string),
                    session_id: None,
                    source_client: Some("codex".into()),
                    memory_type: "decision".into(),
                    title: title.into(),
                    summary: "Summary".into(),
                    content: "Content".into(),
                    files: None,
                    tags: None,
                    status: Some(status.into()),
                    supersedes_id: None,
                },
                Some(&EmbeddingVector {
                    values: vec,
                    model_sig: sig.into(),
                }),
            )
            .unwrap()
        };

    // Distractors at exact distance 0.0 that must be ignored by pre-filtering:
    let _other_proj = add(
        "project",
        Some("proj_b"),
        "active",
        "Other project",
        v_base.clone(),
        "api:qwen:384",
    );
    let _other_sig = add(
        "project",
        Some("proj_a"),
        "active",
        "Other sig",
        v_base.clone(),
        "local_onnx:minilm:384",
    );
    let _superseded = add(
        "project",
        Some("proj_a"),
        "superseded",
        "Superseded",
        v_base.clone(),
        "api:qwen:384",
    );
    let global_mem = add(
        "global",
        None,
        "active",
        "Global pref",
        v_base.clone(),
        "api:qwen:384",
    );
    let _far_same = add(
        "project",
        Some("proj_a"),
        "active",
        "Far same",
        v_far,
        "api:qwen:384",
    );
    let dup_same = add(
        "project",
        Some("proj_a"),
        "active",
        "Near dup",
        v_near,
        "api:qwen:384",
    );

    let q = EmbeddingVector {
        values: v_base,
        model_sig: "api:qwen:384".into(),
    };
    assert_eq!(
        db.find_semantic_duplicate("project", Some("proj_a"), &q, 0.14)
            .unwrap()
            .as_deref(),
        Some(dup_same.id.as_str())
    );
    assert_eq!(
        db.find_semantic_duplicate("project", Some("proj_a"), &q, 0.05)
            .unwrap(),
        None
    );
    assert_eq!(
        db.find_semantic_duplicate("global", None, &q, 0.14)
            .unwrap()
            .as_deref(),
        Some(global_mem.id.as_str())
    );
    assert_eq!(
        db.find_semantic_duplicate(
            "project",
            Some("proj_a"),
            &EmbeddingVector {
                values: unit_vec(5),
                model_sig: "api:qwen:384".into(),
            },
            0.14,
        )
        .unwrap(),
        None
    );
}

#[test]
fn hybrid_search_proper_noun_fts_beats_weak_knn_and_rescores_outside_top_k() {
    let db = MemoryDb::open_in_memory().unwrap();
    let q_sig = "api:test-embed:384";
    let cos_vec = |cos_sim: f32, other_axis: usize| -> Vec<f32> {
        let mut v = vec![0.0f32; EMBEDDING_DIM];
        v[0] = cos_sim;
        v[other_axis] = (1.0f32 - cos_sim * cos_sim).sqrt();
        v
    };
    let add_mem = |title: &str, content: &str, vec: Vec<f32>| {
        db.create_memory_with_vector(
            NewMemoryInput {
                scope: Some("global".into()),
                project_id: None,
                session_id: None,
                source_client: Some("codex".into()),
                memory_type: "architecture".into(),
                title: title.into(),
                summary: title.into(),
                content: content.into(),
                files: None,
                tags: None,
                status: Some("active".into()),
                supersedes_id: None,
            },
            Some(&EmbeddingVector {
                values: vec,
                model_sig: q_sig.into(),
            }),
        )
        .unwrap()
    };

    let _weak_knn = add_mem(
        "Dashboard layout analytics note",
        "Unrelated frontend panel config",
        cos_vec(0.65, 1), // dist = 0.35
    );
    for i in 0..125 {
        let c = 0.64 - (i as f32) * 0.0005;
        add_mem(
            &format!("Generic service metrics item {i}"),
            "Background worker tuning note",
            cos_vec(c, 2 + (i % 380)),
        );
    }
    // Distant enough to fall outside KNN k=120 (rank 127), yet within max_dist (0.50 <= 0.35 + 0.22).
    let proper_noun = add_mem(
        "Tunnel-user restricted SSH access for alice and bob",
        "alice and bob reach app-ui via tunnel-user on dev-box",
        cos_vec(0.50, 383),
    );

    let q_vec = EmbeddingVector {
        values: unit_vec(0),
        model_sig: q_sig.into(),
    };
    let hits = db
        .search_memories_with_vector(
            &SearchFilter {
                query: Some("alice bob".into()),
                explain: Some(true),
                ..Default::default()
            },
            Some(&q_vec),
        )
        .unwrap();
    assert_eq!(hits[0].id, proper_noun.id);
    let exp = hits[0].explain.as_ref().expect("explain present");
    assert_eq!(exp.fts_rank, Some(1));
    assert_eq!(exp.knn_rank, None);
    assert!(exp.knn_distance.is_some_and(|d| (d - 0.50).abs() < 0.01));
    assert_eq!(exp.model_sig.as_deref(), Some(q_sig));

    // A tight semantic match (dist = 0.08) still outranks a pure lexical fts_rank=1 hit.
    let tight_sem = add_mem(
        "Unrelated wording note",
        "Completely different topic",
        cos_vec(0.92, 1),
    );
    let hits_tight = db
        .search_memories_with_vector(
            &SearchFilter {
                query: Some("alice bob".into()),
                ..Default::default()
            },
            Some(&q_vec),
        )
        .unwrap();
    assert_eq!(hits_tight[0].id, tight_sem.id);
}

#[test]
fn child_project_ids_expands_subdirectories_respecting_boundaries_and_privacy() {
    let db = MemoryDb::open_in_memory().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().to_string_lossy().replace('\\', "/");
    let reg = |id: &str, name: &str, path: String| {
        db.upsert_project(&ProjectIdentity {
            id: id.into(),
            name: name.into(),
            remote_url: None,
            root_path: path,
            branch: None,
        })
        .unwrap()
    };

    let parent = reg("proj_parent", "work", format!("{base}/work"));
    let direct = reg("proj_child1", "app-ui", format!("{base}/work/app-ui"));
    let nested = reg("proj_child2", "worker", format!("{base}/work/team/worker"));
    let paused = reg(
        "proj_paused",
        "paused-repo",
        format!("{base}/work/paused-repo"),
    );
    db.set_project_privacy(&paused.id, "paused").unwrap();
    let sibling = reg("proj_sibling", "workspace", format!("{base}/workspace"));
    let shallow = reg("proj_shallow", "tmp", "/tmp".into());

    let children = db.child_project_ids(&parent.id).unwrap();
    assert!(children.contains(&direct.id), "{children:?}");
    assert!(children.contains(&nested.id), "{children:?}");
    assert!(!children.contains(&parent.id), "{children:?}");
    assert!(!children.contains(&paused.id), "{children:?}");
    assert!(!children.contains(&sibling.id), "{children:?}");
    assert!(db.child_project_ids(&shallow.id).unwrap().is_empty());

    if let Some(home) = dirs::home_dir() {
        let home_proj = reg("proj_home", "home", home.to_string_lossy().into_owned());
        assert!(db.child_project_ids(&home_proj.id).unwrap().is_empty());
    }
}

#[test]
fn search_memories_with_extra_project_ids_includes_child_projects() {
    let db = MemoryDb::open_in_memory().unwrap();
    for (id, name, path) in [
        ("proj_parent", "work", "/tmp/org/work"),
        ("proj_child", "app-ui", "/tmp/org/work/app-ui"),
        ("proj_other", "other", "/tmp/org/other"),
    ] {
        db.upsert_project(&ProjectIdentity {
            id: id.into(),
            name: name.into(),
            remote_url: None,
            root_path: path.into(),
            branch: None,
        })
        .unwrap();
    }

    let add = |scope: &str, pid: Option<&str>, title: &str| {
        db.create_memory(
            NewMemoryInput {
                scope: Some(scope.into()),
                project_id: pid.map(str::to_string),
                session_id: None,
                source_client: Some("codex".into()),
                memory_type: "architecture".into(),
                title: title.into(),
                summary: title.into(),
                content: title.into(),
                files: None,
                tags: None,
                status: Some("active".into()),
                supersedes_id: None,
            },
            None,
        )
        .unwrap()
    };

    let m_parent = add("project", Some("proj_parent"), "Shared tunnel token guide");
    let m_child = add("project", Some("proj_child"), "App-UI tunnel port guide");
    let m_other = add("project", Some("proj_other"), "Other tunnel script guide");
    let m_global = add("global", None, "Global tunnel preference");

    let expanded = db
        .search_memories(
            &SearchFilter {
                query: Some("tunnel".into()),
                project_id: Some("proj_parent".into()),
                extra_project_ids: vec!["proj_child".into()],
                ..Default::default()
            },
            None,
        )
        .unwrap();
    let exp_ids: Vec<&str> = expanded.iter().map(|h| h.id.as_str()).collect();
    assert!(exp_ids.contains(&m_parent.id.as_str()), "{exp_ids:?}");
    assert!(exp_ids.contains(&m_child.id.as_str()), "{exp_ids:?}");
    assert!(exp_ids.contains(&m_global.id.as_str()), "{exp_ids:?}");
    assert!(!exp_ids.contains(&m_other.id.as_str()), "{exp_ids:?}");

    let strict = db
        .search_memories(
            &SearchFilter {
                query: Some("tunnel".into()),
                project_id: Some("proj_parent".into()),
                ..Default::default()
            },
            None,
        )
        .unwrap();
    let strict_ids: Vec<&str> = strict.iter().map(|h| h.id.as_str()).collect();
    assert!(strict_ids.contains(&m_parent.id.as_str()));
    assert!(strict_ids.contains(&m_global.id.as_str()));
    assert!(!strict_ids.contains(&m_child.id.as_str()));
    assert!(!strict_ids.contains(&m_other.id.as_str()));
}

#[test]
fn trigram_fts_finds_substring_paths_and_camel_case_identifiers() {
    let dir = tempfile::tempdir().unwrap();
    let db = MemoryDb::open(&dir.path().join("trigram.db")).unwrap();
    db.upsert_project(&ProjectIdentity {
        id: "proj_tri".into(),
        name: "app".into(),
        remote_url: None,
        root_path: "/tmp/app".into(),
        branch: None,
    })
    .unwrap();

    let created = db
        .create_memory(
            NewMemoryInput {
                scope: Some("project".into()),
                project_id: Some("proj_tri".into()),
                session_id: None,
                source_client: Some("antigravity".into()),
                memory_type: "architecture".into(),
                title: "useStreamData hook retries SSE reconnects".into(),
                summary: "Handles EventSource reconnect backoff".into(),
                content: "Keeps UI synced cleanly".into(),
                files: Some(vec!["ui/src/controllers/useStreamData.ts".into()]),
                tags: Some(vec!["sqlite_vec_index".into()]),
                status: Some("active".into()),
                supersedes_id: None,
            },
            None,
        )
        .unwrap();

    // Mid-identifier substring ("StreamData") fails unicode61 prefix match, succeeds via trigram.
    let hits = db
        .search_memories(
            &SearchFilter {
                query: Some("StreamData".into()),
                project_id: Some("proj_tri".into()),
                explain: Some(true),
                ..Default::default()
            },
            None,
        )
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].id, created.id);
    let exp = hits[0].explain.as_ref().unwrap();
    assert_eq!(exp.fts_rank, None);
    assert_eq!(exp.trigram_rank, Some(1));

    // Path substring ("controllers/useStreamData.ts") also resolves via trigram index.
    let path_hits = db
        .search_memories(
            &SearchFilter {
                query: Some("controllers/useStreamData.ts".into()),
                project_id: Some("proj_tri".into()),
                explain: Some(true),
                ..Default::default()
            },
            None,
        )
        .unwrap();
    assert_eq!(path_hits.len(), 1);
    assert_eq!(path_hits[0].explain.as_ref().unwrap().trigram_rank, Some(1));
}

#[test]
fn compaction_snapshot_summarizes_session_state_and_redacts_secrets() {
    let dir = tempfile::tempdir().unwrap();
    let db = MemoryDb::open(&dir.path().join("compact.db")).unwrap();
    db.upsert_project(&ProjectIdentity {
        id: "proj_c".into(),
        name: "demo".into(),
        remote_url: None,
        root_path: "/tmp/demo".into(),
        branch: Some("feat/compact".into()),
    })
    .unwrap();
    let sess = db
        .upsert_session("proj_c", "claude-code", "ext-c1", Some("feat/compact"))
        .unwrap();

    // Empty session yields empty snapshot.
    assert!(
        db.build_compaction_snapshot(&sess.id, 1_200)
            .unwrap()
            .is_empty()
    );

    db.insert_raw_event(
        &sess.id,
        "proj_c",
        "claude-code",
        "prompt",
        None,
        r#"{"prompt":"Fix auth middleware with Bearer sk-or-v1-1234567890abcdefghijklmnop"}"#,
    )
    .unwrap();
    db.insert_raw_event(
        &sess.id,
        "proj_c",
        "claude-code",
        "tool_use",
        Some("Edit"),
        r#"{"tool":"Edit","input":{"file_path":"src/server.rs"}}"#,
    )
    .unwrap();
    db.insert_raw_event(
        &sess.id,
        "proj_c",
        "claude-code",
        "tool_error",
        Some("Bash"),
        r#"{"tool":"Bash","input":{"command":"cargo test"},"output":"error[E0425]: cannot find value"}"#,
    )
    .unwrap();

    let snap = db.build_compaction_snapshot(&sess.id, 1_200).unwrap();
    assert!(snap.contains("## Compaction Resume"), "{snap}");
    assert!(snap.contains("feat/compact"), "{snap}");
    assert!(snap.contains("src/server.rs"), "{snap}");
    assert!(snap.contains("error[E0425]"), "{snap}");
    assert!(!snap.contains("sk-or-v1-1234567890"), "{snap}");
    assert!(snap.len() <= 1_200);
}

#[test]
fn usage_ledger_tracks_cache_tokens_and_unpriced_calls() {
    let dir = tempfile::tempdir().unwrap();
    let db = MemoryDb::open(&dir.path().join("usage_cache.db")).unwrap();
    db.record_usage(&UsageRecord {
        provider: "openrouter",
        model: "deepseek/deepseek-v4.1-flash-1017",
        operation: "distill",
        input_tokens: 1_000,
        output_tokens: 120,
        cache_read_tokens: 750,
        cache_creation_tokens: 50,
        estimated_cost_usd: 0.00025,
        cost_known: true,
        session_id: None,
        status: "ok",
        error_message: None,
    })
    .unwrap();
    db.record_usage(&UsageRecord {
        provider: "openai_compatible",
        model: "custom/internal-model",
        operation: "embed",
        input_tokens: 400,
        output_tokens: 0,
        cache_read_tokens: 0,
        cache_creation_tokens: 0,
        estimated_cost_usd: 0.0,
        cost_known: false,
        session_id: None,
        status: "ok",
        error_message: None,
    })
    .unwrap();

    let summary = db
        .usage_summary(&Settings::for_testing(), "fts_only".into())
        .unwrap();
    assert_eq!(summary.today_cache_read_tokens, 750);
    assert_eq!(summary.today_cache_creation_tokens, 50);
    assert_eq!(summary.all_time_cache_read_tokens, 750);
    assert_eq!(summary.all_time_cache_creation_tokens, 50);
    assert_eq!(summary.today_unpriced_calls, 1);

    let entries = db.recent_usage(10).unwrap();
    assert_eq!(entries.len(), 2);
    assert!(
        entries
            .iter()
            .any(|e| e.cost_known && e.cache_read_tokens == 750)
    );
    assert!(
        entries
            .iter()
            .any(|e| !e.cost_known && e.model == "custom/internal-model")
    );
}

#[test]
fn commit_distilled_batch_rolls_back_memories_when_transition_fails() {
    let db = MemoryDb::open_in_memory().unwrap();
    let ev = db
        .insert_raw_event(
            "s_atomic",
            "p_atomic",
            "codex",
            "prompt",
            None,
            r#"{"prompt":"hi"}"#,
        )
        .unwrap();
    let writes = vec![DistilledMemoryWrite {
        input: NewMemoryInput {
            scope: Some("global".into()),
            project_id: None,
            session_id: Some("s_atomic".into()),
            source_client: Some("codex".into()),
            memory_type: "decision".into(),
            title: "Should roll back".into(),
            summary: "Must not persist if transition fails".into(),
            content: "Details".into(),
            files: None,
            tags: None,
            status: Some("active".into()),
            supersedes_id: None,
        },
        embedding: None,
    }];
    let err = db.commit_distilled_batch(&[ev.id.clone(), "ev_missing".into()], writes);
    assert!(
        err.is_err(),
        "partial batch transition must fail atomically"
    );
    assert!(
        db.search_memories(&SearchFilter::default(), None)
            .unwrap()
            .is_empty(),
        "rolled-back transaction must leave zero partial memories"
    );
    let pending = db.pending_events_for_session("s_atomic", 10).unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].id, ev.id);
    assert_eq!(pending[0].state, "pending");
}

#[test]
fn retry_and_discard_blocking_failed_batch_are_safe_when_no_failed_batch() {
    let db = MemoryDb::open_in_memory().unwrap();
    let ev = db
        .insert_raw_event(
            "s_ok",
            "p_ok",
            "codex",
            "prompt",
            None,
            r#"{"prompt":"pending"}"#,
        )
        .unwrap();
    assert_eq!(db.retry_blocking_failed_batch("s_ok").unwrap(), 0);
    assert_eq!(db.discard_blocking_failed_batch("s_ok").unwrap(), 0);
    let pending = db.pending_events_for_session("s_ok", 10).unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].id, ev.id);

    let batch_id = db
        .claim_distillation_batch("s_ok", std::slice::from_ref(&ev.id))
        .unwrap()
        .unwrap();
    db.record_batch_failure(
        &batch_id,
        "provider rejected key sk-or-v1-secret1234567890abcdef",
        false,
        chrono::Utc::now(),
    )
    .unwrap();
    let failed = db.earliest_unresolved_event("s_ok").unwrap().unwrap();
    assert_eq!(failed.state, "failed");
    let reason = failed.failure_reason.as_deref().unwrap_or("");
    assert!(reason.contains("[REDACTED_API_KEY]"), "got: {reason}");
    assert!(
        !reason.contains("sk-or-v1-secret1234567890abcdef"),
        "got: {reason}"
    );
}

#[test]
fn ensure_column_locked_handles_concurrent_alter_race_and_propagates_real_errors() {
    use std::sync::{Arc, Barrier};

    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("race.db");
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE race_tbl (id INTEGER PRIMARY KEY);",
        )
        .unwrap();
    }

    let threads = 8;
    let columns = 20;
    let barrier = Arc::new(Barrier::new(threads));
    let mut handles = Vec::with_capacity(threads);

    for _ in 0..threads {
        let path = db_path.clone();
        let barrier = Arc::clone(&barrier);
        handles.push(std::thread::spawn(move || -> Result<()> {
            let conn = Connection::open(&path)?;
            conn.busy_timeout(std::time::Duration::from_secs(5))?;
            for i in 0..columns {
                let col = format!("c{i}");
                let ddl = format!("{col} TEXT");
                barrier.wait();
                ensure_column_locked(&conn, "race_tbl", &col, &ddl)?;
            }
            Ok(())
        }));
    }

    for h in handles {
        h.join().unwrap().unwrap();
    }

    let conn = Connection::open(&db_path).unwrap();
    for i in 0..columns {
        assert!(column_exists_locked(&conn, "race_tbl", &format!("c{i}")).unwrap());
    }
    // Non-duplicate errors (e.g. missing table) must still propagate.
    assert!(ensure_column_locked(&conn, "no_such_table", "x", "x TEXT").is_err());
}

#[test]
fn handoff_skips_prompts_and_sessions_that_say_nothing() {
    let db = MemoryDb::open_in_memory().unwrap();
    db.upsert_project(&ProjectIdentity {
        id: "proj_a".into(),
        name: "demo".into(),
        remote_url: None,
        root_path: "/tmp/demo".into(),
        branch: None,
    })
    .unwrap();
    let session = |ext_id: &str, prompts: &[&str]| {
        let sess = db
            .upsert_session("proj_a", "antigravity", ext_id, None)
            .unwrap();
        for prompt in prompts {
            let payload = serde_json::json!({ "prompt": prompt }).to_string();
            db.insert_raw_event(&sess.id, "proj_a", "antigravity", "prompt", None, &payload)
                .unwrap();
        }
    };
    // The oldest session is the useful one: empty ones must not use up its place.
    session(
        "useful",
        &[
            "fix login",
            "/launch",
            "修复登录错误",
            "yes",
            "[Image #1]",
            "ok, gas!",
        ],
    );
    for ext_id in ["empty-1", "empty-2", "empty-3"] {
        session(
            ext_id,
            &["gas", "2", "Iya, lanjut", "[Image #1] [Image #2]"],
        );
    }

    let (detail, _, handoffs) = db
        .build_session_briefing_for_start("proj_a", "current", 900, true)
        .unwrap();
    assert_eq!(handoffs.len(), 1, "{}", detail.briefing);
    assert_eq!(
        handoffs[0].prompts,
        ["修复登录错误", "/launch", "fix login"]
    );
}
