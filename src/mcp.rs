use crate::clock::{generated_at, memory_when};
use crate::db::MemoryDb;
use crate::embed::Embedder;
use crate::models::{NewMemoryInput, SearchFilter, StreamEvent, UpdateMemoryInput};
use crate::project::resolve_project;
use chrono::{Local, Utc};
use serde_json::{Value, json};
use std::path::Path;
use tokio::sync::broadcast;

pub const MCP_PROTOCOL_VERSION: &str = "2025-03-26";

/// Compact 5-tool MCP surface (~500 tokens total) implementing progressive disclosure.
pub fn tool_definitions() -> Value {
    json!([
        {
            "name": "memory_search",
            "description": "Hybrid search (FTS5 + vector) across cross-agent memories. Returns compact index rows (id, title, summary, client, type). Call memory_get for full content.",
            "annotations": {
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false
            },
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Search query (leave empty for latest memories)" },
                    "project": { "type": "string", "description": "Optional project_id or repo path" },
                    "scope": { "type": "string", "enum": ["project", "global"] },
                    "type": { "type": "string", "enum": ["decision", "bugfix", "architecture", "preference", "pattern", "session_summary"] },
                    "client": { "type": "string", "description": "Filter by source AI client (claude-code, codex, antigravity, mcp)" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 30 }
                }
            }
        },
        {
            "name": "memory_get",
            "description": "Fetch full details (content, files, tags) for specific memory IDs returned by memory_search or SessionStart briefing.",
            "annotations": {
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false
            },
            "inputSchema": {
                "type": "object",
                "required": ["ids"],
                "properties": {
                    "ids": { "type": "array", "items": { "type": "string" } }
                }
            }
        },
        {
            "name": "memory_timeline",
            "description": "Get chronological neighboring memories before and after an anchor memory ID.",
            "annotations": {
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false
            },
            "inputSchema": {
                "type": "object",
                "required": ["memory_id"],
                "properties": {
                    "memory_id": { "type": "string" },
                    "before": { "type": "integer", "minimum": 0, "maximum": 15 },
                    "after": { "type": "integer", "minimum": 0, "maximum": 15 }
                }
            }
        },
        {
            "name": "memory_save",
            "description": "Save a durable decision, bugfix, architecture fact, pattern, or user preference shared across all AI clients.",
            "annotations": {
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": false,
                "openWorldHint": false
            },
            "inputSchema": {
                "type": "object",
                "required": ["title", "summary", "content", "type"],
                "properties": {
                    "title": { "type": "string" },
                    "summary": { "type": "string" },
                    "content": { "type": "string" },
                    "type": { "type": "string", "enum": ["decision", "bugfix", "architecture", "preference", "pattern", "session_summary"] },
                    "scope": { "type": "string", "enum": ["project", "global"] },
                    "project": { "type": "string", "description": "project_id or repo directory path" },
                    "files": { "type": "array", "items": { "type": "string" } },
                    "tags": { "type": "array", "items": { "type": "string" } },
                    "supersedes_id": { "type": "string", "description": "Old memory ID replaced by this one" },
                    "client": { "type": "string" }
                }
            }
        },
        {
            "name": "memory_update",
            "description": "Pin, edit, archive, or supersede an existing memory.",
            "annotations": {
                "readOnlyHint": false,
                "destructiveHint": true,
                "idempotentHint": true,
                "openWorldHint": false
            },
            "inputSchema": {
                "type": "object",
                "required": ["id"],
                "properties": {
                    "id": { "type": "string" },
                    "status": { "type": "string", "enum": ["active", "pinned", "superseded", "archived", "stale"] },
                    "title": { "type": "string" },
                    "summary": { "type": "string" },
                    "content": { "type": "string" },
                    "superseded_by": { "type": "string" },
                    "dismiss_correction_by": {
                        "type": "string",
                        "description": "ID of the newer memory whose 'possibly outdated' warning is wrong; removes that warning"
                    }
                }
            }
        }
    ])
}

/// Handles a single JSON-RPC 2.0 MCP message. Returns `None` for notifications.
pub async fn handle_rpc(
    req: Value,
    db: &MemoryDb,
    embedder: &Embedder,
    events_tx: &broadcast::Sender<StreamEvent>,
    client_hint: Option<&str>,
) -> Option<Value> {
    let id = req.get("id").cloned();
    let method = req.get("method").and_then(|v| v.as_str()).unwrap_or("");
    let params = req.get("params").cloned().unwrap_or(json!({}));

    if method.starts_with("notifications/") {
        return None;
    }

    let req_id = id.unwrap_or(Value::Null);

    let result = match method {
        "initialize" => {
            if let Some(name) = params
                .get("clientInfo")
                .and_then(|c| c.get("name"))
                .and_then(|n| n.as_str())
            {
                let _ = db.touch_client_activity(name, false);
            } else if let Some(hint) = client_hint {
                let _ = db.touch_client_activity(hint, false);
            }
            Ok(json!({
                "protocolVersion": MCP_PROTOCOL_VERSION,
                "capabilities": { "tools": { "listChanged": false } },
                "serverInfo": {
                    "name": "0x1-ai-memory",
                    "version": env!("CARGO_PKG_VERSION")
                }
            }))
        }
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": tool_definitions() })),
        "tools/call" => execute_tool_call(&params, db, embedder, events_tx, client_hint).await,
        other => Err((-32601, format!("Method not found: {other}"))),
    };

    Some(match result {
        Ok(res) => json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": res
        }),
        Err((code, message)) => json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "error": { "code": code, "message": message }
        }),
    })
}

async fn execute_tool_call(
    params: &Value,
    db: &MemoryDb,
    embedder: &Embedder,
    events_tx: &broadcast::Sender<StreamEvent>,
    client_hint: Option<&str>,
) -> Result<Value, (i64, String)> {
    let name = params
        .get("name")
        .and_then(|v| v.as_str())
        .ok_or((-32602, "Missing tool name".to_string()))?;
    let args = params.get("arguments").cloned().unwrap_or(json!({}));

    let explicit_client = if name == "memory_save" {
        args.get("client").and_then(|v| v.as_str())
    } else {
        None
    };
    if let Some(hint) = explicit_client.or(client_hint) {
        let _ = db.touch_client_activity(hint, false);
    }

    let settings = db.get_settings().map_err(|e| (-32603, e.to_string()))?;

    let payload = match name {
        "memory_search" => {
            let query = args
                .get("query")
                .and_then(|v| v.as_str())
                .map(ToOwned::to_owned);
            let project_id =
                resolve_optional_project(db, args.get("project").and_then(|v| v.as_str()));
            let allow_ext = !db.is_project_local_only(project_id.as_deref());
            let q_vec = match query.as_deref() {
                Some(q) if !q.trim().is_empty() => {
                    embedder
                        .embed_query(q, &settings, Some(db), allow_ext)
                        .await
                }
                _ => None,
            };
            let extra_project_ids = project_id
                .as_deref()
                .and_then(|pid| db.recall_project_ids(pid).ok())
                .unwrap_or_default();
            let filter = SearchFilter {
                query,
                project_id,
                extra_project_ids,
                scope: args
                    .get("scope")
                    .and_then(|v| v.as_str())
                    .map(ToOwned::to_owned),
                memory_type: args
                    .get("type")
                    .and_then(|v| v.as_str())
                    .map(ToOwned::to_owned),
                source_client: args
                    .get("client")
                    .and_then(|v| v.as_str())
                    .map(ToOwned::to_owned),
                include_inactive: Some(false),
                limit: args
                    .get("limit")
                    .and_then(|v| v.as_u64())
                    .map(|n| n as usize)
                    .or(Some(10)),
                ..Default::default()
            };
            let hits = db
                .search_memories_with_vector(&filter, q_vec.as_ref())
                .map_err(|e| (-32603, e.to_string()))?;
            if !hits.is_empty() {
                let ids: Vec<String> = hits.iter().map(|h| h.id.clone()).collect();
                let _ = db.record_memory_recalls(&ids, client_hint.unwrap_or("mcp"));
            }
            let now = Local::now();
            let results: Vec<Value> = hits.iter().map(|h| compact_search_hit(h, &now)).collect();
            attach_profile(
                json!({ "generated_at": generated_at(&now), "count": hits.len(), "results": results }),
                db.get_profile().ok().flatten(),
            )
        }
        "memory_get" => {
            let ids: Vec<String> = args
                .get("ids")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|x| x.as_str().map(ToOwned::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            let memories = db
                .get_memories_by_ids(&ids)
                .map_err(|e| (-32603, e.to_string()))?;
            if !memories.is_empty() {
                let found_ids: Vec<String> = memories.iter().map(|m| m.id.clone()).collect();
                let _ = db.record_memory_recalls(&found_ids, client_hint.unwrap_or("mcp"));
            }
            attach_profile(
                json!({ "count": memories.len(), "memories": memories }),
                db.get_profile().ok().flatten(),
            )
        }
        "memory_timeline" => {
            let memory_id = args
                .get("memory_id")
                .and_then(|v| v.as_str())
                .ok_or((-32602, "Missing memory_id".to_string()))?;
            let before = args.get("before").and_then(|v| v.as_u64()).unwrap_or(3) as usize;
            let after = args.get("after").and_then(|v| v.as_u64()).unwrap_or(3) as usize;
            let items = db
                .memory_timeline(memory_id, before, after)
                .map_err(|e| (-32603, e.to_string()))?;
            json!({ "count": items.len(), "timeline": items })
        }
        "memory_save" => {
            let title = args
                .get("title")
                .and_then(|v| v.as_str())
                .ok_or((-32602, "Missing title".to_string()))?
                .to_string();
            let summary = args
                .get("summary")
                .and_then(|v| v.as_str())
                .ok_or((-32602, "Missing summary".to_string()))?
                .to_string();
            let content = args
                .get("content")
                .and_then(|v| v.as_str())
                .ok_or((-32602, "Missing content".to_string()))?
                .to_string();
            let memory_type = args
                .get("type")
                .and_then(|v| v.as_str())
                .unwrap_or("pattern")
                .to_string();
            let project_id =
                resolve_optional_project(db, args.get("project").and_then(|v| v.as_str()));
            let allow_ext = !db.is_project_local_only(project_id.as_deref());
            let scope = args
                .get("scope")
                .and_then(|v| v.as_str())
                .map(ToOwned::to_owned);
            let files: Option<Vec<String>> =
                args.get("files").and_then(|v| v.as_array()).map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(ToOwned::to_owned))
                        .collect()
                });
            let tags: Option<Vec<String>> = args.get("tags").and_then(|v| v.as_array()).map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(ToOwned::to_owned))
                    .collect()
            });
            let project_name = if scope.as_deref() != Some("global") {
                project_id
                    .as_deref()
                    .and_then(|pid| db.get_project(pid).ok().flatten())
                    .map(|p| p.name)
            } else {
                None
            };
            let embed_input = crate::embed::memory_embed_text(
                project_name.as_deref(),
                &title,
                &summary,
                &content,
                tags.as_deref().unwrap_or(&[]),
                files.as_deref().unwrap_or(&[]),
            );
            let vec = embedder
                .embed_for_index(&embed_input, &settings, Some(db), allow_ext)
                .await;
            let input = NewMemoryInput {
                scope,
                project_id,
                session_id: None,
                source_client: args
                    .get("client")
                    .and_then(|v| v.as_str())
                    .or(client_hint)
                    .map(ToOwned::to_owned),
                memory_type,
                title,
                summary,
                content,
                files,
                tags,
                status: Some("active".into()),
                supersedes_id: args
                    .get("supersedes_id")
                    .and_then(|v| v.as_str())
                    .map(ToOwned::to_owned),
            };
            let mem = db
                .create_memory_with_vector(input, vec.as_ref())
                .map_err(|e| (-32603, e.to_string()))?;
            let _ = db.touch_client_activity(&mem.source_client, true);
            let _ = events_tx.send(StreamEvent {
                kind: "memory_created".into(),
                timestamp: Utc::now().to_rfc3339(),
                payload: serde_json::to_value(&mem).unwrap_or_default(),
            });
            json!({ "saved": true, "memory": mem })
        }
        "memory_update" => {
            let id = args
                .get("id")
                .and_then(|v| v.as_str())
                .ok_or((-32602, "Missing id".to_string()))?;
            let patch = UpdateMemoryInput {
                status: args
                    .get("status")
                    .and_then(|v| v.as_str())
                    .map(ToOwned::to_owned),
                title: args
                    .get("title")
                    .and_then(|v| v.as_str())
                    .map(ToOwned::to_owned),
                summary: args
                    .get("summary")
                    .and_then(|v| v.as_str())
                    .map(ToOwned::to_owned),
                content: args
                    .get("content")
                    .and_then(|v| v.as_str())
                    .map(ToOwned::to_owned),
                files: None,
                tags: None,
                superseded_by: args
                    .get("superseded_by")
                    .and_then(|v| v.as_str())
                    .map(ToOwned::to_owned),
                dismiss_correction_by: args
                    .get("dismiss_correction_by")
                    .and_then(|v| v.as_str())
                    .map(ToOwned::to_owned),
            };
            let needs_reembed =
                patch.title.is_some() || patch.summary.is_some() || patch.content.is_some();
            let updated = db
                .update_memory(id, patch)
                .map_err(|e| (-32603, e.to_string()))?;
            if let Some(ref mem) = updated {
                if needs_reembed {
                    let allow_ext = !db.is_project_local_only(mem.project_id.as_deref());
                    let text = crate::embed::memory_embed_text(
                        (mem.scope != "global")
                            .then_some(mem.project_name.as_deref())
                            .flatten(),
                        &mem.title,
                        &mem.summary,
                        &mem.content,
                        &mem.tags,
                        &mem.files,
                    );
                    if let Some(vec) = embedder
                        .embed_for_index(&text, &settings, Some(db), allow_ext)
                        .await
                    {
                        let _ = db.set_memory_embedding_for_model(&mem.id, &vec);
                    }
                }
                let _ = events_tx.send(StreamEvent {
                    kind: "memory_updated".into(),
                    timestamp: Utc::now().to_rfc3339(),
                    payload: serde_json::to_value(mem).unwrap_or_default(),
                });
                json!({ "updated": true, "memory": mem })
            } else {
                json!({ "updated": false, "error": "Memory not found" })
            }
        }
        other => return Err((-32601, format!("Unknown tool: {other}"))),
    };

    let text = serde_json::to_string(&payload).unwrap_or_else(|_| "{}".into());
    Ok(json!({
        "content": [{ "type": "text", "text": text }],
        "isError": false
    }))
}

fn attach_profile(mut payload: Value, profile: Option<String>) -> Value {
    if let (Some(p), Some(obj)) = (profile, payload.as_object_mut()) {
        obj.insert("profile".into(), json!(p));
    }
    payload
}

fn compact_search_hit(h: &crate::models::MemoryHit, now: &chrono::DateTime<Local>) -> Value {
    let summary = if h.summary.chars().count() > 180 {
        let mut s: String = h.summary.chars().take(180).collect();
        s.push_str("...");
        s
    } else {
        h.summary.clone()
    };
    let mut obj = serde_json::Map::new();
    obj.insert("id".into(), json!(h.id));
    obj.insert("title".into(), json!(h.title));
    obj.insert("summary".into(), json!(summary));
    obj.insert("type".into(), json!(h.memory_type));
    obj.insert("client".into(), json!(h.source_client));
    if let Some(ref project) = h.project_name {
        obj.insert("project".into(), json!(project));
    }
    if h.scope != "project" {
        obj.insert("scope".into(), json!(h.scope));
    }
    if h.status != "active" {
        obj.insert("status".into(), json!(h.status));
    }
    if let Some(ref stale_at) = h.stale_at {
        obj.insert("stale_at".into(), json!(stale_at));
    }
    if let Some(ref stale_reason) = h.stale_reason {
        obj.insert("stale_reason".into(), json!(stale_reason));
    }
    if !h.corrections.is_empty() {
        obj.insert(
            "possibly_outdated".into(),
            h.corrections
                .iter()
                .map(|c| json!({ "quote": c.quote, "now": c.now, "by": c.by_memory_id }))
                .collect(),
        );
    }
    obj.insert(
        "updated".into(),
        memory_when(&h.updated_at, now, "this search").into(),
    );
    obj.insert(
        "score".into(),
        json!((h.score * 10_000.0).round() / 10_000.0),
    );
    Value::Object(obj)
}

fn resolve_optional_project(db: &MemoryDb, raw: Option<&str>) -> Option<String> {
    let val = raw?.trim();
    if val.is_empty() {
        return None;
    }
    if val.starts_with("proj_") {
        return Some(val.to_string());
    }
    let path = Path::new(val);
    if path.exists() || val.contains('/') || val.contains('\\') {
        let ident = resolve_project(path);
        let _ = db.upsert_project(&ident);
        return Some(ident.id);
    }
    // Match by project name if known
    if let Ok(projects) = db.list_projects()
        && let Some(found) = projects
            .into_iter()
            .find(|p| p.name.eq_ignore_ascii_case(val))
    {
        return Some(found.id);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn test_env() -> (
        MemoryDb,
        tempfile::TempDir,
        Embedder,
        broadcast::Sender<StreamEvent>,
    ) {
        let db = MemoryDb::open_in_memory().unwrap();
        let mut s = db.get_settings().unwrap();
        s.embedding_mode = "fts_only".into();
        db.save_settings(&s).unwrap();
        let tmp = tempdir().unwrap();
        let embedder = Embedder::new(tmp.path().to_path_buf());
        let (tx, _rx) = broadcast::channel(16);
        (db, tmp, embedder, tx)
    }

    fn tool_payload(resp: &Value) -> Value {
        assert_eq!(resp["result"]["isError"], json!(false), "{resp}");
        let text = resp["result"]["content"][0]["text"].as_str().unwrap();
        serde_json::from_str(text).unwrap()
    }

    #[tokio::test]
    async fn mcp_tools_list_declares_all_five_tools_and_annotations() {
        let (db, _tmp, embedder, tx) = test_env();

        let list = handle_rpc(
            json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}),
            &db,
            &embedder,
            &tx,
            None,
        )
        .await
        .unwrap();
        let tools = list["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 5);

        let expected = [
            ("memory_search", true, false, true, false),
            ("memory_get", true, false, true, false),
            ("memory_timeline", true, false, true, false),
            ("memory_save", false, false, false, false),
            ("memory_update", false, true, true, false),
        ];

        for (name, read_only, destructive, idempotent, open_world) in expected {
            let tool = tools
                .iter()
                .find(|t| t["name"].as_str() == Some(name))
                .unwrap_or_else(|| panic!("missing tool {name} in tools/list"));
            let ann = tool["annotations"]
                .as_object()
                .unwrap_or_else(|| panic!("missing annotations object for {name}"));
            assert_eq!(
                ann.get("readOnlyHint").and_then(Value::as_bool),
                Some(read_only),
                "{name}.readOnlyHint"
            );
            assert_eq!(
                ann.get("destructiveHint").and_then(Value::as_bool),
                Some(destructive),
                "{name}.destructiveHint"
            );
            assert_eq!(
                ann.get("idempotentHint").and_then(Value::as_bool),
                Some(idempotent),
                "{name}.idempotentHint"
            );
            assert_eq!(
                ann.get("openWorldHint").and_then(Value::as_bool),
                Some(open_world),
                "{name}.openWorldHint"
            );
        }
    }

    #[tokio::test]
    async fn mcp_initialize_and_all_five_tools_work() {
        let (db, _tmp, embedder, tx) = test_env();

        let init = handle_rpc(
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"clientInfo":{"name":"codex"}}}),
            &db,
            &embedder,
            &tx,
            None,
        )
        .await
        .unwrap();
        assert_eq!(init["result"]["serverInfo"]["name"], "0x1-ai-memory");

        // 1. memory_save (save three memories to exercise search, get, timeline, and update)
        let mut saved_ids = Vec::new();
        for (idx, (title, summary, content)) in [
            (
                "Use Rust Axum daemon",
                "Chose single Rust binary over Node+Python",
                "Fast ~3ms hooks and 20MB RAM",
            ),
            (
                "Store memories in SQLite",
                "Hybrid FTS5 + sqlite-vec local database",
                "Zero external services required for local search",
            ),
            (
                "Expose compact MCP surface",
                "Five progressive-disclosure tools over stdio and HTTP",
                "Includes search, get, timeline, save, and update",
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let save = handle_rpc(
                json!({
                    "jsonrpc": "2.0",
                    "id": idx + 2,
                    "method": "tools/call",
                    "params": {
                        "name": "memory_save",
                        "arguments": {
                            "title": title,
                            "summary": summary,
                            "content": content,
                            "type": "architecture",
                            "scope": "global",
                            "files": ["src/mcp.rs"],
                            "tags": ["mcp", "rust"],
                            "client": "claude-code"
                        }
                    }
                }),
                &db,
                &embedder,
                &tx,
                None,
            )
            .await
            .unwrap();
            let payload = tool_payload(&save);
            assert_eq!(payload["saved"], json!(true));
            assert_eq!(payload["memory"]["title"], json!(title));
            saved_ids.push(payload["memory"]["id"].as_str().unwrap().to_string());
        }

        // 2. memory_search
        let search = handle_rpc(
            json!({
                "jsonrpc": "2.0",
                "id": 10,
                "method": "tools/call",
                "params": {
                    "name": "memory_search",
                    "arguments": { "query": "Axum daemon" }
                }
            }),
            &db,
            &embedder,
            &tx,
            None,
        )
        .await
        .unwrap();
        let search_payload = tool_payload(&search);
        assert_eq!(search_payload["count"], json!(1));
        assert_eq!(search_payload["results"][0]["id"], json!(saved_ids[0]));

        // 3. memory_get
        let get = handle_rpc(
            json!({
                "jsonrpc": "2.0",
                "id": 11,
                "method": "tools/call",
                "params": {
                    "name": "memory_get",
                    "arguments": { "ids": [saved_ids[0], saved_ids[2]] }
                }
            }),
            &db,
            &embedder,
            &tx,
            None,
        )
        .await
        .unwrap();
        let get_payload = tool_payload(&get);
        assert_eq!(get_payload["count"], json!(2));
        let fetched = get_payload["memories"].as_array().unwrap();
        assert!(fetched.iter().any(|m| {
            m["id"] == json!(saved_ids[0])
                && m["content"] == json!("Fast ~3ms hooks and 20MB RAM")
                && m["files"] == json!(["src/mcp.rs"])
                && m["tags"] == json!(["mcp", "rust"])
        }));

        // 4. memory_timeline
        let timeline = handle_rpc(
            json!({
                "jsonrpc": "2.0",
                "id": 12,
                "method": "tools/call",
                "params": {
                    "name": "memory_timeline",
                    "arguments": {
                        "memory_id": saved_ids[1],
                        "before": 2,
                        "after": 2
                    }
                }
            }),
            &db,
            &embedder,
            &tx,
            None,
        )
        .await
        .unwrap();
        let timeline_payload = tool_payload(&timeline);
        assert_eq!(timeline_payload["count"], json!(3));
        let timeline_ids: Vec<&str> = timeline_payload["timeline"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|m| m["id"].as_str())
            .collect();
        assert!(timeline_ids.contains(&saved_ids[0].as_str()));
        assert!(timeline_ids.contains(&saved_ids[1].as_str()));
        assert!(timeline_ids.contains(&saved_ids[2].as_str()));

        // 5. memory_update (edit + pin, verify idempotency and missing-ID handling)
        let update_args = json!({
            "id": saved_ids[0],
            "title": "Use Rust Axum local daemon",
            "status": "pinned"
        });
        let update = handle_rpc(
            json!({
                "jsonrpc": "2.0",
                "id": 13,
                "method": "tools/call",
                "params": { "name": "memory_update", "arguments": update_args }
            }),
            &db,
            &embedder,
            &tx,
            None,
        )
        .await
        .unwrap();
        let update_payload = tool_payload(&update);
        assert_eq!(update_payload["updated"], json!(true));
        assert_eq!(
            update_payload["memory"]["title"],
            json!("Use Rust Axum local daemon")
        );
        assert_eq!(update_payload["memory"]["status"], json!("pinned"));

        let update_repeat = handle_rpc(
            json!({
                "jsonrpc": "2.0",
                "id": 14,
                "method": "tools/call",
                "params": { "name": "memory_update", "arguments": update_args }
            }),
            &db,
            &embedder,
            &tx,
            None,
        )
        .await
        .unwrap();
        let repeat_payload = tool_payload(&update_repeat);
        assert_eq!(repeat_payload["updated"], json!(true));
        assert_eq!(
            repeat_payload["memory"]["title"],
            update_payload["memory"]["title"]
        );
        assert_eq!(
            repeat_payload["memory"]["status"],
            update_payload["memory"]["status"]
        );

        let missing = handle_rpc(
            json!({
                "jsonrpc": "2.0",
                "id": 15,
                "method": "tools/call",
                "params": {
                    "name": "memory_update",
                    "arguments": { "id": "mem_nonexistent", "status": "archived" }
                }
            }),
            &db,
            &embedder,
            &tx,
            None,
        )
        .await
        .unwrap();
        let missing_payload = tool_payload(&missing);
        assert_eq!(missing_payload["updated"], json!(false));
    }

    fn make_mcp_workspace_tree() -> (
        tempfile::TempDir,
        std::path::PathBuf,
        std::path::PathBuf,
        std::path::PathBuf,
        std::path::PathBuf,
    ) {
        let tmp = tempfile::tempdir().unwrap();
        let work = tmp.path().join("work");
        let child_a = work.join("app-ui");
        let paused_b = work.join("paused-app");
        let other = tmp.path().join("other-repo");
        std::fs::create_dir_all(&child_a).unwrap();
        std::fs::create_dir_all(&paused_b).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        (tmp, work, child_a, paused_b, other)
    }

    #[tokio::test]
    async fn mcp_memory_search_is_compact_and_expands_parent_project() {
        let (db, _tmp, embedder, tx) = test_env();
        let (_ws_tmp, work_dir, child_a, paused_b, other_dir) = make_mcp_workspace_tree();

        let work_proj = resolve_project(&work_dir);
        let child_proj = resolve_project(&child_a);
        let paused_proj = resolve_project(&paused_b);
        let other_proj = resolve_project(&other_dir);
        for p in [&work_proj, &child_proj, &paused_proj, &other_proj] {
            db.upsert_project(p).unwrap();
        }
        db.set_project_privacy(&paused_proj.id, "paused").unwrap();

        for i in 0..8 {
            let summary = if i == 0 {
                format!("Port-forward config 0 for dev-box {}", "detail ".repeat(30))
            } else {
                format!("Port-forward config {i} for dev-box")
            };
            handle_rpc(
                json!({
                    "jsonrpc": "2.0",
                    "id": i + 1,
                    "method": "tools/call",
                    "params": {
                        "name": "memory_save",
                        "arguments": {
                            "title": format!("Tunnel access rule {i}"),
                            "summary": summary,
                            "content": format!("alice and bob tunnel access detail {i}"),
                            "type": "architecture",
                            "scope": "project",
                            "project": child_a.to_string_lossy(),
                            "tags": ["ssh", "tunnel"],
                            "files": ["sshd.conf"],
                            "client": "antigravity"
                        }
                    }
                }),
                &db,
                &embedder,
                &tx,
                None,
            )
            .await
            .unwrap();
        }
        db.create_memory(
            NewMemoryInput {
                scope: Some("project".into()),
                project_id: Some(paused_proj.id),
                session_id: None,
                source_client: Some("codex".into()),
                memory_type: "architecture".into(),
                title: "Paused tunnel access".into(),
                summary: "Should be excluded".into(),
                content: "tunnel access paused".into(),
                files: None,
                tags: None,
                status: Some("active".into()),
                supersedes_id: None,
            },
            None,
        )
        .unwrap();
        db.create_memory(
            NewMemoryInput {
                scope: Some("project".into()),
                project_id: Some(other_proj.id),
                session_id: None,
                source_client: Some("codex".into()),
                memory_type: "architecture".into(),
                title: "Other repo tunnel access".into(),
                summary: "Should be excluded".into(),
                content: "tunnel access other".into(),
                files: None,
                tags: None,
                status: Some("active".into()),
                supersedes_id: None,
            },
            None,
        )
        .unwrap();

        let search = handle_rpc(
            json!({
                "jsonrpc": "2.0",
                "id": 99,
                "method": "tools/call",
                "params": {
                    "name": "memory_search",
                    "arguments": {
                        "query": "tunnel access",
                        "project": work_dir.to_string_lossy(),
                        "limit": 8
                    }
                }
            }),
            &db,
            &embedder,
            &tx,
            None,
        )
        .await
        .unwrap();
        let raw_text = search["result"]["content"][0]["text"].as_str().unwrap();
        assert!(
            !raw_text.contains("\n  \""),
            "expected compact single-line JSON, got: {raw_text}"
        );
        assert!(
            raw_text.len() < 3600,
            "8 hits should stay < 3600 bytes, got {} bytes",
            raw_text.len()
        );

        let payload: Value = serde_json::from_str(raw_text).unwrap();
        assert_eq!(payload["count"], json!(8));
        let results = payload["results"].as_array().unwrap();
        let first = &results[0];
        assert_eq!(first["type"], json!("architecture"));
        assert_eq!(first["client"], json!("antigravity"));
        assert_eq!(first["project"], json!("app-ui"));
        assert!(first.get("scope").is_none(), "project scope omitted");
        assert!(first.get("status").is_none(), "active status omitted");
        assert!(
            first.get("tags").is_none(),
            "tags omitted from search index"
        );
        assert!(
            first.get("files").is_none(),
            "files omitted from search index"
        );
        assert!(first.get("project_id").is_none());
        assert!(first.get("session_id").is_none());
        assert!(first.get("recall_count").is_none());
        assert!(first.get("last_recalled_at").is_none());
        assert!(first.get("last_recalled_clients").is_none());
        assert!(first.get("updated_at").is_none());
        assert!(first.get("superseded_by").is_none());

        let long_item = results
            .iter()
            .find(|r| r["title"] == json!("Tunnel access rule 0"))
            .expect("rule 0 present");
        let long_sum = long_item["summary"].as_str().unwrap();
        assert!(long_sum.ends_with("..."), "{long_sum}");
        assert!(long_sum.chars().count() <= 183, "{long_sum}");

        for item in results {
            assert_eq!(item["project"], json!("app-ui"));
        }
    }
}
