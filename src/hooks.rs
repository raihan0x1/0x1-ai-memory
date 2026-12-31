use crate::clock::{generated_at_line, memory_when};
use crate::db::MemoryDb;
use crate::distill::DistillHandle;
use crate::embed::Embedder;
use crate::models::{MemoryHit, Project, SearchFilter, StreamEvent, normalize_client};
use crate::project::{is_degenerate_workspace_path, resolve_project};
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

    let (resolved, ext_session_id) = if let Some(cwd) = extract_cwd(&payload) {
        let project_ident = resolve_project(Path::new(&cwd));
        let project = match db.upsert_project(&project_ident) {
            Ok(p) => p,
            Err(_) => return json!({}),
        };
        let ext_id = extract_session_id(&payload, &project.id);
        let session = match db.upsert_session(
            &project.id,
            &client,
            &ext_id,
            project_ident.branch.as_deref(),
        ) {
            Ok(s) => s,
            Err(_) => return json!({}),
        };
        (Some((project, session)), ext_id)
    } else if let Some(ext_id) = extract_raw_session_id(&payload)
        && let Ok(Some(existing_sess)) = db.find_session_by_external_id(&client, &ext_id)
        && let Ok(Some(existing_proj)) = db.get_project(&existing_sess.project_id)
        && !is_legacy_unknown_project_record(&existing_proj)
    {
        let session = match db.upsert_session(
            &existing_proj.id,
            &client,
            &ext_id,
            existing_sess.branch.as_deref(),
        ) {
            Ok(s) => s,
            Err(_) => return json!({}),
        };
        (Some((existing_proj, session)), ext_id)
    } else {
        (
            None,
            extract_raw_session_id(&payload).unwrap_or_else(|| "_global".into()),
        )
    };

    if let Some((_, ref session)) = resolved
        && let Some(host) = payload
            .get("ox1_host")
            .and_then(|v| v.as_str())
            .and_then(normalize_host)
    {
        let _ = db.set_session_host(&session.id, host);
    }

    let settings = db.get_settings().unwrap_or_default();

    if matches!(event_name.as_str(), "UserPromptSubmit" | "PreInvocation") {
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

        if let Some((ref project, ref session)) = resolved
            && project.privacy_mode != "paused"
            && !prompt.trim().is_empty()
        {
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

        // Zero-LLM Recall Precision Gate + bounded targeted recall
        return run_prompt_recall(
            &client,
            &event_name,
            prompt,
            resolved.as_ref(),
            &settings,
            db,
            embedder,
            events_tx,
        )
        .await;
    }

    let Some((project, session)) = resolved else {
        return json!({});
    };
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
            let compaction_snapshot =
                load_compaction_snapshot(db, &session.id, source.as_deref(), is_paused);
            let combined_briefing =
                combine_briefing_and_compaction(&detail.briefing, &compaction_snapshot);
            if combined_briefing.is_empty() {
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
            let trigger = if compaction_snapshot.is_empty() {
                "session_start"
            } else {
                "compact_resume"
            };
            let (bytes, approx_tokens) = recall_footprint(&combined_briefing);
            let _ = db.record_session_recall_footprint(&session.id, bytes, approx_tokens);
            let mut recall_payload = json!({
                "trigger": trigger,
                "memory_ids": included_ids,
                "bytes": bytes,
                "approx_tokens": approx_tokens,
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
                &combined_briefing,
                detail.memory_count,
            )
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

            let input = payload
                .get("tool_input")
                .or_else(|| payload.get("toolCall").and_then(|c| c.get("args")));
            // Report excerpts are already in memory. Feeding them back into Distillation
            // would turn old or disputed evidence into a new observation.
            if input.is_some_and(is_retrospective_command) {
                return json!({});
            }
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
                    "input": input,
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
                if matches!(event_name.as_str(), "Stop" | "SessionEnd") {
                    crate::client_usage::ingest_turn_usage(
                        &client,
                        &session.id,
                        &project.id,
                        &payload,
                        db,
                        events_tx,
                    )
                    .await;
                }
            }
            if event_name == "SessionEnd" {
                let _ = db.end_session(&session.id);
            }
            if client == "opencode" && event_name == "PreCompact" {
                return build_opencode_precompact_response(
                    db,
                    &project.id,
                    &session.id,
                    is_paused,
                    settings.session_start_token_budget,
                    events_tx,
                );
            }
            json!({})
        }
        _ => json!({}),
    }
}

const COMPACTION_SNAPSHOT_MAX_CHARS: usize = 1_200;

fn load_compaction_snapshot(
    db: &MemoryDb,
    session_id: &str,
    source: Option<&str>,
    is_paused: bool,
) -> String {
    if is_paused || source != Some("compact") {
        return String::new();
    }
    db.build_compaction_snapshot(session_id, COMPACTION_SNAPSHOT_MAX_CHARS)
        .unwrap_or_default()
}

fn combine_briefing_and_compaction(briefing: &str, snapshot: &str) -> String {
    match (briefing.trim().is_empty(), snapshot.trim().is_empty()) {
        (true, true) => String::new(),
        (false, true) => briefing.to_string(),
        (true, false) => format!("# 0x1-ai-memory (Compaction Resume)\n{snapshot}"),
        (false, false) => format!("{briefing}\n\n{snapshot}"),
    }
}

fn build_opencode_precompact_response(
    db: &MemoryDb,
    project_id: &str,
    session_id: &str,
    is_paused: bool,
    token_budget: usize,
    events_tx: &broadcast::Sender<StreamEvent>,
) -> Value {
    let (detail, included_ids, _) = db
        .build_session_briefing_for_start(project_id, session_id, token_budget, false)
        .unwrap_or_default();
    let snapshot = if is_paused {
        String::new()
    } else {
        db.build_compaction_snapshot(session_id, COMPACTION_SNAPSHOT_MAX_CHARS)
            .unwrap_or_default()
    };
    let combined = combine_briefing_and_compaction(&detail.briefing, &snapshot);
    if combined.is_empty() {
        return json!({});
    }
    let (bytes, approx_tokens) = recall_footprint(&combined);
    let _ = db.record_session_recall_footprint(session_id, bytes, approx_tokens);
    if let Ok(ev) = db.insert_daemon_event(
        session_id,
        project_id,
        "opencode",
        "recall",
        &json!({
            "trigger": "compact_resume",
            "memory_ids": included_ids,
            "bytes": bytes,
            "approx_tokens": approx_tokens,
        })
        .to_string(),
    ) {
        let _ = events_tx.send(crate::db::raw_event_stream_event(&ev));
    }
    format_context_injection("opencode", "PreCompact", &combined, detail.memory_count)
}

fn recall_footprint(text: &str) -> (i64, i64) {
    let bytes = text.len() as i64;
    let approx_tokens = bytes.saturating_add(3) / 4;
    (bytes, approx_tokens)
}

#[allow(clippy::too_many_arguments)]
async fn run_prompt_recall(
    client: &str,
    event_name: &str,
    prompt: &str,
    resolved: Option<&(Project, crate::models::Session)>,
    settings: &crate::config::Settings,
    db: &MemoryDb,
    embedder: &Embedder,
    events_tx: &broadcast::Sender<StreamEvent>,
) -> Value {
    let stripped_prompt = strip_system_reminders(prompt);
    let recall_query = match crate::recall_gate::evaluate_prompt_query(&stripped_prompt) {
        crate::recall_gate::PromptGateDecision::Empty => return json!({}),
        crate::recall_gate::PromptGateDecision::Skip => {
            if let Some((_, session)) = resolved {
                let _ = db.increment_session_recall_skipped(&session.id);
            }
            return json!({});
        }
        crate::recall_gate::PromptGateDecision::Allow(q) => q,
    };

    let project_id = resolved.map(|(p, _)| p.id.clone());
    let is_paused = resolved.is_some_and(|(p, _)| p.privacy_mode == "paused");
    let allow_ext = !is_paused && !db.is_project_local_only(project_id.as_deref());
    let q_vec = resolve_prompt_query_vector(embedder, db, settings, &recall_query, allow_ext).await;
    let extra_project_ids = project_id
        .as_deref()
        .and_then(|pid| db.recall_project_ids(pid).ok())
        .unwrap_or_default();
    let Ok(raw_hits) = db.search_memories_with_vector(
        &SearchFilter {
            query: Some(recall_query.clone()),
            scope: project_id.is_none().then(|| "global".into()),
            project_id,
            extra_project_ids,
            explain: Some(true),
            limit: Some(8),
            ..Default::default()
        },
        q_vec.as_ref(),
    ) else {
        return json!({});
    };

    let had_candidates = !raw_hits.is_empty();
    let hits =
        crate::recall_gate::filter_prompt_recall_hits(raw_hits, &recall_query, q_vec.is_some());
    if hits.is_empty() {
        if had_candidates && let Some((_, session)) = resolved {
            let _ = db.increment_session_recall_skipped(&session.id);
        }
        return json!({});
    }

    let ids: Vec<String> = hits.iter().map(|h| h.id.clone()).collect();
    let _ = db.record_memory_recalls(&ids, client);
    let lines = format_prompt_recall_lines(&hits, resolved.map(|(p, _)| p.id.as_str()));
    let profile = db.get_profile().ok().flatten();
    let with_profile = prepend_profile_to_recall(profile.as_deref(), &lines);
    let injected = with_profile.trim();
    let (bytes, approx_tokens) = recall_footprint(injected);
    if let Some((project, session)) = resolved {
        let _ = db.record_session_recall_footprint(&session.id, bytes, approx_tokens);
        if let Ok(ev) = db.insert_daemon_event(
            &session.id,
            &project.id,
            client,
            "recall",
            &json!({
                "trigger": "prompt",
                "memory_ids": ids,
                "bytes": bytes,
                "approx_tokens": approx_tokens,
            })
            .to_string(),
        ) {
            let _ = events_tx.send(crate::db::raw_event_stream_event(&ev));
        }
    }
    format_context_injection(client, event_name, injected, hits.len())
}

async fn resolve_prompt_query_vector(
    embedder: &Embedder,
    db: &MemoryDb,
    settings: &crate::config::Settings,
    recall_query: &str,
    allow_ext: bool,
) -> Option<crate::embed::EmbeddingVector> {
    match settings.embedding_mode.as_str() {
        "local_onnx" => {
            embedder
                .embed_query(recall_query, settings, None, false)
                .await
        }
        "api" if allow_ext || settings.is_local_embedding_base_url() => tokio::time::timeout(
            std::time::Duration::from_millis(350),
            embedder.embed_query(recall_query, settings, Some(db), allow_ext),
        )
        .await
        .ok()
        .flatten(),
        _ => None,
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

fn is_retrospective_command(input: &Value) -> bool {
    let Some((path, mode)) = ["command", "cmd", "CommandLine"]
        .iter()
        .find_map(|k| input.get(*k)?.as_str())
        .and_then(|s| s.trim().rsplit_once(char::is_whitespace))
    else {
        return false;
    };
    let binary = path
        .trim()
        .trim_matches(['"', '\''])
        .rsplit(['/', '\\'])
        .next();
    matches!(mode, "ruminate" | "meditate")
        && matches!(binary, Some("0x1-memory" | "0x1-memory.exe"))
}

fn is_legacy_unknown_project_record(project: &Project) -> bool {
    project.name == "unknown-project"
        && project.root_paths.len() == 1
        && project.root_paths[0] == "/"
}

/// Drops `<system-reminder>` blocks hosts prepend to prompts, so recall searches the user's own words.
pub(crate) fn strip_system_reminders(prompt: &str) -> String {
    const OPEN: &str = "<system-reminder>";
    const CLOSE: &str = "</system-reminder>";
    let mut out = String::new();
    let mut rest = prompt;
    while let Some(start) = rest.find(OPEN) {
        out.push_str(&rest[..start]);
        rest = rest[start..]
            .find(CLOSE)
            .map_or("", |end| &rest[start + end + CLOSE.len()..]);
    }
    out.push_str(rest);
    out
}

fn prepend_profile_to_recall(profile: Option<&str>, recall_lines: &str) -> String {
    match profile.map(str::trim).filter(|s| !s.is_empty()) {
        Some(p) => format!("## Profile\n{p}\n\n{recall_lines}"),
        None => recall_lines.to_string(),
    }
}

fn format_prompt_recall_lines(hits: &[MemoryHit], current_project_id: Option<&str>) -> String {
    let now = Local::now();
    let mut lines = format!(
        "Relevant cross-agent memories (call `memory_get([id])` if needed):\n{}\n",
        generated_at_line(&now)
    );
    for h in hits {
        // Name the source project of another project's memory so the agent can judge if it applies.
        let origin = match (h.scope.as_str(), h.project_name.as_deref()) {
            ("project", Some(name)) if h.project_id.as_deref() != current_project_id => {
                format!("|from {name}")
            }
            _ => String::new(),
        };
        lines.push_str(&format!(
            "- [{}|{}{}] {}: {} ({}; id:{}){}\n",
            h.source_client,
            h.memory_type,
            origin,
            h.title,
            h.summary,
            memory_when(&h.updated_at, &now, "this recall"),
            h.id,
            crate::db::correction_note(&h.corrections)
        ));
    }
    lines
}

fn is_internal_memory_path(raw: &str) -> bool {
    let norm = raw.replace('\\', "/");
    norm.contains("/.gemini/config/plugins")
        || norm.ends_with("/.gemini/config/plugins")
        || norm.contains("/.0x1-memory")
        || norm.ends_with("/.0x1-memory")
}

fn usable_workspace_candidate(raw: &str, require_absolute: bool) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || is_internal_memory_path(trimmed) {
        return None;
    }
    let path = Path::new(trimmed);
    if (require_absolute && !path.is_absolute()) || is_degenerate_workspace_path(path) {
        return None;
    }
    Some(trimmed.to_string())
}

fn extract_cwd(payload: &Value) -> Option<String> {
    for key in [
        "cwd",
        "directory",
        "worktree",
        "workspaceRoot",
        "workspace_root",
        "project_dir",
        "rootPath",
    ] {
        if let Some(s) = payload.get(key).and_then(|v| v.as_str())
            && let Some(valid) = usable_workspace_candidate(s, false)
        {
            return Some(valid);
        }
    }

    for arr_key in ["workspacePaths", "workspace_paths"] {
        if let Some(arr) = payload.get(arr_key).and_then(|v| v.as_array()) {
            for item in arr {
                if let Some(s) = item.as_str()
                    && let Some(valid) = usable_workspace_candidate(s, false)
                {
                    return Some(valid);
                }
            }
        }
    }

    let arg_objects = [
        payload.get("tool_input"),
        payload.get("toolCall").and_then(|tc| tc.get("args")),
        payload.get("input"),
    ];
    for obj in arg_objects.into_iter().flatten() {
        for key in [
            "Path",
            "path",
            "file_path",
            "filePath",
            "TargetFile",
            "AbsolutePath",
            "DirectoryPath",
            "SearchPath",
            "cwd",
        ] {
            if let Some(s) = obj.get(key).and_then(|v| v.as_str())
                && let Some(valid) = usable_workspace_candidate(s, true)
            {
                return Some(valid);
            }
        }
    }

    None
}

fn extract_raw_session_id(payload: &Value) -> Option<String> {
    payload
        .get("session_id")
        .or_else(|| payload.get("sessionID"))
        .or_else(|| payload.get("conversationId"))
        .or_else(|| payload.get("thread_id"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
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
    extract_raw_session_id(payload).unwrap_or_else(|| format!("ephemeral_{project_id}"))
}

pub(crate) fn format_context_injection(
    client: &str,
    event_name: &str,
    context: &str,
    count: usize,
) -> Value {
    match client {
        // Antigravity hookcaller panics on string values inside `systemMessage.metadata`; emit systemMessage only.
        "antigravity" => json!({
            "injectSteps": [{
                "systemMessage": {
                    "systemMessage": context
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
        assert!(
            agy_out["injectSteps"][0]["systemMessage"]
                .get("metadata")
                .is_none(),
            "Antigravity SessionStart injectSteps must omit metadata"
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
        assert!(
            p1["injectSteps"][0]["systemMessage"]
                .get("metadata")
                .is_none(),
            "Antigravity PreInvocation injectSteps must omit metadata"
        );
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
        for input in [
            json!({"command": "0x1-memory ruminate"}),
            json!({"cmd": "/usr/local/bin/0x1-memory meditate"}),
            json!({"CommandLine": r#""C:\Program Files\0x1-memory.exe" meditate"#}),
        ] {
            handle_hook(
                "opencode",
                None,
                json!({
                    "hook_event_name": "PostToolUse", "directory": tmp.path(),
                    "sessionID": "oc-1", "tool_name": "bash", "tool_input": input,
                    "tool_output": "private retrospective excerpts",
                }),
                &db,
                &embedder,
                &distill,
                &tx,
                &state,
            )
            .await;
        }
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

    fn make_temp_git_repo(dir_name: &str) -> (tempfile::TempDir, std::path::PathBuf) {
        let tmp = tempdir().unwrap();
        let repo = tmp.path().join(dir_name);
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(
            repo.join(".git/config"),
            format!("[remote \"origin\"]\n\turl = https://github.com/example/{dir_name}.git\n"),
        )
        .unwrap();
        let file = repo.join("src/main.rs");
        std::fs::write(&file, "fn main() {}\n").unwrap();
        (tmp, repo)
    }

    fn setup_hook_env(
        tmp_models: &Path,
    ) -> (
        MemoryDb,
        Embedder,
        broadcast::Sender<StreamEvent>,
        DistillHandle,
        HookState,
    ) {
        let db = MemoryDb::open_in_memory().unwrap();
        let mut s = db.get_settings().unwrap();
        s.embedding_mode = "fts_only".into();
        db.save_settings(&s).unwrap();
        let embedder = Embedder::new(tmp_models.to_path_buf());
        let (tx, _rx) = broadcast::channel(16);
        let distill = spawn_distill_worker(
            db.clone(),
            embedder.clone(),
            MemoryLlmClient::new(),
            tx.clone(),
        );
        (db, embedder, tx, distill, HookState::default())
    }

    #[tokio::test]
    async fn missing_or_root_cwd_never_creates_unknown_project_or_leaks_recalls() {
        let (_tmp_a, repo_a) = make_temp_git_repo("alpha-repo");
        let (db, embedder, tx, distill, state) = setup_hook_env(&repo_a);
        let proj_a = resolve_project(&repo_a);
        db.upsert_project(&proj_a).unwrap();

        db.create_memory(
            NewMemoryInput {
                scope: Some("project".into()),
                project_id: Some(proj_a.id.clone()),
                session_id: None,
                source_client: Some("claude-code".into()),
                memory_type: "decision".into(),
                title: "Alpha secret rollout flag".into(),
                summary: "Alpha rollout uses internal feature gate".into(),
                content: "Project-scoped alpha rollout details".into(),
                files: None,
                tags: None,
                status: None,
                supersedes_id: None,
            },
            None,
        )
        .unwrap();
        db.create_memory(
            NewMemoryInput {
                scope: Some("global".into()),
                project_id: None,
                session_id: None,
                source_client: Some("claude-code".into()),
                memory_type: "preference".into(),
                title: "Global rollout checklist".into(),
                summary: "Always run smoke rollout verification".into(),
                content: "Global preference for rollout verification".into(),
                files: None,
                tags: None,
                status: None,
                supersedes_id: None,
            },
            None,
        )
        .unwrap();

        for bad_payload in [
            json!({ "conversationId": "agy-missing" }),
            json!({ "cwd": "/", "conversationId": "agy-root" }),
            json!({ "cwd": ".", "conversationId": "agy-dot" }),
            json!({ "cwd": "/Users/test/.gemini/config/plugins/0x1-memory", "conversationId": "agy-plugin" }),
        ] {
            let start = handle_hook(
                "antigravity",
                Some("SessionStart"),
                bad_payload.clone(),
                &db,
                &embedder,
                &distill,
                &tx,
                &state,
            )
            .await;
            assert_eq!(start, json!({}));

            let mut prompt_payload = bad_payload.clone();
            prompt_payload["lastUserInput"] = json!("Check alpha rollout details and verification");
            let pre = handle_hook(
                "antigravity",
                Some("PreInvocation"),
                prompt_payload,
                &db,
                &embedder,
                &distill,
                &tx,
                &state,
            )
            .await;
            let injected = pre["injectSteps"][0]["systemMessage"]["systemMessage"]
                .as_str()
                .unwrap_or("");
            assert!(!injected.contains("Alpha secret rollout flag"));
            assert!(injected.contains("Global rollout checklist"));

            let mut tool_payload = bad_payload.clone();
            tool_payload["tool_name"] = json!("run_command");
            tool_payload["tool_input"] = json!({ "CommandLine": "echo hi" });
            assert_eq!(
                handle_hook(
                    "antigravity",
                    Some("PostToolUse"),
                    tool_payload,
                    &db,
                    &embedder,
                    &distill,
                    &tx,
                    &state,
                )
                .await,
                json!({})
            );
            assert_eq!(
                handle_hook(
                    "antigravity",
                    Some("Stop"),
                    bad_payload,
                    &db,
                    &embedder,
                    &distill,
                    &tx,
                    &state,
                )
                .await,
                json!({})
            );
        }

        let projects = db.list_projects().unwrap();
        assert!(!projects.iter().any(|p| p.name == "unknown-project"));
    }

    #[tokio::test]
    async fn extracts_project_from_tool_input_path_when_cwd_missing() {
        let (_tmp, repo) = make_temp_git_repo("tool-path-repo");
        let (db, embedder, tx, distill, state) = setup_hook_env(&repo);
        let file_path = repo.join("src/main.rs");

        handle_hook(
            "antigravity",
            Some("PostToolUse"),
            json!({
                "conversationId": "agy-tool-1",
                "tool_name": "edit_file",
                "toolCall": {
                    "name": "edit_file",
                    "args": { "Path": file_path.to_string_lossy() }
                },
                "error": null
            }),
            &db,
            &embedder,
            &distill,
            &tx,
            &state,
        )
        .await;

        let projects = db.list_projects().unwrap();
        let resolved = projects.iter().find(|p| p.name == "tool-path-repo");
        assert!(resolved.is_some());
        let events = db
            .recent_raw_events(Some(&resolved.unwrap().id), Some("antigravity"), 10)
            .unwrap();
        assert_eq!(events.len(), 1);
    }

    #[tokio::test]
    async fn subsequent_hook_without_cwd_reuses_sessions_real_project() {
        let (_tmp, repo) = make_temp_git_repo("sticky-repo");
        let (db, embedder, tx, distill, state) = setup_hook_env(&repo);
        let expected_proj = resolve_project(&repo);

        handle_hook(
            "antigravity",
            Some("SessionStart"),
            json!({
                "cwd": repo.to_string_lossy(),
                "conversationId": "agy-sticky-1"
            }),
            &db,
            &embedder,
            &distill,
            &tx,
            &state,
        )
        .await;

        handle_hook(
            "antigravity",
            Some("Stop"),
            json!({
                "conversationId": "agy-sticky-1",
                "lastAssistantMessage": "Finished implementing sticky session check."
            }),
            &db,
            &embedder,
            &distill,
            &tx,
            &state,
        )
        .await;

        let events = db
            .recent_raw_events(Some(&expected_proj.id), Some("antigravity"), 10)
            .unwrap();
        assert!(events.iter().any(|e| e.event_type == "turn_stop"));
        assert!(
            !db.list_projects()
                .unwrap()
                .iter()
                .any(|p| p.name == "unknown-project")
        );
    }

    #[tokio::test]
    async fn legacy_unknown_project_session_upgrades_when_real_path_arrives() {
        let (_tmp, repo) = make_temp_git_repo("reclaimed-repo");
        let (db, embedder, tx, distill, state) = setup_hook_env(&repo);
        let legacy_unknown = crate::project::ProjectIdentity {
            id: "proj_legacy_unknown".into(),
            name: "unknown-project".into(),
            remote_url: None,
            root_path: "/".into(),
            branch: None,
        };
        db.upsert_project(&legacy_unknown).unwrap();
        let legacy_sess = db
            .upsert_session(&legacy_unknown.id, "antigravity", "agy-legacy-1", None)
            .unwrap();
        db.insert_raw_event(
            &legacy_sess.id,
            &legacy_unknown.id,
            "antigravity",
            "prompt",
            None,
            r#"{"prompt":"early prompt"}"#,
        )
        .unwrap();

        handle_hook(
            "antigravity",
            Some("PostToolUse"),
            json!({
                "cwd": repo.to_string_lossy(),
                "conversationId": "agy-legacy-1",
                "tool_name": "run_command",
                "error": null
            }),
            &db,
            &embedder,
            &distill,
            &tx,
            &state,
        )
        .await;

        let expected_proj = resolve_project(&repo);
        let upgraded = db
            .find_session_by_external_id("antigravity", "agy-legacy-1")
            .unwrap()
            .unwrap();
        assert_eq!(upgraded.project_id, expected_proj.id);

        let reclaimed_events = db
            .recent_raw_events(Some(&expected_proj.id), Some("antigravity"), 10)
            .unwrap();
        assert_eq!(reclaimed_events.len(), 2);
        assert!(
            db.recent_raw_events(Some(&legacy_unknown.id), Some("antigravity"), 10)
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn api_prompt_hook_semantic_recall_timeout_and_local_only_guard() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        let (_tmp, repo) = make_temp_git_repo("hook-semantic-repo");
        let (db, embedder, tx, distill, state) = setup_hook_env(&repo);
        let proj = resolve_project(&repo);
        db.upsert_project(&proj).unwrap();

        let mut vec_hit = vec![0.0f32; crate::config::EMBEDDING_DIM];
        vec_hit[0] = 1.0;

        let calls = Arc::new(AtomicUsize::new(0));
        let slow_mode = Arc::new(AtomicBool::new(false));
        let calls_srv = calls.clone();
        let slow_srv = slow_mode.clone();

        let router = axum::Router::new().route(
            "/embeddings",
            axum::routing::post(move || {
                let c = calls_srv.clone();
                let slow = slow_srv.clone();
                let v = vec_hit.clone();
                async move {
                    c.fetch_add(1, Ordering::SeqCst);
                    if slow.load(Ordering::SeqCst) {
                        tokio::time::sleep(std::time::Duration::from_millis(550)).await;
                    }
                    axum::Json(json!({
                        "data": [{ "index": 0, "embedding": v }],
                        "usage": { "total_tokens": 6 }
                    }))
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let _srv = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

        let mut settings = db.get_settings().unwrap();
        settings.embedding_mode = "api".into();
        settings.embedding_model = "ads-embedding".into();
        settings.embedding_base_url = format!("http://{addr}");
        db.save_settings(&settings).unwrap();

        let mut unit = vec![0.0f32; crate::config::EMBEDDING_DIM];
        unit[0] = 1.0;
        let sem_mem = db
            .create_memory_with_vector(
                crate::models::NewMemoryInput {
                    scope: Some("project".into()),
                    project_id: Some(proj.id.clone()),
                    session_id: None,
                    source_client: Some("codex".into()),
                    memory_type: "decision".into(),
                    title: "Chronological timeline direction".into(),
                    summary: "Render milestones earliest first".into(),
                    content: "Order career entries zero to one".into(),
                    files: None,
                    tags: None,
                    status: Some("active".into()),
                    supersedes_id: None,
                },
                Some(&crate::embed::EmbeddingVector {
                    values: unit,
                    model_sig: "api:ads-embedding:384".into(),
                }),
            )
            .unwrap();

        // 1. Cross-lingual prompt with no keyword overlap finds semantic hit and warms LRU cache.
        let out1 = handle_hook(
            "claude-code",
            Some("UserPromptSubmit"),
            json!({
                "cwd": repo.to_string_lossy(),
                "session_id": "sess-hook-sem",
                "prompt": "urutan riwayat pekerjaan awal karir"
            }),
            &db,
            &embedder,
            &distill,
            &tx,
            &state,
        )
        .await;
        assert!(
            out1["hookSpecificOutput"]["additionalContext"]
                .as_str()
                .is_some_and(|s| s.contains(&sem_mem.id))
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // 2. Identical prompt reuses LRU cache (zero extra HTTP calls).
        let out2 = handle_hook(
            "claude-code",
            Some("UserPromptSubmit"),
            json!({
                "cwd": repo.to_string_lossy(),
                "session_id": "sess-hook-sem",
                "prompt": "urutan riwayat pekerjaan awal karir"
            }),
            &db,
            &embedder,
            &distill,
            &tx,
            &state,
        )
        .await;
        assert!(
            out2["hookSpecificOutput"]["additionalContext"]
                .as_str()
                .is_some_and(|s| s.contains(&sem_mem.id))
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // 3. Slow gateway exceeds 350ms budget -> times out cleanly and falls back to FTS5 hit.
        slow_mode.store(true, Ordering::SeqCst);
        let t0 = std::time::Instant::now();
        let out_slow = handle_hook(
            "claude-code",
            Some("UserPromptSubmit"),
            json!({
                "cwd": repo.to_string_lossy(),
                "session_id": "sess-hook-sem",
                "prompt": "milestones earliest chronological"
            }),
            &db,
            &embedder,
            &distill,
            &tx,
            &state,
        )
        .await;
        assert!(t0.elapsed() < std::time::Duration::from_millis(500));
        assert!(
            out_slow["hookSpecificOutput"]["additionalContext"]
                .as_str()
                .is_some_and(|s| s.contains(&sem_mem.id))
        );

        // 4. External URL + local_only privacy never leaves host and still resolves via FTS5.
        db.set_project_privacy(&proj.id, "local_only").unwrap();
        settings.embedding_base_url = "https://external.example/v1".into();
        db.save_settings(&settings).unwrap();
        let out_local = handle_hook(
            "claude-code",
            Some("UserPromptSubmit"),
            json!({
                "cwd": repo.to_string_lossy(),
                "session_id": "sess-hook-sem",
                "prompt": "Chronological timeline direction"
            }),
            &db,
            &embedder,
            &distill,
            &tx,
            &state,
        )
        .await;
        assert!(
            out_local["hookSpecificOutput"]["additionalContext"]
                .as_str()
                .is_some_and(|s| s.contains(&sem_mem.id))
        );
    }

    fn unit_axis_with_cos(axis: usize, other_axis: usize, cos_sim: f32) -> Vec<f32> {
        let mut v = vec![0.0f32; crate::config::EMBEDDING_DIM];
        v[axis] = cos_sim;
        v[other_axis] = (1.0f32 - cos_sim * cos_sim).sqrt();
        v
    }

    fn make_test_hit(
        id: &str,
        status: &str,
        score: f64,
        explain: crate::models::SearchExplain,
    ) -> MemoryHit {
        MemoryHit {
            id: id.into(),
            scope: "project".into(),
            project_id: Some("proj_1".into()),
            project_name: Some("demo".into()),
            session_id: None,
            source_client: "codex".into(),
            memory_type: "decision".into(),
            title: format!("Title {id}"),
            summary: format!("Summary {id}"),
            status: status.into(),
            files: Vec::new(),
            tags: Vec::new(),
            superseded_by: None,
            stale_at: None,
            stale_reason: None,
            corrections: Vec::new(),
            recall_count: 0,
            last_recalled_at: None,
            last_recalled_clients: Vec::new(),
            updated_at: "2026-12-03T00:00:00Z".into(),
            score,
            explain: Some(explain),
        }
    }

    #[test]
    fn prompt_recall_line_carries_the_latest_correction() {
        let mut hit = make_test_hit("m1", "active", 1.0, Default::default());
        hit.corrections = ["first", "second"]
            .map(|quote| crate::models::MemoryCorrection {
                quote: quote.into(),
                now: "It\nchanged".into(),
                by_memory_id: "mem_new".into(),
                created_at: String::new(),
            })
            .into();
        let lines = format_prompt_recall_lines(&[hit], None);
        assert!(
            lines.contains(
                "id:m1) ⚠ Possibly outdated: \"second\". Newer: It changed (id:mem_new; +1 more in memory_get)"
            ),
            "{lines}"
        );
    }

    #[tokio::test]
    async fn prompt_hook_gates_stopwords_distant_api_noise_and_pin_boost() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let (_tmp, repo) = make_temp_git_repo("hook-gate-repo");
        let (db, embedder, tx, distill, state) = setup_hook_env(&repo);
        let proj = resolve_project(&repo);
        db.upsert_project(&proj).unwrap();

        let axis_mode = Arc::new(AtomicUsize::new(0));
        let calls = Arc::new(AtomicUsize::new(0));
        let axis_srv = axis_mode.clone();
        let calls_srv = calls.clone();

        let router = axum::Router::new().route(
            "/embeddings",
            axum::routing::post(move || {
                let mode = axis_srv.clone();
                let c = calls_srv.clone();
                async move {
                    c.fetch_add(1, Ordering::SeqCst);
                    let mut v = vec![0.0f32; crate::config::EMBEDDING_DIM];
                    let axis = match mode.load(Ordering::SeqCst) {
                        0 => 0,
                        1 => 10,
                        _ => 20,
                    };
                    v[axis] = 1.0;
                    axum::Json(json!({
                        "data": [{ "index": 0, "embedding": v }],
                        "usage": { "total_tokens": 6 }
                    }))
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let _srv = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

        let mut settings = db.get_settings().unwrap();
        settings.embedding_mode = "api".into();
        settings.embedding_model = "ads-embedding".into();
        settings.embedding_base_url = format!("http://{addr}");
        db.save_settings(&settings).unwrap();

        let sig = "api:ads-embedding:384".to_string();
        let add_mem = |title: &str, status: &str, vec: Vec<f32>| {
            db.create_memory_with_vector(
                crate::models::NewMemoryInput {
                    scope: Some("project".into()),
                    project_id: Some(proj.id.clone()),
                    session_id: None,
                    source_client: Some("codex".into()),
                    memory_type: "decision".into(),
                    title: title.into(),
                    summary: title.into(),
                    content: title.into(),
                    files: None,
                    tags: None,
                    status: Some(status.into()),
                    supersedes_id: None,
                },
                Some(&crate::embed::EmbeddingVector {
                    values: vec,
                    model_sig: sig.clone(),
                }),
            )
            .unwrap()
        };

        let pinned_json = add_mem(
            "JSON payload formatting note",
            "pinned",
            unit_axis_with_cos(0, 1, 0.45), // dist = 0.55 > 0.50
        );
        let pinned_weak = add_mem(
            "Pipeline spacing preference",
            "pinned",
            unit_axis_with_cos(10, 11, 0.55), // dist = 0.45
        );
        let active_hybrid = add_mem(
            "Array sorting pipeline benchmark",
            "active",
            unit_axis_with_cos(10, 12, 0.62), // dist = 0.38
        );
        let pinned_mid = add_mem(
            "Career review preference",
            "pinned",
            unit_axis_with_cos(20, 21, 0.72), // dist = 0.28
        );
        let active_best = add_mem(
            "Chronological timeline direction",
            "active",
            unit_axis_with_cos(20, 22, 0.90), // dist = 0.10
        );

        // 1. Conversational/stopword prompts skip embedding HTTP and inject nothing.
        for casual in ["berarti harus apa ini?", "halo apa kabar hari ini"] {
            let out = handle_hook(
                "claude-code",
                Some("UserPromptSubmit"),
                json!({ "cwd": repo.to_string_lossy(), "session_id": "s-gate", "prompt": casual }),
                &db,
                &embedder,
                &distill,
                &tx,
                &state,
            )
            .await;
            assert_eq!(
                out,
                json!({}),
                "stopword prompt should be ignored: {casual}"
            );
        }
        assert_eq!(calls.load(Ordering::SeqCst), 0);

        // 2. Casual prompt with FTS keyword overlap ("json") + distant baseline vector (0.55 > 0.50) is rejected.
        axis_mode.store(0, Ordering::SeqCst);
        let out_casual = handle_hook(
            "claude-code",
            Some("UserPromptSubmit"),
            json!({
                "cwd": repo.to_string_lossy(),
                "session_id": "s-gate",
                "prompt": "please format this json cleanly"
            }),
            &db,
            &embedder,
            &distill,
            &tx,
            &state,
        )
        .await;
        assert_eq!(out_casual, json!({}));
        assert_eq!(
            db.get_memories_by_ids(std::slice::from_ref(&pinned_json.id))
                .unwrap()[0]
                .recall_count,
            0
        );

        // 3. Relevant hybrid prompt keeps active_hybrid (dist 0.38 <= 0.42) and drops pinned_weak (0.45 > 0.42).
        axis_mode.store(1, Ordering::SeqCst);
        let out_hybrid = handle_hook(
            "claude-code",
            Some("UserPromptSubmit"),
            json!({
                "cwd": repo.to_string_lossy(),
                "session_id": "s-gate",
                "prompt": "array sorting algorithm benchmark"
            }),
            &db,
            &embedder,
            &distill,
            &tx,
            &state,
        )
        .await;
        let ctx_hybrid = out_hybrid["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap();
        assert!(ctx_hybrid.contains(&active_hybrid.id), "{ctx_hybrid}");
        assert!(!ctx_hybrid.contains(&pinned_weak.id), "{ctx_hybrid}");

        // 4. Cross-lingual pure-semantic prompt strips pin_boost so active_best (0.10) precedes pinned_mid (0.28).
        axis_mode.store(2, Ordering::SeqCst);
        let out_pure = handle_hook(
            "claude-code",
            Some("UserPromptSubmit"),
            json!({
                "cwd": repo.to_string_lossy(),
                "session_id": "s-gate",
                "prompt": "urutan daftar elemen tercepat"
            }),
            &db,
            &embedder,
            &distill,
            &tx,
            &state,
        )
        .await;
        let ctx_pure = out_pure["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap();
        let pos_best = ctx_pure
            .find(&active_best.id)
            .expect("active_best included");
        let pos_pin = ctx_pure.find(&pinned_mid.id).expect("pinned_mid included");
        assert!(
            pos_best < pos_pin,
            "active_best must rank ahead of pinned_mid: {ctx_pure}"
        );
    }

    #[test]
    fn filter_prompt_recall_hits_calibrates_onnx_and_vectorless_modes() {
        let onnx_sig = Some("local_onnx:all-MiniLM-L6-v2:384".to_string());
        let onnx_hits = vec![
            make_test_hit(
                "m_pure_ok",
                "active",
                0.05,
                crate::models::SearchExplain {
                    knn_rank: Some(1),
                    knn_distance: Some(0.62),
                    model_sig: onnx_sig.clone(),
                    ..Default::default()
                },
            ),
            make_test_hit(
                "m_pure_bad",
                "active",
                0.048,
                crate::models::SearchExplain {
                    knn_rank: Some(2),
                    knn_distance: Some(0.68),
                    model_sig: onnx_sig.clone(),
                    ..Default::default()
                },
            ),
            make_test_hit(
                "m_hyb_ok",
                "active",
                0.08,
                crate::models::SearchExplain {
                    fts_rank: Some(1),
                    knn_rank: Some(3),
                    knn_distance: Some(0.70),
                    model_sig: onnx_sig.clone(),
                    ..Default::default()
                },
            ),
            make_test_hit(
                "m_hyb_bad",
                "pinned",
                0.09,
                crate::models::SearchExplain {
                    fts_rank: Some(2),
                    knn_rank: Some(4),
                    knn_distance: Some(0.76),
                    model_sig: onnx_sig,
                    pin_boost: 0.015,
                    ..Default::default()
                },
            ),
        ];
        let kept_onnx: Vec<String> =
            crate::recall_gate::filter_prompt_recall_hits(onnx_hits, "", true)
                .into_iter()
                .map(|h| h.id)
                .collect();
        assert_eq!(kept_onnx, vec!["m_hyb_ok", "m_pure_ok"]);

        // Vectorless mode keeps FTS hits only and rejects pure LIKE fallback hits.
        let fts_hits = vec![
            make_test_hit(
                "m_fts",
                "active",
                0.048,
                crate::models::SearchExplain {
                    fts_rank: Some(1),
                    ..Default::default()
                },
            ),
            make_test_hit(
                "m_like_only",
                "pinned",
                0.040,
                crate::models::SearchExplain {
                    like_rank: Some(1),
                    pin_boost: 0.015,
                    ..Default::default()
                },
            ),
        ];
        let kept_fts: Vec<String> =
            crate::recall_gate::filter_prompt_recall_hits(fts_hits, "", false)
                .into_iter()
                .map(|h| h.id)
                .collect();
        assert_eq!(kept_fts, vec!["m_fts"]);

        // API mode grants top-ranked FTS hit up to 0.50 while capping weaker FTS at 0.42 and pure KNN at 0.36.
        let api_sig = Some("api:ads-embedding:384".to_string());
        let api_hits = vec![
            make_test_hit(
                "m_api_fts1_ok",
                "active",
                0.10,
                crate::models::SearchExplain {
                    fts_rank: Some(1),
                    knn_distance: Some(0.47),
                    model_sig: api_sig.clone(),
                    ..Default::default()
                },
            ),
            make_test_hit(
                "m_api_fts2_bad",
                "active",
                0.09,
                crate::models::SearchExplain {
                    fts_rank: Some(2),
                    knn_distance: Some(0.45),
                    model_sig: api_sig.clone(),
                    ..Default::default()
                },
            ),
            make_test_hit(
                "m_api_pure_bad",
                "active",
                0.08,
                crate::models::SearchExplain {
                    knn_rank: Some(1),
                    knn_distance: Some(0.38),
                    model_sig: api_sig.clone(),
                    ..Default::default()
                },
            ),
            make_test_hit(
                "m_api_pure_ok",
                "active",
                0.07,
                crate::models::SearchExplain {
                    knn_rank: Some(2),
                    knn_distance: Some(0.34),
                    model_sig: api_sig,
                    ..Default::default()
                },
            ),
        ];
        let kept_api: Vec<String> =
            crate::recall_gate::filter_prompt_recall_hits(api_hits, "", true)
                .into_iter()
                .map(|h| h.id)
                .collect();
        assert_eq!(kept_api, vec!["m_api_fts1_ok", "m_api_pure_ok"]);
    }

    fn make_workspace_with_children() -> (
        tempfile::TempDir,
        std::path::PathBuf,
        std::path::PathBuf,
        std::path::PathBuf,
    ) {
        let tmp = tempfile::tempdir().unwrap();
        let work = tmp.path().join("work");
        let app = work.join("app-ui");
        let paused = work.join("paused-app");
        std::fs::create_dir_all(&app).unwrap();
        std::fs::create_dir_all(&paused).unwrap();
        (tmp, work, app, paused)
    }

    #[tokio::test]
    async fn prompt_hook_recalls_child_project_memories_from_parent_workspace() {
        let (_tmp, work_dir, app_dir, paused_dir) = make_workspace_with_children();
        let (db, embedder, tx, distill, state) = setup_hook_env(&work_dir);

        let work_proj = resolve_project(&work_dir);
        let app_proj = resolve_project(&app_dir);
        let paused_proj = resolve_project(&paused_dir);
        db.upsert_project(&work_proj).unwrap();
        db.upsert_project(&app_proj).unwrap();
        db.upsert_project(&paused_proj).unwrap();
        db.set_project_privacy(&paused_proj.id, "paused").unwrap();

        let app_mem = db
            .create_memory(
                crate::models::NewMemoryInput {
                    scope: Some("project".into()),
                    project_id: Some(app_proj.id),
                    session_id: None,
                    source_client: Some("antigravity".into()),
                    memory_type: "architecture".into(),
                    title: "Tunnel-user config for app-ui".into(),
                    summary: "alice and bob connect via restricted tunnel-user on dev-box".into(),
                    content: "Only port forwarding is permitted for alice and bob".into(),
                    files: None,
                    tags: None,
                    status: Some("active".into()),
                    supersedes_id: None,
                },
                None,
            )
            .unwrap();
        let paused_mem = db
            .create_memory(
                crate::models::NewMemoryInput {
                    scope: Some("project".into()),
                    project_id: Some(paused_proj.id),
                    session_id: None,
                    source_client: Some("codex".into()),
                    memory_type: "architecture".into(),
                    title: "Paused secret tunnel-user for alice".into(),
                    summary: "Should stay excluded because child project is paused".into(),
                    content: "Excluded tunnel-user detail for alice".into(),
                    files: None,
                    tags: None,
                    status: Some("active".into()),
                    supersedes_id: None,
                },
                None,
            )
            .unwrap();

        let out = handle_hook(
            "claude-code",
            Some("UserPromptSubmit"),
            json!({
                "cwd": work_dir.to_string_lossy(),
                "session_id": "s-parent",
                "prompt": "check alice tunnel-user config"
            }),
            &db,
            &embedder,
            &distill,
            &tx,
            &state,
        )
        .await;
        let ctx = out["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap();
        assert!(ctx.contains(&app_mem.id), "{ctx}");
        assert!(!ctx.contains(&paused_mem.id), "{ctx}");
    }

    #[test]
    fn strip_system_reminders_keeps_only_user_words() {
        assert_eq!(
            strip_system_reminders(
                "<system-reminder>\nscratch\n</system-reminder>\n\nwhy no upgrade"
            ),
            "\n\nwhy no upgrade"
        );
        assert_eq!(
            strip_system_reminders("a<system-reminder>x</system-reminder>b"),
            "ab"
        );
        assert_eq!(
            strip_system_reminders("keep<system-reminder>unclosed"),
            "keep"
        );
        assert_eq!(strip_system_reminders("plain"), "plain");
    }

    fn lightsail_memory(db: &MemoryDb, project_id: String, title: &str) -> String {
        db.create_memory(
            crate::models::NewMemoryInput {
                scope: Some("project".into()),
                project_id: Some(project_id),
                session_id: None,
                source_client: Some("antigravity".into()),
                memory_type: "decision".into(),
                title: title.into(),
                summary: "Lightsail upgrade blocked by AWS support case".into(),
                content: "Lightsail plan upgrade is blocked until the AWS case closes".into(),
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

    #[tokio::test]
    async fn scratch_folder_recalls_other_projects_but_git_repo_and_local_only_stay_private() {
        let (_tmp_repo, repo) = make_temp_git_repo("crypto-lab");
        let (_tmp_secret, secret_repo) = make_temp_git_repo("secret-lab");
        let scratch_tmp = tempdir().unwrap();
        let scratch = scratch_tmp.path().join("scratch-2026-12-07");
        tokio::fs::create_dir_all(&scratch).await.unwrap();
        let (db, embedder, tx, distill, state) = setup_hook_env(&repo);

        let repo_proj = resolve_project(&repo);
        let secret_proj = resolve_project(&secret_repo);
        db.upsert_project(&repo_proj).unwrap();
        db.upsert_project(&secret_proj).unwrap();
        db.set_project_privacy(&secret_proj.id, "local_only")
            .unwrap();
        let shared = lightsail_memory(&db, repo_proj.id.clone(), "Lightsail upgrade blocked");
        let secret = lightsail_memory(&db, secret_proj.id.clone(), "Secret Lightsail plan");

        let prompt = |cwd: &Path, sid: &str| {
            json!({
                "cwd": cwd.to_string_lossy(),
                "session_id": sid,
                "prompt": "<system-reminder>\nThe user started this session without choosing a project folder, so your working directory is a scratch workspace the app created for it.\n</system-reminder>\n\nwhy can't I upgrade my lightsail server"
            })
        };

        let out = handle_hook(
            "claude-code",
            Some("UserPromptSubmit"),
            prompt(&scratch, "s-scratch"),
            &db,
            &embedder,
            &distill,
            &tx,
            &state,
        )
        .await;
        let ctx = out["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap_or_default();
        assert!(ctx.contains(&shared), "{ctx}");
        assert!(ctx.contains("|from crypto-lab]"), "{ctx}");
        assert!(!ctx.contains(&secret), "{ctx}");

        let (_tmp_other, other_repo) = make_temp_git_repo("other-repo");
        let out = handle_hook(
            "claude-code",
            Some("UserPromptSubmit"),
            prompt(&other_repo, "s-other"),
            &db,
            &embedder,
            &distill,
            &tx,
            &state,
        )
        .await;
        assert!(!out.to_string().contains(&shared), "{out}");
    }

    #[tokio::test]
    async fn compaction_resume_injects_session_state_on_claude_compact_start_and_opencode_precompact()
     {
        let (_tmp, repo) = make_temp_git_repo("compact-proj");
        let (db, embedder, tx, distill, state) = setup_hook_env(&repo);
        let cwd = repo.to_string_lossy().to_string();

        // Capture a prompt + edit + error in a brand-new project with zero memories.
        let _ = handle_hook(
            "claude-code",
            Some("UserPromptSubmit"),
            json!({ "cwd": cwd, "session_id": "s-cmp", "prompt": "Refactor compaction resume hook" }),
            &db,
            &embedder,
            &distill,
            &tx,
            &state,
        )
        .await;
        let _ = handle_hook(
            "claude-code",
            Some("PostToolUse"),
            json!({
                "cwd": cwd,
                "session_id": "s-cmp",
                "tool_name": "Edit",
                "tool_input": { "file_path": "src/hooks.rs" }
            }),
            &db,
            &embedder,
            &distill,
            &tx,
            &state,
        )
        .await;
        let _ = handle_hook(
            "claude-code",
            Some("PostToolUseFailure"),
            json!({
                "cwd": cwd,
                "session_id": "s-cmp",
                "tool_name": "Bash",
                "tool_input": { "command": "cargo test" },
                "error": "test hooks::compact failed"
            }),
            &db,
            &embedder,
            &distill,
            &tx,
            &state,
        )
        .await;

        // Post-compact SessionStart injects the deterministic Compaction Resume block even with 0 memories.
        let claude_res = handle_hook(
            "claude-code",
            Some("SessionStart"),
            json!({ "cwd": cwd, "session_id": "s-cmp", "source": "compact" }),
            &db,
            &embedder,
            &distill,
            &tx,
            &state,
        )
        .await;
        let ctx = claude_res["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap_or_default();
        assert!(ctx.contains("Compaction Resume"), "{ctx}");
        assert!(ctx.contains("src/hooks.rs"), "{ctx}");
        assert!(ctx.contains("Refactor compaction resume hook"), "{ctx}");
        assert!(ctx.contains("test hooks::compact failed"), "{ctx}");

        // OpenCode PreCompact also includes the live session Compaction Resume block.
        let _ = handle_hook(
            "opencode",
            Some("UserPromptSubmit"),
            json!({ "directory": cwd, "sessionID": "oc-cmp", "prompt": "Fix trigram FTS migration" }),
            &db,
            &embedder,
            &distill,
            &tx,
            &state,
        )
        .await;
        let oc_res = handle_hook(
            "opencode",
            Some("PreCompact"),
            json!({ "directory": cwd, "sessionID": "oc-cmp" }),
            &db,
            &embedder,
            &distill,
            &tx,
            &state,
        )
        .await;
        let oc_ctx = oc_res["additionalContext"].as_str().unwrap_or_default();
        assert!(oc_ctx.contains("Compaction Resume"), "{oc_ctx}");
        assert!(oc_ctx.contains("Fix trigram FTS migration"), "{oc_ctx}");
    }
}
