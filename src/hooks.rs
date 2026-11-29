use crate::clock::{generated_at_line, memory_when};
use crate::db::MemoryDb;
use crate::distill::DistillHandle;
use crate::embed::Embedder;
use crate::models::{SearchFilter, StreamEvent, normalize_client};
use crate::project::resolve_project;
use crate::scrub::scrub_json_value;
use chrono::Local;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use tokio::sync::broadcast;

/// Deduplicates Antigravity `PreInvocation` (which fires on every model step inside a turn).
#[derive(Clone, Default)]
pub struct HookState {
    agy_last_prompt: Arc<Mutex<HashMap<String, String>>>,
}

impl HookState {
    pub fn should_inject_agy_prompt(&self, conv_id: &str, prompt: &str) -> bool {
        let trimmed = prompt.trim();
        if trimmed.is_empty() {
            return false;
        }
        let mut map = self.agy_last_prompt.lock().unwrap();
        if map.len() > 256 {
            map.clear();
        }
        if map.get(conv_id).map(|s| s.as_str()) == Some(trimmed) {
            return false;
        }
        map.insert(conv_id.to_string(), trimmed.to_string());
        true
    }
}

/// Fast (<50ms) hook handler for Claude Code, Codex CLI/App, Antigravity, and OpenCode.
/// Captures raw events at 0 LLM tokens and triggers async per-turn distillation on Stop/PreCompact.
#[allow(clippy::too_many_arguments)]
pub async fn handle_hook(
    client_param: &str,
    event_override: Option<&str>,
    payload: Value,
    db: &MemoryDb,
    embedder: &Embedder,
    distill: &DistillHandle,
    events_tx: &broadcast::Sender<StreamEvent>,
    hook_state: &HookState,
) -> Value {
    let client = normalize_client(Some(client_param));
    let _ = db.touch_client_activity(&client, true);

    let event_name = event_override
        .filter(|s| !s.trim().is_empty())
        .or_else(|| payload.get("hook_event_name").and_then(|v| v.as_str()))
        .or_else(|| payload.get("hookEventName").and_then(|v| v.as_str()))
        .unwrap_or("Unknown")
        .to_string();

    let cwd = extract_cwd(&payload);
    let project_ident = resolve_project(Path::new(&cwd));
    let project = match db.upsert_project(&project_ident) {
        Ok(p) => p,
        Err(_) => return json!({}),
    };

    let ext_session_id = extract_session_id(&payload, &project.id);
    let session = match db.upsert_session(
        &project.id,
        &client,
        &ext_session_id,
        project_ident.branch.as_deref(),
    ) {
        Ok(s) => s,
        Err(_) => return json!({}),
    };

    if let Some(host) = payload
        .get("ox1_host")
        .and_then(|v| v.as_str())
        .and_then(normalize_host)
    {
        let _ = db.set_session_host(&session.id, host);
    }

    let settings = db.get_settings().unwrap_or_default();
    let is_paused = project.privacy_mode == "paused";

    match event_name.as_str() {
        "SessionStart" => {
            let source = payload
                .get("source")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_ascii_lowercase());
            let allow_handoff = matches!(source.as_deref(), None | Some("") | Some("startup"))
                && !matches!(project.privacy_mode.as_str(), "paused" | "private");
            let (detail, included_ids, included_handoffs) = db
                .build_session_briefing_for_start(
                    &project.id,
                    &session.id,
                    settings.session_start_token_budget,
                    allow_handoff,
                )
                .unwrap_or_default();
            for h in &included_handoffs {
                if h.undistilled_count > 0 {
                    distill.queue_session(h.session_id.clone());
                }
            }
            if detail.briefing.is_empty() {
                return json!({});
            }
            if !included_ids.is_empty() {
                let _ = db.record_memory_recalls(&included_ids, &client);
            }
            let handoff_session_ids: Vec<&str> = included_handoffs
                .iter()
                .map(|h| h.session_id.as_str())
                .collect();
            let handoff_sources: Vec<Value> = included_handoffs
                .iter()
                .map(|h| {
                    json!({
                        "session_id": h.session_id,
                        "client": h.source_client,
                        "host": h.host,
                    })
                })
                .collect();
            let mut recall_payload = json!({
                "trigger": "session_start",
                "memory_ids": included_ids,
            });
            if !handoff_session_ids.is_empty() {
                recall_payload["handoff_session_ids"] = json!(handoff_session_ids);
                recall_payload["handoff_sources"] = json!(handoff_sources);
            }
            if let Ok(ev) = db.insert_daemon_event(
                &session.id,
                &project.id,
                &client,
                "recall",
                &recall_payload.to_string(),
            ) {
                let _ = events_tx.send(crate::db::raw_event_stream_event(&ev));
            }
            format_context_injection(
                &client,
                "SessionStart",
                &detail.briefing,
                detail.memory_count,
            )
        }
        "UserPromptSubmit" | "PreInvocation" => {
            let prompt = payload
                .get("prompt")
                .or_else(|| payload.get("lastUserInput"))
                .and_then(|v| v.as_str())
                .unwrap_or("");

            // Antigravity PreInvocation fires before every tool-loop model call — deduplicate per turn!
            if client == "antigravity"
                && event_name == "PreInvocation"
                && !hook_state.should_inject_agy_prompt(&ext_session_id, prompt)
            {
                return json!({});
            }

            if !is_paused && !prompt.trim().is_empty() {
                let clean = scrub_json_value(&json!({ "prompt": prompt }), 2_000);
                if let Ok(ev) = db.insert_raw_event(
                    &session.id,
                    &project.id,
                    &client,
                    "prompt",
                    None,
                    &clean.to_string(),
                ) {
                    let _ = events_tx.send(crate::db::raw_event_stream_event(&ev));
                }
            }

            // Ultra-fast targeted recall (FTS5 + local ONNX if already loaded; never blocks)
            if prompt.trim().len() >= 12 {
                let q_vec = if settings.embedding_mode == "local_onnx" {
                    embedder.embed_text(prompt, &settings, None, false).await
                } else {
                    None
                };
                if let Ok(hits) = db.search_memories(
                    &SearchFilter {
                        query: Some(prompt.chars().take(300).collect()),
                        project_id: Some(project.id.clone()),
                        limit: Some(3),
                        ..Default::default()
                    },
                    q_vec.as_deref(),
                ) && !hits.is_empty()
                {
                    let ids: Vec<String> = hits.iter().map(|h| h.id.clone()).collect();
                    let _ = db.record_memory_recalls(&ids, &client);
                    if let Ok(ev) = db.insert_daemon_event(
                        &session.id,
                        &project.id,
                        &client,
                        "recall",
                        &json!({ "trigger": "prompt", "memory_ids": ids }).to_string(),
                    ) {
                        let _ = events_tx.send(crate::db::raw_event_stream_event(&ev));
                    }
                    let now = Local::now();
                    let mut lines = format!(
                        "Relevant cross-agent memories (call `memory_get([id])` if needed):\n{}\n",
                        generated_at_line(&now)
                    );
                    for h in &hits {
                        lines.push_str(&format!(
                            "- [{}|{}] {}: {} ({}; id:{})\n",
                            h.source_client,
                            h.memory_type,
                            h.title,
                            h.summary,
                            memory_when(&h.updated_at, &now, "this recall"),
                            h.id
                        ));
                    }
                    return format_context_injection(
                        &client,
                        &event_name,
                        lines.trim(),
                        hits.len(),
                    );
                }
            }
            json!({})
        }
        "PostToolUse" | "PostToolUseFailure" => {
            if is_paused {
                return json!({});
            }
            let tool_name = payload
                .get("tool_name")
                .and_then(|v| v.as_str())
                .or_else(|| {
                    payload
                        .get("toolCall")
                        .and_then(|tc| tc.get("name"))
                        .and_then(|v| v.as_str())
                })
                .unwrap_or("unknown");

            // Skip our own MCP memory tools and trivial read-only noise to keep signal pure
            if tool_name.starts_with("mcp__0x1")
                || tool_name.contains("0x1-memory")
                || tool_name.contains("0x1_memory")
                || tool_name.contains("memory_search")
                || tool_name.contains("memory_get")
                || tool_name.contains("memory_save")
                || tool_name.contains("memory_update")
                || tool_name.contains("memory_timeline")
                || matches!(
                    tool_name,
                    "Read"
                        | "Glob"
                        | "Grep"
                        | "LS"
                        | "read_file"
                        | "list_dir"
                        | "read"
                        | "glob"
                        | "grep"
                        | "list"
                        | "todoread"
                        | "question"
                )
            {
                return json!({});
            }

            let ev_type = if event_name == "PostToolUseFailure"
                || json_error_is_present(payload.get("error"))
            {
                "tool_error"
            } else {
                "tool_use"
            };
            let compact_payload = scrub_json_value(
                &json!({
                    "tool": tool_name,
                    "input": payload.get("tool_input").or_else(|| payload.get("toolCall").and_then(|c| c.get("args"))),
                    "output": payload.get("tool_response").or_else(|| payload.get("tool_output")).or_else(|| payload.get("error")),
                }),
                1_200,
            );
            if let Ok(ev) = db.insert_raw_event(
                &session.id,
                &project.id,
                &client,
                ev_type,
                Some(tool_name),
                &compact_payload.to_string(),
            ) {
                let _ = events_tx.send(crate::db::raw_event_stream_event(&ev));
            }
            json!({})
        }
        "Stop" | "PreCompact" | "SessionEnd" => {
            if !is_paused {
                if let Some(last_msg) = payload
                    .get("last_assistant_message")
                    .or_else(|| payload.get("lastAssistantMessage"))
                    .and_then(|v| v.as_str())
                    && let Ok(ev) = db.insert_raw_event(
                        &session.id,
                        &project.id,
                        &client,
                        "turn_stop",
                        None,
                        &scrub_json_value(&json!({ "assistant": last_msg }), 2_000).to_string(),
                    )
                {
                    let _ = events_tx.send(crate::db::raw_event_stream_event(&ev));
                }
                // Trigger async 1x per-turn distillation off the hot path (<5ms hook return!)
                distill.queue_session(session.id.clone());
            }
            if event_name == "SessionEnd" {
                let _ = db.end_session(&session.id);
            }
            if client == "opencode" && event_name == "PreCompact" {
                let (detail, _, _) = db
                    .build_session_briefing_for_start(
                        &project.id,
                        &session.id,
                        settings.session_start_token_budget,
                        false,
                    )
                    .unwrap_or_default();
                if !detail.briefing.is_empty() {
                    return format_context_injection(
                        &client,
                        "PreCompact",
                        &detail.briefing,
                        detail.memory_count,
                    );
                }
            }
            json!({})
        }
        _ => json!({}),
    }
}

fn json_error_is_present(val: Option<&Value>) -> bool {
    match val {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => !s.trim().is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
        Some(Value::Number(_)) => true,
    }
}

fn extract_cwd(payload: &Value) -> String {
    payload
        .get("cwd")
        .and_then(|v| v.as_str())
        .or_else(|| payload.get("directory").and_then(|v| v.as_str()))
        .or_else(|| payload.get("worktree").and_then(|v| v.as_str()))
        .or_else(|| {
            payload
                .get("workspacePaths")
                .and_then(|v| v.as_array())
                .and_then(|arr| arr.first())
                .and_then(|v| v.as_str())
        })
        .filter(|s| !s.trim().is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| {
            std::env::current_dir()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|_| ".".into())
        })
}

/// The Host that launched the hook's Client, read from the environment the Client passes to its
/// hook commands. Sent by the hook forwarder as `ox1_host`.
pub fn detect_host(env: impl Fn(&str) -> Option<String>) -> Option<&'static str> {
    let entrypoint = env("CLAUDE_CODE_ENTRYPOINT").unwrap_or_default();
    if entrypoint == "t3-code" || env("T3CODE_THREAD_ID").is_some() {
        Some("t3-code")
    } else if entrypoint == "orca"
        || env("ORCA_PANE_KEY").is_some()
        || env("ORCA_AGENT_HOOK_ENDPOINT").is_some()
    {
        Some("orca")
    } else if entrypoint == "cli" {
        Some("terminal")
    } else {
        None
    }
}

/// Only known Hosts are stored; anything else from the hook payload is dropped.
fn normalize_host(raw: &str) -> Option<&'static str> {
    ["t3-code", "orca", "terminal"]
        .into_iter()
        .find(|h| *h == raw)
}

fn extract_session_id(payload: &Value, project_id: &str) -> String {
    payload
        .get("session_id")
        .or_else(|| payload.get("sessionID"))
        .or_else(|| payload.get("conversationId"))
        .or_else(|| payload.get("thread_id"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| format!("ephemeral_{project_id}"))
}

fn format_context_injection(client: &str, event_name: &str, context: &str, count: usize) -> Value {
    match client {
        "antigravity" => json!({
            "injectSteps": [{
                "systemMessage": {
                    "systemMessage": context,
                    "metadata": {
                        "user_markdown": if count == 0 {
                            "*0x1-memory: loaded cross-agent handoff*".to_string()
                        } else {
                            format!("*0x1-memory: loaded {count} cross-agent memories*")
                        }
                    }
                }
            }]
        }),
        "opencode" => json!({
            "additionalContext": context,
            "count": count
        }),
        // Codex (NEVER emit top-level `systemMessage` — renders as yellow warning badge in TUI) & Claude Code
        _ => json!({
            "hookSpecificOutput": {
                "hookEventName": event_name,
                "additionalContext": context
            }
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_host_from_inherited_environment() {
        let host = |vars: &[(&str, &str)]| {
            let vars: Vec<(String, String)> = vars
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect();
            detect_host(|key| vars.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone()))
        };
        assert_eq!(
            host(&[("CLAUDE_CODE_ENTRYPOINT", "t3-code")]),
            Some("t3-code")
        );
        // Codex launched by T3 Code has no Claude entrypoint, only the thread id.
        assert_eq!(host(&[("T3CODE_THREAD_ID", "thr_1")]), Some("t3-code"));
        assert_eq!(host(&[("CLAUDE_CODE_ENTRYPOINT", "orca")]), Some("orca"));
        assert_eq!(host(&[("ORCA_PANE_KEY", "pane-3")]), Some("orca"));
        assert_eq!(host(&[("CLAUDE_CODE_ENTRYPOINT", "cli")]), Some("terminal"));
        assert_eq!(host(&[("CLAUDE_CODE_ENTRYPOINT", "sdk-ts")]), None);
        assert_eq!(host(&[]), None);
    }
    use crate::distill::spawn_distill_worker;
    use crate::llm::MemoryLlmClient;
    use crate::models::NewMemoryInput;
    use tempfile::tempdir;

    #[tokio::test]
    async fn codex_never_emits_system_message_and_agy_uses_inject_steps() {
        let db = MemoryDb::open_in_memory().unwrap();
        let mut s = db.get_settings().unwrap();
        s.embedding_mode = "fts_only".into();
        db.save_settings(&s).unwrap();
        let tmp = tempdir().unwrap();
        let embedder = Embedder::new(tmp.path().to_path_buf());
        let (tx, _rx) = broadcast::channel(16);
        let distill = spawn_distill_worker(
            db.clone(),
            embedder.clone(),
            MemoryLlmClient::new(),
            tx.clone(),
        );
        let state = HookState::default();

        db.create_memory(
            NewMemoryInput {
                scope: Some("global".into()),
                project_id: None,
                session_id: None,
                source_client: Some("claude-code".into()),
                memory_type: "preference".into(),
                title: "Use concise Indonesian replies".into(),
                summary: "Prefer Bahasa Indonesia in explanations".into(),
                content: "User prefers casual Indonesian".into(),
                files: None,
                tags: None,
                status: Some("pinned".into()),
                supersedes_id: None,
            },
            None,
        )
        .unwrap();

        let codex_out = handle_hook(
            "codex",
            Some("SessionStart"),
            json!({"cwd": tmp.path(), "session_id": "codex-1"}),
            &db,
            &embedder,
            &distill,
            &tx,
            &state,
        )
        .await;
        assert!(codex_out.get("systemMessage").is_none());
        assert!(
            codex_out["hookSpecificOutput"]["additionalContext"]
                .as_str()
                .unwrap()
                .contains("Indonesian")
        );

        let agy_out = handle_hook(
            "antigravity",
            Some("SessionStart"),
            json!({"cwd": tmp.path(), "conversationId": "agy-1"}),
            &db,
            &embedder,
            &distill,
            &tx,
            &state,
        )
        .await;
        assert!(
            agy_out["injectSteps"][0]["systemMessage"]["systemMessage"]
                .as_str()
                .unwrap()
                .contains("Indonesian")
        );

        // PreInvocation deduplication inside same turn
        let p1 = handle_hook(
            "antigravity",
            Some("PreInvocation"),
            json!({"cwd": tmp.path(), "conversationId": "agy-1", "lastUserInput": "Explain Indonesian preference"}),
            &db,
            &embedder,
            &distill,
            &tx,
            &state,
        )
        .await;
        let p2 = handle_hook(
            "antigravity",
            Some("PreInvocation"),
            json!({"cwd": tmp.path(), "conversationId": "agy-1", "lastUserInput": "Explain Indonesian preference"}),
            &db,
            &embedder,
            &distill,
            &tx,
            &state,
        )
        .await;
        assert!(p1.get("injectSteps").is_some());
        assert!(p2.get("injectSteps").is_none());

        // PostToolUse with null or empty error records tool_use (never tool_error)
        let proj = crate::project::resolve_project(tmp.path());
        handle_hook(
            "antigravity",
            Some("PostToolUse"),
            json!({"cwd": tmp.path(), "conversationId": "agy-1", "tool_name": "run_command", "error": null}),
            &db,
            &embedder,
            &distill,
            &tx,
            &state,
        )
        .await;
        handle_hook(
            "antigravity",
            Some("PostToolUse"),
            json!({"cwd": tmp.path(), "conversationId": "agy-1", "tool_name": "run_command", "error": ""}),
            &db,
            &embedder,
            &distill,
            &tx,
            &state,
        )
        .await;
        handle_hook(
            "antigravity",
            Some("PostToolUse"),
            json!({"cwd": tmp.path(), "conversationId": "agy-1", "tool_name": "run_command", "error": "exit code 1"}),
            &db,
            &embedder,
            &distill,
            &tx,
            &state,
        )
        .await;
        let recent = db.recent_raw_events(Some(&proj.id), None, 10).unwrap();
        let err_count = recent
            .iter()
            .filter(|e| e.event_type == "tool_error")
            .count();
        let ok_count = recent.iter().filter(|e| e.event_type == "tool_use").count();
        assert_eq!(err_count, 1);
        assert_eq!(ok_count, 2);

        // OpenCode host detection + SessionStart/UserPromptSubmit/PostToolUse/PreCompact/Stop/SessionEnd
        assert_eq!(
            detect_host(
                |k| (k == "ORCA_AGENT_HOOK_ENDPOINT").then(|| "http://127.0.0.1:9999".into())
            ),
            Some("orca")
        );
        let oc_start = handle_hook(
            "opencode",
            None,
            json!({
                "hook_event_name": "SessionStart",
                "directory": tmp.path(),
                "sessionID": "oc-1",
                "ox1_host": "orca"
            }),
            &db,
            &embedder,
            &distill,
            &tx,
            &state,
        )
        .await;
        assert!(oc_start.get("hookSpecificOutput").is_none());
        assert!(oc_start.get("systemMessage").is_none());
        assert!(
            oc_start["additionalContext"]
                .as_str()
                .unwrap()
                .contains("Indonesian")
        );

        let oc_prompt = handle_hook(
            "opencode",
            None,
            json!({
                "hook_event_name": "UserPromptSubmit",
                "directory": tmp.path(),
                "sessionID": "oc-1",
                "prompt": "Why does Indonesian style matter?"
            }),
            &db,
            &embedder,
            &distill,
            &tx,
            &state,
        )
        .await;
        assert!(
            oc_prompt["additionalContext"]
                .as_str()
                .unwrap()
                .contains("Indonesian")
        );

        // Read-only / own MCP tools skipped; mutating tools recorded
        handle_hook(
            "opencode",
            None,
            json!({
                "hook_event_name": "PostToolUse",
                "directory": tmp.path(),
                "sessionID": "oc-1",
                "tool_name": "read",
                "tool_input": { "filePath": "src/main.rs" }
            }),
            &db,
            &embedder,
            &distill,
            &tx,
            &state,
        )
        .await;
        handle_hook(
            "opencode",
            None,
            json!({
                "hook_event_name": "PostToolUse",
                "directory": tmp.path(),
                "sessionID": "oc-1",
                "tool_name": "0x1-memory_memory_save",
                "tool_input": {}
            }),
            &db,
            &embedder,
            &distill,
            &tx,
            &state,
        )
        .await;
        handle_hook(
            "opencode",
            None,
            json!({
                "hook_event_name": "PostToolUse",
                "directory": tmp.path(),
                "sessionID": "oc-1",
                "tool_name": "bash",
                "tool_input": { "command": "cargo test" },
                "error": null
            }),
            &db,
            &embedder,
            &distill,
            &tx,
            &state,
        )
        .await;

        let oc_compact = handle_hook(
            "opencode",
            None,
            json!({
                "hook_event_name": "PreCompact",
                "directory": tmp.path(),
                "sessionID": "oc-1"
            }),
            &db,
            &embedder,
            &distill,
            &tx,
            &state,
        )
        .await;
        assert!(
            oc_compact["additionalContext"]
                .as_str()
                .unwrap()
                .contains("Indonesian")
        );

        handle_hook(
            "opencode",
            None,
            json!({
                "hook_event_name": "SessionEnd",
                "directory": tmp.path(),
                "sessionID": "oc-1"
            }),
            &db,
            &embedder,
            &distill,
            &tx,
            &state,
        )
        .await;
        let oc_events = db
            .recent_raw_events(Some(&proj.id), Some("opencode"), 10)
            .unwrap();
        assert_eq!(
            oc_events
                .iter()
                .filter(|e| e.event_type == "tool_use")
                .count(),
            1
        );
        assert_eq!(
            oc_events
                .iter()
                .find(|e| e.event_type == "tool_use")
                .unwrap()
                .tool_name
                .as_deref(),
            Some("bash")
        );
    }
}
