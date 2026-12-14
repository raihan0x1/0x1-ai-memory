use super::config_io::{
    evaluate_port_status, extract_url_port, has_opencode_binary, parse_jsonc, port_mismatch_note,
    remove_opencode_mcp_jsonc, upsert_opencode_mcp_jsonc,
};
use super::{ClientAdapter, ConnectionPreview, ConnectorManager};
use crate::config::write_atomic_file;
use crate::db::ClientHeartbeatMap;
use crate::models::ClientConnection;
use anyhow::{Context, Result};
use serde_json::json;
use std::path::PathBuf;

pub(super) struct OpenCodeAdapter;

fn opencode_config_path(ctx: &ConnectorManager) -> PathBuf {
    let jsonc = ctx.home_dir.join(".config/opencode/opencode.jsonc");
    let json = ctx.home_dir.join(".config/opencode/opencode.json");
    if jsonc.exists() || !json.exists() {
        jsonc
    } else {
        json
    }
}

impl ClientAdapter for OpenCodeAdapter {
    fn id(&self) -> &'static str {
        "opencode"
    }

    fn inspect(&self, ctx: &ConnectorManager, hb: &ClientHeartbeatMap) -> ClientConnection {
        let config_path = opencode_config_path(ctx);
        let plugin_path = ctx.home_dir.join(".config/opencode/plugins/0x1-memory.js");
        let is_real_home = dirs::home_dir().as_ref() == Some(&ctx.home_dir);
        let detected = ctx.home_dir.join(".config/opencode").exists()
            || ctx.home_dir.join(".local/share/opencode").exists()
            || (is_real_home && has_opencode_binary());

        let mcp_entry = std::fs::read_to_string(&config_path)
            .ok()
            .and_then(|raw| parse_jsonc(&raw).ok())
            .and_then(|v| v.get("mcp")?.get("0x1-memory").cloned());
        let mcp_enabled = mcp_entry
            .as_ref()
            .and_then(|v| v.get("enabled").and_then(|b| b.as_bool()))
            .unwrap_or(true);
        let mcp_ok = mcp_entry.is_some() && mcp_enabled;
        let mcp_port = mcp_entry
            .as_ref()
            .and_then(|v| v.get("url")?.as_str())
            .and_then(extract_url_port);

        let plugin_raw = std::fs::read_to_string(&plugin_path).unwrap_or_default();
        let plugin_ok = plugin_raw.contains("/v1/hooks/opencode");
        let hook_port = plugin_raw
            .contains("/v1/hooks/opencode")
            .then(|| extract_url_port(&plugin_raw))
            .flatten();

        let present = mcp_ok && plugin_ok;
        let port_status = evaluate_port_status(ctx.port, mcp_port, hook_port);
        let configured_port = port_status.configured_port;
        let port_mismatch = port_status.mismatch;
        let connected = present && !port_mismatch;
        let (last_hb, last_ev, backup) = hb.get("opencode").cloned().unwrap_or((None, None, None));

        ClientConnection {
            client_id: "opencode".into(),
            display_name: "OpenCode".into(),
            detected,
            connected,
            configured_port,
            port_mismatch,
            needs_manual_step: false,
            manual_step_hint: None,
            config_paths: vec![
                config_path.display().to_string(),
                plugin_path.display().to_string(),
            ],
            config_backup_path: backup,
            last_heartbeat_at: last_hb,
            last_event_at: last_ev,
            status_note: if port_mismatch {
                port_mismatch_note(configured_port, ctx.port)
            } else if connected {
                "Streamable HTTP MCP + native plugin hooks active (standalone & Orca)".into()
            } else if mcp_ok && !plugin_ok {
                "MCP registered, but OpenCode plugin not installed yet — click Connect to add auto hooks".into()
            } else if detected {
                "Detected locally — adds mcp[\"0x1-memory\"] + stateless lifecycle plugin".into()
            } else {
                "~/.config/opencode not found on this machine".into()
            },
        }
    }

    fn preview(&self, ctx: &ConnectorManager) -> ConnectionPreview {
        let url = ctx.mcp_url();
        let config_path = opencode_config_path(ctx);
        let plugin_path = ctx.home_dir.join(".config/opencode/plugins/0x1-memory.js");
        ConnectionPreview {
            client_id: "opencode".into(),
            display_name: "OpenCode".into(),
            target_files: vec![
                config_path.display().to_string(),
                plugin_path.display().to_string(),
            ],
            summary: "Adds remote Streamable HTTP MCP entry to ~/.config/opencode/opencode.jsonc (preserving JSONC comments) and installs a stateless fail-open plugin in ~/.config/opencode/plugins/0x1-memory.js.".into(),
            diff_preview: format!(
                "+ {} -> mcp[\"0x1-memory\"] = {{ \"type\": \"remote\", \"url\": \"{url}\", \"enabled\": true }}\n\
                 + ~/.config/opencode/plugins/0x1-memory.js -> SessionStart, UserPromptSubmit, PostToolUse, Stop, PreCompact, SessionEnd -> http://127.0.0.1:{}/v1/hooks/opencode",
                config_path.display(),
                ctx.port
            ),
            manual_step_hint: Some(
                "Restart OpenCode if already running so it loads the updated MCP entry and 0x1-memory plugin.".into(),
            ),
        }
    }

    fn connect(&self, ctx: &ConnectorManager) -> Result<Option<String>> {
        let config_path = opencode_config_path(ctx);
        let plugin_path = ctx.home_dir.join(".config/opencode/plugins/0x1-memory.js");

        let existing = if config_path.exists() {
            std::fs::read_to_string(&config_path)?
        } else {
            String::new()
        };
        let entry = json!({
            "type": "remote",
            "url": ctx.mcp_url(),
            "enabled": true,
        });
        let updated_config = upsert_opencode_mcp_jsonc(&existing, &entry).with_context(|| {
            format!(
                "Refusing to overwrite invalid JSONC in {} (fix syntax first)",
                config_path.display()
            )
        })?;
        parse_jsonc(&updated_config)?;

        let backup = ctx.backup_file(&config_path)?;
        let _ = ctx.backup_file(&plugin_path)?;

        if let Some(parent) = config_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        if let Some(parent) = plugin_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        write_atomic_file(&config_path, &updated_config)?;
        write_atomic_file(&plugin_path, &opencode_plugin_script(ctx.port))?;
        Ok(backup)
    }

    fn disconnect(&self, ctx: &ConnectorManager) -> Result<()> {
        let config_path = opencode_config_path(ctx);
        if config_path.exists() {
            let _ = ctx.backup_file(&config_path)?;
            if let Ok(raw) = std::fs::read_to_string(&config_path)
                && let Ok(updated) = remove_opencode_mcp_jsonc(&raw)
                && updated != raw
            {
                write_atomic_file(&config_path, &updated)?;
            }
        }
        let plugin_path = ctx.home_dir.join(".config/opencode/plugins/0x1-memory.js");
        if plugin_path.exists() {
            let _ = ctx.backup_file(&plugin_path)?;
            std::fs::remove_file(&plugin_path)?;
        }
        Ok(())
    }
}

pub(super) fn opencode_plugin_script(port: u16) -> String {
    format!(
        r#"// Managed by 0x1-memory (port: {port}). Re-run `0x1-memory setup --client opencode` to update.
const HOOK_URL = "http://127.0.0.1:{port}/v1/hooks/opencode";
const SKIP_TOOLS = new Set(["read", "glob", "grep", "list", "todoread", "question"]);

function detectHost() {{
  if (process.env.T3CODE_THREAD_ID || process.env.CLAUDE_CODE_ENTRYPOINT === "t3-code") return "t3-code";
  if (process.env.ORCA_PANE_KEY || process.env.ORCA_AGENT_HOOK_ENDPOINT || process.env.CLAUDE_CODE_ENTRYPOINT === "orca") return "orca";
  if (process.env.CLAUDE_CODE_ENTRYPOINT === "cli") return "terminal";
  return undefined;
}}

function setBounded(map, key, val, limit = 64) {{
  if (!key) return;
  if (map.size >= limit && !map.has(key)) {{
    const first = map.keys().next().value;
    if (first !== undefined) map.delete(first);
  }}
  map.set(key, val);
}}

async function postHook(payload) {{
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), 1500);
  if (timer.unref) timer.unref();
  try {{
    const res = await fetch(HOOK_URL, {{
      method: "POST",
      headers: {{ "content-type": "application/json" }},
      body: JSON.stringify(payload),
      signal: controller.signal,
    }});
    if (!res.ok) return {{}};
    return await res.json().catch(() => ({{}}));
  }} catch {{
    return {{}};
  }} finally {{
    clearTimeout(timer);
  }}
}}

function extractTextParts(parts) {{
  if (!Array.isArray(parts)) return "";
  return parts
    .filter((p) => p && p.type === "text" && !p.synthetic && typeof p.text === "string" && p.text.trim())
    .map((p) => p.text.trim())
    .join("\n");
}}

function shouldSkipTool(name) {{
  if (!name) return true;
  const lower = String(name).toLowerCase();
  if (SKIP_TOOLS.has(lower)) return true;
  return (
    lower.includes("0x1-memory") ||
    lower.includes("0x1_memory") ||
    lower.includes("memory_search") ||
    lower.includes("memory_get") ||
    lower.includes("memory_save") ||
    lower.includes("memory_update") ||
    lower.includes("memory_timeline")
  );
}}

const ox1MemoryPlugin = async (ctx) => {{
  const cwd = ctx?.directory || ctx?.worktree || process.cwd();
  const worktree = ctx?.worktree || undefined;
  const host = detectHost();
  const sessionState = new Map();
  const messageRoles = new Map();
  const lastAssistant = new Map();
  let partSeq = 0;

  const getState = (sid) => {{
    let st = sessionState.get(sid);
    if (!st) {{
      st = {{ pendingUsage: new Map(), flushedUsage: new Set() }};
      setBounded(sessionState, sid, st, 64);
    }}
    return st;
  }};

  const recordAssistantUsage = (info) => {{
    if (!info || info.role !== "assistant" || !info.tokens || !info.id) return;
    const sid = info.sessionID;
    if (!sid) return;
    const st = getState(sid);
    if (st.flushedUsage.has(info.id)) return;
    const t = info.tokens;
    const input = Number(t.input ?? 0) || 0;
    const output = Number(t.output ?? 0) || 0;
    const reasoning = Number(t.reasoning ?? 0) || 0;
    const cacheRead = Number(t.cache?.read ?? 0) || 0;
    const cacheWrite = Number(t.cache?.write ?? 0) || 0;
    if (input <= 0 && output <= 0 && reasoning <= 0 && cacheRead <= 0 && cacheWrite <= 0) return;
    const entry = {{
      input_tokens: input,
      output_tokens: output,
      reasoning_tokens: reasoning,
      cache_read_tokens: cacheRead,
      cache_creation_tokens: cacheWrite,
    }};
    if (typeof info.cost === "number" && Number.isFinite(info.cost) && info.cost >= 0) {{
      entry.cost_usd = info.cost;
    }}
    if (typeof info.modelID === "string" && info.modelID.trim()) {{
      entry.model = info.modelID.trim();
    }}
    setBounded(st.pendingUsage, info.id, entry, 64);
  }};

  const drainUsageTurns = (st) => {{
    if (!st?.pendingUsage || st.pendingUsage.size === 0) return [];
    const out = [];
    for (const [msgId, entry] of st.pendingUsage.entries()) {{
      out.push(entry);
      if (st.flushedUsage.size >= 128) {{
        const oldest = st.flushedUsage.values().next().value;
        if (oldest !== undefined) st.flushedUsage.delete(oldest);
      }}
      st.flushedUsage.add(msgId);
    }}
    st.pendingUsage.clear();
    return out;
  }};

  const basePayload = (eventName, sessionID, extra = {{}}) => {{
    const body = {{
      hook_event_name: eventName,
      sessionID,
      cwd,
      ...extra,
    }};
    if (worktree) body.worktree = worktree;
    if (host) body.ox1_host = host;
    return body;
  }};

  const ensureSessionStart = async (sessionID) => {{
    if (!sessionID) return "";
    const st = getState(sessionID);
    if (st.briefing !== undefined) return st.briefing;
    if (!st.briefingPromise) {{
      st.briefingPromise = postHook(basePayload("SessionStart", sessionID)).then((data) => {{
        const ctxText = typeof data?.additionalContext === "string" ? data.additionalContext.trim() : "";
        st.briefing = ctxText;
        return ctxText;
      }});
    }}
    return st.briefingPromise;
  }};

  return {{
    "chat.message": async (input, output) => {{
      const sid = input?.sessionID;
      if (!sid) return;
      const st = getState(sid);
      st.idleSentForTurn = false;
      const prompt = extractTextParts(output?.parts);
      if (!prompt) return;
      const data = await postHook(basePayload("UserPromptSubmit", sid, {{ prompt }}));
      const recall =
        typeof data?.additionalContext === "string" && data.additionalContext.trim()
          ? data.additionalContext.trim()
          : "";
      // Attach per-turn recall as a synthetic tail part on the user message so
      // output.system stays immutable across turns and preserves prompt caches.
      if (recall && Array.isArray(output?.parts)) {{
        const messageID =
          output?.message?.id || input?.messageID || output.parts[0]?.messageID || "";
        output.parts.push({{
          id: `prt_ox1_${{Date.now().toString(36)}}_${{++partSeq}}`,
          sessionID: sid,
          messageID,
          type: "text",
          text: recall,
          synthetic: true,
        }});
      }}
    }},

    "experimental.chat.system.transform": async (input, output) => {{
      const sid = input?.sessionID;
      if (!sid || !Array.isArray(output?.system)) return;
      const briefing = await ensureSessionStart(sid);
      if (briefing) output.system.push(briefing);
    }},

    "tool.execute.after": async (input, output) => {{
      const sid = input?.sessionID;
      if (!sid || shouldSkipTool(input?.tool)) return;
      const st = getState(sid);
      st.idleSentForTurn = false;
      const err = output?.metadata?.error ?? null;
      await postHook(
        basePayload("PostToolUse", sid, {{
          tool_name: input.tool,
          tool_input: input.args ?? null,
          tool_output: typeof output?.output === "string" ? output.output : output?.output ?? null,
          error: err,
        }})
      );
    }},

    "experimental.session.compacting": async (input, output) => {{
      const sid = input?.sessionID;
      if (!sid) return;
      const data = await postHook(basePayload("PreCompact", sid));
      if (Array.isArray(output?.context) && typeof data?.additionalContext === "string" && data.additionalContext.trim()) {{
        output.context.push(data.additionalContext.trim());
      }}
    }},

    event: async ({{ event }}) => {{
      if (!event?.type) return;
      if (event.type === "message.updated") {{
        const info = event.properties?.info;
        setBounded(messageRoles, info?.id, info?.role, 128);
        recordAssistantUsage(info);
        return;
      }}
      if (event.type === "message.part.updated") {{
        const part = event.properties?.part;
        const sid = part?.sessionID ?? event.properties?.sessionID;
        if (
          sid &&
          part?.type === "text" &&
          !part.synthetic &&
          typeof part.text === "string" &&
          part.text.trim() &&
          messageRoles.get(part.messageID) === "assistant"
        ) {{
          setBounded(lastAssistant, sid, part.text, 64);
        }}
        return;
      }}
      if (event.type === "session.created") {{
        const sid = event.properties?.info?.id ?? event.properties?.sessionID;
        if (sid) await ensureSessionStart(sid);
        return;
      }}
      if (event.type === "session.status" && event.properties?.status?.type === "busy") {{
        const sid = event.properties?.sessionID;
        if (sid) getState(sid).idleSentForTurn = false;
        return;
      }}
      if (
        event.type === "session.idle" ||
        (event.type === "session.status" && event.properties?.status?.type === "idle") ||
        event.type === "session.error"
      ) {{
        const sid = event.properties?.sessionID ?? event.properties?.info?.sessionID;
        if (!sid) return;
        const st = getState(sid);
        if (st.idleSentForTurn) return;
        st.idleSentForTurn = true;
        const text = lastAssistant.get(sid);
        if (text) lastAssistant.delete(sid);
        const usageTurns = drainUsageTurns(st);
        const extra = {{}};
        if (text) extra.last_assistant_message = text;
        if (usageTurns.length > 0) extra.ox1_usage_turns = usageTurns;
        await postHook(basePayload("Stop", sid, extra));
        return;
      }}
      if (event.type === "session.deleted") {{
        const sid = event.properties?.info?.id ?? event.properties?.sessionID;
        if (!sid) return;
        const st = sessionState.get(sid);
        const usageTurns = drainUsageTurns(st);
        const extra = usageTurns.length > 0 ? {{ ox1_usage_turns: usageTurns }} : {{}};
        await postHook(basePayload("SessionEnd", sid, extra));
        sessionState.delete(sid);
        lastAssistant.delete(sid);
      }}
    }},
  }};
}};

export default process.env.ORCA_OPENCODE_PLUGIN_API === "v1"
  ? ox1MemoryPlugin
  : {{
      id: "0x1-memory",
      server: ox1MemoryPlugin,
    }};
"#
    )
}
