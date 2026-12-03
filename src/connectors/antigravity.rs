use super::config_io::{
    evaluate_port_status, extract_hook_port, extract_url_port, port_mismatch_note, read_json,
    write_json,
};
use super::{ClientAdapter, ConnectionPreview, ConnectorManager};
use crate::config::write_atomic_file;
use crate::db::ClientHeartbeatMap;
use crate::models::ClientConnection;
use anyhow::Result;
use serde_json::json;
use std::path::Path;

pub(super) struct AntigravityAdapter;

impl ClientAdapter for AntigravityAdapter {
    fn id(&self) -> &'static str {
        "antigravity"
    }

    fn inspect(&self, ctx: &ConnectorManager, hb: &ClientHeartbeatMap) -> ClientConnection {
        let plugin_dir = ctx.home_dir.join(".gemini/config/plugins/0x1-memory");
        let detected = ctx.home_dir.join(".gemini").exists()
            || Path::new("/Applications/Antigravity.app").exists();
        let present = plugin_dir.join("plugin.json").exists()
            && plugin_dir.join("hooks.json").exists()
            && plugin_dir.join("mcp_config.json").exists();
        let mcp_port = read_json(&plugin_dir.join("mcp_config.json"))
            .ok()
            .and_then(|v| {
                v.get("mcpServers")?
                    .get("0x1-memory")?
                    .get("url")?
                    .as_str()
                    .map(str::to_string)
            })
            .as_deref()
            .and_then(extract_url_port);
        let hooks_raw = std::fs::read_to_string(plugin_dir.join("hooks.json")).unwrap_or_default();
        let hook_port = extract_hook_port(&hooks_raw, "hook antigravity");

        let (configured_port, port_mismatch) = {
            let status = evaluate_port_status(ctx.port, mcp_port, hook_port);
            (status.configured_port, status.mismatch)
        };
        let connected = present && !port_mismatch;
        let (last_hb, last_ev, backup) =
            hb.get("antigravity").cloned().unwrap_or((None, None, None));

        ClientConnection {
            client_id: "antigravity".into(),
            display_name: "Antigravity".into(),
            detected,
            connected,
            configured_port,
            port_mismatch,
            needs_manual_step: false,
            manual_step_hint: None,
            config_paths: vec![plugin_dir.display().to_string()],
            config_backup_path: backup,
            last_heartbeat_at: last_hb,
            last_event_at: last_ev,
            status_note: if port_mismatch {
                port_mismatch_note(configured_port, ctx.port)
            } else if connected {
                "Atomic plugin installed (Streamable HTTP MCP + root hooks.json + rules/AGENTS.md)"
                    .into()
            } else if detected {
                "Detected locally — installs as a clean, removable plugin".into()
            } else {
                "~/.gemini not found on this machine".into()
            },
        }
    }

    fn preview(&self, ctx: &ConnectorManager) -> ConnectionPreview {
        let bin = ctx.bin_str();
        let url = ctx.mcp_url();
        ConnectionPreview {
            client_id: "antigravity".into(),
            display_name: "Antigravity".into(),
            target_files: vec![ctx
                .home_dir
                .join(".gemini/config/plugins/0x1-memory/")
                .display()
                .to_string()],
            summary: "Installs a single atomic Antigravity plugin bundling Streamable HTTP MCP, root hooks.json (camelCase injectSteps + PreInvocation dedup), and concise AGENTS.md rules.".into(),
            diff_preview: format!(
                "+ ~/.gemini/config/plugins/0x1-memory/plugin.json\n\
                 + ~/.gemini/config/plugins/0x1-memory/mcp_config.json (url: \"{url}\")\n\
                 + ~/.gemini/config/plugins/0x1-memory/hooks.json (command: \"{bin} hook antigravity\")\n\
                 + ~/.gemini/config/plugins/0x1-memory/rules/AGENTS.md"
            ),
            manual_step_hint: Some(
                "Restart or reload Antigravity session so the new 0x1-memory plugin hooks & MCP tools activate.".into(),
            ),
        }
    }

    fn connect(&self, ctx: &ConnectorManager) -> Result<Option<String>> {
        let plugin_dir = ctx.home_dir.join(".gemini/config/plugins/0x1-memory");
        let backup = ctx.backup_file(&plugin_dir.join("hooks.json"))?;
        let _ = ctx.backup_file(&plugin_dir.join("mcp_config.json"))?;
        std::fs::create_dir_all(plugin_dir.join("rules"))?;
        let bin = ctx.bin_str();
        let cmd = format!("\"{bin}\" hook antigravity --port {}", ctx.port);

        write_json(
            &plugin_dir.join("plugin.json"),
            &json!({
                "name": "0x1-memory",
                "version": env!("CARGO_PKG_VERSION"),
                "description": "Cross-agent local-first AI memory (shared with Claude Code and Codex)"
            }),
        )?;

        write_json(
            &plugin_dir.join("mcp_config.json"),
            &json!({
                "mcpServers": {
                    "0x1-memory": {
                        "url": ctx.mcp_url()
                    }
                }
            }),
        )?;

        // Verified Antigravity native schema: flat arrays for SessionStart/PreInvocation/Stop,
        // grouped {matcher, hooks} for PostToolUse.
        write_json(
            &plugin_dir.join("hooks.json"),
            &json!({
                "0x1-memory": {
                    "SessionStart": [
                        { "type": "command", "command": cmd, "timeout": 10 }
                    ],
                    "PreInvocation": [
                        { "type": "command", "command": cmd, "timeout": 10 }
                    ],
                    "PostToolUse": [
                        {
                            "matcher": "run_command|write_file|edit_file",
                            "hooks": [
                                { "type": "command", "command": cmd, "timeout": 10 }
                            ]
                        }
                    ],
                    "Stop": [
                        { "type": "command", "command": cmd, "timeout": 15 }
                    ]
                }
            }),
        )?;

        write_atomic_file(
            &plugin_dir.join("rules/AGENTS.md"),
            "# 0x1-ai-memory\n\n\
             You have shared cross-agent memory via the `0x1-memory` MCP server (shared with Claude Code and Codex).\n\
             - Use `memory_search` to check user preferences/workflow conventions (`type=\"preference\"`), prior architectural decisions, or bugfixes before acting.\n\
             - Use `memory_get([ids])` to load full details for IDs mentioned in the SessionStart briefing.\n\
             - Use `memory_save` when the user states a durable preference or makes a key architectural decision.\n",
        )?;

        Ok(backup.or_else(|| Some(plugin_dir.display().to_string())))
    }

    fn disconnect(&self, ctx: &ConnectorManager) -> Result<()> {
        let plugin_dir = ctx.home_dir.join(".gemini/config/plugins/0x1-memory");
        if plugin_dir.exists() {
            std::fs::remove_dir_all(&plugin_dir)?;
        }
        Ok(())
    }
}
