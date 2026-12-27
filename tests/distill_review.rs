//! Which distilled memories are stored, and what the user is told about the rest.
//! The provider is a fake, so these tests cover the rules and not the model's judgment.

use axum::{Json, Router, routing::post};
use ox1_memory::config::Settings;
use ox1_memory::db::MemoryDb;
use ox1_memory::distill::distill_session_once;
use ox1_memory::embed::Embedder;
use ox1_memory::llm::MemoryLlmClient;
use ox1_memory::models::{Memory, SearchFilter};
use ox1_memory::project::ProjectIdentity;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tempfile::{TempDir, tempdir};
use tokio::sync::broadcast;

#[derive(Default)]
struct Provider {
    memories: Value,
    review: Value,
    repeat: Value,
    review_prompts: Vec<String>,
    /// Pauses the project while Distillation is being answered.
    pause: Option<MemoryDb>,
}

struct Env {
    db: MemoryDb,
    provider: Arc<Mutex<Provider>>,
    tmp: TempDir,
}

/// What one Distillation did: the stored titles and the Stream tail line.
struct Outcome {
    stored: Vec<String>,
    line: String,
}

impl Env {
    async fn new() -> Self {
        let provider = Arc::new(Mutex::new(Provider::default()));
        let shared = provider.clone();
        let router = Router::new().route(
            "/v1/chat/completions",
            post(move |Json(body): Json<Value>| {
                let text = |i: usize| body["messages"][i]["content"].as_str().unwrap().to_string();
                let (system, user) = (text(0), text(1));
                let mut provider = shared.lock().unwrap();
                let content = if system.starts_with("A coding agent wants to save a NOTE") {
                    provider.review_prompts.push(user);
                    provider.review.clone()
                } else if system.starts_with("Two notes") {
                    provider.repeat.clone()
                } else {
                    if let Some(db) = provider.pause.take() {
                        db.set_project_privacy("proj_a", "paused").unwrap();
                    }
                    json!({ "memories": provider.memories })
                };
                async move {
                    Json(json!({
                        "choices": [{ "message": { "content": content.to_string() } }],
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
        db.upsert_project(&ProjectIdentity {
            id: "proj_a".into(),
            name: "proj_a".into(),
            remote_url: None,
            root_path: "/tmp/proj_a".into(),
            branch: None,
        })
        .unwrap();
        Self { db, provider, tmp }
    }

    /// Distills one prompt event while the model proposes `memory` and reviews it as `review`.
    async fn distill(&self, event: &str, memory: Value, review: Value) -> Outcome {
        {
            let mut provider = self.provider.lock().unwrap();
            provider.memories = json!([memory]);
            provider.review = review;
        }
        let session = self
            .db
            .upsert_session("proj_a", "codex", "session", None)
            .unwrap();
        let payload = json!({ "prompt": event }).to_string();
        self.db
            .insert_raw_event(&session.id, "proj_a", "codex", "prompt", None, &payload)
            .unwrap();
        distill_session_once(
            &self.db,
            &Embedder::new(self.tmp.path().join("models")),
            &MemoryLlmClient::new(),
            &broadcast::channel(16).0,
            &session.id,
        )
        .await;
        let (rows, _, _) = self
            .db
            .recent_raw_events_paged(None, None, Some("distill"), 1, None)
            .unwrap();
        Outcome {
            stored: self.active().into_iter().map(|m| m.title).collect(),
            line: rows[0].preview.clone(),
        }
    }

    fn active(&self) -> Vec<Memory> {
        let hits = self
            .db
            .search_memories(&SearchFilter::default(), None)
            .unwrap();
        let ids: Vec<String> = hits.into_iter().map(|hit| hit.id).collect();
        self.db.get_memories_by_ids(&ids).unwrap()
    }
}

fn memory(kind: &str, title: &str, summary: &str) -> Value {
    json!({
        "scope": "project", "type": kind, "title": title,
        "summary": summary, "content": summary
    })
}

fn review(unsure: &str, events: &str, quote: &str, lasts: &str) -> Value {
    json!({
        "unsure": unsure, "events": events, "quote": quote,
        "lasts": lasts, "why": "because of the test"
    })
}

fn fine() -> Value {
    review("no", "fine", "", "yes")
}

#[tokio::test]
async fn guesses_and_momentary_notes_are_skipped_with_a_reason() {
    let env = Env::new().await;
    let bug = memory(
        "bugfix",
        "Crash cause",
        "The overlay tool likely crashes the PC",
    );

    let guess = env
        .distill("it crashed", bug.clone(), review("yes", "fine", "", "yes"))
        .await;
    assert!(guess.stored.is_empty());
    assert!(
        guess.line.contains("unproven guess: because of the test"),
        "{}",
        guess.line
    );

    let momentary = env
        .distill(
            "the PC is free",
            memory("pattern", "PC is free", "Nothing runs on it now"),
            review("no", "fine", "", "no"),
        )
        .await;
    assert!(momentary.stored.is_empty());
    assert!(
        momentary.line.contains("only useful right now"),
        "{}",
        momentary.line
    );

    let kept = env.distill("it was the cable", bug, fine()).await;
    assert_eq!(kept.stored, ["Crash cause"]);
    assert_eq!(kept.line, "1 memory from 1 event");
}

#[tokio::test]
async fn careful_wording_does_not_turn_a_decision_into_a_guess() {
    let env = Env::new().await;
    for (kind, title) in [
        ("decision", "Keep staging"),
        ("Preference", "Short answers"),
    ] {
        env.distill(
            title,
            memory(kind, title, &format!("{title}, probably for good")),
            review("yes", "fine", "", "yes"),
        )
        .await;
    }
    assert_eq!(env.active().len(), 2);
}

#[tokio::test]
async fn a_contradiction_counts_only_with_words_from_the_session() {
    let env = Env::new().await;
    let claim = memory(
        "bugfix",
        "Rows are never linked",
        "The link column stays empty",
    );
    let event = "count of linked rows:\n\"superseded\" 256";

    let invented = review("no", "contradict", "all 900 rows are linked", "yes");
    let stored = env.distill(event, claim, invented).await.stored;
    assert_eq!(stored, ["Rows are never linked"]);

    // The model quotes the readable text, while the event is stored as escaped JSON.
    let quoted = review(
        "no",
        "contradict",
        "linked rows:\n\"superseded\" 256",
        "yes",
    );
    let other = memory(
        "bugfix",
        "Links are missing",
        "No row has a link after saving",
    );
    let outcome = env.distill(event, other, quoted).await;
    assert_eq!(outcome.stored, ["Rows are never linked"]);
    assert!(
        outcome.line.contains("contradicted by the session"),
        "{}",
        outcome.line
    );
}

#[tokio::test]
async fn a_changed_value_is_stored_and_a_repeat_is_not() {
    let env = Env::new().await;
    env.distill(
        "timeout is 28",
        memory("decision", "API timeout", "The timeout is 28 seconds"),
        fine(),
    )
    .await;
    let changed = memory("decision", "API timeout", "The timeout is 30 seconds");

    env.provider.lock().unwrap().repeat = json!({"answer": "repeat"});
    let repeat = env.distill("timeout", changed.clone(), fine()).await;
    assert_eq!(repeat.stored.len(), 1);
    assert_eq!(repeat.line, "0 memories from 1 event");

    env.provider.lock().unwrap().repeat = json!({"answer": "changed"});
    env.distill("timeout is 30", changed, fine()).await;
    let mut summaries: Vec<String> = env.active().into_iter().map(|m| m.summary).collect();
    summaries.sort();
    assert_eq!(
        summaries,
        ["The timeout is 28 seconds", "The timeout is 30 seconds"]
    );
}

#[tokio::test]
async fn a_failed_check_never_loses_a_new_memory_and_says_so() {
    let env = Env::new().await;
    let rule = memory("decision", "Use pnpm", "This repo uses pnpm");

    let outcome = env.distill("use pnpm", rule, json!("broken")).await;
    assert_eq!(outcome.stored, ["Use pnpm"]);
    assert!(
        outcome.line.contains("1 saved without review"),
        "{}",
        outcome.line
    );

    env.provider.lock().unwrap().repeat = json!("broken");
    let other = memory("decision", "Use pnpm", "This repo uses pnpm 11");
    let again = env.distill("use pnpm", other, fine()).await;
    assert_eq!(again.stored.len(), 2);
    assert!(
        again.line.contains("1 saved without review"),
        "{}",
        again.line
    );
}

#[tokio::test]
async fn privacy_changed_during_distillation_stops_the_remaining_calls() {
    let env = Env::new().await;
    env.provider.lock().unwrap().pause = Some(env.db.clone());
    let rule = memory("decision", "Use pnpm", "This repo uses pnpm");
    env.distill("use pnpm", rule, fine()).await;
    assert!(env.provider.lock().unwrap().review_prompts.is_empty());
    let project = env.db.get_project("proj_a").unwrap().unwrap();
    assert_eq!(project.privacy_mode, "paused");
    assert_eq!(env.active().len(), 1, "the memory itself is kept locally");
}

#[tokio::test]
async fn the_review_sees_long_events_without_secrets_and_is_billed() {
    let env = Env::new().await;
    let secret = format!("sk-or-v1-{}", "a1b2c3d4".repeat(8));
    let event = format!("{secret} {} MIDDLE {}", "x".repeat(600), "y".repeat(600));
    env.distill(
        &event,
        memory("decision", "Key location", &format!("The key is {secret}")),
        fine(),
    )
    .await;

    let prompt = env.provider.lock().unwrap().review_prompts[0].clone();
    assert!(prompt.contains("MIDDLE"));
    assert!(!prompt.contains(&secret));

    let settings = env.db.get_settings().unwrap();
    let usage = env.db.usage_summary(&settings, "test".into()).unwrap();
    assert!(
        usage
            .today_usage_by_op
            .iter()
            .any(|op| op.operation == "review" && op.calls == 1)
    );
}
