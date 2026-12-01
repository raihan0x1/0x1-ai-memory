use super::config_io::{
    ensure_object, evaluate_port_status, extract_hook_port, extract_url_port, port_mismatch_note,
    read_json, read_json_or_empty, write_json,
};
use super::{ClientAdapter, ConnectionPreview, ConnectorManager};
use crate::db::ClientHeartbeatMap;
use crate::models::ClientConnection;
use anyhow::Result;
use serde_json::json;

pub(super) struct ClaudeAdapter;

impl ClientAdapter for ClaudeAdapter {
    fn id(&self) -> &'static str {
        "claude-code"
    }

    fn inspect(&self, ctx: &ConnectorManager, hb: &ClientHeartbeatMap) -> ClientConnection {
        let claude_json = ctx.home_dir.join(".claude.json");
        let settings_json = ctx.home_dir.join(".claude/settings.json");
        let detected = ctx.home_dir.join(".claude").exists() || claude_json.exists();

        let mcp_entry = read_json(&claude_json)
            .ok()
            .and_then(|v| v.get("mcpServers")?.get("0x1-memory").cloned());
        let mcp_ok = mcp_entry.is_some();
        let mcp_port = mcp_entry
            .as_ref()
            .and_then(|v| v.get("url")?.as_str())
            .and_then(extract_url_port);
        let settings_raw = std::fs::read_to_string(&settings_json).unwrap_or_default();
        let hooks_ok = settings_raw.contains("hook claude");
        let hook_port = extract_hook_port(&settings_raw, "hook claude");

        let present = mcp_ok && hooks_ok;
        let port_status = evaluate_port_status(ctx.port, mcp_port, hook_port);
        let configured_port = port_status.configured_port;
        let port_mismatch = port_status.mismatch;
        let connected = present && !port_mismatch;

        let (last_hb, last_ev, backup) =
            hb.get("claude-code").cloned().unwrap_or((None, None, None));

        ClientConnection {
            client_id: "claude-code".into(),
            display_name: "Claude Code".into(),
            detected,
            connected,
            configured_port,
            port_mismatch,
            needs_manual_step: false,
            manual_step_hint: None,
            config_paths: vec![
                claude_json.display().to_string(),
                settings_json.display().to_string(),
            ],
            config_backup_path: backup,
            last_heartbeat_at: last_hb,
            last_event_at: last_ev,
            status_note: if port_mismatch {
                port_mismatch_note(configured_port, ctx.port)
            } else if connected {
                "Streamable HTTP MCP + 6 lifecycle hooks active".into()
            } else if detected {
                "Detected locally — ready to connect with 1 click".into()
            } else {
                "~/.claude not found on this machine".into()
            },
        }
    }

    fn preview(&self, ctx: &ConnectorManager) -> ConnectionPreview {
        let bin = ctx.bin_str();
        let url = ctx.mcp_url();
        ConnectionPreview {
            client_id: "claude-code".into(),
            display_name: "Claude Code".into(),
            target_files: vec![
                ctx.home_dir.join(".claude.json").display().to_string(),
                ctx.home_dir
                    .join(".claude/settings.json")
                    .display()
                    .to_string(),
            ],
            summary: "Adds Streamable HTTP MCP server to ~/.claude.json and ultra-fast (<5ms) lifecycle hooks to ~/.claude/settings.json.".into(),
            diff_preview: format!(
                "+ ~/.claude.json -> mcpServers[\"0x1-memory\"] = {{ \"type\": \"http\", \"url\": \"{url}\" }}\n\
                 + ~/.claude/settings.json -> hooks[SessionStart, UserPromptSubmit, PostToolUse, PreCompact, Stop, SessionEnd]\n\
                   command: \"{bin} hook claude <Event>\""
            ),
            manual_step_hint: None,
        }
    }

    fn connect(&self, ctx: &ConnectorManager) -> Result<Option<String>> {
        let claude_json = ctx.home_dir.join(".claude.json");
        let settings_json = ctx.home_dir.join(".claude/settings.json");
        let backup = ctx.backup_file(&claude_json)?;
        let _ = ctx.backup_file(&settings_json)?;

        // 1. ~/.claude.json -> mcpServers["0x1-memory"]
        let mut cj = read_json_or_empty(&claude_json)?;
        ensure_object(&mut cj);
        let servers = cj
            .as_object_mut()
            .unwrap()
            .entry("mcpServers")
            .or_insert_with(|| json!({}));
        ensure_object(servers);
        servers.as_object_mut().unwrap().insert(
            "0x1-memory".into(),
            json!({
                "type": "http",
                "url": ctx.mcp_url()
            }),
        );
        write_json(&claude_json, &cj)?;

        // 2. ~/.claude/settings.json -> hooks
        let mut sj = read_json_or_empty(&settings_json)?;
        ensure_object(&mut sj);
        let hooks = sj
            .as_object_mut()
            .unwrap()
            .entry("hooks")
            .or_insert_with(|| json!({}));
        ensure_object(hooks);
        let hooks_map = hooks.as_object_mut().unwrap();

        let bin = ctx.bin_str();
        let events: [(&str, Option<&str>); 6] = [
            ("SessionStart", None),
            ("UserPromptSubmit", None),
            ("PostToolUse", Some("Edit|Write|MultiEdit|Bash")),
            ("PreCompact", None),
            ("Stop", None),
            ("SessionEnd", None),
        ];

        for (ev, matcher) in events {
            let entry = hooks_map.entry(ev).or_insert_with(|| json!([]));
            if !entry.is_array() {
                *entry = json!([]);
            }
            let arr = entry.as_array_mut().unwrap();
            // Idempotent: strip any existing 0x1-memory entries first
            arr.retain(|item| {
                !item.to_string().contains("0x1-memory")
                    && !item.to_string().contains("hook claude")
            });
            let cmd = format!("\"{bin}\" hook claude {ev} --port {}", ctx.port);
            let mut group = json!({
                "hooks": [{
                    "type": "command",
                    "command": cmd,
                    "timeout": 10
                }]
            });
            if let Some(m) = matcher {
                group["matcher"] = json!(m);
            }
            arr.push(group);
        }
        write_json(&settings_json, &sj)?;
        Ok(backup)
    }

    fn disconnect(&self, ctx: &ConnectorManager) -> Result<()> {
        let claude_json = ctx.home_dir.join(".claude.json");
        if claude_json.exists() {
            let _ = ctx.backup_file(&claude_json)?;
            if let Ok(mut cj) = read_json(&claude_json) {
                if let Some(servers) = cj.get_mut("mcpServers").and_then(|v| v.as_object_mut()) {
                    servers.remove("0x1-memory");
                }
                write_json(&claude_json, &cj)?;
            }
        }
        let settings_json = ctx.home_dir.join(".claude/settings.json");
        if settings_json.exists() {
            let _ = ctx.backup_file(&settings_json)?;
            if let Ok(mut sj) = read_json(&settings_json) {
                if let Some(hooks) = sj.get_mut("hooks").and_then(|v| v.as_object_mut()) {
                    for (_k, v) in hooks.iter_mut() {
                        if let Some(arr) = v.as_array_mut() {
                            arr.retain(|item| {
                                !item.to_string().contains("0x1-memory")
                                    && !item.to_string().contains("hook claude")
                            });
                        }
                    }
                }
                write_json(&settings_json, &sj)?;
            }
        }
        Ok(())
    }
}
