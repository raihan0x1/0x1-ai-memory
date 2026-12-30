//! A new memory makes older ones outdated: rules, privacy, retries and where corrections show.
//! The provider is a fake, so these tests cover the rules and not the model's judgment.

use axum::{Json, Router, routing::post};
use chrono::{Duration, Utc};
use ox1_memory::backup::{
    ExportOptions, ImportOptions, PortableBundle, export_portable_bundle, import_portable_bundle,
};
use ox1_memory::clock::Clock;
use ox1_memory::config::Settings;
use ox1_memory::db::{MemoryDb, Replacement, UsageRecord};
use ox1_memory::embed::Embedder;
use ox1_memory::llm::MemoryLlmClient;
use ox1_memory::models::{
    Memory, MemoryCorrection, NewMemoryInput, StreamEvent, UpdateMemoryInput,
};
use ox1_memory::project::ProjectIdentity;
use ox1_memory::replace::run_replacement_checks;
use serde_json::{Value, json};
use std::path::Path;
use std::sync::{Arc, Mutex};
use tempfile::{TempDir, tempdir};
use tokio::sync::broadcast;

/// What the fake provider claims about the older memory with this title.
#[derive(Clone)]
struct Verdict {
    title: &'static str,
    kind: &'static str,
    quote: &'static str,
    evidence: &'static str,
    about: &'static str,
    rest_useful: bool,
}

#[derive(Default)]
struct Provider {
    verdicts: Vec<Verdict>,
    broken: bool,
    /// Which confirmation question the provider answers with "no": 1 or 2.
    objection: Option<u8>,
    prompts: Vec<String>,
    /// Runs once, while the first call is being answered.
    meanwhile: Option<Box<dyn FnOnce() + Send>>,
}

fn answer(provider: &mut Provider, system: &str, user: &str) -> String {
    provider.prompts.push(user.to_string());
    if let Some(change) = provider.meanwhile.take() {
        change();
    }
    if provider.broken {
        return "not json".into();
    }
    if system.contains("conflict|no_conflict") {
        let no = provider.objection == Some(1);
        return json!({ "answer": if no { "no_conflict" } else { "conflict" } }).to_string();
    }
    if system.contains("right|wrong") {
        let no = provider.objection == Some(2);
        return json!({ "answer": if no { "wrong" } else { "right" } }).to_string();
    }
    if let Some((_, older)) = user.split_once("OLDER memories:\n") {
        let mut outdated = vec![json!({"n": 99, "verdict": "all", "quote": "x", "now": "y"})];
        for entry in older.split("\n\n") {
            let Some((n, rest)) = entry.trim_start_matches('[').split_once(']') else {
                continue;
            };
            for v in &provider.verdicts {
                if rest.lines().next().is_some_and(|l| l.ends_with(v.title)) {
                    outdated.push(json!({
                        "n": n.parse::<usize>().unwrap(),
                        "verdict": v.kind, "quote": v.quote, "now": "The limit was removed."
                    }));
                }
            }
        }
        return json!({ "outdated": outdated }).to_string();
    }
    let v = provider
        .verdicts
        .iter()
        .find(|v| user.lines().nth(1).is_some_and(|l| l.ends_with(v.title)))
        .unwrap();
    json!({
        "same_thing": true, "both_true": false, "evidence": v.evidence,
        "rest_useful": v.rest_useful, "about": v.about
    })
    .to_string()
}

struct Env {
    db: MemoryDb,
    provider: Arc<Mutex<Provider>>,
    settings: Settings,
    embedder: Embedder,
    events: broadcast::Sender<StreamEvent>,
    tmp: TempDir,
}

impl Env {
    async fn new() -> Self {
        let provider = Arc::new(Mutex::new(Provider::default()));
        let shared = provider.clone();
        let router = Router::new().route(
            "/v1/chat/completions",
            post(move |Json(body): Json<Value>| {
                let user = body["messages"][1]["content"].as_str().unwrap().to_string();
                let system = body["messages"][0]["content"].as_str().unwrap().to_string();
                let content = answer(&mut shared.lock().unwrap(), &system, &user);
                async move {
                    Json(json!({
                        "choices": [{ "message": { "content": content } }],
                        "usage": { "prompt_tokens": 10, "completion_tokens": 5, "cost": 0.001 }
                    }))
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

        let tmp = tempdir().unwrap();
        let db = MemoryDb::open(&tmp.path().join("memory.db")).unwrap();
        let mut settings = Settings::for_testing();
        settings.provider = "openai_compatible".into();
        settings.base_url = format!("http://{address}/v1");
        settings.model = "mock-model".into();
        db.save_settings(&settings).unwrap();
        for id in ["proj_a", "proj_b"] {
            add_project(&db, id);
        }
        Self {
            db,
            provider,
            settings,
            embedder: Embedder::new(tmp.path().join("models")),
            events: broadcast::channel(16).0,
            tmp,
        }
    }

    fn verdicts(&self, verdicts: Vec<Verdict>) {
        self.provider.lock().unwrap().verdicts = verdicts;
    }

    async fn check(&self, clock: &Clock) {
        run_replacement_checks(
            &self.db,
            &self.embedder,
            &MemoryLlmClient::new(),
            &self.events,
            &self.settings,
            clock,
        )
        .await;
    }

    async fn settle(&self) {
        // Older fixtures are queued too; give every one of them its turn.
        for _ in 0..6 {
            self.check(&Clock::system()).await;
        }
    }

    fn get(&self, id: &str) -> Memory {
        self.db.get_memories_by_ids(&[id.to_string()]).unwrap()[0].clone()
    }
}

fn add_project(db: &MemoryDb, id: &str) {
    db.upsert_project(&ProjectIdentity {
        id: id.into(),
        name: id.into(),
        remote_url: Some(format!("github.com/u/{id}")),
        root_path: format!("/tmp/{id}"),
        branch: None,
    })
    .unwrap();
}

fn save(db: &MemoryDb, project: &str, status: &str, title: &str, content: &str) -> String {
    db.create_memory(
        NewMemoryInput {
            scope: Some("project".into()),
            project_id: Some(project.into()),
            session_id: None,
            source_client: Some("codex".into()),
            memory_type: "decision".into(),
            title: title.into(),
            summary: "Compact limit setting".into(),
            content: content.into(),
            files: None,
            tags: Some(vec!["compact".into(), "limit".into()]),
            status: Some(status.into()),
            supersedes_id: None,
        },
        None,
    )
    .unwrap()
    .id
}

fn verdict(title: &'static str, kind: &'static str, about: &'static str) -> Verdict {
    Verdict {
        title,
        kind,
        quote: "limit is 90k",
        evidence: "the 90k limit is gone",
        about,
        rest_useful: kind == "part",
    }
}

const OLD: &str = "The limit is 90k. Restart after editing.";
const NEW: &str = "Decided today: the 90k limit is gone.";

#[tokio::test]
async fn one_memory_replaces_several_and_leaves_protected_ones_alone() {
    let env = Env::new().await;
    add_project(&env.db, "proj_private");
    env.db
        .set_project_privacy("proj_private", "local_only")
        .unwrap();
    let first = save(&env.db, "proj_a", "active", "First old", OLD);
    let second = save(&env.db, "proj_a", "active", "Second old", OLD);
    let elsewhere = save(&env.db, "proj_b", "active", "Computer setting", OLD);
    let repo_fact = save(&env.db, "proj_b", "active", "Repo decision", OLD);
    let pinned = save(&env.db, "proj_a", "pinned", "Pinned rule", OLD);
    let private = save(&env.db, "proj_private", "active", "Private note", OLD);
    let misquoted = save(
        &env.db,
        "proj_a",
        "active",
        "Misquoted",
        "Nothing relevant.",
    );
    let new = save(&env.db, "proj_a", "active", "Limit removed", NEW);
    env.verdicts(vec![
        verdict("First old", "all", "project"),
        verdict("Second old", "all", "project"),
        verdict("Computer setting", "all", "computer"),
        verdict("Repo decision", "all", "project"),
        verdict("Pinned rule", "all", "computer"),
        verdict("Private note", "all", "computer"),
        verdict("Misquoted", "all", "project"),
    ]);
    // Only the last memory carries the evidence, so earlier fixtures replace nothing.
    env.settle().await;

    for id in [&first, &second, &elsewhere] {
        let old = env.get(id);
        assert_eq!(old.status, "superseded", "{}", old.title);
        assert_eq!(old.superseded_by.as_deref(), Some(new.as_str()));
    }
    for id in [&repo_fact, &private, &misquoted] {
        let old = env.get(id);
        assert_eq!(old.status, "active", "{}", old.title);
        assert!(old.corrections.is_empty(), "{}", old.title);
    }
    // A pinned memory is questioned, never replaced, even when nothing in it still holds.
    let pinned = env.get(&pinned);
    assert_eq!(pinned.status, "pinned");
    assert_eq!(pinned.corrections[0].by_memory_id, new);
    let prompts = env.provider.lock().unwrap().prompts.join("\n");
    // The fake endpoint is local, so the private memory may be judged, but only by itself.
    for prompt in prompts
        .split("NEW memory:")
        .filter(|p| p.contains("Private note"))
    {
        assert!(prompt.trim_start().starts_with("(proj_private"), "{prompt}");
    }
}

#[tokio::test]
async fn a_project_decision_questions_a_pinned_global_memory_until_the_user_answers() {
    let env = Env::new().await;
    let global = |title: &str, status: &str| {
        let input = NewMemoryInput {
            scope: Some("global".into()),
            project_id: None,
            session_id: None,
            source_client: Some("mcp".into()),
            memory_type: "preference".into(),
            title: title.into(),
            summary: "Compact limit setting".into(),
            content: OLD.into(),
            files: None,
            tags: Some(vec!["compact".into(), "limit".into()]),
            status: Some(status.into()),
            supersedes_id: None,
        };
        env.db.create_memory(input, None).unwrap().id
    };
    let pinned = global("Pinned global", "pinned");
    let unpinned = global("Plain global", "active");
    let new = save(&env.db, "proj_a", "active", "Limit removed", NEW);
    env.verdicts(vec![
        verdict("Pinned global", "all", "project"),
        verdict("Plain global", "all", "project"),
    ]);
    env.settle().await;

    assert_eq!(env.get(&unpinned).status, "active");
    assert!(env.get(&unpinned).corrections.is_empty());
    let questioned = env.get(&pinned);
    assert_eq!(questioned.status, "pinned");
    assert_eq!(questioned.content, OLD);
    assert_eq!(questioned.corrections.len(), 1);
    // Every project sees the pin, so every project's Briefing carries the question.
    let briefing = || {
        env.db
            .build_session_briefing(Some("proj_b"), 900)
            .unwrap()
            .0
    };
    assert!(
        briefing().contains("Ask the user whether it still applies"),
        "{}",
        briefing()
    );

    // "Yes, still valid": the agent can record the answer, and the question is gone.
    ox1_memory::mcp::handle_rpc(
        json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": "memory_update",
                            "arguments": { "id": pinned, "dismiss_correction_by": new } } }),
        &env.db,
        &env.embedder,
        &env.events,
        None,
    )
    .await
    .unwrap();
    assert_eq!(env.get(&pinned).status, "pinned");
    assert!(briefing().contains("Pinned global"));
    assert!(!briefing().contains("Possibly outdated"), "{}", briefing());
}

#[tokio::test]
async fn a_memory_unpinned_during_its_check_is_left_alone() {
    let env = Env::new().await;
    let pinned = save(&env.db, "proj_a", "pinned", "Pinned rule", OLD);
    env.settle().await;
    save(&env.db, "proj_a", "active", "Limit removed", NEW);
    env.verdicts(vec![verdict("Pinned rule", "all", "project")]);
    let (db, id) = (env.db.clone(), pinned.clone());
    env.provider.lock().unwrap().meanwhile = Some(Box::new(move || {
        let patch = UpdateMemoryInput {
            status: Some("active".into()),
            ..Default::default()
        };
        db.update_memory(&id, patch).unwrap();
    }));
    env.check(&Clock::system()).await;
    assert_eq!(env.get(&pinned).status, "active");
    assert!(env.get(&pinned).corrections.is_empty());
}

#[tokio::test]
async fn a_single_objection_keeps_the_older_memory_unchanged() {
    for objection in [Some(1), Some(2), None] {
        let env = Env::new().await;
        env.provider.lock().unwrap().objection = objection;
        env.verdicts(vec![verdict("Compact limit", "part", "project")]);
        let old = save(&env.db, "proj_a", "active", "Compact limit", OLD);
        env.settle().await;
        save(&env.db, "proj_a", "active", "Limit removed", NEW);
        env.check(&Clock::system()).await;
        let kept = env.get(&old);
        assert_eq!(
            kept.corrections.is_empty(),
            objection.is_some(),
            "{objection:?}"
        );
    }
}

#[tokio::test]
async fn private_projects_wait_while_the_provider_is_external() {
    let env = Env::new().await;
    save(&env.db, "proj_b", "active", "Public note", OLD);
    let id = save(&env.db, "proj_a", "active", "Private note", OLD);
    assert_eq!(
        env.db.replacement_candidates(&env.get(&id)).unwrap().len(),
        1
    );
    env.db.set_project_privacy("proj_a", "local_only").unwrap();
    let due = |external| {
        env.db
            .due_replacement_checks(external, Utc::now(), 10)
            .unwrap()
            .into_iter()
            .map(|c| c.memory.title)
            .collect::<Vec<_>>()
    };
    assert_eq!(due(true), ["Public note"]);
    assert_eq!(due(false), ["Public note", "Private note"]);
    // A private memory must not be compared with, or quoted in, anything outside its project.
    assert!(
        env.db
            .replacement_candidates(&env.get(&id))
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn partly_replaced_memory_stays_active_and_shows_its_correction() {
    let env = Env::new().await;
    let old = save(&env.db, "proj_a", "active", "Old limit", OLD);
    let before = env.get(&old);
    let new = save(&env.db, "proj_a", "active", "Limit removed", NEW);
    env.verdicts(vec![verdict("Old limit", "part", "project")]);
    env.settle().await;

    let after = env.get(&old);
    assert_eq!(after.status, "active");
    assert_eq!(after.content, OLD);
    assert_eq!(after.updated_at, before.updated_at);
    assert_eq!(after.corrections.len(), 1);
    assert_eq!(after.corrections[0].quote, "limit is 90k");
    assert_eq!(after.corrections[0].by_memory_id, new);

    let note =
        format!("Possibly outdated: \"limit is 90k\". Newer: The limit was removed. (id:{new})");
    let (briefing, _) = env.db.build_session_briefing(Some("proj_a"), 900).unwrap();
    assert!(briefing.contains(&note), "{briefing}");
    for (tool, args) in [
        ("memory_search", json!({ "query": "compact limit" })),
        ("memory_get", json!({ "ids": [old] })),
    ] {
        let response = ox1_memory::mcp::handle_rpc(
            json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                    "params": { "name": tool, "arguments": args } }),
            &env.db,
            &env.embedder,
            &env.events,
            None,
        )
        .await
        .unwrap();
        let text = response["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("The limit was removed."), "{tool}: {text}");
    }

    // A second machine receives it, and later its removal, although `updated_at` never changed.
    let other = MemoryDb::open(&env.tmp.path().join("other.db")).unwrap();
    let sync = || import(&other, &env.tmp, &export(&env.db));
    sync();
    let copy = |id: &str| other.get_memories_by_ids(&[id.to_string()]).unwrap()[0].clone();
    assert_eq!(copy(&old).corrections, after.corrections);
    env.db
        .update_memory(
            &old,
            UpdateMemoryInput {
                dismiss_correction_by: Some(new.clone()),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(env.get(&old).corrections.is_empty());
    sync();
    assert!(copy(&old).corrections.is_empty());
}

fn export(db: &MemoryDb) -> PortableBundle {
    // Sync carries tombstones, unlike a plain export.
    let options = ExportOptions {
        include_tombstones: true,
        ..Default::default()
    };
    export_portable_bundle(db, &options).unwrap()
}

fn import(db: &MemoryDb, tmp: &TempDir, bundle: &PortableBundle) {
    let options = ImportOptions {
        create_safety_backup: false,
        ..Default::default()
    };
    import_portable_bundle(db, tmp.path(), bundle, &options).unwrap();
}

fn edit(db: &MemoryDb, id: &str, content: &str) {
    let patch = UpdateMemoryInput {
        content: Some(content.into()),
        ..Default::default()
    };
    db.update_memory(id, patch).unwrap();
}

fn load(db: &MemoryDb, id: &str) -> Memory {
    db.get_memories_by_ids(&[id.to_string()]).unwrap()[0].clone()
}

fn correct(db: &MemoryDb, new: &str, old: &str) -> Vec<Memory> {
    let part = Replacement {
        old_id: old.into(),
        full: false,
        quote: "limit is 90k".into(),
        now: "Gone.".into(),
        pinned: false,
    };
    db.apply_replacements(&load(db, new), &[part], Utc::now())
        .unwrap()
}

#[tokio::test]
async fn corrections_end_with_their_cause() {
    let env = Env::new().await;
    let old = save(&env.db, "proj_a", "active", "Old limit", OLD);
    let second = save(&env.db, "proj_a", "active", "Newer", OLD);
    let third = save(&env.db, "proj_a", "active", "Newest", NEW);

    // The newest correction of the same phrase wins.
    correct(&env.db, &second, &old);
    correct(&env.db, &third, &old);
    let corrections: Vec<MemoryCorrection> = env.get(&old).corrections;
    assert_eq!(corrections.len(), 1);
    assert_eq!(corrections[0].by_memory_id, third);

    // Deleting the newer memory removes the text it left behind.
    env.db.delete_memory(&third).unwrap();
    assert!(env.get(&old).corrections.is_empty());

    // Archiving it does too, but the archived memory keeps its own corrections.
    let archived = save(&env.db, "proj_a", "active", "Wrong note", OLD);
    correct(&env.db, &archived, &old);
    assert_eq!(correct(&env.db, &archived, &second).len(), 1);
    let later = save(&env.db, "proj_a", "active", "Later note", NEW);
    correct(&env.db, &later, &archived);
    let archive = |id: &str| {
        let patch = UpdateMemoryInput {
            status: Some("archived".into()),
            ..Default::default()
        };
        env.db.update_memory(id, patch).unwrap();
    };
    archive(&archived);
    assert!(env.get(&old).corrections.is_empty());
    assert!(env.get(&second).corrections.is_empty());
    assert_eq!(env.get(&archived).corrections.len(), 1);

    // Editing the outdated phrase away resolves it.
    correct(&env.db, &second, &old);
    env.db
        .update_memory(
            &old,
            UpdateMemoryInput {
                content: Some("No limit. Restart after editing.".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(env.get(&old).corrections.is_empty());

    // Text from a project that became private is not exported through another memory.
    let from_b = save(&env.db, "proj_b", "active", "From B", NEW);
    let old = save(&env.db, "proj_a", "active", "Another limit", OLD);
    let late = save(&env.db, "proj_b", "active", "Late from B", NEW);
    assert!(
        correct(&env.db, &from_b, &old).is_empty(),
        "older never wins"
    );
    assert_eq!(correct(&env.db, &late, &old).len(), 1);
    env.db.set_project_privacy("proj_b", "local_only").unwrap();
    let bundle = export_portable_bundle(&env.db, &ExportOptions::default()).unwrap();
    let exported = bundle.memories.iter().find(|m| m.id == old).unwrap();
    assert!(exported.corrections.is_empty());
}

#[tokio::test]
async fn two_memories_replacing_the_same_one_leave_one_valid_link() {
    let env = Env::new().await;
    let old = save(&env.db, "proj_a", "active", "Old limit", OLD);
    let one = save(&env.db, "proj_a", "active", "One", NEW);
    let two = save(&env.db, "proj_a", "active", "Two", NEW);
    let handles: Vec<_> = [one.clone(), two.clone()]
        .into_iter()
        .map(|new| {
            let (db, old_id) = (env.db.clone(), old.clone());
            std::thread::spawn(move || {
                let full = Replacement {
                    old_id,
                    full: true,
                    quote: "limit is 90k".into(),
                    now: "Gone.".into(),
                    pinned: false,
                };
                db.apply_replacements(&load(&db, &new), &[full], Utc::now())
                    .unwrap()
                    .len()
            })
        })
        .collect();
    let changed: usize = handles.into_iter().map(|h| h.join().unwrap()).sum();
    assert_eq!(changed, 1);
    let link = env.get(&old).superseded_by.unwrap();
    assert!(link == one || link == two);
}

#[tokio::test]
async fn failed_check_keeps_the_memory_and_is_retried_within_budget() {
    let mut env = Env::new().await;
    let old = save(&env.db, "proj_a", "active", "Old limit", OLD);
    env.settle().await;
    let new = save(&env.db, "proj_a", "active", "Limit removed", NEW);
    env.verdicts(vec![verdict("Old limit", "all", "project")]);

    env.provider.lock().unwrap().broken = true;
    env.check(&Clock::system()).await;
    assert_eq!(env.get(&new).status, "active");
    assert_eq!(env.get(&old).status, "active");
    env.provider.lock().unwrap().broken = false;
    let calls = || env.provider.lock().unwrap().prompts.len();
    let after_failure = calls();
    env.check(&Clock::system()).await;
    assert_eq!(calls(), after_failure, "retry waits for its delay");

    // Half of the daily cap is reserved for Distillation.
    env.settings.daily_token_cap = 1_000;
    env.db
        .record_usage(&UsageRecord {
            provider: "openai_compatible",
            model: "mock-model",
            operation: "distill",
            input_tokens: 500,
            output_tokens: 0,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            estimated_cost_usd: 0.0,
            cost_known: true,
            session_id: None,
            status: "ok",
            error_message: None,
        })
        .unwrap();
    let later = Clock::manual(Utc::now() + Duration::minutes(6));
    env.check(&later).await;
    assert_eq!(calls(), after_failure, "budget is respected");

    env.settings.daily_token_cap = 0;
    env.check(&later).await;
    assert_eq!(env.get(&old).superseded_by.as_deref(), Some(new.as_str()));
}

#[test]
fn existing_database_gains_corrections_without_losing_memories() {
    let tmp = tempdir().unwrap();
    let path: &Path = &tmp.path().join("memory.db");
    let id = {
        let db = MemoryDb::open(path).unwrap();
        add_project(&db, "proj_a");
        save(&db, "proj_a", "active", "Kept", OLD)
    };
    rusqlite::Connection::open(path)
        .unwrap()
        .execute_batch(
            "ALTER TABLE memories DROP COLUMN corrections_json;
             ALTER TABLE memories DROP COLUMN corrected_at;
             DROP TABLE replacement_checks;",
        )
        .unwrap();
    let db = MemoryDb::open(path).unwrap();
    let kept = &db.get_memories_by_ids(std::slice::from_ref(&id)).unwrap()[0];
    assert_eq!(kept.content, OLD);
    assert!(kept.corrections.is_empty());
    // Existing memories are not queued, so an upgrade does not trigger a wave of model calls.
    assert!(
        db.due_replacement_checks(true, Utc::now(), 10)
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn text_that_becomes_private_during_a_sweep_is_not_sent() {
    // The provider is local here, so a paused project stands in for "may not be sent".
    let env = Env::new().await;
    save(&env.db, "proj_a", "active", "Old limit", OLD);
    env.settle().await;
    save(&env.db, "proj_a", "active", "Limit removed", NEW);
    save(&env.db, "proj_b", "active", "Old B", "Secret plan of B");
    save(&env.db, "proj_b", "active", "New B", "Secret change of B");
    env.verdicts(vec![verdict("Old limit", "part", "project")]);
    let db = env.db.clone();
    env.provider.lock().unwrap().meanwhile = Some(Box::new(move || {
        db.set_project_privacy("proj_b", "paused").unwrap();
    }));
    env.settle().await;
    let prompts = env.provider.lock().unwrap().prompts.join("\n");
    assert!(!prompts.contains("Secret change of B"), "{prompts}");

    // The same holds between two calls of one check, and nothing is written afterwards.
    let env = Env::new().await;
    let old = save(&env.db, "proj_a", "active", "Old limit", OLD);
    env.settle().await;
    save(&env.db, "proj_a", "active", "Limit removed", NEW);
    env.verdicts(vec![verdict("Old limit", "all", "project")]);
    let before = env.provider.lock().unwrap().prompts.len();
    let db = env.db.clone();
    env.provider.lock().unwrap().meanwhile = Some(Box::new(move || {
        db.set_project_privacy("proj_a", "paused").unwrap();
    }));
    env.settle().await;
    assert_eq!(env.provider.lock().unwrap().prompts.len(), before + 1);
    assert_eq!(env.get(&old).status, "active");

    // The check was only postponed.
    env.db.set_project_privacy("proj_a", "full").unwrap();
    env.settle().await;
    assert_eq!(env.get(&old).status, "superseded");
}

#[tokio::test]
async fn a_changed_provider_stops_the_check() {
    let env = Env::new().await;
    save(&env.db, "proj_a", "active", "Old limit", OLD);
    save(&env.db, "proj_a", "active", "Limit removed", NEW);
    let mut other = env.settings.clone();
    other.base_url = "http://127.0.0.1:9/v1".into();
    env.db.save_settings(&other).unwrap();
    env.settle().await;
    assert!(env.provider.lock().unwrap().prompts.is_empty());
}

#[tokio::test]
async fn a_private_source_is_not_quoted_elsewhere_when_applied() {
    let env = Env::new().await;
    let old = save(&env.db, "proj_a", "active", "Old limit", OLD);
    let new = save(&env.db, "proj_b", "active", "Limit removed", NEW);
    env.db.set_project_privacy("proj_b", "local_only").unwrap();
    assert!(correct(&env.db, &new, &old).is_empty());
}

#[tokio::test]
async fn a_repo_decision_leaves_global_memories_alone() {
    for (about, status) in [("project", "active"), ("computer", "superseded")] {
        let env = Env::new().await;
        let global = env
            .db
            .create_memory(
                NewMemoryInput {
                    scope: Some("global".into()),
                    project_id: None,
                    session_id: None,
                    source_client: Some("codex".into()),
                    memory_type: "preference".into(),
                    title: "Global limit".into(),
                    summary: "Compact limit setting".into(),
                    content: OLD.into(),
                    files: None,
                    tags: None,
                    status: None,
                    supersedes_id: None,
                },
                None,
            )
            .unwrap()
            .id;
        save(&env.db, "proj_a", "active", "Limit removed", NEW);
        env.verdicts(vec![verdict("Global limit", "all", about)]);
        env.settle().await;
        assert_eq!(env.get(&global).status, status, "{about}");
    }
}

#[tokio::test]
async fn the_newest_fact_wins_whatever_order_checks_finish_in() {
    let env = Env::new().await;
    let old = save(&env.db, "proj_a", "active", "Old limit", OLD);
    let first = save(&env.db, "proj_a", "active", "First", NEW);
    let second = save(&env.db, "proj_a", "active", "Second", NEW);
    correct(&env.db, &second, &old);
    assert!(correct(&env.db, &first, &old).is_empty());
    let other_phrase = Replacement {
        old_id: old.clone(),
        full: false,
        quote: "Restart after editing".into(),
        now: "No restart.".into(),
        pinned: false,
    };
    env.db
        .apply_replacements(&env.get(&first), &[other_phrase], Utc::now())
        .unwrap();
    let sources: Vec<String> = env
        .get(&old)
        .corrections
        .into_iter()
        .map(|c| c.by_memory_id)
        .collect();
    assert_eq!(sources, [first, second], "Recall shows the last one");

    // An edit made after the new memory was saved is the newer fact, even with the phrase kept.
    let edited = save(&env.db, "proj_a", "active", "Edited", OLD);
    let late = save(&env.db, "proj_a", "active", "Late", NEW);
    edit(&env.db, &edited, "Since today the limit is 90k again.");
    assert!(correct(&env.db, &late, &edited).is_empty());
    let candidates = env.db.replacement_candidates(&env.get(&late)).unwrap();
    assert!(candidates.iter().all(|m| m.id != edited));

    // A new memory edited after it was judged is judged again instead.
    let target = save(&env.db, "proj_a", "active", "Target", OLD);
    let new = save(&env.db, "proj_a", "active", "New", NEW);
    let judged = env.get(&new);
    edit(&env.db, &new, "The limit stays.");
    let full = Replacement {
        old_id: target.clone(),
        full: true,
        quote: "limit is 90k".into(),
        now: "Gone.".into(),
        pinned: false,
    };
    assert!(
        env.db
            .apply_replacements(&judged, &[full], Utc::now())
            .unwrap()
            .is_empty()
    );
    let due = env.db.due_replacement_checks(true, Utc::now(), 50).unwrap();
    assert!(due.iter().any(|c| c.memory.id == new));
}

#[tokio::test]
async fn sync_does_not_bring_back_corrections_that_ended() {
    let env = Env::new().await;
    let other = MemoryDb::open(&env.tmp.path().join("other.db")).unwrap();
    let both_ways = || {
        for _ in 0..2 {
            import(&other, &env.tmp, &export(&env.db));
            import(&env.db, &env.tmp, &export(&other));
        }
    };
    let assert_clear = |id: &str, why: &str| {
        for db in [&env.db, &other] {
            assert!(load(db, id).corrections.is_empty(), "{why}");
        }
    };

    // One machine archives the source while the other one corrects.
    let old = save(&env.db, "proj_a", "active", "Old limit", OLD);
    let new = save(&env.db, "proj_a", "active", "Limit removed", NEW);
    both_ways();
    assert_eq!(correct(&other, &new, &old).len(), 1);
    let archive = UpdateMemoryInput {
        status: Some("archived".into()),
        ..Default::default()
    };
    env.db.update_memory(&new, archive).unwrap();
    both_ways();
    assert_clear(&old, "archived source");

    // One machine edits the phrase away while the other one corrects it.
    let new = save(&env.db, "proj_a", "active", "Limit removed again", NEW);
    both_ways();
    assert_eq!(correct(&env.db, &new, &old).len(), 1);
    edit(&other, &old, "No limit. Restart after editing.");
    both_ways();
    assert_clear(&old, "resolved by an edit");

    // An older bundle still carries the correction of a memory deleted since.
    let old = save(&env.db, "proj_a", "active", "Another limit", OLD);
    correct(
        &env.db,
        &save(&env.db, "proj_a", "active", "Gone", NEW),
        &old,
    );
    let bundle = export(&env.db);
    let source = env.get(&old).corrections[0].by_memory_id.clone();
    import(&other, &env.tmp, &bundle);
    assert_eq!(load(&other, &old).corrections.len(), 1);
    let fresh = MemoryDb::open(&env.tmp.path().join("fresh.db")).unwrap();
    env.db.delete_memory(&source).unwrap();
    let mut tombstone = export(&env.db);
    tombstone
        .memories
        .iter_mut()
        .for_each(|m| m.corrected_at = None);
    import(&fresh, &env.tmp, &tombstone);
    import(&fresh, &env.tmp, &bundle);
    assert!(load(&fresh, &old).corrections.is_empty(), "deleted source");
}

#[tokio::test]
async fn a_long_corrected_phrase_survives_an_import() {
    let env = Env::new().await;
    let phrase = format!("limit is 90k {}", "because of the quota ".repeat(30));
    let old = save(&env.db, "proj_a", "active", "Old limit", &phrase);
    let new = save(&env.db, "proj_a", "active", "Limit removed", NEW);
    let part = Replacement {
        old_id: old.clone(),
        full: false,
        quote: phrase.trim().into(),
        now: "Gone.".into(),
        pinned: false,
    };
    env.db
        .apply_replacements(&env.get(&new), &[part], Utc::now())
        .unwrap();
    let other = MemoryDb::open(&env.tmp.path().join("other.db")).unwrap();
    import(&other, &env.tmp, &export(&env.db));
    assert_eq!(load(&other, &old).corrections.len(), 1);
}
