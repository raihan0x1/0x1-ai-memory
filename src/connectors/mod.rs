mod antigravity;
mod claude;
mod codex;
mod config_io;
mod hook_entries;
mod opencode;

#[cfg(test)]
mod tests;

use crate::db::{ClientHeartbeatMap, MemoryDb};
use crate::models::ClientConnection;
use anyhow::{Context, Result, bail};
use chrono::Utc;
use serde::Serialize;
use serde_json::json;
use std::path::{Path, PathBuf};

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

pub(super) trait ClientAdapter: Sync {
    fn id(&self) -> &'static str;
    fn inspect(&self, ctx: &ConnectorManager, hb: &ClientHeartbeatMap) -> ClientConnection;
    fn preview(&self, ctx: &ConnectorManager) -> ConnectionPreview;
    fn connect(&self, ctx: &ConnectorManager) -> Result<Option<String>>;
    fn disconnect(&self, ctx: &ConnectorManager) -> Result<()>;
}

static ADAPTERS: &[&dyn ClientAdapter] = &[
    &claude::ClaudeAdapter,
    &codex::CodexAdapter,
    &antigravity::AntigravityAdapter,
    &opencode::OpenCodeAdapter,
];

fn adapter_for(client_id: &str) -> Result<&'static dyn ClientAdapter> {
    ADAPTERS
        .iter()
        .copied()
        .find(|adapter| adapter.id() == client_id)
        .with_context(|| format!("Unknown client_id: {client_id}"))
        .or_else(|e| bail!("{e}"))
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
        let mut out: Vec<ClientConnection> = ADAPTERS
            .iter()
            .map(|adapter| adapter.inspect(self, &heartbeats))
            .collect();
        for c in &mut out {
            let _ = db.save_client_connection(c);
        }
        Ok(out)
    }

    /// Read-only check whether any actively wired client (Claude Code, Codex, Antigravity, OpenCode)
    /// already has a `0x1-memory` entry on disk.
    pub fn has_explicit_client_config(&self) -> bool {
        let empty = ClientHeartbeatMap::new();
        ADAPTERS
            .iter()
            .map(|adapter| adapter.inspect(self, &empty))
            .any(|c| c.connected || c.configured_port.is_some())
    }

    pub fn preview_connect(&self, client_id: &str) -> Result<ConnectionPreview> {
        Ok(adapter_for(client_id)?.preview(self))
    }

    pub fn connect(&self, client_id: &str, db: &MemoryDb) -> Result<ClientConnection> {
        let backup = adapter_for(client_id)?.connect(self)?;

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
        adapter_for(client_id)?.disconnect(self)?;
        let all = self.inspect_all(db)?;
        all.into_iter()
            .find(|c| c.client_id == client_id)
            .context("Client not found after disconnect")
    }

    pub(super) fn backup_file(&self, src: &Path) -> Result<Option<String>> {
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
