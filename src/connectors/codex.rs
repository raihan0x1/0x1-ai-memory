use super::config_io::{
    ensure_object, evaluate_port_status, extract_hook_port, extract_url_port, port_mismatch_note,
    read_json, read_json_or_empty, write_json,
};
use super::{ClientAdapter, ConnectionPreview, ConnectorManager};
use crate::config::write_atomic_file;
use crate::db::ClientHeartbeatMap;
use crate::models::ClientConnection;
use anyhow::{Context, Result};
use serde_json::json;
use toml_edit::{DocumentMut, Item, Table, value};

pub(super) struct CodexAdapter;

impl ClientAdapter for CodexAdapter {
    fn id(&self) -> &'static str {
        "codex"
    }

    fn inspect(&self, ctx: &ConnectorManager, hb: &ClientHeartbeatMap) -> ClientConnection {
        let config_toml = ctx.home_dir.join(".codex/config.toml");
        let hooks_json = ctx.home_dir.join(".codex/hooks.json");
        let detected = ctx.home_dir.join(".codex").exists();

        let toml_text = std::fs::read_to_string(&config_toml).unwrap_or_default();
        let mcp_ok = toml_text.contains("[mcp_servers.0x1_memory]");
        let mcp_port = toml_text
            .parse::<DocumentMut>()
            .ok()
            .and_then(|doc| {
                doc.get("mcp_servers")?
                    .get("0x1_memory")?
                    .get("url")?
                    .as_str()
                    .map(str::to_string)
            })
            .as_deref()
            .and_then(extract_url_port);
        let hooks_raw = std::fs::read_to_string(&hooks_json).unwrap_or_default();
        let hooks_ok = hooks_raw.contains("hook codex");
        let hook_port = extract_hook_port(&hooks_raw, "hook codex");

        let present = mcp_ok && hooks_ok;
        let port_status = evaluate_port_status(ctx.port, mcp_port, hook_port);
        let configured_port = port_status.configured_port;
        let port_mismatch = port_status.mismatch;
        let connected = present && !port_mismatch;
        let (last_hb, last_ev, backup) = hb.get("codex").cloned().unwrap_or((None, None, None));

        // Codex requires 1-time /hooks trust approval unless we've already observed live heartbeats
        let needs_manual = connected && last_ev.is_none();

        ClientConnection {
            client_id: "codex".into(),
            display_name: "Codex CLI & App".into(),
            detected,
            connected,
            configured_port,
            port_mismatch,
            needs_manual_step: needs_manual,
            manual_step_hint: if needs_manual {
                Some("Run `/hooks` once inside Codex CLI/App to trust the static 0x1-memory hook command (SHA-256 trust gate).".into())
            } else {
                None
            },
            config_paths: vec![
                config_toml.display().to_string(),
                hooks_json.display().to_string(),
            ],
            config_backup_path: backup,
            last_heartbeat_at: last_hb,
            last_event_at: last_ev,
            status_note: if port_mismatch {
                port_mismatch_note(configured_port, ctx.port)
            } else if connected {
                if needs_manual {
                    "Configured! Waiting for one-time `/hooks` approval in Codex.".into()
                } else {
                    "Streamable HTTP MCP + trusted hooks active (shared across Codex CLI & App)"
                        .into()
                }
            } else if detected {
                "Detected locally — ready to connect".into()
            } else {
                "~/.codex not found on this machine".into()
            },
        }
    }

    fn preview(&self, ctx: &ConnectorManager) -> ConnectionPreview {
        let bin = ctx.bin_str();
        let url = ctx.mcp_url();
        ConnectionPreview {
            client_id: "codex".into(),
            display_name: "Codex CLI & App".into(),
            target_files: vec![
                ctx.home_dir
                    .join(".codex/config.toml")
                    .display()
                    .to_string(),
                ctx.home_dir
                    .join(".codex/hooks.json")
                    .display()
                    .to_string(),
            ],
            summary: "Adds Streamable HTTP MCP server + read-tool auto-approval to ~/.codex/config.toml (preserving comments) and static hook shims to ~/.codex/hooks.json.".into(),
            diff_preview: format!(
                "+ ~/.codex/config.toml -> [features] hooks = true\n\
                 + ~/.codex/config.toml -> [mcp_servers.0x1_memory] url = \"{url}\"\n\
                 + ~/.codex/hooks.json  -> static command \"{bin} hook codex\" on SessionStart/UserPromptSubmit/PostToolUse/PreCompact/Stop/SessionEnd"
            ),
            manual_step_hint: Some(
                "After connecting, run `/hooks` once inside Codex to approve the 0x1-memory SHA-256 hook trust (one-time only).".into(),
            ),
        }
    }

    fn connect(&self, ctx: &ConnectorManager) -> Result<Option<String>> {
        let config_toml = ctx.home_dir.join(".codex/config.toml");
        let hooks_json = ctx.home_dir.join(".codex/hooks.json");
        let backup = ctx.backup_file(&config_toml)?;
        let _ = ctx.backup_file(&hooks_json)?;

        // 1. Format-preserving TOML update via toml_edit (fail-safe: never clobber invalid TOML)
        let mut doc = if config_toml.exists() {
            let existing_toml = std::fs::read_to_string(&config_toml)?;
            if existing_toml.trim().is_empty() {
                DocumentMut::new()
            } else {
                existing_toml.parse::<DocumentMut>().with_context(|| {
                    format!(
                        "Refusing to overwrite invalid TOML in {} (fix syntax first)",
                        config_toml.display()
                    )
                })?
            }
        } else {
            DocumentMut::new()
        };

        if !doc.contains_key("features") {
            doc["features"] = Item::Table(Table::new());
        }
        doc["features"]["hooks"] = value(true);

        if !doc.contains_key("mcp_servers") {
            doc["mcp_servers"] = Item::Table(Table::new());
        }
        let mut srv = Table::new();
        srv["url"] = value(ctx.mcp_url());
        srv["default_tools_approval_mode"] = value("auto");

        let mut tools = Table::new();
        for read_tool in ["memory_search", "memory_get", "memory_timeline"] {
            let mut t = Table::new();
            t["approval_mode"] = value("approve");
            tools[read_tool] = Item::Table(t);
        }
        srv["tools"] = Item::Table(tools);
        doc["mcp_servers"]["0x1_memory"] = Item::Table(srv);

        write_atomic_file(&config_toml, &doc.to_string())?;

        // 2. ~/.codex/hooks.json (static command so SHA-256 trust never breaks!)
        let mut hj = read_json_or_empty(&hooks_json)?;
        ensure_object(&mut hj);
        let hooks = hj
            .as_object_mut()
            .unwrap()
            .entry("hooks")
            .or_insert_with(|| json!({}));
        ensure_object(hooks);
        let hooks_map = hooks.as_object_mut().unwrap();

        let bin = ctx.bin_str();
        let static_cmd = format!("\"{bin}\" hook codex --port {}", ctx.port);
        let events: [(&str, Option<&str>); 6] = [
            ("SessionStart", None),
            ("UserPromptSubmit", None),
            (
                "PostToolUse",
                Some(
                    "Bash|Shell|local_shell|shell|shell_command|exec_command|apply_patch|Edit|Write|write_file|edit_file",
                ),
            ),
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
            arr.retain(|item| {
                !item.to_string().contains("0x1-memory") && !item.to_string().contains("hook codex")
            });
            let mut group = json!({
                "hooks": [{
                    "type": "command",
                    "command": static_cmd,
                    "timeoutSec": 10
                }]
            });
            if let Some(m) = matcher {
                group["matcher"] = json!(m);
            }
            arr.push(group);
        }
        write_json(&hooks_json, &hj)?;
        Ok(backup)
    }

    fn disconnect(&self, ctx: &ConnectorManager) -> Result<()> {
        let config_toml = ctx.home_dir.join(".codex/config.toml");
        if config_toml.exists() {
            let _ = ctx.backup_file(&config_toml)?;
            if let Ok(raw) = std::fs::read_to_string(&config_toml)
                && let Ok(mut doc) = raw.parse::<DocumentMut>()
            {
                if let Some(tbl) = doc.get_mut("mcp_servers").and_then(|i| i.as_table_mut()) {
                    tbl.remove("0x1_memory");
                }
                write_atomic_file(&config_toml, &doc.to_string())?;
            }
        }
        let hooks_json = ctx.home_dir.join(".codex/hooks.json");
        if hooks_json.exists() {
            let _ = ctx.backup_file(&hooks_json)?;
            if let Ok(mut hj) = read_json(&hooks_json) {
                if let Some(hooks) = hj.get_mut("hooks").and_then(|v| v.as_object_mut()) {
                    for (_k, v) in hooks.iter_mut() {
                        if let Some(arr) = v.as_array_mut() {
                            arr.retain(|item| {
                                !item.to_string().contains("0x1-memory")
                                    && !item.to_string().contains("hook codex")
                            });
                        }
                    }
                }
                write_json(&hooks_json, &hj)?;
            }
        }
        Ok(())
    }
}
