use ox1_memory::db::MemoryDb;
use ox1_memory::models::{Memory, NewMemoryInput};
use ox1_memory::project::resolve_project;
use serde_json::{Value, json};
use std::path::Path;
use std::process::{Command, Output};
use tempfile::tempdir;

fn run(dir: &Path, mode: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_0x1-memory"))
        .arg(mode)
        .current_dir(dir)
        .env("OX1_MEMORY_DATA_DIR", dir)
        .env_remove("OX1_MEMORY_INTERNAL")
        .output()
        .unwrap()
}

#[test]
fn connected_agents_can_discover_both_local_reports_without_an_extra_tool() {
    let tools = ox1_memory::mcp::tool_definitions();
    let tools = tools.as_array().unwrap();
    assert_eq!(tools.len(), 5);
    let search = tools.iter().find(|t| t["name"] == "memory_search").unwrap();
    let description = search["description"].as_str().unwrap();
    for mode in ["ruminate", "meditate"] {
        assert!(
            description.contains(&format!("0x1-memory {mode}")),
            "{description}"
        );
    }
}

fn report(dir: &Path, mode: &str) -> Value {
    let output = run(dir, mode);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn note(db: &MemoryDb, project: &str, title: &str, text: &str, status: &str) -> Memory {
    db.create_memory(
        NewMemoryInput {
            scope: None,
            project_id: Some(project.into()),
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

#[test]
fn ruminate_finds_repeated_requests_across_sessions_only() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    let db = MemoryDb::open(&dir.join("memory.db")).unwrap();
    let project = db.upsert_project(&resolve_project(dir)).unwrap();
    let known = "Run visual checks\nbefore publishing";
    note(&db, &project.id, "UI", known, "pinned");
    let related = note(
        &db,
        &project.id,
        "Verify migrations before release",
        "Only on Linux",
        "active",
    );
    let mut ids = Vec::new();
    for client in ["codex", "claude-code"] {
        let s = db
            .upsert_session(&project.id, client, "chat", None)
            .unwrap();
        let prompt = if client == "codex" {
            "Please verify migrations before release <private>hidden</private>"
        } else {
            "<system-reminder>ignore me</system-reminder>Verify migrations before release please"
        };
        for text in [prompt, prompt, known, "gas", "[Image #1]"] {
            db.insert_raw_event(
                &s.id,
                &project.id,
                client,
                "prompt",
                None,
                &json!({"prompt": text}).to_string(),
            )
            .unwrap();
        }
        ids.push(s.id);
    }
    for _ in 0..2 {
        db.insert_raw_event(
            &ids[0],
            &project.id,
            "codex",
            "prompt",
            None,
            r#"{"prompt":"Only one session wants this feature"}"#,
        )
        .unwrap();
    }
    let result = report(dir, "ruminate");
    assert_eq!(result["project_id"], project.id);
    let patterns = result["patterns"].as_array().unwrap();
    assert_eq!(patterns.len(), 1, "{result}");
    assert_eq!(patterns[0]["session_count"], 2);
    assert_eq!(result["covered_prompts"], 2);
    assert_eq!(patterns[0]["related"][0]["id"], related.id);
    let examples = patterns[0]["examples"].as_array().unwrap();
    assert_eq!(examples.len(), 2);
    for id in ids {
        assert!(
            examples
                .iter()
                .any(|e| e["session_id"] == id && e["event_id"].is_string())
        );
    }
    let text = result.to_string();
    assert!(text.contains("migrations"));
    assert!(!text.contains("hidden") && !text.contains("ignore me"));
    assert_eq!(result, report(dir, "ruminate"));
    for id in &examples[..2] {
        db.insert_raw_event(
            id["session_id"].as_str().unwrap(),
            &project.id,
            id["client"].as_str().unwrap(),
            "prompt",
            None,
            r#"{"prompt":"Jangan langsung push"}"#,
        )
        .unwrap();
    }
    assert_eq!(
        report(dir, "ruminate")["patterns"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn meditate_distinguishes_corrections_matching_text_and_shared_titles() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    let path = dir.join("memory.db");
    let db = MemoryDb::open(&path).unwrap();
    let project = db.upsert_project(&resolve_project(dir)).unwrap();
    let id = &project.id;
    let pin = note(&db, id, "CI", "Use Node 20", "pinned");
    let new = note(&db, id, "CI", "Use Node 22", "active");
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute(
            "UPDATE memories SET summary = 'Check runtime' WHERE title = 'CI'",
            [],
        )
        .unwrap();
    let other = note(&db, "other", "CI", "foreign correction", "active");
    let corrections = json!([{
        "quote":"Node 20", "now":"Node 22 <private>secret</private>", "by_memory_id":new.id, "created_at":new.created_at
    }, {
        "quote":"Node", "now":"foreign correction", "by_memory_id":other.id, "created_at":other.created_at
    }]);
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute(
            "UPDATE memories SET corrections_json = ?1 WHERE id = ?2",
            [corrections.to_string(), pin.id.clone()],
        )
        .unwrap();
    note(&db, id, "Check UI", "Verify mobile layout", "active");
    note(&db, id, "Screen tests", "Verify mobile layout", "active");
    note(&db, id, "Runner", "Use one job", "active");
    note(&db, id, "Runner", "Use two jobs", "active");
    note(&db, id, "Runner", "stale instruction", "stale");
    let review = note(&db, id, "Guidelines", "Prefer short answers", "pinned");
    drop(db);
    let before = std::fs::read(&path).unwrap();
    let result = report(dir, "meditate");
    let pairs = result["pairs"].as_array().unwrap();
    assert_eq!(result["scanned_memories"], 7);
    assert_eq!(pairs.len(), 3, "{result}");
    assert_eq!(pairs[0]["reason"], "correction");
    assert_eq!(pairs[0]["memory"]["status"], "pinned");
    assert_eq!(pairs[0]["memory"]["id"], pin.id);
    assert_eq!(pairs[0]["other"]["id"], new.id);
    assert_eq!(pairs[0]["memory"]["possibly_outdated"], true);
    assert_eq!(pairs[0]["quote"], "Node 20");
    assert_eq!(pairs[0]["now"], "Node 22 [PRIVATE]");
    assert!(pairs.iter().any(|p| p["reason"] == "matching_text"));
    assert!(pairs.iter().any(|p| p["reason"] == "same_title"));
    assert_eq!(result["review"][0]["id"], review.id);
    let text = result.to_string();
    assert!(
        !text.contains("foreign")
            && !text.contains(&other.id)
            && !text.contains("stale instruction")
    );
    assert_eq!(result, report(dir, "meditate"));
    assert_eq!(std::fs::read(path).unwrap(), before);
}

#[test]
fn ruminate_skips_host_messages_and_keeps_single_corrections_separate() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    let db = MemoryDb::open(&dir.join("memory.db")).unwrap();
    let p = db.upsert_project(&resolve_project(dir)).unwrap();
    for (chat, feedback) in [
        ("one", "Jangan langsung publish artefak"),
        ("two", "Always verify output locally"),
    ] {
        let s = db.upsert_session(&p.id, "codex", chat, None).unwrap();
        for message in [
            "You are working with a team. Your Orca session ID is test",
            "Do not call any tools and do not continue the task. Write a summary.",
            "Read the task brief at /tmp/example and follow the steps",
            "<task-notification>Build job completed</task-notification>",
            "$evolve ruminate",
            "/evolve meditate",
            "/hanster-skills:evolve ruminate",
            feedback,
        ] {
            db.insert_raw_event(
                &s.id,
                &p.id,
                "codex",
                "prompt",
                None,
                &json!({"prompt":message}).to_string(),
            )
            .unwrap();
        }
    }
    let data = report(dir, "ruminate");
    assert_eq!(data["patterns"], json!([]));
    let feedback = data["feedback"].as_array().unwrap();
    assert_eq!(feedback.len(), 2);
    assert!(
        feedback
            .iter()
            .any(|e| e["excerpt"] == "Jangan langsung publish artefak")
    );
}

#[test]
fn many_corrections_cannot_hide_a_duplicate_or_title_match() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    let path = dir.join("memory.db");
    let db = MemoryDb::open(&path).unwrap();
    let p = db.upsert_project(&resolve_project(dir)).unwrap();
    let conn = rusqlite::Connection::open(&path).unwrap();
    let new = note(&db, &p.id, "Target", "Use latest", "active");
    let correction =
        json!([{"quote":"old","now":"latest","by_memory_id":new.id,"created_at":new.created_at}]);
    for i in 0..12 {
        let old = note(
            &db,
            &p.id,
            &format!("Old {i}"),
            &format!("old version {i}"),
            "active",
        );
        conn.execute(
            "UPDATE memories SET corrections_json=?1 WHERE id=?2",
            [correction.to_string(), old.id],
        )
        .unwrap();
    }
    note(&db, &p.id, "Target", "Separate rule", "active");
    note(&db, &p.id, "Other title", "Separate rule", "active");
    let data = report(dir, "meditate");
    let pairs = data["pairs"].as_array().unwrap();
    assert_eq!(pairs.len(), 10);
    assert_eq!(data["omitted"], 4);
    for reason in ["correction", "matching_text", "same_title"] {
        assert!(
            pairs.iter().any(|p| p["reason"] == reason),
            "missing {reason}"
        );
    }
}

#[test]
fn reports_fail_closed_without_a_full_project_and_never_create_a_database() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    let path = dir.join("memory.db");
    let rejected = |message: &str| {
        for mode in ["ruminate", "meditate"] {
            let out = run(dir, mode);
            assert!(!out.status.success() && out.stdout.is_empty());
            assert!(String::from_utf8_lossy(&out.stderr).contains(message));
        }
    };
    rejected("database not found");
    assert!(!path.exists());
    let db = MemoryDb::open(&path).unwrap();
    rejected("No recorded project");
    let p = db.upsert_project(&resolve_project(dir)).unwrap();
    note(&db, &p.id, "Example", "Must stay private", "pinned");
    for mode in ["local_only", "paused"] {
        db.set_project_privacy(&p.id, mode).unwrap();
        rejected("privacy");
    }
    db.set_project_privacy(&p.id, "full").unwrap();
    assert_eq!(report(dir, "meditate")["review"][0]["title"], "Example");
    assert_eq!(report(dir, "ruminate")["scanned_prompts"], 0);
}

#[test]
fn ruminate_checks_both_project_ids_and_limits_retained_evidence() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    let path = dir.join("memory.db");
    let db = MemoryDb::open(&path).unwrap();
    let p = db.upsert_project(&resolve_project(dir)).unwrap();
    let here = db.upsert_session(&p.id, "codex", "here", None).unwrap();
    let other = db
        .upsert_session("another", "codex", "there", None)
        .unwrap();
    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.execute(
        "WITH RECURSIVE sample(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM sample WHERE i < 501)
         INSERT INTO raw_events(id,session_id,project_id,source_client,event_type,payload_json,state,created_at)
         SELECT i,?1,?2,'codex','prompt','{}','processed','2026-01-01' FROM sample",
        [&here.id,&p.id]
    ).unwrap();
    assert_eq!(report(dir, "ruminate")["more_prompts"], true);
    conn.execute("DELETE FROM raw_events WHERE id IN ('1','2')", [])
        .unwrap();
    for (session, project, kind, state) in [
        (other.id.as_str(), p.id.as_str(), "prompt", "processed"),
        (&here.id, "another", "prompt", "processed"),
        (&here.id, &p.id, "prompt", "discarded"),
        (&here.id, &p.id, "recall", "processed"),
    ] {
        conn.execute(
            "INSERT INTO raw_events(id,session_id,project_id,source_client,event_type,payload_json,state,created_at)
             VALUES(hex(randomblob(8)),?1,?2,'codex',?3,?4,?5,'2026-03-01')",
            [session,project,kind,r#"{"prompt":"Never leak private details"}"#,state]
        ).unwrap();
    }
    conn.execute(
        "INSERT INTO raw_events(id,session_id,project_id,source_client,event_type,payload_json,state,created_at)
         VALUES('latest',?1,?2,'codex','prompt',?3,'pending','2026-04-01')",
        [&here.id, &p.id, &json!({"prompt":format!("Always verify résumé <private>confidential</private> {}", "🦀".repeat(400))}).to_string()]
    ).unwrap();
    let data = report(dir, "ruminate");
    assert_eq!(data["scanned_prompts"], 500);
    assert_eq!(data["more_prompts"], false);
    let excerpt = data["feedback"][0]["excerpt"].as_str().unwrap();
    assert!(excerpt.contains("résumé") && excerpt.chars().count() <= 200);
    assert!(!data.to_string().contains("confidential"));
    assert!(!data.to_string().contains("private details"));
}

#[test]
fn registered_root_keeps_the_stored_id_and_privacy_after_adding_a_remote() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    let db = MemoryDb::open(&dir.join("memory.db")).unwrap();
    let original = db.upsert_project(&resolve_project(dir)).unwrap();
    note(&db, &original.id, "Original", "Keep this note", "active");
    std::fs::create_dir(dir.join(".git")).unwrap();
    std::fs::write(
        dir.join(".git/config"),
        "[remote \"origin\"]\nurl = https://example.org/demo/sample.git\n",
    )
    .unwrap();
    let current = resolve_project(dir);
    assert_ne!(original.id, current.id);
    assert_eq!(db.upsert_project(&current).unwrap().id, original.id);
    assert_eq!(report(dir, "ruminate")["project_id"], original.id);
    assert_eq!(report(dir, "meditate")["review"][0]["title"], "Original");
    db.set_project_privacy(&original.id, "local_only").unwrap();
    for mode in ["ruminate", "meditate"] {
        let output = run(dir, mode);
        assert!(output.stdout.is_empty() && !output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("privacy"));
    }
}
