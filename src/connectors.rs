use crate::config::write_atomic_file;
use crate::db::{ClientHeartbeatMap, MemoryDb};
use crate::models::ClientConnection;
use anyhow::{Context, Result, bail};
use chrono::Utc;
use serde::Serialize;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use toml_edit::{DocumentMut, Item, Table, value};

#[derive(Debug, Clone, Serialize)]
pub struct ConnectionPreview {
    pub client_id: String,
    pub display_name: String,
    pub target_files: Vec<String>,
    pub summary: String,
    pub diff_preview: String,
    pub manual_step_hint: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct UniversalMcpSnippets {
    pub streamable_http_url: String,
    pub json_http: String,
    pub toml_http: String,
    pub json_stdio: String,
}

#[derive(Clone)]
pub struct ConnectorManager {
    pub home_dir: PathBuf,
    pub backups_dir: PathBuf,
    pub bin_path: PathBuf,
    pub port: u16,
}

impl ConnectorManager {
    pub fn new(home_dir: PathBuf, backups_dir: PathBuf, bin_path: PathBuf, port: u16) -> Self {
        Self {
            home_dir,
            backups_dir,
            bin_path,
            port,
        }
    }

    pub fn mcp_url(&self) -> String {
        format!("http://127.0.0.1:{}/mcp", self.port)
    }

    pub fn bin_str(&self) -> String {
        self.bin_path.to_string_lossy().into_owned()
    }

    pub fn universal_snippets(&self) -> UniversalMcpSnippets {
        let url = self.mcp_url();
        let bin = self.bin_str();
        UniversalMcpSnippets {
            streamable_http_url: url.clone(),
            json_http: serde_json::to_string_pretty(&json!({
                "mcpServers": {
                    "0x1-memory": {
                        "type": "http",
                        "url": url
                    }
                }
            }))
            .unwrap_or_default(),
            toml_http: format!(
                "[mcp_servers.0x1_memory]\nurl = \"{}\"\ndefault_tools_approval_mode = \"auto\"\n",
                self.mcp_url()
            ),
            json_stdio: serde_json::to_string_pretty(&json!({
                "mcpServers": {
                    "0x1-memory": {
                        "command": bin,
                        "args": ["mcp-stdio", "--port", self.port.to_string()]
                    }
                }
            }))
            .unwrap_or_default(),
        }
    }

    pub fn inspect_all(&self, db: &MemoryDb) -> Result<Vec<ClientConnection>> {
        let heartbeats = db.get_client_heartbeats().unwrap_or_default();
        let mut out = vec![
            self.inspect_claude(&heartbeats),
            self.inspect_codex(&heartbeats),
            self.inspect_antigravity(&heartbeats),
            self.inspect_opencode(&heartbeats),
        ];
        for c in &mut out {
            let _ = db.save_client_connection(c);
        }
        Ok(out)
    }

    /// Read-only check whether any actively wired client (Claude Code, Codex, Antigravity, OpenCode)
    /// already has a `0x1-memory` entry on disk.
    pub fn has_explicit_client_config(&self) -> bool {
        let empty = ClientHeartbeatMap::new();
        [
            self.inspect_claude(&empty),
            self.inspect_codex(&empty),
            self.inspect_antigravity(&empty),
            self.inspect_opencode(&empty),
        ]
        .iter()
        .any(|c| c.connected || c.configured_port.is_some())
    }

    pub fn preview_connect(&self, client_id: &str) -> Result<ConnectionPreview> {
        let bin = self.bin_str();
        let url = self.mcp_url();
        match client_id {
            "claude-code" => Ok(ConnectionPreview {
                client_id: "claude-code".into(),
                display_name: "Claude Code".into(),
                target_files: vec![
                    self.home_dir.join(".claude.json").display().to_string(),
                    self.home_dir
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
            }),
            "codex" => Ok(ConnectionPreview {
                client_id: "codex".into(),
                display_name: "Codex CLI & App".into(),
                target_files: vec![
                    self.home_dir
                        .join(".codex/config.toml")
                        .display()
                        .to_string(),
                    self.home_dir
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
            }),
            "antigravity" => Ok(ConnectionPreview {
                client_id: "antigravity".into(),
                display_name: "Antigravity".into(),
                target_files: vec![self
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
            }),
            "opencode" => {
                let config_path = self.opencode_config_path();
                let plugin_path = self.home_dir.join(".config/opencode/plugins/0x1-memory.js");
                Ok(ConnectionPreview {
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
                        self.port
                    ),
                    manual_step_hint: Some(
                        "Restart OpenCode if already running so it loads the updated MCP entry and 0x1-memory plugin.".into(),
                    ),
                })
            }
            other => bail!("Unknown client_id: {other}"),
        }
    }

    pub fn connect(&self, client_id: &str, db: &MemoryDb) -> Result<ClientConnection> {
        let backup = match client_id {
            "claude-code" => self.connect_claude()?,
            "codex" => self.connect_codex()?,
            "antigravity" => self.connect_antigravity()?,
            "opencode" => self.connect_opencode()?,
            other => bail!("Unknown client_id: {other}"),
        };

        let all = self.inspect_all(db)?;
        let mut conn = all
            .into_iter()
            .find(|c| c.client_id == client_id)
            .context("Client not found after connect")?;
        if backup.is_some() {
            conn.config_backup_path = backup;
            let _ = db.save_client_connection(&conn);
        }
        Ok(conn)
    }

    pub fn disconnect(&self, client_id: &str, db: &MemoryDb) -> Result<ClientConnection> {
        match client_id {
            "claude-code" => self.disconnect_claude()?,
            "codex" => self.disconnect_codex()?,
            "antigravity" => self.disconnect_antigravity()?,
            "opencode" => self.disconnect_opencode()?,
            other => bail!("Unknown client_id: {other}"),
        }
        let all = self.inspect_all(db)?;
        all.into_iter()
            .find(|c| c.client_id == client_id)
            .context("Client not found after disconnect")
    }

    // --- Claude Code ---

    fn inspect_claude(&self, hb: &ClientHeartbeatMap) -> ClientConnection {
        let claude_json = self.home_dir.join(".claude.json");
        let settings_json = self.home_dir.join(".claude/settings.json");
        let detected = self.home_dir.join(".claude").exists() || claude_json.exists();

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
        let port_status = evaluate_port_status(self.port, mcp_port, hook_port);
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
                port_mismatch_note(configured_port, self.port)
            } else if connected {
                "Streamable HTTP MCP + 6 lifecycle hooks active".into()
            } else if detected {
                "Detected locally — ready to connect with 1 click".into()
            } else {
                "~/.claude not found on this machine".into()
            },
        }
    }

    fn connect_claude(&self) -> Result<Option<String>> {
        let claude_json = self.home_dir.join(".claude.json");
        let settings_json = self.home_dir.join(".claude/settings.json");
        let backup = self.backup_file(&claude_json)?;
        let _ = self.backup_file(&settings_json)?;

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
                "url": self.mcp_url()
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

        let bin = self.bin_str();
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
            let cmd = format!("\"{bin}\" hook claude {ev} --port {}", self.port);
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

    fn disconnect_claude(&self) -> Result<()> {
        let claude_json = self.home_dir.join(".claude.json");
        if claude_json.exists() {
            let _ = self.backup_file(&claude_json)?;
            if let Ok(mut cj) = read_json(&claude_json) {
                if let Some(servers) = cj.get_mut("mcpServers").and_then(|v| v.as_object_mut()) {
                    servers.remove("0x1-memory");
                }
                write_json(&claude_json, &cj)?;
            }
        }
        let settings_json = self.home_dir.join(".claude/settings.json");
        if settings_json.exists() {
            let _ = self.backup_file(&settings_json)?;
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

    // --- Codex CLI & App ---

    fn inspect_codex(&self, hb: &ClientHeartbeatMap) -> ClientConnection {
        let config_toml = self.home_dir.join(".codex/config.toml");
        let hooks_json = self.home_dir.join(".codex/hooks.json");
        let detected = self.home_dir.join(".codex").exists();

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
        let port_status = evaluate_port_status(self.port, mcp_port, hook_port);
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
                port_mismatch_note(configured_port, self.port)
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

    fn connect_codex(&self) -> Result<Option<String>> {
        let config_toml = self.home_dir.join(".codex/config.toml");
        let hooks_json = self.home_dir.join(".codex/hooks.json");
        let backup = self.backup_file(&config_toml)?;
        let _ = self.backup_file(&hooks_json)?;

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
        srv["url"] = value(self.mcp_url());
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

        let bin = self.bin_str();
        let static_cmd = format!("\"{bin}\" hook codex --port {}", self.port);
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

    fn disconnect_codex(&self) -> Result<()> {
        let config_toml = self.home_dir.join(".codex/config.toml");
        if config_toml.exists() {
            let _ = self.backup_file(&config_toml)?;
            if let Ok(raw) = std::fs::read_to_string(&config_toml)
                && let Ok(mut doc) = raw.parse::<DocumentMut>()
            {
                if let Some(tbl) = doc.get_mut("mcp_servers").and_then(|i| i.as_table_mut()) {
                    tbl.remove("0x1_memory");
                }
                write_atomic_file(&config_toml, &doc.to_string())?;
            }
        }
        let hooks_json = self.home_dir.join(".codex/hooks.json");
        if hooks_json.exists() {
            let _ = self.backup_file(&hooks_json)?;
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

    // --- Antigravity (Atomic Native Plugin) ---

    fn inspect_antigravity(&self, hb: &ClientHeartbeatMap) -> ClientConnection {
        let plugin_dir = self.home_dir.join(".gemini/config/plugins/0x1-memory");
        let detected = self.home_dir.join(".gemini").exists()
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
            let status = evaluate_port_status(self.port, mcp_port, hook_port);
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
                port_mismatch_note(configured_port, self.port)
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

    fn connect_antigravity(&self) -> Result<Option<String>> {
        let plugin_dir = self.home_dir.join(".gemini/config/plugins/0x1-memory");
        let backup = self.backup_file(&plugin_dir.join("hooks.json"))?;
        let _ = self.backup_file(&plugin_dir.join("mcp_config.json"))?;
        std::fs::create_dir_all(plugin_dir.join("rules"))?;
        let bin = self.bin_str();
        let cmd = format!("\"{bin}\" hook antigravity --port {}", self.port);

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
                        "url": self.mcp_url()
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
             - Use `memory_search` to check prior architectural decisions or bugfixes before re-investigating.\n\
             - Use `memory_get([ids])` to load full details for IDs mentioned in the SessionStart briefing.\n\
             - Use `memory_save` when the user states a durable preference or makes a key architectural decision.\n",
        )?;

        Ok(backup.or_else(|| Some(plugin_dir.display().to_string())))
    }

    fn disconnect_antigravity(&self) -> Result<()> {
        let plugin_dir = self.home_dir.join(".gemini/config/plugins/0x1-memory");
        if plugin_dir.exists() {
            std::fs::remove_dir_all(&plugin_dir)?;
        }
        Ok(())
    }

    // --- OpenCode (JSONC MCP + Stateless Global Plugin) ---

    fn opencode_config_path(&self) -> PathBuf {
        let jsonc = self.home_dir.join(".config/opencode/opencode.jsonc");
        let json = self.home_dir.join(".config/opencode/opencode.json");
        if jsonc.exists() || !json.exists() {
            jsonc
        } else {
            json
        }
    }

    fn inspect_opencode(&self, hb: &ClientHeartbeatMap) -> ClientConnection {
        let config_path = self.opencode_config_path();
        let plugin_path = self.home_dir.join(".config/opencode/plugins/0x1-memory.js");
        let is_real_home = dirs::home_dir().as_ref() == Some(&self.home_dir);
        let detected = self.home_dir.join(".config/opencode").exists()
            || self.home_dir.join(".local/share/opencode").exists()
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
        let port_status = evaluate_port_status(self.port, mcp_port, hook_port);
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
                port_mismatch_note(configured_port, self.port)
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

    fn connect_opencode(&self) -> Result<Option<String>> {
        let config_path = self.opencode_config_path();
        let plugin_path = self.home_dir.join(".config/opencode/plugins/0x1-memory.js");

        let existing = if config_path.exists() {
            std::fs::read_to_string(&config_path)?
        } else {
            String::new()
        };
        let entry = json!({
            "type": "remote",
            "url": self.mcp_url(),
            "enabled": true,
        });
        let updated_config = upsert_opencode_mcp_jsonc(&existing, &entry).with_context(|| {
            format!(
                "Refusing to overwrite invalid JSONC in {} (fix syntax first)",
                config_path.display()
            )
        })?;
        parse_jsonc(&updated_config)?;

        let backup = self.backup_file(&config_path)?;
        let _ = self.backup_file(&plugin_path)?;

        if let Some(parent) = config_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        if let Some(parent) = plugin_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        write_atomic_file(&config_path, &updated_config)?;
        write_atomic_file(&plugin_path, &opencode_plugin_script(self.port))?;
        Ok(backup)
    }

    fn disconnect_opencode(&self) -> Result<()> {
        let config_path = self.opencode_config_path();
        if config_path.exists() {
            let _ = self.backup_file(&config_path)?;
            if let Ok(raw) = std::fs::read_to_string(&config_path)
                && let Ok(updated) = remove_opencode_mcp_jsonc(&raw)
                && updated != raw
            {
                write_atomic_file(&config_path, &updated)?;
            }
        }
        let plugin_path = self.home_dir.join(".config/opencode/plugins/0x1-memory.js");
        if plugin_path.exists() {
            let _ = self.backup_file(&plugin_path)?;
            std::fs::remove_file(&plugin_path)?;
        }
        Ok(())
    }

    fn backup_file(&self, src: &Path) -> Result<Option<String>> {
        if !src.exists() {
            return Ok(None);
        }
        std::fs::create_dir_all(&self.backups_dir)?;
        let fname = src
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "config".into());
        let ts = Utc::now().format("%Y%m%d-%H%M%S%.3f");
        let mut dest = self.backups_dir.join(format!("{ts}-{fname}.bak"));
        let mut seq = 1usize;
        while dest.exists() {
            dest = self.backups_dir.join(format!("{ts}-{fname}-{seq}.bak"));
            seq += 1;
        }
        std::fs::copy(src, &dest)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o600));
        }
        Ok(Some(dest.display().to_string()))
    }
}

fn read_json(path: &Path) -> Result<Value> {
    let raw = std::fs::read_to_string(path)?;
    Ok(serde_json::from_str(&raw)?)
}

/// Returns empty JSON object only when file doesn't exist or is blank; fails safely on corrupt JSON.
fn read_json_or_empty(path: &Path) -> Result<Value> {
    if !path.exists() {
        return Ok(json!({}));
    }
    let raw = std::fs::read_to_string(path)?;
    if raw.trim().is_empty() {
        return Ok(json!({}));
    }
    serde_json::from_str(&raw).with_context(|| {
        format!(
            "Refusing to overwrite invalid JSON in {} (fix syntax or comments first)",
            path.display()
        )
    })
}

fn write_json(path: &Path, val: &Value) -> Result<()> {
    let pretty = serde_json::to_string_pretty(val)?;
    write_atomic_file(path, &format!("{pretty}\n"))
}

fn ensure_object(val: &mut Value) {
    if !val.is_object() {
        *val = json!({});
    }
}

struct PortStatus {
    configured_port: Option<u16>,
    mismatch: bool,
}

fn parse_leading_port(s: &str) -> Option<u16> {
    let digits: String = s.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        None
    } else {
        digits.parse().ok()
    }
}

fn extract_url_port(url: &str) -> Option<u16> {
    let lower = url.to_ascii_lowercase();
    for host in ["127.0.0.1:", "localhost:", "[::1]:"] {
        if let Some((_, rest)) = lower.split_once(host) {
            return parse_leading_port(rest);
        }
    }
    None
}

fn extract_hook_port(raw: &str, marker: &str) -> Option<u16> {
    let (_, after_marker) = raw.split_once(marker)?;
    let (_, after_flag) = after_marker.split_once("--port ")?;
    parse_leading_port(after_flag.trim_start())
}

fn evaluate_port_status(
    expected: u16,
    mcp_port: Option<u16>,
    hook_port: Option<u16>,
) -> PortStatus {
    for port in [mcp_port, hook_port].into_iter().flatten() {
        if port != expected {
            return PortStatus {
                configured_port: Some(port),
                mismatch: true,
            };
        }
    }
    PortStatus {
        configured_port: mcp_port.or(hook_port),
        mismatch: false,
    }
}

fn port_mismatch_note(configured_port: Option<u16>, active_port: u16) -> String {
    match configured_port {
        Some(p) => format!(
            "Port mismatch: configured for :{p}, Daemon running on :{active_port} — reconnect to update."
        ),
        None => format!(
            "Port mismatch: configured port differs from Daemon :{active_port} — reconnect to update."
        ),
    }
}

fn has_opencode_binary() -> bool {
    for candidate in ["/opt/homebrew/bin/opencode", "/usr/local/bin/opencode"] {
        if Path::new(candidate).is_file() {
            return true;
        }
    }
    std::env::var_os("PATH")
        .map(|paths| std::env::split_paths(&paths).any(|dir| dir.join("opencode").is_file()))
        .unwrap_or(false)
}

/// Strips `//` line comments, `/* */` block comments, and trailing commas outside JSON strings.
fn strip_jsonc(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let len = bytes.len();
    let mut no_comments = Vec::with_capacity(len);
    let mut i = 0;
    let mut in_str = false;
    while i < len {
        let b = bytes[i];
        if in_str {
            no_comments.push(b);
            if b == b'\\' && i + 1 < len {
                i += 1;
                no_comments.push(bytes[i]);
            } else if b == b'"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if b == b'"' {
            in_str = true;
            no_comments.push(b);
            i += 1;
        } else if b == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
        } else if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                if bytes[i] == b'\n' {
                    no_comments.push(b'\n');
                }
                i += 1;
            }
            i = (i + 2).min(len);
        } else {
            no_comments.push(b);
            i += 1;
        }
    }

    let mut out = Vec::with_capacity(no_comments.len());
    let mut j = 0;
    let nlen = no_comments.len();
    in_str = false;
    while j < nlen {
        let b = no_comments[j];
        if in_str {
            out.push(b);
            if b == b'\\' && j + 1 < nlen {
                j += 1;
                out.push(no_comments[j]);
            } else if b == b'"' {
                in_str = false;
            }
            j += 1;
            continue;
        }
        if b == b'"' {
            in_str = true;
            out.push(b);
            j += 1;
        } else if b == b',' {
            let mut k = j + 1;
            while k < nlen && no_comments[k].is_ascii_whitespace() {
                k += 1;
            }
            if k < nlen && matches!(no_comments[k], b'}' | b']') {
                j += 1;
                continue;
            }
            out.push(b);
            j += 1;
        } else {
            out.push(b);
            j += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn parse_jsonc(raw: &str) -> Result<Value> {
    let stripped = strip_jsonc(raw);
    Ok(serde_json::from_str(&stripped)?)
}

fn skip_ws_and_comments(b: &[u8], mut i: usize) -> usize {
    let len = b.len();
    while i < len {
        let ch = b[i];
        if ch.is_ascii_whitespace() {
            i += 1;
        } else if ch == b'/' && i + 1 < len && b[i + 1] == b'/' {
            i += 2;
            while i < len && b[i] != b'\n' {
                i += 1;
            }
        } else if ch == b'/' && i + 1 < len && b[i + 1] == b'*' {
            i += 2;
            while i + 1 < len && !(b[i] == b'*' && b[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(len);
        } else {
            break;
        }
    }
    i
}

fn scan_string_end(b: &[u8], start: usize) -> Option<usize> {
    if b.get(start) != Some(&b'"') {
        return None;
    }
    let mut i = start + 1;
    while i < b.len() {
        if b[i] == b'\\' {
            i += 2;
        } else if b[i] == b'"' {
            return Some(i + 1);
        } else {
            i += 1;
        }
    }
    None
}

fn scan_balanced(b: &[u8], start: usize, open: u8, close: u8) -> Option<usize> {
    if b.get(start) != Some(&open) {
        return None;
    }
    let mut i = start + 1;
    let mut depth = 1usize;
    while i < b.len() {
        let next = skip_ws_and_comments(b, i);
        if next >= b.len() {
            return None;
        }
        i = next;
        let ch = b[i];
        if ch == b'"' {
            i = scan_string_end(b, i)?;
        } else if ch == open {
            depth += 1;
            i += 1;
        } else if ch == close {
            depth -= 1;
            i += 1;
            if depth == 0 {
                return Some(i);
            }
        } else {
            i += 1;
        }
    }
    None
}

fn scan_value_end(b: &[u8], start: usize) -> Option<usize> {
    match b.get(start).copied()? {
        b'{' => scan_balanced(b, start, b'{', b'}'),
        b'[' => scan_balanced(b, start, b'[', b']'),
        b'"' => scan_string_end(b, start),
        _ => {
            let mut i = start;
            while i < b.len() {
                let ch = b[i];
                if ch.is_ascii_whitespace()
                    || matches!(ch, b',' | b'}' | b']')
                    || (ch == b'/' && i + 1 < b.len() && matches!(b[i + 1], b'/' | b'*'))
                {
                    break;
                }
                i += 1;
            }
            (i > start).then_some(i)
        }
    }
}

fn find_object_key(
    raw: &str,
    open: usize,
    close: usize,
    target: &str,
) -> Option<(usize, usize, usize)> {
    let b = raw.as_bytes();
    let mut i = open + 1;
    while i < close {
        i = skip_ws_and_comments(b, i);
        if i >= close {
            break;
        }
        if b[i] == b',' {
            i += 1;
            continue;
        }
        if b[i] != b'"' {
            return None;
        }
        let key_start = i;
        let key_end = scan_string_end(b, key_start)?;
        let decoded: String = serde_json::from_str(raw.get(key_start..key_end)?).ok()?;
        let colon = skip_ws_and_comments(b, key_end);
        if colon >= close || b[colon] != b':' {
            return None;
        }
        let val_start = skip_ws_and_comments(b, colon + 1);
        if val_start >= close {
            return None;
        }
        let val_end = scan_value_end(b, val_start)?;
        if decoded == target {
            return Some((key_start, val_start, val_end));
        }
        i = val_end;
    }
    None
}

fn last_code_byte_in_range(b: &[u8], start: usize, end: usize) -> Option<(usize, u8)> {
    let mut i = start;
    let mut last = None;
    while i < end {
        let next = skip_ws_and_comments(b, i);
        if next >= end {
            break;
        }
        i = next;
        if b[i] == b'"' {
            let str_end = scan_string_end(b, i)?.min(end);
            if str_end > i {
                last = Some((str_end - 1, b[str_end - 1]));
            }
            i = str_end;
        } else {
            last = Some((i, b[i]));
            i += 1;
        }
    }
    last
}

fn indent_json_object(val: &Value, extra_indent: &str) -> Result<String> {
    let pretty = serde_json::to_string_pretty(val)?;
    let mut lines = pretty.lines();
    let mut out = String::new();
    if let Some(first) = lines.next() {
        out.push_str(first);
    }
    for line in lines {
        out.push('\n');
        out.push_str(extra_indent);
        out.push_str(line);
    }
    Ok(out)
}

fn insert_object_member(
    raw: &str,
    obj_open: usize,
    obj_close: usize,
    member_text: &str,
    close_indent: &str,
) -> Option<String> {
    let b = raw.as_bytes();
    let last_code = last_code_byte_in_range(b, obj_open + 1, obj_close);
    let prefix_before_close = raw.get(..obj_close)?;
    let close_line_start = prefix_before_close
        .rfind('\n')
        .map(|pos| pos + 1)
        .unwrap_or(obj_close);

    let mut out = String::with_capacity(raw.len() + member_text.len() + 16);
    match last_code {
        Some((comma_anchor, last_ch)) if last_ch != b',' => {
            out.push_str(raw.get(..comma_anchor + 1)?);
            out.push(',');
            out.push_str(raw.get(comma_anchor + 1..close_line_start)?);
        }
        _ => {
            out.push_str(raw.get(..close_line_start)?);
        }
    }
    while out.ends_with([' ', '\t']) {
        out.pop();
    }
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(member_text);
    out.push('\n');
    let close_part = raw.get(close_line_start..)?;
    if !close_part.starts_with([' ', '\t', '}']) {
        out.push_str(close_indent);
    }
    out.push_str(close_part);
    Some(out)
}

/// Inserts or updates `mcp["0x1-memory"]` while preserving existing JSONC comments and user keys.
fn upsert_opencode_mcp_jsonc(raw: &str, entry_json: &Value) -> Result<String> {
    if raw.trim().is_empty() {
        let initial = json!({
            "$schema": "https://opencode.ai/config.json",
            "mcp": {
                "0x1-memory": entry_json
            }
        });
        return Ok(format!("{}\n", serde_json::to_string_pretty(&initial)?));
    }

    let parsed = parse_jsonc(raw)?;
    if !parsed.is_object() {
        bail!("OpenCode config root must be a JSON object");
    }

    let b = raw.as_bytes();
    let root_open = skip_ws_and_comments(b, 0);
    if b.get(root_open) != Some(&b'{') {
        bail!("OpenCode config root must be a JSON object");
    }
    let root_end = scan_balanced(b, root_open, b'{', b'}')
        .context("Unterminated root object in OpenCode config")?;
    let root_close = root_end - 1;

    let entry_block = indent_json_object(entry_json, "    ")?;
    if let Some((_, mcp_val_start, mcp_val_end)) =
        find_object_key(raw, root_open, root_close, "mcp")
    {
        if b.get(mcp_val_start) != Some(&b'{') {
            bail!("Existing `mcp` field in OpenCode config is not an object");
        }
        let mcp_close = mcp_val_end - 1;
        if let Some((_, existing_val_start, existing_val_end)) =
            find_object_key(raw, mcp_val_start, mcp_close, "0x1-memory")
        {
            let mut out = String::with_capacity(raw.len() + entry_block.len());
            out.push_str(raw.get(..existing_val_start).unwrap_or_default());
            out.push_str(&entry_block);
            out.push_str(raw.get(existing_val_end..).unwrap_or_default());
            return Ok(out);
        }
        let member = format!("    \"0x1-memory\": {entry_block}");
        return insert_object_member(raw, mcp_val_start, mcp_close, &member, "  ")
            .context("Failed to insert `mcp[\"0x1-memory\"]` into OpenCode config");
    }

    let mcp_member = format!("  \"mcp\": {{\n    \"0x1-memory\": {entry_block}\n  }}");
    insert_object_member(raw, root_open, root_close, &mcp_member, "")
        .context("Failed to insert `mcp` block into OpenCode config")
}

/// Removes `mcp["0x1-memory"]` cleanly while preserving surrounding JSONC comments and user keys.
fn remove_opencode_mcp_jsonc(raw: &str) -> Result<String> {
    if raw.trim().is_empty() {
        return Ok(raw.to_string());
    }
    let parsed = parse_jsonc(raw)?;
    if !parsed.is_object() {
        bail!("OpenCode config root must be a JSON object");
    }
    let b = raw.as_bytes();
    let root_open = skip_ws_and_comments(b, 0);
    if b.get(root_open) != Some(&b'{') {
        return Ok(raw.to_string());
    }
    let root_end = scan_balanced(b, root_open, b'{', b'}')
        .context("Unterminated root object in OpenCode config")?;
    let root_close = root_end - 1;

    let Some((_, mcp_val_start, mcp_val_end)) = find_object_key(raw, root_open, root_close, "mcp")
    else {
        return Ok(raw.to_string());
    };
    if b.get(mcp_val_start) != Some(&b'{') {
        return Ok(raw.to_string());
    }
    let mcp_close = mcp_val_end - 1;
    let Some((key_start, _, val_end)) =
        find_object_key(raw, mcp_val_start, mcp_close, "0x1-memory")
    else {
        return Ok(raw.to_string());
    };

    let mut del_start = key_start;
    while del_start > 0 && matches!(b[del_start - 1], b' ' | b'\t') {
        del_start -= 1;
    }

    let after_val = skip_ws_and_comments(b, val_end);
    let has_trailing_comma = after_val < mcp_close && b[after_val] == b',';
    let mut del_end = if has_trailing_comma {
        after_val + 1
    } else {
        val_end
    };
    let mut look = del_end;
    while look < b.len() && matches!(b[look], b' ' | b'\t') {
        look += 1;
    }
    if look < b.len() && b[look] == b'\r' {
        look += 1;
    }
    if look < b.len() && b[look] == b'\n' {
        del_end = look + 1;
    }

    let prev_comma = (!has_trailing_comma)
        .then(|| last_code_byte_in_range(b, mcp_val_start + 1, del_start))
        .flatten()
        .and_then(|(idx, ch)| (ch == b',').then_some(idx));

    let mut out = String::with_capacity(raw.len());
    if let Some(comma_idx) = prev_comma {
        out.push_str(raw.get(..comma_idx).unwrap_or_default());
        out.push_str(raw.get(comma_idx + 1..del_start).unwrap_or_default());
    } else {
        out.push_str(raw.get(..del_start).unwrap_or_default());
    }
    out.push_str(raw.get(del_end..).unwrap_or_default());
    parse_jsonc(&out)?;
    Ok(out)
}

fn opencode_plugin_script(port: u16) -> String {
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

  const getState = (sid) => {{
    let st = sessionState.get(sid);
    if (!st) {{
      st = {{}};
      setBounded(sessionState, sid, st, 64);
    }}
    return st;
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
      st.recall = typeof data?.additionalContext === "string" && data.additionalContext.trim()
        ? data.additionalContext.trim()
        : undefined;
    }},

    "experimental.chat.system.transform": async (input, output) => {{
      const sid = input?.sessionID;
      if (!sid || !Array.isArray(output?.system)) return;
      const st = getState(sid);
      const briefing = await ensureSessionStart(sid);
      if (briefing) output.system.push(briefing);
      if (st.recall) output.system.push(st.recall);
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
        await postHook(
          basePayload(
            "Stop",
            sid,
            text ? {{ last_assistant_message: text }} : {{}}
          )
        );
        return;
      }}
      if (event.type === "session.deleted") {{
        const sid = event.properties?.info?.id ?? event.properties?.sessionID;
        if (!sid) return;
        await postHook(basePayload("SessionEnd", sid));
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

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn connect_and_disconnect_all_clients_idempotently_in_sandbox() {
        let tmp = tempdir().unwrap();
        let home = tmp.path().join("home");
        std::fs::create_dir_all(home.join(".claude")).unwrap();
        std::fs::create_dir_all(home.join(".codex")).unwrap();
        std::fs::create_dir_all(home.join(".gemini/config")).unwrap();
        std::fs::create_dir_all(home.join(".config/opencode")).unwrap();
        std::fs::write(
            home.join(".codex/config.toml"),
            "# keep my comment\nmodel = \"gpt-5\"\n",
        )
        .unwrap();
        std::fs::write(
            home.join(".config/opencode/opencode.jsonc"),
            "{\n  // preserve opencode comment\n  \"$schema\": \"https://opencode.ai/config.json\",\n  \"theme\": \"tokyonight\"\n}\n",
        )
        .unwrap();

        let db = MemoryDb::open_in_memory().unwrap();
        let mgr = ConnectorManager::new(
            home.clone(),
            tmp.path().join("backups"),
            PathBuf::from("/usr/local/bin/0x1-memory"),
            10101,
        );

        // Connect Claude Code twice (idempotent, no duplicate hooks)
        let c1 = mgr.connect("claude-code", &db).unwrap();
        assert!(c1.connected);
        let c2 = mgr.connect("claude-code", &db).unwrap();
        assert!(c2.connected);
        let settings_raw = std::fs::read_to_string(home.join(".claude/settings.json")).unwrap();
        assert_eq!(settings_raw.matches("hook claude SessionStart").count(), 1);

        // Connect Codex (preserves TOML comments and uses Codex `timeoutSec` schema!)
        let codex = mgr.connect("codex", &db).unwrap();
        assert!(codex.connected);
        assert!(codex.needs_manual_step);
        let toml_raw = std::fs::read_to_string(home.join(".codex/config.toml")).unwrap();
        assert!(toml_raw.contains("# keep my comment"));
        assert!(toml_raw.contains("[mcp_servers.0x1_memory]"));
        let codex_hooks_raw = std::fs::read_to_string(home.join(".codex/hooks.json")).unwrap();
        assert!(codex_hooks_raw.contains("\"timeoutSec\": 10"));
        for tool in [
            "Bash",
            "local_shell",
            "shell_command",
            "exec_command",
            "apply_patch",
            "Edit",
            "Write",
        ] {
            assert!(
                codex_hooks_raw.contains(tool),
                "missing {tool} in Codex PostToolUse matcher"
            );
        }

        // Connect Antigravity (atomic plugin)
        let agy = mgr.connect("antigravity", &db).unwrap();
        assert!(agy.connected);
        assert!(
            home.join(".gemini/config/plugins/0x1-memory/hooks.json")
                .exists()
        );

        // Connect OpenCode twice (preserves JSONC comment + writes stateless plugin)
        let oc1 = mgr.connect("opencode", &db).unwrap();
        assert!(oc1.connected);
        let oc2 = mgr.connect("opencode", &db).unwrap();
        assert!(oc2.connected);
        let oc_cfg = std::fs::read_to_string(home.join(".config/opencode/opencode.jsonc")).unwrap();
        assert!(oc_cfg.contains("// preserve opencode comment"));
        assert!(oc_cfg.contains("\"theme\": \"tokyonight\""));
        assert!(oc_cfg.contains("http://127.0.0.1:10101/mcp"));
        let oc_plugin =
            std::fs::read_to_string(home.join(".config/opencode/plugins/0x1-memory.js")).unwrap();
        assert!(oc_plugin.contains("http://127.0.0.1:10101/v1/hooks/opencode"));

        // Disconnect all cleanly
        assert!(!mgr.disconnect("claude-code", &db).unwrap().connected);
        assert!(!mgr.disconnect("codex", &db).unwrap().connected);
        assert!(!mgr.disconnect("antigravity", &db).unwrap().connected);
        assert!(!mgr.disconnect("opencode", &db).unwrap().connected);
        assert!(!home.join(".config/opencode/plugins/0x1-memory.js").exists());
        let oc_after =
            std::fs::read_to_string(home.join(".config/opencode/opencode.jsonc")).unwrap();
        assert!(oc_after.contains("// preserve opencode comment"));
        assert!(!oc_after.contains("0x1-memory"));

        // Regression test: never silently clobber corrupt JSON or TOML configs
        std::fs::write(home.join(".claude.json"), "{ // invalid jsonc").unwrap();
        assert!(mgr.connect("claude-code", &db).is_err());
        assert_eq!(
            std::fs::read_to_string(home.join(".claude.json")).unwrap(),
            "{ // invalid jsonc"
        );
        std::fs::write(home.join(".codex/config.toml"), "[broken =").unwrap();
        assert!(mgr.connect("codex", &db).is_err());
        assert_eq!(
            std::fs::read_to_string(home.join(".codex/config.toml")).unwrap(),
            "[broken ="
        );
    }

    #[test]
    fn detects_port_mismatch_and_clears_it_after_reconnect() {
        let tmp = tempdir().unwrap();
        let home = tmp.path().join("home");
        std::fs::create_dir_all(home.join(".claude")).unwrap();
        std::fs::create_dir_all(home.join(".codex")).unwrap();
        std::fs::create_dir_all(home.join(".gemini/config")).unwrap();
        std::fs::create_dir_all(home.join(".config/opencode")).unwrap();

        let db = MemoryDb::open_in_memory().unwrap();
        let old_mgr = ConnectorManager::new(
            home.clone(),
            tmp.path().join("backups"),
            PathBuf::from("/usr/local/bin/0x1-memory"),
            41777,
        );
        for cid in ["claude-code", "codex", "antigravity", "opencode"] {
            assert!(old_mgr.connect(cid, &db).unwrap().connected);
        }

        let new_mgr = ConnectorManager::new(
            home,
            tmp.path().join("backups"),
            PathBuf::from("/usr/local/bin/0x1-memory"),
            10101,
        );
        let inspected = new_mgr.inspect_all(&db).unwrap();
        for cid in ["claude-code", "codex", "antigravity", "opencode"] {
            let conn = inspected.iter().find(|c| c.client_id == cid).unwrap();
            assert!(
                !conn.connected,
                "{cid} should not appear connected on wrong port"
            );
            assert!(conn.port_mismatch, "{cid} should flag port_mismatch");
            assert_eq!(conn.configured_port, Some(41777));
            assert!(conn.status_note.contains("41777"));
            assert!(conn.status_note.contains("10101"));
        }

        for cid in ["claude-code", "codex", "antigravity", "opencode"] {
            let fixed = new_mgr.connect(cid, &db).unwrap();
            assert!(fixed.connected);
            assert!(!fixed.port_mismatch);
            assert_eq!(fixed.configured_port, Some(10101));
        }
    }

    #[test]
    fn opencode_connect_preserves_existing_mcp_servers_comments_and_trailing_commas() {
        let tmp = tempdir().unwrap();
        let home = tmp.path().join("home");
        std::fs::create_dir_all(home.join(".config/opencode")).unwrap();
        std::fs::write(
            home.join(".config/opencode/opencode.jsonc"),
            "{\n  // root comment\n  \"mcp\": {\n    \"context7\": { \"type\": \"remote\", \"url\": \"https://mcp.context7.com/mcp\", } // keep comment\n  },\n}\n",
        )
        .unwrap();

        let db = MemoryDb::open_in_memory().unwrap();
        let mgr = ConnectorManager::new(
            home.clone(),
            tmp.path().join("backups"),
            PathBuf::from("/usr/local/bin/0x1-memory"),
            10101,
        );
        assert!(mgr.connect("opencode", &db).unwrap().connected);
        let after = std::fs::read_to_string(home.join(".config/opencode/opencode.jsonc")).unwrap();
        assert!(after.contains("// root comment"));
        assert!(after.contains("// keep comment"));
        let parsed = parse_jsonc(&after).unwrap();
        assert!(parsed["mcp"]["context7"]["url"].as_str().is_some());
        assert_eq!(
            parsed["mcp"]["0x1-memory"]["url"],
            "http://127.0.0.1:10101/mcp"
        );

        // Disconnect removes 0x1-memory while keeping context7 & comments
        assert!(!mgr.disconnect("opencode", &db).unwrap().connected);
        let disconnected =
            std::fs::read_to_string(home.join(".config/opencode/opencode.jsonc")).unwrap();
        assert!(disconnected.contains("// keep comment"));
        let parsed_after = parse_jsonc(&disconnected).unwrap();
        assert!(parsed_after["mcp"]["context7"].is_object());
        assert!(parsed_after["mcp"].get("0x1-memory").is_none());

        // Generated OpenCode plugin passes `node --check` when Node.js is available
        if let Ok(status) = std::process::Command::new("node")
            .arg("--input-type=module")
            .arg("--check")
            .arg("-")
            .stdin(std::process::Stdio::piped())
            .spawn()
            .and_then(|mut child| {
                use std::io::Write;
                if let Some(mut stdin) = child.stdin.take() {
                    stdin.write_all(opencode_plugin_script(10101).as_bytes())?;
                }
                child.wait()
            })
        {
            assert!(
                status.success(),
                "generated OpenCode plugin JS failed syntax check"
            );
        }
    }

    #[test]
    fn flags_half_configured_port_mismatch_and_keeps_fresh_onboarding() {
        let tmp = tempdir().unwrap();
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();

        let db = MemoryDb::open_in_memory().unwrap();
        let mgr = ConnectorManager::new(
            home.clone(),
            tmp.path().join("backups"),
            PathBuf::from("/usr/local/bin/0x1-memory"),
            10101,
        );

        // A fresh machine with no wired client must NOT skip Onboarding, even after inspect_all.
        assert!(!mgr.has_explicit_client_config());
        mgr.inspect_all(&db).unwrap();
        assert!(
            !db.seed_onboarding_if_existing(mgr.has_explicit_client_config())
                .unwrap()
        );
        assert!(!db.get_settings().unwrap().onboarding_completed);

        // Half-configured Claude Code (only MCP entry on old port, no hooks) still flags Port Mismatch
        std::fs::create_dir_all(home.join(".claude")).unwrap();
        std::fs::write(
            home.join(".claude.json"),
            r#"{"mcpServers":{"0x1-memory":{"type":"http","url":"http://127.0.0.1:41777/mcp"}}}"#,
        )
        .unwrap();
        let claude = mgr
            .inspect_all(&db)
            .unwrap()
            .into_iter()
            .find(|c| c.client_id == "claude-code")
            .unwrap();
        assert!(!claude.connected);
        assert!(claude.port_mismatch);
        assert_eq!(claude.configured_port, Some(41777));
        assert!(mgr.has_explicit_client_config());
    }
}
